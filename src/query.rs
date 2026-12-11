//! Filters, sorts, and the query builder.

use std::fmt;
use std::future::IntoFuture as _;
use std::marker::PhantomData;
use std::ops::{BitAnd, BitOr, Not};

use bson::{Bson, Document as BsonDocument, doc};
use futures_util::{Stream, StreamExt};
use laravel::pagination::{Paginator, current_page};

use crate::document::{Document, Field, collection, now_bson};
use crate::error::{DocumentNotFound, QueryError, Result};
use crate::telemetry::traced;
use crate::value::{IntoValue, MongoValue};
use crate::write::MassUpdate;

/// A MongoDB filter, built from typed fields (`Post::title.eq("Hello")`) and combined with `&`,
/// `|`, and `!`.
#[derive(Clone, Default)]
pub struct Filter {
    document: BsonDocument,
    error: Option<QueryError>,
}

impl fmt::Debug for Filter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.error {
            Some(error) => write!(f, "Filter({error})"),
            None => write!(f, "Filter({})", self.document),
        }
    }
}

impl Filter {
    /// A filter written as a BSON document, such as `doc! { "views": { "$gt": 10 } }`.
    #[must_use]
    pub const fn raw(document: BsonDocument) -> Self {
        Self {
            document,
            error: None,
        }
    }

    /// A filter that matches every document.
    #[must_use]
    pub fn everything() -> Self {
        Self::default()
    }

    /// A filter that failed to build. Running it returns the error.
    #[must_use]
    pub fn invalid(error: impl fmt::Display) -> Self {
        Self {
            document: BsonDocument::new(),
            error: Some(QueryError(error.to_string())),
        }
    }

    /// Documents that match every filter.
    #[must_use]
    pub fn all(filters: impl IntoIterator<Item = Self>) -> Self {
        filters
            .into_iter()
            .fold(Self::everything(), |all, filter| all & filter)
    }

    /// Documents that match any of the filters. No filters match no documents.
    #[must_use]
    pub fn any(filters: impl IntoIterator<Item = Self>) -> Self {
        let mut error = None;
        let mut documents = Vec::new();
        for filter in filters {
            match filter.into_document() {
                Ok(document) => documents.push(Bson::Document(document)),
                Err(failed) => error = Some(failed),
            }
        }
        match error {
            Some(error) => Self::invalid(error),
            None if documents.is_empty() => Self::raw(doc! { "_id": { "$exists": false } }),
            None => Self::raw(doc! { "$or": documents }),
        }
    }

    /// Whether the filter matches every document.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.error.is_none() && self.document.is_empty()
    }

    /// The filter as a BSON document.
    ///
    /// # Errors
    ///
    /// Fails when a value in the filter couldn't be converted to BSON.
    pub fn into_document(self) -> Result<BsonDocument, QueryError> {
        match self.error {
            Some(error) => Err(error),
            None => Ok(self.document),
        }
    }
}

impl BitAnd for Filter {
    type Output = Self;

    fn bitand(self, other: Self) -> Self {
        if let Some(error) = self.error.clone().or_else(|| other.error.clone()) {
            return Self {
                document: BsonDocument::new(),
                error: Some(error),
            };
        }
        if self.document.is_empty() {
            return other;
        }
        if other.document.is_empty() {
            return self;
        }
        let mut clauses = Vec::new();
        for document in [self.document, other.document] {
            match document.get_array("$and") {
                Ok(inner) if document.len() == 1 => clauses.extend(inner.iter().cloned()),
                _ => clauses.push(Bson::Document(document)),
            }
        }
        Self::raw(doc! { "$and": clauses })
    }
}

impl BitOr for Filter {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        if self.is_empty() || other.is_empty() {
            return Self::everything();
        }
        Self::any([self, other])
    }
}

impl Not for Filter {
    type Output = Self;

    fn not(self) -> Self {
        match self.into_document() {
            Ok(document) if document.is_empty() => Self::raw(doc! { "_id": { "$exists": false } }),
            Ok(document) => Self::raw(doc! { "$nor": [document] }),
            Err(error) => Self::invalid(error),
        }
    }
}

impl From<BsonDocument> for Filter {
    fn from(document: BsonDocument) -> Self {
        Self::raw(document)
    }
}

/// A sort order, such as `Post::created_at.desc()`. Combine sorts with `.then(..)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sort(BsonDocument);

impl Sort {
    /// Sort by `field`, `1` for ascending and `-1` for descending.
    #[must_use]
    pub fn by(field: impl Into<String>, direction: i32) -> Self {
        let mut document = BsonDocument::new();
        document.insert(field.into(), direction);
        Self(document)
    }

