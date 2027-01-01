use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};

use base64::engine::general_purpose::STANDARD;
use itertools::Itertools;
use rand::distr::{Alphabetic, Alphanumeric, SampleString};
use rand::{RngExt, rand_core::UnwrapErr, rngs::SysRng};
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::machine::Machine;
use zirbana::names::UserName;
use zirbana::reference::Address;
use zirbana_accounts::aws_sdk;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection;
use zirbana_placement::postgres::{EngineRole, engine_role, role_names};
use zirbana_placement::services::Share;
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::roles::{self, Service};
use zirbana_provisioning::outputs::Secret;
use zirbana_reachability::paths;
use zirbana_state::records::Fingerprint;

use super::Snapshot;
use super::generations::login_roles;
use super::record::Instance;
use super::work::{Rewrite, stored};

// --- [VALUES] --------------------------------------------------------------------------

const SECRET_LENGTH: usize = 32;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CREDENTIALS]

#[stored(strum::EnumTryAs)]
pub enum Credential {
    Password(PasswordLogin),
    Key(AccessKey),
}

impl Credential {
    pub(crate) fn user(&self) -> Option<&str> { Some(self.try_as_password_ref()?.user.as_str()) }

    fn successor(&self, user: Option<String>) -> Self {
        match self {
            Self::Password(_) => Self::Password(user.map_or_else(PasswordLogin::random, PasswordLogin::generate)),
            Self::Key(_) => Self::Key(AccessKey::generate()),
        }
    }
}

impl<'login> From<&'login Credential> for connection::Credential<'login> {
    fn from(credential: &'login Credential) -> Self {
        match credential {
            Credential::Password(login) => login.into(),
            Credential::Key(key) => key.into(),
        }
    }
}

#[stored]
pub struct PasswordLogin {
    pub user: String,
    pub password: Secret,
}

impl PasswordLogin {
    pub fn generate(user: String) -> Self { Self { user, password: secret(sample(&Alphanumeric)) } }

    pub(crate) fn random() -> Self { Self::generate(format!("login_{}", Uuid::new_v4().simple())) }
}

impl<'login> From<&'login PasswordLogin> for paths::Login<'login> {
    fn from(PasswordLogin { user, password }: &'login PasswordLogin) -> Self { Self { user, password } }
}

impl<'login> From<&'login PasswordLogin> for connection::Credential<'login> {
    fn from(login: &'login PasswordLogin) -> Self { Self::Login(login.into()) }
}

#[stored]
pub struct AccessKey {
    pub id: Secret,
    pub secret: Secret,
}

impl AccessKey {
    pub fn generate() -> Self { Self { id: secret(sample(&Alphabetic).to_ascii_uppercase()), secret: secret(sample(&Alphanumeric)) } }

    pub(crate) fn access(&self) -> aws_sdk::AccessKey<'_> { aws_sdk::AccessKey { id: self.id.expose_secret(), secret: self.secret.expose_secret(), session_token: None } }
}

impl<'login> From<&'login AccessKey> for connection::Credential<'login> {
    fn from(AccessKey { id, secret }: &'login AccessKey) -> Self { Self::Key { id, secret } }
}

#[stored]
pub(crate) struct ManagedKey {
    identity: Fingerprint,
    pub(crate) user: UserName,
    pub(crate) secret: Secret,
}

impl ManagedKey {
    pub(crate) fn new(machine: &Machine, user: UserName, secret: SecretString) -> Result<Self, serde_json::Error> { Ok(Self { identity: Self::identity(machine)?, user, secret: secret.into() }) }
    pub(crate) fn of<'state>(machine: &Machine, state: &'state Snapshot) -> Option<&'state Self> { state.ssh_keys.get(machine.id.name()).filter(|key| key.accepts(machine)) }
    pub(crate) fn accepts(&self, machine: &Machine) -> bool { Self::identity(machine).is_ok_and(|identity| identity == self.identity) }

    fn identity(machine: &Machine) -> Result<Fingerprint, serde_json::Error> { Fingerprint::of(&(&machine.connection.identity, machine.reach().login().map(|login| login.user))) }
}

