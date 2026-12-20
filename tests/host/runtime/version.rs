use std::io;

use crate::support::endpoint::local_docker;

#[tokio::test]
async fn the_configured_daemon_advertises_and_serves_the_required_engine_api() -> Result<(), Box<dyn core::error::Error>> {
    let docker = local_docker().await?;
    let version = docker.version().await?;
    let parse = |reported: Option<&str>, bound: &str| -> io::Result<(u16, u16)> {
        let text = reported.ok_or_else(|| io::Error::other(format!("Docker omitted its {bound} API version")))?;
        let (major, minor) = text.split_once('.').ok_or_else(|| io::Error::other(format!("Docker gave an invalid {bound} API version: {text}")))?;
        Ok((major.parse().map_err(io::Error::other)?, minor.parse().map_err(io::Error::other)?))
    };
    let minimum = parse(version.min_api_version.as_deref(), "minimum")?;
    let maximum = parse(version.api_version.as_deref(), "maximum")?;
    assert!((minimum..=maximum).contains(&(1, 57)), "Docker advertises API {minimum:?} through {maximum:?}, excluding the documented 1.57 baseline");
    let information = docker.info().await?;
    assert_eq!(information.server_version, version.version, "the versioned info endpoint is served by the same daemon");
    Ok(())
}