    /// Break ties with another sort.
    #[must_use]
    pub fn then(mut self, other: Self) -> Self {
        self.0.extend(other.0);
        self
    }

    /// The sort as a BSON document.
    #[must_use]
    pub fn into_document(self) -> BsonDocument {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trashed {
    Without,
    With,
    Only,
}

/// A query for documents of type `D`, started with `Post::query()`.
///
/// ```ignore
/// let posts = Post::query()
///     .filter(Post::published.eq(true) & Post::tags.contains("rust"))
///     .order_by(Post::created_at.desc())
///     .limit(10)
///     .get()
///     .await?;
/// ```
pub struct Query<D> {
    filter: Filter,
    sort: BsonDocument,
    skip: Option<u64>,
    limit: Option<i64>,
    trashed: Trashed,
    marker: PhantomData<fn() -> D>,
}

impl<D> Clone for Query<D> {
    fn clone(&self) -> Self {
        Self {
            filter: self.filter.clone(),
            sort: self.sort.clone(),
            skip: self.skip,
            limit: self.limit,
            trashed: self.trashed,
            marker: PhantomData,
        }
    }
}

impl<D> fmt::Debug for Query<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Query")
            .field("filter", &self.filter)
            .field("sort", &self.sort)
            .field("skip", &self.skip)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

impl<D: Document> Default for Query<D> {
    fn default() -> Self {
        Self::new()
    }
}

impl<D: Document> Query<D> {
    /// A query for every document of type `D`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            filter: Filter::everything(),
            sort: BsonDocument::new(),
            skip: None,
            limit: None,
            trashed: Trashed::Without,
            marker: PhantomData,
        }
    }

    /// Keep the documents that also match `filter`.
    #[must_use]
    pub fn filter(mut self, filter: impl Into<Filter>) -> Self {
        self.filter = self.filter & filter.into();
        self
    }

    /// Keep the documents that match the filter so far, or `filter`.
    #[must_use]
    pub fn or_filter(mut self, filter: impl Into<Filter>) -> Self {
        self.filter = self.filter | filter.into();
        self
    }

    /// Keep the documents whose `field` equals `value`, as Eloquent's `where` does.
    #[must_use]
    pub fn where_eq<T>(self, field: Field<D, T>, value: impl IntoValue<T>) -> Self {
        self.filter(field.eq(value))
    }

    /// Apply `build` when `condition` holds, for filters that depend on the request.
    #[must_use]
    pub fn when(self, condition: bool, build: impl FnOnce(Self) -> Self) -> Self {
        if condition { build(self) } else { self }
    }

    /// Sort by `sort`, after any earlier sorts.
    #[must_use]
    pub fn order_by(mut self, sort: Sort) -> Self {
        self.sort.extend(sort.into_document());
        self
    }

    /// Newest first, by the creation timestamp, or by `_id` for documents without one.
    #[must_use]
    pub fn latest(self) -> Self {
        let field = D::CREATED_AT.unwrap_or("_id");
        self.order_by(Sort::by(field, -1))
    }

    /// Oldest first, by the creation timestamp, or by `_id` for documents without one.
    #[must_use]
    pub fn oldest(self) -> Self {
        let field = D::CREATED_AT.unwrap_or("_id");
        self.order_by(Sort::by(field, 1))
    }

    /// Skip the first `count` documents.
    #[must_use]
    pub const fn skip(mut self, count: u64) -> Self {
        self.skip = Some(count);
        self
    }

    /// Return at most `count` documents.
    #[must_use]
    pub fn limit(mut self, count: u64) -> Self {
        self.limit = Some(i64::try_from(count).unwrap_or(i64::MAX));
        self
    }

    /// Include soft deleted documents.
    #[must_use]
    pub const fn with_trashed(mut self) -> Self {
        self.trashed = Trashed::With;
        self
    }

    /// Only soft deleted documents.
    #[must_use]
    pub const fn only_trashed(mut self) -> Self {
        self.trashed = Trashed::Only;
        self
    }

    /// The query's filter, as MongoDB receives it, including the soft delete condition.
    ///
    /// # Errors
    ///
    /// Fails when a value in the filter couldn't be converted to BSON.
    pub fn to_filter(&self) -> Result<BsonDocument> {
        let mut filter = self.filter.clone();
        if let Some(deleted_at) = D::DELETED_AT {
            filter = filter
                & match self.trashed {
                    Trashed::Without => Filter::raw(doc! { deleted_at: Bson::Null }),
                    Trashed::Only => Filter::raw(doc! { deleted_at: { "$ne": Bson::Null } }),
                    Trashed::With => Filter::everything(),
                };
        }
        Ok(filter.into_document()?)
    }

