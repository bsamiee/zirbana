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

Each company stands at the phase that closes its last gap, and phases without one complete no company alone. All ten need phases 1 and 2, as a backend that cannot be recovered or watched serves none of them. Phase 4 precedes customers and data, as sign-in, payments and event stores must survive the same releases and lost machines as the apps. Phase 3 runs beside phase 2, and phases 5, 6 and 7 run beside each other.

Entries of a phase proceed in parallel unless one names another under `Needs`. `Within reach` lists library operations that already do a part of the work, and that no definition, command or tool uses for it. They need a caller and no new mechanism, so they can precede the rest of their phase. Paths start at `crates/` unless they name a repository root, and `deployment/` means `infrastructure/deployment/`. Decisions that bind this work stand in the [designs](design/).

## [01]-[ONE_MACHINE]

Teams install Zirbana, deploy the app they already have to one machine, and have app and data back after losing that machine.

Shop and developer platform can run their core here (web, worker, database, queue, cache) while somebody watches. Every company is still held back, as nobody learns of a failure without looking for it.

### [01.1]-[INSTALLATION]

Every team, delivery runner and agent begins with an engine from a public registry and a first definition.

Works: `.github/workflows/release.yml` builds the engine for Linux and Apple silicon with its npm, PyPI and NuGet packages. No version was ever published. Commands refuse a folder without a definition.

Within reach: fixtures find their project from any folder below it (`source_root` in `deployment/development/fixtures.rs`). Commands look in the current folder alone.

Missing:
- First version on npm, PyPI, NuGet and GitHub. npm accepts the workflow only for packages that exist, so their owner publishes each once by hand
- Libraries on crates.io, for which the workflow has no step, each without clients that its user does not call
- `init`, which finds the apps of a repository by the files that builds read, and writes a definition for this computer and one machine
- Version range between engine and SDK. They refuse each other unless equal (`Version` in `definition/project/project.rs`)
- Commands from the folder of an app

Done when a person with an existing Node or Python app, Docker and a server reaches its page at a public name without cloning this repository.

### [01.2]-[PROGRAM_VALUES]

Teams deploy programs that already read `DATABASE_URL` or `STRIPE_API_KEY`, and images they did not write. Marketplace and shop share one payment key between web and worker.

Works: apps read each connection, setting and secret as `ZIRBANA_<KEY>` (`definition/project/names.rs`), directly or through a generated reader. Containers and daemons take plain text in `env`. Processes can get one kind of reference, the internal address of another process on their machine.

Within reach: `infrastructure/provisioning/execution.rs` hands typed outputs from one change to another and keeps secret ones out of every record. Containers that need a database URL lack a reference that states it.

Missing:
- Variable names that a program expects, per app and process, filled from a connection field, setting, secret or text
- Secrets shared by apps, under the name their store uses. Each app needs its own copy
- Secrets and connection fields in containers and daemons, which start after what they refer to
- References to a public URL, bucket address or machine address, and text that joins them and stays secret if a part is
- Plain settings with another value on the developer's computer

Done when an unmodified third-party image runs against a declared database under the variable names of its own documentation, and a plan shows where each value comes from without printing a secret.

### [01.3]-[SECRET_SOURCES]

Teams without Doppler export every secret in the shell of each developer and runner.

Works: `secret()` reads the environment of the engine's process, or the Doppler project named after the backend (`accounts::doppler`). Local sessions never ask Doppler. Selecting Doppler turns off the cloud logins of the computer for all but the state store (`deployment/accounts/requirements.rs`).

Within reach: `cloud/accounts` signs in to AWS, Google Cloud and Azure with logins that their secret stores accept. `Readers::seal` and `StateKey::open` in `infrastructure/state` seal a file to named people.

Missing:
- Sealed file in the repository, for teams that want no further account
- AWS Secrets Manager, Google Secret Manager, Azure Key Vault and OpenBao beside Doppler, and an existing Doppler project by name
- Same source for `up`, `exec`, `plan` and `apply`
- Separate sources for app values, supplier logins and state, each read by the operation that needs it

Done when a second developer runs `up` and a clean runner runs `apply` from the declared source, with no secret in either shell.

### [01.4]-[BUILDS]

Media pipeline needs `ffmpeg`, AI product needs native libraries, and companies with internal packages need a token during installation. Each has to build outside Zirbana.

Works: Node with four package managers, Python with uv, .NET, Rust, static files and images by digest (`containers/build/ecosystems`), from the exact working tree and with one digest for equal inputs. `secrets` of a source names the token of a private package registry, which install and build steps read and which stays out of image, definition and provenance.

Within reach: `Application.images` replaces the base images and has no field in the definition. `Builder::solve` accepts any Dockerfile.

Missing:
- System packages, base images and a team's own Dockerfile as a source
- Python projects locked by pip or Poetry
- Build secrets while a .NET project is read, for a project SDK from a private feed
- Workspace packages that the pnpm root alone uses, left out of the sources of an app
- Faults in the folder of one app that hold back that app alone. They fail the plan of every app that needs a build

Done when an app with a private package, `ffmpeg` and its own Dockerfile deploys, and image, registry and state hold no trace of the token.

### [01.5]-[STORAGE]

Ledger, analytics and every team with a growing database need data on a disk of stated size. AI product keeps model files beside a process, and media pipeline keeps scratch space.

Works: declared disks are ordered, grown, captured and attached (`deployment/storage.rs`) and stay blank devices. All data lives on the root disk, whose size cannot be stated. Deployed processes keep files only in folders that their image declares as volumes, and the state records which process copy, container or service owns each of these volumes on which machine (`deployment/record.rs`). Each service reserves a fixed amount of memory (`infrastructure/placement/catalog.rs`). Containers have no limit, and placement does not count them.

Within reach: `BlockDevice::observe` in `hosts/machine/facts/storage.rs` finds an attached disk on its host. `BootDisk` in `cloud/compute` holds size, type and throughput, and orders leave it at its defaults. `containers/docker` mounts volumes and limits memory and processors.

Missing:
- Declared disks that are formatted, mounted at boot and grown together with their filesystem
- Declared volumes on a disk, mounted in processes, containers and service instances, with placement that keeps them together
- Memory, processors, settings and volume per service instance
- Limits for containers, counted by placement
- `destroy` that deletes the volumes of a declared container or of an app copy by name, which today only `docker volume rm` on their machine does

Done when PostgreSQL runs on a declared disk, the disk grows without a restart, and a replaced machine opens the same database from it.

### [01.6]-[LASTING_ROUTES]

Web processes of every company have to answer again after a crash or a reboot without a person.

