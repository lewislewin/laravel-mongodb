//! The `mongodb` queue driver.
//!
//! Select it with `QUEUE_CONNECTION=mongodb`. Jobs live in the `jobs` collection (or
//! `MONGODB_QUEUE_COLLECTION`). A worker claims a job with one atomic `findOneAndUpdate`, and
//! holds it for [`LEASE`] while renewing it every [`HEARTBEAT`](laravel::queue::HEARTBEAT), as
//! Laravel's database driver does. Every later change to the job is fenced on its attempt count,
//! so a worker whose lease lapsed can't touch a job another worker has taken since.
//!
//! Jobs that fail for good are kept in the `failed_jobs` collection (or
//! `MONGODB_FAILED_JOBS_COLLECTION`), where `mongo:failed`, `mongo:retry`, and `mongo:forget`
//! manage them. Set the collection to an empty string to hand failures to the application's own
//! failed jobs store instead.

use std::time::Duration;

use bson::oid::ObjectId;
use bson::{Bson, Document as BsonDocument, doc};
use futures_util::TryStreamExt;
use laravel::queue::{Driver, Failed, LEASE, QueueSizes, Reservation, ReservedJob};
use mongodb::Collection;
use mongodb::options::ReturnDocument;

use crate::error::Result;
use crate::manager::MongoManager;
use crate::value::{bson_to_timestamp, timestamp_to_bson};

/// The settings of a `mongodb` queue connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MongoQueueSettings {
    /// The MongoDB connection, or `None` for `default`.
    pub connection: Option<String>,
    /// The collection jobs are stored in.
    pub collection: String,
    /// The collection failed jobs are kept in, or `None` to hand them to the application.
    pub failed_collection: Option<String>,
}

/// A queue backed by a MongoDB collection.
#[derive(Debug, Clone)]
pub struct MongoQueue {
    name: String,
    jobs: Collection<BsonDocument>,
    failed: Option<Collection<BsonDocument>>,
}

impl MongoQueue {
    /// The queue for the queue connection `name` with `settings`.
    ///
    /// # Errors
    ///
    /// Fails when the MongoDB connection isn't configured.
    pub fn new(manager: &MongoManager, name: &str, settings: &MongoQueueSettings) -> Result<Self> {
        let connection = manager.connection(settings.connection.as_deref())?;
        Ok(Self {
            name: name.to_owned(),
            jobs: connection.collection(&settings.collection),
            failed: settings
                .failed_collection
                .as_deref()
                .filter(|collection| !collection.is_empty())
                .map(|collection| connection.collection(collection)),
        })
    }
}

fn at(offset: Duration, later: bool) -> Bson {
    let now = laravel::now().timestamp();
    let moved = jiff::SignedDuration::try_from(offset)
        .ok()
        .and_then(|offset| {
            if later {
                now.checked_add(offset).ok()
            } else {
                now.checked_sub(offset).ok()
            }
        });
    Bson::DateTime(timestamp_to_bson(moved.unwrap_or(if later {
        jiff::Timestamp::MAX
    } else {
        jiff::Timestamp::MIN
    })))
}

fn now() -> Bson {
    at(Duration::ZERO, true)
}

fn job(queue: &str, payload: String, delay: Duration) -> BsonDocument {
    doc! {
        "queue": queue,
        "payload": payload,
        "attempts": 0_i32,
        "reserved_at": Bson::Null,
        "available_at": at(delay, true),
        "created_at": now(),
    }
}

fn available(queue: &str) -> BsonDocument {
    doc! {
        "queue": queue,
        "$or": [
            { "reserved_at": Bson::Null, "available_at": { "$lte": now() } },
            { "reserved_at": { "$lte": at(LEASE, false) } },
        ],
    }
}

impl Driver for MongoQueue {
    type Job = MongoJob;

    async fn push(&self, queue: &str, payload: String, delay: Duration) -> Result<()> {
        self.jobs.insert_one(job(queue, payload, delay)).await?;
        Ok(())
    }

    async fn bulk(&self, queue: &str, payloads: Vec<String>) -> Result<()> {
        if payloads.is_empty() {
            return Ok(());
        }
        let jobs: Vec<_> = payloads
            .into_iter()
            .map(|payload| job(queue, payload, Duration::ZERO))
            .collect();
        self.jobs.insert_many(jobs).ordered(true).await?;
        Ok(())
    }

