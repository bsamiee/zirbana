use core::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use russh::client::{AuthResult, Handle};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::{Certificate, HashAlg, PrivateKey, PrivateKeyWithHashAlg, decode_secret_key};
use secrecy::{ExposeSecret, SecretString};

use crate::client::{Handler, SessionState};
use crate::errors::SshError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
pub enum Auth {
    Key(Arc<PrivateKey>),
    Certificate { key: Arc<PrivateKey>, certificate: Arc<Certificate> },
    Agent { socket: Option<PathBuf>, identity: Arc<AgentIdentity> },
}

impl fmt::Debug for Auth {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key(_) => formatter.debug_tuple("Key").finish(),
            Self::Certificate { .. } => formatter.debug_struct("Certificate").finish_non_exhaustive(),
            Self::Agent { socket, .. } => formatter.debug_struct("Agent").field("socket", socket).finish_non_exhaustive(),
        }
    }
}

impl Auth {
    pub(crate) async fn login(&self, handle: &mut Handle<Handler>, user: &str, host: &str, state: &SessionState) -> Result<AuthResult, SshError> {
        let protocol = |source| state.context(host, "authenticate", source);
        let algorithm = match self {
            Self::Key(key) | Self::Certificate { key, .. } => key.algorithm(),
            Self::Agent { identity, .. } => identity.public_key().algorithm(),
        };
        let hash = if algorithm.is_rsa() { handle.best_supported_rsa_hash().await.map_err(protocol)?.unwrap_or(Some(HashAlg::Sha512)) } else { None };
        match self {
            Self::Key(key) => handle.authenticate_publickey(user, PrivateKeyWithHashAlg::new(key.clone(), hash)).await.map_err(protocol),
            Self::Certificate { key, certificate } => handle.authenticate_openssh_cert(user, PrivateKeyWithHashAlg::new(key.clone(), hash), certificate.as_ref().clone()).await.map_err(protocol),
            Self::Agent { socket, identity } => {
                let failure = |source| SshError::Agent { host: host.to_owned(), user: user.to_owned(), source: Box::new(source) };
                let mut agent = match socket {
                    Some(path) => AgentClient::connect_uds(path).await,
                    None => AgentClient::connect_env().await,
                }
                .map_err(|source| failure(source.into()))?;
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
                })
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn private_key(key: &SecretString, passphrase: Option<&SecretString>) -> Result<PrivateKey, SshError> {
    decode_secret_key(key.expose_secret(), passphrase.map(ExposeSecret::expose_secret)).map_err(|source| SshError::PrivateKey { source: Box::new(source) })
}
