# [SHAPE]

Declare a backend once in `backend.ts`, `backend.py`, `backend.cs` or `backend.rs`. Each app names the resources it uses. Environments choose where to run them. App code opens connections with its own drivers.

Use the [private installation bundle](../README.md#01-start) to start with an existing app. [Initialization](design/development.md#031-initialization) discovers project files and writes a definition. Project commands use the nearest [definition](design/definition.md#01-evaluation) in the current folder or a parent.

## [01]-[DEFINITION]

Start a separate project for the two-app example. It uses backend name `book` and starts with empty databases. Copy `server.ts`, `sql/` and `queries/` from the [guestbook API](../examples/guestbook/api) into `api/`. Create `archive/` beside it. Add the [sender and worker](#031-jobs) before starting the apps.

In each folder, create a Node package with `"type": "module"` and install `postgres` and the bundle's [npm packages](../sdks/typescript/zirbana/README.md). Keep each lockfile and its tarballs inside that app. The worker image needs the optional Linux engine package for its target architecture. The host command in `api` uses the packages installed on your computer.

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

In each environment, `primary` runs one PostgreSQL server with separate databases and logins for `api` and `archive`. Each calls its own database `db`. Both refer to one queue, `signed`, stored in the archive database.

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

In C#, `backend.cs` is a single-file program with the package [Zirbana.Definition](../sdks/dotnet/Zirbana.Definition/README.md). It names each option and list, and ends by handing the backend to the engine. This file declares the same guestbook.

```csharp
#:package Zirbana.Definition@<version>

using Zirbana.Definition;
using static Zirbana.Definition.Builders;

var api = App("api", Node("./api"),
    resources: new() { ["db"] = Postgres(structure: "./sql", queries: "./queries", extensions: ["pg_trgm"]) },
    processes: new() { ["web"] = new() { Entry = ["node", "server.ts"], Port = 8080 } });
var web = Machine("web", Ssh(host: "203.0.113.7"));

return Backend("guestbook", apps: [api], environments: [Environment("production", machines: [web])]).Write(args);
```

[`examples/orders`](../examples/orders) is a C# app with such a definition. It sends a typed job, handles it and tests both against a real database.

In Rust, `backend.rs` is a single file that Cargo runs, with the crate [zirbana-declarations](../crates/definition/declarations/README.md). Functions take what names a declaration and methods take the rest. `main` returns the backend.

```rust
---
[package]
edition = "2024"

[dependencies]
zirbana-declarations = "<version>"
---

use zirbana_declarations::{Backend, Process, app, backend, environment, machine, node, postgres, ssh};

fn main() -> Backend {
    let db = postgres().structure("./sql").queries("./queries").extensions(["pg_trgm"]);
    let api = app("api", node("./api")).resource("db", db).process("web", Process::new().entry(["node", "server.ts"]).port(8080));
    let web = machine("web", ssh().host("203.0.113.7"));

    backend("guestbook").apps([api]).environments([environment("production").machines([web])])
}
```

[`examples/receipts`](../examples/receipts) is a Rust app that sends, handles and tests a typed job in the same way.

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
|  [07]   | `dockerfile('api/Dockerfile')`    | Existing Dockerfile and context    | Image command              |

Omit `processes` for one `web` process. Declaring processes replaces that default. Use `entry` for a custom command and `port` for a listener. Only `files` has a default port. Bind to `0.0.0.0` on `PORT` inside the container. Without a route, the first replica on each machine publishes on loopback and must release its port before replacement. See [processes](design/processes.md) for readiness, tasks and replicas.

Each key in `resources` names a connection. `postgres()`, `cache()`, `kv()`, `stream()`, `bucket()` and `queue()` belong to their app. Give a [bucket](design/object-storage.md) a name to share its objects and login. Give a queue a name to let many apps send and exactly one receive. Reuse the named declaration so every app requests the same options.

Settings accept strings, integers, booleans and secret references. With the default [secret source](design/security.md#011-sources), `paymentKey: secret()` on `app:api` reads `ZIRBANA_APP_API__PAYMENT_KEY` and supplies `ZIRBANA_PAYMENT_KEY`.

To give a program its usual variable, name the request and read a field of it. With `const db = postgres()` and `resources: { db }`, add `env: { DATABASE_URL: db.poolUrl }` to the app or process. In a standalone container or daemon, `api.resource(db).poolUrl` selects the login of `api`. See [program values](design/definition.md#041-program_values) for settings, secrets and addresses.

On a source, `env: { PUBLIC_API: api.processes.web.publicUrl }` supplies a public build argument and `secrets: { NPM_TOKEN: secret() }` mounts a value from the [application secret source](design/security.md#011-sources). In a pnpm workspace, `includeWorkspaceRoot: true` installs root tools for the [build](design/builds.md).

### [01.2]-[ENVIRONMENTS]

Replace the example host with your Linux machine's SSH address. Supply its [login](../README.md#04-deploy) and a [Linux engine](../cli/README.md#016-installation) for the queue relay. Run `zirbana plan production` to review the changes and `zirbana apply production` to deploy. Use [routes](design/routes.md) to give a listener a hostname.

Environments run every app by default. Pass `apps` with the declarations to select a subset, including any apps they call and the receivers of their named queues. Pass machines, routes, instances, volumes, containers, daemons, disks, networks, telemetry, alerts and backups in any order.

Instances without `serves` take the remaining requests of their kind. Each unassigned database, cache, key-value store or bucket gets its own instance. Sharing a server shares its capacity and restarts. Choose before applying, as a plan refuses to move recorded data to another server.

[Placement](design/machines.md#06-placement) accounts for reachability, available capacity and price. Each self-hosted PostgreSQL instance reserves 512 MiB by default.

- `place(archive, { on: web, replicas: 2 })` runs 2 workers on `web`. `replicas: 'each'` runs one per eligible machine
- `override(api, { settings: { title: 'Visitor book' } })` changes a plain setting in one environment and keeps its type
- `grant(api.resource(db), { to: ['shop/production'] })` lends a database to an environment of [another backend](design/definition.md#034-grants). That environment binds a request of its app to it with `{ granted: 'studio/production/app:api/database:db@<revision>' }` in an `override`
- `hosted` selects a [supplier](design/providers.md) for a service on the backend, an environment or a named instance
- `selfHosted: ['redis', 'rustfs']` selects Redis for cache and key-value requests and RustFS for buckets. Defaults are Valkey and SeaweedFS
- Backend `state` holds deployment records. Each environment's `backups(...)` sends data to a separate [store](design/definition.md#05-stores)

### [01.3]-[LOCAL_DEVELOPMENT]

`local(...)` configures this checkout's services, volumes, containers, daemons and PostgreSQL settings. Local commands use that configuration independently of `production`.

- `zirbana up` starts services, applies schemas and runs all apps, prints the URL of each process with a `port` and follows edits
- `zirbana exec app:api -- node sign.ts` starts dependencies and runs a host command in `api` with its settings and connections
- `zirbana apply` keeps services, containers and daemons running beyond a [session](design/development.md). Use `up` for apps and queue relays

### [01.4]-[REFERENCES]

Pass declarations to `place`, `route`, `instance` and `receive`. For a process, pass its app when it has one process or select `api.processes.web` in TypeScript, `api.processes["web"]` in Python, `api.Processes["web"]` in C# and `api.select("web")` in Rust. Another app with `resources: { guestbook: api }` reads `getGuestbook().url` in TypeScript. Placement keeps these apps on one machine.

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
|  [15]   | `grant` of anything but a database on a machine       | Engine issues logins there only | Environment      |

Local runs refuse `existing` or `adopt` on a container or daemon. On macOS, `up` refuses the settings [`launchd` lacks](design/processes.md#05-host_supervisors). [Backup coverage](design/backup-and-movement.md) depends on the resource and supplier.

## [03]-[APP_ACCESS]

`zirbana generate` writes [readers](design/definition.md#06-app_access) in each app's language. The [guestbook API](../README.md#02-definition) imports `getDb` and passes its Postgres.js client to the function generated from [search.sql](../examples/guestbook/api/queries/search.sql).

`queries: './queries'` turns each `<name>.sql` into a typed function for Postgres.js, Psycopg, Npgsql or `sqlx`. Generation prepares statements as the app login in an isolated Docker database with the declared schema and extensions, and [reports every wrong file](design/postgresql.md#07-named_queries) in one run. Pass the function a connection of the driver, or the transaction that is open. In a Python app with the same `db` request:

```python
import psycopg
from app_resources import get_db, queries

with psycopg.connect(get_db().pool_url) as connection:
    entries = queries.db.search(connection, "guestbook").fetchall()
```

In C# app `api`, import `Zirbana.ApiApp` and pass `(string)Resources.Db.Read().PoolConnectionString` to Npgsql, and its data source or connection to `Queries.Db.SearchAsync`. In Rust, declare `mod resources;` in the binary's root module and use `resources::DB.read()?.pool_url` and `resources::queries::db::search`. Other programs can read `ZIRBANA_DB_POOL_URL` directly. See [Zirbana](../sdks/dotnet/Zirbana/README.md) and [zirbana-resources](../crates/definition/resources/README.md) for shared connection types.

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

Run `zirbana up` and, in another terminal, `zirbana exec app:api -- node sign.ts`. The command commits an entry and an outbox record. A relay forwards the job to the archive database. Delivery can repeat with the same `job.id`. Running `sign.ts` again creates another entry and job.

`message` on a queue or stream declares the payload. `zirbana generate` writes [its types](design/definition.md#06-app_access) beside the reader in every language, in a file that browser code can import. Stored messages can differ from that type. See [jobs and streams](design/jobs-and-streams.md) for retries, workflows and external effects.

## [04]-[TESTS]

Run `zirbana generate` in the checkout. From `api`, lease a fresh database with the declared schema, extensions and settings. The same generated query works with this connection.

```ts
import postgres from 'postgres';
import { fixture } from 'zirbana/testing';
import { queries } from './zirbana/queries.ts';
import { fixtures } from './zirbana/resources.ts';

await using db = await fixture(fixtures.db);
await using sql = postgres(db.poolUrl);
const entries = await queries.db.search(sql, 'guestbook');
```

Leaving the scope drops the database and its roles. `fixture({ db: fixtures.db, signed: fixtures.signed })` adds the queue in that database, and `fixture(fixtures.app)` runs the app with everything it uses. [Fixtures](design/development.md#05-fixtures) contain no rows. Use `zirbana exec app:api -- <command>` for tests against the data of the checkout.

In [Python](../sdks/python/zirbana/README.md#03-test), keep the driver connection inside the fixture scope.

```python
import psycopg
from app_resources import fixtures, queries
from zirbana.testing import fixture

with fixture(fixtures.db) as db, psycopg.connect(db.pool_url) as connection:
    entries = queries.db.search(connection, "guestbook").fetchall()
```

C# uses `await engine.FixtureAsync([Resources.Db])` from [Zirbana.Engine](../sdks/dotnet/Zirbana.Engine/README.md). Rust uses `fixture(resources::DB).await?` from [zirbana-fixtures](../crates/definition/fixtures/README.md).

## [05]-[OPERATIONS]

Operators use the [CLI](../cli/README.md) or [MCP](../crates/infrastructure/mcp/README.md). For example, `zirbana queue status queue:signed production` reads queue and outbox counts. Programs invoke the engine from [TypeScript](../sdks/typescript/zirbana/README.md#04-commands), [Python](../sdks/python/zirbana/README.md) or [.NET](../sdks/dotnet/Zirbana.Engine/README.md). Rust callers use [zirbana-deployment](../crates/infrastructure/deployment/README.md).

```ts
import { Engine } from 'zirbana/engine';

const engine = new Engine();
const plan = await engine.invoke('plan', { environment: 'production' }, { onProgress: console.log });
console.dir(plan);
```

Operation names determine the input and result types. SDKs and MCP return `status: 'completed'` with `result` or `status: 'failed'` with `failure`. Read `failure.diagnostics` for messages and source positions, `failure.next` for a suggested call and `failure.partial` for available output. For example, a failed plan can still report the resources the engine could inspect.

For `exec`, `connect` and `logs`, a completed call can report a command failure. Inspect `result.exitCode`, `result.signal` and `result.interruption`. Each captured stream has a `value` with the full text or its `first` and `last` parts and a count of `omittedBytes`. Use `engine.start(args, { stdio: 'inherit' })` for interactive commands and `logs --follow` in a terminal.

### [05.1]-[DEPLOYMENTS]

`apply` starts a worker on the submitting computer and follows it by default. Use `--detach` to receive a receipt once that worker starts. Keep the computer running. This example uses Bash and `jq` to read the receipt.

```bash
receipt=$(zirbana apply production --detach --json)
id=$(jq -r '.id' <<<"$receipt")
zirbana run follow "$id" production --progress json --json
```

CLI receipts give the run's `id` and `environment`. For SDKs and MCP, set `detach: true` or `handoff: true`. When `result.kind` is `receipt`, pass `result.value` to the SDK's `run follow` or MCP's `run-follow`. After submission, `failure.run` or the first `run` progress event can identify the run even when the final receipt never arrives.

`run follow` waits for the run to finish. Even a completed call can report a failed deployment. Read `status.state` in the CLI report or `result.status.state` in the SDK reply. Success gives `status.result`. On failure, inspect `status.failure` and any partial report.

- `--json` writes the report to standard output. While `end` is a number greater than `cursor`, pass `cursor` as `--after` for the next page
- Failed or cancelled runs can show `end: null`. [Follow the same run later](design/releases.md#03-interruption) for missing events
- `--progress json` streams events to standard error beyond that page. To reconnect, pass the last processed `runEvent` sequence as `--after`
- [TypeScript](../sdks/typescript/zirbana/README.md#041-runs) can recover a follow request from `OperationError.follow`

Closing the CLI or a separate follower leaves the worker running. Disconnecting MCP during its original attached `apply` requests cancellation. To request a stop yourself, run `zirbana run cancel "$id" production`. A supplier can still finish a dispatched request.

After a lost reply, follow the same ID. A new `apply` starts another run. Before resuming an interrupted run, read `zirbana state history production`. Without a saved plan, the retained definition can [replace a newer release](design/releases.md#03-interruption). Once the worker releases its claim, `zirbana run resume "$id" production` can requeue the run. Follow it again for the final outcome.

### [05.2]-[WORKLOADS]

To sign the guestbook on demand inside the app image, add `sign: { entry: ['node', 'sign.ts'], run: 'manual' }` beside `web` in `api.processes`. Include [`sign.ts`](#031-jobs) in the image. After deploying, choose a UUID for the request.

```sh
request=$(uuidgen)
zirbana workload run app:api/process:sign production --id "$request" --json
zirbana workload runs app:api/process:sign production --json
```

After a lost reply, repeat only the `workload run` command with the same workload, environment and UUID. Omitting `--id` starts a new request. With `--json`, read `run.status.state` on the receipt or inspect `runs` in the history. For an exited command, read its code or signal, timeout and available output. With an unknown outcome, the command may already have taken effect.

For a daily entry at 02:00 UTC, replace `run: 'manual'` with `run: { schedule: { cron: '0 2 * * *' } }`. [Schedules](design/processes.md#041-scheduled_and_requested_runs) control missed times and overlap. Use `schedule` directly on a daemon. Locally, `up` runs app schedules and a user service handles scheduled daemons. `workload run` also accepts manual containers and extra runs of scheduled app processes.

### [05.3]-[CONTROLLER]

[Enroll a controller](design/releases.md#041-controllers) to deploy while your computer is offline and run schedules after a whole-environment release. Give it a [shared store](design/definition.md#05-stores). If you already deployed, [move the state](../cli/README.md#047-teammate_needs_access) before changing the definition. An empty store can lead to duplicate orders.

For example, import `postgresStore` from `zirbana` and pass `{ state: postgresStore('postgresql://deploy@db.example.com/state') }` as the final argument to `backend`. Use a database outside the deployment. Give the operator and controller access to that database and include both in the [state readers](design/security.md#03-state_keys).

On `web`, supply the controller's `PGPASSWORD`, `ZIRBANA_ROOT_KEY` and `ZIRBANA_MACHINE_WEB_KEY` in a systemd environment file. The path below names that file on the server. Install the service, inspect its leadership and submit a deployment.

```sh
zirbana controller install production machine:web --credentials /etc/controller.env
zirbana controller status production
zirbana apply production --handoff --json
```

Use the receipt's `id` to [follow the run](#051-deployments) from any checkout with access to the same state. The run can stay queued while the controller is offline. If the controller and apps share one machine, losing that machine stops both.
