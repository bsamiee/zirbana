# [DEPLOYMENT]

`zirbana-deployment` plans, applies, rolls back and removes the backend that a Zirbana definition describes, on servers or on this computer. The `zirbana` command line and its MCP server are built on it. Use it to run the same operations inside a program of your own.

This program plans the environment `production`, prints the plan and applies it at once:

```rust
use std::env;
use std::error::Error;
use std::path::PathBuf;

use jiff::Timestamp;
use zirbana::names::Name;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::plan::{Apps, Proposal};
use zirbana_deployment::requests::defined;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let host = Host {
        root: env::current_dir()?,
        secret_root: None,
        sql: None,
        home: env::home_dir().ok_or("no home directory")?,
        path: env::var_os("PATH").unwrap_or_default(),
        engine: Engine::read(PathBuf::from("/usr/local/bin/zirbana"))?,
        started: Timestamp::now(),
    };
    let run = Run::new("release", host.started).with_signals()?;
    let released = defined(&run, &host, async |run, definition| {
        let proposal = Proposal::prepare(run, definition.document(), &Name::try_new("production")?, &Apps::new(), &host).await?;
        println!("{}", proposal.report());
        let outcome = proposal.apply(run, None).await?.outcome;
        outcome.released.iter().for_each(|app| println!("app {app} released"));
        outcome.withheld.keys().for_each(|address| println!("{address} did not run"));
        DeploymentError::all(outcome.failures)
    });
    Ok(released.await?)
}
```

`defined` evaluates `backend.ts` or `backend.py` in `Host::root` and applies the `timeout` it declares. The package runs on Linux and macOS and needs a nightly Rust toolchain.

- `Host::engine` has to be the `zirbana` executable of the same release, and not your program
- `Host::started` dates the release, and `timeout` counts from it. Set it again for each operation of a program that keeps running
- `Host::path` has to hold `node` or `python3`, whichever the definition needs
- Leave `Host::sql` at `None` to read declared SQL folders under `Host::root`
- Named runs retain schema and query files with the source archive, including Git-ignored files and files reached through symlinks
- Application, supplier and state scopes use their declared source or the process environment. [Sources](../../../docs/design/security.md)
- Images and dumps pass through the temporary folder. Where `/tmp` is memory, as on Debian 13, set `TMPDIR` to a disk

## [01]-[OPERATIONS]

[Releases](../../../docs/design/releases.md) describes what these calls do to an environment, and [backups](../../../docs/design/backup-and-movement.md) what an archive covers.

| [INDEX] | [CALL]                                                 | [EFFECT]                                                         |
| :-----: | :----------------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | `plan::inspect`                                        | Shows what would change                                          |
|  [02]   | `plan::Proposal::prepare`, then `apply`                | Plans, then releases                                             |
|  [03]   | `rollout::apply`                                       | Releases without showing a plan                                  |
|  [04]   | `plan::Executable::apply`                              | Releases a plan you saved                                        |
|  [05]   | `rollback::plan`, then `Rollback::restore`             | Returns to an earlier release                                    |
|  [06]   | `retirement::plan`, then `Retirement::apply`           | Removes apps, data or an environment, and empties former servers |
|  [07]   | `development::Session::start`, then `follow`           | Runs the backend on this computer and follows edits              |
|  [08]   | `continuity::backup`                                   | Archives databases, key-value stores, buckets and named volumes  |
|  [09]   | `continuity::removal::plan`, then `apply`              | Removes one archive                                              |
|  [10]   | `requests::backups::BackupTest`                        | Rehearses a restore in a temporary server, bucket or volume      |
|  [11]   | `inspection::repair`                                   | Completes or undoes what a killed run left                       |
|  [12]   | `delivery::preview::list`, `delivery::preview::remove` | Lists and removes preview environments                           |
|  [13]   | `rollback::resume`                                     | Lets delivery promote again after a rollback                     |
|  [14]   | `metrics::collect`                                     | Samples the hosts, services, routes and declared endpoints       |
|  [15]   | `drift::observe`                                       | Compares declarations, saved values and live observations        |
|  [16]   | `drift::inventory`                                     | Lists visible objects in the environment's accounts              |

