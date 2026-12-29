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
|  [09]   | `Machine::start_updates`              | Debian or Ubuntu with APT, or a Fedora or RHEL-family host with DNF    |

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

`firewall::reconcile` combines each owner's policy in one nftables table on the host. Give it a stable owner UUID, the SSH port and operator ranges, public ports and private endpoints. It returns that owner's policies as a `BTreeSet<Firewall>`. `Change::Open` adds a policy alongside the owner's current policies during a rollout. When the set includes older policies, finish the rollout with `Change::Set` to keep only the new one. `Change::Remove` withdraws one owner and returns an empty set. It removes the table and its systemd boot unit when the last owner leaves. The live rules keep established traffic and the SSH session that installed them. The boot rules omit the session.

Before installing rules, `firewall::reconcile` uses `unshare --net` from util-linux to load them in a private network namespace. The host must allow root to create that namespace. If the live table differs from those rules after installation, reconciliation fails.

`firewall::observe` reads this owner's policies, the combined boot rules and service, and the live table. The live rules match with the applying SSH session or without it after boot. If the owners file is lost while the table, boot rules or service remain, restore that file before reconciling to preserve the other owners' policies.

`Machine::start_updates` installs security updates and upgrades installed Docker packages. It needs systemd, `flock`, GNU `find`, `cmp` and GNU `sync` on the host.

Call `machine.boot().await?` to read the machine ID (`boot.host`) and current boot ID (`boot.id`). Create a `maintenance::Attempt { host: boot.host, id }` with a fresh UUID for each update. Save the attempt before calling `start_updates` and reuse it across reconnects, reboots and retries. Updates stop if the machine ID changes.

Systemd runs `attempt.unit()` even after SSH disconnects. Before each package command starts, the host records its invocation in `/var/lib/zirbana-machine/updates/<unit>/result`. It writes the outcome before starting the next command. Each attempt keeps its final record so a late dispatch skips completed work.

Call `update_progress(attempt)` to decide what to do next.

- `Absent` means the attempt can start. Wait while it is `Running`
- On `Finished`, call `end_updates(attempt)`. It accepts a collected unit and refuses to stop a running command
- On `Failed` or `Interrupted`, call `reset_updates(attempt)`, correct any failure and resume with `start_updates(attempt)`
- On `Uncertain(command)`, call `reset_updates(attempt)` to restore services. The command's exit status remains unknown

For an uncertain command, compare the journal invocation shown by `command` with APT and dpkg logs or DNF history. When the command succeeded, call `resolve_update(&command, Resolution::Completed)`. When it is safe to run again, use `Resolution::Retry`. Otherwise leave the attempt pending. The host accepts a decision only for that machine, attempt, command and invocation. Read `update_progress` again before continuing.

`Failure::Package` identifies the command and its exit code even after the unit disappears. `Failure::Unit` gives the systemd result. Retries resume at the unfinished command. APT repairs pending dpkg changes before retrying an upgrade. If a repair stops midway, retrying it runs `dpkg --configure -a` even if the pending files are gone.

Update units and `reset_updates` restore the Docker and containerd services active when the attempt began. Recovery stops if the result is unreadable or belongs to another host or attempt.

`maintenance_system` reads the same boot information, installed kernel packages and any pending reboot. Pass `system.boot` to `reboot` when ready. It refuses a different machine ID. If the host already rebooted, the call succeeds without requesting another reboot. Wait for a new boot ID and the return of the workloads.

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

Systemd starts the mount at boot using the device links from udev. If formatting succeeded before an interruption, repeat `prepare` with the same UUID to recover the device link and mount. An automount directs directory access to the backing filesystem.

Use `Mount::directories` to manage child directories on the sole device with the recorded filesystem UUID. Pass a machine, a hidden catalog name such as `Path::new(".owners")` and an async closure. The closure borrows a `BTreeMap<String, T>` of records by directory name and a `BTreeSet<OsString>` of visible names without records, including files and symlinks.

Decide ownership in the closure and return `Ok((result, change))` with one `mounts::DirectoryChange<T>`. The mount stays locked through the decision and the change. The call returns `result` after the change succeeds. Use a record type that implements `Serialize` and `DeserializeOwned` and an error type that implements `From<MachineError>`.

- `Inspect` reads the catalog. A record can survive an interrupted change. Use `Read` to require the recorded directory at its published path
- `Create` records ownership before publishing the directory. Retry with `Create` only if both the record and the visible name are absent
- `Keep` finishes creation when the expected record exists. It can also update a record or claim an existing directory
- `PreviewRemoval` leaves the directory intact. `Remove` moves it before deleting files. Repeat `Remove` after an interruption

Give each managed directory one UTF-8 name without a leading dot, slash, newline or NUL. The filesystem must report creation times. The catalog records each directory's inode and creation time so a replacement at the same path blocks reuse and removal.

`Mount::disable` stops the boot configuration from starting again. Use `Mount::release` after writers stop to unmount the filesystem and remove its systemd units. Both keep the data on disk.
