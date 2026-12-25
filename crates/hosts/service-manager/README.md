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

`Service` states its program, arguments, variables, limits, logs, order, restart rule, readiness and stop. Module `supervision` holds the vocabulary of those statements: `Scope`, `Start`, `Restart`, `Attempts`, `Signal`, `Stop`, `Limits`, `Logs` and `Check`. It builds without a machine or a service manager, and feature `schema` describes it as JSON Schema. The default feature `manager` adds everything else in this document. Its `ServiceId` holds the native name and whose manager runs it. `Folders` are the caller's places for state, uploaded programs and logs, and nothing is written elsewhere beside the manager's own unit folder.

Prefixes name the set of services one caller owns. One ending in `.` owns each name that follows it with a lowercase letter, then lowercase letters, digits or hyphens. Any other owns the service of exactly that name. `plan` refuses any other name, since no later plan would remove it. It compares that set with the units found, starts dependencies first, removes what is no longer wanted, and leaves a unit alone that another file overrides. It refuses each setting the manager has no form for: launchd limits no memory and no CPU, counts no attempts, orders no services and stops with `SIGTERM` alone, and systemd keeps output in its journal, which takes no limit per service.

User services run while their user has a session. The package never turns lingering on, which would start every service of that user at boot. A unit written while its user manager is stopped starts at the next login.

Systemd waits one second for the first automatic restart and doubles that delay up to 32 seconds on consecutive restarts. Systemd 254 and newer apply the exponential delay. Earlier versions use the one-second delay. `Attempts::Unlimited` disables the start limit. `Attempts::Count` caps starts, including manual starts, over the lifetime of systemd's start counter. Resetting the unit's failed state or unloading it clears that counter. [Systemd restart options](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#RestartSteps=) · [Systemd start limits](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html#StartLimitIntervalSec=interval)

## [02]-[CONNECTION]

Units are started, stopped and observed through systemd's D-Bus interface, and a job ends with the result systemd states. The package reaches the manager through `systemd-stdio-bridge`, which comes with systemd. It connects to a manager's private socket where the login may open it, so a server without a user message bus still runs user services, and to the system message bus otherwise. `launchd` has no such interface, so `launchctl` stays the way to it.

## [03]-[CHANGES_AND_RECOVERY]

`apply` holds one exclusive lock for the prefix and applies one stage after another. It first reads whether an earlier change was interrupted. The services of a stage share a round trip to copy and journal the files they replace, one to place their new files, one reload and one to forget the journal, and start together. Stages hold back the dependents of a failed service, which keep running as they were. systemd orders starts by itself, but would start those dependents anyway. A failure restores the files of its service before restarting it. `recover` waits for the lock and restores each change whose journal is still there. Applying changes over SSH requires a client opened with `Client::open`.

`installed` reads command words directly from files, including when the manager is offline. Its systemd reader covers the literal executable and arguments of generated `ExecStart` and `ExecStartPost` directives. It returns an unknown command for other executable directives, continuations, or quoting and expansion outside that format. The words describe the file and carry no interpretation of programs or scripts launched by it. [Systemd command syntax](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#Command%20lines)

## [04]-[READINESS]

`Readiness::Notify` uses systemd's own protocol. `Readiness::Check` repeats a connection, a request or a command until it succeeds, and ends with the service's process or at `within`. With a `runner`, systemd runs that command after each start and holds dependents until it ends, and `readiness::wait` performs the same wait for a program that is the runner. Without one the manager waits after it starts the service.

## [05]-[TIMERS]

`Service::schedule` runs the program on calendar patterns or an interval in place of keeping it running. Such a service takes no readiness, and gets no variables or working folder it does not state. Linux takes a time zone. launchd follows its host's clock and whole minutes. `status` returns whether the timer is active and enabled, its next and last times and the outcome of the last run.

## [06]-[LOGS]

`logs` returns a stream of `LogEntry` values, with the message, its time, its severity and the process that wrote it. systemd states them for each entry of its journal, and a message arrives whole at any length. launchd keeps lines of text, so an entry there holds its message alone. launchd appends to one file without end, so call `rotate_logs` on a schedule there. It copies each log past the `Logs` its service states to a numbered file, empties the live one, and removes logs of services that are gone.

`control` starts, restarts, stops, enables, disables or signals a service. Starting a scheduled service runs it now. Stopping, enabling and disabling one act on its schedule.
