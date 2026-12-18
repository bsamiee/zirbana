# [SHAPE]

What a consuming project writes, runs, and receives. `<name>` stands for a value a writer chooses, and vendor modules in sketches (`digitalocean`, `cloudflare`, `backblaze`, `doppler`, `tailscale`) stand for whichever vendors a project uses.

## [01]-[PLANES]

Consumers meet this product in four ways, each at its own time:

| [INDEX] | [PLANE] | [CONSUMER_WRITES]                              | [RUNS_WHEN]             |
| :-----: | :------ | :--------------------------------------------- | :---------------------- |
|  [01]   | Declare | One backend definition, built from values      | Plan and apply          |
|  [02]   | Act     | One command or call naming a thing             | At once                 |
|  [03]   | Run     | App code: handlers, and reads of its variables | Inside an app process   |
|  [04]   | Test    | One request for a part inside test code        | For one block of a test |

```mermaid
flowchart LR
    subgraph project["Consuming project"]
        definition["Backend definition"]
        tests["Test code"]
        code["App code"]
    end
    person["Person or agent"]
    engine["Engine"]
    worker["Worker library"]
    definition -->|declare| engine
    tests -->|fixture| engine
    person -->|act| engine
    engine --> computer["This computer"]
    engine --> machines["Machines"]
    engine --> vendors["Vendor services"]
    engine -.->|app file and variables| code
    code -->|run| worker
```

## [02]-[RULES]

Rules every declaring package, command, and app file follows:

| [INDEX] | [RULE]                           | [MEANING]                                                                                            |
| :-----: | :------------------------------- | :--------------------------------------------------------------------------------------------------- |
|  [01]   | Declarations are values          | Calls return values and change nothing, and one exported value is the backend                        |
|  [02]   | References are values            | Machines, apps, processes, parts, and zones are passed as values, never named as text                |
|  [03]   | Vendor values come from a vendor | Vendor modules produce each value, and a plan or region completes from known names or text           |
|  [04]   | One word per concept             | Each concept has one name everywhere, and a closed choice is a closed set of words                   |
|  [05]   | Declarations are plain data      | No function, class instance, or open handle sits in a declaration                                    |
|  [06]   | App code stays in the app        | Declarations name an entry of app code and never hold that code                                      |
|  [07]   | Declaring is not acting          | Wanted state and immediate acts take separate calls                                                  |
|  [08]   | Bare is valid                    | Identity and source are required, other fields default, and a request takes a name only to be shared |

