//! Authentication with users stored in MongoDB.
//!
//! Derive Laravel's `Authenticatable` on a document, register [`MongoUsers`], and use Laravel's
//! session guard as usual:
//!
//! ```ignore
//! use laravel::auth::{Authenticatable, RememberToken};
//! use laravel::hash::PasswordHash;
//!
//! #[document]
//! #[derive(Authenticatable)]
//! pub struct User {
//!     pub id: ObjectId,
//!     #[unique]
//!     pub email: String,
//!     pub password: PasswordHash,
//!     pub remember_token: Option<RememberToken>,
//!     pub email_verified_at: Option<Timestamp>,
//! }
//!
//! Application::configure()
//!     .with_services(|services| {
//!         services.instance(MongoUsers::<User>::new());
//!     })
//!     .with_auth(|auth, _| {
//!         auth.session::<MongoUsers<User>>();
//!     })
//! ```

use std::marker::PhantomData;

use bson::{Bson, doc};
use laravel::auth::{Authenticatable, UserProvider};
use laravel::hash::PasswordHash;

use std::future::IntoFuture as _;

use crate::document::{Document, collection, key_filter, now_bson};
use crate::error::Result;
use crate::query::{Filter, Query};
use crate::telemetry::traced;

/// A user provider that finds users of document type `U`: by key for sessions, and by their
/// login field (`email` unless `#[auth(username)]` names another) for logins.
pub struct MongoUsers<U> {
    marker: PhantomData<fn() -> U>,
}

impl<U> std::fmt::Debug for MongoUsers<U> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MongoUsers")
    }
}

impl<U> Default for MongoUsers<U> {
    fn default() -> Self {
        Self::new()
    }
}

impl<U> MongoUsers<U> {
    /// The provider. Register it with `services.instance(MongoUsers::<User>::new())`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            marker: PhantomData,
        }
    }
}

fn required(field: Option<&'static str>, what: &str, collection: &str) -> Result<&'static str> {
    field.ok_or_else(|| {
        laravel::Error::msg(format!(
            "`{collection}` documents have no {what} field, which `MongoUsers` needs to store it"
        ))
    })
}

async fn set<U: Document>(user: &U, field: &str, value: Bson) -> Result<()> {
    let filter = key_filter::<U>(user.key())?;
    let collection = collection::<U>().await?;
    let update = collection.update_one(filter, doc! { "$set": { field: value } });
    traced(&collection, "update", update.into_future()).await?;
    Ok(())
}

impl<U> UserProvider for MongoUsers<U>
where
    U: Document + Authenticatable<Id = <U as Document>::Key>,
    <U as Document>::Key: PartialEq + serde::Serialize,
{
    type User = U;

    async fn find(&self, id: &U::Key) -> Result<Option<U>> {
        Query::<U>::new().find(id).await
    }

    async fn find_for_login(&self, login: &str) -> Result<Option<U>> {
        let field = U::stored_name(U::LOGIN_FIELD).unwrap_or(U::LOGIN_FIELD);
        Query::<U>::new()
            .filter(Filter::raw(doc! { field: login }))
            .first()
            .await
    }

    async fn update_password(&self, user: &U, password: &PasswordHash) -> Result<()> {
        let field = required(U::PASSWORD_FIELD, "`PasswordHash`", U::COLLECTION)?;
        set(user, field, Bson::String(password.as_str().to_owned())).await
    }

    async fn update_remember_token(&self, user: &U, token: &str) -> Result<()> {
        let field = required(U::REMEMBER_TOKEN_FIELD, "`RememberToken`", U::COLLECTION)?;
        set(user, field, Bson::String(token.to_owned())).await
    }

    async fn mark_email_as_verified(&self, user: &U) -> Result<()> {
        let field = required(
            U::stored_name("email_verified_at"),
            "`email_verified_at`",
            U::COLLECTION,
        )?;
        set(user, field, now_bson()).await
    }

    fn __id_column() -> &'static str {
        "_id"
    }
}
