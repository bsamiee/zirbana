# [SHAPE]

What a team writes, runs and receives. Definitions are plain data: every builder returns a value, and four languages print one identical document.

Today's definition has `app` with every source, `environment`, `container`, `daemon`, `route`, `ssh`, `postgres`, `bucket`, `cache`, `queue`, `receive`, `stream` and `identity`, under `backend` in place of `project`, and row [06] of FOUNDATION in the [roadmap](ROADMAP.md) brings every other form.

## [01]-[CONCEPTS]

| [INDEX] | [CONCEPT]     | [IS]                                                                             |
| :-----: | :------------ | :------------------------------------------------------------------------------- |
|  [01]   | `project`     | Root value holding apps, environments and state                                  |
|  [02]   | `app`         | One source with its processes, tasks, variables and resources                    |
|  [03]   | Process, task | Runs until stopped, runs to completion                                           |
|  [04]   | Resource      | What an app uses, named for the interface its code speaks (`postgres`, `bucket`) |
|  [05]   | `environment` | Where the project runs                                                           |
|  [06]   | Service       | Who supplies one kind of resource there, self-hosted or hosted                   |
|  [07]   | Machine       | Computer the environment owns or rents                                           |
|  [08]   | `container`   | Existing image run by itself, usable with no app                                 |
|  [09]   | `daemon`      | Host program under systemd or launchd, usable with no app                        |
|  [10]   | `route`       | Public or private address of a process, container or bucket                      |
|  [11]   | Reference     | Output of a declared thing used as a value (`api.url`, `db.host`)                |

## [02]-[RULES]

- One value is one thing and separate calls are separate things. Values held by more than one app take a name (`postgres('orders')`)
- `services` answers one question per kind. Omitted kinds run the catalog's own implementation on the environment's machines
- Omitted services give each resource a server of its own
- Stated service values are one server their resources share. Lists hold more than one, each stating what it `serves`
- Named things have outputs. Any text field takes one, and the engine orders work by them
- Environments state accounts and regions once. Values name another account to differ, and omitted accounts come from the provider's own variables
- `existing(id)` uses a resource and `adopt(id)` takes it over. Neither creates
- `properties` on a service value merges fields into the provider's request
- `<provider>.resource(name, type, properties)` declares any resource the provider's API describes
- Moves between suppliers speaking one interface change no app code. Suppliers of `search` and brokers state their interface
- `aliases` keep identity and data through a rename. `protect` is recorded, and clearing it takes an applied change
- `environment('local', {...})` changes what a laptop runs, and `localMachine({ cpus, memory })` sizes a Mac's virtual machine
- Known regions and sizes complete in the editor. Other text is accepted and judged by the provider
- Refusals name the file and line of the definition, and independent refusals are reported together

## [03]-[APP]

```ts
// project.ts
import { app, environment, node, postgres, project, ssh } from 'zirbana';

const db = postgres({ schema: './sql' });

const web = app('web', node('./apps/web'), {
    resources: { db },
    processes: { web: { port: 3000, ready: { http: '/health' } } },
});

export default project('studio', {
    apps: [web],
    environments: [
        environment('production', {
            domain: 'studio.dev',
            machines: [ssh('box', { host: '203.0.113.7' })],
        }),
    ],
});
```

`zirbana up` runs the project on a laptop. `zirbana apply production` serves `https://studio.dev`.

| [INDEX] | [FIELD]     | [HOLDS]                                                                                                          |
| :-----: | :---------- | :--------------------------------------------------------------------------------------------------------------- |
|  [01]   | Source      | `node`, `python`, `dotnet`, `rust`, `files` or `image`. No Dockerfile, and no build output                       |
|  [02]   | `resources` | Resources under the key app code reads them by                                                                   |
|  [03]   | `env`       | Exact variable names with text, a reference or `secret()`                                                        |
|  [04]   | `processes` | `command`, `port`, `ready`, `restart`, `stop`, `dev`, `rollout`, `memory`, `cpus`, `gpus`, `volumes`, `replicas` |
|  [05]   | `tasks`     | `command` with `schedule`, `on: 'release'` or `on: db` for a new database                                        |

## [04]-[RESOURCES]

| [INDEX] | [REQUEST]                                                                                   | [GIVES]                                                               |
| :-----: | :------------------------------------------------------------------------------------------ | :-------------------------------------------------------------------- |
|  [01]   | `postgres({ schema, extensions })`                                                          | Database with owner, runtime and reader roles, direct and pooled URLs |
|  [02]   | `clickhouse({ schema, from })`                                                              | Analytical database, fed by streams                                   |
|  [03]   | `bucket({ public, expires, lock })`                                                         | Object storage with its own key                                       |
|  [04]   | `cache()`, `keyValue()`                                                                     | Evictable cache, durable key-value store                              |
|  [05]   | `queue()`, `receive(queue)`                                                                 | Leased jobs sent inside the app's transaction                         |
|  [06]   | `stream({ retention })`, `changes(db)`                                                      | Retained log, committed row changes                                   |
|  [07]   | `search({ indexes })`                                                                       | Text and vector index with rebuild and swap                           |
|  [08]   | `identity({ callback })`                                                                    | Sign-in client at the environment's directory                         |
|  [09]   | `authorization({ model })`                                                                  | Relationship store and model                                          |
|  [10]   | `mail({ from })`, `sms()`, `push()`                                                         | Sends joined to the app's transaction, with delivery events           |
|  [11]   | `events(stripe.webhook([...]))`                                                             | Verified, deduplicated provider events in the app's queue             |
|  [12]   | `webhooks()`                                                                                | Signed delivery to customers with retry and replay                    |
|  [13]   | `apiKeys({ limit })`                                                                        | Customer keys, limits and metered usage                               |
|  [14]   | `models({ allow, budget })`                                                                 | Model access with fallback and spend limits                           |
|  [15]   | `mqtt()`, `devices({ group })`, `featureFlags({...})`, `sandboxes({ image })`, `auditLog()` | Device topics, flags, isolated execution, audit trail                 |

