//! How Rust values are stored in MongoDB.
//!
//! Every field of a [`#[document]`](macro@crate::document) implements [`MongoValue`], which converts it to
//! and from [BSON](bson::Bson). The conversions are explicit rather than serde-based so that a
//! [`Timestamp`] is stored as a BSON date (and so sorts and compares as one), a [`Uuid`] as a BSON
//! UUID, and a [`PasswordHash`] can be stored without ever being serialized into a JSON response.
//!
//! For a type of your own, either implement [`MongoValue`], mark the field `#[field(serde)]` to
//! store it through its serde implementation, or derive it as an embedded document with
//! `#[document(embedded)]`.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;

use bson::oid::ObjectId;
use bson::spec::BinarySubtype;
use bson::{Binary, Bson, DateTime, Document};
use laravel::auth::RememberToken;
use laravel::hash::PasswordHash;
use laravel::time::Timestamp;
use laravel::validation::InputValue;
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::error::{DocumentError, Result};

/// A Rust type that can be stored in a MongoDB document.
pub trait MongoValue: Sized {
    /// Convert the value to BSON.
    ///
    /// # Errors
    ///
    /// Fails when the value can't be represented, such as a `u64` above `i64::MAX`.
    fn to_bson(&self) -> Result<Bson>;

    /// Read the value back from BSON.
    ///
    /// # Errors
    ///
    /// Fails when the stored BSON has another type.
    fn from_bson(value: Bson) -> Result<Self>;

    /// The value of a field that the stored document doesn't have, or `None` when a missing field is
    /// an error. `Option` fields are `None` and lists are empty.
    fn missing() -> Option<Self> {
        None
    }

    /// Convert a submitted form or JSON value to the BSON this type is stored as, for validation
    /// rules such as [`Unique`](crate::validation::Unique). Returns `None` when the input can't be
    /// this type, such as `"abc"` for an [`ObjectId`].
    fn from_input(input: &InputValue) -> Option<Bson> {
        default_input(input)
    }
}

fn default_input(input: &InputValue) -> Option<Bson> {
    Some(match input {
        InputValue::Null => Bson::Null,
        InputValue::Bool(value) => Bson::Boolean(*value),
        InputValue::Number(number) => {
            if let Some(int) = number.as_i64() {
                Bson::Int64(int)
            } else {
                Bson::Double(number.as_f64()?)
            }
        }
        InputValue::String(text) => Bson::String(text.clone()),
        InputValue::Array(items) => {
            Bson::Array(items.iter().map(default_input).collect::<Option<_>>()?)
        }
        _ => return None,
    })
}

pub(crate) fn mismatch<T>(expected: &str, found: &Bson) -> Result<T> {
    Err(DocumentError::Type {
        expected: expected.to_owned(),
        found: format!("{:?}", found.element_type()),
    }
    .into())
}

macro_rules! integer {
    ($variant:ident, $wide:ty => $($ty:ty),*) => {$(
        /// Stored as a BSON integer as wide as the Rust type, so a field keeps one BSON type.
        impl MongoValue for $ty {
            fn to_bson(&self) -> Result<Bson> {
                <$wide>::try_from(*self)
                    .map(Bson::$variant)
                    .map_err(|_| DocumentError::Overflow(self.to_string()).into())
            }

            fn from_bson(value: Bson) -> Result<Self> {
                let wide: i64 = match &value {
                    Bson::Int32(value) => i64::from(*value),
                    Bson::Int64(value) => *value,
                    #[allow(clippy::cast_possible_truncation)]
                    Bson::Double(value) if value.fract() == 0.0 => *value as i64,
                    other => return mismatch(stringify!($ty), other),
                };
                <$ty>::try_from(wide).map_err(|_| DocumentError::Overflow(wide.to_string()).into())
            }
        }
    )*};
}

integer!(Int32, i32 => i8, i16, i32, u8, u16);
integer!(Int64, i64 => i64, u32, u64, isize, usize);

impl MongoValue for f64 {
    fn to_bson(&self) -> Result<Bson> {
        Ok(Bson::Double(*self))
    }

