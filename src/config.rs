//! The `MongoConfig` section, read from the environment.

use std::collections::BTreeMap;

use laravel::config::Section;

/// MongoDB's configuration.
///
/// | Variable | Setting | Default |
/// | --- | --- | --- |
/// | `MONGODB_URI` | `uri` of the `default` connection | `mongodb://127.0.0.1:27017` |
/// | `MONGODB_DATABASE` | `database` of the `default` connection | `laravel` |
/// | `MONGODB_CACHE_COLLECTION` | `cache_collection` | `cache` |
/// | `MONGODB_QUEUE_COLLECTION` | `queue_collection` | `jobs` |
/// | `MONGODB_FAILED_JOBS_COLLECTION` | `failed_jobs_collection` | `failed_jobs` |
/// | `MONGODB_QUEUE` | `queue` | `default` |
///
/// The session driver stores sessions in the collection that `config.session.table` names
/// (`SESSION_TABLE`, `sessions` by default).
///
/// Add more connections in a config file and pick one per document with
/// `#[document(connection = "analytics")]`:
///
/// ```no_run
/// use laravel_mongodb::{MongoConfig, MongoConnection};
///
/// laravel::Application::configure().with_config(|config, _| {
///     config.section_mut::<MongoConfig>().add_connection(
///         "analytics",
///         MongoConnection::new("mongodb://analytics.internal:27017", "events"),
///     );
/// });
/// ```
#[derive(Debug, Clone, PartialEq, Section)]
pub struct MongoConfig {
    /// The default connection's URI.
    #[env("MONGODB_URI", "MONGO_URI", default = "mongodb://127.0.0.1:27017")]
    pub uri: String,
    /// The default connection's database.
    #[env("MONGODB_DATABASE", "MONGO_DATABASE", default = "laravel")]
    pub database: String,
    /// The collection the `mongodb` cache store keeps values in. Locks go in `{cache_collection}_locks`.
    #[env("MONGODB_CACHE_COLLECTION", default = "cache")]
    pub cache_collection: String,
    /// The collection the `mongodb` queue connection keeps jobs in.
    #[env("MONGODB_QUEUE_COLLECTION", default = "jobs")]
    pub queue_collection: String,
    /// The collection failed jobs of the `mongodb` queue connection are kept in, or empty to hand
    /// failures to the application's own failed jobs store.
    #[env("MONGODB_FAILED_JOBS_COLLECTION", default = "failed_jobs")]
    pub failed_jobs_collection: String,
    /// The queue that jobs on the `mongodb` connection join when they don't name one.
    #[env("MONGODB_QUEUE", default = "default")]
    pub queue: String,
    /// Connections besides `default`.
    #[section(default = BTreeMap::new())]
    pub connections: BTreeMap<String, MongoConnection>,
}

impl MongoConfig {
    /// Add a named connection, replacing any connection with the same name.
    pub fn add_connection(
        &mut self,
        name: impl Into<String>,
        connection: MongoConnection,
    ) -> &mut Self {
        self.connections.insert(name.into(), connection);
        self
    }

    /// Every connection, including `default`.
    #[must_use]
    pub fn all_connections(&self) -> BTreeMap<String, MongoConnection> {
        let mut connections = self.connections.clone();
        connections
            .entry("default".to_owned())
            .or_insert_with(|| MongoConnection::new(self.uri.clone(), self.database.clone()));
        connections
    }
}

/// A named MongoDB connection: a deployment and the database documents use on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MongoConnection {
    /// The connection string, such as `mongodb://user:secret@db.internal:27017/?replicaSet=rs0`.
    pub uri: String,
    /// The database that documents on this connection use.
    pub database: String,
}

impl MongoConnection {
    /// A connection to `database` on the deployment at `uri`.
    pub fn new(uri: impl Into<String>, database: impl Into<String>) -> Self {
        Self {
            uri: uri.into(),
            database: database.into(),
        }
    }
}
