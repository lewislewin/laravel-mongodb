//! Route model binding for documents.

use bson::{Bson, doc};
use laravel::routing::__Parameter;

use crate::document::Document;
use crate::error::Result;
use crate::query::{Filter, Query};

/// Find the document a route parameter names: by key for `{post}`, or by a field for
/// `{post:slug}`. A key that doesn't parse, or names no document, responds with `404`.
#[doc(hidden)]
pub async fn find_in_route<D: Document>(param: &__Parameter) -> Result<Option<D>> {
    match &param.field {
        Some(field) => {
            let Some(stored) = D::stored_name(field) else {
                return Err(laravel::Error::msg(format!(
                    "a `{}` route can't find `{}` documents by `{field}`, which isn't one of its fields",
                    param.name,
                    D::COLLECTION
                )));
            };
            let value = match param.value.parse::<i64>() {
                Ok(number) => {
                    Bson::Array(vec![Bson::String(param.value.clone()), Bson::Int64(number)])
                }
                Err(_) => Bson::Array(vec![Bson::String(param.value.clone())]),
            };
            Query::<D>::new()
                .filter(Filter::raw(doc! { stored: { "$in": value } }))
                .first()
                .await
        }
        None => match parse_key::<D::Key>(&param.value) {
            Some(key) => Query::<D>::new().find(&key).await,
            None => Ok(None),
        },
    }
}

/// Parse a route parameter as a key: as a string first, such as an object ID's hex, then as a
/// number.
fn parse_key<K: serde::de::DeserializeOwned>(value: &str) -> Option<K> {
    serde_json::from_value(serde_json::Value::String(value.to_owned()))
        .ok()
        .or_else(|| {
            serde_json::from_str::<serde_json::Number>(value)
                .ok()
                .and_then(|n| serde_json::from_value(serde_json::Value::Number(n)).ok())
        })
}
