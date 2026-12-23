use core::error::Error;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, future};
use std::ffi::OsString;
use std::io::{self, Cursor, ErrorKind};
use std::sync::Arc;

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rstest::rstest;
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::server::{self, Auth, ChannelOpenHandle, Config, Handle, Handler, Msg, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId, ChannelMsg, Sig};
use rustix::process::Signal;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::time::timeout;
use zirbana_ssh::SshError;
use zirbana_ssh::commands::Privilege;
use zirbana_ssh::host_keys::HostKeyPolicy;
use zirbana_terminal::console::Console;
use zirbana_terminal::process::ExitStatus;

struct Peer {
    login: PublicKey,
    requests: Requests,
}

enum Requests {
    Answer(Box<dyn FnMut(&str) -> (u32, Vec<u8>) + Send>),
    Observe(UnboundedSender<Opened>),
}

enum Opened {
    Session(Channel<Msg>, Handle),
    Direct { destination: (String, u32), origin: (String, u32), channel: Channel<Msg> },
}

impl Handler for Peer {
    type Error = russh::Error;

    fn auth_publickey(&mut self, _: &str, key: VerifiedPublicKey<'_>) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
        future::ready(Ok(if key.public_key == &self.login { Auth::Accept } else { Auth::reject() }))
    }

    async fn channel_open_session(&mut self, channel: Channel<Msg>, reply: ChannelOpenHandle, session: &mut Session) -> Result<(), Self::Error> {
        reply.accept().await;
        match &self.requests {
            Requests::Answer(_) => Ok(()),
            Requests::Observe(seen) => seen.send(Opened::Session(channel, session.handle())).map_err(|_| russh::Error::SendError),
        }
    }

    async fn channel_open_direct_tcpip(&mut self, channel: Channel<Msg>, host: &str, port: u32, origin: &str, origin_port: u32, reply: ChannelOpenHandle, _: &mut Session) -> Result<(), Self::Error> {
        match &self.requests {
            Requests::Answer(_) => Ok(()),
            Requests::Observe(seen) => {
                reply.accept().await;
                seen.send(Opened::Direct { destination: (host.to_owned(), port), origin: (origin.to_owned(), origin_port), channel }).map_err(|_| russh::Error::SendError)
            }
        }
    }

    fn exec_request(&mut self, channel: ChannelId, wire: &[u8], session: &mut Session) -> impl Future<Output = Result<(), Self::Error>> + Send { future::ready(self.reply(channel, wire, session)) }
}

impl Peer {
    fn reply(&mut self, channel: ChannelId, wire: &[u8], session: &mut Session) -> Result<(), russh::Error> {
        session.channel_success(channel)?;
        let Requests::Answer(reply) = &mut self.requests else { return Ok(()) };
        let (status, output) = match str::from_utf8(wire) {
            Ok(command) => reply(command),
            Err(error) => (127, error.to_string().into_bytes()),
        };
        match status {
            0 => session.data(channel, output)?,
            _ => session.extended_data(channel, 1, output)?,
        }
        session.exit_status_request(channel, status)?;
        session.eof(channel)?;
        session.close(channel)
    }
}

pub(crate) async fn with_host<T>(reply: impl FnMut(&str) -> (u32, Vec<u8>) + Send + 'static, test: impl AsyncFnOnce(zirbana_ssh::Client) -> Result<T, Box<dyn Error>>) -> Result<T, Box<dyn Error>> {
    with_peer(Requests::Answer(Box::new(reply)), test).await
}

async fn with_peer<T>(requests: Requests, test: impl AsyncFnOnce(zirbana_ssh::Client) -> Result<T, Box<dyn Error>>) -> Result<T, Box<dyn Error>> {
    let host = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?;
    let login = Arc::new(PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?);
    let presented = host.public_key().clone();
    let peer = Peer { login: login.public_key().clone(), requests };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = NonZero::try_from(listener.local_addr()?.port())?;
    let options = zirbana_ssh::ClientConfig::new("127.0.0.1".into(), port, "fixture".into(), zirbana_ssh::authentication::Auth::Key(login), HostKeyPolicy::Known(presented));
    let mut config = Config::default();
    config.keys = vec![host];
    let serve = async {
        let (socket, _) = listener.accept().await?;
        let (_, stream) = server::start_stream(Arc::new(config), socket, peer).await?;
        stream.await?;
        Err::<T, Box<dyn Error>>("SSH fixture disconnected before the operation completed".into())
    };
    timeout(Duration::from_secs(10), async {
        tokio::select! {
            result = async { Box::pin(test(Box::pin(zirbana_ssh::Client::open(options)).await?)).await } => result,
            result = Box::pin(serve) => result,
        }
    })
    .await?
}

