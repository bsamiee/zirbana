# [SERVICE_MANAGER]

`zirbana-service-manager` installs services and timers under systemd or launchd on this computer, and under systemd on a Linux host over SSH. You state every service that should exist. It changes what differs on the host, and returns a service to its former version when the change fails.

```rust
#![feature(default_field_values)]

use core::num::NonZero;
use core::time::Duration;
use std::path::PathBuf;

use nonempty_collections::NEVec;
use zirbana_machine::Machine;
use zirbana_service_manager::plan::Action;
use zirbana_service_manager::supervision::{Check, Restart, Scope, Start};
use zirbana_service_manager::{Folders, Readiness, Service, ServiceError, ServiceId, ServiceManager};

async fn install(machine: Machine) -> Result<(), NEVec<ServiceError>> {
    let home = machine.home().await.map_err(ServiceError::from)?;
    let folders = |root: PathBuf| Folders { state: root.join("state"), programs: root.join("programs"), logs: root.join("logs"), working: root };
    let manager = ServiceManager::new(machine, home.clone(), folders(home.join(".example")), folders(PathBuf::from("/var/lib/example")));

    let check = Check::Http { port: const { NonZero::new(8080).unwrap() }, path: "/health".to_owned() };
    let relay = Service {
        id: ServiceId::new("example.relay".to_owned(), Scope::System),
        program: "relay".to_owned(),
        upload: Some(PathBuf::from("dist/relay")),
        arguments: vec!["--listen".to_owned(), "127.0.0.1:8080".to_owned()],
        start: Start::Boot,
        restart: Restart::OnFailure,
        readiness: Some(Readiness::Check { check, within: Duration::from_secs(30), runner: Vec::new() }),
        ..
    };

    let (services, parallel) = ([relay], const { NonZero::new(4).unwrap() });
    manager.recover("example.", parallel).await?;
    let observation = manager.observe("example.", &services).await?;
    let plan = manager.plan("example.", &services, &observation)?;
    for change in plan.stages().flatten().filter(|change| change.action != Action::Unchanged) {
        println!("changes {}", change.service);
    }
    manager.apply(&plan, parallel).await
}
```

`recover` undoes what an interrupted run left, `observe` reads the host, `plan` compares, and `apply` changes the host. `ServiceManager::reconcile` makes all four calls when nobody reviews the plan. For a reviewer, `ServiceManager::compare` names each setting and variable that differs and a change that was interrupted, and `Plan::of` keeps the services that were accepted. `parallel` bounds how many services start at the same time.

`Machine::Local` is this computer, and `Machine::from` takes an SSH client. Create the client with `Client::open`, as the lock and the return from a lost connection need connections of their own.

## [01]-[SERVICES]

`plan` removes every service of the prefix that your list lacks, in user and system scope. An empty list uninstalls all of them. `example.` owns `example.relay` and every name that goes on with a lowercase letter, then lowercase letters, digits or hyphens. A prefix without the last dot owns the one service of that name. Give each name to one caller: whoever uses `example.` also removes a service that somebody installed under the prefix `example.relay`.

Scope decides when a service starts. `Scope::System` starts it at boot, as `root` unless `user` names somebody else. `Scope::User` starts it at login and stops it with the last session of the user, so use system scope on a server. The package never enables lingering, which would start all services of that user at boot. `Start::Boot` and `Start::Login` mean the same within a scope. `Start::Manual` installs a service and leaves its start to you.

`upload` copies a file of this computer to the host, under the file name of `program`, and each plan compares both by digest. Without `upload`, `program` is a path on the host, and no plan notices its update. Call `control` with `Control::Restart` after one.

Services get the variables they state and a default `PATH`, nothing of your shell. Values lie in a file that its owner alone can read. Create the `working` folder, in which a service without a schedule runs unless it states another.

`plan` refuses every setting the supervisor has no form for, all in one answer. `Manager::honors` tells most of them before.

