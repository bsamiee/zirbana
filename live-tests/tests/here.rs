//! The cases of this binary that reach nothing outside their own process, which the gate runs beside every other test: the Docker transport
//! against a socket of its own that answers as a daemon would (decisions 202, 217, and 397), a socket no daemon listens on (gap 04.5 row 02 of
//! `research/phase-05-plan.md`), the guest's observation and steps against a stand-in `limactl` that records what it was run with, and its lock
//! (decisions 206, 415, 427, and 440), and in `unmanaged` the supervisor driver on a Mac with no manager running. The silent daemon's case runs
//! under a paused clock. Every path sits under a temporary folder of the case's own, removed on every path out.

use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use bollard::errors::Error;
use bollard::exec::StartExecResults;
use bollard::query_parameters::InspectContainerOptions;
use futures::TryStreamExt as _;
use nonempty_collections::nev;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::time;
use zirbana_document::Docker;
use zirbana_drivers::docker::guest::{Unmet, carried, locked, observed};
use zirbana_drivers::docker::install::accessed;
use zirbana_drivers::docker::{DriverError, digest, reached};
use zirbana_planner::guest::{Guest, LISTED, file, steps};
use zirbana_types::Size;

mod answered;
mod unmanaged;

/// The `PATH` a caller passes, holding no Lima, so the engine's `bin/` alone gives `limactl`.
const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Accepts one connection, reads the head of its request, writes `answer`, and returns that head with the connection, still open.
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
    // An answer of status 200 holding `{}`.
    const EMPTY: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
    let folder = TempDir::new()?;
    let listener = UnixListener::bind(folder.path().join("docker.sock"))?;
    let docker = reached(&folder.path().join("docker.sock"))?;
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
async fn a_registry_that_answers_no_digest_fails_naming_the_reference() -> Result<(), Error> {
    let folder = TempDir::new()?;
    let listener = UnixListener::bind(folder.path().join("docker.sock"))?;
    let docker = reached(&folder.path().join("docker.sock"))?;
    let descriptor = r#"{"Descriptor":{"mediaType":"application/vnd.oci.image.index.v1+json","size":10229},"Platforms":[]}"#;
    let answer = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{descriptor}", descriptor.len());
    let (answering, asked) =
        time::timeout(Duration::from_secs(10), async { tokio::join!(answered(&listener, answer.as_bytes()), digest(&docker, "busybox:1.37.0")) }).await.map_err(io::Error::from)?;
    answering?;
    assert_matches!(asked, Err(DriverError::Unanswered { subject }) if subject == "busybox:1.37.0", "decision 217: a tag's digest is the registry's, and an answer with none names the tag");
    Ok(())
}

#[tokio::test]
async fn an_upgraded_call_carries_its_stream_through_the_transport() -> Result<(), Error> {
    let folder = TempDir::new()?;
    let listener = UnixListener::bind(folder.path().join("docker.sock"))?;
    let docker = reached(&folder.path().join("docker.sock"))?;
    // Docker's multiplexed form: standard output, three zero bytes, and the length 2 in big-endian order, then the two bytes.
    let answer = b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n\x01\x00\x00\x00\x00\x00\x00\x02ok";
    let attaching = async {
        match docker.start_exec("zirbana-trial-exec", None).await? {
            StartExecResults::Attached { mut output, input: _ } => Ok::<_, Error>(output.try_next().await?.map(|frame| frame.into_bytes().to_vec())),
            StartExecResults::Detached => Ok(None),
        }
    };
    let (upgraded, read) = time::timeout(Duration::from_secs(10), async { tokio::join!(answered(&listener, answer), attaching) }).await.map_err(io::Error::from)?;
    let _open = upgraded?;
    assert_eq!(read?, Some(b"ok".to_vec()), "decision 202: an attached exec's stream, which Docker sends once it upgrades the connection, reaches the engine");
    Ok(())
}

// The clock stands still while the client waits, so the limit of 2 seconds passes once every task is idle.
#[tokio::test(start_paused = true)]
async fn a_daemon_that_never_answers_ends_at_the_limit() -> Result<(), Error> {
    let folder = TempDir::new()?;
    let listener = UnixListener::bind(folder.path().join("silent.sock"))?;
    let docker = reached(&folder.path().join("silent.sock"))?.with_timeout(Duration::from_secs(2));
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
    assert_matches!(answered, Err(Error::RequestTimeoutError), "decision 397: a daemon that sends no answer ends the call at the limit, 2 seconds here");
    Ok(())
}

#[tokio::test]
async fn a_socket_with_no_daemon_names_the_command_that_starts_docker() -> io::Result<()> {
    let folder = TempDir::new()?;
    drop(UnixListener::bind(folder.path().join("docker.sock"))?);
    let reached = accessed(&folder.path().join("docker.sock"), ["apply"]).await;
    assert_matches!(
        reached,
        Err(DriverError::Stopped { socket }) if socket == folder.path().join("docker.sock"),
        "gap 04.5 row 02: a socket file no daemon listens on"
    );
    Ok(())
}

