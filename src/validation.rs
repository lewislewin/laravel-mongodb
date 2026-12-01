//! `unique` and `exists` validation rules backed by MongoDB.
//!
//! ```ignore
//! use laravel_mongodb::validation::{Exists, Unique};
//!
//! #[derive(Deserialize, Validate)]
//! #[validate(anyone)]
//! pub struct Register {
//!     #[validate(required, Unique::of(User::email))]
//!     pub email: String,
//!     #[validate(required, Exists::of(Team::id))]
//!     pub team_id: String,
//! }
//!
//! // On `PUT /users/{user}`, ignore the user being edited:
//! #[validate(required, Unique::of(User::email).ignore_route("user"))]
//! ```

use std::borrow::Cow;

use bson::{Bson, Document as BsonDocument, doc};
use laravel::validation::{Field as Input, InputValue, RuleError, ValidationRule};

use crate::document::{Document, Field};
use crate::error::Result;
use crate::query::Filter;
use crate::value::MongoValue;

#[derive(Clone)]
struct Lookup {
    collection: &'static str,
    connection: Option<&'static str>,
    deleted_at: Option<&'static str>,
    field: Cow<'static, str>,
    convert: fn(&InputValue) -> Option<Bson>,
    key: fn(&str) -> Option<Bson>,
    filter: Filter,
    with_trashed: bool,
}

impl Lookup {
    fn of<D: Document, T: MongoValue>(field: &Field<D, T>) -> Self {
        Self {
            collection: D::COLLECTION,
            connection: D::CONNECTION,
            deleted_at: D::DELETED_AT,
            field: Cow::Owned(field.name().to_owned()),
            convert: T::from_input,
            key: |value| D::Key::from_input(&InputValue::String(value.to_owned())),
            filter: Filter::everything(),
            with_trashed: false,
        }
    }

    async fn count(&self, value: Bson, except: Option<Bson>) -> Result<u64> {
        let mut filter = self.filter.clone() & Filter::raw(doc! { self.field.as_ref(): value });
        if let Some(except) = except {
            filter = filter & Filter::raw(doc! { "_id": { "$ne": except } });
        }
        if let (Some(deleted_at), false) = (self.deleted_at, self.with_trashed) {
            filter = filter & Filter::raw(doc! { deleted_at: Bson::Null });
        }
        let filter: BsonDocument = filter.into_document()?;
        let collection = crate::manager::connection(self.connection)
            .await?
            .collection(self.collection);
        Ok(collection.count_documents(filter).limit(1).await?)
    }
}

/// The field's value must not already be stored in the document field, as Laravel's `unique`
/// rule. Soft deleted documents don't count unless [`with_trashed`](Self::with_trashed) is set.
#[derive(Clone)]
pub struct Unique {
    lookup: Lookup,
    ignore: Option<Bson>,
    ignore_route: Option<&'static str>,
}

impl Unique {
    /// Values of `field`, such as `User::email`, must be unique.
    #[must_use]
    pub fn of<D: Document, T: MongoValue>(field: Field<D, T>) -> Self {
        Self {
            lookup: Lookup::of(&field),
            ignore: None,
            ignore_route: None,
        }
    }

    /// Ignore the document with this key, such as the user being edited.
    ///
    /// # Panics
    ///
    /// Panics when the key can't be converted to BSON.
    #[must_use]
    pub fn ignore(mut self, key: impl MongoValue) -> Self {
        self.ignore = Some(key.to_bson().expect("a document key converts to BSON"));
        self
    }

    /// Ignore the document whose key the route parameter `name` holds, as on `PUT /users/{user}`.
    #[must_use]
    pub const fn ignore_route(mut self, name: &'static str) -> Self {
        self.ignore_route = Some(name);
        self
    }

    /// Only count documents that also match `filter`, such as the current tenant's.
    #[must_use]
    pub fn filter(mut self, filter: Filter) -> Self {
        self.lookup.filter = self.lookup.filter & filter;
        self
    }

    /// Count soft deleted documents too.
    #[must_use]
    pub const fn with_trashed(mut self) -> Self {
        self.lookup.with_trashed = true;
        self
    }
}

impl ValidationRule for Unique {
    async fn validate(&self, field: &Input<'_>) -> Result<(), RuleError> {
        let Some(value) = field
            .value
            .filter(|value| !matches!(value, InputValue::Null))
        else {
            return Ok(());
        };
        let Some(value) = (self.lookup.convert)(value) else {
            return Ok(());
        };
        let mut except = self.ignore.clone();
        if let Some(name) = self.ignore_route {
            let request = field.request("unique")?;
            except = request.route(name).and_then(self.lookup.key);
        }
        if self.lookup.count(value, except).await? > 0 {
            return Err(RuleError::invalid(format!(
                "The {} has already been taken.",
                field.label()
            )));
        }
        Ok(())
    }
}

/// The field's value must be stored in the document field, as Laravel's `exists` rule. Soft
/// deleted documents don't count unless [`with_trashed`](Self::with_trashed) is set. A list of
/// values must all exist.
#[derive(Clone)]
pub struct Exists {
    lookup: Lookup,
}

impl Exists {
    /// Values must be stored in `field`, such as `Team::id`.
    #[must_use]
    pub fn of<D: Document, T: MongoValue>(field: Field<D, T>) -> Self {
        Self {
            lookup: Lookup::of(&field),
        }
    }

    /// Only count documents that also match `filter`.
    #[must_use]
    pub fn filter(mut self, filter: Filter) -> Self {
        self.lookup.filter = self.lookup.filter & filter;
        self
    }

    /// Count soft deleted documents too.
    #[must_use]
    pub const fn with_trashed(mut self) -> Self {
        self.lookup.with_trashed = true;
        self
    }
}

impl ValidationRule for Exists {
    async fn validate(&self, field: &Input<'_>) -> Result<(), RuleError> {
        let Some(value) = field
            .value
            .filter(|value| !matches!(value, InputValue::Null))
        else {
            return Ok(());
        };
        let invalid = || RuleError::invalid(format!("The selected {} is invalid.", field.label()));
        let values = match value {
            InputValue::Array(items) => items.iter().collect(),
            single => vec![single],
        };
        for value in values {
            let Some(value) = (self.lookup.convert)(value) else {
                return Err(invalid());
            };
            if self.lookup.count(value, None).await? == 0 {
                return Err(invalid());
            }
        }
        Ok(())
    }
}
