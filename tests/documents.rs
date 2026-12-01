mod support;

use laravel_mongodb::require_mongo;

use futures_util::TryStreamExt;
use laravel::hash::PasswordHash;
use laravel::time::Timestamp;
use laravel::validation::Sometimes;
use laravel_mongodb::DocumentNotFound;
use laravel_mongodb::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[document]
pub struct Post {
    pub id: ObjectId,
    pub title: String,
    pub author_id: Option<ObjectId>,
    pub views: i64,
    pub tags: Vec<String>,
    pub subtitle: Option<String>,
    pub comments: Vec<Comment>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[document(embedded)]
#[derive(PartialEq)]
pub struct Comment {
    pub author: String,
    pub body: String,
    pub approved: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Draft,
    Published,
}

laravel_mongodb::serde_value!(Status);

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Settings {
    pub theme: String,
}

#[document(collection = "people", soft_deletes, route_parameter = "member")]
pub struct Person {
    #[id]
    pub handle: String,
    #[field(rename = "full_name")]
    pub name: String,
    #[field(default)]
    pub status: Status,
    #[field(serde, default)]
    pub settings: Settings,
    #[field(default)]
    pub karma: i32,
    #[field(skip)]
    pub cached: Option<String>,
    pub password: Option<PasswordHash>,
    pub deleted_at: Option<Timestamp>,
}

#[document]
pub struct Event {
    pub id: uuid::Uuid,
    pub name: String,
}

#[document]
pub struct Article {
    pub id: ObjectId,
    pub title: String,
    pub author: String,
    pub reviewer_ids: Vec<String>,
}

#[derive(Fill)]
#[fills(Person)]
pub struct Signup {
    pub handle: String,
    #[fill(field = "name")]
    pub display_name: String,
    pub password: String,
    pub karma: Sometimes<i32>,
    #[fill(skip)]
    pub confirm: String,
}

fn at(time: &str) -> Timestamp {
    time.parse().unwrap()
}

#[tokio::test]
async fn creates_finds_updates_and_deletes() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        let mut post = Post::create()
            .title("Hello")
            .views(3)
            .tags(vec!["rust".to_owned()])
            .await?;
        assert_eq!(post.title, "Hello");
        assert_eq!(post.subtitle, None);
        assert!(post.comments.is_empty());
        assert_eq!(Post::count().await?, 1);
        assert_eq!(Post::find(post.id).await?.expect("stored").title, "Hello");

        post.update()
            .title("Updated")
            .increment(Post::views, 2)
            .push(Post::tags, "mongo")
            .await?;
        assert_eq!((post.title.as_str(), post.views), ("Updated", 5));
        assert_eq!(post.tags, ["rust", "mongo"]);

        post.update()
            .pull(Post::tags, "rust")
            .decrement(Post::views, 1)
            .await?;
        post.update().add_to_set(Post::tags, "mongo").await?;
        assert_eq!(
            (post.tags.clone(), post.views),
            (vec!["mongo".to_owned()], 4)
        );

        let titles = Post::query()
            .filter(Post::views.gt(3) & Post::tags.contains("mongo"))
            .pluck(Post::title)
            .await?;
        assert_eq!(titles, ["Updated"]);

