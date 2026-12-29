use core::{iter, time::Duration};
use std::error::Report;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::agent::AgentIdentity;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio::time::timeout;
use zirbana::machine::{Identity, Machine, Reach};
use zirbana_compute::inventory::{KeyAuthority, LoginKey};
use zirbana_filesystem::replacement::{Content, Placement};
use zirbana_machine::commands::Privilege;
use zirbana_provisioning::outputs::Exposed;
use zirbana_ssh::authentication::{Auth, private_key};
use zirbana_ssh::authorized_keys::{AuthorizedKeys, Grant};
use zirbana_ssh::{Client, SshError, wait_for_login};

use super::Change;
use crate::DeploymentError;
use crate::machines::connections::{Connections, ManagedKey};
use crate::machines::servers::unsupported;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    public: String,
    #[serde_as(serialize_as = "Option<Exposed>")]
    private: Option<SecretString>,
}

impl Login {
    fn key(&self, machine: &Machine) -> Result<PublicKey, DeploymentError> { PublicKey::from_openssh(&self.public).map_err(|error| unsupported(machine, error.to_string())) }

    async fn auth(&self, machine: &Machine) -> Result<Option<Auth>, DeploymentError> {
        match (&self.private, &machine.connection.identity) {
            (Some(private), _) => Ok(Some(Auth::Key(Arc::new(private_key(private, None)?)))),
            (None, Some(Identity::Agent { socket, .. })) => match Auth::agent(socket.as_deref().map(Path::new), Some(&self.public), machine.connection.timeout.into()).await {
                Ok(auth) => Ok(Some(auth)),
                Err(error) => {
                    tracing::warn!(machine = %machine.id, error = %Report::new(error), "could not try the former SSH key, as the agent no longer offers it");
                    Ok(None)
                }
            },
            (None, _) => Ok(None),
        }
    }

