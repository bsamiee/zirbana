# Machines

`zirbana-machine` runs commands, handles files, reads facts and installs what a host needs, on this computer or over SSH through one `Machine` value.

```rust
use std::path::Path;

use zirbana_machine::commands::Privilege;
use zirbana_machine::facts::Host;
use zirbana_machine::files::WriteOptions;
use zirbana_machine::{Machine, MachineError};

async fn prepare(machine: &Machine) -> Result<Host, MachineError> {
    machine.ensure_program("git", "git").await?;
    let options = WriteOptions { privilege: Privilege::Root, ..WriteOptions::default() };
    machine.write(Path::new("/etc/motd"), b"managed\n".to_vec(), options).await?;
    Host::observe(machine).await
}
```

`Machine::Local` is this computer. Under the default `ssh` feature, `Machine::from` takes a connected `zirbana_ssh::Client`.

| [INDEX] | [MODULE]     | [HOLDS]                                                                                                                                                                                                                           |
| :-----: | :----------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `Machine`    | `run`, `exec`, `stream` and `batch` for commands. `read`, `read_folder`, `digest`, `write`, `upload` and `remove` for files. `find_programs`, `ensure_program` through the host's package manager, `home`, `user` and `reconnect` |
|  [02]   | `facts`      | Kernel, distribution, CPUs, memory, load and pressure. `facts::network` holds interfaces and routes, `facts::storage` holds filesystems and block devices                                                                         |
|  [03]   | `docker`     | Release, access and service of Docker, and the steps to a required release                                                                                                                                                        |
|  [04]   | `sysctl`     | Kernel settings applied live, then kept in a profile under `/etc/sysctl.d`                                                                                                                                                        |
|  [05]   | `cloud_init` | Wait for the first boot across reconnects                                                                                                                                                                                         |

`Privilege::Root` runs through `sudo` for another user. Reads try the login user first. Files are written beside their destination and renamed into place, and `WriteOptions::create_new` refuses an existing path. Each fact holds its own failure, so one unreadable source leaves the others.

Interfaces, routes, filesystems and block devices are read through Linux tools. The `opentelemetry` feature renders host facts as the `system` metrics of OpenTelemetry's semantic conventions.
