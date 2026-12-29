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
use zirbana_machine::files::Content;

async fn prepare(mut machine: Machine) -> Result<Host, Box<dyn Error>> {
    let within = Duration::from_mins(5);
    machine.ensure_program("curl", "curl", within).await?;
    let changes = Installation::observe(&machine, GROUP).await?.changes(&RELEASE);
    docker::prepare(&mut machine, &changes, &RELEASE, GROUP, Path::new("/var/lib/example/docker"), within).await?;
    machine.place([("/etc/motd", Content::file(b"managed\n", 0o644))], Privilege::Root).await?;
    Ok(Host::observe(&machine).await?)
}
```

`Machine::Local` is this computer. With the default feature `ssh`, `Machine::from` takes a [`zirbana_ssh::Client`](../ssh/README.md). The package needs nightly Rust and a Tokio runtime. [Machines](../../../docs/design/machines.md#03-host_changes) lists what a deployment of Zirbana changes on a host.

## [01]-[HOST_NEEDS]

| [INDEX] | [FOR]                                 | [NEEDS_ON_THE_HOST]                                                     |
| :-----: | :------------------------------------ | :---------------------------------------------------------------------- |
|  [01]   | `Privilege::Root`                     | Login as `root`, or `sudo` without a password                           |
|  [02]   | File reads, writes over SSH or `sudo` | `sh`, `id`, `stat`, `dd`, `find`, `cmp`, `base64`, `sha256sum`/`shasum` |
|  [03]   | `install` over SSH or through `sudo`  | `curl`, and access to the URL from the host                             |
|  [04]   | `while_locked` over SSH               | `flock` from util-linux, or `lockf` on a Mac                            |
|  [05]   | `ensure_program`, `ensure_packages`   | `apt-get`, `dnf`, `apk`, `zypper` or `pacman`                           |
|  [06]   | `docker::prepare`                     | Linux distribution that Docker's install script supports, with systemd  |
|  [07]   | `Interface`, `Route`, `BlockDevice`   | `ip` from iproute2, `lsblk` from util-linux 2.37                        |
|  [08]   | `firewall::reconcile` and `observe`   | Linux with systemd, nftables and `unshare` from util-linux              |
|  [09]   | `maintenance`                         | Debian or Ubuntu with APT, or a Fedora or RHEL-family host with DNF     |
|  [10]   | `mounts`                              | Linux with systemd, util-linux, GNU `find` and coreutils 8.31           |

These writes need a `dd` that reads whole blocks (`iflag=fullblock`), which macOS has from 12.3. macOS before 15 has `shasum` alone. Tests run on Debian 13 and macOS 27.

## [02]-[HOST_CHANGES]

`docker::remove`, `sysctl::reconcile` without settings and `firewall::Change::Remove` undo their part. The rest stays.

- `ensure_program` installs a package when its program is missing. It never updates one
- `ensure_packages` takes native package names and installs the missing ones through the host's package manager
- Package changes wait for another package manager and end after the time you give, waiting included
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

`firewall::reconcile` combines each owner's policies in one nftables table on the host. Give it a stable owner UUID and a `Policy` with the SSH port and operator ranges, public ports and private openings. An `Opening` lets one source reach one address of the host, on a single published port or on all of them. `Opening::between` pairs networks with the addresses in their family. It returns that owner's policies as a `BTreeSet<Policy>`.

- `Change::Open` adds a policy alongside the owner's current ones during a rollout
- `Change::Set` keeps only the new one. Finish a rollout with it
- `Change::Remove` withdraws the owner and returns an empty set. The last owner takes the table and its systemd boot unit along

Live rules keep established traffic and the SSH session that installed them. The boot rules omit the session. Before it installs rules, `reconcile` loads them in a private network namespace, which root must be allowed to create. If the live table then differs from what nftables lists there, reconciliation fails.

`firewall::observe` answers `None` for an owner without a policy. Otherwise it compares the boot rules, the boot unit and the live table with the policies of all owners. The table is `Current` with the exception for the applying session, or without it after a boot. If the owners file is lost while the table, boot rules or unit remain, both operations fail. Restore that file to preserve the other owners' policies.

### [02.2]-[UPDATES]

`maintenance` installs security updates, upgrades installed Docker packages and reboots a host that needs it. It needs systemd, `flock` and GNU `sync` on the host. `Maintenance` holds the state between steps. Store it, as the host can reboot or lose its connection at any point.

```rust
use jiff::Timestamp;
use uuid::Uuid;
use zirbana_machine::maintenance::{Command, Maintenance, System};
use zirbana_machine::{Machine, MachineError};

