//! Creating and updating documents.

use std::borrow::Cow;
use std::future::{Future, IntoFuture};
use std::marker::PhantomData;
use std::pin::Pin;

use bson::{Bson, Document as BsonDocument, doc};
use laravel::validation::Sometimes;
use mongodb::options::ReturnDocument;

use crate::document::{Document, Field, Key, collection, key_filter, now_bson};
use crate::error::{DocumentNotFound, Result};
use crate::query::Query;
use crate::telemetry::traced;
use crate::value::{FillValue, IntoValue, MongoValue, Pending};

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The field values a create, an update, or a [`Fill`] sets.
pub struct Values<D> {
    values: Vec<(Cow<'static, str>, Pending)>,
    marker: PhantomData<fn() -> D>,
}

impl<D> Default for Values<D> {
    fn default() -> Self {
        Self {
            values: Vec::new(),
            marker: PhantomData,
        }
    }
}

impl<D> Values<D> {
    /// Set `field` to `value`.
    pub fn set<T>(&mut self, field: Field<D, T>, value: impl FillValue<T>) {
        self.values
            .push((Cow::Owned(field.name().to_owned()), value.into_pending()));
    }

    /// Set a `#[field(serde)]` field, storing `value` through serde.
    pub fn set_serde<T: serde::Serialize>(&mut self, field: Field<D, T>, value: &T) {
        self.values.push((
            Cow::Owned(field.name().to_owned()),
            Pending::Ready(crate::value::serde_to_bson(value)),
        ));
    }

    #[doc(hidden)]
    pub fn __set<T>(&mut self, field: Field<D, T>, value: impl FillValue<T>) {
        self.set(field, value);
    }

    #[doc(hidden)]
    pub fn __sometimes<T, V: FillValue<T>>(&mut self, field: Field<D, T>, value: Sometimes<V>) {
        if let Sometimes::Present(value) = value {
            self.set(field, value);
        }
    }

    fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    async fn resolve(self) -> Result<BsonDocument> {
        let mut document = BsonDocument::new();
        for (name, value) in self.values {
            document.insert(name.into_owned(), value.resolve().await?);
        }
        Ok(document)
    }
}

/// A struct whose fields fill fields of document `D`, such as a validated form. Derive it with
/// [`#[derive(Fill)]`](macro@crate::Fill) and `#[fills(Post)]`:
///
/// ```ignore
/// #[derive(Deserialize, Validate, Fill)]
/// #[fills(Post)]
/// pub struct StorePost {
///     #[validate(required, max_length(255))]
///     pub title: String,
///     #[validate(required)]
///     pub body: String,
/// }
///
/// let post = Post::create().fill(input).await?;
/// ```
pub trait Fill<D>: Send {
    /// Set each field's value on its document field.
    #[doc(hidden)]
    fn __fill(self, values: &mut Values<D>);
}

/// A new document being built: `Post::create().title("Hello").body("...").await?`.
///
/// Creating sets the timestamps, generates an [`ObjectId`](bson::oid::ObjectId), UUID or ULID key
/// when none was given, checks the document has every required field, and inserts it.
pub struct Create<D> {
    values: Values<D>,
}

impl<D: Document> Default for Create<D> {
    fn default() -> Self {
        Self::new()
    }
}

impl<D: Document> Create<D> {
    /// A create with no fields set yet.
    #[must_use]
    pub fn new() -> Self {
        Self {
            values: Values::default(),
        }
    }

    /// Set `field` to `value`.
    #[must_use]
    pub fn set<T>(mut self, field: Field<D, T>, value: impl FillValue<T>) -> Self {
        self.values.set(field, value);
        self
    }

    /// Set a `#[field(serde)]` field, storing `value` through serde.
    #[must_use]
    pub fn set_serde<T: serde::Serialize>(mut self, field: Field<D, T>, value: &T) -> Self {
        self.values.set_serde(field, value);
        self
    }

    /// Set the fields that `fill`, such as a validated form, fills.
    #[must_use]
    pub fn fill(mut self, fill: impl Fill<D>) -> Self {
        fill.__fill(&mut self.values);
        self
    }

    /// The document that the create would insert, without inserting it.
    ///
    /// # Errors
    ///
    /// Fails when a value can't be converted, or the document is missing a required field.
    pub async fn make(self) -> Result<D> {
        D::from_document(self.build().await?)
    }

