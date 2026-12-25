# [SHAPE]

Declare each app and its resources once. Environments select where to run them. Application code opens connections with its own drivers. Operators deploy and inspect the backend through one Rust engine.

## [01]-[DEFINITION]

Export `project` from `backend.py` or a default value from `backend.ts`. Pass apps and environments to `backend` in declaration order. Each name identifies a deployed resource independently of the local variable, import path and source folder.

```python
from zirbana import app, backend, node, postgres

project = backend("studio", app("portfolio", node("./web"), resources={"db": postgres()}))
```

Deploy the [guestbook](../examples/guestbook/backend.ts) to an SSH host. Pass options last in TypeScript and by keyword in Python.

```ts
import { app, backend, environment, machine, node, postgres, ssh } from 'zirbana';

const api = app('api', node('./api'), {
    resources: { db: postgres({ structure: './sql', queries: './queries', extensions: ['pg_trgm'] }) },
    processes: {
        web: { entry: ['node', 'server.ts'], port: 8080, keep: { ready: { http: '/' } } },
    },
});

const host = machine('web', ssh({ host: '203.0.113.7', user: 'deploy' }));
const production = environment('production', host);

export default backend('guestbook', api, production);
```

Put the Node project in `api`, its desired schema in `api/sql` and its queries in `api/queries`. Bind `api` to a variable when another declaration needs to refer to it. Removing the production environment leaves local development available. Declaring processes replaces the implicit web process.

Pass machines, instances, containers and daemons to a named environment. It runs all apps unless `apps` selects a subset. Put place rules, routes, disks, networks, overrides, telemetry and backups beside them in any order. Pass subnets to `vpc`, static routes and a NAT gateway to `subnet`, and `acme` to `ingress` the same way. To group databases on one server, pass `instance('postgres', 'primary', { serves: [api] })` to the environment. Each database keeps its own roles and data.

Local development uses app requests by default. To group local databases, pass `local(instance('postgres', 'development', { serves: [api] }))` to `backend` alongside `production`. Include local containers and daemons in the same `local` call.

- Sources include Node projects locked by pnpm, npm, Yarn or Bun, Python projects locked by uv, .NET project files, Rust crates, files and existing images
- Pass a single-process app to `place(api, { on: host })` or `route(api)`. Evaluation lists the choices when an app has more
- Give another app `resources: { catalog: api }` to call `api` through `getCatalog().url` on the same host
- Select one process by name with `route(api.processes.web)` in TypeScript or `route(api.processes["web"])` in Python
- Use `hosted` to select a supplier and `selfHosted: ['redis']` or Python's `self_hosted=("redis",)` to select a service implementation on a machine
- Rename a declaration with `aliases`, and keep recorded data after its declaration is gone with `protect`
- State a native ID as `existing` to read an object, or as `adopt` to manage it. `override` states one for an app request, by the key the app gave it
- Keep state in `state: cloudflare.r2('studio-state')` and archives in `backups(aws.s3('archives'))`, or [another store](design/definition.md)
- Standalone containers and daemons can run without an app. A daemon remains installed when a development session ends
- Pass strings for plain settings and `secret()` for runtime secrets. Build variables refer to plain settings by key
- Build a [document](../crates/definition/project/project.rs) in Rust. Use [Zirbana.Engine](../sdks/dotnet/Zirbana.Engine/) from .NET

`zirbana plan` names each choice whose provisioning is unavailable, and `apply` withholds what depends on one.

| [INDEX] | [CHOICE]                             | [DEPLOYMENT]                                                                   |
| :-----: | :----------------------------------- | :----------------------------------------------------------------------------- |
|  [01]   | `digitalocean.postgres` as `hosted`  | No `structure`, queues, streams or moves. New clusters also exclude extensions |
|  [02]   | `doppler.project` as `hosted`        | Runtime secrets                                                                |
|  [03]   | Other `hosted` databases and buckets | Unavailable                                                                    |
|  [04]   | `identity()`                         | Unavailable                                                                    |
|  [05]   | `rustfs` as `selfHosted`             | Unavailable, machines use SeaweedFS                                            |
|  [06]   | `scheduling` set to `cluster`        | Unavailable                                                                    |
|  [07]   | `existing` and `adopt`               | Unavailable for containers, daemons and servers in containers                  |
|  [08]   | `existing` on a tunnel               | Unavailable, as the engine writes its routes. `adopt` takes it over            |
|  [09]   | `volume`                             | Unavailable                                                                    |

