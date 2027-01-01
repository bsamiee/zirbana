# [DEPLOYMENT]

`zirbana-deployment` plans, applies, rolls back and removes the backend that a Zirbana definition describes, on servers or on this computer. The `zirbana` command line and its MCP server are built on it. Use it to run the same operations inside a program of your own.

Use [nightly Rust](../../../rust-toolchain.toml) on Linux or macOS. Pin the Zirbana libraries to the revision of the `zirbana` executable.

```toml
[dependencies]
tokio = { version = "1", features = ["macros", "rt"] }
zirbana = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-deployment = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

Run this program in the definition's folder. It prints what would change in `production` and applies it at once to the whole environment in this process. Use [a saved plan](#011-saved_plans) for a separate review.

```rust
use std::env;
use std::error::Error;

use zirbana::literal;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::plan::Review;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let engine = Engine::read("/usr/local/bin/zirbana".into())?;
    let host = Host::new(env::current_dir()?, env::home_dir().ok_or("no home directory")?, engine);
    let run = Run::new("apply").with_signals()?;
    run.operate(&host, &literal!(Name, "production"), async |operator| {
        let intended = operator.intended(&Apps::new()).await?;
        let proposal = operator.plan(&intended, Review::default()).await?;
        println!("{}", proposal.plan);
        let outcome = proposal.apply().await?.outcome;
        outcome.released.iter().for_each(|app| println!("app {app} released"));
        outcome.withheld().for_each(|(address, _)| println!("{address} did not run"));
        DeploymentError::all(outcome.into_errors())
    }).await?;
    Ok(())
}
```

`Run::operate` evaluates the definition in `Host::root`, such as `backend.ts`, and lends an `Operator` of the environment. With `DefinitionSource::Document` in `Host::definition` it reads that [compiled definition](../../../docs/design/definition.md#011-compiled_definitions) instead. `Run::open` lends a `Context` of a `definition::target::Target`, which is this checkout or a named environment. Inside both, `run` has the shortest time limit that the caller or the definition set.

- To evaluate once for more than one environment, call `Definition::load` and then its own `operate` and `open`
- `Host::new` takes the search path of your process
- Make a new `Run` for each operation, as its time limit counts from `Run::new`. `Run::since` counts from an earlier start of your program
- Include `node` or `python3` in `Host::path` and install the [matching SDK](../../../README.md#01-start) for the definition
- Leave `Host::sql` at `None` to read declared SQL folders under `Host::root`
- Named runs retain schema and query files with the source archive, including Git-ignored files and files reached through symlinks
- Application, supplier and state scopes use their declared source or the process environment. [Sources](../../../docs/design/security.md)
- Images and dumps pass through the temporary folder. Where `/tmp` is memory, as on Debian 13, set `TMPDIR` to a disk

## [01]-[OPERATIONS]

[Releases](../../../docs/design/releases.md) describes what these calls do to an environment, and [backups](../../../docs/design/backup-and-movement.md) what an archive covers.

| [INDEX] | [CALL]                                             | [EFFECT]                                                         |
| :-----: | :------------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | `Operator::plan`, with the `plan` of its proposal  | Shows what would change in an environment                        |
|  [02]   | `Operator::plan`, then `Proposal::apply`           | Plans, then releases                                             |
|  [03]   | `Operator::apply`                                  | Releases to an environment without showing a plan                |
|  [04]   | `plan::Executable::apply`                          | Releases a plan you saved                                        |
|  [05]   | `Operator::rollback`, then `Operator::plan`        | Returns to an earlier release. `promotion` takes a tested one    |
|  [06]   | `Operator::retirement`, then `Retirement::apply`   | Removes apps, data or an environment, and empties former servers |
|  [07]   | `Call::perform` of `requests::development::Up`     | Runs the backend on this computer and follows edits              |
|  [08]   | `Operator::back_up`                                | Archives databases, key-value stores, buckets and named volumes  |
|  [09]   | `Operator::archive_removal`, then `Removal::apply` | Removes one archive                                              |
|  [10]   | `requests::backups::BackupTest`                    | Rehearses a restore in a temporary server, bucket or volume      |
|  [11]   | `Operator::settle` and `settle_request`            | Resolves interrupted changes, or one as you decide               |
|  [12]   | `Operator::previews` and `remove_preview`          | Lists and removes preview environments                           |
|  [13]   | `Operator::resume_delivery`                        | Lets delivery promote again after a rollback                     |
|  [14]   | `Operator::repair`                                 | Restores what a finished release lost, as a controller does      |
|  [15]   | `Context::sample`                                  | Samples the hosts, services, routes and declared endpoints       |
|  [16]   | `Operator::drift`                                  | Compares declarations, saved values and live observations        |
|  [17]   | `Operator::account_objects`                        | Lists visible objects in the environment's accounts              |
|  [18]   | `Context::images`                                  | Says what needs each image in a registry, and removes the rest   |
|  [19]   | `requests::backups::BackupCreate`                  | Archives as `Operator::back_up` does, or without private rows    |
|  [20]   | `Context::connect` and `logs`                      | Opens a program at an address, or reads what it prints           |
|  [21]   | `Context::daemon_status` and `restart_daemon`      | Finds the units of a daemon, and restarts one                    |
|  [22]   | `Context::with_queue`                              | Runs a call of `zirbana-jobs` where a queue has its database     |
|  [23]   | `Operator::machines`                               | Says which machines serve, and what the others wait for          |
|  [24]   | `Operator::drain_machine` and `readmit_machine`    | Takes a machine out of service, or brings it back                |
|  [25]   | `Operator::replace_server`                         | Shows or orders a new server for a machine                       |
|  [26]   | `Operator::clusters` and `recover_cluster`         | Lists K3s clusters, and returns one to a snapshot                |
|  [27]   | `Operator::switch_over`                            | Shows or changes which server of a database writes               |
|  [28]   | `Operator::alerts` and `silence_alerts`            | Reads and silences the alerts of the monitors                    |
|  [29]   | `Host::initialize`                                 | Finds the apps of a folder and writes a definition               |
|  [30]   | `Operator::costs`                                  | Prices what an environment declares, and reads its bills         |
|  [31]   | `Monitor::new` and `run`                           | Collects and evaluates on a machine, as its `monitor` does       |

Read `Report::unread` alongside `Report::differences`. A missing observation leaves the value unknown. A supplier that confirms removal reports the value absent. `Field::is_drifted` compares the recorded and observed values when both are known. The report identifies the last whole release. An individual resource can have a later record from a partial deployment.

`Operator::costs`, `account_objects` and `import_releases`, `Context::images` and other operations that ask many sources return a pair: the report, and what keeps it from being whole. A supplier that does not answer leaves the quotes of the others in the report, so look at the second value before you act on the first.

```rust
let (report, unread) = operator.costs(None).await?;
println!("{report}");
unread.map_or(Ok(()), Err)?;
```

In `plan::drift::Inventory`, an object with no `address` has no confirmed declaration. A separate `related` address can identify a route sharing its hostname. A peer of a mesh has the address of the membership that recorded it, whatever its name. DNS records include their parent zone identity and the provider's native representation. A provider-specific routing policy can remain visible even when the engine cannot change it.

Call `Collection::has_failures` to detect a partial sample. Display or serialize the collection to read the results. Pass it to `Context::publish` to store the readings and optionally [export them over OTLP](../../../docs/design/observability.md).

`Operator::restore` plans the return of self-hosted data to an archive or an instant, of a whole server to an instant, or of a hosted database to a backup or time at its supplier. `Operator::withdrawal` plans giving it up, and `Operator::former_data` the removal of what it replaced. `restore` and `withdrawal` answer with a `RestorePlan`, which has a case for data of the environment and one for a supplier. Show each plan to a person, then call `apply` on it or on the plan its case holds. PostgreSQL and key-value restores compare the live and archived data, pause writers and relays during the exchange, and keep the former data until its removal. Select a self-hosted bucket or named volume by its address. The restore saves its former contents in an archive before changing the live data. A retry resumes the recorded work, and giving it up says first what each source is left with. If a bucket changed in the meantime, review the remaining edits before applying them. A controller finishes a restore that needs nobody any more. [Recovery](../../../docs/design/backup-and-movement.md#05-recovery) describes selecting an archive and replacing a lost machine.

With `sanitized`, `requests::backups::BackupCreate` leaves out what `copies` of each resource names. It changes the rows of PostgreSQL at a supplier on a temporary copy of the server there. `continuity::CreatedArchives::copies` names each copy it deleted. A copy that an interruption left stands in the state as `state::work::servers::CopiedServer`, and later calls delete it. On a schedule, the leader makes these archives in `controller::Duty::SanitizedArchives`. [Sanitized archives](../../../docs/design/backup-and-movement.md#073-sanitized_archives) says which ones and what the copy costs.

`containers::volumes::Declaration::open` creates or reopens a [named volume](../../../docs/design/machines.md#051-volumes). Pass the mount that holds it when the volume declares a `storage`, with `Origin::disk` for a disk at a supplier. It returns a `StoredVolume` with the name Docker knows, the `place` that holds the files, the machines it is mounted `on` and the `archive` address the volume was first saved under.

Read the `outcome` of `Applied` to see which changes ran and what remains.

- `released` and `removed` name the apps that changed or are gone
- `unfinished` maps each unfinished change to its state: `Failed`, `Withheld` or `Rolling`
- `awaited` in the JSON of a failure says that the change waits for something and goes on later
- `Rolling` stands for a release that waits for a person between steps
- `failures` holds errors that belong to no address, such as an interruption of the run itself
- `notes` says what the run found that somebody else has to change, such as a closed UDP port of a mesh or rules for a policy file kept in Git

Pending requests stay open, for example because an order is unpaid. Withheld changes map the producers they lack to the reason for each, and the map is empty if the run stopped first. `is_complete` answers whether nothing is left. `into_errors` joins the errors of both fields, each at its address. It includes the pending requests, so a caller never takes a release that waits for a finished one.

`Retirement::removals` holds what goes, each with its target, its effect and its step. `retirement::Applied::into_parts` gives the outcomes of a removal and its errors. After an interruption, repeat the operation from its saved plan while the review still matches. Once it does not, `apply` fails with `Stale` as for a plan. A release with an empty app selection remains a valid rollback target.

`Operator::previews` of the production environment returns the preview names, revisions, expiry times and URLs. Pass a preview name to `Operator::remove_preview` to retire its resources and mark its recorded GitHub deployments inactive. `Removed::applied` has the outcomes, and nothing when no preview has that name. A preview stays listed until both operations finish. A subsequent pull request update can create it again with fresh data and the template's current state key.

`definition::target::Apps` selects apps and their dependencies. `Operator::intended` takes such a selection. `Operator::rollback` and `Operator::promotion` answer with an `Intended` too, which `Operator::plan` takes in the same way. An empty set covers the environment. Only a complete deployment of the whole environment removes undeclared apps. Protected apps stay in place, and so does an app that another backend [uses](../../../docs/design/definition.md#034-grants).

### [01.1]-[SAVED_PLANS]

To exchange deployment plans with a [release build](../../../.github/workflows/release.yml), set `ENGINE_BUILD_REVISION` to the same full commit ID when compiling your program. Without it, a program built from source is identified by the build ID of its linker, and any other by the digest of its executable. On Linux, pass `-Wl,--build-id=sha1` to the linker, as an executable without a build ID is read whole at each start. Both programs must use the same engine identity.

For a file that `apply --plan` can read, set `out` in the `file` of `requests::releases::Plan` for a named environment. The request can stage app sources in a registry. It seals the file when the environment has state readers. The serialized report omits the executable plan.

To store a plan yourself, pass `Review::saving()` to `Operator::plan`. `Proposal::executable` is then the `plan::Executable` to store. Partial reports, local plans and plans awaiting operator access have no executable.

Protect the executable plan as you would the state. On the first deployment it can contain the key used to hide secrets in future plans. Call `Executable::apply` with the current definition. A change that invalidates the review returns a failure whose `find::<Stale>()` says why.

### [01.2]-[STOPPING_A_RUN]

For a direct library call, stop the work through its `Run` with a signal after `with_signals`, a time limit in `within`, or the token of `with_cancellation`. It then [ends in order](../../../docs/design/releases.md#03-interruption). Dropping the future can leave a process down, or both versions of an app running.

`requests::releases::Apply` records a run and follows its worker. `Progress::Run` identifies the run by environment and ID. `Progress::RunEvent` reports the stored event with its worker attempt, sequence and time. Detaching starts a worker and returns the run receipt. Handoff queues the run for a controller.

While `apply` follows its worker, cancelling the token supplied to `Run::with_cancellation` requests worker cancellation. A signal or deadline can end the wait while the worker continues. Stopping a separate follower leaves the worker running.

Pass the run ID to `Context::control_run` of its environment, or of this computer. Choose a `releases::runs::Action`.

- `Follow` waits for a terminal status. Read `RunReport::status` even when the call succeeds
- When the worker was killed, `Follow` reports `Progress::Takeover` and waits for an enrolled controller
- Without such a controller, `Follow` then fails with the class `Retry` and a `next`
- `Cancel` requests cancellation and returns the observed status. Work can finish before the worker sees the request
- `Resume` can requeue a failed, cancelled or interrupted run. [Review newer releases](../../../docs/design/releases.md#03-interruption) first

`RunReport::events` holds every event behind the `after` you passed, up to `cursor`. Pass `cursor` as the next `after` to continue. Failed and cancelled runs can have an unknown final sequence, and `end` is `None` then. Read `status` for the outcome and follow the same run later to recover missing events. When consuming the progress stream, resume from the last sequence you processed.

`Run::open` and `Run::operate` attempt to stop outstanding remote commands and close their SSH connections on success and failure. A disconnect deadline or another signal can interrupt cleanup. For work outside them, call `Run::connected` and pass its `Run` to each operation.

### [01.3]-[CONTROLLERS]

`operator.install_controller(&machine, settings)` installs one on a declared Linux machine with systemd. It runs the document of the operator. Controllers require shared state. In `controller::Settings`, use `credentials` for a systemd environment file and `workspace` for the folder holding relative sealed files on that machine. Set `memory`, `cpus` and `files` of its `limits` to limit the service's memory, processor time and open files.

`operator.controllers()` reports enrollment, leadership, engine versions and each machine's last report. For the leader, `failures` has each duty that fails, since when and why. `Status::silent` has the controllers that stopped to report on a machine in service. The leader installs the controller of a replaced machine again and takes out that of a removed one. One controller holds leadership through a renewable claim. Enroll another machine in the same environment for automatic takeover after the claim expires. All controllers run one engine and definition, so an installation also asks the others to follow, as `operator.update_controllers()` does. `apply --handoff` returns a run identity for the controller to pick up. Controllers use the retained definition and source for that run.

Use `requests::releases::Apply` for the whole environment to retain the [inputs the controller needs](../../../docs/design/releases.md#041-controllers) for schedules, drift reports and repair. The direct `Proposal` call above runs in the caller and leaves no worker to retain its input files.

If the store rejects a credential, the controller reopens its configured source and continues under the same claim while it remains valid. When the systemd environment file changes, the controller restarts to load it.

`operator.update_controllers()` stages the caller's engine release in shared state. One after another, each controller proves its new engine beside the running one, activates binary and document together and restarts under systemd. `Status` names an engine that a controller refused, with the reason. To run a private release on both x64 and ARM64 hosts, put both Linux engines and `SHA256SUMS` in `ZIRBANA_ENGINE_ASSETS` of the caller for install and update. The controller keeps the other architecture's engine beside its own and installs it on hosts, without that variable in its credentials.

After a state move, reinstall each controller using the definition of the destination store. The old enrollment cannot accept handoffs there. `operator.remove_controller(&machine)` withdraws enrollment first, then removes the service. It returns the fleet status and any error reaching or cleaning up the machine. Repeat the removal once the machine is reachable.

### [01.4]-[HOST_MAINTENANCE]

Set `maintenance` on the environment and apply it. `requests::machines::Maintenance` and the controller then install security updates of the distribution and updates of Docker in that window, one host after the other. An update is a recorded change of its machine: the host is drained, updated, restarted where that is due, and returns with what ran on it. Whoever runs next goes on with an open one.

Each host runs its updates in one systemd unit, which goes on without a connection. After a failed command or an interruption, the host returns to service, and `HostUpdate::outcome` says what happened. The controller tries again in the next window. A call of `requests::machines::Maintenance` in an open window repeats it at once.

Hosts with running jobs or programs of others are deferred, with the reason. The next host follows once the one before it is back in service. A restart that missed its window waits for the next one, and the host serves meanwhile.

Use `machine.upkeep` to set packages, files and sysctls and to turn on the host firewall. The firewall combines the SSH operators and route ports of participating environments on each host. Set the source ranges of future SSH connections before turning it on.

### [01.5]-[SCHEDULED_AND_REQUESTED_WORK]

Use `Context::start_workload` to start a deployed manual container or a manual or scheduled app process. Give one `id` to each intended invocation and reuse that UUID on a retry. A lost reply then returns the existing run for that workload and environment.

`Context::workload_history` returns the latest runs. Each record keeps the request time, due time, where it ran, status and available output after the runtime is removed. See [processes](../../../docs/design/processes.md) for the calendar, overlap and missed-time rules.

## [02]-[LOCAL_APPLY]

`requests::development::Up` runs services and apps on this computer and [follows edits](../../../docs/design/development.md#011-edits). `Context::apply_checkout` installs services, containers and daemons without the apps, and `Context::plan_checkout` shows what that would change. [Development](../../../docs/design/development.md#02-what_stays) says what stays afterwards.

- `Up` runs until its `Run` is cancelled or receives a signal. It returns the failures when nothing serves after the first attempt
- Time limits of the `Run` cover the first attempt alone
- `Reply::send` receives an `Update` with the [session](../../../docs/design/development.md#012-reports) for each change
- `Update::lines` holds the lines a terminal prints
- To run a definition your program compiled, set `Host::definition` to `DefinitionSource::Document`. `up` then follows the sources of its apps
- Cleanup starts after the last lease of the checkout ends and its grace period expires
- For a separate lease, pass the home directory, engine and Docker client to `development::sessions::SessionProcess::connect`
- `SessionProcess::session` leases the session of a `SessionKey`. Keep what it returns and label the objects with `SessionProcess::owner`
- `Context::generate` writes the typed readers of apps, as `zirbana generate` does
- `development::cleanup::collect` removes what ended sessions and deleted checkouts left, until a future you pass gives the error that ends it
- On Linux, Docker is installed if there is none, and your user joins the group `docker`. A plan names both and does neither
- When `DeploymentError::needs_group` is true, start your program again with `zirbana_terminal::process::with_group`

## [03]-[ERRORS]

`DeploymentError::class` says what a repetition would do. For more than one failure, it is the lowest row that applies.

| [INDEX] | [CLASS]       | [CALLER]                                                        |
| :-----: | :------------ | :-------------------------------------------------------------- |
|  [01]   | `Paused`      | Pass or return the release that waits for a person              |
|  [02]   | `Unavailable` | Restore access to the machine, supplier or service, then repeat |
|  [03]   | `Retry`       | Repeat later, from a new plan                                   |
|  [04]   | `Refused`     | Correct the definition                                          |
|  [05]   | `Forbidden`   | Correct the credential or the host key                          |
|  [06]   | `Defect`      | Report it, as the engine is at fault                            |

Failures are lists of causes. `causes` returns each with its class and `site`, and printing a cause gives what was going on around it. `find::<E>()` returns the error of a library or operation behind any of them, and `only::<E>()` the one that failed by itself, without anything around it. `advice` returns the request that helps, and prints as its command. When another run holds an address, it is `state inspect`, which ends nothing. Release that claim only when [the run has stopped](../../../cli/README.md#042-another_run_holds_an_address). The advice is the same when an order got no reply. [Look at the supplier](../../../cli/README.md#043-order_without_answer) before you send another, or you can pay twice.

## [04]-[OWN_INTERFACE]

Call the methods of an `Operator`, a `Context` or a `Host` from Rust. Interfaces that offer every operation read them from `requests::each`, which shows each one to your `Visitor` as a type. The command line, the [MCP server](../mcp/README.md) and the generator of the SDKs do so:
- `Operation` has the `NAME` on a command line (`state inspect`), the `ID` for a tool (`state-inspect`), `ABOUT` and `EFFECT`
- Each one is a `clap::Args`, a `Deserialize` and a `JsonSchema`, so arguments come from words or JSON
- `Operation::KIND` says how it answers, and `Output` is the type to publish a schema of
- `Request::<O>::read` takes the arguments of a call that arrives as JSON, and refuses unknown names
- What a call leaves out has the `default` of its schema, which is the value it has on the command line
- Arguments that exclude each other are one property with a case for each, such as `course: "withdraw"`
- Objects with more than one case are refused, as are `plan` and `environment` in one `apply`
- `conflicts_with` and `requires` word a refusal of the command line alone. What JSON may state follows from the types
- `Request::place` is what every call can state under `in`: the `directory` it works in, a `timeout` and a compiled `definition`
- `Request<O>` is the type to publish an input schema of, with the help and the default of each option

| [INDEX] | [KIND]    | [GIVES]                                                                                                   |
| :-----: | :-------- | :-------------------------------------------------------------------------------------------------------- |
|  [01]   | `Single`  | One report                                                                                                |
|  [02]   | `List`    | One report for each part of the work                                                                      |
|  [03]   | `Watch`   | One report that changes while the operation goes on. With `overlaps`, a next one can start before it ends |
|  [04]   | `Process` | Output and exit of a program                                                                              |

Open a request with `request.open(run, &host).await`. The search for its project starts in `Host::root`, and `Host::definition` serves a call that states none. The `Call` you get has the project's root in `call.host`, and in `call.run` the shorter of both time limits. Nothing else makes a `Call`, so no operation starts in a folder nobody resolved. `Request::from(operation)` is a request without `in`. For a call of your own beside the operations, `Place::open` gives the same `Run` and `Host`.

- `in.directory` starts in `Host::root` or is an absolute path. `~` is not expanded
- `in.definition` takes the place of `Host::definition`. Refuse a call that states both where your users can write both, as the CLI does

### [04.1]-[REPORTS_AND_PROGRESS]

Run an opened call with `call.perform(&mut reply).await`. For one operation, the reply can be a closure over its report, such as `|update: &Update<'_>| …` for `Up`. Implement `Reply<O>` for every `O: Operation` to print or encode all of them. `send` borrows each report as it arrives, and `settle` tells that a watched report has settled. `perform` returns how a process ended. When a report names failures, it returns them as its error after the report.

