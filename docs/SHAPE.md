# [SHAPE]

End state of this product as a consuming project sees it: what a consumer writes, where, in which form, and what happens when it runs. `BRIEF.md` states why the product exists, `DESIGN.md` states its model, and `ARCHITECTURE.md` states how this repository builds it. `<name>` stands for a value a writer chooses. Vendor modules in sketches (`digitalocean`, `cloudflare`, `github`, `doppler`, `backblaze`, `tailscale`) stand for whichever vendors a project uses.

## [01]-[PLANES]

A consumer touches this product in four ways. Each has its own surface, runs at its own time, and is carried out by its own part of the product:

| [INDEX] | [PLANE] | [CONSUMER_WRITES]                              | [RUNS_WHEN]           | [CARRIED_OUT_BY]                                 |
| :-----: | :------ | :--------------------------------------------- | :-------------------- | :----------------------------------------------- |
|  [01]   | Declare | One backend definition, built from values      | Plan and apply        | Engine, by reconciliation                        |
|  [02]   | Act     | One command or call naming a thing             | At once               | Engine, as one operation                         |
|  [03]   | Run     | App code: handlers, and reads of its variables | Inside an app process | Its language's own types, and the worker library |
|  [04]   | Test    | One request for a part inside test code        | For one test run      | Engine, with ephemeral lifetime                  |

```mermaid
flowchart LR
    subgraph project["Consuming project"]
        definition["Backend definition"]
        tests["Test code"]
        code["App code"]
    end
    person["Person or agent"]
    declaring["Declaring package"]
    engine["Engine, one binary"]
    worker["Worker library"]
    definition -->|declare| declaring
    declaring -->|one printed document| engine
    tests -->|test, through the session process| engine
    person -->|act, by CLI| engine
    engine --> computer["This computer"]
    engine --> machines["Machines"]
    engine --> vendors["Vendor services"]
    definition -.->|names and types| code
    code -->|run| worker
    engine -.->|environment variables| code
```

## [02]-[RULES]

Rules every surface of this product follows:

| [INDEX] | [RULE]                           | [MEANING]                                                                                                                      |
| :-----: | :------------------------------- | :----------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Declarations are values          | A call returns a value and changes nothing, and one exported value is the backend                                              |
|  [02]   | References are values            | A machine, app, part, or zone is named by passing it, never by repeating its name as text                                      |
|  [03]   | Vendor values come from a vendor | A vendor's module produces each value, and a plan or a region is a known name that completes, or any string its vendor accepts |
|  [04]   | One word per concept             | A concept has one name on every surface, and a closed choice is a closed set of words                                          |
|  [05]   | Declarations are plain data      | No function, class instance, or open handle sits in a declaration                                                              |
|  [06]   | App code stays in the app        | A declaration names an entry of app code, and never holds that code                                                            |
|  [07]   | Declaring is not acting          | Wanted state and immediate acts have separate surfaces                                                                         |
|  [08]   | Bare is valid                    | Identity and source are required, every other field has a default, and a request takes a name only to be shared                |

Rule [05] is what lets one engine serve every language: a declaration in TypeScript, Python, or C# becomes one identical document, and no function or generic of one language carries meaning in it. Rule [02] gives each language's own compiler the check that a named machine exists, where text needed a type trick one language has and others lack. It holds on the run plane: app code reads names its own compiler checks, and never a key as text.

Rule [03] keeps a vendor's catalog out of this product: a plan or a region a vendor adds needs no release, and a name its vendor rejects is refused at planning by that vendor's own answer.

Rule [04] in practice:
- `run` is the call that starts workers, `exec` is the act that runs a command, `entry` is a file of app code, and `command` and `build` are argument lists
- `local` is the environment of this computer, and `memory` is the queue that needs no store
- Daemon is a kind and keep is a value, as section 03.4 draws
- Base is what an app's source names: `node`, `python`, `dotnet`, `rust`, or `files`
- `queue` is one concept on two planes: the declaring package requests one, and the worker library reads from it and sends to it
- One double use of a word is accepted: `machine` is a kind and a value of `scheduling`

## [03]-[DECLARE]

A project holds one backend definition where it starts, as a program holds one logger setup. Everything below is a value passed into it.

### [03.1]-[ROOT]

```typescript
// backend.ts
import { backend, environment, machine } from 'zirbana';
import { cloudflare } from 'zirbana/cloudflare';
import { digitalocean } from 'zirbana/digitalocean';
import { tailscale } from 'zirbana/tailscale';
import { portfolio } from './apps/portfolio/app.ts';

export default backend('<name>', {
    network: tailscale.tailnet(),
    forms: [cloudflare.r2()],
    apps: [portfolio],
    environments: [
        environment('production', {
            zone: cloudflare.zone('<domain>'),
            machines: [machine('web', digitalocean.server({ size: '<plan>', region: '<region>' }))],
        }),
    ],
});
```

- One file states the backend's network and forms and its environments with their machines, and imports each app's own declaration
- `machine` takes a value its vendor's module produces, whose plan (`size`) and region (`region`) each complete from known names and accept any string
- A machine a project already owns takes `ssh({ host, user })` in that place, as section 03.4 draws
- A second machine is one more `machine(...)` line, and a hundred are a hundred lines of one form
- A name a writer chooses is a lowercase letter, then lowercase letters, digits, and inner hyphens, never two in a row, 63 characters at most, since it becomes a host name, a unit name, and a label
- `network` names the tailnet every machine and CI join, which its credential owns, and a backend with machines states it with its first machine, so a second machine adds no row (decision [621])
- `forms` names each category's form in every environment with machines, and an environment's own `forms` states only a form that differs (decision [620])
- A category's form is a value of the environment's `forms`, else of the backend's, else its member's self-hosted form, and no form follows from which vendors a definition names
- A backend with machines states its object storage form in `forms` with its first machine, and that form holds stored state and each environment's first backup target
- The secret store holds secret values, each vendor's credential, the root key of stored state, and the key of an owned machine, as records in the state bucket encrypted by age to each operator's key, or at Doppler where `forms` names `doppler.project()` (decision [622])
- A vendor's credential is held under the variable names its provider reads (`DIGITALOCEAN_TOKEN`, or `B2_APPLICATION_KEY_ID` with `B2_APPLICATION_KEY`), and no field repeats one
- The repository is the one the definition sits in, read from its Git remote, and the registry is derived, so no field names either, and DNS zones are each environment's `zone`
- Each slot's form is recorded at the first apply and printed by that plan, and a later change of one is a move the plan shows
- A backend with `local` alone states neither field: its stored state sits in files under the user's home

