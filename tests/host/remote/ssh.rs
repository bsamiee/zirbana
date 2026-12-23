use core::assert_matches;
use core::net::{Ipv4Addr, SocketAddr};
use core::time::Duration;
use std::env::VarError;
use std::io;
use std::path::Path;
use std::sync::Arc;

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::{Algorithm, HashAlg, PrivateKey, PublicKey};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::time::{interval, timeout};
use zirbana::errors::Refusal;
use zirbana::machine::Ssh;
use zirbana::names::{Host, UserName};
use zirbana_ssh::SshError;
use zirbana_ssh::authentication::Auth;
use zirbana_ssh::commands::{CommandOutput, OutputChunk, Privilege};
use zirbana_ssh::files::WriteOptions;
use zirbana_ssh::host_keys::HostKeyPolicy;

const DEADLINE: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub(super) enum Untried {
    #[error("`{name}` is unset or not Unicode")]
    Unset { name: &'static str, source: VarError },
    #[error(transparent)]
    Host(#[from] Refusal),
    #[error(transparent)]
    Key(#[from] russh::keys::ssh_key::Error),
    #[error(transparent)]
    Ssh(#[from] SshError),
}

fn endpoint() -> Result<(zirbana_ssh::ClientConfig, PublicKey), Untried> {
    let variable = |name| std::env::var(name).map_err(|source| Untried::Unset { name, source });
    let host = Host::try_new(variable("ZIRBANA_TRIAL_MACHINE")?)?;
    let key = PublicKey::from_openssh(&variable("ZIRBANA_TRIAL_HOST_KEY")?)?;
    let identity = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?;
    let connection = zirbana_ssh::ClientConfig::new(host.as_ref().into(), Ssh::default_port(), UserName::default().as_ref().into(), Auth::Key(Arc::new(identity)), HostKeyPolicy::Known(key.clone()));
    Ok((zirbana_ssh::ClientConfig { timeout: Some(DEADLINE), ..connection }, key))
}

pub(super) async fn machine() -> Result<zirbana_ssh::Client, Untried> { Ok(zirbana_ssh::Client::open(endpoint()?.0).await?) }

#[tokio::test]
async fn ssh_reconnects_to_the_kept_host_and_reports_both_fingerprints_on_substitution() -> Result<(), Box<dyn core::error::Error>> {
    let (options, kept) = endpoint()?;
    let wrong = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?.public_key().clone();
    let connected = zirbana_ssh::Client::open(options.clone()).await?;
    let boot = timeout(DEADLINE, connected.exec(["cat", "/proc/sys/kernel/random/boot_id"], b"", Privilege::User)).await??;
    let boot: uuid::Uuid = std::str::from_utf8(&boot)?.trim_ascii().parse()?;
    timeout(DEADLINE, connected.disconnect()).await??;
    let reconnected = connected.reconnect().await?;
    let target = zirbana_machine::Machine::from(reconnected.clone());
    let (login, resumed, refused) = tokio::join!(
        timeout(DEADLINE, reconnected.exec(["id", "-un"], b"", Privilege::User)),
        timeout(DEADLINE, zirbana_machine::facts::Host::observe(&target)),
        zirbana_ssh::Client::open(zirbana_ssh::ClientConfig { host_keys: HostKeyPolicy::Known(wrong.clone()), ..options }),
    );
    assert_eq!(
        (login??.trim_ascii(), resumed??.boot_id.0?, reconnected.host_key().key_data()),
        (reconnected.user().as_bytes(), boot, kept.key_data()),
        "the replacement session reached the same Linux boot with the pinned key and declared login"
    );
    assert_matches!(
        refused,
        Err(SshError::HostKey { host, expected, presented })
            if host == connected.host()
                && *expected == wrong.fingerprint(HashAlg::Sha256)
                && *presented == kept.fingerprint(HashAlg::Sha256)
    );
    Ok(())
}

#[tokio::test]
async fn ssh_keeps_argv_binary_input_and_both_output_streams_after_eof() -> Result<(), Box<dyn core::error::Error>> {
    let machine = machine().await?;
    let input = b"frame\0\xff\nlast line";
    let argument = "one word with 'quotes', \\ and $HOME";
    let script = r#"printf '%s\n' "$#" "$@" && cat && printf '%s' ': after EOF' || exit 72; printf '%s\n' 'remote diagnostic' >&2; exit 7"#;
    let command = ["sh", "-c", script, "sh", argument, ""];
    let expected = CommandOutput { stdout: [b"2\n", argument.as_bytes(), b"\n\n", input, b": after EOF"].concat(), stderr: b"remote diagnostic\n".to_vec(), status: 7 };

    let streaming = async {
        let mut process = machine.process(command, Privilege::User).await?;
        process.write_all(input).await?;
        process.shutdown().await?;
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        while let Some(chunk) = process.next_output().await {
            match chunk {
                OutputChunk::Stdout(bytes) => stdout.extend_from_slice(&bytes),
                OutputChunk::Stderr(bytes) => stderr.extend_from_slice(&bytes),
            }
        }
        let status = process.wait().await?;
        Ok::<_, Box<dyn core::error::Error>>(CommandOutput { stdout, stderr, status })
    };
    let fail_on_exit_status = async {
        let mut process = machine.process(command, Privilege::User).await?.fail_on_exit_status();
        process.write_all(input).await?;
        process.shutdown().await?;
        let mut stdout = Vec::new();
        let completion = process.read_to_end(&mut stdout).await;
        Ok::<_, Box<dyn core::error::Error>>((stdout, completion))
    };
    let (run, checked, streamed, read) =
        timeout(DEADLINE, async { tokio::join!(machine.run(command, input, Privilege::User), machine.exec(command, input, Privilege::User), streaming, fail_on_exit_status) }).await?;
    let (stdout, completion) = read?;
    assert_eq!((&run?, &streamed?, &stdout), (&expected, &expected, &expected.stdout));
    let completion = completion.as_ref().err().and_then(io::Error::get_ref).and_then(|source| source.downcast_ref::<SshError>());
    assert_matches!(
        (checked.as_ref().err(), completion),
        (Some(SshError::Exited { host, status: 7, stderr, .. }), Some(SshError::Exited { host: read_host, status: 7, stderr: read_stderr, .. }))
            if host == machine.host() && read_host == host && stderr == "remote diagnostic\n" && read_stderr == stderr
    );
    Ok(())
}

#[tokio::test]
async fn a_rejected_ssh_upload_preserves_the_file_and_a_complete_upload_replaces_it() -> Result<(), Box<dyn core::error::Error>> {
    let machine = machine().await?;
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
            let script = r#"stat -c '%a %u' -- "$1" "$2" "$3" && find "$2" -mindepth 1 -maxdepth 1 -printf '%f\n' && cat -- "$1""#;
            machine.exec(["sh", "-c", script, "sh", &target, &nested, &link], b"", root).await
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
        let (original, received) = tokio::try_join!(machine.read_file(Path::new(&link), root), machine.read_file(path, root))?;
        Ok::<_, Box<dyn core::error::Error>>((folder.to_owned(), target, name, parent_mode, first, second, absent, before, conflict, short, long, retained, after, original, received))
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
async fn closing_a_remote_forward_releases_its_peers_and_reuses_the_port_for_a_new_destination() -> Result<(), Box<dyn core::error::Error>> {
    let machine = machine().await?;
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
        let (local_eof, remote_eof) = tokio::try_join!(local.read(&mut local_byte), remote.read(&mut remote_byte))?;
        let new_listener = TcpListener::bind(ephemeral).await?;
        let rebound = machine.forward_remote(address, Some(new_listener.local_addr()?)).await?;
        let mut remote = machine.direct(address.into()).await?;
        let (mut local, _) = new_listener.accept().await?;
        local.write_all(b"new destination").await?;
        let mut changed = [0; b"new destination".len()];
        remote.read_exact(&mut changed).await?;
        drop(rebound);
        let (dropped_local_eof, dropped_remote_eof) = tokio::try_join!(local.read(&mut local_byte), remote.read(&mut remote_byte))?;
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
        Ok::<_, Box<dyn core::error::Error>>(())
    })
    .await?
}
