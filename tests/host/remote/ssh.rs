use core::assert_matches;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::env::VarError;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::{Algorithm, HashAlg, PrivateKey, PublicKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::timeout;
use zirbana_document::error::Refusal;
use zirbana_document::local::UserName;
use zirbana_document::machine::Ssh;
use zirbana_document::names::Host;
use zirbana_ssh::connection::Connection;
use zirbana_ssh::error::SshError;
use zirbana_ssh::exec::{CommandOutput, Privilege};
use zirbana_ssh::file::install_command;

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
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn variable(name: &'static str) -> Result<String, Untried> { std::env::var(name).map_err(|source| Untried::Unset { name, source }) }

fn endpoint() -> Result<(Ssh, PublicKey), Untried> {
    let ssh = Ssh { host: Host::try_new(variable("ZIRBANA_TRIAL_MACHINE")?)?, user: UserName::default(), .. };
    let key = PublicKey::from_openssh(&variable("ZIRBANA_TRIAL_HOST_KEY")?)?;
    Ok((ssh, key))
}

fn identity() -> Result<Arc<PrivateKey>, Untried> { Ok(Arc::new(PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?)) }

pub(super) async fn machine() -> Result<Connection, Untried> {
    let (Ssh { host, port, user }, key) = endpoint()?;
    Ok(Connection::authenticated(host.as_ref(), port, user.as_ref(), identity()?, Some(&key)).await?)
}

#[tokio::test]
async fn ssh_reconnects_to_the_kept_host_and_reports_both_fingerprints_on_substitution() -> Result<(), Untried> {
    let (Ssh { host, port, user }, kept) = endpoint()?;
    let identity = identity()?;
    let connected = Connection::authenticated(host.as_ref(), port, user.as_ref(), identity.clone(), Some(&kept)).await?;
    let reconnected = connected.reconnect().await?;
    let wrong = PrivateKey::random(&mut UnwrapErr(SysRng), kept.algorithm())?.public_key().clone();
    let failed = Connection::authenticated(host.as_ref(), port, user.as_ref(), identity, Some(&wrong)).await;
    assert_eq!((reconnected.host(), reconnected.user(), reconnected.host_key().key_data()), (host.as_ref(), user.as_ref(), kept.key_data()),);
    assert_matches!(
        failed,
        Err(SshError::HostKey { host: failed_host, kept: wrong_fingerprint, presented })
            if failed_host == host.as_ref()
                && *wrong_fingerprint == wrong.fingerprint(HashAlg::Sha256)
                && *presented == kept.fingerprint(HashAlg::Sha256)
    );
    Ok(())
}

#[tokio::test]
async fn ssh_keeps_argv_binary_input_and_output_after_eof_with_the_remote_exit() -> Result<(), Box<dyn core::error::Error>> {
    let machine = machine().await?;
    let input = b"frame\0\xff\nlast line";
    let argument = "one word with 'quotes', \\ and $HOME";
    let script = r#"printf '%s\n' "$1" && cat && printf '%s' ': after EOF' || exit 72; printf '%s\n' 'remote diagnostic' >&2; exit 7"#;
    let command = ["sh", "-c", script, "sh", argument];
    let stdout = [argument.as_bytes(), b"\n", input, b": after EOF"].concat();
    let expected = CommandOutput { stdout, stderr: b"remote diagnostic\n".to_vec(), status: 7 };

    let streaming = async {
        let (mut stream, ended) = machine.exec_stdio(command).await?;
        stream.write_all(input).await?;
        stream.shutdown().await?;
        let mut stdout = Vec::new();
        stream.read_to_end(&mut stdout).await?;
        Ok::<_, Box<dyn core::error::Error>>((stdout, ended.await?))
    };
    let (run, checked, streamed) =
        timeout(Duration::from_secs(30), async { tokio::join!(machine.run(command, input, Privilege::Login), machine.exec(command, input, Privilege::Login), streaming) }).await?;
    let (stdout, status) = streamed?;
    assert_eq!(run?, expected);
    assert_eq!(stdout, expected.stdout);
    for result in [checked.map(drop), status] {
        assert_matches!(result, Err(SshError::Exited { host, status: 7, said, .. }) if host == machine.host() && said == "remote diagnostic\n");
    }
    Ok(())
}

#[tokio::test]
async fn a_short_ssh_upload_keeps_the_old_file_and_a_complete_upload_replaces_it() -> Result<(), Box<dyn core::error::Error>> {
    let machine = machine().await?;
    let root = Privilege::Root;
    let umask = machine.exec(["sh", "-c", "umask"], b"", root).await?;
    let umask = u32::from_str_radix(std::str::from_utf8(&umask)?.trim(), 8)?;
    let parent_mode = format!("{:o} 0\n", 0o777 & !umask);
    let folder = machine.exec(["mktemp", "-d", "/tmp/zirbana-ssh.XXXXXXXX"], b"", root).await?;
    let folder = std::str::from_utf8(&folder)?.trim_end();
    let (path, link, nested) = (format!("{folder}/nested 'files'/unit $draft"), format!("{folder}/first"), format!("{folder}/nested 'files'"));
    let first = b"first complete \0\xff\n";
    let second = b"second generation\nbinary \0\x02";
    let read = async || {
        let script = r#"stat -c '%a %u' -- "$1" "$2" && find "$2" -mindepth 1 -maxdepth 1 -printf '%f\n' && cat -- "$1""#;
        machine.exec(["sh", "-c", script, "sh", &path, &nested], b"", root).await
    };
    let written = async {
        machine.write_file(Path::new(&path), &Permissions::from_mode(0o640), root, first).await?;
        machine.exec(["ln", "--", &path, &link], b"", root).await?;
        let before = read().await?;
        let replace = Permissions::from_mode(0o604);
        let truncated = machine.exec(install_command(Path::new(&path), &replace, second.len()), &second[..8], root).await;
        let retained = read().await?;
        machine.write_file(Path::new(&path), &replace, root, second).await?;
        let after = read().await?;
        let original = machine.exec(["cat", "--", &link], b"", root).await?;
        Ok::<_, SshError>((before, truncated, retained, after, original))
    }
    .await;
    let cleaned = machine.exec(["rm", "-rf", "--", folder], b"", root).await;
    let (before, truncated, retained, after, original) = written?;
    cleaned?;
    assert_matches!(truncated, Err(SshError::Exited { host, status: 1, said, .. }) if host == machine.host() && said.is_empty());
    assert_eq!(before, [b"640 0\n".as_slice(), parent_mode.as_bytes(), b"unit $draft\n", first].concat());
    assert_eq!(retained, before, "the short upload leaves only the original file, its contents, and its mode");
    assert_eq!(after, [b"604 0\n".as_slice(), parent_mode.as_bytes(), b"unit $draft\n", second].concat());
    assert_eq!(original, first, "a reader holding the original inode retains the first generation");
    Ok(())
}

#[tokio::test]
async fn closing_a_remote_forward_releases_the_peer_and_its_remote_port() -> Result<(), Box<dyn core::error::Error>> {
    let machine = machine().await?;
    timeout(Duration::from_secs(30), async {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let destination = listener.local_addr()?;
        let forward = machine.forward(destination, None).await?;
        let port = forward.port();
        let mut remote = machine.direct_tcp((Ipv4Addr::LOCALHOST, port.get()).into()).await?;
        let (mut local, _) = listener.accept().await?;
        remote.write_all(b"request").await?;
        let mut request = [0; b"request".len()];
        local.read_exact(&mut request).await?;
        local.write_all(b"acknowledged").await?;
        let mut reply = [0; b"acknowledged".len()];
        remote.read_exact(&mut reply).await?;

        forward.close().await?;
        assert_eq!(local.read(&mut [0]).await?, 0, "the forwarded TCP peer sees EOF while the SSH session is still open");
        assert_eq!(remote.read(&mut [0]).await?, 0, "the SSH channel also observes EOF");
        machine.forward(destination, Some(port)).await?.close().await?;
        assert_eq!((&request, &reply), (b"request", b"acknowledged"));
        Ok::<_, Box<dyn core::error::Error>>(())
    })
    .await?
}
