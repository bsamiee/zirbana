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

use zirbana::names::Name;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::definition::Definition;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::plan::Review;
use zirbana_deployment::requests::Declaration;
use zirbana_deployment::requests::releases::Apply;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = env::args_os().skip(1);
    let engine = Engine::read(arguments.next().ok_or("missing engine path")?.into())?;
    let name = Name::try_new(arguments.next().ok_or("missing environment")?.into_string().map_err(|_| "invalid environment name")?)?;
    let host = Host::new(env::current_dir()?, env::home_dir().ok_or("no home directory")?, engine);
    let run = Run::new(Apply::NAME, host.started).with_signals()?;
    Definition::load(&run, &host).await?.operate(&run, &host, &name, async |operator| {
        let intended = operator.intended().await?;
        let proposal = operator.plan(&intended, Review::default()).await?;
        println!("{}", proposal.plan);
        let outcome = proposal.apply().await?.outcome;
        outcome.released.iter().for_each(|app| println!("app {app} released"));
        outcome.removed.iter().for_each(|app| println!("app {app} removed"));
        outcome.withheld().for_each(|(address, _)| println!("{address} did not run"));
        DeploymentError::all(outcome.into_errors())
    }).await?;
    Ok(())
}
```

`Definition::load` evaluates the definition in `Host::root`, such as `backend.ts`. With `DefinitionSource::Document` in `Host::definition` it reads that [compiled definition](../../../docs/design/definition.md#011-compiled_definitions) instead. `operate` lends an `Operator` of the environment, whose `run` has the shortest time limit that the caller or the definition set.

- `Host::new` takes the search path of your process and the current time
- Use a fresh `Host::started` for each operation. Pass it to `Run::new` so the deadline includes time spent loading the definition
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
|  [05]   | `Operator::rollback`, then `Redeployment::apply`   | Returns to an earlier release. `promotion` takes a tested one    |
|  [06]   | `Operator::retirement`, then `Retirement::apply`   | Removes apps, data or an environment, and empties former servers |
|  [07]   | `Call::perform` of `requests::development::Up`     | Runs the backend on this computer and follows edits              |
|  [08]   | `Operator::back_up`                                | Archives databases, key-value stores, buckets and named volumes  |
|  [09]   | `Operator::archive_removal`, then `Removal::apply` | Removes one archive                                              |
|  [10]   | `requests::backups::BackupTest`                    | Rehearses a restore in a temporary server, bucket or volume      |
|  [11]   | `Operator::settle`                                 | Resolves interrupted changes where evidence permits              |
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

Read `Report::unread` alongside `Report::differences`. A missing observation leaves the value unknown. A supplier that confirms removal reports the value absent. `Field::is_drifted` compares the recorded and observed values when both are known. The report identifies the last whole release. An individual resource can have a later record from a partial deployment.

`Operator::costs`, `account_objects` and `import_releases`, `Context::images` and other operations that ask many sources return a pair: the report, and what keeps it from being whole. A supplier that does not answer leaves the quotes of the others in the report, so look at the second value before you act on the first.

```rust
let (report, unread) = operator.costs(None).await?;
println!("{report}");
unread.map_or(Ok(()), Err)?;
```

In `plan::drift::Inventory`, an object with no `address` has no confirmed declaration. A separate `related` address can identify a route sharing its hostname. A peer of a mesh has the address of the membership that recorded it, whatever its name. DNS records include their parent zone identity and the provider's native representation. A provider-specific routing policy can remain visible even when the engine cannot change it.

Call `Collection::has_failures` to detect a partial sample. Display or serialize the collection to read the results. Pass it to `Context::publish` to store the readings and optionally [export them over OTLP](../../../docs/design/observability.md).

`Operator::restore` plans the return of self-hosted data to an archive or an instant, of a whole server to an instant, or of a hosted database to a backup or time at its supplier. `Operator::withdrawal` plans giving it up, and `Operator::former_data` the removal of what it replaced. Show each plan to a person, then call `apply` on it. PostgreSQL and key-value restores compare the live and archived data, pause writers and relays during the exchange, and keep the former data until its removal. Select a self-hosted bucket or named volume by its address. The restore saves its former contents in an archive before changing the live data. A retry resumes the recorded work, and giving it up says first what each source is left with. If a bucket changed in the meantime, review the remaining edits before applying them. A controller finishes a restore that needs nobody any more. [Recovery](../../../docs/design/backup-and-movement.md#05-recovery) describes selecting an archive and replacing a lost machine.

With `sanitized`, `requests::backups::BackupCreate` leaves out what `copies` of each resource names. It changes the rows of PostgreSQL at a supplier on a temporary copy of the server there. `continuity::CreatedArchives::copies` names each copy it deleted. A copy that an interruption left stands in the state as `state::work::servers::CopiedServer`, and later calls delete it. On a schedule, the leader makes these archives in `controller::Duty::SanitizedArchives`. [Sanitized archives](../../../docs/design/backup-and-movement.md#073-sanitized_archives) says which ones and what the copy costs.

`containers::volumes::Declaration::open` creates or reopens a [named volume](../../../docs/design/machines.md#051-volumes). Pass the mount of the supplier disk when the volume declares one. It returns a `NamedVolume` with the name Docker knows, the `place` that holds the files, the machines it is mounted `on` and the `archive` address the volume was first saved under.

Read the `outcome` of `Applied` to see which changes ran and what remains.

- `released` and `removed` name the apps that changed or are gone
- `unfinished` maps each unfinished change to its state: `Failed`, `Pending`, `Withheld` or `Rolling`
- `Rolling` stands for a release that waits for a person between steps
- `failures` holds errors that belong to no address, such as an interruption of the run itself
- `notes` says what the run found that somebody else has to change, such as a closed UDP port of a mesh or rules for a policy file kept in Git

Pending requests stay open, for example because an order is unpaid. Withheld changes map the producers they lack to the reason for each, and the map is empty if the run stopped first. `is_complete` answers whether nothing is left. `into_errors` joins the errors of both fields, each at its address. It includes the pending requests, so a caller never takes a release that waits for a finished one.

Read removal errors with `retirement::Applied::unresolved`. After an interruption, repeat the operation from its saved plan while the review still matches. A release with an empty app selection remains a valid rollback target.

`Operator::previews` of the production environment returns the preview names, revisions, expiry times and URLs. Pass a preview name to `Operator::remove_preview` to retire its resources and mark its recorded GitHub deployments inactive. A preview stays listed until both operations finish. A subsequent pull request update can create it again with fresh data and the template's current state key.

`definition::target::Apps` selects apps and their dependencies. An empty set covers the environment. Only a complete deployment of the whole environment removes undeclared apps. Protected apps stay in place, and so does an app that another backend [uses](../../../docs/design/definition.md#034-grants).

### [01.1]-[SAVED_PLANS]

To exchange deployment plans with a [release build](../../../.github/workflows/release.yml), set `ENGINE_BUILD_REVISION` to the same full commit ID when compiling your program. Without it, a program built from source is identified by the build ID of its linker, and any other by the digest of its executable. On Linux, pass `-Wl,--build-id=sha1` to the linker, as an executable without a build ID is read whole at each start. Both programs must use the same engine identity.

For a file that `apply --plan` can read, set `out` on `requests::releases::Plan` for a named environment. The request can stage app sources in a registry. It seals the file when the environment has state readers. The serialized report omits the executable plan.

To store a plan yourself, ask `Operator::plan` for `Review::default().saving()`, or for `Review::from(&apps).saving()` of selected apps. `Proposal::executable` is then the `plan::Executable` to store. Partial reports, local plans and plans awaiting operator access have no executable.

Protect the executable plan as you would the state. On the first deployment it can contain the key used to hide secrets in future plans. Call `Executable::apply` with the current definition. A change that invalidates the review returns `DeploymentError::Stale`.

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

`Definition::open` and `Definition::operate` attempt to stop outstanding remote commands and close their SSH connections on success and failure. A disconnect deadline or another signal can interrupt cleanup. For work outside them, call `Run::connected` and pass its `Run` to each operation.

### [01.3]-[CONTROLLERS]

`operator.install_controller(&machine, settings)` installs one on a declared Linux machine with systemd. It runs the document of the operator. Controllers require shared state. In `controller::Settings`, use `credentials` for a systemd environment file and `workspace` for the folder holding relative sealed files on that machine. Set `memory`, `cpus` and `files` of its `limits` to limit the service's memory, processor time and open files.

`operator.controllers()` reports enrollment, leadership, engine versions and each machine's last report. For the leader, `failures` has each duty that fails, since when and why. `Status::silent` has the controllers that stopped to report on a machine in service. The leader installs the controller of a replaced machine again and takes out that of a removed one. One controller holds leadership through a renewable claim. Enroll another machine in the same environment for automatic takeover after the claim expires. All controllers run one engine and definition, so an installation also asks the others to follow, as `operator.update_controllers()` does. `apply --handoff` returns a run identity for the controller to pick up. Controllers use the retained definition and source for that run.

Use `requests::releases::Apply` for the whole environment to retain the [inputs the controller needs](../../../docs/design/releases.md#041-controllers) for schedules, drift reports and repair. The direct `Proposal` call above runs in the caller and leaves no worker to retain its input files.

If the store rejects a credential, the controller reopens its configured source and continues under the same claim while it remains valid. When the systemd environment file changes, the controller restarts to load it.

`operator.update_controllers()` stages the caller's engine release in shared state. One after another, each controller proves its new engine beside the running one, activates binary and document together and restarts under systemd. `Status` names an engine that a controller refused, with the reason. To run a private release on both x64 and ARM64 hosts, put both Linux engines and `SHA256SUMS` in `ZIRBANA_ENGINE_ASSETS` of the caller for install and update. The controller keeps the other architecture's engine beside its own and installs it on hosts, without that variable in its credentials.

After a state move, reinstall each controller using the definition of the destination store. The old enrollment cannot accept handoffs there. `operator.remove_controller(&machine)` withdraws enrollment first, then removes the service. It returns the fleet status and any error reaching or cleaning up the machine. Repeat the removal once the machine is reachable.

### [01.4]-[HOST_MAINTENANCE]

Set `maintenance` on the environment and apply it. `requests::upkeep::Maintenance` and the controller then install security updates of the distribution and updates of Docker in that window, one host after the other. An update is a recorded change of its machine: the host is drained, updated, restarted where that is due, and returns with what ran on it. Whoever runs next goes on with an open one.

Each host runs its updates in one systemd unit, which goes on without a connection. After a failed command or an interruption, the host returns to service, and `HostUpdate::outcome` says what happened. The controller tries again in the next window. A call of `requests::upkeep::Maintenance` in an open window repeats it at once.

Hosts with running jobs or programs of others are deferred, with the reason. The next host follows once the one before it is back in service. A restart that missed its window waits for the next one, and the host serves meanwhile.

Use `machine.upkeep` to set packages, files and sysctls and to turn on the host firewall. The firewall combines the SSH operators and route ports of participating environments on each host. Set the source ranges of future SSH connections before turning it on.

### [01.5]-[SCHEDULED_AND_REQUESTED_WORK]

Use `Context::start_workload` to start a deployed manual container or a manual or scheduled app process. Give one `id` to each intended invocation and reuse that UUID on a retry. A lost reply then returns the existing run for that workload and environment.

`Context::workload_history` returns the latest runs. Each record keeps the request time, due time, where it ran, status and available output after the runtime is removed. See [processes](../../../docs/design/processes.md) for the calendar, overlap and missed-time rules.

## [02]-[LOCAL_APPLY]

`requests::development::Up` runs services and apps on this computer and [follows edits](../../../docs/design/development.md#011-edits). `Context::apply_checkout` installs services, containers and daemons without the apps, and `Context::plan_checkout` shows what that would change. [Development](../../../docs/design/development.md#02-what_stays) says what stays afterwards.

- `Up` runs until its `Run` is cancelled or receives a signal. It returns the failures when nothing serves after the first attempt
- Time limits of the `Run` cover the first attempt alone
- `Surface::report` receives an `Update` with the [session](../../../docs/design/development.md#012-reports) for each change
- `Update::lines` holds the lines a terminal prints
- To run a definition your program compiled, set `Host::definition` to `DefinitionSource::Document`. `up` then follows the sources of its apps
- Cleanup starts after the last lease of the checkout ends and its grace period expires
- For a separate lease, pass the home directory, engine and Docker client to `development::sessions::SessionProcess::connect`
- `SessionProcess::session` leases the session of a `SessionKey`. Keep what it returns and label the objects with `SessionProcess::owner`
- `Context::generate` writes the typed readers of apps, as `zirbana generate` does
- `development::cleanup::collect` removes what ended sessions and deleted checkouts left, until a future you pass ends it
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

`find::<E>()` returns the error of a library or operation behind a failure, through every layer around it. `advice` returns the request that helps, and prints as its command. When another run holds an address, it is `state inspect`, which ends nothing. Release that claim only when [the run has stopped](../../../cli/README.md#042-another_run_holds_an_address). The advice is the same when an order got no reply. [Look at the supplier](../../../cli/README.md#043-order_without_answer) before you send another, or you can pay twice.

## [04]-[OWN_INTERFACE]

`requests::each` shows every operation to your `Visitor` as a type, as the command line, the [MCP server](../mcp/README.md) and the generator of the SDKs read them:
- `Declaration` has the `NAME` on a command line (`state inspect`), the `ID` for a tool (`state-inspect`), `ABOUT` and `EFFECT`
- `Arguments` is a `clap::Args`, a `Deserialize` and a `JsonSchema`, so arguments come from words or JSON
- `Operation::KIND` says how it answers, and `Output` is the type to publish a schema of
- `Request::<O>::read` takes the arguments of a call that arrives as JSON, and refuses unknown names
- `Request::<O>::read` applies `conflicts_with`, `requires` and `required_unless_present`, as the command line does
- Rules between options of a subcommand hold on the command line alone
- `Request::place` is what every call can state under `in`: the `directory` it works in, a `timeout` and a compiled `definition`
- `Request<O>` is the type to publish an input schema of, and `Request::<O>::describe` adds the help of each option to it

| [INDEX] | [KIND]    | [GIVES]                                                                                                   |
| :-----: | :-------- | :-------------------------------------------------------------------------------------------------------- |
|  [01]   | `Single`  | One report                                                                                                |
|  [02]   | `List`    | One report for each part of the work                                                                      |
|  [03]   | `Watch`   | One report that changes while the operation goes on. With `overlaps`, a next one can start before it ends |
|  [04]   | `Process` | Output and exit of a program                                                                              |

Open a request with `request.open(run, &host).await`. The search for its project starts in `Host::root`, and `Host::definition` serves a call that states none. The `Call` you get has the project's root in `call.host`, and in `call.run` the shorter of both time limits. Nothing else makes a `Call`, so no operation starts in a folder nobody resolved. `Request::from(operation)` is a request without `in`.

- `in.directory` starts in `Host::root` or is an absolute path. `~` is not expanded
- `in.definition` takes the place of `Host::definition`. Refuse a call that states both where your users can write both, as the CLI does

### [04.1]-[REPORTS_AND_PROGRESS]

Implement `Surface` for where answers go, and run an opened call with `call.perform(&mut surface).await`. `report` borrows each report as it arrives, to print or encode it, and `settle` tells that a watched report has settled. `perform` returns how a process ended. When a report names failures, it returns them as its error after the report.

With an `Operator` or a `Context` at hand, call `Unary::answer` of the request on it.

For JSON, `request.invoke(run, &host, Capture::default).await` opens a request and performs it. `Invocation::result` is what SDKs and MCP clients get: the last report, or an array for a `List`, or a failure with any partial result. `Invocation::ended` has the outcome with its types. After a successful `run follow`, read `RunReport.status` to learn whether the deployment succeeded.

State the project directory a caller passed with `Run::with_directory`, and each suggested call in progress and run reports repeats it. `open` does so for `in.directory`, by its whole path. Register a callback with `Run::with_progress` to receive changes and [run events](#012-stopping_a_run). Fold the events of `up` with `Session::apply` for its state and a line to print. `progress::Steps` turns what Docker and BuildKit report on a component into the step to show, with its bytes. Warnings before a bucket restore or Slack retry reach the callback as `Progress::BucketRestore` or `Progress::Resend`. Following a run replays only numbered events.

Report what is no operation with `Run::answer`, and an error alone with `Run::failure`. Both keep the source positions and run identity, also if sending the reply failed, and name the folder in `next`. When `failure.next` supplies a `SuggestedCall`, match the variant for the recovery arguments and the project folder in `place`. Stale removals suggest a new review with the original selection.

To put a declaration in a report of your own, wrap it with `definition::disclosure::Withheld::from(declaration)`. Literal values of variables and the contents of files read `<withheld>`, and a URL loses its login and the values of its query. A type that holds a `SecretString` does not compile there.

### [04.2]-[PROCESSES]

`exec`, `connect` and `logs` use the streams of the caller unless `Surface::console` returns a [`Console`](../../hosts/terminal/console.rs). Return `Some(Console::new(stdout, stderr))` there to supply writers and keep the deadline in effect during execution. With writers, `exec` and `connect` read input from the request's `stdin` field. `perform` returns an `ExitStatus` or a `Cancel` for the program, and errors of the engine as `DeploymentError`.

`invoke` collects the text of both streams in an `Execution`. Its last argument creates a [`zirbana_terminal::capture::Capture`](../../hosts/terminal/capture.rs) for each. The default retains up to 512 KiB at each end of the stream. When `value` is `CapturedText::Ends`, read `omitted_bytes` for the size of the gap.

Each `Execution` sets one of `exit_code`, `signal` or `interruption`. Nonzero exit codes still complete the operation, and `Invocation::is_successful` tells them apart. If the operation fails after writing output, its failure has a partial `Execution` without an exit code, signal or interruption.

### [04.3]-[ANOTHER_OPERATION]

Declare the arguments of an operation in the request module of its subject. One line in the table of that module says the rest.

```rust
#[request(environment)]
pub struct Inventory {
    #[arg(long, help = "List only objects with no matching declaration")]
    #[serde(default)]
    pub undeclared: bool,
}

