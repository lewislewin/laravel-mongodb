#![allow(dead_code)]

use std::sync::atomic::{AtomicU32, Ordering};

use laravel::Application;
use laravel::config::Env;
use laravel_mongodb::{MongoConfig, MongoServiceProvider};

/// The test deployment, from `MONGODB_TEST_URI`. Start one with `docker compose up -d`.
pub fn uri() -> Option<String> {
    std::env::var("MONGODB_TEST_URI")
        .ok()
        .filter(|uri| !uri.is_empty())
}

/// Skip a test when no test deployment is configured.
#[macro_export]
macro_rules! require_mongo {
    () => {
        if $crate::support::uri().is_none() {
            eprintln!("skipped: set MONGODB_TEST_URI to run MongoDB tests");
            return Ok(());
        }
    };
}

static NEXT: AtomicU32 = AtomicU32::new(0);

/// A database name no other test uses.
pub fn database_name() -> String {
    format!(
        "laravel_mongodb_test_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// An application on a fresh database of the test deployment, with `configure` applied.
pub fn app_with(
    env: &[(&str, &str)],
    configure: impl FnOnce(
        laravel::foundation::ApplicationBuilder,
    ) -> laravel::foundation::ApplicationBuilder,
) -> Application {
    let database = database_name();
    let mut vars: Vec<(String, String)> = vec![
        ("MONGODB_URI".into(), uri().unwrap_or_default()),
        ("MONGODB_DATABASE".into(), database),
        (
            "APP_KEY".into(),
            "base64:2fl+Ktvkfl+Fuz4Qp/A75G2RTiWVA/ZoKZvp6fiiM10=".into(),
        ),
    ];
    vars.extend(
        env.iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned())),
    );
    let builder = Application::configure()
        .replace_env(Env::from_iter(vars))
        .with_providers(|providers| {
            providers.add(MongoServiceProvider);
        });
    configure(builder).create()
}

pub fn app() -> Application {
    app_with(&[], |builder| builder)
}

/// Run `test` in the application's scope, then drop its database.
pub async fn run<T>(
    app: &Application,
    test: impl AsyncFnOnce() -> laravel::Result<T>,
) -> laravel::Result<T> {
    let result = app.scope(test).await;
    app.scope(async || laravel_mongodb::testing::drop_database(None).await)
        .await?;
    result
}

pub fn config(app: &Application) -> MongoConfig {
    app.config().section::<MongoConfig>().clone()
}
