//! Transactions, as Laravel's `DB::transaction()` runs them: every document and query operation
//! inside the closure runs in one MongoDB transaction, which commits when the closure succeeds
//! and aborts when it fails.
//!
//! ```ignore
//! use laravel_mongodb::transaction;
//!
//! let order = transaction(|| async {
//!     let mut order = Order::find_or_fail(id).await?;
//!     order.update().status("paid").await?;
//!     Payment::create().order_id(id).amount(amount).await?;
//!     Ok::<_, laravel::Error>(order)
//! })
//! .await?;
//! ```
//!
//! The transaction belongs to the task that runs the closure. Operations the closure awaits run
//! in it, in order. Work moved to another task with `tokio::spawn` runs outside it. Operations on
//! a document whose connection isn't the transaction's run outside it too: a session belongs to
//! one client.
//!
//! A transaction inside another on the same connection joins it, as Laravel's nested
//! transactions do without savepoints: the outer one commits or aborts both.
//!
//! When the closure, or the commit, fails with a transient transaction error (a write conflict,
//! or a primary that stepped down), the whole transaction runs again, for up to two minutes, as
//! the driver's `with_transaction` does. So the closure must be safe to run more than once: it's
//! an `FnMut`, and it shouldn't make changes outside MongoDB.
//!
//! Transactions need a replica set or a sharded cluster. On a standalone server, starting one
//! fails.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mongodb::ClientSession;
use mongodb::error::{TRANSIENT_TRANSACTION_ERROR, UNKNOWN_TRANSACTION_COMMIT_RESULT};
use tokio::sync::Mutex;

use crate::error::Result;

/// How long a transaction is retried for, as the driver's `with_transaction` does.
const RETRY_FOR: Duration = Duration::from_secs(120);

/// The transaction the current task runs in.
#[derive(Clone, Debug)]
struct Current {
    /// The connection's name.
    connection: String,
    /// Locked for each operation, so the closure can `join!` operations and they still run one
    /// at a time, as a session requires.
    session: Arc<Mutex<ClientSession>>,
}

tokio::task_local! {
    static CURRENT: Current;
}

/// An error that says whether running its transaction again could succeed.
///
/// Implemented for [`laravel::Error`]. An application error that wraps one implements it by
/// asking the error it wraps.
pub trait TransientError {
    /// Whether the error is MongoDB's `TransientTransactionError`: the transaction aborted for a
    /// reason that running it again could avoid.
    fn is_transient_transaction_error(&self) -> bool;
}

impl TransientError for laravel::Error {
    fn is_transient_transaction_error(&self) -> bool {
        let transient =
            |error: &mongodb::error::Error| error.contains_label(TRANSIENT_TRANSACTION_ERROR);
        // `downcast_ref` finds a boxed error; `chain` finds one under added context.
        self.downcast_ref().is_some_and(transient)
            || self
                .chain()
                .filter_map(|error| error.downcast_ref())
                .any(transient)
    }
}

/// Run `body` in a transaction on the `default` connection. See the [module](self).
///
/// # Errors
///
/// The body's error, after the transaction is aborted; or a failure to start or commit the
/// transaction, converted into the body's error type.
pub async fn transaction<T, E, F, Fut>(body: F) -> Result<T, E>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
    E: From<laravel::Error> + TransientError,
{
    transaction_on(None, body).await
}

