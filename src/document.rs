//! Documents: Rust structs stored in a MongoDB collection.
//!
//! Derive a document with [`#[document]`](macro@crate::document):
//!
//! ```ignore
//! use laravel::time::Timestamp;
//! use laravel_mongodb::bson::oid::ObjectId;
//! use laravel_mongodb::document;
//!
//! #[document]
//! pub struct Post {
//!     pub id: ObjectId,
//!     pub title: String,
//!     pub tags: Vec<String>,
//!     pub created_at: Timestamp,
//!     pub updated_at: Timestamp,
//! }
//! ```
//!
//! The attribute implements [`Document`], adds a typed [`Field`] constant per field (`Post::title`),
//! and adds the methods that find, create, update, and delete posts.

use std::borrow::Cow;
use std::fmt;
use std::marker::PhantomData;

use bson::oid::ObjectId;
use bson::{Bson, Document as BsonDocument, doc};
use mongodb::Collection;
use serde::de::DeserializeOwned;

use crate::error::{DocumentNotFound, Result};
use crate::indexes::IndexSpec;
use crate::query::{Filter, Query, Sort};
use crate::value::{IntoValue, MongoValue, timestamp_to_bson};
use crate::write::{Create, Fill, Update};

/// A struct stored in a MongoDB collection. Implement it with
/// [`#[document]`](macro@crate::document) rather than by hand.
pub trait Document: Clone + Send + Sync + Sized + 'static {
    /// The type of the `_id` field.
    type Key: Key;

    /// The collection the documents live in.
    const COLLECTION: &'static str;
    /// The connection the collection is on, or `None` for `default`.
    const CONNECTION: Option<&'static str> = None;
    /// The stored name of the creation timestamp, which a create sets.
    const CREATED_AT: Option<&'static str> = None;
    /// The stored name of the update timestamp, which creates, updates, and saves set.
    const UPDATED_AT: Option<&'static str> = None;
    /// The stored name of the soft delete timestamp. When it's set, deleting a document marks it
    /// deleted, and queries leave out deleted documents.
    const DELETED_AT: Option<&'static str> = None;
    /// The indexes `mongo:indexes` creates for the collection.
    const INDEXES: &'static [IndexSpec] = &[];
    /// The stored name of the password field, for [`MongoUsers`](crate::auth::MongoUsers).
    const PASSWORD_FIELD: Option<&'static str> = None;
    /// The stored name of the remember token field, for [`MongoUsers`](crate::auth::MongoUsers).
    const REMEMBER_TOKEN_FIELD: Option<&'static str> = None;
    /// Whether the type declares only some of the stored fields (`#[document(partial)]`), as when
    /// it reads a collection another application owns. Such a type can be read and updated field
    /// by field, but never stored whole: `save`, `create` and `insert_many` aren't generated for
    /// it, and the generic operations refuse it.
    const PARTIAL: bool = false;

    /// The document's `_id`.
    fn key(&self) -> &Self::Key;

    /// Convert the document to BSON, with its key as `_id`.
    ///
    /// # Errors
    ///
    /// Fails when a field can't be represented as BSON.
    fn to_document(&self) -> Result<BsonDocument>;

    /// Read a document from BSON.
    ///
    /// # Errors
    ///
    /// Fails when a required field is missing or a field has another type.
    fn from_document(document: BsonDocument) -> Result<Self>;

    /// The stored name of the Rust field `field`, or `None` when the document has no such field.
    fn stored_name(field: &str) -> Option<&'static str>;
}

/// The type of a document's `_id`.
///
/// [`ObjectId`], [`Uuid`](uuid::Uuid) and [`Ulid`](ulid::Ulid) keys are generated when a document
/// is created without one. String and integer keys must be given.
pub trait Key: MongoValue + Clone + fmt::Debug + DeserializeOwned + Send + Sync + 'static {
    /// A new key for a document created without one.
    fn generate() -> Option<Self> {
        None
    }
}