| [INDEX] | [SUPERVISOR] | [REFUSED]                                                                                                          |
| :-----: | :----------- | :----------------------------------------------------------------------------------------------------------------- |
|  [01]   | launchd      | Limits of memory and processors, `after`, counted attempts, `Readiness::Notify`, signals beside `TERM`, time zones |
|  [02]   | launchd      | Working folder in `Desktop`, `Documents` or `Downloads`                                                            |
|  [03]   | launchd      | `limits.files` in system scope, where it changes the limit of the whole Mac                                        |
|  [04]   | systemd      | `logs`, as its journal has no limit for one service                                                                |
|  [05]   | systemd      | `limits.files` in user scope above the limit of the user's manager                                                 |
|  [06]   | Both         | `user` in user scope, `after` with a service of the prefix that the list lacks                                     |

## [02]-[CHANGES]

| [INDEX] | [DIFFERENCE]                                  | [EFFECT]                                       |
| :-----: | :-------------------------------------------- | :--------------------------------------------- |
|  [01]   | Uploaded program, argument, variable, setting | Restarts, also a manual service that runs      |
|  [02]   | Same on a timer under systemd                 | Run under way goes on with the former version  |
|  [03]   | Stopped by hand, or failed under systemd      | Starts, unless `Start::Manual`                 |
|  [04]   | Ended with success, not under `Always`        | None, it counts as done                        |
|  [05]   | Start at boot disabled, or `logs`             | Corrected while the service runs               |
|  [06]   | Missing in the list                           | Stops, unit, variables and program are deleted |
|  [07]   | Manager of the user does not run              | Files are written for the next login           |

No second copy runs beside the old one, so a service is away until its new process is ready. Removed services stop first. Then each service starts once those in its `after` are ready. `after` can also name other units of the host, such as `postgresql`. When a dependency restarts, the services behind it run on.

When `systemctl edit`, `systemctl mask` or a package put another file over a unit, that service is left as it is. `apply` changes the others and returns `ServiceError::Overridden` with the paths, at each run until that file is gone.

`apply` does what the plan says and does not compare the host again. If time passed since `observe`, observe and plan again.

## [03]-[FAILURE_AND_INTERRUPTION]

| [INDEX] | [EVENT]                                  | [RESULT]                                                                       |
| :-----: | :--------------------------------------- | :----------------------------------------------------------------------------- |
|  [01]   | Service does not start or become ready   | Its former files return, and it starts again if it ran. A new one is removed   |
|  [02]   | Service in its `after` failed            | Runs on unchanged. `ServiceError::FailedDependencies`                          |
|  [03]   | Connection is lost                       | Services without a known outcome are restored over a new one, and `apply` ends |
|  [04]   | Process is killed, or its future dropped | Host stays as it was at that moment, some services can be stopped              |

Services that do not depend on a failed one are changed all the same, and `apply` returns every error. It does not wait until a restored service is ready.

After a kill, or when no new connection was possible, call `recover`. Until then, an `apply` that changes a service in the same scope is refused with `ServiceError::Interrupted`, and `Plan::interrupted` lists the services concerned. `recover` keeps a service that started in its new version and answers its readiness check once, as `apply` does too. It returns every other one to its former version. Then observe and plan again. `recover` can be interrupted and repeated. A cut while a program is sent needs no `recover`.

`apply` holds a lock for its prefix and scope, and a second caller waits for it without a limit. The plan of the second is older than the changes of the first, so let one caller at a time work on a prefix.

## [04]-[READINESS]

Without `readiness`, a service counts as started once systemd executed the program or launchd loaded the job. A program that exits a moment later goes unnoticed, and the former version does not return.

- `Readiness::Check` repeats a TCP connection, an HTTP request or a command on the host until it succeeds or `within` is over
- Ports are asked on `[::1]` and `127.0.0.1`. HTTP passes with a status below 400. Commands of system services run as `root`
- `Readiness::Notify` waits for the program's own `READY=1` to systemd

Under systemd, the wait also ends when the program ended for good. Once a service is ready, nobody asks again, and a program that hangs later is not restarted.

