# [DEVELOPMENT]

Run `zirbana up` in a project to start all its apps and services on your computer. Use `zirbana exec app:api -- pnpm test` to run a host command with the app's connections. To install services, declared containers and daemons without running apps, use `zirbana plan` and `zirbana apply` with no environment name.

Each unassigned service request gets its own local instance. In a [definition](definition.md), pass `local(...)` to `backend` to change what runs here. These apps share one PostgreSQL server. Each gets its own database and logins.

```ts
import { app, backend, instance, local, node, postgres } from 'zirbana';

const jobs = postgres();
const api = app('api', node('apps/api'), { resources: { db: postgres() }, processes: { web: { port: 8080 } } });
const worker = app('worker', node('apps/worker'), {
    resources: { jobs },
    env: { DATABASE_URL: jobs.poolUrl },
});

export default backend('shop', api, worker, local(instance('postgres', 'primary', { serves: [api, worker] })));
```

Omit `serves` to take all unassigned requests of that kind. Use local `postgres` for server settings and `selfHosted` for service implementations. Pass a local `volume` declaration for each named mount. Put `hosted` and adoption of existing services in a named environment.

## [01]-[SESSIONS]

`up` prints each service address, app process, generated file and failure as it changes, and what the apps print and raise. It follows edits until you press Ctrl+C. When one app fails to start, the session continues while another app serves. `zirbana logs app:api --follow` prints the output of one app alone.

```text
instance:primary ready at 127.0.0.1:49731 for port 5432, 127.0.0.1:49732 for port 6432
app:api/process:web ready at http://web.api.shop-1ea034288973.localhost:21877
```

- Processes with a `port` have a URL in their checkout, so apps and checkouts that declare the same port serve together
- `127.0.0.1` with the port of a URL reaches the same process
- Services and processes keep their recorded port. When another program holds it, `up` warns and assigns another
- Repeating `up` in the same checkout shares its containers. Each command follows edits. The last applied definition wins

