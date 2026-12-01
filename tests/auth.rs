mod support;

use laravel_mongodb::require_mongo;

use laravel::auth::{Auth, Authenticatable, Authenticated, RememberToken};
use laravel::hash::{Password, PasswordHash};
use laravel::http::Query;
use laravel::testing::MakesHttpRequests;
use laravel::time::Timestamp;
use laravel_mongodb::auth::MongoUsers;
use laravel_mongodb::prelude::*;

#[document]
#[derive(Authenticatable)]
pub struct User {
    pub id: ObjectId,
    #[unique]
    pub email: String,
    pub name: String,
    pub password: PasswordHash,
    pub remember_token: Option<RememberToken>,
    pub email_verified_at: Option<Timestamp>,
}

#[laravel::query]
struct Credentials {
    email: String,
    password: Password,
}

async fn login(
    auth: Auth<User>,
    Query(credentials): Query<Credentials>,
) -> laravel::Result<&'static str> {
    auth.attempt(&credentials.email, &credentials.password)
        .await?;
    Ok("logged in")
}

async fn me(user: Authenticated<User>) -> String {
    user.name.clone()
}

#[tokio::test]
async fn users_log_in_through_the_session_guard() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app_with(&[("SESSION_DRIVER", "mongodb")], |builder| {
        builder
            .with_services(|services| {
                services.instance(MongoUsers::<User>::new());
            })
            .with_auth(|auth, _| {
                auth.session::<MongoUsers<User>>();
            })
            .with_routing(|routing, _| {
                routing.web(|route| {
                    route.get("/login", login);
                    route.get("/me", me);
                });
            })
    });

    let user = app
        .scope(async || {
            User::create()
                .email("taylor@laravel.com")
                .name("Taylor")
                .password("secret")
                .await
        })
        .await?;
    assert!(
        laravel::hash::check("secret", &user.password).await,
        "the password was hashed on create"
    );

    app.get("/me").await.assert_status(401);
    app.get("/login?email=taylor@laravel.com&password=wrong")
        .await
        .assert_redirect();
    let logged_in = app
        .get("/login?email=taylor@laravel.com&password=secret")
        .await;
    logged_in.assert_ok();
    app.get("/me")
        .with_cookies_from(&logged_in)
        .await
        .assert_ok()
        .assert_see("Taylor");

    support::run(&app, async || {
        use laravel::auth::UserProvider;
        let users = MongoUsers::<User>::new();
        let found = users
            .find_for_login("taylor@laravel.com")
            .await?
            .expect("found by email");
        users.update_remember_token(&found, "token").await?;
        users.mark_email_as_verified(&found).await?;
        let fresh = found.fresh().await?.expect("stored");
        assert_eq!(
            fresh.remember_token.as_ref().map(RememberToken::as_str),
            Some("token")
        );
        assert!(fresh.email_verified_at.is_some());
        Ok(())
    })
    .await
}
