# Services and timers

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

## Services

A `Service` states its program, arguments, variables, limits, order, restart rule, readiness and stop. Its `ServiceId` holds the native name and whose manager runs it. `Folders` are the caller's places for state, uploaded programs and logs, and nothing is written elsewhere beside the manager's own unit folder.

A prefix names the set of services one caller owns. `plan` compares that set with the units found, starts dependencies first, removes what is no longer wanted, and leaves a unit alone that another file overrides. A user service on a remote host keeps running after logout, so its first change turns lingering on for that login.

## Changes and recovery

Each change writes a journal, keeps the previous files, applies, and then deletes both. A failure restores the previous files and running state. `recover` settles changes an ended process left behind, and `plan` refuses to run over them.

## Readiness

`Readiness::Notify` uses systemd's own protocol. `Readiness::Check` waits for a port, an HTTP answer or a command. With a `runner`, systemd runs that command after each start and holds dependents until it ends, and `readiness::wait` performs the same wait for a program that is the runner. Without one the manager waits after it starts the service.

## Timers

`ScheduledService` runs a command on calendar patterns or an interval. Linux takes a time zone. launchd follows its host's clock and whole minutes. `schedule_status` returns whether it is armed, its next and last times and the outcome of the last run.

`control` starts, restarts, stops, enables, disables or signals a service, and `logs` streams the journal on Linux and the log file on macOS.