impl Key for ObjectId {
    fn generate() -> Option<Self> {
        Some(ObjectId::new())
    }
}

impl Key for uuid::Uuid {
    fn generate() -> Option<Self> {
        Some(uuid::Uuid::now_v7())
    }
}

impl Key for ulid::Ulid {
    fn generate() -> Option<Self> {
        Some(ulid::Ulid::new())
    }
}

impl Key for String {}
impl Key for i64 {}
impl Key for i32 {}
impl Key for u32 {}

/// A typed field of document `D` whose values are `T`, such as `Post::title`. It builds filters,
/// sorts, and writes for the field.
pub struct Field<D, T> {
    name: Cow<'static, str>,
    marker: PhantomData<fn() -> (D, T)>,
}

impl<D, T> Clone for Field<D, T> {
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            marker: PhantomData,
        }
    }
}

impl<D, T> fmt::Debug for Field<D, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Field").field(&self.name).finish()
    }
}

impl<D, T> Field<D, T> {
    /// The field stored as `name`.
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        Self {
            name: Cow::Borrowed(name),
            marker: PhantomData,
        }
    }

    /// A field at a dotted path, such as `address.city`, typed by the caller.
    #[must_use]
    pub fn path(path: impl Into<Cow<'static, str>>) -> Self {
        Self {
            name: path.into(),
            marker: PhantomData,
        }
    }

    /// The field's stored name or dotted path.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// A field of an embedded document, such as `Post::author.at(Author::name)` for
    /// `author.name`, or `Post::comments.at(Comment::body)` to match any comment's body.
    #[must_use]
    pub fn at<E, U>(&self, inner: Field<E, U>) -> Field<D, U>
    where
        T: Embeds<E>,
    {
        Field::path(format!("{}.{}", self.name, inner.name))
    }

    /// The same path, typed as another document's field, for joining filters across documents.
    #[must_use]
    pub fn cast<D2, T2>(&self) -> Field<D2, T2> {
        Field::path(self.name.clone())
    }

    fn compare(&self, operator: &str, value: Result<Bson>) -> Filter {
        match value {
            Ok(value) => Filter::raw(doc! { self.name.as_ref(): { operator: value } }),
            Err(error) => Filter::invalid(error),
        }
    }

    /// Documents whose field equals `value`. `None` matches a null or missing field.
    pub fn eq(&self, value: impl IntoValue<T>) -> Filter {
        self.compare("$eq", value.into_bson())
    }

    /// Documents whose field doesn't equal `value`.
    pub fn ne(&self, value: impl IntoValue<T>) -> Filter {
        self.compare("$ne", value.into_bson())
    }

    /// Documents whose field is greater than `value`.
    pub fn gt(&self, value: impl IntoValue<T>) -> Filter {
        self.compare("$gt", value.into_bson())
    }

    /// Documents whose field is at least `value`.
    pub fn ge(&self, value: impl IntoValue<T>) -> Filter {
        self.compare("$gte", value.into_bson())
    }

    /// Documents whose field is less than `value`.
    pub fn lt(&self, value: impl IntoValue<T>) -> Filter {
        self.compare("$lt", value.into_bson())
    }

    /// Documents whose field is at most `value`.
    pub fn le(&self, value: impl IntoValue<T>) -> Filter {
        self.compare("$lte", value.into_bson())
    }

    /// Documents whose field is between `low` and `high`, inclusive.
    pub fn between(&self, low: impl IntoValue<T>, high: impl IntoValue<T>) -> Filter {
        self.ge(low) & self.le(high)
    }

    /// Documents whose field equals one of `values`.
    pub fn is_in<V: IntoValue<T>>(&self, values: impl IntoIterator<Item = V>) -> Filter {
        let values = values
            .into_iter()
            .map(IntoValue::into_bson)
            .collect::<Result<Vec<_>>>();
        self.compare("$in", values.map(Bson::Array))
    }

    /// Documents whose field equals none of `values`.
    pub fn not_in<V: IntoValue<T>>(&self, values: impl IntoIterator<Item = V>) -> Filter {
        let values = values
            .into_iter()
            .map(IntoValue::into_bson)
            .collect::<Result<Vec<_>>>();
        self.compare("$nin", values.map(Bson::Array))
    }

    /// Documents whose field is null or missing.
    #[must_use]
    pub fn is_null(&self) -> Filter {
        Filter::raw(doc! { self.name.as_ref(): Bson::Null })
    }

    /// Documents whose field is set to something other than null.
    #[must_use]
    pub fn is_not_null(&self) -> Filter {
        Filter::raw(doc! { self.name.as_ref(): { "$ne": Bson::Null } })
    }

    /// Documents that have (or, for `false`, don't have) the field, even when it's null.
    #[must_use]
    pub fn exists(&self, exists: bool) -> Filter {
        Filter::raw(doc! { self.name.as_ref(): { "$exists": exists } })
    }

    /// Documents whose field matches a regular expression, with MongoDB's options such as `"i"`.
    #[must_use]
    pub fn regex(&self, pattern: &str, options: &str) -> Filter {
        Filter::raw(doc! {
            self.name.as_ref(): { "$regex": pattern, "$options": options }
        })
    }

    /// Documents whose field matches an SQL `LIKE` pattern, case-insensitively, as Laravel's
    /// MongoDB driver does: `%` matches any text and `_` one character.
    #[must_use]
    pub fn like(&self, pattern: &str) -> Filter {
        let mut regex = String::from("^");
        for character in pattern.chars() {
            match character {
                '%' => regex.push_str(".*"),
                '_' => regex.push('.'),
                other => regex.push_str(&regex::escape(&other.to_string())),
            }
        }
        regex.push('$');
        self.regex(&regex, "i")
    }

    /// Documents whose field starts with `prefix`, case-sensitively. Unlike `like`, this can use
    /// an index.
    #[must_use]
    pub fn starts_with(&self, prefix: &str) -> Filter {
        self.regex(&format!("^{}", regex::escape(prefix)), "")
    }

    /// Documents whose field contains `text`, case-insensitively.
    #[must_use]
    pub fn contains_text(&self, text: &str) -> Filter {
        self.regex(&regex::escape(text), "i")
    }

    /// Sort by the field, lowest first.
    #[must_use]
    pub fn asc(&self) -> Sort {
        Sort::by(self.name.to_string(), 1)
    }

    /// Sort by the field, highest first.
    #[must_use]
    pub fn desc(&self) -> Sort {
        Sort::by(self.name.to_string(), -1)
    }
}

