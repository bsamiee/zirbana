use std::path::Path;

use reqwest::Client;
use zirbana_filesystem::Download;
use zirbana_filesystem::downloads::Artifact;

use crate::errors::LimaError;
use crate::instances::Lima;

// --- [VALUES] --------------------------------------------------------------------------

const RELEASE: Option<Download<'static>> = cfg_select! {
    all(target_os = "macos", target_arch = "aarch64") => Some(Download {
        url: "https://github.com/lima-vm/lima/releases/download/v2.3.2/lima-2.3.2-Darwin-arm64.tar.gz",
        sha256: hex_literal::hex!("40fcf4757d218735382c25ac69b82eb6cff87e85f55eb476352372080d92cf51"),
    }),
    all(target_os = "macos", target_arch = "x86_64") => Some(Download {
        url: "https://github.com/lima-vm/lima/releases/download/v2.3.2/lima-2.3.2-Darwin-x86_64.tar.gz",
        sha256: hex_literal::hex!("ee8fdd7001c04ae27056b212cef451a5453fa9533858a2d74773dc8a179f9f6f"),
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
