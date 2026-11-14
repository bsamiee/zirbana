# [SHAPE]

End state of this product as a consuming project sees it: what a consumer writes, where, in which form, and what happens when it runs. `BRIEF.md` states why the product exists, `DESIGN.md` states its model, and `ARCHITECTURE.md` states how this repository builds it. `<name>` stands for a value a writer chooses. Vendor modules in sketches (`hetzner`, `cloudflare`, `github`, `doppler`, `backblaze`) stand for whichever vendors a project uses.

## [01]-[PLANES]

A consumer touches this product in four ways. Each has its own surface, runs at its own time, and is carried out by its own part of the product:

| [INDEX] | [PLANE] | [CONSUMER_WRITES]                             | [RUNS_WHEN]           | [CARRIED_OUT_BY]                           |
| :-----: | :------ | :-------------------------------------------- | :-------------------- | :----------------------------------------- |
|  [01]   | Declare | One backend definition, built from values     | Plan and apply        | Engine, by reconciliation                  |
|  [02]   | Act     | One command or call naming a thing            | At once               | Engine, as one operation                   |
|  [03]   | Run     | App code: handlers, and reads of its accessor | Inside an app process | Generated accessor, and the worker library |
|  [04]   | Test    | One request for a part inside test code       | For one test run      | Engine, with ephemeral lifetime            |

```mermaid
flowchart LR
    subgraph project["Consuming project"]
        definition["Backend definition"]
        tests["Test code"]
        accessor["Generated accessor file"]
        code["App code"]
    end
    person["Person or agent"]
    declaring["Declaring package"]
    engine["Engine, one binary"]
    worker["Worker library"]
    definition -->|declare| declaring
    declaring -->|one printed document| engine
    tests -->|test, over a held session| engine
    person -->|act, by CLI| engine
    engine --> computer["This computer"]
    engine --> machines["Machines"]
    engine --> vendors["Vendor services"]
    engine -->|writes| accessor
    code -->|reads| accessor
    code -->|run| worker
    engine -.->|environment variables| code
```

## [02]-[RULES]

Rules every surface of this product follows:

| [INDEX] | [RULE]                           | [MEANING]                                                                                                       |
| :-----: | :------------------------------- | :-------------------------------------------------------------------------------------------------------------- |
|  [01]   | Declarations are values          | A call returns a value and changes nothing, and one exported value is the backend                               |
|  [02]   | References are values            | A machine, app, part, or zone is named by passing it, never by repeating its name as text                       |
|  [03]   | Vendor values come from a vendor | A plan, a region, or a zone is typed by its vendor's module, never free text                                    |
|  [04]   | One word per concept             | A concept has one name on every surface, and a closed choice is a closed set of words                           |
|  [05]   | Declarations are plain data      | No function, class instance, or open handle sits in a declaration                                               |
|  [06]   | App code stays in the app        | A declaration names an entry of app code, and never holds that code                                             |
|  [07]   | Declaring is not acting          | Wanted state and immediate acts have separate surfaces                                                          |
|  [08]   | Bare is valid                    | Identity and source are required, every other field has a default, and a request takes a name only to be shared |

Rule [05] is what lets one engine serve every language: a declaration in TypeScript, Python, or C# becomes one identical document, and no function or generic of one language carries meaning. Rule [02] gives each language's own compiler the check that a named machine exists, where text needed a type trick one language has and others lack. It holds on the run plane too: app code passes what its accessor returns, and never a key as text.

Rule [04] in practice:
- `run` is the call that starts workers, `exec` is the act that runs a command, `entry` is a file of app code, and `command` is an argument list
- `local` is the environment of this computer, and `memory` is the worker source that needs no broker
- Daemon is a kind and keep is a value, as section 03.4 draws
- `machine` is a kind and also a value of `scheduling`, and that is the single accepted double use of a word
- `queue` is one concept on two planes: the declaring package requests one, and the worker library reads from it and sends to it

## [03]-[DECLARE]

A project holds one backend definition where it starts, as a program holds one logger setup. Everything below is a value passed into it.

### [03.1]-[ROOT]

```typescript
// backend.ts
import { backend, environment, machine } from 'zirbana';
import { backblaze } from 'zirbana/backblaze';
import { cloudflare } from 'zirbana/cloudflare';
import { doppler } from 'zirbana/doppler';
import { github } from 'zirbana/github';
import { hetzner } from 'zirbana/hetzner';
import { portfolio } from './apps/portfolio/app.ts';

const web = machine('web', hetzner.server({ size: '<plan>', region: '<region>' }));
const zone = cloudflare.zone('<domain>');

export default backend('<name>', {
    account: {
        repository: github.repository({ visibility: 'public', merge: 'squash' }),
        zones: [zone],
        secrets: doppler.project('<name>'),
        store: backblaze.b2('<bucket>'),
    },
    apps: [portfolio],
    environments: [environment('production', { machines: [web] })],
});
```

