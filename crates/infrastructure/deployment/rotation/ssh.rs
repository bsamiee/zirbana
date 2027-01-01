use std::collections::BTreeMap;
use std::error::Report;
use std::path::Path;
use std::sync::Arc;

use futures::future::OptionFuture;
use itertools::{Either, Itertools, chain};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use zirbana::machine::{Identity, Machine, Reach};
use zirbana::names::UserName;
use zirbana::reference::{Address, Id, Kind};
use zirbana_accounts::Observation;
use zirbana_compute::{Compute, KeyAuthority, KeyChange, LoginKey, machines};
use zirbana_filesystem::replacement::Content;
use zirbana_ssh::authentication::{Auth, private_key};
use zirbana_ssh::authorized_keys::{AuthorizedKeys, Grant};
use zirbana_ssh::keys::agent::AgentIdentity;
use zirbana_ssh::keys::ssh_key::{self, LineEnding};
use zirbana_ssh::keys::{Algorithm, PrivateKey, PublicKey};
use zirbana_ssh::{Client, ClientConfig, SshError, wait_for_login};

use super::{Selection, silence};
use crate::host::each;
use crate::machines::aliases::Aliases;
use crate::machines::servers::unsupported;
use crate::operator::{Claimed, Operator};
use crate::services::credentials::Change;
use crate::state::Snapshot;
use crate::state::logins::{Direction, ManagedKey};
use crate::state::work::rotation::{KeyLogin, Keys};
use crate::{DeploymentError, during};

// --- [TYPES] ---------------------------------------------------------------------------

struct Host<'run> {
    operator: &'run Operator<'run>,
    state: &'run Snapshot,
    machine: &'run Machine,
    client: Client,
}

