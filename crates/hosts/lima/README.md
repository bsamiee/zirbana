# [LIMA]

`zirbana-lima` installs a pinned release of Lima on a Mac, and creates, resizes and starts a Linux virtual machine from the configuration you describe.

```rust
use core::num::NonZero;
use std::ffi::OsStr;
use std::path::Path;

use zirbana_lima::configuration::DEBIAN_13;
use zirbana_lima::{Configuration, Lima, LimaError};

async fn start(root: &Path) -> Result<(), LimaError> {
    let release = root.join("release");
    Lima::install(&release).await?;
    let lima = Lima::new(release.join(Lima::PROGRAM), root.join("machines"), OsStr::new("/usr/bin:/bin:/usr/sbin:/sbin"))?;
    lima.require_socket_room("linux")?;
    let configuration = Configuration { images: DEBIAN_13.to_vec(), cpus: NonZero::new(2), memory: NonZero::new(2 << 30), ..Configuration::default() };
    let change = configuration.change("linux", lima.instance("linux").await?.as_ref())?;
    lima.apply("linux", &configuration, &change).await
}
```

Run it again after a changed configuration or an interruption. It does what is left, or nothing. While the machine starts or stops, it returns `LimaError::Busy`.

## [01]-[ON_THE_MAC]

Lima runs the machine with Apple's virtualization framework, without `sudo`. That needs macOS 13. On an Intel Mac, Debian 13 needs macOS 15.5. On Linux, `Lima::install` returns `LimaError::UnsupportedPlatform`. The package needs nightly Rust and a Tokio runtime.

| [INDEX] | [PATH]                          | [CONTENT]                                                                    |
| :-----: | :------------------------------ | :--------------------------------------------------------------------------- |
|  [01]   | Folder given to `Lima::install` | Lima, checked by SHA-256. Another release replaces the folder with all in it |
|  [02]   | Second argument of `Lima::new`  | Machines with their disks and SSH key, apart from those in `~/.lima`         |
|  [03]   | `~/Library/Caches/lima`         | Downloaded images. `remove` leaves them                                      |

Lima connects through sockets below the second folder, and macOS limits the length of their path. `require_socket_room` refuses a folder that is too deep before anything is created.

Without sizes, a machine gets up to 4 processors, up to 4 GiB of memory and a disk of 100 GiB that takes space as it fills. It sees no folder of the Mac. Ports that its programs open are forwarded to `127.0.0.1` of the Mac, and `forwards` adds sockets.

## [02]-[CHANGES]

`Configuration::change` compares the configuration with the machine and changes nothing. Show its answer before you call `apply`, because `Change::Restart` shuts the machine down with everything in it, whatever the setting. It also stands for a `lima.yaml` that was written after the machine started, by hand or by an interrupted `apply`.

- Processors or memory you leave out return to Lima's default. A disk you leave out keeps its size
- Lima checks the settings before it stops the machine. When it refuses them, the machine runs on as it was
- When the machine does not start with new settings, it keeps them. Correct the configuration and apply again
- Larger disks grow at the next start, and smaller ones are refused
- Another image counts only until the first one is copied, which repairs a failed download. Later, create another machine
- `Provision` scripts run at every start, so write them to run more than once. Lima reports the machine as started also when a script failed
- Settings that are no field of `Configuration` stay as they are in the machine's `lima.yaml`

`stop` and `restart` act on the machine by name. `remove` deletes it with its disk, also while it runs, and nothing brings the data back.

Neither Lima nor `apply` takes a lock, and concurrent first starts can replace the disk of a machine that has booted. When more than one process manages the machine, hold a [lock](../filesystem/README.md#03-locks) from `instance` to the end of `apply`.

## [03]-[INTERRUPTIONS]

Lima waits 10 minutes for a machine to start and 6 for it to stop. Downloads of images have no limit. Drop the future to stop waiting. The machine is a process of its own and goes on with its start or stop, and a restart can end after the stop. Call `instance`, `change` and `apply` again for the rest.

| [INDEX] | [OBSERVED]                | [CAUSE]                                          | [NEXT_STEP]                                       |
| :-----: | :------------------------ | :----------------------------------------------- | :------------------------------------------------ |
|  [01]   | `LimaError::Busy`         | Machine starts, stops or does not answer         | Observe again. `limactl stop --force` if it hangs |
|  [02]   | `LimaError::Command`      | Reason from Lima, such as a refused setting      | Correct the cause and call `apply`                |
|  [03]   | `LimaError::Decode`       | Damaged `lima.yaml`                              | Correct the file. `remove` also deletes the data  |
|  [04]   | `LimaError::NotInstalled` | Program of Lima is gone                          | Call `Lima::install`                              |
|  [05]   | `Status::Outdated`        | Settings changed after the start                 | Call `apply`, which restarts the machine          |
|  [06]   | `Status::Stopped`         | Machine is off, or its process was killed        | Call `apply`                                      |
|  [07]   | `Status::Uninitialized`   | Creation stopped before the machine had an image | Call `apply`                                      |
