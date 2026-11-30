# [DELIVERY]

How a merged change reaches reality with no command a person types: the owners of delivery, the workflow file, CI's access, releases with their readiness gates, connection drain, structure changes and tasks, rollback, previews, scheduled drift, and cost.

## [01]-[RECONCILIATION]

Path from a declaration to reality:
1. Pull requests run `check`, which plans every environment, posts one plan, tests each changed app, and fails where the workflow file is stale
2. Merges to the default branch run each environment's release job, which plans and applies one operation graph across the units it changes
3. Daily maintenance jobs per environment plan every unit and report drift, and housekeeping on each host removes what expired
4. Failed operations block their dependents alone, independent branches finish, and every failure is reported together

Reconciliation is push, holding every GitOps property but pull, with no agent on a machine:
- Each person's computer or CI run reaches each machine and applies, and no agent on a machine polls a repository
- Every deploy peer read pushes: Kamal, Coolify, Dokploy, and Uncloud
- Resident pull agents (comin on each NixOS machine, Argo CD and Flux inside a cluster) fit no fixed baseline on a stock distribution
- Housekeeping runs on each host for what must happen between runs
- Local development, CI, and schedules call the engine with an environment name, and no step is written once per caller
- First applies run from a person's computer, since no CI identity exists before one

## [02]-[OWNERS]

Delivery is no crate of its own, since each part of it is a concept another crate holds whole:

| [INDEX] | [CRATE]      | [HOLDS]                                                                                               |
| :-----: | :----------- | :---------------------------------------------------------------------------------------------------- |
|  [01]   | `deployment` | Release kind: render, diff, batches, watch, bake, rollback, pins, superseded check                    |
|  [02]   | `state`      | Release manifests under each environment unit, and every release operation's journal entries          |
|  [03]   | `codegen`    | Workflow writer: the workflow file and `actions.lock` from the document, its action pins as constants |
|  [04]   | `cli`        | `zirbana ci <job>`: reads the event and the job's name, and refuses a stale workflow file             |
|  [05]   | `vendors`    | GitHub's and Doppler's generated clients: secrets, environments, issues, compares, dispatches         |

- Release operations are operations of the plan graph, journaled once in their units' journals, and no second record of a release's operations exists
- `cargo xtask bump` rewrites each action pin as it rewrites image pins, through `vendors`' `bump` binary, which reads each tag's commit with GitHub's generated client

## [03]-[WORKFLOW_FILE]

One generated GitHub Actions file, `.github/workflows/zirbana.yml`, holds a job per environment and per kind of effect. It is in YAML because GitHub reads no other form, it is generated output no person edits, and it is no workflow builder:

| [INDEX] | [JOB]                    | [TRIGGER]                                          | [DOES]                                                  |
| :-----: | :----------------------- | :------------------------------------------------- | :------------------------------------------------------ |
|  [01]   | `check`                  | Pull request and merge group                       | Plans, tests changed apps, checks the file              |
|  [02]   | `preview`                | Pull request                                       | Reconciles the pull request's copy, removes it at close |
|  [03]   | `release-<environment>`  | Merge after its prior job, or the relay's dispatch | Releases its environment, resumes a waiting operation   |
|  [04]   | `maintain-<environment>` | Daily, at the minute of the repository's id        | Drift issue, tried restores, certificate renewals       |
|  [05]   | `rollback`               | `workflow_dispatch` with `environment`, `release`  | `zirbana rollback`                                      |
|  [06]   | Outside probe            | Schedule, where a zone is not at Cloudflare        | Probes every route from `ubuntu-slim`                   |

Jobs and runners:
- Each job runs `zirbana ci <job>`, so each job's logic is the engine's and one entry serves every caller
- Jobs hold one `runs-on` each, so each environment's release takes a job of its own
- Release jobs run in the order `environments` lists, each starting once the one before ends whatever its outcome, so no failure holds another's units
- Release jobs run on their environment's `github.runner()` daemon, which serves that environment alone, else on a hosted runner of their machines' architecture
- `maintain-<environment>` always runs on a hosted runner or a machine made for it, never under a `github.runner()`, since a tried restore there runs on the machine it protects
- Release, preview, and rollback jobs hold `concurrency` with `queue: max`, `rollback` in its environment's group
- GitHub keeps up to 100 pending runs of one group, first in first out by when each began waiting, which need not be commit order
- So the release's own superseded check orders releases, and no queue does
- Hosted jobs name `ubuntu-26.04`, or `ubuntu-26.04-arm` where every machine is arm64, and never `ubuntu-latest`, which moves
- `ubuntu-24.04` holds Docker 28.0.4, which refuses API 1.53
- Pull requests from a fork get a comment that each plans once a maintainer pushes it, since a fork's job holds no secret
- GitHub disables a public repository's scheduled workflow after 60 days with no activity, so the relay enables it again through the GitHub App