- One file states account, machines, and environments, and imports each app's own declaration
- `machine` takes a value its vendor's module produces, so plans and regions complete and check as that vendor names them
- A machine a project already owns takes `ssh({ host, user })` in that place, as section 03.4 draws
- A second machine is one more `machine(...)` line, and a hundred are a hundred lines of one form
- `secrets` of `account` names the secret store, where secret values, the root key of stored state, and the key of an owned machine live
- `store` of `account` names the bucket that holds stored state, and with no `store` that state sits in files under the user's home
- A backend with only `local` or owned machines needs no bucket
- How each vendor's own credential is named is question [02] of section 10

### [03.2]-[ENVIRONMENT]

```typescript
environment('production', {
    machines: [web, box],
    on: web,
    hosting: 'self',
    scheduling: 'machine',
    forms: [cloudflare.r2()],
    members: [traefik({ responseCache: { ttl: '10m' } })],
    backup: backblaze.b2('<bucket>'),
    instances: [instance(postgres, 'main', { on: box })],
});
```

| [INDEX] | [FIELD]      | [VALUES]                          | [DEFAULT]        | [EFFECT]                                                             |
| :-----: | :----------- | :-------------------------------- | :--------------- | :------------------------------------------------------------------- |
|  [01]   | `machines`   | Machine values                    | None             | Capacity this environment may place things on                        |
|  [02]   | `on`         | Machine value                     | Its one machine  | Where everything lands unless a field or a `place` row names another |
|  [03]   | `hosting`    | `'self'`, `'vendor'`              | `'self'`         | Form every part takes unless `forms` names another                   |
|  [04]   | `scheduling` | `'machine'`, `'cluster'`          | `'machine'`      | Docker per machine, or one cluster across those machines             |
|  [05]   | `forms`      | Form values                       | None             | One part category takes that form, against `hosting`                 |
|  [06]   | `members`    | Member values                     | Catalog defaults | A category is served by that member, with its values                 |
|  [07]   | `backup`     | Form value of a store             | None, plan warns | Where every stateful part of this environment backs up               |
|  [08]   | `instances`  | `instance(member, name, {...})`   | Derived          | A tuned, second, or placed instance, named by its writer             |
|  [09]   | `apps`       | App values                        | Every app        | Narrows which apps of this backend run here                          |
|  [10]   | `place`      | `place(process, machine)` rows    | None             | One app process runs on a machine other than `on`                    |
|  [11]   | `routes`     | `route(zone, target, {...})` rows | Derived          | Host names and paths that reach a process or a container             |
|  [12]   | `settings`   | `set(app, {...})` rows            | Each app's own   | Values of an app's settings in this environment                      |
|  [13]   | `containers` | Container values                  | None             | Containers of this environment, each placed by `on`                  |
|  [14]   | `daemons`    | Daemon values                     | None             | Programs a host's supervisor runs here, each placed by `on`          |

- Instances are derived: a first request for PostgreSQL in an environment creates one shared server there, and no row states it
- `instances` exists for an instance that needs its own values or its own machine, and `instance` is one builder for every member
- An explicit instance replaces the derived one for its member in that environment
- Only a second instance of one member states `serves: [...]`, which takes apps or named requests as values
- A machine is in one environment
- `scheduling` is stated once per environment, never per machine, instance, or app, and separate environments can differ
- Under `'machine'` each machine runs Docker Engine, and an environment places each instance on one machine
- Under `'cluster'` the machines of an environment join as nodes, and a scheduler places, restarts, and replaces containers
- App rows are identical under both values of `scheduling`
- `hosting: 'vendor'` resolves each category to the one vendor of this backend that offers it, and two candidates fail planning by name
- What a category takes when no vendor offers it is question [07] of section 10
- `members` names a member other than its category's default, and a member takes its own values there
- `responseCache` is HTTP caching at the reverse proxy, written as a plain object, and `cache()` of an app is a key-value part
- Sections 03.5 and 03.6 draw `on`, `place`, `routes`, and `settings`

### [03.3]-[APP]

```typescript
// apps/portfolio/app.ts
import { app, bucket, cache, node, postgres, queue, secret, setting, stream } from 'zirbana';

export const uploads = queue('uploads');

export const portfolio = app('portfolio', node('./dist'), {
    needs: { db: postgres({ extensions: ['vector'] }), files: bucket(), cache: cache(), events: stream(), uploads },
    settings: { logLevel: setting('info'), stripeKey: secret() },
    processes: {
        web: { entry: 'server.js', port: 3000 },
        work: { entry: 'work.js', port: 3001 },
    },
});
```

