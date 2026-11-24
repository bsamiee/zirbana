# [ACCESSORS_RUST]

Facts on what the accessors of phase [06] are in a Rust app at the language's own practice, read on 2026-11-24: client crates for each store at their newest release, read in source and run against the pinned stores; what Rust frameworks and peers hand app code; how the module the engine writes compiles, lints, formats, and is found; how values reach a Rust process; and how a Rust test takes a fixture. It starts where `research/accessor-shapes.md`, `accessor-mechanisms.md`, `accessor-consumers.md`, `accessor-peers.md`, and `phase-06-plan.md` slices S10 to S12 stop, repeats none of their rows, and reads no research of another language. Specs read: `CLAUDE.md`, `BRIEF.md`, and `STANDARD.md` whole, `SHAPE.md` sections 03.3, 03.6, 04 to 07, and 09, and `DESIGN.md` sections 05 and 06.5 with decisions [16], [56], [57], [246], [247], [269], [278], [284] to [299], [331] to [338], [344] to [353], [361] to [363], [376], [388], [393], and [472], at `HEAD` `8b558a5` and in the uncommitted tree, where decision [472] names the module `backend`. Crates were read from their `.crate` files on crates.io, cited as `<crate>-<version>/<path>:<line>`; projects on GitHub as `<owner>/<repo>@<ref>:<path>:<line>`. Trials ran on this Mac under Colima with Docker Engine 29.5.2 at API 1.54 on arm64, on Rust 1.100.0 stable and `nightly-2026-11-23`, each container named `zirbana-trial-rs-...` and removed; their projects sit in the scratchpad under `agents/accessors-rust/` (`api`, `glide`, `unset`, `clash`, `env.sh`). This file records facts and decides nothing.

## [01]-[VERSIONS]

| [INDEX] | [CRATE]                                              | [NEWEST]                               | [DATE]     | [ROLE]                                    |
| :-----: | :--------------------------------------------------- | :------------------------------------- | :--------- | :---------------------------------------- |
|  [01]   | Rust                                                 | 1.100.0 stable, 1.101 beta.3           | 2026-11-09 | Toolchain of a consumer's app             |
|  [02]   | `sqlx`                                               | 0.9.1                                  | 2026-11-18 | PostgreSQL, built-in pool                 |
|  [03]   | `tokio-postgres`                                     | 0.7.18                                 | 2026-06-12 | PostgreSQL, pipelined, no pool            |
|  [04]   | `deadpool-postgres`                                  | 0.14.2                                 | 2026-08-26 | Pool over `tokio-postgres`                |
|  [05]   | `diesel`, `diesel-async`                             | 2.4.0, 0.10.0                          | 2026-11-13 | PostgreSQL through a query builder        |
|  [06]   | `sea-orm`                                            | 2.0.4                                  | 2026-09-27 | ORM over `sqlx`, Loco's database          |
|  [07]   | `redis`                                              | 2.0.0-rc.4, 1.8.3 stable               | 2026-11-23 | Valkey and Redis                          |
|  [08]   | `valkey-glide`                                       | 0.10.0, over `glide-core` 0.3.0        | 2026-11-12 | Valkey organization's Rust client         |
|  [09]   | `fred`                                               | 10.1.0                                 | 2025-02-27 | Valkey and Redis, no release since        |
|  [10]   | `aws-sdk-s3`                                         | 1.161.0                                | 2026-11-18 | S3                                        |
|  [11]   | `object_store`                                       | 0.14.2                                 | 2026-09-15 | S3 and other stores, Apache Arrow project |
|  [12]   | `opendal`                                            | 0.59.5                                 | 2026-10-18 | S3 and other stores, Loco's storage       |
|  [13]   | `aws-sdk-s3-transfer-manager`, `aws-s3-transfer`     | 0.4.0, 1.0.0                           | 2026-11-18 | Multipart transfers; second not read      |
|  [14]   | `pgmq`                                               | 0.34.0-alpha.7, 0.33.7 stable          | 2026-09-14 | Client of pgmq                            |
|  [15]   | `tokio`, `axum`                                      | 1.54.1, 0.8.9                          | 2026-10-21 | Runtime, framework                        |
|  [16]   | `loco-rs`                                            | 1.3.1                                  | 2026-11-06 | Framework                                 |
|  [17]   | `shuttle-runtime`, `shuttle-shared-db`               | 0.57.0                                 | 2025-09-11 | Peer; repository archived                 |
|  [18]   | `sst_sdk`, `worker`, `spin-sdk`                      | 4.17.2, 0.9.0, 8.0.0                   | 2026-11-11 | Peers                                     |
|  [19]   | `envconfig`, `confique`, `config`, `figment`, `envy` | 0.11.1, 0.5.0, 0.15.27, 0.10.19, 0.4.2 | 2026-11-22 | Configuration from variables              |
|  [20]   | `testcontainers`, `rstest`                           | 0.28.0, 0.29.0                         | 2026-11-22 | Tests                                     |
|  [21]   | Rust analyzer                                        | `2026-11-23`                           | 2026-11-23 | Editor                                    |
|  [22]   | PgBouncer                                            | 1.26.1, from PGDG in `postgres:19`     | 2026-10-14 | Pooler of `POOL_URL`                      |

