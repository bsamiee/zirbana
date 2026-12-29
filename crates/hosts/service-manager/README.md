# [SERVICE_MANAGER]

`zirbana-service-manager` installs services and timers under systemd or launchd on this computer, and under systemd on a Linux host over SSH. You state every service that should exist. It changes what differs, and returns a service to its former version when the new one does not start.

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

- `recover` undoes what an interrupted run left, so call it first
- `observe` and `plan` change nothing, and `apply` does what the plan says
- `statuses` reads a group of services through one supervisor connection and accepts a login for Linux user services
- `reconcile` makes all four calls at once

Pass `Machine::Local` for this computer, or `Machine::from` with an SSH client that `Client::open` returned. Create the `working` folder yourself. Services run in it unless they state another.

Your list is complete: `plan` removes every service under the prefix that the list lacks, in user and system scope, with its unit, variables and uploaded program. An empty list removes all of them. Give each prefix to one caller. Whoever uses `example.` also removes a service that somebody else installed as `example.relay`.

## [02]-[CHOICES]

- `Scope::System` starts a service at boot, as `root` unless `user` names somebody else
- `Scope::User` starts it at login and stops it with the last session of the user, so use system scope on a server
- `home` has to be the home of the user whose systemd runs
- Without a user manager for `home` at planning time, `apply` installs files and warns
- If a planned start loses its manager, `apply` reports `ServiceError::Offline`
- `upload` sends a file of this computer. Without it, `program` is a path on the host, whose updates no plan notices
- `restart` is `Never` by default. `OnFailure` leaves a program alone that ended with success, `Always` starts it again
- `after` names services of your list, or units of the host such as `postgresql`, that start first
- `environment` adds variables to a default `PATH`
- On systemd, `environment_file` names an absolute path on the host. Its values take precedence and the file stays in place
- Set `stopped` to stop a running copy when installing its unit. Pair it with `Start::Manual` to keep it stopped at boot
- `runtime_limit` bounds each run
- On systemd, `retain_exit` keeps a successful unscheduled command and its result active after exit until you stop it

State `readiness` for each service that matters. Without it, a program that exits a moment after its start counts as started, and the former version does not return. `Readiness::Check` repeats a TCP connection, an HTTP request or a command until it succeeds. `Readiness::Notify` waits for `READY=1`, which the program sends to systemd.

`apply` checks once. A program that hangs later is not restarted, and its start after a crash or a boot is not checked. To check each start under systemd, name a command of yours as `runner` that calls `readiness::wait`.

## [03]-[CHANGES_AND_FAILURES]

`ServiceManager::settings` returns unit fields and a digest for each managed environment variable. `compare` pairs declared and observed entries in that order, with `None` for an absent entry. Keep the digests private. You can report changed variables by name with `Difference::Variable`.

On systemd, each field value includes its section. Moving `MemoryMax` from `[Service]` to `[Unit]` changes the comparison even when the number stays the same. `compare` groups inline `Environment=` directives under a single digest named `Environment=`. It reads variables from the file the manager writes and excludes the contents of an external `environment_file`. On launchd, it reads `EnvironmentVariables` from the property list. An unreadable property list returns an error.

`Comparison::enabled` accounts for the link that starts the installed service or timer at boot or login. Declaring a new schedule leaves this reading unchanged until you apply it. A unit enabled elsewhere can still lack the link in its target. `Comparison::status` retains the supervisor’s own reading.

When its program, arguments, variables or settings change, a service is stopped and started again. No second copy runs beside it, so it is away until the new process is ready. One that was stopped by hand or failed starts again, unless its `start` is `Start::Manual`. launchd leaves a failed one with `Restart::Never` stopped.

After you update a program without `upload`, call `control` with `Control::Restart`.

| [INDEX] | [EVENT]                                  | [RESULT]                                                            |
| :-----: | :--------------------------------------- | :------------------------------------------------------------------ |
|  [01]   | Service does not start or become ready   | Former version returns and starts if it ran. A new one is removed   |
|  [02]   | Service in its `after` failed            | It is left as it was                                                |
|  [03]   | Connection is lost                       | `apply` connects again, restores unfinished services and ends       |
|  [04]   | Process is killed, or its future dropped | Services can stay stopped until you call `recover`                  |
|  [05]   | Somebody overrode a unit on the host     | It is left alone with `ServiceError::Overridden`, which names files |