Name a part of the backend to start it alone, with everything it needs. `zirbana up app:api` starts the processes of one app with its services, its release tasks and the processes it calls. `zirbana up app:api/process:web` leaves out the other processes of the app. Containers, daemons and resources have addresses too, as in `app:api/database:db`. When one `up` ends, what no other session of the checkout uses stops after the [grace period](#02-what_stays).

[Telemetry of a session](observability.md#022-sessions) is stored without a declaration.

For Docker work, `up`, `exec` and fixtures share a background process when the home directory, Zirbana version, local socket path and Docker daemon ID match. Each checkout has a session of its own there, and all fixtures share one. The background process requires the same daemon ID at startup and before cleanup. See [checkouts](#03-checkouts) before switching engines.

While `up` runs, it drives scheduled and requested workloads. If you add a manual process called `import`, use `zirbana workload run app:api/process:import` to request a run and `zirbana workload runs app:api/process:import` to read its history.

[MCP](../../crates/infrastructure/mcp/README.md) holds `up` until `down`, a replacement `up` for that project or server exit. Read `zirbana://sessions` for its [report](#012-reports) or the failure that ended it. [Rust callers](../../crates/infrastructure/deployment/README.md#02-local_apply) receive the same report.

### [01.1]-[EDITS]

`up` watches the [working tree](builds.md#02-capture), declared schema folders, a sealed secret file and what the definition read, also where Git ignores them. Once writes pause for 50 ms, it captures these files and compares them with what runs. It evaluates the definition again only when an edit can affect it or an [install of its packages](definition.md#013-installs) ends. Other files and folders that Git ignores start no capture, so ignore what a program rewrites continuously.

Edits change what depends on them:
- Edited source files need no new image. Processes start with them beside the earlier version and take over once [ready](processes.md#02-readiness)
- Processes with `develop` keep their container. `up` puts edited files where they run and leaves the reload to them
- Images are built again when a dependency, a base image or the declaration of the build changes
- Dockerfiles without [`develop`](builds.md#014-development) are built at each edit of their app
- Apps, services and schemas out of reach of an edit stay as they are
- Every edit of the project reaches an app with its own `build`, unless [`inputs`](builds.md#012-build_options) names what that build reads
- Newer edits of an app stop the build of its older one. Builds of other apps continue
- Newer edits during replacement let schema changes and release tasks finish and withhold what has not begun
- `release` tasks run again when their `inputs` changed. Without `inputs`, each source file of the app counts

`develop` is the command `up` runs in place of `entry`, such as `['pnpm', 'dev']`. It works in every app built from a [language recipe](builds.md#014-development), and in a Dockerfile that declares `develop` itself. Elsewhere `up` refuses it at the process that declares it. An edit that adds, changes or removes a symbolic link replaces the container.

Release tasks also run again after a failure or interruption, and when their process definition, settings, resolved environment or data identities change. Recreating a database changes its identity and makes its seeds due.

When a build, start or release task fails, the earlier version of each process it concerns keeps serving. The processes of an app that compile and those with a `develop` command build apart from each other. A development server takes an edit without waiting for the compiler, also when the edit does not compile. When a release task of the app has to run for the edit, it runs first. If the task does not compile, its last successful run counts, also one of an earlier session. A compile that fails touches no container, and `up` prints what the compiler said at `app:<name>/artifacts`. A definition that does not evaluate leaves everything as it is. `up` prints the failure, and `recovered` once a later edit or the end of an install puts it right. `up` tries a refused change again when its inputs change, and one that failed on a timeout or an unreachable service at the next edit. A [committed schema change](postgresql.md#035-order_and_failure) affects the earlier version too. Detected losses require [`structure.allow`](postgresql.md#034-losses), just as in deployment.

Processes that [wait for another](definition.md#042-start_order) start once the app of that one builds and serves. All others start without it, also those that only name its address.

Docker starts a process again when it exits. `up` prints its status and last lines, and the address leads to the new run. A container that somebody else removes starts again too. One that somebody else stopped starts with the next edit that changes something here. When the connection to Docker breaks, `up` compares what runs once Docker answers and tells what ended or restarted meanwhile in the same way.

`up` refuses to reload a definition with a different backend name and keeps watching the original [checkout](#03-checkouts). Restore the original name to resume there or restart `up` to use the new checkout.

When the system refuses to watch a folder, `up` reads it every second. On Linux, raise `fs.inotify.max_user_watches` to have edits there noticed at once.

### [01.2]-[REPORTS]

`up --json` prints the session as one line for each change. The SDKs and MCP receive the same record.

| [INDEX] | [FIELD]      | [VALUE]                                                             |
| :-----: | :----------- | :------------------------------------------------------------------ |
|  [01]   | `settled`    | True once the last edit is through                                  |
|  [02]   | `revision`   | Captured files of the last attempt                                  |
|  [03]   | `components` | Processes, services, containers, daemons and endpoints by address   |
|  [04]   | `files`      | Generated files                                                     |
|  [05]   | `telemetry`  | Page with the traces, metrics and logs of the checkout              |
|  [06]   | `failure`    | Cause that stopped a whole edit, such as a definition with an error |

Each component holds what runs under `current` and what an edit still does to it under `update`:
- `current` names the container, its ports, its URLs and the digest of the source it runs from. A process that an edit did not reach keeps its digest
- For a release task, `current` names the source it last ran for
- For a process that ended, `current` has its status, the cause when Docker names one, and the last lines it wrote
- `since` is the time from which `current` holds
- `update` has the `status` of the step in progress, what it waits for and `since` when
- `activity` of an `advanced` step says what it is doing, with the bytes of a transfer
- After a failure, `update` holds the cause until a later edit succeeds
- `exception` is the last one the process raised, with a link to its trace
- Components without `update` are up to date

To read the result of an edit, wait for `settled` and look for components with an `update`.

## [02]-[WHAT_STAYS]

When the last `up` or `exec` disconnects from a checkout's Docker session, a 10-second grace period starts. Killing a holder also closes its connection. Commands that join before the deadline keep the containers. Later commands wait for cleanup. If cleanup fails, waiting commands report the failure and the next attempt to join retries cleanup.

PostgreSQL, key-value and object storage volumes reopen with their recorded credentials. Removed containers lose cache data and writable layers. Cleanup removes unused app images and leaves Docker's build cache. Compiled files stand in the checkout's folder below `~/.zirbana/checkouts` and go with the last container, session and scheduled or requested run that uses them. A later `up` on the same sources takes the compiled steps from Docker's build cache.

Local `apply` installs services that outlast a session. `up` reuses those services. Stable declared containers and daemons keep running. Expiring containers keep their deadlines. Containers that left the definition go with the next `up` or `apply`. `apply` removes them once the new ones are ready, and none while it cannot describe each part of the definition. If `apply` reports a session conflict with status 75, end the holders and retry after cleanup. A session of an earlier engine version can cause the same conflict.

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

[CLI commands](../../cli/README.md#011-this_computer) that need a definition search from the current directory, `-C` or `ZIRBANA_DIR` up to the nearest regular `backend.ts`, `backend.py`, `backend.cs` or `backend.rs`. A folder with more than one of them is ambiguous. Run commands from an app folder to use its parent project. Relative paths in a definition start at its folder.

Backend name and canonical project path identify a checkout in `~/.zirbana/checkouts`. Clones and Git worktrees get their own data. Moving a project or changing its backend name starts a new checkout. Return to its original path and name to use its data while volumes and records remain. To start with the data of another checkout, [copy it](backup-and-movement.md#07-copies). To rename a resource within a checkout, declare its [former address](definition.md#021-aliases) and keep that alias until every checkout and environment applies it.

Each checkout records its Docker daemon ID and the last socket used to reach it. Another socket can reach the same daemon. If the ID changes, the refusal names the old ID and socket. Select a socket for the original daemon with `DOCKER_HOST` to keep using its data.

When you interrupt local `apply` or `up` during a replacement, the command keeps the checkout locked while Docker finishes or rolls back the change. A second interrupt or the end of the 10-second grace period stops the wait. Docker may have accepted a change even if it never replied. Run the command again on the same engine to recover the replacement.

`rebind` gives up the old engine without transferring data. Stopped engines can appear lost. Start the original engine first if you need its data. To switch to the current engine, supply the former ID and the checkout's absolute path, even for a deleted folder.

```sh
zirbana rebind 5f3c1a52-8d0e-4b7a-9c55-2f6f0c1f7f0a --folder /home/ada/shop
```

`rebind` refuses when the old engine still lists checkout containers or volumes, cannot list all volumes or reports a socket error other than a stopped engine.

### [03.1]-[INITIALIZATION]

Use the [private installation bundle](../../README.md#01-start). Its standalone command and evaluator run TypeScript definitions. For `backend.py`, install the [Python wheel](../../sdks/python/zirbana/README.md) from that bundle. For `backend.cs`, name the bundle as a [package source](../../sdks/dotnet/Zirbana.Definition/README.md). For `backend.rs`, install rustup and name the [crate in the bundle](../../crates/definition/declarations/README.md).

Run `zirbana init` where a new definition belongs. It writes there even when a parent has a definition, and refuses either existing definition file at its destination. Use `--name` to override the backend name inferred from that folder.

`init` discovers runnable projects in the [captured files](builds.md#02-capture) and reports projects it skipped. Automatic discovery skips `node_modules` and `.venv`. A `Dockerfile` takes precedence in its own folder unless `--app` names another file explicitly.

- Node needs a lockfile and a `start` script or `server.js`
- Python needs a [lockfile or hashed requirements](builds.md#01-sources) and an installed script, runnable module or local entry file
- Rust needs a local package in `Cargo.lock` and either `default-run` or a single binary
- .NET needs `OutputType` of `Exe` or `WinExe`, or the Web or Worker SDK when `OutputType` is absent

For .NET, `init` reads the nearest `Directory.Build.props`, the project and the nearest `Directory.Build.targets` in that order. The last unconditional value in an unconditional property group wins. Discovery skips projects with `IsTestProject` set to `true`. It expands `$(MSBuildProjectName)` in `AssemblyName` and skips empty or unresolved names. A name that differs from the project name supplies the process `entry`.

`zirbana init --app apps/api --port 8080` selects a folder and declares one app's listening port. To choose a specific manifest, use `--app apps/api/package.json`. For a static site, select a subfolder containing `index.html` with `--app public` or `--app public/index.html`. Static discovery requires this selection and excludes the project root.

Projects that are all in Python get `backend.py`, those all in .NET `backend.cs`, those all in Rust `backend.rs` and others `backend.ts`. Set `--language` to choose. A .NET project in the folder of `backend.cs` would compile it, too. `init` adds `<Compile Remove="backend.cs" />` to that project and reports it.

`--host` adds an SSH machine in `production` by default. Set `--user`, `--ssh-port` or `--environment` as needed. With that host and one app port, `--domain` adds [public HTTP ingress](routes.md) and an external DNS zone. Point the hostname at your machine and run `zirbana plan production` to see proposed changes. Local `up` reports [process readiness](processes.md#02-readiness). To measure a deployed route from outside, use an [external probe](observability.md#04-probes_and_alerts).

## [04]-[COMMANDS]

`exec` runs a host command for a declared app, even when the app is stopped. It reaches the processes that `up` runs at their addresses. A call to a process nobody runs fails at once, and a later `up` serves it at the address your command already has.

To debug a process with its peers around it, run it on your computer in its place:

```sh
zirbana exec app:api/process:web -- node --inspect server.ts
```

Your command gets the settings, `PORT` and address of the process, and other apps reach it by the name they already use. `PORT` is the declared port when it is free, otherwise another. The container finishes its open connections and stops, and `up` leaves the process out of edits. When the command ends or is killed, the container starts again and takes in what changed. New requests wait during both changes.

`exec` writes the app's [generated readers](definition.md#06-app_access) before starting services. Generation can register a new checkout. For uncached SQL queries, start Docker first so the engine can prepare them in an isolated database.

`exec` prepares volumes and holds services required by the app's resources and `env` until the command ends. It reconciles all requests on those instances, including other apps' schemas on a shared server. It starts no app processes, declared containers or daemons. Commands without service or volume dependencies skip the checkout's Docker session and leave a stopped Docker alone, unless they run in place of a process.

Host programs run in the app's source folder, Dockerfile context or project root for an existing image. When exactly one process serves a port, `exec` with the address of the app sets `PORT` to it.

`exec` removes `ZIRBANA_APP_*`, `OTEL_EXPORTER_OTLP_*` and names declared for runtime secrets, build secrets, telemetry headers and alert receivers from the inherited environment. This includes names used only in named environments. It then supplies this app's settings, connections, program values and telemetry.

### [04.1]-[VALUES]

`localValue(value, local)` gives `up` and `exec` a development value of the same type. `local({ secrets: ... })` selects the [application secret source](security.md#011-sources). Omit it to inherit the backend's application source.

- `up` needs the runtime secrets and [build secrets](builds.md#03-build) of what it starts
- `exec` needs secrets for the selected app's settings and app `env`. Only MSBuild reader discovery needs build secrets
- Local `apply` needs only the application values that containers and daemons use

When the application's secrets come from the environment, settings and secrets in the shell of `up` belong to the checkout while it has a session. Commands in other terminals then have them too. For each name, the `up` that started last decides. An empty value clears the name. One that does not set a name leaves the earlier value. `exec` puts the values of its own shell above them for its command alone.

`up` configures [telemetry](observability.md) for app processes and tasks except static file servers. Supply the configured headers whenever the backend includes an app with a source other than `files`. `exec` needs those headers even for a `files` app because the host command receives telemetry settings.

[Registry logins](builds.md#04-delivery) come from the backend's supplier source. Dockerfile builds and builds with custom base images read it before building. For an app or container pinned by digest, the engine reuses a matching local image for the target platform. Tags and missing images require a registry lookup. The engine consults an external supplier source for that lookup only if anonymous access fails with HTTP 401, 403 or 429.

Use [program values](definition.md#041-program_values) to pass a setting, secret or connection to an existing program. The worker above receives its own pool URL as both `ZIRBANA_JOBS_POOL_URL` and `DATABASE_URL`. To use the API's database instead, name its request, as in `const db = postgres()`, and set `DATABASE_URL` to `api.resource(db).poolUrl`. Containers and daemons always select an app this way.

`up` lets process `env` override app entries. `exec` for an app uses app `env` alone, and for a process both. Containers reach services on Docker's network. Host commands and daemons receive loopback addresses. A daemon that names a declared container gets the port this container publishes itself, which also answers without a session. When a replacement publishes another one, the daemon restarts with it. For `machine:local`, containers get `host.docker.internal` and host programs get `127.0.0.1`. The `publicUrl` of a process is its address in the checkout. Use `localValue` for the URL of a route or the address of a remote machine.

To work with data elsewhere, such as a staging database, bind the request to an [endpoint](definition.md#033-endpoints) in `local({ overrides: ... })`. `up` and `exec` then start no server for it and give the app the endpoint's values. They change nothing there, unless it states [`schema: 'reconcile'`](definition.md#033-endpoints). For a database, `up` leaves out its seeds and the app's release tasks, as they could write to it. Before the processes of the app start, it signs in to a database, cache or key-value store. While that fails, they wait and other apps start. The report names the address, the login, the owner of the data and each task left out. For a cache or key-value store it also says when the login may not use the `prefix` you state, or needs one and has none. It refuses a server that stands in another `account` than the one you state, and shows the account as [not confirmed](definition.md#033-endpoints) when nobody can say.

Under `reconcile`, `up` compares the database with the declared folder at its start and after each edit of a file there. The report lists the statements before the first one runs. A loss without its entry in `allow` is refused, and the app waits. PostgreSQL evaluates the folder on a temporary server, so `up`, `exec`, `plan` and local `apply` need Docker for such an endpoint. Release tasks then run too, and seeds do not. State `reconcile` in `local` for a database of your own, as each edit reaches everybody who uses it.

### [04.2]-[COMPLETION]

CLI `exec` runs the command in the foreground with the caller's streams. `--timeout` covers startup only. Ctrl+C reaches the foreground process group. The shell receives the command's exit code or 128 plus the terminating signal number. Losing the Docker session or canceling through the Rust API sends `TERM` to the command and all processes below it, and `KILL` to those that still run after 10 seconds.

[SDK operations](../SHAPE.md#05-operations) and MCP capture both output streams. The timeout includes the command. The result distinguishes an exit code, a signal and an interruption. For example, termination by `SIGTERM` gives `signal: 15` in the result and status 143 in the shell. On interruption, `exec` ends the command and all processes below it in the same way, and returns the output they write until then.

When the engine dies, also while it starts the command, the [terminal library](../../crates/hosts/terminal/README.md#011-processes_below_a_program) ends it with `TERM` and, after 10 seconds, `KILL`. On Linux, that reaches every process the command started, whatever session, group or parent it has now. macOS leaves out [daemons](#07-not_built). Processes of another user end through `sudo -n` and keep running where that asks for a password.

When the command exits on its own, its descendants keep running, so it can start a daemon on purpose. Captured commands return output already in the pipes without waiting for descendants to close them. Keep the command running until all work that needs its services finishes.

## [05]-[FIXTURES]

Tests lease real services for one scope: databases, queues, streams, buckets, caches and key-value stores, or a whole app that runs. Zirbana starts [Docker](#06-docker) for them when it does not answer.

- [TypeScript](../../sdks/typescript/zirbana/README.md#03-test) uses `await using db = await fixture(fixtures.db)`
- [Python](../../sdks/python/zirbana/README.md#04-test) uses `with fixture(fixtures.db) as db`, or `async with`
- [.NET](../../sdks/dotnet/Zirbana.Engine/README.md#02-test) uses `await using var db = await engine.FixtureAsync([Resources.Db])`
- [Rust](../../crates/definition/fixtures/README.md) uses `let db = fixture(resources::DB).await?`

### [05.1]-[CONTENTS]

Leased resources are the ones `up` would make for the app, under names nobody else has. Databases have the declared schema, extensions and settings. Connections have the rights of the app, and nothing contains data.

- Lease what belongs together in one fixture. Queues and streams use the leased database they are declared in, so a send commits with the app's rows
- Queues and streams leased without their database get one of their own
- Leased queues send and receive, whichever side the app has. A test can send to the handler of an app or work off what the app sent
- Generated fixtures supply the declarations and what `local` states about servers. Regenerate after changing either
- One fixture takes a key once, and resources whose definitions agree in `local`. Lease others in a fixture of their own
- Addresses of other apps come with a running app alone

`variables` of a fixture (`Variables` in C#) are the environment variables that the app reads its resources from, such as `ZIRBANA_DB_URL`. Set them to run code of the app in the test process, or pass them to a program you start.

Each lease reads current SQL files relative to the nearest [definition](#03-checkouts). Without one, it uses the nearest registered checkout or falls back to the working directory. For tests outside the project, set the directory of the engine.

### [05.2]-[APPS]

Lease an app to test it as a whole: `await using api = await fixture(fixtures.app)`. It runs as under `up`, with the same image, commands, readiness checks, release tasks and seeds, on resources leased for it. Apps whose processes it calls start too, with resources of their own.

- Each lease evaluates the definition and builds from the present sources. It does not follow edits, and it changes no file of the project
- Requests that `local` binds to an [endpoint](definition.md#033-endpoints) get resources of the lease, so no test writes to a staging database
- Volumes that `local` declares for its servers belong to the session
- Servers of a lease run without these volumes, so a test neither reads nor changes what `up` keeps there
- Started apps that name the same bucket share it, as under `up`
- Processes run `entry`, also where they declare `develop`
- Apps whose processes or containers mount a volume are refused, as volumes outlast a lease
- Apps that call a container that expires or runs on request are refused too, as such a container outlasts a lease
- `after` states [order alone](definition.md#042-start_order), so a lease starts without the programs it names
- Settings and secrets come from the shell of the test and the sources of `local`. Only the apps that start need theirs
- `environment` of an `Engine` sets variables for the app
- All other variables are those the test process has when the fixture begins
- Many leases of one app run at once, also beside `up` in the same checkout
- Containers, ports, addresses and images belong to one lease, whatever `port` the app declares
- Fixtures name each process that keeps running. Those with a port have `HOST`, `PORT` and `URL` on `127.0.0.1`
- `PUBLIC_URL` of a process with a port is the address with a name of its own that the app gets as `publicUrl`
- Processes share the Docker network of the fixture servers
- Names on that network differ with each lease, so let the app read the address of a peer from its request
- Leases are ready once every process is. A process that ends before refuses the lease with its exit status and last output
- Processes that end later stay down, so a test sees the end that a restart would hide

`stop`, `crash` and `start` take a process of the leased app as well, on shared servers too. Kill a worker in the middle of a step and let another one take over. While a process is down, its address refuses connections. `start` returns once it is ready, at the same address.

Output, logs and traces of a lease stay in the [local history](observability.md#022-sessions) under the word before `.localhost` in `PUBLIC_URL`:

```sh
zirbana telemetry query errors --checkout f1a2b3c4
```

### [05.3]-[SERVERS]

Fixtures share a server when its image, startup settings and preloaded libraries match, whichever test process asks. It works in memory without `fsync`, and goes 10 seconds after its last lease. PostgreSQL copies each database from a template of its declaration, so the schema is installed once.

Ask for servers of your own (`instance: 'own'`, `instance="own"`, `OwnFixtureAsync`, `own_fixture` in Rust) to test what a program does when they go away, to count connections or to change logins. `pg_cron` and `pg_net` need one too.

- `stop` asks the server to end, as `docker stop` does
- `crash` kills it, so it finishes and saves nothing
- `start` starts it with its data and returns when the leased address answers, also through the pooler or proxy in front of the server

Address and logins stay the same. Resources on one server go away together, as a queue does with its database.

### [05.4]-[RELEASE]

On a new computer, the first fixture starts Docker and downloads images, and says so on standard error while the test waits. When Docker does not start, the fixture is refused with the cause, and the next one tries again.

Each fixture has an engine process of its own, which holds its lease. Leases end with their scope or with the test process, also when that was killed. Give a process you fork a fixture of its own, as a lease stays with the process that took it. Processes of a leased app get one second to end after `TERM`, then their containers go before their data. When a test is cancelled while it waits, its engine ends, and what was leased until then goes back. If a release fails, the test gets the reason and the engine tries once more.

Refused requests name the path of an invalid field, or the [class](releases.md#031-results) of the failure. With `retry` and `unavailable`, the same request can succeed later.

Zirbana records the Docker socket in `~/.zirbana/session` even when only fixtures use it. After an interruption, `zirbana prune` can reach that engine through the saved socket even if you switched Docker contexts.

## [06]-[DOCKER]

`up`, `exec`, local `apply`, scheduled tasks and fixtures start Docker when it does not answer. `plan` lists what a start would change. If the start is left to you and the checkout has used that engine before, `plan` withholds what needs its containers until it answers. Commands that read, such as `logs` and `connect`, leave a stopped engine alone, and so does an [`exec`](#04-commands) that needs nothing from it.

`DOCKER_HOST` or a Docker context selects an engine by its Unix socket. SSH and TCP endpoints have no effect on development. Without a selection, Zirbana takes the first engine your computer has:

| [INDEX] | [COMPUTER] | [ENGINE]                              | [START]                                                                 |
| :-----: | :--------- | :------------------------------------ | :---------------------------------------------------------------------- |
|  [01]   | Mac        | Linux guest in `~/.zirbana/lima`      | Installs Lima, then creates or starts the guest                         |
|  [02]   | Mac        | Docker Desktop                        | Runs `docker desktop start`                                             |
|  [03]   | Mac        | Any other with `/var/run/docker.sock` | Left to you                                                             |
|  [04]   | Linux      | Rootless Docker                       | Starts `docker.service` of your user                                    |
|  [05]   | Linux      | System Docker                         | Installs or starts it with `sudo`, adds your user to the group `docker` |
|  [06]   | Linux      | Docker Desktop                        | Runs `docker desktop start`                                             |

On a computer without Docker, Zirbana creates the guest on macOS and installs system Docker on Linux. When you select an engine from the table, Zirbana starts it in the same way. Start the engines of other programs, such as Colima and OrbStack, yourself.

Commands that need Docker at the same moment wait for the first one to start it. Interrupting that command lets the next one continue the start.

When `registries` of the backend states a registry over HTTP or with an authority of its own, the same commands let Docker reach it before the first pull or build. While Docker runs, `plan` names each registry it does not reach yet. It never asks for a password. Where only root can read the settings of the system's Docker, `plan` says that `up` will ask for these rights to look. Docker Desktop restarts for it, which stops its containers, so `plan` lists that restart as an interruption. Engines of other programs keep their settings, and you state the registry there.

### [06.1]-[GUEST]

Guests require macOS 13 or later, or 15.5 or later on Intel. `local({ docker: { start: 'login' } })` also starts the guest when you sign in. After somebody deleted the guest, signing in creates none, and the next command that needs Docker does. `plan` reports when the installed [Lima](../../crates/hosts/lima/README.md) tools need an update. Zirbana installs the release pinned by SHA-256 in `~/.zirbana/tools/lima`. Upgrading the tools preserves the guest disk and the `launchd` registration for sign-in.

Checkouts share one guest. It takes the largest request for each of `cpus` and `memory` and starts at sign-in if any checkout asks. Omitting a size asks for Lima's default, which is up to 4 CPUs and half the Mac's memory up to 4 GiB. Each request counts from first use until its project folder disappears or the checkout binds to another engine. Unreadable checkout records block the calculation.

Resizing a running guest, changing its configuration or recovering a degraded guest restarts it. The restart stops containers and can end active sessions. `plan` lists affected containers and `up` warns before restart. A request above host capacity can prevent every checkout from starting the guest. Lower it and run again.

After an interrupted start, run the command again. If somebody changes the guest while a command prepares its start, the command ends without touching it, and you can run it again. Creation can resume from an empty guest folder. If `~/.zirbana/lima/zirbana` contains files but lacks `lima.yaml`, restore the missing file. Deleting the guest removes its disk too.

While the guest starts or stops, Zirbana waits up to a minute for its host agent. If the guest runs and Docker inside does not answer for a minute, for example after a failed download, the next command restarts the guest, which installs Docker again. Read the log of the installation with the first command. If the guest hangs, stop it with the second. A forced stop interrupts all writes but retains the disk, and the next command starts the guest again.

```sh
LIMA_HOME=~/.zirbana/lima ~/.zirbana/tools/lima/bin/limactl shell zirbana sudo tail -n 50 /var/log/cloud-init-output.log
LIMA_HOME=~/.zirbana/lima ~/.zirbana/tools/lima/bin/limactl stop --force zirbana
```

Session processes log to `~/.zirbana/logs/session.log`. By default each starts a reaper that runs as root with the Docker socket and no network. Ten seconds after the last sign of life from the process, its reaper removes only objects of [sessions](#01-sessions) the process managed. Sessions survive when the connection to Docker returns within that time, for example after a Mac slept. Losing a running reaper ends them. If the reaper cannot start or you set `ZIRBANA_REAPER=false` before startup, the next session or `zirbana prune` can clean up after a killed process.

## [07]-[NOT_BUILT]

- End daemons of a command on macOS that closed the descriptors they inherited. Orphans go to `launchd` there, so nothing links them to the command
- Capture mail, SMS and payments locally unless a developer selects a supplier, so tests cannot reach customers by default
