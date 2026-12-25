# [DEFINITION]

This document explains the rules behind a definition: how the engine reads it, what gives a declaration its identity, and which objects and data a changed definition can lose. [SHAPE](../SHAPE.md) shows how to write one.

## [01]-[EVALUATION]

Commands that work on a project first run its definition, `backend.ts` with `node` or `backend.py` with `python3`, as `PATH` finds them. With both files in the folder, or neither, the command stops before it runs anything.

What a definition prints goes to standard error, and `zirbana config` prints the evaluated document as JSON on standard output. That document names the version of the SDK that wrote it. An engine of another version refuses it, so update both together.

| [INDEX] | [FAULT]                                                       | [REPORTED]                                        |
| :-----: | :------------------------------------------------------------ | :------------------------------------------------ |
|  [01]   | Exception in the definition                                   | Its message and the frames of your own files      |
|  [02]   | Value that JSON cannot hold, such as a builder without a call | Every one, with path and line                     |
|  [03]   | Unknown option or malformed value                             | First one with its line, as decoding stops there  |
|  [04]   | Broken rule, such as a missing reference or a repeated name   | Every one, with the lines of related declarations |

Python reports the line of the argument or literal key at fault, and TypeScript the line of the builder call that holds it. In TypeScript, an option whose value is `undefined` and a promise without `await` are faults of row 02. What `plan` finds later, such as a choice no supplier can serve, is listed as `unresolved` under the address of its declaration.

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

Requests take the name of their app and their key under `resources`. Named buckets and queues have one address for every app that requests them. Naming a bucket that had no name gives it a new address.

Changing an address declares something new. A database under a new name is a new, empty database, and the old one stays behind with its data. `aliases` ties the new name to the old one. Backend and environment names have no alias, as they are part of every record and container name. Another name there starts a second deployment, and the first one keeps running without a definition.

| [INDEX] | [DECLARATION]                                         | [ALIASES] | [PROTECT]    | [EXISTING]    | [ADOPT]       |
| :-----: | :---------------------------------------------------- | :-------- | :----------- | :------------ | :------------ |
|  [01]   | App, route, cache, key-value store, queue, stream     | Yes       | Yes          | No            | No            |
|  [02]   | Database, bucket                                      | Yes       | Yes          | In `override` | In `override` |
|  [03]   | Machine at a supplier, disk, snapshot, image, address | Yes       | Yes          | Yes           | Yes           |
|  [04]   | Network, subnet, NAT gateway, managed database server | Yes       | Yes          | Yes           | Yes           |
|  [05]   | `ssh` machine, container, daemon, self-hosted server  | Yes       | Yes          | No            | No            |
|  [06]   | DNS zone                                              | No        | With `adopt` | Yes           | Yes           |
|  [07]   | Cloudflare tunnel                                     | Yes       | Yes          | No            | Yes           |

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

`plan` lists each move. The first command that changes the environment then moves everything recorded at and below the former address in one write, before its own work. That write covers the whole environment, also when the command names one app. While another run holds a part of the environment, it is refused with status 75.

Data, native IDs and names at the servers stay, so the database above is still `shop_db`. Containers and daemons carry the name of their declaration and start again under the new one. Secrets are looked up by name as well. After this rename, supply `ZIRBANA_APP_ORDERS__TOKEN` in place of `ZIRBANA_APP_SHOP__TOKEN`, and for a renamed machine its `ZIRBANA_MACHINE_<NAME>_KEY`.

Every environment and every checkout has its own record. Remove an alias once all of them applied it. After a second rename, list both former addresses. To undo a rename, restore the former name and list the newer address as its alias.

`rollback` can return to a release from before the rename of an app. It refuses one from before the rename of a request that holds data, as that release asks for a key that is gone.

Evaluation refuses a former address that is still declared, is of another kind, or is claimed by more than one declaration. To swap names, apply a third name in between. If you applied the new name without its alias, both addresses hold something, and adding the alias is refused.

### [02.2]-[PROTECTION]

Removing a declaration deletes no data, with or without `protect`. The next `apply` of the whole environment stops what ran for it, and objects at a supplier wait for `destroy`. Databases, key-value stores and buckets keep their volume and credentials until you name them, as in `zirbana destroy production --apply --delete app:shop/database:db`. Caches are not kept.