/// The engine's folder under `home`, Lima's home and the guest's folder made in it, and a stand-in `limactl` that runs `script`.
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
    // How long the second command is seen waiting, where a lock taken at once returns in a millisecond.
    const HELD: Duration = Duration::from_millis(300);
    let folder = TempDir::new_in("/tmp")?;
    let (first, place) = (locked(folder.path()).await?, folder.path().to_owned());
    let waiting = tokio::spawn(async move { locked(&place).await });
    time::sleep(HELD).await;
    let waited = !waiting.is_finished();
    drop(first);
    // Decision 415: the waiting command wakes at the release, where one that tried again each second would wake up to a second later.
    time::timeout(Duration::from_millis(300), waiting).await?.map_err(io::Error::from)??;
    assert!(waited, "decision 415: a second command still waited {HELD:?} into the first's hold of `lima/start.lock`");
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
    let observation = observed(&folder, OsStr::new(PATH)).await?;
    let (mut entries, mut left) = (fs_err::tokio::read_dir(&folder).await?, Vec::new());
    while let Some(entry) = entries.next_entry().await? {
        left.push(entry.file_name());
    }
    let guest_s = fs_err::tokio::read_dir(folder.join("lima/zirbana")).await.ok();
    assert_eq!(observation, None, "no guest was made without the engine's `limactl` and the guest's folder");
    assert_eq!(
        (left, guest_s.is_some()),
        (top.iter().map(Into::into).collect::<Vec<_>>(), made.contains(&"lima/zirbana")),
        "`docs/SHAPE.md` section 04: `plan` changes nothing, so an observation makes no folder and fetches no program"
    );
    Ok(())
}

#[tokio::test]
async fn a_guest_is_seen_from_its_listing_under_lima_s_home_of_the_engine_s_folder() -> Result<(), Box<dyn core::error::Error>> {
    /// Lima's listing of a running guest of 2 processors and 2 GiB at the release the engine pins, as `limactl list --json` prints one.
    const PRINTED: &str = r#"{"name":"zirbana","status":"Running","cpus":2,"memory":2147483648,"disk":107374182400,"param":{"release":"29.10.1"}}"#;
    let home = TempDir::new_in("/tmp")?;
    let seen = home.path().join("seen");
    // `limactl` records its arguments, `LIMA_HOME`, and `PATH`, and prints a listing.
    let folder = stood_in(home.path(), &format!("printf '%s\\n' \"$*\" \"${{LIMA_HOME-none}}\" \"$PATH\" > '{}'\nprintf '%s\\n' '{PRINTED}'", seen.display()))?;
    let observation = observed(&folder, OsStr::new(PATH)).await?;
    let ran = fs_err::tokio::read_to_string(&seen).await?;
    assert_eq!(
        ran.lines().collect::<Vec<_>>(),
        [LISTED.join(" "), folder.join("lima").display().to_string(), format!("{}:{PATH}", folder.join("bin").display())],
        "decision 206: the listing under `LIMA_HOME` of the engine's folder, with the engine's `bin/` first on `PATH`"
    );
    assert_eq!(observation, Some(format!("{PRINTED}\n").into_bytes()), "the bytes Lima printed, for the planner to read");
    Ok(())
}

#[tokio::test]
async fn a_listing_that_ends_other_than_0_is_refused() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let folder = stood_in(home.path(), "exit 1")?;
    let observation = observed(&folder, OsStr::new(PATH)).await;
    assert_matches!(
        observation,
        Err(Unmet::Ended { command, status }) if command == LISTED.join(" ") && status.code() == Some(1),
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
    // `limactl` records each command and what it read on its standard input.
    let folder = stood_in(home.path(), &format!("printf '%s\\n' \"$*\" >> '{}'\ncat >> '{}'", seen.display(), read.display()))?;
    let written = file(&Docker { cpus: NonZero::new(2), memory: NonZero::new(2 << 30).map(Size), start: None }, NonZero::<usize>::MIN, NonZero::<u64>::MIN, "#!/bin/sh\n");
    let planned = steps(&needed).into_iter().map(|step| step.join(" ")).collect::<Vec<_>>();
    carried(&needed, &written, &folder, OsStr::new(PATH)).await?;
    let read = fs_err::tokio::read_to_string(&read).await?;
    assert_eq!(fs_err::tokio::read_to_string(&seen).await?.lines().collect::<Vec<_>>(), planned, "{needed:?}: each step of `steps` in its order");
    let want = match needed {
        Guest::Make => written,
        Guest::Made { running: _, edits: _ } => String::new(),
    };
    assert_eq!(read, want, "{needed:?}: the engine's file on the made guest's standard input alone");
    Ok(())
}

#[tokio::test]
async fn a_refused_step_ends_the_rest() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let seen = home.path().join("seen");
    let folder = stood_in(home.path(), &format!("printf '%s\\n' \"$*\" >> '{}'\nexit 3", seen.display()))?;
    let outcome = carried(&Guest::Made { running: true, edits: Some(nev![".cpus = 1".to_owned()]) }, "", &folder, OsStr::new(PATH)).await;
    // Decision 427: Lima's refusal, Apple's among them, fails the command with Lima's exit; decision 440: a restart stops the guest first.
    assert_matches!(outcome, Err(Unmet::Ended { command, status }) if command == "stop zirbana" && status.code() == Some(3), "the stop's own exit");
    assert_eq!(fs_err::tokio::read_to_string(&seen).await?, "stop zirbana\n", "no step after the refused one");
    Ok(())
}
