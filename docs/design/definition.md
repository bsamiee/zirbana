# [DEFINITION]

[SHAPE](../SHAPE.md) shows how to write a definition. These are the rules behind it, and what a changed definition can lose.

## [01]-[EVALUATION]

Commands that work on a project run its definition first, `backend.ts` with `node` or `backend.py` with `python3`, as `PATH` finds them. The engine refuses a definition that an SDK of another version wrote, so update both together.

Every fault comes back at once, each with the place of its value. Where a secret can stand, the message leaves the value out.

## [02]-[IDENTITY]

Each declaration and each recorded part has one address, written as `<kind>:<name>` parts from owner to part. Plans, reports, state and commands all use this text.

| [INDEX] | [SUBJECT]                | [ADDRESS]                                         |
| :-----: | :----------------------- | :------------------------------------------------ |
|  [01]   | App and its process      | `app:shop`, `app:shop/process:web`                |
|  [02]   | Request of one app       | `app:shop/database:db`, `app:shop/cache:sessions` |
|  [03]   | Named bucket or queue    | `bucket:media`, `queue:orders`                    |
|  [04]   | Machine and what it uses | `machine:web`, `disk:data`, `address:edge`        |
|  [05]   | Network and its part     | `network:main`, `network:main/subnet:10.0.1.0/24` |
|  [06]   | Service and workload     | `instance:primary`, `container:search`            |
|  [07]   | Domain                   | `zone:example.com`, `route:shop.example.com`      |

PostgreSQL reserves logins that begin with `pg_`, and each login of an app begins with the app's name. An app called `pg` is therefore refused once it asks for a database, queue or stream.

Changing an address declares something new. A database under a new name is a new, empty database, and the old one stays behind with its data. So does a bucket without a name once you name it. `aliases` ties the new name to the old one.

