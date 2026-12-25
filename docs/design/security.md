# [SECURITY]

Secrets come from the team, and the engine generates the passwords between an app and its services. Each value ends as plain text in the container that uses it. The sections below name every other copy, who can read it, and what to do when a value changes or a person leaves.

`identity()` can be declared, but no deployment provides it, so an app that signs users in needs a provider of its own. The last section holds the rules for whoever builds identity, customer API keys and audit.

## [01]-[SECRETS]

Declare a secret as an app setting. The definition holds its key and never its value.

```ts
import { app, backend, environment, machine, node, secret, ssh } from 'zirbana';
import { doppler } from 'zirbana/doppler';

const shop = app('shop', node('./shop'), { settings: { stripeKey: secret() } });
const web = machine('web', ssh({ host: '203.0.113.7' }));
const production = environment('production', web, { hosted: [doppler.project()], secretConfig: 'prd' });

export default backend('acme', shop, production);
```

Every value the engine needs from outside has a variable name:

| [INDEX] | [VARIABLE]                     | [VALUE]                                                                  |
| :-----: | :----------------------------- | :----------------------------------------------------------------------- |
|  [01]   | `ZIRBANA_APP_SHOP__STRIPE_KEY` | Secret `stripeKey` of `app:shop`, which reads it as `ZIRBANA_STRIPE_KEY` |
|  [02]   | `ZIRBANA_MACHINE_WEB_KEY`      | Private SSH key for `machine:web`, without a passphrase                  |
|  [03]   | `ZIRBANA_ROOT_KEY`             | Your key to the shared state                                             |
|  [04]   | `CLOUDFLARE_API_TOKEN`         | Login of a supplier, under its usual names. `credential` adds a prefix   |
|  [05]   | `DOCKER_AUTH_CONFIG`           | Registry logins. Without it the engine reads `~/.docker/config.json`     |
|  [06]   | `DOPPLER_TOKEN`                | Access to the Doppler config, read from the shell alone                  |

Where the engine looks for them depends on the environment:
- `up` and `exec` read app secrets from the shell, also when an environment uses Doppler
- Named environments read all of them from the shell as well, unless `doppler.project()` is their secret store
- With Doppler, the engine reads the project named like the backend and the config in `secretConfig`, by default the environment's name
- Doppler then has to hold SSH keys and supplier credentials too. The shell and a cloud login of this computer no longer count
- Credentials of the state store and `ZIRBANA_ROOT_KEY` can stay in the shell. Doppler wins when both have them

Blank values count as missing. The plan names each missing variable with the app or machine that needs it, and cannot be saved until all are there. The engine refuses a Doppler token of another project or config.

App settings alone take `secret()`. The `env` of a container or daemon is text in the definition, so everyone who reads the repository can read it. Run a program that needs a secret as an app. Apps made with `files` refuse secrets because browsers download their settings, and no build receives one.

## [02]-[READERS]

Reports, plans and messages of the engine never print a secret or a generated password. `state inspect` leaves them out as well. With `--json` it does show plain settings. The values themselves are here:

| [INDEX] | [PLACE]                      | [CONTENT]                                    | [READER]                                |
| :-----: | :--------------------------- | :------------------------------------------- | :-------------------------------------- |
|  [01]   | App container                | Its secrets and service logins, as variables | Code of the app, Docker on that machine |
|  [02]   | Service container            | Administrator password of that server        | Docker on that machine                  |
|  [03]   | `/var/lib/zirbana/daemons`   | Units of relay and backup timer, mode `0600` | `root` on that machine                  |
|  [04]   | Shared state                 | Every generated password, sealed             | Each key named in `state share`         |
|  [05]   | `~/.zirbana` without a store | Every generated password, plain, mode `0600` | Your user on that computer              |

Docker access to a machine is access to everything on it. When the engine signs in as another user than `root`, it adds that user to the `docker` group. Members can read the variables of each container, and `psql` inside a PostgreSQL container asks them for no password. In the unit of the backup timer are the password of the PostgreSQL administrator and the credentials of the backup store.

App secrets are not in the state. It holds a keyed digest of them, which shows a change. Saved plans hold the digest and its key, so their reader can test a guess. Long random values withstand that, a short password does not.

- Programs under `exec` inherit your shell, including `DOPPLER_TOKEN` and `ZIRBANA_ROOT_KEY`. The engine removes the `ZIRBANA_APP_` variables alone
- `zirbana logs` prints what an app wrote, unchanged
- Previews of a pull request run its code with the secret config of the environment they copy. Give that environment test credentials
- Pull requests from forks get no preview

Services listen on the loopback address of their machine, and on its private address when an app on another machine uses them. The engine encrypts neither connection, so use an encrypting mesh on a network you share with others. Connections to DigitalOcean PostgreSQL use TLS and verify the server. Its address is public, and the engine sets no list of allowed sources, so set the trusted sources at DigitalOcean. Volumes, buckets and database archives are not encrypted by the engine.

## [03]-[STATE_KEYS]