- Declarations in TypeScript, Python, C#, and Rust print one identical document, since no function or generic of one language carries meaning in it
- Each language's compiler checks that a named machine, app, or process exists, and app code reads names its compiler checks, never a key as text
- References hold their target's identity apart from its construction, so apps can name each other's process
- Check refuses a reference that meets no compatible target
- Known names type as their words or any text (`'nyc1' | (string & {})`, `Literal['nyc1'] | str`, text in C# and Rust)
- Vendors refuse a name at planning, and the engine holds each as written
- Vendors adding a plan or a region need no release of this product
- `run` starts workers, `exec` runs a command, `entry` is a file of app code, and `command` and `build` are argument lists
- `local` is the environment of this computer, and `memory()` is the queue that needs no store
- Daemon is a kind and `keep` is a value
- Base is what an app's source names: `node`, `python`, `dotnet`, `rust`, or `files`
- `queue` is one concept: declaring requests one, and the worker library reads from it and sends to it
- `machine` is a kind and a value of `scheduling`, the one word with a double use
- Durations are text above zero in whole microseconds (`'2d'`, `'1h 30m'`, `'PT30S'`), a day 24 hours, and a month, a year, or a part of a microsecond is refused

## [03]-[DECLARE]

Projects hold one backend definition where they start, as a program holds one logger setup, and everything below is a value passed into it.

### [03.1]-[BACKEND]

```typescript
// backend.ts
import { backend, environment, machine } from 'zirbana';
import { cloudflare } from 'zirbana/cloudflare';
import { digitalocean } from 'zirbana/digitalocean';
import { tailscale } from 'zirbana/tailscale';
import { portfolio } from './apps/portfolio/app.ts';

export default backend('<name>', {
    displayName: '<display name>',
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

Fields of `backend(name, {...})`:

| [INDEX] | [FIELD]        | [VALUES]                                 | [DEFAULT]   | [EFFECT]                                                     |
| :-----: | :------------- | :--------------------------------------- | :---------- | :----------------------------------------------------------- |
|  [01]   | `network`      | `tailscale.tailnet()`                    | None        | Private network every machine and CI join                    |
|  [02]   | `forms`        | Form values                              | Self-hosted | Form of each category and slot in environments with machines |
|  [03]   | `apps`         | App values                               | None        | Apps of the backend, each running in every environment       |
|  [04]   | `environments` | Environment values                       | None        | Environments beside `local`                                  |
|  [05]   | `local`        | `{ docker, containers, daemons, pools }` | Empty       | What runs on this computer                                   |
|  [06]   | `displayName`  | Text                                     | Zone's name | Name each recipient of its mail and passkey holder sees      |
|  [07]   | `timeout`      | Duration                                 | Invoker's   | How long one run of a command from the definition can take   |

Names:
- Names a writer chooses open with a lowercase letter, then lowercase letters, digits, and inner hyphens, never doubled, 63 characters at most
- Each name becomes a host name, a unit name, and a label, and an app named `pg` is refused
- Machines and environments are unique in their backend, and instances, containers, and daemons in their environment, `local` counting as one
- Zones are a domain of lowercase labels, 63 characters each and 253 in all, and a domain stated by more than one zone value is refused
- `displayName` holds 1 to 78 characters with no control character, `<`, `>`, or `:`, and no address outside its environment's mail domain

Machines:
- `machine(name, capacity)` takes a value its vendor's module produces, and a second machine is one more line of that form
- `digitalocean.server({ size, region })` takes a required plan and an optional region, each a known name or any text
- Machine vendor modules are the machine vendors of the capability matrix, `digitalocean`, `aws`, `azure`, `google`, and `incus`, each `zirbana/<vendor>` with one builder `server`
- GPU machines are a GPU size of their vendor, each size's GPU count and model data of its module
- Machines a project owns take `ssh({ host, user, country })` in that place, as does a machine of a vendor with no module
- `host` of `ssh` is an IP address or a host name, and `user` defaults to `root` and holds passwordless sudo
- `country` of `ssh` is the ISO 3166-1 alpha-2 code of where the machine sits, its location, and an owned machine with none holds no location

Forms and slots:
- `network` names the tailnet its credential owns, and a backend with machines states it with its first machine
- `forms` lists one form per category or slot:
  - `cloudflare.r2()`, `aws.s3()`, `google.storage()`, or `azure.blob()` for object storage
  - `doppler.project()` for the secret store
  - `neon.postgres()` or `google.postgres()` for relational databases
  - `aiven.cache()` for the cache, and `azure.redis()` for kept key-value
  - `resend.mail()` for delivering mail
  - `telnyx.sms()` for sending texts
  - `mender.hosted()` for over-the-air updates
  - `grafana.cloud()` for telemetry
- Edge forms in `forms` are `cloudflare.tunnel()`, and `bunny.cdn()` or `fastly.cdn()` in front of self-hosted hosts
- Categories take their form from the environment's `forms`, else the backend's, else their member's self-hosted form
- Request builders passed uncalled in an environment's `forms` (`bucket`) state their category self-hosted there, over a hosted form of the backend's
- Naming a vendor elsewhere in a definition chooses no form
- Backends with machines state their object storage form with the first machine, and it holds stored state and each environment's first backup
- Repository is the one the definition sits in, read from its Git remote, the registry is derived, and DNS zones are each environment's `zone`
- `zone` is `cloudflare.zone`, `aws.zone`, `google.zone`, `azure.zone`, or `digitalocean.zone`, found at its vendor or created there, never deleted
- Each slot's form is recorded at its first apply and printed by that plan, and a later change of one is a move the plan shows
- Backends with `local` alone state neither `network` nor `forms`: stored state sits in files under the user's home

Secrets and people:
- Secret store holds secret values, each vendor's credential but the state vendor's, and each owned machine's SSH key as `ZIRBANA_MACHINE_<NAME>_KEY`
- Self-hosted secret store is records in the state bucket, sealed by `age` to the recipients of every state object
- Stored state in a bucket is sealed to each operator's recipient and to CI's, and no root key exists apart from them
- Each operator's identity is made at that person's first command and kept in the OS keychain, and CI's sits in repository secret `ZIRBANA_AGE_KEY`
- State vendor's credential sits outside the secret store, in the invoking environment or a repository secret, since store records sit in its bucket
- `doppler.project()` in `forms` names the Doppler project named for the backend, one config per environment, which the first apply makes where absent
- `DOPPLER_TOKEN` opens that store, so it sits outside it, beside the state vendor's credential
- Vendor credentials sit under the one variable each vendor's own client or CLI reads, and no field repeats one:

| [INDEX] | [VENDOR]     | [VARIABLES]                                   |
| :-----: | :----------- | :-------------------------------------------- |
|  [01]   | Cloudflare   | `CLOUDFLARE_API_TOKEN`                        |
|  [02]   | DigitalOcean | `DIGITALOCEAN_ACCESS_TOKEN`                   |
|  [03]   | Backblaze    | `B2_APPLICATION_KEY_ID`, `B2_APPLICATION_KEY` |
|  [04]   | Tailscale    | `TS_API_CLIENT_ID`, `TS_API_CLIENT_SECRET`    |
|  [05]   | Doppler      | `DOPPLER_TOKEN`                               |

- Registry credentials sit in `DOCKER_AUTH_CONFIG`, the variable Docker reads: `{ "auths": { "<host>": { "auth": "<base64 of user:token>" } } }`
- `DOCKER_AUTH_CONFIG` holds one entry per registry host, each holding `auth` alone, and is read only for a pull its registry refuses unsigned
- Docker Hub's entry takes the key `https://index.docker.io/v1/`, and another spelling of Docker Hub is refused naming that key
- Values of another form fail only a plan holding a pull its registry refuses unsigned, naming each refused entry or the path that breaks the form
- Pulls a registry refuses unsigned with no entry for its host are refused, naming the image and the host
- Registries of a vendor whose credential the store holds, as `registry.digitalocean.com`, take that credential, and an entry for one in `DOCKER_AUTH_CONFIG` is refused
- Cloudflare zones and buckets belong to the one account the token reaches, and a token reaching more than one is refused, listing each
- People are the repository's owners and collaborators, or its organization's members, and `access` of an environment narrows them

### [03.2]-[ENVIRONMENT]

```typescript
const main = instance(postgres, 'main', { major: 19 });

environment('staging', {
    zone,
    label: 'staging',
    machines: [web, box],
    scheduling: 'machine',
    residency: 'eu',
    backup: backblaze.b2('<bucket>'),
    members: [rustfs()],
    instances: [main],
    place: [place(main, { on: box })],
});
```

| [INDEX] | [FIELD]      | [VALUES]                           | [DEFAULT]           | [EFFECT]                                                     |
| :-----: | :----------- | :--------------------------------- | :------------------ | :----------------------------------------------------------- |
|  [01]   | `zone`       | `<vendor>.zone(name)`              | None                | Zone its routes, directory, and mail answer under            |
|  [02]   | `label`      | Name                               | None                | Prefix of each of its names, to share a zone with another    |
|  [03]   | `each`       | `'pull-request'`                   | No copies           | Copy of this environment per open pull request               |
|  [04]   | `machines`   | Machine values                     | None                | Capacity this environment places things on                   |
|  [05]   | `scheduling` | `'machine'`, `'cluster'`           | `'machine'`         | Docker per machine, or one K3s cluster across them           |
|  [06]   | `residency`  | ISO 3166-1 alpha-2 code, `'eu'`    | No guarantee        | Jurisdiction every byte this environment stores stays inside |
|  [07]   | `forms`      | Form values                        | Backend's           | Form of a category here, where it differs from the backend's |
|  [08]   | `members`    | Member values (`rustfs()`)         | Catalog defaults    | Member serving a category in place of its default            |
|  [09]   | `backup`     | Object storage form and its bucket | State vendor's      | Bucket every stateful part here backs up into                |
|  [10]   | `instances`  | `instance(part, name, {...})`      | Derived             | Tuned or second instance                                     |
|  [11]   | `apps`       | App values, at least one           | Every app           | Apps of the backend that run here                            |
|  [12]   | `place`      | `place(thing, {...})` rows         | Derived, recorded   | Where a thing runs, and how many copies                      |
|  [13]   | `routes`     | `route(target, {...})` rows        | Derived             | Hosts and paths reaching a process, container, or directory  |
|  [14]   | `settings`   | `set(app, {...})` rows             | Each app's own      | Values of an app's settings here                             |
|  [15]   | `containers` | Container values                   | None                | Containers of this environment                               |
|  [16]   | `daemons`    | Daemon values                      | None                | Programs a host's supervisor runs here                       |
|  [17]   | `oncall`     | `pagerduty.service(...)` values    | Repository's issues | Destinations of `page` alerts, beside one issue per group    |
|  [18]   | `access`     | `grant(team, role)` rows           | Repository's people | People who act on this environment                           |
|  [19]   | `window`     | `{ weekdays, start, end }`         | Derived, recorded   | Hours in UTC when steps that pause writes run                |
|  [20]   | `status`     | `{ subdomain }`                    | No status page      | Public page of each route's state and open issues            |
|  [21]   | `pools`      | `pool(part or image, {...})` rows  | None                | Sandboxes kept paused and ready for `sandbox` to take        |

Instances:
- Instances are derived: a first PostgreSQL request in an environment makes one shared server there, `main`, and no row states it
- Each `kv()` request takes a server of its own, and every app's cache shares one
- Directory, relay, gateway, authorization store, and device authority each take a PostgreSQL instance of their own: `identity-main`, `relay-main`, `gateway-main`, `authorization-main`, and `devices-main`
- `instances` holds an instance that needs its own values, and it replaces the derived one of its member in that environment
- `instance` names its part by a request builder passed uncalled: `postgres`, `bucket`, `cache`, `kv`, `stream`, `identity`, or `models`
- `instance(models, '<name>', { model })` serves one open-weight model, `model` its Hugging Face repository, on the environment's GPU machines, and no request derives one
- `major` is a whole number from 1 to 65535 and the one place a writer names a version, holding or raising the major of a part that stores data
- Majors the catalog lacks are refused at planning, and a hosted form serves a major its vendor serves, else refuses it naming those it serves
- Major upgrades with no tried restore of the newest full backup or the one before it are refused
- `serves: [...]` of a second instance of one member takes apps and named requests, and a second instance with none is refused
- `serves` naming a queue is refused, since a queue sits in its receiver's database, and one share taken by more than one `serves` is refused
- Directory values sit on `instance(identity, '<name>', { logins, organizations, of })`, `logins` defaulting to `passkey` and `password`
- Telemetry is held by every environment with no row, and `place(telemetry, { on: <machine> })` places its instance

Machines and scheduling:
- Machines sit in one environment, and an empty list equals one left out
- `scheduling` is stated once per environment, never per machine, instance, or app, and environments can differ
- Under `'machine'` each machine runs Docker Engine, and an environment places each instance on one machine
- Under `'cluster'` an environment's machines are nodes of one K3s cluster, and a scheduler places, restarts, and replaces containers
- App rows are identical under both values of `scheduling`
- Under `'cluster'` servers are derived from the location holding most machines: 3 of its machines where it holds at least 3, else 1

Backup:
- Every named environment holding a stateful part backs up with no row, into `<backend>-<environment>-backup` of the state vendor's object storage, in its account
- `backup` takes any object storage form with its bucket by position, `aws.s3('<bucket>')` to `cloudflare.r2('<bucket>')`, or `bucket` passed uncalled for the self-hosted store
- Derived names another account holds where names are global (S3, Cloud Storage, B2) are refused by name at apply, and a stated bucket replaces one
- Targets sit nearest their machines as each vendor places a bucket, each held by its vendor's own lock: versions under a lock, or a prefix lock on R2
- `plan` prints each target's protection as its vendor gives it
- `horizon` of the vendor value raises the kept history from 7 days, and a restore outside it is refused naming the oldest instant held
- Backblaze B2 serves `backup` alone, and a backend named `b2` or starting `b2-` is refused where B2 holds any of its buckets

Residency and cells:
- `residency` binds each store, backup bucket, hosted form, mail region, and tried restore of its environment, copies included, to its jurisdiction
- Stored state holds plans, journals, records, and sealed credentials, no consumer data, so one state bucket per backend sits outside every residency
- Machines outside it, an owned machine stating no `country` among them, are refused naming the machine, its region, and its country
- Forms whose vendor guarantees none there are refused by name
- Environments with no `residency` state no guarantee, and `plan` prints each store's location
- One environment over machines in many locations spreads replicas over locations first, and adding a location is one machine row
- Cells are environments of their own sharing the backend's apps and one zone through `label`, each with its own stores, releases, and `residency`
- Changes of `residency` are a move of every store it binds, which the plan derives and shows

Copies:
- `each: 'pull-request'` makes a copy per open pull request on that environment's machines, named under `pr-<number>`, with no backup
- Copies hold their own PostgreSQL and Valkey instances and buckets, and share the environment's directory, relay, and telemetry
- Copies are a namespace under `'cluster'`
- Copies are `expiring('3d', { renew: 'activity' })`, made at a pull request's first push, reconciled at each push, and removed at its close
- Each copy's database is its `structure` applied fresh, or its `once: 'release'` then `once: 'seed'` tasks

Windows:
- Steps that pause an instance's writes are a move's cutover, a `major` upgrade, and a restart a changed setting or image needs
- Each is prepared at the apply after its merge and pauses inside its environment's `window`
- `weekdays` is a set of `'mon'` to `'sun'`, and `start` and `end` are whole UTC hours, `end` excluded and below `start` past midnight
- Unstated windows are the daily hour the environment's instances took fewest writes, recorded and printed by every plan
- Environments with no recorded writes run each step at the apply
- Settings a server changes without a restart take effect at the apply
- Hosted forms take the same window as their vendor's maintenance window, and one their vendor cannot hold is refused by name

### [03.3]-[APP]

```typescript
// apps/portfolio/app.ts
import { app, bucket, cache, identity, kv, node, postgres, queue, receive, secret, setting, stream } from 'zirbana';

export const uploads = queue('uploads', { retention: '7d' });

export const portfolio = app('portfolio', node('./apps/portfolio'), {
    needs: {
        db: postgres({ extensions: ['vector'], structure: './sql' }),
        files: bucket({ public: true, expire: '30d' }),
        invoices: bucket({ lock: true }),
        cache: cache(),
        sessions: kv(),
        events: stream({ retention: '3d' }),
        jobs: queue(),
        uploads: receive(uploads),
        auth: identity({ callback: '/auth/callback' }),
    },
    settings: { logLevel: setting('info'), stripeKey: secret() },
    processes: {
        web: { entry: ['dist/server.js'], port: 3000, keep: { ready: { http: '/health' } } },
        work: { entry: ['dist/work.js'] },
    },
});
```

Every source value, one per kind of app:

```typescript
const apiUrl = setting('<url>');

app('portfolio', node('./apps/portfolio'), {...});
app('portfolio', node('./apps/portfolio', { build: ['pnpm', 'run', 'bundle'], cache: ['.cache'], env: { API_URL: apiUrl } }), { settings: { apiUrl } });
app('ingest', python('./apps/ingest'), {...});
app('api', dotnet('./apps/api/Api.csproj'), {...});
app('tiler', rust('./apps/tiler', { bin: 'tiler' }), {...});
app('docs', files('./apps/docs/public'), {...});
app('docs', files('dist', node('./apps/docs')), {...});
app('legacy', image('<registry>/legacy@sha256:<digest>'), {...});
```

Sources:
- App's second argument is its source, as a machine's second argument is its capacity
- Paths in a source are read from the repository's root, where the definition sits
- Sources name an app's project folder on a base, never a build output: `node(folder)`, `python(folder)`, `dotnet(project)`, `rust(folder, { bin })`
- Engine builds that folder into an image, and a consumer writes no build file, ignore file for builds, or build step
- Builds take the working tree as Git would commit it: tracked files as they sit on disk, and untracked files no ignore rule matches
- `build` is an argument list run after the install at the workspace root, defaulting to its base's convention
- Base conventions are the package's `build` script, `dotnet publish`, and the binary Cargo names
- `cache` lists folders kept between builds, and an install comes from the lockfile with no setting
- `test` is an argument list CI runs for each app a change touches, in a container of its build stage where fixtures start as on a laptop
- `test` defaults to the package's `test` script, `dotnet test` over each test project referencing the app, `cargo test -p <crate>`, and none for `python`
- Node apps build with the pnpm their workspace root pins in `devEngines.packageManager` or `packageManager`, as `pnpm init` writes them
- Pinned ranges build at the version the lockfile records, and a root pinning no pnpm version is refused
- `env` maps each variable a build reads to a setting of that app, since a bundler bakes such values into its output
- `env` names are an ASCII letter or `_`, then ASCII letters, digits, and `_`, and `SOURCE_DATE_EPOCH` is refused there, since the engine sets it
- Secrets are refused in a build's `env` by name, since what a bundler bakes in is public
- `files(folder)` serves a folder that needs no build, and `files(folder, base)` the named output folder of that base's build
- `image(reference)` names an image for anything bases cannot build, and no Dockerfile field exists
- App image references hold `@sha256:` and 64 lowercase hexadecimal digits, and one without them is refused at check
- Images pull with no credential, and one its registry refuses to an anonymous read pulls with that registry's credential

Requests under `needs`, each under a key app code reads it by:

| [INDEX] | [REQUEST]                              | [OPTIONS]                             | [GIVES]                                                |
| :-----: | :------------------------------------- | :------------------------------------ | :----------------------------------------------------- |
|  [01]   | `postgres({...})`                      | `extensions`, `structure`             | Database of its own on its environment's PostgreSQL    |
|  [02]   | `clickhouse({...})`                    | `structure`, `streams`                | Database of its own on its environment's ClickHouse    |
|  [03]   | `bucket({...})`, `bucket(name, {...})` | `public`, `expire`, `lock`, `streams` | Bucket with a key of its own, private or the backend's |
|  [04]   | `cache()`                              | None                                  | Key prefix on a server every app's cache shares        |
|  [05]   | `kv()`                                 | None                                  | Key-value server of its own, never evicted             |
|  [06]   | `stream({...})`                        | `retention`, `changes`                | Log read from kept positions                           |
|  [07]   | `queue()`, `queue(name, {...})`        | `retention`, `database`               | Queue, private or the backend's                        |
|  [08]   | `receive(queue, {...})`                | `database`                            | Named queue this app receives                          |
|  [09]   | `identity({...})`                      | `callback`, `native`, `events`        | Roles at the environment's directory                   |
|  [10]   | `authorization(name, {...})`           | `model`                               | OpenFGA store, shared by its name                      |
|  [11]   | `devices()`                            | None                                  | Enrolling service of the environment's device CA       |
|  [12]   | `audit()`                              | None                                  | Send link into the environment's audit log             |
|  [13]   | `mail({ from, events })`               | `from`, `events`                      | Private queue the relay submits mail from              |
|  [14]   | `webhooks({ events })`                 | `events`                              | Private queue the relay delivers to customers from     |
|  [15]   | `push({ apple, google, events })`      | `apple`, `google`, `events`           | Private queue the relay pushes from                    |
|  [16]   | `webhook({ scheme, ca })`              | `scheme`, `ca`                        | Partner's signed webhooks, verified by the relay       |
|  [17]   | `<vendor>.events([...], {...})`        | `connect`                             | Queue of that vendor's events, as `stripe.events`      |
|  [18]   | `keys({ limit, meter })`               | `limit`, `meter`                      | API keys this app issues to its customers              |
|  [19]   | `inference([...])`                     | `fallback`, `budget`                  | Key of its own at the inference gateway                |
|  [20]   | `mqtt()`                               | None                                  | Backend client of the environment's MQTT broker        |
|  [21]   | `updates({...})`                       | `deployments`                         | Update service of the environment's Mender server      |
|  [22]   | `sms({ events })`                      | `events`                              | Private queue the relay sends texts from               |
|  [23]   | `flags({...})`                         | Each flag and its default             | Feature flags served over OFREP, set by `set` rows     |
|  [24]   | `sqlite()`                             | None                                  | Database file on a volume of its own                   |
|  [25]   | Process or container reference         | None                                  | `HOST`, `PORT`, and `URL` of another app's process     |

Sharing:
- Unnamed requests are private to their app, with id `<app>.<key>` (`portfolio.db`)
- Named requests (`queue('uploads')`, `bucket('images')`) belong to the backend, and a second app shares one by passing that same value
- One name declared twice with different options fails at check, and a request takes no type argument
- Named queues have one receiver, the app whose `needs` holds `receive(<queue>)`, and every other app naming one sends to it
- Private queues are received by their own app
- `database` of `receive` or of a private `queue` names which PostgreSQL request a queue's work commits in, where an app holds more than one
- Sends join the transaction app code opens on any PostgreSQL request of its app, so a sender names no database

```typescript
// apps/billing/app.ts: invoices commit in the ledger, imports in the warehouse
const invoices = queue('invoices');
const ledger = postgres({ structure: './sql/ledger' });
const warehouse = postgres({ structure: './sql/warehouse' });

export const billing = app('billing', node('./apps/billing'), {
    needs: { ledger, warehouse, invoices: receive(invoices, { database: ledger }), imports: queue({ database: warehouse }) },
});
```

```typescript
// apps/analytics/app.ts: events land in table `events` of the warehouse
const events = stream({ retention: '3d' });

export const analytics = app('analytics', node('./apps/analytics'), {
    needs: { events, warehouse: clickhouse({ streams: [events] }) },
});
```

Databases:
- `structure` names a folder of SQL inside its app's folder, a relative path with no `..`, stating the wanted structure of its database
- `structure` of an app whose source names no folder, as `image(...)`, reads from the folder of the definition file that states it
- `structure: { folder, allow }` lists the hazard kinds, in the diff tool's own words, a change that loses data may carry
- `extensions` lists extensions its database creates from those its member's image holds, and another is refused by name
- Database roles take shares of their instance's connections, weighted by replicas of the processes reaching them, and no row states a count
- Past its share a session on `URL` is refused, and a client on `POOL_URL` waits its turn
- Apps needing more than their share take an instance of their own, a second instance whose `serves` names them
- `extensions: ['pg_textsearch']` gives BM25 search indexes and `['vector']` HNSW and IVFFlat indexes, each inside its request's database
- Instances holding an option their hosted form's vendor lacks, `pg_textsearch` under `neon.postgres()`, stay self-hosted, and `plan` prints why
- DuckDB over DuckLake takes a `postgres()` request for its catalog and a `bucket()` request for its data, and adds no request
- `sqlite()` holds a volume of its own and no share, its file at `PATH` opened by the app's own processes, which all run on the volume's machine

Analytical databases:
- `streams` of `clickhouse()` lists stream requests of its own app, each moved into its database by the mover with no handler
- Moved streams land in the table named by their key
- Tables its `structure` lacks are derived: `position`, `at`, and `payload` as JSON, ordered by `at`
- Tables its `structure` states replace the derived one, their columns, engine, and sorting key the app's
- Stated tables take `position UInt64`, always stored, and `at DateTime64(6, 'UTC')` and `payload`, each `EPHEMERAL` where it is not kept
- `position` is the key that stores each entry once, so a stated table holding it `EPHEMERAL` or lacking it is refused
- Derived tables replaced by a stated one are a move the plan shows, copying each row once
- Entries a table refuses are kept dead in the stream, and every other entry is stored once
- Time series are tables its `structure` states, ordered by series and time and expired by `TTL`, fed by its own inserts or a moved stream
- `streams` of `bucket()` lists stream requests of its own app, each window written into the bucket as one JSON Lines file by the mover

Buckets:
- `bucket` options are set with the engine's admin rights, and an app's key changes none of them
- `public: true` lets anyone read each object at `PUBLIC_URL` with its key appended, listing and writing staying signed
- `PUBLIC_URL` is `https://<bucket>.<zone>`, the bucket's name or `<app>-<key>`, and a public bucket in a named environment with no zone is refused
- Under `local` a public bucket's `PUBLIC_URL` is `<ENDPOINT>/<bucket>`, which its member answers to an anonymous read
- `public: 'signed'` serves an object at `PUBLIC_URL` only to a URL the gateway signed for its app, for a key or a key prefix and up to 7 days
- Apps sign through `SIGN_URL` with `SIGN_TOKEN`, so no app holds a signing key
- `PUBLIC_URL` is held where a bucket states `public`, and `SIGN_URL` and `SIGN_TOKEN` where it states `'signed'`
- `expire` is a time in whole days after which each object is deleted
- `lock: true` lets no app key delete, hide, or replace what a key shows, from its first write until `expire` removes it
- Second writes of a locked key and an app's deletes are refused on every form, and a write of a new key passes
- Every bucket answers a browser's `GET`, `HEAD`, `PUT`, and `DELETE` from any origin, since a presigned URL holds its own authority
- Every form holds every option, so a change of form refuses none
- Bucket moves keep each object's key, bytes, `ETag`, and metadata, so an `ETag` app code holds stays valid
- Multipart uploads send parts of one size but the last, which R2 requires and every form takes

Streams, key-value, identity, mail, and flags:
- Streams are logs, each in a database of its own on its environment's PostgreSQL instance
- `stream({ changes: <postgres request> })` holds the committed row changes of that request's database, a snapshot of its rows first
- `retention` of a stream states how long an entry is kept, 7 days by default, and a worker that falls further behind loses what it did not read
- `kv()` keeps data that is never evicted, sessions and locks among it, where a `cache()` key can be evicted at any time
- Writes past a `kv()` server's limit, 75 percent of the memory its placement gives it, are refused, and no kept key is evicted
- `identity()` makes an app a resource server, a project whose tokens it checks
- `identity({ callback })` adds a sign-in client: confidential on an app with a process, public with PKCE on a `files` app
- `identity({ native: [...] })` adds a native client for the redirects it lists
- `mail()` is valid everywhere, captured by Mailpit by default, and an environment with machines and no `each` states a delivering form in `forms`
- Copies of an `each` environment send and receive as `<from>+pr-<number>@` their environment's mail domain, capturing unless that environment's own `forms` names a delivering form
- `each` environments never take the backend's mail form, which is the sending identity of the zone's environment with no `label`
- No app and no directory holds a mail credential, and mail to `<from>@mail.<zone>` reaches the one app whose `mail()` holds that `from`
- `from` of `mail()` is the local part it sends from, the app's name where absent
- `from` holds no `+`, which marks a copy's subaddress
- Mail names its sender by the backend's `displayName`, else its environment's zone, else under `local` the backend's name
- Messages name their own sender by `fromName` in place of that name, and where replies go by `replyTo`, From where a message lists none
- No request and no environment states a sender's name or a reply address
- `flags({ <flag>: <default> })` declares each flag with a default of its OpenFeature type: boolean, string, number, or object
- `set(app, { <key>: { <flag>: <value> } })` overrides flags of that `flags` key in one environment, each value of its default's type
- Apps read each flag through their language's OpenFeature provider at the request's `URL`
- `identity({ events })` lists directory events its app receives as queue `<key>.events`: `user.created`, `user.changed`, `user.deactivated`
- Directory events also hold `user.reactivated`, `user.removed`, `organization.created`, `organization.removed`, and `grant.changed`
- Apps naming another app's process, where both hold `identity`, receive under that key the target's `AUDIENCE` and a machine user's client

Authorization, devices, and audit:
- `authorization(name, { model })` states types of relations in OpenFGA's model schema 1.1, and apps share one store by passing its value
- Relations are `direct([...])`, `computed(relation)`, `tupleToUserset(tupleset, relation)`, and `union`, `intersection`, or `difference` of them
- Tuples are app data, and a model change removing a type or relation a stored tuple names is refused at planning
- `devices()` makes its app the enrolling service of its environment's certificate authority, which signs one enrollment token per device
- `audit()` sends events `{ actor, action, target, at, data }` committing with the change they record, kept 400 days in a locked bucket
- Every environment holds its audit log with no row, the engine's acts and the directory's sign-ins and changes among its events

Integrations:
- `events` of an integration request lists the events its app receives as queue `<key>.events`, and no integration request takes a credential
- `webhooks({ events })` signs each send `{ to, type, data }` by Standard Webhooks and retries it, endpoints being calls of the relay's API
- Webhook events are `failing`, `exhausted`, `disabled`, and `recovered`, and a customer's receiver deduplicates by `webhook-id`
- `push({ apple, google, events })` names APNs's topic and FCM's project, sends `{ to, title, body, data, badge }`, and records `gone` tokens
- `stripe.events([...], { connect })` and `resend.events([...])` subscribe their vendor's own event types at `hooks.<zone>/<vendor>`
- `webhook({ scheme, ca })` receives a partner's webhooks signed by the shape `scheme` names, at `hooks-<key>.<zone>` where it states `ca`
- Environments on a vendor account and mode another environment owns are refused at planning, naming the owner
- `sms({ events })` sends each `{ to, text }` from its environment's number, `to` in E.164, and its events are `delivered`, `unconfirmed`, `failed`, and `received`
- `sms()` is valid everywhere and captured by default, and an environment with machines and no `each` states `telnyx.sms()` in `forms`

Gateways:
- `keys({ limit })` makes its app the issuer of API keys `zk_...` for its customers, created, limited, and revoked through the gateway's API
- `keys: true` on a process gates every route to it, the app reading `Zirbana-Key-Owner` and `Zirbana-Key-Id` and never a key
- Absent, revoked, or unknown keys are answered 401, and a key past its `limit` of `{ requests, per }` 429, with no call reaching the app
- Usage is counted per key and minute into the app's `<key>.events` queue, so metered billing reads it in the app's own transaction
- `meter: stripe.meter('<event name>')` also sends that usage to a Stripe meter, each key's `owner` then being its Stripe customer's `cus_` id
- `inference([...])` lists vendor models (`anthropic.model('<id>')`, `openai.model`, `openrouter.model`, `google.model`) and serving instances
- App code calls each provider through its own SDK at `<URL>/<vendor>`, and no app holds a provider's credential
- `fallback` lists models of one API, ordered by provider health, and `budget` is a spend per day past which a call is answered 429
- `mqtt()` reads devices' topics through MQTT 5 shared subscriptions, and devices reach the broker at `mqtt.<zone>` on 8883 by certificate
- `updates({ deployments })` makes its app the update service, preauthorizing devices it enrolls, and devices reach a self-hosted Mender at `updates.<zone>`
- `deployments` lists `deployment(file(path), { group })` values, each a signed artifact rolled out to one static group of devices

Processes:

| [INDEX] | [FIELD]  | [VALUES]                   | [DEFAULT]                    |
| :-----: | :------- | :------------------------- | :--------------------------- |
|  [01]   | `entry`  | Argument list              | Its base's entry             |
|  [02]   | `port`   | Port, or `{ tcp: <port> }` | None, so no route reaches it |
|  [03]   | `memory` | Size (`'512MiB'`)          | No limit                     |
|  [04]   | `cpus`   | Count                      | No limit                     |
|  [05]   | `gpus`   | Count                      | None                         |
|  [06]   | `once`   | `'release'`, `'seed'`      | Runs continuously            |
|  [07]   | `keys`   | `true`                     | Routes reach it ungated      |
|  [08]   | `keep`   | `{ ready, stop }`          | Ready once started           |

- `entry` opens with a program or a file of app code inside the built app
- `once: 'release'` runs a task to completion at each release before its processes are replaced, and `once: 'seed'` once in each database the engine just made
- Tasks take `ZIRBANA_RELEASE` and `ZIRBANA_ATTEMPT`, run at least once, and reverse nothing at a rollback
- Processes restart whenever they exit under every scheduling, so their `keep` holds `ready` and `stop` alone
- Processes with no `port` receive the same connection values and no route
- Each process holding a `port` receives `PORT`, as Heroku, Cloud Run, and Aspire set it: its declared port, or under `local` one drawn for it
- Numbers as `port` are HTTP listeners, and `{ tcp: <port> }` a listener of another protocol over TCP, as an MQTT broker's
- Leaving `processes` out declares one `web` process with no port, which no place row or route can name
- Process references are `<app>.processes.<name>` in TypeScript and `<app>["processes"]["<name>"]` in Python, or the process row value itself
- Apps naming each other's process declare those rows before both apps, since each row is its own reference
- Apps name no machine, vendor, port of a part, or credential

Alerts:
- `alerts` of an app is a record of `alert(when, { by, severity })` values, beside the rules the engine derives
- `when` is one condition or a list that all hold, each `count`, `ratio`, `percentile`, `current`, or `absent` over an OpenTelemetry instrument
- Conditions take `where`, `over`, `for`, `of` of a `ratio`, `quantile` of a `percentile`, and `above` or `below`, `severity` is `'issue'` by default or `'page'`, and a `page` alert reaches `oncall`
- `objective(instrument, { good, target, window })` states a share of `good` events, `window` 30 days by default, rendered as burn-rate rules
- Each routed process holds an availability objective with no row, its answers below 500 at 99.9 percent, which a stated one replaces

### [03.4]-[CONTAINER_AND_DAEMON]

On this computer, with nothing else declared:

```typescript
import { backend, container, daemon, expiring } from 'zirbana';

export default backend('tools', {
    local: {
        docker: { cpus: 4, memory: '8GiB', start: 'login' },
        containers: [container('<name>', { image: '<image>', lifetime: expiring('2d', { renew: 'activity' }) })],
        daemons: [daemon('sync', { command: ['/opt/sync/sync', '--watch'], keep: { start: 'login', restart: 'on-failure' } })],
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
    environments: [
        environment('home', {
            machines: [box],
            daemons: [daemon('exporter', { command: ['exporter'], binary: file('./bin/exporter'), keep: { restart: 'always', ready: { http: ':9100/metrics', within: '30s' } } })],
            containers: [container('search', { image: '<image>', port: 8080, keep: { restart: 'always', ready: { http: '/health' } } })],
        }),
    ],
});
```

`local`:
- `local` is an environment every backend has, its one implied machine is this computer, and no named environment takes the name `local`
- No machine value stands for this computer: a thing declared in `local` runs here
- Docker works on a Mac and on Linux with no `local` row: the engine prepares it on first use
- Under `local` and for `sandbox`, `DOCKER_AUTH_CONFIG` comes from the invoking environment, as Docker reads it
- `docker` of `local` sizes a new Linux guest on a Mac. Lima chooses each of `cpus` and `memory` left unstated. `start: 'login'` starts Docker with its user
- Containers of `local` reach an app run by `exec` at `host.docker.internal`, and that app binds `0.0.0.0`
- Projects that need one daemon and no backend write that `local` block alone, and its root name marks the daemon as theirs

Fields of `container(name, {...})`:

| [INDEX] | [FIELD]    | [VALUES]                                                       | [DEFAULT]                            |
| :-----: | :--------- | :------------------------------------------------------------- | :----------------------------------- |
|  [01]   | `image`    | Image reference                                                | Required                             |
|  [02]   | `command`  | Argument list, through its entrypoint                          | Image's command                      |
|  [03]   | `env`      | Map of variable to text                                        | None                                 |
|  [04]   | `port`     | Port, or `{ tcp: <port> }`, a route and a portless probe reach | None                                 |
|  [05]   | `keep`     | Keep value                                                     | Start at boot, restart always        |
|  [06]   | `lifetime` | `ephemeral()`, `expiring(time, { renew, end })`, `stable()`    | `stable()`                           |
|  [07]   | `logs`     | `{ maxSize, maxFiles }`                                        | 50 MB and 1 file, rotated by Docker  |
|  [08]   | `volume`   | Path in the container                                          | None, so nothing is kept             |

Volumes:
- `volume` mounts a kept volume at that path, named for its container, as a part's volume is, in a project folder of its machine's store filesystem
- Containers holding a `volume` are composed parts, and a `needs` key holding one gives an app its `HOST` and `PORT`, as a process reference does
- Its volume backs up daily, restores, and moves with its container, a one-holder volume moving stop first
- Its volume outlives a removed row until `zirbana delete`, and an ephemeral or expiring container's volume ends with it

Images:
- Image references hold an optional registry host, a repository, an optional `:<tag>`, and an optional `@<algorithm>:<digest>`, and other text is refused at check
- References with no host name Docker Hub, and with neither tag nor digest `latest`, and a plan prints each whole (`docker.io/library/busybox:1.37.0`)

Fields of `daemon(name, {...})`:

| [INDEX] | [FIELD]   | [VALUES]                  | [DEFAULT]                                                              |
| :-----: | :-------- | :------------------------ | :--------------------------------------------------------------------- |
|  [01]   | `command` | Program and its arguments | Required                                                               |
|  [02]   | `binary`  | Present, or `file(path)`  | Present on the host                                                    |
|  [03]   | `scope`   | `'user'`, `'system'`      | `'user'` in `local`, `'system'` on a machine                           |
|  [04]   | `env`     | Map of variable to text   | Default `PATH` alone                                                   |
|  [05]   | `cwd`     | Path from `/`             | `~/.zirbana` under user scope, `/var/lib/zirbana` under system         |
|  [06]   | `user`    | Name, under system scope  | Session's user, or root under system scope                             |
|  [07]   | `limits`  | `{ memory, cpus, files }` | None                                                                   |
|  [08]   | `after`   | Daemon values             | None                                                                   |
|  [09]   | `logs`    | `{ maxSize, maxFiles }`   | 50 MB and 1 file on a Mac. Linux uses the journal and refuses `logs`  |
|  [10]   | `keep`    | Keep value                | Start at login or boot by scope, restart on failure                    |

Fields of `keep`, one value for a daemon, a container, and an app process's `ready` and `stop`:

| [INDEX] | [FIELD]    | [VALUES]                                                        | [DEFAULT]                                               |
| :-----: | :--------- | :-------------------------------------------------------------- | :------------------------------------------------------ |
|  [01]   | `start`    | `'boot'`, `'login'`, `'manual'`                                 | Per kept thing                                          |
|  [02]   | `restart`  | `'never'`, `'on-failure'`, `'always'`                           | `'always'` for a container, `'on-failure'` for a daemon |
|  [03]   | `attempts` | Count, or `'unlimited'`                                         | `'unlimited'`                                           |
|  [04]   | `ready`    | `{ http }`, `{ tcp }`, `{ exec }`, or `'notify'`, with `within` | Ready once started, a probe waiting 60 s                |
|  [05]   | `stop`     | `{ signal, drain, within }`                                     | `TERM` or the image's own, drain derived, and 10 s      |

- `stop.drain` is how long open requests and streams of a routed instance run on after every proxy drops it, before its `signal`
- Unstated `drain` is the longest `timeout` of the HTTP routes reaching it, else 30 s, and a thing no route reaches drains nothing

Daemons:
- Daemons are programs a host's own supervisor runs directly: launchd on a Mac, systemd on Linux
- Daemons are declared in an environment, `local` or a named one, and `daemon` is an import of the declaring package
- `binary: file(path)` uploads that program, its relative path read from the folder of the definition file that states it
- `github.runner()` is a daemon that registers a GitHub Actions runner for its environment, refused in a public repository
- Daemons no `place` row places run on every machine of their environment, every node under `'cluster'`, machines that join later included
- Under `scheduling: 'cluster'` a daemon stays a systemd unit on each node, with every field honored
- Declared daemons take no `lifetime`: one ends when its row is removed

Keep and probes:
- `{ http: '/health' }` and `{ tcp: <port> }` name their port or leave it to the `port` of their container or app process
- Values a supervisor or a workload controller cannot honor are refused at planning, naming the thing, field, and supervisor
- Under `'cluster'` a container's `restart: 'never'` or `'on-failure'` is held as a Pod's `restartPolicy`, and an `attempts` count as a Job's `backoffLimit`
- Under `'cluster'` `stop.signal` is held as a Pod's `lifecycle.stopSignal`, and `start: 'login'` and `ready: 'notify'` are refused
- `keep` of an instance is no field, since its member holds it

Lifetimes:
- `lifetime` states when a container stops existing: `ephemeral()` at its stop or session's end
- `expiring(time)` ends a container once its time passes, and `stable()` when a person removes it
- `renew: 'activity'` renews a deadline on an act through the engine or on a TCP connection the container accepts from its host or beyond
- Connection held open renews nothing after its opening
- `end: 'pause'` of a sandbox keeps its memory and files at its deadline, and `connect` or `exec` wakes it, where `'remove'`, the default, removes it
- Ephemeral lifetimes with a `keep.restart` other than `'never'` are refused
- Under `'cluster'` an ephemeral or expiring container is a Pod with no controller, which housekeeping on each node removes at its end

```mermaid
stateDiagram-v2
    [*] --> Running: declared or made
    Running --> Removed: ephemeral, on stop or session end
    Running --> Expired: expiring, time passed
    Running --> Running: expiring, renewed by activity
    Expired --> Removed: next sweep
    Running --> Removed: stable, removed by a person
    Removed --> [*]
```

### [03.5]-[PLACEMENT_AND_ROUTES]

```typescript
environment('production', {
    zone,
    machines: [web, box],
    containers: [search],
    place: [place(portfolio.processes.work, { on: box, replicas: 2 }), place(postgres, { on: box }), place(bucket, { on: cloudflare.r2() })],
    routes: [route(portfolio.processes.web), route(search, { subdomain: 'search' }), route(identity, { subdomain: 'login' })],
});
```

Same environment grown to 3 machines, then to a cluster, with no app row changed:

```typescript
const box = (name: string) => machine(name, digitalocean.server({ size: '<plan>', region: '<region>' }));

environment('production', {
    zone,
    machines: ['one', 'two', 'three'].map(box),
    scheduling: 'cluster',
    place: [place(portfolio.processes.web)],
});
```

Placement:
- `place(thing, { on, replicas })` places a process, a container, a daemon, an instance, or a part's builder passed uncalled for its derived instance
- Named requests, as `needs` holds them, place the instance each alone derives, so each `kv()` of an app takes its own row
- `on` is a machine, a list of machines, or a hosted form value, a hard constraint under both values of `scheduling`
- `on` holding a form outside its thing's category is refused, and so is a machine outside its environment
- `replicas` is the total copies of its thing, a stateful instance's being its primary and its standbys
- Rows stating neither run one copy on every machine, one per node under `'cluster'`, so a machine row adds a copy with no edit
- `on` alone narrows which machines count
- What no row places, a daemon aside, the engine places on a machine whose memory, CPUs, GPUs, and disk hold what it needs, recorded at that apply
- Under `'cluster'` the scheduler places it from the requests and constraints the engine writes into each pod, and the plan prints the node it chose
- Stateful instances keep their recorded machine or node, and replicas spread over locations before machines
- Disk is never stated: a part's need comes from its member and its measured use, and a process's from its image and its measured writes
- Each stateful instance keeps its data under a limit of its own on its machine, so a full store refuses its own writes and no other's
- Recorded placements stay, so a later machine or engine release moves nothing running
- Changed machines or forms of a stateful instance are a move the plan derives and shows, copied after the merge, cut over in its environment's `window`
- Moves take the method their pair derives, and a move whose every method loses a record the source holds is refused, naming each kind
- Retired sources keep their volume and backups until `zirbana delete`
- Every machine runs a reverse proxy over every replica of each process, so a routed process runs on more than one machine
- Parts and processes on separate machines of one environment reach each other over the backend's tailnet
- Containers of an environment with machines reach the internet from 2 fixed addresses per location, which `plan` prints, with no row

Routes:
- `route(target, { subdomain, path, timeout, zone, ca, limit, responseCache })` takes a process, a container, or `identity` passed uncalled, never a host name as text
- `subdomain` is labels under its environment's `zone`, or under its own `zone`, the zone's apex when absent
- `path` starts at `/`, every path when absent, and `timeout` is how long the reverse proxy waits for an answer
- `ca: file(path)` names the certificates of the CA every caller of the route presents a certificate from, and a caller with none is refused
- `limit` is `{ requests, per }` counted per client address across every machine, a request past it answered 429, and tailnet addresses never limited
- `responseCache` is `{ ttl }`, and a response stating `Cache-Control: private` or `no-store` is never kept
- Routes to a `{ tcp }` port answer on that port over TLS by host name, and take no `path` or `timeout`
- Routes are derived for each app with one process holding a port, under its environment's own `zone`
- Every other route is declared: a second zone, a second process with a port, or a container, which states its `port`
- Stated routes replace a derived one at their address, and derived routes colliding at one address are refused
- `route(identity, { subdomain })` names the environment's directory, `auth` where none is stated, and vendors reach a derived host `hooks`
- `label` prefixes each name of its environment as `<label>`, `<label>-<subdomain>`, or `<subdomain>-<label>` for a derived host
- One name a zone holds twice is refused, naming both
- Routes to an unknown zone, container, or process, to an app `apps` leaves out, or to a process with no port are refused
- Paths inside one port are app code, and a path splitting one host name across processes is a declared route
- Route names take their environment's edge form, and route rows read the same under every form
- Self-hosted edge, the form with none stated, is A and AAAA records per machine with a public address, its proxy, and the engine's certificate
- Environments whose machines hold no public address take 2 ingress machines the engine rents, places, and records, reaching them over the tailnet
- `cloudflare.tunnel()` in `forms` serves route names through a Cloudflare Tunnel, nearest machine first, with no port open for them
- Hosts a form cannot serve take the self-hosted edge, which `plan` prints with the fact that sent each
- Under a Tunnel, routes stating `ca`, `{ tcp }` ports, names deeper than one label, waits past 125 seconds, and self-hosted bucket hosts take it
- Tunnels serve hosts of a Cloudflare zone alone, and every route field holds the same on the self-hosted edge at every vendor and plan
- `bunny.cdn()` or `fastly.cdn()` in `forms` fronts each self-hosted host with a CNAME to its CDN, its machines' records moving to `<label>-origin`
- Changes of edge form are a move the plan shows, and no request fails during one
- With no row, every environment with machines:
  - Judges each route's requests by OWASP CRS
  - Bans hostile addresses on each machine
  - Scans each image before its release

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

- Apps declare each setting they read: `setting(default)` for text with its default, and `secret()` for a value never written in code
- `set(app, {...})` overrides plain settings and declared flags in one environment, one row per app, and a key the app lacks or a secret key is refused
- Secret values sit in the secret store, and under `local` in the invoking shell's `ZIRBANA_<SETTING>`
- Plans refuse a missing secret by name, naming its first reader
- Settings and `needs` keys share one namespace of variables, and names yielding one variable fail at check
- `secret()` whose variable is `ZIRBANA_AGE_KEY` or an owned machine's key's fails at check, naming both
- Settings that `env` of an app's source names reach its build, at their value in that environment

## [04]-[ACT]

Acts take a name and nothing else, and addresses, keys, and users come from state:

| [INDEX] | [COMMAND]                                   | [DOES]                                                                                  |
| :-----: | :------------------------------------------ | :-------------------------------------------------------------------------------------- |
|  [01]   | `zirbana plan [environment]`                | Prints what applying would change, and changes nothing                                  |
|  [02]   | `zirbana apply [environment]`               | Makes reality match the definition, printing its plan first                             |
|  [03]   | `zirbana up`                                | Starts the parts this directory's apps need and holds them until `INT` or `TERM`        |
|  [04]   | `zirbana exec <app> -- <command>`           | Runs a command on this computer with an app's values and settings set                   |
|  [05]   | `zirbana emit`                              | Prints the document the definition produces                                             |
|  [06]   | `zirbana generate`                          | Writes the workflow file and its lockfile                                               |
|  [07]   | `zirbana connect <name>`                    | Opens a shell on a machine, a client on a part, or dashboards under `connect telemetry` |
|  [08]   | `zirbana logs <name>`                       | Reads logs of a machine, part, app, or daemon                                           |
|  [09]   | `zirbana sandbox <part or image>`           | Makes a container outside every environment                                             |
|  [10]   | `zirbana unlock <unit>`                     | Takes a lapsed lock over by the takeover rule, printing the holder replaced             |
|  [11]   | `zirbana delete <instance>`                 | Deletes a retired instance, only after its target's first tried restore                 |
|  [12]   | `zirbana rollback <environment>`            | Applies a kept release of that environment, the previous one unless `--to` names one    |
|  [13]   | `zirbana restore <environment> [instance]`  | Restores an instance, one database as `<app>.<key>`, or all, to the time `--to` names   |
|  [14]   | `zirbana adopt <environment> <kind>:<name>` | Takes in an object another backend's mark holds, at the address its refusal named       |
|  [15]   | `zirbana rotate <environment> [name]`       | Rotates every generated credential of that environment, or the one its name names       |
|  [16]   | `zirbana mcp`                               | Serves every act as a tool of a stateless MCP server over its standard streams          |
|  [17]   | `zirbana ci <job>`                          | Runs a job of the generated workflow                                                    |
|  [18]   | `zirbana session attach`                    | Holds a test process's place on the session process `session serve` runs                |
|  [19]   | `zirbana housekeeping`                      | Runs housekeeping of this computer once, of its system scope under `--system`           |

Options:
- `plan` and `apply` take `local` where no environment is named, and `plan --json` prints its plan as JSON for a program
- Each change runs under its endpoint's concurrency limit, a Docker endpoint's processors, and each vendor call under each quota scope's rate limit
- `apply --parallel <n>` lowers each endpoint's concurrency limit to `n` and no rate limit, `plan` reads under the same limit, and 0 is refused
- `rollback` builds nothing, runs no task, reverses no structure, and pins that environment's apps at the target until a merge changes one
- `restore --to` takes a time, `latest`, or a release, and restores one database through a side instance, keeping the old as `<name>_before_<time>`
- `unlock` takes a lapsed lock with no apply after, printing each request left `Pending`, since a stopped run's lock lapses 15 s after its last renewal
- `timeout` of `backend` bounds each act, counted from the command's start, `up` and `exec` until their parts are ready
- Runs past their `timeout` stop waiting on each call and start no other, and the command exits 75 naming it, the next run reading what it cut
- Unstated, a run ends at its invoker's deadline alone: a person's `INT`, an agent client's cancel, or CI's job limit, which sends `INT`, then `TERM`
- `INT` or `TERM` ends a run the same way, naming the signal, and ends `up`'s hold with 0
- Every command logs warnings to standard error, `-v` adds information, `-vv` debugging, `-q` silences it
- `ZIRBANA_LOG` holds filter directives that replace that level
- `connect mail` opens the web interface of captured mail: `local`'s, or one copy's messages in its environment's capture
- Each command but `mcp`, `ci`, `session attach`, and `housekeeping` is an MCP tool and a call of the declaring package (`await sandbox(postgres())`)

Definition and files:
- `plan`, `apply`, `up`, `exec`, `emit`, `generate`, `logs`, `connect`, `unlock`, `delete`, `rollback`, `restore`, `adopt`, `rotate`, and `ci` start from the definition, and no copy is kept between commands
- `sandbox`, a bare `fixture(postgres())`, and `housekeeping` need no definition
- Each command that starts from the definition writes the file each app reads, which Git ignores

`plan`:
- `plan` changes nothing it manages, and exits 0 whether or not it names changes
- Structure diffs run on a scratch container of the member's image, removed after its plan, as Atlas's dev database does
- Each line reads `<kind> <name>: <action> (<cause>)`, as `container search: create (absent)`, and where Docker does not answer it prints `containers: planned once Docker answers`
- It prints each environment's monthly cost and each change's difference, and each instance's recovery interval and newest tried restore
- `plan` of a named environment prints where each thing runs, and each process's machines with replicas per machine
- It prints each stateful instance's use, limit, and days left at its measured growth, and each machine's days left
- It prints each image its containers and apps pull with the digest its registry answers, and the host whose credential signs it where one does
- `plan` and `apply` state the revision and each uncommitted and untracked file that enters a build, with its size
- Nothing is refused for being uncommitted or for its size, and nothing is left out in silence
- `plan` states for each app what rebuilds it: a change in its own paths, or any change where it states `build`
- `plan` and `apply` are commands a person can type and delivery never needs: a merge applies
- `plan` of a named environment prints its `window`, stated or derived, with its writes then and at the busiest hour, and each step waiting for it

```text
window production: derived, no writes recorded yet, so each step runs at the apply
image <image> signed by <registry>: at sha256:<digest>
container search: on box
daemon exporter: on box
instance main: on box, 3.1 GiB of 9.4 GiB, 41 days at its growth
machine box: 23.4 GiB of 50 GiB held, 9 days at its instances' growth
machine web: 6.2 GiB of 25 GiB held, 74 days at its instances' growth
process portfolio.web: on box (1), web (1)
process portfolio.work: on box (2)
```

`up` and `exec`:
- `up` starts the parts the apps need, makes their shares, writes each app's file, and runs no app
- People run each app through `exec` with its own command, and images are built at apply
- `up` prints each part with its loopback ports, each port it moved because another process held it, and each app file it wrote
- Loopback ports are drawn at a part's first start and kept while free, and a kept port another process holds, a container among them, is drawn again
- Parts end 10 seconds after the last `up` or `exec` of their backend closes, and their volumes stay
- `exec` starts each part its app needs for its command's life where no `up` holds it, and shares an `up`'s parts
- `exec` sets no `.env` file, refuses a secret its shell lacks before any part starts, and exits with its command's status
- `exec` ends when its command ends, whatever a background process of the command still holds open, and keeps that status when its caller stops reading
- `exec` keeps its command's output and error on a pseudo-terminal each, writes each line unchanged, and exports each line as a log record
- `up` and `exec` start the telemetry of `local` beside the parts, and Grafana starts at `connect telemetry`
- Processes of `local` declaring a `port` an earlier process by name declares take a free port, drawn and kept as a part's, in `PORT` and in their `URL`

```text
part main: 127.0.0.1:54012 for port 5432, 127.0.0.1:54013 for port 6432
part cache: 127.0.0.1:54014 for port 6379
port 5432 of part main moved from 54010, which another process holds, to 54012
file apps/portfolio/src/zirbana/resources.ts
```

Sandboxes:
- Sandboxes are application containers with a lifetime and no environment, needing no file and no stored state of a backend
- Sandboxes are `expiring('1d', { renew: 'activity' })` unless their maker states another lifetime, and run on this computer unless `on` names a machine
- Sandboxes on a machine are reached through `connect`, which holds a forward while it runs, and no part takes a public address
- `pool(postgres(), { warm: 3, on })` keeps 3 sandboxes of that part or image paused and ready, `warm` 1 by default, as E2B and Daytona keep a warm pool
- `sandbox` of a pool's part or image takes one of its members, which wakes at once, starts its lifetime, and is replaced in the pool

## [05]-[RUN]

App code meets this product through typed names of its variables, and through a library it imports only where it has background work.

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

- Connection values reach a process as environment variables, one per property: `ZIRBANA_<KEY>_<PROPERTY>` (`ZIRBANA_DB_URL`)
- Settings reach it as `ZIRBANA_<SETTING>` (`ZIRBANA_LOG_LEVEL`)
- Keys and setting names are written in upper case, words joined by one underscore (`logLevel` is `LOG_LEVEL`), never `__`
- Prefixes keep every name clear of `PATH`, `HOME`, and an app's own variables
- Any language reads those variables with no library, and each app's file types them from what its declaration requested

Each category has one list of properties every member emits:

| [INDEX] | [REQUEST]                   | [PROPERTIES]                                                                                        |
| :-----: | :-------------------------- | :-------------------------------------------------------------------------------------------------- |
|  [01]   | `postgres`                  | `HOST`, `PORT`, `USER`, `PASSWORD`, `DATABASE`, `URL`, `POOL_URL`, `READ_URL`, `TLS`                |
|  [02]   | `clickhouse`                | `HOST`, `PORT`, `USER`, `PASSWORD`, `DATABASE`, `ENDPOINT`, `TLS`                                   |
|  [03]   | `bucket`                    | `ENDPOINT`, `REGION`, `BUCKET`, `ACCESS_KEY_ID`, `SECRET_ACCESS_KEY`, `PUBLIC_URL` if public, `TLS` |
|  [04]   | `cache`, `kv`               | `HOST`, `PORT`, `USER`, `PASSWORD`, `PREFIX`, `URL`, `TLS`                                          |
|  [05]   | `queue`, `receive`, `audit` | `STORE`, `URL`, `NAME`, `TLS`                                                                       |
|  [06]   | `stream`                    | `STORE`, `URL`, `NAME`, `APP`, `TLS`                                                                |
|  [07]   | `mail`                      | `STORE`, `URL`, `NAME`, `FROM`, `TLS`                                                               |
|  [08]   | `identity`                  | `ISSUER`, `DISCOVERY_URL`, `JWKS_URL`, `AUDIENCE`, `TLS`                                            |
|  [09]   | `authorization`             | `URL`, `STORE_ID`, `MODEL_ID`, `TOKEN`, `TLS`                                                       |
|  [10]   | `devices`                   | `URL`, `ROOT`, `PROVISIONER`, `PROVISIONER_KEY`                                                     |
|  [11]   | `webhooks`                  | Send link, and `ENDPOINT` and `TOKEN` of the relay's management API                                 |
|  [12]   | `push`                      | Send link, and `VAPID_PUBLIC_KEY`                                                                   |
|  [13]   | `<vendor>.events`           | `API_KEY` of its vendor, where the vendor makes no scoped key                                       |
|  [14]   | `keys`                      | `URL`, `TOKEN` of the gateway's management API                                                      |
|  [15]   | `inference`                 | `URL`, `KEY` of the inference gateway                                                               |
|  [16]   | `mqtt`                      | `HOST`, `PORT`, `USER`, `PASSWORD`, `TLS`                                                           |
|  [17]   | `updates`                   | `URL`, `TOKEN` of Mender's management API, `DEVICE_URL`, `TENANT_TOKEN`, `ARTIFACT_KEY`             |
|  [18]   | `sms`                       | Send link, and `FROM`, its environment's number                                                     |
|  [19]   | `webhook`                   | `URL` its partner sends to, `SECRET` its partner signs with                                         |
|  [20]   | `flags`                     | `URL` of flagd's OFREP endpoint, `SELECTOR` of its flag set                                         |
|  [21]   | `sqlite`                    | `PATH` of its database file                                                                         |
|  [22]   | Process                     | `HOST`, `PORT`, `URL`                                                                               |

- Send links are `STORE`, `URL`, `NAME`, and `TLS`, and a request receiving events adds its queue's link as `EVENTS_STORE`, `EVENTS_URL`, `EVENTS_NAME`, and `EVENTS_TLS`
- `POOL_URL` is pooled, `READ_URL` is a read-only role, equal in host to `URL` until a standby exists
- Signed buckets add `SIGN_URL` and `SIGN_TOKEN`, and `SIGN_TOKEN` is a credential
- Database URLs are `postgresql://<user>:<password>@<host>:<port>/<database>`, naming their TLS mode
- Cache and key-value URLs are `redis://<user>:<password>@<host>:<port>`, `rediss://` where `TLS` is `true`
- `TLS` is `true` or `false`, `PORT` is a whole number from 1 to 65535, and every other property is text
- `REGION` of a self-hosted bucket is `us-east-1`
- Sign-in clients of `identity` add `CLIENT_ID`, `CLIENT_SECRET`, `CALLBACK`, and `SCOPES`, and a public client holds no `CLIENT_SECRET`
- Native clients add `NATIVE_CLIENT_ID`, and a key naming another app's process where both hold `identity` adds `AUDIENCE`, `CLIENT_ID`, and `CLIENT_SECRET`
- `STORE` of a queue or a stream is `postgres`, and `URL` of a queue names its home for its receiver and for a sender with no PostgreSQL request
- `URL` of a queue names, for any other sender, the database of its first PostgreSQL request by key, one for every queue it sends to
- Under `exec` a process on this computer receives `127.0.0.1` and each part's published port in `HOST`, `PORT`, and every URL
- Process `URL` is `http://<host>:<port>` for an HTTP port and `tcp://<host>:<port>` for a `{ tcp }` port, the drawn port under `local`
- Every process receives OpenTelemetry's own variables under their standard names, and a container's `env` stating an `OTEL_` name keeps its own

### [05.2]-[APP_FILE]

Each command that starts from the definition writes one file per app, in its base's language, inside a folder that holds a `.gitignore` of `*`:

| [INDEX] | [BASE]   | [FILE]                                         | [READ_AS]                                                   |
| :-----: | :------- | :--------------------------------------------- | :---------------------------------------------------------- |
|  [01]   | `node`   | `<rootDir>/zirbana/resources.ts`               | `import { resources } from './zirbana/resources.ts'`        |
|  [02]   | `python` | `<package>/zirbana/__init__.py`                | `from <package>.zirbana import resources`                   |
|  [03]   | `dotnet` | `zirbana/Zirbana.g.cs` beside the project file | `Resources.Load(builder.Configuration)`, `Resources.Load()` |
|  [04]   | `rust`   | `backend/mod.rs` beside the crate root         | `#[rustfmt::skip] mod backend;`                             |

Every file:
- Exports `resources()`, read at its call, holding one record per `needs` key and each setting, and `fixtures`, each key's declared part value
- `resources()` fails once, naming every variable missing or malformed
- Records hold values alone and import no store client: app code builds each client it chooses, owns it, and closes it
- Records printed or logged show no password, URL, key, or secret, and app code reads each as plain text
- Cache records hold their key prefix, which app code passes to its client or writes before each key
- Bucket records hold path-style addressing where their language's client needs it, and TypeScript's the checksum setting of a presigned upload
- Names the declaration lacks, another app's or a misspelling, fail at their access in any program
- Keys any language's file reserves (`toJSON`, a Python or Rust keyword, a C# member) are refused at check for every app
- Keys of `needs` and `settings` open with an ASCII letter, then ASCII letters and digits
- Each file is written from the document alone, so an app in another language than its definition reads it the same way
- Each file is stale from an edit of its app's declaration until the next command, and a fresh clone lacks it until one runs
- No project commits one, image builds take each from the engine, and each file's header marks it generated

Per language:
- TypeScript apps find the file under the folder their `tsconfig.json` names as `rootDir`, or under their own folder where it names none
- Python apps import `<package>.zirbana`, a folder inside the package their build backend builds, under `src/` or at their folder's root
- C# apps compile `Zirbana.g.cs` through the SDK's default glob, its `public sealed` records in the app's root namespace, with no `using`
- .NET configuration reads each variable as one flat key (`builder.Configuration["ZIRBANA_DB_URL"]`), since `__` alone forms a section
- C# records give connection strings Npgsql and both Valkey clients read, and a project other than `.csproj` takes no file
- Rust apps with a library declare `#[rustfmt::skip] pub mod backend;` in the library's root, which their integration tests reach
- `backend/mod.rs` uses `std` alone, documents every item, and passes `-D warnings` and `missing_docs`
- Rust `resources()` returns `Result<Resources, Unset>`, and an app whose package, dependency, or module is named `backend` is refused

### [05.3]-[WORKER]

Workers are background work of any program, built from one import, for a backend declared here and a program with no backend alike:

```typescript
// apps/portfolio/src/work.ts
import { memory, queue, run, schedule, stream, worker } from '@zirbana/worker';
import { resources } from './zirbana/resources.ts';

const r = resources();
const uploads = queue<Upload>(r.uploads);
const jobs = queue(r.jobs);
const drafts = memory<Draft>();

const resize = worker('resize', { source: uploads, handle: shrink, timeout: '2m', retry: { attempts: 5, cap: '5m' } });
const audit = worker('audit', { source: stream<Event>(r.events, { from: 'start' }), handle: record });
const nightly = worker('nightly', { source: schedule('0 3 * * *', { into: jobs }), handle: cleanup });
const thumbs = worker('thumbs', { source: drafts, handle: draw, concurrency: 4 });

await run(resize, audit, nightly, thumbs);
```

Sending, from any process:

```typescript
// apps/portfolio/src/server.ts
import { queue, send } from '@zirbana/worker';
import { resources } from './zirbana/resources.ts';

const uploads = queue<Upload>(resources().uploads);
await send(uploads, { id: '<id>' }, { key: '<id>', delay: '10s' });
```

| [INDEX] | [FIELD]       | [STATES]                                                     | [DEFAULT]                |
| :-----: | :------------ | :----------------------------------------------------------- | :----------------------- |
|  [01]   | `source`      | Where work comes from                                        | Required                 |
|  [02]   | `handle`      | Function doing one piece of work, given it and a context     | Required                 |
|  [03]   | `concurrency` | Pieces running at once                                       | 1                        |
|  [04]   | `timeout`     | Time one piece can take, through its language's cancellation | None, its lease renewed  |
|  [05]   | `retry`       | `{ attempts, cap }` of a doubling delay from one second      | 5 attempts, 5 minute cap |
|  [06]   | `partition`   | `{ concurrency, rate }` of each partition across replicas    | No cap per partition     |
|  [07]   | Hooks         | Functions called around each piece of work                   | None                     |

Library:
- Worker library is its own package: `@zirbana/worker` on npm, `zirbana-worker` on PyPI and crates.io, `Zirbana.Worker` on NuGet
- It depends on nothing else of this product, and its link to a backend is plain data
- Links of a queue are `{ store, url, name }` and of a stream `{ store, url, name, app }`, read from their variables or from the app file, and `store` is `postgres`
- `queue({ store: 'postgres', url: '<address>', name: 'uploads' })` states a link in a program with no backend
- Engine installs a queue's SQL in a backend, and the library's own `install` call in a program with no backend
- Payload types are stated where each language wraps a queue, with JSON on the wire, and no schema crosses languages
- `worker` is the same import in each language over one shared core, with identical behavior in TypeScript, Python, C#, and Rust

Work:
- `send` takes a dedup key (`key`) that merges a send into the waiting job holding that key, and a `delay`
- `send` also takes `partition`, naming whose work it is, and `priority` from 1 to 4, 1 leased first and the default
- `retention` of a queue request states how long finished and dead work is kept, 7 days by default
- `zirbana.send` is one SQL function, so a process can send without the library, inside its own transaction on any of its app's databases
- Handler contexts hold its id, delivery, and attempt
- Handlers complete their work, ask for a retry after a delay, or fail it without retry
- Work past its attempts is kept dead for its queue's `retention`
- `timeout` reaches a handler as its language's own cancellation, lease renewal stops when it passes, and the old handler can still run
- `run(...)` resolves once every worker shuts down after `TERM` or `INT`, and rejects with the first unrecoverable refusal, naming it

Durable steps:
- `ctx.step(name, ...)` keeps a step's first result and returns it to every replay
- `ctx.sleep(duration)` fixes its deadline at its first call, and `ctx.wait(name, { timeout })` waits for an event, its `timeout` required
- `emit(queue, name, payload)` wakes a waiting run as `send` enqueues, and `zirbana.step` saves a step in app SQL
- `ctx.key(name)` gives a key stable across replays of one job
- `ctx.patched(name)` answers `true` on a run's first pass and `false` on a replay recorded before it, so a release changes a run's steps
- `ctx.spawn(name, queue, payload)` sends a child run once, and `ctx.join(children, { timeout })` waits for each child's outcome
- Sleeps or waits that suspend their run end their handler with no completion, and the run resumes later
- Replays whose steps differ from their record end as `diverged`, sent to their dead place

What a consumer never writes, since the library's core holds it once for every language:
- Polling, leases, and acknowledgment: a crash returns work and success removes it, and a handler can see one message twice
- Retry with backoff, a limit, and a dead place for work that keeps failing
- Two-phase shutdown that finishes work in progress within a grace period when a process is told to stop
- Limits on how much runs at once, and time limits per handler
- Trace context: each message holds `traceparent`, and each language's layer opens its span through its own OpenTelemetry API
- Transfer between databases and retention, which the engine runs
- Sizes of reads, transfers, and retention passes, which follow each handler's rate and the server's memory

### [05.4]-[SOURCES]

One builder serves every kind of worker, and `source` is the one field that differs:

| [INDEX] | [SOURCE]   | [WORK_ARRIVES_AS]                   | [NEEDS]                          | [PROMISES]                                     |
| :-----: | :--------- | :---------------------------------- | :------------------------------- | :--------------------------------------------- |
|  [01]   | `queue`    | Messages, each handed to one worker | Queue link, or `memory()`        | At least once, no order, renewed lease         |
|  [02]   | `stream`   | Log entries, from a kept position   | Stream link                      | Replay from a position, ordered for one reader |
|  [03]   | `schedule` | Times, each a message of `into`     | Cron expression and `into` queue | Each slot enqueued once, at any replica count  |

- `memory()` returns a queue with no store: the same fields, promises, steps, and waits, with no durability, for tests and programs with no backend
- One worker reads one queue in one program, and a second worker on that queue or one over a queue another app receives is refused by name
- `schedule(cron, { into })` enqueues into a queue that belongs to its worker alone, deduplicated per time slot
- `cron` is the first argument of `schedule` and `from` an option of `stream`, so no worker states a cron on a queue or a `from` on a schedule
- `into` takes a queue, `queue(link)` or `memory()`
- Cron expressions have five fields and no seconds, read in UTC, and a schedule enqueues only its newest slot, with no catch-up
- Schedules over a `memory()` queue fire inside one process alone
- Stream workers read as group `<app>/<name>`, and `stream(link, { from })` states where a new group begins: `'start'` by default, or `'end'`
- `from` acts once, when its group is new, and a later change of it moves no group
- `concurrency` above one on a `stream` source is refused
- Under replicas a queue lease is per message, a schedule slot is enqueued once, and all but one replica of a stream worker idle
- Workers are correct under replicas with no knowledge of replicas, on a machine and in a cluster alike
- Options a member cannot honor are refused by name
- Vendor events are a queue the relay fills, verifying each inbound webhook and committing it once per subscribing queue
- No app's server verifies a webhook

Where a worker runs is a second choice, and handlers never change with it:

| [INDEX] | [RUNS_AS]                        | [STARTED_BY]                              | [KEPT_BY]                                       |
| :-----: | :------------------------------- | :---------------------------------------- | :---------------------------------------------- |
|  [01]   | Its own process                  | `run(...)`, as a process row of an app    | Docker on a machine, a workload under a cluster |
|  [02]   | Inside another process           | `run(...)` beside a server in one program | Whatever keeps that process                     |
|  [03]   | Program on a host with no Docker | `run(...)`, in a daemon's `command`       | Its host's supervisor                           |

- Process rows state that a process exists, and nothing of a worker's schedule, queue, or stream reaches a deploy

## [06]-[TEST]

```typescript
import { postgres } from 'zirbana';
import { fixture } from 'zirbana/test';

await using db = await fixture(postgres({ extensions: ['vector'] }));
```

Tests of an app ask by a key of that app's `needs`, in that app's language:

```typescript
import { fixture } from 'zirbana/test';
import { fixtures } from './zirbana/resources.ts';

await using db = await fixture(fixtures.db);
await using own = await fixture(fixtures.db, { instance: 'own' });
```

C#, in a test project that references the app's project, under xUnit v3:

```csharp
namespace Api.Tests;

public sealed class DbTests
{
    [Fact]
    public async Task HoldsVectors()
    {
        await using var db = await Fixture(Fixtures.Db);
        await using var host = new WebApplicationFactory<Program>().WithWebHostBuilder(b => { foreach (var (name, value) in db) b.UseSetting(name, value); });
    }
}
```

Python and Rust:

```python
def test_holds_vectors() -> None:
    with fixture(fixtures.db) as db:
        pool(db)
```

```rust
#[tokio::test]
async fn holds_vectors() -> Result<(), Box<dyn std::error::Error>> {
    let db = zirbana::test::fixture(backend::fixtures::DB)?;
    pool(&db).await?;
    Ok(())
}
```

- Fixtures are the same part value an app declares, started from the same image, for the block of test code that binds it
- Fixtures live from their line to the end of their block, and are released there when the test passes, fails, or throws
- Its binding is the language's own: `await using` in TypeScript and C#, `with` in Python, and a binding dropped at its block's end in Rust
- One line serves every runner: Vitest, `node:test`, Bun, and Deno; pytest and unittest; xUnit, MSTest, and TUnit; `cargo test` and nextest
- `fixture` is the one export of `zirbana/test`, takes no scope, and no runner's fixture, hook, or plugin enters a test
- No fixture outlives its test, so no test sees rows, keys, or objects another test left
- Engine starts and removes each, and no second container library enters a project
- `fixtures.<key>` of an app's file is that key's declared part value, plain data, in every language, its `structure` folder written from the definition's folder
- Fixtures read their `structure` folder from the definition's folder, from any folder under it a test runs in, a build output included
- Fixtures answer values a test passes where app code passes a record of `resources()`
- Fixture values fit a TypeScript interface, build Python's record class, reach a C# host through `UseSetting`, and build a Rust record through `read`
- C# tests sit in `namespace <App>.Tests;` and read `Fixtures` of their app's file with no `using`
- `fixture` and its engine arrive with `zirbana` as a development dependency, in every language
- `postgres` fixtures are a fresh database per test on one server per test run, made from a template
- `instance: 'own'` gives a fixture a server of its own, for a test that stops a server or cuts its network
- Servers and templates of a run are removed after its last test process ends, and a killed test process leaves nothing

## [07]-[LANGUAGES]

Projects write their definition in one language, TypeScript, Python, C#, or Rust, and their apps can be in any:

```python
# backend.py
from zirbana import app, backend, digitalocean, environment, machine, node, postgres

web = machine("web", digitalocean.server(size="<plan>", region="<region>"))
portfolio = app("portfolio", node("./apps/portfolio"), needs={"db": postgres(extensions=["vector"])})
site = backend("<name>", apps=[portfolio], environments=[environment("production", machines=[web])])
```

```csharp
#!/usr/bin/env dotnet
#:package Zirbana@<version>
var web = Machine("web", Digitalocean.Server(size: "<plan>", region: "<region>"));
var portfolio = App("portfolio", Node("./apps/portfolio"), needs: new() { ["db"] = Postgres(extensions: ["vector"]) });
Emit(Backend("<name>", apps: [portfolio], environments: [Environment("production", machines: [web])]));
```

```rust
// backend.rs
use zirbana::{App, Backend, Environment, Postgres, app, backend, digitalocean, emit, environment, machine, node, postgres};

fn main() {
    let web = machine("web", digitalocean::server(digitalocean::Server { size: "<plan>".into(), region: Some("<region>".into()) }));
    let db = postgres(Postgres { extensions: vec!["vector".into()], ..Default::default() });
    let portfolio = app("portfolio", node("./apps/portfolio", Default::default()), App { needs: [("db".into(), db)].into(), ..Default::default() });
    let production = environment("production", Environment { machines: vec![web], ..Default::default() });
    emit(backend("<name>", Backend { apps: vec![portfolio], environments: vec![production], ..Default::default() }));
}
```

Document each of them writes:

```json
{
    "schema": "<version>",
    "backend": "<name>",
    "apps": [{ "id": "app:portfolio", "source": { "node": { "folder": "./apps/portfolio" } }, "needs": { "db": { "postgres": { "extensions": ["vector"] } } } }],
    "environments": [
        {
            "id": "environment:production",
            "machines": [{ "id": "machine:web", "capacity": { "digitalocean.server": { "size": "<plan>", "region": "<region>" } } }]
        }
    ]
}
```

Definitions:
- Definitions are modules whose backend value their declaring package's runner writes as one document, the whole contract of a language
- Engine runs `backend.ts`, whose default export is the backend, or `backend.py`, whose one module-level value `backend(...)` returned is the backend
- Engine runs `backend.cs` and `backend.rs`, whose backend is the value of their one `Emit` or `emit` call, and a folder holding more than one definition is refused
- C# definitions are one-file programs opening `#!/usr/bin/env dotnet`, then `#:package Zirbana@<version>`, since .NET warns CA2266 at a file-based entry point with no `#!`
- `Zirbana` brings its static usings, so a one-file definition calls `Machine`, `App`, and `Emit` with no `using` line
- C# definitions enter no app's project file, and `#:include <file>` takes an app's value from a file beside its app's code
- `backend.rs` at the repository root is the example `backend` of the root package, `[[example]] name = "backend" path = "backend.rs"`
- Rust definitions take `zirbana` as a development dependency, which an example reaches and no production build takes
- `#[path = "apps/<app>/app.rs"] mod <app>;` takes an app's value from a module beside its app's code
- Rust builders take positional fields as arguments and options as one record of their builder, written with `..Default::default()`
- Commands reach the engine through each language's runner: `npx zirbana plan`, `uv run zirbana plan`, `dotnet backend.cs plan`, `cargo run --example backend -- plan`
- Each declaring package follows its language's naming, and a field named by a keyword takes its language's escape (`@public` in C#)
- Python lists are plain sequences (`command=["exporter"]`), and an empty list where one item is required is refused at its path
- Every builder of every language is generated from one set of types, so a field, default, or closed set of words cannot differ
- Documents hold the release that printed them, and the engine refuses any release but its own
- Refused documents name the path of the field at fault, and the file and line of the source that wrote its value, in every declaring language
- Vendor values print as their module, a dot, and their builder (`"digitalocean.server"`), with their fields or as that text alone

App code in Python and C#, reading the same names the TypeScript sketches read:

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

```csharp
using static Zirbana.Worker.Workers;
var r = Resources.Load();
var uploads = Queue<Upload>(r.Uploads);
var resize = Worker("resize", source: uploads, handle: Shrink, timeout: "2m", retry: new(attempts: 5));
await Send(uploads, new Upload("<id>"), key: "<id>", delay: "10s");
await Run(resize);
```

- Python apps import `<package>.zirbana`, since a relative import runs inside a package alone
- Python spells a stream's `from` as `from_`, its keyword's escape (`stream(r.events, Event, from_="end")`), and C# and Rust spell it `from`
- Rust programs use the worker crate directly on a stable toolchain, with no binding between it and the core

## [08]-[DELIVERY]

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

- Workflow file is one GitHub Actions file that plans on a pull request and applies on a merge, in YAML since GitHub accepts no other form
- `generate` writes it and `actions.lock`, the lockfile of its actions' pinned commits, and the plan run fails where the workflow file is stale
- Its jobs are `check` on a pull request, `preview` of each copy, `release-<environment>` on a merge, a daily `maintain-<environment>`, and `rollback`
- CI joins the backend's tailnet by Tailscale's workload identity federation with no stored Tailscale secret
- CI holds repository secrets `ZIRBANA_AGE_KEY`, the state vendor's credential, and `DOPPLER_TOKEN` under `doppler.project()`
- First applies run from a person's computer, and make the GitHub App the relay and the outside probe act through
- Release jobs run on their environment's `github.runner()` daemon where one exists, else on a hosted runner of their machines' architecture
- Releases replace each batch start first: new containers pass their `ready` gate before any proxy sends them a request
- Every proxy then drops the old containers from its routes, and their open requests and streams run on until `stop.drain` passes
- Old containers then take their `stop` signal, closing WebSockets, event streams, and HTTP/2 connections by each protocol's own close
- Clients of those connections reconnect to the new containers
- Each batch is watched for a firing alert naming its new instances, a failing watch returning every batch to the replaced release
- `maintain-<environment>` plans every unit daily and keeps one `Drift in <environment>` issue, opened at the first drift and closed by a clean run
- Alerts open one issue per alert group in the definition's repository, and `oncall` destinations receive each alert of severity `page`

## [09]-[CONSUMER_LAYOUT]

Everything of this product inside a consuming repository:

```text
<repository>
├── backend.ts                        # network, forms, environments
├── <manifest>                        # zirbana as a development dependency
├── apps
│   └── <app>
│       ├── app.ts                    # this app: source, needs, settings, processes
│       ├── <manifest>                # worker package, where this app receives or sends work
│       ├── sql                       # wanted structure of this app's database, where it has one
│       └── src                       # app code, and the app file's folder the engine writes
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

Python and Rust, in an app, and Rust's root package beside `backend.rs`:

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

# Cargo.toml at the repository root
[[example]]
name = "backend"
path = "backend.rs"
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

- `zirbana` holds declaring, test fixtures (`zirbana/test`), the CLI, and the engine, as a development dependency
- Worker package is a production dependency of an app that receives or sends work alone
- Apps with no workers add no production dependency, and such a C# app's project file names nothing of this product
- Engine arrives inside `zirbana` in every language, and no install script runs
- On npm it is a per-platform package beneath `zirbana`, run as `npx zirbana`
- On PyPI it is the binary inside one platform wheel, run as `uv run zirbana`
- On NuGet `Zirbana` is one library package holding the engine, a C# definition runs as `dotnet backend.cs plan`, and no .NET tool is installed
- On crates.io `zirbana` fetches its pinned engine release at first use, since crates.io holds no binary and Cargo puts no dependency's binary on `PATH`
- C# definitions name `Zirbana` by their `#:package` line, and a C# test project adds it with `PrivateAssets="all"`
- Engine writes no `.gitattributes` into a consuming repository
