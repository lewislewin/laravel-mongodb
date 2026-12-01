//! The `mongodb` session driver.
//!
//! Select it with `SESSION_DRIVER=mongodb`. Sessions live in the collection that `SESSION_TABLE`
//! names (`sessions` by default) on the `default` connection, with the user's ID, IP address, and
//! user agent, so `destroy_others` can log a user out everywhere else when their password changes.

use std::time::Duration;

use bson::{Bson, Document as BsonDocument, doc};
use laravel::session::{Identity, SessionStore, Write};
use mongodb::Collection;

use crate::error::Result;
use crate::value::{serde_to_bson, timestamp_to_bson};

/// A session store backed by a MongoDB collection.
#[derive(Debug, Clone)]
pub struct MongoSessionStore {
    sessions: Collection<BsonDocument>,
}

impl MongoSessionStore {
    /// A store that keeps sessions in `collection`.
    #[must_use]
    pub const fn new(sessions: Collection<BsonDocument>) -> Self {
        Self { sessions }
    }
}

fn idle_since(lifetime: Duration) -> Bson {
    let now = laravel::now().timestamp();
    let since = jiff::SignedDuration::try_from(lifetime)
        .ok()
        .and_then(|lifetime| now.checked_sub(lifetime).ok())
        .unwrap_or(jiff::Timestamp::MIN);
    Bson::DateTime(timestamp_to_bson(since))
}

fn user_id(id: &serde_json::Value) -> Result<Bson> {
    serde_to_bson(id)
}

impl SessionStore for MongoSessionStore {
    async fn read(&self, id: &str, lifetime: Duration) -> Result<Option<String>> {
        let found = self
            .sessions
            .find_one(doc! { "_id": id, "last_activity": { "$gte": idle_since(lifetime) } })
            .await?;
        Ok(found.and_then(|session| session.get_str("payload").ok().map(str::to_owned)))
    }

    async fn write(
        &self,
        id: &str,
        payload: String,
        _lifetime: Duration,
        identity: &Identity,
        write: Write,
    ) -> Result<()> {
        let set = doc! {
            "payload": payload,
            "user_id": identity.user_id().map(user_id).transpose()?,
            "ip_address": identity.ip_address().map(|ip| ip.to_string()),
            "user_agent": identity.user_agent(),
            "last_activity": Bson::DateTime(timestamp_to_bson(laravel::now().timestamp())),
        };
        match write {
            // Only an update, so a session destroyed by a logout in another request stays destroyed...
            Write::Existing => {
                self.sessions
                    .update_one(doc! { "_id": id }, doc! { "$set": set })
                    .await?;
            }
            Write::New => {
                self.sessions
                    .update_one(doc! { "_id": id }, doc! { "$set": set })
                    .upsert(true)
                    .await?;
            }
        }
        Ok(())
    }

    async fn destroy(&self, id: &str) -> Result<()> {
        self.sessions.delete_one(doc! { "_id": id }).await?;
        Ok(())
    }

    async fn destroy_others(&self, user: &serde_json::Value, except: &str) -> Result<()> {
        self.sessions
            .delete_many(doc! { "user_id": user_id(user)?, "_id": { "$ne": except } })
            .await?;
        Ok(())
    }

    async fn collect_garbage(&self, lifetime: Duration) -> Result<()> {
        self.sessions
            .delete_many(doc! { "last_activity": { "$lt": idle_since(lifetime) } })
            .await?;
        Ok(())
    }
}
