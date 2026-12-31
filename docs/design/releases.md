# [RELEASES]

Use `plan` to see what a deployment changes and `apply` to run it. One run can release some apps and leave others on their previous versions. [Development](development.md) covers the local environment.

## [01]-[PLANS]

`zirbana plan production` compares the evaluated definition with recorded state, machines and supplier accounts. Each change names its address, action, reason and dependencies. Reasons distinguish edits to a declaration from changes to a live resource. A rotated secret can appear as a change to settings.

Plans estimate interruption, data effects and cost. A schema change on a stopped or managed server can have unknown interruption. A task can change data in ways the planner cannot predict. A shorter retention of a bucket, queue, stream or archive, a smaller limit and a dropped lock count as deleted data. Unpriced disks, snapshots, images, addresses and gateways can leave the total unknown. Use [cost](observability.md#05-cost) for resources in service.

```sh
zirbana plan production --out production.json
zirbana apply --plan production.json
```

Only named environments support saved deployments. The plan fixes the environment, selected apps, engine release, definition, assignments, relevant records and change graph. Plans saved for named [state readers](definition.md#05-stores) are sealed to them.

`zirbana plan production app:shop --json` reports the scope by address in `selection`. If `shop` needs an app that is absent, the plan includes that app in the release. Saved plans keep both apps in scope on replay. If another dependency now needs deployment, review a new plan.

Release identity combines the engine's package version and build revision. Binaries for different platforms from the same bundle can share a plan, even at version `0.0.0`. A build without a revision uses the executable digest alongside the version and needs the same binary to apply the plan.

Definition fingerprints exclude `state` and the backend and environment settings for `secrets.state`. A plan can survive a [state move](definition.md#05-stores) when the destination holds the reviewed records and the runner can open them.

For prebuilt or restored apps, the graph identifies images by digest. For a build, it identifies the [captured inputs](builds.md#021-identity) or the working tree. The same inputs can produce different images. Saving can publish a [source capture](builds.md#04-delivery) to a registry. The plan holds the files of each declared schema, so later edits to a schema folder leave a reviewed plan as it is. Another runner needs the source capture, its published image or matching inputs, along with host programs, settings and access to state and suppliers.

Saving a plan records it in the state of its environment, with who saved it and the images and releases it needs. [Images](builds.md#041-retention) it names stay in the registry until it is applied or refused as stale. The next plan somebody saves drops the records of stale ones.

Saved plans have no time limit. Before applying, the engine reads live resources again. It refuses a different graph, a change to a record in scope or a machine that can no longer take its assigned copies. An interrupted deployment, rollback or removal can continue from its own recorded progress. Reapplying a completed deployment or reviewed rollback changes nothing while relevant records and live resources match.

Partial plans list everything that holds them back. They end with status 69 while a machine is lost or switched off or something did not answer, and with 65 when all of it is refused until somebody corrects it, as with a secret that is not set. A deployment with a partial plan cannot be saved. Direct `apply` can make independent changes and leaves obsolete resources for a complete run. When a supplier reports a recorded disk, snapshot, image, address, shared filesystem or tunnel missing, remove its declaration and run `destroy` to settle the record before declaring a replacement.

When a firewall excludes the runner, `apply` or `rollback --apply` can first open SSH for declared operators and repeat observations. A changed firewall record blocks that step. A runner without access cannot save a deployment plan, but can apply one saved elsewhere if it covers the opening and its records match. A rollback without a reviewed graph requires unchanged state.

### [01.1]-[OBSERVATION]

`zirbana drift production` compares declared, recorded and observed fields. Drift means a known observation differs from a known record. Editing the definition alone can change the report without changing the [applied host settings](machines.md#032-host_drift) used for comparison.

One run reads each object once. The changes and their order, the drift report and a saved plan come from that reading. An object that could not be read appears in `unread` with its reason and is never taken for a missing one.

Drift reviews can run beside a deployment. What the deployment changes meanwhile, and what an interrupted one left open, appears in `unread` in place of `differences`. A controller reviews it again at its next turn.

`differences` has the fields of each resource under its address. Where a resource has more than one volume, login, bucket or copy, `subject` says which of them a field is about. `absent` counts as a known reading. Adding a memory limit by hand to a container that ran without one changes `HostConfig.Memory` from `absent` to a byte count. Readings of `unknown` establish neither a match nor a change.

`zirbana inventory production --undeclared` lists objects without a matching declaration in the accounts and locations the environment uses. Omit `--undeclared` to include matches. Both commands report unread resources alongside results and fail on incomplete observations.

### [01.2]-[ROLLOUTS]

Environments choose how a new version takes over. `steps` are growing parts of the copies, and of the visitors of a routed process. The whole follows by itself. `bake` says how long each step serves and which limits the new version has to keep.

```ts
import { app, environment, machine, node, override, ssh } from 'zirbana';

const api = app('api', node('./api'), { processes: { web: { port: 8080 } } });

environment('production', machine('web', ssh({ host: '203.0.113.7' })), override(api, {
    rollout: { steps: [0.1, 0.5], bake: { time: '10m', within: '2h', limits: { errors: 0.01, latency: 0.2, restarts: 1 } } },
}));
```

Plans list under `rollouts` every app whose release changes, before anything starts:

| [INDEX] | [KIND]        | [RELEASE]                                                                                       |
| :-----: | :------------ | :---------------------------------------------------------------------------------------------- |
|  [01]   | `replacement` | Copies are replaced in `steps`. Without a declaration, there is one step with all of them       |
|  [02]   | `first`       | No former version runs, so all copies start at once                                             |
|  [03]   | `unchanged`   | No copy is replaced, as after another number of copies, or a limit Docker changes while it runs |

- Each step has its `weight` and the copies of both versions that run in it. One that would change neither copies nor visitors is left out
- `undecided` marks a step whose limits need more time than it has, at the traffic of the last 30 collection periods, and names that time
- To decide them, give `bake.within` the named time, or begin with a larger part
- `interrupted` names processes whose former copies stop before new ones start, with what both need
- For a port, a GPU or a volume, all of a machine stop first, so a step changes whole machines. Without room, one stops at a time
- `conflicts` names databases whose changed schema the running version cannot use, so it cannot return by itself after a breach
- Databases for which nobody recorded what that version uses stand there too, as `unrecorded`
- `widenedSchema` notes a unique key or check that the running version relied on and the new schema no longer has
- Without that key or check, the running version works on and can meet values it did not expect
- Another `rollout` alone replaces no copy and repeats no release task
- Another rule of `place`, such as a count or a machine, starts and ends copies without a step
- After such a change, `apply` waits until the copies at new places serve, and repeats no release task

`apply` goes through the steps. An app with `steps` or `bake` keeps the claim of the command only until its release waits for the first time, so that a newer `apply` can take its place at any moment, also while its copies do not start. The command follows it from there. When another change of the same plan needs the app, such as a new hostname, the claim lasts until the new version serves. An app without either is released within the claim.

In each step, both versions serve for the time in `bake` and are compared by its `limits`. A breach brings the former version back at once and fails the `apply`. Measurements that decide nothing hold the step until `within` is over, and then until a person decides. The command then ends with status 3, and `unfinished` has the release as `rolling`. The release is complete once the last of its apps is through, whoever brought it there. An app that went back counts as through, and holds further deliveries until `release resume`.

Commands whose release gave way to a newer one, or went back, fail with that reason. So does one whose release waits for what no time brings, such as a machine that does not answer or a place for a copy, unless an enrolled controller looks after it. The release stays open, and the next `apply` goes on with it. What an `apply` of the whole environment closes at its end, such as firewall openings that nothing needs any more, is left to the next one when an app was still rolling.

Commands that steer a rollout under way:
- `zirbana release status production` shows which release each app runs, how far a new version is and what it waits for
- `zirbana release continue production app:shop` passes the step a version waits at, without its comparison
- `zirbana release abort production app:shop` returns the former version, with `--reason` for its record

`status` also lists every copy at its place, with its release, image and address and whether it starts, serves or finishes its work, and says when and why the last version went back. `apply` reports the copies it brought to each machine in the same form. For a [cluster](clusters.md) it adds the pods, the node of each one and what is in the way of those that are not ready. `abort` refuses where a change of the schema keeps the former version from serving.

Without a controller, `continue` and `abort` follow the app until it is through or waits for a person. `abort` also takes back a release that already waits for one.

Plans hold an app back when they already know that its release would stop halfway: it has `steps`, and the version that runs cannot use the changed schema beside the new one. `limits` bring the [collection](observability.md#033-continuous_collection) they read with them.

`notes` has everything else worth knowing before an `apply`, each with a `kind` and the resources it is about. Work that waits for a [controller](#041-controllers) stands in one note, such as schedules, recovery of machines and ranges of copies.

## [02]-[APPLY]

`zirbana apply production app:shop` selects an app with its dependencies. Omit app addresses to apply the whole environment. Use `--parallel` to bound concurrent operations.

After [the replacement of a lost machine](machines.md#071-replacement), `apply` succeeds while writers wait for restored data. In the applied result, `plan.awaitingRestore` maps each deferred change to the data it needs. The same addresses appear in `unfinished` as `withheld`. Restore that data before expecting the writers to resume.

When writers resume, each app starts the release that ran before, on its [recorded image](#05-rollback). If no machine or registry has that image any more, the app is built again, and only from the files of that release, which its record identifies by digest. A Dockerfile that reads base tags or remote files can give another image from the same files. With other files in the checkout, that app is refused, and the others start. Check out the released files and repeat, or run `apply` to release what the checkout has. An app that never ran waits for the next `apply`, and an open rollout goes on by itself.

Typed request `apply` accepts `environment` and `apps`, or a `plan` file alone. Omitting the environment without a plan selects local deployment. Each form accepts `parallel` and `submission`, which is `follow`, `detach` or `handoff`, subject to the [state requirements](#03-interruption).

`apply` prepares a machine from what its plan read there. It reads the machine again after starting or resizing it, after a lost connection, for GPU workloads and once the reading is older than one [lease](#041-controllers) of its claim.

Deployment follows the graph in dependency order and can build an image while applying the database schema. The engine records supplier requests before dispatch and uses receipts to recover pending work. A submitted order can take time to produce a usable resource.

After the schema and image are ready, release and seed tasks run before new continuous copies start. A successful [handover](processes.md#03-handover) records the app's images and containers. Failures can withhold dependent changes while independent apps finish. If the [supervisor](processes.md#051-supervisor) of a machine is new or changes, the routes of its copies wait for it, so none gets traffic before something can restart it. Restoring earlier routes and containers leaves committed schema changes and task effects in place. Add fields before deploying their readers and remove them only after former readers have retired.

Continuous, scheduled and on-demand processes of an app and its routes are one step. If one of them fails, the app keeps its former release and the others are withheld. The release of the app is recorded when its routes lead to the new copies. Only the former copies are left to stop then, and after a cancelled run the next `apply` stops them.

`apply` records its release once every app it covers runs the new version. A daemon, route or machine setting that failed beside them does not hold the release back, as history and rollback name what the apps run. The next `apply` or the [repair of a controller](#041-controllers) continues with the rest. Machines discard images and containers that no release needs, once a deployment replaces or removes one. A saved plan, a delivery and an environment without apps record their release only after every change in it finished.

When a machine is [lost](machines.md#071-replacement) during a deployment, the steps on it end and stay pending with that reason. The deployment goes on with the other machines. New copies also wait where a machine is cordoned.

[Library callers](../../crates/infrastructure/deployment/README.md) can prepare and apply a `Proposal` directly. Inspect `Applied.outcome` even on success. It reports the release identity when available, released and removed apps, machine results and failures. Its `unfinished` names each change that failed, was withheld or waits for a person with its [reason](#031-results). A release ID identifies a revision in `state history`. A run ID identifies an operation whose attempts share that ID.

### [02.1]-[PROMOTION]

`zirbana promote staging production app:shop` plans the release that `staging` tested for `production`. Without apps it takes every one that both environments run, and names those that stay. Add `--apply` to release it or `--out` to save the plan for approval.

| [INDEX] | [SOURCE]                         | [USED_FOR]                                                                                |
| :-----: | :------------------------------- | :---------------------------------------------------------------------------------------- |
|  [01]   | Release of the first environment | Images by digest, and the app with its processes and resource requests as it was released |
|  [02]   | Definition of the second one     | Settings and overrides, placement, routes, secrets, rollout, machines and services        |
|  [03]   | SQL files of the checkout        | Schema of the second environment, once they are the ones the release was tested with      |

Nothing is built. With a `registry` of its own, the second environment gets a copy of each image with its attestations and its source, so a cleanup of the first registry takes nothing from it. The plan writes into no registry. A saved plan holds the release, so it stays valid when `staging` moves on, as long as its registry still has the image.

Promotions are refused by name for:
- Apps without a completed release in the first environment, or that the second one does not run
- Apps released without a `registry`, as their images are on the machines of that environment alone
- Platforms of a machine that the image does not have
- Build arguments with another value in the second environment. Let the app read them as settings, or build for that environment with `apply`
- SQL files other than those of the tested release
- Apps that a promoted one needs, when they do not run there yet and are not named

Afterwards an `apply` from the same files changes nothing, and `rollback` returns to the release before, as after any other.

## [03]-[INTERRUPTION]

Request `apply` records a run. By default the client starts and follows a worker on the submitting computer. `apply production --detach` returns a receipt once the worker starts. `--handoff` leaves the run for an enrolled [controller](#041-controllers) and returns a receipt without starting a local worker. `--detach` and `--handoff` exclude each other.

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

`run follow` waits for success, failure or cancellation. Its report contains every event with `sequence` greater than `after`. Omitting `after` starts at zero. Cancel and resume return the observed state without waiting for the run to end. They include the events so far only when given `after`.

When a worker is killed or its computer stops, its claim on the run ends: at once for state on the same computer, within a [lease](#041-controllers) in a shared store. The record still says `running` then. `run follow` sees that nobody holds the run:
- With an enrolled controller, it reports `takeover` once and follows on, also while every controller is offline
- Without one, it fails with the class `retry`, and `failure.next` names `run resume`
- For a run that shows `cancelling`, `failure.next` names `run cancel`. Resuming would take the cancellation back

Queued runs have one lease for their worker to start before this applies to them.

`cursor` is the last sequence in the report's `events`. Without events, it is the supplied `after` or zero, capped at `end` when known. While the run is `queued`, `running` or `cancelling`, `end` is `null`.

When `end` is a number, it gives the final sequence, or zero for a run without events. A run followed to its end reports a `cursor` equal to that number.

Use `run resume` only when you intend to retry the work. It requires write access and can start another attempt of the deployment.

`--progress json` streams events to standard error. Following a completed run replays every event after the supplied sequence. If you consume the stream, use the last sequence you processed to avoid receiving events twice.

Local workers run in separate sessions. Interrupting the CLI or closing a separate `run follow` or MCP `run-follow` call leaves the worker running. Closing the MCP connection while its original `apply` call still follows the worker requests cancellation. To keep that deployment running after disconnect, submit `apply` with `submission: 'detach'` or `submission: 'handoff'`.

Use `run cancel` or the MCP tool `run-cancel` to request cancellation. Queued work can become cancelled immediately. A run showing `cancelling` can still succeed if the worker finishes before cancellation takes effect.

Each worker holds one claim, on the record of its run, and writes events only while that claim stands. During that time, `run resume` returns the recorded status without starting a new attempt, and `run cancel` leaves a request that this worker or the next one follows. Without a worker, `run cancel` ends the run itself.

On cancellation, timeout, `SIGINT` or `SIGTERM`, the worker starts no further change, and changes that already began send no further order to a supplier or host. Orders already sent have ten seconds to finish, less on a further signal. So does work that already runs on a machine, such as starting the containers of an app. One order can still follow in that time: if a supplier refused to resize a server, the engine starts the server again. Builds and pulls of app images end at once, and so do waits for a supplier to finish or a DNS record to expire. The next run resumes them. When a worker loses its claim on the environment, its steps stop without that grace, also during the grace of a cancelled run. A request already sent to a host or supplier can still take effect. The engine records each order before it sends it, so the next run asks the supplier for that order first. A cancelled run whose changes all finished within the grace reports success.

`run resume` can requeue an interrupted, failed or cancelled run once its worker releases the claim. Use it also when submission recorded the run but could not start a worker. Resuming takes a request to cancel back and keeps the run ID and event sequence. A successful or actively held run returns its status. Resuming a handoff starts a local worker if no controller remains enrolled. The state keeps the definition, the saved plan and the captured sources of a run while something needs them: until it ends, while controllers work with the release it made, and after a failure or cancellation until the whole environment is released by a later run. Its report and events stay.

Before resuming, inspect `state history production`. An `apply` without `--plan` plans again from its retained definition against current state. Resuming an older run can replace a newer release. A run submitted with `--plan` still has to satisfy the saved plan.

`RunReport.supersedes` can name the latest other release committed in scope since submission. For selected apps, queued and running reports consider releases of the whole environment and the chosen apps. When the worker returns a plan, the final report also considers dependencies the plan marks `included`. A dependency already running can stay outside that selection. The run proceeds even when it reports that risk. Saved plans leave this field empty.

Controllers that take over a run without a worker go on with the release that run began, also while its apps [take over in steps](#012-rollouts). An app that went back in the meantime is not released again. The run fails with the reason, and a new `apply` tries it once more. It fails as well when a newer release took the place of its own.

### [03.1]-[RESULTS]

SDK operations and MCP tools return `OperationResult` with status `completed` and a result or `failed` and a failure. Failures include a class, message, cancellation flag, diagnostics and any suggested call or partial result. Each entry in `failure.diagnostics` gives one message, its `position` when known and its `related` positions. A related file and line can appear even when the primary position is unknown. CLI `apply --json` writes the report's value directly to standard output.

`ApplyReport` has `kind` and `value`. A detached or handed-off request returns `receipt` with `id` and `environment`. A deployment returns `applied` or can fail with a `partialPlan`. Saved removals and restores return `removed`, `archiveRemoved`, `restored` or `formerDataRemoved` according to the operation. Within `restored`, a `kind` of `data`, `server` or `hosted` says what came back, and `withdrawn` that a server stays as it was. `rollback`, `repeat`, `destroy`, `promote` and `backup remove` return the plan itself. With `--apply --json`, the CLI prints the `ApplyReport` of what it applied. `delivery` reports it as the `value` of a report whose `kind` is `applied`. Every error inside a report, such as those in `failures` and `unfinished` of a deployment, has the form of a failure too. Every plan says under `origin` where its versions come from. Those of `rollback` and `promote`, and of a delivery from another environment, list under `apps` which release each app goes `from` and `to`.

Read `failure.run` for the `id` and `environment` when `apply` fails after retaining the inputs. A failed submission can leave recording of the run unconfirmed. Look up that ID before submitting again. Read `failure.partial` for a partial report or receipt. Use `run follow` for a running worker and `run resume` if the worker failed to start. If it ended, `failure.next` has the call that goes on. If the client loses the reply before decoding the result, use the identity from the first `run` progress event when available.

Requests `run follow`, `run cancel` and `run resume` take `id`, an `environment` that defaults to local and an optional `after` sequence. A successful request returns a `RunReport` even when the run failed. Read `status.state` for the outcome. A running attempt identifies its worker and attempt number. Success gives the apply result in `status.result`. Failure and cancellation can include a partial apply result in `status.failure.partial`.

Live `runEvent` notifications and stored events share `attempt`, `sequence`, `at`, `address` and `phase`. The timestamp `at` records when the worker buffered the change and stays the same on replay. Each worker attempt increments `attempt` while `sequence` continues across attempts. A phase with the status `advanced` has the step that runs in `activity`, with its bytes. An event says that a step began, got through another percent of its bytes, ended or goes on after a wait, so a backfill of hours leaves about a hundred of them for each time it reads the table. Notifications identify the run by `environment` and `id`.

For [MCP](../../crates/infrastructure/mcp/README.md), pass a progress token to receive `_meta["zirbana/progress"]`. The `run` notification gives the run ID and environment. Use `runEvent.sequence` for replay. The MCP progress counter starts over on each call. In run reports, events and notifications, [suggested calls](../../crates/infrastructure/mcp/README.md#03-failures) use the tool name and the directory of the current call.

MCP queues up to 1,024 progress updates per call. If the queue fills or notification delivery fails, the server sets `_meta["zirbana/progressIncomplete"]` to `true` on the tool result. Give `run-follow` the same `id` and `environment`. Set `after` to the last sequence before the gap, or zero if you received none. Its report has every stored event, also if notifications fall behind again.

`phase.status` distinguishes `waiting`, `started`, `submitted`, `completed`, `failed` and `withheld`. A start identifies the request and whether it resumed. Processes that a release changes start with it, once the data and servers they need are there. Waiting and withheld changes map each producer they still need to the reason in `needs`. A waiting change can also give a delay in `retryIn`.

| [INDEX] | [REASON]                | [WAITS_FOR]                                           | [TEXT]                                               |
| :-----: | :---------------------- | :---------------------------------------------------- | :--------------------------------------------------- |
|  [01]   | `{"values": ["login"]}` | Producer's values, such as login, endpoint or address | `waits for the login of instance:main`               |
|  [02]   | `success`               | Producer to be ready                                  | `waits for app:api to be ready`                      |
|  [03]   | `end`                   | Producer to finish, whether it succeeds or not        | `waits for route:example.com to end`                 |
|  [04]   | `release`               | Consumer to let go of what the change removes         | `waits for app:api to release it`                    |
|  [05]   | `restore`               | Data of a lost machine to be restored                 | `waits for the data of instance:main to be restored` |

Plans, the log of a run and the applied result use the same reasons.

[Bucket restores](backup-and-movement.md#053-volumes_and_buckets) emit `bucketRestore` before the engine queues the run. Manual `telemetry alert` emits `resend` after sending an [unconfirmed part](observability.md#046-receivers) again. Neither warning belongs to the numbered events that `run follow` replays.

Workers buffer progress in a temporary file before appending events to state. If the worker dies, recent events can be missing even after an operation took effect. Recovery uses the recorded requests and receipts.

### [03.2]-[RECOVERY]

Resubmitting `apply` uses the current definition and recorded effects. `state repair` can settle interrupted replacements and inspect pending supplier orders without placing a new order. It answers for each request with `settled`, `closed`, `waiting` or `open`. A `closed` one was rejected or given up, also in an earlier run, and stands with its reason and any object it left. The command fails while a request waits or stays open.

| [INDEX] | [INTERRUPTION]        | [NEXT_APPLY]                                                                       |
| :-----: | :-------------------- | :--------------------------------------------------------------------------------- |
|  [01]   | Supplier request      | Recover by receipt or report an [unknown outcome](providers.md#04-lost_replies)    |
|  [02]   | Schema update         | Compare the live schema and apply remaining changes                                |
|  [03]   | Release task          | Wait for its container or report a [failed or lost attempt](processes.md#04-tasks) |
|  [04]   | Container replacement | Reuse a ready copy, restore its predecessor or start a missing copy                |
|  [05]   | Route publication     | Continue or restore the recorded switch                                            |

## [04]-[CLAIMS_AND_STATE]

Whole-environment deployments claim the environment. They leave out the condition of its machines and the pool machines they put nothing on, so other work can record these while a deployment runs. A deployment that applies `aliases` first claims every address, moves the state and then gives up what it leaves out. Selected-app runs also claim the whole environment when a lost machine leaves writers waiting for data. Otherwise they claim addresses they change and protect dependencies they read. Independent apps can proceed on one database server. Adding a database, queue, stream or extension can require a shared server change and block the other run.

Commands that meet the claim of another one name its holder and wait for one lease, or until their own time limit. If the claim is still held then, the command ends with the holder in its answer and changes nothing. Duties of a controller do not wait and come back at their next turn. An `apply` whose environment changed between its plan and its claim, as by a repair of a controller, plans again for up to one lease. A plan that somebody saved or approved ends then, and needs a new one.

Changes of one machine claim what that machine holds. Where the plan writes more, such as a volume that stands there for the first time, the change claims that as well and plans again before it writes there.

Open [credential rotations](security.md#041-rotation) keep deployments, removals, backups and controller repair from starting, also after the process that began them exits. So does a [restore](backup-and-movement.md#05-recovery) that stopped the programs that write. The refusal says since when it is open, in which stage it stands and which commands end it. A rotation that only waits for a lost machine keeps nobody out. Neither holds up the loss or the replacement of a machine.

Local claims end with their process. Shared claims expire one minute after their last renewal. A former holder loses authority to start changes and record results. Releasing a claim leaves dispatched requests outstanding.

[`state settle`](../../cli/README.md#043-order_without_answer) asks the supplier or machine of a request before it believes what you found. Where neither can be asked, it says so and records nothing.

Use [state unlock](../../cli/README.md#042-another_run_holds_an_address) only after the holder stops. The command targets conflicting claims from its first read and lists the holders whose claims it ended in `removed`. A later claim survives even when the same worker acquired it. Use `state inspect` to see who holds the address now.

State holds generated credentials, ownership, receipts and rollback revisions. Workload archives omit deployment state. Preserve it separately to [recover access](definition.md#032-lost_state) to existing data and account for supplier objects.

[State moves](definition.md#05-stores) include deployment and workload runs, controller records, monitoring rehearsals and GitHub delivery history. To move to PostgreSQL, pass the typed request `{"to":{"postgresStore":{"url":"postgresql://deploy@db.example.com/state"}}}`.

If the [heartbeat update](observability.md#044-heartbeats) fails after the transfer, the environment stays in `remaining`. Restore access to the monitor and repeat the move with the original definition.

### [04.1]-[CONTROLLERS]

`zirbana controller install production machine:operations` enrolls a declared Linux machine and installs a systemd service with the evaluated definition. It needs shared state and its own access to state, machines, suppliers and app values. `--credentials` names an existing systemd environment file on that machine. `--workspace` names a directory there and is required for sealed files. Both paths must be absolute.

Set limits independently on `controller install`. For example, `--memory 2GiB --cpus 2 --files 4096` gives the service up to 2 GiB of memory, CPU time equivalent to 2 processors and 4096 open file descriptors. Run the install command again to change these limits.

One controller leads through a renewable claim. While the store does not answer, it works on until a sixth of a lease is left and then ends its duties, so that none of them runs beside those of the next leader. Install another for takeover. A handoff can wait while every controller is offline. A leader can also take over a named run in shared state once its worker loses the run claim. A queued run submitted without `--handoff` gets one lease interval to start locally.

Every controller announces itself to the store once per heartbeat, leader or not. With the heartbeat it says which [machines and entrances](observability.md#045-controller_alerts) it reached. The first six duties of a leader take turns, the one that is due longest first. A drift review sees no half-finished release. The other duties run beside them. A lease lasts one minute by default, and a heartbeat takes a sixth of it.

| [INDEX] | [DUTY]                                                                                     | [PERIOD]  | [TAKES_TURNS] | [WHOLE_RELEASE] |
| :-----: | :----------------------------------------------------------------------------------------- | :-------- | :------------ | :-------------- |
|  [01]   | Queued and handed-off runs                                                                 | Heartbeat | Yes           | No              |
|  [02]   | Restores that need nobody                                                                  | Heartbeat | Yes           | Yes             |
|  [03]   | Rollouts under way                                                                         | Heartbeat | Yes           | Yes             |
|  [04]   | [Grants](definition.md#034-grants) between backends                                        | Heartbeat | Yes           | Yes             |
|  [05]   | Drift review                                                                               | Lease     | Yes           | Yes             |
|  [06]   | Repair of the last release                                                                 | Lease     | Yes           | Yes             |
|  [07]   | Losses and changes of machines, updates of hosts                                           | Heartbeat | No            | Yes             |
|  [08]   | [Failed writers](postgresql.md#045-failover)                                               | Heartbeat | No            | Yes             |
|  [09]   | Entrances out of service and on their way back                                             | Heartbeat | No            | Yes             |
|  [10]   | Controllers of replaced and removed machines                                               | Heartbeat | No            | Yes             |
|  [11]   | Copies of ranges and members of pools                                                      | 1 second  | No            | Yes             |
|  [12]   | Due commands                                                                               | 1 second  | No            | Yes             |
|  [13]   | Copies whose machine has other private addresses                                           | Lease     | No            | Yes             |
|  [14]   | Queue alerts                                                                               | Lease     | No            | Yes             |
|  [15]   | Backup alerts                                                                              | Lease     | No            | Yes             |
|  [16]   | Supplier [sanitized archives](backup-and-movement.md#073-sanitized_archives), all branches | Lease     | No            | Yes             |
|  [17]   | Rehearsals                                                                                 | Lease     | No            | Yes             |
|  [18]   | Partitions created ahead                                                                   | Lease     | No            | Yes             |
|  [19]   | Database maintenance                                                                       | Lease     | No            | Yes             |
|  [20]   | Members of K3s whose certificates end soon                                                 | 12 hours  | No            | Yes             |
|  [21]   | Health report                                                                              | Heartbeat | No            | Yes             |

Each turn of [scaling](machines.md#061-scaling) ends within a lease. It reads queues and metrics, and looks at the machines only when a count changes, a copy starts or copies lack a place. What is short stands under `unmet` in `controller status`.

New runs in the queue start at once with state in PostgreSQL, and within a second in a bucket. The period is for runs that lost their worker. What another backend publishes about a grant, and a server you lend that moves, wake the leader the same way.

Deploying selected apps does not activate the duties that need a whole release, even when every app runs. After a whole release, the duties work on what runs: apps you deployed on their own since then count in their present version. When a machine or supplier object cannot be read, repair leaves it and everything that needs it as they are, restores the rest and reports the unread part. It treats a server that is off the same way, as only the [recovery of its machine](machines.md#07-loss) knows whether another one took over its databases. An app with one copy on that machine is left as a whole, and no app moves to another machine. A release that was unfinished before such a repair stays unfinished. Repair skips a superseded whole release and waits behind a different pending release. `destroy --workloads` suspends operation of that release.

When everything you declare needs SSH machines that do not answer, repair changes nothing, not even at suppliers or in [grants](definition.md#034-grants). It fails with the reason for each app and tries again until a machine answers. What other backends read of this one stays as it was. With a silent server at a supplier, repair still restores what does not need that server, as the supplier reports its size and the plan keeps its programs there.

Repairs take each image by the digest its release has. They ask a registry only where a machine lacks the image, or where a machine that ran the app does not answer, so that a copy which has to move finds one that can run it. When its image cannot be had, an app waits alone.

Repairs that fail or are cut off leave their release finished. The leader compares again one lease later and repairs what is still missing.

When an `apply` leaves an app waiting for an [import](definition.md#034-grants), machines keep the image it built, and repair starts that version once the import is there. Until then, each repair tells the other backend again what the app waits for. Its release tasks run first, as in the `apply`. A former version of the app runs on meanwhile. When the build itself reads the import, there is no image yet, and the next `apply` or delivery after the grant builds the app.

Repair tries that start once. If a process or a release task fails, the former version stays, or the app stays off if it never ran, and the next `apply` decides. A machine that does not answer is no such failure, so the next repair tries again. `controller status` names each app that waits, its producer and what is missing, or when and why its start was refused. A release task that ran and failed runs again only with [`zirbana repeat`](processes.md#04-tasks).

Waiting for a claim, or for an answer that is still under way, is no failure of a duty. Reviews of drift, private addresses, queues, backups, rehearsals and databases end as failed after 15 minutes. A restore they start for a rehearsal and a copy for sanitized archives have the time of their own `within`, and maintenance of a table has no limit. `controller status` names each failing duty with the time since which it fails and its last reason. A failed duty is due again after a heartbeat. After a lease the alert [`duty-failing`](observability.md#045-controller_alerts) opens, and the heartbeat of the environment stops.

For a whole-environment release, a named run or GitHub production promotion records the definition and source under the deployment claim before executing the change graph. A run reuses its captured source. GitHub delivery captures the production checkout. Applying a library `Proposal` directly can leave a release without these inputs.

Controller leaders need the last whole release's inputs for periodic duties. If they are missing or unreadable, the leader reports the problem and can still dispatch new deployments. For missing inputs, run `zirbana apply production` from the checkout you intend to deploy.

`controller status` names the leader and gives each machine a `state`. A `reported` machine has its running `engine`, with the `trial` of another one that it tries or refused, what was `requested` of it, its last contact by the clock of the store and whether that is recent enough to be `active`. An `enrolled` one has yet to report, and a `moved` one needs reinstallation at the new store. An `unread` one reports in the format of another engine version. Reinstall after moving state. A controller stays enrolled when its machine gets another [name](definition.md#021-aliases). `controller remove` withdraws enrollment and removes the installation when reachable. An unreachable machine can retain the service.

Enrolled controllers follow their machines. When a machine has a new server, by a [replacement](machines.md#07-loss) or an `apply`, the leader installs its controller there again. It waits for the end of that `apply`, as the definition in force leads to the former server until then. It takes its own engines and definition, copies of its own credential file and workspace to the paths of the former installation, and the limits stated there

When a machine leaves the environment, by `destroy`, by an `apply` without it or as a retired member of a pool, the leader takes its controller out. It no longer counts among those that decide a [loss](machines.md#07-loss)

When a controller does not report for a whole lease although its machine is in service, `silent` in `controller status` has it with its last contact, and [`controller-silent`](observability.md#045-controller_alerts) opens. `controller install` starts it again

Leaders without the credential file or workspace that the former installation had cannot install it again. The duty `controllers` then fails with the command to run. An environment with one controller has nobody who does this work once its machine is gone, so install more than one.

With `controller update`, the caller stages a Linux executable for each enrolled architecture in shared state and records the requested release and definition. Controllers update one after another, standbys in the order of their names and the leader last. A machine that is off does not hold up the others and updates once it is back.

Each controller first starts the new engine beside itself. That engine reads the state, the queued runs and the last whole release, writes a record beside that of the running controller, removes it and ends. It has a lease for that. Then the controller ends its duties and restarts with the new engine. This can interrupt a deployment, which the next leader finishes.

If the new engine fails where the running one does not, the controller stays with the running one. `controller status` names the refused version and the reason. One refusal ends the update on every machine. An update with another engine or a changed definition starts over. To try the same one again, repeat `controller install` on the machine that refused it.

`controller install` waits until the controller has announced itself. If the service does not start, the command fails, starts the former engine again and asks nothing of the others. Once it works, the installation states what all controllers run, as an update does. The others are asked to follow with its engine and definition, unless they were asked for the same before.

Answers of both commands and `controller status` say what each machine runs and whether it was asked to follow. A machine stays as it is if the installing caller has no engine for its architecture, or if its controller has no workspace for a sealed file of the new definition. Its status then names the reason.

## [05]-[ROLLBACK]

`zirbana rollback production` proposes the last release in which an app ran another version. A release that only gave apps their next logins, as after `rotate`, is passed over. After an interrupted deployment, rollback targets the last complete release. If the interrupted deployment covered the whole environment, rollback does too. An interrupted rollback resumes with its own target and apps unless you specify `--to`.

Use `--to <id>` with a retained environment or app revision from `state history production --json`. Targeting an app's current revision can replace a missing container. Rollback refuses to deploy a missing app dependency outside its scope. Add `--apply` to restore the target or `--out` to save the plan.

| [INDEX] | [SOURCE]              | [USED_FOR]                                                                            |
| :-----: | :-------------------- | :------------------------------------------------------------------------------------ |
|  [01]   | Chosen release        | Images, processes, sizes of copies, routes, resource requests, settings and overrides |
|  [02]   | Active secret sources | Present values of secrets named by that release                                       |
|  [03]   | Current definition    | Machines, networks, services, protection, counts and placement                        |
|  [04]   | Live services         | Queues, rows, files and task effects                                                  |

Rollback leaves the [PostgreSQL schema](postgresql.md#035-order_and_failure) as it is, whatever SQL files the checkout has, and asks the database whether the returning release still works with it. A column added since, or another comment in a file, blocks nothing. A changed or dropped object that the release uses does, and the plan names it. A release is refused too when the database has no record of its schema, as nobody knows whether it fits. The engine can still change database settings and extensions to match the returning app's requests.

Apps absent from the chosen environment release leave service and keep their data. Rollback refuses a returning app when a later recorded task attempt can have changed data, even after failure or removal of that task. A missing required resource after a rename or removal, or an unavailable image can also block the return. Apply earlier code as a new release when its tasks or schema must run again. [Data recovery](backup-and-movement.md#05-recovery) is separate.

Machines keep the images of former releases, and no containers of them. For a built app, rollback looks for a compatible image on each target machine, then by digest in the repository recorded for that release, and then on the other machines that ran it, which send it over. Keep read access to the old repository after changing registries. Without a registry, images stay on the machines that ran them. The plan names each app whose image is on one machine alone, as a loss of that machine takes it along. A prebuilt app keeps its original image reference. If that is a tag without a digest, rollback asks the registry what it names now and can return to another image than the one that ran. Containers come from the current definition, and their tags are asked for again too. Declare prebuilt images by digest to return to the same ones.

Completed deployments and rollbacks prune app revisions when no recorded machine or relevant repository retains an image. An unread location keeps the record for another observation. A superseded release stays as long as a copy of it serves, or a job is open that only its version can run. Its images leave the machines once it is gone. The state remembers which former releases have no copy and no such job left. Plans no longer count those for their jobs, also while a registry keeps their images, so a schema change that waited for them can end. For a [rollout](#012-rollouts), a controller or the command that follows it does so when the former copies have left. Export [release history](observability.md#021-releases) for longer retention.

Starting a rollback release holds automated production promotion. `zirbana release resume production` clears the hold. Direct `apply` continues to use the checkout. Rollback creates a release of its own, so the next default rollback can return to the version just left.

## [06]-[DELIVERY]

Declare GitHub delivery and run `zirbana delivery pipeline` to print a workflow for `.github/workflows`. The repository and branch default to the checkout's origin and repository default branch. Set `runner` or pass `--runner`.

Previews start from the event `pull_request_target`, which GitHub [blocks in public repositories](https://docs.github.com/en/actions/reference/security/securely-using-pull_request_target#default-policy-for-pull_request_target) by default. In a public repository, create an [Actions policy](https://docs.github.com/en/actions/how-tos/administer/control-workflow-execution) for the workflow file that allows `push`, `workflow_dispatch`, `schedule`, `merge_group` and `pull_request_target`. Without it, each pull request shows a failed run and gets no preview, while production delivery and maintenance continue. `zirbana delivery preview <number>` still creates a preview by hand. Private and internal repositories need no policy.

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
|  [05]   | Merge group for the production branch | `<production>-plan`                      | Plan the group and change nothing         |

With a merge queue, require the job `check` for the production branch. It plans what the whole group would change and fails when a part of the plan stays open, so the group is not merged. It posts no comment and needs no approval. Outside a merge group the job is skipped, which GitHub counts as passed.

Anyone who can push a branch can add a workflow there that names one of these environments. Limit the [deployment branches](https://docs.github.com/en/actions/reference/workflows-and-actions/deployments-and-environments#deployment-branches-and-tags) of each one, so that only reviewed code gets its secrets and its identity. GitHub compares them with the branch the workflow file comes from:

| [INDEX] | [GITHUB_ENVIRONMENT]                                        | [BRANCH_TO_ALLOW]             |
| :-----: | :---------------------------------------------------------- | :---------------------------- |
|  [01]   | `<production>-plan`, `<production>`                         | Production branch             |
|  [02]   | `<template>-plan`, `<template>`, `<production>-maintenance` | Default branch of the project |

If production has another branch than the default one, commit the workflow file to both. With a merge queue, allow `gh-readonly-queue/<branch>/*` for `<production>-plan` as well.

Plan, deployment and maintenance jobs need access to the same [state](definition.md#05-stores) and to systems they read or change. For the PostgreSQL example, supply `PGPASSWORD` and `ZIRBANA_ROOT_KEY` on each runner or as GitHub Actions secrets available to each job. Only the `delivery` step imports these secrets. An unset or empty secret leaves the runner's value in place. A separate S3 bucket can hold [backups](backup-and-movement.md).

With shared state, jobs can run on different machines. The plan job keeps its plan in production state, sealed to the state readers. It ends with the release of that plan, or with the delivery record when the workflow run ends without a release. Maintenance removes a plan without a record after 30 days, as GitHub waits no longer for an approval. Without `state`, every job and reporting retry needs the same persistent `~/.zirbana/store`. The workflow output alone cannot carry a local deployment to a fresh runner.

Each job requests `id-token: write` for GitHub OIDC. Configure the supplier to trust the GitHub environments that need access, by the subject `repo:<owner>/<repo>:environment:<name>`. Repositories created, renamed or transferred after 15 July 2026 have their IDs in it: `repo:<owner>@<owner-id>/<repo>@<repo-id>:environment:<name>`. Set Actions variables for AWS (`AWS_ROLE_ARN`, `AWS_REGION`), Google Cloud (`GOOGLE_WORKLOAD_IDENTITY_PROVIDER`), Azure (`AZURE_TENANT_ID`, `AZURE_CLIENT_ID`), Doppler (`DOPPLER_SERVICE_IDENTITY_ID`) or OpenBao (`BAO_ADDR`, `BAO_JWT_ROLE`). Supply other [credentials](security.md) separately.

In Actions, delivery reads the commit and the pull request from [the event of the job](../../crates/infrastructure/code-hosts/README.md#04-actions_jobs). `delivery plan` writes a job summary. It comments on the pull request for a preview, and for production on each pull request that the push merged. A merge queue pushes more than one at once. For a long push, delivery looks at its 100 newest commits, leaving out those of a pull request it already found. Delivery saves the comment in production state before posting it. Partial plans can leave a comment for retry but cannot authorize a deployment.

For a complete plan, delivery records the commit and the plan in production state and emits `basis`, the ID of the release this plan makes, after publishing the summary and any comment. Promotion and preview jobs require this output for a deployment. They execute that plan as `apply --plan` does a [saved one](#01-plans), for the same commit, and name what changed when it no longer applies. Outside the workflow, a job needs the plan job's `basis` output in `ZIRBANA_DELIVERY_PLAN_BASIS`.

Options of the command, of MCP or of an SDK choose the environment, branch and preview policy, and otherwise the definition does. The command also reads its options from `ZIRBANA_DELIVERY_ENVIRONMENT`, `ZIRBANA_DELIVERY_BRANCH`, `ZIRBANA_DELIVERY_PREVIEW` and `ZIRBANA_DELIVERY_PREVIEW_FOR`, which the generated workflow sets.

Production delivery reads the branch head again after planning and just before applying. A stale plan or a moved head detected there stops promotion with status 75. A later push can arrive while the reviewed commit is still deploying. That deployment can finish before the newer one starts. A [rollback hold](#05-rollback) blocks new production plans and promotions until `zirbana release resume production`.

Generated workflows queue the jobs of each environment, maintenance and individual pull requests separately. Of the jobs that wait for an environment, GitHub keeps the newest and cancels the others. When a newer commit arrives, reject an older run that waits for approval, as its promotion would stop with status 75. Outside Actions, `delivery` and `delivery promote` use the production branch head. Running either command again can deploy a newer commit. Direct promotions and previews create no Actions delivery record or GitHub deployment. Retiring a preview still updates its recorded deployments.

### [06.1]-[PREVIEWS]

`zirbana delivery preview <number>` reconciles a pull request. The generated workflow uses `pull_request_target` for same-repository requests to the production branch. It evaluates the production branch head's definition and uses the pull request head for app files and schemas. Edits to the definition take effect after merge.

Reviewed previews release the pull request head of their plan, from the same definition. Delivery confirms both heads and the expiry before applying. A change that comes later leaves the preview as it is: a push has a delivery of its own, and a close or the expiry retires it. A partial deployment can leave resources in a preview listed as `preparing`. These previews qualify for the same manual and automatic removal as ready previews.

Previews named `pr-<number>-<hash>` keep their identity across commits. Each shares template machines and has its own state, workloads, data and generated database passwords. New databases start empty and run their seeds, unless [`preview.data`](backup-and-movement.md#076-previews_with_data) names an environment to start from. `preview.applicationSecrets` overrides the template's application source. Supply [preview-prefixed values](security.md#02-readers) for app and build secrets. Calls to payment and mail services have real effects.

Use a separate template with existing SSH machines, self-hosted services and resources that each preview can create. Templates cannot include managed servers other than PostgreSQL that starts from a [branch](backup-and-movement.md#077-branches), provider assets, networks, backups, machine retirement, daemons or an [endpoint](definition.md#033-endpoints) with `schema: 'reconcile'`. Their entrances stand on other machines than those of production, as both need ports 80 and 443. Routes behind a tunnel need neither. Each preview has a distinct hostname label and uses [shared ingress](routes.md#04-new_versions). Routes must be public. References to a template's public URL resolve to the preview hostname.

`zirbana preview list production --json` shows the template, pull request, revision, expiry, phase and URLs. Closing a request, changing its base away from production or reaching `lifetime` from its creation makes it eligible for retirement. Later pushes do not extend that deadline.

`zirbana preview remove production <preview>` retires a preview early. Successful Actions deployments mark earlier deployments of that preview inactive, and retirement does the same for the last one. Failed ones keep their state. Later reports preserve that decision. To remove a preview by hand that Actions deployed, give `GITHUB_TOKEN` write access to deployments in its repository.

Retirement clears protection within the preview and removes its workloads, data volumes, generated logins, DNS records and created tunnels. Shared machines, zones and registry artifacts stay. A renamed production environment can take over previews when their former environment leaves the definition.

Preview phase `removing` persists until cleanup and GitHub updates finish. A failed GitHub update can leave a preview listed after its resources are gone. Repeat `preview remove` or run `delivery drift` to finish before planning another preview for that pull request. If the pull request still qualifies, a later delivery can create a new preview, without the data of the former one.

### [06.2]-[MAINTENANCE]

Generated workflows schedule maintenance every five minutes by default. With previews or a `drift` schedule, the job runs `delivery drift`, which retries comments and statuses with `GITHUB_TOKEN`. Otherwise it runs `delivery report` alone. Set `drift` to a five-field cron expression in UTC to choose another time. [Host updates](machines.md#031-upkeep) run separately through a controller or `zirbana maintain production`.

`delivery drift` retires ended previews and observes production without changing it. It uses the last applied Git commit, or the branch head when the release names none. Keep a drift schedule or run `delivery drift` after removing preview settings until all previews end.

`delivery drift` returns status 65 when a live value differs from its record. With a recorded release and a complete observation, it also returns 65 when the selected commit differs from the recorded deployment, including a change to app source. Incomplete observation alone returns 69.

### [06.3]-[GITHUB_STATUS]

Generated workflows record deliveries by Actions run ID in production state. This works with local files and shared stores. The engine posts commit status under `delivery/<production>` or `preview/<production>/<pull>`. A recorded plan can show `pending` while it awaits deployment. Failures before that point can leave only the workflow log.

Each GitHub deployment has the ID of its release as `task`. The engine reports progress and records the outcome before publishing the final status. After a success it makes earlier deployments of the environment inactive, also in production. A successful preview links to a ready URL when available.

Run `zirbana delivery report` to retry outstanding plan comments and statuses without deploying again. Reporting loads the production branch head's definition and needs access to production state. Give `GITHUB_TOKEN` read access to contents and Actions and write access to pull requests, deployments and commit statuses. Only the newest complete plan for a commit and status context can update that status.

After a lost reply, delivery [searches GitHub](../../crates/infrastructure/code-hosts/README.md#02-delivery) for the comment, deployment or status without posting again. Each search looks up to four times over seven seconds. A later attempt repeats the search and posts only after four complete misses. A duplicate can appear if GitHub takes longer to show the original.

Rerunning the plan job with the same Actions run ID, commit and pull request retries any pending comment. The job replaces a partial plan with a fresh one. It reuses a complete plan and shows the saved comment or a link to the original plan in the summary.

While a complete plan awaits deployment, a rerun can continue it. Maintenance follows the newer recorded attempt. Once a deployment has begun, it belongs to its attempt:
- "Re-run all jobs" plans again and deploys under a new GitHub deployment
- While the release still waits, that rerun says what it waits for and leaves it alone
- Rerunning the deployment job alone reports the outcome and applies nothing
- Such a job ends green while that release or preview serves, and otherwise with status 65

What GitHub shows follows from the state. `delivery report` compares each recorded delivery with the releases of production and with the previews:

| [INDEX] | [STATE]                                                    | [GITHUB_SHOWS]                                                 |
| :-----: | :--------------------------------------------------------- | :------------------------------------------------------------- |
|  [01]   | Release complete, or preview ready                         | `success`, also when the job had failed or died before         |
|  [02]   | Another release, a rollback or a stop ended a complete one | `inactive`. Its commit keeps `success`                         |
|  [03]   | Release waits, as for a person                             | `in_progress` with what it waits for. Its job ends green       |
|  [04]   | Waiting release replaced, or its preview removed           | `error` on the commit. A removed preview becomes `inactive`    |
|  [05]   | App of the release went back after the job                 | `failure` with the app and what did not finish                 |
|  [06]   | Job ended, and the release is not complete                 | `error`, until somebody completes the release                  |
|  [07]   | Deployment failed, or its run was stopped                  | `failure` with the cause, until somebody completes the release |

After a rollback of the whole environment, the next report records a deployment for the commit that serves again and ends the others. A version that went back by itself never ended the deployment before it, which stays active.

Production state keeps the record of a delivery while something about it can still change. After that, a rerun of its deployment job says that the delivery is over.

Reports can retry comments and pending statuses while the recorded attempt is active. A job that lost its connection to GitHub and goes on reports its own result in the end.

### [06.4]-[STAGING_BEFORE_PRODUCTION]

`zirbana delivery pipeline --from staging` prints a workflow that takes each push through `staging` before production:

| [INDEX] | [JOB]                | [GITHUB_ENVIRONMENT] | [OPERATION]                                          |
| :-----: | :------------------- | :------------------- | :--------------------------------------------------- |
|  [01]   | `plan-staging`       | `staging-plan`       | Plan the commit for `staging`                        |
|  [02]   | `promote-staging`    | `staging`            | Release it there and pass on the ID of that release  |
|  [03]   | `plan-production`    | `production-plan`    | Plan production from what `staging` completed        |
|  [04]   | `promote-production` | `production`         | Release that in production, once its reviewers agree |

Reviewers of `production` see its plan first, in the summary and on the pull requests. Both environments get deployments and commit statuses of their own.

- Production gets the images that `staging` runs, by digest, as with [`promote`](#021-promotion). Give `staging` a `registry` for the apps it builds
- Production reads the definition at the commit of that release, so changes to its containers, routes and settings go along
- Apps that `staging` does not run are built from the same commit
- When the release in `staging` fails or waits, the run ends there and production is not planned
- Once `staging` completed a newer release, an earlier run stops with status 75. The newer run brings production the version that `staging` runs
- Waiting for the reviewers of production holds back no delivery to `staging`
- In a merge queue, `check` plans for `staging`

Give the GitHub environments of `staging` the same secrets, trust and branch rules as those of production. The source is an option of the pipeline and never part of the definition. In the jobs of production, `ZIRBANA_DELIVERY_FROM` names it and `ZIRBANA_DELIVERY_RELEASE` holds the ID of the release that was tested. If `staging` takes that release back while the job waits for approval, or only some of its apps, the job ends without a change.

## [07]-[REMOVAL]

Remove a declaration and apply the whole environment to stop obsolete workloads. `destroy production` proposes further removals. Add `--apply` to execute or `--out` to save them. A changed object requires a fresh removal plan: before a removal begins, it compares everything it finds with what was reviewed, and refuses the whole plan when one part differs. What is gone already is no difference. The saved plan records the Docker volumes it would delete, and a different creation time, driver, mount point, scope, labels or options for the same name counts as another volume. An object that changes while the removal runs stays, and the rest goes on.

Plans list each removal with its step and the steps that end before it, in the order in which they run. After an interruption, apply the saved plan again. It reads everything anew and goes on with what is left of the reviewed removals. What another command changed meanwhile makes the plan stale. Anything found only then, such as a volume whose last user is gone since, stays and is named.

| [INDEX] | [UNDECLARED]                                    | [APPLY]                           | [DESTROY]                   |
| :-----: | :---------------------------------------------- | :-------------------------------- | :-------------------------- |
|  [01]   | App or container                                | Remove runtime                    | Remove runtime              |
|  [02]   | Daemon                                          | Remove unit and installed program | Only with `--workloads`     |
|  [03]   | Database, bucket or key-value store             | Stop unused servers, keep data    | Name with `--delete`        |
|  [04]   | Public DNS, network, tunnel or reserved address | Retain                            | Remove obsolete objects     |
|  [05]   | Managed server, volume, disk, snapshot or image | Retain                            | Name with `--delete`        |
|  [06]   | Ordered machine                                 | Retain                            | Select with `retireMachine` |
|  [07]   | Server you own                                  | Retain                            | Empty managed workloads     |
|  [08]   | Archives in the backup store                    | Retain                            | Retain and name their place |

[Ownership](definition.md#03-existing_objects) and [protection](definition.md#022-protection) limit removal. `existing` objects stay with their owners. Adopted objects require explicit deletion. An object whose [adoption failed](providers.md#041-failed_orders) still belongs to whoever had it before, so naming it only releases it. Protected objects stay until protection ends. What a [failed order](#07-removal) left is not protected, as no `apply` ever finished with it.

Objects also stay while something that is not removed with them uses them. That includes a program that only reads an [address or a field](definition.md#042-start_order), as state records what each program names. The report says who needs the object, as in `app:api/process:web needs it`. Remove both in one run, or apply the program without that value first. Programs of different backends can keep each other when neither declares its own any more. Then run `destroy --workloads` on one side, on the other, and once more on the first. A jump host stays as long as a machine behind it does, also when that machine only failed to answer.

`destroy` keeps a PostgreSQL database on a machine while another environment uses it and names the consumers. Once they let go, the plan lists the offers to withdraw. After withdrawing them, `destroy` asks again who uses the database before deleting it. The Docker network both backends shared stays while containers of the other one are on it, such as a stopped copy it keeps for a rollback. The removal is complete all the same, and a later `destroy` takes the empty network away.

Data that a restore still needs stays even when you name it. Data [lost with its machine](machines.md#071-replacement) waits for its archive, so run `backup restore` before you delete it. What a restore replaced stays until its [`--keep-until`](backup-and-movement.md#05-recovery). A hosted database server stays while a restore from it is unfinished. An unfinished self-hosted, volume or bucket restore refuses the whole removal.

Failed [supplier orders](providers.md#04-lost_replies) can leave a billable object even when a different object now serves the same address. Use the full address printed by `destroy`, including `/order:<uuid>`, to select that failed order separately. The UUID identifies the request. While nothing else stands at that address, its own name, such as `machine:web`, selects the same object, and naming both removes it once. The plan and the report name the `/order:<uuid>`. Review the supplier ID, any disk loss and the other removals in the plan before applying.

```sh
zirbana destroy production --delete "machine:web/order:$ORDER" --out removal.json
zirbana apply --plan removal.json
```

Removal requires a receipt that ties the object to the failed order. An open request at its address, anything that still uses the object, or an active resource with the same object blocks removal. If the supplier confirms the object is gone, the engine clears the failed order. Removing the failed order leaves the current replacement in place. For an object whose adoption failed, plan and report say `release` and nothing is deleted. That holds for its own address, such as `disk:ledger`, for its `/order:<uuid>` and for a server under `retireMachine`, which runs on. When failed orders leave more than one object, or an object beside the current one, `apply` lists their native IDs and deletion addresses. Remove the unwanted objects before trying again.

`destroy --workloads` can abandon an unfinished release. It skips queued [invocations](processes.md#041-scheduled_and_requested_runs) and stops active ones together before removing workload containers, release images, daemons and routes. Routes go first, and a copy ends once nobody is connected or after its [`keep.drain`](processes.md#032-leaving_copies). Connectors of tunnels and then the proxy end once no request runs through them, within the longest of these times. While commands still stop, the command names them with their machine. An unconfirmed stop can block removal. Machines, managed servers and volumes stay, and so does a protected workload with its running commands and their network. Use this operation separately from `--delete` and machine retirement.

Keep each machine declared while removing its workloads and retained data. Follow [retirement](machines.md#08-retirement) for ordered machines. Remove the environment declaration last, as commands use it to reach that environment.

[Archives](backup-and-movement.md#03-failure_and_retention) outlive their environment, and nothing expires them once the machine that prunes is gone. `destroy --workloads`, and `destroy` once no machine is declared, name each store and the prefix they stay under. Neither asks the store, so an outage there holds up no removal. `backup list` and `backup remove` reach archives only while the environment is declared, also those in a [store it left](backup-and-movement.md#033-former_stores). Delete what you no longer need before you remove its declaration.

## [08]-[NOT_BUILT]

- Give GitLab and Forgejo the same separation of trusted definitions and application revisions to keep runner credentials with trusted code
- Apply cost, region and retention policy to unchanged resources alongside changes. An unread price cannot establish a cost limit
- Return rollbacks to the digests that ran where a tag moved since. State has them for each release of an app, and for containers only the last one
- Restore supplier objects and grants while all needed SSH machines are silent. Plans would keep programs on machines of unknown size and address
