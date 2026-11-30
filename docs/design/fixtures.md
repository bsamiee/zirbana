# [FIXTURES]

Fixture is a part value started for one block of test code, by the engine, in every language a test is written in. The engine does the work a container library does once for every language, so no second container library enters a project.

## [01]-[FIXTURES]

- Every fixture is the part value an app declares, started from its member's catalog image with that member's extensions and settings
- Every request under `needs` naming a part or an integration takes a fixture, so no category holds a part a test cannot start
- Process reference takes none, since another app's process is app code a test starts and passes by its own address
- Tested servers equal deployed ones, a fixture server's durability settings aside
- Fixtures are ephemeral: the engine starts one at its line and removes it at the end of the block that binds it, and no state unit knows it
- Test in any language takes a fixture by key as `fixtures.<key>` of its app's file, the declared part value with its `structure` folder from the definition root
- Tests start a fixture without running the definition, and a bare part value (`fixture(postgres())`) needs no definition either
- Tests never reach a development or deployed instance
- `fixture` and the engine that starts it arrive with `zirbana` as a development dependency of each language, the crate `zirbana` for Rust
- `instance: 'shared'`, the default, takes a share on a server the run shares, and `instance: 'own'` gives a container per fixture
- Fixture reads its `structure` folder from the nearest recorded definition root above its test process's working folder
- Under no recorded root it reads the folder from its working folder, the one base there, which serves a bare part value
- Test runners start under the root: Node and pytest where a person runs them, Cargo at the package's root, `dotnet test` in `bin` or `artifacts`
- Working folder alone fails `dotnet test` and pytest from the root, since a declaration's `structure` is read from its app's folder
- No client sends a folder, no marker file exists, and no path of a computer enters an app's file, which each image build holds

Scope:
- Fixture's scope is the block holding its binding: `await using` in TypeScript and C#, `with` in Python, and a Rust binding dropped at its block's end
- Its release runs when that block ends by return, failed assertion, or throw
- Block is one test or part of one, so no fixture spans more than one test
- Work tests share belongs to the engine and lasts the run: the server, and one template per distinct request holding its extensions and structure
- What remains per test is a copy, 15 to 21 ms for a template of 40 tables and 13 MB, or an own server answering 0.8 s after its start
- Module's `await using` releases once the module finishes evaluating, before any test of Vitest, `node:test`, or Bun runs, so module scope holds no fixture
- One process holds one file under Vitest's `forks` pool and `node --test`, and every file under Bun, Deno, and Vitest's `threads` pool, so a process names no scope
- No package holds a runner's fixture, hook, or plugin, and the `fixture` method of `attach` takes no scope

Choice by what a test needs:

| [INDEX] | [TEST_NEEDS]                             | [USES]                                        | [STATED_AS]                          |
| :-----: | :--------------------------------------- | :-------------------------------------------- | :----------------------------------- |
|  [01]   | Logic alone                              | No fixture                                    | Nothing                              |
|  [02]   | SQL with no extension or server behavior | In-process engine (PGlite)                    | Outside this product                 |
|  [03]   | Database on a production-like server     | One server per run, a fresh database per test | `fixture(part)`, the default         |
|  [04]   | Control of a server process              | One container per fixture                     | `fixture(part, { instance: 'own' })` |

`instance: 'own'` serves a test that pauses a server or cuts its network, which needs a container no other test shares.

## [02]-[VALUES]

Every fixture hands test code its request's values, which a test passes where app code passes what `resources()` returns, in the form its language's types accept where app code takes its record:

| [INDEX] | [LANGUAGE] | [FIXTURE_ANSWERS]                                                                                                          |
| :-----: | :--------- | :------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | TypeScript | `fixture(fixtures.<key>)` answers an object the file's interface accepts by structure, released by `await using`           |
|  [02]   | Python     | `with fixture(fixtures.<key>) as <key>` yields the key's record class `R` of `Fixture[R]`, built by keyword                |
|  [03]   | C#         | `await using var` maps `ZIRBANA_` names to values, which `UseSetting` passes and `Resources.Load(IConfiguration)` reads    |
|  [04]   | Rust       | `fixture(fixtures::<KEY>)` answers a guard that derefs to the `backend` record its pair's `read` built, released at `Drop` |

