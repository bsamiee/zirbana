# [SHAPE]

End state of this product as a consuming project sees it: what a consumer writes, where, in which form, and what happens when it runs. `BRIEF.md` states why the product exists, `DESIGN.md` states its model, and `ARCHITECTURE.md` states how this repository builds it. `<product>` stands for the product's undecided name, and `<name>` for a value a writer chooses.

## [01]-[PLANES]

A consumer touches this product in four ways. Each has its own surface, runs at its own time, and is carried out by its own part of the product:

| [INDEX] | [PLANE] | [CONSUMER_WRITES]                         | [RUNS_WHEN]           | [CARRIED_OUT_BY]                |
| :-----: | :------ | :---------------------------------------- | :-------------------- | :------------------------------ |
|  [01]   | Declare | One backend definition, built from values | Plan and apply        | Engine, by reconciliation       |
|  [02]   | Act     | One command or call naming a thing        | At once               | Engine, as one operation        |
|  [03]   | Run     | App code: handlers, connection values     | Inside an app process | Runtime library of that app     |
|  [04]   | Test    | One request for a part inside test code   | For one test run      | Engine, with ephemeral lifetime |

```mermaid
flowchart LR
    subgraph project["Consuming project"]
        definition["Backend definition"]
        tests["Test code"]
        code["App code"]
    end
    person["Person or agent"]
    sdk["SDK in that project's language"]
    engine["Engine, one binary"]
    runtime["Runtime library"]
    definition -->|declare| sdk
    tests -->|test| sdk
    sdk -->|document or call| engine
    person -->|act, by CLI| engine
    engine --> computer["This computer"]
    engine --> machines["Machines"]
    engine --> vendors["Vendor services"]
    code -->|run| runtime
    engine -.->|connection values| runtime
```

## [02]-[RULES]

Rules every surface of this product follows:

| [INDEX] | [RULE]                           | [MEANING]                                                                             |
| :-----: | :------------------------------- | :------------------------------------------------------------------------------------ |
|  [01]   | Declarations are values          | A call returns a value and changes nothing, and one exported value is the backend     |
|  [02]   | References are values            | A machine, app, or part is named by passing it, never by repeating its name as text   |
|  [03]   | Vendor values come from a vendor | A plan, a region, or a zone is typed by its vendor's module, never free text          |
|  [04]   | One word per concept             | A concept has one name on every surface, and a closed choice is a closed set of words |
|  [05]   | Declarations are plain data      | No function, class instance, or open handle sits in a declaration                     |
|  [06]   | App code stays in the app        | A declaration names an entry of app code, and never holds that code                   |
|  [07]   | Declaring is not acting          | Wanted state and immediate acts have separate surfaces                                |
|  [08]   | Bare is valid                    | Identity and source are required, and every other field has a default                 |

Rule [05] is what lets one engine serve every language: a declaration in TypeScript, Python, or C# becomes one identical document. Rule [02] gives each language's own compiler the check that a named machine exists, where text needed a type trick one language has and others lack. It holds on the declare plane, and section 05 states the one place the run plane names a key as text.

## [03]-[DECLARE]

A project holds one backend definition where it starts, as a program holds one logger setup. Everything below is a value passed into it.

### [03.1]-[ROOT]

```typescript
// backend.ts
import { backend, environment, machine } from '<product>';
import { cloudflare } from '<product>/cloudflare';
import { github } from '<product>/github';
import { hetzner } from '<product>/hetzner';
import { portfolio } from './apps/portfolio/backend.ts';

const web = machine('<machine>', hetzner.server({ size: '<plan>', region: '<region>' }));

export default backend('<name>', {
    account: {
        repository: github.repository({ visibility: 'public', merge: 'squash' }),
        zones: [cloudflare.zone('<domain>')],
    },
    apps: [portfolio],
    environments: [environment('production', { machines: [web] })],
});
```

- One file states account, machines, and environments, and imports each app's own declaration
- `machine` takes a value its vendor's module produces, so plans and regions complete and check as that vendor names them
- A second machine is one more `machine(...)` line, and a hundred are a hundred lines of one form
- Each vendor, its credential, and the state store are named once at this root, since an import leaves no trace in a document
- Section 10 holds the form of those rows as question [02]

### [03.2]-[ENVIRONMENT]

```typescript
environment('production', {
    machines: [web, data],
    hosting: 'self',
    scheduling: 'machine',
    exceptions: [cloudflare.r2()],
    members: [traefik({ cache: responseCache({ keep: '10m' }) })],
    backup: backblaze.b2(),
    parts: [postgres.server('main', { on: data })],
});
```

