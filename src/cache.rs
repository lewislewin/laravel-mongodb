//! The `mongodb` cache store.
//!
//! Select it with `CACHE_STORE=mongodb`. Values live in the `cache` collection (or
//! `MONGODB_CACHE_COLLECTION`) and locks in `{collection}_locks`. Every operation is a single
//! atomic MongoDB command, so the store supports `add`, `increment`, locks, and the compare and
//! swap that rate limiting needs. `mongo:indexes` adds TTL indexes so MongoDB removes expired
//! entries itself.

use std::time::Duration;

use bson::{Bson, Document as BsonDocument, doc};
use futures_util::TryStreamExt;
use laravel::cache::Store;
use mongodb::Collection;
use mongodb::error::{ErrorKind, WriteFailure};
use mongodb::options::ReturnDocument;

use crate::error::Result;
use crate::manager::MongoManager;
use crate::value::timestamp_to_bson;

/// The settings of a `mongodb` cache store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MongoCacheSettings {
    /// The connection, or `None` for `default`.
    pub connection: Option<String>,
    /// The collection values are stored in. Locks go in `{collection}_locks`.
    pub collection: String,
}

/// A cache store backed by a MongoDB collection.
#[derive(Debug, Clone)]
pub struct MongoStore {
    values: Collection<BsonDocument>,
    locks: Collection<BsonDocument>,
}

impl MongoStore {
    /// A store for `settings` on `manager`'s connections.
    ///
    /// # Errors
    ///
    /// Fails when the connection isn't configured.
    pub fn new(manager: &MongoManager, settings: &MongoCacheSettings) -> Result<Self> {
        let connection = manager.connection(settings.connection.as_deref())?;
        Ok(Self {
            values: connection.collection(&settings.collection),
            locks: connection.collection(&format!("{}_locks", settings.collection)),
        })
    }
}

fn now() -> Bson {
    Bson::DateTime(timestamp_to_bson(laravel::now().timestamp()))
}

/// When a value stored now for `ttl` expires, or null for a value that's kept forever.
fn expiry(ttl: Duration) -> Bson {
    let now = laravel::now().timestamp();
    let Ok(span) = jiff::SignedDuration::try_from(ttl) else {
        return Bson::Null;
    };
    match now.checked_add(span) {
        Ok(at) if ttl != Duration::MAX => Bson::DateTime(timestamp_to_bson(at)),
        _ => Bson::Null,
    }
}

fn live() -> BsonDocument {
    doc! { "$or": [ { "expires_at": Bson::Null }, { "expires_at": { "$gt": now() } } ] }
}

fn expired() -> BsonDocument {
    doc! { "expires_at": { "$lte": now() } }
}

/// Integers are stored as BSON integers so `increment` can use `$inc`; everything else as a
/// string. A string such as `007` that wouldn't read back the same stays a string.
fn stored(value: &str) -> Bson {
    match value.parse::<i64>() {
        Ok(number) if number.to_string() == value => Bson::Int64(number),
        _ => Bson::String(value.to_owned()),
    }
}

fn read(value: Option<&Bson>) -> Option<String> {
    match value? {
        Bson::String(text) => Some(text.clone()),
        Bson::Int64(number) => Some(number.to_string()),
        Bson::Int32(number) => Some(number.to_string()),
        Bson::Double(number) => Some(number.to_string()),
        _ => None,
    }
}

fn is_duplicate_key(error: &mongodb::error::Error) -> bool {
    match error.kind.as_ref() {
        ErrorKind::Write(WriteFailure::WriteError(failure)) => failure.code == 11000,
        ErrorKind::Command(failure) => failure.code == 11000,
        _ => false,
    }
}