- `sqlx` 0.9.1 states `rust-version` 1.94.0, `redis` 2.0.0-rc.4 1.96, `aws-sdk-s3` 1.161.0 1.94.1, `object_store` 0.14.2 1.85, and `valkey-glide` 0.10.0 1.94.1, so each builds on stable 1.100.0
- Rows naming more than one crate date their newest release

## [02]-[STANDING]

| [INDEX] | [FACT]                                                                                                                          | [SOURCE]                             |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------ | :----------------------------------- |
|  [01]   | Module is `backend/mod.rs` beside the binary's root file, declared `mod backend;`, opening with `#![allow(dead_code)]`          | DESIGN [347], [472]; SHAPE:442-443   |
|  [02]   | It holds one struct per key, `resources() -> Result<Resources, Unset>`, and `fixtures` of `&str` constants, from `std` alone    | DESIGN [296]                         |
|  [03]   | `resources()` reads every variable at its call, `PORT` a whole number from 1 to 65535                                           | DESIGN [297]                         |
|  [04]   | Queue `store` is typed as its member word                                                                                       | DESIGN [376]                         |
|  [05]   | Rust apps depend on crate `zirbana` of crates.io for `fixture`, as its development package                                      | DESIGN [393]                         |
|  [06]   | `zirbana-worker` opens with `#![feature(const_convert, const_result_trait_fn, const_trait_impl, default_field_values)]`         | `crates/worker/src/lib.rs:2`         |
|  [07]   | Six more engine crates enable nightly features at their roots: `codegen`, `document`, `planner`, `resolver`, `types`, `zirbana` | `crates/*/src/lib.rs:1-3`, `main.rs` |
|  [08]   | Workspace builds with `-Zthreads=0` and `[unstable]` Cargo settings                                                             | `.cargo/config.toml`                 |
|  [09]   | `POOL_URL` passes PgBouncer in `pool_mode = transaction`, and no decision states `ignore_startup_parameters`                    | DESIGN [269]                         |

## [03]-[CLIENTS]

### [03.1]-[POSTGRESQL]

