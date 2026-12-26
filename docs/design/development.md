# [DEVELOPMENT]

Run `zirbana up` in a project to start all its apps and services on your computer. Use `zirbana exec app:api -- pnpm test` to run a host command with the app's connections. To install services, declared containers and daemons without running apps, use `zirbana plan` and `zirbana apply` with no environment name.

Each unassigned service request gets its own local instance. In a [definition](definition.md), pass `local(...)` to `backend` to change what runs here. These apps share one PostgreSQL server. Each gets its own database and logins.

```ts
import { app, backend, connectionField, instance, local, node, postgres } from 'zirbana';

const api = app('api', node('apps/api'), { resources: { db: postgres() }, processes: { web: { port: 8080 } } });
const worker = app('worker', node('apps/worker'), {
    resources: { jobs: postgres() },
    env: { DATABASE_URL: connectionField('jobs', 'poolUrl') },
});

export default backend('shop', api, worker, local(instance('postgres', 'primary', { serves: [api, worker] })));
```

Omit `serves` to take all unassigned requests of that kind. Use local `postgres` for server settings and `selfHosted` for service implementations. Pass a local `volume` declaration for each named mount. Put `hosted` and adoption of existing services in a named environment.

## [01]-[SESSIONS]

`up` prints service addresses, running processes, generated files and failures, then follows edits. A session can start with a failed app when another app serves. Run `zirbana logs app:api --follow` for app output. A collector in `telemetry` receives signals from processes and tasks.

```text
part primary: 127.0.0.1:49731 for port 5432, 127.0.0.1:49732 for port 6432
app:api/process:web ready at 127.0.0.1:8080 (sha256:…)
```

- Services reuse their recorded port when available. When another program holds it, `up` assigns and reports another
- App processes publish their declared `port` on loopback. Checkouts that request the same port compete for it
- Repeating `up` in the same session shares the checkout's containers. Each command follows edits. The last applied definition wins

