# [SHAPE]

Teams write one definition, `backend.ts` or `backend.py`. It lists the apps with what each one needs, and the environments with the machines and services that supply it. From the same declarations the engine generates the code through which an app reads its connections, and the databases its tests start.

## [01]-[DEFINITION]

TypeScript exports the backend as default, Python as `project`. Each builder takes the name and required values first. Options follow in one object in TypeScript and by keyword in Python.

```ts
import { app, backend, environment, instance, machine, node, postgres, queue, receive, secret, ssh } from 'zirbana';

const orders = queue('orders');

const shop = app('shop', node('./shop'), {
    resources: { db: postgres({ structure: './sql' }), orders },
    settings: { currency: 'EUR', paymentKey: secret() },
    processes: { web: { entry: ['node', 'server.ts'], port: 8080 } },
});

const mail = app('mail', node('./mail'), {
    resources: { db: postgres(), orders: receive(orders), shop },
    processes: { worker: { entry: ['node', 'worker.ts'] } },
});

const host = machine('web', ssh({ host: '203.0.113.7' }));
const primary = instance('postgres', 'primary', { serves: [shop, mail] });

export default backend('studio', shop, mail, environment('production', host, primary));
```

```python
from zirbana import app, backend, environment, machine, node, postgres, ssh

shop = app(
    "shop",
    node("./shop"),
    resources={"db": postgres(structure="./sql")},
    processes={"web": {"entry": ["node", "server.ts"], "port": 8080}},
)
host = machine("web", ssh(host="203.0.113.7"))

project = backend("studio", shop, environment("production", host))
```

Names such as `'shop'` identify what is deployed, whatever the variable or file is called. Changing one declares a new object, unless [`aliases`](design/definition.md) states the former address. The engine reports mistakes together, each with its file and line.

### [01.1]-[APPS]

Each app is a source with processes, resources and settings. Source paths start at the folder of the definition, `structure` and `queries` at the folder of the app.

| [INDEX] | [SOURCE]                          | [BUILT_FROM]                                    | [DEFAULT_COMMAND]    |
| :-----: | :-------------------------------- | :---------------------------------------------- | :------------------- |
|  [01]   | `node('./shop')`                  | Package folder locked by pnpm, npm, Yarn or Bun | `npm start`          |
|  [02]   | `python('./shop')`                | Project folder of a uv workspace                | None, state `entry`  |
|  [03]   | `dotnet('./Shop/Shop.csproj')`    | .NET project file                               | None, state `entry`  |
|  [04]   | `rust('./shop', { bin: 'web' })`  | Crate folder of a Cargo workspace               | `bin`                |
|  [05]   | `files('dist', node('./site'))`   | Folder in that project, or in the repository    | File server on 8787  |
|  [06]   | `image('<name>@sha256:<digest>')` | Existing image                                  | Command of the image |

Without `processes`, an app runs one process named `web` with that command and, except for `files`, without a port. Stating `processes` replaces it. The number in `port` reaches the program as `PORT`, and the program must listen on all interfaces of its container.

`up` publishes a stated port on `127.0.0.1` of the laptop, so each number can appear once in a backend. A named environment publishes it on `127.0.0.1` of the machine until a [route](design/routes.md) reaches the process. Without a route, a release has to stop the old container before the new one can take the port. [Tasks](design/processes.md) run once per release, or once for a new database.

`resources` maps keys to requests. The key gives the app its connection, so `db` becomes `getDb()`.

- `postgres()`, `cache()`, `kv()` and `stream()` belong to the app that states them. The same request in another app is another database
- `bucket('media')` and `queue('orders')` are shared by all apps that state the name, with the same options. Without a name they belong to the app
- Exactly one app states `receive(orders)`. The others send, and [messages](design/jobs-and-streams.md) are stored in the database of the receiver
- Another app, such as `shop` above, gives its address as `getShop().url`. Both run on one machine, and the plan refuses placement that parts them

`settings` are text, whole numbers or booleans in the definition, or `secret()`. Secrets come from the shell that runs the engine, `ZIRBANA_APP_SHOP__PAYMENT_KEY` in this example. With `hosted: [doppler.project()]`, a named environment reads the same names from [Doppler](design/security.md) and no longer from the shell. `up` and `exec` always read the shell.