impl<D, E> Field<D, Vec<E>> {
    /// Documents whose list contains `value`.
    pub fn contains(&self, value: impl IntoValue<E>) -> Filter {
        match value.into_bson() {
            Ok(value) => Filter::raw(doc! { self.name.as_ref(): value }),
            Err(error) => Filter::invalid(error),
        }
    }

    /// Documents whose list contains every one of `values`.
    pub fn contains_all<V: IntoValue<E>>(&self, values: impl IntoIterator<Item = V>) -> Filter {
        let values = values
            .into_iter()
            .map(IntoValue::into_bson)
            .collect::<Result<Vec<_>>>();
        self.compare("$all", values.map(Bson::Array))
    }

    /// Documents whose list contains any of `values`.
    pub fn contains_any<V: IntoValue<E>>(&self, values: impl IntoIterator<Item = V>) -> Filter {
        let values = values
            .into_iter()
            .map(IntoValue::into_bson)
            .collect::<Result<Vec<_>>>();
        self.compare("$in", values.map(Bson::Array))
    }

    /// Documents whose list has exactly `size` items.
    #[must_use]
    pub fn has_size(&self, size: u32) -> Filter {
        Filter::raw(doc! { self.name.as_ref(): { "$size": i64::from(size) } })
    }

    /// Documents with an embedded document in the list that matches every condition of `filter`
    /// at once, such as one comment that's both by Taylor and approved.
    #[must_use]
    pub fn any_matches(&self, filter: Filter) -> Filter {
        match filter.into_document() {
            Ok(inner) => Filter::raw(doc! { self.name.as_ref(): { "$elemMatch": inner } }),
            Err(error) => Filter::invalid(error),
        }
    }
}