    async fn build(self) -> Result<BsonDocument> {
        let mut document = self.values.resolve().await?;
        let now = now_bson();
        for timestamp in [D::CREATED_AT, D::UPDATED_AT].into_iter().flatten() {
            if !document.contains_key(timestamp) {
                document.insert(timestamp, now.clone());
            }
        }
        if !document.contains_key("_id") {
            let key = D::Key::generate().ok_or_else(|| {
                laravel::Error::msg(format!(
                    "a `{}` document needs its key: set `id` when creating it",
                    D::COLLECTION
                ))
            })?;
            document.insert("_id", key.to_bson()?);
        }
        Ok(document)
    }

    async fn run(self) -> Result<D> {
        let document = self.build().await?;
        let created = D::from_document(document.clone())?;
        let collection = collection::<D>().await?;
        let insert = collection.insert_one(document);
        traced(&collection, "insert", insert.into_future()).await?;
        Ok(created)
    }
}

impl<D: Document> IntoFuture for Create<D> {
    type Output = Result<D>;
    type IntoFuture = BoxFuture<'static, Result<D>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

#[derive(Default)]
struct Operators {
    inc: BsonDocument,
    unset: BsonDocument,
    push: BsonDocument,
    pull: BsonDocument,
    add_to_set: BsonDocument,
    error: Option<String>,
}

impl Operators {
    fn is_empty(&self) -> bool {
        self.error.is_none()
            && [
                &self.inc,
                &self.unset,
                &self.push,
                &self.pull,
                &self.add_to_set,
            ]
            .iter()
            .all(|document| document.is_empty())
    }

    fn record(&mut self, result: Result<Bson>) -> Option<Bson> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                self.error.get_or_insert(error.to_string());
                None
            }
        }
    }

    fn each(target: &mut BsonDocument, name: &str, value: Bson) {
        match target.get_mut(name) {
            Some(Bson::Document(existing)) => {
                if let Ok(items) = existing.get_array_mut("$each") {
                    items.push(value);
                }
            }
            _ => {
                target.insert(name, doc! { "$each": [value] });
            }
        }
    }

    fn into_update(self, set: BsonDocument) -> Result<BsonDocument> {
        if let Some(error) = self.error {
            return Err(laravel::Error::msg(error));
        }
        let mut update = BsonDocument::new();
        for (operator, document) in [
            ("$set", set),
            ("$inc", self.inc),
            ("$unset", self.unset),
            ("$push", self.push),
            ("$pull", self.pull),
            ("$addToSet", self.add_to_set),
        ] {
            if !document.is_empty() {
                update.insert(operator, document);
            }
        }
        Ok(update)
    }
}

macro_rules! operators {
    () => {
        /// Add `amount` to a numeric field, atomically.
        #[must_use]
        pub fn increment<T>(mut self, field: Field<D, T>, amount: impl IntoValue<T>) -> Self {
            if let Some(amount) = self.operators.record(amount.into_bson()) {
                self.operators.inc.insert(field.name(), amount);
            }
            self
        }

        /// Subtract `amount` from a numeric field, atomically.
        #[must_use]
        pub fn decrement<T>(mut self, field: Field<D, T>, amount: impl IntoValue<T>) -> Self {
            let negated = amount.into_bson().map(|amount| match amount {
                Bson::Int32(value) => Bson::Int32(-value),
                Bson::Int64(value) => Bson::Int64(-value),
                Bson::Double(value) => Bson::Double(-value),
                other => other,
            });
            if let Some(amount) = self.operators.record(negated) {
                self.operators.inc.insert(field.name(), amount);
            }
            self
        }

        /// Remove a field from the stored document.
        #[must_use]
        pub fn unset<T>(mut self, field: Field<D, T>) -> Self {
            self.operators.unset.insert(field.name(), "");
            self
        }

        /// Append `value` to a list field.
        #[must_use]
        pub fn push<E>(mut self, field: Field<D, Vec<E>>, value: impl IntoValue<E>) -> Self {
            if let Some(value) = self.operators.record(value.into_bson()) {
                Operators::each(&mut self.operators.push, field.name(), value);
            }
            self
        }

        /// Append `value` to a list field unless the list already has it.
        #[must_use]
        pub fn add_to_set<E>(mut self, field: Field<D, Vec<E>>, value: impl IntoValue<E>) -> Self {
            if let Some(value) = self.operators.record(value.into_bson()) {
                Operators::each(&mut self.operators.add_to_set, field.name(), value);
            }
            self
        }

        /// Remove every occurrence of `value` from a list field.
        #[must_use]
        pub fn pull<E>(mut self, field: Field<D, Vec<E>>, value: impl IntoValue<E>) -> Self {
            if let Some(value) = self.operators.record(value.into_bson()) {
                self.operators.pull.insert(field.name(), value);
            }
            self
        }
    };
}