- An app's second argument states what it is built from, as a machine's second argument states its capacity
- That source is a build output on a named base (`node`, `python`, `dotnet`), a folder of files (`files`), or an image (`image`)
- No build file exists: the product assembles an image from that value
- A build output is made by the project's own tools, and question [05] of section 10 holds how a delivery run gets one
- `needs` requests a share of a part under a key this app chose, and that key names what app code reads
- An unnamed request under `needs` is private to its app, and its id is `<app>.<key>` (`portfolio.db`)
- A named request (`queue('uploads')`) belongs to the backend, and a second app shares it by passing that same value
- One name declared twice with different options fails at check, and a request takes no type argument
- `entry` of a process row is a file of app code, and what that code does is section 05
- A process with no `port` receives the same connection values and no route
- An app names no machine, vendor, port of a part, or credential
- An app's database structure has no sketch yet, as question [04] of section 10 holds
- Leaving `processes` out declares one `web` process

### [03.4]-[CONTAINER_AND_DAEMON]

On this computer, with nothing else declared:

```typescript
import { backend, container, daemon, expiring } from 'zirbana';

export default backend('tools', {
    local: {
        docker: { cpus: 4, memory: '8GiB', start: 'login' },
        containers: [container('<name>', { image: '<image>', lifetime: expiring('2d', { renew: 'activity' }) })],
        daemons: [daemon('sync', { command: ['/opt/sync/sync', '--watch'],
                                   keep: { start: 'login', restart: 'on-failure' } })],
    },
});
```

On a machine a project owns:

```typescript
import { backend, container, daemon, environment, file, machine, ssh } from 'zirbana';
import { doppler } from 'zirbana/doppler';

const box = machine('box', ssh({ host: '<address>', user: '<user>' }));

export default backend('tools', {
    account: { secrets: doppler.project('tools') },
    environments: [environment('home', {
        machines: [box],
        daemons: [daemon('exporter', { command: ['exporter'], binary: file('./bin/exporter'),
                                       keep: { restart: 'always', ready: { http: ':9100/metrics', within: '30s' } } })],
        containers: [container('search', { image: '<image>',
                                           keep: { restart: 'always', ready: { http: '/health' } } })],
    })],
});
```

- `local` is an environment every backend has, and its one implied machine is this computer
- No machine value stands for this computer: a thing declared in `local` runs here
- Docker works on a Mac and on Linux with no `local` row at all: the engine prepares it on first use
- `docker` of `local` sizes the Linux guest of a Mac, and `start: 'login'` states that Docker starts with its user
- An owned machine is `machine(name, ssh({ host, user }))`, and its SSH key comes from the account's secret store by machine name
- A daemon is a program that a host's own supervisor runs directly: launchd on a Mac, systemd on Linux
- Daemons are declared in an environment only, `local` or a named one, and `daemon` is an import of the declaring package
- `command` is an argument list, and `binary` states where its program comes from: present on the host, or `file(...)` that the engine uploads
- `keep` states how a continuously running thing is kept: `start`, `restart`, `attempts`, `ready`, `stop`
- `keep` is one value for a daemon, a container, and an app process, and a self-hosted container form of a part takes it too
- `keep` on a hosted or embedded form of a part is refused
- Under `scheduling: 'cluster'` a container and an app process are workloads with that same `keep` value, and a daemon's `scope`, `user`, `start: 'login'`, and `binary` are refused
- `containers` and `daemons` are fields of any environment, and each takes `on` to land on a machine other than its environment's
- A project that needs one daemon and no backend writes that `local` block alone, and its root name is what marks the daemon as its own
- `lifetime` is `ephemeral()`, `expiring(time, { renew })`, or `stable()`, and it states when a container stops existing
- A declared daemon takes no `lifetime`: it ends when its row is removed
- `DESIGN.md` section 08 lists every field of a daemon and of `keep`, and what each becomes under each supervisor

### [03.5]-[PLACEMENT_AND_ROUTES]

```typescript
environment('production', {
    machines: [web, box],
    on: web,
    place: [place(portfolio.processes.work, box)],
    instances: [instance(postgres, 'main', { on: box })],
    routes: [route(zone, portfolio.processes.web),
             route(zone, portfolio.processes.work, { path: '/hooks' })],
});
```

