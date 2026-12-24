use core::assert_matches;
use core::error::Error;
use core::net::{Ipv4Addr, SocketAddr};
use core::time::Duration;

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::{Algorithm, HashAlg, PrivateKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::{interval, timeout};
use zirbana_ssh::host_keys::HostKeyPolicy;
use zirbana_ssh::{Client, ClientConfig, SshError};
use zirbana_ssh_tests::Container;
use zirbana_terminal::process::{CommandError, CommandOutput, ExitStatus};

const DEADLINE: Duration = Duration::from_secs(30);

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_client_reconnects_to_the_host_it_knows_and_refuses_another() -> Result<(), Box<dyn Error>> {
    let (container, connected) = Container::start().await?;
    let wrong = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?.public_key().clone();
    connected.disconnect().await?;
    let reconnected = connected.reconnect().await?;
    assert_eq!(reconnected.exec(["id", "-un"], tokio::io::empty()).await?, b"trial\n");
    let refused = Client::open(ClientConfig { host_keys: HostKeyPolicy::Known(vec![wrong.clone()]), ..container.options.clone() }).await;
    assert_matches!(refused, Err(SshError::HostKey { expected, presented, .. }) if *expected == [wrong.fingerprint(HashAlg::Sha256)] && *presented == container.host_key.fingerprint(HashAlg::Sha256));
    let learned = Client::open(ClientConfig { host_keys: HostKeyPolicy::AcceptNew, ..container.options.clone() }).await?;
    assert_eq!(learned.host_key().key_data(), container.host_key.key_data());
    Ok(())
}

#[tokio::test]
async fn ssh_keeps_argv_binary_input_and_both_output_streams_after_eof() -> Result<(), Box<dyn Error>> {
    let (_container, machine) = Container::start().await?;
    let input = b"frame\0\xff\nlast line";
    let argument = "one word with 'quotes', \\ and $HOME";
    let script = r#"printf '%s\n' "$#" "$@" && cat && printf '%s' ': after EOF' || exit 72; printf '%s\n' 'remote diagnostic' >&2; exit 7"#;
    let command = ["sh", "-c", script, "sh", argument, ""];
    let expected = CommandOutput { stdout: [b"2\n", argument.as_bytes(), b"\n\n", input, b": after EOF"].concat(), stderr: b"remote diagnostic\n".to_vec(), status: ExitStatus::Exited(7) };

    let (run, checked) = timeout(DEADLINE, async { tokio::join!(machine.run(command, &input[..]), machine.exec(command, &input[..])) }).await?;
    assert_eq!(run?, expected);
    assert_matches!(checked, Err(SshError::Command { host, source: CommandError { status: ExitStatus::Exited(7), stderr, .. } }) if host == machine.host() && stderr == "remote diagnostic\n");
    Ok(())
}

#[tokio::test]
async fn closing_a_remote_forward_releases_its_peers_and_reuses_the_port_for_a_new_destination() -> Result<(), Box<dyn Error>> {
    let (_container, machine) = Container::start().await?;
    timeout(DEADLINE, async {
        let ephemeral = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let listener = TcpListener::bind(ephemeral).await?;
        let forward = machine.forward_remote(ephemeral, Some(listener.local_addr()?)).await?;
        let address = forward.address();
        let mut remote = machine.direct(address.into()).await?;
        let (mut local, _) = listener.accept().await?;
        remote.write_all(b"request").await?;
        let mut request = [0; b"request".len()];
        local.read_exact(&mut request).await?;
        local.write_all(b"acknowledged").await?;
        let mut reply = [0; b"acknowledged".len()];
        remote.read_exact(&mut reply).await?;

        forward.close().await?;
        let (mut local_byte, mut remote_byte) = ([0], [0]);
        let (local_eof, remote_eof) = (local.read(&mut local_byte).await?, remote.read(&mut remote_byte).await?);
        let new_listener = TcpListener::bind(ephemeral).await?;
        let rebound = machine.forward_remote(address, Some(new_listener.local_addr()?)).await?;
        let mut successor = machine.direct(address.into()).await?;
        let (mut accepted, _) = new_listener.accept().await?;
        accepted.write_all(b"new destination").await?;
        let mut changed = [0; b"new destination".len()];
        successor.read_exact(&mut changed).await?;
        drop(rebound);
        let (dropped_local_eof, dropped_remote_eof) = (accepted.read(&mut local_byte).await?, successor.read(&mut remote_byte).await?);
        let mut attempts = interval(Duration::from_millis(100));
        let released = loop {
            attempts.tick().await;
            match machine.forward_remote(address, None).await {
                Err(SshError::Forward { host, address: occupied }) if host == machine.host() && occupied == address => (),
                result => break result,
            }
        }?;
        released.close().await?;
        assert_eq!((&request, &reply, &changed), (b"request", b"acknowledged", b"new destination"));
        assert_eq!((local_eof, remote_eof, dropped_local_eof, dropped_remote_eof), (0, 0, 0, 0), "both peers see EOF on explicit close and on drop while the session remains usable");
        Ok::<_, Box<dyn Error>>(())
    })
    .await?
}
