//! A posts API on MongoDB.
//!
//! ```sh
//! docker compose up -d
//! MONGODB_URI="mongodb://127.0.0.1:27018/?directConnection=true" cargo run --example blog -- mongo:indexes
//! MONGODB_URI="mongodb://127.0.0.1:27018/?directConnection=true" cargo run --example blog -- serve
//! curl -X POST localhost:8000/api/posts -H 'Content-Type: application/json' \
//!     -d '{"title":"Hello","slug":"hello","body":"From MongoDB"}'
//! curl localhost:8000/api/posts
//! ```

use std::process::ExitCode;

use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::validation::Validate;
use laravel_mongodb::MongoServiceProvider;
use laravel_mongodb::prelude::*;
use laravel_mongodb::validation::Unique;
use serde::Deserialize;

#[document(index("published", "-created_at"))]
pub struct Post {
    pub id: ObjectId,
    #[unique]
    pub slug: String,
    pub title: String,
    pub body: String,
    #[field(default)]
    pub published: bool,
    pub tags: Vec<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Deserialize, Validate, Fill)]
#[fills(Post)]
#[validate(anyone)]
pub struct StorePost {
    #[validate(required, max_length(255))]
    pub title: String,
    #[validate(required, Unique::of(Post::slug))]
    pub slug: String,
    #[validate(required)]
    pub body: String,
}

async fn index() -> laravel::Result<Json<laravel::pagination::Paginator<Post>>> {
    Ok(Json(
        Post::query()
            .filter(Post::published.eq(true))
            .latest()
            .paginate(15)
            .await?,
    ))
}

// `{post}` binds by `_id`; `{post:slug}` binds by slug.
async fn show(post: Post) -> Json<Post> {
    Json(post)
}

async fn store(Valid(input): Valid<StorePost>) -> laravel::Result<(StatusCode, Json<Post>)> {
    let post = Post::create().fill(input).await?;
    Ok((StatusCode::CREATED, Json(post)))
}

async fn publish(mut post: Post) -> laravel::Result<Json<Post>> {
    post.update().published(true).await?;
    Ok(Json(post))
}

async fn destroy(mut post: Post) -> laravel::Result<StatusCode> {
    post.delete().await?;
    Ok(StatusCode::NO_CONTENT)
}

fn main() -> ExitCode {
    Application::configure()
        .with_providers(|providers| {
            providers.add(MongoServiceProvider);
        })
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.get("/posts", index);
                route.post("/posts", store);
                route.get("/posts/{post}", show);
                route.get("/posts/by-slug/{post:slug}", show);
                route.post("/posts/{post}/publish", publish);
                route.delete("/posts/{post}", destroy);
            });
        })
        .run()
}
