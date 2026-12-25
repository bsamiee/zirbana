use core::time::Duration;
use std::env::VarError;
use std::sync::Arc;

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use zirbana::errors::InvalidValue;
use zirbana::machine::Ssh;
use zirbana::names::{Host, UserName};
use zirbana_ssh::authentication::Auth;
use zirbana_ssh::host_keys::HostKeyPolicy;
use zirbana_ssh::{Client, ClientConfig, SshError};

#[derive(Debug, thiserror::Error)]
pub(super) enum Untried {
    #[error("`{name}` is unset or not Unicode")]
    Unset { name: &'static str, source: VarError },
    #[error(transparent)]
    Host(#[from] InvalidValue),
    #[error(transparent)]
    Key(#[from] russh::keys::ssh_key::Error),
    #[error(transparent)]
    Ssh(#[from] SshError),
}

pub(super) async fn machine() -> Result<Client, Untried> {
    let variable = |name| std::env::var(name).map_err(|source| Untried::Unset { name, source });
    let host = Host::try_new(variable("ZIRBANA_TRIAL_MACHINE")?)?;
    let key = PublicKey::from_openssh(&variable("ZIRBANA_TRIAL_HOST_KEY")?)?;
    let identity = Auth::Key(Arc::new(PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?));
    let options = ClientConfig::new(host.as_ref().into(), Ssh::default_port(), UserName::default().as_ref().into(), identity, HostKeyPolicy { keys: vec![key], ..HostKeyPolicy::default() });
    Ok(Client::open(ClientConfig { timeout: Some(Duration::from_secs(30)), ..options }).await?)
}
