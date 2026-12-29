use core::{assert_matches, error::Error, num::NonZero, time::Duration};
use std::{ffi::OsString, io::Cursor, process::Stdio, sync::Arc};

use futures::future::join_all;
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use rstest::rstest;
use russh::keys::agent::client::AgentClient;
use russh::keys::ssh_key::certificate::{Builder, CertType};
use russh::keys::{Algorithm, PrivateKey};
use rustix::process::Signal;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader, duplex, empty, repeat, sink};
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use zirbana_faults::abandoned;
use zirbana_ssh::{Client, ClientConfig, ConnectionGroup, SshError, authentication::Auth};
use zirbana_ssh_tests::Container;
use zirbana_terminal::console::Console;
use zirbana_terminal::process::{CommandOutput, ExitStatus};

use super::{DEADLINE, read};

// --- [FIXTURES] ------------------------------------------------------------------------

const FIND_SLEEP: &[&str] = &["pgrep", "--exact", "--full", "sleep 60"];

async fn wait_for_sleep(container: &Container) {
    while container.exec(FIND_SLEEP).is_err() {
        sleep(Duration::from_millis(100)).await;
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_jump_host_supports_keys_certificates_and_agent_identities() -> Result<(), Box<dyn Error>> {
    let (container, jump) = Container::start().await?;
    let Auth::Key(login) = &container.options.auth else { return Err("the fixture signs in with a key".into()) };
    let random = || PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519);
    let (authority, signed, folder) = (random()?, random()?, TempDir::new()?);
    container.configure("TrustedUserCAKeys /etc/ssh/authority.pub", &authority.public_key().to_openssh()?)?;
    let mut certificate = Builder::new_with_random_nonce(&mut UnwrapErr(SysRng), signed.public_key().key_data().clone(), 0, u64::from(u32::MAX))?;
    certificate.cert_type(CertType::User)?.valid_principal("trial")?;

    let socket = folder.path().join("agent");
    let mut agent = Command::new("ssh-agent").arg("-D").arg("-a").arg(&socket).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
    let mut announced = BufReader::new(agent.stdout.take().ok_or("the agent has an output")?).lines();
    assert!(announced.next_line().await?.is_some(), "the agent listens once it names its socket");
    AgentClient::connect_uds(&socket).await?.add_identity(login, &[]).await?;

    let certified = Auth::certificate(signed, &certificate.sign(&authority)?.to_openssh()?)?;
    let identities = [Auth::Key(Arc::clone(login)), certified, Auth::agent(Some(&socket), None, DEADLINE).await?];
    let inner = ClientConfig { port: const { NonZero::new(22).unwrap() }, jump: Some(jump), ..container.options.clone() };
    let signed_in = join_all(identities.map(async |auth| Client::open(ClientConfig { auth, ..inner.clone() }).await?.exec(["id", "-un"], empty()).await))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, SshError>>()?;
    assert_eq!(signed_in, [b"trial\n"; 3]);
    let stranger = Client::open(ClientConfig { auth: Auth::Key(Arc::new(random()?)), ..inner }).await;
    assert_matches!(stranger, Err(SshError::Login { user, .. }) if user == "trial");
    Ok(())
}

#[tokio::test]
async fn hosts_behind_a_closed_jump_share_its_replacement() -> Result<(), Box<dyn Error>> {
    const LOGINS: &[&str] = &["pgrep", "--count", "--full", r"^sshd-session: trial \[priv\]"];
    let (container, jump) = Container::start().await?;
    let inner = ClientConfig { port: const { NonZero::new(22).unwrap() }, jump: Some(jump.clone()), ..container.options.clone() };
    jump.disconnect().await;
    while container.exec(LOGINS).is_ok() {
        sleep(Duration::from_millis(100)).await;
    }
    let opened = join_all([inner.clone(), inner].map(Client::open)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!((opened.len(), container.exec(LOGINS)?.as_str()), (2, "3"), "one connection to the jump host and one to each host behind it");
    Ok(())
}

#[tokio::test]
async fn cancelling_a_command_at_any_await_releases_the_session() -> Result<(), Box<dyn Error>> {
    let (container, _) = Container::start().await?;
    container.configure("MaxSessions 1", "")?;
    let client = Client::open(ClientConfig { max_sessions: NonZero::<usize>::MIN, ..container.options.clone() }).await?;
    let work = async {
        for polls in 0.. {
            let is_done = abandoned(polls, client.exec(["sh", "-c", "trap 'sleep 0.3; exit' TERM; sleep 0.01 & wait"], empty())).await.transpose()?.is_some();
            assert_eq!(client.exec(["echo", "next"], empty()).await?, b"next\n", "after a call dropped at {polls} polls");
            if is_done {
                break;
            }
        }
        let queued = join_all((0..5).map(|turn| client.exec(["echo".to_owned(), turn.to_string()], empty()))).await;
        assert_eq!(queued.into_iter().collect::<Result<Vec<_>, _>>()?, (0..5).map(|turn| format!("{turn}\n").into_bytes()).collect::<Vec<_>>());
        Ok::<_, SshError>(())
    };
    Ok(timeout(DEADLINE, work).await??)
}

#[rstest]
#[case::exit("exit 7", ExitStatus::Exited(7))]
#[case::signal("kill -USR2 $$", ExitStatus::Signalled(Signal::USR2.as_raw()))]
#[tokio::test]
async fn commands_preserve_arguments_streams_and_exit_status(#[case] ending: &str, #[case] status: ExitStatus) -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let input = b"frame\0\xff\nlast line";
    let argument = "one word with 'quotes', \\ and $HOME";
    let script = format!(r#"printf '%s\n' "$#" "$@" && cat && printf ': after EOF'; echo diagnostic >&2; {ending}"#);
    let command = ["sh", "-c", &script, "sh", argument, ""];
    let want = CommandOutput { stdout: [b"2\n", argument.as_bytes(), b"\n\n", input, b": after EOF"].concat(), stderr: b"diagnostic\n".to_vec(), status };

    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let words = command.map(OsString::from);
    let console = Console::new(Cursor::new(input), &mut stdout, &mut stderr, None);
    let (run, checked, attached) = timeout(DEADLINE, async { tokio::join!(client.run(command, &input[..]), client.exec(command, &input[..]), client.attach(Some(&words), console, "dumb")) }).await?;
    assert_eq!(run?, want);
    assert_eq!(CommandOutput { status: attached?, stdout, stderr }, want, "attached to a console");
    assert_matches!(checked, Err(SshError::Command { host, source }) if (host.as_str(), source.status, source.diagnostic.as_str()) == (client.host(), status, "diagnostic"));
    Ok(())
}

#[tokio::test]
async fn closing_the_output_reader_stops_an_attached_command_with_sigpipe() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let (reader, output) = duplex(64);
    let words = [OsString::from("yes")];
    let attaching = client.attach(Some(&words), Console::new(empty(), output, sink(), None), "dumb");
    let (ended, printed) = timeout(DEADLINE, async { tokio::join!(attaching, read::<2>(reader)) }).await?;
    assert_eq!((ended?, printed?), (ExitStatus::Signalled(Signal::PIPE.as_raw()), *b"y\n"));
    client.disconnect().await;
    assert!(container.exec(&["pgrep", "--exact", "yes"]).is_err(), "nothing of the command runs");
    Ok(())
}

#[tokio::test]
async fn disconnecting_a_group_stops_commands_on_extra_connections() -> Result<(), Box<dyn Error>> {
    let (container, _) = Container::start().await?;
    let group = ConnectionGroup::default();
    let client = group.open(ClientConfig { max_sessions: NonZero::<usize>::MIN, ..container.options.clone() }).await?;
    let held = client.hold(["sleep", "60"]).await?;
    timeout(DEADLINE, wait_for_sleep(&container)).await?;
    drop((held, client));
    group.disconnect().await;
    assert!(container.exec(FIND_SLEEP).is_err(), "the command outlived its group");
    Ok(())
}

#[tokio::test]
async fn losing_the_connection_before_eof_reports_a_missing_exit_status() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let cutting = async {
        wait_for_sleep(&container).await;
        sleep(Duration::from_secs(1)).await;
        container.exec(&["pkill", "--oldest", "--full", "^sshd-session: trial"])
    };
    let command = client.exec(["sh", "-c", "echo part; sleep 60 & exit 0"], empty());
    let (ended, cut) = timeout(DEADLINE, async { tokio::join!(command, cutting) }).await?;
    cut?;
    assert_matches!(ended, Err(SshError::NoExitStatus { .. }));
    Ok(())
}

#[tokio::test]
async fn a_silent_host_cannot_block_uploads_or_disconnect_indefinitely() -> Result<(), Box<dyn Error>> {
    let (container, _) = Container::start().await?;
    let watched = Client::open(ClientConfig { keepalive: Some(Duration::from_millis(500)), ..container.options.clone() }).await?;
    let silent = Client::open(ClientConfig { timeout: Duration::from_secs(1), ..container.options.clone() }).await?;
    container.pause()?;
    let work = async {
        let uploaded = watched.exec(["sh", "-c", "cat >/dev/null"], repeat(0)).await;
        assert_matches!(uploaded, Err(lost) if lost.is_transport_loss());
        silent.disconnect().await;
        assert!(silent.is_closed(), "the connection is cut");
    };
    Ok(timeout(DEADLINE, work).await?)
}