async fn command(opened: &mut UnboundedReceiver<Opened>, expected: &[u8]) -> Result<(Channel<Msg>, Handle), Box<dyn Error>> {
    let Some(Opened::Session(mut channel, handle)) = opened.recv().await else { return Err(io::Error::other("expected an SSH session channel").into()) };
    assert_matches!(channel.wait().await, Some(ChannelMsg::Exec { want_reply: true, command }) if command == expected);
    Ok((channel, handle))
}

async fn stdin_until_eof(channel: &mut Channel<Msg>) -> io::Result<Vec<u8>> {
    let mut input = Vec::new();
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Data { data }) => input.extend_from_slice(&data),
            Some(ChannelMsg::Eof) => break Ok(input),
            other => break Err(io::Error::other(format!("expected stdin data or EOF, got {other:?}"))),
        }
    }
}

#[rstest]
#[case::stream_eof_before_remote_exit(false)]
#[case::fail_on_exit_status_reports_remote_exit(true)]
#[tokio::test]
async fn process_distinguishes_output_eof_from_a_failed_command(#[case] checked: bool) -> Result<(), Box<dyn Error>> {
    let (report, mut opened) = mpsc::unbounded_channel();
    with_peer(Requests::Observe(report), async |host| {
        let peer = async {
            let (mut channel, _) = command(&mut opened, b"compile fixture").await?;
            channel.data(b"result\0\n".as_slice()).await?;
            channel.extended_data(1, b"compiler exited\n".as_slice()).await?;
            channel.eof().await?;
            assert_eq!(stdin_until_eof(&mut channel).await?, b"source\0\n");
            channel.exit_status(37).await?;
            channel.close().await?;
            Ok::<_, Box<dyn Error>>(())
        };
        let client = async {
            let process = host.process(["compile", "fixture"], Privilege::User).await?;
            let mut process = if checked { process.fail_on_exit_status() } else { process };
            process.write_all(b"source\0\n").await?;
            let mut output = Vec::new();
            let read = process.read_to_end(&mut output).await;
            assert_eq!(output, b"result\0\n");
            if checked {
                let failure = read.err().ok_or("checked EOF must surface the command exit")?;
                assert_matches!(failure.get_ref().and_then(|source| source.downcast_ref::<SshError>()),
                    Some(SshError::Exited { host: target, command, status: 37, stderr })
                        if target == "127.0.0.1" && command == "compile fixture" && stderr == "compiler exited\n");
                assert_eq!(process.read(&mut [0]).await?, 0);
            } else {
                assert_eq!(read?, output.len());
            }
            assert_eq!(process.wait().await?, 37);
            Ok::<_, Box<dyn Error>>(())
        };
        let (served, received) = tokio::join!(peer, client);
        served?;
        received?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn console_keeps_receiving_after_stdin_eof_and_cancels_its_open_channel() -> Result<(), Box<dyn Error>> {
    let (report, mut opened) = mpsc::unbounded_channel();
    with_peer(Requests::Observe(report), async |host| {
        let peer = async {
            let (mut channel, _) = command(&mut opened, b"follow build").await?;
            assert_eq!(stdin_until_eof(&mut channel).await?, b"tail=23\0");
            channel.data(b"building\0\n".as_slice()).await?;
            channel.extended_data(1, b"cache miss\n".as_slice()).await?;
            assert_matches!(channel.wait().await, Some(ChannelMsg::Signal { signal: Sig::TERM }));
            assert_matches!(channel.wait().await, Some(ChannelMsg::Close));
            Ok::<_, Box<dyn Error>>(())
        };
        let client = async {
            let words = [OsString::from("follow"), OsString::from("build")];
            let (mut output, stdout) = tokio::io::duplex(64);
            let (mut diagnostic, stderr) = tokio::io::duplex(64);
            let console = Console::new(Cursor::new(b"tail=23\0"), stdout, stderr, None);
            let received = async {
                let (mut output_bytes, mut diagnostic_bytes) = ([0; 10], [0; 11]);
                let (read_output, read_diagnostic) = tokio::join!(output.read_exact(&mut output_bytes), diagnostic.read_exact(&mut diagnostic_bytes));
                read_output?;
                read_diagnostic?;
                assert_eq!((&output_bytes, &diagnostic_bytes), (b"building\0\n", b"cache miss\n"));
                Ok::<_, Box<dyn Error>>(())
            };
            tokio::select! {
                result = host.attach(Some((&words, Privilege::User)), console, "dumb") => Err(io::Error::other(format!("open console completed unexpectedly: {result:?}")).into()),
                result = received => result,
            }
        };
        let (served, received) = tokio::join!(peer, client);
        served?;
        received?;
        let followup = async {
            let (mut channel, _) = command(&mut opened, b"read receipt").await?;
            assert_eq!(stdin_until_eof(&mut channel).await?, Vec::<u8>::new());
            channel.data(b"receipt 83\n".as_slice()).await?;
            channel.exit_status(0).await?;
            channel.close().await?;
            Ok::<_, Box<dyn Error>>(())
        };
        let (sent, receipt) = tokio::join!(followup, host.exec(["read", "receipt"], b"", Privilege::User));
        sent?;
        assert_eq!(receipt?, b"receipt 83\n");
        Ok(())
    })
    .await
}

#[rstest]
#[case::numeric_exit(Ok(140), Ok(ExitStatus::Exited(140)))]
#[case::unix_signal(Err(Sig::Custom("USR2".to_owned())), Ok(ExitStatus::Signalled(Signal::USR2.as_raw())))]
#[case::numeric_status_outside_local_range(Ok(256), Err(256))]
#[tokio::test]
async fn attached_command_retains_remote_termination_after_draining_both_outputs(#[case] sent: Result<u32, Sig>, #[case] want: Result<ExitStatus, u32>) -> Result<(), Box<dyn Error>> {
    let (report, mut opened) = mpsc::unbounded_channel();
    with_peer(Requests::Observe(report), async |host| {
        let peer = async {
            let (mut channel, handle) = command(&mut opened, b"render preview").await?;
            assert_eq!(stdin_until_eof(&mut channel).await?, b"draft\0");
            channel.data(b"preview\0\n".as_slice()).await?;
            channel.extended_data(1, b"renderer diagnostic\n".as_slice()).await?;
            channel.eof().await?;
            match sent {
                Ok(code) => channel.exit_status(code).await?,
                Err(signal) => handle.exit_signal_request(channel.id(), signal, false, String::new(), String::new()).await.map_err(|()| russh::Error::SendError)?,
            }
            channel.close().await?;
            Ok::<_, Box<dyn Error>>(())
        };
        let words = [OsString::from("render"), OsString::from("preview")];
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let console = Console::new(Cursor::new(b"draft\0"), &mut stdout, &mut stderr, None);
        let (served, result) = tokio::join!(peer, host.attach(Some((&words, Privilege::User)), console, "dumb"));
        served?;
        let ended = match result {
            Ok(status) => Ok(status),
            Err(SshError::ExitRange { command, host: remote, status }) if command == "render preview" && remote == host.host() => Err(status),
            Err(error) => return Err(error.into()),
        };
        assert_eq!(ended, want);
        assert_eq!((stdout.as_slice(), stderr.as_slice()), (b"preview\0\n".as_slice(), b"renderer diagnostic\n".as_slice()));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn closing_a_forward_releases_its_listener_and_an_active_relay() -> Result<(), Box<dyn Error>> {
    let (report, mut opened) = mpsc::unbounded_channel();
    with_peer(Requests::Observe(report), async |host| {
        let target: SocketAddr = (Ipv4Addr::new(127, 0, 0, 7), 10437).into();
        let forward = host.forward_local((Ipv4Addr::LOCALHOST, 0).into(), target.into()).await?;
        let local = forward.address();
        let mut client = TcpStream::connect(local).await?;
        let Some(Opened::Direct { destination, origin, mut channel }) = opened.recv().await else { return Err(io::Error::other("expected a direct TCP/IP channel").into()) };
        assert_eq!(destination, (target.ip().to_string(), u32::from(target.port())));
        let source = client.local_addr()?;
        assert_eq!(origin, (source.ip().to_string(), u32::from(source.port())));
        client.write_all(b"question\0").await?;
        let mut request = [0; 9];
        channel.make_reader().read_exact(&mut request).await?;
        assert_eq!(&request, b"question\0");
        channel.data(b"answer!".as_slice()).await?;
        let mut answer = [0; 7];
        client.read_exact(&mut answer).await?;
        assert_eq!(&answer, b"answer!");
        let mut sibling = host.direct(target.into()).await?;
        let Some(Opened::Direct { channel: survivor, .. }) = opened.recv().await else { return Err(io::Error::other("expected a sibling direct TCP/IP channel").into()) };
        forward.close().await?;
        assert_eq!(client.read(&mut [0]).await?, 0);
        assert_matches!(channel.wait().await, Some(ChannelMsg::Close));
        assert_matches!(TcpStream::connect(local).await, Err(refused) if refused.kind() == ErrorKind::ConnectionRefused);
        survivor.data(b"still live".as_slice()).await?;
        let mut bytes = [0; 10];
        sibling.read_exact(&mut bytes).await?;
        assert_eq!(&bytes, b"still live");
        Ok(())
    })
    .await
}