| [INDEX] | [FIELD]      | [VALUES]                 | [DEFAULT]        | [EFFECT]                                                       |
| :-----: | :----------- | :----------------------- | :--------------- | :------------------------------------------------------------- |
|  [01]   | `machines`   | Machine values           | None             | Capacity this environment may place things on                  |
|  [02]   | `hosting`    | `'self'`, `'vendor'`     | `'self'`         | Form every part takes unless an exception names another        |
|  [03]   | `scheduling` | `'machine'`, `'cluster'` | `'machine'`      | Docker per machine, or one cluster across those machines       |
|  [04]   | `exceptions` | Form values              | None             | One part category takes that form, against `hosting`           |
|  [05]   | `members`    | Member values            | Catalog defaults | A category is served by that member, with its values           |
|  [06]   | `backup`     | Form value of a store    | None, plan warns | Where every stateful part of this environment backs up         |
|  [07]   | `parts`      | Explicit part instances  | Derived          | A tuned, second, or placed instance, named by its writer       |
|  [08]   | `apps`       | App values               | Every app        | Narrows which apps of this backend run here                    |
|  [09]   | `containers` | Container values         | None             | Containers of this environment, each placed by `on`            |
|  [10]   | `daemons`    | Daemon values            | None             | Programs kept running in this environment, each placed by `on` |

- Instances are derived: a first request for PostgreSQL in an environment creates one shared server there, and no row states it
- `parts` exists for an instance that needs its own values or its own machine, and `on` is the one field that places it
- Changing `on` or a form moves no stored data, and question [09] of `DESIGN.md` section 15 holds what a plan then does
- Where apps and derived instances land when `machines` holds several is question [06] of section 10
- `hosting: 'vendor'` resolves each category to the one vendor named at this backend's root that offers it, and two candidates fail planning by name
- What a category takes when no vendor at root offers it is question [13] of section 10
- `members` names a member other than its category's default, and a member takes its own values there, a response cache among them
- `responseCache` is HTTP caching at the reverse proxy, identical under every member, and `cache()` of an app is a key-value part

### [03.3]-[APP]

```typescript
// apps/portfolio/backend.ts
import { app, bucket, cache, node, postgres, queue } from '<product>';

const uploads = queue();

export const portfolio = app('portfolio', {
    from: node('./dist'),
    needs: { db: postgres({ extensions: ['vector'] }), files: bucket(), cache: cache(), uploads },
    processes: {
        web: { run: 'server.js', port: 3000 },
        work: { run: 'work.js' },
    },
});
```

- `from` states what an app is built from: a build output on a named base (`node`, `python`, `dotnet`), a folder of files (`files`), or an image (`image`)
- No build file exists: the product assembles an image from that value
- A build output is made by the project's own tools, and question [09] of section 10 holds how a delivery run gets one
- `needs` requests a share of a part under a name this app chose, and that name is how app code reads its connection values
- A process with a `port` receives a route, a certificate, and a DNS record, derived from app name and zone
- A process with no `port` is background work: it receives the same connection values and no route
- What that process does is app code of section 05, and a declaration holds none of it
- An app names no machine, vendor, port of a part, or credential
- A secret or plain setting of an app, and its database structure, have no sketch yet, as questions [07] and [08] of section 10 hold
- Leaving `processes` out declares one `web` process

### [03.4]-[CONTAINER_AND_DAEMON]

```typescript
export default backend('<name>', {
    local: {
        docker: { cpus: 4, memory: '8GiB', daemon: { start: 'login' } },
        containers: [container('<name>', { image: '<image>', lifetime: expiring('2d', { renew: 'activity' }) })],
        daemons: [daemon('<name>', { run: ['<program>', '<argument>'], restart: 'on-failure' })],
    },
});
```

- `local` is this computer: an environment every backend has, declared only to change a default
- Docker works on a Mac and on Linux with no `local` row at all: the engine prepares it on first use
- `docker` of `local` sizes the Linux guest of a Mac and states how Docker is kept running
- `containers` and `daemons` are fields of any environment, and a container or daemon on a machine adds `on`
- A project that needs one daemon and no backend writes that `local` block alone
- `lifetime` is `ephemeral()`, `expiring(time, { renew })`, or `stable()`, and it states when a thing stops existing
- `daemon` as a field holds how a thing is kept running: `start`, `restart`, `ready`, `stop`, `logs`
- `daemon(name, { run, ... })` as a declaration is those same fields with a program to run