Works: releases start their copies beside the old ones, prove that the proxy reaches them, switch the routes of the app and drain the old copies (`deployment/ingress.rs`, `networking/reverse-proxy`). Routes hold container addresses and ports that Docker assigned. Docker can assign others after a restart, and the next `apply` is the first to write the route again. Processes that hang keep their traffic.

Missing:
- Backend addresses that hold through a restart of container, Docker or machine
- Health checks at the proxy that take a copy out of service and let it return, and a restart for a process that hangs
- Updates of a routed container with a volume, which are refused

Done when a killed process, a restarted Docker and a rebooted machine each serve again without an `apply`, and a hung copy receives no request.

### [01.7]-[RECOVERY]

Archives that nobody can put into service protect no company. Ledger, marketplace and tenant SaaS answer for their data to others.

Works: timers on the machine archive PostgreSQL and `kv()` without a client, and `backup test` rehearses a restore in an isolated server (`deployment/continuity.rs`). No command returns an archive to service. `backup remove` deletes a chosen one. After a volume is lost, its service starts again only once `destroy --delete` gave its data up.

Within reach: `Server::recover` restores an archive beside the live database, and `Server::switch` exchanges both names in one transaction (`databases/postgres/docker/backup.rs`). `Engine::recover` puts an archive back into a `kv()` server and keeps its former data (`databases/valkey/container.rs`). `Capture::retain_until` in `storage/backup` locks an archive.

Missing:
- `backup restore` for databases and `kv()`, which shows what differs and pauses writers and relay for the exchange
- Former data that a restore keeps until a stated end
- Restores onto a new machine after the old one is gone
- Archives of declared volumes and buckets, and a warning for durable data without any
- Lock on archives, and a credential for deletion that writers do not hold
- Refusal of an archive older than the receipts of relayed messages, as restoring it can repeat or lose messages
- Volumes of an environment whose state is lost, opened without the passwords it held. `mark` takes back only the machines and disks under them

Done when the only machine is deleted at its supplier, and one `apply` and one restore bring back every app with the data of the last archive.

## [02]-[UNATTENDED_OPERATION]

Backends run, take each merge into production and call a person when they need one, while every laptop is closed.

Shops with steady traffic and developer platforms with their own key handling can run on one machine. Losing it is still an outage until a person acts, which holds back marketplace, ledger and tenant SaaS.

### [02.1]-[FOLLOWED_OPERATIONS]

People, agents and the controller below need to see what a run does and ask about it later.

Works: each change records its request and result at its address, and the next `apply` continues after an interruption (`infrastructure/provisioning`, `infrastructure/state`). Through MCP a client can follow each change as it starts and ends, and a failure states its class, its position and the next step.

Within reach: executions emit an `Event` for each change they start, order, complete and withhold, and `deployment/apply.rs` sends them to MCP and to a log that the CLI shows with `-v` alone. `requests::each` lists every request with the schema of its input, and `definition/bindings` generates SDK code from a schema.

Missing:
- Each change as it starts, waits and ends, in the CLI and the SDKs
- Identity of a run, by which another client follows, resumes or cancels it. Closing an MCP connection cancels its `apply`
- Schemas for answers and failures, and typed calls in TypeScript, Python and .NET in place of an exit status and text

Done when an agent starts an `apply` and loses its connection, and another client names the run, sees what it waits for and receives the typed result.

### [02.2]-[CONTROLLER]

Renewal, repair, scaling and the end of an interrupted release need something that acts after the client has left.

Works: machines run the outbox relay, backups and cleanup from an installed engine under systemd (`Duty` in `deployment/worker.rs`, `deployment/machines/bootstrap.rs`). None of them holds a definition, state access or a supplier login. Claims expire and change hands, saved plans run from another computer, and `Document::decode` reads a definition without Node or Python.

Missing:
- Controller on a machine of the team, with the deployed document, its own state key and the logins its work needs
- Interrupted releases that it finishes, and repairs of what the last release states
- Clients that hand their run over and leave
- Second controller that takes over the claim, and updates that a controller applies to itself

