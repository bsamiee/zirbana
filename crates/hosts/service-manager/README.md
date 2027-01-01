# [SERVICE_MANAGER]

`zirbana-service-manager` installs services and timers under systemd or launchd on this computer, and under systemd on a Linux host over SSH. It also installs [any other unit](#07-units) of systemd. You state every service that should exist. It changes what differs, and returns a service to its former version when the new one does not start.

## [01]-[INSTALL_A_SERVICE]

```toml
[dependencies]
nonempty-collections = "1.5"
zirbana-machine = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-service-manager = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

This function uploads the program `dist/relay`, runs it as a system service, and waits up to 30 seconds until it answers over HTTP. It needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

```rust
#![feature(default_field_values)]

use core::num::NonZero;
use core::time::Duration;
use std::path::PathBuf;

use nonempty_collections::NEVec;
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::{Check, Restart, Scope};
use zirbana_service_manager::{Readiness, Service, ServiceError, ServiceId, ServiceManager, Trigger};

async fn install(machine: Machine) -> Result<(), NEVec<ServiceError>> {
    let home = machine.home().await.map_err(ServiceError::from)?;
    let manager = ServiceManager::new(machine, home.clone(), home.join(".example").into(), PathBuf::from("/var/lib/example").into());

    let check = Check::Http { port: const { NonZero::new(8080).unwrap() }, path: "/health".to_owned() };
    let relay = Service {
        id: ServiceId::new("example.relay".to_owned(), Scope::System),
        program: "relay".to_owned(),
        upload: Some(PathBuf::from("dist/relay")),
        arguments: vec!["--listen".to_owned(), "127.0.0.1:8080".to_owned()],
        trigger: Trigger::Continuous { restart: Restart::OnFailure, readiness: Some(Readiness::Check { check, within: Duration::from_secs(30), .. }), .. },
        ..
    };

    let (group, services) = (manager.group("example."), [relay]);
    for change in group.plan(&services).await?.changes() {
        println!("changes {}", change.service);
    }
    group.reconcile(&services).await
}
```

- `ServiceManager::group` names all services under one prefix
- `plan` reads the host and reports what differs. It changes nothing, and no operation takes a plan
- `reconcile` takes the lock of the prefix, finishes what an interrupted run left, plans again and applies that plan
- `recover` finishes what an interrupted run left and changes nothing else
- `Plan::is_empty` says that nothing differs and no change is unfinished
- `ServiceManager::install` does what `reconcile` does for one service under its own name, and `uninstall` removes it by that name
- `ServiceManager::observe` reads the host, and `Plan::new` compares a group with that reading, as often as you need
- `services` reads every service under a prefix, in both scopes, and passes over a scope whose manager does not run
- `statuses` reads one scope through one supervisor connection and accepts a login for Linux user services

Pass `Machine::LOCAL` for this computer, or `Machine::from` with an SSH client that `Client::open` returned. `Folders::from` keeps records, programs and logs in folders of their own below the one you name, and a literal places each elsewhere. Create the `working` folder yourself. Services run in it unless they state another.

Your list is complete: `plan` removes every service under the prefix that the list lacks, in user and system scope, with its unit, variables and uploaded program. An empty list removes all of them. Give each prefix to one caller. Whoever uses `example.` also removes a service that somebody else installed as `example.relay`.

## [02]-[CHOICES]

- `Scope::System` starts a service at boot, as `root` unless `user` names somebody else
- `Scope::User` starts it at login and stops it with the last session of the user, so use system scope on a server
- `home` has to be the home of the user whose systemd runs
- Without a user manager for `home` at planning time, `reconcile` installs files and warns
- If a planned start loses its manager, or system scope has none, `reconcile` changes nothing and reports `ServiceError::Offline`
- `ServiceError::kind` returns an `ErrorKind` of `std::io`. `InvalidInput` and `Unsupported` ask for another declaration
- `ResourceBusy` asks for another try, `ConnectionAborted` for another connection, and `Other` for a look at the service
- `upload` sends a file of this computer. Without it, `program` is a path on the host, whose updates no plan notices
- `trigger` is `Continuous` by default, or runs the program at the times of a [schedule](#05-timers)
- Settings that only one kind of `trigger` can have are fields of that case
- `restart` is `Never` by default. `OnFailure` leaves a program alone that ended with success, `Always` starts it again
- `after` names services of your list, or units of the host such as `postgresql`, that start first
- `environment` adds variables to a default `PATH`
- On systemd, `environment_file` names an absolute path on the host. Its values take precedence and the file stays in place
- `start` is `Start::Automatic` by default. `Start::Manual` waits for `control` and leaves a running copy alone, and `None` also stops it
- `runtime_limit` bounds each run of a continuous service, and `within` that of a scheduled one
- `while_exists` names a path the service depends on. Once it is gone, the next start removes the service with its unit, variables and program
- On systemd, `retain_exit` keeps a successful command and its result active after exit until you stop it

State `readiness` for each continuous service that matters. Without it, a program that exits a moment after its start counts as started, and the former version does not return. `Readiness::Check` repeats a TCP connection, an HTTP request or a command until it succeeds. `Readiness::Notify` waits for `READY=1`, which the program sends to systemd.

State `watchdog` for a program that can hang. It is the longest time from one `WATCHDOG=1` to the next that the program sends to systemd. After a longer silence, systemd ends the program, and `restart` decides what follows. Send it at the end of each finished turn of the program's main loop: a timer beside the loop would hide a loop that hangs. launchd has no such thing, and `plan` refuses it there.

`reconcile` checks once. A program that hangs later is restarted only with a `watchdog` or by a [supervisor](#021-liveness) of yours, and its start after a crash or a boot is not checked. To check each start under systemd, name a command of yours as `runner` that calls `Readiness::wait`.

### [02.1]-[LIVENESS]

`liveness::Watchdog` asks programs that know nothing of systemd whether they still answer, and restarts those that hang. Run it as a service of its own, on their machine and as `root`:

```rust
use std::collections::BTreeMap;
use std::num::NonZero;
use std::time::Duration;

use zirbana_service_manager::ServiceManager;
use zirbana_service_manager::liveness::{Liveness, Probes, Question, Records, Services, Supervised, Watchdog};
use zirbana_service_manager::supervision::{Check, Scope};

async fn supervise(manager: ServiceManager, name: String, port: NonZero<u16>, failures: NonZero<u32>) {
    let question = Question::Check(Check::Http { port, path: "/health".to_owned() });
    let liveness = Liveness { question, every: Duration::from_secs(10), within: Duration::from_secs(2), failures };
    let programs = BTreeMap::from([(name, Supervised { user: None, probes: Probes { liveness, .. } })]);
    let services = Services { manager, scope: Scope::System, programs };
    Watchdog::from(Records::default()).supervise(&services).await;
}
```

- Programs are restarted after `failures` in a row, and only once they passed their probe before. A wrong probe therefore restarts nothing
- `readiness` and `starts_within` hold while a program starts. Each restart that does not help doubles that time, up to five minutes
- One watchdog restarts one program at a time, over all calls of `supervise` on it
- [`zirbana-docker`](../../containers/docker/README.md#031-liveness) has the containers of a machine for it
- Programs that somebody stopped stay down
- Services are asked at `::1` and `127.0.0.1`, and one good answer is enough
- Another program that answers on the same port of the other address hides a service that hangs. Give each a port of its own
- `Question::Response` takes any answer on a port and passes over a port that refuses connections
- `Watchdog::records` tells each change of what it knows. Store that, and begin with it after a restart of the watchdog

Implement `Programs` for other kinds of programs. `Check::ask` asks a single check over connections of yours, at the address you name or at both loopback addresses.

## [03]-[CHANGES_AND_FAILURES]

`Service::serialize` writes the whole service, with its variables and the bytes of its files, and `Service::deserialize` reads it back. Name both for a store that keeps secrets, with `#[serde(with = "Service")]` on the field. `Service` has neither trait of serde, so a report that holds one does not compile.

`Change::action` says what a run does with a service. `Update` and `Remove` hold an `Exchange`: in `units` what every path of the service is to hold, a program that is sent among them, in `files` its program files, and the `Transition` of the process. A path the service gives up is `Content::Absent`. `ending` says whether the process ends before the files change, `process` what follows once they are in place, and `readiness` what the run then waits for. `interrupts` says whether a process that runs now ends for it. `Overridden` and `Unchanged` touch nothing. Under systemd, a command that a schedule started runs to its end with the files it read, unless its service leaves or turns `Continuous`.

`Change::comparison` holds what the action follows from. Its `status` is `None` when no manager can be asked, and a `ProcessState::NotLoaded` for a service its manager does not know. `declared` and `installed` hold the settings and variables of either side. `ServiceManager::settings` returns the declared side alone, for a caller that keeps what it applied. Variables appear as digests. Keep those private. You can report changed variables by name with `Difference::Variable` and changed program files by path with `Difference::File`.

On systemd, each field value includes its section. Moving `MemoryMax` from `[Service]` to `[Unit]` changes the comparison even when the number stays the same. `Comparison` groups inline `Environment=` directives under a single digest named `Environment=`. It reads variables from the file the manager writes and excludes the contents of an external `environment_file`. On launchd, it reads `EnvironmentVariables` from the property list. `Difference::Unreadable` names an installed file it cannot decode, whose settings it leaves out. `reconcile` replaces that file.

`Comparison::enabled` accounts for the link that starts the installed service or timer at boot or login. Declaring a new schedule leaves this reading unchanged until you apply it. A unit enabled elsewhere can still lack the link in its target. `status` has the supervisor’s own reading.

When its program, arguments, variables or settings change, a service is stopped and started again. [Program files](#04-program_files) can change without that. No second copy runs beside it, so it is away until the new process is ready. One that was stopped by hand or failed starts again, unless its `start` is `Start::Manual` or `None`. launchd leaves a failed one with `Restart::Never` stopped.

After you update a program without `upload`, call `control` with `Control::Restart`. A program that watches others takes `Control::TryRestart`: it leaves a service alone that is down, and fails when somebody else has just asked systemd to stop it.

| [INDEX] | [EVENT]                                                | [RESULT]                                                            |
| :-----: | :----------------------------------------------------- | :------------------------------------------------------------------ |
|  [01]   | Service does not start or become ready                 | Former version returns and starts if it ran. A new one is removed   |
|  [02]   | Former version does not start again either             | `ServiceError::NotRestored`. The next run starts what you declare   |
|  [03]   | Service in its `after` failed                          | It is left as it was                                                |
|  [04]   | Connection is lost                                     | `reconcile` connects again, does what `recover` does and ends       |
|  [05]   | Process is killed, or its future dropped               | Services can stay stopped until `recover` or the next `reconcile`   |
|  [06]   | Somebody masked, linked or overrode a unit on the host | It is left alone with `ServiceError::Overridden`, which names files |

Other services are changed all the same, and `reconcile` returns every error. It does not wait until a restored service is ready. After you took an override away, run `systemctl daemon-reload`, as systemd goes on with it until then.

Before it touches a service, a run puts copies of its former files into the folder `<name>.backup` in `state`. Beside it, `<name>.journal` holds what ran, the `Transition` it goes through and the stage of the change, so whoever reads it after an interruption can tell the former version from the new one:
- New versions that started, and processes that reloaded, stay if they pass their readiness check once
- Other changes are undone, with the former files back in place
- Processes the change had not reached go on without a restart
- Processes it had reached are stopped, and start again with the former files if they ran before

Recovery can be interrupted and repeated. Until it ran, `Plan::interrupted` names the services it concerns, and their comparison has `Difference::Interrupted`. A change that cannot be undone, as when nobody can read its journal, holds back its own service and what names it in `after`. The error says which file to look at.

`ServiceGroup` changes every service of its prefix, four at a time. State its fields for something else, as in `ServiceGroup { is_selected: &|id| id.name == "example.relay", ..manager.group("example.") }`:
- `is_selected` picks the services that `plan`, `reconcile` and `recover` consider. Give them the whole list anyway, as they remove what it lacks
- Selecting either side of a move between user and system scopes includes both sides
- Services you leave out keep their interrupted changes
- `bound` is how many services change at once

Runs on one prefix wait for each other without a limit, and each plans from what the one before it left.

## [04]-[PROGRAM_FILES]

`files` puts files where a program reads them, before its first start and at every boot. This service restarts for a new `relay.conf` and reloads a renewed certificate while it runs.

```rust
#![feature(default_field_values)]

use std::path::PathBuf;

use zirbana_service_manager::supervision::{OnChange, Reload, Restart, ServiceReload, Signal};
use zirbana_service_manager::{File, Service, Trigger};

fn with_certificate(relay: Service, settings: Vec<u8>, certificate: Vec<u8>) -> Service {
    let settings = File { bytes: settings, mode: 0o644, .. };
    let certificate = File { bytes: certificate, on_change: OnChange::Reload, .. };
    let files = [(PathBuf::from("/etc/example/relay.conf"), settings), (PathBuf::from("/etc/example/tls.pem"), certificate)].into();
    let trigger = Trigger::Continuous { restart: Restart::OnFailure, reload: ServiceReload::Program(Reload::Signal(Signal::Usr1)), .. };
    Service { files, trigger, ..relay }
}
```

- Paths are absolute. In user scope, `~/` stands for `home`, which `ServiceManager::file_path` fills in, and files take no `owner`
- `mode` is `0600` by default. `owner` is `user` or `user:group` by name or number, by default the `user` of the service
- `on_change` says what the program needs when only the content changes: `Restart`, `Reload`, or `None` when it watches the file
- New and removed paths, and another `mode` or `owner`, restart the service
- `reload` is the signal `HUP` by default
- `Reload::Command` runs as the service does, with its user, folder and variables, and finds its main process in `MAINPID`
- `ServiceReload::Notify` needs systemd 253, which `plan` asks the host for
- Programs with `ServiceReload::Notify` send `READY=1` when they have started, then `RELOADING=1` and `READY=1` for each reload
- Scheduled services read a changed file at their next run and take no `Reload`

`Reload::Command` and `Notify` report whether the reload succeeded. `Reload::Signal` cannot. Readiness checks right after the signal can still see the old state and pass, so prefer the others for a program that can refuse a file.

Reloads that report have as long as a start: `within` of `Readiness::Notify`, ten seconds more than `within` of a check, or 90 seconds without `readiness`.

When a reload or the readiness check after it fails, the former files return and the service reloads them. A program that ends instead of reloading has failed as well, even if its manager started another process. Only then does the service restart, with the former files. `recover` does the same for a reload that was cut short.

Services of a scope record their files in the folder `state`. Each file leaves with the last service that records it, also when those services have different prefixes. `reconcile` compares and writes under one lock per scope. A record nobody can read holds back no other service. Its own service restarts and writes it again.

Paths belong to one scope and lie outside the folders for units, state, programs and logs. System scope is refused a path that a service of user scope has. User scope does not read the records of system scope, which are private to `root`. A file of system scope is foreign to it, and only while that file is missing can it take the path. The next plan of system scope then refuses it.

Services that move to the other scope take their files along, also when nobody can read what they recorded before. System scope saves these files for a change that fails, as a login cannot read what `root` keeps private, and it goes first. So a file is missing for a moment while its service moves to user scope. Where the service already stands in user scope as declared, its files stay in place. To hand a path to another service of the other scope, remove it from the first one, run `reconcile`, and then declare it for the second.

`Exchange::files` lists each path with its new content, what the program needs for it (`None` when nothing changes), and the other services that read it. With `Content::Absent`, the service gives the file up. These errors stop a plan:
- `ForeignFile` names a file that no service of the scope recorded, even with the same content. Remove it or choose another path
- `ContestedFile` names a path that another service changed after yours agreed with it, or that a service of the other scope has or declares

State the content of a contested file, or remove the other service. Services left out of a selection count as others.

Files on a filesystem that a boot empties, such as `/run`, are missing at the next boot.

## [05]-[TIMERS]

With `Trigger::Schedule`, a service runs at its times and ends. This one runs every night at 03:30, for an hour at most.

```toml
[dependencies]
croner = "5.1"
```

```rust
#![feature(default_field_values)]

use core::time::Duration;

use croner::Cron;
use nonempty_collections::nev;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Service, ServiceId, Timing, Trigger};

fn export() -> Result<Service, Box<dyn std::error::Error>> {
    let trigger = Trigger::Schedule { timing: Timing::Calendar { patterns: nev!["30 3 * * *".parse::<Cron>()?], zone: None }, within: Duration::from_hours(1), .. };
    Ok(Service { id: ServiceId::new("example.export".to_owned(), Scope::System), program: "/opt/example/export".to_owned(), trigger, .. })
}
```

- Scheduled runs skip triggers while running
- `retries` starts a run again that failed. Without it, the next time decides
- Without a `zone`, the clock of the host counts, and times that it skips in spring are skipped
- Missed calendar times are made up by one run, under systemd at the next boot, under launchd after sleep alone
- For `Timing::Interval`, choose a `Period` in whole minutes dividing a day or whole hours dividing a week

`period.offset(&service.id.name)` returns the time from Sunday midnight to the first scheduled start of the week. systemd uses UTC and launchd uses the host clock.

launchd also starts an entry for 29 February on 1 April of each common year. A job with that day therefore looks at the date before it runs your program, and ends at once, with success, when launchd moved the start:
- Missed runs are still made up after sleep, however long it lasted
- Runs you start with `control`, and repeats of a failed run, start your program on any date

Under launchd, a run that exceeds `within` is killed, and its status names the signal `ALRM`. A `background` service there also runs each time it is loaded.

## [06]-[CONTROL_AND_LOGS]

`control` starts, stops or signals one service. `status` reads its state and `statuses` reads a group by prefix. Both answer `None` when no manager of that scope runs, so take that for unknown and never for stopped. Under systemd, `memory_bytes` is what all processes of the service use now, and `drop_ins` lists the files that override this unit alone.

`Control::Freeze` halts the program of a running service where it stands and `Control::Thaw` lets it go on, without a stop or restart in between. Its connections stay open and wait. Systemd halts every process of the service, which needs cgroup v2 and, in user scope, a freezer the host delegates. Launchd halts the main process alone. `processes` lists what a freeze halts. Nothing thaws a service when your process ends, and systemd refuses to restart or stop one that is frozen, so `reconcile` leaves it as it was.

`stop` stops a service with its timer and returns how it ended: the exit status, the time and the result. Under systemd, `status` can no longer tell this afterwards, because a stopped unit is soon forgotten. Under launchd, `stop` knows only the exit of a job that had ended before.

`wait_until_ended` returns the status of a service once nothing of it is under way: no process, no start or stop, and no job of systemd that waits for one of them. A service that systemd starts again after a failure has not ended between its tries. It suits a scheduled command that you want to finish first. It has no deadline, and a lost connection ends it with an error.

For a systemd timer, `Control::Start` and `Control::Restart` run its command immediately. `Control::Stop` stops the timer before its command. `Control::Resume` arms the timer again, or starts a service that is not running. A missed time can trigger one catch-up run. Activation state and trigger times describe the timer. Process, exit time and result describe its command.

`ServiceStatus::needs_stop` includes both active units and running commands. A command can still be running after its timer stops. `Control::Stop`, `Enable` and `Disable` fail for a name that neither the manager nor an installed file knows, so a misspelled one does not pass unnoticed. `stop` answers it with an empty status.

`Control::Restart` restarts a service only as it was installed. It fails with `ServiceError::Overridden` when other files override the unit, and with `ServiceError::Outdated` when its files changed since the manager read them. System-wide defaults in `service.d` or `timer.d` count as neither.

`logs` streams what a set of services wrote and what systemd says about them, or the journal entries with fields of your choice. This function continues after a saved position and reads a further field.

```toml
[dependencies]
futures = "0.3"
```

```rust
#![feature(default_field_values)]

use futures::stream::BoxStream;
use nonempty_collections::NEVec;
use zirbana_machine::MachineError;
use zirbana_service_manager::{LogItem, LogQuery, LogSource, LogStart, ServiceError, ServiceId, ServiceManager};

async fn follow(manager: &ServiceManager, ids: NEVec<ServiceId>, cursor: String) -> Result<BoxStream<'static, Result<LogItem, MachineError>>, ServiceError> {
    let source = LogSource::Services { ids, login: None };
    manager.logs(&LogQuery { source, start: LogStart::After(cursor), fields: ["CODE_FILE".to_owned()].into(), follow: true, .. }).await
}
```

- `LogItem::Entry` names its service, with the time of the journal as `at` and the time its sender states as `sent_at`
- `LogItem::Gap` comes first when the journal no longer holds the position after `LogStart::After`
- `LogItem::Unreadable` replaces an entry that cannot be decoded, with its cursor when that can be read. The stream goes on
- `login` names whose user services to read when you are `root`. Without it, they are those of your own login
- Under launchd, `logs` reads the last lines of one service

Log files of launchd grow without end. Call `rotate_logs` on a schedule on that Mac. It keeps `Logs::max_files` files of about `Logs::max_size`, by default one of 50 MB, and deletes logs of services that are gone.

## [07]-[UNITS]

`Units` installs any unit of systemd that your program writes itself: services, mounts, automounts, slices, targets and timers. It needs no `ServiceManager`, no folders and no prefix. This function runs a program that reports its readiness, and leaves its child processes alone when it stops.

```rust
#![feature(default_field_values)]

use core::time::Duration;

use nonempty_collections::nev;
use zirbana_machine::Machine;
use zirbana_service_manager::ServiceError;
use zirbana_service_manager::supervision::{Restart, Scope};
use zirbana_service_manager::units::{KillMode, Limit, ServiceType, ServiceUnit, Unit, UnitName, UnitOptions, UnitType, Units};

async fn install(machine: &Machine) -> Result<(), ServiceError> {
    let network = UnitName::new("network-online", UnitType::Target);
    let cluster = ServiceUnit {
        name: "cluster".to_owned(),
        r#type: ServiceType::Notify,
        exec_start: vec![nev!["/usr/local/bin/cluster".to_owned(), "server".to_owned()].into()],
        restart: Some(Restart::Always),
        timeout_start: Some(Limit::Infinity),
        kill_mode: Some(KillMode::Process),
        delegate: Some(true),
        ..
    };
    let options = UnitOptions { wants: [network.clone()].into(), after: [network].into(), start_limit_interval: Some(Limit::At(Duration::ZERO)), .. };
    let declared = [Unit { definition: cluster.into(), options, wanted_by: [UnitName::new("multi-user", UnitType::Target)].into() }];

    let units = Units::connect(machine, Scope::System).await?;
    units.install(&declared).await?;
    units.start(&declared).await
}
```

- Each field is the directive of the same name, and one you leave out stays with the default of systemd
- Values are escaped, so a `%` or a quote arrives as you wrote it
- Mounts and automounts take their name from their path, as `systemd-escape` does
- `wanted_by` places the links that start a unit at boot. Without it, something else has to start the unit, as an automount does for its mount
- `install` changes what differs, and tells systemd to read its units again only then. `ServiceError::NotLoaded` names the files that override a unit
- `are_installed` compares the files and links, and asks systemd whether it uses them without a drop-in of others for the unit
- `DropIn` adds settings to a unit of others, as `<unit>.d/<name>.conf`. Without any setting, it takes its file away
- `install` and `are_installed` take units and drop-ins together, as a `Declaration` of either kind
- `exec_start` of a `DropIn` replaces the command of the unit. `exec_start_post`, `exec_reload` and `exec_stop_post` run after its own
- `start`, `restart` and `stop` wait for the job of each unit, and report how it failed
- `enable` links a unit that a package brought, by the `[Install]` section of its own file, and fails for a unit without that section
- `restart_alone` restarts one unit and leaves those that require it running, which an ordinary restart would restart too
- `disable` removes the links alone
- `remove` stops the units, removes their links and files and lets systemd forget that they failed, also when only some are left

`Units::runtime` keeps units in `/run`, so the next boot takes them away, and fails with `ServiceError::Offline` where systemd reads no folder there. Use it for work that runs once and has to survive your connection, as a `ServiceUnit` of type `Oneshot` with `remain_after_exit`:
- Its commands run in order until one fails or takes longer than `timeout_start`
- `begin_restart` returns once systemd has queued the unit, and stops a run that still goes on. Ask `execution` first
- `execution` tells how each command ended. It answers `None` before the unit began and after `remove` took it away

`shut_down` powers the host off or restarts it, and returns once systemd has queued that. A repeated call while the same shutdown is under way changes nothing, and `system_state` answers `Stopping` meanwhile.

## [08]-[RUNS]

`runs` has the terms for a program that runs once. [`zirbana-docker`](../../containers/docker/README.md#051-commands) and [`zirbana-kubernetes`](../../containers/kubernetes/README.md#07-tasks) take and return them for a container and a pod:

```rust
use std::io;

use zirbana_service_manager::runs::Outcome;

fn succeeded(outcome: Outcome) -> Result<(), io::Error> {
    match outcome {
        Outcome::Exited { exit, .. } if exit.is_success() => Ok(()),
        failed => Err(io::Error::other(failed.to_string())),
    }
}
```

- `Dispatch` decides about a prepared program: `Start` it, or `Retire` it while it has not begun
- Programs that were `Refused` or `Retired` never ran, so you can start them again
- Nobody knows what an `Unknown` run did. Start it again only when its effects may happen twice
- `Exit::is_success` holds for status 0 without a cause. Programs stopped at a time limit can answer with 0 as well
- `status` is the number Docker or the cluster reports. 137 can be signal 9 or an exit with 137, so `signal` is one way to read it
- Words in `ExitCause::Runtime` are for a person to read

## [09]-[REQUIREMENTS_AND_LIMITS]

- Linux hosts require systemd 249 or later, with `systemd-stdio-bridge` and `flock` for SSH
- Restarts wait one second before systemd 254 and use increasing delays from 254 onward
- Directives that a version of systemd lacks are logged there and otherwise ignored
- `units` has `restart_steps` and `restart_max_delay`, which systemd lacks before 254, and `wants_mounts_for`, which it lacks before 256
- System scope needs `root`, or `sudo` without a password. On this computer, `sudo` can ask in the terminal
- Macs are managed from themselves alone, not over SSH
- Without `root`, the system scope of a Mac is asked only where files of the prefix are installed, so nobody enters a password for nothing
- Under launchd, `plan` refuses memory and CPU limits, a time zone and stop signals other than `TERM`
- Under launchd, `plan` also refuses `after`, `attempts`, `environment_file`, `watchdog` and both forms of `Notify`
- `default-features = false` leaves the modules `runs` and `supervision`, whose types state a run and a service
- Feature `schema` adds the JSON Schema of these types

[Processes](../../../docs/design/processes.md#05-host_supervisors) describes the daemons of a Zirbana deployment.
