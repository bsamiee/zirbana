# Linux machine observation and setup

This crate observes Linux hosts over SSH and prepares them for Docker workloads. Use the repository's nightly Rust toolchain.

Use `access::DockerState::observe` to read the installed daemon release and login access. Compute changes against the required version and pass them to `access::prepare_docker` with the installer supplied by the Docker driver. The operation renews the SSH connection after group changes and reports completed actions on failure. Use `access::ensure_program` for a package needed by a particular operation, such as Git for a source build.

Use `host::Host::observe` for the host capacity and pressure report. Pass the workload storage path to `storage::Filesystem::observe` to read block capacity, inode counts and mount options. Use `network::Interface::observe` for interface and address evidence, or `network::Route::to` for the kernel's selected path to an address. Kernel settings reconciliation applies values before publishing the caller's persistent profile.

`devices::Accelerators` reconciles Docker CDI discovery with GPU assignments and Linux process evidence. Claims return native Docker device requests.
