# [LIMA]

`zirbana-lima` installs a pinned release of Lima on a Mac, and creates, resizes and starts a Linux virtual machine from the configuration you describe.

```rust
use core::num::NonZero;
use core::time::Duration;
use std::ffi::OsStr;
use std::path::Path;

use zirbana_lima::{Configuration, Lima, LimaError};

async fn start(root: &Path) -> Result<(), LimaError> {
    let release = root.join("release");
    Lima::install(&release).await?;
    let lima = Lima::new(release.join(Lima::PROGRAM), root.join("machines"), OsStr::new("/usr/bin:/bin:/usr/sbin:/sbin"))?;
    let configuration = Configuration { base: vec!["template:_images/debian-13".to_owned()], cpus: NonZero::new(2), memory: NonZero::new(2 << 30), ..Configuration::default() };
    let change = lima.change(&configuration, lima.instance("linux", Duration::from_secs(60)).await?.as_ref()).await?;
    lima.apply("linux", &change, |requirement| eprintln!("{}/{} {}", requirement.step, requirement.total, requirement.description)).await
}
```

Run it again after a changed configuration or an interruption. To plan a tool update separately, call `Lima::is_installed(&release)` before `install`. It reads the release receipt and looks for the executable.

While a machine starts, `apply` passes on each `Requirement` its host agent checks, with a state of pending, done or failed.

| [INDEX] | [STATUS]   | [MACHINE]                                                              | [CHANGE]           |
| :-----: | :--------- | :--------------------------------------------------------------------- | :----------------- |
|  [01]   | `Stopped`  | Down, or its host agent is gone. Lima clears what the agent left       | Edit and start     |
|  [02]   | `Running`  | Up, with its boot scripts finished                                     | None, or a restart |
|  [03]   | `Degraded` | Up, but forwarding or file sharing can be unavailable                  | Restart            |
|  [04]   | `Outdated` | Up with older settings, as a restart ended after it wrote the new ones | Restart            |

While the machine starts or stops, `instance` asks again until its limit is over. Then it returns `LimaError::Busy` with the errors Lima lists. `Duration::ZERO` asks once. A malformed status reply returns `LimaError::Listing`. A running guest can still be waiting for an application such as Docker to accept connections.

## [01]-[ON_THE_MAC]

Lima runs the machine with Apple's virtualization framework, without `sudo`. That needs macOS 13. On an Intel Mac, Debian 13 needs macOS 15.5. The package needs nightly Rust and a Tokio runtime.

| [INDEX] | [PATH]                          | [CONTENT]                                                                    |
| :-----: | :------------------------------ | :--------------------------------------------------------------------------- |
|  [01]   | Folder given to `Lima::install` | Lima, checked by SHA-256. Another release replaces the folder with all in it |
|  [02]   | Second argument of `Lima::new`  | Machines with their disks and SSH key, apart from those in `~/.lima`         |
|  [03]   | `~/Library/Caches/lima`         | Downloaded images. `remove` leaves them                                      |

Keep the path of the second folder short. macOS limits the paths of sockets in it. Both discovery and creation refuse paths that exceed this limit.

Without sizes, a machine gets the processors and memory `Lima::defaults` returns for this Mac, and a disk of 100 GiB that takes space as it fills. It sees no folder of the Mac. Ports that its programs open are forwarded to `127.0.0.1` of the Mac, and `forwards` adds sockets.

`base` names templates of the installed release. `template:_images/debian-13` has the Debian images with their digests. `Configuration::docker` describes a Debian machine that runs the Docker release you name:

```rust
let docker = Configuration { cpus: NonZero::new(4), ..Configuration::docker("29.10.2", &installer, "sock/docker.sock") };
```

`installer` is Docker's installation script by URL and SHA-256. The machine downloads and checks it when Docker is missing or has another release. Its socket appears on the Mac at `sock/docker.sock` in the folder of the machine.

## [02]-[CHANGES]

`Lima::change` compares the configuration with the machine and changes nothing. Show its answer before you call `apply`, because `Change::Restart` shuts the machine down with everything in it, whatever the setting.

- Processors or memory you leave out return to Lima's default. A disk you leave out keeps its size. Memory and disk requests round up to a whole MiB
- Larger disks grow at the next start, and smaller ones are refused
- When the machine does not start with new settings, it keeps them. Correct the configuration and apply again
- Another image has no effect on a machine that has its disk. Create another machine for it
- Templates in `base` count with their content, so another release of Lima can propose a restart
- `Provision` scripts run at every start, so write them to run more than once
- Lima does not report a script that failed. `provisioning_log` returns the last lines the scripts printed

`remove` deletes the machine with its disk, also while it runs, and nothing brings the data back.

Neither Lima nor `apply` takes a lock, and concurrent first starts can replace the disk of a machine that has booted. When more than one process manages the machine, hold a [lock](../filesystem/README.md#03-locks) from `instance` to the end of `apply`.

## [03]-[INTERRUPTIONS]

Lima waits 10 minutes for a machine to start and 6 for it to stop. Downloads of images have no limit. Dropping the future ends the `limactl` command. Host agents can continue to start or stop the machine. Restarts can end after the stop. Call `instance`, `change` and `apply` again for the rest.

- If creation left an empty machine directory, `apply` removes it and retries creation
- If creation ended before the image was downloaded, the next start downloads it
- If a nonempty directory lacks `lima.yaml`, `instance` returns the file error. Restore the template before trying again
- A broken machine counts as stopped once its agent has exited or its socket refuses connections
- For persistent `LimaError::Busy`, inspect the agent and its log. `limactl stop --force` interrupts writes and stops the guest without a shutdown
- Call `limactl` yourself through `Lima::command`, which sets the folder of your machines and the search path
- After `LimaError::Decode`, correct the damaged `lima.yaml`. `remove` would also delete the data
