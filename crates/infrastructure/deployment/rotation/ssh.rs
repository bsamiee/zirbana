use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use futures::future::OptionFuture;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tokio::time::timeout;
use zirbana::machine::{Identity, Machine, Reach};
use zirbana::names::UserName;
use zirbana::reference::{Address, Id, Kind};
use zirbana_compute::{KeyAuthority, KeyChange, LoginKey};
use zirbana_filesystem::replacement::{Content, Placement};
use zirbana_ssh::authentication::{Auth, private_key};
use zirbana_ssh::authorized_keys::{AuthorizedKeys, Grant};
use zirbana_ssh::keys::agent::AgentIdentity;
use zirbana_ssh::keys::ssh_key::{self, LineEnding};
use zirbana_ssh::keys::{Algorithm, PrivateKey, PublicKey};
use zirbana_ssh::{Client, ClientConfig, SshError, wait_for_login};

use super::{Selection, is_silent, keeps};
use crate::DeploymentError;
use crate::host::each;
use crate::machines::aliases::Aliases;
use crate::machines::connections::ManagedKey;
use crate::machines::servers::unsupported;
use crate::operator::{Claimed, Operator};
use crate::services::credentials::Change;
use crate::state::Snapshot;
use crate::state::work::rotation::{Authorization, Direction, KeyLogin, Keys};

// --- [TYPES] ---------------------------------------------------------------------------

enum Preparation {
    Replaced(Box<Keys>),
    Kept(String),
    Silent,
}

struct Host<'run> {
    operator: &'run Operator<'run>,
    state: &'run Snapshot,
    machine: &'run Machine,
    client: Client,
}