For Docker sessions, `up`, `exec` and fixtures share a background process when they use the same home directory, Zirbana executable version, local Docker socket path and daemon ID reported by Docker. Each checkout and each test process holds its own session there. If the socket reaches a different daemon as that background process starts, startup fails. See [checkouts](#03-checkouts) before switching engines.

While `up` runs, it drives scheduled and requested workloads. If you add a manual process called `import`, use `zirbana workload run app:api/process:import` to request a run and `zirbana workload runs app:api/process:import` to read its history.

[MCP](../../crates/infrastructure/mcp/README.md) holds `up` until `down`, a replacement `up` for that project or server exit. Read `zirbana://sessions` for its latest reply or failure. [Rust callers](../../crates/infrastructure/deployment/README.md#02-local_apply) open `Edits` before loading a definition, keep the `Session` returned by `start` and call `follow` to receive updates.

### [01.1]-[EDITS]

`up` watches the [working tree](builds.md#02-capture) and declared schema folders. When a pair of readings 200 ms apart agree, it reloads the definition, reconciles schemas and rebuilds or replaces what changed. Schema folders count even when Git ignores them. Exclude files a program rewrites continuously to let edits settle.

Creating a database makes its seeds due. A local `release` task runs again after failure or interruption, or when its source, process definition, settings, resolved environment or data identities change. Recreating a database changes its identity.

Failed reloads, builds, schema changes or release tasks can leave an earlier process serving. Read `failures`, `withheld` and `earlier` in the session reply. A [committed schema change](postgresql.md#035-order_and_failure) affects that process too. Detected losses require [`structure.allow`](postgresql.md#034-losses), just as in deployment.

If the watcher misses folders, `up` warns. On Linux, raise `fs.inotify.max_user_watches` if you reached that limit. Restart `up` to apply missed edits or inherit changed shell variables.

## [02]-[WHAT_STAYS]

When the last `up` or `exec` holding a checkout ends, cleanup waits 10 seconds. Closing a terminal or killing a holder also releases it. A new holder during that delay keeps the session's containers. Data in PostgreSQL, key-value and object storage volumes reopens with its recorded credentials. Removed containers lose cache data and writable layers. Cleanup removes unused app images and leaves Docker's build cache.

Local `apply` installs services that outlast a session. `up` reuses those services. Stable declared containers and daemons keep running. Expiring containers keep their deadlines. If `apply` reports a session conflict with status 75, end the holders and retry after cleanup. A session of an earlier engine version can cause the same conflict.

Docker restarts can end a session. Start `up` again after Docker returns. After power loss or a killed session process, the reaper, a new session or `zirbana prune` can remove remaining session objects.

### [02.1]-[DELETE_DATA]

Removing a database declaration retains its data. To reset one database, connect to its running server from a second terminal and drop that database. This example uses the shared server above. The next `up` creates the database empty and runs its seeds.

```sh
zirbana connect instance:primary -- psql -U postgres -c 'DROP DATABASE api_db WITH (FORCE)'
zirbana up
```

Deleting a server's volume loses every database on that server. End sessions and remove any containers that still mount it first. If Docker loses a service's automatically assigned volume, the next local start can create an empty one with new credentials. For a named `volume` in `local`, the engine refuses a missing or replaced volume it recorded.

To retire a checkout, end sessions, delete its folder and run `zirbana prune`. Cleanup uses its recorded Docker engine, stops remaining containers and daemons, removes app images and lists retained volumes. Delete those you no longer need with `docker volume rm` on that engine. Run `prune` again to remove the record once Docker lists no remaining volumes. An unmounted drive, unreachable engine or incomplete listing can defer cleanup.

## [03]-[CHECKOUTS]

[CLI commands](../../cli/README.md#011-this_computer) that need a definition search from the current directory, `-C` or `ZIRBANA_DIR` up to the nearest regular `backend.ts` or `backend.py`. A folder with both files is ambiguous. Run commands from an app folder to use its parent project. Relative paths in a definition start at its folder.

Backend name and canonical project path identify a checkout in `~/.zirbana/checkouts`. Clones and Git worktrees get their own data. Moving a project or changing its backend name starts a new checkout. Return to its original path and name to use its data while volumes and records remain. To rename a resource within a checkout, declare its [former address](definition.md#021-aliases) and keep that alias until every checkout and environment applies it.

Each checkout binds to a Docker engine. After a reset or replacement, the refusal names its old engine ID and socket. Select that socket with `DOCKER_HOST` to recover its data. To give up a lost engine and use the current one, supply its former ID and the checkout's absolute path, even for a deleted folder.

```sh
zirbana rebind 5f3c1a52-8d0e-4b7a-9c55-2f6f0c1f7f0a --folder /home/ada/shop
```

`rebind` transfers no data. It refuses while the old engine lists checkout containers or volumes, or its socket reports an error other than a stopped engine. A stopped engine can appear lost. Start it first if you need its data.

### [03.1]-[INITIALIZATION]

Use the [private installation bundle](../../README.md#01-start). Its standalone command and evaluator run TypeScript definitions. For `backend.py`, install the [Python wheel](../../sdks/python/zirbana/README.md) from that bundle.

Run `zirbana init` where a new definition belongs. It writes there even when a parent has a definition, and refuses either existing definition file at its destination. Use `--name` to override the backend name inferred from that folder.

`init` discovers runnable projects in the [captured files](builds.md#02-capture) and reports projects it skipped. Automatic discovery skips `node_modules` and `.venv`. A `Dockerfile` takes precedence in its own folder unless `--app` names another file explicitly.

- Node needs a lockfile and a `start` script or `server.js`
- Python needs a [lockfile or hashed requirements](builds.md#01-sources) and an installed script, runnable module or local entry file
- Rust needs a local package in `Cargo.lock` and either `default-run` or a single binary
- .NET needs `OutputType` of `Exe` or `WinExe`, or the Web or Worker SDK when `OutputType` is absent

For .NET, `init` reads unconditional property groups in order from the nearest `Directory.Build.props`, the project and the nearest `Directory.Build.targets`. It skips projects with `IsTestProject` set to `true`. A custom `AssemblyName` supplies the process `entry`. Discovery expands `$(MSBuildProjectName)` and skips projects whose assembly name stays empty or contains unresolved properties.

`zirbana init --app apps/api --port 8080` selects a folder and declares one app's listening port. To choose a specific manifest, use `--app apps/api/package.json`. For a static site, select a subfolder containing `index.html` with `--app public` or `--app public/index.html`. Static discovery requires this selection and excludes the project root.

Python-only discovery writes `backend.py`. Other projects get `backend.ts`. Set `--language` to choose.

`--host` adds an SSH machine in `production` by default. Set `--user`, `--ssh-port` or `--environment` as needed. With that host and one app port, `--domain` adds [public HTTP ingress](routes.md) and an external DNS zone. Point the hostname at your machine and run `zirbana plan production` to see proposed changes. Local `up` reports [process readiness](processes.md#02-readiness). To measure a deployed route from outside, use an [external probe](observability.md#04-probes_and_alerts).

## [04]-[COMMANDS]

`exec` takes an app declared in the project. That app can be stopped. Supply the secrets for its settings, app `env` and telemetry headers. Only MSBuild project discovery needs [build secrets](builds.md#03-build) during `exec`. To call a peer process, declare its fixed `port` and run it under `up`.

`exec` writes generated files, prepares volumes and holds services required by the app's resources and `env` until the command ends. It reconciles all requests on those instances, including other apps' schemas on a shared server. It starts no app processes, declared containers or daemons.

Host programs run in the app's source folder, Dockerfile context or project root for an existing image. When exactly one process serves a port, `exec` sets `PORT`. Leave that port free to run a server under `exec`.

`exec` removes `ZIRBANA_APP_*`, `OTEL_EXPORTER_OTLP_*` and inputs declared for runtime secrets, build secrets and telemetry headers from the inherited shell environment. It then supplies this app's settings, connections, program values and telemetry.

In a terminal, `--timeout` covers startup. The command receives terminal signals and `exec` returns its status, or 128 plus the terminating signal number. If `exec` dies, a watchdog sends `TERM` to its child and descendants, then `KILL` after 10 seconds. A child can survive if `exec` dies before registering its PID.

### [04.1]-[VALUES]

`localSetting(value, local)` gives `up` and `exec` a development value of the same type. `local({ secrets: ... })` selects the [application secret source](security.md#01-secrets) for local apps and builds. Omit it to inherit the backend's source.

Use [program values](definition.md#041-program_values) to pass a setting, secret or connection to an existing program. The worker above receives its own pool URL as both `ZIRBANA_JOBS_POOL_URL` and `DATABASE_URL`. To use the API's database instead, set `DATABASE_URL` to `connectionField('db', 'poolUrl', { app: api })`. Containers and daemons always need an explicit app for these references.

`up` lets process `env` override app entries. `exec` uses app `env` alone. Containers reach services on Docker's network. Host commands and daemons receive loopback addresses. For `machine:local`, containers get `host.docker.internal` and host programs get `127.0.0.1`. Supply a `local` value for a public route URL or a remote machine address.

## [05]-[FIXTURES]

With Docker running, lease a PostgreSQL database for one test scope. Use a PostgreSQL request or a generated fixture as the SDK provides.

- [TypeScript](../../sdks/typescript/zirbana/README.md#03-test) uses `await using db = await fixture(fixtures.db)`
- [Python](../../sdks/python/zirbana/README.md#03-test) uses `with fixture(fixtures.db) as db`
- [.NET](../../sdks/dotnet/Zirbana.Engine/README.md#02-test) uses `await using var db = await engine.FixtureAsync(Resources.Db)`

Generated fixtures supply database settings, extensions and schema paths. Regenerate after changing a request. Each lease reads current SQL files relative to the nearest [definition](#03-checkouts). Without one, it uses the nearest registered checkout or falls back to the working directory. For tests outside the project, set the fixture engine's directory.

Each fixture gets fresh logins with app and reader privileges. Its database starts with declared schema and no app data, queues or streams. Fixtures use their own server defaults and skip seeds and release tasks. Use `exec` for tests that need checkout services.

Fixtures in one test process can share a server and pooler. PostgreSQL copies a template for each matching request. Worker processes get separate servers. `pg_cron` or `pg_net` requires a dedicated server. To count connections or change logins, request one with `instance: 'own'` in TypeScript, `instance="own"` in Python or `dedicated: true` in .NET.

Release drops the database and roles or removes its dedicated server. Session cleanup can reclaim a shared server when its test process ends. Zirbana records the Docker socket in `~/.zirbana/session` even when only fixtures use it. After an interruption, `zirbana prune` can reach that engine through the saved socket even if you switched Docker contexts.

Ordinary fixtures use memory and disable `fsync`. For a restart or crash, lease a durable server [from Rust](../../crates/databases/postgres/README.md#05-test_databases).

## [06]-[DOCKER]

Development uses a local Docker socket. SSH and TCP contexts give way to local discovery. Linux uses a selected Unix socket or looks for rootless Docker and then the system socket. When needed, Zirbana uses `sudo` to install or start Docker and add your user to the `docker` group.

On macOS, Zirbana uses a selected socket or its existing Linux guest. Without either it can use Docker Desktop or create a guest in `~/.zirbana/lima`. The guest requires macOS 13 or later, or 15.5 or later on Intel. It starts on demand. `local({ docker: { start: 'login' } })` enables startup at sign-in.

`plan` reports when the installed [Lima](../../crates/hosts/lima/README.md) tools need an update. When managing the guest, Zirbana installs the release pinned by SHA-256 in `~/.zirbana/tools/lima`. Upgrading the tools preserves the guest disk and the `launchd` registration for sign-in.

Checkouts share one guest. It takes the largest request for each of `cpus` and `memory` and starts at sign-in if any checkout asks. Defaults are up to 4 CPUs and 4 GiB. Each request counts from first use until its project folder disappears.

Resizing restarts the guest and stops its containers, ending active sessions. `plan` lists affected containers and `up` warns before restart. A request above host capacity can prevent every checkout from starting the guest. Lower it and run again. If the guest hangs, a forced stop interrupts all writes but retains its disk. The next command starts it again.

```sh
LIMA_HOME=~/.zirbana/lima ~/.zirbana/tools/lima/bin/limactl stop --force zirbana
```

Session processes log to `~/.zirbana/logs/session.log`. Each has a reaper that runs as root with the Docker socket and no network. When the process exits, its reaper removes only objects of [sessions](#01-sessions) it managed. Set `ZIRBANA_REAPER=false` before starting sessions to defer cleanup after a killed process until the next session or `zirbana prune`.

## [07]-[NOT_BUILT]

- Give each checkout its own app addresses independent of process ports so identical definitions can serve together
- Start a selected app, process or resource with its dependencies so a debugger can take one process's address while its peers stay up
- Keep an earlier process until its replacement is ready so failed edits leave a working app
- Capture mail, SMS and payments locally unless a developer selects a supplier, so tests cannot reach customers by default
- Require an explicit account, access and schema ownership for hosted test resources to avoid changing a shared deployment
- Copy schema or sanitized data from a named snapshot with fresh ports, credentials and an expiration. Omit pending deliveries to prevent repeats
- Lease real services with a database, bucket or prefix and login per test scope. Record ownership to finish interrupted cleanup
