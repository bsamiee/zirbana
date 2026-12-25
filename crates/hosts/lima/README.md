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

Run it again after a changed configuration or an interruption. It does what is left, or nothing.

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

`Configuration::change` compares the configuration with the machine and changes nothing. Show its answer before you call `apply`, because an edit of a running machine shuts it down with everything in it. `Change::restarts` is true for that case, whatever the setting.

- Processors or memory you leave out return to Lima's default. A disk you leave out keeps its size
- Larger disks grow at the next start. Smaller ones are refused, and the machine starts again as it was
- Another image counts only while the machine has no disk, which repairs a failed download. Later, create another machine
- `Provision` scripts run at every start, so write them to run more than once. Lima reports the machine as started also when a script failed
- Settings that are no field of `Configuration` stay as they are in the machine's `lima.yaml`

`stop` and `restart` act on the machine by name. `remove` deletes it with its disk, also while it runs, and nothing brings the data back.

`apply` takes no lock. When more than one process can change the machine, hold a [lock](../filesystem/README.md#03-locks) from `instance` to the end of `apply`.

## [03]-[INTERRUPTIONS]

Lima waits 10 minutes for a machine to start and 6 for it to stop. Downloads of images have no limit. Drop the future to stop waiting. The machine is a process of its own and goes on with its start or stop.

When an edit is dropped after the stop, the machine stays stopped until the next `apply`. When Lima refuses an edit, the machine that ran is started again and the error returned. If that start fails too, `LimaError::Restart` holds both errors. When the edited machine does not start, it keeps the edit.

| [INDEX] | [OBSERVED]                | [CAUSE]                                        | [NEXT_STEP]                                       |
| :-----: | :------------------------ | :--------------------------------------------- | :------------------------------------------------ |
|  [01]   | `LimaError::Installing`   | Lima's process runs and its machine does not   | Observe again after some seconds                  |
|  [02]   | `LimaError::NotInstalled` | Machine exists and the program of Lima is gone | Call `Lima::install`                              |
|  [03]   | `LimaError::Broken`       | Reasons from Lima, such as a damaged template  | Correct the cause. `remove` also deletes the data |
|  [04]   | `Status::Uninitialized`   | Creation stopped before the machine had a disk | Call `apply`                                      |
|  [05]   | `Change::Start`           | Machine is stopped, or its process has crashed | Call `apply`                                      |
