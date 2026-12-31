use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools, chain};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use schemars::JsonSchema;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use uuid::Uuid;
use zirbana::grant::Access;
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, RecordedName};
use zirbana_accounts::ObjectReference;
use zirbana_certificates::acme::AccountKey;
use zirbana_mesh_networks::Membership;
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{EngineRole, engine_role, role_names};
use zirbana_placement::services::Share;
use zirbana_postgres::installation::{ADMINISTRATOR, RoleNames};
use zirbana_postgres::roles::{self, ClientLogin, ValidLogins};
use zirbana_provisioning::outputs::Exposed;
use zirbana_provisioning::record::{Record, Request};

use super::{Infrastructure, Rewrite, stored};
use crate::machines::connections::ManagedKey;
use crate::state::generations::login_roles;
use crate::state::grants::{self, Content};
use crate::state::record::{BucketKey, Credentials, Engine, Instance, InstanceRecord, Login, ShareCredentials, draw};
use crate::state::{Snapshot, environment_address, is_stored_alike};
use crate::{DeploymentError, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ROTATIONS]

#[stored]
pub struct Rotation {
    pub requested: BTreeSet<Address> = BTreeSet::new(),
    pub apps: BTreeSet<Id<{ Kind::App }>> = BTreeSet::new(),
    pub workloads: BTreeSet<Address> = BTreeSet::new(),
    pub lent: BTreeSet<Address> = BTreeSet::new(),
}

#[stored]
pub struct PhaseProgress {
    pub phase: Phase,
    pub addresses: BTreeSet<Address> = BTreeSet::new(),
    pub unsupported: BTreeMap<Address, String> = BTreeMap::new(),
    pub interrupted: BTreeSet<Address> = BTreeSet::new(),
    pub moved: BTreeSet<Id<{ Kind::Machine }>> = BTreeSet::new(),
    pub awaited: BTreeSet<Id<{ Kind::Machine }>> = BTreeSet::new(),
    pub consumers: BTreeMap<Address, BTreeSet<EnvironmentAddress>> = BTreeMap::new(),
    pub unrenewed: Vec<String> = Vec::new(),
}

impl PhaseProgress {
    pub(super) const fn stage(&self) -> &'static str { self.phase.into_str() }

    pub(super) fn exclusion(&self, environment: &Name) -> Option<String> {
        match self.phase {
            _ if !self.awaited.is_empty() => None,
            Phase::Complete | Phase::Withdrawn => None,
            Phase::Issuing | Phase::Moving => Some(format!("Finish it with `rotate {environment} --apply`, or give it up with `rotate {environment} --withdraw --apply`")),
            Phase::Retiring | Phase::Returning | Phase::Withdrawing => Some(format!("Finish it with `rotate {environment} --apply`")),
        }
    }