- `on` of an environment is its default machine: implied with one machine, and required with several
- An environment of several machines with no `on` fails planning, with that environment named
- `on` is also a field of each thing an environment declares: an instance, a container, a daemon
- An app names no machine, so an app process that runs elsewhere is one `place(process, machine)` row
- Changing a placement moves no stored data unless a move is stated, and question [06] of `DESIGN.md` section 15 holds what a plan then does
- `on` and `place` name a machine under `scheduling: 'machine'`, and what they mean under `'cluster'` is question [10] of section 10
- `route(zone, target, { host, path })` takes a zone value and a process or container value, never a host name as text alone
- A route is derived only when an app has one process with a port and the account has one zone
- Every other route is declared: a second zone, a second process with a port, or a container
- A path inside one port is app code, and a path that splits one host name across processes is a declared route
- Each route receives a certificate and a DNS record

### [03.6]-[SETTINGS_AND_SECRETS]

```typescript
// apps/portfolio/app.ts
export const portfolio = app('portfolio', node('./dist'), {
    settings: { logLevel: setting('info'), stripeKey: secret() },
});

// backend.ts
environment('production', {
    machines: [web],
    settings: [set(portfolio, { logLevel: 'warn' })],
});
```

- An app declares each setting it reads: `setting(default)` for a plain value, and `secret()` for one that is never written in code
- An environment overrides a setting with `set(app, {...})`
- Secret values live in the account's secret store, and a plan refuses a missing one by name
- Both reach app code through the accessor of section 05.1, beside connection values

### [03.7]-[COMPOSED_PART]

A project adds a part the catalog lacks by composing one from containers, in its own language:

```typescript
const search = part('search', {
    container: container('search', { image: '<image>', volumes: { data: '/data' }, keep: { ready: { http: '/health' } } }),
    share: 'index',
});
```

- Composed parts are outside the first build
- How a composed part states its outputs is undrawn, and question [01] of section 10 holds it
- Members that ship with the product are written in the engine, with upgrade, backup, and structure logic a composed part lacks

## [04]-[ACT]

Acts take a name and nothing else. Addresses, keys, and users come from state:

| [INDEX] | [COMMAND]                          | [DOES]                                                               |
| :-----: | :--------------------------------- | :------------------------------------------------------------------- |
|  [01]   | `zirbana plan [environment]`       | Shows what applying would change, and changes nothing                |
|  [02]   | `zirbana apply [environment]`      | Makes reality match the definition                                   |
|  [03]   | `zirbana up`                       | Starts the local environment for a working session                   |
|  [04]   | `zirbana emit`                     | Prints the document a definition produces                            |
|  [05]   | `zirbana generate`                 | Writes each app's accessor file                                      |
|  [06]   | `zirbana connect <name>`           | Opens a shell on a machine, or a client on a part                    |
|  [07]   | `zirbana logs <name>`              | Reads logs of a machine, part, app, or daemon                        |
|  [08]   | `zirbana exec <name> -- <command>` | Runs one command there, or on this computer with an app's values set |
|  [09]   | `zirbana sandbox <part or image>`  | Makes a container outside every environment                          |

- Every command starts from the definition: the engine runs it, reads its document, and keeps no copy between commands
- `up`, `plan`, `apply`, and `generate` also write each app's accessor file
- `zirbana exec <app> -- <command>` runs a command on this computer with that app's connection values and settings set, and no `.env` file is written
- Each command is also a call of the declaring package (`await sandbox(postgres(), { lifetime: expiring('2d') })`) and a tool an agent can call
- `plan` and `apply` are commands a person can type and delivery never needs: a merge applies, as section 08 draws
- A sandbox is a container with a lifetime and no environment, so it needs no file and no state unit of a backend
- A sandbox is expiring unless its maker states another lifetime
- Where a sandbox runs and what renews it are questions [09] and [10] of `DESIGN.md` section 15

## [05]-[RUN]

App code touches this product in two places: a generated file it reads, and a library it imports only where it has background work.

### [05.1]-[ACCESSOR]

```typescript
// apps/portfolio/src/server.ts
import { resources } from '../zirbana.gen.ts';

const { db, files, cache, logLevel, stripeKey } = resources();   // db.url from DB_URL, db.host from DB_HOST
```

- Connection values reach a process as environment variables, one per output of a member: `<KEY>_<PROPERTY>` (`DB_URL`, `DB_HOST`, `FILES_BUCKET`)
- Any language reads those variables with no library, and the accessor is a typed reading of them
- The engine writes one accessor per app, in that app's language, taken from its base: `node`, `python`, `dotnet`
- It sits at `apps/<app>/zirbana.gen.<ext>`: `zirbana.gen.ts`, `zirbana_gen.py`, or `Zirbana.Gen.cs`
- `up`, `plan`, `apply`, and `generate` each write it, a project commits it, and the plan run of delivery fails when it is stale
- It holds names alone, reads environment variables, imports no package of this product, and returns plain data
- It changes only when its app's declaration does
- It also names that app's fixtures by `needs` key, as section 06 draws

