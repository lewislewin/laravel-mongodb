mod support;

use laravel_mongodb::require_mongo;

use std::time::Duration;

use laravel::cache::Store;
use laravel::queue::{Queueable, job};
use laravel::rate_limit::Limit;
use laravel::session::Session;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use laravel::time::ToSpan;
use laravel_mongodb::MongoManager;
use laravel_mongodb::cache::{MongoCacheSettings, MongoStore};
use laravel_mongodb::prelude::*;

#[document]
pub struct Delivery {
    pub id: ObjectId,
    pub order: i64,
}

#[derive(Queueable)]
struct Deliver {
    order: i64,
}

#[job(tries = 1)]
impl Deliver {
    async fn handle(self) -> laravel::Result<()> {
        if self.order < 0 {
            return Err(laravel::Error::msg("the order doesn't exist"));
        }
        Delivery::create().order(self.order).await?;
        Ok(())
    }
}

#[tokio::test]
async fn cache_store_through_laravels_cache() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app_with(&[("CACHE_STORE", "mongodb")], |builder| builder);
    support::run(&app, async || {
        laravel::cache::put("name", "Taylor", 10.minutes()).await?;
        assert_eq!(
            laravel::cache::get::<String>("name").await?,
            Some("Taylor".to_owned())
        );
        assert!(
            !laravel::cache::add("name", "Abigail", 10.minutes()).await?,
            "add keeps a live value"
        );
        assert!(laravel::cache::add("fresh", "yes", 10.minutes()).await?);

        laravel::cache::put("count", 5, 10.minutes()).await?;
        assert_eq!(laravel::cache::increment("count", 3).await?, Some(8));
        assert_eq!(laravel::cache::increment("missing", 1).await?, None);
        assert_eq!(
            laravel::cache::increment_or_add("hits", 2, 10.minutes()).await?,
            2
        );
        assert_eq!(
            laravel::cache::increment_or_add("hits", 2, 10.minutes()).await?,
            4
        );

        assert!(laravel::cache::forget("name").await?);
        assert_eq!(laravel::cache::get::<String>("name").await?, None);

        app.travel_to(laravel::now().timestamp() + 11.minutes());
        assert_eq!(
            laravel::cache::get::<i64>("count").await?,
            None,
            "values expire"
        );
        assert!(
            laravel::cache::add("count", 1, 1.minutes()).await?,
            "an expired value can be added over"
        );

        let lock = laravel::cache::lock("deploy", 1.minutes())?;
        assert!(lock.acquire().await?);
        assert!(
            !laravel::cache::lock("deploy", 1.minutes())?
                .acquire()
                .await?,
            "the lock is held"
        );
        assert!(lock.release().await?);
        assert!(
            laravel::cache::lock("deploy", 1.minutes())?
                .acquire()
                .await?
        );

        for _ in 0..2 {
            assert!(
                laravel::rate_limit::attempt("login", Limit::per_minute(2))
                    .await?
                    .is_ok()
            );
        }
        assert!(
            laravel::rate_limit::attempt("login", Limit::per_minute(2))
                .await?
                .is_err(),
            "rate limited"
        );

        laravel::cache::flush().await?;
        assert_eq!(laravel::cache::get::<i64>("hits").await?, None);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cache_store_semantics() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        let manager = laravel::resolve::<MongoManager>().await?;
        let store = MongoStore::new(
            &manager,
            &MongoCacheSettings {
                connection: None,
                collection: "custom_cache".into(),
            },
        )?;
        store.put("zero", "007".into(), Duration::MAX).await?;
        assert_eq!(
            store.get("zero").await?.as_deref(),
            Some("007"),
            "strings that look numeric round-trip"
        );
        assert!(
            store.increment("zero", 1).await.is_err(),
            "a string isn't incremented"
        );

        store.put("n", "1".into(), Duration::MAX).await?;
        assert!(
            store
                .compare_and_swap("n", Some("1"), "2".into(), Duration::MAX)
                .await?
        );
        assert!(
            !store
                .compare_and_swap("n", Some("1"), "3".into(), Duration::MAX)
                .await?
        );
        assert_eq!(store.get("n").await?.as_deref(), Some("2"));
        assert!(
            store
                .compare_and_swap("new", None, "x".into(), Duration::MAX)
                .await?
        );

        let values = store
            .many(&["n".into(), "nope".into(), "new".into()])
            .await?;
        assert_eq!(values, [Some("2".to_owned()), None, Some("x".to_owned())]);

        assert!(
            store
                .acquire_lock("job", "owner-a", Duration::from_secs(60))
                .await?
        );
        assert_eq!(store.lock_owner("job").await?.as_deref(), Some("owner-a"));
        assert!(!store.release_lock("job", "owner-b").await?);
        assert!(
            store
                .refresh_lock("job", "owner-a", Duration::from_secs(60))
                .await?
        );
        store.force_release_lock("job").await?;
        assert_eq!(store.lock_owner("job").await?, None);

        let past = laravel_mongodb::value::timestamp_to_bson(laravel::now().timestamp())
            .saturating_add_millis(-60_000);
        laravel_mongodb::testing::insert(
            "custom_cache",
            [bson::doc! { "_id": "stale", "value": "old", "expires_at": past }],
        )
        .await?;
        assert!(store.prune().await?, "the store prunes itself");
        let left = manager
            .connection(None)?
            .collection("custom_cache")
            .count_documents(bson::doc! { "_id": "stale" })
            .await?;
        assert_eq!(left, 0, "expired values are deleted");
        assert_eq!(
            store.get("n").await?.as_deref(),
            Some("2"),
            "live values stay"
        );
        Ok(())
    })
    .await
}

