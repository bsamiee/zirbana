# Linux machine observation and setup

`zirbana-machine` observes Linux resources and prepares SSH hosts for Docker workloads. Use the nightly toolchain selected by the repository.

Observe a connected host with `baseline::Baseline::observe(&connection)`. Use `baseline.preparation()` to compute the ordered changes and `preparation.changes()` to inspect them. Call `preparation.apply(connection)` and use the returned connection for subsequent work. Docker group changes renew the SSH login so later operations run with the updated membership. A preparation error identifies the failed change and the changes that completed before it.

Use `host::Host::observe` for a combined host report, or observe platform, CPU, memory, boot identity or pressure independently. Pass the workload storage path to `host::Filesystem::observe`. Read network interfaces independently with `interfaces::Interface::observe`.

`devices::Accelerators` joins Docker CDI assignments with Linux GPU and process evidence. Availability and claims use the same observed devices. A complete claim reserves its devices in the snapshot and returns the native Docker request.