        assert!(post.delete().await?);
        assert_eq!(Post::count().await?, 0);
        assert!(!post.delete().await?, "a second delete finds nothing");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn timestamps_are_set_on_create_update_and_save() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    app.travel_to(at("2026-12-01T09:00:00.123456Z"));
    support::run(&app, async || {
        let mut post = Post::create().title("Clock").views(0).await?;
        assert_eq!(
            post.created_at,
            at("2026-12-01T09:00:00.123Z"),
            "stored to the millisecond"
        );
        assert_eq!(post.updated_at, post.created_at);

        app.travel_to(at("2026-12-01T10:00:00Z"));
        post.update().title("Tick").await?;
        assert_eq!(post.updated_at, at("2026-12-01T10:00:00Z"));
        assert_eq!(post.created_at, at("2026-12-01T09:00:00.123Z"));

        app.travel_to(at("2026-12-01T11:00:00Z"));
        post.title = "Saved".to_owned();
        post.save().await?;
        assert_eq!(post.updated_at, at("2026-12-01T11:00:00Z"));
        let stored = post.fresh().await?.expect("stored");
        assert_eq!(
            (stored.title.as_str(), stored.updated_at),
            ("Saved", at("2026-12-01T11:00:00Z"))
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_create_without_a_required_field_fails_and_stores_nothing() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        let error = Post::create().title("No views").await.unwrap_err();
        assert!(error.to_string().contains("no `views` field"), "{error}");
        assert_eq!(Post::count().await?, 0);

        let error = Person::create().name("No handle").await.unwrap_err();
        assert!(error.to_string().contains("needs its key"), "{error}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn find_or_fail_is_a_404() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        let error = Post::find_or_fail(ObjectId::new()).await.unwrap_err();
        assert_eq!(error.status(), 404);
        assert!(error.is::<DocumentNotFound>());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn renamed_serde_default_and_skipped_fields() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        let person = Person::create()
            .handle("taylor")
            .name("Taylor Otwell")
            .await?;
        assert_eq!(
            (person.status.clone(), person.karma),
            (Status::Draft, 0),
            "defaults fill missing fields"
        );
        assert_eq!(person.settings, Settings::default());

        let raw = Person::collection()
            .await?
            .find_one(doc! { "_id": "taylor" })
            .await?
            .expect("stored");
        assert_eq!(raw.get_str("full_name")?, "Taylor Otwell");
        assert!(!raw.contains_key("name") && !raw.contains_key("cached"));

        let mut person = Person::find("taylor").await?.expect("stored");
        person
            .update()
            .status(Status::Published)
            .settings(Settings {
                theme: "dark".into(),
            })
            .await?;
        assert_eq!(person.status, Status::Published);
        assert_eq!(person.settings.theme, "dark");
        let raw = Person::collection()
            .await?
            .find_one(doc! { "_id": "taylor" })
            .await?
            .expect("stored");
        assert_eq!(
            raw.get_str("status")?,
            "published",
            "serde values store through serde"
        );
        assert_eq!(raw.get_document("settings")?.get_str("theme")?, "dark");

        let published = Person::query()
            .filter(Person::status.eq(Status::Published))
            .count()
            .await?;
        assert_eq!(published, 1, "serde values filter by their stored form");
        let found = Person::first_where(Person::name.eq("Taylor Otwell")).await?;
        assert_eq!(found.map(|person| person.handle), Some("taylor".to_owned()));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn generated_uuid_keys() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        let event = Event::create().name("Launch").await?;
        assert_eq!(event.id.get_version_num(), 7);
        let raw = Event::collection()
            .await?
            .find_one(doc! {})
            .await?
            .expect("stored");
        assert!(
            matches!(raw.get("_id"), Some(Bson::Binary(_))),
            "UUIDs are stored as BSON UUIDs"
        );
        assert_eq!(
            Event::find(event.id).await?.map(|event| event.name),
            Some("Launch".to_owned())
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn soft_deletes_hide_documents_until_restored() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        let mut taylor = Person::create().handle("taylor").name("Taylor").await?;
        Person::create().handle("abigail").name("Abigail").await?;

        assert!(taylor.delete().await?);
        assert!(taylor.trashed());
        assert_eq!(Person::count().await?, 1);
        assert_eq!(Person::query().with_trashed().count().await?, 2);
        assert_eq!(
            Person::query().only_trashed().pluck(Person::handle).await?,
            ["taylor"]
        );
        assert!(Person::find("taylor").await?.is_none());

        assert!(taylor.restore().await?);
        assert!(!taylor.trashed());
        assert_eq!(Person::count().await?, 2);

        assert_eq!(
            Person::query()
                .filter(Person::handle.eq("abigail"))
                .delete()
                .await?,
            1
        );
        assert_eq!(Person::query().restore().await?, 1);
        assert!(taylor.force_delete().await?);
        assert_eq!(Person::query().with_trashed().count().await?, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn fill_hashes_passwords_and_skips_missing_fields() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        let signup = Signup {
            handle: "jess".into(),
            display_name: "Jess".into(),
            password: "secret".into(),
            karma: Sometimes::Missing,
            confirm: "secret".into(),
        };
        let mut jess = Person::create_from(signup).await?;
        assert_eq!((jess.name.as_str(), jess.karma), ("Jess", 0));
        let hash = jess.password.clone().expect("hashed");
        assert!(laravel::hash::check("secret", &hash).await);

        let again = Signup {
            handle: "jess".into(),
            display_name: "Jessica".into(),
            password: "better".into(),
            karma: Sometimes::Present(5),
            confirm: String::new(),
        };
        jess.update().fill(again).await?;
        assert_eq!((jess.name.as_str(), jess.karma), ("Jessica", 5));
        assert!(laravel::hash::check("better", jess.password.as_ref().unwrap()).await);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn embedded_documents_are_queried_by_path() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        let comment = |author: &str, approved| Comment {
            author: author.into(),
            body: format!("By {author}"),
            approved,
        };
        Post::create()
            .title("One")
            .views(1)
            .comments(vec![comment("taylor", false), comment("jess", true)])
            .await?;
        let mut two = Post::create()
            .title("Two")
            .views(2)
            .comments(vec![comment("taylor", true)])
            .await?;

        let by_taylor = Post::query()
            .filter(Post::comments.at(Comment::author).eq("taylor"))
            .order_by(Post::views.asc())
            .pluck(Post::title)
            .await?;
        assert_eq!(by_taylor, ["One", "Two"]);

        let approved_by_taylor = Post::query()
            .filter(
                Post::comments
                    .any_matches(Comment::author.eq("taylor") & Comment::approved.eq(true)),
            )
            .pluck(Post::title)
            .await?;
        assert_eq!(approved_by_taylor, ["Two"]);

        two.update()
            .push(Post::comments, comment("abigail", true))
            .await?;
        assert_eq!(two.comments.len(), 2);
        assert_eq!(two.comments[1], comment("abigail", true));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn query_builder_filters_sorts_and_aggregates() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        for (title, views, tags) in [
            ("Laravel", 10, vec!["php"]),
            ("Rust", 30, vec!["rust", "systems"]),
            ("Laravel for Rust", 50, vec!["rust", "php"]),
            ("MongoDB", 20, vec![]),
        ] {
            Post::create()
                .title(title)
                .views(views)
                .tags(tags.into_iter().map(str::to_owned).collect::<Vec<_>>())
                .await?;
        }
        let titles = |query: Query<Post>| query.order_by(Post::views.asc()).pluck(Post::title);

        assert_eq!(
            titles(Post::query().filter(Post::title.like("laravel%"))).await?,
            ["Laravel", "Laravel for Rust"]
        );
        assert_eq!(
            titles(Post::query().filter(Post::title.contains_text("RUST"))).await?,
            ["Rust", "Laravel for Rust"]
        );
        assert_eq!(
            titles(Post::query().filter(Post::title.starts_with("Mongo"))).await?,
            ["MongoDB"]
        );
        assert_eq!(
            titles(Post::query().filter(Post::views.between(20, 30))).await?,
            ["MongoDB", "Rust"]
        );
        assert_eq!(
            titles(Post::query().filter(Post::tags.contains_all(["rust", "php"]))).await?,
            ["Laravel for Rust"]
        );
        assert_eq!(
            titles(Post::query().filter(Post::tags.has_size(0))).await?,
            ["MongoDB"]
        );
        assert_eq!(
            titles(Post::query().filter(Post::title.is_in(["Rust", "MongoDB"]))).await?,
            ["MongoDB", "Rust"]
        );
        assert_eq!(
            titles(Post::query().filter(Post::views.lt(15) | Post::views.ge(50))).await?,
            ["Laravel", "Laravel for Rust"]
        );
        assert_eq!(
            titles(Post::query().filter(!Post::tags.contains("rust"))).await?,
            ["Laravel", "MongoDB"]
        );
        assert_eq!(
            titles(Post::query().filter(Post::subtitle.is_null()))
                .await?
                .len(),
            4
        );
        assert_eq!(
            titles(
                Post::query()
                    .when(true, |query| query.filter(Post::views.gt(25)))
                    .skip(1)
                    .limit(1)
            )
            .await?,
            ["Laravel for Rust"]
        );
        assert_eq!(
            titles(Post::query().where_eq(Post::title, "Rust")).await?,
            ["Rust"]
        );

        let query = Post::query().filter(Post::tags.contains("rust"));
        assert_eq!(query.count().await?, 2);
        assert!(query.exists().await?);
        assert!(
            Post::query()
                .filter(Post::views.gt(1000))
                .doesnt_exist()
                .await?
        );
        assert_eq!(Post::query().sum(Post::views).await?, 110.0);
        assert_eq!(Post::query().avg(Post::views).await?, Some(27.5));
        assert_eq!(Post::query().min(Post::views).await?, Some(10));
        assert_eq!(Post::query().max(Post::views).await?, Some(50));
        assert_eq!(
            Post::query()
                .filter(Post::views.gt(100))
                .avg(Post::views)
                .await?,
            None
        );
        let mut tags: Vec<String> = Post::query()
            .distinct(Post::tags.cast::<Post, String>())
            .await?;
        tags.sort();
        assert_eq!(tags, ["php", "rust", "systems"]);

        let latest = Post::query().latest().first().await?.expect("posts exist");
        assert_eq!(latest.title, "MongoDB");

        let updated = Post::query()
            .filter(Post::views.lt(25))
            .update()
            .increment(Post::views, 100)
            .await?;
        assert_eq!(updated, 2);
        assert_eq!(
            titles(Post::query().filter(Post::views.gt(100))).await?,
            ["Laravel", "MongoDB"]
        );

        let streamed: Vec<Post> = Post::query()
            .order_by(Post::views.desc())
            .cursor()
            .await?
            .try_collect()
            .await?;
        assert_eq!(
            streamed.first().map(|post| post.title.as_str()),
            Some("MongoDB")
        );

        assert_eq!(Post::query().filter(Post::views.gt(100)).delete().await?, 2);
        assert_eq!(Post::count().await?, 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn relationships_load_without_n_plus_one_queries() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        let taylor = Person::create().handle("taylor").name("Taylor").await?;
        Person::create().handle("jess").name("Jess").await?;
        let first = Article::create()
            .title("First")
            .author("taylor")
            .reviewer_ids(vec!["jess".to_owned()])
            .await?;
        Article::create()
            .title("Second")
            .author("taylor")
            .reviewer_ids(vec![])
            .await?;
        Article::create()
            .title("Orphan")
            .author("nobody")
            .reviewer_ids(vec![])
            .await?;

        let author: Option<Person> = first.belongs_to(Article::author).await?;
        assert_eq!(author.map(|person| person.name), Some("Taylor".to_owned()));
        let reviewers: Vec<Person> = first.belongs_to_many(Article::reviewer_ids).await?;
        assert_eq!(
            reviewers
                .into_iter()
                .map(|person| person.handle)
                .collect::<Vec<_>>(),
            ["jess"]
        );

        let written = taylor
            .has_many(Article::author)
            .order_by(Article::title.asc())
            .pluck(Article::title)
            .await?;
        assert_eq!(written, ["First", "Second"]);

        let with_authors: Vec<(Article, Option<Person>)> = Article::query()
            .order_by(Article::title.asc())
            .with_one(Article::author)
            .await?;
        let pairs: Vec<_> = with_authors
            .iter()
            .map(|(article, author)| {
                (
                    article.title.as_str(),
                    author.as_ref().map(|author| author.handle.as_str()),
                )
            })
            .collect();
        assert_eq!(
            pairs,
            [
                ("First", Some("taylor")),
                ("Orphan", None),
                ("Second", Some("taylor"))
            ]
        );

        let people: Vec<(Person, Vec<Article>)> = Person::query()
            .order_by(Person::handle.asc())
            .with_many(Article::author)
            .await?;
        let counts: Vec<_> = people
            .iter()
            .map(|(person, articles)| (person.handle.as_str(), articles.len()))
            .collect();
        assert_eq!(counts, [("jess", 0), ("taylor", 2)]);

        let reviewed: Vec<(Person, Vec<Article>)> =
            Person::query().with_many(Article::reviewer_ids).await?;
        let jess = reviewed
            .iter()
            .find(|(person, _)| person.handle == "jess")
            .expect("jess");
        assert_eq!(jess.1.len(), 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn documents_serialize_for_responses() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        let post = Post::create()
            .title("JSON")
            .views(1)
            .author_id(ObjectId::new())
            .await?;
        let value = serde_json::to_value(&post).unwrap();
        assert_eq!(
            value["id"],
            json!(post.id.to_hex()),
            "object IDs serialize as hex"
        );
        assert_eq!(value["author_id"], json!(post.author_id.unwrap().to_hex()));

        let person = Person::create()
            .handle("taylor")
            .name("Taylor")
            .password(PasswordHash::from("$2y$hash"))
            .await?;
        let value = serde_json::to_value(&person).unwrap();
        assert!(
            value.get("password").is_none(),
            "password hashes never serialize"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn insert_many_destroy_truncate_and_aggregate() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        let made = Post::create().title("Template").views(0).make().await?;
        assert_eq!(Post::count().await?, 0, "make doesn't insert");
        let copies: Vec<Post> = (0..3)
            .map(|n| Post {
                id: ObjectId::new(),
                title: format!("Copy {n}"),
                views: n,
                ..made.clone()
            })
            .collect();
        assert_eq!(Post::insert_many(copies.clone()).await?, 3);
        assert_eq!(
            Post::find_many([copies[0].id, copies[1].id]).await?.len(),
            2
        );

        let grouped = Post::aggregate([
            doc! { "$group": { "_id": Bson::Null, "views": { "$sum": "$views" } } },
        ])
        .await?;
        assert_eq!(grouped[0].get_i64("views")?, 3);

        assert_eq!(Post::destroy([copies[0].id]).await?, 1);
        assert_eq!(Post::all().await?.len(), 2);
        Post::truncate().await?;
        assert_eq!(Post::count().await?, 0);
        Ok(())
    })
    .await
}
