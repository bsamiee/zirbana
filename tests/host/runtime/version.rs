use std::io;

use bollard::API_DEFAULT_VERSION;

use crate::support::local_docker;

#[tokio::test]
async fn the_configured_daemon_answers_the_engines_api_version() -> Result<(), Box<dyn core::error::Error>> {
    let docker = local_docker().await?;
    let version = docker.version().await?;
    let advertised = version.api_version.ok_or_else(|| io::Error::other("the daemon omitted its API version"))?;
    let (major, minor) = advertised.split_once('.').ok_or_else(|| io::Error::other(format!("invalid Docker API version {advertised}")))?;
    let actual = (major.parse()?, minor.parse()?);
    let required = (API_DEFAULT_VERSION.major_version, API_DEFAULT_VERSION.minor_version);
    assert!(actual >= required, "the selected daemon supports API {actual:?} but Zirbana requested {required:?}");
    Ok(())
}