    async fn retire(&self, machine: &Machine, successor: &Client) -> Result<(), DeploymentError> {
        let former = self.key(machine)?;
        revise(&successor.clone().into(), |_, keys| keys.without(&former)).await?;
        match self.auth(machine).await? {
            Some(auth) => require_refusal(machine, successor, &auth).await,
            None => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum Authorization {
    Certificate,
    Guest(Login),
    Metadata(Login),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Keys {
    former: Authorization,
    pub(super) recorded: Option<ManagedKey>,
    pub(super) successor: ManagedKey,
}

impl Keys {
    pub(super) async fn prepare(machine: &Machine, opened: &Client, connections: &Connections<'_>, state: &Snapshot) -> Result<Result<Self, &'static str>, DeploymentError> {
        let failure = |error: russh::keys::ssh_key::Error| unsupported(machine, format!("could not prepare a client key: {error}"));
        let authenticated = opened.auth().public_key();
        let public = authenticated.to_openssh().map_err(failure)?;
        let authority = match machine.reach() {
            Reach::Created(_) | Reach::Found(_) => {
                let key = LoginKey { user: opened.user(), public: &public };
                supplier(machine, connections, state, async |account, instance| Ok(account.key_authority(instance, key).await?)).await?
            }
            Reach::Direct(..) | Reach::Priced => KeyAuthority::Guest,
        };
        let login = match opened.auth() {
            Auth::Key(key) => Some(Login { public, private: Some(key.to_openssh(LineEnding::LF).map_err(failure)?.as_str().into()) }),
            Auth::Agent { identity, .. } if matches!(identity.as_ref(), AgentIdentity::PublicKey { .. }) => Some(Login { public, private: None }),
            Auth::Certificate { .. } | Auth::Agent { .. } => None,
        };
        let former = match (authority, login) {
            (KeyAuthority::Shared, _) => return Ok(Err("its provider governs the key through OS Login, inherited project metadata, or an expiring entry")),
            (KeyAuthority::Machine | KeyAuthority::Guest, None) => Authorization::Certificate,
            (KeyAuthority::Machine, Some(login)) => Authorization::Metadata(login),
            (KeyAuthority::Guest, Some(login)) => {
                let host = zirbana_machine::Machine::from(opened.clone());
                let files = authorized(&host).await?;
                if !files.iter().any(|(_, keys)| keys.grants(&authenticated).next().is_some()) {
                    return Ok(Err("the existing key comes from an authorization source outside the user's OpenSSH key files"));
                }
                Authorization::Guest(login)
            }
        };
        let next = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519).map_err(failure)?;
        let successor = ManagedKey::new(machine, opened.user().parse()?, next.to_openssh(LineEnding::LF).map_err(failure)?.as_str().into())?;
        Ok(Ok(Self { former, recorded: state.ssh_keys.get(machine.id.name()).cloned(), successor }))
    }

    pub(super) const fn has_external_certificate(&self) -> bool { matches!(self.former, Authorization::Certificate) }

    pub(super) async fn change(&self, machine: &Machine, opened: &Client, connections: &Connections<'_>, state: &Snapshot, change: Change) -> Result<(), DeploymentError> {
        (self.successor.accepts(machine) && opened.user() == self.successor.user.as_ref()).ok_or_else(|| unsupported(machine, "the SSH login changed during rotation"))?;
        let next = private_key(&self.successor.secret, None)?;
        match change {
            Change::Issue => self.issue(machine, opened, connections, state, next).await,
            Change::Retire => {
                (opened.auth().public_key().key_data() == next.public_key().key_data()).ok_or_else(|| unsupported(machine, "the replacement SSH key is not active"))?;
                let login = match &self.former {
                    Authorization::Certificate => return Ok(()),
                    Authorization::Guest(login) => login,
                    Authorization::Metadata(login) => {
                        self.leave_metadata(machine, opened, connections, state, login).await?;
                        login
                    }
                };
                login.retire(machine, opened).await
            }
            Change::Withdraw => {
                (opened.auth().public_key().key_data() != next.public_key().key_data()).ok_or_else(|| unsupported(machine, "the former SSH key is not active again"))?;
                let public = next.public_key().to_openssh().map_err(|error| unsupported(machine, error.to_string()))?;
                let login = Login { public, private: Some(self.successor.secret.clone()) };
                if let Authorization::Metadata(_) = &self.former {
                    self.leave_metadata(machine, opened, connections, state, &login).await?;
                }
                login.retire(machine, opened).await
            }
        }
    }

    async fn leave_metadata(&self, machine: &Machine, opened: &Client, connections: &Connections<'_>, state: &Snapshot, login: &Login) -> Result<(), DeploymentError> {
        self.place(machine, connections, state, &login.public, Change::Retire).await?;
        let Some(auth) = login.auth(machine).await? else { return Ok(()) };
        let trying = async || require_refusal(machine, opened, &auth).await;
        let delays = ExponentialBuilder::default().with_min_delay(Duration::from_secs(1)).with_max_delay(Duration::from_secs(15)).without_max_times();
        let refused = trying.retry(delays).when(|error| matches!(error, DeploymentError::Unsupported { .. }));
        timeout(machine.connection.timeout.into(), refused).await.unwrap_or(Ok(()))
    }

    async fn issue(&self, machine: &Machine, opened: &Client, connections: &Connections<'_>, state: &Snapshot, next: PrivateKey) -> Result<(), DeploymentError> {
        let public = next.public_key();
        let former = match &self.former {
            Authorization::Certificate => None,
            Authorization::Guest(login) => Some(login.key(machine)?),
            Authorization::Metadata(_) => {
                self.place(machine, connections, state, &public.to_string(), Change::Issue).await?;
                let auth = Auth::Key(Arc::new(next));
                let is_early = |error: &SshError| matches!(error, SshError::Login { partial: false, .. });
                let verified = wait_for_login(machine.connection.timeout.into(), || opened.authenticate(auth.clone()), is_early).await;
                verified.map_err(|error| DeploymentError::from(error).during("sign in with the replacement metadata key"))?.disconnect().await;
                return Ok(());
            }
        };
        let host = opened.clone().into();
        let files = revise(&host, |index, keys| match &former {
            Some(former) => keys.with(public, keys.grants(former)),
            None => keys.with(public, (index == 0).then(Grant::default)),
        });
        files.await?.iter().any(|keys| keys.grants(public).next().is_some()).ok_or_else(|| unsupported(machine, "the current login key is outside the user's OpenSSH authorized key files"))?;
        opened.authenticate(Auth::Key(Arc::new(next))).await?.disconnect().await;
        Ok(())
    }

    async fn place(&self, machine: &Machine, connections: &Connections<'_>, state: &Snapshot, public: &str, change: Change) -> Result<(), DeploymentError> {
        supplier(machine, connections, state, async |account, instance| {
            let key = LoginKey { user: self.successor.user.as_ref(), public };
            Ok(account.place_key(instance, key, change == Change::Issue).await?)
        })
        .await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn require_refusal(machine: &Machine, successor: &Client, former: &Auth) -> Result<(), DeploymentError> {
    match successor.authenticate(former.clone()).await {
        Err(SshError::Login { partial: false, .. }) => Ok(()),
        Err(error) => Err(error.into()),
        Ok(session) => {
            session.disconnect().await;
            Err(unsupported(machine, "the former key still logs in through another authorization source"))
        }
    }
}

async fn supplier<T>(
    machine: &Machine,
    connections: &Connections<'_>,
    state: &Snapshot,
    effect: impl AsyncFnOnce(&dyn zirbana_compute::inventory::Compute, &zirbana_accounts::Observation<zirbana_compute::machines::Machine>) -> Result<T, DeploymentError>,
) -> Result<T, DeploymentError> {
    let server = connections.server(machine, state.into()).await?.ok_or_else(|| unsupported(machine, "its supplier has no recorded machine"))?;
    let account = connections.accounts(machine).await?.compute(&machine.capacity, None).await?;
    effect(account.compute(), &server).await
}

async fn revise(host: &zirbana_machine::Machine, edit: impl Fn(usize, &AuthorizedKeys) -> AuthorizedKeys) -> Result<Vec<AuthorizedKeys>, DeploymentError> {
    let files = authorized(host).await?;
    let revised = files.iter().enumerate().map(|(index, (_, keys))| edit(index, keys)).collect::<Vec<_>>();
    let changes = iter::zip(&revised, files).filter(|(next, (_, keys))| *next != keys);
    let placements = changes.map(|(next, (path, _))| Placement { path, content: Content::file(next.clone(), 0o600) });
    host.place(placements, Privilege::User).await?;
    Ok(revised)
}

async fn authorized(host: &zirbana_machine::Machine) -> Result<[(PathBuf, AuthorizedKeys); 2], DeploymentError> {
    let home = host.exec(["printenv", "HOME"], &[], Privilege::User).await?;
    let folder = str::from_utf8(home.trim_ascii()).ok().filter(|path| Path::new(path).is_absolute()).ok_or_else(|| host.malformed("user home directory", None))?;
    let folder = Path::new(folder).join(".ssh");
    let files = [folder.join("authorized_keys"), folder.join("authorized_keys2")];
    let mut held = host.read_all(files.iter().map(PathBuf::as_path), Privilege::User).await?;
    Ok(files.map(|path| {
        let keys = held.remove(&path).unwrap_or_default().into();
        (path, keys)
    }))
}
