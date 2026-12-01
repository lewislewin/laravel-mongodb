mod support;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use laravel_mongodb::prelude::*;
use laravel_mongodb::require_mongo;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, SubscriberExt as _};

#[document]
pub struct Tag {
    pub id: ObjectId,
    pub name: String,
}

type Fields = BTreeMap<String, String>;

/// Every `laravel_mongodb::query` span opened, with its fields as last recorded.
#[derive(Clone, Default)]
struct Spans(Arc<Mutex<Vec<(Id, Fields)>>>);

impl Spans {
    fn recorded(&self) -> Vec<Fields> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(_, fields)| fields.clone())
            .collect()
    }
}

struct Collect<'a>(&'a mut Fields);

impl Visit for Collect<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

impl<S: tracing::Subscriber> Layer<S> for Spans {
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, _: Context<'_, S>) {
        if attributes.metadata().target() != laravel_mongodb::telemetry::TARGET {
            return;
        }
        let mut fields = Fields::new();
        attributes.record(&mut Collect(&mut fields));
        self.0.lock().unwrap().push((id.clone(), fields));
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, _: Context<'_, S>) {
        if let Some((_, fields)) = self
            .0
            .lock()
            .unwrap()
            .iter_mut()
            .find(|(span, _)| span == id)
        {
            values.record(&mut Collect(fields));
        }
    }
}

fn field<'a>(fields: &'a Fields, name: &str) -> Option<&'a str> {
    fields.get(name).map(String::as_str)
}

#[tokio::test]
async fn each_operation_has_a_span_named_by_its_command_and_collection() -> laravel::Result<()> {
    require_mongo!();
    let spans = Spans::default();
    let _subscriber =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(spans.clone()));
    let app = support::app();
    let database = support::config(&app).database;

    support::run(&app, async || {
        Tag::create().set(Tag::name, "rust").await?;
        Tag::query().filter(Tag::name.eq("rust")).get().await?;
        Tag::query().count().await?;
        Ok(())
    })
    .await?;

    let recorded = spans.recorded();
    let names: Vec<_> = recorded
        .iter()
        .filter_map(|fields| field(fields, "otel.name"))
        .collect();
    assert_eq!(names, ["insert tags", "find tags", "aggregate tags"]);

    let find = &recorded[1];
    assert_eq!(field(find, "otel.kind"), Some("client"));
    assert_eq!(field(find, "db.system.name"), Some("mongodb"));
    assert_eq!(field(find, "db.namespace"), Some(database.as_str()));
    assert_eq!(field(find, "db.collection.name"), Some("tags"));
    assert_eq!(field(find, "db.operation.name"), Some("find"));
    assert_eq!(field(find, "otel.status_code"), None);
    // The filter's values never reach the span.
    assert!(!find.values().any(|value| value.contains("rust")));
    Ok(())
}

#[tokio::test]
async fn a_failed_operation_marks_its_span_with_the_servers_code() -> laravel::Result<()> {
    require_mongo!();
    let spans = Spans::default();
    let _subscriber =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(spans.clone()));
    let app = support::app();
    let id = ObjectId::new();

    support::run(&app, async || {
        Tag::create()
            .set(Tag::id, id)
            .set(Tag::name, "first")
            .await?;
        let duplicate = Tag::create()
            .set(Tag::id, id)
            .set(Tag::name, "secret")
            .await;
        assert!(duplicate.is_err());
        Ok(())
    })
    .await?;

    let recorded = spans.recorded();
    let failed = recorded.last().expect("a span for the second insert");
    assert_eq!(field(failed, "otel.name"), Some("insert tags"));
    assert_eq!(field(failed, "otel.status_code"), Some("error"));
    // 11000 is MongoDB's duplicate key error.
    assert_eq!(field(failed, "error.type"), Some("11000"));
    assert_eq!(field(failed, "db.response.status_code"), Some("11000"));
    assert_eq!(
        field(failed, "otel.status_description"),
        Some("mongodb error 11000")
    );
    assert!(!failed.values().any(|value| value.contains("secret")));
    Ok(())
}