    pub(super) fn effect(&self, _: &Address, request: &Request<Infrastructure>) -> Option<impl FnOnce(&mut Snapshot)> {
        let (phase, rotation) = (self.phase, request.id);
        request.secrets_of::<Rotation>().map(|replaced| move |state: &mut Snapshot| state.replace_credentials(replaced, phase, rotation))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Rewrite, derive_more::Display, strum::IntoStaticStr)]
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

    pub(crate) const fn direction(self) -> Direction {
        match self {
            Self::Issuing | Self::Moving | Self::Retiring | Self::Complete => Direction::Forward,
            Self::Returning | Self::Withdrawing | Self::Withdrawn => Direction::Back,
        }
    }

    pub(crate) const fn next(self) -> Self {
        match self {
            Self::Issuing => Self::Moving,
            Self::Moving => Self::Retiring,
            Self::Retiring | Self::Complete => Self::Complete,
            Self::Returning => Self::Withdrawing,
            Self::Withdrawing | Self::Withdrawn => Self::Withdrawn,
        }
    }

    const fn current(self) -> Direction {
        match self {
            Self::Moving | Self::Retiring | Self::Complete => Direction::Forward,
            Self::Issuing | Self::Returning | Self::Withdrawing | Self::Withdrawn => Direction::Back,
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

    const fn overlaps(self) -> bool { matches!(self, Self::Moving | Self::Returning) }

    const fn retires(self) -> bool { matches!(self, Self::Retiring | Self::Complete) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Forward,
    Back,
}

// --- [CREDENTIALS]

#[derive(Debug, Clone, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Replacement<T> {
    pub former: T,
    pub next: T,
}

impl<T> Replacement<T> {
    pub(crate) const fn toward(&self, direction: Direction) -> (&T, &T) {
        match direction {
            Direction::Forward => (&self.next, &self.former),
            Direction::Back => (&self.former, &self.next),
        }
    }

    fn at(&self, phase: Phase) -> (&T, Option<&T>) {
        let (current, ending) = self.toward(phase.current());
        (current, phase.overlaps().then_some(ending))
    }
}

impl Replacement<Login> {
    fn new(former: Login, object: &str) -> Self { Self { former, next: Login::generate(object) } }

    fn in_place(former: Login) -> Self {
        let next = Login { password: draw(Generated::Password, &mut UnwrapErr(SysRng)), ..former.clone() };
        Self { former, next }
    }

    pub(crate) fn administrator(stored: InstanceRecord<'_>, is_hosted: bool) -> Result<Option<Self>, RecordError> {
        let Some(bootstrap) = stored.instance.engine().and_then(Engine::administrator) else { return Ok(None) };
        let (user, password) = stored.administrator(bootstrap)?;
        let former = Login { user: user.to_owned(), object: String::new(), password: password.clone() };
        Ok(Some(if is_hosted { Self::in_place(former) } else { Self::new(former, bootstrap) }))
    }

    pub(crate) fn issued(&self) -> Option<&Login> { Some(&self.next).filter(|next| next.user != self.former.user) }

    fn login(&self, phase: Phase) -> (&Login, Option<&Login>) {
        match self.issued() {
            None if !phase.retires() => (&self.former, None),
            _ => self.at(phase),
        }
    }
}

impl From<BucketKey> for Replacement<BucketKey> {
    fn from(former: BucketKey) -> Self { Self { former, next: BucketKey::generate(&mut UnwrapErr(SysRng)) } }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplacedCredentials {
    pub(crate) services: Vec<Service>,
    pub(crate) machines: BTreeMap<Id<{ Kind::Machine }>, Keys>,
    pub(crate) meshes: BTreeMap<Uuid, BTreeMap<Id<{ Kind::Machine }>, Membership>>,
    pub(crate) account_key: Option<AccountKey>,
}

impl PartialEq for ReplacedCredentials {
    fn eq(&self, other: &Self) -> bool { is_stored_alike(self, other) }
}

// --- [SERVICES]

#[derive(Debug, Clone, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Service {
    pub instance: RecordedName,
    pub address: Address,
    pub destination: Destination,
    pub administrator: Option<Replacement<Login>>,
    pub clients: Vec<Client>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Destination {
    Machine(Id<{ Kind::Machine }>),
    Hosted { server: Box<ObjectReference>, collector: Option<Id<{ Kind::Machine }>> },
    Dormant,
}

impl Service {
    pub(crate) fn owners(&self) -> impl Iterator<Item = &Address> { self.clients.iter().flat_map(|client| &client.owners).chain(self.administrator.as_ref().map(|_| &self.address)) }

    const fn machine(&self) -> Option<&Id<{ Kind::Machine }>> { if let Destination::Machine(machine) = &self.destination { Some(machine) } else { None } }

    pub(crate) fn writer<'service>(&'service self, state: &'service Snapshot) -> Option<&'service Id<{ Kind::Machine }>> {
        let issued = self.machine()?;
        Some(state.replication(&self.instance).map_or(issued, |replication| &replication.writer))
    }

    pub(crate) fn hosts<'service>(&'service self, state: &'service Snapshot) -> impl Iterator<Item = &'service Id<{ Kind::Machine }>> {
        let members = self.machine().into_iter().flat_map(|_| state.services.members(&self.instance)).filter_map(|server| server.machine);
        let collector = if let Destination::Hosted { collector, .. } = &self.destination { collector.as_ref() } else { None };
        let relays = state.relays_to(&self.address).filter(|_| self.clients.iter().any(Client::is_relay));
        chain!(self.writer(state), members, collector, relays).unique()
    }

    pub(crate) const fn is_administered(&self) -> bool { self.administrator.is_some() || matches!(self.destination, Destination::Hosted { .. }) }

    pub(crate) fn has_moved(&self, state: &Snapshot) -> bool { self.writer(state) != self.machine() }

    pub(crate) fn issued_at(&mut self, state: &Snapshot) {
        let writer = self.writer(state).cloned();
        if let (Destination::Machine(issued), Some(writer)) = (&mut self.destination, writer) {
            *issued = writer;
        }
    }

    pub(crate) fn is_used(&self) -> bool { self.clients.iter().any(|client| !client.dormant && !client.is_relay()) }

    pub(crate) fn renew_generations(&self, held: &mut Instance, direction: Direction, rotation: Uuid) {
        let generations = &mut held.credentials.generations;
        self.clients.iter().for_each(|Client { role, generation, .. }| {
            _ = match (direction, generation) {
                (Direction::Forward, _) => generations.insert(role.clone(), rotation),
                (Direction::Back, &Some(former)) => generations.insert(role.clone(), former),
                (Direction::Back, None) => generations.remove(role),
            };
        });
    }

    fn settle(&self, held: &mut Instance, phase: Phase, rotation: Uuid) {
        self.renew_generations(held, phase.current(), rotation);
        self.clients.iter().for_each(|client| client.settle(held, phase));
        if let Some(login) = &self.administrator {
            let (current, ending) = login.login(phase);
            let bootstrap = held.engine().and_then(Engine::administrator);
            held.credentials.administrator = Some(current.user.clone()).filter(|user| bootstrap != Some(user.as_str()));
            held.credentials.former_administrator = ending.cloned();
            held.secrets.insert(Generated::Password, current.password.clone());
        }
    }

    pub(crate) fn is_settled(&self, held: &Instance, phase: Phase, rotation: Uuid) -> bool {
        let mut settled = held.clone();
        self.settle(&mut settled, phase, rotation);
        settled == *held
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Client {
    pub owners: BTreeSet<Address>,
    pub object: String,
    pub role: String,
    pub dormant: bool,
    pub credential: Credential,
    pub generation: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Credential {
    Postgres(Replacement<Login>),
    Valkey(Replacement<Login>),
    Bucket(Replacement<BucketKey>),
}

impl Client {
    pub(crate) fn new(held: &Instance, role: String, object: &str) -> Option<Self> {
        let login = || {
            let recorded = || held.login(&role).map(|(user, password)| Login { user: user.to_owned(), object: object.to_owned(), password: password.clone() });
            held.credentials.logins.get(&role).cloned().or_else(recorded)
        };
        let credential = match held.engine()? {
            Engine::Postgres(_) => {
                let mut databases = held.ownership.iter().flat_map(|held| held.shares.keys());
                let changes_in_place = databases.any(|database| role == engine_role(database, EngineRole::Migrator));
                Credential::Postgres(if changes_in_place { Replacement::in_place(login()?) } else { Replacement::new(login()?, object) })
            }
            Engine::KeyValue(_) => Credential::Valkey(Replacement::new(login()?, object)),
            Engine::ObjectStorage(_) => {
                let [id, secret] = [Generated::AccessKeyId, Generated::SecretAccessKey].map(|word| held.share_secret(&role, word).cloned());
                Credential::Bucket(BucketKey { id: id?, secret: secret? }.into())
            }
            Engine::ReverseProxy => return None,
        };
        let generation = held.credentials.generations.get(&role).copied();
        Some(Self { owners: BTreeSet::new(), object: object.to_owned(), role, dormant: false, credential, generation })
    }

    pub(crate) fn is_relay(&self) -> bool { self.role == engine_role(&self.object, EngineRole::Mover) }

    pub(crate) const fn login(&self) -> Option<&Replacement<Login>> { if let Credential::Postgres(login) = &self.credential { Some(login) } else { None } }

    fn settle(&self, held: &mut Instance, phase: Phase) {
        let (role, credentials) = (&self.role, &mut held.credentials);
        let is_issued = !self.dormant || phase.current() == Direction::Forward;
        let mut sign_in = |login: &Replacement<Login>| {
            let (current, ending) = login.login(phase);
            credentials.sign_in_as(role, current);
            drop(match ending.filter(|login| is_issued && (login.user != *role || self.login().is_none())) {
                Some(login) => credentials.overlapping_logins.insert(role.clone(), login.clone()),
                None => credentials.overlapping_logins.remove(role),
            });
            current.password.clone()
        };
        let share = match &self.credential {
            Credential::Postgres(login) => {
                sign_in(login);
                phase.retires().then(|| ShareCredentials::Login { password: login.next.password.clone() })
            }
            Credential::Valkey(login) => Some(ShareCredentials::Login { password: sign_in(login) }),
            Credential::Bucket(key) => {
                let (current, ending) = key.at(phase);
                drop(match ending {
                    Some(key) => credentials.overlapping_keys.insert(role.clone(), key.id.clone()),
                    None => credentials.overlapping_keys.remove(role),
                });
                Some(ShareCredentials::Key { id: current.id.clone(), secret: current.secret.clone() })
            }
        };
        held.shares.extend(share.map(|share| (role.clone(), share)));
    }
}

// --- [MACHINES]

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Keys {
    pub host: Option<String>,
    pub former: Authorization,
    pub recorded: Option<ManagedKey>,
    pub successor: ManagedKey,
}

impl Keys {
    pub(crate) fn are_of(&self, host: Option<&String>) -> bool { self.host.as_ref() == host }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Authorization {
    Certificate,
    Guest(KeyLogin),
    Metadata(KeyLogin),
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct KeyLogin {
    pub public: String,
    #[serde_as(serialize_as = "Option<Exposed>")]
    pub private: Option<SecretString>,
}

zirbana::Rewrite! { Infrastructure: AccountKey, Keys }

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Instance {
    pub(crate) fn passed_generation(&self, share: &Share, role: &str) -> Option<Uuid> {
        let is_passed = self.passes(share) && self.shares.contains_key(role) && login_roles(&share.native_name, true).any(|login| login == role);
        let previous = self.credentials.generations.get(role).copied().unwrap_or_default();
        is_passed.then(|| Uuid::new_v5(&previous, format!("{role} {}", share.owner).as_bytes()))
    }

    pub(crate) fn pass(&mut self, share: &Share) {
        let phase = if self.credentials.revoked.contains(&share.native_name) { Phase::Complete } else { Phase::Moving };
        self.succeed(share, phase, |held, role| held.passed_generation(share, role));
        self.ownership.iter_mut().for_each(|held| drop(held.former.remove(&share.native_name)));
    }

    pub(crate) fn renew(&mut self, share: &Share, restore: Uuid) {
        self.succeed(share, Phase::Moving, |held, role| Some(Uuid::new_v5(&restore, role.as_bytes())).filter(|generation| held.credentials.generations.get(role) != Some(generation)));
    }

    fn succeed(&mut self, share: &Share, phase: Phase, generation: impl Fn(&Self, &str) -> Option<Uuid>) {
        let is_database = matches!(self.engine(), Some(Engine::Postgres(_)));
        let succeeding = login_roles(&share.native_name, is_database).filter_map(|role| {
            let generation = generation(self, &role)?;
            Some((generation, Client { owners: BTreeSet::from([share.owner.clone()]), ..Client::new(self, role, share.object())? }))
        });
        for (generation, client) in succeeding.collect::<Vec<_>>() {
            client.settle(self, phase);
            self.credentials.generations.insert(client.role.clone(), generation);
            drop(phase.overlaps().then(|| self.credentials.passing.insert(client.role.clone(), client)));
        }
    }

    pub(crate) fn end_former(&mut self, client: &Client) {
        client.settle(self, Phase::Complete);
        self.credentials.passing.remove(&client.role);
    }
}

impl Snapshot {
    fn rotated<'state>(&'state self, instance: &Name) -> Option<&'state Service> {
        let replaced = self.record(&environment_address()).and_then(|record| record.open()?.secrets_of::<Rotation>())?;
        replaced.services.iter().find(|service| *service.instance == *instance)
    }

    pub(crate) fn is_changing_account_key(&self) -> bool {
        let open = self.record(&environment_address()).and_then(Record::open);
        let is_retiring = open.and_then(|request| request.receipt_of::<Rotation>()).is_some_and(|progress| progress.phase == Phase::Retiring);
        is_retiring && open.and_then(|request| request.secrets_of::<Rotation>()).is_some_and(|replaced| replaced.account_key.is_some())
    }

    pub fn valid_clients<'state>(&'state self, instance: &'state Name) -> Result<(Vec<roles::Login<'state>>, Vec<ClientLogin<'state>>), DeploymentError> {
        let (stored, rotated) = (self.services.stored(instance)?, self.rotated(instance));
        let Credentials { overlapping_logins, passing, revoked, .. } = &stored.instance.credentials;
        let renewed = passing.values().chain(rotated.into_iter().flat_map(|service| &service.clients)).filter_map(|client| Some((client.role.as_str(), client.login()?)));
        let renewed = renewed.flat_map(|(role, Replacement { former, next })| [(role, former), (role, next)]);
        let overlapping = overlapping_logins.iter().map(|(role, login)| (role.as_str(), login));
        let recorded = stored.instance.shares.keys().filter_map(|role| stored.instance.login(role).map(|(user, password)| (role.as_str(), roles::Login { user, password })));
        let revoked = revoked.iter().flat_map(|share| role_names(share).iter().map(str::to_owned).collect::<Vec<_>>()).chain(revoked.iter().cloned()).collect::<BTreeSet<_>>();
        let own = renewed.chain(overlapping).map(|(role, login)| (role, roles::Login::from(login))).chain(recorded).filter(|(role, _)| !revoked.contains(*role));
        let own = own.map(|(role, login)| (login.user, (role, login))).collect::<BTreeMap<_, _>>();
        let (roles, clients): (Vec<_>, Vec<_>) = own
            .into_values()
            .partition_map(|(role, login)| if login.user == role { Either::Left(login) } else { Either::Right(ClientLogin { login, principal: Cow::Borrowed(role), acts_as_principal: true }) });

        let lent = self.lent_logins(instance).flat_map(|(object, lease, lent)| {
            let (Content::Database(_), Some(grants::Credential::Database { login, reader, .. })) = (&object.content, &lent.credential) else { return Vec::new() };
            let RoleNames { viewer, editor, .. } = RoleNames::derived(&object.share);
            let principal = match lease.terms.access {
                Access::Read => viewer.clone(),
                Access::Write => editor,
            };
            chain!([(login, principal)], reader.as_ref().map(|reader| (reader, viewer)))
                .map(|(login, principal)| ClientLogin { login: login.into(), principal: principal.into(), acts_as_principal: false })
                .collect()
        });

        Ok((roles, clients.into_iter().chain(lent).collect()))
    }

    pub fn valid_logins<'state>(&'state self, instance: &'state Name) -> Result<ValidLogins<'state>, DeploymentError> {
        let (stored, (roles, clients)) = (self.services.stored(instance)?, self.valid_clients(instance)?);
        let Credentials { former_administrator, replication, router, .. } = &stored.instance.credentials;
        let (user, password) = stored.administrator(ADMINISTRATOR)?;
        let rotated = self.rotated(instance).and_then(|service| service.administrator.as_ref());
        let administrators = former_administrator.iter().chain(rotated.into_iter().flat_map(|Replacement { former, next }| [former, next]));
        Ok(ValidLogins {
            administrator: roles::Login { user, password },
            former_administrator: administrators.map(roles::Login::from).find(|login| login.user != user),
            roles,
            clients,
            replication: replication.iter().map(roles::Login::from).collect(),
            router: router.iter().map(roles::Login::from).collect(),
        })
    }

    fn replace_credentials(&mut self, ReplacedCredentials { services, machines, .. }: &ReplacedCredentials, phase: Phase, rotation: Uuid) {
        services.iter().for_each(|service| self.services.instances.get_mut(&service.instance).into_iter().for_each(|held| service.settle(held, phase, rotation)));
        for (machine, keys) in machines.iter().filter(|(machine, keys)| keys.are_of(self.hosts.get(*machine))) {
            let current = match phase.current() {
                Direction::Forward => Some(&keys.successor),
                Direction::Back => keys.recorded.as_ref(),
            };
            drop(match current {
                Some(key) => self.ssh_keys.insert(machine.clone(), key.clone()),
                None => self.ssh_keys.remove(machine),
            });
        }
    }
}