Writing the file:
- `generate` writes the file and `.github/workflows/actions.lock`, and writes both again when an environment or a runner changes
- `check` refuses a pull request whose file differs from what `generate` writes, and no file app code reads is committed for it to compare
- `generate` serializes through `serde-saphyr` from `serde` records, each job's steps whole with no anchor or alias
- `serde_yaml_ng` and `serde_yml` fail advisories
- Each `uses:` is `<action>@<commit>` with its tag as a comment, which GitHub's parser reads with no error
- `actions.lock` holds each action's tag, commit, `owner_id`, and `repo_id` from the same pins, so no extension runs and a repository requiring a lockfile accepts it
- Gate reads each workflow file snapshot with `@actions/workflow-parser`

## [04]-[CI_ACCESS]

CI's credentials are written by Zirbana's own clients, each a resource of the unit its lifecycle follows:

| [INDEX] | [SECRET_STORE]                 | [CI_HOLDS]                                                 |
| :-----: | :----------------------------- | :--------------------------------------------------------- |
|  [01]   | `doppler.project()` in `forms` | Repository secret `DOPPLER_TOKEN`, a workplace Admin's     |
|  [02]   | Either                         | Repository secret `ZIRBANA_AGE_KEY`, CI's own age identity |
|  [03]   | Either                         | Repository secret of the state vendor's credential         |

- Each is a resource of `account`, since a repository secret serves every job
- GitHub keeps environment secrets of a private repository off its Free plan, so no CI credential sits in a GitHub environment
- GitHub's generated client writes each secret sealed to the repository's public key by `crypto_box`'s sealed box, the libsodium form GitHub takes
- Every other credential, each machine's key among them, is read from the secret store by name

CI jobs that reach a machine join the backend's tailnet first, by Tailscale's workload identity federation under CI's tag: through `tailscale/github-action` on a hosted runner, and on a `github.runner()` by a `tailscaled` of the job's own in userspace mode, since the action replaces the host's. Each job then reaches a machine over its one SSH connection, as every caller does, under the tailnet policy's Tailscale SSH rule `accept` for CI's tag.

Engine makes one GitHub App through GitHub's manifest flow at the first apply, a resource of `account`:
- Manifest flow ends in a person's browser, and its conversion answers the App's id, key, and webhook secret once, sealed as creation-only outputs
- App is installed on the definition's repository, holding its settings, contents, Actions workflows, secrets, and variables, environments, and issues
- Relay and outside probe make installation tokens from it

`github.runner()` is a daemon its environment's machine keeps:
- It registers once by a registration token its environment unit reads through the App
- It registers as `config.sh --unattended --replace --labels zirbana-<environment>`
- Just-in-time configurations serve one job and need a repository administrator's credential on the machine at every restart
- It is refused in a public repository, since GitHub states a pull request can compromise a self-hosted runner persistently

## [05]-[RELEASES]

Each release is one address of kind `release` in its environment's unit, `<id>`, its manifest an immutable object `releases/<id>`:
- Manifest holds revision, tree, document hash, artifacts, member image digests, settings' values, and secrets' names
- It also holds placement, each share's target structure fingerprint, each `once` task, and the release it replaces
- Structure fingerprint is each object's definition hash, read from `pg_dump --schema-only`
- Release's last-applied record holds its outcome: `baking`, `released`, `reverted`, `stopped`, or `superseded`
- Settings and connection values reach a release as its variables, and a changed value is a new release
- Part instances are no release, as Kamal's accessories are none of a deploy

