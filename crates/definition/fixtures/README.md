# [FIXTURES]

`zirbana-fixtures` lends a Rust test the services its app declares in [Zirbana](../../../README.md): databases, queues, event streams, buckets, caches and key-value stores, or the running app itself. Each fixture has names and logins of its own, so tests run side by side and see nothing of each other.

`fixture` starts the `zirbana` command, and the crate has no other part of the engine. It builds on stable Rust from 1.100 and works in every async runtime, on Linux and macOS.

## [01]-[LEASE]

[Install `zirbana`](../../../README.md#01-start). When no Docker runs, it starts or installs one. On a new computer, the first fixture also downloads the images of its servers, which can take minutes.

```toml
[dependencies]
zirbana-resources = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }

[dev-dependencies]
sqlx = { version = "0.9", features = ["postgres", "runtime-tokio"] }
tokio = { version = "1", features = ["macros", "rt"] }
zirbana-fixtures = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-jobs = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

`zirbana generate` then writes `resources/mod.rs`, with a constant for each resource. This test commits an order and its receipt together:

```rust
use std::error::Error;

use shop::resources;
use sqlx::{Connection, PgConnection};
use zirbana_fixtures::fixture;
use zirbana_jobs::NewJob;
use zirbana_jobs::resources::Sender;

#[tokio::test]
async fn an_order_sends_its_receipt() -> Result<(), Box<dyn Error>> {
    let shop = fixture((resources::DB, resources::RECEIPTS)).await?;
    let (db, receipts) = &*shop;

    let mut connection = PgConnection::connect(&db.url).await?;
    let mut order = connection.begin().await?;
    sqlx::query("INSERT INTO orders (id) VALUES (17)").execute(&mut *order).await?;
    receipts.send(&mut *order, &NewJob::new(&17)?).await?;
    Ok(order.commit().await?)
}
```

- `fixture(resources::DB)` lends one resource, and `db.url` reads its connection. A tuple lends up to eight together
- Lease a queue or stream together with the database it belongs to. Alone, it gets a database of its own
- `resources::RECEIPTS.queue()` lends a whole queue where the app only sends or only receives, so the test can take the other side
- Databases have the declared schema and extensions, and no rows. The engine reads the SQL files anew for each fixture
- Constants can be leased only when the app depends on `zirbana-resources`. Other resources do not compile here
- Without generated code, `Resource::with_request` states what to lease

### [01.1]-[APP_CODE]

`shop.variables()` has the environment variables the app reads those resources from, such as `ZIRBANA_DB_URL`. Pass them to a program of the app, or read its resources from them:

```rust
let server = Command::new(env!("CARGO_BIN_EXE_shop")).envs(shop.variables()).spawn()?;
let db = resources::DB.read_from(|name| shop.variables().get(name))?;
```

## [02]-[END]

Tests need no cleanup. Databases, keys and files of a lease go, whichever way it ends:

| [INDEX] | [EVENT]                                 | [EFFECT]                                                         |
| :-----: | :-------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | Fixture dropped, also by `?` or a panic | Engine releases the lease. The test goes on without waiting      |
|  [02]   | `fixture.release().await`               | Returns once the lease is released, or with the reason it failed |
|  [03]   | Future dropped before its answer        | Engine releases the lease as soon as it is granted               |
|  [04]   | Test process ended or killed            | Engine sees its connection close and releases all leases         |

Open clients after the fixture. Rust drops them first then, so they close before their services go. A client that stays open does not hold a release back.

## [03]-[SERVERS]

Fixtures whose servers would start alike share them, across all test processes on the computer. The last one leaves the servers running for 10 more seconds. They keep their data in memory.

`own_fixture` starts servers for one fixture. Each connection then is a `Container`, which the test can stop, crash and start:

```rust
let shop = own_fixture((resources::DB, resources::CART)).await?;
let (db, cart) = &*shop;
let session = PgConnection::connect(&db.url).await?;
db.crash().await?;
db.start().await?;
```

- `stop` ends a server as an orderly shutdown does. `crash` kills it, so nothing is flushed
- `start` returns when the server is ready. Address, logins and committed data stay
- Resources on one server go away together, as a queue does with its database

## [04]-[RUNNING_APP]

`resources::APP` runs the app with its resources and the apps it calls. Its processes start as they do under `zirbana up`.

```rust
use shop::resources::{self, processes};

let shop = fixture(resources::APP).await?;
let page = reqwest::get(&shop.process(processes::WEB)?.url).await?;
let db = shop.resource(resources::DB)?;
shop.process(processes::WORKER)?.crash().await?;
```

- Every process is a `Container`, as it belongs to this fixture alone. With `own_fixture`, `shop.container(resources::DB)?` is one for a resource
- Keep a `Container` as long as you need it. The lease ends with the fixture and the last of them, or with `release`
- Constants of another app are refused, also when both apps have a `db`
- `public_url` has a host name of its own for each fixture, so their cookies stay apart
- `Engine::environment` sets variables for the app, which otherwise has those of the test process at the start of the fixture

## [05]-[TEST_RUNNERS]

Each fixture starts a `zirbana` process that holds its lease and ends with it. The servers behind it are shared, whichever test process asks.

For [`rstest`](https://docs.rs/rstest), return the fixture from an async function:

```rust
#[rstest::fixture]
async fn db() -> Fixture<RelationalDatabase> { fixture(resources::DB).await.unwrap() }

#[rstest]
#[tokio::test]
async fn an_order_needs_a_customer(#[future(awt)] db: Fixture<RelationalDatabase>) {}
```

From `own_fixture`, the type is `Fixture<Container<RelationalDatabase>>`. A tuple has one type for each resource, and a running app is `Fixture<RunningApp>` or `Fixture<OwnApp>`.

Fixtures in a `static` last until the test process ends, as Rust drops no statics.

`Engine` selects another executable, folder or environment. The folder decides which definition and SQL files count, and is the package's own by default.

```rust
let engine = Engine { executable: "target/debug/zirbana".into(), ..Engine::default() };
let db = engine.fixture(resources::DB).await?;
```

## [06]-[FAILURES]

Print a `FixtureError` for its `reason`, which names the resource, field or program at fault. Its `class` says what helps:

| [INDEX] | [CLASS]       | [MEANING]                                                          | [NEXT]                                       |
| :-----: | :------------ | :----------------------------------------------------------------- | :------------------------------------------- |
|  [01]   | `Retry`       | Something was busy                                                 | Lease again                                  |
|  [02]   | `Unavailable` | Docker, a registry or `zirbana` itself gave no answer, or it ended | Read standard error, and lease again         |
|  [03]   | `Refused`     | No `zirbana` is found, or request, definition or code does not fit | Correct it, or run `zirbana generate`        |
|  [04]   | `Forbidden`   | Some right or login is missing                                     | Get it from whoever owns what `reason` names |
|  [05]   | `Defect`      | Engine and crate differ in version, or the engine failed           | Bring both to one version, or report it      |

Calls after the end of `zirbana` give the same failure again.

One fixture takes a key once, and resources whose definitions agree in `local`. Lease others in a fixture of their own.