Backend and environment names have no alias, as they are part of every record and container name. Another name there starts a second deployment, and the first one keeps running without a definition. [Previews](releases.md#061-previews) of a renamed production environment run on, and deliveries under its new name take them over.

### [02.1]-[ALIASES]

`aliases` lists the former addresses of a declaration. Here the app `shop` becomes `orders`, and its database key `db` becomes `ledger`:

```ts
import { app, backend, environment, machine, node, postgres, ssh } from 'zirbana';

const orders = app('orders', node('./orders'), {
    aliases: ['app:shop'],
    resources: { ledger: postgres({ aliases: ['app:shop/database:db'], protect: true }) },
});

export default backend('studio', orders, environment('production', machine('web', ssh({ host: '203.0.113.7' }))));
```

`plan` lists each move. The first command that changes the environment then moves everything recorded at and below the former address, also when it names one app alone. While another run holds a part of the environment, that command is refused with status 75.

Data, native IDs and names at the servers stay, so the database above is still `shop_db`. Containers and daemons carry the name of their declaration and start again under the new one. Secrets are looked up by name as well. After this rename, supply `ZIRBANA_APP_ORDERS__TOKEN` in place of `ZIRBANA_APP_SHOP__TOKEN`, and for a renamed machine its `ZIRBANA_MACHINE_<NAME>_KEY`.

Every environment and every checkout has its own record. Remove an alias once all of them applied it. After a second rename, list both former addresses. To undo a rename, restore the former name and list the newer address as its alias.

State the alias in the same change as the new name. If you applied the new name without it, both addresses hold something, and adding the alias is refused.

### [02.2]-[PROTECTION]

Removing a declaration deletes no data but that of a cache, with or without `protect`. [Removal](releases.md#07-removal) says what stops, what stays and how to delete data by name.

`protect: true` counts from the next `apply` on, for the declaration and everything below its address:
- After its declaration is gone, the object keeps running, and so does the server of a protected database
- `destroy` keeps it, also when `--delete` names it, and `retireMachine` refuses a protected machine
- `backup remove` refuses the archives of a protected database or key-value store
- Everything on the server of a protected `instance` stays as if protected itself, with its archives. Remove its protection to delete any of it
- Plans that would remove a part of a protected object are refused whole, such as the peering of a protected network

Protected apps cover their own databases, but not a named bucket or queue they use. Protection also guards the object and not its content. SQL of the app, `allow` in a [declared schema](postgresql.md#03-declarative_schema) and `expire` on a bucket delete as before.

To release an object, keep the declaration that states `protect`, set `protect` to `false` or leave it out, and apply. Removing the declaration together with its `protect` releases nothing. If the declaration is already gone, declare it again first. Data on a machine that left the definition is released [without an `apply`](machines.md#07-loss).

## [03]-[EXISTING_OBJECTS]

`existing` and `adopt` take the native ID of an object that was made elsewhere. `existing` uses the object and leaves its management to whoever made it. `adopt` makes this environment its manager.

| [INDEX] | [EVENT]                          | [EXISTING]                       | [ADOPT]                                          |
| :-----: | :------------------------------- | :------------------------------- | :----------------------------------------------- |
|  [01]   | Object differs from declaration  | Plan refuses it                  | Changed to match, such as a larger disk          |
|  [02]   | Declaration removed              | Next complete `apply` forgets it | Stays recorded until `destroy --delete` names it |
|  [03]   | Option removed, declaration kept | New object is created            | Object stays managed and adopted                 |

With `existing`, the engine still runs containers on an existing machine, creates subnets in an existing network and databases on an existing server, and writes records into an existing zone.

Before the first `existing` or `adopt` in an account, `plan` lists what the account holds in that location, with the owner of each object. Where you stated an object, it also names the fields that would change or conflict. Read this list before you apply an `adopt`, as a machine of another size is stopped and resized.

Objects with the [mark](providers.md#03-ownership) of another project are refused, unless you [state that mark](#032-lost_state). Hostinger and Cloudflare keep no mark, nor do Google Cloud for networks and DigitalOcean for networks, zones and reserved addresses. There nothing stops another project from adopting the same object.

State remembers that an object was adopted, also after `adopt` left the definition. A DNS zone is the exception. Without `adopt`, the engine lets go of it and reads the zone that serves the domain.

To let go of an object, state its ID as `existing`. The next `apply` replaces its mark with one that names nobody, and any environment can then adopt it. Machines you own, and machines under `existing`, are forgotten by the next complete `apply` after they left the definition, unless state records data on them.

### [03.1]-[DATABASES_AND_BUCKETS]

In an `override`, the native ID is the name of a database or bucket on the server that serves the app. Database names with `/`, `?`, `#` or a line break are refused, as clients read them in a URL in different ways.

```ts
import { app, backend, environment, instance, machine, node, override, postgres } from 'zirbana';
import { digitalocean } from 'zirbana/digitalocean';

const orders = app('orders', node('./orders'), { resources: { db: postgres() } });
const web = machine('web', digitalocean.droplet({ region: 'fra1', size: 's-1vcpu-1gb' }), { adopt: '481516234' });
const primary = instance('postgres', 'primary', { serves: [orders] });
const ledger = override(orders, { resources: { db: { existing: 'ledger' } } });

export default backend('studio', orders, environment('production', web, primary, ledger));
```

`existing` gives each app that uses the database a login of its own, which reads and writes the rows of every table. Tables made later need another `apply` before the app can use them. Once the app no longer reads the database, an `apply` of the whole environment ends that access after the release. This login cannot create tables, and a request with `structure`, `extensions`, `settings` or `tempFilePercent` is refused at that field. Queues and streams need tables of their own and therefore `adopt`. An existing bucket keeps its policies, and the app gets a key for its objects.

`adopt` takes the database with its tables. Its login of the same name gets a new password, unless this environment already holds one for it. All tables go to that login, and their former owners lose access. Programs that used the database before stop working until they have the new password. The declared schema, extensions and settings then apply as to any other database. `adopt` refuses `postgres` and names that begin with `pg_`, as PostgreSQL reserves these logins. `existing` takes such a database.

Apps that already have a database of their own under that key cannot switch to another one. Use a new key, or remove the request and delete its data first.

### [03.2]-[LOST_STATE]

After the state of an environment is lost, its objects still carry the ID of their orders. `plan` prints that ID beside each object of an account in which you `adopt` one, and the supplier's console shows it too. State it as `mark` beside `adopt`:

```ts
import { machine } from 'zirbana';
import { digitalocean } from 'zirbana/digitalocean';

const size = { region: 'fra1', size: 's-1vcpu-1gb' };
export const web = machine('web', digitalocean.droplet(size), { adopt: '481516234', mark: '0198c0de-6f1a-7c3e-9b2d-5a4f3e2d1c0b' });
```

- `apply` takes the object when it carries this mark or none, and puts the ID of its own order there. Under any other mark, it refuses the object
- Environments that still have their state can no longer change or remove an object you take this way. Make sure that nobody runs them
- `mark` works for machines, disks, snapshots, images, addresses, hosted servers and zones. Kinds that keep no mark need `adopt` alone
- Networks take no `mark`. Under the former names of backend, environment and network, `apply` finds the ones it made without `adopt`
- Databases, buckets and queues on a machine stay closed, as [the lost state held their passwords](machines.md#07-loss)

## [04]-[REFERENCES]

Evaluation refuses apps that need each other in a circle. It also refuses an app with a `release` task that needs a process of its own, as this task runs before it.

Environments that list their `apps` also have to list the receiver of each named queue they send to, and each app they call.

## [05]-[STORES]

`state` on the backend and `backups(store)` in an environment take the same builders: `aws.s3`, `cloudflare.r2`, `google.storage`, `azure.blob` and `s3Compatible`. `backblaze.b2` holds backups alone, as state needs conditional writes. A supplier behind `s3Compatible` needs them for state too. `postgresStore` holds state alone.

Create the bucket or database yourself, and use separate buckets for state and backups. Credentials are the [variables of the supplier](providers.md#01-accounts), and `PGPASSWORD` for `postgresStore`.

- `state` also needs `ZIRBANA_ROOT_KEY`, which [encrypts it](security.md#03-state_keys)
- Records stand under `<backend>/<environment>`, so only backends with different names can share a store
- `AZURE_ACCESS_TOKEN` must be issued for `https://storage.azure.com`, which does not cover Azure machines. Use a `credential` prefix to hold both
- `postgresStore` needs PostgreSQL 13 or later. Its login needs `CREATE` on the schema `public` for the table `state_records`

Run [`state move`](../../cli/README.md#014-state) before you name another store. An empty store looks like an environment that was never applied, and `apply` would order its machines again.

## [06]-[APP_ACCESS]

Resources and settings reach an app as environment variables. `db` under `resources` gives `ZIRBANA_DB_URL`, `ZIRBANA_DB_POOL_URL` and further fields, and a setting `profile` gives `ZIRBANA_PROFILE`. `zirbana generate` writes a typed reader for them into each app. `up`, `exec` and image builds write it anew from the current definition. `generate` names every refused SQL statement of the [queries](../SHAPE.md#03-app_access) at once.

| [INDEX] | [SOURCE]              | [FILE]                      | [FOLDER]                                            |
| :-----: | :-------------------- | :-------------------------- | :-------------------------------------------------- |
|  [01]   | Node                  | `zirbana/resources.ts`      | Root that `tsconfig.json` compiles, else app folder |
|  [02]   | Node, `jsconfig.json` | `zirbana/resources.js`      | Root that `jsconfig.json` compiles                  |
|  [03]   | Static `files`        | `zirbana/resources.js`      | Folder of the files                                 |
|  [04]   | Python                | `app_resources/__init__.py` | Package of the app, else the folder of its modules  |
|  [05]   | C#                    | `zirbana/Zirbana.g.cs`      | Folder of the project file                          |
|  [06]   | Rust                  | `resources/mod.rs`          | Beside the source file of the target                |

Beside the file stands a `.gitignore` that keeps it out of the repository. To check the file in, delete that `.gitignore`, and it stays deleted. Delete it too if you build a wheel of the app with Poetry, which leaves ignored files out.

When you remove an app, move it or run it from an image, the next `generate` deletes its former file with the `.gitignore`, and the folder if nothing else is in it. `up` and `exec` do the same when they write a file. `generate` lists what it deleted. A file whose text you changed and a folder with files of your own stay, and the command warns of them once.

`.zirbana/generated.json` beside the definition lists the files the engine wrote, and git ignores it. Each checkout has its own, and it moves with the folder. Without that record, former files stay until you delete them.

Readers such as `getDb()` check the variables of their own resource. `resources()` checks those of the whole app, so call it at the start of a program that must not run with a part of them.

Printed records show `<hidden>` for credentials. A field on its own prints its real value in Node, and with `print` in Python.

`files` apps get public fields alone, through `await loadResources()` in the browser.

## [07]-[NOT_BUILT]

- References to outputs of another project are written `studio/production/app:shop/database:db@<revision>`, `RecordedAddress` in Rust
- Fields of a definition take such a reference, and its values come from the producer's state at that revision
- Such a reference stays at its revision until its own definition changes, so that no release of the producer reaches a consumer unseen
- Producers keep object and revision while a consumer refers to them, as they cannot see who needs them. Until then, state `protect` there
- Builds take public outputs alone, as images show them
- Plans show an output that does not exist yet as its expression and type, and the changes that need it wait for its value
- Definitions in C# and Rust write the same document and source positions as the present ones, so that one decoder finds the faults
