# [DEVELOPMENT]

Laptops run the same definition on real services. Commands, tests and sessions hold what they use, and a process outside them cleans up.

## [01]-[SESSION]

```sh
zirbana up
zirbana up web
zirbana exec web -- pnpm dev
```

`up` starts the named apps, or all of them, with everything they use, and holds them until it is interrupted. An `environment('local')` value changes the laptop alone:

```ts
environment('local', {
    machines: [localMachine({ cpus: 6, memory: '12GiB' })],
    services: { mail: postmark(), postgres: neon.postgres() },
    overrides: [override(api, { env: { LOG_LEVEL: 'debug' } })],
});
```

- Omitted kinds run the catalog's own implementation in containers over kept volumes. Any service value of a named environment is valid here
- Mail, SMS, push and payments are captured where no supplier is stated
- Processes run their declared command in an image of their dependencies, with source synced into the container
- Edited source restarts only the processes with that file among their inputs. A manifest or lockfile edit rebuilds their image
- Secrets come from `services.secrets`, else from the caller's environment. A missing one is refused by name before anything starts
- Routes answer at `http://<app>.<project>.localhost:<port>` through the environment's own proxy
- One dashboard address shows resources, logs, traces and metrics. Telemetry variables of each process point at the session

| [INDEX] | [SUBJECT]             | [RULE]                                                                                                       |
| :-----: | :-------------------- | :----------------------------------------------------------------------------------------------------------- |
|  [01]   | Checkout              | Folder holding the definition. Checkouts share no container, network, port, volume, daemon or credential     |
|  [02]   | New checkout          | Volumes are copied once from the main checkout, by reflink on XFS and Btrfs. Queued jobs are not copied      |
|  [03]   | Port                  | Drawn once on `127.0.0.1`, checked on both loopback families, kept while free. A replaced port is named      |
|  [04]   | Address               | Host programs receive `127.0.0.1` and the published port, containers a network name and the container's port |
|  [05]   | Host from a container | `host.docker.internal`                                                                                       |

- Names are `zirbana.<backend>.local-<folder>-<digest>.<name>`, with the digest of the checkout's whole path
- Label `zirbana.folder` holds that path on containers, networks and volumes
- Records of a checkout are in `~/.zirbana/checkouts/<backend>.local-<folder>-<digest>`
- `127.0.0.1` replaces `localhost`, which Node resolves to `::1` first

## [02]-[EXEC]

- `exec <app> -- <command>` runs one command on the laptop with that app's variables, starting missing resources for its duration
- `<app>.<process>` selects a process where an app has more than one with a port. An ambiguous name lists each
- Output and error keep a terminal each, with colors, and each line is exported as a log record
- Its exit status is the command's, or 128 with the signal's number. It ends with the command, whatever a background child holds open
- `exec` joins the resources of a running `up`

## [03]-[FIXTURES]

```ts
import { fixture } from 'zirbana/testing';
import { fixtures } from '../zirbana/resources.ts';

test('an order is stored', async () => {
    await using db = await fixture(fixtures.db);
    const client = new Client(db.url);
});
```

| [INDEX] | [LANGUAGE] | [FORM]                                                       | [ENDS]      |
| :-----: | :--------- | :----------------------------------------------------------- | :---------- |
|  [01]   | TypeScript | `await using db = await fixture(fixtures.db)`                | Block's end |
|  [02]   | Python     | `with fixture(fixtures.db) as db:`                           | Block's end |
|  [03]   | C#         | `await using var db = await Fixture.StartAsync(Fixtures.Db)` | Block's end |
|  [04]   | Rust       | `let db = fixture(fixtures::DB)?;`                           | Drop        |

Fixtures yield the app's own generated type and need no test runner plug-in. One server serves a run, and each fixture is a tenant inside it:

| [INDEX] | [KIND]                            | [EACH_FIXTURE]                                                               |
| :-----: | :-------------------------------- | :--------------------------------------------------------------------------- |
|  [01]   | `postgres`                        | Database copied from a template with extensions and schema, with fresh roles |
|  [02]   | `clickhouse`                      | Database and users                                                           |
|  [03]   | `cache`, `keyValue`               | User and key prefix, under the eviction policy of its kind                   |
|  [04]   | `bucket`                          | Bucket and key                                                               |
|  [05]   | `queue`, `stream`                 | Copy of its database, joined to a `postgres` fixture the test holds          |
|  [06]   | `mail`, `sms`, `push`, `webhooks` | Captured sends the test reads                                                |
|  [07]   | `identity`, `authorization`       | Client in the directory, store with its model                                |

- `fixture(value, { own: true })` starts a server for one test, for tests that stop it or cut its network
- Kinds supplied by a provider use the self-hosted server of the same interface and major version, unless the definition states `local` otherwise
- Tests hold the rights of the app's runtime role, never the owner's
- PostgreSQL template names hash the request and schema files. Templates refuse connections, and copies use `STRATEGY WAL_LOG`
- Fixture servers run with `fsync`, `synchronous_commit` and `full_page_writes` off, which changes durability alone

## [04]-[LEASES]

One detached process per user and engine version owns cleanup, as an owner inside the caller's process tree dies with it.

- Version of an engine built from source holds the inode and modification time of its file, so each rebuild has its own session
- Socket is `~/.zirbana/session/<version>.sock`, with JSON-RPC 2.0 as one message per line of at most 1 MiB
- `hold { key }` shares resources between connections, `fixture { request, instance }` returns a handle and values, `release { handle }` ends one
- Ending a connection by any means releases what it held
- Shared resources stop 10 seconds after their last holder leaves, and the process exits after 60 idle seconds
- Failed cleanup is retried, then left to the cleanup timer, which runs every 15 minutes under systemd or launchd
- Objects carry labels for project, session and engine version. Sessions of different versions never end each other's

## [05]-[VIRTUAL_MACHINE]

Linux laptops use Docker Engine at `/var/run/docker.sock`, installed on first use. Macs run it in one Lima virtual machine of the engine, apart from any the user has.

| [INDEX] | [SETTING]         | [VALUE]                                                |
| :-----: | :---------------- | :----------------------------------------------------- |
|  [01]   | Type              | `vz`, Apple's Virtualization framework                 |
|  [02]   | Image             | Debian, pinned by digest, for `arm64`                  |
|  [03]   | Size              | `localMachine({ cpus, memory })`, else Lima's defaults |
|  [04]   | Socket            | Forwarded to `~/.zirbana/lima/<name>/sock/docker.sock` |
|  [05]   | Ports             | Forwarded to the Mac's `127.0.0.1`                     |
|  [06]   | Mounts, emulation | None                                                   |

- Home folders giving a socket path over 104 bytes, the macOS limit, are refused with their length
- Starts hold a file lock, as Lima fails simultaneous starts of one machine. `start: 'login'` adds a launchd agent
- Changed size or Docker release is one planned restart, naming each container it stops
- Containers count as ready once their ports answer on the Mac's loopback

## [06]-[CHANGES]

| [INDEX] | [EVENT]                      | [EFFECT]                                                                                             |
| :-----: | :--------------------------- | :--------------------------------------------------------------------------------------------------- |
|  [01]   | `up` ends                    | Containers stop, volumes and ports stay                                                              |
|  [02]   | Resource left the definition | Its access ends at the next session, its data stays                                                  |
|  [03]   | Service value changed        | New supplier starts empty, and the old volume stays                                                  |
|  [04]   | Process fails                | It is marked failed with its output, and others run on                                               |
|  [05]   | Checkout deleted             | Cleanup removes its containers, networks and daemons, and names its volumes until they are removed   |
|  [06]   | Checkout moved               | It starts as a new checkout, and its former path counts as deleted. Moving it back finds its volumes |