### [05.2]-[WORKER]

A worker is background work of any program, and it is built from one import. The worker library is for self-hosted backends and for general worker creation in any program, and running a worker as a vendor's function is outside the first spec. This product's worker is neutral: it serves a backend declared here and a program with no backend alike:

```typescript
// apps/portfolio/src/work.ts
import { memory, queue, request, run, schedule, stream, worker } from '@zirbana/worker';
import { resources } from '../zirbana.gen.ts';

const r = resources();
const uploads = queue<Upload>(r.uploads);
const jobs = memory<Job>();

const resize = worker('resize', { source: uploads, handle: shrink, timeout: '2m',
                                  retry: { attempts: 5, backoff: 'exponential', cap: '5m', dead: 'keep' } });
const audit = worker('audit', { source: stream<Event>(r.events), handle: record });
const nightly = worker('nightly', { source: schedule('0 3 * * *'), handle: cleanup });
const hook = worker('hook', { source: request('/hooks/pay'), handle: settle });
const thumbs = worker('thumbs', { source: jobs, handle: draw, concurrency: 4 });

await run(resize, audit, nightly, hook, thumbs);
```

Sending work is part of that library, from any process:

```typescript
// apps/portfolio/src/server.ts
import { queue, send } from '@zirbana/worker';
import { resources } from '../zirbana.gen.ts';

const uploads = queue<Upload>(resources().uploads);
await send(uploads, { id: '<id>' }, { delay: '10s' });
```

Fields of a worker:

| [INDEX] | [FIELD]       | [STATES]                                                                                    |
| :-----: | :------------ | :------------------------------------------------------------------------------------------ |
|  [01]   | `source`      | Where work comes from                                                                       |
|  [02]   | `handle`      | The function that does one piece of work                                                    |
|  [03]   | `concurrency` | How many pieces run at once                                                                 |
|  [04]   | `timeout`     | Time one piece may take, ended through each language's own cancellation                     |
|  [05]   | `retry`       | `attempts`, `backoff`, `cap` of a delay, and `dead`, the place work goes after its attempts |
|  [06]   | Hooks         | Functions called around each piece of work                                                  |

- The worker library is its own package: `@zirbana/worker` on npm, `zirbana-worker` on PyPI and crates.io, `Zirbana.Worker` on NuGet
- It depends on nothing else of this product, and its link to a backend is plain data
- `queue(r.uploads)` takes what the accessor returns, and `queue({ url: '<address>' })` takes an address in a program with no backend
- A payload type is stated where each language wraps a queue, with JSON on the wire, and question [09] of section 10 holds what makes two sides agree
- A process that only sends also loads the library's native core
- `timeout` is cooperative: it reaches a handler as its language's own cancellation

### [05.3]-[SOURCES]

One builder serves every kind of worker. What differs is one field, `source`:

| [INDEX] | [SOURCE]   | [WORK_ARRIVES_AS]                           | [NEEDS]                                 | [PROMISES]                                                                                    |
| :-----: | :--------- | :------------------------------------------ | :-------------------------------------- | :-------------------------------------------------------------------------------------------- |
|  [01]   | `queue`    | Messages, each handed to one worker         | A queue share, or an address            | At least once, no ordering, a lease renewed while a handler runs, a dead place after attempts |
|  [02]   | `stream`   | Records of a log, read from a kept position | A stream share, or an address           | Replay from a position, and order for one reader per stream                                   |
|  [03]   | `schedule` | Times                                       | Nothing, or a lock store under replicas | Times fired inside its own process                                                            |
|  [04]   | `request`  | HTTP requests                               | The port its process declares           | A listener of its own, apart from the app's server                                            |
|  [05]   | `memory`   | Values sent from that same program          | Nothing                                 | Work off a request's path, with no broker                                                     |

- `concurrency` above one on a `stream` source is refused
- A `schedule` source under replicas with no lock store fails when its process starts, by name
- An option a member cannot honor is refused by name
- Replicas of one process share one lock store for a `schedule` source, a `queue` lease is per message, and a `stream` allows one reader per stream
- Those rules are what make a worker correct under replicas, on a machine and in a cluster alike
- Durable multi-step work (each finished step saved) is a further source of this one builder, drawn when its member is chosen

Where a worker runs is a second choice, and handlers never change with it:

