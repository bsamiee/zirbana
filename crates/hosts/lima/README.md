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
    Lima::install(&reqwest::Client::new(), &release).await?;
    let lima = Lima::new(release.join(Lima::PROGRAM), root.join("machines"), OsStr::new("/usr/bin:/bin"))?;
    let configuration = Configuration { images: DEBIAN_13.to_vec(), cpus: NonZero::new(4), ..Configuration::default() };
    let change = configuration.change("linux", lima.instance("linux").await?.as_ref())?;
    lima.apply("linux", &configuration, &change).await
}
```

`Change` states what `apply` does before it runs: create, start, edit or nothing. An edit lists every setting whose value differs from the template Lima keeps for the machine: sizes, parameters, scripts, host names and forwarded sockets. `Change::restarts` tells whether the edit stops a running machine.

- CPUs or memory left unstated return to Lima's defaults. Unstated disk sizes stay, because Lima never shrinks a disk
- Changed images apply until the machine has its disk, so a corrected image repairs a failed download. Later changes need a new machine
- If Lima refuses the edit of a running machine, the machine starts again as it was
- If the edited machine does not start, it keeps the edit and the next change is a start
- Lima runs `Provision` scripts on every boot, so an edited script takes effect at the next start
- Lima reports a machine as started when its scripts have ended, including those that failed

`stop`, `restart` and `remove` act on a machine by name. `Lima::require_socket_room` checks that Lima's own sockets fit the platform's path limit.

## [01]-[INTERRUPTIONS]

Lima waits 10 minutes for a machine to start and sets no limit on an image download. Drop the future to stop waiting. The machine itself boots or stops in a process of its own and continues. An edit dropped after the machine stopped leaves it stopped, and `change` then returns the rest of the work.

| [INDEX] | [OBSERVED]               | [CAUSE]                                       | [NEXT_STEP]                         |
| :-----: | :----------------------- | :-------------------------------------------- | :---------------------------------- |
|  [01]   | `LimaError::Installing`  | Lima's process runs and its machine does not  | Observe again after some seconds    |
|  [02]   | `LimaError::Broken`      | Reasons from Lima, such as a damaged template | Correct the cause or call `remove`  |
|  [03]   | `Change::Start`, an edit | Lima's process ended without its machine      | Call `apply`, which clears the rest |
|  [04]   | `Status::Uninitialized`  | Machine with a template and without a disk    | Call `apply`                        |
