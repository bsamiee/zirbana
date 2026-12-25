# [SERVICE_MANAGER]

`zirbana-service-manager` plans, installs and recovers services and timers under systemd and launchd, on this computer or a Linux host over SSH.

```rust
use core::num::NonZero;

use nonempty_collections::NEVec;
use zirbana_service_manager::{Service, ServiceError, ServiceManager};

async fn deploy(manager: &ServiceManager, services: &[Service]) -> Result<(), NEVec<ServiceError>> {
    let parallel = const { NonZero::new(4).unwrap() };
    manager.recover("example.", parallel).await?;
    let observation = manager.observe("example.", services).await?;
    let plan = manager.plan("example.", services, &observation)?;
    for change in plan.stages().flatten() {
        println!("{}: {:?}", change.service, change.action);
    }
    manager.apply(&plan, parallel).await
}
```

`ServiceManager::reconcile` runs the four steps in one call when nobody reviews the plan.

`ServiceManager::compare` tells a reviewer what stands behind a change. It takes one service and the `Observation` that `plan` takes. Its `Comparison` holds the status of the service, the digest of its program on the host, whether it is installed, and each `Difference`. A difference is the program, the process, the enablement, a unit file the manager has not loaded, or a setting or variable by name.

## [01]-[SERVICES]

`Service` states its program, arguments, variables, limits, logs, order, restart rule, readiness and stop. Module `supervision` holds the vocabulary of those statements: `Scope`, `Start`, `Restart`, `Attempts`, `Signal`, `Stop`, `Limits`, `Logs`, `Period` and `Check`, and with `Manager::honors` which `Field` of them each manager has a form for. It builds without a machine or a service manager, and feature `schema` describes it as JSON Schema. The default feature `manager` adds everything else in this document. Its `ServiceId` holds the native name and whose manager runs it. `Folders` are the caller's places for state, uploaded programs and logs, and nothing is written elsewhere beside the manager's own unit folder.

Prefixes name the set of services one caller owns. One ending in `.` owns each name that follows it with a lowercase letter, then lowercase letters, digits or hyphens. Any other owns the service of exactly that name. `plan` refuses any other name, since no later plan would remove it. It compares that set with the units found, starts dependencies first, removes what is no longer wanted, and leaves a unit alone that another file overrides. It refuses each setting the manager has no form for. launchd limits no memory and no CPU, counts no attempts, orders no services and stops with `SIGTERM` alone. Its `NumberOfFiles` for a system service also sets the limit of the whole Mac, so none is taken there. systemd keeps output in its journal, which takes no limit per service. `plan` also refuses a `user` in user scope, a variable a shell could not name, a value that holds NUL, `Restart::Always` or counted attempts beside a schedule, and an `after` that names a service of the prefix nobody states.

An uploaded program is sent when the installed copy is missing or differs, and stays while its service states one. A program under another name replaces the former one.

User services run while their user has a session. The package never turns lingering on, which would start every service of that user at boot. A unit written while its user manager is stopped starts at the next login.

Systemd waits one second for the first automatic restart and doubles that delay up to 32 seconds on consecutive restarts. Systemd 254 and newer apply the exponential delay. Earlier versions use the one-second delay. `Attempts::Unlimited` disables the start limit. `Attempts::Count` caps starts over the lifetime of systemd's start counter. A start through this package, resetting the unit's failed state or unloading it clears that counter. A program that ended by itself with success is done under `Restart::Never` and `Restart::OnFailure`, and no plan starts it again. System services start after `network-online.target`. A stop time of zero kills at once, on launchd after one second. [Systemd restart options](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#RestartSteps=) · [Systemd start limits](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html#StartLimitIntervalSec=interval)

## [02]-[CONNECTION]

Units are started, stopped and observed through systemd's D-Bus interface, and a job ends with the result systemd states. The package reaches the manager through `systemd-stdio-bridge`, which comes with systemd. It connects to a manager's private socket where the login may open it, so a server without a user message bus still runs user services, to the system message bus otherwise, and through `sudo` on a host without one. Each connection to systemd holds an SSH session. A client keeps one of its sessions free for commands, and opens another connection when a change would take that one. `launchd` has no such interface, so `launchctl` stays the way to it.

## [03]-[CHANGES_AND_RECOVERY]

`apply` holds one exclusive lock for the prefix and applies one stage after another. It first reads whether an earlier change was interrupted. The services of a stage share a round trip to journal the files they replace, one to place their new files, one reload and one to forget the journal, and start together. Programs are sent before the journal is written, so a cut while sending leaves nothing to recover, and take their place with the unit files. `apply` looks for overrides again before it changes a service. When a batch of files is refused, its services are tried one at a time, so a service that cannot be placed holds back its dependents alone. They keep running as they were. systemd orders starts by itself, but would start those dependents anyway.

A failure restores the files of its service, and starts it again only when the change had reached its process. A lost connection ends the run after the stage it broke, which is restored through a new one. `recover` waits for the lock and restores each change whose journal is still there. Applying changes over SSH requires a client opened with `Client::open`.

`installed` lists the unit files of a prefix and reads their command words, including when the manager is offline. It reads the `Exec` lines this package writes, and returns an unknown command for any other form. The words describe the file and carry no interpretation of programs or scripts launched by it.

## [04]-[READINESS]

`Readiness::Notify` uses systemd's own protocol. `Readiness::Check` repeats a connection, a request or a command until it succeeds. A look at a port takes a quarter of `within`, from 250 milliseconds to five seconds, on `[::1]` and `127.0.0.1` side by side. The wait ends at `within`, and under systemd as soon as the process of the service ended for good. With a `runner`, systemd runs that command after each start and holds dependents until it ends, and `readiness::wait` performs the same wait for a program that is the runner. Without one the manager waits after it starts the service, and a command check of a system service then runs as root.

## [05]-[TIMERS]

`Service::schedule` runs the program on calendar patterns or an interval in place of keeping it running. Its `within` ends a run that takes longer, so a program that hangs holds no later run back. systemd ends it as `Stop` states. launchd has no such limit, so the job starts through Apple's `perl`, whose alarm ends the program with `SIGALRM`, and launchd ends what the program started. A program there must leave that signal alone. Such a service takes no readiness, and gets no variables or working folder it does not state. Linux takes a time zone. systemd skips a time its clock skips and runs a repeated one once. A `Period` holds the intervals a day or a week repeats, such as 45 minutes, 6 hours or 7 days, and no other, such as 36 hours, which neither manager counts across a restart. systemd makes up for a run missed while its host was off, and launchd for one missed in sleep, but not for one missed while the Mac was off. launchd follows its host's clock and whole minutes, and takes no pattern that states 29 February without 1 April, which it would start then. `status` returns whether the timer is active and enabled, its next and last times and the outcome of the last run.

## [06]-[LOGS]

`logs` returns a stream of `LogEntry` values, with the message, its time, its severity, the process that wrote it and a cursor. It starts at the last lines, at a time, or after the cursor of an entry already read. systemd states them for each entry of its journal, and a message arrives whole at any length. launchd keeps lines of text, so an entry there holds its message alone and a log starts at its last lines.

launchd appends to one file without end, so call `rotate_logs` on a schedule there. It works on the files of this computer with the rights of its process. It copies each log past the `Logs` its service states to a numbered file, reads on to what was written meanwhile and empties the live one. A line written between that last read and the cut is lost, and an interrupted rotation can store lines twice. Logs of services that are gone are removed.

`control` starts, restarts, stops, enables, disables or signals a service. Starting a scheduled service runs it now. Stopping, enabling and disabling one act on its schedule.