| [INDEX] | [FACT]                                                                                                                 | [SOURCE]                                                                       |
| :-----: | :--------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------- |
|  [01]   | `sqlx` starts every connection at protocol 3.0 (`196_608`) and negotiates no 3.2                                       | `sqlx-postgres-0.9.1/src/message/startup.rs:32`                                |
|  [02]   | `sqlx` reads a 4-byte cancel key, the 3.0 form                                                                         | `sqlx-postgres-0.9.1/src/message/backend_key_data.rs:10-28`                    |
|  [03]   | `tokio-postgres` sends protocol 3.0 and decodes a 4-byte cancel key                                                    | `postgres-protocol-0.6.12/src/message/frontend.rs:262`, `backend.rs:408-411`   |
|  [04]   | `sqlx` accepts SCRAM-SHA-256 and SCRAM-SHA-256-PLUS and refuses any other SASL mechanism, OAUTHBEARER included         | `sqlx-postgres-0.9.1/src/connection/sasl.rs:29-50`                             |
|  [05]   | `tokio-postgres` holds SCRAM-SHA-256 with channel binding and no OAuth                                                 | `postgres-protocol-0.6.12/src/authentication/sasl.rs:30-170`                   |
|  [06]   | `tokio-postgres` pipelines queries polled at once, with no pipeline mode to enter                                      | `tokio-postgres-0.7.18/src/lib.rs:43-68`                                       |
|  [07]   | `sqlx` caches 100 named statements per connection, and a capacity of 0 prepares unnamed ones                           | `sqlx-postgres-0.9.1/src/options/mod.rs:109`, `connection/executor.rs:31-38`   |
|  [08]   | `sqlx` sends startup parameter `extra_float_digits=2`, where its doc comment states 3, and no URL key turns it off     | `sqlx-postgres-0.9.1/src/options/mod.rs:111`, `:429`, `options/parse.rs:52-91` |
|  [09]   | `PgConnectOptions::extra_float_digits(None)` sends none                                                                | `sqlx-postgres-0.9.1/src/options/mod.rs:456-461`                               |
|  [10]   | `PgConnectOptions::new` reads `PGHOST`, `PGPASSWORD`, `PGSSLMODE`, `PGAPPNAME`, `PGOPTIONS`, and `.pgpass`             | `sqlx-postgres-0.9.1/src/options/mod.rs:67-121`                                |
|  [11]   | `sqlx` runtimes are features `runtime-tokio`, `runtime-smol`, `runtime-async-std`, and `runtime-async-global-executor` | `sqlx-0.9.1/Cargo.toml:155-170`                                                |
|  [12]   | PgBouncer 1.26.1 sets `max_prepared_statements` to 200 by default, by `SHOW CONFIG`                                    | Trial 04[03]                                                                   |

### [03.2]-[VALKEY]

| [INDEX] | [FACT]                                                                                                                    | [SOURCE]                                                                 |
| :-----: | :------------------------------------------------------------------------------------------------------------------------ | :----------------------------------------------------------------------- |
|  [01]   | `redis` takes RESP3 by `?protocol=resp3` in its URL, RESP2 where the URL states none                                      | `redis-2.0.0-rc.4/src/connection.rs:520`, `:561-576`                     |
|  [02]   | Its client-side cache is feature `cache-aio`, marked experimental, over RESP3 alone                                       | `redis-2.0.0-rc.4/src/caching/mod.rs:1-3`, `Cargo.toml:59`               |
|  [03]   | Cluster is `cluster-async`, TLS `tokio-rustls-comp` or `tokio-native-tls-comp`, smol `smol-comp`                          | `redis-2.0.0-rc.4/Cargo.toml:67`, `:154`                                 |
|  [04]   | `connection-manager`, the reconnecting connection, pulls `backon`                                                         | `redis-2.0.0-rc.4/Cargo.toml:73-77`                                      |
|  [05]   | `valkey-glide` is "native Rust client for Valkey and Redis OSS, built on glide-core", imported as `glide`, on tokio alone | `valkey-glide-0.10.0/Cargo.toml:25`, `README.md`                         |
|  [06]   | Its command API mirrors `redis` 1.7.0, and its default feature `sync` adds a blocking client                              | `valkey-glide-0.10.0/README.md`, `Cargo.toml` features                   |
|  [07]   | Its configuration defaults to RESP3, and `from_url` takes `redis://` and `rediss://` and refuses `valkey://`              | `valkey-glide-0.10.0/src/config/common.rs:87-95`, `standalone.rs:96-113` |
|  [08]   | `glide-core` names `aws-config`, `aws-sigv4`, `protobuf`, `rustls`, `zstd`, `lz4`, and its own telemetry crate            | `glide-core-0.3.0/Cargo.toml:136-282`                                    |

### [03.3]-[S3]

