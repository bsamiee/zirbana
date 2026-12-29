# [DEFINITION]

[SHAPE](../SHAPE.md) shows what a team writes. Each declaration names an object or a request. References link declarations before a plan selects servers, reads accounts or resolves connections.

## [01]-[EVALUATION]

Project commands start at the working directory or `-C` and search upward. The nearest directory with a regular `backend.ts`, `backend.py`, `backend.cs` or `backend.rs` becomes the project root. A directory with two of them is ambiguous.

Definition evaluation runs `node` for TypeScript's default export, `python3` for Python's `project`, `dotnet run` for a C# file or `cargo -Zscript` for a Rust file. Each evaluator writes a document, its source positions and a [report of what it read](#012-reads).

Node loads `ZIRBANA_EVALUATOR` or `zirbana/evaluation`. The [standalone evaluator](../../README.md#01-start) supplies `zirbana` when the project has no local copy. For Python, install the [SDK](../../sdks/python/zirbana/README.md) where `python3` can import `zirbana.evaluation`.

C# files name [their package](../../sdks/dotnet/Zirbana.Definition/README.md) themselves, and NuGet restores it. `RestoreAdditionalProjectSources` adds the folder of the private bundle as a source. The .NET SDK compiles a file again after it changed and otherwise starts the last build. As parallel starts would write one build output, evaluations of a project wait for each other.

Rust files name [`zirbana-declarations`](../../crates/definition/declarations/README.md) among their dependencies and return a `Backend` from `main`. Cargo compiles them with the nightly toolchain the engine was built with, which rustup installs on the first run. Compiled code stays in Cargo's cache and the lockfile in `.zirbana`, which belongs in version control. No registry has the crate yet. `ZIRBANA_DEFINITION_CRATE` names the folder that holds it, which is `rust` in the private bundle.

That crate writes definitions alone and depends on `serde_json`. Rust programs that read, check or change a document use the [definition library](../../crates/definition/project/README.md). They construct a `Document` and call `compile()`, or use `Project::from_json`.

`schema` holds the document's SDK version. A stable engine accepts stable versions of its own major up to its own release. At major zero, minor versions must also match. A prerelease requires the same release and prerelease identifier. Comparison ignores SemVer build metadata.

This range applies to definitions alone. [Saved deployment plans](releases.md#01-plans) identify the engine by package version and build revision. A build without an embedded revision uses the executable's digest in its place.

`zirbana config` prints the evaluated document. `zirbana config --schema` prints its JSON Schema. Decoding reports the first malformed or unknown field. Compilation reports definition rule violations together, with file and line where available. When the definition itself fails, SDK calls and MCP tools return its exception among the `diagnostics` of the failure. Diagnostics for secret inputs name fields without their values. Planning compares the compiled definition with one environment and reports [unsupported choices](../SHAPE.md#02-unsupported_choices).

### [01.1]-[COMPILED_DEFINITIONS]

Commands also take the document itself, as `zirbana config` prints it. Any language or program that writes JSON can supply this compiled definition.

```sh
zirbana config > compiled.json
zirbana --definition compiled.json plan production
zirbana config | zirbana --definition - plan production
```

- Paths in it start in the folder of `-C` or in the working directory. That folder needs no definition file, and none is searched for
- [MCP tools](../../crates/infrastructure/mcp/README.md) and SDK calls take the document as `definition`. Their `config` operation returns one
- Compilation applies the same rules to it. Diagnostics name addresses and fields, as the document holds no file and line
- `delivery` reads its settings from it and still evaluates the revision that it delivers

### [01.2]-[READS]

Evaluators report the files they read, the folders they listed and how much this report covers. They leave out packages and the files of their runtime. C# reports the files that call builders, and Rust reports none. From this, `Definition::is_affected_by` finds the edit that can change the document, by its path:

| [INDEX] | [COVERAGE] | [REPORTED_BY]                                         | [CREATED_OR_REMOVED]                                | [CHANGED] |
| :-----: | :--------- | :---------------------------------------------------- | :-------------------------------------------------- | :-------- |
|  [01]   | `lookups`  | TypeScript, absent paths included                     | Path read or looked for, path below a listed folder | Path read |
|  [02]   | `reads`    | Python, which announces no test for an absent file    | Any path                                            | Path read |
|  [03]   | `partial`  | C#, Rust, others after programs, threads, native code | Any path                                            | Any path  |

- Manifests and lockfiles in the project folder count too. Those above it count up to the root of the Git or Jujutsu repository
- No edit affects a compiled definition

`Definition::reads` returns the paths, so a program can also watch those that Git ignores or that lie outside the project. If a Python definition tests for an absent `.env` that Git ignores, creating the file does not count as an edit.

## [02]-[IDENTITY]

Plans, state and commands use addresses. Each segment has the form `<kind>:<name>`. Owners precede their parts.

| [INDEX] | [DECLARATION]    | [ADDRESS]                                         |
| :-----: | :--------------- | :------------------------------------------------ |
|  [01]   | App and process  | `app:shop`, `app:shop/process:web`                |
|  [02]   | Private request  | `app:shop/database:db`, `app:shop/cache:sessions` |
|  [03]   | Shared request   | `bucket:media`, `queue:orders`                    |
|  [04]   | Machine assets   | `machine:web`, `disk:data`, `address:edge`        |
|  [05]   | Network and part | `network:main`, `network:main/subnet:10.0.1.0/24` |
|  [06]   | Workload         | `instance:primary`, `container:search`            |
|  [07]   | Domain           | `zone:example.com`, `route:shop.example.com`      |

App, machine and environment names are unique within their kind across a backend. Instance names are local to an environment. `local` names the checkout. PostgreSQL reserves logins beginning with `pg_`, so an app named `pg` cannot request a database, queue or stream.

Changing an address declares another object. Durable data stays under its former address. For example, naming a private bucket can change `app:shop/bucket:media` to `bucket:media`. Use `aliases` to keep its data under the new address.

Backend and environment names identify a deployment and take no aliases. Renaming either starts another deployment and leaves the first running. Delivery can take over [previews](releases.md#061-previews) after a production environment rename. Moving a checkout changes its [local identity](development.md#03-checkouts).

### [02.1]-[ALIASES]

List former addresses in `aliases` at the declaration you rename. Here `shop` becomes `orders` and its database key `db` becomes `ledger`.

```ts
import { app, node, postgres } from 'zirbana';

const orders = app('orders', node('./orders'), {
    aliases: ['app:shop'],
    resources: { ledger: postgres({ aliases: ['app:shop/database:db'], protect: true }) },
});
```

`plan` reports each move. The engine translates owner addresses first, so a resource with an unchanged key follows its app automatically. The next write, even for selected apps, claims the whole environment to move all affected records. A conflicting run blocks the move with status 75.

Server IDs, native service names and data stay in place. The example database keeps its native name `shop_db`. App containers and daemons start under their new names. Implicit secret names follow the new app or machine name, as in `ZIRBANA_APP_ORDERS__TOKEN` or `ZIRBANA_MACHINE_WEB_KEY`.

Aliases update the addresses of restore targets, machines and paused writers in [recovery](backup-and-movement.md#05-recovery) records. The engine keeps the original archive owner for a renamed bucket or volume so it can find earlier copies.

Aliases name former addresses of the same kind. Buckets and queues can change between app and shared scope. DNS zones follow their domain and take no aliases. Only one declaration can claim a former address. Remove the old declaration in the same edit.

Apply aliases with a rename, before both addresses hold objects. Keep them until every environment and checkout has applied the change. After a second rename list both former addresses. To reverse a move, restore the former name and list the newer address as its alias.

### [02.2]-[PROTECTION]

Removing a declaration retains durable data. Cache contents can disappear with the server. [Removal](releases.md#07-removal) describes when services stop and how to delete data.

Applying `protect: true` records protection for an address and everything below it.

- Protection outlasts removal of a declaration. A protected database keeps its server running
- `destroy` retains protected objects even with `--delete`. `retireMachine` refuses a protected machine
- `backup remove` refuses archives of protected resources. A protected `instance` covers all its data and archives
- Removing part of a protected object, such as a network peering, can block the whole plan

Protecting an app covers its private resources. Set `protect` separately on a shared bucket or queue. App SQL, `allow` in a [declared schema](postgresql.md#03-declarative_schema) and `expire` on a bucket can delete content.

To release protection, keep or restore the declaration, set `protect: false` or omit `protect`, and apply. Dropping the declaration alone leaves protection in force. After a [lost machine](machines.md#07-loss) leaves the definition, explicitly set `protect: false` on its data or instance. Then `destroy --delete` can forget the data without an intervening `apply`.

## [03]-[EXISTING_OBJECTS]

Use the supplier's native ID to name an object made elsewhere. `existing` leaves management with its owner. `adopt` gives management to this environment. A direct SSH machine takes neither option, as it has no supplier ID.

| [INDEX] | [EVENT]                          | [EXISTING]                          | [ADOPT]                                    |
| :-----: | :------------------------------- | :---------------------------------- | :----------------------------------------- |
|  [01]   | Declared size differs            | Plan refuses the mismatch           | Apply can resize the object                |
|  [02]   | Declaration removed              | Full `apply` releases the reference | Select with `--delete` or retire a machine |
|  [03]   | Option removed, declaration kept | Declaration requests a new object   | State remembers adoption                   |

Ownership applies to each object separately. With `existing`, the engine can run containers on a machine, add subnets to a network, create databases on a server and write records into a DNS zone.

At first use, `plan` surveys the supplier account and location. Review the native identity, owner and fields in conflict before taking over a live system. A resize can stop a machine. [Inventory](providers.md#031-inventory) distinguishes unread objects from confirmed absence.

[Ownership marks](providers.md#03-ownership) from another project block adoption unless you [state the mark](#032-lost_state). Suppliers without a mark can let different projects adopt the same object.

To relinquish management, declare the ID as `existing` and apply. The engine gives up its mark. DNS zones are an exception to persistent adoption. Removing `adopt` returns to looking up the zone serving that domain. For machines with recorded data, follow [removal and retirement](machines.md#08-retirement) before dropping their declarations.

### [03.1]-[DATABASES_AND_BUCKETS]

In an app `override`, the native ID is a database or bucket name on its assigned server. The example assumes an administrator created `ledger` on the environment's running `primary` instance. Local development gets a private database.

```ts
import { app, backend, environment, instance, machine, node, override, postgres, ssh } from 'zirbana';

const orders = app('orders', node('./orders'), { resources: { db: postgres() } });
const web = machine('web', ssh({ host: '203.0.113.7' }));
const primary = instance('postgres', 'primary', { serves: [orders] });
const ledger = override(orders, { resources: { db: { existing: 'ledger' } } });

export default backend('studio', orders, environment('production', web, primary, ledger));
```

`existing` grants each app its own logins. The writer can read and change rows in existing tables. Run `apply` again to grant access to new tables. Removing the request and applying the whole environment ends access after release. An existing bucket keeps its policies and gives the app a key for its objects.

Existing databases grant no right to create tables. A declared `structure`, `extensions`, `settings` and `limits.tempFilePercent` do not apply there, and `plan` lists the ones you declared. Queues and streams need managed tables. Choose a different database for their writes or adopt the existing database.

`adopt` takes over the database and its objects. Former owners can lose access. The login named after the database receives a new password unless this environment holds one already. Update programs using that login. Managed schema, extensions and settings then apply under [PostgreSQL's rules](postgresql.md).

- Database names cannot contain `/`, `?`, `#` or a line break, as clients interpret them differently in URLs
- `adopt` refuses `postgres` and names beginning with `pg_` because PostgreSQL reserves those logins. `existing` accepts them
- To redirect a key with its own recorded database, use a new key or [delete the former data](releases.md#07-removal) first

### [03.2]-[LOST_STATE]

After state loss, a marked object retains its order ID. Read it from `plan` or the supplier's console and pass it as `mark` beside `adopt`. Here DigitalOcean issued the numeric Droplet ID and Zirbana recorded the UUID on it.

```ts
import { machine } from 'zirbana';
import { digitalocean } from 'zirbana/digitalocean';

const size = { region: 'fra1', size: 's-1vcpu-1gb' };
export const web = machine('web', digitalocean.droplet(size), { adopt: '481516234', mark: '0198c0de-6f1a-7c3e-9b2d-5a4f3e2d1c0b' });
```

- `apply` replaces a matching or absent mark with its own order ID. Another mark blocks adoption
- Stop former operators first. Their recorded mark no longer lets them change or remove the object
- Machines, disks, snapshots, images, addresses, hosted servers and zones accept `mark` where supported. Unmarked objects need `adopt` alone
- Networks take no `mark`. Use the former backend, environment and network names so `apply` can rediscover them

After reclaiming a [surviving machine](machines.md#073-lost_state), `apply` can [recover service credentials](backup-and-movement.md#051-databases) from the access file on each service volume. If the file is absent, it looks for a matching container that still mounts the volume.

### [03.3]-[ENDPOINTS]

`endpoint` satisfies a request of an app with a server that this backend does not run. The app reads the same variables from the same reader, and each expression that names a field of the request receives the endpoint's value. No server starts for it. Here the shop runs on your computer with the data of staging.

```ts
import { app, backend, local, node, override, postgres, secret } from 'zirbana';

const shop = app('shop', node('./shop'), { resources: { db: postgres({ structure: 'sql' }) } });
const staging = { owner: 'studio/staging', fields: { url: secret('STAGING_DB') } };

export default backend('studio', shop, local({ overrides: [override(shop, { resources: { db: { endpoint: staging } } })] }));
```

`owner` names who owns the data, an environment as `<backend>/<environment>` or a team such as `billing`. Plans and refusals show it. A named environment takes the same `override`.

One address supplies most fields. A field you state replaces the one from the address.

| [INDEX] | [REQUEST]                | [ADDRESS]  | [SUPPLIED]                                            | [STATE_BESIDE_IT]                                    |
| :-----: | :----------------------- | :--------- | :---------------------------------------------------- | :--------------------------------------------------- |
|  [01]   | Database                 | `url`      | All fields of the connection                          | A pool or reader with an address of its own          |
|  [02]   | Cache or key-value store | `url`      | All fields, with an empty `prefix`                    | A `prefix` the login is limited to                   |
|  [03]   | Bucket                   | `endpoint` | `tls`, `forcePathStyle`, `requestChecksumCalculation` | `region`, `bucket`, `accessKeyId`, `secretAccessKey` |
|  [04]   | Identity provider        | `issuer`   | `discoveryUrl`, `tls`                                 | `jwksUrl`, `audience`, fields of a login client      |
|  [05]   | Process                  | `url`      | `host`, `port`                                        |                                                      |

- For a URL with more than one host, state `host` and `port` beside it
- `tls` of a database is true from `sslmode=require` on, and `authority` is its `sslrootcert`, a file the program has to find where it runs. Without a file, `up` checks the server against the public certificate authorities before it signs in. Only `sslmode=require` checks nobody
- A secret stays private in every field, also in a public one such as `accessKeyId`, and so does what follows from it, such as the `host` of a secret `url`. Build arguments and apps of static files cannot read it, as that would publish it. `plan` and `up` name the server and the login of such an address, so that you see where the app connects
- On your computer, containers receive `host.docker.internal` for an endpoint at `localhost`

The engine changes nothing in a database there and creates no login on its server. It leaves out the declared `structure`, `extensions` and `settings`, release tasks and seeds, and runs the rest of the app. `plan` names what it leaves out. `plan` and `apply` of a named environment do not sign in to the database.

That is `schema: 'read'`, the default. `plan` refuses [`reconcile`](development.md#07-not_built) so far.

State `account` to name the supplier account you expect behind the address: the account ID at AWS, the subscription at Azure, the project at Google Cloud or the team ID at DigitalOcean. Before `up` signs in, it looks for the database server with your login of that supplier and refuses one it finds in another account. Reports show the account as not confirmed when you are signed out, when that login sees no such server or may not list servers, or when the endpoint is no database server.

- Queues and streams give each sender and receiver a login of its own, so they need a database the engine manages
- `rotate` and `backup test` refuse such a request, as its login and data belong to `owner`. [Tests](development.md#05-fixtures) that lease the resource or its app get data of their own
- Rollback and controller repair leave its schema as it is

### [03.4]-[GRANTS]

An environment lends a database to environments of other backends with `grant`. Each of them gets a login of its own, and none reads the state or the definition of another. Here `studio` lends the database of its API to `shop`.

```ts
import { app, backend, environment, grant, machine, node, postgres, ssh } from 'zirbana';
import { aws } from 'zirbana/aws';

const db = postgres({ structure: './sql' });
const api = app('api', node('./api'), { resources: { db } });
const web = machine('web', ssh({ host: '203.0.113.7' }));
const orders = grant(api.resource(db), { to: ['shop/production'], access: 'write' });

export default backend('studio', api, environment('production', web, orders), { exchange: aws.s3('grants') });
```

The app of the other backend requests a database as usual, and its environment names the one it was granted. Its variables and readers stay the same.

```ts
const granted = 'studio/production/app:api/database:db@0198c0de-6f1a-5c3e-9b2d-5a4f3e2d1c0b';
const ledger = override(shop, { resources: { orders: { granted } } });
```

Both backends state the same store in `exchange`, or share one in `state`. On one computer, the local store serves both. Each environment writes only its own part there. Credentials are encrypted for the [state keys](security.md#03-state_keys) of both sides.

1. Apply the environment that grants
2. Name the database without a revision in the other backend and run `plan`. It gives the revision to state, which covers the access and the fields. A move of the server or a new password leaves it as it is
3. Apply the other backend. Its app waits for the login, and everything else goes on
4. Apply the environment that grants once more. It issues the login and opens the [path to the server](networks.md#041-other_backends). The next `apply` of the other backend starts the app

| [INDEX] | [EVENT]                                             | [RESULT]                                                                                        |
| :-----: | :-------------------------------------------------- | :---------------------------------------------------------------------------------------------- |
|  [01]   | `destroy --delete` names a database in use          | Refused, with the environments that use it                                                      |
|  [02]   | What an environment uses cannot be read             | It counts as in use                                                                             |
|  [03]   | `grant` leaves the definition                       | Apps that use the database keep their login until they let go. No other app can start to use it |
|  [04]   | `access` or `fields` change                         | New revision. Apps keep the former one until you state the new one, which step 2 prints         |
|  [05]   | App drops the binding, or `destroy` removes the app | The use ends with that command. The next `apply` of the granting environment ends the login     |

`access` is `read` by default. With `write`, the login changes rows and creates no tables. As with [`existing`](#031-databases_and_buckets), declared `structure`, `extensions` and `settings` do not apply, and queues and streams need a database of this backend. `poolUrl` leads to the server itself. A release that a rollback can return to counts as a use while its app runs. A development computer takes no granted database. Bind an [endpoint](#033-endpoints) there.

## [04]-[REFERENCES]

Pass declarations between builders. For example, `place(api.processes.web, { on: web })` selects a process and a machine. The document carries their addresses. A resource key names the connection within one app. In `resources: { orders: receive(receipts) }`, the app reads `orders` while operators address the named queue.

When `apps` limits an environment, include called apps and named queue receivers. Compilation refuses missing process references, cycles between apps and a release task depending on a process of its own app. Release tasks run before those processes.

Apps requesting a process under `resources` get a connection with its resolved URL. Placement keeps the caller and target on one machine. A [public route](routes.md) gives a process an external address through ingress.

### [04.1]-[PROGRAM_VALUES]

Settings, variables, files and [build inputs](builds.md) take the same values. App `env` supplies variables to every process, and process `env` replaces matching entries. `exec` uses app `env` without process overrides. Containers and daemons supply their own `env`.

```ts
import { app, container, join, json, node, postgres, setting } from 'zirbana';

const db = postgres();
const title = setting('Guestbook');
const api = app('api', node('./api'), {
    resources: { db },
    settings: { title },
    env: {
        DATABASE_URL: db.poolUrl,
        LABEL: join`${title} on ${db.host}:${db.port}`,
        OPTIONS: json({ database: { password: db.password, port: db.port }, proxy: null, ratio: 0.25 }),
    },
});
const search = container('search', { image: 'getmeili/meilisearch:v1', env: { SOURCE: api.resource(db).readUrl } });
```

Builders return handles with a property for each field they supply. In an app, `db` is the request of that app. In a container or daemon, it is the request of the only app that declares it. When more than one does, select the app with `api.resource(db)` or `api.setting(title)`. Reading a database through another app uses the login of that app. Request a separate database for separate access.

C# writes the same names in its own case, such as `db.PoolUrl`, `api.Resource(db)` and `Secret("STRIPE_KEY")`. Joins are interpolated strings, as in `$"{title} on {db.Host}:{db.Port}"`. Data for `Json` and `Toml` uses indexers and lists, as in `Json(new() { ["port"] = db.Port, ["hosts"] = ["a", db.Host] })`.

Rust has `db.pool_url()`, `api.select(&db)` and `secret("STRIPE_KEY")`. Joins are `join!(&title, " on ", db.host(), ":", db.port())`, and data is `json(tree!({ "port": db.port(), "hosts": ["a", db.host()] }))`. Build arguments of a Rust definition take no join.

| [INDEX] | [PRODUCER]         | [FIELDS]                                                                                 |
| :-----: | :----------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | Resource of an app | Connection fields such as `host`, `port` and `poolUrl`, resolved for the reader          |
|  [02]   | Setting            | Its value after local or named overrides                                                 |
|  [03]   | Process, container | `host`, `port` and `url` as the reader reaches them, and `publicUrl` of its public route |
|  [04]   | Machine            | `host`                                                                                   |

| [INDEX] | [VALUE]                       | [RESULT]                                                                       |
| :-----: | :---------------------------- | :----------------------------------------------------------------------------- |
|  [01]   | Text, whole number or boolean | Literal, with no shell expansion                                               |
|  [02]   | `secret('STRIPE_KEY')`        | Entry in the application secret source. App settings can omit the name         |
|  [03]   | `localValue(value, local)`    | `local` for `up` and `exec`, `value` in named environments. Both have one type |
|  [04]   | `` join`${host}:${port}` ``   | Text of each part in order. Python writes `t"{host}:{port}"`                   |
|  [05]   | `json(data)`, `toml(data)`    | Nested data as a document of that format                                       |
|  [06]   | `base64(text)`                | Bytes that the text stands for, such as a keystore from a secret store         |

Each value is text, a secret, a port, a whole number or a boolean. Joins, `json`, `toml` and `base64` are text, or a secret once a part is. Overrides keep the type of the setting. Build arguments and the settings of [static apps](#061-static_files) take no secret.

`json` and `toml` take nested data with any of these values in it. Ports, whole numbers and booleans keep their type in the document. Secrets and joins become text with every character escaped, so a password can contain quotes and line breaks. YAML readers accept the JSON.

- TOML has no `null`, needs an object at the top and ends its whole numbers at 9223372036854775807. Compilation refuses anything else at its place
- JavaScript writes `3.0` as `3`. A TOML reader that insists on a fraction needs a definition in Python, C# or Rust
- `base64` accepts line breaks and missing padding. Files and secrets of a Dockerfile receive the bytes. Variables, joins and documents need UTF-8 text

Compilation refuses a field of a container, machine or route that nobody declares. For a named environment, `plan` refuses values of apps and containers that do not run there, a `publicUrl` without exactly one public route, and a known secret that does not decode as Base64. It records a fingerprint of what each program receives, so a changed secret restarts its readers.

`plan` lists each setting, variable and file of a program after overrides, with its type, the objects and secrets that supply it, and its state. In JSON, `inputs` holds them by the address of the program, app or request.

| [INDEX] | [STATE]   | [MEANING]                                                                     | [TEXT]                                      |
| :-----: | :-------- | :---------------------------------------------------------------------------- | :------------------------------------------ |
|  [01]   | `known`   | Public value. It is shown unless text typed into the definition is part of it | `RETRIES (a whole number): 3`               |
|  [02]   | `private` | Secret, or a value with a secret in it, that is there and not shown           | `TOKEN (private text) from secret T, known` |
|  [03]   | `pending` | A producer issues it during `apply`. `needs` names the values by producer     | `waits for the login of instance:main`      |
|  [04]   | `null`    | The producer has the field and it is empty. The variable or file is left out  | `null, so it is left out`                   |
|  [05]   | `failed`  | It could not be read, with the error                                          | `unread: ...`                               |
|  [06]   | `varies`  | Copies on several machines receive different values                           | `another one on each machine`               |

A join or document that is not shown whole names its parts, as in ``JSON of {"password": PASSWORD of `app:api/database:db`, "ratio": 0.25}``. Reports show numbers, booleans and references, and withhold typed text, also inside documents.

A field can be empty where a server lacks what it names, such as `authority` without TLS. `json` writes such a field as `null`. A join and `toml` refuse it.

Give a secret setting an explicit name so apps can read the same entry under different keys. Application values, supplier credentials and state credentials select their [secret sources](security.md#011-sources) independently.

### [04.2]-[START_ORDER]

What a program uses decides what it waits for, in `up` and in `apply`.

| [INDEX] | [USE]                                             | [WAITS_FOR]                               |
| :-----: | :------------------------------------------------ | :---------------------------------------- |
|  [01]   | Field of a resource or machine, such as `db.url`  | Server that supplies it, and the login    |
|  [02]   | `resources: { orders: api }`                      | Process of `api`, until it is ready       |
|  [03]   | `after: [api.processes.web, search]`              | Each of these programs, until it is ready |
|  [04]   | `host`, `port` or `url` of a process or container | Nothing, so programs can name each other  |
|  [05]   | `publicUrl`                                       | Nothing                                   |

`after` stands on a process, container or daemon and states order alone. It gives the program no value. An app in it stands for its only process. In C#, a process takes it as `After = [api.Processes["web"], search]`.

- When a program fails, those that wait for it do not start. Everything else goes on
- Processes start without a program that their environment leaves out
- Containers and daemons belong to one environment. Compilation refuses their wait for a program it leaves out
- Compilation refuses a circle, and a wait for a program that runs on a schedule or on request, as that one is never ready
- Daemons wait for daemons of their own [scope](processes.md#05-host_supervisors). `launchd` has no such order, so a plan for macOS refuses it

## [05]-[STORES]

Backend `state` holds deployment records under `<backend>/<environment>`. Choose distinct backend names in one store. Omitting `state` keeps named environments in `~/.zirbana/store` on the deploying computer. Local runs use separate [checkout records](development.md#03-checkouts).

Environment `backups(store)` holds [archives of application data](backup-and-movement.md). Create each destination first. Choose a separate bucket or container for backups.

| [INDEX] | [BUILDER]                                                           | [DESTINATION]                | [USE]            |
| :-----: | :------------------------------------------------------------------ | :--------------------------- | :--------------- |
|  [01]   | `aws.s3(bucket)`, `cloudflare.r2(bucket)`, `google.storage(bucket)` | Cloud bucket                 | State or backups |
|  [02]   | `azure.blob(account, container)`                                    | Azure Blob Storage container | State or backups |
|  [03]   | `s3Compatible(bucket, { endpoint, region })`                        | S3-compatible bucket         | State or backups |
|  [04]   | `backblaze.b2(bucket)`                                              | Backblaze B2 bucket          | Backups only     |
|  [05]   | `postgresStore(url)`                                                | PostgreSQL 13 or later       | State only       |

`secrets.state` supplies the store credentials and `ZIRBANA_ROOT_KEY` to [open shared state](security.md#03-state_keys). `secrets.suppliers` supplies archive credentials. Use `credential` on a store to [prefix its variables](providers.md#01-accounts).

- Give `s3Compatible` the API endpoint without the bucket and the signing region
- For S3-compatible state, use a store with conditional `PutObject` on `If-Match` and `If-None-Match`
- For Azure token authentication, use an `AZURE_ACCESS_TOKEN` issued for `https://storage.azure.com`
- Give `postgresStore` a URI without a password. Supply `PGPASSWORD` separately. The login needs `CREATE` on `public` to create `public.state_records`

Run [`state move`](../../cli/README.md#047-teammate_needs_access) before changing `state`. An empty destination looks like a fresh environment and `apply` can order machines again. Supply access to both stores. The SDK operation takes a store declaration, as in `{ to: aws.s3('studio-state') }`, or `{ to: 'local' }` for files on this computer.

Move reports list `completed` and `remaining` entries for environments, previews and the preview index. After a partial move, keep the old definition and repeat the operation until `remaining` is empty. Then set `state` to the destination and reinstall [controllers](releases.md#041-controllers) for that shared store. After a move to local files, remove `state`.

## [06]-[APP_ACCESS]

In a server app, resource `db` supplies `ZIRBANA_DB_URL`, `ZIRBANA_DB_POOL_URL` and other connection fields. Setting `profile` gives `ZIRBANA_PROFILE`. Choose keys distinct after ignoring case and underscores. The compiler also refuses collisions between variables, such as setting `dbUrl` beside database `db`.

`zirbana generate` writes readers. `up`, `exec` and app builds refresh the readers they use. [Named queries](postgresql.md#07-named_queries) of a server app become functions in a file beside its reader, such as `zirbana/queries.ts`, `app_resources/queries.py`, `zirbana/Queries.g.cs` or `resources/queries.rs`. One run reports every wrong SQL file.

| [INDEX] | [APP]                      | [GENERATED_FILE]            | [FOLDER]                             |
| :-----: | :------------------------- | :-------------------------- | :----------------------------------- |
|  [01]   | Node                       | `zirbana/resources.ts`      | Compiler-selected folder or app root |
|  [02]   | Node, only `jsconfig.json` | `zirbana/resources.js`      | Compiler-selected folder             |
|  [03]   | `files('public')`          | `zirbana/resources.js`      | `public`                             |
|  [04]   | Python                     | `app_resources/__init__.py` | App package or module folder         |
|  [05]   | C#                         | `zirbana/Zirbana.g.cs`      | Project file folder                  |
|  [06]   | Rust                       | `resources/mod.rs`          | Target source folder                 |

Importing a generated file opens no connection. A reader reports missing or malformed values at each call. To read a server app's settings and connections at startup use `resources()` in Node or Python, `Resources.Load()` in C# or `resources::RESOURCES.read()` in Rust. Programs from a container image or Dockerfile read environment variables directly. Printed records hide their credentials. In Node, a copy such as `{ ...getDb() }` leaves them out, so pass each by its field. Printing an individual field in Node or Python can show its value.

When a queue or stream declares a `message`, its types go into a second file of the folder, such as `zirbana/messages.ts` or `resources/messages.rs`. That file has no connection and no credential, so browser code and libraries can import it. A recursive schema and the fields its `properties` do not name [have types too](../../crates/definition/configuration/README.md#04-messages).

An app that depends on the SDK of its language gets the SDK's connection types, so a library can take a connection as a parameter and depend on the SDK alone. Any other app gets [a copy of its own](../../crates/definition/configuration/README.md#031-connection_types), and browser code always does. Named queries need their driver.

In a server app, `authority` of a database, cache or bucket is the file of the certificate authority to trust the server by. It is absent without TLS, and when the system trusts the certificate.

Readers also state [what a test can lease](../../crates/definition/configuration/README.md#032-fixtures): each resource of the app, or the app with all of them and its running processes.

Regeneration overwrites edits to active readers. Delete their adjacent `.gitignore` to commit them or include them in a Poetry wheel. It stays deleted. The engine records paths and digests in `.zirbana/generated.json` beside the definition.

After a move, removal or switch to an image or Dockerfile, generation deletes unchanged obsolete readers and their ignore files. It reports edited readers once and leaves them in place. Without the record, remove obsolete files yourself.

### [06.1]-[STATIC_FILES]

At startup the engine writes `/public/zirbana.json` in each `files` container. The file server publishes this map of variable names to strings at `/zirbana.json`. It contains plain settings and public connection fields. An existing `zirbana.json` at the root of the [site output](builds.md#011-image_contents) blocks startup. A static app cannot declare a secret setting or request another app's process.

With `files('public')`, the generated reader goes into the served folder. A browser module can import it to read a setting named `title`.

```js
import { loadResources } from '/zirbana/resources.js';

const site = await loadResources();
document.title = site.title;
```

With `files('dist', node('./site'))`, import the generated TypeScript or JavaScript reader into the site source. The server publishes only the build's `dist` folder. Other build languages get their usual readers. Browser code can always fetch `/zirbana.json` directly.

In both JavaScript and TypeScript, `loadResources()` fetches `/zirbana.json` and decodes the values. To reuse a response, pass the parsed map to `resources(values)` or a single reader such as `getTitle(values)`.

## [07]-[NOT_BUILT]

- Generate clients from an optional OpenAPI or gRPC description so a process can offer typed calls alongside its URL
- Grant a cache, a key-value store, a bucket or a database at a supplier, and the address of a process, container or machine. Definitions accept such a grant, and the plan refuses it
- Let the controllers of both sides issue logins and start the apps that wait for them, so that the first use of a grant needs no second `apply` on either side
- Name the way when two backends wait for each other through their grants. Today both plans say that they wait
- Replace the login of a grant with `rotate`, list grants with their users, and end the access of one consumer at once
- Read one field of an object of another backend in an expression. Today a request bound with `granted` takes the whole connection
- Give the consumer of a grant a connection pool
- Wait for the install that follows a changed lockfile. The edit counts at once, so an evaluation can still load the former packages
- A step that lacks nothing but the login of a grant says that it waits for the server to be ready
