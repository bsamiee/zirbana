use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE};
use bollard::auth::DockerCredentials;
use bollard::errors::Error;
use bollard::exec::StartExecResults;
use bollard::query_parameters::{CreateImageOptions, InspectContainerOptions};
use futures::TryStreamExt as _;
use nonempty_collections::nev;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::time;
use zirbana_document::Docker;
use zirbana_drivers::docker::access::accessed;
use zirbana_drivers::docker::guest::{carried, observed};
use zirbana_drivers::docker::reached;
use zirbana_drivers::{At, DriverError, locked};
use zirbana_planner::docker::guest::{Guest, LISTED, file, steps};
use zirbana_planner::folder::{Home, Own, kept};
use zirbana_types::Size;

mod answered;
mod unmanaged;

const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

async fn answered(listener: &UnixListener, answer: &[u8]) -> io::Result<(Vec<String>, UnixStream)> {
    let mut lines = BufReader::new(listener.accept().await?.0).lines();
    let mut head = Vec::new();
    while let Some(line) = lines.next_line().await?.filter(|line| !line.is_empty()) {
        head.push(line);
    }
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
        [Some("GET /v1.53/_ping HTTP/1.1"), Some("GET /v1.53/containers/zirbana-trial-transport/json?size=true HTTP/1.1")],
        "each request names API 1.53 in its path, on a second connection while the first stays open"
    );
    for head in &heads {
        let hosts = head.iter().filter_map(|line| line.split_once(':')).filter(|(name, _)| name.eq_ignore_ascii_case("host")).map(|(_, value)| value.trim()).collect::<Vec<_>>();
        assert_eq!(hosts, ["api.moby.localhost"], "one Host header, Moby's own for a local socket, in {head:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_pulls_credential_reaches_docker_in_the_url_safe_base64_docker_decodes() -> Result<(), Error> {
    const EMPTY: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 0\r\n\r\n";
    let folder = TempDir::new()?;
    let listener = UnixListener::bind(folder.path().join("docker.sock"))?;
    let docker = reached(&folder.path().join("docker.sock")).map_err(io::Error::other)?;
    let credentials = DockerCredentials { username: Some("zirbana".to_owned()), password: Some("???>>>~~~".to_owned()), ..DockerCredentials::default() };
    let written = serde_json::to_string(&credentials)?;
    assert_ne!(BASE64_URL_SAFE.encode(&written), BASE64_STANDARD.encode(&written), "a credential whose standard base64 holds `+` or `/`, which Docker's URL-safe decoder refuses");
    let options = CreateImageOptions { from_image: Some("busybox:1.37.0".to_owned()), ..CreateImageOptions::default() };
    let pulling = docker.create_image(Some(options), None, Some(credentials)).try_collect::<Vec<_>>();
    let (head, pulled) = time::timeout(Duration::from_secs(10), async { tokio::join!(answered(&listener, EMPTY), pulling) }).await.map_err(io::Error::from)?;
    pulled?;
    let (head, _open) = head?;
    let sent = head.iter().filter_map(|line| line.split_once(':')).filter(|(name, _)| name.eq_ignore_ascii_case("x-registry-auth")).map(|(_, value)| value.trim()).collect::<Vec<_>>();
    assert_eq!(sent, [BASE64_URL_SAFE.encode(&written)], "one `X-Registry-Auth`, the credential's JSON in padded URL-safe base64");
    Ok(())
}

#[tokio::test]
async fn an_upgraded_call_carries_its_stream_through_the_transport() -> Result<(), Error> {
    let folder = TempDir::new()?;
    let listener = UnixListener::bind(folder.path().join("docker.sock"))?;
    let docker = reached(&folder.path().join("docker.sock")).map_err(io::Error::other)?;
    let answer = b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n\x01\x00\x00\x00\x00\x00\x00\x02ok";
    let attaching = async {
        match docker.start_exec("zirbana-trial-exec", None).await? {
            StartExecResults::Attached { mut output, input: _ } => Ok::<_, Error>(output.try_next().await?.map(|frame| frame.into_bytes().to_vec())),
            StartExecResults::Detached => Ok(None),
        }
    };
    let (upgraded, read) = time::timeout(Duration::from_secs(10), async { tokio::join!(answered(&listener, answer), attaching) }).await.map_err(io::Error::from)?;
    let _open = upgraded?;
    assert_eq!(read?, Some(b"ok".to_vec()), "an attached exec's stream, which Docker sends once it upgrades the connection, reaches the engine");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_daemon_that_never_answers_ends_at_the_limit() -> Result<(), Error> {
    let folder = TempDir::new()?;
    let listener = UnixListener::bind(folder.path().join("silent.sock"))?;
    let docker = reached(&folder.path().join("silent.sock")).map_err(io::Error::other)?.with_timeout(Duration::from_secs(2));
    let silent = async {
        let held = listener.accept().await?;
        time::sleep(Duration::from_secs(10)).await;
        io::Result::Ok(held)
    };
    let asked = time::timeout(Duration::from_secs(8), async {
        tokio::select! {
            answered = docker.version() => answered,
            held = silent => Err(held.map_or_else(Error::from, |_| io::Error::other("the silent socket ended first").into())),
        }
    });
    let answered = asked.await.map_err(io::Error::from)?;
    assert_matches!(answered, Err(Error::RequestTimeoutError), "a daemon that sends no answer ends the call at the limit, 2 seconds here");
    Ok(())
}

#[tokio::test]
async fn a_socket_with_no_daemon_names_the_command_that_starts_docker() -> io::Result<()> {
    let folder = TempDir::new()?;
    drop(UnixListener::bind(folder.path().join("docker.sock"))?);
    let reached = accessed(folder.path(), &folder.path().join("docker.sock")).await;
    assert_matches!(
        reached,
        Err(DriverError::Stopped { socket }) if socket == folder.path().join("docker.sock"),
        "a socket file no daemon listens on"
    );
    Ok(())
}

fn stood_in(home: &Path, script: &str) -> io::Result<PathBuf> {
    let folder = home.join(".zirbana");
    fs_err::create_dir_all(folder.join("lima/zirbana"))?;
    fs_err::create_dir_all(folder.join("bin"))?;
    fs_err::write(folder.join("bin/limactl"), format!("#!/bin/sh\n{script}\n"))?;
    fs_err::set_permissions(folder.join("bin/limactl"), Permissions::from_mode(0o755))?;
    Ok(folder)
}

#[tokio::test]
async fn a_second_command_waits_on_the_first_ones_lock_and_wakes_at_its_release() -> Result<(), Box<dyn core::error::Error>> {
    const HELD: Duration = Duration::from_millis(300);
    let folder = TempDir::new_in("/tmp")?;
    let lock = kept(Home::User(folder.path()), Own::GuestLock);
    let (first, place) = (locked(lock.clone(), fs_err::File::lock).await?, lock);
    let waiting = tokio::spawn(async move { locked(place, fs_err::File::lock).await });
    time::sleep(HELD).await;
    let waited = !waiting.is_finished();
    drop(first);
    time::timeout(Duration::from_millis(300), waiting).await?.map_err(io::Error::from)??;
    assert!(waited, "a second command still waited {HELD:?} into the first's hold of `lima/start.lock`");
    Ok(())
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
    for name in made {
        fs_err::tokio::create_dir_all(folder.join(name)).await?;
    }
    let observation = observed(home.path(), OsStr::new(PATH)).await?;
    let (mut entries, mut left) = (fs_err::tokio::read_dir(&folder).await?, Vec::new());
    while let Some(entry) = entries.next_entry().await? {
        left.push(entry.file_name());
    }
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
async fn a_guest_is_seen_from_its_listing_under_lima_s_home_of_the_engine_s_folder() -> Result<(), Box<dyn core::error::Error>> {
    const PRINTED: &str = r#"{"name":"zirbana","status":"Running","cpus":2,"memory":2147483648,"disk":107374182400,"param":{"release":"29.10.1"}}"#;
    let home = TempDir::new_in("/tmp")?;
    let seen = home.path().join("seen");
    let folder = stood_in(home.path(), &format!("printf '%s\\n' \"$*\" \"${{LIMA_HOME-none}}\" \"$PATH\" > '{}'\nprintf '%s\\n' '{PRINTED}'", seen.display()))?;
    let observation = observed(home.path(), OsStr::new(PATH)).await?;
    let ran = fs_err::tokio::read_to_string(&seen).await?;
    assert_eq!(
        ran.lines().collect::<Vec<_>>(),
        [LISTED.join(" "), folder.join("lima").display().to_string(), format!("{}:{PATH}", folder.join("bin").display())],
        "the listing under `LIMA_HOME` of the engine's folder, with the engine's `bin/` first on `PATH`"
    );
    assert_eq!(observation, Some(format!("{PRINTED}\n").into_bytes()), "the bytes Lima printed, for the planner to read");
    Ok(())
}

#[tokio::test]
async fn a_listing_that_ends_other_than_0_is_refused() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let folder = stood_in(home.path(), "exit 1")?;
    let observation = observed(home.path(), OsStr::new(PATH)).await;
    let line = format!("{} {}", folder.join("bin/limactl").display(), LISTED.join(" "));
    assert_matches!(
        observation,
        Err(DriverError::Exited { at: At::Here, command, status: 1, said }) if command == line && said.is_empty(),
        "Lima lists a made guest running or stopped, so another exit is Lima's own failure"
    );
    Ok(())
}

#[rstest]
#[case::made(Guest::Make)]
#[case::started(Guest::Made { running: false, edits: None })]
#[case::restarted(Guest::Made { running: true, edits: Some(nev![".cpus = 1".to_owned()]) })]
#[tokio::test]
async fn each_step_runs_in_turn_and_a_guest_made_reads_the_engine_s_file(#[case] needed: Guest) -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let (seen, read) = (home.path().join("seen"), home.path().join("read"));
    stood_in(home.path(), &format!("printf '%s\\n' \"$*\" >> '{}'\ncat >> '{}'", seen.display(), read.display()))?;
    let written = file(&Docker { cpus: NonZero::new(2), memory: NonZero::new(2 << 30).map(Size), start: None }, NonZero::<usize>::MIN, NonZero::<u64>::MIN, "#!/bin/sh\n");
    let planned = steps(&needed).into_iter().map(|step| step.join(" ")).collect::<Vec<_>>();
    carried(&needed, &written, home.path(), OsStr::new(PATH)).await?;
    let read = fs_err::tokio::read_to_string(&read).await?;
    assert_eq!(fs_err::tokio::read_to_string(&seen).await?.lines().collect::<Vec<_>>(), planned, "{needed:?}: each step of `steps` in its order");
    let want = match needed {
        Guest::Make => written,
        Guest::Made { running: _, edits: _ } => String::new(),
    };
    assert_eq!(read, want, "{needed:?}: the engine's file on the made guest's standard input alone");
    Ok(())
}

#[rstest]
#[case::a_stop(Guest::Made { running: true, edits: Some(nev![".cpus = 1".to_owned()]) }, 0, "stop zirbana")]
#[case::a_start_that_reads_none_of_its_file(Guest::Make, 1 << 20, "start --name zirbana '--tty=false' -")]
#[tokio::test]
async fn a_refused_step_ends_the_rest(#[case] needed: Guest, #[case] bytes: usize, #[case] spoken: &str) -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let seen = home.path().join("seen");
    let folder = stood_in(home.path(), &format!("printf '%s\\n' \"$*\" >> '{}'\nexit 3", seen.display()))?;
    let first = steps(&needed).into_iter().next().ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?.join(" ");
    let outcome = carried(&needed, &"#".repeat(bytes), home.path(), OsStr::new(PATH)).await;
    let line = format!("{} {spoken}", folder.join("bin/limactl").display());
    assert_matches!(
        outcome,
        Err(DriverError::Exited { at: At::Here, command, status: 3, said }) if command == line && said.is_empty(),
        "{needed:?}: the refused step's own exit, its line quoted as a shell reads it, where Lima closed its input before a file past the pipe's buffer was written"
    );
    assert_eq!(fs_err::tokio::read_to_string(&seen).await?, format!("{first}\n"), "{needed:?}: no step after the refused one");
    Ok(())
}
