# [LIMA]

`zirbana-lima` runs Linux virtual machines on macOS and Linux with [Lima 2](https://lima-vm.io). You describe a machine, look at the change that would bring it there, and apply it. The library uses the Lima you have, or installs a pinned release.

```rust
#![feature(default_field_values)]

use core::num::NonZero;
use core::time::Duration;

use zirbana_lima::{Lima, LimaError, Mount, Template};

async fn run() -> Result<(), LimaError> {
    let lima = Lima { program: "limactl".into(), .. };
    let template = Template {
        base: vec!["template:_images/debian-13".to_owned()],
        cpus: NonZero::new(2),
        mounts: vec![Mount { location: "~/src".to_owned(), guest_path: None, writable: true }],
        ..Template::default()
    };
    let plan = lima.plan("linux", Duration::from_secs(60), &template).await?;
    println!("{:?}", plan.change);
    plan.apply(|requirement| eprintln!("{}/{} {}", requirement.step, requirement.total, requirement.description)).await?;
    let kernel = lima.shell("linux", &["uname", "-r"]).output().await?;
    println!("{}", String::from_utf8_lossy(&kernel.stdout));
    lima.stop("linux").await
}
```

`apply` passes on each requirement as Lima starts it and once it is `done` or has `failed`. It returns when Lima reports the machine as ready, which includes its boot scripts and readiness probes. Run the program again after a changed template or an interruption, and it plans what is left. The package needs nightly Rust and a Tokio runtime.

## [01]-[LIMA]

`program` is the absolute path of `limactl`, or its name to find it in the search path. Without more, `Lima` works on the machines in `~/.lima`. `home` selects another folder by its absolute path and `search_path` another `PATH`, for a process that `launchd` or systemd starts.

To bring Lima along, install it into a folder of its own:

```rust
Lima::install(&root.join("release")).await?;
let lima = Lima { program: root.join("release").join(Lima::PROGRAM), home: Some(root.join("machines")), .. };
```

| [INDEX] | [PATH]                          | [CONTENT]                                                                    |
| :-----: | :------------------------------ | :--------------------------------------------------------------------------- |
|  [01]   | Folder given to `Lima::install` | Lima, checked by SHA-256. Another release replaces the folder with all in it |
|  [02]   | Folder in `home`                | Machines with their disks and SSH key                                        |
|  [03]   | Cache folder of the user        | Downloaded images. `remove` leaves them                                      |

Keep the second path short, as sockets of a machine have to fit into the limit of the system. `directory` returns the folder of a machine, also before Lima or the machine exists, and `LimaError::PathTooLong` when Lima could not create it there. `is_installed` tells whether `install` would download anything. `capabilities` returns the version of Lima, its home, its SSH key, its drivers, and the processors and memory a machine gets when you state none.

| [INDEX] | [DRIVER]  | [HOST]                                         | [USE]                                                              |
| :-----: | :-------- | :--------------------------------------------- | :----------------------------------------------------------------- |
|  [01]   | `Vz`      | Mac on macOS 13. Debian 13 on Intel needs 15.5 | Default on macOS. Runs guests of the processor the Mac has         |
|  [02]   | `Krunkit` | Apple silicon on macOS 14, with `krunkit`      | GPU in the guest. Experimental                                     |
|  [03]   | `Qemu`    | Linux or macOS, with QEMU installed            | Default on Linux. Runs guests of any processor, others more slowly |

Guests of another processor need the archive `lima-additional-guestagents` beside your Lima, which `install` leaves out. State the processor as `arch` in `settings`.

## [02]-[TEMPLATES]

`Template` has the fields of [`lima.yaml`](https://lima-vm.io/docs/templates/) a program states most often. `settings` takes any other one under its name there, and wins over a field of the same name. `base` names templates that Lima merges below yours: `template:<name>` for one of the installed release, a URL or an absolute path. `template:_images/debian-13` has the images of Debian with their digests alone, where `template:debian-13` also mounts your home folder.

- Sizes you leave out are those of the base, then those of Lima. Memory and disk round up to a whole MiB
- `_config/base.yaml` in the home of Lima counts as the first base, as Lima adds it to each machine it creates
- Ports the guest opens appear at `127.0.0.1` of the host without a declaration. `port_forwards` adds sockets, and ports at another address
- `Provision` scripts run at every start, so write them to run more than once. `Data` with `overwrite: false` leaves a file that exists
- Lima does not report a script that failed. Read its output with `shell` from `/var/log/cloud-init-output.log`
- `additional_disks` names disks that outlive the machine. `ensure_disk` creates or enlarges one, and `disks` returns its `mount_point` in the guest
- `remove_disk` deletes such a disk with its data. It succeeds when there is none, and fails with `DiskInUse` while a machine has it attached

`Template::docker` describes a machine that runs the Docker release you name, on a Debian or Ubuntu base:

```rust
let docker = Template { cpus: NonZero::new(4), ..Template::docker("template:_images/debian-13", "29.10.2", &installer, "sock/docker.sock") };
```

`installer` is Docker's installation script by URL and SHA-256. The machine downloads and checks it when Docker is missing or has another release. Its socket appears on the host at `sock/docker.sock` in the folder of the machine. A ready machine can still be waiting for Docker to accept connections.

## [03]-[CHANGES]

`plan` compares the template with the machine and changes nothing.

| [INDEX] | [STATUS]   | [MACHINE]                                                      | [CHANGE]                                     |
| :-----: | :--------- | :------------------------------------------------------------- | :------------------------------------------- |
|  [01]   | `Running`  | Up and ready                                                   | `Unchanged`, or `Restart` for other settings |
|  [02]   | `Outdated` | Up, with `lima.yaml` changed after the start                   | `Restart`                                    |
|  [03]   | `Degraded` | Up, but Lima reports `errors` in forwarding or file sharing    | `Restart`                                    |
|  [04]   | `Stopped`  | Down, also when its host agent died with it                    | `Start`                                      |
|  [05]   | `Orphaned` | Up without its host agent. The start ends it and boots it anew | `Start`                                      |

`Restart` shuts the machine down with everything in it. `Start` and `Restart` hold the settings that differ, by their name in `lima.yaml`, and none for a machine that only has to run. `with_restart` turns `Unchanged` into a `Restart`, which runs the `Provision` scripts again.

- Disks without a size keep the one they have. Larger disks grow at the next start, and Lima refuses smaller ones
- Settings that no template names stay as they are, also those a person added to `lima.yaml`
- Images count at creation alone. For another image, remove the machine and create it anew
- Lima cannot change the driver, the processor or the system of a machine. A template that asks for it gets `LimaError::Immutable`
- Templates in `base` count with their content, so another release of Lima can lead to a change
- Keep each text of a template below 64 KiB, as Lima refuses longer lines in `lima.yaml`
- Settings that differ reach Lima as arguments, which have room for about 700 KiB on macOS and 1.5 MiB on Linux

`resume` plans to run a machine as it is configured. `stop` shuts a machine down and kills one that lost its host agent. `remove` takes the `Instance` you looked at and deletes it with its disk, also while it runs. Nothing brings the data back.

## [04]-[CONFLICTS]

Plans and instances hold the state they were made from. When Lima, a person or another program changed the machine since then, `apply` and `remove` touch nothing and return `LimaError::Changed`. Plan again and decide on the new change.

- `instance`, `plan` and `resume` wait up to their limit for a machine that starts or stops, and for `limactl` to answer
- When the limit is over, they return `LimaError::Busy` with what Lima reported last
- For persistent `Busy`, read `ha.stderr.log` in the folder of the machine. `limactl stop --force` ends the guest without a shutdown
- `LimaError::Invalid` has the reasons why Lima cannot read or run a machine, such as a damaged `lima.yaml`. Correct the file to keep the data
- `LimaError::kind` says in the words of `std::io::ErrorKind` what a failure asks of you
- `Busy`, `Changed` and `NotRunning` are `ResourceBusy` and can succeed later
- `instances` asks once and returns each machine or its own error, so a damaged one hides none of the others

Lima takes no lock, so programs that act in the same instant can still meet. When more than one manages a machine, hold a [lock](../filesystem/README.md#03-locks) from `plan` to the end of `apply`.

Lima waits 10 minutes for a machine to start and 6 for it to stop. Downloads of images have no limit. Dropping the future ends `limactl`, while the host agent can continue to start or stop the machine.

## [05]-[OTHER_COMMANDS]

- `shell` returns a command that runs in the guest as your user, without a terminal. Its exit status is the one of the command
- `login` returns address, port, user, key file and known hosts with which an SSH client signs in to a running machine
- `start_command` returns the command with which a supervisor starts a machine at login. It fails for a removed machine and creates none
- `command` runs `limactl` with any arguments, on the same folder and search path
