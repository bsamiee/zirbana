# [SHAPE]

Declare a backend once in `backend.ts` or `backend.py`. Each app names the resources it uses. Environments choose where to run them. App code opens connections with its own drivers.

Install the engine and SDK from the same [private release bundle](../README.md#01-start). Builds can share version `0.0.0`, so select one workflow run. The bundle works without a Zirbana checkout or a public package release.

In a project with one HTTP app, `zirbana init --port 8080` discovers its source and writes a definition. Run `zirbana up` from that folder or any folder below it. [Initialization](design/development.md#031-initialization) covers projects with more than one app and adding a deployment machine.

## [01]-[DEFINITION]

For a backend with an API and an archive worker, start with the [guestbook API](../examples/guestbook/api) and add an `archive` package beside `api`. Both are Node packages with a lockfile and runtime dependencies on `postgres` and `zirbana`. Include the optional [Linux engine package](../sdks/typescript/zirbana/README.md#05-engine) for the worker's target architecture. Keep local tarballs inside the build context.

TypeScript exports the backend as default. Builders take required arguments first, then an options object.

```ts
import { app, backend, environment, instance, local, machine, node, postgres, queue, receive, ssh } from 'zirbana';

const signed = queue('signed', { message: { type: 'string' } });
const api = app('api', node('./api'), {
    resources: { db: postgres({ structure: './sql', queries: './queries', extensions: ['pg_trgm'] }), signed },
    settings: { title: 'Guestbook' },
    processes: { web: { entry: ['node', 'server.ts'], port: 8080 } },
});
const archive = app('archive', node('./archive'), {
    resources: { db: postgres({ structure: './sql' }), signed: receive(signed) },
    processes: { worker: { entry: ['node', 'worker.ts'] } },
});
const primary = instance('postgres', 'primary', { serves: [api, archive] });
const web = machine('web', ssh({ host: '203.0.113.7' }));

export default backend('book', api, archive, local(primary), environment('production', web, primary));
```

In each environment, `primary` runs one PostgreSQL server with separate databases and logins for `api` and `archive`. Each calls its own database `db`. Both refer to one queue, `signed`, stored in the archive database. [Sending and receiving](#031-jobs) adds the worker, its schema and a command to sign the book.

Python can declare the original Node app. Use this `backend.py` in place of `backend.ts` for the [single-app example](../examples/guestbook). Python exports `project` and takes options by keyword.

```python
from zirbana import app, backend, environment, machine, node, postgres, ssh

api = app(
    "api",
    node("./api"),
    resources={"db": postgres(structure="./sql", queries="./queries", extensions=["pg_trgm"])},
    processes={"web": {"entry": ["node", "server.ts"], "port": 8080}},
)
web = machine("web", ssh(host="203.0.113.7"))

project = backend("guestbook", api, environment("production", web))
```

### [01.1]-[APPS]

Source paths start at the definition folder. PostgreSQL paths for `structure` and `queries` start at the app folder.

| [INDEX] | [SOURCE]                          | [INPUT]                            | [DEFAULT_COMMAND]          |
| :-----: | :-------------------------------- | :--------------------------------- | :------------------------- |
|  [01]   | `node('./api')`                   | `npm`, pnpm, Yarn or Bun lockfile  | `npm start`                |
|  [02]   | `python('./api')`                 | Lockfile or hashed requirements    | Supply `entry`             |
|  [03]   | `dotnet('./Api/Api.csproj')`      | .NET project file                  | `./Api` with default build |
|  [04]   | `rust('./api', { bin: 'api' })`   | Crate in a Cargo workspace         | `api` with default build   |
|  [05]   | `files('dist', node('./site'))`   | Static folder from a build or disk | File server on 8787        |
|  [06]   | `image('<name>@sha256:<digest>')` | Container image pinned by digest   | Image command              |
|  [07]   | Dockerfile source                 | Existing Dockerfile and context    | Image command              |

Omit `processes` for one `web` process. Declaring processes replaces that default. Use `entry` for a custom command and `port` for a listener. Only `files` has a default port. Bind to `0.0.0.0` on `PORT` inside the container. Without a route, the first replica on each machine publishes on loopback and must release its port before replacement. See [processes](design/processes.md) for readiness, tasks and replicas.

Each key in `resources` names a connection. `postgres()`, `cache()`, `kv()`, `stream()`, `bucket()` and `queue()` belong to their app. Give a [bucket](design/object-storage.md) a name to share its objects and login. Give a queue a name to let many apps send and exactly one receive. Reuse the named declaration so every app requests the same options.

Settings accept strings, integers, booleans and secret references. For `app:api`, `paymentKey: secret()` reads `ZIRBANA_APP_API__PAYMENT_KEY` and supplies `ZIRBANA_PAYMENT_KEY`. To give an existing client its usual variable, add `env: { DATABASE_URL: connectionField('db', 'poolUrl') }` to the app or process. See [program values](design/definition.md#041-program_values) for imports and selecting another app's connection.

On a source, `env` supplies public build inputs and `secrets: ['NPM_TOKEN']` mounts a value from the [application secret source](design/security.md#011-sources). In a pnpm workspace, `includeWorkspaceRoot: true` installs root tools for the [build](design/builds.md).

### [01.2]-[ENVIRONMENTS]

Replace the example host with your Linux machine's SSH address. Supply its [login](../README.md#04-deploy) and run `zirbana plan production`. Run `zirbana apply production` to deploy. Use [routes](design/routes.md) to give a listener a hostname.

Environments run every app by default. Pass `apps` with the declarations to select a subset, including any apps they call and the receivers of their named queues. Pass machines, routes, instances, volumes, containers, daemons, disks, networks, telemetry, alerts and backups in any order.

Instances without `serves` take the remaining requests of their kind. Each unassigned database, cache, key-value store or bucket gets its own instance. Sharing a server shares its capacity and restarts. Choose before applying, as a plan refuses to move recorded data to another server.

[Placement](design/machines.md#06-placement) accounts for reachability, available capacity and price. Each self-hosted PostgreSQL instance reserves 512 MiB by default.

- `place(archive, { on: web, replicas: 2 })` runs 2 workers on `web`. `replicas: 'each'` runs one per eligible machine
- `override(api, { settings: { title: 'Visitor book' } })` changes a plain setting in one environment and keeps its type
- `hosted` selects a [supplier](design/providers.md) for a service on the backend, an environment or a named instance
- `selfHosted: ['redis', 'rustfs']` selects Redis for cache and key-value requests and RustFS for buckets. Defaults are Valkey and SeaweedFS
- Backend `state` holds deployment records. Each environment's `backups(...)` sends data to a separate [store](design/definition.md#05-stores)

### [01.3]-[LOCAL_DEVELOPMENT]

`local(...)` configures this checkout's services, volumes, containers, daemons and PostgreSQL settings. Local commands use that configuration independently of `production`.

- `zirbana up` starts services, applies schemas and runs all apps. It publishes the example API at `http://127.0.0.1:8080` and follows edits
- `zirbana exec app:api -- node sign.ts` starts dependencies and runs a host command in `api` with its settings and connections
- `zirbana apply` keeps services, containers and daemons running beyond a [session](design/development.md). Use `up` for apps and queue relays

### [01.4]-[REFERENCES]

Pass declarations to `place`, `route`, `instance` and `receive`. For a process, pass its app when it has one process or select `api.processes.web` in TypeScript and `api.processes["web"]` in Python. Another app with `resources: { guestbook: api }` reads `getGuestbook().url` in TypeScript. Placement keeps these apps on one machine.

Deployment addresses derive from declaration names and resource keys. Renaming a variable leaves the address alone. Commands take addresses directly, as in `zirbana logs app:api/process:web production`. To keep an object under a new name, list its former address in [`aliases`](design/definition.md#021-aliases).

## [02]-[UNSUPPORTED_CHOICES]

Definition errors stop evaluation before planning. A valid definition can ask for an unsupported operation. The plan names the affected part and reason. An environment refusal also blocks an apply for one app. With a narrower refusal, independent apps can deploy while affected apps keep their previous copies. [Removal](design/releases.md#07-removal) waits for a successful apply of the whole environment.

| [INDEX] | [CHOICE]                                              | [REASON]                        | [SCOPE]          |
| :-----: | :---------------------------------------------------- | :------------------------------ | :--------------- |
|  [01]   | `identity()`                                          | No identity provider runs       | Apps that use it |
|  [02]   | `route('identity')`                                   | No identity provider answers    | Route omitted    |
|  [03]   | `existing` or `adopt` on a container                  | Docker cannot hand it over      | Container        |
|  [04]   | `existing` or `adopt` on a daemon                     | Unit has no ownership record    | Environment      |
|  [05]   | `existing` or `adopt` on a self-hosted `instance`     | Engine runs it in a container   | Environment      |
|  [06]   | `existing` on a Cloudflare tunnel                     | Writing routes requires `adopt` | Environment      |
|  [07]   | `major` outside the self-hosted image's pinned major  | Catalog pins one major          | Environment      |
|  [08]   | `logs` limit on a systemd daemon                      | Per-unit limit unsupported      | Environment      |
|  [09]   | Hosted app buckets on S3, R2 or Spaces                | Engine creates no bucket there  | Apps that use it |
|  [10]   | Hosted PostgreSQL with `structure`, queues or streams | Plain databases only            | Apps that use it |
|  [11]   | Extensions on a new hosted PostgreSQL server          | Unknown before the order        | Apps that use it |
|  [12]   | Cloud machine with no launch, `order` or native ID    | Pricing only                    | Its workloads    |
|  [13]   | `staticRoute` in a `vpc` without `provider`           | Requires a cloud network        | Network          |
|  [14]   | Private route with no subnet or mesh at ingress       | Requires a private path         | Its app          |

Local runs refuse `existing` or `adopt` on a container or daemon. On macOS, `up` refuses the settings [`launchd` lacks](design/processes.md#05-host_supervisors). [Backup coverage](design/backup-and-movement.md) depends on the resource and supplier.

## [03]-[APP_ACCESS]

`zirbana generate` writes [readers](design/definition.md#06-app_access) in each app's language. The API imports `getDb` and passes its Postgres.js client to the function generated from [search.sql](../examples/guestbook/api/queries/search.sql).

```ts
import postgres from 'postgres';
import { getDb, queries } from './zirbana/resources.ts';

await using sql = postgres(getDb().poolUrl);
const entries = await queries.db.search(sql, 'guestbook');
```

For Node and Python, `queries: './queries'` turns each `<name>.sql` into a function. Generation prepares statements as the app login in an isolated Docker database with the declared schema and extensions. Pass a Postgres.js client or transaction and give duplicate result columns distinct aliases. In a Python app with the same `db` request, a Psycopg raw cursor accepts PostgreSQL's `$1`, `$2` parameters.

```python
import psycopg
from app_resources import get_db, queries

with psycopg.connect(get_db().pool_url) as db, psycopg.RawCursor(db) as cursor:
    entries = cursor.execute(*queries.db.search("guestbook")).fetchall()
```

In C# app `api`, import `Zirbana.ApiApp` and pass `Resources.Db.Read().PoolConnectionString` to Npgsql. In Rust, declare `mod resources;` in the binary's root module and use `resources::DB.read()?.pool_url`. Other programs can read `ZIRBANA_DB_POOL_URL` directly. See [Zirbana](../sdks/dotnet/Zirbana/README.md) and [zirbana-resources](../crates/definition/resources/README.md) for shared connection types.

Use `poolUrl` for queries and short transactions. On a hosted server without a pool, this URL points to the server itself. Use `url` for `LISTEN`, advisory locks and other session state. `readUrl` selects a read-only role. See [PostgreSQL](design/postgresql.md) for logins and TLS.

Start Redis keys and channels with the generated `prefix`. Pass bucket endpoint, credentials, `forcePathStyle` and `requestChecksumCalculation` to your S3 client. For browser access, set exact [origins](design/object-storage.md#01-options) and provide a reachable endpoint through an app process.

[Static sites](design/definition.md#061-static_files) serve public settings and fields at `/zirbana.json`. The generated JavaScript and TypeScript readers fetch them with `loadResources()`.

### [03.1]-[JOBS]

Add `api/sign.ts` to write an entry and send a job in one transaction. The original HTTP handler writes entries alone.

```ts
import postgres from 'postgres';
import { send } from 'zirbana/jobs';
import { getDb, getSigned } from './zirbana/resources.ts';

await using sql = postgres(getDb().poolUrl);
const message = 'Hello from the guestbook';
await sql.begin(async transaction => {
    await transaction`INSERT INTO entries (message) VALUES (${message})`;
    return send(transaction, getSigned(), message);
});
```

In `archive/sql/copies.sql`, declare `CREATE TABLE public.copies (job uuid PRIMARY KEY, message text NOT NULL);`. In `archive/worker.ts`, commit the copy with job completion.

```ts
import postgres from 'postgres';
import { work } from 'zirbana/jobs';
import { getDb, getSigned } from './zirbana/resources.ts';

await using sql = postgres(getDb().poolUrl);
await work(getSigned(), job => job.completeInTransaction(sql.begin, async (transaction: postgres.TransactionSql) => {
    await transaction`INSERT INTO copies (job, message) VALUES (${job.id}, ${job.payload})`;
}), { timeout: '30s' });
```

Run `zirbana up` and, in another terminal, `zirbana exec app:api -- node sign.ts`. The API commits the entry and an outbox record. A relay forwards the job to the archive database. Delivery can repeat. `job.id` stays fixed across attempts.

`message` on a queue or stream gives generated TypeScript, Python and C# readers a payload type. Stored messages can differ from that type. See [jobs and streams](design/jobs-and-streams.md) for retries, workflows and external effects.

## [04]-[TESTS]

Run `zirbana generate` in the checkout. From `api`, lease a fresh PostgreSQL database with the declared schema, extensions and settings. The same generated query works with this connection.

```ts
import postgres from 'postgres';
import { fixture } from 'zirbana/testing';
import { fixtures, queries } from './zirbana/resources.ts';

await using db = await fixture(fixtures.db);
await using sql = postgres(db.poolUrl);
const entries = await queries.db.search(sql, 'guestbook');
```

Closing the scope drops the database and its roles. [Fixtures](design/development.md#05-fixtures) omit rows, seeds, queues and streams. Use `zirbana exec app:api -- <command>` for tests against local services.

In [Python](../sdks/python/zirbana/README.md#03-test), keep the driver connection inside the fixture scope.

```python
import psycopg
from app_resources import fixtures, queries
from zirbana.testing import fixture

with fixture(fixtures.db) as db, psycopg.connect(db.pool_url) as conn, psycopg.RawCursor(conn) as cursor:
    entries = cursor.execute(*queries.db.search("guestbook")).fetchall()
```

C# uses `await engine.FixtureAsync(Resources.Db)` from [Zirbana.Engine](../sdks/dotnet/Zirbana.Engine/README.md). Rust leases a database through [zirbana-postgres](../crates/databases/postgres/README.md#05-test_databases).

## [05]-[OPERATIONS]

Operators use the [CLI](../cli/README.md) or [MCP](../crates/infrastructure/mcp/README.md). For example, `zirbana queue status queue:signed production` reads queue and outbox counts. Programs invoke the same engine from `zirbana/engine`, `zirbana.engine` or `Zirbana.Engine`. Rust callers use [zirbana-deployment](../crates/infrastructure/deployment/README.md).

```ts
import { Engine } from 'zirbana/engine';

const engine = new Engine();
const plan = await engine.invoke('plan', { environment: 'production' }, { onProgress: console.log });
console.dir(plan.status === 'completed' ? plan.result.applications : plan.failure);
```

Operation names determine the input and result types. When `status` is `failed`, read `failure.diagnostics` for messages and source positions, `failure.next` for a suggested call and `failure.partial` for any partial output. For example, `plan` can return the portion of a deployment it could inspect.

For `exec`, `connect` and `logs`, a completed call can report a command failure. Inspect `result.exitCode`, `result.signal` and `result.interruption`. Each captured stream has a `value` with the full text or its `first` and `last` parts and a count of `omittedBytes`. Use `engine.start(args, { stdio: 'inherit' })` for interactive commands and `logs --follow` in a terminal.

`zirbana apply production --detach` returns a receipt while a local worker deploys. `--handoff` leaves work for an enrolled controller with shared state. Follow either receipt with `zirbana run follow <id> production --json`. Use `cursor` as `--after` for another page of events. A completed follow can report a failed release. Read `status.state` for the [run's outcome](design/releases.md#031-results).

`workload run` requests a registered process or manual container. `workload runs` lists those invocations and [scheduled runs](design/processes.md#041-scheduled_and_requested_runs). An enrolled controller advances schedules and collects results in a named environment. Each invocation has its own receipt.
