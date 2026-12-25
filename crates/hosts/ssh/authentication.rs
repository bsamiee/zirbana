use std::path::{Path, PathBuf};
use std::sync::Arc;

use russh::client::{AuthResult, Handle};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::{Certificate, HashAlg, PrivateKey, PrivateKeyWithHashAlg, decode_secret_key};
use secrecy::{ExposeSecret, SecretString};
use tokio::net::UnixStream;
use tokio::time::Instant;

use crate::client::{Handler, SessionState, within};
use crate::errors::SshError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, derive_more::Debug)]
pub enum Auth {
    #[debug("Key")]
    Key(Arc<PrivateKey>),
    #[debug("Certificate")]
    Certificate { key: Arc<PrivateKey>, certificate: Arc<Certificate> },
    #[debug("Agent({socket:?})")]
    Agent { socket: Option<PathBuf>, identity: Arc<AgentIdentity> },
}

impl Auth {
    pub(crate) async fn login(&self, handle: &mut Handle<Handler>, user: &str, state: &SessionState, deadline: Option<Instant>) -> Result<(), SshError> {
        let (algorithm, operation) = match self {
            Self::Key(key) | Self::Certificate { key, .. } => (key.algorithm(), "authenticate"),
            Self::Agent { identity, .. } => (identity.public_key().algorithm(), "authenticate through the SSH agent"),
        };
        let protocol = |source| state.context(operation, source);
        let answering = async {
            let hash = if algorithm.is_rsa() { handle.best_supported_rsa_hash().await.map_err(protocol)?.unwrap_or(Some(HashAlg::Sha512)) } else { None };
            let answer = match self {
                Self::Key(key) => handle.authenticate_publickey_direct(user, PrivateKeyWithHashAlg::new(key.clone(), hash)).await.map_err(protocol)?,
                Self::Certificate { key, certificate } =>
                    handle.authenticate_openssh_cert(user, PrivateKeyWithHashAlg::new(key.clone(), hash), certificate.as_ref().clone()).await.map_err(protocol)?,
                Self::Agent { socket, identity } => {
                    let failure = |source| SshError::Agent { host: state.host.to_string(), user: user.to_owned(), source: Box::new(source) };
                    let mut agent = connected(socket.as_deref()).await.map_err(|source| failure(source.into()))?;
                    if let Some(binding) = handle.agent_session_binding() {
                        match agent.bind_session(binding, false).await {
                            Ok(()) | Err(russh::keys::Error::AgentFailure) => (),
                            Err(source) => return Err(failure(source.into())),
                        }
                    }
                    let signed = match identity.as_ref() {
                        AgentIdentity::PublicKey { key, .. } => handle.authenticate_publickey_with(user, key.clone(), hash, &mut agent).await,
                        AgentIdentity::Certificate { certificate, .. } => handle.authenticate_certificate_with(user, certificate.clone(), hash, &mut agent).await,
                    };
                    signed.map_err(|source| match source {
                        russh::AgentAuthError::Send(_) => protocol(russh::Error::SendError),
                        source @ russh::AgentAuthError::Key(_) => failure(source),
                    })?
                }
            };
            match answer {
                AuthResult::Success => Ok(()),
                AuthResult::Failure { remaining_methods: remaining, partial_success: partial } => {
                    let cause = if remaining.is_empty() {
                        let ended = handle.await.err();
                        state.cause().or_else(|| ended.map(Arc::new))
                    } else {
                        None
                    };
                    Err(match cause {
                        Some(source) if source.is_transport_loss() => SshError::Disconnected { host: state.host.to_string(), operation, source },
                        source => SshError::Login { host: state.host.to_string(), user: user.to_owned(), remaining, partial, source },
                    })
                }
            }
        };
        within(deadline, answering).await.map_err(|elapsed| protocol(elapsed.into())).flatten()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn private_key(key: &SecretString, passphrase: Option<&SecretString>) -> Result<PrivateKey, SshError> {
    decode_secret_key(key.expose_secret(), passphrase.map(ExposeSecret::expose_secret)).map_err(|source| SshError::PrivateKey { source: Box::new(source) })
}

pub async fn agent_identities(socket: Option<&Path>) -> Result<Vec<AgentIdentity>, russh::keys::Error> { connected(socket).await?.request_identities().await }

async fn connected(socket: Option<&Path>) -> Result<AgentClient<UnixStream>, russh::keys::Error> {
    match socket {
        Some(path) => AgentClient::connect_uds(path).await,
        None => AgentClient::connect_env().await,
    }
}
