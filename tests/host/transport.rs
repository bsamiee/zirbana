use core::assert_matches;
use core::time::Duration;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use bollard::errors::Error;
use bollard::exec::{StartExecOptions, StartExecResults};
use bollard::query_parameters::InspectContainerOptions;
use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::nev;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::time;
use zirbana_docker::{At, DockerError, Guest, LISTED, accessed, carried, observe_guest, reached, steps};

mod answered;
mod unmanaged;

const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

async fn answered(listener: &UnixListener, answer: &[u8]) -> io::Result<(Vec<String>, UnixStream)> {
    let mut lines = BufReader::new(listener.accept().await?.0).lines();
    let head = stream::try_unfold(&mut lines, async |request| Ok::<_, io::Error>(request.next_line().await?.filter(|line| !line.is_empty()).map(|line| (line, request)))).try_collect().await?;
    let mut stream = lines.into_inner().into_inner();
    stream.write_all(answer).await?;
    Ok((head, stream))
}

#[tokio::test]
async fn every_request_names_the_version_and_the_host_over_a_connection_of_its_own() -> Result<(), Error> {
    const EMPTY: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
    let folder = TempDir::new()?;
    let listener = UnixListener::bind(folder.path().join("docker.sock"))?;
    let docker = reached(&folder.path().join("docker.sock")).map_err(io::Error::other)?;
    let answering = async {
        let (first, _open) = answered(&listener, EMPTY).await?;
        let (second, _) = answered(&listener, EMPTY).await?;
        io::Result::Ok([first, second])
    };
    let asking = async {
        docker.ping().await?;
        docker.inspect_container("zirbana-trial-transport", Some(InspectContainerOptions { size: true })).await.map(drop)
    };
    let (heads, asked) = time::timeout(Duration::from_secs(10), async { tokio::join!(answering, asking) }).await.map_err(io::Error::from)?;
    asked?;
    let heads = heads?;
    let lines = heads.iter().map(|head| head.first().map(String::as_str)).collect::<Vec<_>>();
    assert_eq!(
        lines,
        [Some("GET /v1.57/_ping HTTP/1.1"), Some("GET /v1.57/containers/zirbana-trial-transport/json?size=true HTTP/1.1")],
        "each request names API 1.57 in its path, on a second connection while the first stays open"
    );
    heads.iter().for_each(|head| {
        let hosts = head.iter().filter_map(|line| line.split_once(':')).filter(|(name, _)| name.eq_ignore_ascii_case("host")).map(|(_, value)| value.trim()).collect::<Vec<_>>();
        assert_eq!(hosts, ["api.moby.localhost"], "one Host header, Moby's own for a local socket, in {head:?}");
    });
    Ok(())
}

#[tokio::test]
async fn an_upgraded_call_carries_its_stream_through_the_transport() -> Result<(), Error> {
    let folder = TempDir::new()?;
    let listener = UnixListener::bind(folder.path().join("docker.sock"))?;
    let docker = reached(&folder.path().join("docker.sock")).map_err(io::Error::other)?;
    let answer = b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n\x01\x00\x00\x00\x00\x00\x00\x02ok";
    let attaching = async {
        match docker.start_exec("zirbana-trial-exec", Some(StartExecOptions::default())).await? {
            StartExecResults::Attached { mut output, input: _ } => Ok::<_, Error>(output.try_next().await?.map(|frame| frame.into_bytes().to_vec())),
            StartExecResults::Detached => Ok(None),
        }
    };
    let (upgraded, read) = time::timeout(Duration::from_secs(10), async { tokio::join!(answered(&listener, answer), attaching) }).await.map_err(io::Error::from)?;
    let _open = upgraded?;
    assert_eq!(read?, Some(b"ok".to_vec()), "an attached exec's stream, which Docker sends once it upgrades the connection, reaches the engine");
    Ok(())
}

#[tokio::test]
async fn a_socket_with_no_daemon_names_the_command_that_starts_docker() -> io::Result<()> {
    let folder = TempDir::new()?;
    drop(UnixListener::bind(folder.path().join("docker.sock"))?);
    let reached = accessed(folder.path(), &folder.path().join("docker.sock")).await;
    assert_matches!(
        reached,
        Err(DockerError::Stopped { socket }) if socket == folder.path().join("docker.sock"),
        "a socket file no daemon listens on"
    );
    Ok(())
}