Requests that need an outside party (mail, SMS, push, payments) are captured locally and refused in an environment that names no supplier.

## [05]-[ENVIRONMENT]

```ts
const production = environment('production', {
    domain: 'studio.dev',
    accounts: [aws.account('live', { id: '222222222222', region: 'eu-central-1' })],
    machines: [digitalocean.droplet('worker', { size: 's-4vcpu-8gb' })],
    services: {
        postgres: aws.rds({ class: 'db.m8g.large', standby: true }),
        bucket: aws.s3(),
        dns: aws.route53(),
        mail: postmark(),
        secrets: google.secretManager(),
    },
    overrides: [
        override(api, {
            env: { LOG_LEVEL: 'warn' },
            processes: { web: { replicas: { min: 2, max: 8, cpu: 0.6 }, memory: '1GiB' } },
        }),
    ],
    backup: { every: '6h', keep: '30d' },
    trigger: github.release(),
});
```

Moving the database is one value, and no app line changes:

```ts
services: { postgres: google.cloudSql({ tier: 'db-custom-4-16384' }) }
services: { postgres: selfHosted.postgres({ on: worker }) }
```

| [INDEX] | [FIELD]                                                     | [HOLDS]                                                                                                                                                                  |
| :-----: | :---------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `domain`                                                    | Name routes answer under                                                                                                                                                 |
|  [02]   | `accounts`, `regions`                                       | Provider accounts with their region, regional copies with `replicaOf`                                                                                                    |
|  [03]   | `machines`                                                  | `ssh` or a provider's machine (`aws.ec2`, `google.instance`, `azure.virtualMachine`)                                                                                     |
|  [04]   | `services`                                                  | Supplier of `compute`, `builder`, each resource kind, `dns`, `certificates`, `ingress`, `edge`, `waf`, `probes`, `network`, `secrets`, `registry`, `telemetry`, `alerts` |
|  [05]   | `overrides`                                                 | Variables, sizes, replicas and placement of an app here                                                                                                                  |
|  [06]   | `containers`, `daemons`                                     | Images and host programs with no app                                                                                                                                     |
|  [07]   | `routes`                                                    | Addresses beyond the one derived per app: `protocol`, `access`, `limit`, `authorize`, `clientCertificate`                                                                |
|  [08]   | `resources`                                                 | Raw provider resources                                                                                                                                                   |
|  [09]   | `backup`, `maintenance`                                     | Frequency, retention and destination. Hours for work that pauses writes                                                                                                  |
|  [10]   | `trigger`                                                   | Push, release, change request or schedule of a code host                                                                                                                 |
|  [11]   | `access`                                                    | People and teams operating it, and who can open its sealed state                                                                                                         |
|  [12]   | `residency`, `objectives`, `notify`, `statusPage`, `budget` | Jurisdiction of stored data, service levels, alert destinations, public status, spend limit                                                                              |

## [06]-[OPERATE]

| [INDEX] | [COMMAND]                                             | [EFFECT]                                                                     |
| :-----: | :---------------------------------------------------- | :--------------------------------------------------------------------------- |
|  [01]   | `plan [environment] [--out <file>]`                   | List operations with cause, interruption, data effect and cost               |
|  [02]   | `apply [environment] [--plan <file>] [--only <name>]` | Perform a plan                                                               |
|  [03]   | `init`, `up [app]`, `exec <app> -- <command>`         | Start a project, hold a local session, run a command with an app's variables |
|  [04]   | `drift`, `import`, `inventory`                        | Outside changes, existing resources as a definition, account contents        |
|  [05]   | `rollback`, `promote <from> <to>`, `restore`          | Return to a release, advance one, recover data to a time                     |
|  [06]   | `connect`, `logs`, `metrics`, `traces`                | Reach and observe a thing by name                                            |
|  [07]   | `restart`, `stop`, `scale`, `run <operation>`         | Act on a running thing                                                       |
|  [08]   | `secrets`, `rotate`, `state`                          | Set secrets, replace credentials, inspect and repair records                 |
|  [09]   | `sandbox <resource or image>`                         | Start a service for a bounded time with no project                           |
|  [10]   | `destroy [environment] [--delete <name>]`             | Remove what left the definition, and kept data that is named                 |
|  [11]   | `mcp`                                                 | Offer the same operations to agents                                          |

Commands, the MCP server and each language's automation client share one set of typed operations and results.

## [07]-[INSIDE_THE_APP]

- Variables hold connection values as `<KEY>_<PROPERTY>` (`DB_URL`), and any language reads them with no library
- Generated, ignored files type those variables in the app's language. Records print no credential
- Worker libraries receive jobs, streams, schedules and workflows in every language over one Rust core
- Fixtures give a test an isolated resource from the implementation production uses, released when its scope ends