### [03.5]-[CATALOG_MEMBER]

A project adds a part the catalog lacks by composing one from containers, in its own language:

```typescript
const search = part('search', {
    container: container('search', { image: '<image>', volumes: { data: '/data' }, daemon: { ready: { http: '/health' } } }),
    share: 'index',
    outputs: (instance) => ({ url: instance.address(7700), key: instance.secret('key') }),
});
```

- This sketch is the least settled of this file: `outputs` breaks rule [05] as drawn, and section 10 holds its question
- Members that ship with the product are written in the engine, with upgrade, backup, and structure logic a composed part lacks

## [04]-[ACT]

Acts take a name and nothing else. Addresses, keys, and users come from state:

| [INDEX] | [COMMAND]                           | [DOES]                                                |
| :-----: | :---------------------------------- | :---------------------------------------------------- |
|  [01]   | `<product> plan [environment]`      | Shows what applying would change, and changes nothing |
|  [02]   | `<product> apply [environment]`     | Makes reality match the definition                    |
|  [03]   | `<product> up`                      | Starts the local environment for a working session    |
|  [04]   | `<product> connect <name>`          | Opens a shell on a machine, or a client on a part     |
|  [05]   | `<product> logs <name>`             | Reads logs of a machine, part, app, or daemon         |
|  [06]   | `<product> run <name> -- <command>` | Runs one command there                                |
|  [07]   | `<product> sandbox <part or image>` | Makes a container outside every environment           |

- Each command is also a call of the SDK (`await sandbox(postgres(), { lifetime: expiring('2d') })`) and a tool an agent can call
- `plan` and `apply` are commands a person can type and delivery never needs: a merge applies, as section 08 draws
- A sandbox is a container with a lifetime and no environment, so it needs no file and no state unit of a backend
- A sandbox is expiring unless its maker states another lifetime
- Where a sandbox runs, where its expiry is kept, and what renews it are questions [13] and [14] of `DESIGN.md` section 15

## [05]-[RUN]

App code reads what its declaration requested, under the names that declaration chose:

```typescript
// apps/portfolio/src/server.ts
import { resources } from '<product>-runtime';
import type { portfolio } from '../backend.ts';

const { db, files, cache } = resources<typeof portfolio>();
```

- Connection values reach a process as environment variables named from each `needs` key (`DB_URL`), which any language reads with no library
- `resources` is a typed reading of those variables, and using it is optional
- The import of a declaration is of its type alone, so no declaring code enters an app

A worker is background work of any program, and it is built from one import. This product's worker is neutral: it serves a backend declared here, a program with no backend, and a vendor's function platform alike:

```typescript
// apps/portfolio/src/work.ts
import { local, queue, run, schedule, worker } from '<product>-runtime';

export const resize = worker('resize', {
    source: queue<Upload>('uploads'),
    handle: async (message) => { await shrink(message.body); },
    retry: { attempts: 5 },
});

export const nightly = worker('nightly', { source: schedule('0 3 * * *'), handle: cleanup });

export const thumbs = worker('thumbs', { source: local<Job>(), handle: draw, concurrency: 4 });

await run(resize, nightly, thumbs);
```

One builder serves every kind of worker. What differs is one field, `source`, which states where work comes from:

| [INDEX] | [SOURCE]   | [WORK_ARRIVES_AS]                           | [NEEDS]                             | [USE]                                 |
| :-----: | :--------- | :------------------------------------------ | :---------------------------------- | :------------------------------------ |
|  [01]   | `queue`    | Messages, each handed to one worker         | A queue share, or an address        | Jobs each handed to one worker        |
|  [02]   | `stream`   | Records of a log, read from a kept position | A stream share, or an address       | Events several readers each see       |
|  [03]   | `schedule` | Times                                       | Nothing, or a store when replicated | Work at fixed times                   |
|  [04]   | `request`  | HTTP requests                               | A port                              | Webhooks and calls from other systems |
|  [05]   | `local`    | Values sent from that same program          | Nothing                             | Work off a request's path, no broker  |

Where a worker runs is a second choice, and handlers never change with it:

| [INDEX] | [RUNS_AS]              | [STARTED_BY]                               | [CODE_THAT_DIFFERS]                                           |
| :-----: | :--------------------- | :----------------------------------------- | :------------------------------------------------------------ |
|  [01]   | Its own process        | `run(...)`, as a process row of an app     | None                                                          |
|  [02]   | Inside another process | `run(...)` beside a server in one program  | None                                                          |
|  [03]   | A vendor's function    | That vendor, per request, message, or time | One export line: `export default cloudflare(resize, nightly)` |

