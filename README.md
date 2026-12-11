# laravel-mongodb

MongoDB for [Laravel for Rust](https://crates.io/crates/laravel-rust): documents with a typed
query builder, plus MongoDB-backed cache, session, queue, auth and validation. It needs no SQL
database, and it works beside one.

```toml
[dependencies]
laravel-rust = "0.1"
laravel-mongodb = "0.1"
```

```rust
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel_mongodb::prelude::*;
use laravel_mongodb::MongoServiceProvider;

#[document]
pub struct Post {
    pub id: ObjectId,
    #[unique]
    pub slug: String,
    pub title: String,
    pub tags: Vec<String>,
    pub published: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

async fn index() -> laravel::Result<Json<Vec<Post>>> {
    let posts = Post::query()
        .filter(Post::published.eq(true) & Post::tags.contains("rust"))
        .latest()
        .get()
        .await?;
    Ok(Json(posts))
}

async fn show(post: Post) -> Json<Post> {   // `{post}` is route-model-bound, 404 if missing
    Json(post)
}

fn main() -> std::process::ExitCode {
    Application::configure()
        .with_providers(|providers| { providers.add(MongoServiceProvider); })
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.get("/posts", index);
                route.get("/posts/{post}", show);
            });
        })
        .run()
}
```

```sh
MONGODB_URI=mongodb://127.0.0.1:27017 MONGODB_DATABASE=blog cargo run -- serve
```

## Coming from Laravel

| PHP (`mongodb/laravel-mongodb`) | Rust (`laravel-mongodb`) |
| --- | --- |
| `class Post extends Model { protected $connection = 'mongodb'; }` | `#[document] pub struct Post { .. }` |
| `Post::where('views', '>', 10)->orderBy('created_at', 'desc')->get()` | `Post::query().filter(Post::views.gt(10)).order_by(Post::created_at.desc()).get().await?` |
| `Post::find($id)` / `findOrFail` | `Post::find(id).await?` / `Post::find_or_fail(id).await?` |
| `Post::create($request->validated())` | `Post::create().fill(input).await?` |
| `$post->update(['title' => 'New'])` | `post.update().title("New").await?` |
| `$post->increment('views')` / `push('tags', 'x')` | `post.update().increment(Post::views, 1).push(Post::tags, "x").await?` |
| `$post->save()` | `post.save().await?` |
| `DB::transaction(fn () => ...)` | `transaction(\|\| async { ... }).await?` |
| `$post->delete()` with `SoftDeletes` | `#[document(soft_deletes)]`, then `post.delete().await?` |
| `Post::paginate(15)` | `Post::query().paginate(15).await?` (same JSON shape) |
| `Post::with('author')->get()` | `Post::query().with_one::<User, _>(Post::author_id).await?` |
| `'email' => 'unique:users'` | `#[validate(Unique::of(User::email))]` |
| `CACHE_STORE=mongodb` etc. | Same: `CACHE_STORE`, `SESSION_DRIVER`, `QUEUE_CONNECTION` = `mongodb` |

Field names are typed constants, so `Post::titel.eq(..)` and `Post::views.eq("ten")` are compile errors.

## Configuration

| Variable | Default |
| --- | --- |
| `MONGODB_URI` | `mongodb://127.0.0.1:27017` |
| `MONGODB_DATABASE` | `laravel` |
| `MONGODB_CACHE_COLLECTION` | `cache` (locks in `cache_locks`) |
| `MONGODB_QUEUE_COLLECTION` | `jobs` |
| `MONGODB_FAILED_JOBS_COLLECTION` | `failed_jobs` (empty to use the app's own failed jobs store) |
| `MONGODB_QUEUE` | `default` |

Sessions use `SESSION_TABLE` (`sessions`) as their collection. For more connections, add them in a
config file and pick one per document:

```rust
.with_config(|config, _| {
    config.section_mut::<MongoConfig>()
        .add_connection("analytics", MongoConnection::new("mongodb://analytics:27017", "events"));
})

#[document(connection = "analytics")]
pub struct PageView { .. }
```

## Documents

```rust
#[document(collection = "articles", soft_deletes, index("author_id", "-created_at"))]
pub struct Article {
    pub id: ObjectId,                 // stored as `_id`, generated on create
    #[unique]
    pub slug: String,
    #[field(rename = "headline")]
    pub title: String,
    pub author_id: ObjectId,
    pub status: Status,               // any serde type, via `serde_value!(Status)`
    pub comments: Vec<Comment>,       // embedded documents
    #[field(default)]
    pub views: i64,                   // a missing field reads as 0
    #[field(serde)]
    pub meta: SomeForeignType,        // stored through serde
    #[field(skip)]
    pub cache: Option<String>,        // not stored
    pub created_at: Timestamp,        // set on create
    pub updated_at: Timestamp,        // set on every write
    pub deleted_at: Option<Timestamp>,// with `soft_deletes`
}

#[document(embedded)]
pub struct Comment {
    pub author: String,
    pub body: String,
}

laravel_mongodb::serde_value!(Status);
```

`#[document]` derives `Clone`, `Debug`, and `Serialize`. Object IDs serialize as hex strings, and
`PasswordHash`/`RememberToken` fields are never serialized. Don't derive those three traits yourself.
Keys can be `ObjectId`, `Uuid` (v7 is generated), `Ulid` (generated), `String` or integers. A
missing `Option` reads as `None` and a missing `Vec` reads as empty; any other missing field is an
error, raised before anything is inserted.

### Querying

```rust
Post::query()
    .filter(Post::title.like("laravel%"))                  // case-insensitive, like laravel-mongodb
    .filter(Post::views.between(10, 100) | Post::tags.contains_any(["rust", "php"]))
    .filter(!Post::subtitle.is_null())
    .filter(Post::comments.at(Comment::author).eq("taylor"))   // embedded path: comments.author
    .when(only_mine, |query| query.filter(Post::author_id.eq(user.id)))
    .order_by(Post::views.desc().then(Post::id.asc()))
    .skip(20).limit(10)
    .get().await?;

query.first().await?;  query.first_or_fail().await?;  query.count().await?;  query.exists().await?;
query.pluck(Post::title).await?;  query.distinct(Post::author_id).await?;
query.sum(Post::views).await?;  query.avg(Post::views).await?;  query.max(Post::views).await?;
query.paginate(15).await?;  query.cursor().await?;  // a Stream<Item = Result<Post>>
query.update().set(Post::published, true).increment(Post::views, 1).await?;  // returns the count
query.delete().await?;   query.force_delete().await?;   query.restore().await?;
Filter::raw(doc! { "views": { "$mod": [2, 0] } })      // anything else
Post::aggregate([doc! { "$group": { .. } }]).await?;   Post::collection().await?;  // the driver
```

### Writing

```rust
let post = Post::create().title("Hello").slug("hello").tags(vec![]).await?;
let post = Post::create().fill(validated_form).await?;   // or Post::create_from(form)
post.update().title("New").push(Post::tags, "mongo").await?;   // atomic, refreshes `post`
post.title = "Changed".into(); post.save().await?;            // replace the whole document
post.delete().await?;  post.restore().await?;  post.force_delete().await?;  post.refresh().await?;
Post::insert_many(posts).await?;  Post::destroy([id1, id2]).await?;
```

### Transactions

`transaction` runs a closure the way Laravel's `DB::transaction()` does: every operation it
awaits runs in one MongoDB transaction, committed when it returns `Ok` and aborted when it
returns `Err`. A write conflict or a stepped-down primary runs the closure again, for up to two
minutes, so it must be safe to repeat. Transactions need a replica set.

```rust
use laravel_mongodb::transaction;

transaction(|| async {
    Account::query().filter(Account::id.eq(from)).update().increment(Account::balance, -amount).await?;
    Account::query().filter(Account::id.eq(to)).update().increment(Account::balance, amount).await?;
    Ok::<_, laravel::Error>(())
})
.await?;
```

The transaction belongs to the task: `tokio::spawn`ed work runs outside it. A transaction
inside another on the same connection joins it. `transaction_on(Some("name"), ..)` uses another
connection, and `in_transaction(None)` says whether the task is in one.

### Partial documents

A collection another application owns often holds more than a type needs to read. Mark such a
type `#[document(partial)]`: it reads and updates field by field as usual, but `save`, `create`
and `insert_many` aren't generated for it, since storing it whole would drop the fields it
doesn't declare.

```rust
#[document(collection = "accounts", partial)]
pub struct AccountBalance {
    pub id: ObjectId,
    pub balance: i64,
}

balance.update().balance(25).await?;   // sets `balance`, keeps every other field
```

### Forms

```rust
#[derive(Deserialize, Validate, Fill)]
#[fills(User)]
#[validate(anyone)]
pub struct Register {
    #[validate(required, Unique::of(User::email))]
    pub email: String,
    pub password: String,              // hashed into `User::password: PasswordHash`
    #[validate(required, Exists::of(Team::id))]
    pub team_id: String,               // a hex string fills an `ObjectId` field
    #[fill(field = "name")]
    pub display_name: String,
    pub bio: Sometimes<String>,        // only written when submitted
}

// PUT /users/{user}: ignore the user being edited
#[validate(required, Unique::of(User::email).ignore_route("user"))]
```

### Relations

Embedding (`Vec<Comment>`) is usually the MongoDB way. For references:

```rust
use laravel_mongodb::Relations;   // in the prelude

let author: Option<User> = post.belongs_to(Post::author_id).await?;
let posts = user.has_many(Post::author_id).latest().get().await?;
let tags: Vec<Tag> = post.belongs_to_many(Post::tag_ids).await?;

// Two queries in total, not one per post:
let rows: Vec<(Post, Option<User>)> = Post::query().with_one(Post::author_id).await?;
let rows: Vec<(User, Vec<Post>)> = User::query().with_many(Post::author_id).await?;
```

### Route model binding

A document is a handler argument: `async fn show(post: Post)` binds `{post}` by `_id`, and
`{post:slug}` binds by another field. An unparsable or unknown key responds with 404. The
parameter name is the struct's snake case name; change it with `#[document(route_parameter = "..")]`.

## Authentication

```rust
#[document]
#[derive(Authenticatable)]
pub struct User {
    pub id: ObjectId,
    #[unique]
    pub email: String,
    pub password: PasswordHash,
    pub remember_token: Option<RememberToken>,
    pub email_verified_at: Option<Timestamp>,
}

Application::configure()
    .with_services(|services| { services.instance(MongoUsers::<User>::new()); })
    .with_auth(|auth, _| { auth.session::<MongoUsers<User>>(); })
```

`Auth<User>`, `Authenticated<User>`, logging in and out, and remember-me tokens then work as they
do with SQL users. The provider also stores password changes and email verifications.

## Cache, sessions, and queues

Set `CACHE_STORE=mongodb`, `SESSION_DRIVER=mongodb`, or `QUEUE_CONNECTION=mongodb`.

- **Cache:** each operation is one atomic command. `add`, `increment`, locks, and the
  compare-and-swap that rate limiting needs all work. TTL indexes remove expired entries.
- **Sessions** store the user's ID, IP and user agent, so "log out other devices" works.
- **Queue:** a worker claims a job with one `findOneAndUpdate` and holds it for a 60s lease,
  renewed every 15s, like the SQL driver. Every later change is fenced on the attempt count, so
  a worker whose lease lapsed can't touch a job that was re-claimed. Failed jobs go to
  `failed_jobs`; manage them with `mongo:failed`, `mongo:retry <id|all>`, `mongo:forget <id>`,
  and `mongo:flush`. Without a SQL database, the provider sets Laravel's own failed jobs store to
  `Discard`, since that store needs SQL. Job batches still need SQL.

## Commands

| Command | |
| --- | --- |
| `mongo:ping` | Check every connection |
| `mongo:indexes [--documents-only]` | Create declared indexes, plus the cache/session/queue indexes |
| `mongo:failed` / `mongo:retry` / `mongo:forget` / `mongo:flush` | Failed jobs |

Indexes come from `#[index]`, `#[unique]`, `#[index(desc)]`, `#[index(expire_after = 3600)]`, and
`#[document(index("a", "-b"), unique_index(..))]`. Run `mongo:indexes` on deploy, as you would
`migrate`. Creating them is idempotent.

## Tracing

Every query and write a document or query builder runs opens a `debug` span, which Laravel's
`opentelemetry` feature exports beside its SQL spans. Each follows OpenTelemetry's database
conventions:

| Span | Name | Attributes |
| --- | --- | --- |
| Each operation | The command and collection, such as `find posts` or `update posts` | `db.system.name` (`mongodb`), `db.namespace` (the database), `db.collection.name`, and `db.operation.name` (`find`, `aggregate`, `distinct`, `insert`, `update`, `delete` or `findAndModify`). Filters and documents are left out |
| A failed operation | | `error.type`: the server's error code, such as `11000`, also in `db.response.status_code`, or `io`, `server_selection`, `authentication` or `_OTHER`. The error's message, which can quote a value, stays out of the span |

A `find` span covers every batch of a `get()`; for a `cursor()` it covers the first, and later
batches load as the stream is read. The spans' target is `laravel_mongodb::query`
(`telemetry::TARGET`). Cache, session and queue drivers don't open spans.

## Testing

```sh
docker compose up -d   # a single-node replica set on 27018
MONGODB_TEST_URI="mongodb://127.0.0.1:27018/?directConnection=true" cargo test
```

Without `MONGODB_TEST_URI`, the database tests skip themselves, and the filter tests still run.

Your own tests can use the same harness: `testing::use_test_database` points your application at
a fresh database on `MONGODB_TEST_URI`, and `testing::run` runs a test in its scope and drops the
database afterwards. `testing::insert` stores raw documents exactly as given, for data another
application wrote (numbers as strings, missing fields), and `value::timestamp_to_bson` gives a
`Timestamp` as a BSON date for them.

```rust
use laravel_mongodb::{require_mongo, testing};

#[tokio::test]
async fn published_posts_are_listed() -> laravel::Result<()> {
    require_mongo!();
    let app = testing::use_test_database(app::configure()).unwrap().create();

    testing::run(&app, async || {
        Post::create().title("Hello").published(true).await?;
        assert_eq!(Post::query().filter(Post::published.eq(true)).count().await?, 1);
        Ok(())
    })
    .await
}
```

## Notes

- Timestamps are stored as BSON dates, which have millisecond precision.
- Transactions: `laravel_mongodb::connection(None).await?.start_session()` gives you the driver's
  session. The document methods don't take a session yet.
- Built against `laravel-rust` 0.1.1, which is young. Expect to follow its breaking changes.

## License

MIT
