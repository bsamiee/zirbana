# Operating system supervisors

`zirbana-service-manager` renders, observes, and reconciles jobs under launchd and systemd. Use `Endpoint::Here` for the local host and `Endpoint::Machine` for a Linux SSH host. A `JobKey` identifies the native name and scope.

```rust
let prefix = jobs::prefixed(&backend, &environment);
let observed = jobs::observe(endpoint, home, &prefix, &wanted, parallelism).await?;
let plan = jobs::plan(platform, &prefix, home, &wanted, &observed, &subject)?;
for change in plan.stages().flatten() {
    println!("{:?}", change);
}
plan.apply(endpoint, home, parallelism).await?;
```

`observe` reads native state and any outstanding receipts. Use `jobs::recover` to settle an interrupted reconciliation, then observe again before applying a fresh plan. A plan groups retirements and replacements of the same job, orders dependent jobs, and continues independent work after a failure. The receipt records which native files and running jobs to restore if a transition fails.

`jobs::status` reads a service's current status and `schedule::status` reads whether a schedule is armed and its available timing and command outcome. `schedule::ScheduledJob` renders and plans daily, weekday calendar, or interval jobs. Apply the resulting change with `Change::apply`. Linux supports explicit IANA time zones for calendar jobs. macOS schedules follow the host's calendar and have minute resolution. `housekeeping::Install` plans the installed engine's maintenance schedule.

Use `jobs::control` to start, restart, stop, enable, disable, or signal an installed service. `jobs::logs` streams journal JSON on Linux and log file bytes on macOS.
