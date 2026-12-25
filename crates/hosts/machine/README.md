# [MACHINE]

`zirbana-machine` runs commands, handles files, reads facts and installs what a host needs, on this computer or over SSH through one `Machine` value.

```rust
use core::time::Duration;
use std::path::Path;

use zirbana_machine::commands::Privilege;
use zirbana_machine::facts::Host;
use zirbana_machine::{Machine, MachineError};

async fn prepare(machine: &Machine) -> Result<Host, MachineError> {
    machine.ensure_program("git", "git", Duration::from_mins(2)).await?;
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

`Machine::open` starts a command and returns its streams as one `Process`, whichever the machine. `run` collects its output, `exec` requires success, `lines` streams each line as it is written, and `batch` runs independent commands side by side in one session. `commands::shell` turns a script and its arguments into such a command, with the system administration folders at the end of its search path. `Privilege::Root` runs through `sudo` for another user, which asks for a password only where standard input is a terminal.

Dropping a `Process`, or the future of `run` or `exec`, ends the command with every process it started. Over SSH they receive `TERM`. A `sudo` that hands its command to the service manager, as `run0` does, leaves it running.

Files are read or compared by one command, here and over SSH, where up to about 128 kB of paths fit in one. A path the login may not read goes through `sudo` when root asks for it.

`place` applies files, links, copies and removals together. It stages all of them beside their destinations and then renames them, so a failure before the first rename leaves every path as it was. A rename that fails leaves the earlier paths placed. Nothing is written or removed through a link the batch places. A signal during the renames lets them finish. A copy puts back what another path holds, or removes its target when that path is empty, and shares the content through hard links where it can. A process killed in between can leave hidden folders of the batch beside a destination. Each written file is synced to disk. A Mac has no command that syncs one file, so over SSH and `sudo` its disk is flushed once before the renames and once after them.

`install` places a program from a URL and leaves it alone when its digest matches and its mode is 755. `upload` sends a local file, and `link` points a name at a target.

`Machine::while_locked` holds an exclusive file lock while an operation runs, and returns the result of finished work however the lock is given back. SSH holds the lock on a separate connection and requires a client opened with `Client::open`. The lock keeps out others for as long as its caller lives and that connection holds. A command already started can run on beside the next holder.

`Host::observe` reads its facts side by side. Each fact holds its own failure, so one unreadable source leaves the others. It states each local disk once and leaves out network filesystems and a mount that does not answer within five seconds. macOS states neither pressure nor processor time by mode. Interfaces and routes need `ip` from iproute2, and block devices need `lsblk` from util-linux 2.37 or newer.

Feature `opentelemetry` renders the facts as metrics under OpenTelemetry's semantic conventions: uptime, processor time, memory and swap, pressure, filesystem usage, disk and network traffic with their errors. Load averages carry the names of the OpenTelemetry Collector. A disk states its kernel number, such as `8:0`, as `system.device.number` beside its name, because container engines know a disk by that number alone.