`node('./shop', { env: { MODE: 'standard' } })` sets a variable during the build. Its value stands in the image, which all environments share, so state secrets and values that differ between environments as settings.

### [01.2]-[ENVIRONMENTS]

Environments hold machines, instances, routes, containers, daemons, disks, networks, telemetry and backups in any order, and one object with options. Each runs all apps unless `apps` lists some.

Each PostgreSQL, cache, key-value and object storage request gets a server of its own, and the plan counts 512 MiB of memory for each PostgreSQL server. `instance('postgres', 'primary', { serves: [shop, mail] })` puts the databases of both apps on one server, where each keeps its own login and data. An instance without `serves` takes every request of its kind that no other instance names. Decide this before the first `apply`, as the engine refuses a definition that moves recorded data to another server.

Plans choose a machine for each process and server from memory, processors, disk, price and private connections.

- `place(shop, { on: host, replicas: 2 })` limits the machines and sets the number of copies. `replicas: 'each'` runs one on each machine
- `override(shop, { settings: { currency: 'USD' } })` changes plain settings in one environment, with a value of the same type
- `hosted` selects a supplier for a kind of service, for all environments on `backend` or for one. `selfHosted: ['redis']` replaces Valkey on machines
- `state` on `backend` and `backups(...)` in an environment name a [store](design/definition.md) each

### [01.3]-[LOCAL_DEVELOPMENT]

`up` starts all apps on one computer. It ignores the environments with their machines, hosted services, routes and overrides. Here too each request gets its own server. To share one, or to add containers, daemons or PostgreSQL settings, pass `local(...)` to `backend`.

```ts
const development = local(instance('postgres', 'development', { serves: [shop, mail] }));
```

[Development](design/development.md) describes sessions, and what keeps running or keeps its data after one.

### [01.4]-[REFERENCES]

Pass the value a builder returned wherever another one refers to it. Apps stand for their only process in `route`, `place` and `resources`. When an app has more than one, name it as `shop.processes.web` in TypeScript or `shop.processes["web"]` in Python.

Rust builds the same [document](../crates/definition/project/README.md) with its library. .NET runs an existing definition through [Zirbana.Engine](../sdks/dotnet/Zirbana.Engine/README.md).

## [02]-[UNSUPPORTED_CHOICES]

Definitions accept these choices, and a deployment does not carry them out. `plan` gives the reason. Where the environment is held back, `apply` changes nothing, also when you name single apps. Otherwise it withholds what uses the choice and deploys the rest.

| [INDEX] | [CHOICE]                                                     | [REASON]                                               | [HELD_BACK]      |
| :-----: | :----------------------------------------------------------- | :----------------------------------------------------- | :--------------- |
|  [01]   | `identity()`, `route('identity')`                            | No identity provider runs. `up` refuses it too         | Environment      |
|  [02]   | `volume(...)`, `volume` of an instance                       | Services get volumes of their own. `up` refuses it too | Environment      |
|  [03]   | `existing`, `adopt` of a container or daemon                 | Neither can be taken over. `up` refuses it too         | Environment      |
|  [04]   | `existing`, `adopt` of an instance on a machine              | Runs in a container. Works for a hosted server         | Environment      |
|  [05]   | `existing` of a Cloudflare tunnel                            | Engine writes its routes. Use `adopt`                  | Environment      |
|  [06]   | `scheduling: 'cluster'`                                      | Workloads run on Docker Engine alone                   | Environment      |
|  [07]   | `selfHosted: ['rustfs']` with a bucket                       | Machines run SeaweedFS                                 | Environment      |
|  [08]   | `major` of an instance on a machine                          | One version is pinned, 19 for PostgreSQL               | Environment      |
|  [09]   | Route without `ingress`, stated or from `zone`               | No machine is chosen to answer                         | Environment      |
|  [10]   | `logs` of a daemon, `after` between scopes                   | `systemd` has neither                                  | Environment      |
|  [11]   | `aws.rds`, `azure.flexibleServer`, `google.cloudSql`         | Prices only                                            | Apps that use it |
|  [12]   | `objectStorage` of AWS and Cloudflare, `digitalocean.spaces` | No bucket is created                                   | Apps that use it |
|  [13]   | `digitalocean.postgres` with `structure`, queue or stream    | Plain databases only                                   | Apps that use it |
|  [14]   | New `digitalocean.postgres` server with extensions           | Its extensions are unknown before the order            | Apps that use it |
|  [15]   | Machine without image, `order`, `existing` or `adopt`        | Prices only                                            | What runs there  |
|  [16]   | `staticRoute` in a `vpc` without `provider`                  | Needs a cloud network                                  | That network     |
|  [17]   | Private route, ingress machine in no `vpc` subnet            | Nothing listens, and the plan does not say so          | Nothing          |
|  [18]   | Backups of buckets, `kv` and hosted databases                | Left out, and the plan lists them                      | Nothing          |
|  [19]   | `retireMachine` of a Hostinger server                        | Cancel it at Hostinger                                 | Its removal      |

