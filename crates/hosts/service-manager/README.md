# [SERVICE_MANAGER]

`zirbana-service-manager` plans, installs and recovers services and timers under systemd and launchd, on this computer or a Linux host over SSH.

```rust
use core::num::NonZero;

use nonempty_collections::NEVec;
use zirbana_service_manager::{Service, ServiceError, ServiceManager};

async fn deploy(manager: &ServiceManager, services: &[Service]) -> Result<(), NEVec<ServiceError>> {
    let parallel = const { NonZero::new(4).unwrap() };
    manager.recover("example.", parallel).await?;
    let observation = manager.observe("example.", services, parallel).await?;
    let plan = manager.plan("example.", services, &observation)?;
    for change in plan.stages().flatten() {
        println!("{}: {:?}", change.service, change.action);
    }
    manager.apply(&plan, parallel).await
}
```

## [01]-[SERVICES]

`Service` states its program, arguments, variables, limits, order, restart rule, readiness and stop. Its `ServiceId` holds the native name and whose manager runs it. `Folders` are the caller's places for state, uploaded programs and logs, and nothing is written elsewhere beside the manager's own unit folder.

Prefixes name the set of services one caller owns: each name that follows the prefix with a lowercase letter, then lowercase letters, digits or hyphens. `plan` refuses any other name, since no later plan would remove it. It compares that set with the units found, starts dependencies first, removes what is no longer wanted, and leaves a unit alone that another file overrides. It refuses each setting the manager has no form for: launchd limits no memory and no CPU, counts no attempts, orders no services and stops with `SIGTERM` alone.

User services run while their user has a session. The package never turns lingering on, which would start every service of that user at boot. A unit written while its user manager is stopped starts at the next login.

Systemd waits one second for the first automatic restart and doubles that delay up to 32 seconds on consecutive restarts. Systemd 254 and newer apply the exponential delay. Earlier versions use the one-second delay. `Attempts::Unlimited` disables the start limit. `Attempts::Count` caps starts, including manual starts, over the lifetime of systemd's start counter. Resetting the unit's failed state or unloading it clears that counter. [Systemd restart options](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#RestartSteps=) · [Systemd start limits](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html#StartLimitIntervalSec=interval)

## [02]-[CHANGES_AND_RECOVERY]

Each change holds an exclusive lock and journals the files it can restore. A failure restores their contents before restarting services. `recover` waits for the lock and resumes from the journal. Applying changes over SSH requires a client opened with `Client::open`.

`installed` reads command words directly from files, including when the manager is offline. Its systemd reader covers the literal executable and arguments of generated `ExecStart` and `ExecStartPost` directives. It returns an unknown command for other executable directives, continuations, or quoting and expansion outside that format. The words describe the file and carry no interpretation of programs or scripts launched by it. [Systemd command syntax](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#Command%20lines)

## [03]-[READINESS]

`Readiness::Notify` uses systemd's own protocol. `Readiness::Check` repeats a connection, a request or a command until it succeeds, and ends with the service's process or at `within`. With a `runner`, systemd runs that command after each start and holds dependents until it ends, and `readiness::wait` performs the same wait for a program that is the runner. Without one the manager waits after it starts the service.

## [04]-[TIMERS]

`ScheduledService` runs a command on calendar patterns or an interval. Linux takes a time zone. launchd follows its host's clock and whole minutes. `schedule_status` returns whether it is armed, its next and last times and the outcome of the last run.

`control` starts, restarts, stops, enables, disables or signals a service, and `logs` streams the journal on Linux and the log file on macOS.