State in the files of one computer is plain. In a [shared store](definition.md#05-stores) it is always sealed, and the engine opens it with `ZIRBANA_ROOT_KEY` alone. Only `state unlock` works without that key. Give each person and each runner a key of their own, and pass the public keys to [`state share`](../../cli/README.md#01-state).

One random data key encrypts the records of an environment, and the public key of each reader encrypts that data key. Whoever can read the store still sees the names of environments, the public keys, and who holds a claim: user ID, host, command and addresses.

- `state share` writes the records again under a new data key. Each environment has to be free of other runs
- When it stops at one environment, those before it have the new readers and the others the old. Run it again
- New environments take the readers of one beside them

Keep the key of a second reader offline. If the last key is lost, nobody can open the state. The apps keep running, but the only copies of the service passwords are the variables of the containers. With a new state, the engine refuses each server whose volume holds data under a password it does not know.

## [04]-[CHANGED_VALUES]

Change a secret in Doppler or the shell, then run `zirbana apply production`. Nothing watches the store, so the old value stays in use until then. The plan shows that the settings of the app differ, without the value. `apply` replaces every container of that app as in any release, and runs its `release` tasks again.

Keep the former value valid at its supplier until `apply` ends. Old and new containers can serve together during the change, and a failed release returns to the old ones. The containers kept for a rollback also hold the former value, until the next release of the app.

`rollback` runs the earlier release with the present values. It needs a value for each secret that release declares, so keep a secret in the store while you could still go back to a release that reads it.

Changing `ZIRBANA_MACHINE_WEB_KEY` alone locks the engine out. It writes the public key once, when it creates a server. Add the new public key to the machine, change the variable, then delete the old public key from the machine.

No command replaces a generated password. The engine draws it once and sets it again when a database or cache holds another, so a change by hand is undone. When the administrator password of a server no longer matches the record, the engine cannot sign in, so leave it alone. When a database leaves the definition, the next `apply` of the whole environment disables its logins and ends their sessions. Declaring it again brings back the same passwords.

After a leak, cut the access to the machine and its private network first, since nothing else reaches the services on it. For DigitalOcean PostgreSQL, restrict its trusted sources. To get a new password, declare the database, bucket or cache under another key, copy the data, move the app and delete the old one with `destroy --delete`. For the administrator password, move to a new `instance` in the same way.

## [05]-[SERVICE_LOGINS]

Each app has its own login at each service and reaches its own data alone. For `app:shop` with a database `db`, a key-value store `carts` and a bucket `files`:

| [INDEX] | [SERVER]        | [LOGIN]         | [RIGHTS]                                                               |
| :-----: | :-------------- | :-------------- | :--------------------------------------------------------------------- |
|  [01]   | PostgreSQL      | `postgres`      | Everything. Used by the engine, PgBouncer and the backup timer         |
|  [02]   | PostgreSQL      | `shop_db`       | Rows, sequences and functions. Owns the database without `structure`   |
|  [03]   | PostgreSQL      | `shop_db_read`  | Read rows, call functions that write nothing. In `ZIRBANA_DB_READ_URL` |
|  [04]   | PostgreSQL      | `shop_db_owner` | With `structure`: owns the schema. The engine alone uses it            |
|  [05]   | PostgreSQL      | `shop_db_mover` | With queues or streams: owns the `jobs` schema and runs the relay      |
|  [06]   | Valkey or Redis | `default`       | Everything. Used by the engine                                         |
|  [07]   | Valkey or Redis | `shop_carts`    | Data commands on keys and channels that start with `shop_carts:`       |
|  [08]   | SeaweedFS       | Generated key   | Everything. Used by the engine                                         |
|  [09]   | SeaweedFS       | `shop-files`    | List, read, write and delete in its bucket. No delete with `lock`      |

With `structure`, an app cannot change its own schema. Without it, the app can create and drop tables. Apps that send to a queue in the database of another app get a login there that can call `send` and `signal` and reads no table.

On its own servers the engine marks each login it makes, and refuses a database when somebody else already took the name of one. On DigitalOcean it reads the administrator from the provider at each run and does not store it.

`zirbana connect app:shop/database:db production` signs in as `shop_db`. With the address of the server, such as `instance:primary`, it signs in as the administrator. Both need the SSH login of the machine and a key to the state. The engine keeps no record of who connected.

## [06]-[DEPARTURES]

People who leave keep what they copied. Close each way in, and start with the machines:
1. Delete their public key from each machine. If the team shares one key per machine, replace it as described above
2. Run `state share` with a list that leaves them out, and revoke their access to the store
3. Revoke their Doppler access and every supplier token they could read, then replace the app secrets they could read
4. If they could open the state, they know every generated password. Those stay valid, so keep the machines and networks closed to them

To avoid the shared key, let each person sign in with their own SSH key: state `connection: { identity: sshAgent() }` on the machine. Sessions that are open during the change last until they are closed. A bucket that keeps old versions still holds records under the former data key, and the former readers can open plans that were saved for them.

## [07]-[NOT_BUILT]

- Replace a generated password by letting both work until each app has moved. PostgreSQL has one password per role, so it takes a second role
- Offer that replacement when `state share` removes a reader. A new data key does not take back the passwords they saw
- Derive the redirect addresses of `identity()` from routes and `native`. A list kept by hand lets a removed host keep receiving logins
- Tie app users to issuer and subject, so that they survive a change of directory. Passkeys are bound to a domain, and their owners enroll again
- Keep each authorization model while a rollback can reach a release that uses it. The older release checks access against the model it was built for
- Show how long an endpoint caches the check of a customer API key. A revoked key works that long
- Write an audit event in the transaction of its change, or a crash loses one of them. Keep the archive after the app is removed
