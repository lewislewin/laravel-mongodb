//! Helpers for tests that use MongoDB.

use crate::error::Result;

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
