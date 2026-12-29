use core::time::Duration;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use itertools::Itertools;
use russh::client::{AuthResult, Handle};
use russh::keys::{Algorithm, Certificate, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, decode_secret_key};
use russh::{keys::agent::AgentIdentity, keys::agent::client::AgentClient};
use secrecy::{ExposeSecret, SecretString};
use tokio::{net::UnixStream, time::timeout};

use crate::connection::{ConnectionState, Handler};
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

impl From<PrivateKey> for Auth {
    fn from(key: PrivateKey) -> Self { Self::Key(Arc::new(key)) }
}

impl Auth {
    pub fn certificate(key: PrivateKey, certificate: &str) -> Result<Self, SshError> {
        let certificate = Certificate::from_openssh(certificate).map_err(|source| SshError::Certificate { source: Box::new(source) })?;
        Ok(Self::Certificate { key: Arc::new(key), certificate: Arc::new(certificate) })
    }

    pub async fn agent(socket: Option<&Path>, key: Option<&str>, limit: Duration) -> Result<Self, SshError> {
        let key = key.map(public_key).transpose()?;
        let listing = timeout(limit, async { connect_agent(socket).await?.request_identities().await }).await.map_err(|elapsed| russh::keys::Error::IO(elapsed.into())).flatten();
        let identities = listing.map_err(|source| SshError::AgentIdentities { source: Box::new(source) })?;
        let matching = identities.into_iter().filter(|identity| key.as_ref().is_none_or(|key| key.key_data() == identity.public_key().key_data()));
        let logins = matching.sorted_by_key(|identity| matches!(identity, AgentIdentity::PublicKey { .. })).unique_by(|identity| identity.public_key().key_data().clone());
        let identity = logins.exactly_one().map_err(|logins| SshError::AgentIdentity { matching: logins.count() })?;
        Ok(Self::Agent { socket: socket.map(Path::to_path_buf), identity: Arc::new(identity) })
    }

    #[must_use]
    pub fn public_key(&self) -> Cow<'_, PublicKey> {
        match self {
            Self::Key(key) | Self::Certificate { key, .. } => Cow::Borrowed(key.public_key()),
            Self::Agent { identity, .. } => identity.public_key(),
        }
    }

    pub(crate) async fn login(&self, handle: &mut Handle<Handler>, user: &str, state: &ConnectionState) -> Result<(), SshError> {
        let hash = match self.public_key().algorithm() {
            Algorithm::Rsa { .. } => state.check(handle.best_supported_rsa_hash().await).await?.unwrap_or(Some(HashAlg::Sha512)),
            _ => None,
        };
        let answer = match self {
            Self::Key(key) => handle.authenticate_publickey_direct(user, PrivateKeyWithHashAlg::new(key.clone(), hash)).await,
            Self::Certificate { key, certificate } => handle.authenticate_openssh_cert(user, PrivateKeyWithHashAlg::new(key.clone(), hash), certificate.as_ref().clone()).await,
            Self::Agent { socket, identity } => {
                let failure = |source| SshError::Agent { host: state.host.to_string(), user: user.to_owned(), source: Box::new(source) };
                let mut agent = connect_agent(socket.as_deref()).await.map_err(|source| failure(source.into()))?;
                if let Some(binding) = handle.agent_session_binding() {
                    let bound = agent.bind_session(binding, false).await.or_else(|refusal| matches!(refusal, russh::keys::Error::AgentFailure).ok_or(refusal));
                    bound.map_err(|source| failure(source.into()))?;
                }
                let signed = match identity.as_ref() {
                    AgentIdentity::PublicKey { key, .. } => handle.authenticate_publickey_with(user, key.clone(), hash, &mut agent).await,
                    AgentIdentity::Certificate { certificate, .. } => handle.authenticate_certificate_with(user, certificate.clone(), hash, &mut agent).await,
                };
                match signed {
                    Err(russh::AgentAuthError::Send(_)) => Err(russh::Error::SendError),
                    signed => Ok(signed.map_err(failure)?),
                }
            }
        };
        let refusal = |partial| SshError::Login { host: state.host.to_string(), user: user.to_owned(), partial };
        match state.check(answer).await? {
            AuthResult::Success => Ok(()),
            AuthResult::Failure { remaining_methods, partial_success: partial } if partial || !remaining_methods.is_empty() => Err(refusal(partial)),
            AuthResult::Failure { .. } => Err(match state.disconnected().await {
                SshError::Disconnected { source, .. } if matches!(source.as_ref(), SshError::Ssh(error) if matches!(error.as_ref(), russh::Error::NoAuthMethod)) => refusal(false),
                ended => ended,
            }),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn private_key(key: &SecretString, passphrase: Option<&SecretString>) -> Result<PrivateKey, SshError> {
    decode_secret_key(key.expose_secret(), passphrase.map(ExposeSecret::expose_secret)).map_err(|source| SshError::PrivateKey { source: Box::new(source) })
}

pub fn public_key(text: &str) -> Result<PublicKey, SshError> { PublicKey::from_openssh(text).map_err(|source| SshError::PublicKey { text: text.to_owned(), source: Box::new(source) }) }

async fn connect_agent(socket: Option<&Path>) -> Result<AgentClient<UnixStream>, russh::keys::Error> {
    match socket {
        Some(path) => AgentClient::connect_uds(path).await,
        None => AgentClient::connect_env().await,
    }
}
