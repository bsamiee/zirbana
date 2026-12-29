use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use russh::client::{AuthResult, Handle};
use russh::keys::{Algorithm, Certificate, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, decode_secret_key};
use russh::{keys::agent::AgentIdentity, keys::agent::client::AgentClient};
use secrecy::{ExposeSecret, SecretString};
use tokio::{net::UnixStream, time::Instant};

use crate::client::{ConnectionState, Handler, within};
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
    #[must_use]
    pub fn public_key(&self) -> Cow<'_, PublicKey> {
        match self {
            Self::Key(key) | Self::Certificate { key, .. } => Cow::Borrowed(key.public_key()),
            Self::Agent { identity, .. } => identity.public_key(),
        }
    }

    pub(crate) async fn login(&self, handle: &mut Handle<Handler>, user: &str, state: &ConnectionState, deadline: Option<Instant>) -> Result<(), SshError> {
        let operation = match self {
            Self::Key(_) | Self::Certificate { .. } => "authenticate",
            Self::Agent { .. } => "authenticate through the SSH agent",
        };
        let protocol = |source| state.context(operation, source);
        let authentication = async {
            let hash = match self.public_key().algorithm() {
                Algorithm::Rsa { .. } => handle.best_supported_rsa_hash().await.map_err(protocol)?.unwrap_or(Some(HashAlg::Sha512)),
                _ => None,
            };
            let answer = match self {
                Self::Key(key) => handle.authenticate_publickey_direct(user, PrivateKeyWithHashAlg::new(key.clone(), hash)).await.map_err(protocol)?,
                Self::Certificate { key, certificate } =>
                    handle.authenticate_openssh_cert(user, PrivateKeyWithHashAlg::new(key.clone(), hash), certificate.as_ref().clone()).await.map_err(protocol)?,
                Self::Agent { socket, identity } => {
                    let failure = |source| SshError::Agent { host: state.host.to_string(), user: user.to_owned(), source: Box::new(source) };
                    let mut agent = connect_agent(socket.as_deref()).await.map_err(|source| failure(source.into()))?;
                    if let Some(binding) = handle.agent_session_binding()
                        && let Err(source) = agent.bind_session(binding, false).await
                        && !matches!(source, russh::keys::Error::AgentFailure)
                    {
                        return Err(failure(source.into()));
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
                AuthResult::Failure { remaining_methods, partial_success: partial } => {
                    if !partial && remaining_methods.is_empty() {
                        state.ended.cancelled().await;
                        if !matches!(state.failure.get().map(Arc::as_ref), Some(SshError::Ssh(source)) if matches!(source.as_ref(), russh::Error::NoAuthMethod)) {
                            return Err(protocol(russh::Error::Disconnect));
                        }
                    }
                    Err(SshError::Login { host: state.host.to_string(), user: user.to_owned(), partial, source: state.failure.get().cloned() })
                }
            }
        };
        within(deadline, authentication).await.map_err(|elapsed| protocol(elapsed.into())).flatten()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn private_key(key: &SecretString, passphrase: Option<&SecretString>) -> Result<PrivateKey, SshError> {
    decode_secret_key(key.expose_secret(), passphrase.map(ExposeSecret::expose_secret)).map_err(|source| SshError::PrivateKey { source: Box::new(source) })
}

pub async fn agent_identities(socket: Option<&Path>) -> Result<Vec<AgentIdentity>, russh::keys::Error> { connect_agent(socket).await?.request_identities().await }

async fn connect_agent(socket: Option<&Path>) -> Result<AgentClient<UnixStream>, russh::keys::Error> {
    match socket {
        Some(path) => AgentClient::connect_uds(path).await,
        None => AgentClient::connect_env().await,
    }
}
