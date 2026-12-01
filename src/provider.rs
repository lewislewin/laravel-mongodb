//! The service provider.

use laravel::config::cache::StoreConfig;
use laravel::config::queue::{ConnectionConfig, FailedJobs};
use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;

use crate::cache::{MongoCacheSettings, MongoStore};
use crate::commands::{
    mongo_failed, mongo_flush, mongo_forget, mongo_indexes, mongo_ping, mongo_retry,
};
use crate::config::MongoConfig;
use crate::manager::MongoManager;
use crate::queue::{MongoQueue, MongoQueueSettings};
use crate::session::MongoSessionStore;

/// Registers MongoDB with an application:
///
/// ```no_run
/// laravel::Application::configure().with_providers(|providers| {
///     providers.add(laravel_mongodb::MongoServiceProvider);
/// });
/// ```
///
/// The provider:
///
/// - reads [`MongoConfig`] from the environment and shares a [`MongoManager`];
/// - adds a `mongodb` cache store (`CACHE_STORE=mongodb`), session driver
///   (`SESSION_DRIVER=mongodb`), and queue connection (`QUEUE_CONNECTION=mongodb`);
/// - adds the `mongo:ping`, `mongo:indexes`, `mongo:failed`, `mongo:retry`, `mongo:forget`, and
///   `mongo:flush` commands.
///
/// When no SQL database is configured (neither `DATABASE_URL` nor `DB_CONNECTION` is set), the
/// provider sets `config.queue.failed` to `FailedJobs::Discard`, since Laravel's failed jobs table
/// needs SQL. The `mongodb` queue connection keeps its own failed jobs either way.
///
/// To configure the cache store or queue connection differently, or add more of them, call
/// `config.cache.add_store` or `config.queue.add_connection` in a config file with
/// `StoreConfig::custom("mongodb")` or `ConnectionConfig::custom("mongodb")`, and
/// [`MongoCacheSettings`] or [`MongoQueueSettings`] as their settings.
#[derive(Debug, Clone, Copy, Default)]
pub struct MongoServiceProvider;

impl ServiceProvider for MongoServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        let mongo = MongoConfig::from_env(env);
        if !config.cache.stores.contains_key("mongodb") {
            config.cache.add_store(
                "mongodb",
                StoreConfig::custom("mongodb").settings(MongoCacheSettings {
                    connection: None,
                    collection: mongo.cache_collection.clone(),
                }),
            );
        }
        if !config.queue.connections.contains_key("mongodb") {
            config.queue.add_connection(
                "mongodb",
                ConnectionConfig::custom("mongodb")
                    .queue(mongo.queue.clone())
                    .settings(MongoQueueSettings {
                        connection: None,
                        collection: mongo.queue_collection.clone(),
                        failed_collection: Some(mongo.failed_jobs_collection.clone()),
                    }),
            );
        }
        // Without a SQL database, Laravel's failed jobs table can't exist, and the worker refuses to
        // start. The `mongodb` connection keeps its own failures, so discard the application-level
        // store instead. An application that also uses SQL keeps Laravel's table...
        let sql_configured = env.get::<String>("DATABASE_URL").is_some()
            || env.get::<String>("DB_CONNECTION").is_some();
        if !sql_configured && !mongo.failed_jobs_collection.is_empty() {
            config.queue.failed = FailedJobs::Discard;
        }
        config.set(mongo);
    }

    fn register(&self, app: &mut Registrar) {
        app.singleton(|app| async move {
            MongoManager::new(app.config().section::<MongoConfig>()).await
        });

        app.cache().extend("mongodb", |app, definition| async move {
            let settings = definition.settings::<MongoCacheSettings>()?.clone();
            let manager = app.resolve::<MongoManager>().await?;
            MongoStore::new(&manager, &settings)
        });

        app.sessions().extend("mongodb", |app| async move {
            let manager = app.resolve::<MongoManager>().await?;
            let table = app.config().session.table.clone();
            Ok(MongoSessionStore::new(
                manager.connection(None)?.collection(&table),
            ))
        });

        app.queue().extend("mongodb", |app, definition| async move {
            let settings = definition.settings::<MongoQueueSettings>()?.clone();
            let manager = app.resolve::<MongoManager>().await?;
            MongoQueue::new(&manager, definition.name(), &settings)
        });

        app.commands()
            .add::<mongo_ping>()
            .add::<mongo_indexes>()
            .add::<mongo_failed>()
            .add::<mongo_retry>()
            .add::<mongo_forget>()
            .add::<mongo_flush>();
    }
}