Superseded and artifacts:
- Runs compare their revision with the environment's newest `released` one by `GET /repos/{owner}/{repo}/compare/{released}...{revision}`
- Compares answering `behind` record `superseded` and change nothing
- Compares answering `identical` release only where the manifest differs from the released one (a setting's value, a secret's fingerprint, a rotated credential)
- Runs resuming a recorded release's waiting operation continue that release and compare nothing
- Artifacts are keyed by their rebuild hash and platform in each app's unit, since a build's `env` and platform can differ by environment
- Each distinct artifact builds once, and an environment whose hash and platform equal an earlier one's applies that artifact and builds nothing
- Artifacts release in an environment only once every earlier environment releasing them recorded `released`, so a failed artifact goes no further
- Environments whose release waits on an earlier bake record their wait, and the relay dispatches each at that bake's end
- Relay retries each dispatch GitHub does not acknowledge, and each `maintain-<environment>` run dispatches a release whose bake ended with no resume

Operations of one release, joined to the graph by their order edges:
1. `Create` of the release, writing its manifest
2. `Update` of each share's adding structure changes, since an old release still reads what a removal drops
3. Each `once: 'release'` task, its container's `Create` and `Gate` on its exit
4. Each batch's replacement, start first: `Create` of the new containers, `Gate` on readiness, `Cutover` with its drain
5. Each batch's watch, the `Gate` of the release over that batch, before the next batch starts
6. Bake, the release's final `Gate`, with each replaced revision kept restorable
7. `Delete` of each replaced container, then `Update` of the replaced release's removing structure changes

Batches:
- Under `'machine'` a batch is one machine's containers of the release, one machine at a time
- Under `'cluster'` a batch is one pod: the engine scales the release's ReplicaSet up one and the replaced one down one, as Argo Rollouts drives them
- Deployment controllers advance a rollout as each pod turns ready and wait on no watch, so no Deployment holds a process's pods
- Processes with no `replicas` are DaemonSets of `updateStrategy` `OnDelete`, and the engine deletes one pod a batch, stop first on its node
- Replaced revisions stay restorable through bake: stopped containers under `'machine'`, and the replaced ReplicaSet at 0 replicas under `'cluster'`
- Processes with no port follow the same order without a proxy: create, gate, then stop the old one
- Stop first applies to a process holding a host port and to a single holder of a volume, which is Uncloud's rule
- `plan` names each process with no `ready`

Readiness gates:
- New containers start beside the old with no published port, and no proxy routes to them before their `Gate`
- `Gate` passes once their `keep.ready` probe passes, or once their container starts where it states no `ready`, and a kubelet runs it under `'cluster'`
- `Cutover` then adds them to every proxy serving their process, reading each proxy's routes back before it removes the old, as Traefik sends at once
- Gates failing within their `ready.within` fail their batch: start first leaves the old containers serving, and stop first starts them again, printed

Watch and bake:
- Every process's signals carry `service.version` set to its release id and `service.instance.id` to its instance, a promoted label
- Each batch's watch reads its evaluator's alerts every 10 s for 60 s, failing at a firing alert of the process naming a new instance or none
- Watches whose evaluator does not answer fail their batch, since no answer passes no gate
- Bake lasts the longest `for` of a `current` rule, or `over` of a `count`, `ratio`, or `percentile` rule, selecting the process, since only `current` takes `for`
- One evaluator serves every rule of an environment: `vmalert`, or the hosted form's ruler
- Bake's `Gate` waits recorded, and `apply` ends before it, so a bake costs no runner minutes
- Relay starts the release job by `repository_dispatch` of type `release-<environment>` at the bake's end, which resumes the waiting operations
- Rules firing during the bake reach the relay through Alertmanager, and the relay dispatches `rollback` for that release

Failure:
- Failed watches return their batch and every one before it to the replaced revision, and record `reverted`
- Where a release modified, or a task removed, an object the replaced code reads, its failure records `stopped` naming it, and a restore undoes it
- Pull requests' plans name each such object and prints each planned `DROP` a release ahead
- Interrupted releases resume from the first operation with no outcome, as every operation does

## [06]-[DRAIN]

Each batch's `Cutover` drains the replaced instances before they stop, under every edge form, since every route reaches a process through the environment's proxy:
1. Remove: every proxy serving the process drops the replaced instances from its routes, so each new connection reaches a new instance
2. Drain: requests and streams already open on the replaced instances run on for `stop.drain` whole, since no proxy reports open requests per instance
3. Stop: each replaced instance takes its `stop` signal, on which its own server closes its long-lived connections by its protocol's close
4. Kill: an instance still running past `stop.within` is killed, and its proxy closes whatever connection it still holds

Engine holds each bound and order, and each close below is the app server's own, as its library implements its protocol:

| [INDEX] | [CONNECTION]          | [APP_SERVER_CLOSES_BY]                                | [CLIENT]                                 |
| :-----: | :-------------------- | :---------------------------------------------------- | :--------------------------------------- |
|  [01]   | HTTP request          | Its answer, inside `stop.drain`                       | Nothing to do                            |
|  [02]   | WebSocket             | Close frame `1001` (going away) on the `stop` signal  | Its own reconnect reaches a new instance |
|  [03]   | Server-sent events    | End of the stream on the `stop` signal                | `EventSource` reconnects after `retry`   |
|  [04]   | HTTP/2 or gRPC stream | `GOAWAY` on the `stop` signal, open streams finishing | New connection for its next call         |
|  [05]   | `{ tcp }` route       | Instance's own close on the `stop` signal             | Its own reconnect                        |

- `stop.drain` defaults to the longest `timeout` of the HTTP routes reaching the process, else 30 s, kamal-proxy's drain timeout
- Route `timeout` bounds the wait for an answer's start, so a streamed answer can outlast it and ends at the stop signal
- Removal comes before the stop signal, since an instance stopping while a proxy still routes to it refuses requests a new instance would answer
- Proxies keep each removed instance's open connections, so a removal ends no request
- Processes no route reaches take no drain, and their `stop` signal follows the new instance's gate
- Stop first, for a host port or a volume's single holder, drains before the old instance stops and the new one starts, and `plan` prints the interruption
- Libraries close by the `stop` signal as each protocol states: a WebSocket server's close frame, an SSE response's end, an HTTP/2 server's `GOAWAY`
- Apps that ignore the signal are killed at `stop.within`, and their clients reconnect as from any lost connection
- Under `'cluster'` a pod's deletion drops it from its EndpointSlices while its `preStop` `sleep` of `stop.drain` holds its stop signal
- So removal and drain start together there, and the drain's end bounds both, as Kubernetes runs the hook beside the endpoint's removal
- Calls between apps reach a pod through its Service, whose open connections keep reaching a replaced pod through its drain, each still answered
- `terminationGracePeriodSeconds` is `stop.drain` plus `stop.within`, since Kubernetes counts the `preStop` hook inside it

Peers each part is taken from:
- Removal before the stop signal is Kubernetes' endpoint removal with a `preStop` delay, and kamal-proxy's removal of a target from its service
- Drain deadline is kamal-proxy's `--drain-timeout`, 30 s by default, and Traefik's `lifeCycle.graceTimeOut` for its own requests
- Closing long-lived connections on the stop signal is Fly's `kill_signal` with `kill_timeout`, each app closing its own streams
- Bound on the whole stop is Kubernetes' `terminationGracePeriodSeconds`

## [07]-[STRUCTURE_AND_TASKS]

Each database share has one owner of its structure, and neither reaches into the other:

| [INDEX] | [OWNER]         | [RUNS]                                | [AS_ROLE]                       | [WHEN]                                   |
| :-----: | :-------------- | :------------------------------------ | :------------------------------ | :--------------------------------------- |
|  [01]   | Product         | Diff of the request's `structure`     | Migrator `<spelling>_owner`     | Adds at operation 2, removals after bake |
|  [02]   | App's framework | Its command, a `once: 'release'` task | Share's role, owning its schema | Operation 3, before processes replaced   |
|  [03]   | Data migration  | Task sending key ranges to a queue    | App's role                      | Sent at operation 3, worked after switch |

Tasks (`once: 'release'` or `once: 'seed'` of a process) run as a container `<app>-<task>-<release>`:
- Each takes `ZIRBANA_RELEASE`, `ZIRBANA_ATTEMPT`, and the new release's variables, with no port and a 1 hour timeout
- Its container is kept until its outcome, and its exit status is read from Docker on resume, exit 0 passing its `Gate`
- It is rerun under a raised attempt only where its machine is gone
- Under `'cluster'` each task is one Job with no retry of its own, since an init container runs in every replica
- Tasks run at least once, and a seed runs once in each database the engine has just made
- Framework tools record each migration in their history table, so a rerun applies what is missing
- Tools with no lock of their own run safely, since one task runs per release under its units' locks
- Rollbacks run no task, and a release's tasks reverse nothing, as Heroku's release phase and Fly's `release_command` reverse none

Framework tools, each run as its own command:

| [INDEX] | [TOOL]      | [LOCK]                                  | [HISTORY]                      |
| :-----: | :---------- | :-------------------------------------- | :----------------------------- |
|  [01]   | Prisma      | `pg_advisory_lock(72707369)`, 10 s      | `_prisma_migrations`           |
|  [02]   | Drizzle Kit | None, one transaction                   | `drizzle.__drizzle_migrations` |
|  [03]   | Alembic     | None                                    | `alembic_version`              |
|  [04]   | EF Core     | `LOCK TABLE __EFMigrationsHistory`      | `__EFMigrationsHistory`        |
|  [05]   | Atlas       | Advisory, `--lock-timeout`              | `atlas_schema_revisions`       |
|  [06]   | Rails       | `pg_try_advisory_lock`, refuses to wait | `schema_migrations`            |
|  [07]   | Django      | None                                    | `django_migrations`            |

- Prisma and Drizzle run `CREATE SCHEMA IF NOT EXISTS` at every migration, which PostgreSQL 19 refuses without the database's `CREATE`
- Share's migrator owns its database, so it runs Prisma, Drizzle, Alembic, and EF Core alike
- Prisma keeps one database-wide marker in schema `prisma_contract`, so a second app's `db update` in one database overwrites the first's
- EF Core needs `HasDefaultSchema` and `MigrationsHistoryTable(<table>, <schema>)`, with no `search_path` set on the role

Backfills are background work:
- Backfills are tasks sending one message per key range, keyed `<release>:<range>`, into a queue the release adds, so no replaced worker reads it
- Keys free once their message finishes, so a rerun sends finished ranges again
- Queue's at-least-once contract makes each range's handler idempotent (`UPDATE … WHERE <column> IS NULL`)
- `concurrency` bounds the load, and `plan` prints each queue's waiting, leased, finished, and dead counts, so a backfill's progress reads finished against sent
- `NOT NULL` on a filled column belongs to a later release, whose structure operation fails while rows hold `NULL`, the running release still serving

## [08]-[ROLLBACK]

`zirbana rollback <environment> [--to <release>]` plans and applies a kept release of that environment, the previous `released` one by default:
- Its wanted state is the kept manifest in place of the definition's apps for that environment, so its operations are ordinary operations of the graph
- It runs from kept images or their archives, building nothing and changing no other environment and no source
- It runs no task and reverses no structure, refused where an object the target's fingerprint held is missing or differs in definition, naming each
- It keeps secrets and generated credentials current, and settings take the target's recorded values
- It pins that environment's apps at the target, a record each plan prints and never reports as drift
- Each pull request's plan states that its merge releases past the pin, and the first merge changing a pinned app there releases it
- Workflow's `rollback` job runs it on `workflow_dispatch`, and an agent calls it as an act
- Revert merges change every environment's wanted state and need not rebuild equal images, so rollback selects a kept release, as Kamal does

Kept images:
- Each released image is archived as an OCI layout by `GET /images/{id}/get` on the Docker daemon that built it
- Images a node's BuildKit pod built are archived by `k3s ctr -n k8s.io images export` over SSH on that node, since no Docker daemon holds them
- Each archive streams into a multipart upload to its environment's backup bucket, by the client its vendor takes for every engine upload
- Rollbacks on a machine holding no image load it by `POST /images/load` and create its container by that id
- Images saved by id and removed load as a dangling image at the same id, which a container is created from
- Releases record each image's platform beside its id, and a machine of another platform takes no image of that release
- Manifests and their archives are kept while among the environment's last 5 `released` or inside the backup horizon
- Housekeeping keeps the same 5 releases' images on each machine, read from `keep.json`, which each release writes, since a machine holds no state identity

## [09]-[PREVIEWS]

`each: 'pull-request'` of an environment makes a copy per open pull request, project `<backend>.preview-<number>`, on that environment's machines:
- It holds its own PostgreSQL and Valkey instances, and its own buckets per request at the environment's object form, removed with it
- Under `neon.postgres()` its PostgreSQL instance is a branch of the environment's project made with `init_source: parent-schema`, so no row reaches it, deleted with the copy
- Databases of one instance share disk, WAL, and restore point, so no copy shares an instance with another
- It shares the environment's directory, relay, and telemetry, with its own clients and redirects registered by API
- Its names take labels `pr-<number>` under one wildcard certificate per environment, since Let's Encrypt issues 50 certificates per registered domain a week
- It holds no backup and no tried restore
- Under `'cluster'` it is a namespace
- `plan` refuses a copy past its machines' memory or free disk, printing how many fit
- First pushes make it, the `preview` job reconciles it at each push, and close or housekeeping removes it
- It is `expiring('3d', { renew: 'activity' })`, one deadline of the whole copy, renewed by requests Traefik serves on its routes, its reconciles, and acts
- Its database is its `structure` applied fresh, or its `once: 'release'` then `once: 'seed'` tasks
- Production rows reach no copy until a masking value exists

