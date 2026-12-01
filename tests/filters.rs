//! Filters compile to the BSON MongoDB receives. These tests need no database.

use laravel::time::Timestamp;
use laravel_mongodb::prelude::*;
use laravel_mongodb::{Document, MongoValue};

#[document(index("author_id", "-created_at"), unique_index("slug", "author_id"))]
pub struct Post {
    pub id: ObjectId,
    #[unique]
    pub slug: String,
    pub author_id: ObjectId,
    #[field(rename = "headline")]
    pub title: String,
    pub views: i64,
    pub tags: Vec<String>,
    pub published_at: Option<Timestamp>,
    #[index(expire_after = 3600)]
    pub created_at: Timestamp,
}

#[document(soft_deletes, collection = "archived")]
pub struct BlogEntry {
    pub id: String,
    pub deleted_at: Option<Timestamp>,
}

fn filter(filter: Filter) -> laravel_mongodb::bson::Document {
    filter.into_document().expect("a valid filter")
}

#[test]
fn fields_compare_with_typed_values() {
    assert_eq!(
        filter(Post::title.eq("Hello")),
        doc! { "headline": { "$eq": "Hello" } }
    );
    assert_eq!(
        filter(Post::views.gt(5)),
        doc! { "views": { "$gt": 5_i64 } },
        "i32 widens to the field's i64"
    );
    assert_eq!(
        filter(Post::published_at.is_null()),
        doc! { "published_at": Bson::Null }
    );
    assert_eq!(
        filter(Post::tags.contains("rust")),
        doc! { "tags": "rust" },
        "a list contains a value by equality"
    );
    assert_eq!(
        filter(Post::views.is_in([1, 2])),
        doc! { "views": { "$in": [1_i64, 2_i64] } }
    );
}

#[test]
fn filters_combine_with_operators() {
    let combined = Post::views.gt(1) & Post::views.lt(9) & Post::title.eq("A");
    assert_eq!(
        filter(combined),
        doc! { "$and": [
            { "views": { "$gt": 1_i64 } },
            { "views": { "$lt": 9_i64 } },
            { "headline": { "$eq": "A" } },
        ] },
        "nested `&`s flatten"
    );
    assert_eq!(
        filter(Post::views.eq(1) | Post::views.eq(2)),
        doc! { "$or": [ { "views": { "$eq": 1_i64 } }, { "views": { "$eq": 2_i64 } } ] }
    );
    assert_eq!(
        filter(!Post::views.eq(1)),
        doc! { "$nor": [ { "views": { "$eq": 1_i64 } } ] }
    );
    assert_eq!(
        filter(Filter::everything() & Post::views.eq(1)),
        doc! { "views": { "$eq": 1_i64 } }
    );
    assert_eq!(
        filter(Filter::any([])),
        doc! { "_id": { "$exists": false } },
        "no alternatives match nothing"
    );
}

#[test]
fn like_patterns_become_anchored_case_insensitive_regexes() {
    assert_eq!(
        filter(Post::title.like("100% re_l.")),
        doc! { "headline": { "$regex": "^100.* re.l\\.$", "$options": "i" } }
    );
    assert_eq!(
        filter(Post::slug.starts_with("a+b")),
        doc! { "slug": { "$regex": "^a\\+b", "$options": "" } }
    );
}

#[test]
fn timestamps_compare_as_bson_dates() {
    let at: Timestamp = "2026-12-01T09:00:00Z".parse().unwrap();
    let Bson::Document(condition) = filter(Post::created_at.ge(at))
        .get("created_at")
        .cloned()
        .unwrap()
    else {
        panic!("a condition document");
    };
    assert!(matches!(condition.get("$gte"), Some(Bson::DateTime(_))));
}