    fn from_bson(value: Bson) -> Result<Self> {
        #[allow(clippy::cast_precision_loss)]
        match value {
            Bson::Double(value) => Ok(value),
            Bson::Int32(value) => Ok(f64::from(value)),
            Bson::Int64(value) => Ok(value as f64),
            other => mismatch("f64", &other),
        }
    }
}

impl MongoValue for f32 {
    fn to_bson(&self) -> Result<Bson> {
        Ok(Bson::Double(f64::from(*self)))
    }

    fn from_bson(value: Bson) -> Result<Self> {
        #[allow(clippy::cast_possible_truncation)]
        f64::from_bson(value).map(|value| value as f32)
    }
}

impl MongoValue for bool {
    fn to_bson(&self) -> Result<Bson> {
        Ok(Bson::Boolean(*self))
    }

    fn from_bson(value: Bson) -> Result<Self> {
        match value {
            Bson::Boolean(value) => Ok(value),
            other => mismatch("bool", &other),
        }
    }

    fn from_input(input: &InputValue) -> Option<Bson> {
        match input {
            InputValue::String(text) => match text.as_str() {
                "1" | "true" | "on" | "yes" => Some(Bson::Boolean(true)),
                "0" | "false" | "off" | "no" => Some(Bson::Boolean(false)),
                _ => None,
            },
            other => default_input(other),
        }
    }
}

impl MongoValue for String {
    fn to_bson(&self) -> Result<Bson> {
        Ok(Bson::String(self.clone()))
    }

    fn from_bson(value: Bson) -> Result<Self> {
        match value {
            Bson::String(value) => Ok(value),
            Bson::ObjectId(id) => Ok(id.to_hex()),
            Bson::Symbol(value) => Ok(value),
            other => mismatch("string", &other),
        }
    }

    fn from_input(input: &InputValue) -> Option<Bson> {
        match input {
            InputValue::String(text) => Some(Bson::String(text.clone())),
            InputValue::Number(number) => Some(Bson::String(number.to_string())),
            other => default_input(other),
        }
    }
}

impl MongoValue for ObjectId {
    fn to_bson(&self) -> Result<Bson> {
        Ok(Bson::ObjectId(*self))
    }

    fn from_bson(value: Bson) -> Result<Self> {
        match value {
            Bson::ObjectId(id) => Ok(id),
            Bson::String(hex) => {
                ObjectId::parse_str(&hex).map_err(|_| DocumentError::Parse(hex).into())
            }
            other => mismatch("ObjectId", &other),
        }
    }

    fn from_input(input: &InputValue) -> Option<Bson> {
        input
            .as_str()
            .and_then(|hex| ObjectId::parse_str(hex).ok())
            .map(Bson::ObjectId)
    }
}

impl MongoValue for DateTime {
    fn to_bson(&self) -> Result<Bson> {
        Ok(Bson::DateTime(*self))
    }

    fn from_bson(value: Bson) -> Result<Self> {
        match value {
            Bson::DateTime(value) => Ok(value),
            other => mismatch("date", &other),
        }
    }
}

/// Timestamps are stored as BSON dates, which have millisecond precision. Sub-millisecond digits
/// are dropped when the value is written.
impl MongoValue for Timestamp {
    fn to_bson(&self) -> Result<Bson> {
        Ok(Bson::DateTime(timestamp_to_bson(*self)))
    }

    fn from_bson(value: Bson) -> Result<Self> {
        match value {
            Bson::DateTime(value) => bson_to_timestamp(value),
            Bson::String(text) => text.parse().map_err(|_| DocumentError::Parse(text).into()),
            other => mismatch("date", &other),
        }
    }

    fn from_input(input: &InputValue) -> Option<Bson> {
        let timestamp: Timestamp = input.as_str()?.parse().ok()?;
        Some(Bson::DateTime(timestamp_to_bson(timestamp)))
    }
}