operations! {
    inventory: Read Inventory(undeclared) = operator.account_objects(undeclared) => Partial<drift::Inventory>, "List objects visible in the environment's configured accounts";
}
```

State in the line the words of the command, its effect, the request with the arguments that the call takes, the call and its answer. Name what the operation works on as you like, here `operator`. `#[request(…)]` writes the derives of the arguments and says what that is:

| [INDEX] | [REQUEST]            | [ADDS]                                                 | [GETS]          |
| :-----: | :------------------- | :----------------------------------------------------- | :-------------- |
|  [01]   | `environment`        | `environment`, which the caller has to name            | `&Operator<'_>` |
|  [02]   | `target`             | `environment`, which is this checkout by default       | `&Context<'_>`  |
|  [03]   | `review`             | `environment`, and `review` for what happens to a plan | `Reviewer<'_>`  |
|  [04]   | `subject, target`    | Same as `target`, behind the first field               | `&Context<'_>`  |
|  [05]   | `Target::Local`      | Nothing                                                | `&Context<'_>`  |
|  [06]   | `Project::Required`  | Nothing                                                | `Folder`        |
|  [07]   | `Project::Directory` | Nothing, and the folder needs no definition            | `Folder`        |

- Answer with a report that owns what it holds, or with a `Partial` when failures can stand beside it
- For a `Partial`, return the report and its failures as a pair from the call, so a Rust program gets both too
- Implement `Unary` where a request decides or reads something before the call, with its `Answer` and `async fn answer(self, at: At<'_, Self>)`
- Such a line ends after the request, as in `reindex: Change Reindex, "…";`
- `Partial::failing` renders a report that holds its failures, and then takes them out
- Operations without further arguments need this line alone, such as `controller status: Read Controllers = Operator::controllers => Status, "…";`
- State arguments that exclude or need each other with `conflicts_with` and `requires`, which hold in JSON too
- Where the values decide, let `decoded!(Arguments => Value)` turn them into one value. Both refuse before the definition is read
- Answer with `reviewer.answer(plan)` for a plan that a person can look at, save or apply. The plan type implements `Reviewable`
- Implement `Operation` in place of `Unary` to report more than once, lend a report or run a program
- Its `perform` calls `reply.send(&report)` for each report and returns how it ended. `reply.output()` has the streams for a program
- Call `reply.settled()` once a watched report has settled
- Set `overlaps` to `false` for a report whose next session needs what the former one holds, such as a port
- Write `#[request]` alone and implement `Arguments` when the arguments decide whether a definition is needed
- Fields can have any name, as what all calls share stands under `in`
- Options that the command line has for itself stop a debug build of it at the first call
- Tables that `requests::each` does not call are unused code, so a new module takes one line there
