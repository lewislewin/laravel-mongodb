# Changelog

## Unreleased

- `transaction`, `transaction_on` and `in_transaction`: run a closure in a MongoDB transaction,
  as Laravel's `DB::transaction()` does. Every document and query operation the closure awaits
  joins it, a nested transaction joins the outer one, and a transient transaction error (a write
  conflict) runs the closure again for up to two minutes. `TransientError` says whether an error
  is one; it's implemented for `laravel::Error`.
- `#[document(partial)]`, for a type that declares only some of a collection's fields: `save`,
  `create`, `create_from` and `insert_many` aren't generated for it, and the generic operations
  refuse it with `PartialDocument`. `Document::PARTIAL` says whether a type is partial.
- `Query::cursor` reads every document before returning in a transaction, since a session's
  cursor borrows the session.

## 0.1.1

- Requires `laravel-rust` 0.1.2, whose `Store::prune` returns whether the store prunes itself.
  The `mongodb` cache store returns `true`. With 0.1.0 of this crate, a fresh install picks up
  `laravel-rust` 0.1.2 and fails to compile.

- `testing::use_test_database`, `testing::run`, `testing::test_uri`,
  `testing::unique_database_name` and `require_mongo!`: the harness the crate's own tests use,
  for applications to test their documents against a throwaway database.
- `testing::insert`: store raw documents exactly as given, for tests of data another application
  wrote.
- A span for each query and write, following OpenTelemetry's database conventions
  (`db.system.name`, `db.namespace`, `db.collection.name`, `db.operation.name`), with failures
  marked by the server's error code and never the message. Laravel's `opentelemetry` feature
  exports them.

## 0.1.0

The first release, for `laravel-rust` 0.1.

- `#[document]`: typed fields, BSON conversion, CRUD, timestamps, soft deletes, generated
  `ObjectId`/UUID v7/ULID keys, route model binding (`{post}` and `{post:slug}`), JSON
  serialization with hex object IDs and hidden password hashes, and index declarations.
- `#[document(embedded)]` documents, queried by path with `Field::at`.
- A typed query builder: comparisons, `like`, regexes, list operators, `&`/`|`/`!`, sorting,
  `paginate` (Laravel's pagination JSON), `count`/`exists`/`sum`/`avg`/`min`/`max`/`distinct`/
  `pluck`, streaming cursors, mass updates and deletes.
- Atomic updates with `$set`, `$inc`, `$unset`, `$push`, `$pull`, and `$addToSet`.
- Relations: `has_many`, `belongs_to`, `belongs_to_many`, and eager loading with `with_one` and
  `with_many`.
- `#[derive(Fill)]` for creating and updating documents from validated forms, with password
  hashing, `Sometimes` fields, and hex strings filling `ObjectId` fields.
- `Unique` and `Exists` validation rules.
- `MongoUsers`, a user provider for Laravel's authentication.
- `mongodb` cache store (with locks and compare-and-swap for rate limiting), session driver, and
  queue driver (with its own failed jobs).
- `mongo:ping`, `mongo:indexes`, `mongo:failed`, `mongo:retry`, `mongo:forget`, and `mongo:flush`.
- `serde_value!` to store any serde type as a first-class field value.