async fn remember(session: Session) -> &'static str {
    session.put("name", "Taylor");
    "stored"
}

async fn recall(session: Session) -> String {
    session.get::<String>("name").unwrap_or_default()
}

#[tokio::test]
async fn sessions_are_stored_in_mongodb() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app_with(&[("SESSION_DRIVER", "mongodb")], |builder| {
        builder.with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/remember", remember);
                route.get("/recall", recall);
            });
        })
    });

    let stored = app.get("/remember").await;
    stored.assert_ok();
    app.get("/recall")
        .with_cookies_from(&stored)
        .await
        .assert_ok()
        .assert_see("Taylor");

    support::run(&app, async || {
        let sessions = laravel_mongodb::connection(None)
            .await?
            .collection("sessions");
        let session = sessions.find_one(doc! {}).await?.expect("a stored session");
        assert!(session.get_str("payload").is_ok());
        assert!(session.get_datetime("last_activity").is_ok());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn queue_driver_runs_jobs_and_keeps_failures() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app_with(&[("QUEUE_CONNECTION", "mongodb")], |builder| builder);

    app.scope(async || {
        Deliver { order: 1 }.dispatch().await?;
        Deliver { order: 2 }.dispatch().await?;
        Deliver { order: -1 }.dispatch().await?;
        let jobs = laravel_mongodb::connection(None).await?.collection("jobs");
        assert_eq!(jobs.count_documents(doc! {}).await?, 3);
        let sizes = laravel::queue::manager()
            .sizes("mongodb", "default")
            .await?;
        assert_eq!(sizes.map(|sizes| sizes.pending), Some(3));
        Ok::<_, laravel::Error>(())
    })
    .await?;

    app.command("queue:work mongodb --stop-when-empty")
        .await
        .assert_successful();

    app.scope(async || {
        let mut orders = Delivery::query()
            .order_by(Delivery::order.asc())
            .pluck(Delivery::order)
            .await?;
        orders.sort_unstable();
        assert_eq!(orders, [1, 2]);
        let connection = laravel_mongodb::connection(None).await?;
        assert_eq!(
            connection
                .collection("jobs")
                .count_documents(doc! {})
                .await?,
            0
        );
        let failed = connection
            .collection("failed_jobs")
            .find_one(doc! {})
            .await?
            .expect("a failed job");
        assert!(
            failed
                .get_str("exception")?
                .contains("the order doesn't exist")
        );
        Ok::<_, laravel::Error>(())
    })
    .await?;

    app.command("mongo:failed")
        .await
        .assert_successful()
        .assert_output_contains("the order doesn't exist");
    app.command("mongo:retry all").await.assert_successful();

    support::run(&app, async || {
        let connection = laravel_mongodb::connection(None).await?;
        assert_eq!(
            connection
                .collection("jobs")
                .count_documents(doc! {})
                .await?,
            1
        );
        assert_eq!(
            connection
                .collection("failed_jobs")
                .count_documents(doc! {})
                .await?,
            0
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn commands_ping_and_sync_indexes() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    app.command("mongo:ping")
        .await
        .assert_successful()
        .assert_output_contains("OK");
    app.command("mongo:indexes")
        .await
        .assert_successful()
        .assert_output_contains("email_1")
        .assert_output_contains("expires_at_1");

    support::run(&app, async || {
        let indexes = Member::collection().await?.list_index_names().await?;
        assert!(indexes.contains(&"email_1".to_owned()), "{indexes:?}");
        Ok(())
    })
    .await
}

#[document]
pub struct Member {
    pub id: ObjectId,
    #[unique]
    pub email: String,
}
