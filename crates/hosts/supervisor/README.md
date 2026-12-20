# Operating system supervisors

`zirbana-supervisor` renders, observes, and reconciles launchd and systemd jobs. Add the crate to a Rust project using the repository's nightly toolchain.

Use `Endpoint::Here` for local jobs and `Endpoint::Machine` for systemd over SSH. A `jobs::JobKey` identifies a native job by name and scope. The same name can have separate user and system observations.

```rust
let endpoint = Endpoint::Here(platform);
let prefix = jobs::prefixed(&backend, &environment);
let observed = jobs::observe(endpoint, home, &backend, &environment, &wanted, parallelism).await?;
let stages = jobs::plan(platform, &prefix, home, &wanted, &observed, &subject)?;
for change in stages.iter().flatten() {
    change.apply(endpoint, home).await?;
}
```

For remote reconciliation, use `jobs::observe_remote` to recover pending receipts before collecting native evidence and `jobs::apply_remote` to apply the changes for one native name. A change can include retirement of the job in one scope and activation in another.

Use `jobs::status` to read runtime evidence and `probe::wait` to await readiness. Use `schedule::ScheduledJob` with a daily or interval schedule to plan a timed command. Its change uses the same apply method. `housekeeping::Install` plans engine maintenance jobs.