`protect: true` counts from the next `apply` on, for the declaration and everything below its address:
- After its declaration is gone, the object keeps running, and so does the server of a protected database
- `destroy` keeps it, also when `--delete` names it, and `retireMachine` refuses a protected machine
- Plans that would remove a part of a protected object are refused whole, such as the peering of a protected network

Protected apps cover their own databases, but not a named bucket or queue they use. Protection also guards the object and not its content. SQL of the app, `allow` in a [declared schema](postgresql.md#03-declarative_schema) and `expire` on a bucket delete as before.

To release an object, keep its declaration, set `protect` to `false` or leave it out, and apply. Removing the declaration together with its `protect` releases nothing. If the declaration is already gone, declare it again first.

## [03]-[EXISTING_OBJECTS]

`existing` and `adopt` take the native ID of an object that was made elsewhere. `existing` uses the object and leaves its management to whoever made it. `adopt` makes this environment its manager.

| [INDEX] | [EVENT]                          | [EXISTING]                       | [ADOPT]                                          |
| :-----: | :------------------------------- | :------------------------------- | :----------------------------------------------- |
|  [01]   | Object differs from declaration  | Plan refuses it                  | Changed to match, such as a larger disk          |
|  [02]   | Mark at the supplier             | None                             | Tag, label or key `owning-request`               |
|  [03]   | Declaration removed              | Next complete `apply` forgets it | Stays recorded until `destroy --delete` names it |
|  [04]   | Option removed, declaration kept | New object is created            | Object stays managed                             |
|  [05]   | Another native ID stated         | Next `apply` uses that object    | Refused while the first object is recorded       |

`existing` still uses the object. The engine runs containers on an existing machine, creates subnets in an existing network and databases on an existing server, and writes records into an existing zone.

Before the first `existing` or `adopt` in an account, `plan` lists what the account holds in that location, with the owner of each object. Where you stated an object, it also names the fields that would change or conflict. Read this list before you apply an `adopt`, as a machine of another size is stopped and resized.

Objects with the mark of another project are refused, and so are those that another declaration holds. Some suppliers keep no mark, among them Hostinger, Cloudflare, and DigitalOcean for networks and reserved addresses. There nothing stops another project from adopting the same object.

Keep `adopt` in the definition. A machine is found by it, and without it `destroy` removes an undeclared address or tunnel without asking for its name. Machines are never removed by `destroy`. `retireMachine` does that, for adopted ones too.

To let go of an adopted object, state its ID as `existing`. Its mark stays at the supplier. Delete `owning-request` there before any environment adopts the object again.

Containers, daemons and self-hosted servers take neither option, as the engine could not mark them as its own. Docker fixes the labels of a container when it creates it, and service managers record no owner.

### [03.1]-[DATABASES_AND_BUCKETS]

In an `override`, the native ID is the name of a database or bucket on the server that serves the app:

```ts
import { app, backend, environment, instance, machine, node, override, postgres } from 'zirbana';
import { digitalocean } from 'zirbana/digitalocean';

const orders = app('orders', node('./orders'), { resources: { db: postgres() } });
const web = machine('web', digitalocean.droplet({ region: 'fra1', size: 's-1vcpu-1gb' }), { adopt: '481516234' });
const primary = instance('postgres', 'primary', { serves: [orders] });
const ledger = override(orders, { resources: { db: { existing: 'ledger' } } });

export default backend('studio', orders, environment('production', web, primary, ledger));
```

`existing` gives the app a login of its own, which reads and writes the rows of every table. Tables made later need another `apply` before the app can use them. This login cannot create tables, and the declared `structure`, `extensions` and `settings` are not applied. Queues and streams need tables of their own and therefore `adopt`. An existing bucket keeps its policies, and the app gets a key for its objects.

`adopt` takes the database with its tables. Its login of the same name gets a new password, all tables go to that login, and their former owners lose access. The plan warns of this, as programs that used the database before stop working until they have the new password. The declared schema, extensions and settings then apply as to any other database.

If you later leave out `existing`, the app gets a new, empty database. If you leave out `adopt`, it keeps the adopted one. An app that already has a database of its own under that key cannot switch to another one. Use a new key, or remove the request and delete its data first.

## [04]-[REFERENCES]

Builders write the address of a [declaration you pass](../SHAPE.md#014-references). `database` of a queue and `seed` of a process take a request of the same app and write its key. If the app holds this request under more than one key, state the key as text.

Between apps, evaluation refuses:
- Calls to an app whose process listens on no port, or that does not run in an environment of its caller
- Apps that need each other in a circle, and `files` apps that call another one
- Apps with a release task that need a process of their own, as this task runs before it
- Named queues without a receiver, in the backend or in an environment that sends to them, or with more than one
- Named buckets and queues that apps request with different options

## [05]-[STORES]

`state` on the backend and `backups(store)` in an environment take the same builders. Create the bucket or database yourself, and use separate buckets for state and backups.

| [INDEX] | [STORE]          | [STATE]                   | [BACKUPS] | [WITHOUT_VARIABLES]                         |
| :-----: | :--------------- | :------------------------ | :-------- | :------------------------------------------ |
|  [01]   | `aws.s3`         | Yes                       | Yes       | AWS profile, SSO or role of the computer    |
|  [02]   | `cloudflare.r2`  | Yes                       | Yes       | Refused                                     |
|  [03]   | `s3Compatible`   | With conditional writes   | Yes       | Refused                                     |
|  [04]   | `backblaze.b2`   | No, no conditional writes | Yes       | Refused                                     |
|  [05]   | `google.storage` | Yes                       | Yes       | Application Default Credentials             |
|  [06]   | `azure.blob`     | Yes                       | Yes       | Managed identity, or login of `az` or `azd` |
|  [07]   | `postgresStore`  | Yes                       | No        | Refused                                     |

Set all variables of one row. When more than one row of a store is complete, the first one counts.

| [INDEX] | [STORE]          | [VARIABLES]                                                        | [OPTIONAL]             |
| :-----: | :--------------- | :----------------------------------------------------------------- | :--------------------- |
|  [01]   | `aws.s3`         | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`                       | `AWS_SESSION_TOKEN`    |
|  [02]   | `aws.s3`         | `AWS_ROLE_ARN`, `AWS_WEB_IDENTITY_TOKEN_FILE`                      | None                   |
|  [03]   | `cloudflare.r2`  | `R2_ACCESS_KEY_ID`, `R2_SECRET_ACCESS_KEY`, `R2_ENDPOINT`          | `R2_SESSION_TOKEN`     |
|  [04]   | `s3Compatible`   | `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY`                         | `S3_SESSION_TOKEN`     |
|  [05]   | `backblaze.b2`   | `B2_APPLICATION_KEY_ID`, `B2_APPLICATION_KEY`                      | None                   |
|  [06]   | `google.storage` | `GOOGLE_SERVICE_ACCOUNT_JSON`                                      | None                   |
|  [07]   | `google.storage` | `GOOGLE_EXTERNAL_ACCOUNT_JSON`                                     | None                   |
|  [08]   | `azure.blob`     | `AZURE_ACCESS_TOKEN`                                               | `AZURE_AUTHORITY_HOST` |
|  [09]   | `azure.blob`     | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`        | `AZURE_AUTHORITY_HOST` |
|  [10]   | `azure.blob`     | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_FEDERATED_TOKEN_FILE` | `AZURE_AUTHORITY_HOST` |
|  [11]   | `postgresStore`  | `PGPASSWORD`                                                       | None                   |

`credential: 'ARCHIVE'` on a store puts `ARCHIVE_` before each name, as in `ARCHIVE_AWS_ACCESS_KEY_ID`. Such a store never uses the login of the computer. Without a prefix, that login counts only when no variable of the store is set. An incomplete set is refused.

- `GOOGLE_*_JSON` hold the text of the credential file and not its path
- `R2_ENDPOINT` is `https://<account>.r2.cloudflarestorage.com`
- `AZURE_ACCESS_TOKEN` must be issued for `https://storage.azure.com`, which does not cover Azure machines. Use a prefix to hold both
- `aws.s3` without `region` takes that of the AWS configuration, and asks the bucket when it is absent or `us-east-1`
- `postgresStore` needs PostgreSQL 18 or later. Its URL names the user and holds no password
- On first use `postgresStore` creates the table `public.state_records`, for which its login needs `CREATE` on that schema

With `doppler.project` as secret store, these names are read from the Doppler config of the environment, with `DOPPLER_TOKEN` in the shell. Credentials of `state` can also stay in the shell or come from the login of the computer. Those of backups cannot.

`state` also needs `ZIRBANA_ROOT_KEY`, which encrypts it. Records stand under `<backend>/<environment>`, so backends with different names can share a store. The first claim on an environment proves that its store refuses a conflicting write, and stops when it does not.

Run [`state move`](../../cli/README.md#014-state) before you name another store. An empty store looks like an environment that was never applied, and `apply` would order its machines again. Without `state`, the records of named environments are files in `~/.zirbana/store` on one computer.

`registry` names the repository of [built images](builds.md#04-delivery). Sign in with `docker login`, or put the content of a Docker `config.json` into `DOCKER_AUTH_CONFIG`.

## [06]-[APP_ACCESS]

Resources and settings reach an app as environment variables. `db` under `resources` gives `ZIRBANA_DB_URL`, `ZIRBANA_DB_POOL_URL` and further fields, and a setting `profile` gives `ZIRBANA_PROFILE`. `zirbana generate` writes a typed reader for them into each app. `up`, `exec` and image builds write it anew from the current definition.

| [INDEX] | [SOURCE]              | [FILE]                      | [FOLDER]                                            |
| :-----: | :-------------------- | :-------------------------- | :-------------------------------------------------- |
|  [01]   | Node                  | `zirbana/resources.ts`      | Root that `tsconfig.json` compiles, else app folder |
|  [02]   | Node, `jsconfig.json` | `zirbana/resources.js`      | Root that `jsconfig.json` compiles                  |
|  [03]   | Static `files`        | `zirbana/resources.js`      | Folder of the files                                 |
|  [04]   | Python                | `app_resources/__init__.py` | Package of the app, else the folder of its modules  |
|  [05]   | C#                    | `zirbana/Zirbana.g.cs`      | Folder of the project file                          |
|  [06]   | Rust                  | `resources/mod.rs`          | Beside the source file of the target                |

If more than one TypeScript project could compile the file, `tsconfig.json` decides, then the order of its `references`. In a Python project with more than one package, the one named after the project takes the file, else the first by name, unless `module-name` of `tool.uv.build-backend` states another. Generation refuses a folder that holds code of your own.

Beside the file stands a `.gitignore` that keeps it out of the repository. To check the file in, delete that `.gitignore`, and it stays deleted. Delete it too if you build a wheel of the app with Poetry, which leaves ignored files out. Images built by the engine always hold the file.

Reading one resource, such as `getDb()`, names every missing or malformed variable of that resource. `resources()` does so for the whole app. [SHAPE](../SHAPE.md#03-app_access) shows the readers of each language.

Printed records show `<hidden>` for credentials, in `console.log` and `JSON.stringify` of Node, `repr` of Python, `Debug` of Rust and `ToString` of C#. A field on its own prints its real value in Node, and with `print` in Python.

- Environments can override a number or boolean setting with a value of the same type alone, and readers return that type
- `"secret"` is a plain text. `secret()` declares a secret
- `files` apps get public fields alone, through `await loadResources()` in the browser, and `secret()` in them is refused
- Keys that differ in case or underscores alone are refused, as they become one variable
- `toString` and other names that each object of the language already has are refused as keys in Node and .NET apps
- Keys that are words of the language are spelled as `class_` in Python and `r#type` in Rust
- JavaScript apps refuse whole numbers beyond 9007199254740991, which a `number` cannot hold

## [07]-[NOT_BUILT]

- References to outputs of another project name its project, environment and recorded revision
- Producers keep such an object while a consumer refers to it, as they cannot see who still needs it
- Text that interpolates a secret output is itself secret and resolves at run time. Builds take public outputs alone, as images show them
- Plans show an output that does not exist yet as its expression and type, and the changes that need it wait for its value
- Definitions in C# or Rust write the same document and source positions as the present ones, so that one decoder finds the faults
