use std::io;

use crate::support::endpoint::local_docker;

#[tokio::test]
async fn the_configured_daemon_advertises_and_serves_the_required_engine_api() -> Result<(), Box<dyn core::error::Error>> {
    let docker = local_docker().await?;
    let (version, information) = tokio::try_join!(docker.version(), docker.info())?;
    let parse = |reported: Option<&str>, bound: &str| -> io::Result<(usize, usize)> {
        let text = reported.ok_or_else(|| io::Error::other(format!("Docker omitted its {bound} API version")))?;
        let (major, minor) = text.split_once('.').ok_or_else(|| io::Error::other(format!("Docker gave an invalid {bound} API version: {text}")))?;
        Ok((major.parse().map_err(io::Error::other)?, minor.parse().map_err(io::Error::other)?))
    };
    let minimum = parse(version.min_api_version.as_deref(), "minimum")?;
    let maximum = parse(version.api_version.as_deref(), "maximum")?;
    let required = (1, 57);
    assert!((minimum..=maximum).contains(&required), "Docker advertises API {minimum:?} through {maximum:?}, excluding the documented 1.57 baseline");
    let client = docker.client_version();
    assert_eq!((client.major_version, client.minor_version), required, "the engine selects the documented revision for its native requests");
    let release = version.version.as_deref().filter(|release| !release.is_empty()).ok_or_else(|| io::Error::other("Docker omitted its release"))?;
    assert_eq!(information.server_version.as_deref(), Some(release), "the versioned info endpoint is served by the same daemon");
    assert_eq!((version.os.as_deref(), information.os_type.as_deref()), (Some("linux"), Some("linux")), "the engine endpoint serves Linux workloads");
    Ok(())
}
