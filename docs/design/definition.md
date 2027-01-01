# [DEFINITION]

[SHAPE](../SHAPE.md) shows what a team writes. Each declaration names an object or a request. References link declarations before a plan selects servers, reads accounts or resolves connections.

## [01]-[EVALUATION]

Project commands start at the working directory or `-C` and search upward. The nearest directory with a regular `backend.ts`, `backend.py`, `backend.cs` or `backend.rs` becomes the project root. A directory with more than one of them is ambiguous.

Definition evaluation runs `node` for TypeScript's default export, `python3` for Python's `project`, `dotnet run` for a C# file or `cargo -Zscript` for a Rust file. Each evaluator writes a document, its source positions and a [report of what it read](#012-reads).

Node loads `ZIRBANA_EVALUATOR` or `zirbana/evaluation`. The [standalone evaluator](../../README.md#01-start) supplies `zirbana` when the project has no local copy. For Python, install the [SDK](../../sdks/python/zirbana/README.md) where `python3` can import `zirbana.evaluation`.

C# files name [their package](../../sdks/dotnet/Zirbana.Definition/README.md) themselves, and NuGet restores it. `RestoreAdditionalProjectSources` adds the folder of the private bundle as a source. The .NET SDK compiles a file again after it changed and otherwise starts the last build. As parallel starts would write one build output, evaluations of a project wait for each other.

Rust files name [`zirbana-declarations`](../../crates/definition/declarations/README.md) among their dependencies and return a `Backend` from `main`. Cargo compiles them with the nightly toolchain the engine was built with, which rustup installs on the first run. Compiled code stays in Cargo's cache and the lockfile in `.zirbana`, which belongs in version control. No registry has the crate yet. `ZIRBANA_DEFINITION_CRATE` names the folder that holds it, which is `rust` in the private bundle.

That crate writes definitions alone and depends on `serde_json`. Rust programs that read, check or change a document use the [definition library](../../crates/definition/project/README.md). They construct a `Document` or read one with `Document::decode`, and call `compile()`.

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

Evaluators report the files they read, the folders they listed and how much this report covers. They leave out the files of packages and of their runtime. C# reports the files that call builders, and Rust reports none. From this, `Definition::is_affected_by` finds the edit that can change the document, by its path:

| [INDEX] | [COVERAGE] | [REPORTED_BY]                                         | [CREATED_OR_REMOVED]                                | [CHANGED] |
| :-----: | :--------- | :---------------------------------------------------- | :-------------------------------------------------- | :-------- |
|  [01]   | `lookups`  | TypeScript, absent paths included                     | Path read or looked for, path below a listed folder | Path read |
|  [02]   | `reads`    | Python, which announces no test for an absent file    | Any path                                            | Path read |
|  [03]   | `partial`  | C#, Rust, others after programs, threads, native code | Any path                                            | Any path  |

- Manifests and lockfiles in the project folder count too. Those above it count up to the root of the Git or Jujutsu repository
- No edit affects a compiled definition
- For packages, the engine adds what changes when an [install](#013-installs) ends

`Definition::reads` returns the paths, so a program can also watch those that Git ignores or that lie outside the project. If a Python definition tests for an absent `.env` that Git ignores, creating the file does not count as an edit.

### [01.3]-[INSTALLS]

Edits of a lockfile count at once, while the package manager can still be at work. `up` evaluates the definition again when the install ends, so a session never stays with the former packages. Where the package manager holds a lock, evaluations wait for it.

| [INDEX] | [PACKAGES]            | [CHANGED_BY_AN_INSTALL]                                                           | [LOCK]                       |
| :-----: | :-------------------- | :-------------------------------------------------------------------------------- | :--------------------------- |
|  [01]   | `npm`                 | `node_modules/.package-lock.json`, written last                                   | None                         |
|  [02]   | `pnpm`                | `node_modules/.modules.yaml`, written after builds of packages                    | None                         |
|  [03]   | Yarn 1 to 4           | `.yarn/install-state.gz`, or `node_modules/.yarn-integrity` before Yarn 2         | None                         |
|  [04]   | Yarn 6                | `.yarn/ignore/install`                                                            | `.yarn/ignore/install.lock`  |
|  [05]   | Bun                   | `node_modules` and `node_modules/.bun`, where each finished package gets its name | `node_modules` while linking |
|  [06]   | `uv`                  | Folders where `python3` finds packages                                            | `.lock` in the virtualenv    |
|  [07]   | `pip`, Poetry and PDM | Same folders, where each finished package gets its `.dist-info`                   | None                         |

- Paths of Node packages count in the project folder and in each one above it, up to the root of the repository
- Workspaces install at their root and into their members, so the definition can stand in either
- Paths of every package manager count, whichever lockfile is there, so a change from one to another ends the same way
- Bun has no file it writes last. Its folders count from `bun.lock` down to the project
- Without a lock, an evaluation during an install can fail or load some of the former packages
- When such an evaluation fails, `up` prints the failure and leaves everything as it is
- `up` evaluates again when the install ends, for pip, Poetry and PDM after each package, and then prints `recovered`
- Definitions evaluated inside an install of Yarn 6, as in a `postinstall` script, do not wait for that install
- C# and Rust definitions restore and build their packages during the evaluation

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

Server IDs, native service names and data stay in place. The example database keeps its native name `shop_db`, and a server keeps the name it was recorded with when its `instance` is renamed. App containers and daemons start under their new names. Implicit secret names follow the new app or machine name, as in `ZIRBANA_APP_ORDERS__TOKEN` or `ZIRBANA_MACHINE_WEB_KEY`.

Every address and identity in the state follows, also in the records of an open [recovery](backup-and-movement.md#05-recovery), rotation or maintenance window. The engine keeps the original archive owner of a renamed bucket or volume, so it finds earlier copies.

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
const web = machine('web', ssh('203.0.113.7'));
const primary = instance('postgres', 'primary', { serves: [orders] });
const ledger = override(orders, { resources: { db: { existing: 'ledger' } } });

export default backend('studio', orders, environment('production', web, primary, ledger));
```

`existing` grants each app its own logins. The writer can read and change rows in existing tables. Run `apply` again to grant access to new tables. Removing the request and applying the whole environment ends access after release. An existing bucket keeps its policies and gives the app a key for its objects.

Existing databases grant no right to create tables. A declared `structure`, `extensions`, `settings`, `limits.tempFiles` and `limits.unusedSpace` do not apply there, and `plan` lists the ones you declared. Queues and streams need managed tables. Choose a different database for their writes or adopt the existing database.

`adopt` takes over the database and its objects. Former owners can lose access. An app that takes over data of another app in the same environment, by `adopt` or by an alias of the resource, gets a login of its own. The former login ends once no release holds it. An app that is renamed with its resources keeps its logins. For a database made elsewhere, the login named after it receives a new password unless this environment holds one already. Update programs using that login. Managed schema, extensions and settings then apply under [PostgreSQL's rules](postgresql.md).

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

One address supplies most fields: `issuer` for an identity provider, `endpoint` for a bucket and `url` for the others. A field you state replaces the one from the address.

| [INDEX] | [REQUEST]                | [SUPPLIED]                                            | [STATE_BESIDE_IT]                                    |
| :-----: | :----------------------- | :---------------------------------------------------- | :--------------------------------------------------- |
|  [01]   | Database                 | All fields of the connection                          | Pool or reader with an address of its own            |
|  [02]   | Cache or key-value store | All fields, with an empty `prefix`                    | `prefix` the login is limited to                     |
|  [03]   | Bucket                   | `tls`, `forcePathStyle`, `requestChecksumCalculation` | `region`, `bucket`, `accessKeyId`, `secretAccessKey` |
|  [04]   | Identity provider        | `discoveryUrl`, `tls`                                 | `jwksUrl`, `audience`, fields of a login client      |
|  [05]   | Process                  | `host`, `port`                                        |                                                      |

- For a URL with more than one host, state `host` and `port` beside it
- State `authority` when the certificate of the server comes from a private authority, as the certificate in PEM and not as a path
- All certificates in that text are trusted, so an authority can be replaced without a gap
- Each program that connects gets [a file with them](processes.md#012-files), and its field `authority` is the path of that file
- With `authority`, `tls` of a database is true, and its URLs name the file
- Those URLs use `verify-full`, or `verify-ca` where the address asks for it
- Without `authority`, `tls` of a database is true from `sslmode=require` on
- `sslrootcert` in its address names a file the program has to find where it runs
- Without `sslrootcert`, `up` checks the server against the public certificate authorities before it signs in
- Only `sslmode=require` checks nobody
- Secrets stay private in every field, also in a public one such as `accessKeyId`
- What follows from a secret stays private too, such as the `host` of a secret `url`
- Build arguments and apps of static files cannot read a secret, as that would publish it
- `plan` and `up` name the server and the login of an address with a secret, so that you see where the app connects
- On your computer, containers receive `host.docker.internal` for an endpoint at `localhost`

By default, the engine changes nothing in a database there. It leaves out the declared `structure`, `extensions` and `settings`, release tasks and seeds, and runs the rest of the app. `plan` names what it leaves out. `plan` and `apply` of a named environment do not sign in to the database. The engine never creates a login on that server.

That is `schema: 'read'`, the default.

Whoever runs that server also decides its connections, its disk and which standby answers a read. `limits` and `maxStaleness` of the request have no effect there under either `schema`, and `plan` names the ones you declared with the `owner` who can set them.

With `schema: 'reconcile'`, `plan`, `apply` and `up` bring the declared `structure`, `extensions` and `settings` to that database:

```ts
const orders = { owner: 'billing', schema: 'reconcile', fields: { url: secret('ORDERS_DB') } };
const production = environment('production', web, override(shop, { resources: { db: { endpoint: orders } } }));
```

- Plans and changes use the login of the endpoint. It has to own what the change needs, and a plan names each object of another role
- `plan` lists every statement before anything changes, those for extensions and settings first
- [Saved plans](releases.md#01-plans) run no other statements. `up` prints them, then runs them
- Settings, extensions and objects nobody declared stay. Losses need their entry in [`allow`](postgresql.md#034-losses) as anywhere
- PostgreSQL compares both on a temporary server in the Docker of the computer or machine that runs the command
- Servers at the endpoint have to run PostgreSQL 19, as the [images](postgresql.md#05-extensions) do
- Release tasks run once the schema has settled, and processes start after that
- Seeds never run there, as they fill a database that this environment creates
- Former names stay while a [release that can still run](postgresql.md#037-renames) uses them
- Rollbacks change nothing there. They ask the database whether the returning release still fits, and so does a rollout that goes back
- No controller signs in there
- Each `apply` and `up` creates the next [partitions](postgresql.md#036-partitions), and `plan` names the tables that need it

When the command cannot reach the database or Docker, the plan names the cause under the address of the request. The app waits, and the others are deployed. Where only the machines reach the database, run `plan` and `apply` on one of them.

Previews of one template would all change the same database, so delivery refuses a [template](releases.md#061-previews) that states `reconcile`. Without the binding, each preview gets a database of its own.

State `account` to name the supplier account you expect behind the address: the account ID at AWS, the subscription at Azure, the project at Google Cloud or the team ID at DigitalOcean. Before `up` signs in, it looks for the database server with your login of that supplier and refuses one it finds in another account. Reports show the account as not confirmed when you are signed out, when that login sees no such server or may not list servers, or when the endpoint is no database server.

- Queues and streams give each sender and receiver a login of its own, so they need a database the engine manages
- `rotate` and `backup test` refuse such a request, as its login and data belong to `owner`
- [Tests](development.md#05-fixtures) that lease the resource or its app get data of their own
- Controller repair leaves its schema as it is

### [03.4]-[GRANTS]

Environments lend an object to those of other backends with `grant`. Each borrower gets a login of its own, and none reads the state or the definition of another. Here `studio` lends the database of its API to `shop`.

```ts
import { app, backend, environment, grant, machine, node, postgres, ssh } from 'zirbana';
import { aws } from 'zirbana/aws';

const db = postgres({ structure: './sql' });
const api = app('api', node('./api'), { resources: { db } });
const web = machine('web', ssh('203.0.113.7'));
const orders = grant(api.resource(db), { to: ['shop/production'], access: 'write' });

export default backend('studio', api, environment('production', web, orders), { exchange: aws.s3('grants') });
```

In the other backend, the app requests a database as usual, and its environment names the one it was granted. The variables and readers of the app stay the same.

```ts
const orders = granted.database('studio/production/app:api/database:db@0198c0de-6f1a-5c3e-9b2d-5a4f3e2d1c0b');
const bound = override(shop, { resources: { orders } });
```

`granted`, or `Granted` in C#, has a builder for `database`, `cache`, `kv`, `bucket`, `process`, `container` and `machine`. Each handle has the fields a grant of its kind can give, also those that this grant leaves out. So a program that needs a single one reads it without a request of its own, as in `env: { LEDGER: orders.readUrl }`. A build argument takes a public one, such as `granted.process('studio/production/app:api/process:web').publicUrl`.

Each address names one environment of the other backend. Apps that run in staging and production state such a value as a `setting`, which production overrides:

```ts
const ledgerHost = setting(granted.machine('studio/staging/machine:web').host);
const shop = app('shop', node('./shop'), { settings: { ledgerHost } });
const live = override(shop, { settings: { ledgerHost: granted.machine('studio/production/machine:web').host } });
```

Both backends state the same store in `exchange`, or share one in `state`. On one computer, the local store serves both. Each environment writes only its own part there. Credentials are encrypted for the [state keys](security.md#03-state_keys) of both sides.

1. Apply the environment that grants
2. Name the object without a revision in the other backend and run `plan`, which prints the revision to state
3. Apply the other backend. Its app waits, and everything else goes on
4. Apply the environment that grants once more. It opens the [path to the server](networks.md#041-other_backends), issues the login and publishes it
5. Apply the other backend again, which starts the app

Revisions cover the access and the fields. A move of the server or a new password leaves them as they are.

With a [controller](releases.md#041-controllers), the granting environment does the work of step 4 as soon as the other side announces its use, so nobody has to run that `apply`. A controller of the other side starts the app the same way.

Plans that wait name the other environment, the object and what is missing.

| [INDEX] | [OBJECT]                                 | [GIVES]                                | [KNOWN]                                              |
| :-----: | :--------------------------------------- | :------------------------------------- | :--------------------------------------------------- |
|  [01]   | Database, cache, key-value store, bucket | Fields of its connection, with a login | Once its server stands and the login is issued       |
|  [02]   | Process, container                       | `publicUrl` of its public route        | From the definition                                  |
|  [03]   | Machine                                  | `host`                                 | From the definition for `ssh`, else once ordered     |
|  [04]   | Member of a pool                         | Nothing, as its grant is refused       | Programs order it, so its `host` would wait for them |

None of these values waits for a program, and an object that is itself bound to a grant or an endpoint cannot be granted. So backends can use objects of each other without a circle. That lasts while a login waits for no release, task or complete `apply` of the granting environment, while an address is published before anything answers there, and while nothing granted is granted on.

Backends that wait for each other start in whichever order they apply. An `apply` goes on without the app that waits. It announces what that app uses, creates what this environment lends and issues the logins the other side asked for.

- Declare `structure` for a database you lend, so that its tables stand before the first consumer starts
- Logins can come before the tables of a release task, as that task waits with its app
- Apps that read the `publicUrl` of another backend do not wait until something answers there
- Apps that run on only for others do not hold what they use for them

If `shop` uses an app that `studio` dropped, and that app uses one that `desk` dropped, the app of `desk` stops. Keep it in the definition of `desk` until `shop` lets go.

Uses decide what happens to an object and its logins:
- `destroy --delete` refuses an object in use, and names the environments that use it
- When the uses of an environment cannot be read, the object counts as in use, and its login and path stay
- When `grant` leaves the definition, apps that use the object keep their login until they let go, and no other app can start to use it
- When `access` or `fields` change, the grant gets a new revision. Apps keep the former one until you state the new one from step 2
- When an app drops the binding, or `destroy` removes the app, the use ends with that command
- Logins that nobody uses any more end with the next `apply` of the granting environment
- When the server moves, or [`rotate`](security.md#042-service_credentials) names the object, a next login stands beside the present one
- Present logins then end once no app holds them

Apps, containers and machines in use that leave the definition stay through `apply`, a rollback and `destroy --workloads`, with their public route, its certificate and all they run on. Each of these commands names who uses them. An app or container goes with the first `apply`, or repair by a controller, after its users let go. After `destroy --workloads` no controller does that, so repeat the command.

Apps and containers that stay only for their users still hold data, logins and machines, and no app or container that is leaving too. So a pair ends with one `apply` or repair by a controller after the other.

`grant list` shows both directions: each object with its consumers, their logins and programs, or since when nobody uses it, and what an import here waits for, or its path. When another environment cannot be read, the list names it and shows the rest from its last known state.

```sh
zirbana grant list production
zirbana grant revoke production app:api/database:db shop/production
zirbana grant revoke production app:api/database:db shop/production --apply
```

`grant revoke` names the programs that would lose the object. With `--apply`, it [ends their login and sessions](security.md#052-end_of_access) at once and leaves other consumers alone. A server that is stopped or does not answer ends them with the next `apply`, and the command says so. The path from their machines closes with that `apply` too. A process, container or machine lends an address and no login, so whoever knows that address can still use it.

After that, the definition can still offer the object. No `apply` issues a login again, and `plan` names the consumer that is shut out. Let it back in one of these ways:
- Take the consumer out of `to` and apply. A later grant to it starts anew
- Run the command with `--withdraw --apply`. The next `apply` or repair opens the path and issues a login at the terms the definition has now

`access` is `read` by default. With `write`, the login changes rows, keys or objects and creates no tables. As with [`existing`](#031-databases_and_buckets), declared `structure`, `extensions`, `settings`, `limits.tempFiles` and `limits.unusedSpace` do not apply, and queues and streams need a database of this backend. The environment that lends the database also decides its `maxStaleness`. `poolUrl` leads to the PgBouncer beside the server, which [all logins share](security.md#051-other_backends), or to a pool where a supplier has one. Each release that a rollback can return to counts as a use while its app runs. A development computer takes no granted object. Bind an [endpoint](#033-endpoints) there.

## [04]-[REFERENCES]

Pass declarations between builders. For example, `place(api.processes.web, { on: web })` selects a process and a machine. The document carries their addresses. A resource key names the connection within one app. In `resources: { orders: receive(receipts) }`, the app reads `orders` while operators address the named queue.

When `apps` limits an environment, include called apps and named queue receivers. Compilation refuses missing process references, cycles between apps and a release task depending on a process of its own app. Release tasks run before those processes.

Apps requesting a process under `resources` get a connection with its resolved URL. Placement prefers a machine where the process runs. From any other machine, calls go through a [proxy](networks.md#04-private_paths) to its copies. A declared container and the programs that read it stay on one machine. A [public route](routes.md) gives a process an external address through ingress.

### [04.1]-[PROGRAM_VALUES]

Settings, variables, files and [build inputs](builds.md) take the same values. App `env` supplies variables to every process, and process `env` replaces matching entries. `exec` for an app uses app `env` alone, and for a process both. Containers and daemons supply their own `env`.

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

Rust has `db.pool_url()`, `api.select(&db)` and `secret("STRIPE_KEY")`, or `secret(Unnamed)` for the entry of a setting. Joins are `join!(&title, " on ", db.host(), ":", db.port())`, and data is `json(tree!({ "port": db.port(), "hosts": ["a", db.host()] }))`. Types carry who can read a value, so a build argument takes a join of public parts, and one with a password in it does not compile.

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
- `base64` accepts line breaks and missing padding
- Files and secrets of a Dockerfile receive the decoded bytes. Variables, joins and documents need UTF-8 text

Compilation refuses a field of a container, machine or route that nobody declares. For a named environment, `plan` refuses values of apps and containers that do not run there, a `publicUrl` without exactly one public route that has a name of its own, and a known secret that does not decode as Base64. It records a fingerprint of what each program receives, so a changed secret restarts its readers.

`plan` lists each setting, variable and file of a program after overrides, with its type, the objects and secrets that supply it, and its state. In JSON, `inputs` holds them by the address of the program, app or request.

| [INDEX] | [STATE]   | [MEANING]                                                                     | [TEXT]                                      |
| :-----: | :-------- | :---------------------------------------------------------------------------- | :------------------------------------------ |
|  [01]   | `known`   | Public value. It is shown unless text typed into the definition is part of it | `RETRIES (a whole number): 3`               |
|  [02]   | `private` | Secret, or a value with a secret in it, that is there and not shown           | `TOKEN (private text) from secret T, known` |
|  [03]   | `pending` | Producer issues it during `apply`. `needs` names the values by producer       | `waits for the login of instance:main`      |
|  [04]   | `null`    | Producer has the field and it is empty. The variable or file is left out      | `null, so it is left out`                   |
|  [05]   | `failed`  | It could not be read, with the error                                          | `unread: ...`                               |
|  [06]   | `varies`  | Copies on different machines receive different values                         | `another one on each machine`               |

Joins and documents that are not shown whole name their parts, as in ``JSON of {"password": PASSWORD of `app:api/database:db`, "ratio": 0.25}``. Reports show numbers, booleans and references, and withhold typed text, also inside documents.

Fields can be empty where a server lacks what they name, such as `authority` without TLS. `json` writes such a field as `null`. A join and `toml` refuse it.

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

Move reports list `completed` and `remaining` entries for environments, previews and the preview index. An interrupted environment goes on in its former store until its whole content is copied. From then on, both stores refuse it until the move is repeated. After a partial move, keep the old definition and repeat the operation until `remaining` is empty. Then set `state` to the destination and reinstall [controllers](releases.md#041-controllers) for that shared store. After a move to local files, remove `state`.

Records that programs revise without a claim, such as heartbeats and the events of a run, can change until their own turn comes, also after their environment has left. More than one command can work on the same move, for example when the first one seems to hang and somebody repeats it. Before each write at the destination, a command therefore reads the old record again and proves that this move still stands (`Move::carry` in [`tree.rs`](../../crates/infrastructure/state/tree.rs)). Without that second look, the slower command could put an earlier value over a later one, or bring a removed one back.

Removed records leave the store. Stores delete an object whatever it holds by then, so the program first marks the record as going and then has half a [lease](releases.md#041-controllers) to delete it (`Partition::erase`). Others wait for that, or take the record over once the lease has passed. A move compares both places after the environment has left, and clears copies of what was removed since an earlier attempt.

Clearing the former place works in the same way. Each record there says that it moved, and the program that wrote this has half a lease to delete what else is left. An environment that moves back sooner waits for the end of that lease, so nothing that returned is deleted by a program that fell asleep.

## [06]-[APP_ACCESS]

In a server app, resource `db` supplies `ZIRBANA_DB_URL`, `ZIRBANA_DB_POOL_URL` and other connection fields. Setting `profile` gives `ZIRBANA_PROFILE`. Choose keys distinct after ignoring case and underscores. The compiler also refuses collisions between variables, such as setting `dbUrl` beside database `db`.

`zirbana generate` writes readers. `up`, `exec` and app builds refresh the readers they use. [Named queries](postgresql.md#07-named_queries) of a server app become functions in a file beside its reader, such as `zirbana/queries.ts`, `app_resources/queries.py`, `zirbana/Queries.g.cs` or `resources/queries.rs`. One run reports every wrong SQL file.

| [INDEX] | [APP]                            | [GENERATED_FILE]            | [FOLDER]                             |
| :-----: | :------------------------------- | :-------------------------- | :----------------------------------- |
|  [01]   | Node                             | `zirbana/resources.ts`      | Compiler-selected folder or app root |
|  [02]   | Built site, only `jsconfig.json` | `zirbana/resources.js`      | Compiler-selected folder             |
|  [03]   | `files('public')`                | `zirbana/resources.js`      | `public`                             |
|  [04]   | Python                           | `app_resources/__init__.py` | App package or module folder         |
|  [05]   | C#                               | `zirbana/Zirbana.g.cs`      | Project file folder                  |
|  [06]   | Rust                             | `resources/mod.rs`          | Target source folder                 |

JavaScript apps import `./zirbana/resources.ts` too, as Node removes its types. Older releases of Node, `checkJs` and some tools [need a setting](../../crates/definition/configuration/README.md#033-javascript_apps) for that. `generate` names the `jsconfig.json` that refuses these imports. Sites in rows 02 and 03 have the types of their reader beside it, in `zirbana/resources.ts`.

Importing a generated file opens no connection. A reader reports missing or malformed values at each call. To read a server app's settings and connections at startup use `resources()` in Node or Python, `Resources.Load()` in C# or `resources::RESOURCES.read()` in Rust. Programs from a container image or Dockerfile read environment variables directly. Printed records hide their credentials. In Node, a copy such as `{ ...getDb() }` leaves them out, so pass each by its field. Printing an individual field in Node or Python can show its value.

When a queue or stream declares a `message`, its types go into another file of the folder, such as `zirbana/messages.ts` or `resources/messages.rs`. That file has no connection and no credential, so browser code and libraries can import it. A recursive schema and the fields its `properties` do not name [have types too](../../crates/definition/configuration/README.md#04-messages).

Apps that depend on the SDK of their language get the SDK's connection types, so a library can take a connection as a parameter and depend on the SDK alone. Any other app gets [a copy of its own](../../crates/definition/configuration/README.md#031-connection_types), and browser code always does. Named queries need their driver.

In a server app, `authority` of a database, cache or bucket is the file of the certificate authority to trust the server by. It is absent without TLS, and when the system trusts the certificate.

Readers also state [what a test can lease](../../crates/definition/configuration/README.md#032-fixtures): each resource of the app, or the app with all of them and its running processes.

Regeneration overwrites edits to active readers. One run reports every folder and file it cannot take, and changes nothing while one is left. Delete their adjacent `.gitignore` to commit them or include them in a Poetry wheel. It stays deleted. The engine records paths and digests in `.zirbana/generated.json` beside the definition.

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

### [06.2]-[DESCRIBED_PROCESSES]

State with `api` what a process answers. Apps that name the process among their `resources` are callers of that description and change nothing.

```ts
import { app, grpc, node, openapi, python, rust } from 'zirbana';

const api = app('api', python('./api'), {
    processes: {
        web: {
            entry: ['uvicorn', 'main:app', '--host', '0.0.0.0', '--port', '8000'],
            port: 8000,
            api: openapi('./openapi.json', { print: ['uv', 'run', 'python', '-c', 'import json, main; print(json.dumps(main.app.openapi()))'] }),
        },
    },
});
const stock = app('stock', rust('./stock'), { processes: { web: { port: 9000, api: grpc('./proto') } } });
export const shop = app('shop', node('./shop'), { resources: { orders: api, stock } });
```

Paths start in the folder of the app. A task, a file server and a process without a `port` take no `api`.

| [INDEX] | [API]       | [HOLDS]                                                         | [DECIDES_TOO]                      |
| :-----: | :---------- | :-------------------------------------------------------------- | :--------------------------------- |
|  [01]   | `openapi()` | OpenAPI 3.0 to 3.2 as JSON or YAML, with the files it refers to | Nothing                            |
|  [02]   | `grpc()`    | Folder of `.proto` files, compiled without `protoc`             | HTTP/2 without TLS, gRPC readiness |

[Readiness](processes.md#02-readiness) of a gRPC process asks its health service unless `keep.ready` states another probe.

With `print`, `zirbana generate` runs that command on your computer in the folder of the app. It writes the printed JSON into the document when the content differs and lists the file as refreshed, so the change shows in `git diff`. `up`, `plan` and `apply` read the document as it is. Without `print`, nothing can notice that a program and its document disagree. The files of `grpc()` are the source of the program and cannot be older than it.

Commands get the settings and secrets of their process. Connections and addresses of other programs exist once those run, so their variables are absent. A program that needs one at import fails, `generate` names the absent variables beside what the program said, and the document stays as it was. Read connections where the program opens them, or start the services for the command with `print: ['zirbana', 'exec', 'app:api', '--', …]`.

When a description changed since the last release, `plan` shows a change of its process with the field `api` and names the apps that call it. That alone restarts no copy, makes no new release and repeats no release task. A description that cannot be read gives a warning and counts as unchanged.

OpenAPI is read by its keywords, as frameworks state one version and write another. FastAPI states 3.1 and uses `itemSchema` of 3.2.

- All methods, with `query` and `additionalOperations`. The path of the first server precedes each address
- Every 2xx is a result and any other status a failure. `default` stands for each status that nobody declared
- Operations that offer JSON and a stream become one for each, such as `create_chat` and `create_chat_stream`
- Server-sent events of one name are one event, whose data has the type of any of them. When one is JSON and another text, the operation is left out
- Parameters in path, query, header and cookie, in the styles `simple`, `form` and `cookie`, or as JSON
- JSON, forms with files, text and bytes as a body. Answers can also be JSON Lines and server-sent events
- `readOnly` fields leave requests and `writeOnly` fields leave answers. A schema without either has one type in both
- Schemas with a `discriminator` and no `oneOf` are any of the schemas that extend them

Operations take their name from `operationId`. When it ends with its own path and method, as FastAPI's do, that end goes, so `get_order_orders__id__get` is `get_order`. Without an ID, method and path make the name.

Operations that no client can write are left out of it, such as one with a `deepObject` parameter. `generate` names each with its place and the reason, as in `openapi.json#/paths/~1orders/get/parameters/1`. It also names what stays in the description without a counterpart: headers and links of an answer, callbacks, webhooks, further media types of one answer, and keys in the query.

### [06.3]-[TYPED_CLIENTS]

Apps that request a [described process](#062-described_processes) get a client for it beside their reader. A change of the description is a type error in the caller once the client is written again.

```ts
import { isOrdersFailure, ordersClient } from './zirbana/clients/orders.ts';

const orders = ordersClient();

export const cancel = async (id: string, signal: AbortSignal): Promise<string> => {
    try {
        await orders.cancelOrder({ id }, { signal });
        return 'Cancelled';
    } catch (error) {
        if (isOrdersFailure(error) && error.operation === 'cancelOrder' && error.status === 409) return error.body.title;
        throw error;
    }
};
```

| [INDEX] | [LANGUAGE] | [FILE]                            | [CLIENT]                                |
| :-----: | :--------- | :-------------------------------- | :-------------------------------------- |
|  [01]   | TypeScript | `zirbana/clients/orders.ts`       | `ordersClient()`                        |
|  [02]   | Python     | `app_resources/clients/orders.py` | `OrdersClient()`, `AsyncOrdersClient()` |
|  [03]   | C#         | `zirbana/OrdersApi.g.cs`          | `new OrdersClient()`                    |
|  [04]   | Rust       | `resources/clients/orders.rs`     | `orders::Client::from_environment()`    |

JavaScript apps import the TypeScript file.

Clients over gRPC need packages of their language:
- TypeScript and JavaScript: `@connectrpc/connect`, `@connectrpc/connect-node`, `@bufbuild/protobuf` and `protoc-gen-es`
- Python: `connectrpc`, `protoc-gen-py` and `protoc-gen-connectrpc`
- C#: `Grpc.Net.Client`, `Google.Protobuf` and `Grpc.Tools`
- Rust: `tonic`, `tonic-prost` and `prost`

These rules hold in every language:
- Each process has a module of its own, named by the key of the request
- Types have the names of the description, and a second process renames none of them
- Each field of a form is an argument of the call, as a parameter is. Required fields make their form required, unless it states `required: false`
- Arguments of one name are numbered (`id`, `id2`): first those of the path, then other parameters, then fields of a form
- Schemas that are equal in requests and answers have one type. Otherwise the caller sends `OrderInput` and receives `Order`
- Unknown fields and unknown words of an enumeration pass in an answer, and in a type that requests share with it
- `OrderInput` takes what the description lists
- Documented failures have a type by operation and status. Any other answer is a failure with status, headers and body, redirects included
- Documented statuses decide, also where there is only one
- Operations that a client lacks stand in its documentation, with the reason
- JSON that states another content type, or comes without a body, is an answer nobody documented
- Whole numbers stay exact beyond 2^53
- Text is sent as UTF-8, also where the description states another charset
- Server-sent events of a name the description lacks arrive as unrecognized ones
- Events described without a name stand for all of them, with their type
- Streams have the status and the content type that the description states
- Lines or events in another form are an answer nobody documented, with their bytes
- Streams that break fail, and one that is left early closes its connection
- Callers state cancellation, deadlines, retries and headers such as `authorization`. Their headers replace those the client sets
- Clients add none of these, and keep no cookie for the next call
- Clients trust the authority of their connection for that connection alone

`ordersClient()` reads the address of the process as the reader does. In a test, pass the process that the test leased, as in `ordersClient(lease)`. [TypeScript clients](../../crates/definition/configuration/README.md#074-typescript_clients) list what an operation takes and returns.

gRPC clients are the official ones of each language. The generator comes from the dependencies of the app, as its output has to fit the runtime there. In TypeScript, `stockClient()` returns the [Connect](https://connectrpc.com/docs/node/using-clients) client of the service `Stock`, and the messages stand in `zirbana/clients/stock/`. A missing package is refused by name.

In Python, each documented failure is an exception that `except` selects and `match` narrows:

```python
from contextlib import aclosing
from shop.app_resources.clients.orders import AsyncOrdersClient, CancelOrderConflictError, OrdersClient


def cancel(orders: OrdersClient, order: str) -> str:
    try:
        orders.cancel_order(id=order)
    except CancelOrderConflictError as failure:
        return failure.body["title"]
    return "Cancelled"


async def wait_for_payment(order: str) -> None:
    async with AsyncOrdersClient() as orders, aclosing(orders.watch_orders()) as changes:
        async for change in changes:
            if change.data["id"] == order and change.data["state"] == "paid":
                return
```

These calls need `httpx2`. [Python clients](../../crates/definition/configuration/README.md#073-python_clients) list what an operation takes and returns.

In C#, each failure that the description states is a case of a record for the operation:

```csharp
using Zirbana;
using Zirbana.ShopApp.OrdersApi;

using OrdersClient orders = new();
try
{
    await orders.CancelOrderAsync(id, cancellationToken: stop);
}
catch (ApiException<CancelOrderFailure> refused) when (refused.Failure is CancelOrderFailure.Conflict(var problem))
{
    Console.WriteLine(problem.Title);
}
```

What an operation takes and returns in C# stands in the [`Zirbana` package](../../sdks/dotnet/Zirbana/README.md#05-call_processes), with clients from `IHttpClientFactory`, doubles for a test and gRPC channels.

In Rust, a documented failure is a case of an enum for the operation:

```rust
use crate::resources::clients::CallError;
use crate::resources::clients::orders::{CancelOrderError, Client};

pub async fn cancel(orders: &Client, id: &str) -> Result<String, Box<dyn std::error::Error>> {
    match orders.cancel_order(id).await {
        Err(CallError::Documented(_, CancelOrderError::Conflict(problem))) => Ok(problem.title),
        answer => Ok(answer.map(|()| "Cancelled".to_owned())?),
    }
}
```

`Client::from_environment()?` opens such a client. A test passes `Client::new` the process that it reads from the `variables` of the app it leased. For gRPC, `StockClient::new(clients::stock::connect()?)` does the same, and `clients::grpc::endpoint` turns any process into an [endpoint of `tonic`](https://docs.rs/tonic/latest/tonic/transport/channel/struct.Endpoint.html). The engine generates that code itself, for one release of `tonic` and `prost`. [Rust clients](../../crates/definition/configuration/README.md#072-rust_clients) list what an operation takes and returns.

## [07]-[NOT_BUILT]

Copies of an app cannot be replaced one after the other, without a release, when another backend gives the app a next login. A grant counts its uses by app, so that login makes a release of the version the app already has.