### [03.2]-[ENVIRONMENT]

```typescript
environment('staging', {
    zone,
    label: 'staging',
    machines: [web, box],
    scheduling: 'machine',
    backup: backblaze.b2('<bucket>'),
    instances: [instance(postgres, 'main', { major: 19 })],
    place: [place(postgres, { on: box })],
});
```

| [INDEX] | [FIELD]      | [VALUES]                                      | [DEFAULT]                     | [EFFECT]                                                                                              |
| :-----: | :----------- | :-------------------------------------------- | :---------------------------- | :---------------------------------------------------------------------------------------------------- |
|  [01]   | `zone`       | Zone value                                    | None                          | Zone its routes, directory, and mail answer under (decision [627])                                    |
|  [02]   | `label`      | Name                                          | None                          | Prefix of each of its names, so it shares a zone and routes with another environment (decision [625]) |
|  [03]   | `machines`   | Machine values                                | None                          | Capacity this environment can place things on                                                         |
|  [04]   | `scheduling` | `'machine'`, `'cluster'`                      | `'machine'`                   | Docker per machine, or one K3s cluster across those machines                                          |
|  [05]   | `forms`      | Form values                                   | The backend's                 | One category takes that form here, where it differs from the backend's                                |
|  [06]   | `members`    | Member values                                 | Catalog defaults              | A category is served by that member, with its values                                                  |
|  [07]   | `backup`     | Form value of a store                         | None, plan warns              | Where every stateful part of this environment backs up                                                |
|  [08]   | `instances`  | `instance(part, name, {...})`                 | Derived                       | A tuned or second instance, named by its writer                                                       |
|  [09]   | `apps`       | App values                                    | Every app                     | Narrows which apps of this backend run here                                                           |
|  [10]   | `place`      | `place(thing, { on, replicas })` rows         | Derived, recorded             | Where a process, container, daemon, or instance runs, and how many copies (decision [623])            |
|  [11]   | `routes`     | `route(target, {...})` rows                   | Derived                       | Host names and paths that reach a process or a container                                              |
|  [12]   | `settings`   | `set(app, {...})` rows                        | Each app's own                | Values of an app's settings in this environment                                                       |
|  [13]   | `containers` | Container values                              | None                          | Containers of this environment                                                                        |
|  [14]   | `daemons`    | Daemon values                                 | None                          | Programs a host's supervisor runs here                                                                |
|  [15]   | `oncall`     | Destination values (`pagerduty.service(...)`) | None: the repository's issues | Where an alert of severity `page` goes, beside one issue per alert group (decision [586])             |

- Every app of a backend runs in every environment, and `apps` narrows that to a list of at least one
- Instances are derived: a first request for PostgreSQL in an environment creates one shared server there, `main`, and no row states it
- `instances` exists for an instance that needs its own values, and `instance` is one builder for every part
- `instance` names its part by a request builder passed uncalled (`postgres`, `cache`), which the declaring package prints as that builder's word
- Every environment holds its telemetry with no row, and `place(telemetry, { on: <machine> })` places its instance, `telemetry` passed uncalled as `postgres` is (decision [579])
- An explicit instance replaces the derived one for its member in that environment
- Only a second instance of one member states `serves: [...]`, which takes apps or named requests as values
- `major` of an instance is the one place consumer code names a version: it holds or raises the major of a part that stores data, and a hosted form serves it where its vendor serves that major (decision [638])
- A machine is in one environment
- `scheduling` is stated once per environment, never per machine, instance, or app, and separate environments can differ
- Under `'machine'` each machine runs Docker Engine, and an environment places each instance on one machine
- Under `'cluster'` the machines of an environment are the nodes of one K3s cluster, and a scheduler places, restarts, and replaces containers
- App rows are identical under both values of `scheduling`
- Every category with no form in the environment's or the backend's `forms` takes its member's self-hosted form
- `members` names a member other than its category's default, and a member takes its own values there
- A major upgrade of a stateful part in an environment with no `backup` is refused
- Sections 03.5 and 03.6 draw `place`, `routes`, and `settings`

### [03.3]-[APP]

```typescript
// apps/portfolio/app.ts
import { app, bucket, cache, kv, node, postgres, queue, receive, secret, setting, stream } from 'zirbana';

export const uploads = queue('uploads', { retention: '7d' });

export const portfolio = app('portfolio', node('./apps/portfolio'), {
    needs: {
        db: postgres({ extensions: ['vector'], structure: './sql' }),
        files: bucket({ public: true, cors: ['https://<domain>'], expire: '30d', versions: true }),
        cache: cache(), sessions: kv(), events: stream({ retention: '3d' }), jobs: queue(), uploads: receive(uploads),
    },
    settings: { logLevel: setting('info'), stripeKey: secret() },
    processes: {
        web: { entry: ['dist/server.js'], port: 3000 },
        work: { entry: ['dist/work.js'] },
    },
});
```

Apps with more than one PostgreSQL request name, per received queue, the request its handlers commit in:

```typescript
// apps/billing/app.ts: invoices commit in the ledger, imports in the warehouse
const ledger = postgres({ structure: './sql/ledger' });
const warehouse = postgres({ structure: './sql/warehouse' });
export const billing = app('billing', node('./apps/billing'), {
    needs: { ledger, warehouse, invoices: receive(invoices, { database: ledger }), imports: queue({ database: warehouse }) },
});
```

Every source value, one per kind of app:

```typescript
app('portfolio', node('./apps/portfolio'), {...});
app('portfolio', node('./apps/portfolio', { build: ['pnpm', 'run', 'bundle'], cache: ['.cache'], env: { API_URL: apiUrl } }), {...});
app('ingest', python('./apps/ingest'), {...});
app('api', dotnet('./apps/api/Api.csproj'), {...});
app('tiler', rust('./apps/tiler', { bin: 'tiler' }), {...});
app('docs', files('./apps/docs/public'), {...});
app('docs', files('dist', node('./apps/docs')), {...});
app('legacy', image('<registry>/legacy@sha256:<digest>'), {...});
```

