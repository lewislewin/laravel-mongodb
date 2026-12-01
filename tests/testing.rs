mod support;

use bson::doc;
use laravel_mongodb::prelude::*;
use laravel_mongodb::{require_mongo, testing};

#[document]
pub struct Note {
    pub id: ObjectId,
    pub body: String,
}

#[tokio::test]
async fn insert_stores_documents_exactly_as_given() -> laravel::Result<()> {
    require_mongo!();
    let app = support::app();
    let id = ObjectId::new();

    support::run(&app, async || {
        // As another application might have stored it: a number as a string, and no timestamps.
        let stored = doc! { "_id": id, "body": "hello", "views": "12" };
        testing::insert("notes", [stored.clone()]).await?;
        testing::insert("notes", []).await?;

        let collection = laravel_mongodb::document::collection::<Note>().await?;
        assert_eq!(collection.count_documents(doc! {}).await?, 1);
        assert_eq!(collection.find_one(doc! {}).await?, Some(stored));
        assert_eq!(
            Note::find(id).await?.map(|note| note.body).as_deref(),
            Some("hello")
        );
        Ok(())
    })
    .await
}
