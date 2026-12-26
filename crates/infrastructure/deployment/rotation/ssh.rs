use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use backon::{ConstantBuilder, Retryable};
use itertools::Itertools;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::agent::AgentIdentity;
use russh::keys::ssh_key::{LineEnding, authorized_keys::Entry};
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use zirbana::machine::{Machine, Reach};
use zirbana::names::UserName;
use zirbana::reference::Address;
use zirbana_compute::inventory::{KeyAuthority, LoginKey};
use zirbana_machine::commands::Privilege;
use zirbana_provisioning::execution::Exposed;
use zirbana_ssh::authentication::{Auth, private_key};
use zirbana_ssh::{Client, SshError};
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::accounts::compute::provider;
use crate::machines::servers::{located, unsupported};
use crate::operator::Operator;
use crate::state::Snapshot;

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Keys {
    former: Option<String>,
    #[serde_as(serialize_as = "Option<Exposed>")]
    private: Option<SecretString>,
    #[serde(default)]
    metadata: bool,
    pub(super) successor: ManagedKey,
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManagedKey {
    identity: Fingerprint,
    pub(crate) user: UserName,
    #[serde_as(serialize_as = "Exposed")]
    pub(crate) secret: SecretString,
}

impl ManagedKey {
    pub(crate) fn accepts(&self, machine: &Machine) -> bool { Self::identity(machine).is_ok_and(|identity| identity == self.identity) }

    fn identity(machine: &Machine) -> Result<Fingerprint, serde_json::Error> { Fingerprint::of(&(&machine.connection.identity, crate::machines::connections::principal(machine))) }
}

impl PartialEq for ManagedKey {
    fn eq(&self, other: &Self) -> bool {
        use secrecy::ExposeSecret;

        self.identity == other.identity && self.user == other.user && self.secret.expose_secret() == other.secret.expose_secret()
    }
}

impl Keys {
    pub(super) fn generate(machine: &Machine, opened: &Client, auth: &Auth, private: Option<SecretString>) -> Result<Self, DeploymentError> {
        let failure = |error: russh::keys::ssh_key::Error| unsupported(machine, format!("could not generate a client key: {error}"));
        let public = match auth {
            Auth::Key(key) => Some(key.public_key()),
            Auth::Agent { identity, .. } => match identity.as_ref() {
                AgentIdentity::PublicKey { key, .. } => Some(key),
                AgentIdentity::Certificate { .. } => None,
            },
            Auth::Certificate { .. } => None,
        };
        let next = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519).map_err(failure)?;
        let successor = ManagedKey { identity: ManagedKey::identity(machine)?, user: opened.user().parse()?, secret: next.to_openssh(LineEnding::LF).map_err(failure)?.as_str().into() };
        Ok(Self { former: public.map(PublicKey::to_openssh).transpose().map_err(failure)?, private, metadata: false, successor })
    }

    pub(super) const fn has_external_certificate(&self) -> bool { self.former.is_none() }

    pub(super) async fn authorization(&mut self, machine: &Machine, opened: &Client, operator: &Operator<'_>, state: &Snapshot) -> Result<Option<&'static str>, DeploymentError> {
        let public = self.former.as_deref().unwrap_or_default();
        let authority = match machine.reach() {
            Reach::Created(_) | Reach::Found(_) =>
                supplier(machine, operator, state, async |account, instance| Ok(account.key_authority(instance, LoginKey { user: opened.user(), public }).await?)).await?,
            Reach::Direct(..) | Reach::Priced => KeyAuthority::Guest,
        };
        match authority {
            KeyAuthority::Machine => {
                self.metadata = true;
                Ok(None)
            }
            KeyAuthority::Shared => Ok(Some("its provider governs the key through OS Login, inherited project metadata, or an expiring entry")),
            KeyAuthority::Guest => {
                let Some(former) = self.public(machine)? else { return Ok(None) };
                let host = zirbana_machine::Machine::from(opened.clone());
                let (_, files) = authorized(&host).await?;
                let found = files.values().any(|held| entries(held, &former).next().is_some());
                Ok((!found).then_some("the existing key comes from an authorization source outside the user's OpenSSH key files"))
            }
        }
    }

    pub(super) async fn issue(&self, machine: &Machine, opened: &Client, operator: &Operator<'_>, state: &Snapshot) -> Result<(), DeploymentError> {
        let (former, next) = (self.public(machine)?, private_key(&self.successor.secret, None)?);
        let host = zirbana_machine::Machine::from(opened.clone());
        let successor = next.public_key().to_openssh().map_err(|error| unsupported(machine, error.to_string()))?;
        if self.metadata {
            self.place(machine, operator, state, &successor, true).await?;
            let auth = Auth::Key(Arc::new(next));
            let attempt = || opened.authenticate(auth.clone());
            let connecting = attempt.retry(ConstantBuilder::default().without_max_times()).when(|error| matches!(error, SshError::Login { partial: false, .. }));
            let verified =
                tokio::time::timeout(machine.connection.timeout.into(), connecting).await.map_err(|_| unsupported(machine, "the guest has yet to accept the replacement metadata key"))??;
            verified.disconnect().await;
            return Ok(());
        }
        let (paths, files) = authorized(&host).await?;
        let mut installed = false;
        for path in &paths {
            let held = files.get(path).map_or(&[][..], Vec::as_slice);
            let added = former.iter().flat_map(|key| entries(held, key)).map(|entry| {
                let options = entry.config_opts().as_str();
                if options.is_empty() { successor.clone() } else { format!("{options} {successor}") }
            });
            let enrolling = (former.is_none() && path == &paths[0]).then(|| successor.clone());
            let present = entries(held, next.public_key()).map(|entry| entry.config_opts().as_str().to_owned()).collect::<Vec<_>>();
            let appended =
                added.chain(enrolling).filter(|line| line.strip_suffix(&successor).is_some_and(|options| !present.iter().any(|existing| existing == options.trim_end()))).unique().join("\n");
            installed |= !present.is_empty() || !appended.is_empty();
            if !appended.is_empty() {
                let content = [held, b"\n", appended.as_bytes(), b"\n"].concat();
                host.write(path, &content, 0o600, Privilege::User).await?;
            }
        }
        installed.ok_or_else(|| unsupported(machine, "the current login key is outside the user's OpenSSH authorized key files"))?;
        opened.authenticate(Auth::Key(Arc::new(next))).await?.disconnect().await;
        Ok(())
    }

    pub(super) async fn retire(&self, machine: &Machine, opened: &Client, operator: &Operator<'_>, state: &Snapshot) -> Result<(), DeploymentError> {
        let Some(former) = self.public(machine)? else { return Ok(()) };
        let next = private_key(&self.successor.secret, None)?;
        let successor = opened.authenticate(Auth::Key(Arc::new(next))).await?;
        let editing = async {
            if let Some(public) = self.former.as_deref().filter(|_| self.metadata) {
                self.place(machine, operator, state, public, false).await?;
            }
            let host = zirbana_machine::Machine::from(successor.clone());
            let (_, files) = authorized(&host).await?;
            for (path, held) in &files {
                let retained = held.split_inclusive(|&byte| byte == b'\n').filter(|line| key_entry(line, &former).is_none()).flatten().copied().collect::<Vec<_>>();
                if retained.len() != held.len() {
                    host.write(path, &retained, 0o600, Privilege::User).await?;
                }
            }
            let Some(private) = &self.private else { return Ok(()) };
            match successor.authenticate(Auth::Key(Arc::new(private_key(private, None)?))).await {
                Err(SshError::Login { partial: false, .. }) => Ok(()),
                Err(error) => Err(error.into()),
                Ok(previous) => {
                    previous.disconnect().await;
                    Err(unsupported(machine, "the former key still logs in through another authorization source"))
                }
            }
        };
        let retired = editing.await;
        successor.disconnect().await;
        retired
    }

    fn public(&self, machine: &Machine) -> Result<Option<PublicKey>, DeploymentError> {
        self.former.as_deref().map(PublicKey::from_openssh).transpose().map_err(|error| unsupported(machine, error.to_string()))
    }

    async fn place(&self, machine: &Machine, operator: &Operator<'_>, state: &Snapshot, public: &str, present: bool) -> Result<(), DeploymentError> {
        supplier(machine, operator, state, async |account, instance| {
            let key = LoginKey { user: self.successor.user.as_ref(), public };
            Ok(account.place_key(instance, key, present).await?)
        })
        .await
    }
}

async fn supplier<T>(
    machine: &Machine,
    operator: &Operator<'_>,
    state: &Snapshot,
    effect: impl AsyncFnOnce(&dyn zirbana_compute::inventory::Compute, &zirbana_accounts::Observation<zirbana_compute::machines::Machine>) -> Result<T, DeploymentError>,
) -> Result<T, DeploymentError> {
    let held = state.acquired(&Address::from(&machine.id), &machine.origin, provider(&machine.capacity))?;
    let native = held.as_ref().map(|held| held.identity.id.as_str()).or(machine.origin.id()).ok_or_else(|| unsupported(machine, "its supplier has no recorded machine"))?;
    let accounts = operator.supplier_accounts().await?;
    let account = accounts.compute(&machine.capacity, None).await?;
    let instance = located(accounts, &machine.capacity, native, held.as_ref()).await?;
    effect(account.compute(), &instance).await
}

async fn authorized(host: &zirbana_machine::Machine) -> Result<([PathBuf; 2], BTreeMap<PathBuf, Vec<u8>>), DeploymentError> {
    let home = host.exec(["printenv", "HOME"], &[], Privilege::User).await?;
    let folder = str::from_utf8(home.trim_ascii()).ok().filter(|path| Path::new(path).is_absolute()).ok_or_else(|| host.malformed("user home directory", None))?;
    let folder = Path::new(folder).join(".ssh");
    let files = [folder.join("authorized_keys"), folder.join("authorized_keys2")];
    let held = host.read_all(files.iter().map(PathBuf::as_path), Privilege::User).await?;
    Ok((files, held))
}

fn entries<'key>(bytes: &'key [u8], key: &'key PublicKey) -> impl Iterator<Item = Entry> + 'key { bytes.split(|&byte| byte == b'\n').filter_map(|line| key_entry(line, key)) }

fn key_entry(line: &[u8], key: &PublicKey) -> Option<Entry> {
    let entry = str::from_utf8(line.trim_ascii()).ok()?.parse::<Entry>().ok()?;
    (entry.public_key().key_data() == key.key_data()).then_some(entry)
}