| [INDEX] | [FACT]                                                                                                                     | [SOURCE]                                                                                                           |
| :-----: | :------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------- |
|  [01]   | `aws-sdk-s3` computes request checksums `WhenSupported` unless `AWS_REQUEST_CHECKSUM_CALCULATION` or config says otherwise | `aws-config-1.13.3/src/default_provider/checksums.rs:22-46`, `aws-sdk-s3-1.161.0/src/http_request_checksum.rs:314` |
|  [02]   | `aws-sdk-s3` addresses by path only under `force_path_style(true)`                                                         | `aws-sdk-s3-1.161.0/src/config.rs:622-628`                                                                         |
|  [03]   | `object_store` addresses by path unless `with_virtual_hosted_style_request(true)`                                          | `object_store-0.14.2/src/aws/builder.rs:149`, `:971`                                                               |
|  [04]   | `object_store` sends a checksum only under `with_checksum_algorithm`                                                       | `object_store-0.14.2/src/aws/builder.rs:1025`                                                                      |
|  [05]   | `object_store`'s conditional put defaults to `S3ConditionalPut::ETagMatch`, so `PutMode::Create` sends `If-None-Match: *`  | `object_store-0.14.2/src/aws/builder.rs:1074-1075`, `mod.rs:255-260`                                               |
|  [06]   | `object_store` presigns through trait `Signer`                                                                             | `object_store-0.14.2/src/aws/mod.rs:111-144`                                                                       |
|  [07]   | `AmazonS3Builder::from_env` reads `AWS_ENDPOINT`, `AWS_REGION`, `AWS_BUCKET`, and `AWS_ALLOW_HTTP`, never a prefixed name  | `object_store-0.14.2/src/aws/builder.rs:514-549`, `:606`                                                           |

### [03.4]-[QUEUE]

- Rust apps reach a queue through `zirbana-worker`, which takes `{ store, url, name }` (SHAPE:500), and that crate holds no queue API yet ([W3] open)
- `pgmq` 0.33.7 is the client of pgmq itself, and a send inside an app's own transaction is one `select pgmq.send(...)` through `sqlx`
- `research/queue-alternatives.md` holds `apalis-postgres` and the other Rust stores

## [04]-[STORE_TRIALS]

One binary of edition 2024 read its values through the module of section 06 from variables of `env.sh`, as `zirbana exec` would set them, against `postgres:19` and `valkey/valkey:9.2.0` by the pins of `crates/catalog/src`, PgBouncer 1.26.1 installed from PGDG into a second `postgres:19` container in `pool_mode = transaction` with `auth_type = scram-sha-256`, `chrislusf/seaweedfs:4.55` under decision [265]'s flags, and `rustfs/rustfs:1.0.6`. Run as `. ./env.sh && ./target/debug/api <part>`:

| [INDEX] | [CASE]                                                                                    | [RESULT]                                                                                   |
| :-----: | :---------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | `sqlx` pool on `URL`, six bound queries and eight at once                                 | Each answered                                                                              |
|  [02]   | `sqlx` pool on `POOL_URL`                                                                 | `FATAL 08P01 unsupported startup parameter: extra_float_digits`                            |
|  [03]   | PgBouncer given `ignore_startup_parameters = extra_float_digits`, `SHOW CONFIG` read      | `max_prepared_statements` 200; row [02] answered with 100 named statements cached          |
|  [04]   | `tokio-postgres` on each URL: one `prepare`, then 2 queries                               | `42 10` through both                                                                       |
|  [05]   | `redis` on `redis://app:apppw@...` for a user of `~app:*`, then a key outside             | `GET v`; `NoPerm: No permissions to access a key`                                          |
|  [06]   | `redis` on `?protocol=resp3` with `CacheConfig::new()`, 3 `GET`s                          | `CacheStatistics { hit: 2, miss: 1, invalidate: 0 }`                                       |
|  [07]   | `valkey-glide` `from_url` on the same user, inside and outside its prefix                 | `Some("v")`; `PermissionDenied`; `valkey://` refused "Redis URL did not parse"             |
|  [08]   | Cold build of `valkey-glide` with tokio                                                   | 120 s, 343 crates; `redis` with `tokio-comp` and `cache-aio` 84 crates                     |
|  [09]   | `aws-sdk-s3` with default checksums on both stores: put, get, multipart of 5 MiB and 10 B | Each passed, put answering CRC32 `NhCmhg==`                                                |
|  [10]   | `put_object` with `if_none_match("*")` twice, on both stores                              | Written, then `412 PreconditionFailed`                                                     |
|  [11]   | Presigned `GET` of each store, fetched by `curl`                                          | `hello 200`                                                                                |
|  [12]   | Row [09] under `RequestChecksumCalculation::WhenRequired`                                 | Same, put answering no CRC32                                                               |
|  [13]   | `aws-sdk-s3` without `force_path_style` at `http://127.0.0.1:<port>`                      | Addressed by path, passed                                                                  |
|  [14]   | Same at `http://localhost:<port>`                                                         | Signed `orders.localhost`, SeaweedFS answered `NoSuchBucket`                               |
|  [15]   | `object_store` on both stores: put, `PutMode::Create` twice, multipart, signed `GET`      | Passed; second create refused "already exists" from a 412; signed URL by path, `hello 200` |
|  [16]   | Dependency trees, `cargo tree -p <crate> -e normal`                                       | `tokio-postgres` 76, `redis` 84, `sqlx` 141, `object_store` 180, `aws-sdk-s3` 257 crates   |

