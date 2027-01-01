# [MACHINE]

`zirbana-machine` runs commands, writes files, reads facts and installs packages, on this computer or on a Linux host over SSH. One `Machine` value stands for either, together with the rights it is used with.

```rust
use core::error::Error;
use core::time::Duration;

use zirbana_machine::Machine;
use zirbana_machine::facts::Host;
use zirbana_machine::files::Content;

async fn prepare(machine: Machine) -> Result<Host, Box<dyn Error>> {
    machine.ensure_program("curl", "curl", Duration::from_mins(5)).await?;
    machine.root().place([("/etc/motd", Content::file(b"managed\n", 0o644))]).await?;
    Ok(Host::observe(&machine).await?)
}
```

`Machine::LOCAL` is this computer. With the default feature `ssh`, `Machine::from` takes a [`zirbana_ssh::Client`](../ssh/README.md), and `Machine::client` answers it again. `Machine::from` takes any other [way to a host](#07-another_way_to_a_host) too. All of them work as the login. `Machine::root` answers the same machine with the rights of root, and `with_privilege` takes them as a value. Operations that always need root, such as `packages` and `sysctl`, take them by themselves. The package needs nightly Rust and a Tokio runtime. [Machines](../../../docs/design/machines.md#03-host_changes) lists what a deployment of Zirbana changes on a host.

## [01]-[HOST_NEEDS]

| [INDEX] | [FOR]                                | [NEEDS_ON_THE_HOST]                                                     |
| :-----: | :----------------------------------- | :---------------------------------------------------------------------- |
|  [01]   | `Machine::root`                      | Login as `root`, or `sudo` without a password                           |
|  [02]   | Files over SSH or through `sudo`     | `sh`, `id`, `stat`, `dd`, `find`, `cmp`, `base64`, `sha256sum`/`shasum` |
|  [03]   | `install` over SSH or through `sudo` | `curl`, and access to the URL from the host                             |
|  [04]   | `while_locked` over SSH              | `flock` and `timeout`, or `lockf` on a Mac                              |
|  [05]   | `packages`                           | APT, DNF, `apk`, `pacman` or `zypper`, and `flock` for changes          |
|  [06]   | `Software`                           | APT or DNF: Debian, Ubuntu, Fedora, RHEL and what is built on them      |
|  [07]   | `Interface`, `BlockDevice`           | `ip` from iproute2, `lsblk` from util-linux 2.37, `udevadm`             |

`detached`, and what uses it, needs `mktemp`, and `setsid` from util-linux or busybox except on a Mac. Writes need a `dd` that reads whole blocks (`iflag=fullblock`), which macOS has from 12.3. macOS before 15 has `shasum` alone. Tests run on Debian 13 and macOS 27.

## [02]-[HOST_CHANGES]

`Software::remove` and `sysctl::reconcile` without settings undo their part. The rest stays.

- `ensure_program` installs a package when its program is missing. It never updates one
- `ensure_packages` takes native package names and installs the missing ones through the host's package manager
- `Software::install` adds the signed repository of a supplier for its packages, and `Software::remove` takes both away
- Package changes wait for another package manager and for each other, also between programs. Your limit includes this wait and ends with `TimedOut`
- Changes that have begun run to their end without you, as a package manager cut short leaves packages half installed. The next call waits for them
- When a supplier's packages cannot be installed, their repository leaves again
- `sysctl::reconcile` sets kernel settings and keeps them in `/etc/sysctl.d/<owner>.conf`
- When the kernel refuses a setting, all return to their former values and the file to its former state
- Kernel settings you take out leave that file, and keep their value until the host restarts
- `forwarding::reconcile` lets a host forward to the prefixes you name, with the kernel setting of each address family in the file of its owner
- Docker drops what a host forwards when it starts before that setting is on. `forwarding::reconcile` makes it accept, as a restart would
- Without prefixes, the settings leave and Docker drops again, unless another file keeps the family forwarding
- Hosts without Docker's chains keep their policy
- `sysctl::observe` reads the live settings and your file
- `Observation::is_kept` says whether another file in `/etc/sysctl.d` keeps a setting when yours leaves
- Links there are followed, as Debian has one to `/etc/sysctl.conf`
- `sysctl::reconcile` refuses a setting that the file of another owner sets to another value, and names both files
- Numbered files of `/etc/sysctl.d`, as distributions and administrators write them, give way to an owner

### [02.1]-[SUPPLIER_PACKAGES]

`Software` names packages that a supplier distributes itself. The repository follows from the distribution, and is written when a package is missing. Later calls keep it at the address and key you state, so a new release of your program can bring the next key of the supplier.

```rust
use core::time::Duration;

use hex_literal::hex;
use zirbana_filesystem::Download;
use zirbana_machine::facts::Distribution;
use zirbana_machine::packages::{Conflicts, Repository, Software};
use zirbana_machine::{Machine, MachineError};

const TAILSCALE: Software<'static> = Software { name: "tailscale", packages: &["tailscale"], conflicts: Conflicts::Refuse };

const KEY: Download<'static> = Download {
    url: "https://pkgs.tailscale.com/stable/debian/trixie.noarmor.gpg",
    sha256: hex!("3e03dacf222698c60b8e2f990b809ca1b3e104de127767864284e6c228f1fb39"),
};

fn repository(distribution: &Distribution) -> Option<Repository> {
    let uri = format!("https://pkgs.tailscale.com/stable/{}", distribution.id);
    Some(Repository::Apt { uri, suite: distribution.codename.clone()?, components: vec!["main".to_owned()], key: KEY })
}

async fn install(machine: &Machine) -> Result<(), MachineError> { TAILSCALE.install(machine, repository, Duration::from_mins(5)).await }
```

- This computer reads the key and compares its SHA-256. Hosts trust it for this repository alone, and DNF for the metadata too
- Answer `None` for a distribution the supplier has no packages for. That is an error on a host that lacks a package
- Where another APT source of the host lists the same suite, it stays as it is and serves the packages. APT refuses a second key for it
- `Conflicts::Remove` lets the package manager remove packages of the distribution that conflict. By default, it refuses
- Name a package as its manager takes it, such as `docker-ce=5:29.10.2-*`. When a version is part of the name, the manager decides at each call
- RPM keeps a key it has imported

`packages` lists what is installed, with architecture and version, and `Package::is_installed_as` says whether it is the installed package of a name, with or without its architecture. A package that dpkg unpacked and never configured is listed as such, and counts as missing.

`package_version` says before a change which version a package has afterwards: the installed one, or the one its distribution offers. `None` is neither. The package manager refreshes its lists for it. Lists that cannot be refreshed are an error, and `ResourceBusy` while another package manager holds them.

## [03]-[COMMANDS]

`run` returns stdout, stderr and status. `exec` requires status zero, as do `text`, which answers with text, `json`, which decodes it, and `parse`, which reads a value from it with your function. `lines` streams the output by line. `open` returns the running [`Process`](../terminal/README.md#03-run_with_pipes), which takes input, and `hold` does so for a command that stays. `batch` runs independent commands side by side and answers each with its output or its failure.

`records` runs a command that ends each field it prints with NUL, and returns the fields in groups of the size you state. `record` expects one group. `split_records` reads such a reply that you have already, and `decode` reads one in JSON.

```rust
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError};

async fn load(machine: &Machine, rules: &str) -> Result<Vec<u8>, MachineError> {
    let root = machine.root();
    root.open(["nft", "--file", "-"]).await?.success(rules.as_bytes()).await?;
    root.exec(shell(r#"nft --json list ruleset | tee -- "$1""#).args(["/var/lib/example/rules.json"])).await
}
```

`shell` runs a script with `sh`, in the locale `C` and with the folders of administrators behind the `PATH` of the login. Its arguments arrive as `$1` and on.

`connect` opens a stream from the machine to an address it reaches, such as a port that listens on its loopback alone, or to the path of a Unix socket on it. `unreachable` dials a set of addresses at once and returns those that did not answer in time, each with its error. `forward` gives you a local address that leads to such an endpoint, for clients that take no stream. Each caller goes over the present connection, so the address outlives a lost one. `expose` is the other direction: the machine reaches an address of this computer on its own loopback. Both last until you drop the `Forward` with their `address`.

Dropping the future or the `Process` ends the command. This computer kills it with the processes it started. Over SSH they get `TERM`, and a process that ignores it runs on.

`detached` runs a script that must not stop halfway, such as a migration. It goes on to its end when its caller drops it or the connection breaks. Its input ends there, and nobody gets its answer. While the caller stays, it answers like `shell`, after the script has ended.

## [04]-[FILES]

`place` takes the `Content` that each path should have. It prepares everything beside the destinations and then renames, as [`replacement::place`](../filesystem/README.md#02-more_paths) does. A failure before the first rename leaves every path as it was, and so does a list of paths that arrives in part. Folders made for new paths stay.

Paths that already have their content, mode and owner stay as they are. `place` returns the others, so you can restart a service only when one of its files changed. Copied folders always count as changed.

```rust
use zirbana_machine::files::{Content, Source};
use zirbana_machine::{Machine, MachineError};

async fn renew(machine: &Machine, key: Vec<u8>) -> Result<(), MachineError> {
    let content = Content::File { source: Source::Bytes(key.into()), mode: 0o400, owner: Some("mosquitto".parse()?) };
    let root = machine.root();
    let reload = root.exec(["systemctl", "reload", "mosquitto"]);
    root.configure([("/etc/mosquitto/tls.key", content)], reload).await.map(drop)
}
```

`configure` places files and then awaits what takes them up. When that fails, the files return to what they were, with their mode and owner, and you get the reason. After a lost connection they stay as placed, as nobody knows whether they were taken up.

- New files belong to the login, or to root through `Machine::root`. The former owner is not kept
- `Content::file` holds its bytes in memory as a secret, which no debug output shows
- `Source::File` streams a regular file of this computer, and fails when its length changes
- `Content::File` takes an `Owner`, parsed from `user` or `user:group` by name or number. The file has it before it appears at its path
- Users without a group bring their login group. Numbers that no account has count as they are, with group 0
- `install` has the host fetch a program and compares its SHA-256. A file there with that SHA-256 stays and only gets its mode
- `Content::Copy` shares content through hard links where it can, so replace such a file and do not write into it
- Over SSH, a replaced folder is missing for a moment
- When the host or the script dies in that moment, move the folder back from the hidden `.<random>.gone` beside its path

`observe` answers what stands at each path as a `Node`: a file with its owners, mode and content, a folder, a link with its target and what it leads to, or something else. Missing paths have no entry. Ask for the content as `[u8; 32]` to get its SHA-256, as `Vec<u8>` for the bytes, or as `()` to leave it unread. `Node::matches` says whether `place` with the same rights would keep it. Uploads and copies never match, as their source is not read.

`File::is` compares a file with a SHA-256, a mode and an `Owner` such as `git`, `git:git` or `998:998`. Without an owner, it asks for the user whose rights the machine has. `File::owner` holds the names and numbers.

`read` and `contents` follow links and answer with the content alone. `contents` takes the same forms. `read_folders` reads the files and links in folders whose names start with a prefix, each as the `Content` that `place` would bring there again. `remove_empty` removes those of your folders that hold nothing.

All of them but `read` take any number of paths in one round trip. Paths can hold every byte but NUL. A machine with the rights of root reads as the login first, and through `sudo` only what the login may not read. On this computer, the login's own files are read and written without a shell.

`files::assignments` reads UTF-8 assignments such as those in `/etc/os-release`. It handles shell quoting and multiline values without running a shell. The last assignment to a name wins.

## [05]-[LOST_CONNECTION]

`MachineError::kind` answers with an [`ErrorKind`](https://doc.rust-lang.org/std/io/enum.ErrorKind.html) what a caller can do: `TimedOut` may succeed later, `PermissionDenied` needs a right or a login, and `Other` stands for a host that did not do its work. Files answer with the reason of the host, such as `StorageFull` or `ReadOnlyFilesystem`, here and over SSH. A download that the `curl` of the host could not finish is `Other`, as the way to the host is whole. A path that cannot be read is an error, never a missing file.

`is_connection_lost` tells that the connection broke and the result is unknown. Nothing is repeated by itself. `Machine::current` answers the connection that follows a broken one, opened once for all who ask, and `Machine::reconnect` always signs in anew, as a login needs after a change of its groups.

- Commands of `run` and `exec` run on without further input, so look at their effect before you repeat them
- Files, package installations and `sysctl::reconcile` can be repeated as they are. The package manager can still run meanwhile

Once `place` has begun to rename, it goes on to the last path without its caller. When the host loses power or a rename fails meanwhile, the first paths can be new and the others old. After a failed rename, a hidden folder `.<random>.gone` beside a path keeps what the batch had removed there and the folders it had replaced.

`while_locked` holds a file lock while your future runs, over SSH in a session of its own. It answers with the result of your future, or with a `MachineError` when the lock could not be taken or was lost. The file is opened for writing, so that a lock on NFS also holds other hosts back. When the connection breaks, the lock is free and your future is dropped. This holds for a connection that falls silent too: the host gives the lock back a little later than the client gives the connection up, by `keepalive` and `unanswered` of its `ClientConfig`. A holder that comes back gets an error. A command that ignores `TERM` can then run beside the next holder.

On a shared filesystem, nobody may delete, rename or replace a lock file or a folder above it. NFS clients know a file by its old name for a while, so another host could get the same lock beside yours.

`with_shell` keeps one shell on the host while your future runs, and `ShellSession::exec` runs one command after the other in it. It takes the beginning of a command line that ends with the program to run, such as `flock <file>`, `nice` or a `shell` script with `exec "$@"` at its end. So your commands run in whatever that wrapper holds or has opened:

```rust
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError, ShellSession};

async fn append(machine: &Machine, line: &str) -> Result<(), MachineError> {
    const OPEN: &str = r#"exec 9>>/srv/app/journal && flock 9 && exec "$@""#;
    let writing = async |session: ShellSession| {
        let number = session.exec(shell("wc -l </srv/app/journal")).await?;
        let entry = [number.trim_ascii_end(), b" ", line.as_bytes()].concat();
        session.exec(shell(r#"printf '%s\n' "$1" >&9"#).args([String::from_utf8_lossy(&entry).as_ref()])).await.map(drop)
    };
    machine.with_shell(shell(OPEN), writing).await?
}
```

Commands get no input, and print text without NUL bytes. If the shell ends or its connection falls silent, `exec` fails, no later command runs, and the host ends the shell as it does with a lock.

## [06]-[FACTS]

`Host::observe` reads the platform, processors, memory, load, disks, filesystems and network counters. Each fact holds its own failure, so an unreadable source hides nothing else. `Fact<T, E>` does the same for a result of yours, and serializes as its value or as an object with the `error`. Network filesystems are left out. [`zirbana-volumes`](../../storage/volumes/README.md) mounts disks and NFS and keeps directories on them. A Mac is read as this computer alone.

`Platform::observe` and `Distribution::observe` read one of them alone, such as the architecture for a download.

`facts::network::Socket::observe` lists the TCP sockets that listen and those that are connected, each with its program where your login can read it. A socket without a `peer` listens. On Linux the programs need `find` from GNU findutils, and a Mac answers through `lsof`.

`cloud_init::wait` waits for the first boot of a server, also through a restart. It needs cloud-init 22.4 or later where cloud-init is installed. `Machine::current` then answers the connection of the restarted server. `CloudInit::Degraded` holds warnings of a boot that ended, and a failed boot is an error.

Feature `opentelemetry` adds `Host::metrics`, with names of the semantic conventions.

## [07]-[ANOTHER_WAY_TO_A_HOST]

`Connection` is what a `Machine` needs of the way to its host. Implement it for a console, an agent or another protocol, and every operation of this package works over it. Hosts need `sh`. It takes a name for errors (`host`), whether the login is `root`, whether another way leads to the same host, commands as a [`Process`](../terminal/README.md#03-run_with_pipes) (`open`) and a stream to an address (`connect`). The other methods have defaults, for a way that never breaks.

- `open` and `hold` get the command as it runs, with `sudo` in front where the machine has the rights of root, and the line to name in errors
- `hold` is for commands that stay, so that they take no place from short ones. By default, it is `open`
- `current` and `reconnect` answer the connection that follows this one, or `None` when this one goes on
- `keepalive` states how often a holder of a lock gives a sign, and after which silence the host gives the lock back
- `keep_open` gives work in the background what it holds until it is done, so that a connection that is closed on purpose waits for it
- `is_same_host` answers `Machine::is_beside`, by which a copy learns that its source and target are on one host
- Failures implement `ConnectionError`: whether a login or a stream was refused and another attempt can succeed, and their kind
- `ConnectionAborted` is the kind of a failure whose result is unknown
