//! The Docker transport of phase 05: the engine reaches a daemon over a Unix stream through `bollard`'s custom transport, names API 1.53 and
//! `Host: api.moby.localhost` on every request over a connection of its own, carries an upgraded call's stream, reports an older daemon's
//! refusal with the command that installs the release it pins from the script it pins (decisions 200, 202, 203, 395, and 396), names the
//! reference whose registry Docker cannot reach (decision 402), and bounds its wait for the head of an answer, so a daemon that never answers
//! ends the call at the limit and a wait on an exit, whose head Docker sends at once, outlasts it (decision 397).
//!
//! Its cases against a socket of their own that answers as a daemon would sit in `here.rs`, and the socket by system and an older daemon's
//! refusal told apart are the planner's, tested in `tests/src/access.rs`.
//!
//! Docker of this computer is the daemon of the `docker` program's current context, a Lima guest's on a Mac. The older daemon is
//! `docker:28.0.4-dind`, Docker 28.0.4 at API 1.48, the release GitHub's `ubuntu-24.04` runner holds, run on that daemon as the container
//! `zirbana-trial-outdated` through `support::inner`. The wait runs `busybox` for 6 seconds as `zirbana-trial-wait` under a limit of 2, and
//! removes it before it asserts.

use core::assert_matches;
use core::time::Duration;
use std::io;

use bollard::errors::Error;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, RemoveContainerOptions, WaitContainerOptions};
use futures::TryStreamExt as _;
use tokio::time::Instant;
use zirbana_drivers::docker::{DriverError, digest, reached};
use zirbana_planner::access::{RELEASE, SCRIPT, SCRIPT_SHA256};

use crate::support::{inner, socket};

#[tokio::test]
async fn a_registry_docker_cannot_reach_fails_naming_the_reference() -> Result<(), Error> {
    // A registry under `.invalid`, a name no resolver answers (RFC 6761), so Docker asks no host of anyone's.
    const IMAGE: &str = "zirbana-trial.invalid/busybox:1.37.0";
    let asked = digest(&reached(&socket().await?)?, IMAGE).await;
    // Docker 29.5.2 answers status 500 with the resolver's words, which name the address of this computer's resolver.
    assert_matches!(
        &asked,
        Err(DriverError::Registry { image, source: Error::DockerResponseServerError { status_code: 500, message: _ } }) if image == IMAGE,
        "decision 402: the driver's error names the reference whose registry `plan` cannot reach"
    );
    Ok(())
}

#[tokio::test]
async fn an_older_daemon_refuses_the_version_and_the_refusal_names_the_install_command() -> Result<(), Error> {
    let docker = reached(&socket().await?)?;
    let answered = inner(&docker, "zirbana-trial-outdated", "docker:28.0.4-dind", &[], async |older| older.version().await.map(|version| version.version).map_err(DriverError::from)).await?;
    let refusal = answered.err().ok_or_else(|| io::Error::other("Docker 28.0.4 answered a request at API 1.53"))?;
    let command = format!("curl -fsSL {SCRIPT} -o install.sh && echo '{SCRIPT_SHA256}  install.sh' | sha256sum -c && sudo sh install.sh --version {RELEASE}");
    assert_eq!(
        refusal.to_string(),
        format!("client version 1.53 is too new. Maximum supported API version is 1.48, and `{command}` installs Docker {RELEASE}, the release the engine pins"),
        "decisions 200 and 203: Docker 28.0.4's own refusal of API 1.53, then the pinned script, its hash, and the release the engine pins"
    );
    assert_matches!(refusal, DriverError::Outdated { message: _ }, "the refusal is the variant a Mac's guest replacement reads");
    Ok(())
}

#[tokio::test]
async fn a_wait_on_an_exit_outlasts_the_limit() -> Result<(), Error> {
    const NAME: &str = "zirbana-trial-wait";
    // An image pinned by digest, for a container that runs a few seconds.
    const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
    let docker = reached(&socket().await?)?.with_timeout(Duration::from_secs(2));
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
    assert_eq!(codes, [0], "decision 397: a wait on a container's exit answers its code under a limit of 2 seconds");
    assert!(waited > Duration::from_secs(4), "the wait lasted past the limit, {waited:?}, since the limit bounds the head of an answer and Docker sends that at once");
    Ok(())
}
