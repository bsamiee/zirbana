# [RELEASES]

Use `plan` to see what a deployment changes and `apply` to run it. One run can release some apps and leave others on their previous versions. [Development](development.md) covers the local environment.

## [01]-[PLANS]

`zirbana plan production` compares the evaluated definition with recorded state, machines and supplier accounts. Each change names its address, action, reason and dependencies. Reasons distinguish edits to a declaration from changes to a live resource. A rotated secret can appear as a change to settings.

Plans estimate interruption, data effects and cost. A schema change on a stopped or managed server can have unknown interruption. A task can change data in ways the planner cannot predict. Unpriced disks, snapshots, images, addresses and gateways can leave the total unknown. Use [cost](observability.md#05-cost) for resources in service.

```sh
zirbana plan production --out production.json
zirbana apply --plan production.json
```

Only named environments support saved deployments. The plan fixes the environment, selected apps, engine release, definition, assignments, relevant records and change graph. Plans saved for named [state readers](definition.md#05-stores) are sealed to them.

`zirbana plan production app:shop --json` reports the scope by address in `selection`. If `shop` needs an app that is absent, the plan includes that app in the release. Saved plans keep both apps in scope on replay. If another dependency now needs deployment, review a new plan.

Release identity combines the engine's package version and build revision. Binaries for different platforms from the same bundle can share a plan, even at version `0.0.0`. A build without a revision uses the executable digest alongside the version and needs the same binary to apply the plan.

Definition fingerprints exclude `state` and the backend and environment settings for `secrets.state`. A plan can survive a [state move](definition.md#05-stores) when the destination holds the reviewed records and the runner can open them.

For prebuilt or restored apps, the graph identifies images by digest. For a build, it identifies the [captured inputs](builds.md#021-identity) or the working tree. The same inputs can produce different images. Saving can publish a [source capture](builds.md#04-delivery) to a registry. The plan holds the files of each declared schema, so later edits to a schema folder leave a reviewed plan as it is. Another runner needs the source capture, its published image or matching inputs, along with host programs, settings and access to state and suppliers.

Saved plans have no time limit. Before applying, the engine reads live resources again. It refuses a different graph, a change to a record in scope or a machine that can no longer take its assigned copies. An interrupted deployment, rollback or removal can continue from its own recorded progress. Reapplying a completed deployment or reviewed rollback changes nothing while relevant records and live resources match.

Partial plans list unresolved observations. A deployment with a partial plan cannot be saved. Direct `apply` can make independent changes and leaves obsolete resources for a complete run. When a supplier reports a recorded disk, snapshot, image, address or tunnel missing, remove its declaration and run `destroy` to settle the record before declaring a replacement.

When a firewall excludes the runner, `apply` or `rollback --apply` can first open SSH for declared operators and repeat observations. A changed firewall record blocks that step. A runner without access cannot save a deployment plan, but can apply one saved elsewhere if it covers the opening and its records match. A rollback without a reviewed graph requires unchanged state.

### [01.1]-[OBSERVATION]

`zirbana drift production` compares declared, recorded and observed fields. Drift means a known observation differs from a known record. Editing the definition alone can change the report without changing the [applied host settings](machines.md#032-host_drift) used for comparison.

In `differences`, `absent` counts as a known reading. Adding a memory limit by hand to a container that ran without one changes `HostConfig.Memory` from `absent` to a byte count. Readings of `unknown` establish neither a match nor a change.

`zirbana inventory production --undeclared` lists objects without a matching declaration in the accounts and locations the environment uses. Omit `--undeclared` to include matches. Both commands report unread resources alongside results and fail on incomplete observations.

## [02]-[APPLY]

`zirbana apply production app:shop` selects an app with its dependencies. Omit app addresses to apply the whole environment. Use `--parallel` to bound concurrent operations.

`zirbana apply production --recover-machine machine:web` prepares [machine recovery](backup-and-movement.md#05-recovery). It can succeed while writers wait for restored data. In the applied result, `plan.awaitingRestore` maps each deferred change to the data it needs. The same addresses appear in `withheld`. Restore that data before expecting the writers to resume.

When writers resume, each app starts the release that ran before, as long as a registry or its machines still hold the [recorded image](#05-rollback). The recovery builds the others from the captured definition.

Typed request `apply` accepts `environment` and `apps`, a `plan` file alone, or a named `environment` and `recover_machine`. Omitting the environment without a plan selects local deployment. Each form accepts `parallel`, `detach` and `handoff`, subject to the [state requirements](#03-interruption).

Deployment follows the graph in dependency order and can build an image while applying the database schema. The engine records supplier requests before dispatch and uses receipts to recover pending work. A submitted order can take time to produce a usable resource.

After the schema and image are ready, release and seed tasks run before new continuous copies start. A successful [handover](processes.md#03-handover) records the app's images and containers. Failures can withhold dependent changes while independent apps finish. Restoring earlier routes and containers leaves committed schema changes and task effects in place. Add fields before deploying their readers and remove them only after former readers have retired.

`apply` records its release once every app it covers runs the new version. A daemon, route or machine setting that failed beside them does not hold the release back, as history and rollback name what the apps run. The next `apply` or the [repair of a controller](#041-controllers) continues with the rest. A saved plan, a delivery and an environment without apps record their release only after every change in it finished.

[Library callers](../../crates/infrastructure/deployment/README.md) can prepare and apply a `Proposal` directly. Inspect `Applied.outcome` even on success. It reports the release identity when available, released and removed apps, machine results, failures and addresses withheld with the [reason](#031-results) for each producer they lack. A release ID identifies a revision in `state history`. A run ID identifies an operation whose attempts share that ID.

## [03]-[INTERRUPTION]

Request `apply` records a run. By default the client starts and follows a worker on the submitting computer. `apply production --detach` returns a receipt once the worker starts. `--handoff` leaves the run for an enrolled [controller](#041-controllers) and returns a receipt without starting a local worker. Handoff takes precedence when both options are set.

| [INDEX] | [TARGET]                                       | [RUN_STATE]                                    | [EXECUTION]                |
| :-----: | :--------------------------------------------- | :--------------------------------------------- | :------------------------- |
|  [01]   | Local                                          | Original checkout under `~/.zirbana/checkouts` | Follow or detach here      |
|  [02]   | Named, no `state`                              | Backend and environment in `~/.zirbana/store`  | Follow or detach here      |
|  [03]   | Named, shared [store](definition.md#05-stores) | Environment in that store                      | Follow, detach or hand off |

Each run retains the evaluated definition and reopens state with the current store settings. Local runs reread files in their original checkout. Named runs archive the [working tree](builds.md#02-capture) in state at submission, even for a single app or a saved operation. Workers unpack that archive and supply their own credentials. A second computer needs access to the same state to follow, cancel or resume a run.

Named runs also capture the declared PostgreSQL [schema](postgresql.md#03-declarative_schema) and query folders for apps in that environment. Like a direct `plan`, capture follows file links and includes SQL files that Git ignores. A worker that needs a folder uses the captured files or reports the recorded read error. Submit a new run to pick up a correction.

`rollback`, `repeat`, `destroy` and reviewed backup operations also submit and follow a run with `--apply`. To detach or hand off one of these, save it with `--out` and use `apply --plan`. Direct library deployments and GitHub delivery execute in their caller.

```sh
zirbana run follow <id> production --after <sequence> --progress json --json
zirbana run cancel <id> production
zirbana run resume <id> production
```

`run follow` waits for success, failure or cancellation. Its report contains the first 128 events with `sequence` greater than `after`, or fewer if the run ended sooner. Omitting `after` starts at zero. Cancel and resume return the observed state without waiting for the run to end. They include a page of events only when given `after`.

`cursor` is the last sequence in the report's `events` page. An empty page uses the supplied `after` or zero, capped at `end` when known. While the run is `queued`, `running` or `cancelling`, `end` is `null`.

When `end` is a number, it gives the final sequence, or zero for a run without events. Pass `cursor` as `--after` until `cursor` equals that number.

Failed or cancelled runs can still have `end: null` if the worker could neither save progress nor read the final sequence. Use `status.state` to tell whether the run finished. Repeat `run follow` once the event pages are readable. If a page still has a claim and the final sequence is unknown, the follower tries to claim and release that page. This recovers an abandoned page after its lease expires. A live writer or insufficient write access leaves `end` unknown.

Use `run resume` only when you intend to retry the work. It requires write access, can reclaim an abandoned event page and can start another attempt of the deployment.

`--progress json` streams events to standard error. The original `apply` and `run follow` stream through the end, even past the report's page. Following a completed run replays every event after the supplied sequence. If you consume the stream, use the last sequence you processed to avoid replaying events past the page.

Local workers run in separate sessions. Interrupting the CLI or closing a separate `run follow` or MCP `run-follow` call leaves the worker running. Closing the MCP connection while its original `apply` call still follows the worker requests cancellation. To keep that deployment running after disconnect, submit `apply` with `detach: true` or `handoff: true`.

Use `run cancel` or the MCP tool `run-cancel` to request cancellation. Queued work can become cancelled immediately. A run showing `cancelling` can still succeed if the worker finishes before cancellation takes effect.

Workers claim the queue entry, run journal and event pages separately. Losing the queue claim alone leaves the worker in charge of the journal. After a worker stops, its last event page can remain claimed. Until that claim ends, takeover waits and `run resume` returns the recorded status without starting a new attempt.

With no active worker, a busy queue entry or event page can prevent `run cancel` from recording the request. Retry cancellation after the claim ends. SDKs and MCP identify the run in `failure.run` and set `failure.class` to `retry`.

On cancellation, timeout, `SIGINT` or `SIGTERM`, the worker starts no further change, and changes that already began send no further order to a supplier or host. Orders already sent have ten seconds to finish, less on a further signal. So does work that already runs on a machine, such as starting the containers of an app. One order can still follow in that time: if a supplier refused to resize a server, the engine starts the server again. Builds and pulls of app images end at once, and so do waits for a supplier to finish or a DNS record to expire. The next run resumes them. When a worker loses its claim on the environment, its steps stop without that grace, also during the grace of a cancelled run. A request already sent to a host or supplier can still take effect. The engine records each order before it sends it, so the next run asks the supplier for that order first. A cancelled run whose changes all finished within the grace reports success.

`run resume` can requeue an interrupted, failed or cancelled run once its worker releases the claim. Use it also when submission recorded the run but could not start a worker. Resuming records the queue entry before replacing the previous outcome and clearing cancellation. It keeps the run ID and event sequence. A successful or actively held run returns its status. Resuming a handoff starts a local worker if no controller remains enrolled.

Before resuming, inspect `state history production`. An `apply` without `--plan` plans again from its retained definition against current state. Resuming an older run can replace a newer release. A run submitted with `--plan` still has to satisfy the saved plan.

On resumption or worker takeover, `RunReport.supersedes` can name the latest other release committed in scope since submission. For selected apps, queued and running reports consider releases of the whole environment and the chosen apps. When the worker returns a plan, the final report also considers dependencies the plan marks `included`. A dependency already running can stay outside that selection. The run proceeds even when it reports that risk. Saved plans leave this field empty.

### [03.1]-[RESULTS]

SDK operations and MCP tools return `OperationResult` with status `completed` and a result or `failed` and a failure. Failures include a class, message, cancellation flag, diagnostics and any suggested call or partial result. Each entry in `failure.diagnostics` gives one message, its `position` when known and its `related` positions. A related file and line can appear even when the primary position is unknown. CLI `apply --json` writes the report's value directly to standard output.

`ApplyReport` has `kind` and `value`. A detached or handed-off request returns `receipt` with `id` and `environment`. A deployment returns `applied` or can fail with a `partialPlan`. Saved removals and restores return `removed`, `archiveRemoved`, `restored`, `dataRestored` or `formerDataRemoved` according to the operation.

Read `failure.run` for the `id` and `environment` when `apply` fails after retaining the inputs. A failed submission can leave recording of the run unconfirmed. Look up that ID before submitting again. Read `failure.partial` for a partial report or receipt. Use `run follow` for a running worker or `run resume` if the worker failed to start. If the client loses the reply before decoding the result, use the identity from the first `run` progress event when available.

Requests `run follow`, `run cancel` and `run resume` take `id`, an `environment` that defaults to local and an optional `after` sequence. A successful request returns a `RunReport` even when the run failed. Read `status.state` for the outcome. A running attempt identifies its worker and attempt number. Success gives the apply result in `status.result`. Failure and cancellation can include a partial apply result in `status.failure.partial`.

Live `runEvent` notifications and stored events share `attempt`, `sequence`, `at`, `address` and `phase`. The timestamp `at` records when the worker buffered the change and stays the same on replay. Each worker attempt increments `attempt` while `sequence` continues across attempts. Notifications identify the run by `environment` and `id`.

For [MCP](../../crates/infrastructure/mcp/README.md), pass a progress token to receive `_meta["zirbana/progress"]`. The `run` notification gives the run ID and environment. Use `runEvent.sequence` for replay. The MCP progress counter starts over on each call. In run reports, events and notifications, [suggested calls](../../crates/infrastructure/mcp/README.md#03-failures) use the tool name and the directory of the current call.

MCP queues up to 1,024 progress updates per call. If the queue fills or notification delivery fails, the server sets `_meta["zirbana/progressIncomplete"]` to `true` on the tool result. Give `run-follow` the same `id` and `environment`. Set `after` to the last sequence before the gap, or zero if you received none. Use `cursor` to page through stored events even if notifications fall behind again.

`phase.status` distinguishes `waiting`, `started`, `submitted`, `completed`, `failed` and `withheld`. A start identifies the request and whether it resumed. Waiting and withheld changes map each producer they still need to the reason in `needs`. A waiting change can also give a delay in `retryIn`.

| [INDEX] | [REASON]                | [THE_CHANGE_WAITS_FOR]                                                 | [TEXT]                                               |
| :-----: | :---------------------- | :--------------------------------------------------------------------- | :--------------------------------------------------- |
|  [01]   | `{"values": ["login"]}` | Values the producer issues, such as a login, an endpoint or an address | `waits for the login of instance:main`               |
|  [02]   | `success`               | The producer to be ready                                               | `waits for app:api to be ready`                      |
|  [03]   | `end`                   | The producer to finish, whether it succeeds or not                     | `waits for route:example.com to end`                 |
|  [04]   | `release`               | A consumer to let go of what the change removes                        | `waits for app:api to release it`                    |
|  [05]   | `restore`               | The data of a lost machine to be restored                              | `waits for the data of instance:main to be restored` |

The plan, the log of a run and the applied result use the same reasons.

[Bucket restores](backup-and-movement.md#053-volumes_and_buckets) emit `bucketRestore` before the engine queues the run. Manual `telemetry alert` emits `resend` before resending an [unconfirmed part](observability.md#046-receivers). Neither warning belongs to the numbered events that `run follow` replays.

Workers buffer progress in a temporary file before appending events to state. If the worker dies, recent events can be missing even after an operation took effect. Recovery uses the recorded requests and receipts.

### [03.2]-[RECOVERY]

Resubmitting `apply` uses the current definition and recorded effects. `state repair` can settle interrupted replacements and inspect pending supplier orders without placing a new order.

| [INDEX] | [INTERRUPTION]        | [NEXT_APPLY]                                                                       |
| :-----: | :-------------------- | :--------------------------------------------------------------------------------- |
|  [01]   | Supplier request      | Recover by receipt or report an [unknown outcome](providers.md#04-lost_replies)    |
|  [02]   | Schema update         | Compare the live schema and apply remaining changes                                |
|  [03]   | Release task          | Wait for its container or report a [failed or lost attempt](processes.md#04-tasks) |
|  [04]   | Container replacement | Reuse a ready copy, restore its predecessor or start a missing copy                |
|  [05]   | Route publication     | Continue or restore the recorded switch                                            |

## [04]-[CLAIMS_AND_STATE]

Whole-environment deployments claim the environment. Selected-app runs also claim the whole environment when a lost machine leaves writers waiting for data. Otherwise they claim addresses they change and protect dependencies they read. Independent apps can proceed on one database server. Adding a database, queue, stream or extension can require a shared server change and block the other run.

Unfinished [credential rotations](security.md#041-rotation) block ordinary deployment and controller repair even after the original process exits. Finish the rotation with `zirbana rotate production --apply` before deploying again.

Local claims end with their process. Shared claims expire one minute after their last renewal. A former holder loses authority to start changes and record results. Releasing a claim leaves dispatched requests outstanding.

[`state settle`](../../cli/README.md#043-order_without_answer) asks the supplier or machine of a request before it believes what you found. Where neither can be asked, it says so and records nothing. A request for an archive is the exception. Its store may be gone for good, and closing the request buys nothing twice.

Use [state unlock](../../cli/README.md#042-another_run_holds_an_address) only after the holder stops. The command targets conflicting claims from its first read and lists the holders whose claims it ended in `removed`. A later claim survives even when the same worker acquired it. Use `state inspect` to see who holds the address now.

State holds generated credentials, ownership, receipts and rollback revisions. Workload archives omit deployment state. Preserve it separately to [recover access](definition.md#032-lost_state) to existing data and account for supplier objects.

[State moves](definition.md#05-stores) include deployment and workload runs, controller records, monitoring rehearsals and GitHub delivery history. To move to PostgreSQL, pass the typed request `{"to":{"postgresStore":{"url":"postgresql://deploy@db.example.com/state"}}}`.

If the [heartbeat update](observability.md#044-heartbeats) fails after the transfer, the environment stays in `remaining`. Restore access to the monitor and repeat the move with the original definition.

### [04.1]-[CONTROLLERS]

`zirbana controller install production machine:operations` enrolls a declared Linux machine and installs a systemd service with the evaluated definition. It needs shared state and its own access to state, machines, suppliers and app values. `--credentials` names an existing systemd environment file on that machine. `--workspace` names a directory there and is required for sealed files. Both paths must be absolute.

Set limits independently on `controller install`. For example, `--memory 2GiB --cpus 2 --files 4096` gives the service up to 2 GiB of memory, CPU time equivalent to 2 processors and 4096 open file descriptors. Run the install command again to change these limits.

One controller leads through a renewable claim, and works on while the store does not answer until that claim expires. Install another for takeover. A handoff can wait while every controller is offline. A leader can also take over a named run in shared state once its worker loses the run claim. A queued run submitted without `--handoff` gets one lease interval to start locally.

Every controller announces itself to the store once per heartbeat, leader or not, and installs a requested engine as soon as it sees the request. That can interrupt a deployment, which the next leader finishes. The first four duties of a leader take turns in this order. A drift review sees no half-finished release and comes before the repair. The other duties run beside them. A lease lasts one minute by default, and a heartbeat takes a sixth of it.

| [INDEX] | [DUTY]                       | [PERIOD]  | [TAKES_TURNS] | [NEEDS_A_WHOLE_RELEASE] |
| :-----: | :--------------------------- | :-------- | :------------ | :---------------------- |
|  [01]   | Queued and handed-off runs   | 1 second  | Yes           | No                      |
|  [02]   | Host upkeep                  | Lease     | Yes           | Yes                     |
|  [03]   | Drift review                 | Lease     | Yes           | Yes                     |
|  [04]   | Repair of the last release   | Lease     | Yes           | Yes                     |
|  [05]   | Due commands                 | 1 second  | No            | Yes                     |
|  [06]   | Queue alerts                 | Lease     | No            | Yes                     |
|  [07]   | Backup alerts and rehearsals | Lease     | No            | Yes                     |
|  [08]   | Health report                | Heartbeat | No            | Yes                     |

Deploying selected apps does not activate the duties that need a whole release, even when every app runs. When a machine or supplier object cannot be read, repair leaves it and everything that needs it as they are, restores the rest and reports the unread part. An app with one copy on that machine is left as a whole, and no app moves to another machine. A release that was unfinished before such a repair stays unfinished. Repair skips a superseded whole release and waits behind a different pending release. `destroy --workloads` suspends operation of that release.

A repair that fails or is cut off leaves its release finished. The leader compares again one lease later and repairs what is still missing.

For a whole-environment release, a named run or GitHub production promotion records the definition and source under the deployment claim before executing the change graph. A run reuses its captured source. GitHub delivery captures the production checkout. Applying a library `Proposal` directly can leave a release without these inputs.

Controller leaders need the last whole release's inputs for periodic duties. If they are missing or unreadable, the leader reports the problem and can still dispatch new deployments. For missing inputs, run `zirbana apply production` from the checkout you intend to deploy.

`controller status` names the leader and gives each machine a `state`. A `reported` machine has its running and requested versions, its last contact and whether that is recent enough to be `active`. An `enrolled` one has yet to report, and a `moved` one needs reinstallation at the new store. With `controller update`, the caller stages a Linux executable for each enrolled architecture in shared state and records the requested release and definition. Each controller reads its executable there and activates it locally. Reinstall after moving state. `controller remove` withdraws enrollment and removes the installation when reachable. An unreachable machine can retain the service.

## [05]-[ROLLBACK]

`zirbana rollback production` proposes the previous release with a different set of app revisions. After an interrupted deployment, rollback targets the last complete release. If the interrupted deployment covered the whole environment, rollback does too. An interrupted rollback resumes with its own target and apps unless you specify `--to`.

Use `--to <id>` with a retained environment or app revision from `state history production --json`. Targeting an app's current revision can replace a missing container. Rollback refuses to deploy a missing app dependency outside its scope. Add `--apply` to restore the target or `--out` to save the plan.

| [INDEX] | [SOURCE]              | [USED_FOR]                                                                            |
| :-----: | :-------------------- | :------------------------------------------------------------------------------------ |
|  [01]   | Chosen release        | Images, processes, placement, routes, resource requests, plain settings and overrides |
|  [02]   | Active secret sources | Present values of secrets named by that release                                       |
|  [03]   | Current definition    | Machines, networks, services and protection                                           |
|  [04]   | Live services         | Queues, rows, files and task effects                                                  |

Rollback uses the [applied PostgreSQL schema](postgresql.md#035-order_and_failure) independently of the checkout's SQL files. The recorded digest and live catalog must match the applied schema and its fingerprint. The engine can still change database settings and extensions to match the returning app's requests.

Apps absent from the chosen environment release leave service and keep their data. Rollback refuses a returning app when a later recorded task attempt can have changed data, even after failure or removal of that task. A missing required resource after a rename or removal, or an unavailable image can also block the return. Apply earlier code as a new release when its tasks or schema must run again. [Data recovery](backup-and-movement.md#05-recovery) is separate.

Machines retain stopped app containers for the previous release. For a built app, rollback looks for a compatible image on each target machine and then by digest in the repository recorded for that release. Keep read access to the old repository after changing registries. A build without a registry needs a local copy on each target. A prebuilt app keeps its original image reference.

Completed deployments and rollbacks prune app revisions when no recorded machine or relevant repository retains an image. An unread location keeps the record for another observation. Export [release history](observability.md#021-releases) for longer retention.

Starting a rollback release holds automated production promotion. `zirbana release resume production` clears the hold. Direct `apply` continues to use the checkout. Rollback creates a release of its own, so the next default rollback can return to the version just left.

## [06]-[DELIVERY]

Declare GitHub delivery and run `zirbana delivery pipeline` to print a workflow for `.github/workflows`. The repository and branch default to the checkout's origin and repository default branch. Set `runner` or pass `--runner`.

Previews start from the event `pull_request_target`, which GitHub [blocks in public repositories](https://docs.github.com/en/actions/reference/security/securely-using-pull_request_target#default-policy-for-pull_request_target) by default. In a public repository, create an [Actions policy](https://docs.github.com/en/actions/how-tos/administer/control-workflow-execution) for the workflow file that allows `push`, `workflow_dispatch`, `schedule` and `pull_request_target`. Without it, each pull request shows a failed run and gets no preview, while production delivery and maintenance continue. `zirbana delivery preview <number>` still creates a preview by hand. Private and internal repositories need no policy.

To generate a workflow without evaluating the definition, pass `--no-definition`, `--environment` and `--runner`. Use `--branch` to skip the default branch lookup. To include previews, supply both `--preview` and `--preview-for`. The name of the definition file tells which language the jobs install. Where no such file exists, pass `--language`.

```ts
import { app, backend, environment, files, machine, postgresStore, ssh } from 'zirbana';
import { github } from 'zirbana/github';

const production = environment('production', machine('web', ssh({ host: '203.0.113.7', user: 'deploy' })));
const staging = environment('staging', machine('preview', ssh({ host: '203.0.113.8', user: 'deploy' })));

export default backend('shop', app('site', files('./public')), production, staging, {
    state: postgresStore('postgresql://deploy@db.example.com/state'),
    delivery: github.delivery(production, {
        engine: { repository: 'acme/engine', version: '1.2.3', run: 123456 },
        runner: 'self-hosted',
        preview: { environment: staging, lifetime: '7d' },
    }),
});
```

`engine.run` selects the [private installation bundle](../../cli/README.md#016-installation) named `install-<version>` from that GitHub Actions run. Without it, the workflow downloads assets from tag `v<version>`. The command accepts `--engine-repository`, `--engine-version` and `--engine-run`. Defaults come from the generating engine's repository and version. A development build needs a version or run.

Use Linux x64, Linux arm64 or an Apple silicon Mac with Bash, `gh`, [Git 2.49 or later](../../crates/infrastructure/code-hosts/README.md), `tar` and `git-lfs` for LFS files. Signing in to Doppler or OpenBao also needs `curl` and `jq`. Each job installs the engine and what evaluates the definition: Node, Corepack, Bun and the TypeScript SDK, or uv, Python 3.15 and the Python SDK. Generate the workflow again after you change the language of the definition. Jobs expose Linux binaries and `SHA256SUMS` through `ZIRBANA_ENGINE_ASSETS`.

When the job token cannot read the engine repository, make the Actions secret `DELIVERY_ENGINE_TOKEN` available to every job. Give it read access to Actions for a run artifact or to contents for a release. Only the engine download uses it.

Delivery uses `GITHUB_TOKEN` to fetch the project and [submodules on the same host](../../crates/infrastructure/code-hosts/README.md#03-checkouts). Private submodules outside the token's reach fail checkout. Package installation runs without that token. Private dependencies need a source the runner can read.

For TypeScript, delivery installs dependencies from the root npm, pnpm, Yarn or Bun lockfile. For Python, it runs `uv sync --locked` when the commit includes `uv.lock`. Without a lockfile for the definition's language, delivery warns and uses the runner's installed packages, even when `pyproject.toml` is present.

For approval after planning, set required reviewers on the GitHub environments for promotion and preview. Without an approval rule, a successful plan can proceed automatically. Private repositories need GitHub Enterprise for reviewers. Custom protection rules do not work with this workflow, as it creates its deployments through the API.

| [INDEX] | [EVENT]                               | [GITHUB_ENVIRONMENT]                     | [OPERATION]                               |
| :-----: | :------------------------------------ | :--------------------------------------- | :---------------------------------------- |
|  [01]   | Push or dispatch on production branch | `<production>-plan`, then `<production>` | Plan and promote                          |
|  [02]   | Same-repository pull request          | `<template>-plan`, then `<template>`     | Plan and reconcile preview                |
|  [03]   | Pull request closed                   | `<template>`                             | Retire preview without planning           |
|  [04]   | Schedule                              | `<production>-maintenance`               | Run `delivery report` or `delivery drift` |

Anyone who can push a branch can add a workflow there that names one of these environments. Limit the [deployment branches](https://docs.github.com/en/actions/reference/workflows-and-actions/deployments-and-environments#deployment-branches-and-tags) of each one, so that only reviewed code gets its secrets and its identity. GitHub compares them with the branch the workflow file comes from:

| [INDEX] | [GITHUB_ENVIRONMENT]                                        | [BRANCH_TO_ALLOW]             |
| :-----: | :---------------------------------------------------------- | :---------------------------- |
|  [01]   | `<production>-plan`, `<production>`                         | Production branch             |
|  [02]   | `<template>-plan`, `<template>`, `<production>-maintenance` | Default branch of the project |

If production has another branch than the default one, commit the workflow file to both.

Plan, deployment and maintenance jobs need access to the same [state](definition.md#05-stores) and to systems they read or change. For the PostgreSQL example, supply `PGPASSWORD` and `ZIRBANA_ROOT_KEY` on each runner or as GitHub Actions secrets available to each job. Only the `delivery` step imports these secrets. An unset or empty secret leaves the runner's value in place. A separate S3 bucket can hold [backups](backup-and-movement.md).

With shared state, jobs can run on different machines. The first plan seals its initial key to the state readers. Without `state`, every job and reporting retry needs the same persistent `~/.zirbana/store`. The first plan leaves its key there. The workflow output alone cannot carry a local deployment to a fresh runner.

Each job requests `id-token: write` for GitHub OIDC. Configure the supplier to trust the GitHub environments that need access, by the subject `repo:<owner>/<repo>:environment:<name>`. Repositories created, renamed or transferred after 15 July 2026 have their IDs in it: `repo:<owner>@<owner-id>/<repo>@<repo-id>:environment:<name>`. Set Actions variables for AWS (`AWS_ROLE_ARN`, `AWS_REGION`), Google Cloud (`GOOGLE_WORKLOAD_IDENTITY_PROVIDER`), Azure (`AZURE_TENANT_ID`, `AZURE_CLIENT_ID`), Doppler (`DOPPLER_SERVICE_IDENTITY_ID`) or OpenBao (`BAO_ADDR`, `BAO_JWT_ROLE`). Supply other [credentials](security.md) separately.

In Actions, delivery reads the commit and the pull request from [the event of the job](../../crates/infrastructure/code-hosts/README.md#04-actions_jobs). `delivery plan` writes a job summary. It comments on the pull request for a preview or on the merged pull request when GitHub identifies one for the production commit. Delivery saves the comment in production state before posting it. Partial plans can leave a comment for retry but cannot authorize a deployment.

For a complete plan, delivery records the commit and plan fingerprint in production state and emits `basis` after publishing the summary and any comment. Promotion and preview jobs require this output for a deployment. They plan again and compare the commit, definition, engine, selected apps, state, schemas, [build inputs or image digests](#01-plans), placements and executable change graph. Outside the workflow, comparison requires the plan job's `basis` output in `ZIRBANA_DELIVERY_PLAN_BASIS`.

Production delivery reads the branch head again after planning and just before applying. A changed fingerprint or a moved head detected there stops promotion with status 75. A later push can arrive while the reviewed commit is still deploying. That deployment can finish before the newer one starts. A [rollback hold](#05-rollback) blocks new production plans and promotions until `zirbana release resume production`.

Generated workflows queue production, maintenance and individual pull requests separately. A run that waits for approval holds back the later runs of its queue. When a newer commit arrives, reject the older run, as its promotion would stop with status 75. Outside Actions, `delivery` and `delivery promote` use the production branch head. Running either command again can deploy a newer commit. Direct promotions and previews create no Actions delivery record or GitHub deployment. Retiring a preview still updates its recorded deployments.

### [06.1]-[PREVIEWS]

`zirbana delivery preview <number>` reconciles a pull request. The generated workflow uses `pull_request_target` for same-repository requests to the production branch. It evaluates the production branch head's definition and uses the pull request head for app files and schemas. Edits to the definition take effect after merge.

Preview comparison covers both revisions and earlier previews for that request. Delivery confirms both heads and the expiry before applying and again before recording readiness. A partial deployment or a late change can leave resources in a preview listed as `preparing`. These previews qualify for the same manual and automatic removal as ready previews.

Previews named `pr-<number>-<hash>` keep their identity across commits. Each shares template machines and has its own state, workloads, data and generated database passwords. New databases start empty and run their seeds, unless [`preview.data`](backup-and-movement.md#076-previews_with_data) names an environment to start from. `preview.applicationSecrets` overrides the template's application source. Supply [preview-prefixed values](security.md#02-readers) for app and build secrets. Calls to payment and mail services have real effects.

Use a separate template with existing SSH machines, self-hosted services and resources that each preview can create. Templates cannot include managed servers, provider assets, networks, backups, machine retirement or daemons. Each preview has a distinct hostname label and uses [shared ingress](routes.md#04-new_versions). Routes must be public. References to a template's public URL resolve to the preview hostname.

`zirbana preview list production --json` shows the template, pull request, revision, expiry, phase and URLs. Closing a request, changing its base away from production or reaching `lifetime` from its creation makes it eligible for retirement. Later pushes do not extend that deadline.

`zirbana preview remove production <preview>` retires a preview early. Successful Actions deployments mark earlier deployments of that preview inactive. Automatic and manual retirement do the same for any deployments still recorded. Status retries preserve that decision. For manual removal with recorded deployments, give `GITHUB_TOKEN` write access to deployments in the recorded repository.

Retirement clears protection within the preview and removes its workloads, data volumes, generated logins, DNS records and created tunnels. Shared machines, zones and registry artifacts stay. A renamed production environment can take over previews when their former environment leaves the definition.

Preview phase `removing` persists until cleanup and GitHub updates finish. A failed GitHub update can leave a preview listed after its resources are gone. Repeat `preview remove` or run `delivery drift` to finish before planning another preview for that pull request. If the pull request still qualifies, a later delivery can create a new preview, without the data of the former one.

### [06.2]-[MAINTENANCE]

Generated workflows schedule maintenance every five minutes by default. With previews or a `drift` schedule, the job runs `delivery drift`, which retries comments and statuses with `GITHUB_TOKEN`. Otherwise it runs `delivery report` alone. Set `drift` to a five-field cron expression in UTC to choose another time. [Host updates](machines.md#031-upkeep) run separately through a controller or `zirbana maintain production`.

`delivery drift` retires ended previews and observes production without changing it. It uses the last applied Git commit, or the branch head when the release names none. Keep a drift schedule or run `delivery drift` after removing preview settings until all previews end.

`delivery drift` returns status 65 when a live value differs from its record. With a recorded release and a complete observation, it also returns 65 when the selected commit differs from the recorded deployment, including a change to app source. Incomplete observation alone returns 69.

### [06.3]-[GITHUB_STATUS]

Generated workflows record deliveries by Actions run ID in production state. This works with local files and shared stores. The engine posts commit status under `delivery/<production>` or `preview/<production>/<pull>`. A recorded plan can show `pending` while it awaits deployment. Failures before that point can leave only the workflow log.

Delivery saves a unique ID in production state and uses it as the GitHub deployment's `task` across attempts. The engine reports progress and records the outcome before publishing the final status. A successful preview links to a ready URL when available.

Run `zirbana delivery report` to retry outstanding plan comments and statuses without deploying again. Reporting loads the production branch head's definition and needs access to production state. Give `GITHUB_TOKEN` read access to contents and Actions and write access to pull requests, deployments and commit statuses. Only the newest complete plan for a commit and status context can update that status.

After a lost reply, delivery [searches GitHub](../../crates/infrastructure/code-hosts/README.md#02-delivery) for the comment, deployment or status without posting again. Each search allows up to four lookups within 30 seconds. A later attempt repeats the search and posts only after four complete misses. A duplicate can appear if GitHub takes longer to show the original.

Rerunning the plan job with the same Actions run ID, commit and pull request retries any pending comment. The job replaces a partial plan with a fresh one. It reuses a complete plan and shows the saved comment or a link to the original plan in the summary.

While a complete plan awaits deployment or GitHub confirmation of its deployment ID, a rerun can continue it. Maintenance follows the newer recorded attempt. Once delivery enters the apply phase or records an interruption, a rerun retrieves the outcome without applying again. Start a new workflow run to deploy again.

`delivery report` can retry comments and pending statuses while the recorded attempt is active. If the attempt ends before applying a complete plan, reporting sets its status to `error`. For an interrupted deployment, reporting looks for a whole production release or a ready preview with the same delivery ID and revision. A match gives `success`. Otherwise it reports `error`, even if some changes took effect. A recorded deployment failure gives `failure`.

## [07]-[REMOVAL]

Remove a declaration and apply the whole environment to stop obsolete workloads. `destroy production` proposes further removals. Add `--apply` to execute or `--out` to save them. A changed object requires a fresh removal plan. The saved plan records the Docker volumes it would delete. If Docker reports a different creation time, driver, mount point, scope, labels or options for the same name, removal stops for that volume.

| [INDEX] | [UNDECLARED]                                    | [APPLY]                           | [DESTROY]                   |
| :-----: | :---------------------------------------------- | :-------------------------------- | :-------------------------- |
|  [01]   | App or container                                | Remove runtime                    | Remove runtime              |
|  [02]   | Daemon                                          | Remove unit and installed program | Only with `--workloads`     |
|  [03]   | Database, bucket or key-value store             | Stop unused servers, keep data    | Name with `--delete`        |
|  [04]   | Public DNS, network, tunnel or reserved address | Retain                            | Remove obsolete objects     |
|  [05]   | Managed server, volume, disk, snapshot or image | Retain                            | Name with `--delete`        |
|  [06]   | Ordered machine                                 | Retain                            | Select with `retireMachine` |
|  [07]   | Server you own                                  | Retain                            | Empty managed workloads     |

[Ownership](definition.md#03-existing_objects) and [protection](definition.md#022-protection) limit removal. `existing` objects stay with their owners. Adopted objects require explicit deletion. Protected objects stay until protection ends.

Objects also stay while something that is not removed with them uses them. That includes a program that only reads an [address or a field](definition.md#042-start_order), as state records what each program names. The report says who needs the object, as in `app:api/process:web needs it`. Remove both in one run, or apply the program without that value first.

`destroy` keeps a PostgreSQL database on a machine while another environment uses it and names the consumers. Once they let go, the plan lists the offers to withdraw. After withdrawing them, `destroy` asks again who uses the database before deleting it.

Data that a restore still needs stays even when you name it. Data [lost with its machine](machines.md#071-replacement) waits for its archive, so run `backup restore` before you delete it. What a restore replaced stays until its [`--keep-until`](backup-and-movement.md#05-recovery). A hosted database server stays while a restore from it is unfinished. An unfinished self-hosted, volume or bucket restore refuses the whole removal.

Failed [supplier orders](providers.md#04-lost_replies) can leave a billable object even when a different object now serves the same address. Use the full address printed by `destroy`, including `/order:<uuid>`, to select that failed order separately. The UUID identifies the request. Review the supplier ID, any disk loss and the other removals in the plan before applying.

```sh
zirbana destroy production --delete "machine:web/order:$ORDER" --out removal.json
zirbana apply --plan removal.json
```

Removal requires a receipt that ties the object to the failed order. Protection or an active resource using that object blocks removal. If the supplier confirms the object is gone, the engine clears the failed order. Removing the failed order leaves the current replacement in place. When failed orders leave more than one object, or an object beside the current one, `apply` lists their native IDs and deletion addresses. Remove the unwanted objects before trying again.

`destroy --workloads` can abandon an unfinished release. It skips queued [invocations](processes.md#041-scheduled_and_requested_runs) and stops active ones before removing workload containers, release images, daemons and routes. An unconfirmed stop can block removal. Machines, managed servers and volumes stay. Use this operation separately from `--delete` and machine retirement.

Keep each machine declared while removing its workloads and retained data. Follow [retirement](machines.md#08-retirement) for ordered machines. Remove the environment declaration last, as commands use it to reach that environment.

## [08]-[NOT_BUILT]

- Base weighted or full-set switching on observations of both versions. Inconclusive measurements cannot justify increasing or reversing traffic
- Give GitLab and Forgejo the same separation of trusted definitions and application revisions to keep runner credentials with trusted code
- Apply cost, region and retention policy to unchanged resources alongside changes. An unread price cannot establish a cost limit