    async fn reserve(&self, queues: &[String]) -> Result<Option<MongoJob>> {
        for queue in queues {
            let claimed = self
                .jobs
                .find_one_and_update(
                    available(queue),
                    doc! { "$inc": { "attempts": 1 }, "$set": { "reserved_at": now() } },
                )
                .sort(doc! { "_id": 1 })
                .return_document(ReturnDocument::After)
                .await?;
            if let Some(claimed) = claimed {
                return Ok(Some(MongoJob {
                    connection: self.name.clone(),
                    id: claimed.get_object_id("_id")?,
                    queue: queue.clone(),
                    payload: claimed.get_str("payload")?.to_owned(),
                    attempts: u32::try_from(claimed.get_i32("attempts").unwrap_or(1)).unwrap_or(1),
                    jobs: self.jobs.clone(),
                    failed: self.failed.clone(),
                }));
            }
        }
        Ok(None)
    }

    async fn clear(&self, queue: &str) -> Result<u64> {
        Ok(self
            .jobs
            .delete_many(doc! { "queue": queue })
            .await?
            .deleted_count)
    }

    async fn sizes(&self, queue: &str) -> Result<Option<QueueSizes>> {
        let pending = self.jobs.count_documents(available(queue)).await?;
        let delayed = self
            .jobs
            .count_documents(doc! { "queue": queue, "reserved_at": Bson::Null, "available_at": { "$gt": now() } })
            .await?;
        let reserved = self
            .jobs
            .count_documents(doc! { "queue": queue, "reserved_at": { "$gt": at(LEASE, false) } })
            .await?;
        let oldest = self
            .jobs
            .find_one(available(queue))
            .sort(doc! { "created_at": 1 })
            .await?
            .and_then(|job| job.get_datetime("created_at").ok().copied())
            .map(bson_to_timestamp)
            .transpose()?;
        Ok(Some(QueueSizes {
            pending,
            delayed,
            reserved,
            oldest_pending: oldest,
            ..QueueSizes::default()
        }))
    }
}

/// A job a worker reserved from a [`MongoQueue`].
#[derive(Debug)]
pub struct MongoJob {
    connection: String,
    id: ObjectId,
    queue: String,
    payload: String,
    attempts: u32,
    jobs: Collection<BsonDocument>,
    failed: Option<Collection<BsonDocument>>,
}

impl MongoJob {
    /// The job's `_id`.
    #[must_use]
    pub const fn id(&self) -> ObjectId {
        self.id
    }

    /// Matches this reservation only, so a worker whose lease lapsed affects nothing.
    fn reservation(&self) -> BsonDocument {
        doc! { "_id": self.id, "attempts": i64::from(self.attempts) }
    }
}

const fn held_if(held: bool) -> Reservation {
    if held {
        Reservation::Held
    } else {
        Reservation::Lost
    }
}

impl ReservedJob for MongoJob {
    fn queue(&self) -> &str {
        &self.queue
    }

    fn payload(&self) -> &str {
        &self.payload
    }

    fn attempts(&self) -> u32 {
        self.attempts
    }

    async fn renew(&self) -> Result<Reservation> {
        let mut filter = self.reservation();
        filter.insert("reserved_at", doc! { "$ne": Bson::Null });
        let updated = self
            .jobs
            .update_one(filter, doc! { "$set": { "reserved_at": now() } })
            .await?;
        Ok(held_if(updated.matched_count == 1))
    }

    async fn delete(&self) -> Result<Reservation> {
        Ok(held_if(
            self.jobs
                .delete_one(self.reservation())
                .await?
                .deleted_count
                == 1,
        ))
    }

    async fn release(&self, delay: Duration) -> Result<Reservation> {
        let updated = self
            .jobs
            .update_one(
                self.reservation(),
                doc! { "$set": { "reserved_at": Bson::Null, "available_at": at(delay, true) } },
            )
            .await?;
        Ok(held_if(updated.matched_count == 1))
    }

    async fn fail(&self, error: &laravel::Error) -> Result<Failed> {
        let Some(failed) = &self.failed else {
            return Ok(match self.delete().await? {
                Reservation::Held => Failed::Removed,
                Reservation::Lost => Failed::Lost,
            });
        };
        if self.delete().await? == Reservation::Lost {
            return Ok(Failed::Lost);
        }
        let exception = error
            .chain()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\ncaused by: ");
        failed
            .insert_one(doc! {
                "connection": &self.connection,
                "queue": &self.queue,
                "payload": &self.payload,
                "exception": exception,
                "jobs_collection": self.jobs.name(),
                "failed_at": now(),
            })
            .await?;
        Ok(Failed::Kept)
    }
}