// --- [PHASES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, Rewrite, derive_more::Display, strum::IntoStaticStr)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case", const_into_str)]
pub enum Phase {
    Issuing,
    Moving,
    Retiring,
    Complete,
    Returning,
    Withdrawing,
    Withdrawn,
}

impl Phase {
    pub(crate) const fn is_open(self) -> bool { !matches!(self, Self::Complete | Self::Withdrawn) }
    pub(crate) fn direction(self) -> Direction { if self <= Self::Complete { Direction::Forward } else { Direction::Back } }
    pub(crate) fn current(self) -> Direction { if self == Self::Issuing { Direction::Back } else { self.direction() } }

    pub(crate) const fn next(self) -> Self {
        match self {
            Self::Issuing => Self::Moving,
            Self::Moving => Self::Retiring,
            Self::Retiring | Self::Complete => Self::Complete,
            Self::Returning => Self::Withdrawing,
            Self::Withdrawing | Self::Withdrawn => Self::Withdrawn,
        }
    }

    pub(crate) const fn summary(self) -> &'static str {
        match self {
            Self::Issuing => "is open. It issues the new logins, and nobody uses them yet",
            Self::Moving => "is open. Programs change to their new logins, and the former ones still work",
            Self::Retiring => "is open. All programs have their new logins, and the former ones end",
            Self::Complete => "is complete",
            Self::Returning => "is given up. Programs change back to their former logins, and the new ones still work",
            Self::Withdrawing => "is given up. All programs have their former logins, and the new ones end",
            Self::Withdrawn => "was given up, and the former logins are in use",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Forward,
    Back,
}

// --- [RECORDS]

#[stored]
pub struct Renewal {
    pub credential: Credential,
    pub generation: Uuid,
    pub phase: Phase,
    pub is_dormant: bool = false,
    pub owners: BTreeSet<Address> = BTreeSet::new(),
}

#[stored]
pub struct Login {
    pub object: String = String::new(),
    pub credential: Credential,
    pub generation: Option<Uuid> = None,
    pub data: Uuid,
    pub next: Option<Renewal> = None,
    pub is_revoked: bool = false,
}

impl Login {
    pub fn new(credential: Credential) -> Self { Self { credential, data: Uuid::new_v4(), .. } }

    pub fn current(&self) -> &Credential { self.renewed().map_or(&self.credential, |next| &next.credential) }

    pub(crate) fn standby(&self) -> &Credential { self.successor(Phase::Retiring).map_or(&self.credential, |next| &next.credential) }
    pub(crate) fn is_passing(&self) -> bool { self.next.as_ref().is_some_and(|next| next.owners.is_empty()) }
    pub(crate) fn is_rotating(&self) -> bool { self.next.as_ref().is_some_and(|next| !next.owners.is_empty()) }
    pub(crate) fn in_use(&self) -> impl Iterator<Item = &Credential> { iter::once(self.current()).chain(self.overlapping()) }
    pub(crate) fn valid(&self) -> impl Iterator<Item = &Credential> { iter::once(self.current()).chain(self.other()) }
    pub(crate) fn generation(&self) -> Option<Uuid> { self.renewed().map_or(self.generation, |next| Some(next.generation)) }

    pub(crate) fn toward(&self, direction: Direction) -> Option<(&Credential, &Credential)> {
        let next = &self.next.as_ref()?.credential;
        Some(match direction {
            Direction::Forward => (next, &self.credential),
            Direction::Back => (&self.credential, next),
        })
    }

    pub(crate) fn other(&self) -> Option<&Credential> {
        let next = self.next.as_ref().filter(|_| !self.changes_in_place())?;
        self.toward(next.phase.current()).map(|(_, other)| other)
    }

    pub(crate) fn overlapping(&self) -> Option<&Credential> {
        let overlaps = |next: &Renewal| next.phase == Phase::Moving || next.phase == Phase::Returning && !next.is_dormant;
        self.other().filter(|_| self.next.as_ref().is_some_and(overlaps))
    }

