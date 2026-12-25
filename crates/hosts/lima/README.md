# [LIMA]

`zirbana-lima` installs a pinned Lima release and brings a Linux virtual machine on a Mac to the configuration you describe.

```rust,no_run
use core::num::NonZero;
use std::ffi::OsStr;
use std::path::Path;

use zirbana_lima::configuration::DEBIAN_13;
use zirbana_lima::{Configuration, Lima, LimaError};

async fn start(root: &Path) -> Result<(), LimaError> {
    let release = root.join("release");
    Lima::install(&release).await?;
    let lima = Lima::new(release.join(Lima::PROGRAM), root.join("machines"), OsStr::new("/usr/bin:/bin"))?;
    let configuration = Configuration { images: DEBIAN_13.to_vec(), cpus: NonZero::new(4), ..Configuration::default() };
    let change = configuration.change("linux", lima.instance("linux").await?.as_ref())?;
    lima.apply("linux", &configuration, &change).await
}
```

`Change` states what `apply` does before it runs: create, start, edit and start, restart or nothing. `Change::Edit` and `Change::Restart` list every setting whose value differs from the template Lima keeps for the machine: sizes, parameters, scripts, host names and forwarded sockets. `Change::Restart` stops a running machine.

- CPUs or memory left unstated return to Lima's defaults. Unstated disk sizes stay, because Lima never shrinks a disk
- Changed images apply until Lima has copied one for the machine, so a corrected image repairs a failed download. Later changes need a new machine
- Lima checks changed settings before it stops the machine. If it refuses them, the machine keeps running as it was
- If the changed machine does not start, it keeps the settings and the next change is a start
- Lima runs `Provision` scripts on every boot, so an edited script takes effect at the next start
- Lima reports a machine as started when its scripts have ended, including those that failed

`stop`, `restart` and `remove` act on a machine by name. `Lima::require_socket_room` checks that Lima's own sockets fit the platform's path limit.

Hold a lock of your own from `instance` to the end of `apply` when other processes manage the same machine. Lima has none, and concurrent first starts can replace the disk of a machine that has booted.

## [01]-[INTERRUPTIONS]

Lima waits 10 minutes for a machine to start and sets no limit on an image download. Drop the future to stop waiting. The machine itself boots or stops in a process of its own and continues. `instance` and `change` then return the rest of the work.

| [INDEX] | [OBSERVED]              | [CAUSE]                                                       | [NEXT_STEP]                                   |
| :-----: | :---------------------- | :------------------------------------------------------------ | :-------------------------------------------- |
|  [01]   | `LimaError::Busy`       | Machine boots, runs its scripts, stops or does not answer     | Observe again, or call `remove` if it remains |
|  [02]   | `Status::Outdated`      | Settings changed after the machine started                    | Call `apply`, which restarts it               |
|  [03]   | `Status::Stopped`       | Machine is off, or its process ended without cleaning up      | Call `apply`, which clears the rest           |
|  [04]   | `Status::Uninitialized` | Machine without an image or a disk                            | Call `apply`                                  |
|  [05]   | `LimaError::Decode`     | Damaged template                                              | Call `remove`                                 |
|  [06]   | `LimaError::Command`    | Lima's own reason, such as a refused setting or a full volume | Correct the cause and call `apply`            |