/// Convert a [`Timestamp`] to a BSON date, truncated to milliseconds.
#[must_use]
pub fn timestamp_to_bson(timestamp: Timestamp) -> DateTime {
    DateTime::from_millis(timestamp.as_millisecond())
}

/// Convert a BSON date to a [`Timestamp`].
///
/// # Errors
///
/// Fails when the date is outside the range a `Timestamp` supports.
pub fn bson_to_timestamp(value: DateTime) -> Result<Timestamp> {
    Timestamp::from_millisecond(value.timestamp_millis())
        .map_err(|error| DocumentError::Parse(error.to_string()).into())
}

impl MongoValue for jiff::civil::Date {
    fn to_bson(&self) -> Result<Bson> {
        Ok(Bson::String(self.to_string()))
    }

    fn from_bson(value: Bson) -> Result<Self> {
        match value {
            Bson::String(text) => text.parse().map_err(|_| DocumentError::Parse(text).into()),
            other => mismatch("date string", &other),
        }
    }
}

/// UUIDs are stored as BSON binary subtype 4, MongoDB's standard UUID representation.
impl MongoValue for Uuid {
    fn to_bson(&self) -> Result<Bson> {
        Ok(Bson::Binary(Binary {
            subtype: BinarySubtype::Uuid,
            bytes: self.as_bytes().to_vec(),
        }))
    }

    fn from_bson(value: Bson) -> Result<Self> {
        match value {
            Bson::Binary(Binary { bytes, .. }) => Uuid::from_slice(&bytes)
                .map_err(|error| DocumentError::Parse(error.to_string()).into()),
            Bson::String(text) => {
                Uuid::parse_str(&text).map_err(|_| DocumentError::Parse(text).into())
            }
            other => mismatch("UUID", &other),
        }
    }

    fn from_input(input: &InputValue) -> Option<Bson> {
        Uuid::parse_str(input.as_str()?).ok()?.to_bson().ok()
    }
}

/// ULIDs are stored as their 26-character string, which sorts in creation order.
impl MongoValue for ulid::Ulid {
    fn to_bson(&self) -> Result<Bson> {
        Ok(Bson::String(self.to_string()))
    }

    fn from_bson(value: Bson) -> Result<Self> {
        match value {
            Bson::String(text) => {
                ulid::Ulid::from_string(&text).map_err(|_| DocumentError::Parse(text).into())
            }
            other => mismatch("ULID string", &other),
        }
    }
}

impl MongoValue for PasswordHash {
    fn to_bson(&self) -> Result<Bson> {
        Ok(Bson::String(self.as_str().to_owned()))
    }

    fn from_bson(value: Bson) -> Result<Self> {
        String::from_bson(value).map(PasswordHash::from)
    }
}

impl MongoValue for RememberToken {
    fn to_bson(&self) -> Result<Bson> {
        Ok(Bson::String(self.as_str().to_owned()))
    }

    fn from_bson(value: Bson) -> Result<Self> {
        String::from_bson(value).map(RememberToken::from)
    }
}

impl MongoValue for Bson {
    fn to_bson(&self) -> Result<Bson> {
        Ok(self.clone())
    }

    fn from_bson(value: Bson) -> Result<Self> {
        Ok(value)
    }

    fn missing() -> Option<Self> {
        Some(Bson::Null)
    }
}

impl MongoValue for Document {
    fn to_bson(&self) -> Result<Bson> {
        Ok(Bson::Document(self.clone()))
    }

    fn from_bson(value: Bson) -> Result<Self> {
        match value {
            Bson::Document(document) => Ok(document),
            other => mismatch("document", &other),
        }
    }
}

impl MongoValue for serde_json::Value {
    fn to_bson(&self) -> Result<Bson> {
        serde_to_bson(self)
    }

    fn from_bson(value: Bson) -> Result<Self> {
        serde_from_bson(value)
    }

    fn missing() -> Option<Self> {
        Some(serde_json::Value::Null)
    }
}

impl<T: MongoValue> MongoValue for Option<T> {
    fn to_bson(&self) -> Result<Bson> {
        match self {
            Some(value) => value.to_bson(),
            None => Ok(Bson::Null),
        }
    }

