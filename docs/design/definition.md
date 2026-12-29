# [DEFINITION]

[SHAPE](../SHAPE.md) shows what a team writes. Each declaration names an object or a request. References link declarations before a plan selects servers, reads accounts or resolves connections.

## [01]-[EVALUATION]

Project commands start at the working directory or `-C` and search upward. The nearest directory with a regular `backend.ts` or `backend.py` becomes the project root. A directory containing both definitions is ambiguous.

Definition evaluation runs `node` for TypeScript's default export or `python3` for Python's `project`. Both evaluators emit a document and source positions.

Node loads `ZIRBANA_EVALUATOR` or `zirbana/evaluation`. The [standalone evaluator](../../README.md#01-start) supplies `zirbana` when the project has no local copy. For Python, install the [SDK](../../sdks/python/zirbana/README.md) where `python3` can import `zirbana.evaluation`.

Rust callers can construct a `Document` and call `compile()`, or use `Project::from_json` from the [definition library](../../crates/definition/project/README.md).

`schema` holds the document's SDK version. A stable engine accepts stable versions of its own major up to its own release. At major zero, minor versions must also match. A prerelease requires the same release and prerelease identifier. Comparison ignores SemVer build metadata.

This range applies to definitions alone. [Saved deployment plans](releases.md#01-plans) identify the engine by package version and build revision. A build without an embedded revision uses the executable's digest in its place.

`zirbana config` prints the evaluated document. `zirbana config --schema` prints its JSON Schema. Decoding reports the first malformed or unknown field. Compilation reports definition rule violations together, with file and line where available. Diagnostics for secret inputs name fields without their values. Planning compares the compiled definition with one environment and reports [unsupported choices](../SHAPE.md#02-unsupported_choices).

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

Existing databases grant no right to create tables. Omit `structure`, `extensions`, `settings` and `limits.tempFilePercent`. Queues and streams need managed tables. Choose a different database for their writes or adopt the existing database.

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

## [04]-[REFERENCES]

Pass declarations between builders. For example, `place(api.processes.web, { on: web })` selects a process and a machine. The document carries their addresses. A resource key names the connection within one app. In `resources: { orders: receive(receipts) }`, the app reads `orders` while operators address the named queue.

When `apps` limits an environment, include called apps and named queue receivers. Compilation refuses missing process references, cycles between apps and a release task depending on a process of its own app. Release tasks run before those processes.

Apps requesting a process under `resources` get a connection with its resolved URL. Placement keeps the caller and target on one machine. A [public route](routes.md) gives a process an external address through ingress.

### [04.1]-[PROGRAM_VALUES]

App `env` supplies variables to every process. Process `env` replaces matching entries. `exec` uses app `env` without process overrides. Containers and daemons supply their own `env`. Build variables and secret mounts belong on the [source](builds.md).

In an app or its processes, `connectionField` and `appSetting` select that app's resources and settings by key. Each selector in a `join` chooses its own app. Here the inner join builds a database address and the outer join adds the app's title.

```ts
import { app, appSetting, connectionField, join, node, postgres } from 'zirbana';

const api = app('api', node('./api'), {
    resources: { db: postgres() },
    settings: { title: 'Guestbook' },
    env: {
        LABEL: join([appSetting('title'), ' on ', join([connectionField('db', 'host'), ':', connectionField('db', 'port')])]),
    },
});
```

Containers and daemons have no implicit app. Name the supplying app on each setting and connection selector, as in `appSetting('title', { app: api })` or Python's `connection_field("db", "host", app=api)`. Use the same form to read another app's values. Selecting its database URL uses its login. Request a separate database for separate access.

Connection fields depend on the resource and the supplying app's source. PostgreSQL and caches both offer `host` and `port`. Databases, queues and streams also offer `poolUrl`. [Static apps](#061-static_files) expose public fields such as the database host and omit URLs that contain credentials.

| [INDEX] | [VALUE]          | [RESOLUTION]                                                                            |
| :-----: | :--------------- | :-------------------------------------------------------------------------------------- |
|  [01]   | Text             | Literal text, with no shell expansion                                                   |
|  [02]   | App setting      | Setting of the selected app after local or named overrides                              |
|  [03]   | Named secret     | Entry in the application secret source                                                  |
|  [04]   | Connection field | Field such as `poolUrl` of an app's `db`, resolved for the consuming host or container  |
|  [05]   | Public URL       | Origin of a public route at that domain, including any HTTP port and excluding the path |
|  [06]   | Machine address  | Host address of a selected machine                                                      |
|  [07]   | Join             | Text of each part in order, with no implicit separator                                  |

Planning a named environment reports absent fields and unavailable targets. Plans describe value sources and record a fingerprint without printing resolved text, even when a join mixes a secret with literals.

Supply a `local` URL for a public origin in development, and a `local` host for a deployment machine. A plain setting can supply a local value of the same type. A named environment can override the deployed value. Give a secret setting an explicit source name so apps can read the same entry under different keys. Application values, supplier credentials and state credentials select their [secret sources](security.md#011-sources) independently.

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

`zirbana generate` writes readers. `up`, `exec` and app builds refresh the readers they use. [Named queries](../SHAPE.md#03-app_access) add functions for prepared SQL statements in Node and Python. Generation reports refused statements together.

| [INDEX] | [APP]                      | [GENERATED_FILE]            | [FOLDER]                             |
| :-----: | :------------------------- | :-------------------------- | :----------------------------------- |
|  [01]   | Node                       | `zirbana/resources.ts`      | Compiler-selected folder or app root |
|  [02]   | Node, only `jsconfig.json` | `zirbana/resources.js`      | Compiler-selected folder             |
|  [03]   | `files('public')`          | `zirbana/resources.js`      | `public`                             |
|  [04]   | Python                     | `app_resources/__init__.py` | App package or module folder         |
|  [05]   | C#                         | `zirbana/Zirbana.g.cs`      | Project file folder                  |
|  [06]   | Rust                       | `resources/mod.rs`          | Target source folder                 |

Importing a generated file opens no connection. A reader reports missing or malformed values at each call. To read a server app's settings and connections at startup use `resources()` in Node or Python, `Resources.Load()` in C# or `resources::RESOURCES.read()` in Rust. Programs from a container image or Dockerfile read environment variables directly. Default record diagnostics mask credentials. Printing an individual field in Node or Python can show its value.

Ordinary readers need no SDK package. [Typed messages](../../crates/definition/configuration/README.md#04-messages) and named queries have their own dependencies. C# and Rust can use shared connection types when the app depends on `Zirbana` or `zirbana-resources`.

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
- Give pending plan values a type and producer so callers can distinguish a future output from a missing field or failed observation
- Pin cross-project imports to a `RecordedAddress` such as `studio/production/app:shop/database:db@<revision>` to keep reviewed inputs stable
- Grant access to the selected field and consumer alone. Reading one endpoint should require no access to the producer's state
- Retain exported objects and revisions until consumers release them so replacement and rollback preserve access
- Use `protect` on shared objects until producers can track who depends on them
- Use only public outputs in build arguments. Keep joins containing credentials in secret mounts because image readers can inspect arguments
- Evaluate C# and Rust definitions through the same document and source map to keep diagnostics consistent
