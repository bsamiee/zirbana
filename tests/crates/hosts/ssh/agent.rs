use core::{assert_matches, error::Error, time::Duration};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use rstest::rstest;
use russh::keys::agent::AgentIdentity;
use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::certificate::{Builder, CertType};
use russh::keys::{Certificate, PrivateKey};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use zirbana_ssh::{Client, ClientConfig, SshError, authentication::Auth};

use super::{gateway::Server, key};

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(10);

pub(super) async fn start(folder: &Path, identities: &[(PrivateKey, Option<Certificate>)]) -> Result<(PathBuf, Child), Box<dyn Error>> {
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

fn certified(seed: u8) -> Result<(PrivateKey, Option<Certificate>), Box<dyn Error>> {
    let mut certificate = Builder::new([0; Builder::RECOMMENDED_NONCE_SIZE], key(seed).public_key().key_data().clone(), 0, u64::from(u32::MAX))?;
    certificate.cert_type(CertType::User)?.valid_principal("fixture")?;
    Ok((key(seed), Some(certificate.sign(&key(0))?)))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::no_identity(&[], None, 0)]
#[case::several_without_a_choice(&[1, 2], None, 2)]
#[case::other_key_than_chosen(&[1], Some(2), 0)]
#[tokio::test]
async fn a_login_takes_exactly_one_identity(#[case] identities: &[u8], #[case] chosen: Option<u8>, #[case] expected: usize) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let (socket, _agent) = start(folder.path(), &identities.iter().map(|&seed| (key(seed), None)).collect::<Vec<_>>()).await?;
    let chosen = chosen.map(|seed| key(seed).public_key().clone());
    assert_matches!(Auth::agent(Some(&socket), chosen.as_ref(), DEADLINE).await, Err(SshError::AgentIdentity { matching }) if matching == expected);
    Ok(())
}

#[tokio::test]
async fn a_chosen_key_signs_in_and_its_certificate_comes_before_it() -> Result<(), Box<dyn Error>> {
    let (folder, server) = (TempDir::new()?, Server::start(3).await?);
    let (socket, _agent) = start(folder.path(), &[(key(1), None), certified(2)?]).await?;
    let choose = async |seed: u8| Auth::agent(Some(&socket), Some(key(seed).public_key()), DEADLINE).await;
    assert_matches!(choose(2).await?, Auth::Agent { identity, .. } if matches!(&*identity, AgentIdentity::Certificate { .. }));
    let client = Client::open(ClientConfig { auth: choose(1).await?, ..server.config }).await?;
    assert_eq!(client.auth().public_key().key_data(), key(1).public_key().key_data());
    Ok(())
}