What a consumer never writes, since the library's core holds it once for every language:
- Polling, leases, and acknowledgment of each message, so a crash returns work and success removes it, and a handler can see one message twice
- Retry with backoff, a limit, and a place for work that keeps failing
- Shutdown that finishes work in progress when a process is told to stop
- Limits on how much runs at once, and time limits per handler
- Telemetry: one trace per piece of work, joined to the request that caused it, over OTLP
- Which product serves a queue: `queue('uploads')` reads its connection value, and PostgreSQL, a cache member, or a vendor queue each answer it

How it meets a backend, with neither side knowing the other's logic:
- `queue('uploads')` names a key of `needs`, and the engine sets that connection value for every process of that app
- `queue` is one word on two planes: `queue()` of the SDK requests a share, and `queue('uploads')` of this library reads from it
- That key is text, against rule [02], and question [05] of section 10 holds how a compiler checks it
- A program with no backend passes an address instead (`queue({ address: '<address>' })`), or uses `local` and needs nothing
- Running as a vendor's function is a proposal until proof [14] of `ARCHITECTURE.md` section 09 is run
- `worker` is the same import in each language, bound to one shared core, so behavior is identical in TypeScript, Python, and C#
- Durable multi-step work (each finished step saved) is a further source of this one builder, drawn when its member is chosen

## [06]-[TEST]

```typescript
import { postgres } from '<product>';
import { fixture } from '<product>/test';

await using db = await fixture(postgres({ extensions: ['vector'] }));
```

- A fixture is the same part value an app declares, started from the same image, for the length of one scope
- The engine starts and removes it, so no second container library enters a project
- A killed test process leaves nothing: ephemeral lifetime ends when the engine loses its caller, owed as proof [05] of `ARCHITECTURE.md` section 09

## [07]-[LANGUAGES]

One declaration, three languages, one document. Python:

```python
web = machine("<machine>", hetzner.server(size="<plan>", region="<region>"))
portfolio = app("portfolio", from_=node("./dist"), needs={"db": postgres(extensions=["vector"])})
main = backend("<name>", apps=[portfolio], environments=[environment("production", machines=[web])])
```

C#:

```csharp
#:package <product>@<version>
var web = Machine("<machine>", Hetzner.Server(size: "<plan>", region: "<region>"));
var portfolio = App("portfolio", from: Node("./dist"), needs: new() { ["db"] = Postgres(extensions: ["vector"]) });
var main = Backend("<name>", apps: [portfolio], environments: [Environment("production", machines: [web])]);
```

Document each of them produces, in part:

```json
{
    "backend": "<name>",
    "machines": [{ "id": "machine:<machine>", "form": { "vendor": "hetzner", "size": "<plan>", "region": "<region>" } }],
    "apps": [{ "id": "app:portfolio", "from": { "base": "node", "path": "./dist" },
               "needs": { "db": { "part": "postgres", "extensions": ["vector"] } } }],
    "environments": [{ "id": "environment:production", "machines": ["machine:<machine>"] }]
}
```

- Python writes `from` as `from_`, its convention for a reserved word, and each SDK follows its language's naming in that way alone
- TypeScript hands its backend over as a default export, and question [11] of section 10 holds how Python and C# hand theirs over
- A C# definition is a one-file program, so it names this product's package and version on its first line
- Every SDK is generated from one schema, so a field, a default, or a closed set of words cannot differ between languages
- A project writes its definition in one language, and its apps can be in any

## [08]-[FLOWS]

From a definition to reality:

```mermaid
flowchart LR
    definition["Backend definition"] -->|SDK| document["Document"]
    document --> check["Check against schema"]
    check --> resolve["Resolve: defaults, forms, placement"]
    resolve -->|option a form lacks| refuse["Refused, with part, option, and form named"]
    resolve --> units["State units"]
    units --> plan["Plan: wanted against live"]
    plan --> apply["Apply, in dependency order"]
    apply --> reality["Machines, containers, vendor services"]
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
    E-->>R: Plan posted on that pull request
    W->>R: Merge
    R->>C: Run
    C->>E: apply
    E->>L: Change, unit by unit
    loop On a schedule
        C->>E: plan
        E->>L: Read
        E-->>R: Drift reported, expired things removed
    end
```

Life of one container under each lifetime:

```mermaid
stateDiagram-v2
    [*] --> Running: declared or made
    Running --> Removed: ephemeral, on stop or caller gone
    Running --> Expired: expiring, time passed
    Running --> Running: expiring, renewed by activity
    Expired --> Removed: next sweep
    Running --> Removed: stable, removed by a person
    Removed --> [*]
```