impl MongoStore {
    /// Write `set` to `_id: key` only when it's missing or expired, and say whether it was written.
    async fn insert_unless_live(
        collection: &Collection<BsonDocument>,
        key: &str,
        set: BsonDocument,
    ) -> Result<bool> {
        let mut filter = expired();
        filter.insert("_id", key);
        match collection
            .update_one(filter, doc! { "$set": set })
            .upsert(true)
            .await
        {
            Ok(_) => Ok(true),
            Err(error) if is_duplicate_key(&error) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

impl Store for MongoStore {
    async fn get(&self, key: &str) -> Result<Option<String>> {
        let mut filter = live();
        filter.insert("_id", key);
        let found = self.values.find_one(filter).await?;
        Ok(found.and_then(|document| read(document.get("value"))))
    }

    async fn put(&self, key: &str, value: String, ttl: Duration) -> Result<()> {
        self.values
            .replace_one(
                doc! { "_id": key },
                doc! { "_id": key, "value": stored(&value), "expires_at": expiry(ttl) },
            )
            .upsert(true)
            .await?;
        Ok(())
    }

    async fn add(&self, key: &str, value: String, ttl: Duration) -> Result<bool> {
        Self::insert_unless_live(
            &self.values,
            key,
            doc! { "value": stored(&value), "expires_at": expiry(ttl) },
        )
        .await
    }

    async fn increment(&self, key: &str, by: i64) -> Result<Option<i64>> {
        let mut filter = live();
        filter.insert("_id", key);
        let mut numeric = filter.clone();
        numeric.insert("value", doc! { "$type": ["long", "int"] });
        let updated = self
            .values
            .find_one_and_update(numeric, doc! { "$inc": { "value": by } })
            .return_document(ReturnDocument::After)
            .await;
        match updated {
            Ok(Some(document)) => match document.get("value") {
                Some(Bson::Int64(value)) => Ok(Some(*value)),
                Some(Bson::Int32(value)) => Ok(Some(i64::from(*value))),
                _ => Err(laravel::Error::msg(format!(
                    "the cached value of `{key}` isn't an integer"
                ))),
            },
            Ok(None) => {
                if self.values.find_one(filter).await?.is_some() {
                    return Err(laravel::Error::msg(format!(
                        "the cached value of `{key}` isn't an integer"
                    )));
                }
                Ok(None)
            }
            Err(error) => Err(laravel::Error::msg(format!(
                "incrementing `{key}` failed: {error}"
            ))),
        }
    }

    async fn forget(&self, key: &str) -> Result<bool> {
        let removed = self.values.find_one_and_delete(doc! { "_id": key }).await?;
        Ok(
            removed.is_some_and(|document| match document.get("expires_at") {
                Some(Bson::DateTime(at)) => *at > timestamp_to_bson(laravel::now().timestamp()),
                _ => true,
            }),
        )
    }

    async fn flush(&self) -> Result<()> {
        self.values.delete_many(doc! {}).await?;
        Ok(())
    }

    async fn compare_and_swap(
        &self,
        key: &str,
        current: Option<&str>,
        new: String,
        ttl: Duration,
    ) -> Result<bool> {
        let Some(current) = current else {
            return self.add(key, new, ttl).await;
        };
        let mut filter = live();
        filter.insert("_id", key);
        filter.insert("value", stored(current));
        let updated = self
            .values
            .update_one(
                filter,
                doc! { "$set": { "value": stored(&new), "expires_at": expiry(ttl) } },
            )
            .await?;
        Ok(updated.matched_count == 1)
    }

    async fn touch(&self, key: &str, ttl: Duration) -> Result<bool> {
        let mut filter = live();
        filter.insert("_id", key);
        let updated = self
            .values
            .update_one(filter, doc! { "$set": { "expires_at": expiry(ttl) } })
            .await?;
        Ok(updated.matched_count == 1)
    }

    async fn many(&self, keys: &[String]) -> Result<Vec<Option<String>>> {
        let mut filter = live();
        filter.insert("_id", doc! { "$in": keys });
        let found: Vec<BsonDocument> = self.values.find(filter).await?.try_collect().await?;
        Ok(keys
            .iter()
            .map(|key| {
                found
                    .iter()
                    .find(|document| document.get_str("_id").is_ok_and(|id| id == key))
                    .and_then(|document| read(document.get("value")))
            })
            .collect())
    }

    /// Delete expired values and locks now. Without `mongo:indexes`' TTL indexes, nothing else
    /// removes them, so this is how the store prunes itself.
    async fn prune(&self) -> Result<bool> {
        self.values.delete_many(expired()).await?;
        self.locks.delete_many(expired()).await?;
        Ok(true)
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> Result<bool> {
        Self::insert_unless_live(
            &self.locks,
            name,
            doc! { "owner": owner, "expires_at": expiry(ttl) },
        )
        .await
    }

    async fn release_lock(&self, name: &str, owner: &str) -> Result<bool> {
        let mut filter = live();
        filter.insert("_id", name);
        filter.insert("owner", owner);
        Ok(self.locks.delete_one(filter).await?.deleted_count == 1)
    }

    async fn force_release_lock(&self, name: &str) -> Result<()> {
        self.locks.delete_one(doc! { "_id": name }).await?;
        Ok(())
    }

    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Duration) -> Result<bool> {
        let mut filter = live();
        filter.insert("_id", name);
        filter.insert("owner", owner);
        let updated = self
            .locks
            .update_one(filter, doc! { "$set": { "expires_at": expiry(ttl) } })
            .await?;
        Ok(updated.matched_count == 1)
    }

    async fn lock_owner(&self, name: &str) -> Result<Option<String>> {
        let mut filter = live();
        filter.insert("_id", name);
        let found = self.locks.find_one(filter).await?;
        Ok(found.and_then(|document| document.get_str("owner").ok().map(str::to_owned)))
    }
}
