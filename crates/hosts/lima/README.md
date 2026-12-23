# Linux virtual machines on a Mac

`zirbana-lima` installs a pinned Lima release and creates, edits and starts the virtual machine a configuration describes.

```rust,no_run
use std::ffi::OsStr;
use std::path::Path;

use zirbana_lima::configuration::DEBIAN_13;
use zirbana_lima::{Configuration, Lima, LimaError, installation};

async fn start(root: &Path) -> Result<(), LimaError> {
    installation::install(&reqwest::Client::new(), root).await?;
    let lima = Lima::new(root.join(installation::PROGRAM), root.join("machines"), OsStr::new("/usr/bin:/bin"))?;
    let configuration = Configuration { images: DEBIAN_13.to_vec(), ..Configuration::default() };
    let change = configuration.change("linux", lima.instance("linux").await?.as_ref())?;
    lima.apply("linux", &configuration, &change).await
}
```

`Change` states what `apply` does before it runs: create, start, edit or nothing. An edit stops a running machine, and `Change::restarts` tells a caller so. A machine whose edit fails is started again.

`Provision` adds files and scripts to the first boot, and `SocketForward` gives the Mac a Unix socket of the machine. `Lima::require_socket_room` checks that Lima's own sockets fit the platform's path limit.
