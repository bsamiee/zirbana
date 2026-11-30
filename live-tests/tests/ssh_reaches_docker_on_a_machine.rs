use core::assert_matches;
use std::env::VarError;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::{Algorithm, HashAlg, PrivateKey, PublicKey};
use tokio::io::AsyncWriteExt as _;
use tokio::time::Instant;
use zirbana_document::{Ssh, UserName};
use zirbana_drivers::DriverError;
use zirbana_drivers::ssh::{Machine, Ran, connected, ran, written};
use zirbana_types::{Host, Refusal, Scope};

#[derive(Debug, thiserror::Error)]
pub(crate) enum Untried {
    #[error("`{name}` is unset or not Unicode")]
    Unset { name: &'static str, source: VarError },
    #[error(transparent)]
    Host(#[from] Refusal),
    #[error(transparent)]
    Key(#[from] russh::keys::ssh_key::Error),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[expect(clippy::disallowed_methods, reason = "A machine reaches a trial through the variables its person set, which no argument of a test carries")]
fn variable(name: &'static str) -> Result<String, Untried> { std::env::var(name).map_err(|source| Untried::Unset { name, source }) }

fn ssh() -> Result<Ssh, Untried> { Ok(Ssh { host: Host::try_new(variable("ZIRBANA_TRIAL_MACHINE")?)?, user: UserName::default() }) }

fn host_key() -> Result<PublicKey, Untried> {
    let mut key = PublicKey::from_openssh(&variable("ZIRBANA_TRIAL_HOST_KEY")?)?;
    key.set_comment("root@machine");
    Ok(key)
}

fn drawn() -> Result<PrivateKey, Untried> { Ok(PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?) }

pub(crate) async fn machine() -> Result<Machine, Untried> { Ok(connected(&ssh()?, Arc::new(drawn()?), host_key()?).await?) }

async fn written_out(line: String) -> io::Result<()> { tokio::io::stdout().write_all(format!("{line}\n").as_bytes()).await }

#[tokio::test]
async fn a_host_key_other_than_the_machines_is_refused_naming_both() -> Result<(), Untried> {
    let (other, machines) = (drawn()?.public_key().clone(), host_key()?);
    let refused = connected(&ssh()?, Arc::new(drawn()?), other.clone()).await.map(drop);
    let expected = (variable("ZIRBANA_TRIAL_MACHINE")?, other.fingerprint(HashAlg::Sha256), machines.fingerprint(HashAlg::Sha256));
    assert_matches!(
        &refused,
        Err(DriverError::HostKey { host, kept, presented }) if (host, &**kept, &**presented) == (&expected.0, &expected.1, &expected.2),
        "the connection ends at a host key the store does not keep, naming the kept {} and the presented {}",
        expected.1,
        expected.2
    );
    drop(machine().await?);
    Ok(())
}

#[tokio::test]
async fn a_command_answers_both_streams_and_its_exit_status() -> Result<(), Untried> {
    let machine = machine().await?;
    let started = Instant::now();
    let answered = ran(&machine, b"read line; echo \"$line\"; echo err >&2; exit 7", b"in\n").await?;
    written_out(format!("one exec channel took {:?}", started.elapsed())).await?;
    let expected = Ran { out: b"in\n".to_vec(), err: b"err\n".to_vec(), status: 7 };
    assert_eq!(answered, expected, "an exec channel carries its standard input in, and stdout, stderr, and the status out apart");
    Ok(())
}

#[tokio::test]
async fn a_file_lands_whole_at_its_mode_as_root_and_a_second_write_replaces_it() -> Result<(), Untried> {
    const FOLDER: &str = "/tmp/zirbana-trial-06-files";
    let (machine, path) = (machine().await?, format!("{FOLDER}/nested/unit.service"));
    let removed = async || ran(&machine, format!("rm -rf {FOLDER}").as_bytes(), b"").await;
    removed().await?;
    let outcome = async {
        written(&machine, Path::new(&path), &Permissions::from_mode(0o640), Scope::System, b"[Unit]\nDescription=first\n").await?;
        written(&machine, Path::new(&path), &Permissions::from_mode(0o640), Scope::System, b"[Unit]\nDescription=second\n").await?;
        let read = ran(&machine, format!("stat -c '%a %U' {path} {FOLDER}/nested; cat {path}; ls -A {FOLDER}/nested").as_bytes(), b"").await?;
        Ok::<_, Untried>(String::from_utf8(read.out).map_err(io::Error::other)?)
    }
    .await;
    removed().await?;
    assert_eq!(outcome?, "640 root\n755 root\n[Unit]\nDescription=second\nunit.service\n", "both root's, and the second write replaced the first, no staged file left");
    Ok(())
}
