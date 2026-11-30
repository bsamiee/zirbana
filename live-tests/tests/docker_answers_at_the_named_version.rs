use core::assert_matches;
use std::error::Report;
use std::io;

use bollard::errors::Error;
use zirbana_drivers::DriverError;
use zirbana_drivers::docker::reached;
use zirbana_planner::docker::access::{RELEASE, SCRIPT, SCRIPT_SHA256};

use crate::support::endpoint::guested;
use crate::support::inner;

#[tokio::test]
async fn an_older_daemon_refuses_the_version_and_the_refusal_names_the_install_command() -> Result<(), Error> {
    let docker = reached(&guested().await?).map_err(io::Error::other)?;
    let answered = inner(&docker, "zirbana-trial-outdated", "docker:28.0.4-dind", &[], async |older| older.version().await.map(|version| version.version).map_err(DriverError::from)).await?;
    let refusal = answered.err().ok_or_else(|| io::Error::other("Docker 28.0.4 answered a request at API 1.53"))?;
    let hash = hex::encode(SCRIPT_SHA256);
    let command = format!("curl -fsSL {SCRIPT} -o install.sh && echo '{hash}  install.sh' | sha256sum -c && sudo sh install.sh --version {RELEASE}");
    assert_eq!(
        Report::new(&refusal).to_string(),
        format!(
            "Docker answers an older API than this engine speaks, and `{command}` installs Docker {RELEASE}, the release the engine pins: \
             Docker responded with status code 400: client version 1.53 is too new. Maximum supported API version is 1.48"
        ),
        "the pinned script, its hash, and the release the engine pins, then Docker 28.0.4's own refusal of API 1.53"
    );
    assert_matches!(refusal, DriverError::Outdated { source: _ }, "the refusal is the variant a Mac's guest replacement reads");
    Ok(())
}
