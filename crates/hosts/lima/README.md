# [LIMA]

`zirbana-lima` installs a pinned release of Lima on a Mac, and creates, resizes and starts a Linux virtual machine from the configuration you describe.

```rust
use core::num::NonZero;
use std::ffi::OsStr;
use std::path::Path;

use zirbana_lima::configuration::Image;
use zirbana_lima::{Configuration, Lima, LimaError};

async fn start(root: &Path) -> Result<(), LimaError> {
    let release = root.join("release");
    Lima::install(&release).await?;
    let lima = Lima::new(release.join(Lima::PROGRAM), root.join("machines"), OsStr::new("/usr/bin:/bin:/usr/sbin:/sbin"))?;
    let configuration = Configuration { images: Image::debian_13(), cpus: NonZero::new(2), memory: NonZero::new(2 << 30), ..Configuration::default() };
    let change = configuration.change(lima.instance("linux").await?.as_ref());
    lima.apply("linux", &configuration, &change).await
}
```

Run it again after a changed configuration or an interruption. To plan a tool update separately, call `Lima::is_installed(&release)` before `install`. It reads the release receipt and looks for the executable. While the machine starts or stops, or if its host agent changes during discovery, `instance` returns `LimaError::Busy`. A malformed status reply returns `LimaError::Listing`.

When the host agent reports a degraded start, `instance` returns `Status::Degraded`. Forwarding or file sharing can be unavailable. `change` proposes a restart even with unchanged settings. A running guest can still be waiting for an application such as Docker to accept connections.

## [01]-[ON_THE_MAC]

Lima runs the machine with Apple's virtualization framework, without `sudo`. That needs macOS 13. On an Intel Mac, Debian 13 needs macOS 15.5. The package needs nightly Rust and a Tokio runtime.

| [INDEX] | [PATH]                          | [CONTENT]                                                                    |
| :-----: | :------------------------------ | :--------------------------------------------------------------------------- |
|  [01]   | Folder given to `Lima::install` | Lima, checked by SHA-256. Another release replaces the folder with all in it |
|  [02]   | Second argument of `Lima::new`  | Machines with their disks and SSH key, apart from those in `~/.lima`         |
|  [03]   | `~/Library/Caches/lima`         | Downloaded images. `remove` leaves them                                      |

Keep the path of the second folder short. macOS limits the paths of sockets in it. Both discovery and creation refuse paths that exceed this limit.

Without sizes, a machine gets up to 4 processors (`DEFAULT_CPUS`), up to 4 GiB of memory (`DEFAULT_MEMORY`) and a disk of 100 GiB that takes space as it fills. It sees no folder of the Mac. Ports that its programs open are forwarded to `127.0.0.1` of the Mac, and `forwards` adds sockets.

## [02]-[CHANGES]

`Configuration::change` compares the configuration with the machine and changes nothing. Show its answer before you call `apply`, because `Change::Restart` shuts the machine down with everything in it, whatever the setting.

- Processors or memory you leave out return to Lima's default. A disk you leave out keeps its size. Memory and disk requests round up to a whole MiB
- Larger disks grow at the next start, and smaller ones are refused
- When the machine does not start with new settings, it keeps them. Correct the configuration and apply again
- Another image has no effect on a machine that has its disk. Create another machine for it
- `Provision` scripts run at every start, so write them to run more than once. Lima does not report a script that failed

`remove` deletes the machine with its disk, also while it runs, and nothing brings the data back.

Neither Lima nor `apply` takes a lock, and concurrent first starts can replace the disk of a machine that has booted. When more than one process manages the machine, hold a [lock](../filesystem/README.md#03-locks) from `instance` to the end of `apply`.

## [03]-[INTERRUPTIONS]

Lima waits 10 minutes for a machine to start and 6 for it to stop. Downloads of images have no limit. Dropping the future ends the `limactl` command. Host agents can continue to start or stop the machine. Restarts can end after the stop. Call `instance`, `change` and `apply` again for the rest.

- If creation left an empty machine directory, `apply` removes it and retries creation
- If a nonempty directory lacks `lima.yaml`, `instance` returns the file error. Restore the template before trying again
- Retry discovery when a socket accepts connections or a live agent contradicts a stopped or broken listing
- Startup can resume after the agent exits and the socket disappears or refuses connections
- When a process starts after the second recorded on `ha.pid`, discovery treats the PID as reused. A running listing returns `LimaError::Busy`
- If both times fall in the same second, a stopped or broken listing stays busy while the process lives
- For persistent `LimaError::Busy`, inspect the agent and its log. `limactl stop --force` interrupts writes and stops the guest without a shutdown
- Call `limactl` yourself through `Lima::command`, which sets the folder of your machines and the search path
- After `LimaError::Decode`, correct the damaged `lima.yaml`. `remove` would also delete the data