| [INDEX] | [RUNS_AS]                          | [STARTED_BY]                                          | [KEPT_BY]                                                                        |
| :-----: | :--------------------------------- | :---------------------------------------------------- | :------------------------------------------------------------------------------- |
|  [01]   | Its own process                    | `run(...)`, as a process row of an app                | Docker, as a container with `keep`, or a cluster, as a workload with that `keep` |
|  [02]   | Inside another process             | `run(...)` beside a server in one program             | Whatever keeps that process                                                      |
|  [03]   | A program on a host with no Docker | `run(...)`, in the program a daemon's `command` names | launchd or systemd                                                               |

What a consumer never writes, since the library's core holds it once for every language:
- Polling, leases, and acknowledgment of each message, so a crash returns work and success removes it, and a handler can see one message twice
- Retry with backoff, a limit, and a place for work that keeps failing
- Shutdown that finishes work in progress when a process is told to stop
- Limits on how much runs at once, and time limits per handler
- Telemetry: one trace per piece of work, joined to the request that caused it, over OTLP
- Which product serves a queue: PostgreSQL, a cache member, or a vendor queue each answer one `queue` value

How it meets a backend, with neither side knowing the other's logic:
- A process row states that a process exists, and nothing of a worker's schedule, queue, or path reaches a deploy
- A worker process is long-running, and its sources run inside it
- A process with no port is replaced by stopping it and then starting its successor, so one copy runs at a time
- A `request` source needs a port of its own on its process row, and a declared route where its path shares a host name
- `worker` is the same import in each language, bound to one shared core, so behavior is identical in TypeScript, Python, C#, and Rust
- Section 07.2 draws it in Python and C#

## [06]-[TEST]

```typescript
import { postgres } from 'zirbana';
import { fixture } from 'zirbana/test';

await using db = await fixture(postgres({ extensions: ['vector'] }));
```

A test of an app asks by a key of that app's `needs`, in that app's language:

```typescript
import { fixture } from 'zirbana/test';
import { fixtures } from '../zirbana.gen.ts';

await using db = await fixture(fixtures.db);
```

- A fixture is the same part value an app declares, started from the same image, for the length of one scope
- The engine starts and removes it, so no second container library enters a project
- A fixture by key is a name alone, plain data its accessor returns, so a test in Python or C# passes it with no declaring code
- `fixture` and the engine that starts it arrive with `zirbana` as a development dependency, in every language
- A fixture holds one session with the engine for as long as its scope lasts
- A killed test process leaves nothing: ephemeral lifetime ends when the engine loses its caller, owed as proof [03] of `ARCHITECTURE.md` section 09

## [07]-[LANGUAGES]

A project writes its definition in one language, and its apps can be in any.

Each language integration is thin:
- The declaring package is generated plain-data builders plus one call that prints the document
- The accessor file is generated and reads environment variables
- The worker binding is the one place with per-language code: calling handlers, limiting concurrency, and cancelling, in that language's own way
- That binding sits over a core that holds polling, retry, and leases

### [07.1]-[DECLARING]

One declaration, three languages, one document. Declaring is built for TypeScript first, and Python and C# take this form:

```python
web = machine("web", hetzner.server(size="<plan>", region="<region>"))
portfolio = app("portfolio", node("./dist"), needs={"db": postgres(extensions=["vector"])})
emit(backend("<name>", apps=[portfolio], environments=[environment("production", machines=[web])]))
```

```csharp
#:package Zirbana@<version>
var web = Machine("web", Hetzner.Server(size: "<plan>", region: "<region>"));
var portfolio = App("portfolio", Node("./dist"), needs: new() { ["db"] = Postgres(extensions: ["vector"]) });
Emit(Backend("<name>", apps: [portfolio], environments: [Environment("production", machines: [web])]));
```

Document each of them produces, in part:

```json
{
    "schema": "<version>",
    "backend": "<name>",
    "machines": [{ "id": "machine:web", "form": { "vendor": "hetzner", "size": "<plan>", "region": "<region>" } }],
    "apps": [{ "id": "app:portfolio", "source": { "base": "node", "path": "./dist" },
               "needs": { "db": { "id": "portfolio.db", "part": "postgres", "extensions": ["vector"] } } }],
    "environments": [{ "id": "environment:production", "machines": ["machine:web"] }]
}
```

- A definition is a program that prints one document, and that is the whole contract of a language
- The engine starts that program and reads its output: Node on `backend.ts`, whose default export is the backend
- A Python or C# definition prints its own document through one `emit` call
- A C# definition is a one-file program, so it names this product's package and version on its first line and enters no app's project file
- Each declaring package follows its language's naming, and no field needs a reserved word
- Every declaring package is generated from one schema, so a field, a default, or a closed set of words cannot differ between languages
- A document carries the version of its schema
- Rust declaring comes fourth, after these three

### [07.2]-[APP_CODE]

