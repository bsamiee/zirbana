use std::path::Path;

use reqwest::Client;
use zirbana_filesystem::Download;
use zirbana_filesystem::downloads::Artifact;

use crate::errors::LimaError;
use crate::instances::Lima;

// --- [VALUES] --------------------------------------------------------------------------

const RELEASE: Option<Download<'static>> = cfg_select! {
    all(target_os = "macos", target_arch = "aarch64") => Some(Download {
        url: "https://github.com/lima-vm/lima/releases/download/v2.3.1/lima-2.3.1-Darwin-arm64.tar.gz",
        sha256: hex_literal::hex!("79d2b6c357cfd1c4a93ead440d7f545c5b5e159d1c2090c4a2b418cfa4198bc1"),
    }),
    all(target_os = "macos", target_arch = "x86_64") => Some(Download {
        url: "https://github.com/lima-vm/lima/releases/download/v2.3.1/lima-2.3.1-Darwin-x86_64.tar.gz",
        sha256: hex_literal::hex!("56a2c9f6a78267d333ebd48da3e254898dc5dce81eb16757e8908404de909baf"),
    }),
    _ => None,
};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Lima {
    pub const PROGRAM: &str = "bin/limactl";

    pub async fn install(client: &Client, root: &Path) -> Result<(), LimaError> {
        let release = RELEASE.ok_or(LimaError::UnsupportedPlatform)?;
        Ok(release.install(client, Artifact::Archive { root, executable: Path::new(Self::PROGRAM) }).await?)
    }
}
