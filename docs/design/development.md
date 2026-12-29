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

`up` prints service addresses, running processes, generated files and failures, then follows edits. When one app fails to start, the session can continue with another app serving. Run `zirbana logs app:api --follow` for app output.

```text
part primary: 127.0.0.1:49731 for port 5432, 127.0.0.1:49732 for port 6432
app:api/process:web ready at 127.0.0.1:8080 (sha256:…)
```

- Services reuse their recorded port when available. When another program holds it, `up` assigns and reports another
- App processes publish their declared `port` on loopback. Checkouts that request the same port compete for it
- Repeating `up` in the same session shares the checkout's containers. Each command follows edits. The last applied definition wins

For Docker work, `up`, `exec` and fixtures share a background process when the home directory, Zirbana version, local socket path and Docker daemon ID match. Each checkout and each test process has its own session there. The background process requires the same daemon ID at startup and before cleanup. See [checkouts](#03-checkouts) before switching engines.

While `up` runs, it drives scheduled and requested workloads. If you add a manual process called `import`, use `zirbana workload run app:api/process:import` to request a run and `zirbana workload runs app:api/process:import` to read its history.

[MCP](../../crates/infrastructure/mcp/README.md) holds `up` until `down`, a replacement `up` for that project or server exit. Read `zirbana://sessions` for its latest reply or failure. [Rust callers](../../crates/infrastructure/deployment/README.md#02-local_apply) open `Edits` before loading a definition, keep the `Session` returned by `start` and call `follow` to receive updates.

### [01.1]-[EDITS]

`up` watches the [working tree](builds.md#02-capture) and declared schema folders. When consecutive readings 200 ms apart agree, it reloads the definition, reconciles schemas and rebuilds or replaces what changed. Schema folders count even when Git ignores them. Exclude files a program rewrites continuously.

`up` refuses to reload a definition with a different backend name and keeps watching the original [checkout](#03-checkouts). Restore the original name to resume there or restart `up` to use the new checkout.

Creating a database makes its seeds due. A local `release` task runs again after failure or interruption, or when its source, process definition, settings, resolved environment or data identities change. Recreating a database changes its identity.

Failed reloads, builds, schema changes or release tasks can leave an earlier process serving. Read `failures`, `withheld` and `earlier` in the session reply. A [committed schema change](postgresql.md#035-order_and_failure) affects that process too. Detected losses require [`structure.allow`](postgresql.md#034-losses), just as in deployment.

If the watcher misses folders, `up` warns. On Linux, raise `fs.inotify.max_user_watches` if you reached that limit. Restart `up` to apply missed edits or inherit changed shell variables.

## [02]-[WHAT_STAYS]

When the last `up` or `exec` disconnects from a checkout's Docker session, a 10-second grace period starts. Killing a holder also closes its connection. Commands that join before the deadline keep the containers. Later commands wait for cleanup. If cleanup fails, waiting commands report the failure and the next attempt to join retries cleanup.

PostgreSQL, key-value and object storage volumes reopen with their recorded credentials. Removed containers lose cache data and writable layers. Cleanup removes unused app images and leaves Docker's build cache.

Local `apply` installs services that outlast a session. `up` reuses those services. Stable declared containers and daemons keep running. Expiring containers keep their deadlines. If `apply` reports a session conflict with status 75, end the holders and retry after cleanup. A session of an earlier engine version can cause the same conflict.

Docker restarts can end a session. Start `up` again after Docker returns. After power loss or a killed session process, the reaper, a new session or `zirbana prune` can remove remaining session objects.

### [02.1]-[DELETE_DATA]

Removing a database declaration retains its data. To reset one database, connect to its running server from a second terminal and drop that database. This example uses the shared server above. The next `up` creates the database empty and runs its seeds.

```sh
zirbana connect instance:primary -- psql -U postgres -c 'DROP DATABASE api_db WITH (FORCE)'
zirbana up
```

Deleting a server's volume loses every database on that server. End sessions and remove any containers that still mount it first. If Docker loses a service's automatically assigned volume, the next local start can create an empty one with new credentials. For a named `volume` in `local`, the engine refuses a missing or replaced volume it recorded.

To retire a checkout, end sessions, delete its folder and run `zirbana prune`. Cleanup uses its recorded Docker engine, stops remaining containers and daemons, removes app images and lists retained volumes. Delete those you no longer need with `docker volume rm` on that engine. Run `prune` again to remove the record once Docker lists no remaining volumes.

Unmounted drives, unreachable engines and incomplete volume listings can defer cleanup. `prune` reports unreadable checkout records and continues with readable ones.

## [03]-[CHECKOUTS]

[CLI commands](../../cli/README.md#011-this_computer) that need a definition search from the current directory, `-C` or `ZIRBANA_DIR` up to the nearest regular `backend.ts` or `backend.py`. A folder with both files is ambiguous. Run commands from an app folder to use its parent project. Relative paths in a definition start at its folder.

Backend name and canonical project path identify a checkout in `~/.zirbana/checkouts`. Clones and Git worktrees get their own data. Moving a project or changing its backend name starts a new checkout. Return to its original path and name to use its data while volumes and records remain. To rename a resource within a checkout, declare its [former address](definition.md#021-aliases) and keep that alias until every checkout and environment applies it.

Each checkout records its Docker daemon ID and the last socket used to reach it. Another socket can reach the same daemon. If the ID changes, the refusal names the old ID and socket. Select a socket for the original daemon with `DOCKER_HOST` to keep using its data.

When you interrupt local `apply` or `up` during a replacement, the command keeps the checkout locked while Docker finishes or rolls back the change. A second interrupt or the end of the 10-second grace period stops the wait. Docker may have accepted a change even if it never replied. Run the command again on the same engine to recover the replacement.

`rebind` gives up the old engine without transferring data. Stopped engines can appear lost. Start the original engine first if you need its data. To switch to the current engine, supply the former ID and the checkout's absolute path, even for a deleted folder.

```sh
zirbana rebind 5f3c1a52-8d0e-4b7a-9c55-2f6f0c1f7f0a --folder /home/ada/shop
```

`rebind` refuses when the old engine still lists checkout containers or volumes, cannot list all volumes or reports a socket error other than a stopped engine.

### [03.1]-[INITIALIZATION]

Use the [private installation bundle](../../README.md#01-start). Its standalone command and evaluator run TypeScript definitions. For `backend.py`, install the [Python wheel](../../sdks/python/zirbana/README.md) from that bundle.

Run `zirbana init` where a new definition belongs. It writes there even when a parent has a definition, and refuses either existing definition file at its destination. Use `--name` to override the backend name inferred from that folder.

`init` discovers runnable projects in the [captured files](builds.md#02-capture) and reports projects it skipped. Automatic discovery skips `node_modules` and `.venv`. A `Dockerfile` takes precedence in its own folder unless `--app` names another file explicitly.

- Node needs a lockfile and a `start` script or `server.js`
- Python needs a [lockfile or hashed requirements](builds.md#01-sources) and an installed script, runnable module or local entry file
- Rust needs a local package in `Cargo.lock` and either `default-run` or a single binary
- .NET needs `OutputType` of `Exe` or `WinExe`, or the Web or Worker SDK when `OutputType` is absent

For .NET, `init` reads the nearest `Directory.Build.props`, the project and the nearest `Directory.Build.targets` in that order. The last unconditional value in an unconditional property group wins. Discovery skips projects with `IsTestProject` set to `true`. It expands `$(MSBuildProjectName)` in `AssemblyName` and skips empty or unresolved names. A name that differs from the project name supplies the process `entry`.

`zirbana init --app apps/api --port 8080` selects a folder and declares one app's listening port. To choose a specific manifest, use `--app apps/api/package.json`. For a static site, select a subfolder containing `index.html` with `--app public` or `--app public/index.html`. Static discovery requires this selection and excludes the project root.

Python-only discovery writes `backend.py`. Other projects get `backend.ts`. Set `--language` to choose.

`--host` adds an SSH machine in `production` by default. Set `--user`, `--ssh-port` or `--environment` as needed. With that host and one app port, `--domain` adds [public HTTP ingress](routes.md) and an external DNS zone. Point the hostname at your machine and run `zirbana plan production` to see proposed changes. Local `up` reports [process readiness](processes.md#02-readiness). To measure a deployed route from outside, use an [external probe](observability.md#04-probes_and_alerts).

## [04]-[COMMANDS]

`exec` runs a host command for a declared app, even when the app is stopped. To call a peer process, declare its fixed `port` and run it under `up`.

`exec` writes the app's [generated readers](definition.md#06-app_access) before starting services. Generation can register a new checkout. For uncached SQL queries, start Docker first so the engine can prepare them in an isolated database.

`exec` prepares volumes and holds services required by the app's resources and `env` until the command ends. It reconciles all requests on those instances, including other apps' schemas on a shared server. It starts no app processes, declared containers or daemons. Commands without service or volume dependencies skip the checkout's Docker session.

Host programs run in the app's source folder, Dockerfile context or project root for an existing image. When exactly one process serves a port, `exec` sets `PORT`. Leave that port free to run a server under `exec`.

`exec` removes `ZIRBANA_APP_*`, `OTEL_EXPORTER_OTLP_*` and names declared for runtime secrets, build secrets, telemetry headers and alert receivers from the inherited environment. This includes names used only in named environments. It then supplies this app's settings, connections, program values and telemetry.

### [04.1]-[VALUES]

`localSetting(value, local)` gives `up` and `exec` a development value of the same type. `local({ secrets: ... })` selects the [application secret source](security.md#011-sources). Omit it to inherit the backend's application source.

- `up` needs runtime secrets for apps, containers and daemons and [build secrets](builds.md#03-build) for all apps
- `exec` needs secrets for the selected app's settings and app `env`. Only MSBuild reader discovery needs build secrets
- Local `apply` needs only the application values that containers and daemons use

`up` configures [telemetry](observability.md) for app processes and tasks except static file servers. Supply the configured headers whenever the backend includes an app with a source other than `files`. `exec` needs those headers even for a `files` app because the host command receives telemetry settings.

[Registry logins](builds.md#04-delivery) come from the backend's supplier source. Dockerfile builds and builds with custom base images read it before building. For an app or container pinned by digest, the engine reuses a matching local image for the target platform. Tags and missing images require a registry lookup. The engine consults an external supplier source for that lookup only if anonymous access fails with HTTP 401, 403 or 429.

Use [program values](definition.md#041-program_values) to pass a setting, secret or connection to an existing program. The worker above receives its own pool URL as both `ZIRBANA_JOBS_POOL_URL` and `DATABASE_URL`. To use the API's database instead, set `DATABASE_URL` to `connectionField('db', 'poolUrl', { app: api })`. Containers and daemons always need an explicit app for these references.

`up` lets process `env` override app entries. `exec` uses app `env` alone. Containers reach services on Docker's network. Host commands and daemons receive loopback addresses. For `machine:local`, containers get `host.docker.internal` and host programs get `127.0.0.1`. Supply a `local` value for a public route URL or a remote machine address.

### [04.2]-[COMPLETION]

CLI `exec` runs the command in the foreground with the caller's streams. `--timeout` covers startup only. Ctrl+C reaches the foreground process group. The shell receives the command's exit code or 128 plus the terminating signal number. Losing the Docker session or canceling through the Rust API sends `KILL` to the process tree immediately.

[SDK operations](../SHAPE.md#05-operations) and MCP capture both output streams. The timeout includes the command. The result distinguishes an exit code, a signal and an interruption. For example, termination by `SIGTERM` gives `signal: 15` in the result and status 143 in the shell. On interruption, `exec` sends `TERM` to the process group and drains output until the command exits or 10 seconds pass. It then sends `KILL` to remaining group members.

Both commands register with a [watchdog](../../crates/hosts/terminal/README.md) before the caller's `pre_exec` hooks run. Cancellation during launch kills the registered command immediately, even when a hook blocks. If the engine dies during launch or execution, the watchdog sends `TERM` and, after 10 seconds, `KILL`.

For foreground commands, the watchdog follows the process tree and uses an inherited file descriptor to find descendants that change parents. A process that closes the descriptor and loses its tracked parent can survive. Captured commands start in the watchdog's group. Processes that leave it or run as another user can survive.

When the command exits on its own, descendants can keep running. Captured commands return output already in the pipes without waiting for descendants to close them. Keep the command running until all work that needs its services finishes.

## [05]-[FIXTURES]

With Docker running, lease a PostgreSQL database for one test scope. Use a PostgreSQL request or a generated fixture as the SDK provides.

- [TypeScript](../../sdks/typescript/zirbana/README.md#03-test) uses `await using db = await fixture(fixtures.db)`
- [Python](../../sdks/python/zirbana/README.md#03-test) uses `with fixture(fixtures.db) as db`
- [.NET](../../sdks/dotnet/Zirbana.Engine/README.md#02-test) uses `await using var db = await engine.FixtureAsync(Resources.Db)`

Generated fixtures supply database settings, extensions and schema paths. Regenerate after changing a request. Each lease reads current SQL files relative to the nearest [definition](#03-checkouts). Without one, it uses the nearest registered checkout or falls back to the working directory. For tests outside the project, set the fixture engine's directory.

Each fixture gets fresh logins with app and reader privileges. Its database starts with declared schema and no app data, queues or streams. Fixtures use their own server defaults and skip seeds and release tasks. Use `exec` for tests that need checkout services.

Fixtures in one test process can share a server and pooler. PostgreSQL copies a template for each matching request. Worker processes get separate servers. `pg_cron` or `pg_net` requires a dedicated server. To count connections or change logins, request one with `instance: 'own'` in TypeScript, `instance="own"` in Python or `dedicated: true` in .NET.

Release drops the database and roles or removes its dedicated server. When the test runner disconnects from the engine, the engine tries to release outstanding fixtures. Session cleanup can reclaim a shared server when its test process ends.

Zirbana records the Docker socket in `~/.zirbana/session` even when only fixtures use it. After an interruption, `zirbana prune` can reach that engine through the saved socket even if you switched Docker contexts.

Ordinary fixtures use memory and disable `fsync`. For a restart or crash, lease a durable server [from Rust](../../crates/databases/postgres/README.md#05-test_databases).

## [06]-[DOCKER]

Development uses a local Docker socket. SSH and TCP contexts give way to local discovery. Linux uses a selected Unix socket or looks for rootless Docker and then the system socket. When needed, Zirbana uses `sudo` to install or start Docker and add your user to the `docker` group.

On macOS, Zirbana uses a selected socket or its existing Linux guest. Without either it can use Docker Desktop or create a guest in `~/.zirbana/lima`. The guest requires macOS 13 or later, or 15.5 or later on Intel. It starts on demand. `local({ docker: { start: 'login' } })` enables startup at sign-in.

`plan` reports when the installed [Lima](../../crates/hosts/lima/README.md) tools need an update. When managing the guest, Zirbana installs the release pinned by SHA-256 in `~/.zirbana/tools/lima`. Upgrading the tools preserves the guest disk and the `launchd` registration for sign-in.

Checkouts share one guest. It takes the largest request for each of `cpus` and `memory` and starts at sign-in if any checkout asks. Each request counts from first use until its project folder disappears or the checkout binds to a separately selected Docker socket.

Defaults use up to 4 CPUs and half the Mac's memory, capped at 4 GiB. Combining defaults with explicit sizes requires the corresponding host measurements. Unreadable checkout records block the calculation.

Resizing a running guest, changing its configuration or recovering a degraded guest restarts it. The restart stops containers and can end active sessions. `plan` lists affected containers and `up` warns before restart. A request above host capacity can prevent every checkout from starting the guest. Lower it and run again.

After an interrupted start, run the command again. Creation can resume from an empty guest folder. If `~/.zirbana/lima/zirbana` contains files but lacks `lima.yaml`, restore the missing file. Deleting the guest removes its disk too.

While the guest starts or stops, Zirbana retries a busy host agent. If the guest hangs, a forced stop interrupts all writes but retains its disk. The next command starts it again.

```sh
LIMA_HOME=~/.zirbana/lima ~/.zirbana/tools/lima/bin/limactl stop --force zirbana
```

Session processes log to `~/.zirbana/logs/session.log`. By default each starts a reaper that runs as root with the Docker socket and no network. When the process exits, its reaper removes only objects of [sessions](#01-sessions) it managed. Losing a running reaper ends those sessions. If the reaper cannot start or you set `ZIRBANA_REAPER=false` before startup, the next session or `zirbana prune` can clean up after a killed process.

## [07]-[NOT_BUILT]

- Give each checkout its own app addresses independent of process ports so identical definitions can serve together
- Start a selected app, process or resource with its dependencies so a debugger can take one process's address while its peers stay up
- Keep an earlier process until its replacement is ready so failed edits leave a working app
- Capture mail, SMS and payments locally unless a developer selects a supplier, so tests cannot reach customers by default
- Require an explicit account, access and schema ownership for hosted test resources to avoid changing a shared deployment
- Copy schema or sanitized data from a named snapshot with fresh ports, credentials and an expiration. Omit pending deliveries to prevent repeats
- Lease real services with a database, bucket or prefix and login per test scope. Record ownership to finish interrupted cleanup
