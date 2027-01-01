# [ROADMAP]

Each subsection ends with the outcome a team must be able to demonstrate, and `Open` names what its entry still lacks. A phase is done once runs have shown its outcomes. They have for [one machine](#01-one_machine), [unattended operation](#02-unattended_operation), [development](#03-development) and [many machines](#04-many_machines), except for the peak load in [build capacity](#048-build_capacity). These phases work within the supplier and deployment limits below.

These phases cover development, deployment, operation and recovery for the ten workloads in the [brief](BRIEF.md#03-companies). See the [interface](SHAPE.md) for current entry points and the [designs](design/) for their behavior. Definitions can express choices that deployment refuses. Rust libraries can perform operations that no command offers. Tests order at stand-ins for the APIs of suppliers, so try an order, a restore and a removal in an account of your own before you depend on them.

| [INDEX] | [PHASE]                                              | [STATE] | [STARTS_AFTER] | [WORKLOADS_COMPLETED]                                 |
| :-----: | :--------------------------------------------------- | :------ | :------------- | :---------------------------------------------------- |
|  [01]   | [One machine](#01-one_machine)                       | Done    |                |                                                       |
|  [02]   | [Unattended operation](#02-unattended_operation)     | Done    | 01             |                                                       |
|  [03]   | [Development](#03-development)                       | Done    | 01             |                                                       |
|  [04]   | [Many machines](#04-many_machines)                   | Done    | 02             |                                                       |
|  [05]   | [Customers and partners](#05-customers_and_partners) | Next    | 04             | Shop, marketplace, mobile backend, developer platform |
|  [06]   | [Supplier choice](#06-supplier_choice)               | Next    | 04             |                                                       |
|  [07]   | [Data and compute](#07-data_and_compute)             | Next    | 04             | Analytics, AI product, media pipeline                 |
|  [08]   | [Regions](#08-regions)                               | Open    | 05, 06         | Tenant SaaS, ledger                                   |
|  [09]   | [Devices](#09-devices)                               | Open    | 05, 07         | Device fleet                                          |

Each workload's entry names the phase that closes its last gap. All ten need phases 01 through 03. Phases 05 through 07 can start together, with [media delivery](#077-media_delivery) and [model routing](#076-model_gateway) waiting on specific inputs.

Private installation suffices. Before an order or a data change, the plan must name prerequisites, unsupported operations and effects on data, access, availability and cost. Teams must be able to change suppliers without changing the app's request, resume interrupted work and retire one consumer without disrupting others. Removal retains data until the team selects it for deletion.

## [01]-[ONE_MACHINE]

Teams deploy an existing app to one machine and recover the app and its data after losing that machine.

### [01.1]-[INSTALLATION]

[Private bundles](../README.md#01-start) supply the engine, SDKs and `zirbana-declarations` for Rust definitions. Rust apps select libraries at that Git revision. The [engine](design/definition.md#01-evaluation) accepts a range of SDK versions for definitions.

[`init`](design/development.md#031-initialization) discovers runnable projects and writes a definition in the current folder. It can add an SSH host and public HTTP route. Point DNS at that host. Other project commands find the nearest definition in this folder or a parent.

[Local Docker](design/development.md#06-docker) starts on demand for `up`, `exec`, local `apply`, fixtures and local scheduled tasks on Linux and through the macOS Linux guest, coordinating concurrent starts.

> From an existing Node or Python app, a developer with Docker and a server installs the private bundle, runs `up` and `apply production` and opens the public page without a Zirbana checkout.

### [01.2]-[PROGRAM_VALUES]

Apps, processes, containers and daemons [set variables](design/definition.md#041-program_values) from literals, settings, shared secrets, connection fields, public URLs, machine addresses, joins, `json`, `toml` and `base64`. Apps, processes, tasks, containers and daemons deliver the same expressions as [files](design/processes.md#012-files). Workloads using a connection wait for its service. Processes override app values, and local values can differ from deployed values.

> Without modifying the image, connect it to the declared database through `DATABASE_URL`. The plan names each source and withholds secret values, including those in joined text.

### [01.3]-[SECRET_SOURCES]

App values, supplier logins and state access have independent [sources](design/security.md#011-sources). Choose the environment, a sealed file, Doppler, AWS Secrets Manager, Google Secret Manager, Azure Key Vault or OpenBao. Local and named environments override backend choices. With the environment as source, AWS, Azure and Google Cloud accept [computer logins](design/providers.md#011-credentials), and state and backup stores validate their first credential on open. Developers and runners need access to the sources their commands use.

Local `exec` uses the app's values for the checkout. Its [supervisor](design/development.md#042-completion) stops a child even if the engine dies during launch.

> From a second developer’s machine, run `up` and `exec`. From a fresh runner, run `plan` and `apply`. Neither needs exported values or access to unrelated sources.

### [01.4]-[BUILDS]

[Builds](design/builds.md#01-sources) accept pinned base images and Debian packages or an existing Dockerfile. Python accepts uv, pip and Poetry locks. pnpm can include workspace tools. Apps of Yarn 6 are [refused](design/builds.md#05-not_built), as its lockfile leaves the packages of a workspace to their manifests. MSBuild can use private feeds during evaluation.

Keep mounted secrets out of files and output. Mutable dependencies can change a build even when the [captured inputs](design/builds.md#021-identity) match.

> Deploy an app with its own Dockerfile, `ffmpeg` and a private package despite an unreadable file in an unrelated app. The image, registry, provenance and state contain no package token.

### [01.5]-[STORAGE]

Set `boot.size` where the supplier offers a choice. For a new [data disk](design/machines.md#05-disks_and_addresses), set `filesystem` to `ext4` or `xfs` before ordering. `apply` formats the blank disk, enables automount at boot and grows its filesystem. Moving a disk whose former machine left the definition requires stopping that machine and [detaching the disk](design/machines.md#052-attachments) at the supplier before repeating `apply`.

Placement keeps processes, containers and self-hosted instances with their [volumes](design/machines.md#051-volumes) and counts their CPU and memory limits. Instances take startup settings. `destroy --delete` selects retained data by volume, container, process or replica, and retains data needed by an [unfinished restore](design/releases.md#07-removal).

> PostgreSQL stays online while its declared disk grows. A replacement machine reattaches the disk and opens the same database.

### [01.6]-[LASTING_ROUTES]

[Routes](design/routes.md#04-new_versions) use Docker DNS on the proxy's machine and a fixed port on another machine's private address. The proxy skips unhealthy copies until they recover. Each machine [asks its routed copies](design/processes.md#021-liveness) at their serving port and restarts one that stops answering. State `keep.live` to choose the probe, also for a worker or a daemon. A replacement that needs exclusive access to a routed container's volume interrupts service. Set `keepRunning` to refuse that update.

> After process death, Docker restart or host reboot, the app serves again without `apply`. A hung copy receives no new requests after it fails the probe.

### [01.7]-[RECOVERY]

[Backup policies](design/backup-and-movement.md#01-coverage) cover self-hosted PostgreSQL, `kv()`, SeaweedFS and RustFS buckets and declared volumes. Plans flag gaps. Separate deletion credentials from archive writers and set a retention lock where the store supports one. Stop writers before capture if more than one store must agree.

When a definition can order a [lost machine](design/machines.md#071-replacement) again, `machine replace --apply` reserves archives for lost data, orders a server under the same name and remounts surviving disks. Writers wait for their data. A server supplied over SSH needs [manual recovery](design/machines.md#072-manual_recovery).

After [state loss](design/machines.md#073-lost_state), `apply` uses the records in `.volumes` on the surviving disk to reopen named directories even when Docker has lost its mounts, and container [ownership labels](ARCHITECTURE.md#032-effects) identify what each container belongs to. Machine-local storage needs the original Docker volumes or a backup. Keep service access files or matching containers to recover logins.

[`backup restore`](design/backup-and-movement.md#05-recovery) shows the selected copies and differences. `--apply` pauses known writers and relays, refuses database copies behind relay receipts or pruned history and keeps former data through `--keep-until` or the scheduled retention period. `--withdraw` gives an open restore up. [Removal](design/releases.md#07-removal) retains lost-machine data awaiting its archive and hosted servers with an unfinished restore. Stop independent writers separately. A volume in Docker storage is cleared before its files return, so repeat a restore that was interrupted there.

For a bucket, review the destination's [write conditions](design/object-storage.md#022-restore_conditions) for additions, replacements and removals. A matching ETag can miss changes to tags, headers, retention and other metadata. The plan lists those properties in `etagOmissions`.

Open:
- Name in a `plan` after a restore the [release tasks](design/processes.md#04-tasks) that the next `apply` repeats. It shows them as unchanged

> After the supplier deletes the only machine, one `machine replace --apply` and one `backup restore --apply` return each app to service with the data in its last archive.

## [02]-[UNATTENDED_OPERATION]

Merges reach production, scheduled work runs and a person hears about failures while every laptop is closed. Losing the only machine still interrupts service until [recovery](#017-recovery).

### [02.1]-[FOLLOWED_OPERATIONS]

CLI, MCP and TypeScript, Python and .NET SDKs report [changes](design/releases.md#03-interruption) as they start, wait and finish, naming the producers and reasons each waiting or withheld change waits for. Use `--progress json` for CLI events on standard error. SDK calls return [typed results](design/releases.md#031-results) with the cause of a failure and any known source position or next action.

Closing an MCP connection requests cancellation of its attached `apply`. Set `submission` to `detach` to leave a worker on the submitting machine, or to `handoff` to leave the run with a controller. CLI flags are `--detach` and `--handoff`. Closing the CLI or a separate follower leaves the worker running. On cancellation, timeout, `SIGINT` or `SIGTERM`, the worker withholds new steps, stops draining steps from placing new orders or removals, and allows active steps ten seconds to finish while ending builds, pulls and supplier, certificate or DNS waits at once. Losing the claim ends steps without grace.

Clients with access to the same state can follow, resume or cancel by run ID. `run follow --after` continues from a recorded position. Read `status.state` for the outcome. Suppliers can complete a request after cancellation. Resuming an `apply` without a saved plan can replace a newer release.

> Detach `apply` and disconnect. Another client follows the run by ID, sees the pending work and receives the typed result.

### [02.2]-[CONTROLLER]

Use `controller install` on a declared Linux machine with [shared state](design/releases.md#041-controllers). The systemd service needs its own state key and [source access](#013-secret_sources). The leader takes [handed-off runs](#021-followed_operations), repairs the last whole release from its recorded definition and source, and continues working while the state store stops answering until its claim expires. When a machine or supplier object cannot be read, repair restores the rest, reports the unread part and leaves each app that runs on that part untouched without moving it to another machine. When everything declared needs SSH machines that do not answer, repair [changes nothing](design/releases.md#08-not_built). Standbys claim leadership and continue interrupted work when leases expire.

`controller status` shows the leader, last contact and requested and running versions. `controller update` stages the definition and engine for each enrolled architecture. Each controller installs its own update. Reinstall after moving state. Use `controller remove` to withdraw a machine.

Open:
- Repair apps in a cluster while their registry is out of reach. Apps on machines start from the images there

> After handoff, the submitting machine goes offline. If the leader dies mid-release, the standby finishes the same run from the submitted inputs.

### [02.3]-[DRIFT]

[`drift`](design/releases.md#011-observation) compares declared, recorded and observed values, including [host upkeep](#0210-host_upkeep). A declaration edit alone does not count as drift. A failed read leaves the observation unknown. [`inventory --undeclared`](design/providers.md#031-inventory) lists objects without a matching declaration in the accounts and locations the environment uses.

With [monitoring](#026-alerts) enabled, the controller reports differences to the environment monitor before repair. GitHub Actions can run `delivery drift` on a schedule.

> After manual changes to a DNS record and a container limit, the next scheduled report shows both the previous and observed values.

### [02.4]-[SCHEDULED_COMMANDS]

Set a [schedule](design/processes.md#041-scheduled_and_requested_runs) for a process or daemon. Choose a cron expression, time zone and time limit. Catch up on all missed times, the latest or none. Allow overlap, queue runs or skip them while busy. The controller runs schedules after a whole-environment release. Locally, `up` runs app schedules, a user service handles daemons and scheduled container tasks start [Docker on demand](design/development.md#06-docker).

Set `run: 'manual'` on a process or container to start it with `workload run`. Repeat the same `--id` after a lost reply. `workload runs` lists the last ten requests or due times with their status and any captured output, even after removal.

For container commands, a worker on the execution host subscribes to the exit and captures output before starting the container. It saves the result there for the controller to collect. After an interruption, the worker follows the original container. If the outcome is lost, the run reports `unknown`.

> At 02:00 in Vienna, an export runs without a connected client. Catch-up runs once after reboot. One command shows ten runs with their output.

### [02.5]-[COLLECTION]

[`collection`](design/observability.md#033-continuous_collection) installs a collector on each machine. Collectors record container output and service journals, scrape Prometheus endpoints and sample hosts, containers, queues, daemons, certificates and hosted PostgreSQL. [App signals](design/observability.md#031-app_signals) carry `zirbana.process` and `container.name`. A series shows the age of each reading, and failed reads record their cause.

Use a shared store, export OTLP with [secret headers](#012-program_values) or use both. Journal positions and pending exports survive restarts. Each signal has age, size and backlog limits. Older batches can expire before export.

Use `telemetry query` for `batches`, `series`, `errors`, `routes`, `services`, `exports` and `traces` as trees, with `--follow` to stream arriving local records. `telemetry query routes` with `--shared`, `--deployment` and `--baseline` compares requests, server errors and latency percentiles by host, path and method.

> Retrieve logs from a replaced container and compare latency by route across the release that replaced it.

### [02.6]-[ALERTS]

[Monitoring](design/observability.md#043-continuous_evaluation) uses [collected metrics](#025-collection) and probes public routes from a second machine when available. Defaults cover unreachable routes and PostgreSQL servers, silent machines, expiring certificates, full disks, restart loops and stuck relays. The controller reports dead jobs, drift and late backups. Set `monitoring.rehearsals` to schedule isolated restores and raise an alert when the last success is too old.

Controllers track [missed backup starts](design/observability.md#045-controller_alerts) by source. A newer archive cannot hide a missed run that is still within retention. An incomplete listing postpones the decision.

Declare objectives, change rules and send alerts by severity to a webhook, Slack, PagerDuty or email. `alert list` shows history and delivery outcomes. Use `alert acknowledge` for one occurrence and `alert silence` for a period.

When Slack may have accepted a message before the reply was lost, `alert list` identifies the [unconfirmed part](design/observability.md#046-receivers). A retry warns of possible duplication before resending that part and skips confirmed parts.

Use an outside service to report missed [heartbeats](design/observability.md#044-heartbeats). Monitors on separate machines need a shared store. From the first installed controller on, the heartbeat needs a fresh report from the leader, and removing the last controller ends that. When a monitor did not hear of the removal, restore access and repeat the command.

> Stopping a database sends one alert naming it. Restarting it sends one recovery. The team hears about a missed backup and an outside service reports a lapse in evaluation.

### [02.7]-[QUEUE_OPERATION]

`queue status` takes a queue or stream address. It reports counts, lag and the work and time left on draining workers. Operators can pause or resume leasing, cancel a job, move a stream group's position, resolve a forwarding conflict or direct started jobs to a worker version.

Find [dead letters](design/jobs-and-streams.md#04-retries_and_dead_letters) with `queue dead --key`. Senders and workers in every language validate [payloads](design/jobs-and-streams.md#031-payloads) against declared `message` schemas, and workers record persistent mismatches under cause `invalid`. Use job ID and finish time to replay, discard or release a failure. A receiver accepting its alert releases it. Retention counts from failure. Cleanup keeps unreleased failures and jobs with pending effects. Reconcile a cancelled job's pending effects with the supplier.

> Find a failed payout by order key, read the cause and replay the job with its recorded steps without SQL.

### [02.8]-[SINGLE_EFFECTS]

Rust, TypeScript, Python and .NET workers can commit app writes with a [step or job completion](design/jobs-and-streams.md#05-workflows) in the same PostgreSQL database. `keyRetention` reserves a queue key after the job ends. A named idempotency key stays the same across attempts of one job. The engine distinguishes repeated step names by their parent and occurrence.

External steps (`stepExternal` in TypeScript) record intent before dispatch. After a lost reply the app looks up the step key and any receipt. Only a confirmed absence allows another attempt. The supplier must honor the key or rule out an earlier charge still in progress. A new job gets a new step key, so the app must also track charges by order.

> Stop a worker between charging and recording the result. After recovery, the supplier’s test account shows one charge per order.

### [02.9]-[DELIVERY]

[`delivery pipeline`](design/releases.md#06-delivery) prints a GitHub Actions workflow. Pin a [private installation](#011-installation) by repository, run and version. Give jobs access to the bundle, shared state and private dependencies. Jobs can use GitHub identity for suppliers and [secret stores](#013-secret_sources). The checkout includes Git LFS files.

GitHub shows the plan in the job summary and on the pull request when it identifies one. Set required reviewers on the GitHub environment. With a merge queue, the job `check` plans what the whole group would change. Promotion compares the revision and proposed work again before applying. A [rollback](design/releases.md#05-rollback) holds automatic promotion until `release resume`.

Run `delivery report` or let the scheduled job finish pending GitHub publications without redeploying. After a lost reply, delivery [repeats the lookup](../crates/infrastructure/code-hosts/README.md#02-delivery) before posting a comment, deployment or status again. GitHub can show the first write after that search ends, leaving a duplicate.

[Previews](design/releases.md#061-previews) use the production branch's definition and the pull request's app files and schemas. Requests from the same repository can share a proxy on existing machines. Each gets its own hostname, internal ports, app secret names and either seeded databases or [sanitized copies](design/backup-and-movement.md#076-previews_with_data) from a named environment. Use `preview list` and `preview remove` or let delivery retire closed and expired previews.

> From a fresh GitHub-hosted runner, release a merge without a stored cloud key. The commit shows the result and simultaneous previews respond at their own addresses.

### [02.10]-[HOST_UPKEEP]

[Machine upkeep](design/machines.md#031-upkeep) installs packages, writes files and sets kernel parameters. The [host firewall](design/networks.md#021-host_firewall) combines the routes, private networks and operator ranges of participating environments. It keeps the applying SSH connection open. Include the controller and jump hosts among the operators for later connections.

Set `maintenance` with a time zone and window. The [controller](#022-controller) or `maintain` starts security and Docker updates on one dedicated machine at a time in that environment, after [work has left it](#043-lost_machines) where others have room. An active command or a shared host defers an update. If the window closes during an update, a required reboot waits for the next window. Maintenance restores recorded workloads and [routes](#016-lasting_routes) before advancing.

Updates run in a systemd unit of the host, so they go on without a connection, and the next controller follows the same run. `machine status` names a command that failed. It repeats in the next window, or at once with `maintain` while a window is open. `plan` refuses the managed firewall beside `firewalld` or `ufw`.

> During its window, a machine installs a pending kernel update. Every app answers again and an outside scan finds only the declared ports.

### [02.11]-[ROTATION]

After removing a reader with [`state share`](design/security.md#03-state_keys), use [`rotate`](design/security.md#041-rotation) for a named environment or individual addresses. Without `--apply`, it shows which logins change, which programs restart, what is refused and which runs and backups hold a login. With `--apply`, it records both credentials, issues replacements, moves consumers, waits for running jobs and backups holding a former login without holding the claim, and retires the old credentials. Repeat `--apply` to resume, or withdraw with `--withdraw --apply` before the first former login ends. Replacement PostgreSQL logins inherit the same role, including queue and stream access. Key-value logins, bucket keys and machine SSH keys can overlap. Keys of a [WireGuard network](design/security.md#044-mesh_keys) and of the [certificate account](design/routes.md#022-orders_of_the_engine) rotate with the same command.

Programs with an exclusive port or a writable volume and unscheduled daemons stop before their replacements start, which `--interrupt` allows. Containers with `keepRunning` and server containers stay refused. SeaweedFS and RustFS rotate the keys of their buckets and keep their root login until container replacement. The engine skips shared SSH logins and reports why. An app that takes over in [steps](#044-judged_releases) has to be through first. The logins of [replication and routers](design/security.md#07-not_built) stay as they are. Replace provider-managed logins and revoke certificates with their issuers.

> Replace every credential of a running environment, resume after interruption at any step and retire the former access without losing a request.

## [03]-[DEVELOPMENT]

Developers edit a running backend and work in parallel checkouts. Apps use their usual clients against real services in development, tests and deployment.

### [03.1]-[EDITING]

[`up`](design/development.md#011-edits) watches the working tree, declared schema folders, sealed secret files and files the definition read, including Git-ignored ones, polling unwatched folders every second. Each Node, Python, .NET and Rust app keeps a [development image](design/builds.md#014-development) with its toolchain and dependencies, and Dockerfiles can declare a `develop` stage with synced folders (`sync`). Source edits transfer changed files and delete removed ones without rebuilding the image. Processes compile or restart beside the earlier version and take over once ready, or keep their container and reload with `develop`.

Images rebuild only when dependencies, lockfiles, base images or build declarations change, and on each edit of a Dockerfile without `develop`. Unaffected apps, services and schemas stay untouched. Newer edits cancel superseded builds of the same app while other builds proceed, and let active schema changes and release tasks finish before starting the next revision. Release tasks rerun when declared `inputs` (or any app source when omitted), process, settings, resolved environment or data identities change, or after failure or interruption. Failed compiles and starts leave the earlier version serving. Committed schema changes affect an earlier process serving after a failed edit.

Repeating `up` in the same checkout shares its containers and refreshes ambient shell [settings](design/development.md#041-values) without restarting running sessions. [`exec app:<name>/process:<name> -- <command>`](design/development.md#04-commands) runs a host program or debugger in place of a process container with its settings, `PORT` and peer addresses, and peers reach it at the same address while `up` skips edits to it. The container returns when the command ends. [Session reports](design/development.md#012-reports) show the attempted revision alongside each component's serving revision and active update.

> Edit a Node, Python, .NET or Rust app in `up` without building a new image, and break compilation while the last ready version keeps serving.

### [03.2]-[SESSIONS]

[`up`](design/development.md#01-sessions) starts the backend or selected addresses (`zirbana up app:api`, `app:api/process:web`, containers, daemons or resources) with their dependencies. It streams build, pull and startup progress, followed by app logs, crashes, restarts and exceptions with trace links, and reports readiness and per-checkout URLs through one [session report](design/development.md#012-reports) (`--json`, SDKs, MCP). [`exec`](design/development.md#04-commands) starts the service instances one app needs and leaves Docker alone when a command needs no service, volume or process takeover. Shared dependencies stay up until the last session leaves after the [grace period](design/development.md#02-what_stays). Installed services and session containers keep separate lifetimes.

`up`, `exec`, local `apply`, fixtures and local scheduled tasks start [Docker or the macOS Linux guest](design/development.md#06-docker) on demand and coordinate concurrent starts. [External endpoints](design/definition.md#033-endpoints) bind a request to a server this backend does not run, with its secret source, `owner` and optional `account`. Before `up` signs in to a database endpoint, it checks `account` with the supplier login and refuses a server found in another account. Reports mark the account as unconfirmed when no supplier login confirms it. By default, schemas, extensions, settings, seeds and release tasks of a remote database stay untouched. Under `schema: 'reconcile'`, `up`, `plan` and `apply` list each statement and bring the declared schema, extensions and settings there with the login of the endpoint. That server has to run PostgreSQL 19.

[Session telemetry](design/observability.md#022-sessions) receives OTLP signals and container output without a declaration, groups traces, logs, metrics and exceptions by checkout, session, process and container, reads traces as trees (`telemetry query`) and streams arriving local records with `--follow` or `telemetry serve`.

> Start a selected app in `up`, see what it waits for and follow a failed request to the exception in its local trace.

### [03.3]-[CHECKOUTS]

[Checkouts](design/development.md#03-checkouts) keep separate data, grants and Docker state per canonical folder and backend name. Each starts empty with the declared schema and seeds by default. [`up`](design/development.md#01-sessions) gives each listening process and local container a stable per-checkout URL (`http://<name>.<checkout>.localhost:<port>`) and loopback port independent of its declared port, reusing recorded ports across sessions to serve parallel checkouts together in one browser.

[`copy`](design/backup-and-movement.md#07-copies) initializes a checkout from another checkout (`zirbana copy ../main`) or from an environment's newest [sanitized archives](design/backup-and-movement.md#073-sanitized_archives) (`zirbana copy production`). It copies PostgreSQL, key-value and bucket data, and declared volumes with `--resource`. Existing checkout data changes only with `--replace`, and `--expire` schedules removal of copied data. During a checkout copy, the engine pauses app containers, declared containers, daemons, scheduled work and message relays in the source checkout for a common cutoff, and reports the wait, the first and last snapshot times and any host processes that stayed connected.

Resources declare copy exclusions (`omit`) and SQL sanitizers (`sanitize`), and environments produce [sanitized archives](design/backup-and-movement.md#073-sanitized_archives) on request (`backup create --sanitized`) or on a schedule under their own store prefix and retention (`backup remove --sanitized`). Hosted PostgreSQL is sanitized on a temporary copy at its supplier, on request without a machine in the environment and on a schedule by a [controller](#022-controller). [Previews](design/backup-and-movement.md#076-previews_with_data) can start from an environment's newest sanitized archives with `data` in the preview policy. At Neon, previews and checkouts start from a [branch](design/backup-and-movement.md#077-branches) that loads no rows. With `data`, a preview template with PostgreSQL at another supplier is refused. Copies issue fresh grants, fork copied job schemas to omit unfinished jobs, dead letters, signals, outbox rows and pending effects, and keep copied schedules off until `--schedules` (or `schedules: true` on a preview). The engine publishes only complete copies, recovers interrupted copies on the next `copy`, `up` or `exec`, and records origin, cutoff and expiry.

Open:
- Show in a run how `copy` orders a branch at Neon, and how a controller sanitizes hosted PostgreSQL on its schedule

> Serve the original and copied checkouts together in one browser, edit the copy without changing the original and repeat no payments between them.

### [03.4]-[FIXTURES]

[Fixtures](design/development.md#05-fixtures) run through the shared session process, start [Docker or the macOS Linux guest](design/development.md#06-docker) on demand, share compatible servers across parallel test processes and reclaim leases when a scope or test process ends or dies. Fixture container names scope to each engine home to avoid collisions across homes on one Docker daemon.

TypeScript (`fixture` in `zirbana/testing`), Python (`fixture` in `zirbana.testing`), .NET (`FixtureAsync` in `Zirbana.Engine`) and Rust (`fixture` in `zirbana-fixtures`) lease PostgreSQL databases (with declared schema, roles and extensions), queues, streams, buckets, caches, key-value stores and running apps with their dependencies and local addresses by generated resource key (`fixtures.db`, `fixtures.app`, `Resources.Db`, `Resources.App`, `resources::DB`, `resources::APP`), and return app connection `variables` alongside typed connections. Durable `own` fixture servers (`instance: 'own'`, `instance="own"`, `OwnFixtureAsync`, `own()`) and leased app processes expose `stop`, `crash` and `start` in every language while preserving addresses and logins.

> Run parallel test processes that share servers, see only their own messages, files and keys and leave no leases or data behind.

### [03.5]-[LANGUAGES]

TypeScript (`backend.ts`), Python (`backend.py`), C# (`backend.cs`) and Rust (`backend.rs`) evaluate [definitions](design/definition.md#01-evaluation) with source positions. TypeScript and Python report [files and folders read](design/definition.md#012-reads), C# reports builder files and Rust reports none. `up` watches their edits, [`init`](design/development.md#031-initialization) writes a starter in the language shared by discovered projects or `--language`, and [`delivery pipeline`](design/releases.md#06-delivery) installs the runtime and evaluator for the definition's language. CLI (`--definition`), MCP and TypeScript, Python and .NET SDKs accept a [compiled JSON definition](design/definition.md#011-compiled_definitions). Rust compiles documents directly.

[Generated readers](design/definition.md#06-app_access) serve TypeScript, JavaScript, Python, C# and Rust. Libraries import shared connection types from `zirbana/connections`, `zirbana.connections`, `Zirbana` or `zirbana-resources` without evaluating a backend or importing an app. `zirbana generate` writes declared queue and stream [message types](SHAPE.md#031-jobs) into a credential-free file in every language (including Rust, JavaScript annotations and browser code) with `$ref`, `$defs` and `additionalProperties`. Senders and workers in every language validate [payloads](design/jobs-and-streams.md#031-payloads) against the declared `message` schema on send and receipt. `message` takes schemas as `schemars`, Pydantic, Zod and .NET write them. The C# SDK keeps a word or case of a newer engine it does not know, and reads dead letters of any depth.

[Named SQL queries](design/postgresql.md#07-named_queries) generate typed functions for Postgres.js, Psycopg, Npgsql and `sqlx`, preserving arrays, domains, enumerations, ranges, precision and per-column nullability. Composite and most extension types return as text in Node, Python and C#, and require a cast to `text` in Rust. One `generate` run reports every invalid query, ambiguous column and conflicting row or file name together before modifying generated files.

> Define, deploy and test a typed queue in C# alone, and pass its connection to a shared library without importing the app.

### [03.6]-[OUTPUTS_AND_REFERENCES]

Definitions share one [expression model](design/definition.md#041-program_values) (`output`, `secret`, `localValue`, `join`, `json`, `toml`, `base64`, literals) across settings, variables, files and build inputs. Producers expose per-kind outputs, visibility propagates through joins and documents, and environments declare cross-backend [`grant`](design/definition.md#034-grants), `granted` overrides and [`after`](design/definition.md#042-start_order) start ordering. Binding generators emit resource handles with typed field selectors (`db.poolUrl`, `api.resource(db).poolUrl`), and the state library seals individual values to their own readers alongside blobs. Build arguments accept public expressions while private values and joins with private parts stay in Dockerfile secret mounts, including binary bytes from `base64`.

`plan` lists each program's resolved settings, variables and files with their type, suppliers and state (`known`, `private`, `pending`, `null`, `failed`, `varies`), omits `null` variables and files, shows whether granted values are supplied and names what each change waits for (`needs`) across plans, runs and reports. Local and deployment steps order by `after` and by the value, readiness or lifetime each consumer needs.

Environments lend databases, caches, key-value stores and buckets, the public URL of a process or container and the address of a machine to other backends at a reviewed revision through a shared `exchange` store without exposing producer state. A database can stand on a machine or at a supplier. Each consumer of a server receives its own [service login](design/security.md#051-other_backends) and a [path to it](design/networks.md#041-other_backends). `poolUrl` of a consumer leads to the PgBouncer beside a server on a machine, or to a pool where the supplier has one. Expressions can read a [single field](design/definition.md#034-grants) without a request. No lent value waits for a program, so backends can use objects of each other without a circle.

Producers track consumers across interrupted updates and retained releases and keep the object, path and logins live until the last consumer lets go. [Controllers](#022-controller) on both sides issue logins and start waiting apps, and `rotate` replaces the logins of consumers. `grant list` shows who uses what, and `grant revoke` ends the access of one consumer at once.

> Import a database connection from another backend without reading the producer's state while the producer keeps that database until the last consumer lets go.

### [03.7]-[PROGRAM_FILES]

Apps, processes, release, scheduled and on-demand tasks, containers and host daemons declare [`files`](design/processes.md#012-files) using the same value expressions as `env`, with optional `owner`, octal `mode` (`0600` default for private contents, `0644` for public) and `change` (`restart`, `reload` or `none`). Plans name each file source, which files changed and other readers of a shared host file, and keep private contents out of plans, reports, images and build inputs. `exec` runs on the host without container files and skips dependencies needed by files alone.

Containers and daemons start with their files in place. When contents change with `change: 'reload'` or `'none'`, the engine replaces container and host daemon files atomically without rebuilding images and reloads readers by signal or command (`keep.reload`), or by systemd `notify`. Failed reloads or readiness probes restore former contents.

Host daemons share file paths when contents, mode and owner match, and the service manager tracks shared-host file ownership and deletes managed files when the last consumer leaves. Servers with private certificate authorities deliver their CA file to connected apps, containers and daemons at a managed path exposed as `authority`. Certificate changes restart readers, and plans refuse declared files at that path.

> Renew a certificate for a running daemon without a partial read, a new image or a copy left on the host after removal.

## [04]-[MANY_MACHINES]

Teams run an environment across machines, suppliers and Kubernetes clusters, serve through the loss of a host and return a database to an earlier instant. Shop gains capacity for peaks and a recoverable inventory database. Marketplace can drain live sessions during releases. Ledger gains point-in-time recovery. Each still needs the customer or partner operations in [phase 05](#05-customers_and_partners).

### [04.1]-[PRIVATE_PATHS]

Machines at different suppliers join one [mesh](design/networks.md#042-meshes): WireGuard without an account, Tailscale or NetBird. A complete `apply` enrolls every declared machine and ends the membership of one that left. The engine takes the [first way that answers](design/networks.md#04-private_paths) from each program to its server, encrypted ones first. Where no mesh encrypts, servers answer with TLS and a certificate of the environment. Plans list each way with its network and whether it is encrypted, and name what crosses an open network.

Processes and their callers can run on different machines. A caller dials a proxy on its own machine, whose address stays while the process is released, moves or gets another number of copies. The proxy takes HTTP, gRPC and WebSocket. [Private routes](design/routes.md#013-private_routes) answer over HTTPS inside the networks of the environment. Apps that request a process with an OpenAPI document or `.proto` files get a [typed client](design/definition.md#063-typed_clients) in TypeScript, JavaScript, Python, C# and Rust.

When a mesh or its range changes, machines have an address in both until every program uses the new one. Data services and their programs restart for that.

> Apps reach a worker and database at another supplier over encrypted connections, and a removed host reaches neither.

### [04.2]-[ENTRANCES]

Name more than one machine in `ingress`, and [each](design/routes.md#012-several_entrances) leads to every copy of every routed process. `apply` changes the routes of all entrances in one step. A [gateway](design/routes.md#011-gateways) of a Kubernetes cluster can answer beside them. With a [controller](#022-controller), an entrance that is lost or stops serving [leaves](design/routes.md#061-withdrawal) DNS and tunnels, and comes back once it has its certificates and routes. `machine status` shows what a withdrawal waits for, with the answers of each name server and the open connections.

Before a name is published, the engine orders its [certificate over DNS](design/routes.md#021-proofs) for wildcards, environments with more than one entrance and private routes in a zone at a provider. For the domain of a customer, `plan` names the records its owner adds. The controller renews these certificates at every entrance that answers. Traefik takes the address and scheme of a visitor from tunnels and the proxies in `trustedProxies` alone.

To move a zone, declare it at [another supplier](design/routes.md#031-other_suppliers). Both copies answer until resolvers have forgotten the former delegation. When the environment does not declare the parent zone, `apply` names the servers to enter at the registrar.

Replacing the proxy of the only entrance [interrupts visitors](design/routes.md#07-not_built).

Open:
- Show a whole zone move in a run. Tests cover the library and a name that leaves during the move

> Requests continue at a surviving entrance, and a certificate renews while its peer is down.

### [04.3]-[LOST_MACHINES]

SSH that fails proves no [loss](design/machines.md#07-loss). The supplier, most controllers or a person confirms it. For a verdict without a supplier, install [controllers](#022-controller) on 3 machines. Visitors and copies then leave the machine, and no successor of a writer starts before the former one is proven off. The controller starts the server again or orders another under its name, and gives it the active release before it takes requests.

`machine drain`, a new size, host updates and a planned [`machine replace`](design/machines.md#071-replacement) take one machine at a time, once its work has moved where others have room. A planned replacement of a machine without local data orders the new server first.

Recovery waits for a person where a new server would lose data, where cutting the power would erase it and where a server belongs to somebody else or serves another environment. `machine replace --apply` then reserves the archives and orders the server, `--abandon` gives up single volumes and `backup restore --apply` returns the data. `machine status` shows the state of each machine and what it waits for.

Open:
- List only what changed in the plan after a machine returned. Steps that need a second machine, as for a shared mount, show as changed and run again

> Unattended environments with spare capacity keep serving after one host loses power and restore their declared capacity without a second writer.

### [04.4]-[JUDGED_RELEASES]

Environments state how a version [takes over](design/releases.md#012-rollouts): the parts of copies and visitors it gets, how long each step serves, and limits on errors, latency and restarts against the former version. A breach brings the former version back without a person. Inconclusive readings hold the step until a person passes it with `release continue` or returns with `release abort`. Plans name ports, GPUs and volumes that both versions cannot hold at once, and schema changes that keep the former version from returning. `release status` shows the release each app and host runs.

Copies that leave keep open connections for [`keep.drain`](design/processes.md#032-leaving_copies). Workers of a former version stay until the jobs that they alone can run are done. A client that [connects again](design/processes.md#033-live_clients) is a new request to the app, and its stream cursor leads to the next record or to a gap.

[`promote`](design/releases.md#021-promotion) releases in one environment the images another one tested, with its own settings, routes and approval. `delivery pipeline --from staging` [does so](design/releases.md#064-staging_before_production) for each push.

Programs without a probe or port are [ready](design/processes.md#02-readiness) after 5 seconds. If one ends sooner, the former version goes on serving.

Open:
- Return a [rollback](design/releases.md#08-not_built) to the images that ran where a tag moved since. Declare prebuilt images by digest until then
- Notice in `delivery pipeline --from staging` an app of `staging` from another commit. Production gets that version too

> Batches above their error limit roll back while an existing WebSocket stays open for its declared drain time.

### [04.5]-[SCHEMA_UNDER_LOAD]

`structure.renames` maps former names to [new ones](design/postgresql.md#037-renames), and both work until the last release with the former name has left. `up` and `down` also change the type or unit of a column. [Backfills](design/postgresql.md#038-backfills) fill it beside concurrent writes and go on at their last position after an interruption. Primary keys, identities, types and sequences wait for the last release that uses the former name.

Each plan [rehearses](design/postgresql.md#032-plan) a change on a copy without rows and names locks, scans, rewrites and disk space by object. No query waits longer than `lockTimeout` behind a change of definitions. Each [loss](design/postgresql.md#034-losses) needs an approval of its own. [Partitions](design/postgresql.md#036-partitions) are created ahead and retired after `keep`, and [maintenance](design/postgresql.md#051-maintenance) gives unused space back in the declared window.

[Rollback](design/postgresql.md#035-order_and_failure) passes while the database has everything the returning release uses, so additions do not block it.

> Both releases use a large table through a column rename and backfill under load within the stated lock budget.

### [04.6]-[DATABASE_CONTINUITY]

With [`continuous`](design/backup-and-movement.md#021-continuous_archives), PostgreSQL servers on your machines archive every change. `backup restore --at` returns [one database or the whole server](design/backup-and-movement.md#051-databases) to a chosen instant, and `backup list` shows the instants in reach. An alert opens when the latest one falls behind the stated objective.

[`standbys`](design/postgresql.md#044-standbys) repeat a server on machines of their own. `synchronous` lets commits wait for standbys outside the failure domain of the writer. The controller [replaces a writer](design/postgresql.md#045-failover) that is lost or fails, once the former one is proven to write no more. `database status` shows what a failover lost, and the commits and messages that the former writer alone has. Standbys answer reads within `maxStaleness`, and the [SDKs](../sdks/typescript/zirbana/README.md#011-reads_after_writes) wait there for a write of their own or read at the writer.

Apps on machines keep their URLs through a failover. Major upgrades and changes of supplier use [data moves](#063-moves).

Open:
- Keep apps in a cluster and of other backends running through a failover. They [restart](design/postgresql.md#08-not_built) with a new address

> Teams recover to the minute before a table drop, replace a failed writer and account for acknowledged writes under their replication policy.

### [04.7]-[QUEUES_ACROSS_MACHINES]

Senders and receivers of a queue can use databases on [different machines](design/jobs-and-streams.md#023-between_machines) or at a [supplier](design/postgresql.md#063-queues_and_streams). A relay beside the sender delivers over a private path, with retries of its own for each destination. Orders commit while the machines are apart and wait in the outbox. Messages keep their identity through a lost reply, and senders keep them for as long as a receiver on your machines can be restored.

When a definition names another receiver, database or server, `apply` [moves](design/jobs-and-streams.md#081-moves) the queue or stream with its jobs, delays, schedules, workflow steps, receipts and positions. The plan shows what a shorter retention would delete and refuses a move with an obstacle. `queue forget` gives up a database that is gone.

Open:
- Keep messages while a receiver at a supplier can be restored. Senders keep them for the queue's `keep`, and a restore names missing ones
- Rotate the [login of a relay](design/jobs-and-streams.md#10-not_built) at a supplier
- Deliver what an outbox at a supplier still owes after an app that ran in a cluster alone withdrew the queue

> Shop and mail databases reconnect after an hour, every committed order reaches mail and [one send intent](#028-single_effects) survives redelivery.

### [04.8]-[BUILD_CAPACITY]

`builds` names [where images are built](design/builds.md#03-build): the computer that deploys, a machine apart from the workloads, a BuildKit server or a server that is ordered for the build and given back. Builders share finished steps through a registry in `cache`, so an empty runner runs only the steps whose inputs changed. Plans show for each app whether its image is found, built, sent between machines or [copied from another registry](#044-judged_releases), and the digest of each outside input. Without `builds`, images are built on the machines that run the app.

[`images`](design/builds.md#041-retention) shows which release, rollback, open job, saved plan or archive needs an image, and with `--apply` removes the others with their captures and attestations. Nothing removes images without a person. In an environment with backups, its registry keeps a copy of the images of PostgreSQL, Valkey and Redis servers, so an archive loads and a server starts on another machine while their publisher is out of reach.

Open:
- Build on an ordered server from a saved or approved plan where the environment has a [mesh](design/builds.md#05-not_built) and no controller
- Hold an ordered server from its order to the build behind a mesh. Beside another deployment, one can order twice or lose its server
- Show a build at peak load. The run that shows the outcome has 5 visitors a second

> Clean runners release at peak load without using a serving host and reuse unchanged layers.

### [04.9]-[SCALING]

`autoscale` gives a process a [range of copies](design/machines.md#061-scaling) and targets for CPU, memory, requests or queue age. Workers can rest at zero until a job waits. The leading [controller](#022-controller) sets the count, also during a release, which divides it between its versions. From a `machinePool` it orders servers within a count, the quota of the account and a `spend`, and returns them once nothing has needed them for a while. Copies drain before they or their server leave.

`controller status` and the alert `demand-unmet` name the copies without a place and what is in the way, such as a missing price. [Objectives](design/observability.md#043-continuous_evaluation) can count the errors and latency of visitors' requests. Without a controller, counts stay as they are.

> Tenfold peaks add copies and a machine, the extra capacity retires afterwards and the shop stays within its error, latency and cost limits.

### [04.10]-[CLUSTERS]

Placement rules move an app to a [Kubernetes cluster](design/clusters.md) your team runs, or to one of K3s that the engine installs on your machines, and back. Routes and callers follow in one step, and the database keeps its address. Release tasks run where their version starts, and a move alone repeats none. If a copy never gets ready, the former version serves on. Plans ask the cluster about each version, name [what it handles in another way](design/clusters.md#05-guarantees) and leave the objects of others as they are. Daemons and self-hosted databases, caches and buckets stay on machines.

`apply` installs K3s, upgrades it and replaces its [members](design/clusters.md#021-members) one at a time while the others keep the quorum. `cluster recover` returns a cluster to a [snapshot](design/clusters.md#071-k3s_snapshots) with the token of its time, and `backup restore` returns its volumes.

Files do not move with an app. Take them through an [archive](design/clusters.md#03-at_an_apply), while the app is away.

Open:
- Run processes [on a schedule or by hand](design/clusters.md#08-not_built) in a cluster

> [Releases](#044-judged_releases) move an app into a cluster and back without changing its requests or removing a neighboring workload.

### [04.11]-[SHARED_FILES]

[`sharedFilesystem`](design/machines.md#054-shared_filesystems) gives programs on different machines the same files: from a disk of the environment over NFS, another NFS server, Amazon EFS, Filestore or Azure Files. Programs on every machine can write to a volume there, or read published versions. `volume publish` adds a version and `volume select` returns to a former one. Programs change one copy after the other, and none reads half a version. Versions expire after `keep` once nothing reads them.

Each machine mounts and leaves a filesystem by itself. The data stays until `destroy --delete` names it and no machine has it mounted. Backups hold the files of one moment, for which writers on every machine stand still for at most a minute. `volume move` takes all versions to another shared filesystem before their readers change. Plans show prices and name the machines whose files nothing encrypts.

Open:
- Move a volume for one machine by itself when its machine is [drained or lost](design/machines.md#10-not_built). It waits for an `apply`

> Workers on different hosts read one dataset revision, and replacing either host leaves the other mounted.

## [05]-[CUSTOMERS_AND_PARTNERS]

Shop can settle payments against inventory holds. Marketplace ties payouts to seller orders. Mobile backend accepts uploads, limits abuse and sends push notifications. Developer platform issues keys, signs events, shares workers and bills by use.

### [05.1]-[BROWSER_FILES]

Apps of one backend that share a named SeaweedFS or RustFS bucket receive the same key, while [another backend](#036-outputs_and_references) gets a login of its own. A [route](#042-entrances) cannot target a bucket, so files pass through an app. Deployment exposes a service address and can restore current objects. The storage library exposes versioning and an S3 client for signing.

- Give a bucket proxy its own key. Publish a stable [URL](#012-program_values) through an [entrance](#042-entrances) with the signed host and path
- Give each consumer a revocable grant. Sign downloads and multipart uploads by object, operation and expiry. Plan outstanding grants through a move
- Record upload identity and completed parts so a client can resume. Reclaim abandoned uploads after their deadline
- Declare version retention and keep an independent copy of each object. Report which versions and holds [recovery](#017-recovery) can restore

Done when a phone resumes a direct upload after disconnecting, the download link expires on time and withdrawing one app leaves the others working.

### [05.2]-[INCOMING_EVENTS]

Apps can enqueue work in their own transaction. The PostgreSQL inbox can distinguish a repeated message from conflicting content.

- Verify the supplier's signature over the original bytes at a declared route
- Record the event by account, mode and supplier ID before acknowledging it
- Give each subscriber a queue, retry history and position. Deduplicate delivery per subscriber
- Distinguish distinct events about [one action](#028-single_effects)
- Replay retained events and backfill missed ones under their original identities. Report gaps beyond supplier retention
- Use the same receiver locally with replayable test events

Done when a shop offline for an hour catches up on payments, applies each transition once and reports conflicting deliveries.

### [05.3]-[OUTGOING_EVENTS]

Alert webhooks use the monitoring library's retry support. Customers need their own subscriptions, signatures and delivery history.

- Register endpoints and filters per customer. Restrict delivery to public HTTPS
- Give each subscription a [retry budget](#027-queue_operation)
- Sign each attempt with its timestamp in Standard Webhooks format. Keep one event ID across attempts and overlap keys during rotation
- Let customers inspect, suspend and resume deliveries and replay retained events under the same identity

Done when a customer's endpoint returns after a day, verifies deliveries with a standard library and can recognize repeats by ID.

### [05.4]-[MESSAGES]

- Commit send intent with app data and keep one [receipt](#028-single_effects) across attempts. Capture local sends for replay by default
- Deliver mail through a selected sender. Manage domain records, consume bounces and preserve suppression history through a supplier change
- Deliver native push through APNs and FCM. Reconcile provider responses and retire expired subscriptions

Done when the same call captures mail locally and delivers in production, a permanent bounce prevents the next send and expired push tokens retire.

### [05.5]-[PAYMENTS_AND_METERING]

[External job steps](#028-single_effects) can reconcile a supplier operation under a stable key. Payment recovery also needs the order, inventory hold and supplier's record of the transfer.

- Commit holds, charge and payout intents with app data
- Reconcile lost replies and delayed [events](#052-incoming_events) before retrying or releasing stock
- Keep uncertain charges and payouts pending until the supplier or operator establishes the outcome. Retry notifications independently
- Preserve order, charge and payout identities through partial refunds, reversals and disputes. Capture local operations or select test accounts
- Declare products, prices, usage units and aggregation rules. Retain prices in use by existing contracts
- Record usage by customer, meter, period and event. [Schedule](#024-scheduled_commands) deduplicated submission and reconcile finalized invoices

Done when a crash after payment acceptance leaves one charge, one stock deduction and one receipt, a seller receives one payout and a month's use matches its invoice.

### [05.6]-[IDENTITY]

`identity()` generates connection readers and accepts an [external endpoint](design/definition.md#033-endpoints). Without one, placement names Zitadel and deployment holds back apps that need it.

- Run Zitadel with its own database, key, [route](#042-entrances), [sender](#054-messages) and [recovery](#017-recovery) for users and grants
- Offer hosted identity and a local test directory through the same issuer, audience and client [values](#012-program_values)
- Give each app and environment its own client. Derive web redirects from routes. Support native callbacks, passkeys and machine clients
- Retain compatible authorization rules while a rollback can reach an earlier release
- Connect organization directories through SSO and SCIM. Bind issuer and subject to the organization
- Propagate deactivation to active sessions

Done when a customer connects its own directory and someone removed there loses access within the declared time.

### [05.7]-[ACCESS_RULES]

Routes match host and path. Ledger needs partner mTLS. Developer platform needs customer keys and mobile backend needs limits on public requests.

- Issue, expire and revoke customer keys. Verify them at the entrance and pass the authenticated owner to the app
- Share counters across [entrances](#042-entrances) by customer, key or address
- Define outage behavior per route. Apply abuse rules and temporary bans
- Issue partner certificates from a private authority. Require them on selected routes and report the time revocation takes effect at each entrance

Done when all entrances refuse a revoked key on time, a customer's burst leaves others within their limits and a partner needs a valid certificate to reach the app.

### [05.8]-[FAIR_WORK]

PostgreSQL queues lease due jobs. Streams order records by key.

- Choose eligible customers before applying job priority. Enforce concurrency and rate limits per customer across workers
- Give batches a result for each job. Keep ordering within a key through retries and preserve the deadline across attempts and worker replacements

Done when a customer behind a million jobs from another customer gets the next available share of the workers.

### [05.9]-[OPERATOR_ACCESS]

State credentials allow changes to an environment. `connect` opens an app database with the app's login. The PostgreSQL library can reconcile additional logins.

- Give [directory](#056-identity) users and groups view, deploy or administration rights per environment through the [controller](#022-controller)
- Issue temporary database and shell access. Record actor, start, end and outcome for sessions, releases and secret reads
- Accept audit events committed with app data. Export both histories under retention locks that survive removal of the app

Done when an auditor can identify who had production database access last month, who used it and when each session ended.

## [06]-[SUPPLIER_CHOICE]

Teams choose accounts and suppliers independently for each service. They can adopt existing resources, move data within the same app contract and attribute charges to the apps that incur them.

### [06.1]-[HOSTED_POSTGRES]

Deployment orders [plain PostgreSQL](design/postgresql.md#06-hosted_servers) at RDS, Cloud SQL, Azure, DigitalOcean and Neon, verifies server identity against the supplier's authority or public roots and [admits the machines](design/postgresql.md#061-admission) that use it. From PostgreSQL 19 on, databases there hold [queues and streams](design/postgresql.md#063-queues_and_streams). At RDS and Neon, plans check requested extensions before purchase. On new servers elsewhere they refuse them, and everywhere they refuse declared schemas. PostgreSQL that somebody else runs takes a declared schema as an [endpoint](#032-sessions). Rust libraries accept private networks, disk sizes and standby counts.

- Resolve PostgreSQL 19+ support, credentials, settings and extensions per offer before ordering. Report unavailable or unknown capabilities
- Apply declared [schemas](design/postgresql.md#08-not_built), as the library can. Compare them under the server's collation, settings and extensions
- Expose [private paths](#041-private_paths), node and disk choices. Reconcile RDS security groups for consumers
- Take administrator credentials for `existing` and `adopt` at Cloud SQL and Azure
- [Rotate](#0211-rotation) the administrator passwords that DigitalOcean, Neon and RDS draw
- Provide a pool at RDS, Cloud SQL and Azure, where `poolUrl` reaches the server itself
- Show recovery cost, retention and recoverable range before restore. Restore deleted servers from retained supplier copies where available
- Keep the former server's identity and charges visible after restore. Let `destroy --delete` retire it explicitly

Done when the same app runs on each eligible offer in a team's account, only declared clients can connect and a restore preserves app access.

### [06.2]-[HOSTED_STORES]

S3, R2, Spaces and B2 buckets can be managed through the object storage library. Definitions accept S3, R2 and Spaces. Deployment withholds their consumers. The managed database library can order and restore DigitalOcean Valkey.

- Plan, adopt, change and retire hosted buckets by recorded identity. Scope names to each environment and grants to each consumer
- Plan [bucket locks](design/object-storage.md#03-not_built), expiry and versioning together. Refuse replacement of a locked visible key
- Offer hosted `cache()` and `kv()`. Isolate requests by server where a supplier cannot restrict keys and channels or separate eviction policies
- Plan refill load for disposable caches. For durable keys, state which writes survive a crash and which survive host loss
- Stop the former key-value writer before promotion. Report possible loss from replica progress and restore keys with their original expiration times

Done when an app moves uploads to R2 in one environment with access to its bucket alone, and a restored Valkey key expires at its original deadline.

### [06.3]-[MOVES]

Deployment [refuses moves](design/backup-and-movement.md#06-moves) that strand data on another instance, machine or supplier. [Queues and streams](#047-queues_across_machines), [DNS zones](#042-entrances) and [published versions](#0411-shared_files) of a volume already move. Library transfers can copy other data but leave subsequent writes behind.

- Record source and target identities, expected pause and last reversible step. Prepare, copy and follow changes, or pause writes for the full copy
- Fence writers, compare the final state and switch access. Resume each stage after interruption. Retain the source through the recovery window
- Use physical copies and WAL for compatible PostgreSQL servers. Plan a major upgrade on a separate copy or follow rows by logical replication
- For logical replication, transfer schema, roles, large objects and unlogged data separately. Reconcile [queue state](#047-queues_across_machines)
- After fencing, use PostgreSQL 19's `REFRESH SEQUENCES` where supported. Wait for all sequences and rows to synchronize before allowing writes
- Preserve absolute key expirations when transferring durable key-value data
- Move volumes that programs write to between filesystems, disks and Docker storage. Stop writers from the last copy to the switch
- Fence old bucket keys and signed URLs. Finish or abort multipart uploads
- Map versions, metadata, delete markers and holds by object. Compare bytes by checksum. Refuse lost history or shorter holds
- Once the target accepts writes, transfer those writes back before returning to the source

Live PostgreSQL moves build on the archived log and the failover of [database continuity](#046-database_continuity).

Done when a database under load moves to a hosted server and back within the planned pauses and both copies agree at each switch.

### [06.4]-[EXISTING_ACCOUNTS]

[`inventory`](design/providers.md#031-inventory) lists visible objects, matching declarations and unread scopes. `existing` leaves management with the owner. `adopt` takes it over. Rust callers can implement `Supplier` for other account types.

- Bind named accounts to supplier identities independently of login sources. Keep object identity through credential rotation and declaration renames
- Discover objects by account and location before a definition exists. Draft declarations from selected identities, parents and dependencies
- Name unread or write-only inputs and unsupported fields before adoption. Show any proposed changes alongside retained settings
- Retain unmanaged fields and neighbors. Give native supplier extensions the same plan, observation, recovery, drift and removal operations
- Count targeted AWS capacity reservations. Plans count [quotas](design/machines.md#021-quotas) and the reservations open to every matching server

Done when importing the machines, network and DNS zone of an existing account yields a plan that leaves them unchanged.

### [06.5]-[SPEND]

Plans quote compute, disks and databases and identify unpriced resources. `cost` quotes machines, disks, snapshots, images, reserved addresses, shared filesystems and hosted PostgreSQL and reads account bills. `spend` limits what a [machine pool](#049-scaling) costs.

- Price addresses, snapshots and images in plans alongside buckets, DNS, disk performance and traffic, and show post-retirement charges
- Assign bill lines to apps, environments and recorded objects. Report shared and unassigned charges separately
- Forecast spend across changed and unchanged resources. [Alert](#026-alerts) before the budget limit and report missing rates
- Attribute charges to [usage receipts](#055-payments_and_metering) for a rendition or model response

Done when a month's app charges plus the named remainder equal the account bill and a budget alert precedes the limit.

### [06.6]-[EMBEDDED_SQL]

SQLite runs inside the app. Give an existing SQLite program a [typed file path](#035-languages) on a [volume](#015-storage) in deployment, `exec` and fixtures.

- Place writers on one host with compatible filesystem locking. Give each isolated fixture its own file
- Capture a consistent database through SQLite's backup API or `VACUUM INTO`. Stop writers before replacing or moving it
- Restore to a fresh path with the correct ownership, apart from earlier journals and write-ahead logs. Reopen the app against the restored file

Done when a file-backed app can move hosts with its committed data and a fixture can change a copy independently.

### [06.7]-[STATE_AND_ARCHIVES]

Teams create [state and archive stores](design/definition.md#05-stores) before deployment. Shared state requires conditional writes. Selecting an empty store can repeat orders.

`state move` transfers controller, monitoring and workload records, run sources, events and results, then retained releases and the environment record. Runs reopen with current state settings. The saved plan's definition fingerprint excludes the state store and its credential sources. Archives in a [store the environment left](design/backup-and-movement.md#033-former_stores) stay within reach of `backup list`, `backup restore` and `backup prune`.

- Plan creation or adoption of these stores independently of the environment that uses them. Keep their ownership records available during recovery
- Show location, retention, cost and access changes for each store before moving it. Keep source archives until all referenced content is available
- Switch writers once all partitions, retained checkouts and [exported revisions](#036-outputs_and_references) are available together
- Record a single cutover tying both stores to the same environment
- Require the cutover and matching reviewed inputs and remaining work before resuming a moved run

Done when a [controller](#022-controller) can resume an interrupted change after a store move without ordering a second machine or losing access to a restore point.

## [07]-[DATA_AND_COMPUTE]

Analytics ingests events and publishes consistent exports. AI product adds vector search, GPU hosts, isolated execution and model routing. Media pipeline connects [uploads](#051-browser_files), GPU workers, signed playback and [cost per rendition](#065-spend).

### [07.1]-[SHARED_STREAMS]

`stream()` keeps history and group positions in PostgreSQL for its declaring app. A consumer group behind retention skips the gap and increments a loss count. [Live readers](design/jobs-and-streams.md#072-live_reading) without a group receive the gap and continue from a cursor.

- Share named streams across apps with separate publish and subscribe grants. Give each reader filters, capacity and a start time or position
- Restore pending deliveries and acknowledgements with the reader's position. Resume by stream generation, partition and position
- Report the first missing and first available position to a group as a typed gap. Offer stop, continue or rebuild. Report unread sources separately
- Start a table feed from a consistent snapshot and matching WAL position. Follow changes in commit order
- Advance a feed or acknowledge a remote delivery only after the consumer commits the work or queues it durably. Reuse event identity on retry
- Bound retained WAL, [observe lag](#025-collection) and rebuild from a new snapshot after slot loss
- For higher volumes, connect JetStream or Kafka through the [transactional outbox](#047-queues_across_machines)
- Plan native ordering and replay limits

Done when one reader can identify its lost span, others miss nothing and a new index follows committed changes from a complete table snapshot.

### [07.2]-[COLUMNAR_STORE]

Apps can run a ClickHouse image as a container. Give a declared ClickHouse request a database, native endpoint and login per app.

- Reconcile declarative schema, backfills and retention on team-run or hosted ClickHouse. Plan shards independently of replicas
- Record [source ranges](#071-shared_streams) before ingestion. Confirm durable rows and dependent rollups before acknowledging a range
- Resolve retries by range and generation. Beyond the deduplication window, replay only after establishing that the original batch is absent
- Retain [storage](#015-storage) and backup dependencies for each shard. Restore to a known cutoff before resuming input
- Publish a Parquet export after every file is available. Include schema, source identity, per-shard cutoffs and file checksums in its manifest

Done when interrupted ingestion resumes without double counting and a repeatable export matches the source at the recorded cutoffs.

### [07.3]-[SEARCH_INDEXES]

PostgreSQL images include pgvector, VectorChord and `pg_textsearch`. Apps maintain their own indexes.

- Declare sources, filters, ranking and vector dimensions. Offer Qdrant and Meilisearch with per-app keys for workloads that need their native queries
- Name incompatible query or ranking changes before switching
- Build external indexes from a snapshot and follow [changes](#071-shared_streams), including deletes
- Record position per version. Catch up a replacement to the same source cutoff, confirm the switch and keep the predecessor through rollback

Done when an index with new dimensions takes over while queries continue and a deleted row appears in neither version.

### [07.4]-[GPU_HOSTS]

Placement counts GPUs and Docker assigns fixed NVIDIA devices. A GPU request alone installs no drivers.

- Resolve card model, memory, partitions and runtime requirements before purchase. Install the driver and toolkit on eligible hosts
- Stage model files by digest on a [volume](#015-storage) before readiness. Share compatible versions and retain them through replacement and rollback

Done when a newly provisioned host can serve the selected model over a [private path](#041-private_paths) without manual setup.

### [07.5]-[SANDBOXES]

Docker expiry and leases manage trusted workloads. Apps running submitted code need an isolation boundary around each execution.

- Give apps the same operations to create, populate, run and dispose of a sandbox on gVisor, Kata or a compatible hosted runtime
- Limit CPU, memory, disk, time and [network reach](#041-private_paths). Keep peers, host resources and cloud metadata outside the sandbox
- [Scale](#049-scaling) from prepared images. Scope snapshots to their owners and reclaim expired snapshots and abandoned runs

Done when submitted code reaches neither another sandbox nor the host metadata endpoint and execution ends at its declared limit.

### [07.6]-[MODEL_GATEWAY]

- Give each app one endpoint and [access identity](#057-access_rules) for hosted models and models on the team's [GPU hosts](#074-gpu_hosts)
- Choose by capability, region and price. Allow fallback only before the first token or external tool effect
- Reserve a bounded charge per paid attempt, including fallback
- Reconcile [metered use](#055-payments_and_metering) and keep unresolved charges reserved

Done when a supplier fails before responding, another completes the request and the customer's budget prevents further charges at its limit.

### [07.7]-[MEDIA_DELIVERY]

Cloudflare Tunnel can cache responses under the app's cache policy.

- Serve a private bucket through the edge. Set cache rules and purge by path. Verify playback grants for every segment, including cache hits
- Publish replayable [events](#071-shared_streams) for completed uploads and deletions. Identify renditions by source version and encoding choices
- Attribute storage, [GPU work](#074-gpu_hosts) and delivery charges to the rendition. Preserve usage through retries

Done when a viewer can play an authorized film, the edge refuses a cached segment after grant expiry and the team knows what the rendition cost.

### [07.8]-[LAKE_TABLES]

DuckDB runs inside an app and can read [portable exports](#072-columnar_store). Use DuckLake when independent clients need to share writable tables and snapshots.

- Bind an embedded DuckDB file to its writer. Coordinate capture with that process and expose immutable copies for independent readers
- Compose a PostgreSQL catalog and a bucket prefix for DuckLake. Supply native clients with the catalog connection and grants for the data files
- Retain each snapshot's schema, catalog entries and referenced files together. Coordinate [recovery](#017-recovery) and cleanup across both stores

Done when readers can reopen the same snapshot after new writes and after restoring the catalog and its files on another host.

### [07.9]-[TIME_SERIES]

Use PostgreSQL partitions for readings that belong in app transactions and [ClickHouse](#072-columnar_store) for fleet ingestion and rollups.

- Declare series identity, event time and separate retention for raw readings and rollups. Keep customer readings apart from operational telemetry
- Route late arrivals to their original windows or apply the declared expiry policy. Count a retried reading once by event identity
- Restore raw data and rollups at a common cutoff. Resume from the retained input position

Done when a late reading changes the right window once and expiring raw rows preserves the requested rollups.

## [08]-[REGIONS]

Tenant SaaS serves customers behind one name and keeps their data in the chosen jurisdiction. Ledger needs isolated cells, [partner certificates](#057-access_rules), its transactional outbox and a recovery policy for regional loss.

### [08.1]-[CELLS]

Definitions can declare environments with separate stores, queues, settings and release histories, and [`promote`](#044-judged_releases) takes tested images from one to another. A cell runs an independently recoverable copy of the backend.

- Declare a set of cells once, with differences in location, accounts and stores
- Pin [imported fields](#036-outputs_and_references) for shared services
- Release the same artifacts cell by cell. Record health and outcome in each cell. Stop progression at a [failed release](#044-judged_releases)
- Run commands and report on one or more cells. Resume from recorded progress without repeating completed changes

Done when a release stops at a failed cell, later cells keep their previous revision and the team can recover the failed cell independently.

### [08.2]-[TENANT_ROUTING]

- Route a shared hostname to the tenant's [cell](#081-cells) by a verified [identity claim](#056-identity) and the app's tenant placement
- [Move data](#063-moves), files, queued work, receipts, identity links and audit history together. Carry deactivations and withdraw former grants
- Switch writers and deliveries to one owner before routing new requests. Redirect or refuse requests using stale placement

Done when a tenant moves within the planned pause, in-flight jobs finish under one owner and other tenants stay in place.

### [08.3]-[RESIDENCY]

Compute suppliers report regions. An SSH machine can serve an environment without a declared location, and its `site` names what fails together and no jurisdiction.

- Establish permitted and observed locations per tenant, app and store, including replicas, archives, restores, telemetry and temporary copies
- Include exports and control state that carry customer data. Refuse placements and transfers with unknown or conflicting locations before any effect
- Report [residency drift](#023-drift) for active and retained data

Done when a plan refuses an archive outside the permitted regions before creating resources and identifies the affected tenants.

### [08.4]-[REGIONAL_LOSS]

[Standbys](#046-database_continuity) take over between the failure domains of one environment.

- Place standbys or [store copies](#062-hosted_stores) in an [eligible region](#083-residency)
- Set recovery time and recovery point objectives for each store. Report the latest achievable recovery point and any shortfall
- Apply the acknowledgement policy across regions. Fence the former writer before promoting a target and [moving the name](#042-entrances)
- Record the durable boundary, possible loss and DNS convergence. Reconcile independent receipts and [transfer changes](#063-moves) before returning

Done when a region fails under load, the surviving ledger resumes within its objectives and every acknowledged entry can be accounted for after recovery.

## [09]-[DEVICES]

Device fleet accepts readings through broker restarts, withdraws access from individual devices and updates groups in stages.

### [09.1]-[DEVICE_MESSAGES]

Routes and [calls between machines](#041-private_paths) carry HTTP and gRPC. Provider firewall libraries can open other ports.

- Route MQTT over TCP or TLS through an [entrance](#042-entrances) to a declared broker. Bind topic rights to the [device](#092-device_credentials)
- Return a receipt keyed by device and event after durable [stream acceptance](#071-shared_streams). Keep this distinct from MQTT acknowledgement
- Retain offline backlog until receipt or declared expiry. Reconnect and retry with the same event identity. Report lost spans
- Feed [time series](#079-time_series) from the retained stream and expose subscriber lag

Done when ten thousand devices reconnect through a broker restart and every reading with a durable receipt appears in the stream.

### [09.2]-[DEVICE_CREDENTIALS]

- Enroll each device with a certificate from the team's [authority](#057-access_rules) and let the device renew it
- End new and active access on revocation. Report unreachable brokers and sessions still open. Replace hardware under the same logical identity

Done when a stolen device loses its open session within the declared time and the replacement alone can reconnect.

### [09.3]-[DEVICE_UPDATES]

Use the registry library to store files for different platforms under one digest and attach artifacts.

- Deliver signed firmware to compatible [devices](#092-device_credentials) in stages. Track installed, awaiting reboot, failed and unknown versions
- Advance on confirmed installation, stop at the failure threshold and restore the previous firmware where the device supports it

Done when a faulty update stops during its first stage and the rest of the fleet stays on the earlier version.

## [10]-[APART]

Extend the scope when a workload needs behavior the preceding phases cannot supply.

- Support hosted execution without machines when a team must deploy there. Plan its workload, storage and ownership limits
- Order at OVHcloud, Scaleway, Vultr or Linode when SSH access alone leaves the team provisioning machines by hand
- Use provider load balancers, private endpoints, fixed egress, UDP or Envoy when declared entrances cannot carry the required traffic
- Add IPv6 subnet creation beyond AWS and Google Cloud and separate peering owners for networks that require them
- Support RFC 2136, zone transfers and DNSSEC for teams that operate their own authoritative DNS
- Offer Garage or Supabase when a team needs a storage or recovery guarantee that existing suppliers lack
- Give Google Cloud Storage and Azure Blob app grants when a workload needs their native interfaces. Keep the S3 client contract where supported
- Add sharding or managed caches such as ElastiCache, Memorystore or Upstash for isolation, availability or capacity beyond a single server
- Adopt MySQL, MariaDB or SQL Server for existing apps that require their SQL dialects, drivers and schema behavior
- Use PostgreSQL JSONB for transactional documents. Add MongoDB for native BSON, read concerns or change streams
- Add a partitioned store such as DynamoDB for native conditional writes, transaction boundaries or change feeds
- Use AGE or PostGIS for compatible graph or spatial queries. Add separate servers for workloads that require another protocol or failure domain
- Support disconnected writes and synchronization when a mobile app needs a conflict policy beyond a local SQLite file
- Connect SQS, Pub/Sub, Service Bus or Cloudflare Queues to established consumers with explicit acknowledgement, retention and replay limits
- Add child workflows when runs need independent lifetimes. Preserve child identity and outcome through parent retries and cancellation
- Add relationship authorization, feature flags, SMS or a public status page when a customer needs the corresponding service
- Integrate GitLab or Forgejo for teams that host code there. Attach signatures and scan results when releases need evidence beyond a digest