## [02]-[APP_ACCESS]

`zirbana generate` writes the app interface. Connection readers need no running services. Importing the file opens no connections and reads no environment values. With `queries`, generation uses Docker to prepare each statement against a temporary database with the app's schema, extensions and privileges. It never runs the statements against deployed data.

```ts
import postgres from 'postgres';
import { getDb, queries } from './zirbana/resources.ts';

const sql = postgres(getDb().poolUrl);
const messages = await queries.db.search(sql, 'hello');
```

In PostgreSQL, the [guestbook query](../examples/guestbook/api/queries/search.sql) calls [`similarity`](https://www.postgresql.org/docs/current/pgtrgm.html) from `pg_trgm`. One SQL file names one operation. Write `$1`, `$2` and so on for parameters. Zirbana accepts `queries` for Node and Python apps. It reports other sources when reading the definition. In Node, give duplicate result columns distinct aliases and pass a Postgres.js client or transaction. In Python, pass the generated statement and parameters to a Psycopg raw cursor.

```python
import psycopg
from shop.app_resources import get_db, queries

with psycopg.connect(get_db().pool_url) as db, psycopg.RawCursor(db) as cursor:
    messages = cursor.execute(*queries.db.search("hello")).fetchall()
```

Each driver owns result conversion. Declare an extension by catalog name or by name and version. A server must supply it and the app role must be able to use it. Apps can also issue SQL directly through the same connection.

Read just the database with `get_db()` in Python, `resources::DB.read()?` in Rust or `Resources.Db.Read()` in C#. Rust and .NET libraries can accept shared connection types from [zirbana-resources](../crates/definition/resources/) and [Zirbana](../sdks/dotnet/Zirbana/). PostgreSQL supplies a direct URL for session state, a pooled URL for transactions and a read-role URL that can reach the primary. [App access](design/definition.md) covers generated paths and reading all values together.

Work with each resource through its own interface.

- Open a Redis client with the generated URL and apply its prefix to keys and channels
- Pass the bucket endpoint, credentials, region, addressing and checksum options to an S3 client
- Publish inside an app transaction with [`send`](design/jobs-and-streams.md), or `SendAsync` in C#. Run `work` or `WorkAsync` in a process with receiver access
- Manage installed daemons through [host services](../crates/hosts/service-manager/README.md). Apps use the protocol their daemon serves

`zirbana/testing` in TypeScript and `zirbana.testing` in Python start an isolated PostgreSQL database for one scope. A generated fixture includes the declared schema, settings and extensions.

```ts
import { fixture } from 'zirbana/testing';
import { fixtures } from './zirbana/resources.ts';

await using db = await fixture(fixtures.db);
```

In Python, import `fixtures` from the generated app package and run from the project root. Set `engine=Engine(directory=project_root)` to run from elsewhere. Pass `instance="own"` for a dedicated server. Pass `postgres(extensions=["pg_trgm"])` in place of a generated fixture for a database without an app. In C#, `await engine.FixtureAsync(Resources.Db)` of [Zirbana.Engine](../sdks/dotnet/Zirbana.Engine/README.md#02-test) takes the generated resource itself.

```python
import psycopg
from shop.app_resources import fixtures, queries
from zirbana.testing import fixture

with fixture(fixtures.db) as db, psycopg.connect(db.pool_url) as conn, psycopg.RawCursor(conn) as cursor:
    messages = cursor.execute(*queries.db.search("hello")).fetchall()
```

## [03]-[OPERATIONS]

Both the [CLI](../cli/README.md) and [MCP server](../crates/infrastructure/mcp/) use the engine's request types. Reports preserve partial observations and the failures that prevented a complete answer.

| [INDEX] | [OPERATION]                                             | [RESULT]                                                                       |
| :-----: | :------------------------------------------------------ | :----------------------------------------------------------------------------- |
|  [01]   | `up`                                                    | Start or join a local session, and release what it alone uses when it ends     |
|  [02]   | `apply`                                                 | Reconcile persistent local services and daemons                                |
|  [03]   | `plan production`                                       | List each change with its reason, effects and order, and unresolved work       |
|  [04]   | `apply production`                                      | Plan from current inputs and deploy the definition                             |
|  [05]   | `connect`, `exec`, `logs`                               | Reach a resource or run a command with app settings                            |
|  [06]   | `state inspect`, `history`, `repair`, `adopt`, `unlock` | Inspect ownership and releases, adopt machines, repair or unlock state         |
|  [07]   | `state move`, `state share`                             | Move the state of all environments to another store, or change who can read it |
|  [08]   | `rollback`, `destroy`                                   | Review a change, save it with `--out` or execute it with `--apply`             |
|  [09]   | `backup create`, `backup list`, `backup test`           | Capture, list and rehearse recovery of supported databases                     |
|  [10]   | `cost`, `metrics`, `telemetry`                          | Read provider charges and runtime observations                                 |
|  [11]   | `daemon status`, `daemon restart`                       | Inspect a supervised process or restart one installed unit                     |
|  [12]   | `prune`                                                 | Remove what ended sessions, expired containers and unused engines left         |

Name apps to change them alone, as in `zirbana apply production app:shop`. Their dependencies come with them and other apps keep running. `plan` lists each change with its reason and effects, and names who else is affected. A change to a database shows its [statements and the tables they lock](design/postgresql.md#03-declarative_schema), and a change to a daemon [what differs on its host](design/processes.md#05-host_supervisors).

Save a plan with `zirbana plan production --out release.json` and review the report. A second checkout can run `zirbana apply --plan release.json` against the same state. Repeat that command after an interruption. A plan whose inputs or live objects changed is refused with the address that changed.

Apps built from source are identified by a digest of their captured inputs, which `plan` prints. With `registry: 'ghcr.io/acme/shop'` on the backend or an environment, images go to that repository with the source each was built from. Anyone who can pull from it can read that source. A second runner then deploys the plan without the source or another build. Without `registry`, the image is built on a machine of the environment and copied to the others.

`up` starts all that can start. A service, database or build that fails holds back what needs it, and the output names both. The session stays while a process of an app serves. Repeating `up` after an interruption continues it. A `release` task runs again once its image, declaration, settings or a database it uses changed.

Rollback and removal have separate plans, which `apply --plan` also runs. A rollback restores a release. Data recovery is a separate operation.

## [04]-[TARGET_CONTRACT]

See the [roadmap](ROADMAP.md) for work needed to reach these targets.

| [INDEX] | [OWNER]     | [TARGET]                                                                          |
| :-----: | :---------- | :-------------------------------------------------------------------------------- |
|  [01]   | Project     | Apps, environments, state, accounts and defaults under one entry point            |
|  [02]   | App         | Source, `resources` by app key, `env` by variable name, processes and tasks       |
|  [03]   | Process     | Command, readiness, restart, drain, resource limits, volumes and rollout          |
|  [04]   | Task        | Command and schedule, release, new database or explicit invocation                |
|  [05]   | Environment | Machines or cluster, services, routes, overrides, access and operating policy     |
|  [06]   | Service     | Supplier, account, region, size, capabilities and resources it serves             |
|  [07]   | Reference   | Typed output, availability, sensitivity and dependency of the consuming operation |

Named requests identify shared data. Repeating an unnamed request under another app key creates a distinct resource. A service can supply a whole category or name the requests it serves. The plan reports overlaps, missing suppliers and incompatible guarantees at their declarations.

- Database moves show the copy, catch-up, final writer switch, last reversible step and disposition of the original data
- Services handle schema changes, transfer, observation and recovery through the same logical address
- Existing resources grant access. Adoption establishes management and records which fields the engine owns
- Aliases move recorded addresses. Protection survives a missing declaration until an explicit change releases it
- Provider-native resources expose typed input properties and outputs. The provider defines replacement, field ownership and replay behavior
- Automation clients receive typed progress, receipts, failures and an outcome for each operation
- Fixtures, workers and generated access share the production resource contracts in all four languages
- Local mail, SMS and payment requests use captures or test accounts. An environment sending real events names the supplier

[Service designs](design/) include planned operations. Consult the [CLI](../cli/README.md) for commands and [libraries](ARCHITECTURE.md#04-libraries) for direct calls.
