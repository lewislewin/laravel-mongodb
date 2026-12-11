//! # MongoDB for Laravel for Rust
//!
//! `laravel-mongodb` brings MongoDB to [Laravel for Rust](https://crates.io/crates/laravel-rust):
//!
//! - [`#[document]`](macro@document) structs with typed fields, CRUD, timestamps, soft deletes, and
//!   route model binding.
//! - A typed [query builder](Query) with pagination, aggregates, and eager loading.
//! - [`#[derive(Fill)]`](macro@Fill), to create and update documents from validated forms.
//! - [`Unique`](validation::Unique) and [`Exists`](validation::Exists) validation rules.
//! - A [user provider](auth::MongoUsers) for Laravel's authentication.
//! - `mongodb` [cache store](cache), [session driver](session), and [queue driver](queue).
//! - `mongo:indexes`, `mongo:ping`, and failed job commands.
//!
//! None of it needs SQL: an application can use MongoDB alone, or beside a SQL database.
//!
//! ```no_run
//! use std::process::ExitCode;
//!
//! use laravel::prelude::*;
//! use laravel::time::Timestamp;
//! use laravel_mongodb::bson::oid::ObjectId;
//! use laravel_mongodb::{MongoServiceProvider, document};
//!
//! #[document]
//! pub struct Post {
//!     pub id: ObjectId,
//!     pub title: String,
//!     pub published: bool,
//!     pub created_at: Timestamp,
//!     pub updated_at: Timestamp,
//! }
//!
//! async fn index() -> laravel::Result<Json<Vec<Post>>> {
//!     let posts = Post::query()
//!         .filter(Post::published.eq(true))
//!         .latest()
//!         .get()
//!         .await?;
//!     Ok(Json(posts))
//! }
//!
//! async fn show(post: Post) -> Json<Post> {
//!     Json(post)
//! }
//!
//! fn main() -> ExitCode {
//!     Application::configure()
//!         .with_providers(|providers| {
//!             providers.add(MongoServiceProvider);
//!         })
//!         .with_routing(|routing, _| {
//!             routing.api(|route| {
//!                 route.get("/posts", index);
//!                 route.get("/posts/{post}", show);
//!             });
//!         })
//!         .run()
//! }
//! ```

#![warn(missing_docs)]

extern crate self as laravel_mongodb;

pub mod auth;
pub mod cache;
mod commands;
pub mod config;
pub mod document;
pub mod error;
pub mod indexes;
pub mod manager;
mod provider;
pub mod query;
pub mod queue;
pub mod relations;
mod route;
pub mod serde_helpers;
pub mod session;
pub mod telemetry;
pub mod testing;
pub mod transaction;
pub mod validation;
pub mod value;
pub mod write;

pub use bson;
pub use mongodb;

pub use crate::config::{MongoConfig, MongoConnection};
pub use crate::document::{Document, Field, Key};
pub use crate::error::{DocumentError, DocumentNotFound, PartialDocument, Result};
pub use crate::manager::{Connection, MongoManager, connection};
pub use crate::provider::MongoServiceProvider;
pub use crate::query::{Filter, Query, Sort};
pub use crate::relations::Relations;
pub use crate::transaction::{TransientError, in_transaction, transaction, transaction_on};
pub use crate::value::{FillValue, IntoValue, MongoValue};
pub use crate::write::{Create, Fill, MassUpdate, Update, Values};

/// Store a struct in a MongoDB collection.
///
/// ```ignore
/// #[document(collection = "posts", soft_deletes, index("author_id", "-created_at"))]
/// pub struct Post {
///     pub id: ObjectId,              // stored as `_id`; generated on create
///     #[unique]
///     pub slug: String,
///     pub title: String,
///     #[field(rename = "body_html")]
///     pub body: String,
///     pub author_id: ObjectId,
///     pub tags: Vec<String>,
///     pub comments: Vec<Comment>,    // an `#[document(embedded)]` struct
///     #[field(serde)]
///     pub status: Status,            // any serde type
///     pub created_at: Timestamp,
///     pub updated_at: Timestamp,
///     pub deleted_at: Option<Timestamp>,
/// }
/// ```
///
/// The attribute implements [`Document`], derives `Clone`, `Debug`, and `Serialize` (object IDs
/// serialize as hex strings, and password hashes and remember tokens are never serialized), and
/// adds:
///
/// - a [`Field`] constant per field: `Post::title`, for filters, sorts, and writes;
/// - `query`, `all`, `find`, `find_or_fail`, `find_many`, `first_where`, `count`, `create`,
///   `create_from`, `insert_many`, `destroy`, `truncate`, `aggregate`, and `collection`;
/// - on a document: `update`, `save`, `delete`, `force_delete`, `restore`, `trashed`, `fresh`, and
///   `refresh`;
/// - route model binding, so a handler can take `post: Post` for a `{post}` route parameter, or
///   find it by another field with `{post:slug}`;
/// - registration of the document's indexes for `mongo:indexes`.
///
/// Options on the struct:
///
/// | Option | Meaning |
/// | --- | --- |
/// | `collection = ".."` | The collection; the struct's name in plural snake case by default |
/// | `connection = ".."` | A named connection from [`MongoConfig`] |
/// | `soft_deletes` | Deleting sets `deleted_at`, and queries leave deleted documents out |
/// | `route_parameter = ".."` | The route parameter that binds it; the singular snake case name by default |
/// | `index("a", "-b")`, `unique_index(..)` | A compound index; `-` sorts descending |
/// | `embedded` | A document stored inside another, with no collection or key of its own |
/// | `serialize = false` | Don't derive `Serialize` |
///
/// Options on fields: `#[id]` marks the key when it isn't named `id`; `#[field(rename = "..")]`
/// stores it under another name; `#[field(serde)]` stores it through serde; `#[field(default)]`
/// reads a missing field as `Default::default()`; `#[index]` and `#[unique]` index it, and
/// `#[index(expire_after = 3600)]` makes a TTL index.
pub use laravel_mongodb_macros::document;

/// Fill a document's fields from a struct, such as a validated form.
///
/// ```ignore
/// #[derive(Deserialize, Validate, Fill)]
/// #[fills(User)]
/// pub struct Register {
///     pub name: String,
///     pub email: String,
///     pub password: String,          // hashed into `User::password: PasswordHash`
///     #[fill(field = "nickname")]
///     pub handle: Sometimes<String>, // only set when submitted
///     #[fill(skip)]
///     pub password_confirmation: String,
/// }
///
/// let user = User::create().fill(form).await?;
/// update.fill(form)
/// ```
pub use laravel_mongodb_macros::Fill;

/// The types and traits most code uses: `use laravel_mongodb::prelude::*;`.
pub mod prelude {
    pub use crate::bson::oid::ObjectId;
    pub use crate::bson::{Bson, doc};
    pub use crate::{Document as _, Fill, Filter, Query, Relations as _, Sort, document};
}

#[doc(hidden)]
pub mod __private {
    pub use crate::document::ops;
    pub use crate::indexes::{IndexSpec, Registration};
    pub use crate::route::find_in_route;
    pub use crate::serde_helpers;
    pub use crate::value::{
        __embedded, __read, __read_or_default, __read_serde, __write, __write_serde,
        serde_from_bson, serde_to_bson,
    };
    pub use inventory;
    pub use laravel;
    pub use serde;
}