/// Changes to one document: `post.update().title("New").await?`. The update is atomic, sets the
/// update timestamp, and refreshes the struct from the stored document.
pub struct Update<'a, D> {
    document: &'a mut D,
    values: Values<D>,
    operators: Operators,
}

impl<'a, D: Document> Update<'a, D> {
    /// Changes to `document`.
    pub fn new(document: &'a mut D) -> Self {
        Self {
            document,
            values: Values::default(),
            operators: Operators::default(),
        }
    }

    /// Set `field` to `value`.
    #[must_use]
    pub fn set<T>(mut self, field: Field<D, T>, value: impl FillValue<T>) -> Self {
        self.values.set(field, value);
        self
    }

    /// Set a `#[field(serde)]` field, storing `value` through serde.
    #[must_use]
    pub fn set_serde<T: serde::Serialize>(mut self, field: Field<D, T>, value: &T) -> Self {
        self.values.set_serde(field, value);
        self
    }

    /// Set the fields that `fill`, such as a validated form, fills.
    #[must_use]
    pub fn fill(mut self, fill: impl Fill<D>) -> Self {
        fill.__fill(&mut self.values);
        self
    }

    operators!();

    async fn run(self) -> Result<()> {
        if self.values.is_empty() && self.operators.is_empty() {
            return Ok(());
        }
        let mut set = self.values.resolve().await?;
        let update = {
            if let Some(updated_at) = D::UPDATED_AT {
                set.insert(updated_at, now_bson());
            }
            self.operators.into_update(set)?
        };
        let filter = key_filter::<D>(self.document.key())?;
        let collection = collection::<D>().await?;
        let update = collection
            .find_one_and_update(filter, update)
            .return_document(ReturnDocument::After);
        let stored = traced(&collection, "findAndModify", update.into_future())
            .await?
            .ok_or_else(|| DocumentNotFound::error(D::COLLECTION))?;
        *self.document = D::from_document(stored)?;
        Ok(())
    }
}

impl<'a, D: Document> IntoFuture for Update<'a, D> {
    type Output = Result<()>;
    type IntoFuture = BoxFuture<'a, Result<()>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

/// Changes to every document a query matches:
/// `Post::query().filter(..).update().set(Post::published, true).await?` returns the number of
/// documents changed.
pub struct MassUpdate<D> {
    query: Query<D>,
    values: Values<D>,
    operators: Operators,
}

impl<D: Document> MassUpdate<D> {
    pub(crate) fn new(query: Query<D>) -> Self {
        Self {
            query,
            values: Values::default(),
            operators: Operators::default(),
        }
    }

    /// Set `field` to `value`.
    #[must_use]
    pub fn set<T>(mut self, field: Field<D, T>, value: impl FillValue<T>) -> Self {
        self.values.set(field, value);
        self
    }

    /// Set a `#[field(serde)]` field, storing `value` through serde.
    #[must_use]
    pub fn set_serde<T: serde::Serialize>(mut self, field: Field<D, T>, value: &T) -> Self {
        self.values.set_serde(field, value);
        self
    }

    /// Set the fields that `fill` fills.
    #[must_use]
    pub fn fill(mut self, fill: impl Fill<D>) -> Self {
        fill.__fill(&mut self.values);
        self
    }

    operators!();

    async fn run(self) -> Result<u64> {
        if self.values.is_empty() && self.operators.is_empty() {
            return Ok(0);
        }
        let mut set = self.values.resolve().await?;
        if let Some(updated_at) = D::UPDATED_AT {
            set.insert(updated_at, now_bson());
        }
        let update = self.operators.into_update(set)?;
        let filter = self.query.to_filter()?;
        let collection = collection::<D>().await?;
        let update = collection.update_many(filter, update);
        Ok(traced(&collection, "update", update.into_future())
            .await?
            .modified_count)
    }
}

impl<D: Document> IntoFuture for MassUpdate<D> {
    type Output = Result<u64>;
    type IntoFuture = BoxFuture<'static, Result<u64>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}
