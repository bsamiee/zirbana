# [DEPLOYMENT]

`zirbana-deployment` plans, applies, rolls back and removes the backend that a Zirbana definition describes, on servers or on this computer. The `zirbana` command line and its MCP server are built on it. Use it to run the same operations inside a program of your own.

Use [nightly Rust](../../../rust-toolchain.toml) on Linux or macOS. Pin the Zirbana libraries to the revision of the `zirbana` executable.

```toml
[dependencies]
jiff = "1"
tokio = { version = "1", features = ["macros", "rt"] }
zirbana = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-deployment = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

Run this program in the definition's folder with the executable path and a named environment. It prints the proposal and immediately applies it to the whole environment in this process. Use [a saved plan](#011-saved_plans) for a separate review.

```rust
use std::env;
use std::error::Error;

use jiff::Timestamp;
use zirbana::names::Name;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::definition::Source;
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::plan::Proposal;
use zirbana_deployment::requests::releases::Apply;
use zirbana_deployment::requests::{Operation, defined};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = env::args_os().skip(1);
    let engine = Engine::read(arguments.next().ok_or("missing engine path")?.into())?;
    let name = Name::try_new(arguments.next().ok_or("missing environment")?.into_string().map_err(|_| "invalid environment name")?)?;
    let host = Host {
        root: env::current_dir()?,
        definition: Source::Project,
        secret_root: None,
        sql: None,
        home: env::home_dir().ok_or("no home directory")?,
        path: env::var_os("PATH").unwrap_or_default(),
        engine,
        started: Timestamp::now(),
    };
    let run = Run::new(Apply::NAME, host.started).with_signals()?;
    defined(&run, &host, async |run, definition| {
        let proposal = Proposal::prepare(run, definition.document(), &name, &Apps::new(), &host).await?;
        println!("{}", proposal.report());
        let outcome = proposal.apply(run).await?.outcome;
        outcome.released.iter().for_each(|app| println!("app {app} released"));
        outcome.removed.iter().for_each(|app| println!("app {app} removed"));
        outcome.withheld.keys().for_each(|address| println!("{address} did not run"));
        DeploymentError::all(outcome.failures)
    }).await?;
    Ok(())
}
```

`requests::defined` evaluates the definition in `Host::root`, such as `backend.ts`. With `Source::Document` in `Host::definition` it reads that [compiled definition](../../../docs/design/definition.md#011-compiled_definitions) instead. The closure receives a `Run` with the shortest time limit that the caller or the definition set.

- Use a fresh `Host::started` for each operation. Pass it to `Run::new` so the deadline includes time spent loading the definition
- Include `node` or `python3` in `Host::path` and install the [matching SDK](../../../README.md#01-start) for the definition
- Leave `Host::sql` at `None` to read declared SQL folders under `Host::root`
- Named runs retain schema and query files with the source archive, including Git-ignored files and files reached through symlinks
- Application, supplier and state scopes use their declared source or the process environment. [Sources](../../../docs/design/security.md)
- Images and dumps pass through the temporary folder. Where `/tmp` is memory, as on Debian 13, set `TMPDIR` to a disk

## [01]-[OPERATIONS]

[Releases](../../../docs/design/releases.md) describes what these calls do to an environment, and [backups](../../../docs/design/backup-and-movement.md) what an archive covers.

| [INDEX] | [CALL]                                               | [EFFECT]                                                         |
| :-----: | :--------------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | `plan::inspect`                                      | Shows what would change                                          |
|  [02]   | `plan::Proposal::prepare`, then `apply`              | Plans, then releases                                             |
|  [03]   | `releases::apply`                                    | Releases without showing a plan                                  |
|  [04]   | `plan::Executable::apply`                            | Releases a plan you saved                                        |
|  [05]   | `releases::rollback::plan`, then `Rollback::restore` | Returns to an earlier release                                    |
|  [06]   | `retirement::plan`, then `Retirement::apply`         | Removes apps, data or an environment, and empties former servers |
|  [07]   | `requests::development::Up`, then `answer`           | Runs the backend on this computer and follows edits              |
|  [08]   | `continuity::backup`                                 | Archives databases, key-value stores, buckets and named volumes  |
|  [09]   | `continuity::removal::plan`, then `apply`            | Removes one archive                                              |
|  [10]   | `requests::backups::BackupTest`                      | Rehearses a restore in a temporary server, bucket or volume      |
|  [11]   | `inspection::repair`                                 | Resolves interrupted changes where evidence permits              |
|  [12]   | `releases::delivery::preview::list` and `remove`     | Lists and removes preview environments                           |
|  [13]   | `releases::rollback::resume`                         | Lets delivery promote again after a rollback                     |
|  [14]   | `observation::metrics::collect`                      | Samples the hosts, services, routes and declared endpoints       |
|  [15]   | `plan::drift::observe`                               | Compares declarations, saved values and live observations        |
|  [16]   | `plan::drift::inventory`                             | Lists visible objects in the environment's accounts              |

Read `Report::unread` alongside `Report::differences`. A missing observation leaves the value unknown. A supplier that confirms removal reports the value absent. `Field::is_drifted` compares the recorded and observed values when both are known. The report identifies the last whole release. An individual resource can have a later record from a partial deployment.

In `plan::drift::Inventory`, an object with no `address` has no confirmed declaration. A separate `related` address can identify a route sharing its hostname or a machine sharing a mesh peer's name. DNS records include their parent zone identity and the provider's native representation. A provider-specific routing policy can remain visible even when the engine cannot change it.

Call `Collection::has_failures` to detect a partial sample. Display or serialize the collection to read the results. Pass it to `observation::publish` to store the readings and optionally [export them over OTLP](../../../docs/design/observability.md).

`requests::backups::BackupRestore` returns self-hosted data to an archive or a hosted database to a backup or time at its supplier. PostgreSQL and key-value restores compare the live and archived data, pause writers and relays during the exchange, and keep the former data until `BackupForget` removes it. Select a self-hosted bucket or named volume with `resource`. The restore saves its former contents in an archive before changing the live data. A retry resumes the recorded work. If a bucket changed in the meantime, review the remaining edits before applying them. [Recovery](../../../docs/design/backup-and-movement.md#05-recovery) describes selecting an archive and replacing a lost machine.

`containers::volumes::Declaration::open` creates or reopens a [named volume](../../../docs/design/machines.md#051-volumes). Pass the mount of the supplier disk when the volume declares one. It returns a `Retained` record, whose `storage` holds the `archive` address the volume was first saved under.

Read the `outcome` of `Applied` to see which changes ran and what remains.

- `released` and `removed` name the apps that changed or are gone
- `failures` includes errors by address and any interruption of the run itself
- `withheld` maps each skipped change to the producers it lacks, with the reason for each. An empty map means the run stopped first

Read removal errors with `retirement::Applied::unresolved`. After an interruption, repeat the operation from its saved plan while the review still matches. A release with an empty app selection remains a valid rollback target.

`preview::list` takes the production environment name. It returns the preview names, revisions, expiry times and URLs. Pass a preview name to `preview::remove` to retire its resources and mark its recorded GitHub deployments inactive. A preview stays listed until both operations finish. A subsequent pull request update can create it again with fresh data and the template's current state key.

`definition::target::Apps` selects apps and their dependencies. An empty set covers the environment. Only a complete deployment of the whole environment removes undeclared apps. Protected apps stay in place.

### [01.1]-[SAVED_PLANS]

To exchange deployment plans with a [release build](../../../.github/workflows/release.yml), set `ENGINE_BUILD_REVISION` to the same full commit ID when compiling your program. Without it, the library identifies the engine by executable digest. Both programs must use the same engine identity.

For a file that `apply --plan` can read, set `out` on `requests::releases::Plan` for a named environment. The request can stage app sources in a registry. It seals the file when the environment has state readers. The serialized report omits the executable plan.

To store a plan yourself, pass `true` as the last argument of `plan::inspect`. Match `report.executable` on `Some(definition::disclosure::Kept(executable))` to get a `Box<plan::Executable>`. Partial reports, local plans and plans awaiting operator access have no executable.

Protect the executable plan as you would the state. On the first deployment it can contain the key used to hide secrets in future plans. Call `Executable::apply` with the current definition. A change that invalidates the review returns `DeploymentError::Stale`.

### [01.2]-[STOPPING_A_RUN]

For a direct library call, stop the work through its `Run` with a signal after `with_signals`, a time limit in `within`, or the token of `with_cancellation`. It then [ends in order](../../../docs/design/releases.md#03-interruption). Dropping the future can leave a process down, or both versions of an app running.

`requests::releases::Apply` records a run and follows its worker. `Progress::Run` identifies the run by environment and ID. `Progress::RunEvent` reports the stored event with its worker attempt, sequence and time. Detaching starts a worker and returns the run receipt. Handoff queues the run for a controller.

While `apply` follows its worker, cancelling the token supplied to `Run::with_cancellation` requests worker cancellation. A signal or deadline can end the wait while the worker continues. Stopping a separate follower leaves the worker running.

Pass the target and run ID to `releases::runs::operate`. Choose a `requests::runs::Action`.

- `Follow` waits for a terminal status. Read `RunReport::status` even when the call succeeds
- `Cancel` requests cancellation and returns the observed status. Work can finish before the worker sees the request
- `Resume` can requeue a failed, cancelled or interrupted run. [Review newer releases](../../../docs/design/releases.md#03-interruption) first

`RunReport::events` holds at most one page. Pass `cursor` as `after` for the next page while `end.is_some_and(|last| cursor < last)`. Failed and cancelled runs can have an unknown final sequence. Read `status` for the outcome and follow the same run later to recover missing events. When consuming the progress stream, resume from the last sequence you processed.

`defined` attempts to stop outstanding remote commands and close their SSH connections on success and failure. A disconnect deadline or another signal can interrupt cleanup. For work outside `defined`, call `Run::connected` and pass its `Run` to each operation.

### [01.3]-[CONTROLLERS]

`controller::install` takes an evaluated `Definition` and a `controller::Install` request naming the environment and a declared Linux machine with systemd. Controllers require shared state. Use `credentials` for a systemd environment file and `workspace` for the folder holding relative sealed files on that machine. Set `memory`, `cpus` and `files` to limit the service's memory, processor time and open files.

`controller::status` reports enrollment, leadership, engine versions and each machine's last report. One controller holds leadership through a renewable claim. Enroll another machine in the same environment for automatic takeover after the claim expires. `apply --handoff` returns a run identity for the controller to pick up. Controllers use the retained definition and source for that run.

Use `requests::releases::Apply` for the whole environment to retain the [inputs the controller needs](../../../docs/design/releases.md#041-controllers) for schedules, drift reports and repair. The direct `Proposal` call above runs in the caller and leaves no worker to retain its input files.

If the store rejects a credential, the controller reopens its configured source and continues under the same claim while it remains valid. When the systemd environment file changes, the controller restarts to load it.

`controller::update` stages the caller's engine release in shared state. Each controller activates its binary and document together and restarts under systemd. To run a private release on both x64 and ARM64 hosts, put both Linux engines and `SHA256SUMS` in `ZIRBANA_ENGINE_ASSETS` for install and update. The controller keeps the other architecture's engine alongside its own for host installs.

After a state move, reinstall each controller using the definition of the destination store. The old enrollment cannot accept handoffs there. `controller::remove` withdraws enrollment first, then removes the service. It returns the fleet status and any error reaching or cleaning up the machine. Repeat the removal once the machine is reachable.

### [01.4]-[HOST_MAINTENANCE]

Set `maintenance` on the environment and apply it. `requests::upkeep::Maintenance` and the controller dispatch distribution security updates and installed Docker updates in that window. The operation records each host before dispatch and waits for its workloads and ingress before taking the next one. It resumes the recorded host after interruption.

Each host keeps package command results after systemd collects the unit. When a command starts but records no exit, `MaintenanceReport::uncertain` identifies the invocation. Inspect the package log on that machine. Pass the invocation ID in `completed` to record success or in `retry` to run it again during an open window.

Maintenance skips hosts with running jobs. During updates and reboots the controller holds queued jobs for that host. Jobs on other hosts can run between maintenance steps. A reboot that missed its window waits for the next one, and the recovered host can run jobs while it waits.

Use `machine.upkeep` to set packages, files and sysctls and to turn on the host firewall. The firewall combines the SSH operators and route ports of participating environments on each host. Set the source ranges of future SSH connections before turning it on.

### [01.5]-[SCHEDULED_AND_REQUESTED_WORK]

Use `requests::workloads::StartWorkload` to start a deployed manual container or a manual or scheduled app process. Set `id` once per intended invocation and reuse that UUID on a retry. A lost reply then returns the existing run for that workload and environment. Omitting the ID requests a new invocation.

`requests::workloads::WorkloadRuns` returns the latest ten runs by default. Each record keeps the request time, due time, machine, status and available output after the runtime is removed. See [processes](../../../docs/design/processes.md) for the calendar, overlap and missed-time rules.

## [02]-[LOCAL_APPLY]

`requests::development::Up` runs services and apps on this computer and [follows edits](../../../docs/design/development.md#011-edits). `releases::apply` with `Target::Local` runs services, containers and daemons without the apps. [Development](../../../docs/design/development.md#02-what_stays) says what stays afterwards.

- `Up::answer` runs until its `Run` is cancelled or receives a signal. It returns the failures when nothing serves after the first attempt
- Time limits of the `Run` cover the first attempt alone
- `Reply::send` receives an `Update` with the [session](../../../docs/design/development.md#012-reports) for each change
- `Update::lines` holds the lines a terminal prints
- To run a definition your program compiled, set `Host::definition` to `Source::Document`. `up` then follows the sources of its apps
- Cleanup starts after the last lease of the checkout ends and its grace period expires
- For a separate lease, pass the home directory, engine and Docker client to `development::sessions::SessionProcess::connect`
- Keep the client from `SessionProcess::hold` and label the objects with `SessionProcess::owner`
- On Linux, Docker is installed if there is none, and your user joins the group `docker`. A plan names both and does neither
- When `DeploymentError::needs_group` is true, start your program again with `zirbana_machine::docker::with_group`

## [03]-[ERRORS]

`DeploymentError::class` says what a repetition would do. For more than one failure, it is the lowest row that applies.

| [INDEX] | [CLASS]       | [CALLER]                                                        |
| :-----: | :------------ | :-------------------------------------------------------------- |
|  [01]   | `Unavailable` | Restore access to the machine, supplier or service, then repeat |
|  [02]   | `Retry`       | Repeat later, from a new plan                                   |
|  [03]   | `Refused`     | Correct the definition, or plan again                           |
|  [04]   | `Forbidden`   | Correct the credential or the host key                          |
|  [05]   | `Defect`      | Report it, as the engine is at fault                            |

`advice` returns the request that helps, and prints as its command. When another run holds an address, it is `state inspect`, which ends nothing. Release that claim only when [the run has stopped](../../../cli/README.md#042-another_run_holds_an_address). The advice is the same when an order got no reply. [Look at the supplier](../../../cli/README.md#043-order_without_answer) before you send another, or you can pay twice.

## [04]-[OWN_INTERFACE]

Use `requests::each` with a `Visitor` to discover each operation's arguments, output type and effect, as the command line and the [MCP server](../mcp/README.md) do. Override `Visitor::run` to receive the handler for each retained run operation. Call `handler(request, &run, &host).await` to take ownership of its `RunReport`. Call `operation.project().resolve(directory, &definition).await` on the parsed operation, with the `Source` that `Host::definition` gets, to find the root for `Host`.

### [04.1]-[REPORTS_AND_PROGRESS]

Implement `Reply<R>` to receive typed reports from `Request::answer` as they arrive. Each `Reply::send` borrows the report for that call.

For JSON, `requests::invoke` collects all reports for `Answers::Each` and keeps the latest for `Once` and `Held`. On failure, it returns the error and any partial result. After a successful `run follow` request, read `RunReport.status` to learn whether the deployment succeeded.

Register a callback with `Run::with_progress` to receive changes and [run events](#012-stopping_a_run). Fold the events of `up` with `Session::apply` for its state and a line to print. `progress::Steps` turns what Docker and BuildKit report on a component into the step to show, with its bytes. Warnings before a bucket restore or Slack retry reach the callback as `Progress::BucketRestore` or `Progress::Resend`. Following a run replays only numbered events.

Use `Failure::from_error` to keep the source positions and run identity if sending the reply also failed. When `failure.next` supplies a `SuggestedCall`, match the variant for the recovery arguments and optional project directory. Stale removals suggest a new review with the original selection.

For a type that implements `definition::disclosure::Disclose`, `Withheld::from(value)` stores the redacted value returned by `value.disclosed()`. It cannot wrap an arbitrary secret.

### [04.2]-[COMMANDS]

For `exec`, `connect` and `logs`, import `requests::Command` and call `command.execute(&run, &host, None).await` to use the caller's streams. Pass `Some(Streams { stdout, stderr })` to supply writers and keep the deadline in effect during execution. With writers, `exec` and `connect` read input from the request's `stdin` field. The outer result reports engine errors. The inner result distinguishes `ExitStatus` from `Cancel`.

Use `command.capture(&run, &host, Capture::default).await` to collect text. The factory creates a separate [`zirbana_terminal::capture::Capture`](../../hosts/terminal/capture.rs) for each stream. The default retains up to 512 KiB at each end of the stream. When `value` is `CapturedText::Ends`, read `omitted_bytes` for the size of the gap.

`Ok(Execution)` sets one of `exit_code`, `signal` or `interruption`. Nonzero exit codes still return `Ok`. If the operation fails after writing output, `capture` returns the error and a partial `Execution` without an exit code, signal or interruption.
