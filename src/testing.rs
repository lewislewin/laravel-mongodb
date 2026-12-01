//! Helpers for tests that use MongoDB.
//!
//! Each test gets a database of its own on a test deployment, named so no other test (or test
//! process) uses it, and drops it afterwards:
//!
//! ```no_run
//! use laravel_mongodb::testing;
//!
//! # async fn example() -> laravel::Result<()> {
//! let Some(builder) = testing::use_test_database(app::configure()) else {
//!     return Ok(()); // MONGODB_TEST_URI isn't set: skip.
//! };
//! let app = builder.create();
//!
//! testing::run(&app, async || {
//!     // Create documents and query them, as the application would.
//!     Ok(())
//! })
//! .await
//! # }
//! # mod app { pub fn configure() -> laravel::foundation::ApplicationBuilder { laravel::Application::configure() } }
//! ```
//!
//! Start a deployment with the crate's `docker-compose.yml`, or point `MONGODB_TEST_URI` at any
//! deployment the tests may create and drop databases on.

use std::sync::atomic::{AtomicU32, Ordering};

use laravel::Application;
use laravel::foundation::ApplicationBuilder;

use bson::Document as BsonDocument;

use crate::error::Result;

/// The variable that names the test deployment.
pub const TEST_URI: &str = "MONGODB_TEST_URI";

/// The test deployment's connection string, from `MONGODB_TEST_URI`, or `None` when it's unset or
/// empty and MongoDB tests should skip themselves.
#[must_use]
pub fn test_uri() -> Option<String> {
    std::env::var(TEST_URI).ok().filter(|uri| !uri.is_empty())
}

/// A database name no other test uses: unique within the process, and prefixed with the process
/// id so test processes running at once don't share one.
#[must_use]
pub fn unique_database_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        "laravel_mongodb_test_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Point an application's default connection at a fresh database on the test deployment, or
/// `None` when `MONGODB_TEST_URI` isn't set.
///
/// It sets `MONGODB_URI` and `MONGODB_DATABASE`, so the application still registers
/// [`MongoServiceProvider`](crate::MongoServiceProvider) itself.
#[must_use]
pub fn use_test_database(builder: ApplicationBuilder) -> Option<ApplicationBuilder> {
    let uri = test_uri()?;
    Some(
        builder
            .with_env("MONGODB_URI", uri)
            .with_env("MONGODB_DATABASE", unique_database_name()),
    )
}

/// Run `test` in the application's scope, then drop the default connection's database, whether
/// the test passed or not.
///
/// # Errors
///
/// The test's own error, or a failure to drop the database.
pub async fn run<T>(
    app: &Application,
    test: impl AsyncFnOnce() -> laravel::Result<T>,
) -> laravel::Result<T> {
    let result = app.scope(test).await;
    app.scope(async || drop_database(None).await).await?;
    result
}

/// Skip the rest of a test, returning `Ok(())`, when `MONGODB_TEST_URI` isn't set.
#[macro_export]
macro_rules! require_mongo {
    () => {
        if $crate::testing::test_uri().is_none() {
            eprintln!("skipped: set MONGODB_TEST_URI to run MongoDB tests");
            return Ok(());
        }
    };
}

/// Insert documents into a collection of the default connection exactly as given, for a test's
/// data. Unlike `create()`, nothing is converted or filled in, so a test can store what another
/// application wrote: numbers as strings, missing fields, soft deleted documents.
///
/// ```no_run
/// use bson::doc;
/// use laravel_mongodb::testing;
///
/// # async fn example() -> laravel::Result<()> {
/// testing::insert("posts", [doc! { "title": "Hello", "views": "12" }]).await?;
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Fails outside an application, or when the documents can't be inserted.
pub async fn insert(
    collection: &str,
    documents: impl IntoIterator<Item = BsonDocument>,
) -> Result<()> {
    let documents: Vec<BsonDocument> = documents.into_iter().collect();
    if documents.is_empty() {
        return Ok(());
    }
    crate::manager::connection(None)
        .await?
        .collection(collection)
        .insert_many(documents)
        .await?;
    Ok(())
}

/// Drop the named connection's database, or `default`'s for `None`, as a test's cleanup.
///
/// # Errors
///
/// Fails outside an application, or when the database can't be dropped.
pub async fn drop_database(connection: Option<&str>) -> Result<()> {
    crate::manager::connection(connection)
        .await?
        .database()
        .drop()
        .await?;
    Ok(())
}