- Neither SeaweedFS 4.55 nor RustFS 1.0.6 refused a checksum the SDK sends by default, for bodies held in memory
- Row [14] holds for any host name, the network alias a container of `local` receives under decision [284] among them, so the same app code at a container needs path style that a host process at `127.0.0.1` gets without asking

## [05]-[HAND_OVER]

What Rust frameworks and peers hand app code, read in source by a research agent (`Unverified:` marks what that reading could not confirm):

| [INDEX] | [PEER]                  | [HANDS_OVER]                                                                                     | [POOL_OWNED_BY]               | [MISSING_VALUE]                                                      | [SOURCE]                                                               |
| :-----: | :---------------------- | :----------------------------------------------------------------------------------------------- | :---------------------------- | :------------------------------------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | Axum 0.8.9 examples     | Text of `std::env::var("DATABASE_URL")`; app builds `PgPoolOptions`, shares it by `State`        | App                           | Falls back to a literal URL, then `expect`                           | `tokio-rs/axum@axum-v0.8.9:examples/sqlx-postgres/src/main.rs:38-80`   |
|  [02]   | Loco 1.3.1              | `AppContext` of a SeaORM connection, queue, cache, storage, config                               | Framework                     | "environment variable `{name}` not found and no `default` was given" | `loco-rs-1.3.1/src/app.rs:260-300`, `src/tera.rs:18-27`                |
|  [03]   | Shuttle 0.57.0          | `main` arguments typed by attribute: `String`, `sqlx::PgPool`, diesel pools, `opendal::Operator` | Framework builds, `main` owns | Provisioning fails with exit 131 or 132                              | `shuttle-shared-db-0.57.0/src/postgres.rs:19-177`                      |
|  [04]   | `sst_sdk` 4.17.2        | `get::<D>(name)` into a struct the caller writes                                                 | App                           | "Resource not found"                                                 | `sst_sdk-4.17.2/src/lib.rs:11-78`                                      |
|  [05]   | `worker` 0.9.0          | `env.d1("DB")`, `env.bucket(..)`, `env.secret(..)` by text name                                  | Host                          | "Binding `{name}` is undefined."                                     | `worker-0.9.0/src/env.rs:32-157`                                       |
|  [06]   | `spin-sdk` 8.0.0        | `variables::get(key)` text; `pg::Connection::open(address)`                                      | Host, no pool                 | Variant `undefined`                                                  | `spin-sdk-8.0.0/src/variables.rs:61-63`, `src/pg.rs:172-198`           |
|  [07]   | `envconfig` 0.11.1      | Struct filled by `#[envconfig(from = "X")]`, parsed by `FromStr`                                 | App                           | "Environment variable {name} is missing"                             | `envconfig-0.11.1/src/error.rs:15-19`                                  |
|  [08]   | `confique` 0.5.0        | Struct filled by `#[config(env = "KEY")]`                                                        | App                           | "required configuration value is missing: '{path}'", a field path    | `confique-0.5.0/src/error.rs:115-116`                                  |
|  [09]   | `#[sqlx::test]` 0.9.1   | `PgPool`, a connection, or `(PoolOptions, ConnectOptions)` per test                              | Harness                       | Panics "DATABASE_URL must be set"                                    | `sqlx-core-0.9.1/src/testing/mod.rs:87-146`                            |
|  [10]   | `testcontainers` 0.28.0 | Container guard of a test                                                                        | Guard, removed at `Drop`      | Not applicable                                                       | `testcontainers-0.28.0/src/core/containers/async_container.rs:244-291` |