    fn find_action<'a>(
        &self,
        collection: &'a mongodb::Collection<BsonDocument>,
    ) -> Result<mongodb::action::Find<'a, BsonDocument>> {
        let mut find = collection.find(self.to_filter()?);
        if !self.sort.is_empty() {
            find = find.sort(self.sort.clone());
        }
        if let Some(skip) = self.skip {
            find = find.skip(skip);
        }
        if let Some(limit) = self.limit {
            find = find.limit(limit);
        }
        Ok(find)
    }

    /// The matching documents as raw BSON.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run.
    pub async fn get_raw(&self) -> Result<Vec<BsonDocument>> {
        let collection = collection::<D>().await?;
        let find = self.find_action(&collection)?;
        // The span covers every batch, not only the first.
        crate::transaction::collect!(D, &collection, "find", find)
    }

    /// The matching documents.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run or a document doesn't fit `D`.
    pub async fn get(self) -> Result<Vec<D>> {
        self.get_raw()
            .await?
            .into_iter()
            .map(D::from_document)
            .collect()
    }

    /// Stream the matching documents without holding them all in memory.
    ///
    /// In a transaction, the documents are read before the stream is returned: a session's
    /// cursor borrows the session, which the transaction's other operations need.
    ///
    /// # Errors
    ///
    /// Fails when the query can't start. Each item fails when its document doesn't fit `D`.
    pub async fn cursor(self) -> Result<impl Stream<Item = Result<D>> + Send + Unpin> {
        if crate::transaction::in_transaction(D::CONNECTION) {
            let documents = self.get_raw().await?;
            return Ok(futures_util::stream::iter(documents)
                .map(D::from_document)
                .left_stream());
        }
        let collection = collection::<D>().await?;
        let find = self.find_action(&collection)?;
        // The span covers the first batch; later batches load as the stream is read.
        let cursor = traced(&collection, "find", find.into_future()).await?;
        Ok(cursor
            .map(|document| D::from_document(document?))
            .right_stream())
    }

    /// The first matching document.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run or the document doesn't fit `D`.
    pub async fn first(self) -> Result<Option<D>> {
        Ok(self.limit(1).get().await?.into_iter().next())
    }

    /// The first matching document, or a `404` error.
    ///
    /// # Errors
    ///
    /// Fails with `404 Not Found` when no document matches.
    pub async fn first_or_fail(self) -> Result<D> {
        self.first()
            .await?
            .ok_or_else(|| DocumentNotFound::error(D::COLLECTION))
    }

    /// The matching document whose `_id` is `key`.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run or the document doesn't fit `D`.
    pub async fn find(self, key: impl IntoValue<D::Key>) -> Result<Option<D>> {
        let key = key.into_bson()?;
        self.filter(Filter::raw(doc! { "_id": key })).first().await
    }

    /// How many documents match. The query's skip and limit don't apply.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run.
    pub async fn count(&self) -> Result<u64> {
        let collection = collection::<D>().await?;
        let count = collection.count_documents(self.to_filter()?);
        crate::transaction::run!(D, &collection, "aggregate", count)
    }

    /// Whether any document matches.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run.
    pub async fn exists(&self) -> Result<bool> {
        let collection = collection::<D>().await?;
        let find = collection
            .find_one(self.to_filter()?)
            .projection(doc! { "_id": 1 });
        Ok(crate::transaction::run!(D, &collection, "find", find)?.is_some())
    }

    /// Whether no document matches.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run.
    pub async fn doesnt_exist(&self) -> Result<bool> {
        Ok(!self.exists().await?)
    }

    /// One field of each matching document, in the query's order.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run or a value doesn't fit `T`.
    pub async fn pluck<T: MongoValue>(self, field: Field<D, T>) -> Result<Vec<T>> {
        self.get_raw()
            .await?
            .into_iter()
            .map(|document| match lookup(&document, field.name()) {
                Some(value) => T::from_bson(value),
                None => T::missing()
                    .ok_or_else(|| laravel::Error::msg(format!("no `{}` field", field.name()))),
            })
            .collect()
    }

    /// The distinct values of a field among the matching documents.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run or a value doesn't fit `T`.
    pub async fn distinct<T: MongoValue>(&self, field: Field<D, T>) -> Result<Vec<T>> {
        let collection = collection::<D>().await?;
        let distinct = collection.distinct(field.name(), self.to_filter()?);
        let values = crate::transaction::run!(D, &collection, "distinct", distinct)?;
        values.into_iter().map(T::from_bson).collect()
    }

    async fn group(&self, accumulator: &str, field: &str) -> Result<Option<Bson>> {
        let pipeline = [
            doc! { "$match": self.to_filter()? },
            doc! { "$group": { "_id": Bson::Null, "value": { accumulator: format!("${field}") } } },
        ];
        let collection = collection::<D>().await?;
        let aggregate = collection.aggregate(pipeline);
        let first = crate::transaction::collect!(D, &collection, "aggregate", aggregate)?
            .into_iter()
            .next();
        Ok(match first {
            Some(mut document) => document
                .remove("value")
                .filter(|value| *value != Bson::Null),
            None => None,
        })
    }

    /// The sum of a numeric field over the matching documents.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run.
    pub async fn sum<T>(&self, field: Field<D, T>) -> Result<f64> {
        self.group("$sum", field.name())
            .await?
            .map_or(Ok(0.0), f64::from_bson)
    }

    /// The average of a numeric field over the matching documents, or `None` when none match.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run.
    pub async fn avg<T>(&self, field: Field<D, T>) -> Result<Option<f64>> {
        self.group("$avg", field.name())
            .await?
            .map(f64::from_bson)
            .transpose()
    }

    /// The lowest value of a field among the matching documents.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run or the value doesn't fit `T`.
    pub async fn min<T: MongoValue>(&self, field: Field<D, T>) -> Result<Option<T>> {
        self.group("$min", field.name())
            .await?
            .map(T::from_bson)
            .transpose()
    }

    /// The highest value of a field among the matching documents.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run or the value doesn't fit `T`.
    pub async fn max<T: MongoValue>(&self, field: Field<D, T>) -> Result<Option<T>> {
        self.group("$max", field.name())
            .await?
            .map(T::from_bson)
            .transpose()
    }

    /// One page of the matching documents, for the page the request's `?page=` names. The
    /// paginator serializes to Laravel's pagination JSON and renders page links.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run or a document doesn't fit `D`.
    pub async fn paginate(self, per_page: u64) -> Result<Paginator<D>> {
        let per_page = per_page.max(1);
        let page = current_page();
        let total = self.count().await?;
        let items = self
            .skip((page - 1).saturating_mul(per_page))
            .limit(per_page)
            .get()
            .await?;
        Ok(Paginator::new(items, total, per_page, page))
    }

    /// Delete the matching documents, or mark them deleted for a document with soft deletes, and
    /// return how many there were.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run.
    pub async fn delete(self) -> Result<u64> {
        let filter = self.to_filter()?;
        let collection = collection::<D>().await?;
        if let Some(deleted_at) = D::DELETED_AT {
            let update =
                collection.update_many(filter, doc! { "$set": { deleted_at: now_bson() } });
            return Ok(crate::transaction::run!(D, &collection, "update", update)?.modified_count);
        }
        let delete = collection.delete_many(filter);
        Ok(crate::transaction::run!(D, &collection, "delete", delete)?.deleted_count)
    }

    /// Delete the matching documents for good, even with soft deletes.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run.
    pub async fn force_delete(self) -> Result<u64> {
        let collection = collection::<D>().await?;
        let delete = collection.delete_many(self.to_filter()?);
        Ok(crate::transaction::run!(D, &collection, "delete", delete)?.deleted_count)
    }

    /// Restore the matching soft deleted documents.
    ///
    /// # Errors
    ///
    /// Fails when the query can't run.
    pub async fn restore(self) -> Result<u64> {
        let Some(deleted_at) = D::DELETED_AT else {
            return Ok(0);
        };
        let filter = self.only_trashed().to_filter()?;
        let collection = collection::<D>().await?;
        let update = collection.update_many(filter, doc! { "$set": { deleted_at: Bson::Null } });
        Ok(crate::transaction::run!(D, &collection, "update", update)?.modified_count)
    }

    /// Update every matching document:
    /// `Post::query().filter(..).update().set(Post::published, true).await?`.
    #[must_use]
    pub fn update(self) -> MassUpdate<D> {
        MassUpdate::new(self)
    }
}

/// The value at a dotted path in a document.
pub(crate) fn lookup(document: &BsonDocument, path: &str) -> Option<Bson> {
    let mut parts = path.split('.');
    let mut current = document.get(parts.next()?)?.clone();
    for part in parts {
        current = match current {
            Bson::Document(inner) => inner.get(part)?.clone(),
            Bson::Array(items) => Bson::Array(
                items
                    .into_iter()
                    .filter_map(|item| match item {
                        Bson::Document(inner) => inner.get(part).cloned(),
                        _ => None,
                    })
                    .collect(),
            ),
            _ => return None,
        };
    }
    Some(current)
}