Other services are changed all the same, and `apply` returns every error. It does not wait until a restored service is ready.

After an interruption, call `recover` before planning again. It keeps a new version that started and passes its readiness check once. It restores the former version of each unfinished service. You can repeat recovery.

For a partial change, pass the same selection to `recover_selected` and `Plan::of`. Selecting either side of a move between user and system scopes includes both sides. Other services keep their interrupted changes. If a selected service still needs recovery when `apply` takes the lock, it returns `ServiceError::Interrupted`.

Let one caller at a time work on a prefix. A second `apply` waits for the first without a limit, and then carries out a plan that is older than the changes of the first.

## [04]-[TIMERS]

With a `schedule`, a service runs at its times and ends. This one runs every night at 03:30, for an hour at most. The example needs `croner = "5.1"`.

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

- Scheduled runs use the shorter of `within` and `runtime_limit` and skip triggers while running
- Without a `zone`, the clock of the host counts, and times that it skips in spring are skipped
- Missed calendar times are made up by one run, under systemd at the next boot, under launchd after sleep alone
- For `Timing::Interval`, choose a `Period` in whole minutes dividing a day or whole hours dividing a week

`period.offset(&service.id.name)` returns the time from Sunday midnight to the first scheduled start of the week. systemd uses UTC and launchd uses the host clock.

launchd also starts an entry for 29 February on 1 April of each common year. A job with that day therefore looks at the date before it runs your program, and ends at once, with success, when launchd moved the start:
- Missed runs are still made up after sleep, however long it lasted
- Runs you start with `control`, and repeats of a failed run, start your program on any date

Under launchd, `within` ends a run with the signal `ALRM`, so the program has to leave that signal alone. A `background` service there also runs each time it is loaded.

## [05]-[CONTROL_AND_LOGS]

`control` starts, stops or signals one service. `status` reads its state, `statuses` reads a group by prefix and `logs` streams its output.

For a systemd timer, `Control::Start` and `Control::Restart` run its command immediately. `Control::Stop` stops the timer before its command. Call `resume` to arm the timer again. A missed time can trigger one catch-up run. Activation state and trigger times describe the timer. Process, exit time and result describe its command.

`ServiceStatus::needs_stop` includes both active units and running commands. A command can still be running after its timer stops. `ServiceManager::loaded` identifies the installed unit from the reported path. It returns `None` for a missing or foreign path, a mask or a drop-in for the unit or its name prefix. System-wide defaults in `service.d` or `timer.d` still apply.

`update_systemd_environment` edits one variable in the manager's own environment file. It returns `EnvironmentUpdate::Missing` when the file or variable is absent and `EnvironmentUpdate::Unrelated` when your callback returns `None`. Returning a value yields `EnvironmentUpdate::Updated` even when the file already holds that value. The next start reads the new value. Restart a running service with `control` if it needs the change immediately.

Log files of launchd grow without end. Call `rotate_logs` on a schedule on that Mac. It keeps `Logs::max_files` files of about `Logs::max_size`, by default one of 50 MB, and deletes logs of services that are gone.

## [06]-[REQUIREMENTS_AND_LIMITS]

- Linux hosts require systemd 244 or later, with `systemd-stdio-bridge` and `flock` for SSH
- Restarts wait one second before systemd 254 and use increasing delays from 254 onward
- System scope needs `root`, or `sudo` without a password. On this computer, `sudo` can ask in the terminal
- Macs are managed from themselves alone, not over SSH
- Under launchd, `plan` refuses memory and CPU limits, `after`, `attempts`, `Readiness::Notify`, signals beside `TERM` and a time zone
- `default-features = false` leaves the module `supervision`, whose types state a service. Feature `schema` adds their JSON Schema

[Processes](../../../docs/design/processes.md#05-host_supervisors) describes the daemons of a Zirbana deployment.