impl Host<'_> {
    fn public_key(&self, login: &KeyLogin) -> Result<PublicKey, DeploymentError> { PublicKey::from_openssh(&login.public).map_err(|error| unsupported(self.machine, error)) }

    async fn supplier(&self) -> Result<(Arc<dyn Compute>, Observation<machines::Machine>), DeploymentError> {
        let server = self.operator.server(self.machine, self.state.into()).await?.ok_or_else(|| unsupported(self.machine, "its supplier has no recorded machine"))?;
        Ok((self.operator.accounts.compute(&self.machine.capacity, None).await?, server))
    }

    async fn change_key(&self, change: KeyChange<'_>) -> Result<(), DeploymentError> {
        let (account, server) = self.supplier().await?;
        Ok(account.change_key(&server, change).await?)
    }

    async fn revise(&self, key: &PublicKey, revision: impl Fn(usize, &AuthorizedKeys) -> AuthorizedKeys) -> Result<bool, DeploymentError> {
        let host = zirbana_machine::Machine::from(self.client.clone());
        let folder = host.home().await?.join(".ssh");
        let files = ["authorized_keys", "authorized_keys2"].map(|file| folder.join(file));
        let mut contents = host.contents::<Vec<u8>>(&files).await?;
        let files = files.into_iter().enumerate().map(|(index, path)| {
            let former = AuthorizedKeys::from(contents.remove(&path).unwrap_or_default());
            (path, revision(index, &former), former)
        });
        let files = files.collect::<Vec<_>>();
        let is_listed = files.iter().any(|(_, keys, _)| keys.grants(key).next().is_some());
        let changed = files.into_iter().filter(|(_, keys, former)| keys != former);
        host.place(changed.map(|(path, keys, _)| (path, Content::file(keys, 0o600)))).await?;
        Ok(is_listed)
    }

    async fn auth(&self, login: &KeyLogin) -> Result<Option<Auth>, DeploymentError> {
        let connection = &self.machine.connection;
        match (&login.private, &connection.identity) {
            (Some(private), _) => Ok(Some(private_key(private, None)?.into())),
            (None, Some(Identity::Agent { socket, .. })) => {
                let offered = Auth::agent(socket.as_deref().map(Path::new), Some(&self.public_key(login)?), connection.timeout.into()).await;
                Ok(offered.inspect_err(|error| tracing::warn!(machine = %self.machine.id, error = %Report::new(error), "could not try the former SSH key, as the agent no longer offers it")).ok())
            }
            (None, _) => Ok(None),
        }
    }

    async fn sign_in(&self, auth: Auth) -> Result<(), SshError> {
        Client::open(ClientConfig { auth, ..self.client.config().clone() }).await?.disconnect().await;
        Ok(())
    }

    async fn end(&self, login: &KeyLogin, is_supplied: bool) -> Result<(), DeploymentError> {
        let ending = self.public_key(login)?;
        self.revise(&ending, |_, keys| keys.without(&ending)).await?;
        let Some(auth) = self.auth(login).await? else { return Ok(()) };
        let refusing = async || match self.sign_in(auth.clone()).await {
            Err(error) if error.is_login_refused() => Ok(()),
            Err(error) => Err(error.into()),
            Ok(()) => Err(unsupported(self.machine, "the former key still logs in through another authorization source")),
        };
        wait_for_login(self.machine.connection.timeout.into(), refusing, |error: &DeploymentError| is_supplied && error.find::<SshError>().is_none()).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Selection<'_> {
    pub(super) async fn keys(&self) -> Result<(BTreeMap<Id<{ Kind::Machine }>, Keys>, BTreeMap<Address, String>, BTreeMap<Id<{ Kind::Machine }>, String>), DeploymentError> {
        let (operator, state) = (self.operator, self.state);
        let machines = operator.environment.machines.iter().filter(|machine| self.includes(&Address::from(&machine.id)) && state.hosts.contains_key(&machine.id)).collect::<Vec<_>>();
        let aliases = OptionFuture::from(machines.first().map(|_| Aliases::read(operator, state))).await.transpose();
        let shared = |machine: &Machine, user: Option<&UserName>| match &aliases {
            Ok(aliases) => aliases.as_ref()?.sharing(machine.id.name(), user),
            Err(error) => Some(format!("could not read the servers of other environments: {error}")),
        };
        let prepare = async |machine: &Machine| {
            if let Some(reason) = self.exemption(&machine.id).or_else(|| shared(machine, state.enrolled_user(machine).as_ref())) {
                return Ok(Err(reason));
            }
            let client = operator.client(machine, state).await?;
            let user = client.config().user.parse::<UserName>()?;
            match shared(machine, Some(&user)) {
                Some(reason) => Ok(Err(reason)),
                None => Keys::prepare(&Host { operator, state, machine, client }, user).await,
            }
        };
        let prepared = each(machines, operator.run.parallel, async |machine| (&machine.id, prepare(machine).await)).await;
        let (silent, answered): (BTreeMap<_, _>, Vec<_>) = prepared.into_iter().partition_map(|(machine, prepared)| match prepared {
            Err(error) if let Some(reason) = silence(&error) => Either::Left((machine.clone(), reason)),
            answered => Either::Right(answered.map(|prepared| prepared.map(|keys| (machine.clone(), keys)).map_err(|reason| (machine, reason)))),
        });
        let (replaced, kept): (BTreeMap<_, _>, Vec<_>) = DeploymentError::collected::<_, Vec<_>>(answered)?.into_iter().partition_result();
        let certified = replaced.iter().filter(|(_, keys)| keys.former.is_none()).map(|(machine, _)| (machine, "its certificate issuer owns revocation of the original login".to_owned()));
        let kept = chain!(kept, certified, silent.iter().map(|(machine, reason)| (machine, reason.clone())));
        let kept = kept.map(|(machine, reason)| (Address::from(machine), reason)).collect();
        Ok((replaced, kept, silent))
    }
}

