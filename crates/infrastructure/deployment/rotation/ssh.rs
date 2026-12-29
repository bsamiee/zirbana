use std::path::{Path, PathBuf};
use std::sync::Arc;

use backon::{ConstantBuilder, Retryable};
use itertools::Itertools;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::agent::AgentIdentity;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey, PublicKey, parse_public_key_base64};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use zirbana::machine::{Machine, Reach};
use zirbana::names::UserName;
use zirbana::reference::Address;
use zirbana_compute::inventory::{KeyAuthority, LoginKey};
use zirbana_filesystem::replacement::{Content, Placement};
use zirbana_machine::commands::Privilege;
use zirbana_provisioning::execution::Exposed;
use zirbana_ssh::authentication::{Auth, private_key};
use zirbana_ssh::{Client, SshError};
use zirbana_state::records::Fingerprint;

use super::Change;
use crate::DeploymentError;
use crate::accounts::compute::provider;
use crate::machines::connections::{Connections, principal};
use crate::machines::servers::{located, unsupported};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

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

    fn identity(machine: &Machine) -> Result<Fingerprint, serde_json::Error> { Fingerprint::of(&(&machine.connection.identity, principal(machine))) }
}

impl PartialEq for ManagedKey {
    fn eq(&self, other: &Self) -> bool {
        use secrecy::ExposeSecret;

        self.identity == other.identity && self.user == other.user && self.secret.expose_secret() == other.secret.expose_secret()
    }
}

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

    async fn retire(&self, machine: &Machine, successor: &Client) -> Result<(), DeploymentError> {
        let former = self.key(machine)?;
        let host = zirbana_machine::Machine::from(successor.clone());
        let files = authorized(&host).await?;
        let changes = files.into_iter().filter_map(|(path, held)| {
            let bytes = held.split_inclusive(|&byte| byte == b'\n').filter(|line| Grant::matching(line, &former).is_none()).flatten().copied().collect::<Vec<_>>();
            (bytes.len() != held.len()).then_some(Placement { path, content: Content::File { bytes, mode: 0o600 } })
        });
        host.place(changes.collect(), Privilege::User).await?;
        let Some(private) = &self.private else { return Ok(()) };
        match successor.authenticate(Auth::Key(Arc::new(private_key(private, None)?))).await {
            Err(SshError::Login { partial: false, .. }) => Ok(()),
            Err(error) => Err(error.into()),
            Ok(previous) => {
                previous.disconnect().await;
                Err(unsupported(machine, "the former key still logs in through another authorization source"))
            }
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
                if !files.iter().any(|(_, held)| Grant::entries(held, &authenticated).next().is_some()) {
                    return Ok(Err("the existing key comes from an authorization source outside the user's OpenSSH key files"));
                }
                Authorization::Guest(login)
            }
        };
        let next = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519).map_err(failure)?;
        let successor = ManagedKey { identity: ManagedKey::identity(machine)?, user: opened.user().parse()?, secret: next.to_openssh(LineEnding::LF).map_err(failure)?.as_str().into() };
        Ok(Ok(Self { former, successor }))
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
                        self.place(machine, connections, state, &login.public, change).await?;
                        login
                    }
                };
                login.retire(machine, opened).await
            }
        }
    }

    async fn issue(&self, machine: &Machine, opened: &Client, connections: &Connections<'_>, state: &Snapshot, next: PrivateKey) -> Result<(), DeploymentError> {
        let successor = next.public_key().to_openssh().map_err(|error| unsupported(machine, error.to_string()))?;
        let former = match &self.former {
            Authorization::Certificate => None,
            Authorization::Guest(login) => Some(login.key(machine)?),
            Authorization::Metadata(_) => {
                self.place(machine, connections, state, &successor, Change::Issue).await?;
                let auth = Auth::Key(Arc::new(next));
                let attempt = || opened.authenticate(auth.clone());
                let connecting = attempt.retry(ConstantBuilder::default().without_max_times()).when(|error| matches!(error, SshError::Login { partial: false, .. }));
                let verified =
                    tokio::time::timeout(machine.connection.timeout.into(), connecting).await.map_err(|_| unsupported(machine, "the guest has yet to accept the replacement metadata key"))??;
                verified.disconnect().await;
                return Ok(());
            }
        };
        let host = zirbana_machine::Machine::from(opened.clone());
        let files = authorized(&host).await?;
        let mut matching = files
            .into_iter()
            .enumerate()
            .filter_map(|(index, (path, held))| {
                let inherited = former.iter().flat_map(|key| Grant::entries(&held, key));
                let enrolling = (former.is_none() && index == 0).then(Grant::default);
                let present = Grant::entries(&held, next.public_key()).collect::<Vec<_>>();
                let appended = inherited
                    .chain(enrolling)
                    .filter(|grant| !present.contains(grant))
                    .unique()
                    .flat_map(|grant| [grant.options, successor.as_bytes(), grant.comment, b"\n"])
                    .flatten()
                    .copied()
                    .collect::<Vec<_>>();
                (!present.is_empty() || !appended.is_empty()).then_some((path, held, appended))
            })
            .peekable();
        matching.peek().ok_or_else(|| unsupported(machine, "the current login key is outside the user's OpenSSH authorized key files"))?;
        let changes = matching.filter(|(_, _, added)| !added.is_empty()).map(|(path, mut bytes, added)| {
            bytes.extend((!bytes.is_empty() && !bytes.ends_with(b"\n")).then_some(b'\n'));
            bytes.extend(added);
            Placement { path, content: Content::File { bytes, mode: 0o600 } }
        });
        host.place(changes.collect(), Privilege::User).await?;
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

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
struct Grant<'line> {
    options: &'line [u8],
    comment: &'line [u8],
}

