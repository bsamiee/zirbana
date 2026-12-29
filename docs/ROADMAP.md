# [ROADMAP]

[One machine](#01-one_machine), [unattended operation](#02-unattended_operation) and [development](#03-development) work within the supplier and deployment limits below, apart from the open items under [sessions](#032-sessions), [checkouts](#033-checkouts), [languages](#035-languages) and [outputs and references](#036-outputs_and_references). Each subsection ends with the outcome a team must be able to demonstrate. Work continues on [many machines](#04-many_machines).

These phases cover development, deployment, operation and recovery for the ten workloads in the [brief](BRIEF.md#03-companies). See the [interface](SHAPE.md) for current entry points and the [designs](design/) for their behavior. Definitions can express choices that deployment refuses. Rust libraries can perform operations that no command offers.

| [INDEX] | [PHASE]                                              | [STATE] | [STARTS_AFTER] | [WORKLOADS_COMPLETED]                                 |
| :-----: | :--------------------------------------------------- | :------ | :------------- | :---------------------------------------------------- |
|  [01]   | [One machine](#01-one_machine)                       | Done    |                |                                                       |
|  [02]   | [Unattended operation](#02-unattended_operation)     | Done    | 01             |                                                       |
|  [03]   | [Development](#03-development)                       | Partial | 01             |                                                       |
|  [04]   | [Many machines](#04-many_machines)                   | Next    | 02             |                                                       |
|  [05]   | [Customers and partners](#05-customers_and_partners) | Open    | 04             | Shop, marketplace, mobile backend, developer platform |
|  [06]   | [Supplier choice](#06-supplier_choice)               | Open    | 04             |                                                       |
|  [07]   | [Data and compute](#07-data_and_compute)             | Open    | 04             | Analytics, AI product, media pipeline                 |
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

Local `exec` uses the app's values for the checkout. Its [watchdog](design/development.md#042-completion) stops a child even if the engine dies during launch.

> From a second developer’s machine, run `up` and `exec`. From a fresh runner, run `plan` and `apply`. Neither needs exported values or access to unrelated sources.

### [01.4]-[BUILDS]

[Builds](design/builds.md#01-sources) accept pinned base images and Debian packages or an existing Dockerfile. Python accepts uv, pip and Poetry locks. pnpm can include workspace tools. MSBuild can use private feeds during evaluation.

Keep mounted secrets out of files and output. Mutable dependencies can change a build even when the [captured inputs](design/builds.md#021-identity) match.

> Deploy an app with its own Dockerfile, `ffmpeg` and a private package despite an unreadable file in an unrelated app. The image, registry, provenance and state contain no package token.

### [01.5]-[STORAGE]

Set `boot.size` where the supplier offers a choice. For a new [data disk](design/machines.md#05-disks_and_addresses), set `filesystem` to `ext4` or `xfs` before ordering. `apply` formats the blank disk, enables automount at boot and grows its filesystem. Moving a disk whose former machine left the definition requires stopping that machine and [detaching the disk](design/machines.md#052-attachments) at the supplier before repeating `apply`.

Placement keeps processes, containers and self-hosted instances with their [volumes](design/machines.md#051-volumes) and counts their CPU and memory limits. Instances take startup settings. `destroy --delete` selects retained data by volume, container, process or replica, and retains data needed by an [unfinished restore](design/releases.md#07-removal).

> PostgreSQL stays online while its declared disk grows. A replacement machine reattaches the disk and opens the same database.

### [01.6]-[LASTING_ROUTES]

[Routes](design/routes.md#04-new_versions) use Docker DNS on the proxy's machine and a fixed port on another machine's private address. The proxy skips unhealthy copies until they recover. A [host service](design/processes.md#021-liveness) probes each route with its hostname and restarts a copy after repeated HTTP timeouts on established connections. A replacement that needs exclusive access to a routed container's volume interrupts service. Set `keepRunning` to refuse that update.

> After process death, Docker restart or host reboot, the app serves again without `apply`. A hung copy receives no new requests after it fails the probe.

### [01.7]-[RECOVERY]

[Backup policies](design/backup-and-movement.md#01-coverage) cover self-hosted PostgreSQL, `kv()`, SeaweedFS and RustFS buckets and declared volumes. Plans flag gaps. Separate deletion credentials from archive writers and set a retention lock where the store supports one. Stop writers before capture if more than one store must agree.

When the deployment owns a [lost machine](design/machines.md#071-replacement) and can order it again, `apply --recover-machine` reserves archives for lost data, orders a replacement and remounts surviving disks. Writers wait for their data. A server supplied over SSH needs [manual recovery](design/machines.md#072-manual_recovery).

After [state loss](design/machines.md#073-lost_state), `apply` uses the surviving disk's `.volumes` catalog to reopen named directories even when Docker has lost its mounts, and container [ownership labels](ARCHITECTURE.md#032-effects) identify what each container belongs to. Machine-local storage needs the original Docker volumes or a backup. Keep service access files or matching containers to recover logins.

[`backup restore`](design/backup-and-movement.md#05-recovery) shows the selected copies and differences. `--apply` pauses known writers and relays, refuses database copies behind relay receipts or pruned history and keeps former data through `--keep-until` or the scheduled retention period. [Removal](design/releases.md#07-removal) retains lost-machine data awaiting its archive and hosted servers with an unfinished restore. Stop independent writers separately.

For a bucket, review the destination's [write conditions](design/object-storage.md#022-restore_conditions) for additions, replacements and removals. A matching ETag can miss changes to tags, headers, retention and other metadata. The plan lists those properties in `etagOmissions`.

> After the supplier deletes the only machine, one `apply --recover-machine` and one `backup restore --apply` return each app to service with the data in its last archive.

## [02]-[UNATTENDED_OPERATION]

Merges reach production, scheduled work runs and a person hears about failures while every laptop is closed. Losing the only machine still interrupts service until [recovery](#017-recovery).

### [02.1]-[FOLLOWED_OPERATIONS]

CLI, MCP and TypeScript, Python and .NET SDKs report [changes](design/releases.md#03-interruption) as they start, wait and finish, naming the producers and reasons each waiting or withheld change waits for. Use `--progress json` for CLI events on standard error. SDK calls return [typed results](design/releases.md#031-results) with the cause of a failure and any known source position or next action.

Closing an MCP connection requests cancellation of its attached `apply`. Set `detach` to leave a worker on the submitting machine or `handoff` to leave the run with a controller. CLI flags are `--detach` and `--handoff`. Closing the CLI or a separate follower leaves the worker running. On cancellation, timeout, `SIGINT` or `SIGTERM`, the worker withholds new steps, stops draining steps from placing new orders or removals, and allows active steps ten seconds to finish while ending builds, pulls and supplier, certificate or DNS waits at once. Losing the claim ends steps without grace.

Clients with access to the same state can follow, resume or cancel by run ID. `run follow --after` continues from a recorded position. Read `status.state` for the outcome. Suppliers can complete a request after cancellation. Resuming an `apply` without a saved plan can replace a newer release.

> Detach `apply` and disconnect. Another client follows the run by ID, sees the pending work and receives the typed result.

### [02.2]-[CONTROLLER]

Use `controller install` on a declared Linux machine with [shared state](design/releases.md#041-controllers). The systemd service needs its own state key and [source access](#013-secret_sources). The leader takes [handed-off runs](#021-followed_operations), repairs the last whole release from its recorded definition and source, and continues working while the state store stops answering until its claim expires. When a machine or supplier object cannot be read, repair restores the rest, reports the unread part and leaves each app that runs on that part untouched without moving it to another machine. Standbys claim leadership and continue interrupted work when leases expire.

`controller status` shows the leader, last contact and requested and running versions. `controller update` stages the definition and engine for each enrolled architecture. Each controller installs its own update. Reinstall after moving state. Use `controller remove` to withdraw a machine.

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

[Monitoring](design/observability.md#043-continuous_evaluation) uses [collected metrics](#025-collection) and probes public routes from a second machine when available. Defaults cover unreachable routes and PostgreSQL servers, expiring certificates, full disks, restart loops and stuck relays. The controller reports dead jobs, drift and late backups. Set `monitoring.rehearsals` to schedule isolated restores and raise an alert when the last success is too old.

Controllers track [missed backup starts](design/observability.md#045-controller_alerts) by source. A newer archive cannot hide a missed run that is still within retention. An incomplete listing postpones the decision.

Declare objectives, change rules and send alerts by severity to a webhook, Slack, PagerDuty or email. `alert list` shows history and delivery outcomes. Use `alert acknowledge` for one occurrence and `alert silence` for a period.

When Slack may have accepted a message before the reply was lost, `alert list` identifies the [unconfirmed part](design/observability.md#046-receivers). A retry warns of possible duplication before resending that part and skips confirmed parts.

Use an outside service to report missed [heartbeats](design/observability.md#044-heartbeats). Monitors on separate machines need a shared store. Installing the first controller requires a fresh report from the leader. Removing the last clears that requirement. Each command updates the deployed monitor over SSH. If the update fails, restore access and repeat the command.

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

GitHub shows the plan in the job summary and on the pull request when it identifies one. Set required reviewers on the GitHub environment. Promotion compares the revision and proposed work again before applying. A [rollback](design/releases.md#05-rollback) holds automatic promotion until `release resume`.

Run `delivery report` or let the scheduled job finish pending GitHub publications without redeploying. After a lost reply, delivery [repeats the lookup](../crates/infrastructure/code-hosts/README.md#02-delivery) before posting a comment, deployment or status again. GitHub can show the first write after that search ends, leaving a duplicate.

[Previews](design/releases.md#061-previews) use the production branch's definition and the pull request's app files and schemas. Requests from the same repository can share a proxy on existing machines. Each gets its own hostname, internal ports, app secret names and either seeded databases or [sanitized copies](design/backup-and-movement.md#076-previews_with_data) from a named environment. Use `preview list` and `preview remove` or let delivery retire closed and expired previews.

> From a fresh GitHub-hosted runner, release a merge without a stored cloud key. The commit shows the result and simultaneous previews respond at their own addresses.

### [02.10]-[HOST_UPKEEP]

[Machine upkeep](design/machines.md#031-upkeep) installs packages, writes files and sets kernel parameters. The [host firewall](design/networks.md#021-host_firewall) combines the routes, private networks and operator ranges of participating environments. It keeps the applying SSH connection open. Include the controller and jump hosts among the operators for later connections.

Set `maintenance` with a time zone and window. The [controller](#022-controller) or `maintain` starts security and Docker updates on one dedicated machine at a time in that environment. An active command, a shared host or changes to the managed firewall can block an update or reboot. If the window closes during an update, a required reboot waits for the next window. Maintenance restores recorded workloads and [routes](#016-lasting_routes) before advancing.

Each host records package command results across systemd unit removal and reboot. Repeat `maintain` to resume at the unfinished command. When a start has no recorded exit, inspect the reported invocation before choosing `--completed` or `--retry`.

> During its window, a machine installs a pending kernel update. Every app answers again and an outside scan finds only the declared ports.

### [02.11]-[ROTATION]

After removing a reader with [`state share`](design/security.md#03-state_keys), use [`rotate`](design/security.md#041-rotation) for a named environment or individual addresses. Without `--apply`, it shows which logins change, which programs restart, what is refused and which runs and backups hold a login. With `--apply`, it records both credentials, issues replacements, moves consumers, waits for running jobs and backups holding a former login without holding the claim, and retires the old credentials. Repeat `--apply` to resume, or withdraw with `--withdraw --apply` before the first former login ends. Replacement PostgreSQL logins inherit the same role, including queue and stream access. Key-value logins, bucket keys and machine SSH keys can overlap.

Programs with an exclusive port or a writable volume and unscheduled daemons stop before their replacements start, which `--interrupt` allows. Containers with `keepRunning` and server containers stay refused. RustFS rotates its administrator service account and keeps its root password until container replacement. The engine skips shared SSH logins and reports why. Replace provider-managed logins and revoke certificates with their issuers.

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

`up`, `exec`, local `apply`, fixtures and local scheduled tasks start [Docker or the macOS Linux guest](design/development.md#06-docker) on demand and coordinate concurrent starts. [External endpoints](design/definition.md#033-endpoints) bind a request to a server this backend does not run, with its secret source, `owner` and optional `account`. Before `up` signs in to a database endpoint, it checks `account` with the supplier login and refuses a server found in another account. Reports mark the account as unconfirmed when no supplier login confirms it. Remote database schemas, extensions, settings, seeds and release tasks stay untouched under `schema: 'read'`.

[Session telemetry](design/observability.md#022-sessions) receives OTLP signals and container output without a declaration, groups traces, logs, metrics and exceptions by checkout, session, process and container, reads traces as trees (`telemetry query`) and streams arriving local records with `--follow` or `telemetry serve`.

Open:
- Apply declared schemas, extensions and settings on an external database endpoint under `schema: 'reconcile'`

> Start a selected app in `up`, see what it waits for and follow a failed request to the exception in its local trace.

### [03.3]-[CHECKOUTS]

[Checkouts](design/development.md#03-checkouts) keep separate data, grants and Docker state per canonical folder and backend name. Each starts empty with the declared schema and seeds by default. [`up`](design/development.md#01-sessions) gives each listening process and local container a stable per-checkout URL (`http://<name>.<checkout>.localhost:<port>`) and loopback port independent of its declared port, reusing recorded ports across sessions to serve parallel checkouts together in one browser.

[`copy`](design/backup-and-movement.md#07-copies) initializes a checkout from another checkout (`zirbana copy ../main`) or from an environment's newest [sanitized archives](design/backup-and-movement.md#073-sanitized_archives) (`zirbana copy production`). It copies PostgreSQL, key-value and bucket data, and declared volumes with `--resource`. Existing checkout data changes only with `--replace`, and `--expire` schedules removal of copied data. During a checkout copy, the engine pauses app containers, declared containers, daemons, scheduled work and message relays in the source checkout for a common cutoff, and reports the wait, the first and last snapshot times and any host processes that stayed connected.

Resources declare copy exclusions (`omit`) and SQL sanitizers (`sanitize`), and environments produce [sanitized archives](design/backup-and-movement.md#073-sanitized_archives) on request (`backup create --sanitized`) or on a schedule under their own store prefix and retention (`backup remove --sanitized`). [Previews](design/backup-and-movement.md#076-previews_with_data) can start from an environment's newest sanitized archives with `data` in the preview policy. Copies issue fresh grants, fork copied job schemas to omit unfinished jobs, dead letters, signals, outbox rows and pending effects, and keep copied schedules off until `--schedules` (or `schedules: true` on a preview). The engine publishes only complete copies, recovers interrupted copies on the next `copy`, `up` or `exec`, and records origin, cutoff and expiry.

Open:
- Copy a checkout or preview from a branch at a database supplier
- Sanitize hosted PostgreSQL on a temporary server copy at its supplier without a machine in the environment

> Serve the original and copied checkouts together in one browser, edit the copy without changing the original and repeat no payments between them.

### [03.4]-[FIXTURES]

[Fixtures](design/development.md#05-fixtures) run through the shared session process, start [Docker or the macOS Linux guest](design/development.md#06-docker) on demand, share compatible servers across parallel test processes and reclaim leases when a scope or test process ends or dies. Fixture container names scope to each engine home to avoid collisions across homes on one Docker daemon.

TypeScript (`fixture` in `zirbana/testing`), Python (`fixture` in `zirbana.testing`), .NET (`FixtureAsync` in `Zirbana.Engine`) and Rust (`fixture` in `zirbana-fixtures`) lease PostgreSQL databases (with declared schema, roles and extensions), queues, streams, buckets, caches, key-value stores and running apps with their dependencies and local addresses by generated resource key (`fixtures.db`, `fixtures.app`, `Resources.Db`, `Resources.App`, `resources::DB`, `resources::APP`), and return app connection `variables` alongside typed connections. Durable `own` fixture servers (`instance: 'own'`, `instance="own"`, `OwnFixtureAsync`, `own()`) and leased app processes expose `stop`, `crash` and `start` in every language while preserving addresses and logins.

> Run parallel test processes that share servers, see only their own messages, files and keys and leave no leases or data behind.

### [03.5]-[LANGUAGES]

TypeScript (`backend.ts`), Python (`backend.py`), C# (`backend.cs`) and Rust (`backend.rs`) evaluate [definitions](design/definition.md#01-evaluation) with source positions. TypeScript and Python report [files and folders read](design/definition.md#012-reads), C# reports builder files and Rust reports none. `up` watches their edits, [`init`](design/development.md#031-initialization) writes a starter in the language shared by discovered projects or `--language`, and [`delivery pipeline`](design/releases.md#06-delivery) installs the runtime and evaluator for the definition's language. CLI (`--definition`), MCP and TypeScript, Python and .NET SDKs accept a [compiled JSON definition](design/definition.md#011-compiled_definitions). Rust compiles documents directly.

[Generated readers](design/definition.md#06-app_access) serve TypeScript, JavaScript, Python, C# and Rust. Libraries import shared connection types from `zirbana/connections`, `zirbana.connections`, `Zirbana` or `zirbana-resources` without evaluating a backend or importing an app. `zirbana generate` writes declared queue and stream [message types](SHAPE.md#031-jobs) into a credential-free file in every language (including Rust, JavaScript annotations and browser code) with `$ref`, `$defs` and `additionalProperties`. Senders and workers in every language validate [payloads](design/jobs-and-streams.md#031-payloads) against the declared `message` schema on send and receipt.

[Named SQL queries](design/postgresql.md#07-named_queries) generate typed functions for Postgres.js, Psycopg, Npgsql and `sqlx`, preserving arrays, domains, enumerations, ranges, precision and per-column nullability. Composite and most extension types return as text in Node, Python and C#, and require a cast to `text` in Rust. One `generate` run reports every invalid query, ambiguous column and conflicting row or file name together before modifying generated files.

Open:
- Accept schemas emitted by `schemars`, Pydantic, Zod and .NET (`$schema`, `title`, `format`, limits and `type` lists) as `message`
- Decode engine reports in C# when a newer engine returns an unknown enum word, and read dead letters nested past 64 levels

> Define, deploy and test a typed queue in C# alone, and pass its connection to a shared library without importing the app.

### [03.6]-[OUTPUTS_AND_REFERENCES]

Definitions share one [expression model](design/definition.md#041-program_values) (`output`, `secret`, `localValue`, `join`, `json`, `toml`, `base64`, literals) across settings, variables, files and build inputs. Producers expose per-kind outputs, visibility propagates through joins and documents, and environments declare cross-backend [`grant`](design/definition.md#034-grants), `granted` overrides and [`after`](design/definition.md#042-start_order) start ordering. Binding generators emit resource handles with typed field selectors (`db.poolUrl`, `api.resource(db).poolUrl`), and the state library seals individual values to their own readers alongside blobs and event logs. Build arguments accept public expressions while private values and joins with private parts stay in Dockerfile secret mounts, including binary bytes from `base64`.

`plan` lists each program's resolved settings, variables and files with their type, suppliers and state (`known`, `private`, `pending`, `null`, `failed`, `varies`), omits `null` variables and files, shows whether granted values are supplied and names what each change waits for (`needs`) across plans, runs and reports. Local and deployment steps order by `after` and by the value, readiness or lifetime each consumer needs.

Environments export a self-hosted PostgreSQL database on a machine to other backends at a reviewed revision through a shared `exchange` store without exposing producer state. Each consumer receives its own [service login](design/security.md#051-other_backends) and a [path to the server](design/networks.md#041-other_backends) over a shared Docker network on the same machine or a private address on a common supplier, mesh or peered network. Producers track consumers across interrupted updates and retained releases and keep the database, path and logins live until the last consumer lets go.

Open:
- Grant caches, key-value stores, buckets, hosted databases and process, container or machine addresses between backends
- Report cross-definition import cycles before changing either side
- Read single granted fields in expressions, pool consumer connections and rotate grant logins with `rotate`
- Let controllers issue logins and start waiting apps without a second `apply` on each side

> Import a database connection from another backend without reading the producer's state while the producer keeps that database until the last consumer lets go.

### [03.7]-[PROGRAM_FILES]

Apps, processes, release, scheduled and on-demand tasks, containers and host daemons declare [`files`](design/processes.md#012-files) using the same value expressions as `env`, with optional `owner`, octal `mode` (`0600` default for private contents, `0644` for public) and `change` (`restart`, `reload` or `none`). Plans name each file source, which files changed and other readers of a shared host file, and keep private contents out of plans, reports, images and build inputs. `exec` runs on the host without container files and skips dependencies needed by files alone.

Containers and daemons start with their files in place. When contents change with `change: 'reload'` or `'none'`, the engine replaces container and host daemon files atomically without rebuilding images and reloads readers by signal, command or systemd `notify` (`keep.reload`). Failed reloads or readiness probes restore former contents.

Host daemons share file paths when contents, mode and owner match, and the service manager tracks shared-host file ownership and deletes managed files when the last consumer leaves. Servers with private certificate authorities deliver their CA file to connected apps, containers and daemons at a managed path exposed as `authority`. Certificate changes restart readers, and plans refuse declared files at that path.

> Renew a certificate for a running daemon without a partial read, a new image or a copy left on the host after removal.

## [04]-[MANY_MACHINES]

Shop gains capacity for peaks and a recoverable inventory database. Marketplace can drain live sessions during releases. Ledger gains point-in-time recovery. Each still needs the customer or partner operations in [phase 05](#05-customers_and_partners).

### [04.1]-[PRIVATE_PATHS]

Apps can reach databases over provider networks, peering or an existing mesh. Process references resolve on one host. The mesh library can issue enrollment keys and remove Tailscale and NetBird peers.

- Resolve process endpoints from each caller's placement. Offer client generation from a declared OpenAPI or gRPC description
- Show each path, its reach and any unencrypted segment in the plan. Issue names and certificates for private routes
- Enroll machines in a mesh or run WireGuard without an external account. Keep old paths until callers reach the new endpoints, then retire them

Done when an app reaches a worker and database at another supplier over encrypted connections and a removed host reaches neither.

### [04.2]-[ENTRANCES]

One Traefik instance serves an environment. An [ingress move](design/routes.md#06-moves_and_removal) can copy ACME state and keep the previous routes through DNS expiry. The DNS library can delegate zones and publish ACME challenges.

- Keep routes and certificates ready across entrances. Use the [controller](#022-controller) to observe readiness and renewals
- Issue certificates through DNS before publishing new names, including wildcards and customer domains
- When moving a zone, serve both copies through the old delegation's TTL. Keep routes, addresses and renewal rights until cached answers expire
- Withdraw failed entrances and report DNS convergence and connection loss. Trust client address and scheme only from declared proxies or tunnels

Done when requests continue at a surviving entrance and a certificate renews while its peer is down.

### [04.3]-[LOST_MACHINES]

Placement spreads copies across zones. [`apply --recover-machine`](design/machines.md#07-loss) can replace an owned machine after the supplier confirms its loss. It retains disk records and pins archives for separate restoration.

- Observe hosts and [routes](#042-entrances) from independent locations with the [controller](#022-controller)
- Separate loss of contact from confirmed loss
- Fence former writers before replacement and move eligible work to surviving hosts
- Reconcile returning hosts to the active release before routing to them
- Add capacity first, then drain, resize or replace one machine at a time. Keep the logical name and reattach [retained disks](#015-storage)
- Resume host duties with their monitoring history. Restore volumes or give up an unrecoverable volume by address without discarding the others

Done when an unattended environment with spare capacity keeps serving after one host loses power and restores its declared capacity without a second writer.

### [04.4]-[JUDGED_RELEASES]

[Releases](design/processes.md#03-handover) switch routes after readiness and drain connections under the stop budget. Rollback can restore prior routes. The telemetry library compares releases.

- Release in batches or shift traffic by weight. Account for ports, CPU, memory, GPU, exclusive mounts and database connections during overlap
- Compare both versions' [errors, latency and restarts](#025-collection) after each batch. Hold on inconclusive data
- Record the serving revision per host
- Restore a compatible predecessor automatically on a threshold breach. Stop progression and report committed changes that prevent rollback
- Give [live connections](#016-lasting_routes) a separate drain budget. Reauthorize on reconnect and resume the same stream generation or report a gap
- Count open jobs by version. Keep workers and artifacts for suspended jobs until they finish or move to a compatible handler
- Promote reviewed artifacts by digest with the destination environment's settings, routes and approval

Done when a batch above its error limit rolls back while an existing WebSocket stays open for its declared drain time.

### [04.5]-[SCHEMA_UNDER_LOAD]

Deployment [compares PostgreSQL catalogs](design/postgresql.md#03-declarative_schema), reports trial locks and builds indexes concurrently. A rename appears as a drop and creation. Rollback requires a matching schema digest and a live catalog that matches the fingerprint recorded at apply.

- Map old objects to new names and scope approval to each change. Keep both representations usable by active and retained releases
- Reconcile a PostgreSQL 19+ schema in compatible stages. Include concurrent writes in backfills and resume at committed key ranges
- Report locks, scans, rewrites and space by object. Bound lock waits, schedule maintenance and use the library's concurrent `REPACK` where eligible
- Create and retire partitions under declared retention. Finish interrupted detachments and refresh affected materialized views
- Allow rollback across additions compatible with earlier queries and writes
- Drop obsolete fields after the last dependent release retires

Done when both releases can use a large table through a column rename and backfill under load within the stated lock budget.

### [04.6]-[DATABASE_CONTINUITY]

Self-hosted PostgreSQL has one writer. Readers use the same server. The image includes pgBackRest and the library reports archiver and replication positions.

- Use pgBackRest to retain physical base backups and contiguous WAL by timeline. Restore a chosen instant into a separate server
- Sample recoverable intervals and alert when the latest recoverable point falls behind the stated objective
- Place standbys in separate failure domains and route readers by lag. For a prior write, wait for its replay before opening the read snapshot
- Bound `WAIT FOR LSN` to a position after commit on the same system and timeline. Read from the primary on timeout or a change of timeline
- Require synchronous WAL flush outside each failure domain where acknowledged writes must survive
- Fence the old writer before promoting an eligible standby
- Show the durable position and uncertainty after asynchronous failover
- Reconcile independent receipts and former-primary commits when available

Needs [storage](#015-storage), the [controller](#022-controller) and [private paths](#041-private_paths). Major upgrades and host or supplier changes use [data moves](#063-moves).

Done when a team can recover to the minute before a table drop, replace a failed writer and account for acknowledged writes under its replication policy.

### [04.7]-[QUEUES_ACROSS_MACHINES]

Deployment relays committed messages between databases on one machine. The Rust relay can connect to another PostgreSQL server over TLS.

- Deliver across [private paths](#041-private_paths) and to hosted databases. Track retry state independently per destination
- Preserve message identity through a lost reply. Keep receiver receipts for the full replay period and report incompatible retention before a move
- Transfer the backlog, receipts, delays, schedules, workflow steps and reader positions together. Resume against the recorded database identities

Done when the shop and mail databases reconnect after an hour, every committed order reaches mail and [one send intent](#028-single_effects) survives redelivery.

### [04.8]-[BUILD_CAPACITY]

Deployment builds on serving machines. The build library takes a BuildKit endpoint and a registry cache. The registry library copies images with attestations.

- Choose a local, remote or temporary builder per platform independently of serving capacity. Record allocations and resume cleanup after interruption
- Share a registry cache by input and platform, independent of builder identity. Bind external contexts to their reviewed digests
- Configure the local engine for the declared registry, including HTTP registries with a separate token service
- Copy promoted artifacts across registries
- Retain captures, manifests, layers and attestations through their last release, rollback or recovery reference

Done when a clean runner releases at peak load without using a serving host and reuses unchanged layers.

### [04.9]-[SCALING]

Placement fits a fixed number of copies or one copy per machine.

- Set a replica range and a target for [resource use](#025-collection), request rate or queue age. Wake a worker from zero on a durable trigger
- Give one controller ownership of the desired count. A release changes the revision mix within that count and its temporary capacity allowance
- Add hosts from a template within quota, count and price limits. Report missing prices and unmet demand
- Drain [traffic](#042-entrances) and running work before [removing capacity](#043-lost_machines)

Done when a tenfold peak adds copies and a machine, the extra capacity retires afterwards and the shop stays within its error, latency and cost limits.

### [04.10]-[CLUSTERS]

Deployment runs Docker workloads on declared Linux machines. Start with a Kubernetes namespace the team manages, then install K3s on its machines.

- Move one image-backed process with its database address intact. Switch [routes](#042-entrances) after readiness and restore the source on failure
- Adopt only declared objects and fields. Show which guarantees the scheduler can preserve
- Place release tasks and enforce storage, limits, [private paths](#041-private_paths) and drain policy
- Keep host daemons on the host supervisor
- Install, upgrade and [replace members](#043-lost_machines) in order. Maintain control-plane quorum across the declared failure domains
- Recover K3s from its snapshot and matching token. Restore persistent data separately
- Keep ingress and registry choices independent of installation

Done when a [release](#044-judged_releases) can move an app into a cluster and back without changing its requests or removing a neighboring workload.

### [04.11]-[SHARED_FILES]

[Volumes](#015-storage) provide mounts on one host. Replicas of a media app can need one shared filesystem for existing file-based tools.

- Plan team-run NFS or a hosted filesystem such as EFS
- Name mount identity, locality, capacity, permissions and [private paths](#041-private_paths)
- Publish read-only versions or explicitly share writers on a compatible filesystem. Coordinate snapshots with writers and track retention by version
- Restore or move a version before switching its readers. Detach each mount independently and keep data while any consumer needs it

Done when workers on different hosts read one dataset revision and replacing either host leaves the other mounted.

## [05]-[CUSTOMERS_AND_PARTNERS]

Shop can settle payments against inventory holds. Marketplace ties payouts to seller orders. Mobile backend accepts uploads, limits abuse and sends push notifications. Developer platform issues keys, signs events, shares workers and bills by use.

### [05.1]-[BROWSER_FILES]

Apps sharing a named SeaweedFS or RustFS bucket receive the same key. Deployment exposes a service address and can restore current objects. The storage library exposes versioning and an S3 client for signing.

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

Deployment orders [plain PostgreSQL](design/postgresql.md#06-hosted_servers) at RDS, Cloud SQL, Azure and DigitalOcean, verifies server identity against the supplier's authority or public roots and checks requested extensions against RDS offers before purchase. It refuses declared schemas, queues and streams, and requested extensions on new servers whose supplier publishes no list. [Endpoints](design/definition.md#033-endpoints) connect to team-run PostgreSQL under `schema: 'read'`. Rust libraries accept private networks, disk sizes and standby counts.

- Resolve PostgreSQL 19+ support, credentials, settings and extensions per offer before ordering. Report unavailable or unknown capabilities
- Compare [schema](design/postgresql.md#08-not_built) in a scratch database on the selected server with its collation, settings and extensions
- Expose [private paths](#041-private_paths), node and disk choices. Reconcile RDS security groups for consumers
- Take administrator credentials for `existing` and `adopt` at Cloud SQL and Azure. Reconcile schemas on external PostgreSQL endpoints
- Provide a pool where the supplier has none. Reconcile grants, queues and streams where the server can honor their contract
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

Deployment [refuses moves](design/backup-and-movement.md#06-moves) that strand data on another instance, machine or supplier. Library transfers can copy data but leave subsequent writes behind.

- Record source and target identities, expected pause and last reversible step. Prepare, copy and follow changes, or pause writes for the full copy
- Fence writers, compare the final state and switch access. Resume each stage after interruption. Retain the source through the recovery window
- Use physical copies and WAL for compatible PostgreSQL servers. Plan a major upgrade on a separate copy or follow rows by logical replication
- For logical replication, transfer schema, roles, large objects and unlogged data separately. Reconcile [queue state](#047-queues_across_machines)
- After fencing, use PostgreSQL 19's `REFRESH SEQUENCES` where supported. Wait for all sequences and rows to synchronize before allowing writes
- Preserve absolute key expirations when transferring durable key-value data
- Coordinate volume snapshots with writers. Fence old bucket keys and signed URLs. Finish or abort multipart uploads
- Map versions, metadata, delete markers and holds by object. Compare bytes by checksum. Refuse lost history or shorter holds
- Once the target accepts writes, transfer those writes back before returning to the source

Needs [database continuity](#046-database_continuity) for a live PostgreSQL move.

Done when a database under load moves to a hosted server and back within the planned pauses and both copies agree at each switch.

### [06.4]-[EXISTING_ACCOUNTS]

[`inventory`](design/providers.md#031-inventory) lists visible objects, matching declarations and unread scopes. `existing` leaves management with the owner. `adopt` takes it over. Rust callers can implement `Supplier` for other account types.

- Bind named accounts to supplier identities independently of login sources. Keep object identity through credential rotation and declaration renames
- Discover objects by account and location before a definition exists. Draft declarations from selected identities, parents and dependencies
- Name unread or write-only inputs and unsupported fields before adoption. Show any proposed changes alongside retained settings
- Retain unmanaged fields and neighbors. Give native supplier extensions the same plan, observation, recovery, drift and removal operations
- Plan targeted AWS capacity reservations and remaining quota for boot disks, addresses, images, disk growth, IOPS and throughput

Done when importing the machines, network and DNS zone of an existing account yields a plan that leaves them unchanged.

### [06.5]-[SPEND]

Plans quote compute, disks and databases and identify unpriced resources. `cost` quotes machines, disks, snapshots, images, reserved addresses and hosted PostgreSQL and reads account bills.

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

`state move` transfers controller, monitoring and workload records, run sources, events and results, then retained releases and the environment record. Runs reopen with current state settings. The saved plan's definition fingerprint excludes the state store and its credential sources.

- Plan creation or adoption of these stores independently of the environment that uses them. Keep their ownership records available during recovery
- Show location, retention, cost and access changes for each store before moving it. Keep source archives until all referenced content is available
- Switch writers once all partitions, retained checkouts and [exported revisions](#036-outputs_and_references) are available together
- Record a single cutover tying both stores to the same environment
- Require the cutover and matching reviewed inputs and remaining work before resuming a moved run

Done when a [controller](#022-controller) can resume an interrupted change after a store move without ordering a second machine or losing access to a restore point.

## [07]-[DATA_AND_COMPUTE]

Analytics ingests events and publishes consistent exports. AI product adds vector search, GPU hosts, isolated execution and model routing. Media pipeline connects [uploads](#051-browser_files), GPU workers, signed playback and [cost per rendition](#065-spend).

### [07.1]-[SHARED_STREAMS]

`stream()` keeps history and group positions in PostgreSQL for its declaring app. A reader behind retention skips the gap and increments a loss count.

- Share named streams across apps with separate publish and subscribe grants. Give each reader filters, capacity and a start time or position
- Restore pending deliveries and acknowledgements with the reader's position. Resume by stream generation, partition and position
- Report the first missing and first available position to a reader as a typed gap. Offer stop, continue or rebuild. Report unread sources separately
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

Definitions can declare environments with separate stores, queues, settings and release histories. A cell runs an independently recoverable copy of the backend.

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

Compute suppliers report regions. An SSH machine can serve an environment without a declared location.

- Establish permitted and observed locations per tenant, app and store, including replicas, archives, restores, telemetry and temporary copies
- Include exports and control state that carry customer data. Refuse placements and transfers with unknown or conflicting locations before any effect
- Report [residency drift](#023-drift) for active and retained data

Done when a plan refuses an archive outside the permitted regions before creating resources and identifies the affected tenants.

### [08.4]-[REGIONAL_LOSS]

- Place [standbys](#046-database_continuity) or [store copies](#062-hosted_stores) in an [eligible region](#083-residency)
- Set recovery time and recovery point objectives for each store. Report the latest achievable recovery point and any shortfall
- Apply the acknowledgement policy across regions. Fence the former writer before promoting a target and [moving the name](#042-entrances)
- Record the durable boundary, possible loss and DNS convergence. Reconcile independent receipts and [transfer changes](#063-moves) before returning

Done when a region fails under load, the surviving ledger resumes within its objectives and every acknowledged entry can be accounted for after recovery.

## [09]-[DEVICES]

Device fleet accepts readings through broker restarts, withdraws access from individual devices and updates groups in stages.

### [09.1]-[DEVICE_MESSAGES]

Routes serve HTTP. Provider firewall libraries can open other ports.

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

- Adopt externally managed clusters or hosted execution when a team must deploy there. Plan its workload, storage and ownership limits
- Order at OVHcloud, Scaleway, Vultr or Linode when SSH access alone leaves the team provisioning machines by hand
- Use provider load balancers, private endpoints, fixed egress, UDP or Envoy when declared entrances cannot carry the required traffic
- Add IPv6 subnet creation beyond AWS and separate peering owners for networks that require them
- Support RFC 2136, zone transfers and DNSSEC for teams that operate their own authoritative DNS
- Offer Garage, Neon or Supabase when a team needs a storage, branching or recovery guarantee that existing suppliers lack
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