    fn from_bson(value: Bson) -> Result<Self> {
        match value {
            Bson::Null | Bson::Undefined => Ok(None),
            value => T::from_bson(value).map(Some),
        }
    }

    fn missing() -> Option<Self> {
        Some(None)
    }

    fn from_input(input: &InputValue) -> Option<Bson> {
        match input {
            InputValue::Null => Some(Bson::Null),
            other => T::from_input(other),
        }
    }
}

impl<T: MongoValue> MongoValue for Box<T> {
    fn to_bson(&self) -> Result<Bson> {
        (**self).to_bson()
    }

    fn from_bson(value: Bson) -> Result<Self> {
        T::from_bson(value).map(Box::new)
    }

    fn missing() -> Option<Self> {
        T::missing().map(Box::new)
    }

    fn from_input(input: &InputValue) -> Option<Bson> {
        T::from_input(input)
    }
}

impl<T: MongoValue> MongoValue for Vec<T> {
    fn to_bson(&self) -> Result<Bson> {
        self.iter()
            .map(MongoValue::to_bson)
            .collect::<Result<_>>()
            .map(Bson::Array)
    }

    fn from_bson(value: Bson) -> Result<Self> {
        match value {
            Bson::Array(items) => items.into_iter().map(T::from_bson).collect(),
            Bson::Null => Ok(Vec::new()),
            other => mismatch("array", &other),
        }
    }

    fn missing() -> Option<Self> {
        Some(Vec::new())
    }

    fn from_input(input: &InputValue) -> Option<Bson> {
        match input {
            InputValue::Array(items) => items
                .iter()
                .map(T::from_input)
                .collect::<Option<_>>()
                .map(Bson::Array),
            other => T::from_input(other),
        }
    }
}

macro_rules! map {
    ($map:ident) => {
        impl<T: MongoValue> MongoValue for $map<String, T> {
            fn to_bson(&self) -> Result<Bson> {
                let mut document = Document::new();
                for (key, value) in self {
                    document.insert(key.clone(), value.to_bson()?);
                }
                Ok(Bson::Document(document))
            }

            fn from_bson(value: Bson) -> Result<Self> {
                match value {
                    Bson::Document(document) => document
                        .into_iter()
                        .map(|(key, value)| Ok((key, T::from_bson(value)?)))
                        .collect(),
                    Bson::Null => Ok(Self::new()),
                    other => mismatch("document", &other),
                }
            }

            fn missing() -> Option<Self> {
                Some(Self::new())
            }
        }
    };
}

map!(BTreeMap);
map!(HashMap);

/// Store a value through its serde implementation, for fields marked `#[field(serde)]`.
///
/// # Errors
///
/// Fails when serde can't represent the value as BSON.
pub fn serde_to_bson<T: Serialize>(value: &T) -> Result<Bson> {
    bson::serialize_to_bson(value).map_err(|error| DocumentError::Serde(error.to_string()).into())
}

/// Read a value through its serde implementation, for fields marked `#[field(serde)]`.
///
/// # Errors
///
/// Fails when the stored BSON doesn't deserialize to `T`.
pub fn serde_from_bson<T: DeserializeOwned>(value: Bson) -> Result<T> {
    bson::deserialize_from_bson(value)
        .map_err(|error| DocumentError::Serde(error.to_string()).into())
}

/// A value that can be compared with a field of type `T` in a query, such as `&str` for a `String`
/// field or `i32` for an `i64` field.
pub trait IntoValue<T> {
    /// Convert the value to the BSON that a field of type `T` is stored as.
    ///
    /// # Errors
    ///
    /// Fails when the value can't be represented as BSON.
    fn into_bson(self) -> Result<Bson>;
}

impl<T: MongoValue> IntoValue<T> for T {
    fn into_bson(self) -> Result<Bson> {
        self.to_bson()
    }
}

impl<T: MongoValue> IntoValue<T> for &T {
    fn into_bson(self) -> Result<Bson> {
        self.to_bson()
    }
}