`apply` asks alone, and no later start is checked. To hold back the services behind it after a boot or a crash too, name a command as `runner`. systemd runs it on the host after each start, and a program of yours does the wait with `readiness::wait`. Under launchd, `apply` waits instead.

## [05]-[RESTARTS]

`Restart::OnFailure` leaves a program alone that ended with success, and `Restart::Always` starts it again. Under systemd, one second passes before the first restart, doubling up to 32 seconds from version 254 on. launchd starts a program every ten seconds at most.

`Attempts::Count` gives up after that many starts, however far apart they are. Counting begins again at boot and when `apply` or `control` starts the service. Under systemd, the next plan starts a service that gave up or failed. Under launchd, a failed one with `Restart::Never` stays as it is.

`stop` states the signal and the time until the kill, `TERM` and ten seconds by default. Zero kills at once, under launchd after one second.

## [06]-[TIMERS]

With a `schedule`, a service runs at its times and ends. The crate `croner` parses patterns:

```rust
#![feature(default_field_values)]

use core::time::Duration;

use croner::Cron;
use nonempty_collections::nev;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Schedule, Service, ServiceId, Timing};

fn export() -> Result<Service, Box<dyn std::error::Error>> {
    let schedule = Schedule { timing: Timing::Calendar { patterns: nev!["30 3 * * *".parse::<Cron>()?], zone: None }, within: Duration::from_hours(1) };
    Ok(Service { id: ServiceId::new("example.export".to_owned(), Scope::System), program: "/opt/example/export".to_owned(), schedule: Some(schedule), .. })
}
```

- Without a `zone`, the clock of the host counts. Times that it skips are skipped, and systemd runs a repeated one once
- `Timing::Interval` takes a `Period`, which divides a day into whole minutes or a week into whole hours
- Times of an interval are fixed and derive from the name of the service
- Other intervals, such as 36 hours, have no `Period`, as neither manager counts them across a restart
- Under launchd, every `background` service also runs at each load
- Missed calendar times are made up by one run: under systemd at the next boot, under launchd after sleep alone
- Times that come during a run start no second one. `within` ends a run that takes longer, so one that hangs holds no later run back
- Under systemd, `stop` states how a run past `within` is ended
- Under launchd, the program starts through `/usr/bin/perl`, whose alarm sends `ALRM`. It has to leave that signal alone
- `Restart::OnFailure` repeats a failed run until it succeeds. `readiness`, `Restart::Always` and counted attempts are refused
- launchd knows whole minutes, and patterns it cannot follow exactly are refused

## [07]-[CONTROL_AND_LOGS]

`control` starts, restarts, stops, enables, disables or signals one service at once. Your list still decides, so the next plan starts a service that you stopped. For a timer, `Control::Start` runs the program now, and under systemd returns after the run, with its failure. `Control::Stop` also ends a run under way.

`status` returns `None` when no supervisor runs in that scope. Under systemd it holds the state, restarts, and the next and last time of a timer. Under launchd it holds the process or its last exit, and whether the service is disabled.

`logs` streams entries from the last lines, a time or a cursor. The journal of systemd gives each a time, a severity and a cursor, with which a reader continues after a lost connection. Under launchd, entries are lines of text and start at the last lines alone.

Log files of launchd grow without end. Call `rotate_logs` on a schedule on that Mac, with the rights to write them. It keeps `Logs::max_files` files of about `Logs::max_size`, by default the live file and 50 MB, and deletes logs of services that are gone. A line written in the moment the live file is emptied is lost, and an interrupted rotation can store lines twice.

## [08]-[REQUIREMENTS]

- Nightly Rust, as `Service` has default field values
- Hosts with systemd 244 or newer, `systemd-stdio-bridge`, and `flock` over SSH
- `root`, or `sudo` without a password, for system scope. On this computer, `sudo` can ask in the terminal
- `default-features = false` leaves the module `supervision`, whose types state a service. Feature `schema` adds their JSON Schema