- Loco reads configuration from `config/<environment>.yaml` rendered as a template, and its code reads no `DATABASE_URL` or `REDIS_URL` itself: those names sit in the YAML its generator writes (`loco-rs-1.3.1/src/config/mod.rs:184-246`, `src/config/template.rs:314`)
- Loco's Redis queue takes `redis`, its cache `bb8-redis`, its Postgres queue `sqlx`, and its storage `opendal`, each behind a feature (`loco-rs-1.3.1/Cargo.toml:134-176`)
- `shuttle-hq/shuttle` is archived, with tag v0.57.3 of 2025-09-30 newest and no retirement notice in its README
- `sqlx`, `redis`, `aws-sdk-s3`, and `object_store` each build a client from text or fields with no knowledge of a resource name, so every Rust peer above that is not a host or a framework hands text and leaves the client to the app

## [06]-[MODULE]

Module tried, as the writer would emit it for app `api` with `db: postgres()`, `cache: cache()`, `jobs: queue()`, `files: bucket()`, `logLevel: setting('info')`, and `stripeKey: secret()`, cut to one record (`scratchpad/agents/accessors-rust/mod.final.rs` holds it whole):

```rust
// @generated from the definition of app `api` by each command that starts from it, and an edit is lost at the next one
//! What app `api` requested in its declaration, read from the variables the engine sets.
#![allow(dead_code, reason = "an app reads the part of its requests it uses")]

use std::{env, error, fmt, num::NonZero};

/// `db`, a PostgreSQL database.
#[derive(Clone, PartialEq, Eq)]
pub struct Db {
    /// Host of the server.
    pub host: String,
    /// Port of the server.
    pub port: NonZero<u16>,
    /// `postgresql://` address of the pooler in transaction mode, for queries.
    pub pool_url: String,
}

impl fmt::Debug for Db {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Db").field("host", &self.host).field("port", &self.port).finish_non_exhaustive()
    }
}

/// Reads every variable of app `api`.
///
/// # Errors
///
/// [`Unset`] names the first variable absent or malformed.
pub fn resources() -> Result<Resources, Unset> {
    Ok(Resources { db: Db { host: text("ZIRBANA_DB_HOST")?, port: port("ZIRBANA_DB_PORT")?, pool_url: text("ZIRBANA_DB_POOL_URL")? } })
}
```

Each case below ran on 1.100.0 and on `nightly-2026-11-23` alike, under `warnings = "deny"`, `clippy::pedantic` and `clippy::nursery` at warn, and `clippy::allow_attributes` at deny:

| [INDEX] | [CASE]                                                                                           | [RESULT]                                                                                                 |
| :-----: | :----------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------- |
|  [01]   | No allow attribute, every record's `Debug` written by hand, `main` reading `r.db.pool_url` alone | Bin build clean: a field a hand-written `Debug` reads is not dead                                        |
|  [02]   | Row [01] with `fixtures` under `#[cfg(test)]` and no test reading it                             | `cargo test` fails: "constant `DB` is never used" for each constant                                      |
|  [03]   | `#![allow(dead_code)]` at the module's top                                                       | Passes; `clippy::allow_attributes` refuses outer `#[allow]` alone                                        |
|  [04]   | Row [03] under `clippy::allow_attributes_without_reason`                                         | "`allow` attribute without specifying a reason"; passes with `reason = "..."`                            |
|  [05]   | `pub mod backend;` in `src/lib.rs` under `#![warn(missing_docs)]`, undocumented fields           | 27 "missing documentation for a struct field", 4 for a constant, no dead code                            |
|  [06]   | Every public item documented, in the lib form and the bin form                                   | Clean; `clippy::missing_docs_in_private_items` asks docs of private `text`, `port`, `HIDDEN`             |
|  [07]   | `clippy::mod_module_files`, a restriction lint                                                   | "`mod.rs` files are not allowed, found `src/backend/mod.rs`"                                             |
|  [08]   | `cargo fmt --check` over the module as written                                                   | Diffs: rustfmt 1.100.0 formats a file marked `@generated` (`format_generated_files = true`)              |
|  [09]   | `format_generated_files = false` in `rustfmt.toml`                                               | Stable: "can't set ..., unstable features are only available in nightly channel"; nightly skips the file |
|  [10]   | `#![rustfmt::skip]` inside the module                                                            | E0658 "custom inner attributes are unstable" on stable                                                   |
|  [11]   | `#[rustfmt::skip]` on the `mod backend;` line                                                    | `cargo fmt --check` passes, the build passes                                                             |
|  [12]   | `fn main() -> Result<(), backend::Unset>` with a variable unset                                  | `Error: Unset { name: "ZIRBANA_CACHE_PREFIX", fault: Missing }`, exit 1: `main` prints `Debug`           |
|  [13]   | `impl From<&Files> for aws_sdk_s3::Config` and `TryFrom<&Db> for PgConnectOptions` in the module | Compiles: the module's own type as parameter meets the orphan rule                                       |
|  [14]   | `cargo metadata` of the app                                                                      | `resolve.nodes[].features` lists each client crate's enabled features                                    |
|  [15]   | Package named `backend` with a lib, `mod backend;` in its `main.rs`, then `use backend::hello`   | E0432 "no `hello` in `backend`": the module shadows the library, which needs `::backend`                 |
|  [16]   | Integration test declaring `#[path = "../src/backend/mod.rs"] mod backend;`                      | Reads `backend::fixtures::DB` and passes                                                                 |