impl Host<'_> {
    async fn supplied<T>(
        &self,
        effect: impl AsyncFnOnce(&dyn zirbana_compute::Compute, &zirbana_accounts::Observation<zirbana_compute::machines::Machine>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let server = self.operator.server(self.machine, self.state.into()).await?.ok_or_else(|| unsupported(self.machine, "its supplier has no recorded machine"))?;
        let account = self.operator.accounts.compute(&self.machine.capacity, None).await?;
        effect(account.compute(), &server).await
    }

    async fn authorized(&self) -> Result<[(PathBuf, AuthorizedKeys); 2], DeploymentError> {
        let host = zirbana_machine::Machine::from(self.client.clone());
        let folder = host.home().await?.join(".ssh");
        let files = [folder.join("authorized_keys"), folder.join("authorized_keys2")];
        let mut held = host.contents::<Vec<u8>>(files.iter().map(PathBuf::as_path)).await?;
        Ok(files.map(|path| {
            let keys = held.remove(&path).unwrap_or_default().into();
            (path, keys)
        }))
    }

    async fn revise(&self, edit: impl Fn(usize, &AuthorizedKeys) -> AuthorizedKeys) -> Result<Vec<AuthorizedKeys>, DeploymentError> {
        let files = self.authorized().await?;
        let revised = files.iter().enumerate().map(|(index, (_, keys))| edit(index, keys)).collect::<Vec<_>>();
        let changes = iter::zip(&revised, files).filter(|(next, (_, keys))| *next != keys);
        let placements = changes.map(|(next, (path, _))| Placement { path, content: Content::file(next.clone(), 0o600) });
        zirbana_machine::Machine::from(self.client.clone()).place(placements).await?;
        Ok(revised)
    }

    fn public_key(&self, login: &KeyLogin) -> Result<PublicKey, DeploymentError> { PublicKey::from_openssh(&login.public).map_err(|error| unsupported(self.machine, error.to_string())) }

    async fn auth(&self, login: &KeyLogin) -> Result<Option<Auth>, DeploymentError> {
        let connection = &self.machine.connection;
        match (&login.private, &connection.identity) {
            (Some(private), _) => Ok(Some(Auth::Key(Arc::new(private_key(private, None)?)))),
            (None, Some(Identity::Agent { socket, .. })) => match Auth::agent(socket.as_deref().map(Path::new), Some(&self.public_key(login)?), connection.timeout.into()).await {
                Ok(auth) => Ok(Some(auth)),
                Err(error) => {
                    tracing::warn!(machine = %self.machine.id, error = %Report::new(error), "could not try the former SSH key, as the agent no longer offers it");
                    Ok(None)
                }
            },
            (None, _) => Ok(None),
        }
    }

    async fn sign_in(&self, auth: Auth) -> Result<(), SshError> {
        Client::open(ClientConfig { auth, ..self.client.config().clone() }).await?.disconnect().await;
        Ok(())
    }

    async fn end(&self, login: &KeyLogin, patience: Option<Duration>) -> Result<(), DeploymentError> {
        let ending = self.public_key(login)?;
        self.revise(|_, keys| keys.without(&ending)).await?;
        let Some(auth) = self.auth(login).await? else { return Ok(()) };
        let refusing = async || match self.sign_in(auth.clone()).await {
            Err(error) if error.is_login_refused() => Ok(()),
            Err(error) => Err(error.into()),
            Ok(()) => Err(unsupported(self.machine, "the former key still logs in through another authorization source")),
        };
        let delays = ExponentialBuilder::default().with_min_delay(Duration::from_secs(1)).with_max_delay(Duration::from_secs(15)).without_max_times();
        let settling = patience.map(|patience| timeout(patience, refusing.retry(delays).when(|error| matches!(error, DeploymentError::Unsupported { .. }))));
        match OptionFuture::from(settling).await {
            Some(Ok(settled)) => settled,
            Some(Err(_)) | None => refusing().await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Selection<'_> {
    pub(super) async fn keys(&self) -> Result<(BTreeMap<Id<{ Kind::Machine }>, Keys>, BTreeMap<Address, String>, BTreeSet<Id<{ Kind::Machine }>>), DeploymentError> {
        let (operator, state) = (self.operator, self.state);
        let machines = operator.environment.machines.iter().filter(|machine| self.includes(&Address::from(&machine.id)) && state.hosts.contains_key(&machine.id)).collect::<Vec<_>>();
        let aliases = OptionFuture::from(machines.first().map(|_| Aliases::read(operator, state))).await.transpose().map_err(|error| Report::new(error).to_string());
        let shared = |machine: &Machine, user: Option<&UserName>| match &aliases {
            Ok(aliases) => aliases.as_ref()?.sharing(machine.id.name(), user),
            Err(error) => Some(format!("could not read the servers of other environments: {error}")),
        };
        let preparing = each(machines, operator.run.parallel, async |machine| {
            if let Some(reason) = self.exemption(&machine.id).or_else(|| shared(machine, state.enrolled_user(machine).as_ref())) {
                return Ok((machine.id.clone(), Preparation::Kept(reason)));
            }
            let client = match operator.client(machine, state).await {
                Err(error) if is_silent(&error) => {
                    tracing::warn!(machine = %machine.id, error = %Report::new(error), "a machine does not answer, so it keeps its credentials");
                    return Ok((machine.id.clone(), Preparation::Silent));
                }
                opened => opened?,
            };
            let user = client.config().user.parse::<UserName>()?;
            let prepared = match shared(machine, Some(&user)) {
                Some(reason) => Preparation::Kept(reason),
                None => Keys::prepare(&Host { operator, state, machine, client }, user).await?,
            };
            Ok::<_, DeploymentError>((machine.id.clone(), prepared))
        });
        let (mut replaced, mut kept, mut silent) = (BTreeMap::new(), BTreeMap::new(), BTreeSet::new());
        for (machine, prepared) in DeploymentError::collected(preparing.await)? {
            let address = Address::from(&machine);
            match prepared {
                Preparation::Replaced(keys) => {
                    kept.extend(matches!(keys.former, Authorization::Certificate).then(|| (address, "its certificate issuer owns revocation of the original login".to_owned())));
                    replaced.insert(machine, *keys);
                }
                Preparation::Kept(reason) => drop(kept.insert(address, reason)),
                Preparation::Silent => {
                    silent.insert(machine);
                    kept.insert(address, keeps("silent"));
                }
            }
        }
        Ok((replaced, kept, silent))
    }
}

impl Keys {
    async fn prepare(host: &Host<'_>, user: UserName) -> Result<Preparation, DeploymentError> {
        let Host { state, machine, client, .. } = host;
        let failure = |error: ssh_key::Error| unsupported(machine, format!("could not prepare a client key: {error}"));
        let authenticated = client.config().auth.public_key();
        let public = authenticated.to_openssh().map_err(failure)?;
        let authority = match machine.reach() {
            Reach::Created(_) | Reach::Found(_) => {
                let key = LoginKey { user: &client.config().user, public: &public };
                host.supplied(async |account, instance| Ok(account.key_authority(instance, key).await?)).await?
            }
            Reach::Direct(..) | Reach::Priced => KeyAuthority::Guest,
        };
        let login = match &client.config().auth {
            Auth::Key(key) => Some(KeyLogin { public, private: Some(key.to_openssh(LineEnding::LF).map_err(failure)?.as_str().into()) }),
            Auth::Agent { identity, .. } if matches!(identity.as_ref(), AgentIdentity::PublicKey { .. }) => Some(KeyLogin { public, private: None }),
            Auth::Certificate { .. } | Auth::Agent { .. } => None,
        };
        let former = match (authority, login) {
            (KeyAuthority::Shared, _) => return Ok(Preparation::Kept("its provider governs the key through OS Login, inherited project metadata, or an expiring entry".to_owned())),
            (KeyAuthority::Machine | KeyAuthority::Guest, None) => Authorization::Certificate,
            (KeyAuthority::Machine, Some(login)) => Authorization::Metadata(login),
            (KeyAuthority::Guest, Some(login)) => {
                let is_listed = host.authorized().await?.iter().any(|(_, keys)| keys.grants(&authenticated).next().is_some());
                if !is_listed {
                    return Ok(Preparation::Kept("the existing key comes from an authorization source outside the user's OpenSSH key files".to_owned()));
                }
                Authorization::Guest(login)
            }
        };
        let next = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519).map_err(failure)?;
        let successor = ManagedKey::new(machine, user, next.to_openssh(LineEnding::LF).map_err(failure)?.as_str().into())?;
        let keys = Self { host: state.hosts.get(&machine.id).cloned(), former, recorded: state.ssh_keys.get(machine.id.name()).cloned(), successor };
        Ok(Preparation::Replaced(Box::new(keys)))
    }

    pub(super) async fn change(&self, claimed: &Claimed<'_>, state: &Snapshot, machine: &Machine, change: Change) -> Result<(), DeploymentError> {
        let host = Host { operator: claimed, state, machine, client: claimed.client(machine, state).await? };
        claimed.claim.admit().await?;
        (self.successor.accepts(machine) && &*host.client.config().user == self.successor.user.as_ref()).ok_or_else(|| unsupported(machine, "the SSH login changed during rotation"))?;
        let next = private_key(&self.successor.secret, None)?;
        let public = next.public_key().to_openssh().map_err(|error| unsupported(machine, error.to_string()))?;
        let Change::End(direction) = change else { return self.issue(&host, next, &public).await };
        let is_next = host.client.config().auth.public_key().key_data() == next.public_key().key_data();
        (is_next == (direction == Direction::Forward)).ok_or_else(|| unsupported(machine, "the SSH key that stays is not the active one"))?;
        let successor = KeyLogin { public, private: Some(self.successor.secret.clone()) };
        let (ending, is_supplied) = match (&self.former, direction) {
            (Authorization::Certificate, Direction::Forward) => return Ok(()),
            (Authorization::Guest(former), Direction::Forward) => (former, false),
            (Authorization::Metadata(former), Direction::Forward) => (former, true),
            (Authorization::Certificate | Authorization::Guest(_), Direction::Back) => (&successor, false),
            (Authorization::Metadata(_), Direction::Back) => (&successor, true),
        };
        if is_supplied {
            self.change_metadata(&host, KeyChange::Revoke(LoginKey { user: self.successor.user.as_ref(), public: &ending.public })).await?;
        }
        host.end(ending, is_supplied.then(|| machine.connection.timeout.into())).await
    }

    async fn change_metadata(&self, host: &Host<'_>, change: KeyChange<'_>) -> Result<(), DeploymentError> {
        host.supplied(async |account, instance| Ok(account.change_key(instance, change).await?)).await
    }

    async fn issue(&self, host: &Host<'_>, next: PrivateKey, public: &str) -> Result<(), DeploymentError> {
        let former = match &self.former {
            Authorization::Certificate => None,
            Authorization::Guest(login) => Some(host.public_key(login)?),
            Authorization::Metadata(_) => {
                self.change_metadata(host, KeyChange::Authorize(LoginKey { user: self.successor.user.as_ref(), public })).await?;
                let auth = Auth::Key(Arc::new(next));
                let verified = wait_for_login(host.machine.connection.timeout.into(), || host.sign_in(auth.clone()), SshError::is_login_refused).await;
                return verified.map_err(|error| DeploymentError::from(error).during("sign in with the replacement metadata key"));
            }
        };
        let key = next.public_key();
        let files = host.revise(|index, keys| match &former {
            Some(former) => keys.with(key, keys.grants(former)),
            None => keys.with(key, (index == 0).then(Grant::default)),
        });
        let is_listed = files.await?.iter().any(|keys| keys.grants(key).next().is_some());
        is_listed.ok_or_else(|| unsupported(host.machine, "the current login key is outside the user's OpenSSH authorized key files"))?;
        Ok(host.sign_in(Auth::Key(Arc::new(next))).await?)
    }
}