impl<'line> Grant<'line> {
    fn entries(bytes: &'line [u8], key: &PublicKey) -> impl Iterator<Item = Self> { bytes.split(|&byte| byte == b'\n').filter_map(move |line| Self::matching(line, key)) }

    fn matching(line: &'line [u8], key: &PublicKey) -> Option<Self> {
        let algorithm = key.algorithm();
        let name = algorithm.as_str().as_bytes();
        let public = match line.trim_ascii_start() {
            [] | [b'#', ..] => return None,
            active if active.starts_with(name) => active,
            active => Self::after_options(active)?,
        };
        let [b' ' | b'\t', rest @ ..] = public.strip_prefix(name)? else { return None };
        let body = rest.trim_ascii_start();
        let encoded = body.split(u8::is_ascii_whitespace).next()?;
        let found = parse_public_key_base64(str::from_utf8(encoded).ok()?).ok()?;
        (found.key_data() == key.key_data()).then_some(Self { options: line.strip_suffix(public)?, comment: body.strip_prefix(encoded)? })
    }

    fn after_options(line: &[u8]) -> Option<&[u8]> {
        let mut quoted = false;
        let mut start = 0;
        for (at, &byte) in line.iter().enumerate() {
            match byte {
                b'"' if !line.get(..at)?.ends_with(b"\\") => quoted = !quoted,
                b',' | b' ' | b'\t' if !quoted && line.get(start..at)?.eq_ignore_ascii_case(b"cert-authority") => return None,
                b',' if !quoted => start = at + 1,
                b' ' | b'\t' if !quoted => return Some(line.get(at..)?.trim_ascii_start()),
                _ => (),
            }
        }
        None
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn supplier<T>(
    machine: &Machine,
    connections: &Connections<'_>,
    state: &Snapshot,
    effect: impl AsyncFnOnce(&dyn zirbana_compute::inventory::Compute, &zirbana_accounts::Observation<zirbana_compute::machines::Machine>) -> Result<T, DeploymentError>,
) -> Result<T, DeploymentError> {
    let held = state.acquired(&Address::from(&machine.id), &machine.origin, provider(&machine.capacity))?;
    let native = held.as_ref().map(|held| held.identity.id.as_str()).or(machine.origin.id()).ok_or_else(|| unsupported(machine, "its supplier has no recorded machine"))?;
    let accounts = connections.accounts(machine).await?;
    let account = accounts.compute(&machine.capacity, None).await?;
    let instance = located(accounts, &machine.capacity, native, held.as_ref()).await?;
    effect(account.compute(), &instance).await
}

async fn authorized(host: &zirbana_machine::Machine) -> Result<[(PathBuf, Vec<u8>); 2], DeploymentError> {
    let home = host.exec(["printenv", "HOME"], &[], Privilege::User).await?;
    let folder = str::from_utf8(home.trim_ascii()).ok().filter(|path| Path::new(path).is_absolute()).ok_or_else(|| host.malformed("user home directory", None))?;
    let folder = Path::new(folder).join(".ssh");
    let files = [folder.join("authorized_keys"), folder.join("authorized_keys2")];
    let mut held = host.read_all(files.iter().map(PathBuf::as_path), Privilege::User).await?;
    Ok(files.map(|path| {
        let bytes = held.remove(&path).unwrap_or_default();
        (path, bytes)
    }))
}
