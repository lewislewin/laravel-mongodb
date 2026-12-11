mod support;

use std::sync::atomic::{AtomicUsize, Ordering};

use laravel_mongodb::prelude::*;
use laravel_mongodb::{PartialDocument, in_transaction, require_mongo, transaction};

#[document]
pub struct Account {
    pub id: ObjectId,
    pub owner: String,
    pub balance: i64,
}

/// `accounts`, as an application that reads only the balance sees them.
#[document(collection = "accounts", partial)]
pub struct AccountBalance {
    pub id: ObjectId,
    pub balance: i64,
}

#[derive(Debug, thiserror::Error)]
#[error("refused")]
struct Refused;

async fn balances() -> laravel::Result<Vec<(String, i64)>> {
    let mut accounts: Vec<(String, i64)> = Account::all()
        .await?
        .into_iter()
        .map(|account| (account.owner, account.balance))
        .collect();
    accounts.sort();
    Ok(accounts)
}

#[tokio::test]
async fn a_transaction_commits_every_write_when_its_body_succeeds() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        Account::create().owner("a").balance(10).await?;
        let seen = transaction(|| async {
            assert!(in_transaction(None));
            Account::create().owner("b").balance(5).await?;
            Account::query()
                .filter(Account::owner.eq("a"))
                .update()
                .increment(Account::balance, -5)
                .await?;
            // The transaction reads its own writes.
            balances().await
        })
        .await?;
        assert!(!in_transaction(None));
        assert_eq!(seen, [("a".to_owned(), 5), ("b".to_owned(), 5)]);
        assert_eq!(balances().await?, seen);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_transaction_writes_nothing_when_its_body_fails() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        Account::create().owner("a").balance(10).await?;
        let result: laravel::Result<()> = transaction(|| async {
            Account::create().owner("b").balance(5).await?;
            Account::query()
                .filter(Account::owner.eq("a"))
                .update()
                .increment(Account::balance, -5)
                .await?;
            Err(laravel::Error::from(Refused))
        })
        .await;
        assert!(result.is_err_and(|error| error.downcast_ref::<Refused>().is_some()));
        assert_eq!(balances().await?, [("a".to_owned(), 10)]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_transaction_inside_another_joins_it() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        let result: laravel::Result<()> = transaction(|| async {
            transaction(|| async {
                Account::create().owner("inner").balance(1).await?;
                Ok::<_, laravel::Error>(())
            })
            .await?;
            Account::create().owner("outer").balance(1).await?;
            Err(laravel::Error::from(Refused))
        })
        .await;
        assert!(result.is_err());
        // The inner transaction's write went with the outer one's failure.
        assert_eq!(balances().await?, []);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn concurrent_operations_in_a_transaction_take_turns_on_its_session() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        transaction(|| async {
            let (first, second) = tokio::join!(
                Account::create().owner("a").balance(1),
                Account::create().owner("b").balance(2),
            );
            first?;
            second?;
            let query = Account::query();
            let (count, all) = tokio::join!(query.count(), balances());
            assert_eq!(count?, 2);
            assert_eq!(all?.len(), 2);
            Ok::<_, laravel::Error>(())
        })
        .await?;
        assert_eq!(Account::count().await?, 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_write_conflict_runs_the_transaction_again() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        let account = Account::create().owner("a").balance(0).await?;
        let id = account.id;
        let attempts = AtomicUsize::new(0);

        // The first transaction writes the account, then waits while the second tries to.
        let (written, release) = tokio::sync::oneshot::channel::<()>();
        let (wait, waited) = tokio::sync::oneshot::channel::<()>();
        let mut written = Some(written);
        let mut waited = Some(waited);
        let first = async {
            transaction(|| {
                let written = written.take();
                let waited = waited.take();
                async move {
                    Account::query()
                        .filter(Account::id.eq(id))
                        .update()
                        .increment(Account::balance, 1)
                        .await?;
                    if let (Some(written), Some(waited)) = (written, waited) {
                        let _ = written.send(());
                        let _ = waited.await;
                    }
                    Ok::<_, laravel::Error>(())
                }
            })
            .await
        };
        let second = async {
            let _ = release.await;
            let mut wait = Some(wait);
            transaction(|| {
                // The first attempt conflicts; the second lets the first transaction commit.
                let commit_first = if attempts.fetch_add(1, Ordering::SeqCst) == 1 {
                    wait.take()
                } else {
                    None
                };
                async move {
                    if let Some(commit_first) = commit_first {
                        let _ = commit_first.send(());
                    }
                    Account::query()
                        .filter(Account::id.eq(id))
                        .update()
                        .increment(Account::balance, 10)
                        .await?;
                    Ok::<_, laravel::Error>(())
                }
            })
            .await
        };
        let (first, second) = tokio::join!(first, second);
        first?;
        second?;

        assert!(
            attempts.load(Ordering::SeqCst) >= 2,
            "the conflict was retried"
        );
        let account = Account::find(id).await?.expect("the account exists");
        assert_eq!(account.balance, 11);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_partial_document_is_updated_field_by_field_and_never_stored_whole() -> laravel::Result<()>
{
    require_mongo!();
    let app = support::app();
    support::run(&app, async || {
        let account = Account::create().owner("a").balance(10).await?;

        let mut balance = AccountBalance::find(account.id)
            .await?
            .expect("the account exists");
        balance.update().balance(25).await?;
        assert_eq!(balance.balance, 25);
        let stored = Account::find(account.id)
            .await?
            .expect("the account exists");
        assert_eq!((stored.owner.as_str(), stored.balance), ("a", 25));

        // `save` isn't generated for a partial document; the generic operation refuses it.
        let refused = laravel_mongodb::__private::ops::save(&mut balance)
            .await
            .expect_err("a partial document isn't saved");
        let refused = refused
            .downcast_ref::<PartialDocument>()
            .expect("refused as partial");
        assert_eq!(
            (refused.collection, refused.operation),
            ("accounts", "save")
        );
        let stored = Account::find(account.id)
            .await?
            .expect("the account exists");
        assert_eq!(stored.owner, "a", "the fields it doesn't declare are kept");
        Ok(())
    })
    .await
}