impl<T: MongoValue> IntoValue<Option<T>> for T {
    fn into_bson(self) -> Result<Bson> {
        self.to_bson()
    }
}

impl<T: MongoValue> IntoValue<Option<T>> for &T {
    fn into_bson(self) -> Result<Bson> {
        self.to_bson()
    }
}

impl IntoValue<String> for &str {
    fn into_bson(self) -> Result<Bson> {
        Ok(Bson::String(self.to_owned()))
    }
}

impl IntoValue<Option<String>> for &str {
    fn into_bson(self) -> Result<Bson> {
        Ok(Bson::String(self.to_owned()))
    }
}

macro_rules! widen {
    ($($from:ty => $to:ty),*) => {$(
        impl IntoValue<$to> for $from {
            fn into_bson(self) -> Result<Bson> {
                <$to>::from(self).to_bson()
            }
        }
        impl IntoValue<Option<$to>> for $from {
            fn into_bson(self) -> Result<Bson> {
                <$to>::from(self).to_bson()
            }
        }
    )*};
}

widen!(i32 => i64, u32 => i64, i16 => i64, u16 => i64, i8 => i64, u8 => i64, i32 => f64, f32 => f64);

/// A value being written to a field: ready now, or computed when the write runs, as a password is
/// hashed.
pub enum Pending {
    /// The value's BSON, or the error converting it.
    Ready(Result<Bson>),
    /// A value that's computed asynchronously.
    Later(Pin<Box<dyn Future<Output = Result<Bson>> + Send>>),
}

impl Pending {
    pub(crate) async fn resolve(self) -> Result<Bson> {
        match self {
            Self::Ready(value) => value,
            Self::Later(future) => future.await,
        }
    }
}

/// A value that can be written to a field of type `T` by a create, an update, or a [`Fill`].
///
/// Every [`IntoValue<T>`] is one. A `String` or `&str` written to a [`PasswordHash`] field is
/// hashed first, so a registration form fills a user's password directly.
///
/// [`Fill`]: crate::Fill
pub trait FillValue<T> {
    /// The value to write.
    fn into_pending(self) -> Pending;
}

impl<T, V: IntoValue<T>> FillValue<T> for V {
    fn into_pending(self) -> Pending {
        Pending::Ready(self.into_bson())
    }
}

fn hash(password: String) -> Pending {
    Pending::Later(Box::pin(async move {
        let hash = laravel::hash::make(password).await?;
        Ok(Bson::String(hash.as_str().to_owned()))
    }))
}

impl FillValue<PasswordHash> for String {
    fn into_pending(self) -> Pending {
        hash(self)
    }
}

impl FillValue<PasswordHash> for &str {
    fn into_pending(self) -> Pending {
        hash(self.to_owned())
    }
}

impl FillValue<Option<PasswordHash>> for String {
    fn into_pending(self) -> Pending {
        hash(self)
    }
}

impl FillValue<Option<PasswordHash>> for &str {
    fn into_pending(self) -> Pending {
        hash(self.to_owned())
    }
}

/// Write `value` to `document` as `stored`, for `#[document]`.
#[doc(hidden)]
pub fn __write<T: MongoValue>(
    document: &mut Document,
    collection: &'static str,
    stored: &'static str,
    value: &T,
) -> Result<()> {
    let value = value
        .to_bson()
        .map_err(|error| field_error(collection, stored, &error))?;
    document.insert(stored, value);
    Ok(())
}

/// Write `value` through serde, for `#[field(serde)]`.
#[doc(hidden)]
pub fn __write_serde<T: Serialize>(
    document: &mut Document,
    collection: &'static str,
    stored: &'static str,
    value: &T,
) -> Result<()> {
    let value = serde_to_bson(value).map_err(|error| field_error(collection, stored, &error))?;
    document.insert(stored, value);
    Ok(())
}