/// A field type that holds documents of type `E`, so [`Field::at`] can reach into them.
pub trait Embeds<E> {}
impl<E> Embeds<E> for E {}
impl<E> Embeds<E> for Vec<E> {}
impl<E> Embeds<E> for Option<E> {}
impl<E> Embeds<E> for Box<E> {}

/// The collection that `D` lives in.
///
/// # Errors
///
/// Fails outside an application, or when `D`'s connection isn't configured.
pub async fn collection<D: Document>() -> Result<Collection<BsonDocument>> {
    Ok(crate::manager::connection(D::CONNECTION)
        .await?
        .collection(D::COLLECTION))
}

pub(crate) fn now_bson() -> Bson {
    Bson::DateTime(timestamp_to_bson(laravel::now().timestamp()))
}

pub(crate) fn key_filter<D: Document>(key: &D::Key) -> Result<BsonDocument> {
    Ok(doc! { "_id": key.to_bson()? })
}

/// The methods `#[document]` adds to every document type. They're inherent methods on the
/// document, so they need no import: `Post::find(id)`, `post.delete()`.
#[doc(hidden)]
pub mod ops {

    use super::*;

    pub fn query<D: Document>() -> Query<D> {
        Query::new()
    }

    pub async fn all<D: Document>() -> Result<Vec<D>> {
        Query::<D>::new().get().await
    }

    pub async fn find<D: Document>(key: impl IntoValue<D::Key>) -> Result<Option<D>> {
        Query::<D>::new().find(key).await
    }

    pub async fn find_or_fail<D: Document>(key: impl IntoValue<D::Key>) -> Result<D> {
        find(key)
            .await?
            .ok_or_else(|| DocumentNotFound::error(D::COLLECTION))
    }

    pub async fn find_many<D: Document, V: IntoValue<D::Key>>(
        keys: impl IntoIterator<Item = V>,
    ) -> Result<Vec<D>> {
        let keys = keys
            .into_iter()
            .map(IntoValue::into_bson)
            .collect::<Result<Vec<_>>>()?;
        Query::<D>::new()
            .filter(Filter::raw(doc! { "_id": { "$in": keys } }))
            .get()
            .await
    }

    pub async fn first_where<D: Document>(filter: Filter) -> Result<Option<D>> {
        Query::<D>::new().filter(filter).first().await
    }

    pub async fn count<D: Document>() -> Result<u64> {
        Query::<D>::new().count().await
    }

    pub fn create<D: Document>() -> Create<D> {
        Create::new()
    }

    pub async fn create_from<D: Document>(fill: impl Fill<D>) -> Result<D> {
        Create::<D>::new().fill(fill).await
    }

    pub async fn insert_many<D: Document>(documents: impl IntoIterator<Item = D>) -> Result<u64> {
        crate::error::PartialDocument::check::<D>("insert")?;
        let documents = documents
            .into_iter()
            .map(|document| document.to_document())
            .collect::<Result<Vec<_>>>()?;
        if documents.is_empty() {
            return Ok(0);
        }
        let collection = collection::<D>().await?;
        let insert = collection.insert_many(documents);
        let inserted = crate::transaction::run!(D, &collection, "insert", insert)?;
        Ok(inserted.inserted_ids.len() as u64)
    }

