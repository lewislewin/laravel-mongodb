//! The `mongo:*` console commands.

use bson::oid::ObjectId;
use laravel::Application;
use laravel::config::Section;
use laravel::console::{Console, command};
use laravel::container::Inject;

use crate::config::MongoConfig;
use crate::manager::MongoManager;
use crate::queue::FailedJobs;

/// Check that every MongoDB connection answers.
#[command("mongo:ping")]
pub(crate) async fn mongo_ping(
    console: &mut Console,
    manager: Inject<MongoManager>,
) -> laravel::Result<u8> {
    let mut failed = false;
    let mut rows = Vec::new();
    for connection in manager.connections() {
        let status = match connection.ping().await {
            Ok(millis) => format!("OK ({millis} ms)"),
            Err(error) => {
                failed = true;
                format!("FAILED: {error}")
            }
        };
        rows.push([
            connection.name().to_owned(),
            connection.database().name().to_owned(),
            status,
        ]);
    }
    console.table(["Connection", "Database", "Status"], rows);
    Ok(u8::from(failed))
}

/// Create the indexes that documents declare, and those the cache, session, and queue drivers use.
#[command("mongo:indexes")]
pub(crate) async fn mongo_indexes(
    /// Only create the documents' indexes, not the drivers'.
    #[arg(long)]
    documents_only: bool,
    console: &mut Console,
    app: &Application,
    manager: Inject<MongoManager>,
    config: Section<MongoConfig>,
) -> laravel::Result<()> {
    let sessions = app.config().session.table.clone();
    let synced = crate::indexes::sync(&manager, &config, &sessions, !documents_only).await?;
    if synced.is_empty() {
        console.info("No documents declare indexes.");
        return Ok(());
    }
    let rows = synced.into_iter().map(|synced| {
        [
            synced.connection,
            synced.collection,
            synced.indexes.join(", "),
        ]
    });
    console.table(["Connection", "Collection", "Indexes"], rows);
    console.success("Indexes are in place.");
    Ok(())
}

fn failed_jobs(manager: &MongoManager, config: &MongoConfig) -> laravel::Result<FailedJobs> {
    if config.failed_jobs_collection.is_empty() {
        return Err(laravel::Error::msg(
            "MONGODB_FAILED_JOBS_COLLECTION is empty, so failed jobs go to the application's own store",
        ));
    }
    FailedJobs::new(manager, None, &config.failed_jobs_collection)
}

/// List the failed jobs of `mongodb` queue connections.
#[command("mongo:failed")]
pub(crate) async fn mongo_failed(
    console: &mut Console,
    manager: Inject<MongoManager>,
    config: Section<MongoConfig>,
) -> laravel::Result<()> {
    let jobs = failed_jobs(&manager, &config)?.all().await?;
    if jobs.is_empty() {
        console.info("No failed jobs.");
        return Ok(());
    }
    let rows = jobs.iter().map(|job| {
        let first_line = job.exception.lines().next().unwrap_or_default().to_owned();
        [
            job.id.to_hex(),
            job.failed_at.to_string(),
            format!("{}/{}", job.connection, job.queue),
            job.name(),
            first_line,
        ]
    });
    console.table(["ID", "Failed at", "Queue", "Job", "Error"], rows);
    Ok(())
}

/// Push failed jobs back onto their queues.
#[command("mongo:retry")]
pub(crate) async fn mongo_retry(
    /// The IDs of the failed jobs to retry, or `all`.
    ids: Vec<String>,
    console: &mut Console,
    manager: Inject<MongoManager>,
    config: Section<MongoConfig>,
) -> laravel::Result<u8> {
    let failed = failed_jobs(&manager, &config)?;
    let retried = if ids.iter().any(|id| id == "all") {
        failed.retry(None).await?
    } else {
        let mut parsed = Vec::new();
        for id in &ids {
            match ObjectId::parse_str(id) {
                Ok(id) => parsed.push(id),
                Err(_) => {
                    console.error(format!("`{id}` isn't a failed job ID."));
                    return Ok(1);
                }
            }
        }
        failed.retry(Some(&parsed)).await?
    };
    console.success(format!("Retried {retried} failed job(s)."));
    Ok(0)
}

/// Delete a failed job.
#[command("mongo:forget")]
pub(crate) async fn mongo_forget(
    /// The failed job's ID.
    id: String,
    console: &mut Console,
    manager: Inject<MongoManager>,
    config: Section<MongoConfig>,
) -> laravel::Result<u8> {
    let Ok(parsed) = ObjectId::parse_str(&id) else {
        console.error(format!("`{id}` isn't a failed job ID."));
        return Ok(1);
    };
    if failed_jobs(&manager, &config)?.forget(parsed).await? {
        console.success("Failed job deleted.");
        Ok(0)
    } else {
        console.error("No failed job has that ID.");
        Ok(1)
    }
}

/// Delete every failed job.
#[command("mongo:flush")]
pub(crate) async fn mongo_flush(
    console: &mut Console,
    manager: Inject<MongoManager>,
    config: Section<MongoConfig>,
) -> laravel::Result<()> {
    let flushed = failed_jobs(&manager, &config)?.flush().await?;
    console.success(format!("Deleted {flushed} failed job(s)."));
    Ok(())
}
