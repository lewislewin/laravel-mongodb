//! Errors from reading and writing documents.

use laravel::http::StatusCode;

/// The crate's result type, which is Laravel's.
pub type Result<T, E = laravel::Error> = std::result::Result<T, E>;

/// A document that couldn't be converted to or from BSON.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DocumentError {
    /// A stored value has another BSON type than the field expects.
    #[error("expected {expected}, found BSON {found}")]
    Type {
        /// The type the field expects.
        expected: String,
        /// The BSON type that was stored.
        found: String,
    },
    /// A number doesn't fit the field's integer type.
    #[error("{0} doesn't fit the field's integer type")]
    Overflow(String),
    /// A stored string doesn't parse as the field's type.
    #[error("`{0}` doesn't parse as the field's type")]
    Parse(String),
    /// A field marked `#[field(serde)]` failed to (de)serialize.
    #[error("{0}")]
    Serde(String),
    /// The stored document doesn't have a field that isn't optional.
    #[error("the `{collection}` document has no `{field}` field")]
    MissingField {
        /// The collection.
        collection: &'static str,
        /// The field's stored name.
        field: &'static str,
    },
    /// A field couldn't be read.
    #[error("the `{field}` field of a `{collection}` document: {message}")]
    Field {
        /// The collection.
        collection: &'static str,
        /// The field's stored name.
        field: &'static str,
        /// What went wrong.
        message: String,
    },
}

/// A lookup such as [`find_or_fail`](crate::Query::first_or_fail) found no document. It responds
/// with `404 Not Found`.
#[derive(Debug, thiserror::Error)]
#[error("no `{collection}` document matches the query")]
pub struct DocumentNotFound {
    /// The collection that was searched.
    pub collection: &'static str,
}

impl DocumentNotFound {
    pub(crate) fn error(collection: &'static str) -> laravel::Error {
        laravel::Error::new(StatusCode::NOT_FOUND, Self { collection })
    }
}

/// A whole-document write (a save, create or insert) of a type that declares only some of the
/// stored fields (`#[document(partial)]`), which would drop the fields it doesn't declare.
#[derive(Debug, Clone, thiserror::Error)]
#[error(
    "`{collection}` documents are partial: {operation} would replace fields the type doesn't declare"
)]
pub struct PartialDocument {
    /// The collection.
    pub collection: &'static str,
    /// The refused operation: `save`, `create` or `insert`.
    pub operation: &'static str,
}

impl PartialDocument {
    /// Refuse `operation` for `D` when it's partial.
    pub(crate) fn check<D: crate::Document>(operation: &'static str) -> Result<()> {
        if D::PARTIAL {
            return Err(laravel::Error::from(Self {
                collection: D::COLLECTION,
                operation,
            }));
        }
        Ok(())
    }
}

/// A filter or write that couldn't be built, such as a value that can't be stored as BSON.
#[derive(Debug, Clone, thiserror::Error)]
#[error("invalid MongoDB query: {0}")]
pub struct QueryError(pub String);
