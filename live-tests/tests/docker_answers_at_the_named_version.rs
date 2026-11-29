use core::assert_matches;
use core::time::Duration;
use std::error::Report;
use std::io;

use bollard::errors::Error;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, RemoveContainerOptions, WaitContainerOptions};
use futures::TryStreamExt as _;
use tokio::time::Instant;
use zirbana_drivers::DriverError;
use zirbana_drivers::docker::reached;
use zirbana_planner::docker::access::{RELEASE, SCRIPT, SCRIPT_SHA256};

use crate::support::{inner, socket};

#[tokio::test]
async fn an_older_daemon_refuses_the_version_and_the_refusal_names_the_install_command() -> Result<(), Error> {
    let docker = reached(&socket().await?).map_err(io::Error::other)?;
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

#[tokio::test]
async fn a_wait_on_an_exit_outlasts_the_limit() -> Result<(), Error> {
    const NAME: &str = "zirbana-trial-wait";
    const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
    let docker = reached(&socket().await?).map_err(io::Error::other)?.with_timeout(Duration::from_secs(2));
    docker.create_image(Some(CreateImageOptions { from_image: Some(BASE.to_owned()), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>().await?;
    let body = ContainerCreateBody { image: Some(BASE.to_owned()), cmd: Some(vec!["sleep".to_owned(), "6".to_owned()]), ..ContainerCreateBody::default() };
    docker.create_container(Some(CreateContainerOptions { name: Some(NAME.to_owned()), ..CreateContainerOptions::default() }), body).await?;
    let waited = async {
        docker.start_container(NAME, None).await?;
        let began = Instant::now();
        let exits = docker.wait_container(NAME, Some(WaitContainerOptions { condition: "not-running".to_owned() })).try_collect::<Vec<_>>().await?;
        Ok::<_, Error>((exits.into_iter().map(|exit| exit.status_code).collect::<Vec<_>>(), began.elapsed()))
    }
    .await;
    let removed = docker.remove_container(NAME, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await;
    let (codes, waited) = waited?;
    removed?;
    assert_eq!(codes, [0], "a wait on a container's exit answers its code under a limit of 2 seconds");
    assert!(waited > Duration::from_secs(4), "the wait lasted past the limit, {waited:?}, since the limit bounds the head of an answer and Docker sends that at once");
    Ok(())
}
