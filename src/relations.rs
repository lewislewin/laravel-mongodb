//! Relationships between documents.
//!
//! MongoDB favours embedding: a `Vec<Comment>` field of an `#[document(embedded)]` struct is
//! stored inside the post and needs no relationship at all. For documents in their own
//! collections, these helpers follow references:
//!
//! ```ignore
//! // A post's author, through `Post::author_id`.
//! let author: Option<User> = post.belongs_to(Post::author_id).await?;
//!
//! // A user's posts, as a query to refine.
//! let posts = user.has_many(Post::author_id).latest().get().await?;
//!
//! // Many posts with their authors, in two queries rather than one per post.
//! let posts: Vec<(Post, Option<User>)> = Post::query().with_one(Post::author_id).await?;
//! ```

use std::collections::HashMap;

use bson::{Bson, Document as BsonDocument, doc};

use crate::document::{Document, Field};
use crate::error::Result;
use crate::query::{Filter, Query, lookup};
use crate::value::{IntoValue, MongoValue};

fn identity(value: &Bson) -> String {
    value.to_string()
}

fn keys_of(documents: &[BsonDocument], field: &str) -> Vec<Bson> {
    let mut seen = HashMap::new();
    for document in documents {
        match lookup(document, field) {
            Some(Bson::Array(items)) => {
                for item in items {
                    seen.entry(identity(&item)).or_insert(item);
                }
            }
            Some(Bson::Null) | None => {}
            Some(value) => {
                seen.entry(identity(&value)).or_insert(value);
            }
        }
    }
    seen.into_values().collect()
}

impl<D: Document> Query<D> {
    /// The matching documents, each with the `R` its `foreign_key` field refers to, loaded in a
    /// second query rather than one per document.
    ///
    /// # Errors
    ///
    /// Fails when a query can't run or a document doesn't fit its type.
    pub async fn with_one<R: Document, T>(
        self,
        foreign_key: Field<D, T>,
    ) -> Result<Vec<(D, Option<R>)>> {
        let documents = self.get_raw().await?;
        let keys = keys_of(&documents, foreign_key.name());
        let mut related: HashMap<String, R> = HashMap::new();
        if !keys.is_empty() {
            let query = Query::<R>::new().filter(Filter::raw(doc! { "_id": { "$in": keys } }));
            for document in query.get_raw().await? {
                let key = document.get("_id").map(identity).unwrap_or_default();
                related.insert(key, R::from_document(document)?);
            }
        }
        documents
            .into_iter()
            .map(|document| {
                let found = lookup(&document, foreign_key.name())
                    .and_then(|key| related.get(&identity(&key)).cloned());
                Ok((D::from_document(document)?, found))
            })
            .collect()
    }

    /// The matching documents, each with the `R`s whose `foreign_key` field refers to it, loaded in
    /// a second query rather than one per document.
    ///
    /// # Errors
    ///
    /// Fails when a query can't run or a document doesn't fit its type.
    pub async fn with_many<R: Document, T>(
        self,
        foreign_key: Field<R, T>,
    ) -> Result<Vec<(D, Vec<R>)>> {
        let documents = self.get_raw().await?;
        let keys = keys_of(&documents, "_id");
        let mut related: HashMap<String, Vec<R>> = HashMap::new();
        if !keys.is_empty() {
            let query =
                Query::<R>::new().filter(Filter::raw(doc! { foreign_key.name(): { "$in": keys } }));
            for document in query.get_raw().await? {
                let owners = match lookup(&document, foreign_key.name()) {
                    Some(Bson::Array(items)) => items,
                    Some(value) => vec![value],
                    None => Vec::new(),
                };
                let item = R::from_document(document)?;
                for owner in owners {
                    related
                        .entry(identity(&owner))
                        .or_default()
                        .push(item.clone());
                }
            }
        }
        documents
            .into_iter()
            .map(|document| {
                let key = document.get("_id").map(identity).unwrap_or_default();
                Ok((
                    D::from_document(document)?,
                    related.remove(&key).unwrap_or_default(),
                ))
            })
            .collect()
    }
}

/// Relationship methods on every document. `#[document]` adds them as inherent methods, so this
/// trait rarely needs importing.
pub trait Relations: Document {
    /// The `R`s whose `foreign_key` field holds this document's key, as a query to refine.
    fn has_many<R: Document, T>(&self, foreign_key: Field<R, T>) -> Query<R>
    where
        for<'k> &'k Self::Key: IntoValue<T>,
    {
        Query::new().filter(foreign_key.eq(self.key()))
    }

    /// The `R` that this document's `local_key` field refers to.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run or the document doesn't fit `R`.
    fn belongs_to<R: Document, T: Send>(
        &self,
        local_key: Field<Self, T>,
    ) -> impl Future<Output = Result<Option<R>>> + Send {
        let key = self
            .to_document()
            .map(|document| lookup(&document, local_key.name()));
        async move {
            match key? {
                None | Some(Bson::Null) => Ok(None),
                Some(key) => {
                    Query::<R>::new()
                        .filter(Filter::raw(doc! { "_id": key }))
                        .first()
                        .await
                }
            }
        }
    }

    /// The `R`s whose keys this document's list field `local_keys` holds.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run or a document doesn't fit `R`.
    fn belongs_to_many<R: Document, E: MongoValue + Send>(
        &self,
        local_keys: Field<Self, Vec<E>>,
    ) -> impl Future<Output = Result<Vec<R>>> + Send {
        let keys = self
            .to_document()
            .map(|document| lookup(&document, local_keys.name()));
        async move {
            match keys? {
                Some(Bson::Array(keys)) if !keys.is_empty() => {
                    Query::<R>::new()
                        .filter(Filter::raw(doc! { "_id": { "$in": keys } }))
                        .get()
                        .await
                }
                _ => Ok(Vec::new()),
            }
        }
    }
}

impl<D: Document> Relations for D {}