impl Keys {
    pub(super) async fn change(&self, claimed: &Claimed<'_>, state: &Snapshot, machine: &Machine, (change, direction): (Change, Direction)) -> Result<(), DeploymentError> {
        let host = Host { operator: claimed, state, machine, client: claimed.client(machine, state).await? };
        claimed.claim.admit().await?;
        (self.successor.accepts(machine) && &*host.client.config().user == self.successor.user.as_ref()).ok_or_else(|| unsupported(machine, "the SSH login changed during rotation"))?;
        let next = private_key(&self.successor.secret, None)?;
        let public = next.public_key().to_openssh().map_err(|error| unsupported(machine, error))?;
        if change == Change::Issue {
            return self.issue(&host, next, &public).await;
        }
        let is_next = host.client.config().auth.public_key().key_data() == next.public_key().key_data();
        (is_next == (direction == Direction::Forward)).ok_or_else(|| unsupported(machine, "the SSH key that stays is not the active one"))?;
        let ending = match direction {
            Direction::Forward => self.former.clone(),
            Direction::Back => Some(KeyLogin { public, private: Some(self.successor.secret.clone()) }),
        };
        let Some(ending) = ending else { return Ok(()) };
        if self.is_supplied {
            host.change_key(KeyChange::Revoke(LoginKey { user: self.successor.user.as_ref(), public: &ending.public })).await?;
        }
        host.end(&ending, self.is_supplied).await
    }

    async fn prepare(host: &Host<'_>, user: UserName) -> Result<Result<Self, String>, DeploymentError> {
        let Host { state, machine, client, .. } = host;
        let failure = |error: ssh_key::Error| unsupported(machine, format!("could not prepare a client key: {error}"));
        let authenticated = client.config().auth.public_key();
        let public = authenticated.to_openssh().map_err(failure)?;
        let authority = match machine.reach() {
            Reach::Created(_) | Reach::Found(_) => {
                let (account, server) = host.supplier().await?;
                account.key_authority(&server, LoginKey { user: &client.config().user, public: &public }).await?
            }
            Reach::Direct(..) | Reach::Priced => KeyAuthority::Guest,
        };
        let former = match &client.config().auth {
            Auth::Key(key) => Some(KeyLogin { public, private: Some(SecretString::from(key.to_openssh(LineEnding::LF).map_err(failure)?.as_str()).into()) }),
            Auth::Agent { identity, .. } if matches!(identity.as_ref(), AgentIdentity::PublicKey { .. }) => Some(KeyLogin { public, private: None }),
            Auth::Certificate { .. } | Auth::Agent { .. } => None,
        };
        let is_supplied = match authority {
            KeyAuthority::Shared | KeyAuthority::Account(_) => return Ok(Err("its provider governs the key through OS Login, inherited project metadata, or an expiring entry".to_owned())),
            KeyAuthority::Machine => former.is_some(),
            KeyAuthority::Guest => {
                if former.is_some() && !host.revise(&authenticated, |_, keys| keys.clone()).await? {
                    return Ok(Err("the existing key comes from an authorization source outside the user's OpenSSH key files".to_owned()));
                }
                false
            }
        };
        let next = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519).map_err(failure)?;
        let successor = ManagedKey::new(machine, user, next.to_openssh(LineEnding::LF).map_err(failure)?.as_str().into())?;
        Ok(Ok(Self { host: state.hosts.get(&machine.id).cloned(), former, is_supplied, recorded: state.ssh_keys.get(machine.id.name()).cloned(), successor }))
    }

    async fn issue(&self, host: &Host<'_>, next: PrivateKey, public: &str) -> Result<(), DeploymentError> {
        if self.is_supplied {
            host.change_key(KeyChange::Authorize(LoginKey { user: self.successor.user.as_ref(), public })).await?;
            let auth = Auth::from(next);
            let verified = wait_for_login(host.machine.connection.timeout.into(), || host.sign_in(auth.clone()), SshError::is_login_refused).await;
            return verified.map_err(during("sign in with the replacement metadata key"));
        }
        let (key, former) = (next.public_key(), self.former.as_ref().map(|login| host.public_key(login)).transpose()?);
        let revising = host.revise(key, |index, keys| match &former {
            Some(former) => keys.with(key, keys.grants(former)),
            None => keys.with(key, (index == 0).then(Grant::default)),
        });
        revising.await?.ok_or_else(|| unsupported(host.machine, "the current login key is outside the user's OpenSSH authorized key files"))?;
        Ok(host.sign_in(next.into()).await?)
    }
}
