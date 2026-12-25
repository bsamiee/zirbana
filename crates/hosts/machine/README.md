# [MACHINE]

`zirbana-machine` runs commands, writes files, reads facts and installs Docker or a package, on this computer or on a Linux host over SSH. One `Machine` value stands for either.

```rust
use core::error::Error;
use core::time::Duration;
use std::path::Path;

use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::docker::{self, GROUP, Installation, RELEASE};
use zirbana_machine::facts::Host;

async fn prepare(mut machine: Machine) -> Result<Host, Box<dyn Error>> {
    let within = Duration::from_mins(5);
    machine.ensure_program("curl", "curl", within).await?;
    let changes = Installation::observe(&machine, GROUP).await?.changes(&RELEASE);
    docker::prepare(&mut machine, &changes, &RELEASE, GROUP, within).await?;
    machine.write(Path::new("/etc/motd"), b"managed\n", 0o644, Privilege::Root).await?;
    Ok(Host::observe(&machine).await?)
}
```

`Machine::Local` is this computer. With the default feature `ssh`, `Machine::from` takes a [`zirbana_ssh::Client`](../ssh/README.md). The package needs nightly Rust and a Tokio runtime. [Machines](../../../docs/design/machines.md#03-host_changes) lists what a deployment of Zirbana changes on a host.

## [01]-[HOST_NEEDS]

| [INDEX] | [FOR]                                | [NEEDS_ON_THE_HOST]                                                    |
| :-----: | :----------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | `Privilege::Root`                    | Login as `root`, or `sudo` without a password                          |
|  [02]   | Files over SSH                       | `sh`, `find`, `base64` and `sha256sum`. Tests run on Debian 13         |
|  [03]   | `install` over SSH or through `sudo` | `curl`, and access to the URL from the host                            |
|  [04]   | `while_locked` over SSH              | `flock` from util-linux, or `lockf` on a Mac                           |
|  [05]   | `ensure_program`                     | `apt-get`, `dnf`, `yum`, `apk`, `zypper` or `pacman`                   |
|  [06]   | `docker::prepare`                    | Linux distribution that Docker's install script supports, with systemd |
|  [07]   | `Interface`, `Route`, `BlockDevice`  | `ip` from iproute2, `lsblk` from util-linux 2.37                       |

On this computer, `sudo` asks for a password when standard input is a terminal. Files are read through `sudo` only when the login may not read them.

## [02]-[HOST_CHANGES]

Nothing in this package undoes these changes later.

| [INDEX] | [CALL]              | [CHANGE]                                                                                  |
| :-----: | :------------------ | :---------------------------------------------------------------------------------------- |
|  [01]   | `ensure_program`    | Installs the package when the program is missing or belongs to BusyBox. Never updates it  |
|  [02]   | `docker::prepare`   | Package repository, Docker of the stated release, its service, and the login in its group |
|  [03]   | `sysctl::reconcile` | Kernel settings and `/etc/sysctl.d/<owner>.conf`, which holds them after a restart        |
|  [04]   | `while_locked`      | Creates the lock file and its folder, which stay                                          |

`Installation::changes` lists the steps Docker needs, so show them before `prepare` runs them:
- `Install` runs when the command `docker` is missing or older than the release you state, and installs that release
- Updates restart Docker, which stops the containers
- `AddToGroup` lets the login use Docker, and with it act as root on that host
- `Reconnect` opens a new connection, as the group counts from the next login. On this computer, log in again or use `docker::with_group`

This computer downloads Docker's install script, checks its SHA-256 and sends it to the host. The host then needs `download.docker.com`. When a step fails, `PreparationError` names it and earlier steps stay. Observe again and prepare what is left.

When you take a setting out of `sysctl::reconcile`, it leaves the file, and the kernel keeps its value until the host restarts.

## [03]-[COMMANDS]

`run` returns stdout, stderr and status, and `exec` requires status zero. `lines` streams the output by line. `open` returns the running [`Process`](../terminal/README.md#03-run_with_pipes). `hold` does so for a command that stays, and `lines` uses it: over SSH it takes a connection of its own rather than the last free session. `batch` runs independent commands side by side in one session. `commands::shell` builds a command from a script and its arguments.

Dropping the future or the `Process` ends the command with the processes it started. This computer kills them. Over SSH they get `TERM`, and a process that ignores it runs on. A `sudo` that hands its command to the service manager, as `run0` does, leaves it running.

## [04]-[FILES]

`write`, `link`, `remove` and `place` prepare everything beside the destinations and then rename, as [`replacement::place`](../filesystem/README.md#02-more_paths) does. A failure before the first rename changes nothing. Files or links in place of a folder are refused, and nothing is written or removed through a link that a batch places.

- New files belong to the login, or to root with `Privilege::Root`. The former owner is not kept
- `place` holds its contents in memory. `upload` streams a local file
- `install` has the host fetch a URL, compares the SHA-256 and sets mode 755. A program that already matches stays
- `Content::Copy` shares content through hard links where it can, so replace such a file and do not write into it
- Over SSH, a replaced folder is missing for a moment

`read`, `read_all`, `read_folders` and `digests` take many paths in one round trip, up to about 128 kB of them. Missing files are left out. A file that the login may not see is an error.

## [05]-[LOST_CONNECTION]

`is_connection_lost` tells that the connection broke and the result is unknown. Nothing is repeated by itself. Call `reconnect` first. It needs a client from `Client::open`.

| [INDEX] | [CUT_DURING]                        | [LEFT_ON_THE_HOST]                                      | [NEXT_STEP]                          |
| :-----: | :---------------------------------- | :------------------------------------------------------ | :----------------------------------- |
|  [01]   | `run`, `exec`                       | Command runs on, without further input                  | Look at its effect before you repeat |
|  [02]   | `write`, `upload`, `place`          | Old files, or all new ones once the host has every byte | Repeat                               |
|  [03]   | `ensure_program`, `Change::Install` | Package manager can run on                              | Repeat                               |
|  [04]   | `sysctl::reconcile`                 | Live values can be set without the file                 | Repeat                               |

Package installations wait until another package manager has finished, for at most the time you give, and complete what an interrupted `dpkg` left. When a rename of `place` fails, or its host loses power among them, the first paths are new and the others old. After a power loss, hidden `.<random>.new`, `.old` and `.gone` folders can stay beside them.

`while_locked` holds a file lock while your future runs, over SSH on a connection of its own. When that connection breaks, the lock is free, your future is dropped and the call fails. Commands that ignore `TERM` can then run beside the next holder.

## [06]-[FACTS]

`Host::observe` reads the platform, processors, memory, load, disks, filesystems and network counters. Each fact holds its own failure, so an unreadable source hides nothing else. Network filesystems are left out, and so is a mount that does not answer within five seconds. A Mac is read as this computer alone, without pressure or processor time by mode.

`cloud_init::wait` waits for the first boot of a server and changes nothing. It connects again when the server restarts, and keeps trying while the login is still refused. `CloudInit::Degraded` holds warnings of a boot that ended, and a failed boot is an error.

Feature `opentelemetry` adds `Host::metrics`, with names of the semantic conventions. Disks also state `system.device.number`, such as `8:0`, by which container engines name them.
