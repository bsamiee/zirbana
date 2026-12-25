use core::assert_matches;
use core::error::Error;
use core::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use core::num::NonZero;
use core::time::Duration;
use std::ffi::OsString;
use std::io::{self, Cursor, ErrorKind};
use std::process::Stdio;
use std::sync::Arc;

use futures::future::join_all;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rstest::rstest;
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::ssh_key::certificate::{Builder, CertType};
use russh::keys::{Algorithm, PrivateKey};
use rustix::process::Signal;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, copy, duplex, empty, repeat, sink};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use zirbana_faults::abandoned;
use zirbana_ssh::authentication::Auth;
use zirbana_ssh::forwarding::Target;
use zirbana_ssh::{Client, ClientConfig, ConnectionGroup, SshError};
use zirbana_ssh_tests::Container;
use zirbana_terminal::console::Console;
use zirbana_terminal::process::{CommandError, CommandOutput, ExitStatus, is_closed};

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(30);

const ANY: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));

fn random() -> Result<PrivateKey, Box<dyn Error>> { Ok(PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?) }

async fn read<const LENGTH: usize>(peer: &mut (impl AsyncReadExt + Unpin)) -> io::Result<[u8; LENGTH]> {
    let mut held = [0; LENGTH];
    peer.read_exact(&mut held).await.map(|_| held)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn each_kind_of_identity_signs_in_through_a_jump_host() -> Result<(), Box<dyn Error>> {
    let (container, jump) = Container::start().await?;
    let Auth::Key(login) = &container.options.auth else { return Err("the fixture signs in with a key".into()) };
    let (authority, signed, folder) = (random()?, Arc::new(random()?), TempDir::new()?);
    container.configure("TrustedUserCAKeys /etc/ssh/authority.pub", &authority.public_key().to_openssh()?)?;
    let mut issue = Builder::new_with_random_nonce(&mut UnwrapErr(SysRng), signed.public_key().key_data().clone(), 0, u64::from(u32::MAX))?;
    issue.cert_type(CertType::User)?.valid_principal("trial")?;

    let socket = folder.path().join("agent");
    let mut agent = Command::new("ssh-agent").arg("-D").arg("-a").arg(&socket).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
    let mut announced = BufReader::new(agent.stdout.take().ok_or("the agent has an output")?).lines();
    assert!(announced.next_line().await?.is_some(), "the agent listens once it names its socket");
    AgentClient::connect_uds(&socket).await?.add_identity(login, &[]).await?;

    let identities = [Auth::Key(Arc::clone(login)), Auth::Certificate { key: signed, certificate: Arc::new(issue.sign(&authority)?) }, Auth::Agent {
        socket: Some(socket),
        identity: Arc::new(AgentIdentity::PublicKey { key: login.public_key().clone(), comment: String::new() }),
    }];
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
async fn a_dropped_client_call_gives_its_session_back_at_every_await() -> Result<(), Box<dyn Error>> {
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

#[tokio::test]
async fn a_dropped_remote_forward_gives_its_port_back_at_every_await() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let port = Target::from(SocketAddr::from((Ipv4Addr::LOCALHOST, 7_400)));
    let work = async {
        for polls in 0.. {
            if let Some(forward) = abandoned(polls, client.forward_remote(port.clone(), None)).await.transpose()? {
                return forward.close().await;
            }
            client.forward_remote(port.clone(), None).await?.close().await?;
        }
        Ok(())
    };
    Ok(timeout(DEADLINE, work).await??)
}

#[rstest]
#[case::exit("exit 7", ExitStatus::Exited(7))]
#[case::signal("kill -USR2 $$", ExitStatus::Signalled(Signal::USR2.as_raw()))]
#[tokio::test]
async fn a_command_keeps_its_words_its_streams_and_its_end(#[case] ending: &str, #[case] status: ExitStatus) -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let input = b"frame\0\xff\nlast line";
    let argument = "one word with 'quotes', \\ and $HOME";
    let script = format!(r#"printf '%s\n' "$#" "$@" && cat && printf ': after EOF'; echo diagnostic >&2; {ending}"#);
    let command = ["sh", "-c", &script, "sh", argument, ""];
    let want = CommandOutput { stdout: [b"2\n", argument.as_bytes(), b"\n\n", input, b": after EOF"].concat(), stderr: b"diagnostic\n".to_vec(), status };

    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let words = command.map(OsString::from);
    let console = Console::new(Cursor::new(input), &mut stdout, &mut stderr, None);
    let ((run, checked), attached) =
        timeout(DEADLINE, async { tokio::join!(async { tokio::join!(client.run(command, &input[..]), client.exec(command, &input[..])) }, client.attach(Some(&words), console, "dumb")) }).await?;
    assert_eq!(run?, want);
    assert_eq!(CommandOutput { status: attached?, stdout, stderr }, want, "attached to a console");
    let Err(SshError::Command { host, source: CommandError { status: ended, diagnostic, .. } }) = checked else { return Err(format!("the command passed: {checked:?}").into()) };
    assert_eq!((host.as_str(), ended, diagnostic.as_str()), (client.host(), status, "diagnostic"));
    Ok(())
}

#[tokio::test]
async fn an_attached_command_ends_when_the_reader_of_its_output_leaves() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let (mut reader, output) = duplex(64);
    let words = [OsString::from("yes")];
    let attaching = client.attach(Some(&words), Console::new(empty(), output, sink(), None), "dumb");
    let reading = async move {
        let printed = read::<2>(&mut reader).await;
        drop(reader);
        printed
    };
    let (ended, printed) = timeout(DEADLINE, async { tokio::join!(attaching, reading) }).await?;
    assert_eq!((ended?, printed?), (ExitStatus::Signalled(Signal::PIPE.as_raw()), *b"y\n"));
    client.disconnect().await;
    assert!(container.exec(&["pgrep", "--exact", "yes"]).is_err(), "nothing of the command runs");
    Ok(())
}

#[tokio::test]
async fn a_group_ends_the_command_of_a_connection_its_client_opened_itself() -> Result<(), Box<dyn Error>> {
    let (container, _) = Container::start().await?;
    let group = ConnectionGroup::default();
    let client = Client::open(ClientConfig { max_sessions: NonZero::<usize>::MIN, group: Some(group.clone()), ..container.options.clone() }).await?;
    let held = client.hold(["sleep", "60"]).await?;
    let is_running = || container.exec(&["pgrep", "--exact", "--full", "sleep 60"]).is_ok();
    timeout(DEADLINE, async {
        while !is_running() {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await?;
    drop((held, client));
    group.disconnect().await;
    assert!(!is_running(), "the command outlived its group");
    Ok(())
}

#[tokio::test]
async fn a_command_cut_off_before_its_output_ended_is_no_success() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let cutting = async {
        while container.exec(&["pgrep", "--exact", "--full", "sleep 60"]).is_err() {
            sleep(Duration::from_millis(100)).await;
        }
        sleep(Duration::from_secs(1)).await;
        container.exec(&["pkill", "--oldest", "--full", "^sshd-session: trial"])
    };
    let command = client.exec(["sh", "-c", "echo part; sleep 60 & exit 0"], empty());
    let (ended, cut) = timeout(DEADLINE, async { tokio::join!(command, cutting) }).await?;
    cut?;
    assert_matches!(ended, Err(SshError::NoExitStatus { .. }));
    Ok(())
}

#[rstest]
#[case::port(ANY.into())]
#[case::unix_socket(Target::Unix("/tmp/service.sock".into()))]
#[tokio::test]
async fn a_closed_or_dropped_remote_forward_ends_its_relays_and_frees_its_address(#[case] stated: Target) -> Result<(), Box<dyn Error>> {
    let (container, _) = Container::start().await?;
    container.configure("StreamLocalBindUnlink yes", "")?;
    let client = container.connect().await?;
    let work = async {
        let listener = TcpListener::bind(ANY).await?;
        let mut forward = client.forward_remote(stated.clone(), Some(listener.local_addr()?.into())).await?;
        let address = forward.address().clone();
        for is_closed in [true, false] {
            let mut there = client.direct(address.clone()).await?;
            let (mut here, _) = listener.accept().await?;
            there.write_all(b"question").await?;
            assert_eq!(&read(&mut here).await?, b"question");
            here.write_all(b"answer").await?;
            assert_eq!(&read(&mut there).await?, b"answer");
            if is_closed {
                forward.close().await?;
                assert_matches!(client.direct(address.clone()).await.map(drop), Err(SshError::ChannelOpen { .. }), "nothing listens at {address}");
                forward = client.forward_remote(address.clone(), Some(listener.local_addr()?.into())).await?;
            } else {
                drop(forward);
                forward = client.forward_remote(stated.clone(), None).await?;
            }
            assert_eq!((here.read(&mut [0]).await?, there.read(&mut [0]).await?), (0, 0), "both peers see the end");
        }
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(DEADLINE, work).await?
}

#[tokio::test]
async fn a_closed_local_forward_ends_its_relays_and_leaves_its_connection_open() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let work = async {
        let forward = client.forward_local(ANY, SocketAddr::from((Ipv4Addr::LOCALHOST, 22)).into()).await?;
        let address = *forward.address();
        let mut banner = TcpStream::connect(address).await?;
        assert_eq!(&read(&mut banner).await?, b"SSH-2.0-");
        forward.close().await?;
        assert_matches!(banner.read_to_end(&mut Vec::new()).await, Ok(_));
        assert_matches!(TcpStream::connect(address).await, Err(refused) if refused.kind() == ErrorKind::ConnectionRefused);
        assert_eq!(client.exec(["echo", "open"], empty()).await?, b"open\n");
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(DEADLINE, work).await?
}

#[tokio::test]
async fn a_far_end_that_hangs_up_ends_a_forward_that_still_has_data_to_send() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let work = async {
        let listener = TcpListener::bind(ANY).await?;
        let there = client.forward_remote(ANY.into(), Some(listener.local_addr()?.into())).await?;
        let here = client.forward_local(ANY, there.address().clone()).await?;
        let mut sender = TcpStream::connect(here.address()).await?;
        drop(listener.accept().await?);
        let sent = copy(&mut repeat(0), &mut sender).await;
        assert_matches!(sent, Err(ended) if is_closed(&ended));
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(DEADLINE, work).await?
}

#[tokio::test]
async fn a_host_that_falls_silent_ends_an_upload_and_holds_back_no_goodbye() -> Result<(), Box<dyn Error>> {
    let (container, _) = Container::start().await?;
    let watched = Client::open(ClientConfig { keepalive: Some((Duration::from_millis(500), const { NonZero::new(2).unwrap() })), ..container.options.clone() }).await?;
    let silent = Client::open(ClientConfig { timeout: Some(Duration::from_secs(1)), ..container.options.clone() }).await?;
    container.pause()?;
    let work = async {
        let uploaded = watched.exec(["sh", "-c", "cat >/dev/null"], repeat(0)).await;
        assert_matches!(uploaded, Err(lost) if lost.is_transport_loss());
        silent.disconnect().await;
        assert!(silent.is_closed(), "the connection is cut");
    };
    Ok(timeout(DEADLINE, work).await?)
}