fn limactl(folder: &Path) -> Command {
    let mut command = Command::new(folder.join("bin/limactl"));
    command.env("LIMA_HOME", folder.join("lima")).env("PATH", format!("{}:{PATH}", folder.join("bin").display()));
    command
}

fn stood_in(home: &Path, script: &str) -> io::Result<PathBuf> {
    let folder = home.join(".zirbana");
    fs_err::create_dir_all(folder.join("lima/zirbana"))?;
    fs_err::create_dir_all(folder.join("bin"))?;
    fs_err::write(folder.join("bin/limactl"), format!("#!/bin/sh\n{script}\n"))?;
    fs_err::set_permissions(folder.join("bin/limactl"), Permissions::from_mode(0o755))?;
    Ok(folder)
}

#[rstest]
#[case::nothing(&[], &[])]
#[case::lima_s_home_alone(&["lima"], &["lima"])]
#[case::a_guest_s_folder_with_no_limactl(&["lima/zirbana"], &["lima"])]
#[tokio::test]
async fn a_folder_with_no_guest_is_seen_as_never_made_and_left_as_it_was(#[case] made: &[&str], #[case] top: &[&str]) -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let folder = home.path().join(".zirbana");
    fs_err::tokio::create_dir_all(&folder).await?;
    stream::iter(made).then(|name| fs_err::tokio::create_dir_all(folder.join(name))).try_collect::<()>().await?;
    let observation = observe_guest(home.path(), OsStr::new(PATH)).await?;
    let left = stream::try_unfold(fs_err::tokio::read_dir(&folder).await?, async |mut entries| io::Result::Ok(entries.next_entry().await?.map(|entry| (entry.file_name(), entries))))
        .try_collect::<Vec<_>>()
        .await?;
    let guest_s = fs_err::tokio::read_dir(folder.join("lima/zirbana")).await.ok();
    assert_eq!(observation, None, "no guest was made without the engine's `limactl` and the guest's folder");
    assert_eq!(
        (left, guest_s.is_some()),
        (top.iter().map(Into::into).collect::<Vec<_>>(), made.contains(&"lima/zirbana")),
        "`plan` changes nothing, so an observation makes no folder and fetches no program"
    );
    Ok(())
}

#[tokio::test]
async fn a_listing_that_ends_other_than_0_is_refused() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let folder = stood_in(home.path(), "exit 1")?;
    let observation = observe_guest(home.path(), OsStr::new(PATH)).await;
    let line = format!("{:?}", limactl(&folder).args(LISTED));
    assert_matches!(
        observation,
        Err(DockerError::Exited { at: At::Here, command, status: 1, said }) if command == line && said.is_empty(),
        "Lima lists a made guest running or stopped, so another exit is Lima's own failure"
    );
    Ok(())
}

#[rstest]
#[case::a_stop(Guest::Made { running: true, edits: Some(nev![".cpus = 1".to_owned()]) }, 0, &["stop", "zirbana"])]
#[case::a_start_that_reads_none_of_its_file(Guest::Make, 1 << 20, &["start", "--name", "zirbana", "--tty=false", "-"])]
#[tokio::test]
async fn a_refused_step_ends_the_rest(#[case] needed: Guest, #[case] bytes: usize, #[case] words: &[&str]) -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let seen = home.path().join("seen");
    let folder = stood_in(home.path(), &format!("printf '%s\\n' \"$*\" >> '{}'\nexit 3", seen.display()))?;
    let first = steps(&needed).into_iter().next().ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?.join(" ");
    let outcome = carried(&needed, &"#".repeat(bytes), home.path(), OsStr::new(PATH)).await;
    let line = format!("{:?}", limactl(&folder).args(words));
    assert_matches!(
        outcome,
        Err(DockerError::Exited { at: At::Here, command, status: 3, said }) if command == line && said.is_empty(),
        "{needed:?}: the refused step's own exit, its command as std renders it, where Lima closed its input before a file past the pipe's buffer was written"
    );
    assert_eq!(fs_err::tokio::read_to_string(&seen).await?, format!("{first}\n"), "{needed:?}: no step after the refused one");
    Ok(())
}
