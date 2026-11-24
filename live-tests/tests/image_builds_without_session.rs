//! Trial of open row [52] of `docs/STANDARD.md` section 08: the Docker driver builds an image from a Dockerfile the engine holds in
//! memory, under `BuildKit` through `/build?version=2`, with `bollard` at its `http` and `pipe` features alone and so with no session.
//!
//! Each case reaches the daemon of the `docker` program's current context and pulls its base by digest first, since `BuildKit` with no
//! session resolves no image from Docker Hub. Every image a case builds is tagged `zirbana-trial-build:<case>` and removed by that name
//! before the case asserts, the cache mount `zirbana-trial-cache` is removed by its description, and the snapshot case serves its
//! repository with `git daemon`, stopped when the case ends.

use core::assert_matches;
use std::collections::HashMap;
use std::io;
use std::process::Stdio;

use bollard::Docker;
use bollard::errors::Error;
use bollard::query_parameters::{BuildImageOptions, CreateImageOptions, PruneBuildOptions, RemoveImageOptions};
use futures::TryStreamExt as _;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;
use zirbana_drivers::docker::built;

const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";

/// The daemon the `docker` program reaches, with the base every case builds on pulled into it.
async fn docker() -> Result<Docker, Error> {
    let host = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().await?.stdout;
    let docker = Docker::connect_with_host(str::from_utf8(&host)?.trim_end())?;
    docker.create_image(Some(CreateImageOptions { from_image: Some(BASE.to_owned()), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>().await?;
    Ok(docker)
}

/// Removes an image a case tagged, where its build made one.
async fn removed(docker: &Docker, tag: &str) -> Result<(), Error> {
    match docker.remove_image(tag, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await {
        Ok(_) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        Err(error) => Err(error),
    }
}

#[tokio::test]
async fn an_in_memory_dockerfile_builds_under_buildkit_with_no_session() -> Result<(), Error> {
    let (docker, tag) = (docker().await?, "zirbana-trial-build:plain");
    let answered =
        built(&docker, BuildImageOptions { t: Some(tag.to_owned()), ..BuildImageOptions::default() }, format!("FROM {BASE}\nRUN printf trial > /proof && test \"$(cat /proof)\" = trial\n")).await;
    let named = docker.inspect_image(tag).await.map(|image| image.id);
    removed(&docker, tag).await?;
    let answered = answered?;
    assert_matches!(answered, Some(_), "the build answers the id of the image it made");
    assert_eq!(answered, named?, "the id the build answers is the id Docker gives the tag it built");
    Ok(())
}

#[tokio::test]
async fn a_cache_mount_keeps_what_an_earlier_build_wrote() -> Result<(), Error> {
    const WRITE: &str = "echo \"$NONCE\" > /cache/seen";
    let (docker, nonce) = (docker().await?, jiff::Timestamp::now().as_nanosecond().to_string());
    let build = |tag: &'static str, step: &'static str| {
        let options = BuildImageOptions { t: Some(tag.to_owned()), buildargs: Some(HashMap::from([("NONCE".to_owned(), nonce.clone())])), ..BuildImageOptions::default() };
        built(&docker, options, format!("FROM {BASE}\nARG NONCE\nRUN --mount=type=cache,id=zirbana-trial-cache,target=/cache {step}\n"))
    };
    let wrote = build("zirbana-trial-build:cache-write", WRITE).await;
    let read = build("zirbana-trial-build:cache-read", "test \"$(cat /cache/seen)\" = \"$NONCE\"").await;
    removed(&docker, "zirbana-trial-build:cache-write").await?;
    removed(&docker, "zirbana-trial-build:cache-read").await?;
    let description = serde_json::to_string(&format!("cached mount /cache from exec /bin/sh -c {WRITE} with id \"/zirbana-trial-cache\""))?;
    let mount = HashMap::from([("type".to_owned(), vec!["exec.cachemount".to_owned()]), ("description".to_owned(), vec![description])]);
    let swept = docker.prune_build(Some(PruneBuildOptions { filters: Some(mount), ..PruneBuildOptions::default() })).await?.caches_deleted.unwrap_or_default();
    assert_matches!(wrote?, Some(_), "the first build writes {nonce} into the cache mount");
    assert_matches!(read?, Some(_), "the second build reads {nonce} from the cache mount the first wrote");
    assert_eq!(swept.len(), 1, "the case removes the one cache mount it made by its description");
    Ok(())
}

#[tokio::test]
async fn a_snapshot_fetched_by_git_builds_with_no_session() -> Result<(), Error> {
    let (docker, root, tag) = (docker().await?, TempDir::new()?, "zirbana-trial-build:snapshot");
    let repository = root.path().join("mono");
    let git = async |arguments: &[&str]| -> Result<String, Error> {
        let output = Command::new("git").arg("-C").arg(&repository).args(arguments).output().await?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_owned())
        } else {
            Err(io::Error::other(format!("git {} ended with {}: {}", arguments.join(" "), output.status, String::from_utf8_lossy(&output.stderr))).into())
        }
    };
    fs_err::tokio::create_dir(&repository).await?;
    fs_err::tokio::write(repository.join("proof.txt"), "zirbana-trial-snapshot\n").await?;
    git(&["init", "--quiet"]).await?;
    git(&["add", "--all"]).await?;
    git(&["-c", "user.name=zirbana-trial", "-c", "user.email=trial@zirbana.invalid", "commit", "--quiet", "--message", "snapshot"]).await?;
    let (tree, commit) = (git(&["rev-parse", "HEAD:"]).await?, git(&["rev-parse", "HEAD"]).await?);
    git(&["update-ref", &format!("refs/zirbana/snapshots/{tree}"), &commit]).await?;
    let port = TcpListener::bind("127.0.0.1:0").await?.local_addr()?.port();
    let mut serving = Command::new("git")
        .args(["daemon", "--verbose", "--export-all", "--reuseaddr", "--listen=127.0.0.1", &format!("--port={port}")])
        .arg(format!("--base-path={}", root.path().display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut said = BufReader::new(serving.stderr.take().ok_or_else(|| io::Error::other("git daemon gave no standard error"))?).lines();
    while !said.next_line().await?.ok_or_else(|| io::Error::other("git daemon ended before it listened"))?.ends_with("Ready to rumble") {}
    let host = cfg_select! {
        target_os = "macos" => "host.lima.internal",
        _ => "127.0.0.1",
    };
    let source = format!("git://{host}:{port}/mono?ref=refs/zirbana/snapshots/{tree}&checksum={commit}");
    let options = BuildImageOptions { t: Some(tag.to_owned()), buildargs: Some(HashMap::from([("SOURCE".to_owned(), source)])), ..BuildImageOptions::default() };
    let dockerfile = format!("FROM scratch AS src\nARG SOURCE\nADD ${{SOURCE}} /\nFROM {BASE}\nCOPY --from=src proof.txt /proof\nRUN test \"$(cat /proof)\" = zirbana-trial-snapshot\n");
    let answered = built(&docker, options, dockerfile).await;
    serving.kill().await?;
    removed(&docker, tag).await?;
    assert_matches!(answered?, Some(_), "the builder fetches tree {tree} at commit {commit} with Git and builds from it");
    Ok(())
}

#[tokio::test]
async fn a_platform_list_is_refused_by_the_build_endpoint() -> Result<(), Error> {
    let docker = docker().await?;
    let refused = built(&docker, BuildImageOptions { platform: "linux/amd64,linux/arm64".to_owned(), ..BuildImageOptions::default() }, format!("FROM {BASE}\n")).await;
    assert_matches!(
        refused,
        Err(Error::DockerResponseServerError { status_code: 400, message }) if message.contains("is an invalid component of \"linux/amd64,linux/arm64\""),
        "Docker refuses two platforms in one build request"
    );
    Ok(())
}