Read `Report::unread` alongside `Report::differences`. A missing observation leaves the value unknown. A supplier that confirms removal reports the value absent. `Field::is_drifted` compares the recorded and observed values when both are known. The report identifies the last whole release. An individual resource can have a later record from a partial deployment.

In `drift::Inventory`, an object with no `address` has no confirmed declaration. A separate `related` address can identify a route sharing its hostname or a machine sharing a mesh peer's name. DNS records include their parent zone identity and the provider's native representation. A provider-specific routing policy can remain visible even when the engine cannot change it.

Call `Collection::has_failures` to detect a partial sample. `Collection::batches` returns OpenTelemetry measurements, the outcome of each attempt and logs for failures. [Observability](../../../docs/design/observability.md) covers continuous collection, shared history and release comparisons.

`requests::backups::BackupRestore` returns self-hosted data to an archive or a hosted database to a backup or time at its supplier. PostgreSQL and key-value restores compare the live and archived data, pause writers and relays during the exchange, and keep the former data until `BackupForget` removes it. Select a self-hosted bucket or named volume with `resource`. The restore saves its former contents in an archive before changing the live data. A retry resumes the recorded work. If a bucket changed in the meantime, review the remaining edits before applying them. [Recovery](../../../docs/design/backup-and-movement.md#05-recovery) describes selecting an archive and replacing a lost machine.

Read the `outcome` of `Applied` to see which changes ran and what remains.

- `released` and `removed` name the apps that changed or are gone
- `failures` holds the errors, each with its address
- `withheld` names the changes that did not run and what they waited for

Read removal errors with `retirement::Applied::unresolved`. After an interruption, repeat the operation from its saved plan while the review still matches. A release with an empty app selection remains a valid rollback target.

`delivery::preview::list` takes the production environment name. It returns the preview names, revisions, expiry times and URLs. Pass a preview name to `delivery::preview::remove` to retire its resources and mark its recorded GitHub deployments inactive. A preview stays listed until both operations finish. A subsequent pull request update can create it again with fresh data and the template's current state key.

`Apps` limits a plan to the apps you name. An empty set covers the environment, and only then does `apply` remove what the definition no longer declares.

### [01.1]-[SAVED_PLANS]

To review now and apply later, call `inspect` with `true` and serialize `Plan::executable`. This uploads the source of each app to the declared `registry`. There is no plan to save while `Plan::partial` is true, which means that something could not be read.

Store the first saved plan of an environment like a secret, as it holds the key that hides secrets in plans. `Executable::apply` returns `DeploymentError::Stale` when something changed since the review.

### [01.2]-[STOPPING_A_RUN]

For a direct library call, stop the work through its `Run` with a signal after `with_signals`, a time limit in `within`, or the token of `with_cancellation`. It then [ends in order](../../../docs/design/releases.md#03-interruption). Dropping the future can leave a process down, or both versions of an app running.

`requests::releases::Apply` records a run and follows its worker. `Progress::Run` identifies the run by environment and ID. `Progress::RunEvent` reports the stored event with its worker attempt, sequence and time. Detaching starts a worker and returns the run receipt. Handoff queues the run for a controller.

Stopping a separate follower leaves the worker running. Cancel the token from `Run::with_cancellation` on an attached `apply` to request worker cancellation.

Use `runs::operate` with `requests::runs::Action` to follow, cancel or resume a recorded run. Read its outcome in `RunReport::status` and its final sequence in `end` once it finishes. Pass `cursor` as `after` for the next page, or use the last sequence you processed if you consume the progress stream.

`defined` closes the SSH connections of its work before it returns, also after a failure, and waits until commands that still run on a server got `TERM`. For calls outside `defined`, put them in `Run::connected`, which does the same, and pass on the `Run` that it gives you.

### [01.3]-[CONTROLLERS]

`controller::install` takes an evaluated `Definition` and a `controller::Install` request naming the environment and a declared Linux machine with systemd. Controllers require shared state. Use `credentials` for a systemd environment file and `workspace` for the folder holding relative sealed files on that machine. Set `memory`, `cpus` and `files` to limit the service's memory, processor time and open files.

`controller::status` reports enrollment, leadership, engine versions and each machine's last report. One controller holds leadership through a renewable claim. Enroll another machine in the same environment for automatic takeover after the claim expires. `apply --handoff` returns a run identity for the controller to pick up. Controllers use the retained definition and source for that run.

If the store rejects a credential, the controller reopens its configured source and continues under the same claim while it remains valid. When the systemd environment file changes, the controller restarts to load it.

`controller::update` stages the caller's engine release in shared state. Each controller activates its binary and document together and restarts under systemd. To run a private release on both x64 and ARM64 hosts, put both Linux engines and `SHA256SUMS` in `ZIRBANA_ENGINE_ASSETS` for install and update. The controller keeps the other architecture's engine alongside its own for host installs.

After a state move, reinstall each controller using the definition of the destination store. The old enrollment cannot accept handoffs there. `controller::remove` withdraws enrollment first, then removes the service. It returns the fleet status and any error reaching or cleaning up the machine. Repeat the removal once the machine is reachable.

### [01.4]-[HOST_MAINTENANCE]

Set `maintenance` on the environment and apply it. `requests::upkeep::Maintenance` and the controller dispatch distribution security updates and installed Docker updates in that window. The operation records each host before dispatch and waits for its workloads and ingress before taking the next one. It resumes the recorded host after interruption.

Maintenance skips hosts with running jobs. During updates and reboots the controller holds queued jobs for that host. Jobs on other hosts can run between maintenance steps. A reboot that missed its window waits for the next one, and the recovered host can run jobs while it waits.

Use `machine.upkeep` to set packages, files and sysctls and to turn on the host firewall. The firewall combines the SSH operators and route ports of participating environments on each host. Set the source ranges of future SSH connections before turning it on.

### [01.5]-[SCHEDULED_AND_REQUESTED_WORK]

Use `requests::workloads::StartWorkload` to start a deployed manual container or a manual or scheduled app process. Set `id` once per intended invocation and reuse that UUID on a retry. A lost reply then returns the existing run for that workload and environment. Omitting the ID requests a new invocation.

`requests::workloads::WorkloadRuns` returns the latest ten runs by default. Each record keeps the request time, due time, machine, status and available output after the runtime is removed. See [processes](../../../docs/design/processes.md) for the calendar, overlap and missed-time rules.

## [02]-[LOCAL_APPLY]

`Session::start` runs services and apps on this computer, and `rollout::apply` with `Target::Local` runs services, containers and daemons without the apps. [Development](../../../docs/design/development.md) says what stays afterwards.

- Keep the `Session`. Its containers go 10 seconds after the last holder ended, and `follow` keeps it until the run is stopped
- Call `sessions::Broker::connect` with your Docker client. Keep the lease from `Broker::hold` and label the objects with `Broker::owner`
- `follow` hands your `Reply` the session, then its state after each edit
- Read `Session::outcome`. `start` succeeds when one app serves, even if others failed
- Call `Edits::open` before you load the definition, so that `follow` also sees edits made during the start. With `None`, it follows no edits
- On Linux, Docker is installed if there is none, and your user joins the group `docker`. A plan names both and does neither
- When `DeploymentError::needs_group` is true, start your program again with `zirbana_machine::docker::with_group`

Sessions run a `release` task again when it failed, was cut off, or one of these differs from its last successful run:
- Image of the app, or declaration of the task
- Settings and secrets of the app
- Identity of a database, bucket or key-value store the app requests, which changes when it is deleted and created again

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

Use `requests::each` with a `Visitor` to discover the arguments and output type of every operation, as the command line and the [MCP server](../mcp/README.md) do. Implement `Reply<R>` to receive typed reports as a request runs, or use `requests::invoke` to collect its result or the partial result of a failure as JSON. Set `Run::with_progress` to receive changes, run IDs and updates to a local session. Wrap a value that can hold a secret in `Withheld`.