- GitHub code search counted 4,024 `Cargo.toml` files holding `name = "backend"` and 23,872 Rust files holding `mod backend;` on 2026-11-24
- `src/backend.rs` beside `src/backend/mod.rs` fails E0761, so an app with a module `backend` of its own meets the engine's folder
- `.gitignore` files in `src/backend/` cover that folder alone, so the file of a self-ignoring folder is `backend/mod.rs`, never `backend.rs`
- Rust analyzer `2026-11-23` walks its roots with `walkdir`, filtering by configured exclusions and never by `.gitignore` (`rust-lang/rust-analyzer@2026-11-23:crates/vfs-notify/src/lib.rs:297-316`)
- Cargo 1.100.0 reports `cargo::unused_dependencies` at warn by default, naming each dependency no target uses

## [07]-[PROCESS_VALUES]

- `std::env::var` returns `VarError::NotPresent` or `NotUnicode` and names no variable, and `str::parse::<NonZero<u16>>` refuses 0 and anything past 65535, the rule of decision [297]
- Edition 2024 makes `std::env::set_var` unsafe: a call outside `unsafe` fails E0133 on 1.100.0, so a test that sets a variable for `resources()` writes `unsafe`, and threads of one test binary share one environment
- `resources()` needs no runtime: it reads variables synchronously, so one call serves tokio, smol, a thread, and a process of one command alike
- Processes run once per request read their values at each start, and a pool held in a `static` outlives one handler call where the runtime does; Unverified: `lambda_runtime`'s current release was not read

## [08]-[TESTS]

| [INDEX] | [CASE]                                                                                                     | [RESULT]                                               |
| :-----: | :--------------------------------------------------------------------------------------------------------- | :----------------------------------------------------- |
|  [01]   | One `sqlx` `PgPool` in a `static` `OnceCell`, made in the first of 2 `#[tokio::test]`s, used by the second | Both passed under `--test-threads=1`                   |
|  [02]   | One `tokio-postgres` `Client` the same way, its connection task spawned in the first test's runtime        | Second test fails `Error { kind: Closed }`             |
|  [03]   | `#![feature(async_drop)]`                                                                                  | E0554 on 1.100.0; "incomplete" on `nightly-2026-11-23` |

