//! A span for each operation a document or query runs, which Laravel's `opentelemetry` feature
//! exports beside its SQL spans.
//!
//! Each span follows OpenTelemetry's database semantic conventions: it is named by the operation
//! and collection, such as `find posts`, and records `db.system.name` (`mongodb`),
//! `db.namespace` (the database), `db.collection.name` and `db.operation.name`. Filters and
//! documents are left out, since they hold the values a query was given. A failed operation marks
//! the span as failed with `error.type`: the server's error code, also in
//! `db.response.status_code`, or `io`, `server_selection`, `authentication` or `_OTHER`.

use std::future::Future;

use bson::Document as BsonDocument;
use mongodb::Collection;
use mongodb::error::{Error, ErrorKind, WriteFailure};
use tracing::Instrument as _;

use crate::error::Result;

/// The target of every span this crate opens, for filtering them.
pub const TARGET: &str = "laravel_mongodb::query";

/// Run `operation` on `collection` inside its span, and mark the span failed when it fails.
pub(crate) async fn traced<T>(
    collection: &Collection<BsonDocument>,
    operation: &'static str,
    run: impl Future<Output = mongodb::error::Result<T>>,
) -> Result<T> {
    let span = span(collection, operation);
    let result = run.instrument(span.clone()).await;
    if let Err(error) = &result {
        fail(&span, error);
    }
    Ok(result?)
}

/// The span of one operation on a collection.
pub(crate) fn span(
    collection: &Collection<BsonDocument>,
    operation: &'static str,
) -> tracing::Span {
    let span = tracing::debug_span!(
        target: TARGET,
        "mongodb",
        otel.name = tracing::field::Empty,
        otel.kind = "client",
        otel.status_code = tracing::field::Empty,
        otel.status_description = tracing::field::Empty,
        db.system.name = "mongodb",
        db.namespace = tracing::field::Empty,
        db.collection.name = collection.name(),
        db.operation.name = operation,
        db.response.status_code = tracing::field::Empty,
        error.type = tracing::field::Empty,
    );
    if !span.is_disabled() {
        span.record("otel.name", format!("{operation} {}", collection.name()));
        span.record("db.namespace", collection.namespace().db);
    }
    span
}

/// Mark `span` failed with the error's code or kind, never its message, which can quote a value.
fn fail(span: &tracing::Span, error: &Error) {
    let code = match error.kind.as_ref() {
        ErrorKind::Command(error) => Some(error.code),
        ErrorKind::Write(WriteFailure::WriteError(error)) => Some(error.code),
        ErrorKind::Write(WriteFailure::WriteConcernError(error)) => Some(error.code),
        _ => None,
    };
    let error_type = match (code, error.kind.as_ref()) {
        (Some(code), _) => code.to_string(),
        (None, ErrorKind::Io(_)) => "io".to_owned(),
        (None, ErrorKind::ServerSelection { .. }) => "server_selection".to_owned(),
        (None, ErrorKind::Authentication { .. }) => "authentication".to_owned(),
        (None, _) => "_OTHER".to_owned(),
    };
    span.record("otel.status_code", "error");
    span.record(
        "otel.status_description",
        format!("mongodb error {error_type}"),
    );
    span.record("error.type", error_type.as_str());
    if let Some(code) = code {
        span.record("db.response.status_code", code.to_string());
    }
}