async fn advance(machine: &Machine, state: Option<Maintenance>, id: Uuid, save: impl AsyncFn(&Maintenance)) -> Result<Command, MachineError> {
    let state = match state {
        Some(state) => state,
        None => Maintenance::new(&System::observe(machine).await?, id),
    };
    let observation = state.observe(machine).await?;
    let (next, command) = state.step(observation, Timestamp::now());
    match &command {
        Command::Start(work) => {
            save(&next).await;
            next.start(machine, *work).await?;
        }
        Command::Restore(_) => {
            next.attempt.reset(machine).await?;
            save(&next).await;
        }
        Command::Wait | Command::Stop(_) | Command::Finish { .. } => save(&next).await,
    }
    Ok(command)
}
```

`step` compares the observation with the state and performs nothing. Call it again until it answers `Finish`.

- `Wait` means that package commands run or a reboot is under way
- `Start` asks for updates or a reboot. Save the next state first. To put it off, keep the former state
- `Restore` asks you to call `attempt.reset` and bring your workloads back. Save the next state afterwards. A `Stop` inside it is the reason to report
- `Stage` says where the host stands. Every `Restore` leaves it `Waiting`, with your workloads running, and every `Start` comes from there
- `Stop` needs a person. The machine ID changed, or a package command awaits a decision
- `Finish` ends the cycle, with your workloads to bring back after a reboot

Reboots are due when the host asks for one, its boot configuration selects another kernel, or its kernel packages changed since the cycle began. A minute after a request that started no shutdown, `step` asks you to restore the host with `Stop::Ignored`, and at the next look for another reboot. A kernel other than the selected one after the reboot is a `Stop`, and the same one at every further step. After a person has repaired the boot loader, call `retry` with the observed `System` before `step`, which then asks for one more reboot.

Systemd runs `attempt.unit()` even after SSH disconnects. At the first start, the host records the commands and the active Docker and containerd services in `/var/lib/zirbana-machine/updates/<unit>/plan`. Before a package command starts, a file with its name beside the plan records the systemd invocation, and afterwards its exit status. A command with status zero never runs again in that attempt. Each attempt keeps its files, the script of its unit among them.

`attempt.progress` reads them together with the unit. `Maintenance` uses it with `attempt.start` and `attempt.reset`. They refuse a host with another machine ID.

- `Failed` names the package command and its exit status, even after the unit is gone, or the systemd result
- `reset` restores the services. The failure stays on record until `start` resumes at the failed command
- `Uncertain` names a command whose exit status is lost. Compare the journal invocation it shows with APT and dpkg logs or DNF history

Answer an uncertain command with `outstanding.resolve(&machine, Resolution::Completed)` when it succeeded, or `Resolution::Retry` when it is safe to run again. Otherwise leave the attempt pending. The host accepts a decision only for that attempt, command and invocation.

On APT, every upgrade begins with `dpkg --configure -a`, which finishes what an interrupted one left. The unit and `reset` start the services that were active when the attempt began, and restart those whose program file was replaced.

`Machine::boot` reads the machine ID and the boot ID, and `Machine::reboot` takes them. It refuses another machine, and does nothing when the host has already rebooted.

## [03]-[COMMANDS]

`run` returns stdout, stderr and status, and `exec` requires status zero. `lines` streams the output by line. `open` returns the running [`Process`](../terminal/README.md#03-run_with_pipes), and `hold` does so for a command that stays. `batch` runs independent commands side by side.

Dropping the future or the `Process` ends the command. This computer kills it with the processes it started. Over SSH they get `TERM`, and a process that ignores it runs on.

## [04]-[FILES]

`place` takes the `Content` that each path should have. It prepares everything beside the destinations and then renames, as [`replacement::place`](../filesystem/README.md#02-more_paths) does. A failure before the first rename changes nothing, and neither does a list of paths that arrives in part.

Paths that already have their content, mode and owner stay as they are. `place` returns the others, so you can restart a service only when one of its files changed. Copied folders always count as changed.

```rust
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::{Content, Source};
use zirbana_machine::{Machine, MachineError};