- One type in every language fails where Python, C#, and Rust check a type by its name, and TypeScript checks a record by its structure
- Protocols over `record: type[R]` yield the app's own class in `ty`, Pyright, and basedpyright
- `Zirbana` compiles against no app's record, and separate xUnit classes give their hosts separate databases through `UseSetting`
- Records of crate `zirbana` are no `backend::Db`, `set_var` is unsafe in edition 2024 and shared by a test binary's threads
- Lookups keep `backend` from `std` alone
- `fixtures::<KEY>` of `backend` is a `Fixture<R>`, the pair of its request's document form and `R::read`, so crate `zirbana` builds the app's own record without naming it
- `read` takes `&dyn Fn(&str) -> Option<String>`, since a constant holds no function pointer to a generic `impl Fn` parameter
- `pub type Fixture<R>` names that pair, since spelled out it trips `clippy::type_complexity`
- TypeScript's record carries `Symbol.asyncDispose` and stays assignable to the file's interface under `exactOptionalPropertyTypes`
- Python's `fixture` is a sync context manager, which a sync test and an async test hold alike
- C#'s `Fixture` takes no `CancellationToken`, since xUnit v3's analyzer xUnit1051 warns at each call leaving one out, and its member's readiness bounds a start
- Rust's client is synchronous over `std::process`, with one session per test process in a `static`, so it outlives each `#[tokio::test]` runtime
- Rust's `Drop` sends `release` and waits for its answer, during a panic's unwinding too
- Values are those a host process receives: `127.0.0.1`, the server's published ports, and the share's own user, database, and password

## [03]-[POSTGRESQL]

Every PostgreSQL fixture is by default a fresh database per test, copied from a template, on one server per test run. The server holds one template database per distinct request, carrying the request's extensions, its structure, and the work schema, and each test copies it.

Server:
- Shared server of a run is the container `zirbana.fixture.<label>.<instance>` of the Docker project `fixture.<label>`, beside its PgBouncer
- It is made once under the lock `fixture/<instance>.lock` of the engine's folder, and a second test process finds it by that name
- Lock serves the shared server alone, since an `own` server's project is its process's own
- Server found without each of its containers running is made again whole
- Pooler, server, and network a prior start left are removed before the creates
- Container names come from the names the plan gives a part's resources, their `Address`, so no suffix is spelled beside the catalog's
- It runs on a bridge network of its project, labelled with the run's session label and the engine's version
- Docker's default bridge resolves no container name, and PgBouncer reaches its server by name
- Its ports are loopback ports `docker` draws and checks at each start as a part's are, and never kept, so only a test process on this computer reaches it
- No record of a unit finds it, since a fixture keeps no record
- `session attach` reaches Docker at the engine's endpoint, and starts the Mac's guest under `lima/start.lock` where it does not run, as each command needing Docker does
- `own` fixture is the same server in the project `fixture.<label>.<attach pid>.<handle>`, removed with its PgBouncer and network at the end of its block
- Fixture servers, shared or own, run with `fsync=off`, `synchronous_commit=off`, and `full_page_writes=off`
- Those settings change durability and no SQL behavior, and a fixture outlives no test
- It runs on its container's anonymous volume and on no tmpfs, since tmpfs spends the guest's memory
- It keeps PostgreSQL 19.0's own memory settings, and its `max_connections` takes the whole `MemTotal` of its Docker endpoint as budget

Template:
- Templates are named `t_<16 hex digits>`, the first digits of a SHA-256 over the request's RFC 8785 bytes and each file of its structure folder
- Files enter the hash by name and bytes in name order, each piece prefixed by its length
- Servers outlive their run by 10 seconds, and a document form holds a structure folder's path and not its content
- Names from the request alone then serve old structure to a later run
- Template holds the request's extensions and its structure, applied as to a fresh database, so each copy holds the declared tables at once
- Structure is the `.sql` files of the folder run directly, in byte order of their names, in one transaction as its migrator
- Template database of a share holds its work schema, and a copy carries its queues, messages, key index, and grants
- Template is marked `IS_TEMPLATE true ALLOW_CONNECTIONS false`, since a session on a template fails a copy after about 5 seconds
- Templates found unmarked, left by an interrupted start, are dropped and made again

