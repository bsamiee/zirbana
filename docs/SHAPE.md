# [SHAPE]

Teams describe what their apps use. An environment assigns each workload and service to its destination. Processes read connection values through ordinary variables or through generated files in the app's language.

## [01]-[DEFINITION]

Zirbana evaluates a default export in `backend.ts` or a module value in `backend.py`. Rust callers can construct and compile a [document](../crates/definition/project/project.rs) directly. The [.NET package](../sdks/dotnet/Zirbana/) runs the engine. The [guestbook](../examples/guestbook/backend.ts) shows a complete TypeScript definition.

```ts
import { app, backend, environment, instance, machine, node, postgres, ssh } from 'zirbana';

const api = app('api', node('./api'), {
    needs: { db: postgres({ structure: './sql', extensions: ['pg_trgm'] }) },
    processes: {
        web: { entry: ['node', 'server.ts'], port: 8080, keep: { ready: { http: '/' } } },
    },
});

const web = machine('web', ssh({ host: '203.0.113.7', user: 'deploy' }));

export default backend('guestbook', {
    apps: [api],
    local: { instances: [instance(postgres, 'development', { serves: [api] })] },
    environments: [environment('production', { machines: [web] })],
});
```

Put the Node project in the app folder. The schema directory resolves to `api/sql`. Local placement assigns the database to the development instance. Removing the local override gives each independent request its own instance. A shared server can host isolated databases for different apps. A shared resource gives its consumers access to the same data.

Use `hosted` to select managed services for the backend or a named environment. Use `selfHosted` to choose the implementation of a service on a machine. An `instance` names the `service` it provides, and a `place` rule selects a `workload` and its destination. The TypeScript builders take the service and workload as their first arguments. Python uses `self_hosted` for the same setting.

- Sources include Node, Python, .NET, Rust, files and existing images. A .NET source names its project file
- Apps group processes, settings and requests. A process runs continuously, once per release or once for a database
- Named queues connect their producers to consumers through `receive`. A process reference identifies an app that must be reachable
- Environments can contain a standalone container or daemon. An app is optional
- Provider offers describe what a supplier sells. Planning refuses a placement the engine cannot apply

## [02]-[APP_ACCESS]

`zirbana generate` writes the app interface without starting services. A TypeScript process can read the guestbook database with the following code.

```ts
import { resources } from './zirbana/resources.ts';

const { db } = resources();
```

Processes can also read `ZIRBANA_DB_URL` from their environment. The app key stays the same when the provider or address changes. Generated access covers TypeScript, Python, C# and Rust. [Definition](design/definition.md) describes file placement and variable names.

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
