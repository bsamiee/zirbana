use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::io;
#[cfg(target_os = "macos")]
use std::io::ErrorKind;
use std::path::PathBuf;

use futures::{StreamExt, stream};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::time;
use zirbana_document::{Daemon, Keep, Os, Restart, Scope, Start, decoded};
use zirbana_plan::{EngineHome, Own, Resources, kept, resolved};
#[cfg(target_os = "macos")]
use zirbana_supervisor::{Endpoint, Status, read_status};

mod cleanup;
pub(crate) mod endpoint;
pub(crate) use cleanup::Cleanup;
pub(crate) use endpoint::local_docker;

pub(crate) async fn home() -> io::Result<(TempDir, PathBuf)> {
    let home = TempDir::new_in("/tmp")?;
    let folder = kept(EngineHome::User(home.path()), Own::Folder);
    fs_err::tokio::create_dir_all(&folder).await?;
    Ok((home, folder))
}

pub(crate) fn daemons(system: Os, backend: &str, rows: &Value) -> io::Result<Vec<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>>> {
    let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": backend, "local": { "daemons": rows } });
    let Resources { containers: _, daemons, instances: _ } =
        resolved(&decoded(document.to_string().as_bytes()).map_err(io::Error::other)?, system).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
    Ok(daemons)
}

pub(crate) fn daemon(system: Os, backend: &str, rows: &Value) -> io::Result<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>> {
    let [daemon] = <[_; 1]>::try_from(daemons(system, backend, rows)?).map_err(|daemons| io::Error::other(format!("one daemon resolved, where {} were", daemons.len())))?;
    Ok(daemon)
}

#[cfg(target_os = "macos")]
pub(crate) async fn settled(system: Os, scope: Scope, name: &str, holds: impl Fn(&Status) -> bool) -> io::Result<Status> {
    let tries = stream::repeat(()).enumerate().then(async |(attempt, ())| {
        futures::future::OptionFuture::from((attempt > 0).then(|| time::sleep(Duration::from_secs(1)))).await;
        let last = read_status(Endpoint::Here(system), scope, name).await.map_err(io::Error::other)?.status;
        io::Result::Ok((attempt, last))
    });
    let found = tries.skip_while(|answer| core::future::ready(matches!(answer, Ok((attempt, last)) if *attempt < 10 && !holds(last))));
    let (attempt, last) = pin!(found).select_next_some().await?;
    if attempt < 10 || holds(&last) { Ok(last) } else { Err(io::Error::new(ErrorKind::TimedOut, format!("{name} under {scope:?} reached no awaited status in ten seconds, last {last:?}"))) }
}

#[cfg(target_os = "macos")]
pub(crate) fn awaited<T>(seconds: u16, mut read: impl FnMut() -> io::Result<T>, holds: impl Fn(&T) -> bool) -> io::Result<T> {
    (0..=seconds)
        .find_map(|attempt| {
            (attempt > 0).then(|| std::thread::sleep(Duration::from_secs(1)));
            read().map(|value| holds(&value).then_some(value)).transpose()
        })
        .ok_or(ErrorKind::TimedOut)?
}

pub(crate) fn unique(purpose: &str) -> String {
    use rand::RngExt;
    let suffix = rand::rand_core::UnwrapErr(rand::rngs::SysRng).random::<[u8; 6]>();
    format!("{purpose}-{}", hex::encode(suffix))
}

pub(crate) async fn removed(docker: &bollard::Docker, ids: Vec<String>) -> io::Result<()> {
    use bollard::errors::Error;
    use bollard::query_parameters::WaitContainerOptions;
    use futures::TryStreamExt;

    let awaiting = stream::iter(ids)
        .map(async |id| {
            let options = WaitContainerOptions { condition: "removed".to_owned() };
            match pin!(docker.wait_container(&id, Some(options))).try_next().await {
                Ok(Some(_)) | Err(Error::DockerResponseServerError { status_code: 404, .. }) => Ok(()),
                Err(Error::DockerContainerWaitError { error, code: _ }) if error.is_empty() => Ok(()),
                Ok(None) => Err(io::Error::other(format!("Docker ended the wait without removing {id}"))),
                Err(error) => Err(io::Error::other(error)),
            }
        })
        .buffer_unordered(std::thread::available_parallelism()?.get());
    time::timeout(Duration::from_secs(30), awaiting.try_collect()).await.map_err(io::Error::from)?
}

pub(crate) async fn session(home: &std::path::Path) -> io::Result<tokio::process::Child> {
    use std::process::Stdio;

    use tokio::io::{AsyncBufReadExt, BufReader};
    let folder = kept(EngineHome::User(home), Own::Folder);
    fs_err::tokio::create_dir_all(folder.join("session")).await?;
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_zirbana"))
        .args(["session", "serve", "--due", "2s", "--idle", "5s", "--home"])
        .arg(home)
        .env("HOME", home)
        .env("DOCKER_HOST", endpoint::docker_host()?)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let output = child.stdout.take().ok_or_else(|| io::Error::other("the session process opened no stdout"))?;
    let line = time::timeout(Duration::from_secs(10), BufReader::new(output).lines().next_line()).await??.ok_or_else(|| io::Error::other("the session process closed before serving"))?;
    let answer = zirbana_document::read::<Value>(line.as_bytes()).map_err(io::Error::other)?;
    answer.get("result").is_some().then_some(child).ok_or_else(|| io::Error::other(format!("the session process refused to start: {answer}")))
}