What keeps a declared daemon running, decided by where it is placed:

```mermaid
flowchart LR
    daemon["Daemon fields: start, restart, ready, stop, logs"] --> where{"Placed on"}
    where -->|Mac| launchd["launchd agent, written by engine"]
    where -->|Linux| systemd["systemd unit, written by engine"]
    where -->|a container| docker["Docker restart and health settings"]
    where -->|a cluster| controller["Workload controller"]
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
    E-->>D: Connection values for each app
    D->>D: Run and edit apps with their own tools
    D->>E: Session ends
    E->>K: Remove session parts, keep stable ones
```

## [09]-[CONSUMER_LAYOUT]

Everything of this product inside a consuming repository:

```text
<repository>
├── backend.ts                  # account, machines, environments
├── apps
│   └── <app>
│       ├── backend.ts          # this app: source, needs, processes
│       └── src                 # app code, with the runtime library where wanted
└── .github/workflows/<product>.yml   # generated output, never edited
```

Absent from that repository: a container build file, a Compose file, a service file, hand-written YAML, a shell script that deploys, a per-computer setting, and an adapter for any vendor.

## [10]-[OPEN]

Open in shape, each settled by design before its part is built:

| [INDEX] | [QUESTION]                                                                   | [CHOICES]                                                                                |
| :-----: | :--------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | Form of outputs for a part a consumer composes                               | Named output kinds as data, or a function run by the SDK                                 |
|  [02]   | Where vendors, credentials, state store, and state key are named             | A field of `backend` per vendor value, with secrets from the engine's environment        |
|  [03]   | Whether environments list apps or apps list nothing                          | Every app in every environment, narrowed by `apps`                                       |
|  [04]   | How a deploy learns a worker's schedule or queue                             | Read from the built app, or stated again in its process row                              |
|  [05]   | Typed reading of connection values, and check of a key a source names        | Generated per app, or a generic over its declaration                                     |
|  [06]   | Placement of apps and derived instances over several machines                | A stated rule of the engine, or a field of an environment that pairs each with a machine |
|  [07]   | How an app states a secret or a plain setting it needs                       | A value under `needs`, or a field of its own                                             |
|  [08]   | Where an app declares its database structure                                 | A folder of SQL its request names, or a value built in code                              |
|  [09]   | What makes a build output before a delivery run applies                      | A build command stated in `from`, or a step of a consumer's own workflow                 |
|  [10]   | What writes the delivery workflow file and keeps it current                  | Apply of the account through its code host, or a command a person runs                   |
|  [11]   | How Python and C# hand a backend value to the SDK entry                      | A module-level name the entry reads, or one call that emits the document                 |
|  [12]   | Form of an explicit instance in a language with no callable that has members | `postgres.server(...)` as drawn, or one `instance(...)` builder for every member         |
|  [13]   | What a category takes under `hosting: 'vendor'` when no vendor offers it     | Refused at planning by name, or self-hosted with a plan warning                          |
|  [14]   | Whether an app process states a response cache of its own                    | A member value alone, or a field of a process row                                        |

## [11]-[COVERAGE]

Each owner statement of `ORIGIN.md`, and the sketch that answers it:

| [INDEX] | [OWNER_STATEMENT]                                 | [ANSWERED_BY]                                      |
| :-----: | :------------------------------------------------ | :------------------------------------------------- |
|  [01]   | An app "only needs to just simply lists" its rows | `needs` of section 03.3                            |
|  [02]   | "a filed to set a host", even with 100 defined    | `machines` and `on`, sections 03.1 and 03.2        |
|  [03]   | Self-hosted or hosted "not a per line item thing" | `hosting` with `exceptions`, section 03.2          |
|  [04]   | Cluster or not as "the highest level thing"       | `scheduling`, section 03.2                         |
|  [05]   | "create a container for w/e i want"               | `container` and `sandbox`, sections 03.4 and 04    |
|  [06]   | A daemon made "like a logger", accepted by shapes | `daemon` as declaration and as field, section 03.4 |
|  [07]   | Mac or Linux "just works"                         | `local` with no row, section 03.4                  |
|  [08]   | Remote management "dead simple" for an agent      | Acts by name, section 04                           |
|  [09]   | No "manual deploying, hand syncing"               | Delivery flow, section 08                          |
|  [10]   | Workers uncoupled, with fields to accept a thing  | Neutral `worker` builder, section 05               |
