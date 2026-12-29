# [SECURITY]

Supply app values, supplier credentials and state access by name. Zirbana reads the selected sources, generates logins for managed resources and records them in deployment state.

## [01]-[SECRETS]

```ts
import { app, backend, environment, environmentSecrets, local, machine, node, sealedFile, secret, ssh } from 'zirbana';
import { doppler } from 'zirbana/doppler';

const shop = app('shop', node('./shop'), { settings: { stripeKey: secret('STRIPE_API_KEY') } });
const web = machine('web', ssh({ host: '203.0.113.7' }));
const production = environment('production', web, {
    secrets: {
        application: doppler.project('acme', 'prd'),
        suppliers: sealedFile('ops/suppliers.age', { file: '.config/age/suppliers.txt' }),
    },
});

export default backend('acme', shop, local({ secrets: environmentSecrets() }), production);
```

Shop reads `ZIRBANA_STRIPE_KEY`. The engine reads `STRIPE_API_KEY` from Doppler in production and from its own environment locally. Apps can share a named entry. With `secret()`, the source name becomes `ZIRBANA_APP_SHOP__STRIPE_KEY`. Use [program values](definition.md#041-program_values) in `env` to supply names an app, container or daemon already expects.

[Builds](builds.md#03-build) read the secret names declared on their source. File apps publish plain settings and public connection fields to browsers and refuse secret settings.

### [01.1]-[SOURCES]

Backend `secrets` selects a source for each scope. A named environment can override any scope independently. For `up` and `exec`, `local.secrets` overrides only the application source. Omitted fields inherit the backend choice, which defaults to the engine process environment.

| [INDEX] | [SCOPE]       | [INPUTS]                                                              |
| :-----: | :------------ | :-------------------------------------------------------------------- |
|  [01]   | `application` | Program and build values, OTLP headers and alert receiver credentials |
|  [02]   | `suppliers`   | SSH keys, cloud and registry logins, archive and deletion credentials |
|  [03]   | `state`       | State store credentials and `ZIRBANA_ROOT_KEY`                        |

Operations open each source on demand and reuse the result across scopes that share it. Missing names in an external source stay missing even if the process environment supplies them. Empty and whitespace-only values count as absent.

`plan` follows the selected apps and their dependencies. It considers program variables after process overrides and skips build secrets for restored images. Missing inputs and unreadable sources appear against the resources that need them. A [partial plan](releases.md#01-plans) can still guide independent changes on direct `apply`.

| [INDEX] | [SOURCE]               | [LOOKUP]                             | [IDENTITY]                              |
| :-----: | :--------------------- | :----------------------------------- | :-------------------------------------- |
|  [01]   | `environmentSecrets()` | Process environment                  | Configured or ambient cloud identity    |
|  [02]   | `sealedFile`           | Project-relative age file            | Identity variable or home-relative file |
|  [03]   | `doppler.project`      | Named project and config             | `token` variable or `DOPPLER_TOKEN`     |
|  [04]   | `aws.secretsManager`   | Secret name or ARN and version stage | Credential prefix or AWS identity       |
|  [05]   | `google.secretManager` | Secret resource and version          | Credential prefix or Google ADC         |
|  [06]   | `azure.keyVault`       | Vault URL, secret name and version   | Credential prefix or Azure identity     |
|  [07]   | `openBao`              | KV v2 mount and entry path           | `token` variable or `BAO_TOKEN`         |

Sealed files and cloud secret payloads hold a JSON object of strings. In the example, `ops/suppliers.age` holds `ZIRBANA_MACHINE_WEB_KEY`. The path stays relative to the original workspace even when the engine stages the source elsewhere. The age post-quantum identity lives at `.config/age/suppliers.txt` under the engine user's home. A string in place of `{ file: ... }` names a variable holding the identity.

AWS defaults to `AWSCURRENT`. Google accepts a full resource name and defaults to `latest`. Azure and OpenBao read the current version by default. OpenBao takes string values directly from its KV v2 entry.

Supply the identities that open these sources to the engine process. To use a cloud account from an external source, include the [supplier credentials](providers.md#01-accounts) in its payload. Ambient cloud credentials apply only to an unprefixed account using the process environment.

### [01.2]-[PRIVATE_INSTALLATION]

Install the engine and SDK from the [private bundle](../../cli/README.md#016-installation). A runner needs network access to the chosen sources, state store and machines. Set `ZIRBANA_ENGINE_ASSETS` to the bundle's engines directory when deploying from macOS or across architectures. The engine transfers the Linux executable over SSH.

Give each [controller](releases.md#041-controllers) its own state identity and source access. Both paths below are absolute paths on the controller. `--credentials` names an existing systemd environment file. The controller restarts when it detects a change to the file's modification time. Sealed sources require `--workspace` with their project-relative files. Identity files still resolve under the service user's home.

```sh
zirbana controller install production machine:operations \
    --credentials /etc/shop/controller.env --workspace /srv/shop
```

Reinstalling keeps the enrollment ID when the installed configuration names the same machine, environment and member, and the state store location and Linux engine asset still match. Otherwise installation creates a new ID. The former controller stops when it sees its enrollment has changed.

Changing the credentials file path or workspace can restart the controller under the same ID. Removing enrollment can leave files on an unreachable machine. Revoke its access separately.

## [02]-[READERS]

Programs receive plain environment variables. Plans describe value sources and compare keyed fingerprints of secret inputs. A saved deployment plan includes the fingerprint key until state holds one. The engine seals the file for shared state readers. With local state, it writes plain files in mode `0600`.

Reports from `plan` and `state inspect` hide usernames, passwords, query values and fragments in HTTP endpoints. Hosts, paths and query names can remain visible. Saved plans retain the inputs needed to compare changes. `zirbana config` prints the evaluated definition, including literal values and endpoint URLs. Use named secrets for credentials.

| [INDEX] | [PLACE]                        | [CONTENT]                            | [READER]                          |
| :-----: | :----------------------------- | :----------------------------------- | :-------------------------------- |
|  [01]   | App and workload containers    | Settings and service logins          | Program and Docker on its machine |
|  [02]   | Service container              | Server credentials                   | Docker on its machine             |
|  [03]   | Installed duty settings        | Credentials in mode `0600`           | Host root for system duties       |
|  [04]   | Shared state                   | Sealed generated credentials         | Readers selected by `state share` |
|  [05]   | Local state under `~/.zirbana` | Generated credentials in mode `0600` | Engine user                       |
|  [06]   | Service volume                 | Access file in mode `0600`           | Root and Docker on its machine    |

Docker access includes reading container variables and entering service containers. The engine can add the SSH login to the machine's `docker` group when it installs Docker. Daemons receive variables under their service account.

PostgreSQL backup units use server administrator and archive store credentials. Collectors keep the database credentials they need. Each monitor keeps alert receiver credentials.

Apps and collectors that export directly receive the external OTLP headers. File servers have no exporter. With [shared collection](observability.md#033-continuous_collection), only the receiver host needs the external headers. Anyone with network access to the shared listener can submit signals and read retained telemetry.

`connect` can open a shell or a database session. `exec` removes scoped app variables, OTLP exporter variables and all declared application secret names from the inherited environment. This includes build, telemetry and receiver inputs even when the command skips those sources. It then supplies the selected app's values. The program can read other inherited credentials. Agents invoking either command can read its output.

For [previews](releases.md#061-previews), `preview.applicationSecrets` overrides the template's application source. Prefix each application entry with the uppercase underscore form of the preview environment name and `__`. The engine discards unprefixed entries and strips the prefix before resolving program values, build inputs and OTLP headers.

Self-hosted data services listen on loopback and use the private network for cross-machine access. Use an encrypting mesh for private transit when required. [Hosted PostgreSQL](postgresql.md#06-hosted_servers) uses provider-specific TLS modes and admission rules. Encryption at rest for volumes, buckets and archives depends on the storage system.

## [03]-[STATE_KEYS]

Local state files hold plain records. Opening shared state requires credentials to its [store](definition.md#05-stores) and `ZIRBANA_ROOT_KEY` in the state source. The value holds one or more post-quantum age identities. `state unlock` can release a claim with store access alone.

Shared state encrypts each environment's records under a data key. Each listed reader can open that key with their own identity and read generated service credentials and replacement SSH private keys. Store access can reveal environment names, public reader keys and claim metadata, including holder, host, command and addresses.

Give each person and runner a separate identity. `state share readers.txt` replaces the reader list and rewrites each available environment under a new data key. List one public recipient per line, including a key the caller holds. Busy environments can retain their old readers. Repeat for the environments reported as remaining. A new environment inherits readers from one the caller can open, or starts with the caller's readers. [State sharing](../../cli/README.md#047-teammate_needs_access)

If every identity is lost, running apps keep their values and encrypted state stays unreadable. [Adopting surviving objects](definition.md#032-lost_state) can recover ownership. The engine cannot reconstruct a generated password from an ownership mark.

Service volumes can retain a separate access file with administrator credentials and encryption keys. At retirement, rotation updates this file on affected volumes. PostgreSQL keeps the active logins and their rotation IDs so recovery can reconnect through the replacement roles.

If the file is missing, recovery looks for the matching project container and volume. For object storage it reads the encryption key from that container and uses its administrator file to recover the SeaweedFS login or issue a new RustFS service account.

## [04]-[CHANGED_VALUES]

Update an app secret at its source and run `zirbana apply production`. Running copies keep their previous value until replaced. The plan reports the setting change and the release uses the new value. Keep both valid through deployment while copies can overlap. A retained container still holds its old value. `rollback` needs current values for the earlier release's runtime secrets.

For SSH, supply `ZIRBANA_MACHINE_WEB_KEY` for `machine:web`. `sshCertificate` pairs that private key with a user certificate. `connection.identity: sshAgent()` uses a key or certificate from the SSH agent. When the agent has more than one identity, select a public key. [Machine access](machines.md#011-ssh) covers host keys and authorities.

For a key you manage, authorize the successor before changing the supplier value. Remove the former authorization once the successor can connect. For generated credentials, reconciliation uses the passwords and grants in state. Keep the administrator login available for that work.

### [04.1]-[ROTATION]

```sh
zirbana rotate production app:shop/database:db machine:web
zirbana rotate production app:shop/database:db machine:web --apply
zirbana rotate production app:shop/database:db --apply --interrupt
zirbana rotate production --withdraw --apply
```

Without `--apply`, `rotate` changes nothing. It shows the logins it would replace, the programs a release would replace and how each one is interrupted, the machines whose relay and collector restart, the runs that hold a former login, and what cannot rotate. The engine compares the running environment with its record as it stands once the new logins are issued, so a missing secret source or an unreachable machine appears here as well. A plan with a refusal ends with an error.

Finish any pending release or restore first. Omit addresses to rotate all supported service and machine credentials.

- App addresses select the app's resource logins and credentials it reads through connection fields in `env`
- Instance addresses select the managed administrator and resource logins
- Selecting one consumer of a named bucket moves every recorded consumer of its shared key

Rotation reports its ID, phase, affected addresses and unsupported operations. Use `--json` for the affected apps and workloads. Supported changes can finish even when another credential requires provider action and the command returns failure.

Rotation holds a [claim on the whole environment](releases.md#04-claims_and_state) while it changes something, and renews it on shared storage. The engine records replacements before issuing them. Until rotation completes, ordinary `apply` refuses to deploy and the controller skips repair. This holds even after an interrupted command releases its claim.

- `issuing` adds replacements alongside the former credentials where they can overlap
- `moving` activates replacements in state and redeploys affected apps from their running releases
- `retiring` withdraws the former credentials after the recorded consumers have moved

During `moving`, rotation also updates recorded containers and daemons that reference a credential in `env`. It uses the deployed environment, recorded images and current secret sources. Keep the runtime inputs for those releases available.

If a queued, running or unconfirmed [workload run](processes.md#041-scheduled_and_requested_runs) or a running backup still needs a former login, rotation stays in `moving` and waits for its end. It releases the claim meanwhile, so runs and schedules go on, and what they start uses the new login. The former login ends only after rotation has claimed the environment again and found no program, run or backup that holds it. If the definition's `timeout` passes or you stop the command, repeat it later. Follow a run with `zirbana workload runs <address> production`.

Both credentials can remain valid after an interruption. Repeat `rotate production --apply` to continue, with the original addresses or without any. Other addresses are refused until the open rotation finishes. Without `--apply`, the same command shows its phase and what is left. After completion, `--id` retrieves the receipt until another rotation starts.

`rotate production --withdraw` shows how to give an open rotation up, and `--apply` does it. This works in `issuing` and `moving`, also while the rotation waits for a run or a backup, as no former login has ended then. Once `retiring` has begun, only finishing it is possible.

- `returning` makes the former logins current again and releases the programs that already took a new one. A program that stops for this needs `--interrupt` once more. Rotation then waits for the runs and backups that hold a new login
- `withdrawing` ends the new logins and removes the new SSH keys

A program with a published port or a writable volume stops before its replacement starts, and so does a daemon without a schedule. The plan names each of them, and `--apply` refuses before it records or issues a login. Add `--interrupt` to let the named programs stop. The rotation records their addresses and refuses any other interruption it meets later. It never interrupts a container with `keepRunning` and never replaces the containers of a server. A retained older copy or a client outside the recorded deployment can still hold an old value and lose access at retirement. Update those consumers separately.

### [04.2]-[SERVICE_CREDENTIALS]

PostgreSQL app logins rotate on self-hosted servers and on managed DigitalOcean, RDS, Cloud SQL and Azure Flexible Server instances. A successor assumes the stable role with its settings and connection limit. Retirement resets or disables the old login and ends its sessions. For the separate schema migration role, rotation changes the password in place during `retiring`.

For [hosted PostgreSQL](postgresql.md#06-hosted_servers), DigitalOcean supplies the administrator login. RDS supplies one through AWS Secrets Manager when it manages the password. Rotation reports these administrator logins as unsupported. Replace them with the provider. On Cloud SQL and Azure Flexible Server, the engine records its generated administrator password in state. Rotating the instance changes that password in place during retirement and reconnects with the replacement.

[Managed restores](backup-and-movement.md#052-hosted_databases) require an administrator SQL session on the replacement before the engine switches servers. For RDS, the engine records a `ModifyDBInstance` request after restoring the snapshot to enable provider management of the administrator password. If Cloud SQL or Azure rejects the recorded password, the engine asks the provider to set it on the replacement and tries the session again. A failed connection leaves the original server selected.

Self-hosted PostgreSQL, Valkey and Redis support overlapping administrators. PostgreSQL administrator rotation also moves active relay logins and updates PgBouncer, collectors and scheduled backups. It skips inactive relays and reports unmanaged ones. Valkey and Redis preserve each app's prefix. Active work can delay retirement.

For a stopped persistent service, rotation needs the recorded data volume for an isolated start. It refuses a volume that belongs to another service or is in use. For a stopped cache without a volume, the replacement takes effect at the next start.

SeaweedFS and RustFS rotate bucket keys and administrator credentials while serving requests. If a running container still takes its administrator login from startup variables, apply the service before rotating.

- SeaweedFS reloads its static administrator file with both keys, then reloads it with only the replacement at retirement
- RustFS uses root to issue a replacement administrator service account and retire the former one. Rotation leaves the root password in place

RustFS 1.1.0 reads its root password at startup from `/etc/rustfs/root-password`, a private file in mode `0600` generated for each container.

### [04.3]-[SSH_KEYS]

Rotation skips [shared logins](machines.md#012-shared_hosts) even when different keys authorize the same user. Separate users can rotate independently. If sharing appears after enrollment, the replacement stays active and the engine leaves the former key authorized. If the engine cannot read the other environments at retirement, rotation stays pending.

Rotation enrolls an Ed25519 key for the user who connected. For a private key or plain agent key, it copies each matching entry's options and comment from `authorized_keys` or `authorized_keys2`. It leaves commented lines and `cert-authority` entries intact. The engine connects with the successor before activating it in state and removing matching old entries. When the engine holds the former private key, retirement fails if that key can still log in.

On Google Cloud, rotation can also replace a key in instance metadata. It leaves OS Login, inherited project keys and expiring entries to the provider. A key outside the supported authorization sources appears in the report as unsupported.

For a certificate login on the guest, including through an agent, rotation adds a plain key and leaves certificate revocation to the issuer. Existing SSH sessions can continue. The recorded private key takes precedence over supplier and agent credentials while the declared login user and identity remain unchanged.

## [05]-[SERVICE_LOGINS]

Apps sharing a server can still have separate credentials. For app `shop`, the names below describe the original roles and prefixes. Use the current connection fields after a rotation or rename.

| [INDEX] | [SERVER]          | [RESOURCE] | [ACCESS]                                                              |
| :-----: | :---------------- | :--------- | :-------------------------------------------------------------------- |
|  [01]   | PostgreSQL        | `db`       | Writer role `shop_db`, separate read login and grants per database    |
|  [02]   | Valkey or Redis   | `carts`    | Data commands on keys and channels with the prefix `shop_carts:`      |
|  [03]   | SeaweedFS, RustFS | `files`    | List, read, write and delete bucket objects. `lock` excludes deletion |

PostgreSQL refuses a managed role name already held by another owner. `zirbana connect` opens a self-hosted database as the app and a PostgreSQL instance as administrator. [PostgreSQL roles](postgresql.md#02-logins)

Direct [queue senders](jobs-and-streams.md) for another app get a login that can call `send`, `send_batch` and `signal` without reading the receiver's tables.

Separate [cache logins](caches-and-key-value.md) share eviction and memory limits on one server. Separate buckets have their own keys. Apps requesting the same [named bucket](object-storage.md) share one key and can change one another's objects within its policy.

### [05.1]-[OTHER_BACKENDS]

`grants` of an environment lists the databases it offers to environments of other backends, each to `read` or to `write`. So far that covers PostgreSQL on a machine of the environment. Each consumer gets logins of its own there, apart from those of the apps and of other consumers. `apply` at the producer issues them once the consumer's own `apply` has stated its use.

- `read` gives the rights of `shop_db_read`, in read-only transactions
- `write` gives those of `shop_db_write`: rows, sequences and functions. `readUrl` then has a second login, for reading
- Neither can create, change or drop a table, or read queues and streams

Row security policies that name the app's roles leave out consumers. Name `shop_db_read` or `shop_db_write` in such a policy, or write it for `PUBLIC`.

One rule divides the server's [connections](postgresql.md#01-database_and_connections) among consumers and its own apps: copies, and the `limits.reservedConnections` of each request. Each consumer reports both with its use.

When the app or its request leaves the definition, the app's logins end. Those of a consumer stay with the data and the server until its last use ends. `zirbana rotate` replaces the logins of the producer's own apps and leaves these as they are. When none of the former readers of a consumer's state is left, the producer's next `apply` issues a new login. The former one works until the consumer's releases run with the new one.

## [06]-[DEPARTURES]

Revoke the departing reader's machine, network, store and secret source access. Run `state share` with the remaining readers, then rotate affected service and machine credentials. Replace other app and supplier credentials at their sources and apply the change. Former readers can still open older object versions and saved plans sealed for them.

## [07]-[NOT_BUILT]

- Offer credential rotation when removing a state reader because a new data key leaves copied credentials valid
- Coordinate rotation of provider-managed DigitalOcean and RDS administrator passwords so consumers can reconnect
- Record who opens shells and database sessions so a team can attribute access after a session ends
- Bind app users to issuer and subject to preserve identity across directory changes. A change of relying party can require passkey enrollment again
- Keep compatible authorization models while rollback can restore a release that depends on them
- Retain the audit archive independently so removing an app preserves its access history