For JSON, `request.invoke(run, &host, Capture::default).await` opens a request and performs it. `Invocation::report` is the last report, or an array for a `List`, and `ended` has the outcome with its types. `into_result()` joins both in the `OperationResult` that SDKs and MCP clients get, where a failure has what was reported before it. After a successful `run follow`, read `RunReport.status` to learn whether the deployment succeeded.

State the project directory a caller passed with `Run::with_directory`, and each suggested call in progress and run reports repeats it. `open` does so for `in.directory`, by its whole path. Register a callback with `Run::with_progress` to receive changes and [run events](#012-stopping_a_run). Fold the events of `up` with `Session::apply` for its state and a line to print. `Phase::Advanced` holds the step a component is at as an [`Activity`](../../containers/docker/README.md#06-progress_and_logs), with the bytes of its layers. Warnings before a bucket restore or Slack retry reach the callback as `Progress::BucketRestore` or `Progress::Resend`. Following a run replays only numbered events.

Report what is no operation with `Run::answer`, and an error alone with `Run::failure`. Both keep the source positions and run identity, also if sending the reply failed, and name the folder in `next`. When `failure.next` supplies a `SuggestedCall`, match the variant for the recovery arguments and the project folder in `place`. Stale removals suggest a new review with the original selection.

To put a declaration in a report of your own, wrap it with `definition::disclosure::Withheld::from(declaration)`. Literal values of variables and the contents of files read `<withheld>`, and a URL loses its login and the values of its query. A type that holds a `SecretString` does not compile there.

### [04.2]-[PROCESSES]

`exec`, `connect` and `logs` use the streams of the caller unless `Reply::console` returns a [`Console`](../../hosts/terminal/console.rs). Return `Some(Console::new(stdout, stderr))` there to supply writers and keep the deadline in effect during execution. With writers, `exec` and `connect` read input from the request's `stdin` field. `perform` returns an `ExitStatus` or a `Cancel` for the program, and errors of the engine as `DeploymentError`.

`invoke` collects the text of both streams in an `Execution`. Its last argument creates a [`zirbana_terminal::capture::Capture`](../../hosts/terminal/capture.rs) for each. The default retains up to 512 KiB at each end of the stream. A longer one is `CapturedText::Ends`, with the size of the gap in `omitted_bytes`.

Each `Execution` sets one of `exit_code`, `signal` or `interruption`. Nonzero exit codes still complete the operation, and `Invocation::is_successful` tells them apart. If the operation fails after writing output, its failure has a partial `Execution` without an exit code, signal or interruption.

### [04.3]-[ANOTHER_OPERATION]

Write the operation as a method of `Operator` or `Context` in the module of its subject. One row in the request module of that subject offers it to all interfaces.

```rust
operations! {
    inventory: Read Inventory(environment) {
        #[arg(long, help = "List only objects with no matching declaration")]
        undeclared: bool,
    } = |operator| operator.account_objects(undeclared) => drift::Inventory, "List objects visible in the environment's configured accounts";
}
```

State in the row the words of the command, its effect, the name of the request, what it works on, its arguments, the call and the report. Arguments are fields with the attributes of `clap`, `serde` and `schemars`, and each is a variable of the same name in the call. The call is any future, such as an `async` block that turns arguments into other values first. What the request works on adds arguments and decides what the call gets:

| [INDEX] | [PLACE]                         | [ADDS]                                                       | [GETS]          |
| :-----: | :------------------------------ | :----------------------------------------------------------- | :-------------- |
|  [01]   | `environment`                   | `environment`, which the caller has to name                  | `&Operator<'_>` |
|  [02]   | `target`                        | `environment`, which is this checkout by default             | `&Context<'_>`  |
|  [03]   | `subject, target`               | Same as `target`, behind the first field                     | `&Context<'_>`  |
|  [04]   | `queue: Queue, target`          | Same as `target`, behind the arguments of a group            | `&Context<'_>`  |
|  [05]   | `Target::Local`                 | Nothing                                                      | `&Context<'_>`  |
|  [06]   | `Project::Required`             | Nothing                                                      | `Folder`        |
|  [07]   | `Project::Directory`            | Nothing, and the folder needs no definition                  | `Folder`        |
|  [08]   | `Project, \|request\| request…` | Nothing. The arguments decide whether a definition is needed | `Folder`        |

- Say more about the environment behind a comma, as in `environment, "The named environment that lends the object"`
- Name arguments that operations share as groups behind the place, as in `Serve(Project::Directory)[history: History]`
- Declare each group as a `clap::Args`, whose fields stand beside those of the operation, also in JSON
- Write `=` for a group that is one property in JSON and that a call may leave out, as in `Rotate(environment)[course = Course]`
- Return the report, or a pair of the report and the failures beside it, which a Rust program then gets too
- Name behind the report what takes the failures out of one that holds them, as in `=> drift::Report: drift::Report::into_failures`
- Reports own what they hold, are written as JSON and text, and hold no secret
- Flags, lists and arguments with a `default_value` may be left out in JSON as well. They need nothing from `serde`
- Put `#[schemars(transform = describe::<Self>)]` on arguments that are a group in JSON, such as `http` of `telemetry probe`, for their help
- Take `[review: Review]` for a plan that people look at, save or apply, and answer with `review.answer(operator, || plan)`
- Implement `Reviewable` for the type of such a plan
- Take the reply as a second name to report more than once, lend a report or run a program, and say behind the report how the operation answers
- `|folder, reply| … => Update<'answer> as Watch { overlaps: true }` calls `reply.send(&report)` for each report
- Call `reply.settle()` once a watched report has settled
- `|context, reply| … => Execution as Process` gives a program the streams of `reply.output(stdin)` and returns how it ended
- Set `overlaps` to `false` for a report whose next session needs what the former one holds, such as a port
- Fields can have any name, as what all calls share stands under `in`
- Options that the command line has for itself stop a debug build of it at the first call
- Tables that `requests::each` does not call are unused code, so a new module takes one line there

Make one enum of arguments that exclude each other. Its cases are the JSON of the argument, and `choice!` names the words that stand for each case on the command line:

```rust
choice! {
    Course {
        Withdraw { #[arg(long, help = "Lead the programs back to the former filesystem")] withdraw: bool } => Self::Withdraw,
        Forget { #[arg(long, help = "Delete what a finished move left there")] forget: bool } => Self::Forget,
        Forward {} => Self::Forward,
    }
}
```

Operations take it as `[course = Course]`, and `--withdraw` is `course: "withdraw"` in JSON. Where somebody has to choose, take it as a field with `#[command(flatten)]`.

- Each case is a group of arguments to `clap`, which refuses words of more than one group
- Put the case that needs no word last, as a command line without any of these words gives that one
- Where somebody has to choose, state `required_unless_present` at a word of the last case, as at `id` of `state settle`
- Each argument of a case is a variable in the expression behind it
- In the schema, the field has the help of all these words

`apply` and `backup restore` keep such arguments beside the others in JSON too. `apply` takes `environment` and `apps` where the operation `plan` has them, and in `backup restore` the text of `data` decides what the rest means. One private record then has all the arguments, for `clap` and for JSON, and its `TryFrom` refuses what contradicts itself. The enum stands in the brackets behind the place, reads its JSON by `serde(try_from)` and its words by `choice!` with that record as its only case. Give no argument of the record a `default_value`. `Request::read` states it for a caller who left the argument out, and the conversion would find it beside the other case.