- An app's second argument is its source, as a machine's second argument is its capacity
- A path in a source value is read from the repository's root, where the definition sits
- A source names the app's project folder on a named base, never a build output: `node(folder)`, `python(folder)`, `dotnet(project)`, `rust(folder, { bin })`
- The engine builds that folder into an image inside a container, and no build file, ignore file for builds, or build step is written by a consumer
- A build takes the working tree as Git would commit it: tracked files as they sit on disk, and untracked files that no ignore rule matches
- A person builds what they see, committed or not, and a file Git ignores enters no build
- A source value's settings are plain configuration a project states: `build`, `cache`, and `env`
- `build` is an argument list run after the install at the workspace root, and its default is the base's own convention: the package's `build` script, `dotnet publish`, the binary Cargo names
- `cache` lists folders kept between builds, for whatever a project's own build writes there
- `env` maps each variable its build reads to a setting value of that app (`const apiUrl = setting('<url>')`), since a bundler bakes such values into its output
- A secret is refused in a build's `env`, by name: what a bundler bakes in is public
- No install setting exists: an install comes from the lockfile
- The product knows bases and nothing else of a project's build, and a stated `build` is a command it runs and never reads
- `files(folder)` is a folder that needs no build, and `files(folder, base)` serves the named output folder of that base's build
- `image(reference)` names an image by digest for anything the bases cannot build, and no Dockerfile field exists
- `needs` requests a share of a part, or names another app's process by its reference, under a key this app chose, and that key names what app code reads
- `alerts` of an app is a record of `alert(when, { by, severity })` values, each condition `count`, `ratio`, `percentile`, `current`, or `absent` over one of its OpenTelemetry instruments, beside the rules the engine derives (decision [589])
- An unnamed request under `needs` is private to its app, and its id is `<app>.<key>` (`portfolio.db`)
- A named request (`queue('uploads')`) belongs to the backend, and a second app shares it by passing that same value
- One name declared twice with different options fails at check, and a request takes no type argument
- Named queues have one receiver, the app whose `needs` holds `receive(<queue>)`, and every other app naming one sends to it
- Private queues are received by their own app
- `database` on `receive(<queue>, { database })` or a private `queue({ database })` names the PostgreSQL request a queue's work commits in
- `structure` of a `postgres` request names a folder of SQL in that app's folder, which states the wanted structure of its database
- `structure` takes `{ folder, allow }` where a change that loses data is wanted: `allow` lists hazard kinds in the diff tool's own words, as a committed value
- `bucket` takes `public`, `cors`, `expire`, and `versions`, which the engine sets with its own admin rights, and an app's key changes none of them
- `public: true` lets anyone read each object at its address with no key, while listing and writing stay signed
- `cors` lists the origins a browser sends from, `expire` is a time in whole days after which an object is deleted, and `versions: true` keeps each version of an object
- Fields a form cannot honor are refused at planning by name, as `public` and `versions` are under R2
- Streams are logs, each in a database of its own on the environment's PostgreSQL instance, within a share of its volume the engine derives
- `retention` of a `stream` request states how long its entries are kept, 7 days by default, and a worker that falls further behind loses what it did not read
- `kv()` requests key-value data that is kept and never evicted, sessions and locks among it, where a `cache()` key can be evicted at any time
- Each `kv()` request sits on a server of its own that no other request shares, and a write past its limit is refused and never evicts a kept key
- `entry` of a process row is an argument list whose first item is a program or a file of app code inside the built app, and what that code does is section 05 (decision [629])
- A process with no `port` receives the same connection values and no route
- An app names no machine, vendor, port of a part, or credential
- Leaving `processes` out declares one `web` process with no port, and no place row or route can name it
- Processes that a place row or a route names are stated in `processes`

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
import { cloudflare } from 'zirbana/cloudflare';
import { tailscale } from 'zirbana/tailscale';

const box = machine('box', ssh({ host: '<address>', user: '<user>' }));

export default backend('tools', {
    network: tailscale.tailnet(),
    forms: [cloudflare.r2()],
    environments: [environment('home', {
        machines: [box],
        daemons: [daemon('exporter', { command: ['exporter'], binary: file('./bin/exporter'),
                                       keep: { restart: 'always', ready: { http: ':9100/metrics', within: '30s' } } })],
        containers: [container('search', { image: '<image>',
                                           keep: { restart: 'always', ready: { http: ':8080/health' } } })],
    })],
});
```

- `local` is an environment every backend has, its one implied machine is this computer, and no named environment takes the name `local`
- No machine value stands for this computer: a thing declared in `local` runs here
- Docker works on a Mac and on Linux with no `local` row at all: the engine prepares it on first use
- `docker` of `local` sizes the Linux guest of a Mac, and `start: 'login'` states that Docker starts with its user
- An owned machine is `machine(name, ssh({ host, user }))`, and its SSH key comes from the secret store by machine name
- The `user` of `ssh` holds passwordless sudo on that machine
- A daemon is a program that a host's own supervisor runs directly: launchd on a Mac, systemd on Linux
- Daemons are declared in an environment only, `local` or a named one, and `daemon` is an import of the declaring package
- `command` is an argument list, and `binary` states where its program comes from: present on the host, or `file(...)` that the engine uploads
- `keep` states how a continuously running thing is kept: `start`, `restart`, `attempts`, `ready`, `stop`
- A `ready` probe names its port, or leaves it to the `port` of its container or app process
- `keep` is one value for a daemon, a container, and an app process, and an instance whose form is a self-hosted container takes it
- `keep` on a hosted or embedded form of a part is refused
- Under `scheduling: 'cluster'` a container and an app process are workloads, and a `keep` value a workload controller cannot honor is refused by name
- Under `scheduling: 'cluster'` a daemon stays a systemd unit on each node its `place` row names, with every field honored, and one no row places is refused (decision [155])
- `containers` and `daemons` are fields of any environment, and a `place` row lands one on a machine of its environment
- A container states `port` where a route reaches it, and a route to a container with no `port` is refused by name
- `env` of a container maps each variable name its image reads to a value or to an output of a part
- A container of `local` reaches an app run by `exec` at `host.docker.internal`, and on Linux that app binds every address
- A project that needs one daemon and no backend writes that `local` block alone, and its root name is what marks the daemon as its own
- `lifetime` is `ephemeral()`, `expiring(time, { renew })`, or `stable()`, and it states when a container stops existing
- `renew: 'activity'` renews a deadline on an act through the engine or on traffic of the container
- An ephemeral lifetime with a `keep.restart` other than `'never'` is refused, and `ephemeral` and `expiring` are refused under a cluster
- A declared daemon takes no `lifetime`: it ends when its row is removed
- `DESIGN.md` section 08 lists every field of a daemon and of `keep`, and what each becomes under each supervisor

### [03.5]-[PLACEMENT_AND_ROUTES]

```typescript
environment('production', {
    zone,
    machines: [web, box],
    containers: [search],
    place: [place(portfolio.processes.work, { on: box }), place(postgres, { on: box })],
    routes: [route(portfolio.processes.web), route(search, { subdomain: 'search' })],
});
```

The same environment grown to three machines, then to a cluster, with no app row changed:

```typescript
const box = (name: string) => machine(name, digitalocean.server({ size: '<plan>', region: '<region>' }));

