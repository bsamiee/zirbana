# [SHAPE]

Declare each app and its resources once. Environments select where to run them. Application code opens connections with its own drivers. Operators deploy and inspect the backend through one Rust engine.

## [01]-[DEFINITION]

Export `project` from `backend.py` or a default value from `backend.ts`. Pass apps and environments to `backend` in declaration order. Each name identifies a deployed resource independently of the local variable, import path and source folder.

```python
from zirbana import app, backend, node, postgres

site = app("portfolio", node("./web"), resources={"db": postgres()})
project = backend("studio", site)
```

Add a machine to deploy the [guestbook](../examples/guestbook/backend.ts). Pass options last in TypeScript and by keyword in Python.

```ts
import { app, backend, environment, machine, node, postgres, ssh } from 'zirbana';

const api = app('api', node('./api'), {
    resources: { db: postgres({ structure: './sql', extensions: ['pg_trgm'] }) },
    processes: {
        web: { entry: ['node', 'server.ts'], port: 8080, keep: { ready: { http: '/' } } },
    },
});

const host = machine('web', ssh({ host: '203.0.113.7', user: 'deploy' }));
const production = environment('production', host);

export default backend('guestbook', api, production);
```

Put the Node project in `api` and its desired schema in `api/sql`. Removing the production environment leaves local development available. Declaring processes replaces the implicit web process.

Pass machines, instances, containers and daemons to a named environment. Its `apps` option selects existing apps. Omit it to deploy all apps. Use `instance(postgres, 'primary', { serves: [api] })` to assign databases to a server. Sharing a server keeps databases distinct. Sharing a named resource gives consumers access to the same data.

Use one `local` declaration for instances, standalone containers and daemons on the development computer. Pass it alongside named environments. The deployment machine stays in `production`.

```ts
const development = local(instance(postgres, 'development', { serves: [api] }));
export default backend('guestbook', api, development, production);
```

- Sources include Node, Python, .NET, Rust, files and existing images. A .NET source names its project file
- Use `place(api, { on: host })` and `route(api)` with a single process. Evaluation lists the choices when an app has more
- Select one process by name with `route(api.processes.web)` in TypeScript or `route(api["processes"]["web"])` in Python
- Use `hosted` to select a supplier and `selfHosted` or Python's `self_hosted` to select a service implementation on a machine
- Standalone containers and daemons can run without an app. A daemon remains installed when a development session ends
- Build a [document](../crates/definition/project/project.rs) in Rust. Use [Zirbana.Engine](../sdks/dotnet/Zirbana.Engine/) from .NET

## [02]-[APP_ACCESS]

`zirbana generate` writes typed access without starting services. Read one connection inside a handler or when opening a pool. Imports acquire no connections and require no environment values.

```ts
import postgres from 'postgres';
import { getDb } from './zirbana/resources.ts';

const sql = postgres(getDb().poolUrl);
const search = (query: string) => sql`SELECT message FROM entries ORDER BY similarity(message, ${query}) DESC LIMIT 50`;
```

PostgreSQL executes [`similarity`](https://www.postgresql.org/docs/current/pgtrgm.html) from `pg_trgm`. Declare an extension by catalog name or by name and version. The selected server must supply it and the app role must be able to use it. Drivers own SQL, native types and pooling.

Read just the database with `get_db()` in Python, `resources::DB.read()?` in Rust or `Resources.Db.Read()` in C#. Rust and .NET libraries can accept shared connection types from [zirbana-resources](../crates/definition/resources/) and [Zirbana](../sdks/dotnet/Zirbana/). PostgreSQL supplies a direct URL for session state, a pooled URL for transactions and a read-role URL that can reach the primary. [App access](design/definition.md) covers generated paths and reading all values together.

Work with each resource through its own interface.

- Open a Redis client with the generated URL and apply its prefix to keys and channels
- Pass the bucket endpoint, credentials, region, addressing and checksum options to an S3 client
- Call a referenced HTTP process through its private URL. Both processes need the same host for direct access
- Publish inside an app transaction with [`send`](design/jobs-and-streams.md). Run `work` in a process with receiver access
- Manage installed daemons through [host services](../crates/hosts/service-manager/README.md). Apps use the protocol their daemon serves

`zirbana/testing` starts an isolated PostgreSQL database for a TypeScript test. A generated fixture includes the declared schema, settings and extensions.

```ts
import { fixture } from 'zirbana/testing';
import { fixtures } from './zirbana/resources.ts';

await using db = await fixture(fixtures.db);
```

## [03]-[OPERATIONS]

Both the [CLI](../cli/README.md) and [MCP server](../crates/infrastructure/mcp/) use the engine's request types. Reports preserve partial observations and the failures that prevented a complete answer.

| [INDEX] | [OPERATION]                                      | [RESULT]                                                               |
| :-----: | :----------------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | `up`                                             | Start a local session and release its transient resources when it ends |
|  [02]   | `apply`                                          | Reconcile persistent local services and daemons                        |
|  [03]   | `plan production`                                | Observe resources and describe placement, changes and unresolved work  |
|  [04]   | `apply production`                               | Plan from current inputs and deploy the definition                     |
|  [05]   | `connect`, `exec`, `logs`                        | Reach a resource or run a command with app settings                    |
|  [06]   | `state inspect`, `state history`, `state repair` | Inspect recorded ownership, releases and unfinished requests           |
|  [07]   | `rollback`, `destroy`                            | Review a change, save it with `--out` or execute it with `--apply`     |
|  [08]   | `backup create`, `backup list`, `backup test`    | Capture, list and rehearse recovery of supported databases             |
|  [09]   | `cost`, `metrics`, `telemetry`                   | Read provider charges and runtime observations                         |

For an app built from a published image, use `zirbana plan production --out release.json` and review the report. A second checkout can run `zirbana apply --plan release.json` against the same state. Repeat that command after an interruption. The [CLI](../cli/README.md) lists the supported targets. The guestbook above builds from local source, so deploy it with `zirbana apply production`.

Rollback and removal have separate plans. A rollback restores a release. Data recovery is a separate operation.

## [04]-[TARGET_CONTRACT]

This interface describes the [remaining work](ROADMAP.md). Change the builders, examples and readers together, keeping one spelling per language.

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
- Saved plans bind the document, engine, state, live identities, artifacts and inputs. A selection includes its dependencies
- Automation clients receive typed progress, receipts, failures and an outcome for each operation
- Fixtures, workers and generated access share the production resource contracts in all four languages
- Local mail, SMS and payment requests use captures or test accounts. An environment sending real events names the supplier

[Service designs](design/) cover data, jobs, networking, delivery, identity and communication. Each design states which effects a consumer can rely on and which conditions prevent them.