    pub(crate) fn renew(&mut self, user: Option<String>, renewal: impl FnOnce(Credential) -> Renewal) { self.next = Some(renewal(self.credential.successor(user))); }
    pub(crate) fn settled(&self) -> Self { Self { credential: self.current().clone(), generation: self.generation(), next: None, ..self.clone() } }
    pub(crate) fn settle(&mut self) { *self = self.settled(); }

    fn changes_in_place(&self) -> bool {
        matches!((&self.credential, self.next.as_ref().map(|next| &next.credential)), (Credential::Password(former), Some(Credential::Password(next))) if former.user == next.user)
    }

    fn successor(&self, since: Phase) -> Option<&Renewal> { self.next.as_ref().filter(|next| (since..=Phase::Complete).contains(&next.phase)) }
    fn renewed(&self) -> Option<&Renewal> { self.successor(if self.changes_in_place() { Phase::Retiring } else { Phase::Moving }) }
}

#[stored]
pub struct MemberCredentials {
    pub replication: PasswordLogin,
    pub router: PasswordLogin,
}

impl MemberCredentials {
    pub(crate) fn generate() -> Self { Self { replication: PasswordLogin::random(), router: PasswordLogin::random() } }

    pub(crate) fn services(&self) -> [(Service, roles::Login<'_>); 2] { [(Service::Replication, (&self.replication).into()), (Service::Routing, (&self.router).into())] }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SECRETS]

pub(super) fn encryption_key() -> Secret { secret(base64::Engine::encode(&STANDARD, UnwrapErr(SysRng).random::<[u8; SECRET_LENGTH]>())) }

fn sample(characters: &impl SampleString) -> String { characters.sample_string(&mut UnwrapErr(SysRng), SECRET_LENGTH) }
fn secret(text: String) -> Secret { SecretString::from(text).into() }

// --- [INSTANCES]

impl Instance {
    pub fn administrator(&self) -> Option<&PasswordLogin> { self.administrator.as_ref()?.current().try_as_password_ref() }
    pub fn login(&self, role: &str) -> Option<&PasswordLogin> { self.logins.get(role)?.current().try_as_password_ref() }
    pub fn key(&self, role: &str) -> Option<&AccessKey> { self.logins.get(role)?.current().try_as_key_ref() }

    pub fn engine_logins(&self, role: EngineRole) -> BTreeMap<String, PasswordLogin> {
        let issued = self.logins.keys().filter_map(|name| self.logins.get(&engine_role(name, role))).filter(|login| !login.is_revoked);
        issued.filter_map(|login| Some((login.object.clone(), login.current().try_as_password_ref()?.clone()))).collect()
    }

    pub fn recoverable(&self) -> Self {
        let lasting = self.logins.iter().filter(|(_, login)| !login.changes_in_place());
        Self {
            administrator: self.administrator.as_ref().map(Login::settled),
            encryption_key: self.encryption_key.clone(),
            member_logins: self.member_logins.clone(),
            logins: lasting.map(|(role, login)| (role.clone(), login.settled())).collect(),
            ownership: self.ownership.clone(),
            cluster: self.cluster.clone(),
            ..
        }
    }

    pub fn issue(&mut self, share: &str, object: &str, roles: impl IntoIterator<Item = String>) {
        self.logins_of(share).for_each(|login| login.is_revoked = false);
        for role in roles {
            let drawn = self.credential(&role);
            let held = self.logins.remove(&role).filter(|held| mem::discriminant(&held.credential) == mem::discriminant(&drawn));
            let login = held.unwrap_or_else(|| Login::new(drawn));
            self.logins.insert(role, Login { object: object.to_owned(), is_revoked: false, ..login });
        }
    }

    pub(crate) fn users<'user>(&'user self, role: &'user str) -> impl Iterator<Item = &'user str> {
        iter::once(role).chain(self.logins.get(role).into_iter().flat_map(Login::in_use).filter_map(Credential::user)).unique()
    }

    pub(crate) fn is_revoked(&self, role: &str) -> bool { self.logins.get(role).is_some_and(|login| login.is_revoked) }
    pub(crate) fn roles(&self, share: &str) -> BTreeSet<String> { if self.is_database() { role_names(share).iter().map(str::to_owned).collect() } else { BTreeSet::from([share.to_owned()]) } }

    pub(crate) fn database_roles(&self, database: &str) -> RoleNames {
        let mut roles = role_names(database);
        let issued = roles.iter().flat_map(|role| self.users(role).skip(1)).map(str::to_owned).collect::<Vec<_>>();
        roles.additional.extend(issued);
        roles
    }

    pub(crate) fn engine_roles(&self, role: EngineRole) -> BTreeSet<String> { self.shares().filter(|_| self.is_database()).map(|(database, _)| engine_role(database, role)).collect() }

    pub(crate) fn rotating(&self) -> impl Iterator<Item = (&str, &Login)> { self.logins.iter().filter(|(_, login)| login.is_rotating()).map(|(role, login)| (role.as_str(), login)) }
    pub(crate) fn rotating_mut(&mut self) -> impl Iterator<Item = &mut Login> { self.logins.values_mut().chain(&mut self.administrator).filter(|login| login.is_rotating()) }

    pub(crate) fn rotating_relays(&self) -> impl Iterator<Item = (&str, &Login)> {
        let relays = self.engine_roles(EngineRole::Mover);
        self.rotating().filter(move |(role, _)| relays.contains(*role))
    }

    pub(crate) fn is_renewing(&self, share: &str) -> bool { self.roles(share).iter().filter_map(|role| self.logins.get(role)).any(|login| login.next.is_some()) }

    pub(crate) fn passed_generation(&self, share: &Share, role: &str) -> Option<Uuid> {
        let is_passed = self.passes(share) && login_roles(&share.native_name, true).any(|login| login == role);
        self.logins.get(role).filter(|_| is_passed).map(|login| passed(login, role, &share.owner))
    }

    pub(crate) fn pass(&mut self, share: &Share) {
        if self.passes(share) {
            self.succeed(share, |login, role| passed(login, role, &share.owner));
            self.logins_of(&share.native_name).filter(|login| login.is_revoked).for_each(Login::settle);
            self.ownership.iter_mut().for_each(|held| drop(held.former.remove(&share.native_name)));
        }
    }

    pub(crate) fn renew(&mut self, share: &Share, restore: Uuid) { self.succeed(share, |_, role| Uuid::new_v5(&restore, role.as_bytes())); }

    pub(crate) fn revoke(&mut self, shares: impl IntoIterator<Item = String>) {
        for share in shares {
            let unissued = Login { object: share.clone(), ..Login::new(self.credential(&share)) };
            self.logins.entry(share.clone()).or_insert(unissued);
            self.logins_of(&share).for_each(|login| login.is_revoked = true);
        }
    }

    pub(crate) fn release(&mut self, share: &str) {
        let roles = self.roles(share);
        self.ownership.iter_mut().for_each(|held| drop((held.shares.remove(share), held.former.remove(share))));
        self.logins.retain(|role, _| !roles.contains(role));
    }

    pub(super) fn is_database(&self) -> bool { self.engine() == Some(ServiceEngine::Postgres) }

    fn logins_of(&mut self, share: &str) -> impl Iterator<Item = &mut Login> {
        let roles = self.roles(share);
        self.logins.iter_mut().filter(move |(role, _)| roles.contains(*role)).map(|(_, login)| login)
    }

    fn credential(&self, role: &str) -> Credential {
        match self.engine() {
            Some(ServiceEngine::ObjectStorage(_)) => Credential::Key(AccessKey::generate()),
            _ => Credential::Password(PasswordLogin::generate(role.to_owned())),
        }
    }

    fn succeed(&mut self, share: &Share, generation: impl Fn(&Login, &str) -> Uuid) {
        for role in login_roles(&share.native_name, true) {
            let renewing = self.logins.get_mut(&role).map(|login| (generation(login, &role), login)).filter(|(generation, login)| login.generation() != Some(*generation));
            renewing.into_iter().for_each(|(generation, login)| login.renew(None, |credential| Renewal { credential, generation, phase: Phase::Moving, .. }));
        }
    }
}

fn passed(login: &Login, role: &str, owner: &Address) -> Uuid { Uuid::new_v5(&login.generation().unwrap_or_default(), format!("{role} {owner}").as_bytes()) }