Needs [followed operations](#021-followed_operations) and [secret sources](#013-secret_sources).

Done when a laptop closes during an `apply` and the release completes, and when the controller's machine is stopped and another one continues.

### [02.3]-[DRIFT]

Ledger and tenant SaaS have to show that production is what was reviewed. Every team wants to know who changed the DNS record.

Works: `plan` shows databases and daemons field by field, and names a public route whose DNS records have to change. It shows nothing for loaded routes or a container changed in place, and `apply` repairs them without a word. `delivery drift` prints the plan and fails when it finds a difference (`deployment/delivery.rs`).

Within reach: `ZoneClient::plan` in `networking/dns`, `Bucket::changes` in `storage/object-storage`, `Proxy::loaded` in `networking/reverse-proxy` and the container comparison in `containers/docker` each name what differs.

Missing:
- Differences by field for every kind, with the declared, recorded and observed value
- Objects in an account that nothing declares
- Results that a person receives

Done when a DNS record and a container limit are changed by hand, and the next scheduled look reports both with their old and new values.

### [02.4]-[SCHEDULED_COMMANDS]

Ledger reconciles at night, analytics exports, marketplace pays sellers and developer platform closes usage periods.

Works: workers that a team writes run cron schedules with time zones and a rule for missed runs (`messaging/jobs/schedule.rs`). Definitions run a command for a release or a new database, never at a time.

Within reach: `Timing::Calendar` in `hosts/service-manager/schedule.rs` runs a program by cron pattern and zone under systemd and launchd, ends a run past its limit, catches up after a reboot and reports its next and last run. Daemons cannot state it.

Missing:
- Schedules for processes and daemons, with a time limit and rules for overlap and missed runs
- One record per due time with exit status and output, readable after its container is gone
- Processes and containers that run on request with the same record

Done when an export runs at 02:00 in Vienna with no client, a run missed during a reboot follows it once, and one command lists the last ten runs with their output.

### [02.5]-[COLLECTION]

Nobody can say what happened last night, as nothing is collected while no client is attached.

Works: `observability/telemetry` receives, stores and queries OTLP and keeps a sending queue across restarts. `metrics` takes one sample into a file on the operator's computer. Deployed apps get the variables of a declared collector, with headers whose values are secrets. `telemetry serve --otlp` passes on what it receives. Each copy of an app keeps one log file of 50 MB, and `logs` cannot reach a replaced one.

Within reach: `ServiceManager::logs` streams the journal of a daemon. `Schema::statistics` in `messaging/jobs` reads depth, age, lag and dead jobs in one query.

Missing:
- Collector on each machine for samples, container output, journals and declared Prometheus endpoints, with a queue that survives a restart
- Store that the whole team reads, with retention per signal by age and size from the definition, or a hosted receiver with its credential
- Logs that outlive container and release
- Requests, errors and latency per route, and samples of queues, daemons, certificates and hosted databases
- Age of each value, and a failed sample as a fact of its own

Needs [program values](#012-program_values) for the credential of a receiver.

Done when a colleague reads the log of a container that earlier releases replaced, and compares the latency of each route before and after that release.

### [02.6]-[ALERTS]

Every company needs a call when a route, a backup or a payout fails.

Works: `observability/monitoring` probes HTTP, TCP and TLS, evaluates availability and burn rates, and delivers to a webhook until it is accepted. `alert` in an environment states a limit on a stored metric, and `telemetry alert` judges it for each series. All of it runs once for each `telemetry slo` or `telemetry alert` that a person starts. Failed backups are a line in the journal of their machine.

Within reach: `Proxy::certificates` reads the certificate that each name serves. `RunningRelay::failures` holds what each relay cannot deliver, and nothing reads it.

Missing:
- Objectives and receivers in the definition, and evaluation on the team's machines
- Rules that hold unless changed: unreachable route, late backup, ending certificate, full disk, dead job, stuck relay, process in a restart loop
- Probes of public routes from another machine
- PagerDuty, Slack and mail beside the webhook, by severity
- Silence, acknowledgement, a list of what fires and fired, and a heartbeat to an outside receiver
- Rehearsed restores on a schedule, with an alert when the last good one is too old

Needs [collection](#025-collection).

Done when a stopped database sends one message that names it and one when it returns, a skipped backup is reported, and the loss of the evaluator is reported from outside.

### [02.7]-[QUEUE_OPERATION]

Failed payouts of a marketplace are deleted after seven days by default, without anybody having seen them.

Works: jobs retry, keep their cause and become dead letters, which go after the retention of their queue. Operators can reach them with SQL alone.

Within reach: `Schema` in `messaging/jobs/postgres` has `statistics`, `dead_letters`, `replay`, `discard_dead`, `cancel`, `pause`, `seek`, `conflicts`, `resolve_conflict` and `route_to_version`. Each needs a request type in `deployment/requests.rs`, which gives it to CLI and MCP at once.

Missing:
- These operations by the address of a queue or stream
- What a draining worker waits for and how long it has left
- Dead letters that stay until their alert was delivered or a person released them

Done when an operator finds a failed payout by its order, reads the cause and replays it with its recorded steps, without SQL.

### [02.8]-[SINGLE_EFFECTS]

Shop, marketplace and ledger may charge a card once, whatever crashes in between.

Works: every SDK sends a job inside the app's transaction. Recorded steps are read back by name after a crash, also side by side and inside one another (`messaging/jobs/workflow.rs`). Steps, signals, schedules and streams are the same in TypeScript, Python, .NET and Rust. Keys prevent a second job only while the first one is unfinished.

Within reach: `Delivery::complete_in_transaction`, `step_in_transaction` and `idempotency_key` commit app data with a job and name an outside effect alike on every attempt. Rust alone offers them, over SQL that workers of every language may call.

Missing:
- Those operations in TypeScript, Python and .NET
- Keys that stay taken for a stated time after their job ended
- Unknown outcome for a step whose reply was lost, with the supplier's receipt and a lookup before any repeat
- Records that name the enclosing step, so that an inner step can share its name with a later one

Done when a worker is killed at each point between a charge and its record, and the supplier's test account shows one charge per order.

### [02.9]-[DELIVERY]

All ten companies release from a merge, and reviewers open more than one change at a time.

Works: `zirbana delivery` takes a GitHub event, fetches the commit, evaluates the definition and applies the environment (`deployment/delivery.rs`, `infrastructure/code-hosts`). Its generated workflow installs no engine and passes GitHub's token alone, which needs a prepared runner. GitHub learns nothing of the result. While one preview with a public route is open, the next one is refused.

Missing:
- Workflow that installs the pinned engine and signs in to suppliers and secret store with the identity of the run, which `cloud/accounts` accepts
- Plan as a comment, approval before `apply`, and the outcome as status and deployment of the commit
- Previews side by side, each with its own host name, ports, secrets and seeded data, and a command that lists and removes them
- Rollbacks that stand until a person releases them. The next merge applies the head again
- Apps whose files are in Git LFS

Needs [installation](#011-installation) and [secret sources](#013-secret_sources).

Done when a new GitHub-hosted runner releases a merge without a stored cloud key, the commit shows the outcome, and pull requests open at the same time each answer at their own address.

### [02.10]-[HOST_UPKEEP]

Machines that run for months need patches, and servers reached over SSH have no firewall in front of them.

Works: the engine installs Docker, a login and its own units (`deployment/apply/hosts.rs`). It never updates or restarts a host. Provider firewalls exist for networks that Zirbana creates.

Within reach: `Machine::ensure_program` installs a package with six package managers, and `sysctl::reconcile` holds kernel settings (`hosts/machine`).

Missing:
- Security and Docker updates and the reboot they need, in a stated window and one machine at a time
- Host firewall from the same routes and operators as the provider's, which keeps the session that changes it
- Packages, files and kernel settings that a team states

Needs the [controller](#022-controller) for the window and [lasting routes](#016-lasting_routes) for the reboot.

Done when a pending kernel update is installed in its window, every app answers again, and a scan from outside finds the declared ports alone.

### [02.11]-[ROTATION]

After a colleague leaves, every company has to replace what that person could read.

Works: `state share` seals the state to the remaining readers. No login of a database, key-value store or bucket and no SSH key can be replaced, so the former reader keeps them all.

Within reach: `Server::reconcile` in `databases/valkey` accepts more than one password per user, and `Grant::former` in `storage/object-storage` keeps the old key beside its successor.

Missing:
- Records of the current and the former credential, and a `rotate` request that issues, moves consumers, retires and resumes
- Second PostgreSQL login per app, as a role has one password
- SSH keys of machines

Done when every credential of an environment is replaced under load and no request fails.

## [03]-[DEVELOPMENT]

Developers see a changed line run without a new image, in as many checkouts as the work needs, and test against every service the app uses.

All ten companies work this way every day. This phase completes none of them and shortens every other phase.

### [03.1]-[EDITING]

Works: `up` runs each app against its real services and keeps their data. It follows edits of the source, definition and schema folders, and the old processes serve on when one fails. Each edit still takes a new image, a stopped and started container and, for a changed app, its `release` tasks again (`deployment/development/edits.rs`).

Within reach: `Docker::upload_archive` in `containers/docker` puts files into a running container. Build recipes already separate dependencies from source (`Steps` in `containers/build/definition.rs`).

Missing:
- Images with the dependencies alone, into which changed files go, and processes that reload or restart
- New values of settings from the shell in a running session
- `release` tasks that run when their own input changed
- One process outside its container under a debugger, reached by the others

Done when an edit in a Node, Python, .NET and Rust app answers without a new image, and a failed build leaves the last good version running.

### [03.2]-[SESSIONS]

Works: `up` prints the addresses once everything runs, and what differs after each edit. Before that, it shows its steps with `-v` alone. It reports no later crash and no logs.

Within reach: `Dependencies::needed` selects what one app uses, as `exec` does. `Build.observer` reports each build step. `OtlpReceiver`, its store and its viewer in `observability/telemetry` form a local dashboard that `up` never starts. `Client::status` in `hosts/leases` lists every session and its holders.

Missing:
- `up app:shop` with what it depends on
- Builds, pulls and starts as they happen, then the logs of all apps, crashes and restarts
- Traces, logs and errors of each app in the dashboard, with checkout, session and process
- Containers of `local(...)` reachable from the browser, and some that end with the session

Done when a new developer sees at every moment what `up` waits for, and finds the exception of a failed request in the dashboard.

### [03.3]-[CHECKOUTS]

Agents and people work on one backend from many checkouts at once.

Works: each checkout has its own services, volumes and credentials. Processes publish their declared `port` on the computer, so a second checkout cannot serve beside the first, and apps that state the same port are refused (`infrastructure/placement/resources.rs`).

Within reach: `Server::dump`, `Server::recover` and `copy_dataset` copy a live database and a `kv()` server.

Missing:
- Addresses per checkout and app, apart from the port a program listens on
- Data of one checkout in another

Done when a second checkout of the example serves beside the first in one browser, with a copy of its data.

### [03.4]-[FIXTURES]

Works: TypeScript, Python and .NET tests get an isolated PostgreSQL database with the declared schema, roles and extensions (`deployment/development/fixtures.rs`). It holds no queue, so a test cannot call `send`. Each test process starts its own server.

Within reach: the lease protocol decodes every kind of request. `MemoryQueue` in `messaging/jobs` runs a handler without a database, and `Fixture` in `databases/postgres` serves Rust, also with a server that stops, crashes and starts again (`Isolation::Durable`).

Missing:
- Buckets, caches, `kv()`, queues and streams with the access of the deployed app
- Running apps with their dependencies and address
- One server for all processes of a test run
- Docker or the Mac guest started on demand, as `up` does it
- Rust fixtures from the generated resource
- Servers that keep their data through a stop or a crash, asked for in TypeScript, Python and .NET

Done when the suite of an app with a queue, a bucket and a cache runs in parallel processes against one set of servers and leaves nothing behind.

### [03.5]-[LANGUAGES]

TypeScript, Python, C# and Rust are the target languages of the brief. No company depends on one of them, so this entry waits for the others.

Works: definitions in TypeScript and Python, app readers in five targets, named SQL queries in Node and Python. `message` on a queue or stream states its type as a JSON Schema, and the readers of TypeScript, Python and C# apps give it to `send` and `job.payload` (`definition/configuration/messages.rs`).

Within reach: `Project::from_json` compiles a document from any program, and no command accepts one. `statements::describe` in `databases/postgres` returns the types of a query without a language. `zirbana-resources` and the .NET package read a connection in a library that has no definition.

Missing:
- Definitions in C# and Rust, and a document as input for programs that create tenants or cells
- Named queries in Rust and .NET
- Every query of an app with a repeated column or a clashing row type, named by one run of `generate`
- Messages checked against their declared type as they are sent and received, beyond what the type checker of an app sees
- Message schemas with `$ref` and `additionalProperties`, and typed connections for Rust, JavaScript and browser apps
- Shared connection types for TypeScript and Python libraries

Done when a C# team declares, deploys and tests a backend with a typed queue without a file in another language.

## [04]-[MANY_MACHINES]

Teams release at any hour and lose any one machine, and their customers notice neither.

Shop is complete: it stands a traffic peak, and [single effects](#028-single_effects) and [recovery](#017-recovery) cover its payments and holds. Ledger has its outbox and recovery to a moment, and waits for partner certificates and cells. Marketplace keeps its live sessions through a release and waits for payment events.

### [04.1]-[PRIVATE_PATHS]

AI product sends work from a web machine to a GPU host at another supplier. Ledger and tenant SaaS may not send customer data unencrypted.

Works: apps reach a database on another machine over a declared network, a peering or a mesh that both machines already joined (`infrastructure/placement/network.rs`). The engine tests each address from the app's own network first. Only a mesh encrypts, and no plan says so. Apps can call a process of another app on the same machine alone.

Within reach: `Peers::create_enrollment_key` in `networking/mesh-networks` issues a single-use key for Tailscale and NetBird, and `Supplier<Peer>` removes a machine.

Missing:
- Process references that work across machines
- Encryption between any machines of an environment: enrollment, removal, and a network that needs no account
- Names and certificates for private routes, which answer plain HTTP to callers that resolve the name themselves
- Plans that name each path that carries data unencrypted

Done when a web app at one supplier calls a worker and a database at another, a capture between them shows no plain text, and a removed machine reaches neither.

### [04.2]-[ENTRANCES]

Works: one Traefik on the machine that `ingress` names serves all routes and orders certificates over HTTP (`deployment/ingress`). Its keys are in a volume of that machine, and nobody learns of a failed renewal. Without that machine every route is down, and apps on healthy machines cannot be released. `networking/dns` proves each record at the authoritative servers of five suppliers.

Within reach: `ZoneClient::present_challenge` publishes an ACME challenge beside other values. `ZoneProvider::create` and `Zone::delegation` make a zone and name the records its parent needs.

Missing:
- Same routes on more than one machine, and records that leave a lost one
- Certificates ordered, renewed and stored by the engine, with wildcards and domains that customers bring
- Address and scheme of a visitor behind a tunnel or another proxy

Needs the [controller](#022-controller).

Done when the machine of one entrance is switched off and requests continue at the other, and a certificate renews while one entrance is down.

### [04.3]-[LOST_MACHINES]

Works: placement solves which machine runs what, spreads copies over zones and refuses with amounts (`infrastructure/placement/scheduling`). Lost SSH machines are emptied by the next `apply` that a person runs. Cloud machines that hang count as available as long as their supplier says they run. Machines have no order among each other, so one `apply` can stop all of them to resize them.

Missing:
- Detection by the controller from more than one place, and copies started elsewhere
- Drain, replacement and resize of one machine after another, with capacity ready first
- Replacement under the same name, with its disks
- Volumes of app copies and containers on a declared machine that never answers again, given up by name
- Returning machines that serve nothing before they match the last release

Needs the [controller](#022-controller), [storage](#015-storage) and [entrances](#042-entrances).

Done when one machine of an environment loses power at night, every route answers from the others, and in the morning a new machine has taken its place.

### [04.4]-[JUDGED_RELEASES]

Shop and developer platform learn from customers that a release is broken. Marketplace cuts live sessions with each one.

Works: releases start all copies beside the old ones and switch each app once. Open connections get `keep.stop.within`, then they are cut. After the switch nothing is measured. Deploying one checkout to a second environment reuses the image in a shared `registry`.

Within reach: `Proxy::restore` returns the earlier routes. `observability/telemetry` compares latency and errors between deployments. `ServerSpec::unserved_copies` in `databases/postgres` counts the copies for which a server has no direct connection, which is the size of a batch. `deployment/apply/releases.rs` starts all copies at once.

Missing:
- Observation after the switch, in which errors, latency or restarts return the app to its predecessor
- Batches, for apps that cannot run twice at once because of memory, a GPU, a volume or database connections
- Time to drain connections apart from the time to stop
- Release of one environment as the input of another, with that environment's settings, routes and approval

Needs [collection](#025-collection).

Done when a release that fails one request in twenty goes back by itself, and a chat connection opened before it lives for its stated time.

### [04.5]-[SCHEMA_UNDER_LOAD]

Marketplace, tenant SaaS, shop and developer platform change tables that never rest.

Works: `databases/postgres/schema` compares catalogs, shows each statement with the locks PostgreSQL took in a trial, builds indexes concurrently and validates constraints later. Renames count as a drop and a creation, and approving one loses the data. Approval covers a kind of change for the whole database. Any schema change ends the possibility to roll back.

Within reach: `Server::repack` rewrites a table online, and `vacuum_priorities` lists what needs it. Both are in `databases/postgres/maintenance.rs`.

Missing:
- Renames that keep the object, and approval for one object at a time
- Removal that waits until no running or kept release reads the object
- Backfills in committed ranges that report progress and resume
- Rollback across additions that the earlier release tolerates
- Sizes, disk needs and a window for long work
- Partitions that are made and retired

Done when a column of a large table is renamed and filled under load, no query waits longer than the stated lock time, and both releases work until the old one is gone.

### [04.6]-[DATABASE_CONTINUITY]

Ledger must return to a moment. Shop and marketplace must take orders while their database machine is gone.

Works: each instance has one server. `READ_URL` always leads to it, as `reader` is empty wherever an endpoint is built. pgBackRest is in the bundled image, and nothing calls it. Statistics already read archiver, slots and lag.

Missing:
- Base copies and continuous WAL, recovery to a chosen time, and the latest recoverable moment as a sampled value
- Standby on another machine under a stated policy, and readers sent to it by lag
- Failover that fences the old primary first and names the commits that can be missing
- Upgrades to the next major version, as the image holds one
- Servers moved to another machine of the environment

Needs [storage](#015-storage), the [controller](#022-controller) and [private paths](#041-private_paths).

Done when a table dropped at 14:03 is back as of 14:02, and a killed primary is replaced by its standby with a report of what was acknowledged and not copied.

### [04.7]-[QUEUES_ACROSS_MACHINES]

Works: the relay moves committed messages between databases of one machine. It reads its routes from the queues of its source and follows a changed destination without a restart. `OutboxRelay::with_destination` in `messaging/jobs` accepts the login of any PostgreSQL server with TLS, and `Login` in `deployment/worker.rs` gives it a port without a host. A plan that parts a queue from a sender that stays is refused (`Schedule::parted` in `infrastructure/placement`).

Missing:
- Delivery between machines and to a hosted database
- Queues moved to another database with their receipts, steps, delays and positions

Needs [private paths](#041-private_paths).

Done when shop and mail run on separate machines whose connection fails for an hour, and every receipt is sent once afterwards.

### [04.8]-[BUILD_CAPACITY]

Shop releases compete with customers for the same processors.

Works: images are built on the machines that serve the app, without a shared cache (`deployment/application/image.rs`).

Within reach: `Build.cache` in `containers/build` reads and writes a cache in the registry and lacks nothing but a caller. `Builder::connect` accepts any BuildKit. `Client::copy` in `containers/registry` moves an image with its attestations to another repository.

Missing:
- Builders apart from the serving machines: another machine, this computer or an address
- Cache beside the declared `registry`
- Registries over HTTP whose tokens come from another address, and the Docker of the computer that runs `up` set for a declared one
- Images kept in the registry while a release needs them, and removed afterwards
- Copies into the registry of another environment

Done when a clean runner releases during a peak without using a serving machine, and rebuilds only the layers that changed.

### [04.9]-[SCALING]

Shop has peaks, media pipeline has queues of uploads, and AI product pays for each idle GPU.

Works: processes have a fixed number of copies, or one per machine. `Schedule` in `infrastructure/placement` answers how many copies fit where.

Missing:
- Ranges of copies with a target for processor, requests or age of queued work, from zero for a worker
- Machines from a template, up to a stated number, quota and price
- One owner of the number of copies between release and scaling, and removal that drains

Needs [collection](#025-collection), [entrances](#042-entrances) and [lost machines](#043-lost_machines).

Done when ten times the load adds copies and a machine, both go afterwards, no request fails, and the stated price holds.

## [05]-[CUSTOMERS_AND_PARTNERS]

Teams let their customers sign in, upload, pay and be notified, and exchange signed events with partners, through their definition.

Marketplace, mobile backend and developer platform are complete. Tenant SaaS is complete in one region.

### [05.1]-[BROWSER_FILES]

Mobile backend and media pipeline take uploads that no app process should carry.

Works: `bucket()` gives each app its own key on SeaweedFS or RustFS (`storage/object-storage`). `public: true` opens a bucket that the internet cannot reach, as routes lead to processes and containers alone. Apps know their bucket by an internal name, which a signed URL would contain.

Within reach: `BucketSpec.versioned` keeps versions, and no field sets it.

Missing:
- Routes to buckets, and the public address among the values of the app
- Signed uploads in parts and signed downloads
- Second copy of each object on another disk

Needs [program values](#012-program_values) and [entrances](#042-entrances).

Done when a phone uploads a video straight to the bucket, resumes after losing its connection, and the download link ends when stated.

### [05.2]-[INCOMING_EVENTS]

Marketplace and shop learn from their payment supplier that money moved.

Works: apps can take a webhook at their own route and `send` a job in their transaction. The inbox in `messaging/jobs/postgres` accepts a message once by its ID and digest. Nothing checks a signature.

Missing:
- Receiver at a declared route that checks the original bytes against the supplier's signature, stores and answers
- Delivery to the queue of each subscribed app, once per event
- Replay of stored events and backfill of missed ones from the supplier
- Same receiver on a laptop, with events that can be sent again

Needs [single effects](#028-single_effects).

Done when the shop is stopped for an hour during test payments and afterwards handles each event once.

### [05.3]-[OUTGOING_EVENTS]

Developer platform sells signed webhooks to its customers.

Within reach: `Webhook` in `observability/monitoring` queues, retries, sends an idempotency key and classifies answers. It is unsigned and knows alerts alone.

Missing:
- Endpoints per customer, with filter, signing keys that overlap, retries and suspension
- Signatures of the Standard Webhooks format, and one event ID for all attempts
- Delivery history that a customer can read and replay
- Refusal of private and internal addresses as targets

Needs [queue operation](#027-queue_operation).

Done when a customer's endpoint returns after a day, handles each event once, and checks it with a published library.

### [05.4]-[MESSAGES]

Mobile backend pushes through APNs and FCM. Shop, marketplace and tenant SaaS send mail.

Works: nothing sends, and nothing captures a message on a laptop.

Within reach: `networking/dns` publishes and proves MX, TXT and CAA records, and a definition can state none.

Missing:
- Mail through a selected supplier, with its domain records, bounces and suppressed addresses
- Push through APNs and FCM, with expired subscriptions removed
- Sending inside the transaction of the app, and one receipt for all attempts
- Captured messages in a local session, readable and repeatable

Needs [single effects](#028-single_effects).

Done when the same code shows a mail in the local session and delivers it in production, and a bounced address gets no second one.

### [05.5]-[PAYMENTS_AND_METERING]

Marketplace pays sellers, shop retries payments, developer platform bills by use.

Works: recorded steps repeat a charge under the same key where the supplier accepts one. Nothing else exists.

Missing:
- Charges whose intent commits with the order and which find the supplier's receipt after a lost reply
- Payouts under the same rule
- Usage by customer, meter and period, submitted once and compared with the invoice
- Products and prices as declared objects, and test accounts for local sessions

Needs [incoming events](#052-incoming_events) and [single effects](#028-single_effects).

Done when a process dies after the supplier accepted a payment, one charge and one payout follow, and a month of recorded use equals its invoice.

### [05.6]-[IDENTITY]

Tenant SaaS cannot sell without SSO and SCIM. Mobile backend signs in native clients.

Works: `identity()` compiles and generates readers with issuer, audience and client. Then an app that requests it is held back (`deployment/hosted.rs`). Zitadel is pinned as an image and never started.

Missing:
- Provider on the team's machines with its own database, key, route and mail sender, whose users are durable data
- Clients per app and environment, with redirects taken from routes and native callbacks
- Organizations that connect their own directory, SCIM, passkeys and machine clients
- Hosted provider behind the same values, and a directory for tests

Needs [program values](#012-program_values), [recovery](#017-recovery) and [messages](#054-messages).

Done when a customer connects its own directory without help, and a person removed there loses access within the stated time.

### [05.7]-[ACCESS_RULES]

Developer platform sells keys with limits, ledger admits partners by certificate, and mobile backend is open to abuse.

Works: routes match a host and a path prefix. The proxy knows no limit, client certificate or authorization (`Middleware` in `networking/reverse-proxy/traefik/configuration.rs`).

Missing:
- Budgets per key, customer or address, with a stated answer when the counter is gone
- Customer keys that are issued, expire and are revoked, and verified before the app with their owner passed on
- Private authority, client certificates per route, and revocation
- Rules against known attacks, and bans

Needs [entrances](#042-entrances), as all of them share the counters.

Done when a revoked key is refused at every entrance within the stated time, one customer's burst leaves the others as fast as before, and a partner without a certificate never reaches the app.

### [05.8]-[FAIR_WORK]

Developer platform, tenant SaaS, media pipeline and AI product share workers between customers, and one backlog delays all of them.

Works: workers lease by due time alone (`messaging/jobs/postgres/schema/jobs.sql`). Streams keep the order of a key. Queues know neither key groups nor priority.

Missing:
- Number at once and rate per customer, while other customers' jobs go on
- Priority within a queue
- Batches for handlers that work on many jobs in one call

Done when one customer enqueues a million jobs and the next customer's job starts as soon as on an empty queue.

### [05.9]-[OPERATOR_ACCESS]

Tenant SaaS and ledger show auditors who could and did act on production.

Works: whoever holds the state credential and key can read and change everything. Records name no person. `connect` opens a database with the app's own password. Short-lived SSH certificates work through an agent.

Within reach: `ServerSpec::logins` in `databases/postgres` creates further logins with chosen rights.

Missing:
- People and groups from a directory who view, deploy or administer one environment
- Logins to a database or shell that end by themselves
- Person in every record, and a log of releases, sessions and secret reads
- Events of apps in the same log, written in their transaction, and an export under a lock for its retention

Needs the [controller](#022-controller), which stands between people and state, and [identity](#056-identity).

Done when an auditor asks who opened the production database in March and gets names, times and ends of access.

## [06]-[SUPPLIER_CHOICE]

Teams put each store at the supplier they choose, see what each app costs, and move a store later without losing a write.

Changing suppliers while the app keeps its request is a promise of the brief. No company is completed by it alone. Tenant SaaS and ledger need it before they go to regions, and media pipeline needs the cost of a rendition.

### [06.1]-[HOSTED_POSTGRES]

Works: `databases/managed-databases` orders, resizes, restores and removes servers at RDS, Cloud SQL, Azure and DigitalOcean. Definitions price and deploy all four, without schema, queues, streams or extensions on a new server (`deployment/hosted.rs`). Each server admits the machines of its apps, and `admits` adds ranges and the computer that applies. RDS admits by the security groups you state.

Within reach: the same library takes a private network, standby nodes and disk size. No deployment passes any of it.

Missing:
- Pooler where the supplier has none, and a verified connection to Azure
- Security groups for RDS that admit the machines of its apps
- Password of the administrator for `existing` and `adopt` at Cloud SQL and Azure
- Schema, queues and streams on a hosted server. Queues need PostgreSQL 19
- Comparison of a declared schema in a scratch database on the hosted server, as [decided](design/postgresql.md#08-not_built)
- Removal of the server that a `backup restore` replaced, with `destroy --delete`. State keeps its ID (`deployment/continuity/restoration.rs`)
- Price of the new server in the plan of a `backup restore`, and how far back the log of its supplier reaches
- Restore of a deleted server, from the final backup of Cloud SQL or RDS or within the five days of Azure
- Databases that the team runs elsewhere, by address and secret
- One trial of each operation on a real account

Needs [private paths](#041-private_paths).

Done when the same backend deploys at each of the four with one changed line, and a scan from outside finds every server closed.

### [06.2]-[HOSTED_STORES]

Works: `storage/object-storage` creates, marks, changes and removes buckets at S3, R2, Spaces and B2. Definitions accept all but B2 and refuse to deploy.

Within reach: `databases/managed-databases` orders and restores Valkey at DigitalOcean.

Missing:
- Keys per app that open their own bucket alone, which no supplier module issues
- Bucket names that differ between environments
- Buckets as changes with record, plan and removal
- Hosted `cache()` and `kv()`, with a server per request where a supplier has one login

Done when an app moves its uploads to R2 by one line in one environment, and its key opens no other bucket.

### [06.3]-[MOVES]

Works: every move of a store is refused, also between servers of one machine.

Within reach: `copy_dataset`, `Server::recover` and the parallel transfers of `storage/object-storage` copy one state. None follows later writes.

Missing:
- One order for every store: prepare, copy, follow, stop writers, compare, switch, keep the source
- PostgreSQL by logical replication, with sequences, large objects and queues
- `kv()` with expirations, and buckets with versions and metadata
- Plans with the length of the pause and the last step that can be undone

Needs [database continuity](#046-database_continuity) and [queues across machines](#047-queues_across_machines).

Done when a database under load moves to a hosted server and back, writers pause for the stated time, and both sides hold the same rows.

### [06.4]-[EXISTING_ACCOUNTS]

Teams that replace Terraform arrive with an account and have to begin with what is there.

Works: `existing` and `adopt` take one object by its ID, after a plan that lists what the account holds. With `mark`, `adopt` takes back an object whose environment lost its state. Orders of machines, disks, networks and databases follow the published interfaces of their suppliers, and none was ever sent to a real account.

Within reach: `Supplier::survey` in `cloud/accounts` and `Stock::survey` in `cloud/compute` list everything in an account with its owner, and only a first adoption calls them. `AssumeRole` in `cloud/accounts/aws.rs` reaches a role in another account.

Missing:
- Command that lists an account and writes declarations for it
- Accounts by name, each with its kind of login. Another account cannot use the login of the computer
- Resources that Zirbana has no model for, with plan, drift and removal
- Orders into a targeted capacity reservation at AWS
- Quotas that the boot disk and public address of a new machine take
- Quotas of growing disks, images, IOPS and throughput

Done when an account with ten servers, a network and a zone becomes a definition whose first plan changes nothing.

### [06.5]-[SPEND]

Media pipeline sells renditions and AI product sells answers. Both must know what one costs.

Works: plans price machines, disks and databases, and one object without a price makes the total unknown. `cost` reads the bill of whole accounts at AWS, Azure, DigitalOcean and Google Cloud (`cloud/costs`). Neither was ever compared with a real bill.

Missing:
- Prices of addresses, buckets, IOPS and throughput of disks, zones and traffic, and the difference that a resize or removal makes
- Charges joined with recorded objects, by app and environment, with the rest named
- Budget with a forecast and an alert, checked in the plan
- Cost per unit of use, joined with [metering](#055-payments_and_metering)

Needs [alerts](#026-alerts) for the budget.

Done when a month's bill equals the sum of its apps and a named rest, and the alert comes before the limit.

## [07]-[DATA_AND_COMPUTE]

Teams take in events, media and model work beyond what one database and one processor hold.

Analytics is complete with streams and the columnar store. AI product needs search, GPU hosts, sandboxes and the model gateway. Media pipeline needs GPU hosts, media delivery and [spend](#065-spend). [Browser files](#051-browser_files) and [access rules](#057-access_rules) of phase 5 precede media delivery and the model gateway.

### [07.1]-[SHARED_STREAMS]

Analytics ingests, device fleet reports, AI product indexes what changed.

Works: `stream()` keeps a history in PostgreSQL with durable positions (`messaging/jobs`). Its declaring app alone can read it. Consumers that fall behind retention continue after the gap, and only a counter knows.

Missing:
- Named streams that many apps read, each at its own position, from a time or a record
- Lost spans reported to their consumer, with a choice to stop
- Changes of declared tables as a stream, from a consistent copy and then in commit order
- Log broker behind the same calls for volumes that PostgreSQL does not hold

Needs [collection](#025-collection) to show lag.

Done when a consumer that was stopped past retention names the span it lost, the other readers of its stream miss nothing, and a new index starts from the full content of a table.

### [07.2]-[COLUMNAR_STORE]

Works: nothing. Nearest is an app from the ClickHouse image, without a login per app, an archive or access from another machine.

Missing:
- ClickHouse as a request, with database and login per app, declared schema, retention and archive
- Ingestion from a stream that records its position with the rows, so that a repeated batch changes no total
- Rollups and time series, and exports with a manifest and a cut-off
- Replicas on further machines, and a hosted choice

Needs [storage](#015-storage) and [shared streams](#071-shared_streams).

Done when ingestion is killed and repeated at any point, and an export and its source agree on every count.

### [07.3]-[SEARCH_INDEXES]

Works: the bundled PostgreSQL image holds pgvector, VectorChord and BM25 text search (`images/postgres`). Apps fill the indexes themselves.

Missing:
- Indexes declared over tables, filled from their changes with a recorded position
- Second version built beside the first and exchanged with it
- Qdrant and Meilisearch with a key per app, for indexes that outgrow PostgreSQL

Needs [shared streams](#071-shared_streams).

Done when an index with new dimensions replaces the old one while queries continue, and a deleted row is in neither.

### [07.4]-[GPU_HOSTS]

Works: placement counts GPUs, and each copy gets fixed NVIDIA devices (`containers/docker/devices.rs`). Nothing installs driver or toolkit on a new machine, so without them in its image it is bought first and refused afterwards.

Within reach: `Machine::ensure_program` in `hosts/machine` installs packages.

Missing:
- Driver, toolkit and device list on a new host, or a refusal before the order
- Model and memory of a card, and its partitions, as a requirement
- Model files on a volume, present before the process is ready

Needs [storage](#015-storage) and [private paths](#041-private_paths).

Done when a GPU machine ordered by the plan answers from a declared model without a login to it.

### [07.5]-[SANDBOXES]

AI product runs code that its users or models wrote.

Works: containers expire and leases have limits (`containers/docker/expiry.rs`, `hosts/leases`). Neither separates hostile code from its host.

Missing:
- Sandboxes that an app creates, writes to, runs in and ends, on gVisor or Kata
- Limits for memory, processors, time and outbound addresses
- Snapshots, and prepared sandboxes for a fast start
- Hosted choice behind the same calls

Needs [private paths](#041-private_paths) and [scaling](#049-scaling).

Done when a hostile program reaches neither another sandbox nor the metadata address of its machine, and ends at its limit.

### [07.6]-[MODEL_GATEWAY]

Works: nothing. Apps call each supplier with their own key.

Missing:
- One endpoint for hosted and self-run models, with access per app
- Choice by price, capability and region, and another model until the first token is out
- Budgets reserved before the call and settled with the supplier's count

Needs [access rules](#057-access_rules) and [GPU hosts](#074-gpu_hosts).

Done when a supplier fails and answers continue from another, and a customer's budget ends calls at its limit.

### [07.7]-[MEDIA_DELIVERY]

Works: routes can pass through Cloudflare Tunnel with one rule for caching (`networking/edge`).

Missing:
- Edge in front of bucket routes, with rules by path and purge
- Signed playback for all segments under a path, checked at the edge
- Buckets closed to everybody but the edge

Needs [browser files](#051-browser_files).

Done when a film plays from the edge under a grant that ends as stated, and the same segment without one is refused.

## [08]-[REGIONS]

Teams run separate copies of their backend in many regions behind one name, keep each customer's data where they promised, and continue when a region is lost.

Tenant SaaS and ledger are complete.

### [08.1]-[CELLS]

Works: each environment has its own machines, stores and secrets, and restates what it shares with others. Programs can create environments, as a definition is code. Nothing relates one to another.

Within reach: `RecordedAddress` in `definition/project/reference.rs` names an object of another backend with its environment and revision.

Missing:
- One declaration for many cells, with what differs
- Field of a definition that takes such an address, with the output read from the producer's state at that revision
- Record at the producer of who refers to an object, which keeps the object and its revision until the last reference is gone
- Releases that proceed cell by cell and stop at the first that fails its judgment
- Commands and reports over all cells

Needs [judged releases](#044-judged_releases).

Done when a release reaches twenty cells in order, stops at a broken one, and leaves the rest on the earlier version.

### [08.2]-[TENANT_ROUTING]

Works: nothing. Routes lead a host name to one environment.

Missing:
- One host name whose requests reach the cell of a tenant by a verified claim
- Tenants moved between cells with their database, files, queue and audit log

Needs [cells](#081-cells), [identity](#056-identity) and [moves](#063-moves).

Done when a tenant moves to another region during work, and its users notice the stated pause alone.

### [08.3]-[RESIDENCY]

Works: `cloud/compute` knows the region of what it orders. Machines reached over SSH cannot state where they stand.

Missing:
- Regions that a store, app or tenant may use, for primary, replicas, archives, telemetry and temporary copies
- Plans that refuse a violation, and a look at what exists that finds one

Needs [drift](#023-drift).

Done when an archive bucket in another region is refused before anything is created.

### [08.4]-[REGIONAL_LOSS]

Works: nothing. All stores of an environment are where its machines are.

Missing:
- Standbys and copies in a second region, at a stated distance behind
- One decision that fences the lost region, promotes the other and moves the name
- Acknowledged entries that are missing, listed and reconciled before the first region returns

Needs [database continuity](#046-database_continuity), [entrances](#042-entrances) and [hosted stores](#062-hosted_stores).

Done when a region is cut off under load, the ledger accepts entries elsewhere, and every entry is accounted for after its return.

## [09]-[DEVICES]

Companies connect devices that others hold in their hands, trust what those devices report, and update them in stages.

Device fleet is complete.

### [09.1]-[DEVICE_MESSAGES]

Works: routes are HTTP alone.

Within reach: `IngressRule` in `networking/virtual-networks` opens any port at four providers, and no field asks for one.

Missing:
- Routes for TCP, TLS and UDP
- MQTT broker as a service, with topic rights bound to the identity of a device
- Messages appended to a stream before the device gets its acknowledgement

Needs [entrances](#042-entrances) and [shared streams](#071-shared_streams).

Done when ten thousand simulated devices report through a broker restart, and the stream holds every acknowledged message.

### [09.2]-[DEVICE_CREDENTIALS]

Works: nothing. No crate issues a certificate.

Missing:
- Certificates for each device from the company's authority, renewed by the device
- Revocation that ends existing sessions
- Devices replaced under their old identity

Needs [access rules](#057-access_rules) for the authority.

Done when a stolen device is revoked and its open connection ends within the stated time.

### [09.3]-[DEVICE_UPDATES]

Within reach: `containers/registry` packs plain files for many platforms under one digest and attaches documents to it.

Missing:
- Signed artifacts for a group of devices, delivered in stages
- Installed, failed and unknown versions, and a stop at a stated share of failures
- Return to the earlier artifact where the device can

Needs [device credentials](#092-device_credentials).

Done when a faulty update stops at its first stage, and the rest of the fleet never sees it.

## [10]-[APART]

No company of the brief needs these capabilities. Each waits for the event that brings it in.

| [INDEX] | [CAPABILITY]                                        | [EVENT]                                              |
| :-----: | :-------------------------------------------------- | :--------------------------------------------------- |
|  [01]   | Kubernetes, K3s and hosted compute                  | Team that must run in a cluster it does not own      |
|  [02]   | OVHcloud, Scaleway, Vultr, Linode                   | Team that orders there, as `ssh` runs their servers  |
|  [03]   | SQS, Pub/Sub, Service Bus, Cloudflare Queues        | Consumer that already reads from one                 |
|  [04]   | GitLab and Forgejo                                  | Team whose code is there                             |
|  [05]   | SMS and feature flags                               | Company that names them                              |
|  [06]   | Signed images, scans and their policy               | Audit that asks for evidence beyond a digest         |
|  [07]   | Relationship authorization, child workflows         | Rights or runs that an app cannot keep in its tables |
|  [08]   | Google Cloud Storage and Azure Blob for app buckets | App that needs one, as both serve state and backups  |
|  [09]   | ElastiCache, Memorystore, Upstash, cluster mode     | Cache larger than one server                         |
|  [10]   | RFC 2136, zone transfer, DNSSEC                     | Domain that stays on a company's own name servers    |
|  [11]   | IPv6 in new subnets outside AWS, peering owners     | Network that a team cannot address otherwise         |
|  [12]   | Provider load balancers, private endpoints, Envoy   | Traffic beyond what entrances take                   |
|  [13]   | Garage, Neon, Supabase                              | Guarantee that a supported supplier lacks            |
|  [14]   | Public status page                                  | Customer that asks for one                           |

Clusters are a target in the scope of the brief, and the code has no trace of them.
