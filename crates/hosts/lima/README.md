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

`Change` states what `apply` does before it runs: create, start, edit or nothing. An edit lists every setting whose value differs from the template Lima keeps for the machine: sizes, parameters, scripts, host names and forwarded sockets. An image change applies to new machines alone. `Change::restarts` tells whether the edit stops a running machine. If Lima refuses the edit, the machine starts again as it was.

Lima runs `Provision` scripts on every boot, so an edited script takes effect at the next start. A size left unstated keeps the value the machine has.

`stop`, `restart` and `remove` act on a machine by name. A machine that Lima calls broken is reported with Lima's reasons. `Lima::require_socket_room` checks that Lima's own sockets fit the platform's path limit.
