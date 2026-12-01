mod support;

use laravel_mongodb::require_mongo;

use laravel::http::{Json, StatusCode};
use laravel::pagination::Paginator;
use laravel::testing::MakesHttpRequests;
use laravel::time::Timestamp;
use laravel::validation::{Valid, Validate};
use laravel_mongodb::prelude::*;
use laravel_mongodb::validation::{Exists, Unique};
use serde::Deserialize;
use serde_json::json;

#[document]
pub struct Team {
    pub id: ObjectId,
    pub name: String,
}

#[document]
pub struct Member {
    pub id: ObjectId,
    #[unique]
    pub email: String,
    pub slug: String,
    pub team_id: ObjectId,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Deserialize, Validate, Fill)]
#[fills(Member)]
#[validate(anyone)]
pub struct StoreMember {
    #[validate(required, Unique::of(Member::email))]
    pub email: String,
    #[validate(required)]
    pub slug: String,
    #[validate(required, Exists::of(Team::id))]
    pub team_id: String,
}

#[derive(Deserialize, Validate, Fill)]
#[fills(Member)]
#[validate(anyone)]
pub struct UpdateMember {
    #[validate(required, Unique::of(Member::email).ignore_route("member"))]
    pub email: String,
}

async fn store(Valid(input): Valid<StoreMember>) -> laravel::Result<(StatusCode, Json<Member>)> {
    Ok((
        StatusCode::CREATED,
        Json(Member::create().fill(input).await?),
    ))
}

async fn show(member: Member) -> Json<Member> {
    Json(member)
}

async fn update(
    mut member: Member,
    Valid(input): Valid<UpdateMember>,
) -> laravel::Result<Json<Member>> {
    member.update().fill(input).await?;
    Ok(Json(member))
}

async fn index() -> laravel::Result<Json<Paginator<Member>>> {
    Ok(Json(
        Member::query()
            .order_by(Member::slug.asc())
            .paginate(2)
            .await?,
    ))
}

fn app() -> laravel::Application {
    support::app_with(&[], |builder| {
        builder.with_routing(|routing, _| {
            routing.api(|route| {
                route.get("/members", index);
                route.post("/members", store);
                route.get("/members/{member}", show);
                route.put("/members/{member}", update);
                route.get("/by-slug/{member:slug}", show);
            });
        })
    })
}

#[tokio::test]
async fn routes_bind_documents_by_key_and_by_field() -> laravel::Result<()> {
    require_mongo!();
    let app = app();
    let (team, member) = app
        .scope(async || {
            let team = Team::create().name("Core").await?;
            let member = Member::create()
                .email("taylor@laravel.com")
                .slug("taylor")
                .team_id(team.id)
                .await?;
            Ok::<_, laravel::Error>((team, member))
        })
        .await?;
    let _ = team;

    app.get(format!("/api/members/{}", member.id.to_hex()))
        .await
        .assert_ok()
        .assert_json_path("email", "taylor@laravel.com")
        .assert_json_path("id", member.id.to_hex());
    app.get("/api/by-slug/taylor")
        .await
        .assert_ok()
        .assert_json_path("slug", "taylor");
    app.get(format!("/api/members/{}", ObjectId::new().to_hex()))
        .await
        .assert_not_found();
    app.get("/api/members/not-an-object-id")
        .await
        .assert_not_found();
    app.get("/api/by-slug/nobody").await.assert_not_found();

    support::run(&app, async || Ok(())).await
}

#[tokio::test]
async fn validation_rules_check_mongodb() -> laravel::Result<()> {
    require_mongo!();
    let app = app();
    let team = app
        .scope(async || Team::create().name("Core").await)
        .await?;

    let created = app
        .post("/api/members")
        .json(
            json!({ "email": "taylor@laravel.com", "slug": "taylor", "team_id": team.id.to_hex() }),
        )
        .await;
    created.assert_created();
    let id = created.json()["id"].as_str().expect("an id").to_owned();

    app.post("/api/members")
        .json(json!({ "email": "taylor@laravel.com", "slug": "again", "team_id": ObjectId::new().to_hex() }))
        .await
        .assert_unprocessable()
        .assert_json_path("errors.email.0", "The email has already been taken.")
        .assert_json_path("errors.team_id.0", "The selected team id is invalid.");

    app.put(format!("/api/members/{id}"))
        .json(json!({ "email": "taylor@laravel.com" }))
        .await
        .assert_ok();

    let other = app
        .post("/api/members")
        .json(json!({ "email": "jess@laravel.com", "slug": "jess", "team_id": team.id.to_hex() }))
        .await;
    other.assert_created();
    app.put(format!(
        "/api/members/{}",
        other.json()["id"].as_str().unwrap()
    ))
    .json(json!({ "email": "taylor@laravel.com" }))
    .await
    .assert_unprocessable();

    support::run(&app, async || Ok(())).await
}

#[tokio::test]
async fn pagination_responds_with_laravels_json() -> laravel::Result<()> {
    require_mongo!();
    let app = app();
    app.scope(async || {
        let team = ObjectId::new();
        for slug in ["a", "b", "c", "d", "e"] {
            Member::create()
                .email(format!("{slug}@laravel.com"))
                .slug(slug)
                .team_id(team)
                .await?;
        }
        Ok::<_, laravel::Error>(())
    })
    .await?;

    let page = app.get("/api/members?page=2").await;
    page.assert_ok()
        .assert_json_path("current_page", 2)
        .assert_json_path("total", 5)
        .assert_json_path("last_page", 3)
        .assert_json_count_at("data", 2)
        .assert_json_path("data.0.slug", "c");

    support::run(&app, async || Ok(())).await
}