Accessor and worker library exist in every app language from the first build. Python:

```python
import asyncio
from zirbana_worker import queue, run, send, worker
from .zirbana_gen import resources

r = resources()
uploads = queue(r.uploads, Upload)
resize = worker("resize", source=uploads, handle=shrink, timeout="2m", retry={"attempts": 5})

async def main():
    await send(uploads, Upload(id="<id>"), delay="10s")
    await run(resize)

asyncio.run(main())
```

C#:

```csharp
using static Zirbana.Worker.Workers;
var r = Resources.Load();
var uploads = Queue<Upload>(r.Uploads);
var resize = Worker("resize", source: uploads, handle: Shrink, timeout: "2m", retry: new(attempts: 5));
await Send(uploads, new Upload("<id>"), delay: "10s");
await Run(resize);
```

- An app in Python or C# under a TypeScript definition reads the same names, since its accessor is generated from the document
- A Rust program uses the worker crate directly, with no binding between it and the core

## [08]-[FLOWS]

From a definition to reality:

```mermaid
flowchart LR
    definition["Backend definition"] -->|run by the engine, prints| document["Document"]
    document --> check["Check against schema"]
    check --> accessors["Accessor file per app"]
    check --> resolve["Resolve: defaults, forms, placement"]
    resolve -->|option a form lacks| refuse["Refused, with part, option, and form named"]
    resolve --> units["State units"]
    units --> plan["Plan: wanted against live"]
    plan --> apply["Apply, in dependency order"]
    apply --> reality["Machines, clusters, containers, vendor services"]
    reality -.->|read back| plan
```

Delivery, with no command typed by a person:

```mermaid
sequenceDiagram
    participant W as Writer
    participant R as Repository
    participant C as CI
    participant E as Engine
    participant L as Reality
    W->>R: Pull request changes a declaration
    R->>C: Run
    C->>E: plan
    E->>L: Read
    E-->>R: Plan posted on that pull request, stale accessor refused
    W->>R: Merge
    R->>C: Run
    C->>E: apply
    E->>L: Change, unit by unit
    loop On a schedule
        C->>E: plan
        E->>L: Read
        E-->>R: Drift reported
    end
```

Life of one container under each lifetime:

```mermaid
stateDiagram-v2
    [*] --> Running: declared or made
    Running --> Removed: ephemeral, on stop or caller gone
    Running --> Expired: expiring, time passed
    Running --> Running: expiring, renewed by activity
    Expired --> Removed: next sweep of tend
    Running --> Removed: stable, removed by a person
    Removed --> [*]
```

What carries out a keep value, decided by what is kept:

```mermaid
flowchart LR
    keep["Keep value: start, restart, attempts, ready, stop"] --> what{"Kept thing"}
    what -->|daemon on a Mac| launchd["launchd job, written by engine"]
    what -->|daemon on Linux| systemd["systemd unit, written by engine"]
    what -->|container, app process, part, on a machine| docker["Docker restart, health, and stop settings"]
    what -->|container, app process, part, in a cluster| controller["Workload settings, kept by a workload controller"]
```

A working session on a developer's computer:

```mermaid
sequenceDiagram
    participant D as Developer
    participant E as Engine
    participant K as Docker on this computer
    D->>E: up
    E->>K: Ensure Docker runs (guest system on a Mac)
    E->>K: Start each part the apps need, from catalog images
    E-->>D: Accessor file written for each app
    D->>E: exec, naming an app and a command
    E-->>D: Command runs with that app's connection values set
    D->>E: Session ends
    E->>K: Remove session parts, keep stable ones
```

## [09]-[CONSUMER_LAYOUT]

Everything of this product inside a consuming repository:

```text
<repository>
├── backend.ts                        # account, machines, environments
├── <manifest>                        # zirbana as a development dependency
├── apps
│   └── <app>
│       ├── app.ts                    # this app: source, needs, settings, processes
│       ├── zirbana.gen.<ext>         # generated accessor, committed, never edited
│       ├── <manifest>                # worker package, only where this app receives or sends work
│       └── src                       # app code
└── .github/workflows
    ├── zirbana.yml                   # generated workflow, never edited
    └── actions.lock                  # lockfile of that workflow's actions
```

Absent from that repository: a container build file, a Compose file, a service file, hand-written YAML, a shell script that deploys, a `.env` file, a per-computer setting, and an adapter for any vendor.

Lines each language adds. TypeScript, at the root and then in an app with workers:

```jsonc
"devDependencies": { "zirbana": "<version>" }
"dependencies":    { "@zirbana/worker": "<version>" }
```

Python and Rust, in an app:

