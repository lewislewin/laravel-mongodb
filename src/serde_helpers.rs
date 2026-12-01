//! Serde helpers that `#[document]` applies when it derives `Serialize`, so that responses carry
//! object IDs as plain hex strings rather than `{"$oid": ".."}`.

use bson::oid::ObjectId;
use serde::Serializer;
use serde::ser::SerializeSeq;

/// Serialize an [`ObjectId`] as its hex string.
///
/// # Errors
///
/// Fails when the serializer does.
pub fn object_id<S: Serializer>(id: &ObjectId, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&id.to_hex())
}

/// Serialize an optional [`ObjectId`] as its hex string or `null`.
///
/// # Errors
///
/// Fails when the serializer does.
pub fn option_object_id<S: Serializer>(
    id: &Option<ObjectId>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match id {
        Some(id) => serializer.serialize_str(&id.to_hex()),
        None => serializer.serialize_none(),
    }
}

/// Serialize a list of [`ObjectId`]s as hex strings.
///
/// # Errors
///
/// Fails when the serializer does.
pub fn vec_object_id<S: Serializer>(ids: &[ObjectId], serializer: S) -> Result<S::Ok, S::Error> {
    let mut seq = serializer.serialize_seq(Some(ids.len()))?;
    for id in ids {
        seq.serialize_element(&id.to_hex())?;
    }
    seq.end()
}