/// A failed job kept in the failed jobs collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedJob {
    /// The failed job's `_id`.
    pub id: ObjectId,
    /// The queue connection.
    pub connection: String,
    /// The queue.
    pub queue: String,
    /// The job's payload.
    pub payload: String,
    /// The error, with its causes.
    pub exception: String,
    /// When the job failed.
    pub failed_at: jiff::Timestamp,
    jobs_collection: String,
}

impl FailedJob {
    fn from_document(document: &BsonDocument) -> Result<Self> {
        Ok(Self {
            id: document.get_object_id("_id")?,
            connection: document.get_str("connection")?.to_owned(),
            queue: document.get_str("queue")?.to_owned(),
            payload: document.get_str("payload")?.to_owned(),
            exception: document.get_str("exception").unwrap_or_default().to_owned(),
            failed_at: bson_to_timestamp(*document.get_datetime("failed_at")?)?,
            jobs_collection: document
                .get_str("jobs_collection")
                .unwrap_or("jobs")
                .to_owned(),
        })
    }

    /// The job's class name, from its payload, for listings.
    #[must_use]
    pub fn name(&self) -> String {
        serde_json::from_str::<serde_json::Value>(&self.payload)
            .ok()
            .and_then(|payload| {
                ["displayName", "job", "name"].iter().find_map(|key| {
                    payload
                        .get(*key)
                        .and_then(|value| value.as_str())
                        .map(str::to_owned)
                })
            })
            .unwrap_or_else(|| "job".to_owned())
    }
}

/// The failed jobs a `mongodb` queue connection kept.
#[derive(Debug, Clone)]
pub struct FailedJobs {
    failed: Collection<BsonDocument>,
    database: mongodb::Database,
}

impl FailedJobs {
    /// The failed jobs in `collection` on the named MongoDB connection.
    ///
    /// # Errors
    ///
    /// Fails when the connection isn't configured.
    pub fn new(manager: &MongoManager, connection: Option<&str>, collection: &str) -> Result<Self> {
        let connection = manager.connection(connection)?;
        Ok(Self {
            failed: connection.collection(collection),
            database: connection.database().clone(),
        })
    }

    /// Every failed job, newest first.
    ///
    /// # Errors
    ///
    /// Fails when the collection can't be read.
    pub async fn all(&self) -> Result<Vec<FailedJob>> {
        let documents: Vec<BsonDocument> = self
            .failed
            .find(doc! {})
            .sort(doc! { "failed_at": -1 })
            .await?
            .try_collect()
            .await?;
        documents.iter().map(FailedJob::from_document).collect()
    }

    /// Push failed jobs back onto their queues and remove them from the failed jobs, returning how
    /// many were retried. `None` retries every failed job.
    ///
    /// # Errors
    ///
    /// Fails when the collections can't be written.
    pub async fn retry(&self, ids: Option<&[ObjectId]>) -> Result<u64> {
        let filter = match ids {
            Some(ids) => doc! { "_id": { "$in": ids } },
            None => doc! {},
        };
        let documents: Vec<BsonDocument> = self.failed.find(filter).await?.try_collect().await?;
        let mut retried = 0;
        for document in &documents {
            let failed = FailedJob::from_document(document)?;
            self.database
                .collection::<BsonDocument>(&failed.jobs_collection)
                .insert_one(job(&failed.queue, failed.payload.clone(), Duration::ZERO))
                .await?;
            self.failed.delete_one(doc! { "_id": failed.id }).await?;
            retried += 1;
        }
        Ok(retried)
    }

    /// Remove one failed job, returning whether it existed.
    ///
    /// # Errors
    ///
    /// Fails when the collection can't be written.
    pub async fn forget(&self, id: ObjectId) -> Result<bool> {
        Ok(self
            .failed
            .delete_one(doc! { "_id": id })
            .await?
            .deleted_count
            == 1)
    }

    /// Remove every failed job, returning how many there were.
    ///
    /// # Errors
    ///
    /// Fails when the collection can't be written.
    pub async fn flush(&self) -> Result<u64> {
        Ok(self.failed.delete_many(doc! {}).await?.deleted_count)
    }
}
