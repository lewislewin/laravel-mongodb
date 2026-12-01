#![allow(dead_code)]

use laravel::Application;
use laravel::config::Env;
use laravel_mongodb::{MongoConfig, MongoServiceProvider};

pub use laravel_mongodb::testing::{run, test_uri as uri};

/// A database name no other test uses.
pub fn database_name() -> String {
    laravel_mongodb::testing::unique_database_name()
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

pub fn config(app: &Application) -> MongoConfig {
    app.config().section::<MongoConfig>().clone()
}