On a Mac, `up` refuses the daemon settings `launchd` lacks: `attempts`, `ready: 'notify'`, a stop signal other than `TERM`, `after`, and limits of `memory` and `cpus`.

## [03]-[APP_ACCESS]

`zirbana generate` writes a file into each app with a reader for each resource and setting, and `up` and `exec` do so before they start the app. Importing it opens no connection and reads no variable. [Definition](design/definition.md) lists the file of each language.

```ts
import postgres from 'postgres';
import { getDb, queries } from './zirbana/resources.ts';

const sql = postgres(getDb().poolUrl);
const messages = await queries.db.search(sql, 'hello');
```

```python
import psycopg
from shop.app_resources import get_db, queries

with psycopg.connect(get_db().pool_url) as db, psycopg.RawCursor(db) as cursor:
    messages = cursor.execute(*queries.db.search("hello")).fetchall()
```

Rust reads the database with `resources::DB.read()?` and C# with `Resources.Db.Read()`. Readers fail when their variables are missing. `zirbana exec app:shop -- <command>` starts the services of the app and runs a program with those variables.

Databases come with a URL for each use. `poolUrl` goes through a transaction pool and suits request handlers and workers. `url` is a direct connection for `LISTEN`, advisory locks and other session state. `readUrl` signs in to the same server with a role that can only read.

Node and Python apps can keep SQL in files. `queries: './queries'` turns each `<name>.sql` into one typed function with the parameters `$1`, `$2` and so on. Generation needs Docker. It prepares each statement as the app's own login in a temporary database with the app's tables and extensions, and never contacts a deployed one. In Node, pass a Postgres.js client or transaction and give duplicate result columns distinct aliases. In Python, pass the result to a Psycopg raw cursor.

- Start each Redis key and channel with the generated `prefix`. The login cannot use any other
- Pass `forcePathStyle` and `requestChecksumCalculation` of a bucket to the S3 client beside its endpoint and credentials, as suppliers differ
- Send jobs inside a transaction of the app and receive them in a process, with [`send` and `work`](design/jobs-and-streams.md)

## [04]-[TESTS]

`fixture` gives a test a real PostgreSQL database with the tables, settings and extensions the app declares. The database is deleted when the scope ends, also after a failed test.

```ts
import { fixture } from 'zirbana/testing';
import { fixtures } from './zirbana/resources.ts';

await using db = await fixture(fixtures.db);
```

```python
import psycopg
from shop.app_resources import fixtures, queries
from zirbana.testing import fixture

with fixture(fixtures.db) as db, psycopg.connect(db.pool_url) as conn, psycopg.RawCursor(conn) as cursor:
    messages = cursor.execute(*queries.db.search("hello")).fetchall()
```

- C# takes the resource itself, as in `await engine.FixtureAsync(Resources.Db)` of [Zirbana.Engine](../sdks/dotnet/Zirbana.Engine/README.md)
- Fixtures share one server, each with its own database. Ask for a server with `instance: 'own'` to count connections or change logins
- Pass `postgres({ extensions: ['pg_trgm'] })` in place of a generated fixture for a database without an app
- Tests run from any folder of a project where `zirbana generate` ran. Elsewhere, pass an `Engine` with its `directory`
- Only PostgreSQL has fixtures. For the other services, run the tests under `zirbana exec app:shop -- <command>`
