//! Index definitions, and syncing them with `mongo:indexes`.
//!
//! Declare indexes on a document's fields with `#[index]` and `#[unique]`, or across fields with
//! `#[document(index("author_id", "-created_at"))]`. `#[document]` registers every document type,
//! so `mongo:indexes` creates the indexes of each one, along with the indexes the cache, session,
//! and queue drivers need.

use std::time::Duration;

use bson::{Document as BsonDocument, doc};
use mongodb::IndexModel;
use mongodb::options::IndexOptions;

use crate::config::MongoConfig;
use crate::error::Result;
use crate::manager::MongoManager;

/// An index on one or more fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexSpec {
    /// The fields, with `1` for ascending and `-1` for descending.
    pub keys: &'static [(&'static str, i32)],
    /// Whether two documents may not have the same values.
    pub unique: bool,
    /// Whether documents without the fields are left out of the index.
    pub sparse: bool,
    /// Delete documents this many seconds after the date in the (single) field.
    pub expire_after_seconds: Option<u64>,
}

impl IndexSpec {
    /// The driver's model of the index.
    #[must_use]
    pub fn to_model(&self) -> IndexModel {
        let mut keys = BsonDocument::new();
        for (field, direction) in self.keys {
            keys.insert(*field, *direction);
        }
        let options = IndexOptions::builder()
            .unique(self.unique.then_some(true))
            .sparse(self.sparse.then_some(true))
            .expire_after(self.expire_after_seconds.map(Duration::from_secs))
            .build();
        IndexModel::builder().keys(keys).options(options).build()
    }
}

/// A document type that `#[document]` registered, for `mongo:indexes`.
#[derive(Debug)]
pub struct Registration {
    /// The document's Rust type name.
    pub type_name: &'static str,
    /// The collection.
    pub collection: &'static str,
    /// The connection, or `None` for `default`.
    pub connection: Option<&'static str>,
    /// The indexes.
    pub indexes: &'static [IndexSpec],
}

inventory::collect!(Registration);

/// Every registered document type, sorted by collection.
pub fn registrations() -> Vec<&'static Registration> {
    let mut registrations: Vec<_> = inventory::iter::<Registration>.into_iter().collect();
    registrations.sort_by_key(|registration| (registration.connection, registration.collection));
    registrations
}

/// One collection's indexes, as `sync` reports them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Synced {
    /// The connection.
    pub connection: String,
    /// The collection.
    pub collection: String,
    /// The names of the indexes created or confirmed.
    pub indexes: Vec<String>,
}

fn driver_indexes(config: &MongoConfig, sessions: &str) -> Vec<(String, Vec<IndexModel>)> {
    let ttl = |field: &str| {
        IndexModel::builder()
            .keys(doc! { field: 1 })
            .options(IndexOptions::builder().expire_after(Duration::ZERO).build())
            .build()
    };
    let mut indexes = vec![
        (config.cache_collection.clone(), vec![ttl("expires_at")]),
        (
            format!("{}_locks", config.cache_collection),
            vec![ttl("expires_at")],
        ),
        (
            sessions.to_owned(),
            vec![
                IndexModel::builder()
                    .keys(doc! { "last_activity": 1 })
                    .build(),
                IndexModel::builder().keys(doc! { "user_id": 1 }).build(),
            ],
        ),
        (
            config.queue_collection.clone(),
            vec![
                IndexModel::builder()
                    .keys(doc! { "queue": 1, "reserved_at": 1, "available_at": 1 })
                    .build(),
            ],
        ),
    ];
    if !config.failed_jobs_collection.is_empty() {
        indexes.push((
            config.failed_jobs_collection.clone(),
            vec![IndexModel::builder().keys(doc! { "failed_at": -1 }).build()],
        ));
    }
    indexes
}

/// Create every registered document's indexes, and, with `drivers`, the indexes of the cache,
/// session, and queue collections on the `default` connection. Indexes that already exist are left
/// alone, so syncing is safe to repeat.
///
/// # Errors
///
/// Fails when an index can't be created, such as a unique index over duplicate values.
pub async fn sync(
    manager: &MongoManager,
    config: &MongoConfig,
    sessions: &str,
    drivers: bool,
) -> Result<Vec<Synced>> {
    let mut synced = Vec::new();
    for registration in registrations() {
        if registration.indexes.is_empty() {
            continue;
        }
        let connection = manager.connection(registration.connection)?;
        let models: Vec<_> = registration
            .indexes
            .iter()
            .map(IndexSpec::to_model)
            .collect();
        let created = connection
            .collection(registration.collection)
            .create_indexes(models)
            .await?;
        synced.push(Synced {
            connection: connection.name().to_owned(),
            collection: registration.collection.to_owned(),
            indexes: created.index_names,
        });
    }
    if drivers {
        let connection = manager.connection(None)?;
        for (collection, models) in driver_indexes(config, sessions) {
            let created = connection
                .collection(&collection)
                .create_indexes(models)
                .await?;
            synced.push(Synced {
                connection: connection.name().to_owned(),
                collection,
                indexes: created.index_names,
            });
        }
    }
    Ok(synced)
}