#[test]
fn queries_leave_out_soft_deleted_documents() {
    assert_eq!(
        BlogEntry::query().to_filter().unwrap(),
        doc! { "deleted_at": Bson::Null }
    );
    assert_eq!(
        BlogEntry::query().with_trashed().to_filter().unwrap(),
        doc! {}
    );
    assert_eq!(
        BlogEntry::query().only_trashed().to_filter().unwrap(),
        doc! { "deleted_at": { "$ne": Bson::Null } }
    );
    assert_eq!(
        Post::query().to_filter().unwrap(),
        doc! {},
        "documents without soft deletes"
    );
}

#[test]
fn document_metadata() {
    assert_eq!(Post::COLLECTION, "posts");
    assert_eq!(BlogEntry::COLLECTION, "archived");
    assert_eq!(Post::CREATED_AT, Some("created_at"));
    assert_eq!(Post::UPDATED_AT, None);
    assert_eq!(BlogEntry::DELETED_AT, Some("deleted_at"));
    assert_eq!(Post::stored_name("title"), Some("headline"));
    assert_eq!(Post::stored_name("id"), Some("_id"));
    assert_eq!(Post::stored_name("nope"), None);
    assert_eq!(<Post as laravel::routing::RouteModel>::PARAMETER, "post");
    assert_eq!(
        <BlogEntry as laravel::routing::RouteModel>::PARAMETER,
        "blog_entry"
    );

    let indexes: Vec<_> = Post::INDEXES
        .iter()
        .map(|index| (index.keys.to_vec(), index.unique))
        .collect();
    assert_eq!(
        indexes,
        [
            (vec![("slug", 1)], true),
            (vec![("created_at", 1)], false),
            (vec![("author_id", 1), ("created_at", -1)], false),
            (vec![("slug", 1), ("author_id", 1)], true),
        ]
    );
    assert_eq!(Post::INDEXES[1].expire_after_seconds, Some(3600));
    assert!(
        laravel_mongodb::indexes::registrations()
            .iter()
            .any(|registration| registration.collection == "posts"),
        "documents register themselves for `mongo:indexes`"
    );
}

#[test]
fn documents_round_trip_through_bson() {
    let post = Post {
        id: ObjectId::new(),
        slug: "hello".into(),
        author_id: ObjectId::new(),
        title: "Hello".into(),
        views: 3,
        tags: vec!["a".into()],
        published_at: None,
        created_at: "2026-12-01T09:00:00.5Z".parse().unwrap(),
    };
    let stored = post.to_document().unwrap();
    assert_eq!(stored.get_object_id("_id").unwrap(), post.id);
    assert_eq!(stored.get_str("headline").unwrap(), "Hello");
    assert!(matches!(stored.get("published_at"), Some(Bson::Null)));
    let back = Post::from_document(stored).unwrap();
    assert_eq!(
        (back.id, back.title, back.created_at),
        (post.id, post.title, post.created_at)
    );

    let error = Post::from_document(doc! { "_id": ObjectId::new() }).unwrap_err();
    assert!(error.to_string().contains("no `slug` field"), "{error}");
    let error = Post::from_document(doc! {
        "_id": ObjectId::new(), "slug": 5, "author_id": ObjectId::new(), "headline": "x",
        "views": 1, "tags": [], "created_at": Bson::DateTime(laravel_mongodb::bson::DateTime::now()),
    })
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("`slug` field of a `posts` document"),
        "{error}"
    );
}

#[test]
fn values_convert_to_their_bson_types() {
    assert_eq!(5_i32.to_bson().unwrap(), Bson::Int32(5));
    assert_eq!(5_i64.to_bson().unwrap(), Bson::Int64(5));
    assert!(
        u64::MAX.to_bson().is_err(),
        "u64 above i64::MAX doesn't fit"
    );
    assert_eq!(
        i64::from_bson(Bson::Int32(7)).unwrap(),
        7,
        "narrower integers widen"
    );
    assert_eq!(Option::<String>::missing(), Some(None));
    assert_eq!(Vec::<String>::missing(), Some(Vec::new()));
    assert_eq!(String::missing(), None);
    let id = uuid::Uuid::now_v7();
    assert_eq!(uuid::Uuid::from_bson(id.to_bson().unwrap()).unwrap(), id);
}