async fn renew(machine: &Machine, key: Vec<u8>) -> Result<(), MachineError> {
    let content = Content::File { source: Source::Bytes(key.into()), mode: 0o400, owner: Some("mosquitto".parse()?) };
    let changed = machine.place([("/etc/mosquitto/tls.key", content)], Privilege::Root).await?;
    match changed.is_empty() {
        true => Ok(()),
        false => machine.exec(["systemctl", "reload", "mosquitto"], &[], Privilege::Root).await.map(drop),
    }
}
```

- New files belong to the login, or to root with `Privilege::Root`. The former owner is not kept
- `Content::file` holds its bytes in memory as a secret, which no debug output shows
- `Source::File` streams a regular file of this computer, and fails when its length changes
- `Content::File` takes an `Owner`, parsed from `user` or `user:group` by name or number. The file has it before it appears at its path
- Users without a group bring their login group. Numbers that no account has count as they are, with group 0
- `install` has the host fetch a program and compares its SHA-256
- `Content::Copy` shares content through hard links where it can, so replace such a file and do not write into it
- Over SSH, a replaced folder is missing for a moment

`observe` answers what stands at each path as a `Node`: a file with its owners, mode and content, a folder, a link with its target and what it leads to, or something else. Missing paths have no entry. Ask for the content as `[u8; 32]` to get its SHA-256, as `Vec<u8>` for the bytes, or as `()` to leave it unread. `Node::matches` says whether `place` with the same privilege would keep it. Uploads and copies never match, as their source is not read.

`File::owners` holds each way to name the owner, such as `git`, `git:git` and `998:998`, and `None` when it is the login, or root with `Privilege::Root`.

`read`, `read_all` and `digests` follow links and answer with the bytes or the SHA-256 alone. `read_folders` reads the files and links in folders whose names start with a prefix. `remove_empty` removes those of your folders that hold nothing.

All of them take any number of paths in one round trip. Paths can hold every byte but NUL.

`files::assignments` reads UTF-8 assignments such as those in `/etc/os-release`. It handles shell quoting and multiline values without running a shell. The last assignment to a name wins.

## [05]-[LOST_CONNECTION]

`is_connection_lost` tells that the connection broke and the result is unknown. Nothing is repeated by itself. Call `reconnect` first.

- Commands of `run` and `exec` run on without further input, so look at their effect before you repeat them
- Files, package installations and `sysctl::reconcile` can be repeated as they are. The package manager can still run meanwhile

When the host loses power or a rename fails while `place` renames, the first paths can be new and the others old. After a failed rename, a hidden folder `.<random>.gone` beside a path keeps what the batch had removed there.

`while_locked` holds a file lock while your future runs, over SSH on a connection of its own. When that connection breaks, the lock is free and your future is dropped. A command that ignores `TERM` can then run beside the next holder.

## [06]-[FACTS]

`Host::observe` reads the platform, processors, memory, load, disks, filesystems and network counters. Each fact holds its own failure, so an unreadable source hides nothing else. Network filesystems are left out. A Mac is read as this computer alone.

`facts::network::Socket::observe` lists the TCP sockets that listen and those that are connected, each with its program where your login can read it. A socket without a `peer` listens. On Linux the programs need `find` from GNU findutils, and a Mac answers through `lsof`.

`cloud_init::wait` waits for the first boot of a server, also through a restart. It needs cloud-init 22.4 or later where cloud-init is installed. `CloudInit::Degraded` holds warnings of a boot that ended, and a failed boot is an error.

Feature `opentelemetry` adds `Host::metrics`, with names of the semantic conventions.

## [07]-[MOUNTS]

Call `mounts::Format::install` before locating the device so that the machine has the filesystem tools. Pass the supplier's `BlockDevice` to `mounts::Mount::prepare`. It mounts Ext4 or XFS on a writable whole disk and grows the filesystem to the device's capacity. State what you expect on the disk.

- `Expected::Ordered` takes the UUID of a new disk and formats it while it is blank
- `Expected::Recorded` takes the `Mount` of an earlier call, and refuses another filesystem, format or path
- `Expected::Any` takes the filesystem that is there

Systemd starts the mount at boot using the device links from udev. If formatting succeeded before an interruption, repeat `prepare` with the same UUID to recover the device link and mount. An automount directs directory access to the backing filesystem. Unit files at those names with other settings are refused, never replaced.

Use `Mount::directories` to manage child directories on the sole device with the recorded filesystem UUID. Pass a machine, a hidden catalog name and an async closure, which gets the open `Directories`.

```rust
use std::path::{Path, PathBuf};

use zirbana_machine::mounts::{Directories, Mount};
use zirbana_machine::{Machine, MachineError};

async fn open(machine: &Machine, mount: &Mount, project: &String) -> Result<PathBuf, MachineError> {
    mount
        .directories(machine, Path::new(".owners"), async |directories: &Directories<'_, String>| match directories.owners().get("uploads") {
            Some(owner) if owner == project => directories.keep("uploads", project).await,
            _ => directories.create("uploads", project).await,
        })
        .await
}
```

`owners` holds your records by directory name, and `untracked` the visible names without one, including files and symlinks. The catalog stays locked until the closure ends. A record type implements `Serialize` and `DeserializeOwned`, and the error type of the closure `From<MachineError>`.

- `create` makes the directory in the catalog, records its owner and then publishes it. It refuses a name with a record or a visible entry
- `keep` finishes a creation, replaces the record of an existing directory or claims a directory without one
- `path` requires the recorded directory at its published path. The record of an interrupted change stays
- `remove` moves the directory into the catalog before deleting files, so nothing opens what is left. Repeat it after an interruption
- `require_removable` refuses what `remove` would refuse and changes nothing

Give each managed directory one UTF-8 name without a leading dot, slash, newline or NUL. The filesystem must report creation times. The catalog holds one JSON file per directory with its inode and creation time, so a replacement at the same path blocks reuse and removal.

`Mount::disable` stops the boot configuration from starting again. Use `Mount::release` after writers stop to unmount the filesystem and remove its systemd units. Both keep the data on disk.
