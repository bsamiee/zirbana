# [MACHINE]

`zirbana-machine` runs commands, handles files, reads facts and installs what a host needs, on this computer or over SSH through one `Machine` value.

```rust
use std::path::Path;

use zirbana_machine::commands::Privilege;
use zirbana_machine::facts::Host;
use zirbana_machine::{Machine, MachineError};

async fn prepare(machine: &Machine) -> Result<Host, MachineError> {
    machine.ensure_program("git", "git").await?;
    machine.write(Path::new("/etc/motd"), b"managed\n", 0o644, Privilege::Root).await?;
    Host::observe(machine).await
}
```

`Machine::Local` is this computer. Under the default `ssh` feature, `Machine::from` takes a connected `zirbana_ssh::Client`.

| [INDEX] | [MODULE]     | [HOLDS]                                                                         |
| :-----: | :----------- | :------------------------------------------------------------------------------ |
|  [01]   | `Machine`    | Commands, files, package installation and connections                           |
|  [02]   | `facts`      | Kernel, processors, memory, pressure, disks, filesystems, interfaces and routes |
|  [03]   | `docker`     | Docker release, access and service                                              |
|  [04]   | `sysctl`     | Live kernel settings kept in a profile under `/etc/sysctl.d`                    |
|  [05]   | `cloud_init` | First boot across reconnects                                                    |

`Machine::open` starts a command and returns its streams as one `Process`, whichever the machine. `run` collects its output, `exec` requires success, `lines` streams each line as it is written, and `batch` runs independent commands in one round trip. `commands::shell` turns a script and its arguments into such a command, with the system administration folders on its search path. `Privilege::Root` runs through `sudo` for another user, which asks for a password only where standard input is a terminal.

Dropping a `Process`, or the future of `run` or `exec`, ends the command with every process it started. Over SSH they receive `TERM`. A `sudo` that hands its command to the service manager, as `run0` does, leaves it running.

Files take the same path on every machine: a shell script reads, compares and places them, so any number of files costs one round trip. A written file is staged beside its destination and renamed into place. `install` places a program from a URL and leaves it alone when its digest matches, `upload` sends a local file, `link` points a name at a target, and `place` applies files, links and removals together.

`Machine::while_locked` holds an exclusive file lock while an operation runs. SSH holds the lock on a separate connection and requires a client opened with `Client::open`.

`Host::observe` reads all its facts in one round trip on Linux. Each fact holds its own failure, so one unreadable source leaves the others. Interfaces, routes, a filesystem's mount and block devices are read through Linux tools.

Feature `opentelemetry` renders the facts as metrics under OpenTelemetry's semantic conventions: uptime, processor time and load, memory and swap, filesystem usage, disk and network traffic with their errors. The conventions name no metric for pressure stall information, so `system.linux.pressure.time` and `system.linux.pressure.average` are names of this package.