Mail of a copy:
- Its mail is captured unless its environment's own `forms` names a delivering form, since it never takes the backend's
- Under capture every copy and the environment's directory submit to one Mailpit of the environment, its store on a volume and its count unbounded
- `plan` prints that Mailpit as shared by every copy, with its volume's use and each copy's message count
- Relay tags each copy's message with `pr-<number>`, and the copy's removal deletes its messages by that tag
- Directory mail takes no tag, since Zitadel's payload names a user and an organization and no client
- Captured messages yield no outcome event, and under capture no mail from outside reaches a copy
- Under a delivering form the environment registers its own domain, records, key, and webhook once, and no copy registers or removes any
- Relay routes received mail and each outcome to its copy, by the subaddress and by the vendor's id of the send
- Mail to a removed copy's subaddress is counted and dropped
- `plan` prints what the copies share at their vendor and with which environments, from the domains the environment's key reaches
- Under Resend that is the team's 10 requests a second, its quota counting received mail, one suppression list, and the bounce and complaint pause
- Resend team of the environment's own, its key in the environment's config, shares none of them
- Stalwart in `members` gives the copies a server shared with no other environment
- `connect mail` opens Mailpit's web interface at the copy's tag

## [10]-[DRIFT]

`maintain-<environment>` applies each certificate renewal due and each `Delete` with cause `Expired` of a copy's vendor resources, and nothing else, since merges and rollbacks are the paths that change what runs and a hand fix made in an incident stays until a person merges:
- It plans every unit of the environment, reading each live system through its own client against last-applied records
- Each operation whose cause is `Drifted` enters one issue per environment, `Drift in <environment>`, with its address and paths
- Issue is opened at the first drifted run, its body replaced at each run, and closed by the first clean run, through GitHub's client under the App
- It shows each structure statement that would return a share to its declaration, with its hazard kinds
- It shows each recovery age past its limit, and a pin printed as a pin
- Things made by hand beside what a system reads (a package, an unmarked file, an unlabelled container) are unseen

## [11]-[COST]

`plan` prints each environment's monthly cost and each change's difference before apply:
- Committed cost (machines, minimums) prints apart from modeled cost (minutes, bytes, transfer), each modeled line naming its volume
- Each included allowance is subtracted once per account
- Machines, addresses, and volumes take their price from the machine vendor's price API with the plan's own token, where the vendor answers one
- Buckets, CI minutes, and DNS take dated prices in each vendor's module, a release of this product updating them
- Stored sizes are what the engine reads: a backup generation's from `pgbackrest info`, a bucket's from a listing in the maintenance job
- Last tried restore's machine prints at its hourly price for the time it ran
- No peer prices a small machine vendor or B2: Infracost prices AWS, Azure, and Google alone, and OpenCost a Kubernetes cluster

## [12]-[TRIALS]

| [INDEX] | [RISK]                               | [TRIAL]                                                                          |
| :-----: | :----------------------------------- | :------------------------------------------------------------------------------- |
|  [01]   | Job runs on another event than drawn | One run of each event on a throwaway repository, the dispatch included           |
|  [02]   | Killed release leaves mixed state    | Kill a release at each operation, rerun: it resumes at the first with no outcome |
|  [03]   | Watch misses a later batch           | Rule fired on the second machine's batch: both batches return, `reverted`        |
|  [04]   | Rollback needs a build               | Rollback from archives on a machine holding no image                             |
|  [05]   | Draining drops requests              | Requests open across a batch's `Cutover` all answer, a websocket reconnects      |
|  [06]   | Stream outlives its drain            | SSE stream and gRPC stream open past `drain`: each closes, its client reconnects |
|  [07]   | Copies overrun a machine             | Ten copies on one 4 GB machine, memory read, the eleventh refused                |
