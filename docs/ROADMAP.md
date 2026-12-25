# [ROADMAP]

Nine phases lead from an engine that a person runs from a laptop to the ten companies of the [brief](BRIEF.md). At the end of each phase a team can do something it could not do before.

| [INDEX] | [PHASE]                                              | [STARTS_AFTER] | [COMPANIES]                                     |
| :-----: | :--------------------------------------------------- | :------------- | :---------------------------------------------- |
|  [01]   | [One machine](#01-one_machine)                       |                |                                                 |
|  [02]   | [Unattended operation](#02-unattended_operation)     | `01`           |                                                 |
|  [03]   | [Development](#03-development)                       | `01`           |                                                 |
|  [04]   | [Many machines](#04-many_machines)                   | `02`           | Shop                                            |
|  [05]   | [Customers and partners](#05-customers_and_partners) | `04`           | Marketplace, mobile backend, developer platform |
|  [06]   | [Supplier choice](#06-supplier_choice)               | `04`           |                                                 |
|  [07]   | [Data and compute](#07-data_and_compute)             | `04`           | Analytics, AI product, media pipeline           |
|  [08]   | [Regions](#08-regions)                               | `05`, `06`     | Tenant SaaS, ledger                             |
|  [09]   | [Devices](#09-devices)                               | `05`, `07`     | Device fleet                                    |

A company stands at the phase that closes its last gap. All ten need the first two phases: a backend that cannot be recovered or watched serves none of them. Phase 4 comes before customers and data, as sign-in, payments and event stores must survive the same releases and lost machines as the apps. Phase 3 runs beside phase 2, and phases 5, 6 and 7 run beside each other.

Entries of a phase can proceed in parallel unless one names another under `Needs`. `Within reach` lists library operations that work and that no definition, command or tool calls. They need a caller and no new mechanism, so they can land before the rest of their phase. Paths start at `crates/` unless they name a repository root, and `deployment/` means `infrastructure/deployment/`. Decisions that hold for work to come stand in the [designs](design/).

These points of existing operations are open and precede phase 1:
- Native identities, addresses and host keys reach later changes as typed outputs of the change that made them
- A saved plan accepts what an earlier run of the same plan already did
- A rollback knows for each app which migrations ran, and an app keeps its volumes under a new name
- No command, plan or log prints a secret
- A command ends when its terminal goes away, and a settled `apply` starts no container

## [01]-[ONE_MACHINE]

A team installs Zirbana, deploys the app it already has to one machine, and has app and data back after losing that machine.

Shop and developer platform can run their core here (web, worker, database, queue, cache) while somebody watches. Every company is held back by the same thing: nobody learns of a failure unless they look.

### [01.1]-[INSTALLATION]

Every team, delivery runner and agent starts with an engine from a public registry and a first definition.

Works: `.github/workflows/release.yml` builds the engine for Linux and Apple silicon with its npm, PyPI and NuGet packages. No version was ever published. An empty folder answers that it holds no definition.

Within reach: a fixture finds its project from any folder below it (`source_root` in `deployment/development/fixtures.rs`). Commands look in the current folder alone.

Missing:
- A published first version on npm, PyPI, NuGet and GitHub, and the libraries on crates.io, for which the workflow has no step
- `init`, which finds the apps of an existing repository by the files that builds read and writes a definition for this computer and one machine
- A version range between engine and SDK. They refuse each other unless equal (`Version` in `definition/project/project.rs`)
- Commands from the folder of an app

Done when a person with an existing Node or Python app, Docker and a server reaches its page at a public name without a clone of this repository.

### [01.2]-[PROGRAM_VALUES]

Teams deploy programs that already read `DATABASE_URL` or `STRIPE_API_KEY`, and images they did not write. Marketplace and shop share one payment key between web and worker.

Works: an app reads each connection, setting and secret as `ZIRBANA_<KEY>` (`definition/project/names.rs`), directly or through a generated reader. `env` of a container or daemon takes plain text alone. A process can get one kind of reference, the internal address of another process on its machine.

Within reach: `infrastructure/provisioning/execution.rs` hands typed outputs from one change to another and keeps secret ones out of every record. A container that needs a database URL waits for a reference that can state it.

Missing:
- Variable names a program expects, per app and process, filled from a connection field, setting, secret or text
- One secret for several apps, under the name its store uses. Each app needs a copy of its own today
- Secrets and connection fields in containers and daemons, which start after what they refer to
- References to a public URL, a bucket address or a machine address, and text that joins them and stays secret if a part is
- Build variables that take a plain setting. `deployment/application/image.rs` passes the key as text
- Plain settings with another value on the developer's computer

Done when an unmodified third-party image runs against a declared database under the variable names of its own documentation, and the plan shows where each value comes from without printing a secret.

### [01.3]-[SECRET_SOURCES]

Teams without Doppler export every secret in the shell of each developer and runner.

Works: `secret()` reads the environment of the engine's process, or the Doppler project named after the backend (`security/secret-stores`). Local sessions never ask Doppler. Selecting Doppler also turns off the cloud logins of the computer (`deployment/accounts/requirements.rs`).

Within reach: `cloud/accounts` signs in to AWS, Google Cloud and Azure with the login that their secret stores accept. `Readers::seal` and `StateKey::open` in `infrastructure/state` seal a file to named people.

Missing:
- A sealed file in the repository, for teams that want no further account
- AWS Secrets Manager, Google Secret Manager, Azure Key Vault and OpenBao beside Doppler, and an existing Doppler project by name
- The same source for `up`, `exec`, `plan` and `apply`
- Separate sources for app values, supplier logins and state, each read by the operation that needs it

Done when a second developer runs `up` and a clean runner runs `apply` from the declared source, with no secret in either shell.

### [01.4]-[BUILDS]

Media pipeline needs `ffmpeg`, AI product needs native libraries, and every company with an internal package needs a token during installation. All three build outside Zirbana today.

Works: Node with four package managers, Python with uv, .NET, Rust, static files and images by digest (`containers/build/ecosystems`), from the exact working tree and with one digest for equal inputs.

Within reach: `Application.secrets` mounts a secret into install and build steps and keeps it out of image, definition and provenance. `Application.images` replaces the base images. Neither has a field in the definition, although errors advise to state `images`. `Builder::solve` accepts any Dockerfile.

Missing:
- Build secrets, taken from the [secret sources](#013-secret_sources)
- System packages, base images and a team's own Dockerfile as a source
- Python projects locked by pip or Poetry
- A fault in the folder of one app that holds back that app alone. It fails the plan of every app that needs a build

Done when an app with a private package, `ffmpeg` and its own Dockerfile deploys, and image, registry and state hold no trace of the token.

### [01.5]-[STORAGE]

Ledger, analytics and every team with a growing database need data on a disk of stated size. AI product keeps model files and media pipeline keeps scratch space beside a process.

Works: a declared disk is ordered, grown, captured and attached (`deployment/storage.rs`) and stays a blank device. All data lives on the root disk, whose size cannot be stated. A process keeps files only in folders that its image declares as volumes. Each service gets a fixed amount of memory (`infrastructure/placement/catalog.rs`). Containers have no limit, and placement does not count them.

Within reach: `BlockDevice::observe` in `hosts/machine/facts/storage.rs` finds an attached disk on its host. `BootDisk` and `DiskKind` in `cloud/compute` carry size, type and throughput, and orders leave them at their defaults. `containers/docker` mounts volumes and limits memory and processors.

Missing:
- A declared disk that is formatted, mounted at boot and grown together with its filesystem
- Declared volumes on a disk, mounted in processes, containers and service instances, with placement that keeps them together
- Memory, processors, settings and volume per service instance, and sizes that differ by environment
- Limits for containers, counted by placement
- A report that names the volumes a removal deletes. `destroy` lists anonymous volumes of a container as kept and deletes them

Done when PostgreSQL runs on a declared disk, the disk grows without a restart, and a replaced machine opens the same database from it.

### [01.6]-[LASTING_ROUTES]

A web process of any company has to answer again after a crash or a reboot without a person.

Works: a release starts its copies beside the old ones, proves that the proxy reaches them, switches the routes of the app and drains the old copies (`deployment/ingress.rs`, `networking/reverse-proxy`). Routes hold container addresses and ports that Docker assigned. Docker can assign others after a restart, and the next `apply` is the first to write the route again. A process that hangs keeps its traffic.

Missing:
- Backend addresses that hold through a restart of container, Docker or machine
- Health checks at the proxy that take a copy out of service and let it return, and a restart for a process that hangs
- Readiness of a process that states a port. Without `keep.ready`, one that crashes in a loop counts as ready
- Interruptions stated as they happen. A plan announces one for every update of a web process and none for a replaced proxy
- Updates of a routed container with a volume, which are refused

Done when a killed process, a restarted Docker and a rebooted machine each serve again without an `apply`, and a hung copy receives no request.

### [01.7]-[RECOVERY]

An archive that nobody can put into service protects no company. Ledger, marketplace and tenant SaaS answer for it to others.

Works: a timer on the machine archives PostgreSQL without a client, and `backup test` rehearses a restore in an isolated server (`deployment/continuity.rs`). No command returns an archive to service. When a volume is lost, the environment refuses a new one and with it every later `apply` of that service.

Within reach: `Server::recover` restores an archive beside the live database, and `Server::switch` exchanges both names in one transaction (`databases/postgres/docker/backup.rs`). `copy_dataset` in `databases/valkey/snapshot.rs` copies a live `kv()` server, and a new server starts from the copy. `Capture::retain_until` and `Repository::remove` in `storage/backup` lock an archive and delete chosen ones.

Missing:
- `backup restore`, which shows what differs, pauses writers and relay, exchanges the databases and keeps the former one until a stated end
- The same restore onto a new machine after the old one is gone
- Archives of `kv()`, declared volumes and buckets, and a warning for durable data without any
- Retention by age, manual archives counted apart, a lock, and a credential for deletion that writers do not hold
- Receipts of relayed messages kept as long as the oldest archive. They last one day, and an older restore can repeat or lose messages

Done when the only machine is deleted at its supplier, and one `apply` and one restore bring back every app with the data of the last archive.

## [02]-[UNATTENDED_OPERATION]

The backend runs, takes each merge into production and calls a person when it needs one, while every laptop is closed.

A shop with steady traffic and a developer platform with its own key handling can run on one machine. A lost machine is still an outage until a person acts, which holds back marketplace, ledger and tenant SaaS.

### [02.1]-[FOLLOWED_OPERATIONS]

People, agents and the controller below need to see what a run does and ask about it later.

Works: each change records its request and result at its address, and the next `apply` continues after an interruption (`infrastructure/provisioning`, `infrastructure/state`). Through MCP a failure states its class, its position and the next step.

Within reach: an execution emits `Event` for each change it starts, orders, completes and withholds, and `deployment/apply.rs` sends them to a log that the CLI hides. `requests::each` lists every request with the schema of its input, and `definition/bindings` generates SDK code from a schema.

Missing:
- Each change as it starts, waits and ends, in the CLI, as MCP progress and in the SDKs
- An identity of a run by which another client follows, resumes or cancels it. A closed MCP connection cancels its `apply`
- A schema for each answer and failure, and typed calls in TypeScript, Python and .NET in place of an exit status and text
- `up` as a request

Done when an agent starts an `apply` and loses its connection, and another client names the run, sees what it waits for and receives the typed result.

### [02.2]-[CONTROLLER]

Renewal, repair, scaling and the end of an interrupted release need something that acts after the client has left.

Works: machines run the outbox relay, backups and cleanup from an installed engine under systemd (`Duty` in `deployment/worker.rs`, `deployment/machines/bootstrap.rs`). None of them holds a definition, state access or a supplier login. Claims expire and change hands, a saved plan runs from another computer, and `Document::decode` reads a definition without Node or Python.

Missing:
- A controller on a machine of the team, with the deployed document, a state key of its own and the logins its work needs
- A loop that finishes an interrupted release and restores what the last release states
- A client that hands its run over and leaves
- A second controller that takes over the claim, and an update of the controller by itself

Needs [followed operations](#021-followed_operations) and [secret sources](#013-secret_sources).

Done when a laptop closes during an `apply` and the release completes, and when the controller's machine is stopped and another one continues.

### [02.3]-[DRIFT]

Ledger and tenant SaaS have to show that production is what was reviewed. Every team wants to know who changed the DNS record.

Works: `plan` shows databases and daemons field by field. It shows nothing for DNS records, loaded routes or a container changed in place, and `apply` repairs them without a word. `delivery drift` succeeds when it finds a difference, and fails after any `apply` from a laptop.

Within reach: `ZoneClient::plan` in `networking/dns`, `Bucket::changes` in `storage/object-storage`, `Proxy::loaded` in `networking/reverse-proxy` and the container comparison in `containers/docker` each name the fields that differ.

Missing:
- Differences by field for every kind, with the declared, recorded and observed value
- Objects in an account that nothing declares
- A drift result that a person receives, and an exit status that says so

Done when a DNS record and a container limit are changed by hand, and the next scheduled look reports both with their old and new values.

### [02.4]-[SCHEDULED_COMMANDS]

Ledger reconciles at night, analytics exports, marketplace pays sellers and developer platform closes usage periods.

Works: a worker written by the team runs cron schedules with time zones and a rule for missed runs (`messaging/jobs/schedule.rs`). A definition runs a command for a release or a new database, never at a time.

Within reach: `Schedule::Calendar` in `hosts/service-manager/schedule.rs` runs a program by cron pattern and zone under systemd and launchd, catches up after a reboot and reports the next and last run. No daemon can state it.

Missing:
- A schedule for a process and a daemon, with a time limit and rules for overlap and missed runs
- One record per due time with exit status and output, readable after its container is gone
- The same process on request, with the same record

Done when an export runs at 02:00 in Vienna with no client, a run missed during a reboot follows it once, and one command lists the last ten runs with their output.

### [02.5]-[COLLECTION]

Nobody can say what happened last night, as nothing is collected while no client is attached.

Works: `observability/telemetry` receives, stores and queries OTLP and keeps a sending queue across restarts. `metrics` takes one sample from the operator's computer into a file on it. A deployed app gets the variables of a declared collector. Each container keeps one log file of 50 MB, and `logs` cannot reach a replaced one.

Within reach: `Destinations::headers` authenticates to a receiver, and no definition can state a header, which Grafana Cloud, Datadog and Honeycomb require. `ServiceManager::logs` streams the journal of a daemon. `Schema::statistics` in `messaging/jobs` reads depth, age, lag and dead jobs in one query.

Missing:
- A collector on each machine for samples, container output, journals and declared Prometheus endpoints, with a queue that survives a restart
- A store the whole team reads, with retention per signal from the definition, or a hosted receiver with its credential
- Logs that outlive container and release
- Requests, errors and latency per route, and samples of queues, daemons, certificates and hosted databases
- The age of each value, and a failed sample as a fact of its own

Needs [program values](#012-program_values) for the credential of a receiver.

Done when a colleague reads the log of a container that was replaced three days ago, and sees the latency of each route before and after that release.

### [02.6]-[ALERTS]

Every company needs a call when a route, a backup or a payout fails.

Works: `observability/monitoring` probes HTTP, TCP and TLS, evaluates availability and burn rates, and delivers to a webhook until it is accepted. All of it runs once for each `telemetry slo` that a person starts. A failed backup is a line in the journal of its machine.

Within reach: `ThresholdRule` and `MonitoringStore::evaluate_series` judge any series above, below or absent. `Proxy::certificates` reads the certificate each name serves. `RelayGroup::failures` holds what each relay cannot deliver, and nothing reads it.

Missing:
- Objectives, rules and receivers in the definition, evaluated on the team's machines
- Rules that hold unless changed: unreachable route, late backup, ending certificate, full disk, dead job, stuck relay, process in a restart loop
- Probes of public routes from another machine
- PagerDuty, Slack and mail beside the webhook, by severity. Two commands for one probe end each other's alerts
- Silence, acknowledgement, a list of what fires and fired, and a heartbeat to an outside receiver
- Rehearsed restores on a schedule, with an alert when the last good one is too old

Needs [collection](#025-collection).

Done when a stopped database sends one message that names it and one when it returns, a skipped backup is reported, and the loss of the evaluator is reported from outside.

### [02.7]-[QUEUE_OPERATION]

A failed payout of a marketplace is deleted after seven days without anybody having seen it.

Works: jobs retry, keep their cause and become dead letters, which go after the retention of their queue. An operator can reach them with SQL alone.

Within reach: `Schema` in `messaging/jobs/postgres` has `statistics`, `dead_letters`, `replay`, `discard_dead`, `cancel`, `pause`, `seek`, `conflicts`, `resolve_conflict` and `route_to_version`. Each needs a request type in `deployment/requests.rs`, which gives it to CLI and MCP at once.

Missing:
- These operations by the address of a queue or stream
- What a draining worker waits for and how long it has left
- A dead letter that stays until its alert was delivered or a person released it

Done when an operator finds a failed payout by its order, reads the cause and replays it with its recorded steps, without SQL.

### [02.8]-[SINGLE_EFFECTS]

Shop, marketplace and ledger may charge a card once, whatever crashes in between.

Works: every SDK sends a job inside the app's transaction. In TypeScript, Python and Rust recorded steps are read back after a crash (`messaging/jobs/workflow.rs`). A key prevents a second job only while the first one is unfinished.

Within reach: `Delivery::complete_in_transaction`, `step_in_transaction` and `idempotency_key` commit app data with a job and name an outside effect alike on every attempt. Rust alone offers them, over SQL that workers of every language may call.

Missing:
- These three in TypeScript, Python and .NET
- A key that stays taken for a stated time after its job ended
- An unknown outcome for a step whose reply was lost, with the supplier's receipt and a lookup before any repeat
- Steps, signals, schedules and streams in .NET, and steps that run side by side

Done when a worker is killed at each point between a charge and its record, and the supplier's test account shows one charge per order.

### [02.9]-[DELIVERY]

All ten companies release from a merge, and reviewers open more than one change at a time.

Works: `zirbana delivery` takes a GitHub event, fetches the commit, evaluates the definition and applies the environment (`deployment/delivery.rs`, `infrastructure/code-hosts`). The workflow it generates installs no engine and passes the token of GitHub alone, so it runs on a prepared runner. GitHub learns nothing of the result. A second preview with a public route is refused while the first one is open.

Missing:
- A workflow that installs the pinned engine and signs in to suppliers and secret store with the identity of the run, which `cloud/accounts` accepts
- The plan as a comment, approval before `apply`, and the outcome as status and deployment of the commit
- Previews side by side, each with its own host name, ports, secrets and seeded data, and a command that lists and removes them
- A rollback that stands until a person releases it. The next merge applies the head again
- Apps whose files are in Git LFS

Needs [installation](#011-installation) and [secret sources](#013-secret_sources).

Done when a new GitHub-hosted runner releases a merge without a stored cloud key, the commit shows the outcome, and two open pull requests answer at two addresses.

### [02.10]-[HOST_UPKEEP]

A machine that runs for months needs patches, and a server rented over SSH has no firewall in front of it.

Works: the engine installs Docker, a login and its own units (`deployment/apply/hosts.rs`). It never updates or restarts a host. Provider firewalls exist for networks that Zirbana creates. A machine reached over SSH has none.

Within reach: `Machine::ensure_program` installs a package on six package managers, and `sysctl::reconcile` holds kernel settings (`hosts/machine`).

Missing:
- Security and Docker updates and the reboot they need, in a stated window and one machine at a time
- A firewall on the host from the same routes and operators as the provider's, which keeps the session that changes it
- Packages, files and kernel settings that a team states

Needs the [controller](#022-controller) for the window and [lasting routes](#016-lasting_routes) for the reboot.

Done when a pending kernel update is installed in its window, every app answers again, and a scan from outside finds the declared ports alone.

### [02.11]-[ROTATION]

After a colleague leaves, every company has to replace what that person could read.

Works: `state share` seals the state to the remaining readers. No login of a database, key-value store or bucket and no SSH key can be replaced, so the former reader keeps them all.

Within reach: `Server::reconcile` in `databases/valkey` accepts several passwords per user, and `Grant::former` in `storage/object-storage` keeps the old key beside the new one.

Missing:
- A record of the current and the former credential, and a `rotate` request that issues, moves consumers, retires and resumes
- A second PostgreSQL login per app, as a role has one password
- SSH keys of machines
- The account an object belongs to in its record. With the token of another account it looks deleted, and `destroy` forgets it

Done when every credential of an environment is replaced under load and no request fails.

## [03]-[DEVELOPMENT]

A developer sees a changed line run without a new image, in as many checkouts as the work needs, and tests against every service the app uses.

All ten companies work this way every day. The phase completes none of them and shortens every other one.

### [03.1]-[EDITING]

Works: `up` runs each app against its real services and keeps their data. It watches nothing. Each edit is another `up`, with a new image, a stopped and started container and every `release` task again (`deployment/development/start.rs`).

Within reach: `Docker::upload_archive` in `containers/docker` puts files into a running container. The build recipe already separates dependencies from source (`Steps` in `containers/build/definition.rs`).

Missing:
- An image with the dependencies, into which changed files go, and a process that reloads or restarts
- A new image when a dependency or build input changes, and the running one as long as the new one fails
- Changes of schema, settings and definition in a running session
- `release` tasks that run when their own input changed
- One process outside its container under a debugger, reached by the others. `exec` sets no `PORT` and starts in the project folder

Done when an edit in a Node, Python, .NET and Rust app answers without a new image, and a failed build leaves the last good version running.

### [03.2]-[SESSIONS]

Works: `up` prints the addresses once everything has ended, and nothing before. It reports no later crash and no logs. One `identity()` in any app refuses the session of all apps. Apps get no telemetry variables in a session (`deployment/application/container.rs`).

Within reach: `Dependencies::needed` selects what one app uses, as `exec` does. `Build.observer` reports each build step. `OtlpReceiver`, its store and viewer in `observability/telemetry` form a local dashboard that `up` never starts. `Client::status` in `hosts/leases` lists every session and its holders.

Missing:
- `up app:shop` with what it depends on, and a refusal that stops its own app alone
- Builds, pulls and starts as they happen, then the logs of all apps, crashes and restarts
- Traces, logs and errors of each app in the dashboard, with checkout, session and process
- Containers of `local(...)` reachable from the browser

Done when a new developer sees at every moment what `up` waits for, and finds the exception of a failed request in the dashboard.

### [03.3]-[CHECKOUTS]

Agents and people work in several checkouts of one backend at once.

Works: each checkout has its own services, volumes and credentials. The declared `port` of a process is also its port on the computer, so two checkouts cannot serve at once, and neither can two apps that both state 8080 (`infrastructure/placement/resources.rs`). No command resets local data.

Within reach: `Server::dump`, `Server::recover` and `copy_dataset` copy a live database and a `kv()` server.

Missing:
- Addresses per checkout and app, apart from the port the program listens on
- Data of one checkout in another, and a reset to an empty or seeded state
- Removal of images that no checkout needs. Every edit leaves one

Done when two checkouts of the example serve side by side in one browser, the second with a copy of the first one's data.

### [03.4]-[FIXTURES]

Works: TypeScript, Python and .NET tests get an isolated PostgreSQL database with the declared schema, roles and extensions (`deployment/development/fixtures.rs`). It holds no queue, so a test cannot call `send`. Each test process starts a server of its own.

Within reach: the lease protocol decodes every kind of request. `MemoryQueue` in `messaging/jobs` runs a handler without a database, and `Fixture` in `databases/postgres` serves Rust.

Missing:
- Buckets, caches, `kv()`, queues and streams with the access of the deployed app
- A running app with its dependencies and its address
- One server for all processes of a test run
- The start of Docker or the Mac guest, as `up` does it
- A Rust fixture from the same call

Done when the suite of an app with a queue, a bucket and a cache runs in parallel processes against one set of servers and leaves nothing behind.

### [03.5]-[LANGUAGES]

The brief names four languages. No company depends on one of them, so this entry waits for the others.

Works: definitions in TypeScript and Python, app readers in five targets, named SQL queries in Node and Python. A payload arrives without a type outside Rust.

Within reach: `Project::from_json` compiles a document from any program, and no command accepts one. `statements::describe` in `databases/postgres` returns the types of a query without a language. `zirbana-resources` and the .NET package read a connection in a library that has no definition.

Missing:
- Definitions in C# and Rust, and a document as input for programs that create tenants or cells
- Named queries in Rust and .NET
- Message types on a queue, checked by sender and receiver
- Shared connection types for TypeScript and Python libraries

Done when a C# team declares, deploys and tests a backend with a typed queue without a file in another language.

## [04]-[MANY_MACHINES]

A team releases at any hour and loses any one machine, and its customers notice neither.

The shop is complete: it stands a traffic peak, and [single effects](#028-single_effects) and [recovery](#017-recovery) carry its payments and holds. Ledger has its outbox and recovery to a moment and waits for partner certificates and cells. Marketplace keeps its live sessions through a release and waits for payment events.

### [04.1]-[PRIVATE_PATHS]

AI product sends work from a web machine to a GPU host at another supplier. Ledger and tenant SaaS may not send customer data unencrypted.

Works: an app reaches a database on another machine over a declared network, a peering or a mesh that both machines already joined (`infrastructure/placement/network.rs`). The engine tests the address from the app's own network first. Only a mesh encrypts, and nothing says so. An app can call a process of another app only on the same machine.

Within reach: `Peers::create_enrollment_key` in `networking/mesh-networks` issues a single-use key for Tailscale and NetBird, and `Supplier<Peer>` removes a machine.

Missing:
- Process references that work across machines
- An encrypted path between any two machines of an environment: enrollment, removal, and a network that needs no account
- Names and certificates for private routes. A private route on a machine with a mesh alone is applied and served nowhere
- A plan that names each path that carries data unencrypted

Done when a web app at one supplier calls a worker and a database at another, a capture between them shows no plain text, and a removed machine reaches neither.

### [04.2]-[ENTRANCES]

Works: one Traefik on the machine that `ingress` names serves all routes and orders certificates over HTTP (`deployment/ingress`). Its keys are in a volume of that machine, and nobody learns of a failed renewal. Without that machine every route is down, and apps on healthy machines cannot be released. `networking/dns` proves each record at the authoritative servers of five suppliers.

Within reach: `ZoneClient::present_challenge` publishes an ACME challenge beside other values. `ZoneProvider::create` and `Zone::delegation` make a zone and name the records its parent needs.

Missing:
- The same routes on several machines, and records that leave a lost one
- Certificates ordered, renewed and stored by the engine, with wildcards and domains that customers bring
- The visitor's address and scheme behind a tunnel or another proxy

Needs the [controller](#022-controller).

Done when the machine of one entrance is switched off and requests continue at the other, and a certificate renews while one entrance is down.

### [04.3]-[LOST_MACHINES]

Works: placement solves which machine runs what, spreads copies over zones and refuses with amounts (`infrastructure/placement/scheduling`). A lost SSH machine is emptied by the next `apply` that a person runs. A cloud machine that hangs counts as available as long as its supplier says it runs. Machines have no order among each other, so one `apply` can stop several to resize them.

Missing:
- Detection by the controller from more than one place, and copies started elsewhere
- Drain, replacement and resize of one machine after another, with capacity ready first
- A replacement under the same name, with its disks
- A returning machine that serves nothing before it matches the last release

Needs the [controller](#022-controller), [storage](#015-storage) and [entrances](#042-entrances).

Done when one of three machines loses power at night, every route answers from the other two, and in the morning a new machine has taken its place.

### [04.4]-[JUDGED_RELEASES]

Shop and developer platform find out from customers that a release is broken. Marketplace cuts live sessions with each one.

Works: a release starts all copies beside the old ones and switches each app once. Open connections get `keep.stop.within`, then they are cut. After the switch nothing is measured. A checkout deployed to a second environment reuses the image in a shared `registry`, except for Rust apps and builds with a cache (`containers/build/definition.rs`).

Within reach: `Proxy::restore` returns the earlier routes. `observability/telemetry` compares the latency and errors of two deployments.

Missing:
- A period after the switch in which errors, latency or restarts return the app to its predecessor
- Batches, for apps that cannot run twice at once because of memory, a GPU or a volume
- A time to drain connections apart from the time to stop
- The release of one environment as the input of another, with that environment's settings, routes and approval

Needs [collection](#025-collection).

Done when a release that fails one request in twenty goes back by itself, and a chat connection opened before it lives for its stated time.

### [04.5]-[SCHEMA_UNDER_LOAD]

Marketplace, tenant SaaS, shop and developer platform change tables that never rest.

Works: `databases/postgres/schema` compares catalogs, shows each statement with the locks PostgreSQL took in a trial, builds indexes concurrently and validates constraints later. A rename counts as a drop and a creation, and approving it loses the data. An approval covers a kind of change for the whole database. Rows and grants in the schema folder reach the trial server alone, and nothing says so. Any schema change ends the possibility to roll back.

Within reach: `Server::repack` rewrites a table online, and `vacuum_priorities` lists what needs it (`databases/postgres/maintenance.rs`).

Missing:
- Renames that keep the object, and approval for one object at a time
- Removal that waits until no running or kept release reads the object
- Backfills in committed ranges that report progress and resume
- Rollback across additions that the earlier release tolerates
- Sizes, disk needs and a window for long work, partitions that are made and retired, and indexes rebuilt after an extension update
- Refusal or application of rows and grants in the folder

Done when a column of a large table is renamed and filled under load, no query waits longer than the stated lock time, and both releases work until the old one is gone.

### [04.6]-[DATABASE_CONTINUITY]

Ledger must return to a moment. Shop and marketplace must take orders while their database machine is gone.

Works: each instance has one server. `READ_URL` always leads to it, as `reader` is empty wherever an endpoint is built. The bundled image holds pgBackRest, and nothing calls it. Statistics already read archiver, slots and lag.

Missing:
- Base copies and continuous WAL, recovery to a chosen time, and the latest recoverable moment as a sampled value
- A standby on another machine under a stated policy, and readers sent to it by lag
- Failover that fences the old primary first and names the commits that can be missing
- Upgrades to the next major version, as the image holds one
- A server moved to another machine of the environment

Needs [storage](#015-storage), the [controller](#022-controller) and [private paths](#041-private_paths).

Done when a table dropped at 14:03 is back as of 14:02, and a killed primary is replaced by its standby with a report of what was acknowledged and not copied.

### [04.7]-[QUEUES_ACROSS_MACHINES]

Works: the relay moves committed messages between databases of one machine. Its `Binding` in `deployment/worker.rs` holds a port and no host.

Within reach: `OutboxRelay::with_destination` in `messaging/jobs` accepts any PostgreSQL server that it can reach, with TLS.

Missing:
- Delivery between machines and to a hosted database
- A relay that reads its routes from the queues of the database, as they already state them
- A queue moved to another database with its receipts, steps, delays and positions

Needs [private paths](#041-private_paths).

Done when shop and mail run on two machines whose connection fails for an hour, and every receipt is sent once afterwards.

### [04.8]-[BUILD_CAPACITY]

A release of the shop competes with its customers for the same processors.

Works: images are built on the machines that serve the app, without a shared cache (`deployment/application/image.rs`).

Within reach: `Build.cache` in `containers/build` reads and writes a cache in the registry and needs a caller alone. `Builder::connect` accepts any BuildKit. `Client::copy` in `containers/registry` moves an image with its attestations to another repository.

Missing:
- A builder of its own: a machine, this computer or an address
- The cache beside the declared `registry`
- Images kept in the registry while a release needs them, and removed afterwards
- A copy into the registry of another environment

Done when a clean runner releases during a peak without using a serving machine, and rebuilds only the layers that changed.

### [04.9]-[SCALING]

The shop has peaks, media pipeline has queues of uploads, and AI product pays for each idle GPU.

Works: a process has a fixed number of copies, or one per machine. `Schedule` in `infrastructure/placement` answers how many copies fit where.

Missing:
- A range of copies with a target for processor, requests or age of queued work
- Machines from a template, up to a stated number, quota and price
- One owner of the number of copies between release and scaling, and removal that drains

Needs [collection](#025-collection), [entrances](#042-entrances) and [lost machines](#043-lost_machines).

Done when ten times the load adds copies and a machine, both go afterwards, no request fails, and the stated price holds.

## [05]-[CUSTOMERS_AND_PARTNERS]

A team lets its customers sign in, upload, pay and be notified, and exchanges signed events with its partners, through its definition.

Marketplace, mobile backend and developer platform are complete. Tenant SaaS is complete in one region.

### [05.1]-[BROWSER_FILES]

Mobile backend and media pipeline take uploads that no app process should carry.

Works: `bucket()` gives each app a key of its own on SeaweedFS (`storage/object-storage`). `public: true` opens a bucket that the internet cannot reach, as a route leads to a process or container alone. The app's endpoint is an internal name, and a signed URL carries it.

Within reach: `BucketSpec.versioned` keeps versions, and no field sets it.

Missing:
- Routes to buckets, and the public address among the values of the app
- Allowed browser origins, signed uploads in parts and signed downloads
- A second copy of each object on another disk

Needs [program values](#012-program_values) and [entrances](#042-entrances).

Done when a phone uploads a video straight to the bucket, resumes after losing its connection, and the download link ends when stated.

### [05.2]-[INCOMING_EVENTS]

Marketplace and shop learn from their payment supplier that money moved.

Works: an app can take a webhook at its own route and `send` a job in its transaction. The inbox in `messaging/jobs/postgres` accepts a message once by its ID and digest. Nothing checks a signature.

Missing:
- A receiver at a declared route that checks the original bytes against the supplier's signature, stores and answers
- Delivery to the queue of each subscribed app, once per event
- Replay of stored events and backfill of missed ones from the supplier
- The same receiver on a laptop, with events that can be sent again

Needs [single effects](#028-single_effects).

Done when the shop is stopped for an hour during test payments and afterwards handles each event once.

### [05.3]-[OUTGOING_EVENTS]

Developer platform sells signed webhooks to its customers.

Within reach: `Webhook` in `observability/monitoring` queues, retries, sends an idempotency key and classifies answers. It is unsigned and knows alerts alone.

Missing:
- Endpoints per customer, with filter, signing keys that overlap, retries and suspension
- Signatures of the Standard Webhooks format, one event ID for all attempts
- Delivery history that a customer can read and replay
- Refusal of private and internal addresses as targets

Needs [queue operation](#027-queue_operation).

Done when a customer's endpoint returns after a day, receives each event once in effect, and checks it with a published library.

### [05.4]-[MESSAGES]

Mobile backend pushes through APNs and FCM. Shop, marketplace and tenant SaaS send mail.

Works: nothing sends, and nothing captures a message on a laptop.

Within reach: `networking/dns` publishes and proves MX, TXT and CAA records, and a definition can state none.

Missing:
- Mail through a selected supplier, with its domain records, bounces and suppressed addresses
- Push through APNs and FCM, with expired subscriptions removed
- Sending inside the transaction of the app, and one receipt for all attempts
- Captured messages in a local session, readable and repeatable. SMS follows with the first company that needs it

Needs [single effects](#028-single_effects).

Done when the same code shows a mail in the local session and delivers it in production, and a bounced address gets no second one.

### [05.5]-[PAYMENTS_AND_METERING]

Marketplace pays sellers, shop retries payments, developer platform bills by use.

Works: a recorded step repeats a charge under the same key where the supplier accepts one. Nothing else exists.

Missing:
- A charge whose intent commits with the order and which finds the supplier's receipt after a lost reply
- Payouts under the same rule
- Usage by customer, meter and period, submitted once and compared with the invoice
- Products and prices as declared objects, and test accounts for local sessions

Needs [incoming events](#052-incoming_events) and [single effects](#028-single_effects).

Done when a process dies after the supplier accepted a payment, and one charge and one payout follow, and a month of recorded use equals its invoice.

### [05.6]-[IDENTITY]

Tenant SaaS cannot sell without SSO and SCIM. Mobile backend signs in native clients.

Works: `identity()` compiles and generates readers with issuer, audience and client. Then it refuses the whole environment (`infrastructure/placement/services/assignment.rs`). An image of Zitadel is pinned.

Missing:
- A provider on the team's machines with its own database, key, route and mail sender, whose users are durable data
- Clients per app and environment, with redirects taken from routes and native callbacks
- Organizations that connect their own directory, SCIM, passkeys and machine clients
- A hosted provider behind the same values, and a directory for tests

Needs [program values](#012-program_values), [recovery](#017-recovery) and [messages](#054-messages).

Done when a customer connects its own directory without help, and a person removed there loses access within the stated time.

### [05.7]-[ACCESS_RULES]

Developer platform sells keys with limits, ledger admits partners by certificate, and mobile backend is open to abuse.

Works: a route matches a host and a path prefix. The proxy knows no limit, client certificate or authorization (`Middleware` in `networking/reverse-proxy/traefik/configuration.rs`).

Missing:
- Budgets per key, customer or address, with a stated answer when the counter is gone
- Customer keys that are issued, expire and are revoked, and verified before the app with their owner passed on
- A private authority, client certificates per route, and revocation
- Rules against known attacks, and bans

Needs [entrances](#042-entrances), as all of them share the counters.

Done when a revoked key is refused at every entrance within the stated time, one customer's burst leaves the others as fast as before, and a partner without a certificate never reaches the app.

### [05.8]-[OPERATOR_ACCESS]

Tenant SaaS and ledger show auditors who could and did act on production.

Works: whoever holds the state credential and key can read and change everything. A record names no person. `connect` opens a database with the app's own password. Short-lived SSH certificates work through an agent.

Within reach: `ServerSpec::logins` in `databases/postgres` creates further logins with chosen rights.

Missing:
- People and groups from a directory who view, deploy or administer one environment
- Logins to a database or shell that end by themselves
- The person in every record, and a log of releases, sessions and secret reads
- Events of apps in the same log, written in their transaction, and an export under a lock for its retention

Needs the [controller](#022-controller), which stands between people and state, and [identity](#056-identity).

Done when an auditor asks who opened the production database in March and gets names, times and ends of access.

## [06]-[SUPPLIER_CHOICE]

A team puts each store at the supplier it chooses, sees what each app costs, and moves a store later without losing a write.

This is the promise of the brief that changing suppliers keeps the request of the app. No company is completed by it alone. Tenant SaaS and ledger need it before they go to regions.

### [06.1]-[HOSTED_POSTGRES]

Works: `databases/managed-databases` orders, resizes, restores and removes servers at RDS, Cloud SQL, Azure and DigitalOcean. No order was ever sent to a real account. A definition prices all four and deploys DigitalOcean alone, without schema, queues, streams or new extensions, and open to every address (`deployment/hosted.rs`).

Within reach: the same library takes a private network, allowed sources, standby nodes and disk size, lists backups and creates a server from one or from a moment. The deployment passes none of it.

Missing:
- Who reaches a server, by default the machines of its environment
- All four suppliers, with a pooler where the supplier has none and an administrator the engine draws and records
- Schema, queues and streams on a hosted server, compared on a server the engine starts elsewhere. Queues need PostgreSQL 19
- A database that the team runs elsewhere, by address and secret
- One trial of each operation on a real account

Needs [private paths](#041-private_paths).

Done when the same backend deploys at each of the four with one changed line, and a scan from outside finds every server closed.

### [06.2]-[HOSTED_STORES]

Works: `storage/object-storage` creates, marks, changes and removes buckets at S3, R2, Spaces and B2. The definition accepts three of them and refuses to deploy.

Within reach: `databases/managed-databases` orders and restores Valkey at DigitalOcean.

Missing:
- A key per app that opens its own bucket alone, which no supplier module issues
- Bucket names that differ between environments
- Buckets as changes with record, plan and removal
- Hosted `cache()` and `kv()`, with a server per request where a supplier has one login

Done when an app moves its uploads to R2 by one line in one environment, and its key opens no other bucket.

### [06.3]-[MOVES]

Works: every move of a store is refused, also between two servers of one machine.

Within reach: `copy_dataset`, `Server::recover` and the parallel transfers of `storage/object-storage` copy one state. None follows later writes.

Missing:
- One order for every store: prepare, copy, follow, stop writers, compare, switch, keep the source
- PostgreSQL by logical replication, with sequences, large objects and queues. `kv()` with expirations, buckets with versions and metadata
- A plan with the length of the pause and the last step that can be undone

Needs [database continuity](#046-database_continuity) and [queues across machines](#047-queues_across_machines).

Done when a database under load moves to a hosted server and back, writers pause for the stated time, and both sides hold the same rows.

### [06.4]-[EXISTING_ACCOUNTS]

The brief replaces Terraform. A team that arrives with an account has to begin with what is there.

Works: `existing` and `adopt` take one object by its ID, after a plan that lists what the account holds.

Within reach: `Supplier::survey` and `Stock::survey` in `cloud` list everything in an account with its owner and need a command alone. `AssumeRole` in `cloud/accounts/aws.rs` reaches a role in another account.

Missing:
- A command that lists an account and writes declarations for it
- Accounts by name, each with its kind of login. A second AWS account needs stored keys today
- Types of a supplier that Zirbana has no model for, with plan, drift and removal

Done when an account with ten servers, a network and a zone becomes a definition whose first plan changes nothing.

### [06.5]-[SPEND]

Media pipeline sells renditions and AI product sells answers. Both must know what one costs.

Works: a plan prices machines and databases, and one unpriced disk makes the total unknown. `cost` reads the bill of whole accounts at AWS, Azure and DigitalOcean (`cloud/costs`).

Within reach: `Catalog::storage_prices` in `cloud/compute` prices disks at three suppliers. The Google export in `cloud/costs/charges/google.rs` lacks the name of its table.

Missing:
- Prices of disks, addresses, buckets, zones and traffic, and the difference that a resize or removal makes
- Charges joined with recorded objects, by app and environment, with the rest named
- A budget with a forecast and an alert, checked in the plan
- Cost per unit of use, joined with [metering](#055-payments_and_metering)

Needs [alerts](#026-alerts) for the budget.

Done when a month's bill equals the sum of its apps and a named rest, and the alert comes before the limit.

## [07]-[DATA_AND_COMPUTE]

A team takes in events, media and model work beyond what one database and one processor hold.

Analytics is complete after the first two entries, AI product after search, GPU hosts, sandboxes and model gateway, media pipeline after GPU hosts and media delivery.

### [07.1]-[SHARED_STREAMS]

Analytics ingests, device fleet reports, AI product indexes what changed.

Works: `stream()` keeps a history in PostgreSQL with durable positions (`messaging/jobs`). The declaring app alone can read it. A consumer that falls behind retention continues after the gap, and only a counter knows.

Missing:
- Named streams that several apps read, each at its own position, from a time or a record
- A lost span reported to its consumer, with a choice to stop
- Changes of declared tables as a stream, from a consistent copy and then in commit order
- A log broker behind the same calls for volumes that PostgreSQL does not hold

Needs [collection](#025-collection) to show lag.

Done when three apps read one stream, one of them is stopped past retention and names the span it lost, and a second index starts from a table's full content.

### [07.2]-[COLUMNAR_STORE]

Works: nothing. The nearest is an app from the ClickHouse image, without a login per app, an archive or access from another machine.

Missing:
- A ClickHouse request with database and login per app, declared schema, retention and archive
- Ingestion from a stream that records its position with the rows, so that a repeated batch changes no total
- Rollups and time series, and exports with a manifest and a cut-off
- Replicas on several machines, and a hosted choice

Needs [storage](#015-storage) and [shared streams](#071-shared_streams).

Done when ingestion is killed and repeated at any point, and an export and its source agree on every count.

### [07.3]-[SEARCH_INDEXES]

Works: the bundled PostgreSQL image holds pgvector, VectorChord and BM25 text search (`images/postgres`). An app fills them itself.

Missing:
- An index declared over tables, filled from their changes with a recorded position
- A second version built beside the first and exchanged with it
- Qdrant and Meilisearch with a key per app, for indexes that outgrow PostgreSQL

Needs [shared streams](#071-shared_streams).

Done when an index with new dimensions replaces the old one while queries continue, and a deleted row is in neither.

### [07.4]-[GPU_HOSTS]

Works: placement counts GPUs, and each copy gets fixed NVIDIA devices (`containers/docker/devices.rs`). On a new machine nothing installs driver or toolkit, so it is bought first and refused afterwards.

Within reach: `Machine::ensure_program` in `hosts/machine` installs packages.

Missing:
- Driver, toolkit and device list on a new host, or a refusal before the order
- The model and memory of a card, and its partitions, as a requirement
- Model files on a volume, present before the process is ready

Needs [storage](#015-storage) and [private paths](#041-private_paths).

Done when a GPU machine ordered by the plan answers from a declared model without a login to it.

### [07.5]-[SANDBOXES]

AI product runs code that its users or models wrote.

Works: containers that expire and leases with limits (`containers/docker/expiry.rs`, `hosts/leases`). Neither separates hostile code from the host.

Missing:
- A sandbox an app creates, writes to, runs in and ends, on gVisor or Kata
- Limits for memory, processors, time and outbound addresses
- Snapshots, and prepared ones for a fast start
- A hosted choice behind the same calls

Needs [private paths](#041-private_paths) and [scaling](#049-scaling).

Done when a hostile program reaches neither another sandbox nor the metadata address of its machine, and ends at its limit.

### [07.6]-[MODEL_GATEWAY]

Works: nothing. An app calls each supplier with its own key.

Missing:
- One endpoint for hosted and self-run models, with access per app
- Choice by price, capability and region, and another model until the first token is out
- A budget reserved before the call and settled with the supplier's count

Needs [access rules](#057-access_rules) and [GPU hosts](#074-gpu_hosts).

Done when a supplier fails and answers continue from another, and a customer's budget ends calls at its limit.

### [07.7]-[MEDIA_DELIVERY]

Works: a Cloudflare Tunnel with one rule for caching (`networking/edge`).

Missing:
- An edge in front of bucket routes, with rules by path and purge
- Signed playback for all segments under a path, checked at the edge
- The bucket closed to everybody but the edge

Needs [browser files](#051-browser_files).

Done when a film plays from the edge under a grant that ends as stated, and the same segment without one is refused.

## [08]-[REGIONS]

A team runs separate copies of its backend in several regions behind one name, keeps each customer's data where it promised, and continues when a region is lost.

Tenant SaaS and ledger are complete.

### [08.1]-[CELLS]

Works: each environment has its own machines, stores and secrets. Nothing relates two environments, and each restates what they share. A program can create them, as a definition is code.

Missing:
- One declaration for many cells, with what differs
- A release that proceeds cell by cell and stops at the first that fails its judgment
- Commands and reports over all cells

Needs [judged releases](#044-judged_releases).

Done when a release reaches twenty cells in order, stops at a broken one, and leaves the rest on the earlier version.

### [08.2]-[TENANT_ROUTING]

Missing:
- One host name whose requests reach the cell of a tenant by a verified claim
- A tenant moved between cells with its database, files, queue and audit log

Needs [cells](#081-cells), [identity](#056-identity) and [moves](#063-moves).

Done when a tenant moves to another region during work, and its users notice the stated pause alone.

### [08.3]-[RESIDENCY]

Works: `cloud/compute` knows the region of what it orders. A machine reached over SSH cannot state where it stands.

Missing:
- Regions a store, app or tenant may use, for primary, replicas, archives, telemetry and temporary copies
- A plan that refuses a violation, and a look at what exists that finds one

Needs [drift](#023-drift).

Done when an archive bucket in another region is refused before anything is created.

### [08.4]-[REGIONAL_LOSS]

Works: nothing. All stores of an environment are where its machines are.

Missing:
- Standbys and copies in a second region, at a stated distance behind
- One decision that fences the lost region, promotes the other and moves the name
- A list of acknowledged entries that are missing, reconciled before the first region returns

Needs [database continuity](#046-database_continuity), [entrances](#042-entrances) and [hosted stores](#062-hosted_stores).

Done when a region is cut off under load, the ledger accepts entries elsewhere, and every entry is accounted for after its return.

## [09]-[DEVICES]

A company connects devices it does not hold in its hands, believes what they report, and updates them in stages.

Device fleet is complete.

### [09.1]-[DEVICE_MESSAGES]

Works: routes are HTTP. `IngressRule` in `networking/virtual-networks` can open any port at four providers, and no field asks for it.

Missing:
- Routes for TCP, TLS and UDP
- An MQTT broker as a service, with topic rights bound to the identity of a device
- Messages appended to a stream before the device gets its acknowledgement

Needs [entrances](#042-entrances) and [shared streams](#071-shared_streams).

Done when ten thousand simulated devices report through a broker restart, and the stream holds every acknowledged message.

### [09.2]-[DEVICE_CREDENTIALS]

Missing:
- A certificate for each device from the company's authority, renewed by the device
- Revocation that ends existing sessions
- A device replaced under its old identity

Needs [access rules](#057-access_rules) for the authority.

Done when a stolen device is revoked and its open connection ends within the stated time.

### [09.3]-[DEVICE_UPDATES]

Within reach: `containers/registry` packs plain files for several platforms under one digest and attaches documents to it.

Missing:
- Signed artifacts for a group of devices, delivered in stages
- Installed, failed and unknown versions, and a stop at a stated share of failures
- A return to the earlier artifact where the device can

Needs [device credentials](#092-device_credentials).

Done when a faulty update stops at its first stage, and the rest of the fleet never sees it.

## [10]-[APART]

No company of the brief needs these. Each waits for the event that brings it in.

| [INDEX] | [CAPABILITY]                                        | [EVENT]                                               |
| :-----: | :-------------------------------------------------- | :---------------------------------------------------- |
|  [01]   | Kubernetes, K3s and hosted compute                  | Team that must run in a cluster it does not own       |
|  [02]   | OVHcloud, Scaleway, Vultr, Linode                   | Team that orders there. `ssh` runs their servers      |
|  [03]   | SQS, Pub/Sub, Service Bus, Cloudflare Queues        | Consumer that already reads from one                  |
|  [04]   | GitLab and Forgejo                                  | Team whose code is there                              |
|  [05]   | Feature flags                                       | Release that must differ by customer                  |
|  [06]   | Signed images, scans and their policy               | Audit that asks for evidence beyond the digest        |
|  [07]   | Relationship authorization                          | Rights an app cannot keep in its own tables           |
|  [08]   | Google Cloud Storage and Azure Blob for app buckets | App that needs one. Both serve state and backups      |
|  [09]   | ElastiCache, Memorystore, Upstash, cluster mode     | Cache larger than one server                          |
|  [10]   | RFC 2136, zone transfer, DNSSEC                     | Domain that must stay on a company's own name servers |
|  [11]   | Provider load balancers, private endpoints, Envoy   | Traffic that several entrances cannot take            |
|  [12]   | RustFS, Garage, Neon, Supabase                      | Guarantee that a supported supplier lacks             |

Kubernetes has one trace in the code, the refused value `cluster` of `scheduling`. The brief names clusters as a target, so the first of these events decides whether it stays there.