```toml
# pyproject.toml
[project]
dependencies = ["zirbana-worker==<version>"]
[dependency-groups]
dev = ["zirbana==<version>"]

# Cargo.toml
[dependencies]
zirbana-worker = "<version>"
```

C#, in an app's project file:

```xml
<PackageReference Include="Zirbana.Worker" Version="<version>" />
```

- `zirbana` holds declaring, test fixtures (`zirbana/test`), the CLI, and the engine, and it is a development dependency
- The worker package is a production dependency only of an app that receives or sends work
- An app with no workers adds nothing, since its accessor file needs no package
- In Python and .NET `zirbana` holds the CLI, the engine, and fixtures before it holds declaring
- A C# test project adds `Zirbana` with `PrivateAssets="all"`, and a C# definition names it on its own first line
- NuGet refuses a .NET tool package as a reference, so `Zirbana` there holds declaring and fixtures, and question [11] of section 10 holds what carries the CLI and the engine
- The engine arrives inside `zirbana` as hidden per-platform packages, and no install script runs
- Precedent: Prisma, Drizzle, and Trigger.dev place a tool package in development dependencies and a library package in production dependencies of one manifest, Dagster does so in a Python `dev` group, and Temporal names its packages by role, as `research/packaging-and-workers.md` records
- The workflow file is one GitHub Actions file that plans on a pull request and applies on a merge, in YAML because GitHub accepts no other form
- `actions.lock` is the workflow lockfile of GitHub Actions, and it pins each action that workflow uses

## [10]-[OPEN]

Open in shape, each settled by design before its part is built:

| [INDEX] | [QUESTION]                                                                                                          | [CHOICES]                                                                                     |
| :-----: | :------------------------------------------------------------------------------------------------------------------ | :-------------------------------------------------------------------------------------------- |
|  [01]   | Form of outputs for a part a consumer composes                                                                      | Named output kinds as data, with composed parts outside the first build                       |
|  [02]   | How each vendor's own credential is named                                                                           | A field of `account` per vendor value, or a name the secret store holds                       |
|  [03]   | Whether environments list apps or apps list nothing                                                                 | Every app in every environment, narrowed by `apps`                                            |
|  [04]   | Where an app declares its database structure                                                                        | A folder of SQL its request names, or a value built in code                                   |
|  [05]   | What makes a build output before a delivery run applies, native modules built on a Mac for a Linux image among them | A build command stated in an app's source, or a step of a consumer's own workflow             |
|  [06]   | What writes the workflow file and keeps it current                                                                  | Apply of the account through its code host, or a command a person runs                        |
|  [07]   | What a category takes under `hosting: 'vendor'` when no vendor offers it                                            | Refused at planning by name, or self-hosted with a plan warning                               |
|  [08]   | Whether an app process states a response cache of its own                                                           | A member value alone, or a field of a process row                                             |
|  [09]   | How sender and receiver agree on a payload type across languages                                                    | Stated where each language wraps a queue, or a schema declared as data, which is undrawn      |
|  [10]   | What `on` and `place` mean under `scheduling: 'cluster'`                                                            | A node its scheduler must use, a preference its scheduler may leave, or a refusal at planning |
|  [11]   | Which NuGet package carries `dotnet zirbana` and the engine, since a tool package is no reference                   | A tool package named as its command, as `dotnet-ef` is, or a program that `Zirbana` starts    |

## [11]-[COVERAGE]

Each owner statement of `ORIGIN.md`, and the sketch that answers it:

| [INDEX] | [OWNER_STATEMENT]                                 | [ANSWERED_BY]                                              |
| :-----: | :------------------------------------------------ | :--------------------------------------------------------- |
|  [01]   | An app "only needs to just simply lists" its rows | `needs` of section 03.3                                    |
|  [02]   | "a filed to set a host", even with 100 defined    | `machines` and `on`, sections 03.2 and 03.5                |
|  [03]   | Self-hosted or hosted "not a per line item thing" | `hosting` with `forms`, section 03.2                       |
|  [04]   | Cluster or not as "the highest level thing"       | `scheduling`, section 03.2                                 |
|  [05]   | "create a container for w/e i want"               | `container` and `sandbox`, sections 03.4 and 04            |
|  [06]   | A daemon made "like a logger", accepted by shapes | `daemon` as an import, and `keep` as a field, section 03.4 |
|  [07]   | Mac or Linux "just works"                         | `local` with no row, section 03.4                          |
|  [08]   | Remote management "dead simple" for an agent      | Acts by name, section 04                                   |
|  [09]   | No "manual deploying, hand syncing"               | Delivery flow, section 08                                  |
|  [10]   | Workers uncoupled, with fields to accept a thing  | Neutral `worker` builder, section 05                       |