/// Run `body` in a transaction on the named connection, or `default` for `None`. See the
/// [module](self).
///
/// # Errors
///
/// The body's error, after the transaction is aborted; or a failure to start or commit the
/// transaction, converted into the body's error type.
pub async fn transaction_on<T, E, F, Fut>(connection: Option<&str>, mut body: F) -> Result<T, E>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
    E: From<laravel::Error> + TransientError,
{
    let name = connection.unwrap_or("default");
    if current(Some(name)).is_some() {
        return body().await;
    }

    let connection = crate::manager::connection(Some(name)).await?;
    let mut session = connection.start_session().await?;
    let started = Instant::now();
    'attempts: loop {
        session
            .start_transaction()
            .await
            .map_err(laravel::Error::from)?;
        let shared = Arc::new(Mutex::new(session));
        let current = Current {
            connection: name.to_owned(),
            session: Arc::clone(&shared),
        };
        let result = CURRENT.scope(current, body()).await;
        session = Arc::into_inner(shared)
            .ok_or_else(|| {
                laravel::Error::msg("a transaction's session was still in use when its body ended")
            })?
            .into_inner();

        let value = match result {
            Ok(value) => value,
            Err(error) => {
                // Aborting can fail too, as when the server already aborted it: the body's error
                // is the one that matters.
                if let Err(abort) = session.abort_transaction().await {
                    tracing::debug!(target: crate::telemetry::TARGET, error = %abort, "aborting a failed transaction failed");
                }
                if error.is_transient_transaction_error() && started.elapsed() < RETRY_FOR {
                    continue 'attempts;
                }
                return Err(error);
            }
        };

        loop {
            match session.commit_transaction().await {
                Ok(()) => return Ok(value),
                Err(error)
                    if error.contains_label(UNKNOWN_TRANSACTION_COMMIT_RESULT)
                        && started.elapsed() < RETRY_FOR => {}
                Err(error)
                    if error.contains_label(TRANSIENT_TRANSACTION_ERROR)
                        && started.elapsed() < RETRY_FOR =>
                {
                    continue 'attempts;
                }
                Err(error) => return Err(laravel::Error::from(error).into()),
            }
        }
    }
}

/// Whether the current task is in a transaction on the named connection (`default` for
/// `None`).
#[must_use]
pub fn in_transaction(connection: Option<&str>) -> bool {
    current(connection).is_some()
}

/// The current task's session, when it's in a transaction on `connection`.
pub(crate) fn current(connection: Option<&str>) -> Option<Arc<Mutex<ClientSession>>> {
    let name = connection.unwrap_or("default");
    CURRENT
        .try_with(|current| (current.connection == name).then(|| Arc::clone(&current.session)))
        .ok()
        .flatten()
}

/// Run a driver action on a collection of `$document`'s, inside the current transaction when
/// there is one, and traced as `$operation`.
macro_rules! run {
    ($document:ty, $collection:expr, $operation:expr, $action:expr) => {{
        let action = $action;
        match $crate::transaction::current(<$document as $crate::Document>::CONNECTION) {
            // Boxed, so an operation outside a transaction, the usual case, doesn't carry the
            // session's state in its future.
            Some(session) => {
                ::std::boxed::Box::pin(async {
                    let mut session = session.lock().await;
                    $crate::telemetry::traced(
                        $collection,
                        $operation,
                        ::std::future::IntoFuture::into_future(action.session(&mut *session)),
                    )
                    .await
                })
                .await
            }
            None => {
                $crate::telemetry::traced(
                    $collection,
                    $operation,
                    ::std::future::IntoFuture::into_future(action),
                )
                .await
            }
        }
    }};
}

/// Run a `find` or `aggregate` and collect every document it returns, inside the current
/// transaction when there is one.
macro_rules! collect {
    ($document:ty, $collection:expr, $operation:expr, $action:expr) => {{
        use ::futures_util::TryStreamExt as _;
        let action = $action;
        match $crate::transaction::current(<$document as $crate::Document>::CONNECTION) {
            Some(session) => {
                ::std::boxed::Box::pin(async {
                    let mut session = session.lock().await;
                    $crate::telemetry::traced($collection, $operation, async {
                        let mut cursor = action.session(&mut *session).await?;
                        cursor.stream(&mut *session).try_collect::<Vec<_>>().await
                    })
                    .await
                })
                .await
            }
            None => {
                $crate::telemetry::traced($collection, $operation, async {
                    action.await?.try_collect::<Vec<_>>().await
                })
                .await
            }
        }
    }};
}

pub(crate) use {collect, run};
