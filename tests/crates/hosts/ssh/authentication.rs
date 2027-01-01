use core::{assert_matches, error::Error, time::Duration};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use russh::keys::agent::AgentIdentity;
use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::certificate::{Builder, CertType};
use russh::keys::{Certificate, PrivateKey};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use zirbana_ssh::authentication::{Auth, private_key, public_key};
use zirbana_ssh::authorized_keys::{AuthorizedKeys, Grant};
use zirbana_ssh::{Client, ClientConfig, SshError};

use super::{key, server};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) async fn start_agent(folder: &Path, identities: &[(PrivateKey, Option<Certificate>)]) -> Result<(PathBuf, Child), Box<dyn Error>> {
    let socket = folder.join("agent");
    let mut agent = Command::new("ssh-agent").arg("-D").arg("-a").arg(&socket).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
    let mut announced = BufReader::new(agent.stdout.take().ok_or("the agent has an output")?).lines();
    assert!(announced.next_line().await?.is_some(), "the agent listens once it names its socket");
    for (index, (identity, certificate)) in identities.iter().enumerate() {
        let file = folder.join(index.to_string());
        identity.write_openssh_file(&file, LineEnding::LF)?;
        certificate.iter().try_for_each(|certificate| fs_err::write(folder.join(format!("{index}-cert.pub")), certificate.to_openssh()?).map_err(Box::<dyn Error>::from))?;
        Command::new("ssh-add").arg("-q").arg(&file).env("SSH_AUTH_SOCK", &socket).status().await?.exit_ok()?;
    }
    Ok((socket, agent))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_agent_gives_the_one_identity_that_matches_a_certificate_before_its_key_and_none_once_it_has_ended() -> Result<(), Box<dyn Error>> {
    const DEADLINE: Duration = Duration::from_secs(10);
    let folder = TempDir::new()?;
    let mut certificate = Builder::new([0; Builder::RECOMMENDED_NONCE_SIZE], key(2).public_key().key_data().clone(), 0, u64::from(u32::MAX))?;
    certificate.cert_type(CertType::User)?.valid_principal("fixture")?;
    let (socket, mut agent) = start_agent(folder.path(), &[(key(1), None), (key(2), Some(certificate.sign(&key(0))?))]).await?;
    let choose = async |seed: Option<u8>| {
        let chosen = seed.map(|seed| key(seed).public_key().clone());
        Auth::agent(Some(&socket), chosen.as_ref(), DEADLINE).await
    };
    assert_matches!(choose(None).await, Err(SshError::AgentIdentity { matching: 2 }), "nobody said which of two");
    assert_matches!(choose(Some(3)).await, Err(SshError::AgentIdentity { matching: 0 }), "the agent lacks the chosen one");
    assert_matches!(choose(Some(2)).await?, Auth::Agent { identity, .. } if matches!(&*identity, AgentIdentity::Certificate { .. }));
    let auth = choose(Some(1)).await?;
    assert_eq!(auth.public_key().key_data(), key(1).public_key().key_data());

    let config = ClientConfig { auth, ..server(0).await?.config };
    agent.kill().await?;
    assert_matches!(choose(None).await, Err(SshError::AgentIdentities { .. }));
    assert_matches!(Client::open(config).await, Err(SshError::Agent { user, .. }) if user == "fixture", "the host refused nothing, as nobody signed");
    Ok(())
}

#[test]
fn an_identity_that_cannot_be_read_is_named_and_a_private_one_is_not_repeated() {
    const TEXT: &str = "ssh-ed25519 AAAA";
    assert_matches!(public_key(TEXT), Err(SshError::Decode { subject, .. }) if subject.contains(TEXT));
    assert_matches!(Auth::certificate(key(1), TEXT), Err(SshError::Decode { .. }));
    assert_matches!(private_key(&TEXT.into(), None), Err(SshError::Decode { subject, .. }) if !subject.contains(TEXT));
}

#[test]
fn a_successor_gets_every_login_of_a_key_and_nothing_else_it_appears_in() {
    let [former, successor] = [key(1), key(2)].map(|key| key.public_key().clone());
    let written = |line: &str| line.replace("<former>", &former.to_string()).replace("<next>", &successor.to_string());
    let kept = written("# <former> disabled\ncert-authority <former>\nPrincipals=\"a,b\",CERT-AUTHORITY <former>\n<next> laptop\n");
    let logins = written("<former> laptop\n\tno-pty   <former>\nenvironment=\"LABEL=a \\\"b\\\", cert-authority\",no-pty <former> two words\nno-pty <former>");
    let file = AuthorizedKeys::from(format!("{kept}{logins}").into_bytes());

    let label = br#"environment="LABEL=a \"b\", cert-authority",no-pty"#;
    let grants = [Grant { options: b"", comment: b"laptop" }, Grant { options: b"no-pty", comment: b"" }, Grant { options: label, comment: b"two words" }, Grant { options: b"no-pty", comment: b"" }];
    assert_eq!(file.grants(&former).collect::<Vec<_>>(), grants);

    let succeeded = file.with(&successor, file.grants(&former));
    let added = written("\nno-pty <next>\nenvironment=\"LABEL=a \\\"b\\\", cert-authority\",no-pty <next> two words\n");
    assert_eq!(succeeded, AuthorizedKeys::from(format!("{kept}{logins}{added}").into_bytes()));
    assert_eq!(succeeded.with(&successor, file.grants(&former)), succeeded, "a repeated succession adds nothing");
    assert_eq!(succeeded.without(&former), AuthorizedKeys::from(format!("{kept}{}", added.trim_start()).into_bytes()));
}