Copy per scope:
- Each copy's number comes from the sequence `fixtures` of database `postgres`, and the copy is `<template>_<n>`
- Each role the share procedure gives its request is made per copy with a fresh password, a member of the template's role of that kind
- Under `structure` the copy so holds migrator `<template>_<n>_owner`, runtime role `<template>_<n>`, and reader `<template>_<n>_read`
- Values name the runtime role and the reader as a deployed share's do, so a test reaches the database with an app's own rights
- Each copy is `CREATE DATABASE "<template>_<n>" OWNER "<owner>" TEMPLATE "<template>" STRATEGY WAL_LOG`
- `<owner>` is the migrator `<template>_<n>_owner` under `structure`, else the runtime role, as a deployed share's owner is
- Database's owner holds schema `public` through `pg_database_owner`, so a runtime role owning it could change a structure the folder states
- Database grants are made per copy, every right revoked from `PUBLIC`, since a copy takes no grant of its template database
- `FILE_COPY` is slower than `WAL_LOG` in every timed case
- At its scope's end the copy is dropped `WITH (FORCE)`, then its roles

## [04]-[OTHER_PARTS]

Each other request's fixture is a fresh share of its member on the run's server of that member, made by that member's own share procedure, spelled `<spelling>_<n>`, and dropped at the end of its scope. `instance: 'own'` gives it a container of its member per test:
- Queue's fixture holds the PostgreSQL request it commits in, so it starts one copy of that share's template holding its work schema
- Queue's fixture taken while its caller holds a fixture of that request answers that copy, so a send in the test's transaction reaches the queue
- Taken alone, it starts a copy of its own, and its `URL` names that copy
- Stream fixtures are one copy of the stream's database holding its work schema, dropped at the end of their scope
- `cache` fixtures are a prefix and its user on the run's cache server, `allkeys-lru` as deployed
- `kv` fixtures are a prefix and its user on a Valkey server of their own request per run, `noeviction` as deployed, so separate requests share none
- Each fixture server's `maxmemory` is 75 percent of the `MemTotal` of its Docker endpoint, the budget a fixture server takes
- `bucket` fixtures are a bucket and its identity, the reverse proxy member publishing the loopback port `ENDPOINT` names, the server none
- `sqlite` fixtures are a new database file in a folder of their own per scope, its `PATH` that file, removed at the end of their scope
- `clickhouse` fixtures are a database and its users on the run's ClickHouse server, holding the request's `structure` and each stream's table as a deployed share holds them
- `identity` fixtures are a project and its clients on the run's Zitadel instance, made as a deployed request's are, its redirects at `http://localhost:<port>`
- `mail` fixtures are their send queue on a copy, which the run's relay submits to the run's Mailpit, whose capture a test reads
- `flags` fixtures are a flagd of their own per scope over OFREP, serving each flag at the default its request states
- `authorization` fixtures are a store on the run's OpenFGA server, its request's model written as a deployed request's is
- `devices` fixtures are a provisioner on the run's step-ca, which enrolls a test's device as the environment's authority does
- `mqtt` fixtures are a backend client on the run's Mosquitto, which accepts certificates of that step-ca as a deployed broker does
- `keys` fixtures are an issuer on the run's gateway, whose management API creates, limits, and revokes keys as deployed
- `inference` fixtures are a key at the run's gateway, which forwards to each listed provider by the credential the invoking environment holds
- Model provider credential the invoking environment lacks refuses its fixture by variable, as `exec` refuses a missing secret
- `webhooks` fixtures are their send queue on a copy, which the run's relay delivers to the endpoints a test registers through its management API
- `audit` fixtures are their send queue on a copy, which the run's relay writes into the run's audit bucket
- `webhook` fixtures are the run's relay verifying each request a test signs by its `SECRET` and posts to its `URL`, then committing it to its queue
- `<vendor>.events` fixtures are their queue on a copy, which the run's relay fills from the vendor sandbox's event list, as under `local`
- `push` fixtures are their send queue on a copy, which a test reads, since APNs, FCM, and a push service each take a token only a device holds
- `sms` fixtures are their send queue on a copy, which the run's relay captures as `sms()` captures by default, a test reading each text there
- `updates` fixtures are the management token and device values of the run's Mender server, made as deployed, its artifacts in the run's object storage
- Run's servers of every member share the run's project and network, are made under their own `fixture/<instance>.lock`, and end with the run

## [05]-[ATTACH]

`zirbana session attach` holds the session label of its caller's test runner and answers its caller's fixture requests:
- `fixture` starts the fixture's containers, and each language's package turns `values` into its form
- `attach` inherits its caller's working folder and walks upward from it once, at its first request stating `structure`, reading each ancestor's entry by its path
- `attach` holds the label, reaches Docker, and answers its caller, while `serve` counts connections and removes a label's objects alone
- Session process that closes the held connection ends `attach` with an error, as it ends `up`
- Killed test processes leave nothing: the session process, outside the test's process tree, removes a run's fixtures after its last connection