/// Read `stored` from `document`, for `#[document]`.
#[doc(hidden)]
pub fn __read<T: MongoValue>(
    document: &mut Document,
    collection: &'static str,
    stored: &'static str,
) -> Result<T> {
    match document.remove(stored) {
        Some(value) => T::from_bson(value).map_err(|error| field_error(collection, stored, &error)),
        None => T::missing().ok_or_else(|| {
            DocumentError::MissingField {
                collection,
                field: stored,
            }
            .into()
        }),
    }
}

/// Read `stored`, or the default when it's missing, for `#[field(default)]`.
#[doc(hidden)]
pub fn __read_or_default<T: MongoValue + Default>(
    document: &mut Document,
    collection: &'static str,
    stored: &'static str,
) -> Result<T> {
    match document.remove(stored) {
        Some(value) => T::from_bson(value).map_err(|error| field_error(collection, stored, &error)),
        None => Ok(T::default()),
    }
}

/// Read `stored` through serde, for `#[field(serde)]`. A missing field reads as null, so an
/// `Option` is `None`.
#[doc(hidden)]
pub fn __read_serde<T: DeserializeOwned>(
    document: &mut Document,
    collection: &'static str,
    stored: &'static str,
    default: Option<fn() -> T>,
) -> Result<T> {
    match (document.remove(stored), default) {
        (Some(value), _) => {
            serde_from_bson(value).map_err(|error| field_error(collection, stored, &error))
        }
        (None, Some(default)) => Ok(default()),
        (None, None) => serde_from_bson(Bson::Null).map_err(|_| {
            DocumentError::MissingField {
                collection,
                field: stored,
            }
            .into()
        }),
    }
}

/// Convert an embedded document's BSON, for `#[document(embedded)]`.
#[doc(hidden)]
pub fn __embedded(value: Bson, name: &'static str) -> Result<Document> {
    match value {
        Bson::Document(document) => Ok(document),
        other => mismatch(&format!("embedded `{name}` document"), &other),
    }
}

fn field_error(
    collection: &'static str,
    field: &'static str,
    error: &laravel::Error,
) -> laravel::Error {
    DocumentError::Field {
        collection,
        field,
        message: error.to_string(),
    }
    .into()
}

/// Store your own types through their serde implementations, so they work everywhere a
/// [`MongoValue`] does: as document fields, in filters, and in writes.
///
/// ```ignore
/// #[derive(Serialize, Deserialize)]
/// #[serde(rename_all = "snake_case")]
/// pub enum Status { Draft, Published }
///
/// laravel_mongodb::serde_value!(Status);
///
/// Post::query().filter(Post::status.eq(Status::Published))
/// ```
#[macro_export]
macro_rules! serde_value {
    ($($ty:ty),+ $(,)?) => {$(
        impl $crate::MongoValue for $ty {
            fn to_bson(&self) -> $crate::Result<$crate::bson::Bson> {
                $crate::__private::serde_to_bson(self)
            }

            fn from_bson(value: $crate::bson::Bson) -> $crate::Result<Self> {
                $crate::__private::serde_from_bson(value)
            }
        }
    )+};
}

fn parse_object_id(hex: &str) -> Pending {
    Pending::Ready(ObjectId::parse_str(hex).map(Bson::ObjectId).map_err(|_| {
        laravel::Error::new(
            laravel::http::StatusCode::UNPROCESSABLE_ENTITY,
            DocumentError::Parse(hex.to_owned()),
        )
    }))
}

/// A form's string fills an [`ObjectId`] field: forms can't hold object IDs directly, so they
/// take the hex string, which [`Exists`](crate::validation::Exists) can check first.
impl FillValue<ObjectId> for String {
    fn into_pending(self) -> Pending {
        parse_object_id(&self)
    }
}

impl FillValue<ObjectId> for &str {
    fn into_pending(self) -> Pending {
        parse_object_id(self)
    }
}

impl FillValue<Option<ObjectId>> for String {
    fn into_pending(self) -> Pending {
        parse_object_id(&self)
    }
}

impl FillValue<Option<ObjectId>> for Option<String> {
    fn into_pending(self) -> Pending {
        match self {
            Some(hex) => parse_object_id(&hex),
            None => Pending::Ready(Ok(Bson::Null)),
        }
    }
}
