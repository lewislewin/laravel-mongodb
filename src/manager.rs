//! Named connections to MongoDB deployments.

use std::collections::BTreeMap;
use std::sync::Arc;

use bson::Document as BsonDocument;
use mongodb::{Client, ClientSession, Collection, Database};

use crate::config::MongoConfig;
use crate::error::Result;

/// The application's MongoDB connections, built from [`MongoConfig`] and shared through the
/// container. Take it as a handler argument with `Inject<MongoManager>`, or call
/// [`connection`] inside the application.
///
/// The driver connects lazily and pools connections, so building the manager doesn't contact the
/// deployments.
#[derive(Debug, Clone)]
pub struct MongoManager {
    connections: Arc<BTreeMap<String, Connection>>,
}

impl MongoManager {
    /// Build a client for every configured connection.
    ///
    /// # Errors
    ///
    /// Fails when a connection's URI doesn't parse.
    pub async fn new(config: &MongoConfig) -> Result<Self> {
        let mut connections = BTreeMap::new();
        for (name, connection) in config.all_connections() {
            let mut options = mongodb::options::ClientOptions::parse(&connection.uri).await?;
            if options.app_name.is_none() {
                options.app_name = Some("laravel-mongodb".to_owned());
            }
            let client = Client::with_options(options)?;
            let database = client.database(&connection.database);
            connections.insert(
                name.clone(),
                Connection {
                    name,
                    client,
                    database,
                },
            );
        }

        Ok(Self {
            connections: Arc::new(connections),
        })
    }

    /// The named connection, or the `default` connection for `None`.
    ///
    /// # Errors
    ///
    /// Fails when no connection has the name.
    pub fn connection(&self, name: Option<&str>) -> Result<&Connection> {
        let name = name.unwrap_or("default");
        self.connections.get(name).ok_or_else(|| {
            laravel::Error::msg(format!("MongoDB connection `{name}` isn't configured"))
        })
    }

    /// Every connection, by name.
    pub fn connections(&self) -> impl Iterator<Item = &Connection> {
        self.connections.values()
    }
}

/// One connection: a client and the database documents use.
#[derive(Debug, Clone)]
pub struct Connection {
    name: String,
    client: Client,
    database: Database,
}

impl Connection {
    /// The connection's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The driver's client, for anything this crate doesn't wrap.
    #[must_use]
    pub const fn client(&self) -> &Client {
        &self.client
    }

    /// The connection's database.
    #[must_use]
    pub const fn database(&self) -> &Database {
        &self.database
    }

    /// A collection of raw BSON documents.
    #[must_use]
    pub fn collection(&self, name: &str) -> Collection<BsonDocument> {
        self.database.collection(name)
    }

    /// Start a client session, for transactions and causally consistent reads.
    ///
    /// # Errors
    ///
    /// Fails when the deployment can't be reached.
    pub async fn start_session(&self) -> Result<ClientSession> {
        Ok(self.client.start_session().await?)
    }

    /// Check that the deployment answers, returning the server's round trip in milliseconds.
    ///
    /// # Errors
    ///
    /// Fails when the deployment can't be reached.
    pub async fn ping(&self) -> Result<u128> {
        let started = std::time::Instant::now();
        self.database.run_command(bson::doc! { "ping": 1 }).await?;
        Ok(started.elapsed().as_millis())
    }
}

/// The named connection of the running application, or `default` for `None`.
///
/// # Errors
///
/// Fails outside an application, or when no connection has the name.
pub async fn connection(name: Option<&str>) -> Result<Connection> {
    let manager = laravel::resolve::<MongoManager>().await?;
    manager.connection(name).cloned()
}