environment('production', {
    zone,
    machines: ['one', 'two', 'three'].map(box),
    scheduling: 'cluster',
    place: [place(portfolio.processes.web)],
});
```

- `place(thing, { on, replicas })` is the one placement word, and `thing` is a process, a container, a daemon, an instance value, or a part's builder passed uncalled for its derived instance, `main` for `postgres` (decision [623])
- `on` is a machine, a list of machines, or a hosted form value, and a hard constraint under both values of `scheduling`, a node selector under `'cluster'`
- `replicas` is the total copies of its thing, a stateful instance's being its primary and its standbys
- A row that states neither runs one copy on every machine of its environment, one per node under `'cluster'`, so a machine row adds a copy with no edit, and `on` alone narrows the machines that count
- What no row places, the engine places on a machine whose memory, CPUs, and GPUs hold what it states, and records each placement at the apply that makes it, so a later machine or engine release moves nothing running (decision [630])
- An app names no machine, and the process of a `place` row prints as its app's identity and its name
- Every machine runs the reverse proxy over every replica of each process, so a routed process runs on several machines (decision [635])
- Parts and processes on two machines of one environment reach each other over the backend's tailnet at their container addresses (decisions [632] and [633])
- Under `'cluster'` the servers are derived: the machines of the location holding most machines, three where it holds three or more, else one (decision [637])
- A changed machine or form of a stateful instance is a move the plan derives, shows, and carries out after the merge, and `instance(<part>, <name>, { move })` states another method (decision [624])
- `route(target, { subdomain, path, timeout, zone })` takes a process, a container, or `identity` passed uncalled, never a host name as text alone
- `subdomain` of a route is a label under its environment's `zone`, or under its own `zone` where it names another, the zone's apex when absent, and `path` starts at `/`
- A route is derived for each app with one process holding a port, under its environment's own `zone` (decision [627])
- Every other route is declared: a second zone, a second process with a port, or a container
- `label` of an environment prefixes each of its names, `<label>` or `<label>-<subdomain>`, so two environments share one route list, and one name a zone holds twice is refused (decision [625])
- A path inside one port is app code, and a path that splits one host name across processes is a declared route
- Each route's name takes its zone's edge form: an A and AAAA record per machine with a public address and a certificate the engine orders by DNS-01, or a Cloudflare Tunnel under `cloudflare.zone(name, { proxy: true })` (decision [636])

### [03.6]-[SETTINGS_AND_SECRETS]

```typescript
// apps/portfolio/app.ts
export const portfolio = app('portfolio', node('./apps/portfolio'), {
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
- Secret values sit in the secret store, and under `local` in the invoking environment's `ZIRBANA_<SETTING>`
- Plans refuse a missing secret by name
- Both reach app code as variables beside connection values, as section 05.1 draws
- A setting that `env` of the app's source names reaches its build, at its value in that environment
- Settings and `needs` keys share one namespace of variables, and two names that yield one variable fail at check

### [03.7]-[COMPOSED_PART]

A project adds a part the catalog lacks by composing one from containers, in its own language:

```typescript
const search = part('search', {
    container: container('search', { image: '<image>', volumes: { data: '/data' }, keep: { ready: { http: ':8080/health' } } }),
    share: 'index',
});
```

- Composed parts are outside the first build
- A composed part states its outputs as named output kinds, as data
- Members the product includes are written in the engine, with upgrade, backup, and structure logic a composed part lacks

## [04]-[ACT]

Acts take a name and nothing else. Addresses, keys, and users come from state:

| [INDEX] | [COMMAND]                          | [DOES]                                                                                           |
| :-----: | :--------------------------------- | :----------------------------------------------------------------------------------------------- |
|  [01]   | `zirbana plan [environment]`       | Shows what applying would change, and changes nothing                                            |
|  [02]   | `zirbana apply [environment]`      | Makes reality match the definition                                                               |
|  [03]   | `zirbana up`                       | Starts the local environment for a working session                                               |
|  [04]   | `zirbana emit`                     | Prints the document a definition produces                                                        |
|  [05]   | `zirbana generate`                 | Writes the workflow file                                                                         |
|  [06]   | `zirbana connect <name>`           | Opens a shell on a machine, a client on a part, or the dashboards under `connect telemetry`      |
|  [07]   | `zirbana logs <name>`              | Reads logs of a machine, part, app, or daemon through the observation interface (decision [591]) |
|  [08]   | `zirbana exec <name> -- <command>` | Runs one command there, or on this computer with an app's values set                             |
|  [09]   | `zirbana sandbox <part or image>`  | Makes a container outside every environment                                                      |
|  [10]   | `zirbana unlock <unit>`            | Removes a crashed run's lock on that unit's stored state, naming its holder (decision [658])     |

- `plan`, `apply`, `up`, `emit`, `generate`, `exec`, `logs`, and `connect` start from the definition: the engine runs it, reads its document, and keeps no copy between commands
- `sandbox` and a bare `fixture(postgres())` need no definition
- Each command that starts from the definition writes the file each app reads, which Git ignores
- `plan` and `apply` take `local` where no environment is named, and `apply` takes `--parallel <n>` as the count of changes it makes at once, the computer's processors where unstated
- Every command logs warnings to standard error, `-v` adds information, `-vv` debugging, `-q` silences it, and `ZIRBANA_LOG` holds filter directives that replace that level
- `zirbana exec <app> -- <command>` runs a command on this computer with that app's connection values and settings set, and no `.env` file is written
- `exec` starts the parts its app needs for the command's life where no `up` holds them
- `exec` holds its command's output on two raw pseudo-terminals and exports each line as a log record (decision [594])
- `up` starts the parts the apps need and runs no app: a person runs each app through `exec` with its own command, and images are built at apply
- `up` and `exec` start the telemetry of `local` beside the parts, Grafana apart until `connect telemetry` (decision [593])
- Two processes that state one `port` are refused under `up`, since each runs on this computer
- `plan` and `apply` state the revision and each uncommitted and untracked file that enters a build, with its size ("HEAD <rev> and 3 changed files", listed)
- Nothing is refused for being uncommitted or for its size, and nothing is left out in silence
- `plan` states for each app what rebuilds it: a change in its own paths, or any change where it states `build`
- Each command is a call of the declaring package (`await sandbox(postgres(), { lifetime: expiring('2d') })`) and a tool an agent can call
- `plan` and `apply` are commands a person can type and delivery never needs: a merge applies, as section 08 draws
- A sandbox is an application container with a lifetime and no environment, and it needs no file and no state unit of a backend
- A sandbox is expiring unless its maker states another lifetime
- A sandbox runs on this computer unless `on` names a machine
- A sandbox on a machine is reached through `connect`, which holds a forward while it runs

## [05]-[RUN]

App code touches this product through typed names of its variables, and through a library it imports only where it has background work.

### [05.1]-[VARIABLES]

```typescript
// apps/portfolio/src/server.ts
import postgres from 'postgres';
import { S3Client } from '@aws-sdk/client-s3';
import { resources } from './zirbana/resources.ts';

const { db, files } = resources();
await using sql = postgres(db.poolUrl);
const { endpoint, region, forcePathStyle, requestChecksumCalculation } = files;
const s3 = new S3Client({ endpoint, region, forcePathStyle, requestChecksumCalculation, credentials: files });
db.port;                   // number
db.poolURL;                // compile error
```

- Connection values reach a process as environment variables, one per output of a member: `ZIRBANA_<KEY>_<PROPERTY>` (`ZIRBANA_DB_URL`, `ZIRBANA_DB_HOST`, `ZIRBANA_FILES_BUCKET`)
- A setting reaches it as `ZIRBANA_<SETTING>` (`ZIRBANA_LOG_LEVEL`)
- A key or a setting name is written in upper case with an underscore at each word boundary (`logLevel` is `LOG_LEVEL`)
- The prefix keeps every name clear of `PATH`, `HOME`, and an app's own variables
- Every process also receives OpenTelemetry's own variables under their standard names, which the engine sets (decision [580])
- Each category has one fixed list of properties that every member of it emits
- `postgres` requests give `HOST`, `PORT`, `USER`, `PASSWORD`, `DATABASE`, `URL`, and a pooled `POOL_URL`
- `bucket` requests give `ENDPOINT`, `REGION`, `BUCKET`, `ACCESS_KEY_ID`, and `SECRET_ACCESS_KEY`
- Another app's process under a `needs` key gives `HOST` and `PORT`, and no `URL`
- Any language reads those variables with no library, and each app's file types them from what its declaration requested
- App bases give their language: `node`, `python`, `dotnet`, `rust`
- Each command that starts from the definition writes one file per app, in its language, into a folder `zirbana` of the app, `backend` for Rust, which holds a `.gitignore` of `*`
- Each file exports `resources()`, read at its call, one record per category its app requests, a `Resources` holding each `needs` key and setting, and `fixtures`, each key's declared part value
- Keys whose names any language's file reserves are refused at check for every app in any language, so no file marks or renames a key (decision [500])
- Records hold values alone, and app code builds each client it chooses from them, owns it, and closes it
- `resources()` fails once, naming every variable missing or malformed
- Records printed or logged show no password, URL, key, or secret, and app code reads each as plain text
- Cache records hold their key prefix, which app code passes to its client or writes before each key
- Bucket records hold path-style addressing where their language's client needs it, and TypeScript's the checksum setting of a presigned upload
- TypeScript apps import `zirbana/resources.ts` from the folder their `tsconfig.json` names as `rootDir`, or from their own folder where it names none
- C# apps compile `zirbana/Zirbana.g.cs` beside their `dotnet` source's project file through the SDK's default glob, with no package of this product, its `public` types in the app's root namespace, which the file's own `global using` brings into every file of the app
- .NET configuration reads each name as one flat key (`builder.Configuration["ZIRBANA_DB_URL"]`), since only `__` forms a section
- C# app code reads `Resources.Load(builder.Configuration)` in a host and `Resources.Load()` elsewhere
- C# records give the connection strings Npgsql and both Valkey clients read
- Rust apps declare `#[rustfmt::skip] mod backend;` in their binary's root, over `backend/mod.rs` beside it, leaving `zirbana` to the fixtures' crate
- Rust apps with a library declare `#[rustfmt::skip] pub mod backend;` in the library's root instead, which their integration tests reach
- `backend/mod.rs` opens with an `allow(dead_code)` and its `reason` and documents every item, passing `-D warnings` and `missing_docs`
- Rust apps whose package, a dependency, or a module of their own is named `backend` are refused by name
- Python apps import `<package>.zirbana`, a folder inside the package their `pyproject.toml` names, under `src/` or at their folder's root
- Names the declaration lacks, another app's or a misspelling, are refused at their access in any program, and no builder holds a type parameter for them
- Each app's file is written from the document alone, so an app in another language than its definition reads it the same way
- Each file is stale from an edit of its app's declaration until the next command
- Clones before their first command lack each file, and every import of one fails until a command runs
- No project commits a file of these, and no stale check of one runs in CI
- Image builds take each app's file from the engine
- Generated code holds names alone, reads environment variables, imports no package of this product or of a store's client, and returns plain data

### [05.2]-[WORKER]

A worker is background work of any program, and it is built from one import. The worker library is for self-hosted backends and for general worker creation in any program, and running a worker as a vendor's function is outside the first spec. This product's worker is neutral: it serves a backend declared here and a program with no backend alike:

```typescript
// apps/portfolio/src/work.ts
import { memory, queue, run, schedule, stream, worker } from '@zirbana/worker';
import { resources } from './zirbana/resources.ts';

const r = resources();
const uploads = queue<Upload>(r.uploads);
const jobs = queue<Job>(r.jobs);
const drafts = memory<Draft>();

const resize = worker('resize', { source: uploads, handle: shrink, timeout: '2m',
                                  retry: { attempts: 5, cap: '5m' } });
const audit = worker('audit', { source: stream<Event>(r.events, { from: 'start' }), handle: record });
const nightly = worker('nightly', { source: schedule('0 3 * * *', { into: jobs }), handle: cleanup });
const thumbs = worker('thumbs', { source: drafts, handle: draw, concurrency: 4 });

await run(resize, audit, nightly, thumbs);
```

Sending work is part of that library, from any process:

```typescript
// apps/portfolio/src/server.ts
import { queue, send } from '@zirbana/worker';
import { resources } from './zirbana/resources.ts';

const uploads = queue<Upload>(resources().uploads);
await send(uploads, { id: '<id>' }, { key: '<id>', delay: '10s' });
```

Fields of a worker:

| [INDEX] | [FIELD]       | [STATES]                                                                                                 |
| :-----: | :------------ | :------------------------------------------------------------------------------------------------------- |
|  [01]   | `source`      | Where work comes from                                                                                    |
|  [02]   | `handle`      | The function that does one piece of work, given that work and a context of its id, delivery, and attempt |
|  [03]   | `concurrency` | How many pieces run at once                                                                              |
|  [04]   | `timeout`     | Time one piece can take, ended through each language's own cancellation                                  |
|  [05]   | `retry`       | `attempts` and `cap` of a delay, work past its attempts kept dead for its queue's `retention`            |
|  [06]   | Hooks         | Functions called around each piece of work                                                               |

- The worker library is its own package: `@zirbana/worker` on npm, `zirbana-worker` on PyPI and crates.io, `Zirbana.Worker` on NuGet
- It depends on nothing else of this product, and its link to a backend is plain data
- Links of a queue or a stream are `{ store, url, name }`, read from their variables or from generated code, and `store` is `postgres`
- `url` of a queue names its home for its receiver and for a sender with no PostgreSQL request, and the sender's own database for any other
- `queue` takes that value, and `queue({ store: 'postgres', url: '<address>', name: 'uploads' })` states it in a program with no backend
- A queue's SQL is installed by the engine in a backend, and by the library's own `install` call in a program with no backend
- A payload type is stated where each language wraps a queue, with JSON on the wire, and no schema crosses languages
- `send` takes a dedup key (`key`) and a `delay`, and `retention` of a queue request states how long finished and dead work is kept, 7 days by default
- Sending is `zirbana.send`, one SQL function of this product's own, so a process can send without the library, inside its own transaction
- `key` of a send merges it into the waiting job that holds that key, at the queue's home
- `timeout` is cooperative: it reaches a handler as its language's own cancellation, lease renewal stops when it passes, and the old handler can still be running
- A handler completes its work, asks for a retry after a delay, or fails it without retry
- Planned and undrawn: priority, bulk send, redrive of dead work, and a cron time zone with catch-up

### [05.3]-[SOURCES]

One builder serves every kind of worker. What differs is one field, `source`:

| [INDEX] | [SOURCE]   | [WORK_ARRIVES_AS]                                       | [NEEDS]                                     | [PROMISES]                                                                                    |
| :-----: | :--------- | :------------------------------------------------------ | :------------------------------------------ | :-------------------------------------------------------------------------------------------- |
|  [01]   | `queue`    | Messages, each handed to one worker                     | A queue share, an address, or `memory()`    | At least once, no ordering, a lease renewed while a handler runs, a dead place after attempts |
|  [02]   | `stream`   | Records of a log, in batches, read from a kept position | A stream share, or an address               | Replay from a position, and order for the one reader its lease allows                         |
|  [03]   | `schedule` | Times, each one a message of the queue it names         | A cron expression and that queue, as `into` | Each time slot enqueued once, however many copies run                                         |

- `memory()` returns a queue with no store: the same fields and promises with no durability, for tests and for a program with no backend
- One worker reads one queue in one program, a second worker on that queue is refused by name, and so is a worker over a queue another app receives
- `schedule(cron, { into })` enqueues into a queue that belongs to its worker alone, deduplicated per time slot by the store
- A cron expression is read in UTC
- A schedule over a `memory()` queue fires inside one process alone, and its promise says so
- A stream worker's group is its app and its name, and its position and its lease sit in rows of the stream's database, the lease allowing one reader
- `from` of a stream states where a new worker name begins reading: `'start'` or `'end'`
- `concurrency` above one on a `stream` source is refused
- Under replicas a `queue` lease is per message, a schedule slot is enqueued once, and all but one replica of a stream worker idle on its lease
- Those rules make a worker correct under replicas with no knowledge of replicas, on a machine and in a cluster alike
- An option a member cannot honor is refused by name
- A webhook is a route of the app's own server that calls `send`, and no source listens for HTTP
- Durable multi-step work enters the first build as `ctx.step`, `ctx.sleep`, `ctx.wait`, and `ctx.key` of a handler's context, each finished step saved
- `zirbana.step` saves a step in app SQL, and `emit` wakes a waiting run as `send` enqueues
- `ctx.wait(name, { timeout })` takes its `timeout` in every language, and a sleep or a wait that suspends its run ends its handler with no completion (decision [640])

Where a worker runs is a second choice, and handlers never change with it:

| [INDEX] | [RUNS_AS]                          | [STARTED_BY]                                          | [KEPT_BY]                                                       |
| :-----: | :--------------------------------- | :---------------------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | Its own process                    | `run(...)`, as a process row of an app                | Docker, as a container with `keep`, or a cluster, as a workload |
|  [02]   | Inside another process             | `run(...)` beside a server in one program             | Whatever keeps that process                                     |
|  [03]   | A program on a host with no Docker | `run(...)`, in the program a daemon's `command` names | launchd or systemd                                              |

What a consumer never writes, since the library's core holds it once for every language:
- Polling, leases, and acknowledgment of each message: a crash returns work and success removes it, and a handler can see one message twice
- Retry with backoff, a limit, and a place for work that keeps failing
- Shutdown in two phases that finishes work in progress within a grace period when a process is told to stop
- Limits on how much runs at once, and time limits per handler
- Trace context: each message holds `traceparent`, and each language's layer opens its span through that language's own OpenTelemetry API
- Which product serves a queue or a stream: PostgreSQL on a machine or at a vendor answers one value
- Transfer between databases and retention, which the mover runs, a derived process of the environment

How it meets a backend, with neither side knowing the other's logic:
- A process row states that a process exists, and nothing of a worker's schedule, queue, or stream reaches a deploy
- A worker process is long-running, and its sources run inside it
- `worker` is the same import in each language, bound to one shared core, and behavior is identical in TypeScript, Python, C#, and Rust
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
import { fixtures } from './zirbana/resources.ts';

await using db = await fixture(fixtures.db);
await using own = await fixture(fixtures.db, { instance: 'own' });
```

C#, in a test project that references the app's project:

```csharp
namespace Api.Tests;

[TestClass]
public sealed class DbTests
{
    [TestMethod]
    public async Task HoldsVectors()
    {
        await using var db = await Fixture(Fixtures.Db);
        await using var host = new WebApplicationFactory<Program>().WithWebHostBuilder(b => { foreach (var (name, value) in db) b.UseSetting(name, value); });
    }
}
```

- A fixture is the same part value an app declares, started from the same image, for the length of one scope
- The engine starts and removes it, and no second container library enters a project
- Fixtures by key are the declared part value, plain data: `fixtures.<key>` of the app's file, in every language
- C# tests sit in `namespace <App>.Tests;` and read `Fixtures` of their app's file with no `using`
- Fixtures answer values a test passes where app code passes a record
- Fixture values fit a TypeScript interface, build Python's record class, reach a C# host through `UseSetting`, and build a Rust record through `read`
- `fixture` and the engine that starts it arrive with `zirbana` as a development dependency, in every language
- A `postgres` fixture is by default a fresh database per test on one server per test run, made from a template
- `instance: 'own'` gives a test a container of its own for that scope, for a test that stops a server or cuts its network
- One detached engine process per user owns cleanup: each test run holds a connection to it, and it removes a run's fixtures after the last connection closes
- A killed test process leaves nothing, since that process sits outside the test's process tree

## [07]-[LANGUAGES]

A project writes its definition in one language, and its apps can be in any.

Each language integration is thin:
- The declaring package is a small hand-written kernel and generated plain-data builders
- App code reads environment variables, with names typed in its own language
- The worker binding is the one place with per-language code: calling handlers, limiting concurrency, and cancelling, in that language's own way
- That binding sits over a core that holds polling, retry, and leases

### [07.1]-[DECLARING]

One declaration, three languages, one document. Declaring is built for TypeScript first, and Python and C# take this form:

```python
web = machine("web", digitalocean.server(size="<plan>", region="<region>"))
portfolio = app("portfolio", node("./apps/portfolio"), needs={"db": postgres(extensions=["vector"])})
site = backend("<name>", apps=[portfolio], environments=[environment("production", machines=[web])])
```

```csharp
#:package Zirbana@<version>
var web = Machine("web", Digitalocean.Server(size: "<plan>", region: "<region>"));
var portfolio = App("portfolio", Node("./apps/portfolio"), needs: new() { ["db"] = Postgres(extensions: ["vector"]) });
Emit(Backend("<name>", apps: [portfolio], environments: [Environment("production", machines: [web])]));
```

Document each of them produces, in part:

```json
{
    "schema": "<version>",
    "backend": "<name>",
    "apps": [{ "id": "app:portfolio", "source": { "node": { "folder": "./apps/portfolio" } },
               "needs": { "db": { "postgres": { "extensions": ["vector"] } } } }],
    "environments": [{ "id": "environment:production",
                       "machines": [{ "id": "machine:web", "capacity": { "digitalocean.server": { "size": "<plan>", "region": "<region>" } } }] }]
}
```

- A definition is a module whose backend value its declaring package's runner writes as one document, and that is the whole contract of a language
- The engine starts the declaring package's runner on that file and reads what it writes: Node on `backend.ts`, whose default export is the backend, and `python3` on `backend.py`, whose backend is the one module-level value `backend(...)` returned
- A Python definition calls no `emit`, and a C# definition prints its own document through one `Emit` call
- A C# definition is a one-file program, and it names this product's package and version on its first line and enters no app's project file
- `Zirbana` brings its static usings, so a one-file definition calls `Machine`, `App`, and `Emit` with no `using` line
- A command reaches the engine through each language's own runner: `npx zirbana plan`, `uv run zirbana plan`, `dotnet backend.cs plan`
- Each declaring package follows its language's naming, and no field needs a reserved word
- Every builder of every declaring package is generated from one set of types, and a field, a default, or a closed set of words cannot differ between languages
- An option that only some forms support says so in its builder's doc comment, and a plan refuses it by name under a form that lacks it
- A document holds the version of its schema, the release that printed it, and the engine refuses any release but its own
- A refused document names the path of the field at fault
- Every refusal also names the file and line of the writer's TypeScript or Python source that wrote its value
- Rust declaring comes fourth, after these three

### [07.2]-[APP_CODE]

Typed variables and the worker library exist in every app language from the first build, and TypeScript reads them as section 05.1 draws. Python:

```python
import asyncio
from zirbana_worker import queue, run, send, worker
from ingest.zirbana import resources

r = resources()
uploads = queue(r.uploads, Upload)
resize = worker("resize", source=uploads, handle=shrink, timeout="2m", retry={"attempts": 5})

async def main():
    await send(uploads, Upload(id="<id>"), key="<id>", delay="10s")
    await run(resize)

asyncio.run(main())
```

C#:

```csharp
using static Zirbana.Worker.Workers;
var r = Resources.Load();
var uploads = Queue<Upload>(r.Uploads);
var resize = Worker("resize", source: uploads, handle: Shrink, timeout: "2m", retry: new(attempts: 5));
await Send(uploads, new Upload("<id>"), key: "<id>", delay: "10s");
await Run(resize);
```

- Apps of every language read the same names from the file the engine writes from the document
- Python app code imports `<package>.zirbana`, an app with no package naming its project, since a relative import runs inside a package alone
- Rust programs use the worker crate directly, with no binding between it and the core, on a stable toolchain, since the crate enables no feature gate

## [08]-[FLOWS]

From a definition to reality:

```mermaid
flowchart LR
    definition["Backend definition"] -->|run by the engine, prints| document["Document"]
    document --> check["Check against schema"]
    check --> files["File of each app, which Git ignores"]
    check --> resolve["Resolve: defaults, forms, placement"]
    resolve -->|option a form lacks| refuse["Refused, with part, option, and form named"]
    resolve --> units["State units"]
    units --> plan["Plan: wanted against live"]
    plan --> apply["Apply, in dependency order"]
    apply -->|build each changed app| images["Images, in a registry by digest"]
    apply --> reality["Machines, clusters, containers, vendor services"]
    images --> reality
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
    E-->>R: Plan posted on that pull request, stale workflow file refused
    W->>R: Merge
    R->>C: Run
    C->>E: apply
    E->>L: Build, then change, unit by unit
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
    Running --> Removed: ephemeral, on stop or last connection closed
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
    what -->|daemon on Linux, a cluster node included| systemd["systemd unit, written by engine"]
    what -->|container, app process, part, on a machine| docker["Docker restart, health, and stop settings"]
    what -->|container, app process, part, in a cluster| controller["Deployment or StatefulSet: probes and grace period"]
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
    E-->>D: File written for each app
    D->>E: exec, naming an app and a command
    E-->>D: Command runs with that app's connection values set
    D->>E: Session ends
    E->>K: Remove session containers, keep their volumes
```

## [09]-[CONSUMER_LAYOUT]

Everything of this product inside a consuming repository:

```text
<repository>
├── backend.ts                        # network, forms, environments
├── <manifest>                        # zirbana as a development dependency
├── apps
│   └── <app>
│       ├── app.ts                    # this app: source, needs, settings, processes
│       ├── <manifest>                # worker package, only where this app receives or sends work
│       ├── sql                       # wanted structure of this app's database, where it has one
│       └── src                       # app code
└── .github/workflows
    ├── zirbana.yml                   # generated workflow, never edited
    └── actions.lock                  # lockfile of that workflow's actions
```

Absent from that repository: a container build file, an ignore file for builds, a Compose file, a service file, hand-written YAML, a shell script that deploys, a `.env` file, a per-computer setting, an adapter for any vendor, a collector file, dashboard JSON, alert rules, and a probe list.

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
[dev-dependencies]
zirbana = "<version>"
```

C#, in an app's project file and in its test project:

```xml
<!-- <app>.csproj -->
<PackageReference Include="Zirbana.Worker" Version="<version>" />

<!-- <app>.Tests.csproj -->
<PackageReference Include="Zirbana" Version="<version>" PrivateAssets="all" />
```

- `zirbana` holds declaring, test fixtures (`zirbana/test`), the CLI, and the engine, and it is a development dependency
- The worker package is a production dependency only of an app that receives or sends work
- Apps with no workers add no production dependency, and the project file of such a C# app names nothing of this product
- No generated file of app code is committed: the engine writes each into a folder that ignores itself
- The engine arrives inside `zirbana` in every language, and no install script runs
- On npm it is a per-platform package beneath `zirbana`, run as `npx zirbana`
- On PyPI it is the binary inside one platform wheel, run as `uv run zirbana`
- On NuGet `Zirbana` is one library package that holds the engine, a C# definition runs as `dotnet backend.cs plan`, and no .NET tool is installed
- On crates.io `zirbana` depends by target on a crate per platform holding the engine, and a Rust test finds the engine on `PATH` until those publish
- A C# definition names `Zirbana` on its own first line, and a C# test project adds it with `PrivateAssets="all"`
- Precedent: Prisma, Drizzle, and Trigger.dev place a tool package in development dependencies and a library package in production dependencies of one manifest, Dagster does so in a Python `dev` group, and Temporal names its packages by role, as `research/packaging-and-workers.md` records
- The workflow file is one GitHub Actions file that plans on a pull request and applies on a merge, in YAML because GitHub accepts no other form
- `generate` writes the workflow file, and the plan run of delivery fails when it is stale
- `actions.lock` is the workflow lockfile of GitHub Actions, and `generate` writes it from the catalog's pin of each action's commit and ids (decision [645])

## [10]-[COVERAGE]

Each owner statement of `ORIGIN.md`, and the sketch that answers it:

| [INDEX] | [OWNER_STATEMENT]                                                | [ANSWERED_BY]                                              |
| :-----: | :--------------------------------------------------------------- | :--------------------------------------------------------- |
|  [01]   | An app "only needs to just simply lists" its rows                | `needs` of section 03.3                                    |
|  [02]   | "a filed to set a host", even with 100 defined                   | `machines` and `place`, sections 03.2 and 03.5             |
|  [03]   | Self-hosted or hosted "not a per line item thing"                | `forms` of the backend, section 03.1                       |
|  [04]   | Cluster or not as "the highest level thing"                      | `scheduling`, section 03.2                                 |
|  [05]   | "create a container for w/e i want"                              | `container` and `sandbox`, sections 03.4 and 04            |
|  [06]   | A daemon made "like a logger", accepted by shapes                | `daemon` as an import, and `keep` as a field, section 03.4 |
|  [07]   | Mac or Linux "just works"                                        | `local` with no row, section 03.4                          |
|  [08]   | Remote management "dead simple" for an agent                     | Acts by name, section 04                                   |
|  [09]   | No "manual deploying, hand syncing"                              | Delivery flow, section 08                                  |
|  [10]   | Workers uncoupled, with fields to accept a thing                 | Neutral `worker` builder, section 05                       |
|  [11]   | Best members of a category, "so that we can set those as choice" | Catalog defaults and `members`, section 03.2               |
