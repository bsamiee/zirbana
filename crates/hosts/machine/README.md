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
    docker::prepare(&mut machine, &changes, &RELEASE, GROUP, Path::new("/var/lib/example/docker"), within).await?;
    machine.write(Path::new("/etc/motd"), b"managed\n", 0o644, Privilege::Root).await?;
    Ok(Host::observe(&machine).await?)
}
```

`Machine::Local` is this computer. With the default feature `ssh`, `Machine::from` takes a [`zirbana_ssh::Client`](../ssh/README.md). The package needs nightly Rust and a Tokio runtime. [Machines](../../../docs/design/machines.md#03-host_changes) lists what a deployment of Zirbana changes on a host.

## [01]-[HOST_NEEDS]

| [INDEX] | [FOR]                                 | [NEEDS_ON_THE_HOST]                                                    |
| :-----: | :------------------------------------ | :--------------------------------------------------------------------- |
|  [01]   | `Privilege::Root`                     | Login as `root`, or `sudo` without a password                          |
|  [02]   | File reads, writes over SSH or `sudo` | `sh`, `dd`, `find`, `base64`, and `sha256sum` or `shasum`              |
|  [03]   | `install` over SSH or through `sudo`  | `curl`, and access to the URL from the host                            |
|  [04]   | `while_locked` over SSH               | `flock` from util-linux, or `lockf` on a Mac                           |
|  [05]   | `ensure_program`, `ensure_packages`   | `apt-get`, `dnf`, `yum`, `apk`, `zypper` or `pacman`                   |
|  [06]   | `docker::prepare`                     | Linux distribution that Docker's install script supports, with systemd |
|  [07]   | `Interface`, `Route`, `BlockDevice`   | `ip` from iproute2, `lsblk` from util-linux 2.37                       |
|  [08]   | `firewall::reconcile`                 | Linux with systemd and nftables                                        |
|  [09]   | `Machine::start_updates`              | Debian, Ubuntu or a Fedora or RHEL-family host with systemd and DNF    |

These writes need a `dd` that reads whole blocks (`iflag=fullblock`), which macOS has from 12.3. macOS before 15 has `shasum` alone. Tests run on Debian 13 and macOS 27.

## [02]-[HOST_CHANGES]

`docker::remove`, `sysctl::reconcile` without settings and `firewall::Change::Remove` undo their part. The rest stays.

- `ensure_program` installs a package when its program is missing. It never updates one
- `ensure_packages` takes native package names and installs the missing ones through the host's package manager
- `docker::prepare` adds Docker's package repository, installs Docker, enables its service and adds the login to its group
- Where no Docker was, `docker::prepare` first writes the file you name as its receipt. An update writes none
- `docker::remove` removes Docker's packages, its repository and the receipt. Images, volumes, settings and the group stay
- Call `docker::remove` only where the receipt exists and the containers are gone. It can be repeated
- `Registries::allow` lets Docker reach registries over HTTP or with a certificate of your authority, and keeps its other settings
- `sysctl::reconcile` sets kernel settings and keeps them in `/etc/sysctl.d/<owner>.conf`
- Kernel settings you take out leave that file, and keep their value until the host restarts

Show `Installation::changes` before `prepare` runs them. `Update` replaces a Docker that is older than the release you state or lacks its client, which restarts it and stops the containers. `AddToGroup` lets the login act as root on that host through Docker.

`Registries::allow` writes `/etc/docker/certs.d/<host>/ca.crt`, or `insecure-registries` into `/etc/docker/daemon.json`, which Docker reloads without a restart. When Docker does not take them up, the former `daemon.json` returns. Afterwards root alone reads that file, which can hold the password of a proxy. `Registries::missing` shows beforehand what a host lacks.

When a step fails, `PreparationError` names it and earlier steps stay. Observe again and prepare what is left.

### [02.1]-[UPKEEP]

`firewall::reconcile` combines each owner's policy in one nftables table on the host. Give it a stable owner UUID, the SSH port and operator ranges, public ports and private endpoints. `Change::Open` adds those entries alongside the owner's current entries during a rollout. When it returns `true`, finish the rollout with `Change::Set` to keep only the new entries for that owner. `Change::Remove` withdraws one owner and removes the table and its systemd boot unit when the last owner leaves. The live rules keep established traffic and the SSH session that installed them. The boot rules omit the session.

`Machine::start_updates` starts systemd work that continues if SSH ends. Call `update_progress` with the same unit name to follow it, `end_updates` after success or `reset_updates` after failure. It installs security updates from the distribution's configured repositories and upgrades installed Docker packages. On exit, even after a package failure, it tries to restore the Docker and containerd services that were active when it started.

`maintenance_system` reads the boot ID, installed kernel packages and a pending reboot. Pass that boot ID to `reboot` when ready. A machine that has already rebooted skips the request. The caller waits for another boot ID and its workloads.

## [03]-[COMMANDS]

`run` returns stdout, stderr and status, and `exec` requires status zero. `lines` streams the output by line. `open` returns the running [`Process`](../terminal/README.md#03-run_with_pipes), and `hold` does so for a command that stays. `batch` runs independent commands side by side.

Dropping the future or the `Process` ends the command. This computer kills it with the processes it started. Over SSH they get `TERM`, and a process that ignores it runs on.

## [04]-[FILES]

`write`, `link`, `remove` and `place` prepare everything beside the destinations and then rename, as [`replacement::place`](../filesystem/README.md#02-more_paths) does. A failure before the first rename changes nothing, and neither does a list of paths that arrives in part.

- New files belong to the login, or to root with `Privilege::Root`. The former owner is not kept
- `place` holds its contents in memory. `upload` streams a local file
- `reconcile_files` compares file contents and permission bits and replaces only files that differ
- `install` has the host fetch a program and compares its SHA-256
- `Content::Copy` shares content through hard links where it can, so replace such a file and do not write into it
- Over SSH, a replaced folder is missing for a moment

`place`, `read_all`, `read_folders`, `digests` and `existing` take any number of paths in one round trip. Paths can hold every byte but NUL. The reads leave out missing files, and `existing` returns the paths that are there. `remove_empty` removes those of your folders that hold nothing.

`files::assignments` reads UTF-8 assignments such as those in `/etc/os-release`. It handles shell quoting and multiline values without running a shell. The last assignment to a name wins.

## [05]-[LOST_CONNECTION]

`is_connection_lost` tells that the connection broke and the result is unknown. Nothing is repeated by itself. Call `reconnect` first.

- Commands of `run` and `exec` run on without further input, so look at their effect before you repeat them
- Files, package installations and `sysctl::reconcile` can be repeated as they are. The package manager can still run meanwhile

When the host loses power while `place` renames, the first paths can be new and the others old.

`while_locked` holds a file lock while your future runs, over SSH on a connection of its own. When that connection breaks, the lock is free and your future is dropped. A command that ignores `TERM` can then run beside the next holder.

## [06]-[FACTS]

`Host::observe` reads the platform, processors, memory, load, disks, filesystems and network counters. Each fact holds its own failure, so an unreadable source hides nothing else. Network filesystems are left out. A Mac is read as this computer alone.

`cloud_init::wait` waits for the first boot of a server, also through a restart. `CloudInit::Degraded` holds warnings of a boot that ended, and a failed boot is an error.

Feature `opentelemetry` adds `Host::metrics`, with names of the semantic conventions.

## [07]-[MOUNTS]

Call `mounts::Format::install` before locating the device so that the machine has the filesystem tools. Pass the supplier's `BlockDevice` to `mounts::Mount::prepare`. It mounts Ext4 or XFS on a writable whole disk and grows the filesystem to the device's capacity. To format a blank new disk, supply the UUID for that filesystem. On later calls pass the recorded `Mount` to keep its filesystem UUID and path.

Systemd starts the mount at boot using the device links from udev. If formatting succeeded before an interruption, repeat `prepare` with the same UUID to recover the device link and mount. An automount directs directory access to the backing filesystem. `Mount::directory` reads, creates or removes a named child only when the mounted device is the sole device with that UUID. It reports whether it created the directory.

`Mount::disable` stops the boot configuration from starting again. Use `Mount::release` after writers stop to unmount the filesystem and remove its systemd units. Both keep the data on disk.