    pub async fn destroy<D: Document, V: IntoValue<D::Key>>(
        keys: impl IntoIterator<Item = V>,
    ) -> Result<u64> {
        let keys = keys
            .into_iter()
            .map(IntoValue::into_bson)
            .collect::<Result<Vec<_>>>()?;
        Query::<D>::new()
            .filter(Filter::raw(doc! { "_id": { "$in": keys } }))
            .delete()
            .await
    }

    pub async fn truncate<D: Document>() -> Result<()> {
        let collection = collection::<D>().await?;
        let delete = collection.delete_many(doc! {});
        crate::transaction::run!(D, &collection, "delete", delete)?;
        Ok(())
    }

    pub async fn aggregate<D: Document>(
        pipeline: impl IntoIterator<Item = BsonDocument>,
    ) -> Result<Vec<BsonDocument>> {
        let collection = collection::<D>().await?;
        let aggregate = collection.aggregate(pipeline);
        crate::transaction::collect!(D, &collection, "aggregate", aggregate)
    }

    pub fn update<D: Document>(document: &mut D) -> Update<'_, D> {
        Update::new(document)
    }

    pub async fn save<D: Document>(document: &mut D) -> Result<()> {
        crate::error::PartialDocument::check::<D>("save")?;
        let mut stored = document.to_document()?;
        if let Some(updated_at) = D::UPDATED_AT {
            stored.insert(updated_at, now_bson());
        }
        let filter = key_filter::<D>(document.key())?;
        let collection = collection::<D>().await?;
        let replace = collection.replace_one(filter, stored.clone()).upsert(true);
        crate::transaction::run!(D, &collection, "update", replace)?;
        *document = D::from_document(stored)?;
        Ok(())
    }

    pub async fn delete<D: Document>(document: &mut D) -> Result<bool> {
        let filter = key_filter::<D>(document.key())?;
        let collection = collection::<D>().await?;
        if let Some(deleted_at) = D::DELETED_AT {
            let update = collection
                .find_one_and_update(filter, doc! { "$set": { deleted_at: now_bson() } })
                .return_document(mongodb::options::ReturnDocument::After);
            let found = crate::transaction::run!(D, &collection, "findAndModify", update)?;
            return match found {
                Some(found) => {
                    *document = D::from_document(found)?;
                    Ok(true)
                }
                None => Ok(false),
            };
        }
        let delete = collection.delete_one(filter);
        Ok(crate::transaction::run!(D, &collection, "delete", delete)?.deleted_count > 0)
    }

    pub async fn force_delete<D: Document>(document: &D) -> Result<bool> {
        let filter = key_filter::<D>(document.key())?;
        let collection = collection::<D>().await?;
        let delete = collection.delete_one(filter);
        Ok(crate::transaction::run!(D, &collection, "delete", delete)?.deleted_count > 0)
    }

    pub async fn restore<D: Document>(document: &mut D) -> Result<bool> {
        let Some(deleted_at) = D::DELETED_AT else {
            return Ok(false);
        };
        let filter = key_filter::<D>(document.key())?;
        let collection = collection::<D>().await?;
        let update = collection
            .find_one_and_update(filter, doc! { "$set": { deleted_at: Bson::Null } })
            .return_document(mongodb::options::ReturnDocument::After);
        let found = crate::transaction::run!(D, &collection, "findAndModify", update)?;
        match found {
            Some(found) => {
                *document = D::from_document(found)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    pub fn trashed<D: Document>(document: &D) -> Result<bool> {
        let Some(deleted_at) = D::DELETED_AT else {
            return Ok(false);
        };
        Ok(!matches!(
            document.to_document()?.get(deleted_at),
            None | Some(Bson::Null)
        ))
    }

    pub async fn fresh<D: Document>(document: &D) -> Result<Option<D>> {
        Query::<D>::new().with_trashed().find(document.key()).await
    }

    pub async fn refresh<D: Document>(document: &mut D) -> Result<()> {
        *document = fresh(document)
            .await?
            .ok_or_else(|| DocumentNotFound::error(D::COLLECTION))?;
        Ok(())
    }
}
