use core::assert_matches;
use core::error::Error;
use core::net::{Ipv4Addr, SocketAddr};
use core::time::Duration;
use std::io;
use std::path::Path;

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::{Algorithm, HashAlg, PrivateKey};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::time::{interval, timeout};
use zirbana_ssh::commands::{CommandOutput, Privilege};
use zirbana_ssh::files::WriteOptions;
use zirbana_ssh::host_keys::HostKeyPolicy;
use zirbana_ssh::{Client, ClientConfig, SshError};
use zirbana_ssh_tests::Container;

const DEADLINE: Duration = Duration::from_secs(30);

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_client_reconnects_to_the_host_it_knows_and_refuses_another() -> Result<(), Box<dyn Error>> {
    let (container, connected) = Container::start().await?;
    let wrong = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?.public_key().clone();
    connected.disconnect().await?;
    let reconnected = connected.reconnect().await?;
    assert_eq!(reconnected.exec(["id", "-un"], b"", Privilege::User).await?, b"trial\n");
    assert_eq!(reconnected.exec(["id", "-un"], b"", Privilege::Root).await?, b"root\n");
    let refused = Client::open(ClientConfig { host_keys: HostKeyPolicy::Known(wrong.clone()), ..container.options.clone() }).await;
    assert_matches!(refused, Err(SshError::HostKey { expected, presented, .. }) if *expected == wrong.fingerprint(HashAlg::Sha256) && *presented == container.host_key.fingerprint(HashAlg::Sha256));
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
    let expected = CommandOutput { stdout: [b"2\n", argument.as_bytes(), b"\n\n", input, b": after EOF"].concat(), stderr: b"remote diagnostic\n".to_vec(), status: 7 };

    let (run, checked) = timeout(DEADLINE, async { tokio::join!(machine.run(command, input, Privilege::User), machine.exec(command, input, Privilege::User)) }).await?;
    assert_eq!(run?, expected);
    assert_matches!(checked, Err(SshError::Exited { host, status: 7, stderr, .. }) if host == machine.host() && stderr == "remote diagnostic\n");
    Ok(())
}

#[tokio::test]
async fn a_rejected_ssh_upload_preserves_the_file_and_a_complete_upload_replaces_it() -> Result<(), Box<dyn Error>> {
    let (_container, machine) = Container::start().await?;
    let root = Privilege::Root;
    let script = r#"
        set -e
        folder=$(mktemp -d /tmp/zirbana-ssh.XXXXXXXX)
        trap 'status=$?; rm -rf -- "$folder" || status=$?; exit "$status"' EXIT
        trap 'exit 1' HUP INT TERM
        printf '%s %s\n' "$(umask)" "$folder"
        cat >/dev/null
    "#;
    let mut fixture = timeout(DEADLINE, machine.process(["sh", "-c", script], root)).await??;
    let written = timeout(DEADLINE, async {
        let mut location = String::new();
        BufReader::new(&mut fixture).read_line(&mut location).await?;
        let (umask, folder) = location
            .strip_suffix('\n')
            .and_then(|line| line.split_once(' '))
            .filter(|(_, folder)| folder.starts_with("/tmp/zirbana-ssh."))
            .ok_or_else(|| io::Error::other(format!("SSH fixture did not report a temporary directory: {location:?}")))?;
        let parent_mode = 0o777 & !u32::from_str_radix(umask, 8)?;
        let name = "unit $draft";
        let (nested, link) = (format!("{folder}/nested 'files'"), format!("{folder}/first"));
        let target = format!("{nested}/{name}");
        let path = Path::new(&target);
        let first = b"first complete \0\xff\n";
        let second = b"second generation\nbinary \0\x02";
        let create = WriteOptions { mode: 0o640, privilege: root, create_new: true };
        let replace = WriteOptions { mode: 0o604, privilege: root, create_new: false };
        let read = async || {
            let describe = r#"stat -c '%a %u' -- "$1" "$2" "$3" && find "$2" -mindepth 1 -maxdepth 1 -printf '%f\n' && cat -- "$1""#;
            machine.exec(["sh", "-c", describe, "sh", &target, &nested, &link], b"", root).await
        };
        let absent = machine.read_file(path, root).await?;
        machine.write_file(path, first, create).await?;
        machine.exec(["ln", "--", &target, &link], b"", root).await?;
        let before = read().await?;
        let conflict = machine.write_file(path, second, create).await;
        let short = machine.write_stream(path, second.len(), &second[..8], replace).await;
        let long = machine.write_stream(path, second.len() - 1, second.as_slice(), replace).await;
        let retained = read().await?;
        machine.write_file(path, second, replace).await?;
        let after = read().await?;
        let (original, received) = (machine.read_file(Path::new(&link), root).await?, machine.read_file(path, root).await?);
        Ok::<_, Box<dyn Error>>((folder.to_owned(), target, name, parent_mode, first, second, absent, before, conflict, short, long, retained, after, original, received))
    })
    .await;
    let cleaned = timeout(DEADLINE, fixture.wait_success()).await;
    let (folder, target, name, parent_mode, first, second, absent, before, conflict, short, long, retained, after, original, received) = written??;
    cleaned??;
    timeout(DEADLINE, machine.exec(["test", "!", "-e", &folder], b"", root)).await??;
    assert_matches!(conflict, Err(SshError::FileExists { host, path }) if host == machine.host() && path == Path::new(&target));
    assert_matches!(
        (short, long),
        (Err(SshError::FileLength { host, path, expected }), Err(SshError::FileLength { host: long_host, path: long_path, expected: long_expected }))
            if host == machine.host() && long_host == host && path == Path::new(&target) && long_path == path
                && expected == second.len() && long_expected == expected - 1
    );
    assert_eq!(absent, None);
    assert_eq!(before, [format!("640 0\n{parent_mode:o} 0\n640 0\n{name}\n").as_bytes(), first].concat());
    assert_eq!(retained, before, "refused writes preserve bytes, mode, ownership and directory entries");
    assert_eq!(after, [format!("604 0\n{parent_mode:o} 0\n640 0\n{name}\n").as_bytes(), second].concat());
    assert_eq!((original.as_deref(), received.as_deref()), (Some(first.as_slice()), Some(second.as_slice())), "replacement preserves the old inode's bytes through its independent hard link");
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