- `cargo test` runs a binary's tests as threads of one process with a runtime per `#[tokio::test]`, so an engine connection a fixture client opens with a tokio task in one test dies with that test's runtime (row [02])
- Fixture scopes in Rust end at `Drop`, which runs no `async` code (row [03]); `testcontainers` 0.28.0 removes a container in `Drop` through `block_in_place` on a multi-thread runtime and a worker thread on a current-thread one (`testcontainers-0.28.0/src/core/async_drop.rs:16-34`)
- `#[sqlx::test]` makes a database per test path with plain `CREATE DATABASE`, keeps a failed test's database, and shares one master pool per process (`sqlx-postgres-0.9.1/src/testing/mod.rs:93-186`, `sqlx-core-0.9.1/src/testing/mod.rs:200-247`)
- Fixture records of crate `zirbana` are types of that crate, and app code taking `&backend::Db` refuses them: Rust types are nominal, so decision [292]'s same field names give no same type
- Crates.io refuses a `.crate` over 10 MB (`rust-lang/crates.io@7866a45991:src/config/publish_limits.rs:34`), and `protoc-bin-vendored` 3.3.0 publishes one crate per platform holding its binary, naming all of them and choosing one at run time (`protoc-bin-vendored-3.3.0/src/lib.rs:81-87`)

## [09]-[CONTRADICTIONS]

| [INDEX] | [LINE]                                          | [FACT]                                                                                                                                                |
| :-----: | :---------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | DESIGN [63], `crates/worker/src/lib.rs:2`       | `zirbana-worker` fails E0554 on stable 1.100.0, so a Rust app on stable cannot depend on it (section 02 rows [06] to [08])                            |
|  [02]   | DESIGN [393], SHAPE:797-798                     | Crate `zirbana` built from crates that enable nightly features fails on stable, and the engine cannot sit inside a `.crate` of 10 MB for five targets |
|  [03]   | DESIGN [269]                                    | `sqlx` 0.9.1 on `POOL_URL` fails at startup until PgBouncer ignores `extra_float_digits` (section 04 rows [02], [03])                                 |
|  [04]   | DESIGN [347], SHAPE:443                         | `#![allow(dead_code)]` fails `clippy::allow_attributes_without_reason`; with `reason` it passes every lint tried                                      |
|  [05]   | DESIGN [347], [472]: beside the binary's root   | Apps with a library reach the module from integration tests only as `pub mod backend;` in `lib.rs`, where undocumented items fail `missing_docs`      |
|  [06]   | DESIGN [472]                                    | `mod backend;` shadows a package or dependency named `backend` and meets an app's own module `backend` (section 06 row [15] and notes)                |
|  [07]   | DESIGN [292]                                    | Nominal types: a record of crate `zirbana` is not `backend::Db` (section 08)                                                                          |
|  [08]   | DESIGN [297]: fails naming the variable         | Returned from `main`, `Unset` prints its derived `Debug`, not a sentence (section 06 row [12])                                                        |
|  [09]   | SHAPE:434, DESIGN section 05: bucket properties | Path-style addressing is a client setting `aws-sdk-s3` needs at any host name, and no property states it (section 04 rows [13], [14])                 |
|  [10]   | `research/phase-06-plan.md` S10 tests           | "The Rust golden compiles as a module of a test of `tests`", where a consumer's `cargo fmt --check` also reads the file (section 06 row [08])         |

## [10]-[UNVERIFIED]

- Unverified: live completion in an editor over `src/backend/mod.rs` after a rewrite, where rust-analyzer's walk reads ignored files; settled by rewriting the file with VS Code open on the `api` project
- Unverified: `aws-sdk-s3` streaming bodies of unknown length, which send `aws-chunked` with a trailing checksum, against SeaweedFS and RustFS; settled by `ByteStream::from_path` of a large file in trial `api s3`
- Unverified: `aws-s3-transfer` 1.0.0 of 2026-11-18, which this reading did not open; settled by its `Cargo.toml` and README
- Unverified: OAuth through PgBouncer, since neither Rust client speaks OAUTHBEARER; settled by a client release that names it
- Unverified: `envconfig`'s `nested` attribute, read from its README alone; settled by `envconfig_derive` 0.11.1 source
- Unverified: whether Cargo downloads platform crates a `[target.'cfg(...)'.dependencies]` table leaves out on this target; settled by `cargo fetch --target aarch64-apple-darwin` over such a manifest
- Unverified: `lambda_runtime` and a pool across invocations; settled by its newest release's examples
