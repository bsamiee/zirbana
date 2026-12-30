use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools, chain};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use uuid::Uuid;
use zirbana::grant::Access;
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, RecordedName};
use zirbana_accounts::ObjectReference;
use zirbana_certificates::acme::AccountKey;
use zirbana_mesh_networks::Membership;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::postgres::role_names;
use zirbana_placement::services::Share;
use zirbana_postgres::installation::{ADMINISTRATOR, RoleNames};
use zirbana_postgres::roles::{self, ClientLogin, ValidLogins};
use zirbana_provisioning::outputs::Exposed;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::exchange::Stage;

use super::workloads::Generation;
use super::{Infrastructure, Resource, Rewrite, Secrets, Staged};
use crate::DeploymentError;
use crate::machines::connections::ManagedKey;
use crate::state::generations::login_roles;
use crate::state::grants::{Content, Credential};
use crate::state::record::{Authority, BucketKey, Credentials, Engine, Instance, Login, ShareCredentials, draw};
use crate::state::{Snapshot, environment_address, is_stored_alike};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ROTATIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rotation {
    pub requested: BTreeSet<Address>,
    pub apps: BTreeSet<Id<{ Kind::App }>>,
    pub workloads: BTreeSet<Address>,
    pub lent: BTreeSet<Address>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PhaseProgress {
    pub phase: Phase,
    pub addresses: BTreeSet<Address>,
    pub unsupported: BTreeMap<Address, String>,
    pub interrupted: BTreeSet<Address>,
    pub moved: BTreeSet<Id<{ Kind::Machine }>>,
    pub awaited: BTreeSet<Id<{ Kind::Machine }>>,
    pub consumers: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
    pub unrenewed: Vec<String>,
}

impl Staged for PhaseProgress {
    fn stage(&self) -> &'static str { self.phase.into_str() }

    fn exclusion(&self, environment: &Name) -> Option<String> {
        match self.phase {
            _ if !self.awaited.is_empty() => None,
            Phase::Complete | Phase::Withdrawn => None,
            Phase::Issuing | Phase::Moving => Some(format!("Finish it with `rotate {environment} --apply`, or give it up with `rotate {environment} --withdraw --apply`")),
            Phase::Retiring | Phase::Returning | Phase::Withdrawing => Some(format!("Finish it with `rotate {environment} --apply`")),
        }
    }

    fn effect<'request>(&'request self, _: &'request Address, request: &'request Request<Infrastructure>) -> Option<Box<dyn FnOnce(&mut Snapshot) + 'request>> {
        let (phase, rotation) = (self.phase, request.id);
        let Some(Secrets::Rotation(replaced)) = request.secrets.as_ref().filter(|_| phase != Phase::Issuing) else { return None };
        Some(Box::new(move |state: &mut Snapshot| state.replace_credentials(replaced, phase, rotation)))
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

impl Direction {
    pub(crate) const fn current_and_ending<T>(self, former: T, next: T) -> (T, T) {
        match self {
            Self::Forward => (next, former),
            Self::Back => (former, next),
        }
    }
}

// --- [CREDENTIALS]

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
    pub administrator: Option<Administrator>,
    pub engine: ServiceEngine,
    pub clients: Vec<Client>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Destination {
    Machine(Id<{ Kind::Machine }>),
    Hosted { server: Box<ObjectReference>, collector: Option<Id<{ Kind::Machine }>>, password: Option<PasswordChange> },
    Dormant,
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PasswordChange {
    #[serde_as(serialize_as = "Exposed")]
    pub former: SecretString,
    #[serde_as(serialize_as = "Exposed")]
    pub next: SecretString,
}

impl Service {
    pub(crate) fn owners(&self) -> impl Iterator<Item = &Address> {
        let administrator = self.administrator.is_some() || matches!(self.destination, Destination::Hosted { password: Some(_), .. });
        self.clients.iter().flat_map(|client| &client.owners).chain(administrator.then_some(&self.address))
    }

    pub(crate) const fn machine(&self) -> Option<&Id<{ Kind::Machine }>> { if let Destination::Machine(machine) = &self.destination { Some(machine) } else { None } }

    pub(crate) fn writer<'service>(&'service self, state: &'service Snapshot) -> Option<&'service Id<{ Kind::Machine }>> {
        let issued = self.machine()?;
        Some(state.replication(&self.instance).map_or(issued, |replication| &replication.writer))
    }

    pub(crate) fn hosts<'service>(&'service self, state: &'service Snapshot) -> impl Iterator<Item = &'service Id<{ Kind::Machine }>> {
        let members = self.machine().into_iter().flat_map(|_| state.services.members(&self.instance)).filter_map(|server| server.machine);
        let collector = if let Destination::Hosted { collector, .. } = &self.destination { collector.as_ref() } else { None };
        chain!(self.writer(state), members, collector, self.relays(state)).unique()
    }

    pub(crate) const fn is_administered(&self) -> bool { self.administrator.is_some() || matches!(self.destination, Destination::Hosted { .. }) }

    pub(crate) fn has_moved(&self, state: &Snapshot) -> bool { self.writer(state) != self.machine() }

    pub(crate) fn issued_at(&mut self, state: &Snapshot) {
        let writer = self.writer(state).cloned();
        if let (Destination::Machine(issued), Some(writer)) = (&mut self.destination, writer) {
            *issued = writer;
        }
    }

    pub(crate) fn holds(&self, login: &Generation) -> bool { login.instance == self.instance && self.clients.iter().any(|client| client.role == login.role) }

    pub(crate) const fn has_clients(&self) -> bool { !self.clients.is_empty() }

    pub(crate) fn relay_count(&self) -> usize { self.administrator.as_ref().and_then(Administrator::relays).map_or(0, BTreeMap::len) }

    pub(crate) fn relays<'state>(&self, state: &'state Snapshot) -> impl Iterator<Item = &'state Id<{ Kind::Machine }>> { state.relays_to(&self.address).filter(|_| self.relay_count() != 0) }

    pub(crate) fn renew_generations(&self, held: &mut Instance, direction: Direction, rotation: Uuid) {
        self.clients.iter().for_each(|Client { role, generation, .. }| {
            _ = match direction.current_and_ending(*generation, Some(rotation)).0 {
                Some(generation) => held.credentials.generations.insert(role.clone(), generation),
                None => held.credentials.generations.remove(role),
            };
        });
    }

    fn settle(&self, held: &mut Instance, phase: Phase, rotation: Uuid) {
        self.renew_generations(held, phase.direction(), rotation);
        self.clients.iter().for_each(|client| client.settle(held, phase));
        self.administrator.iter().for_each(|administrator| administrator.settle(held, phase));
        if let Destination::Hosted { password: Some(PasswordChange { next, .. }), .. } = &self.destination
            && phase.retires()
        {
            drop(held.secrets.insert(Generated::Password, next.clone()));
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Client {
    pub owners: BTreeSet<Address>,
    pub object: String,
    pub role: String,
    pub dormant: bool,
    pub replacement: Replacement,
    pub generation: Option<Uuid>,
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Replacement {
    Postgres(PostgresLogin),
    Valkey {
        former: Login,
        next: Login,
    },
    Bucket {
        former: BucketKey,
        next: BucketKey,
    },
    Migrator {
        #[serde_as(serialize_as = "Exposed")]
        former: SecretString,
        #[serde_as(serialize_as = "Exposed")]
        next: SecretString,
    },
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PostgresLogin {
    pub former: Login,
    pub next: Login,
    #[serde_as(serialize_as = "Exposed")]
    pub standby: SecretString,
}

impl PostgresLogin {
    fn settle(&self, held: &mut Instance, role: &str, (phase, is_issued): (Phase, bool)) {
        let (current, ending) = phase.direction().current_and_ending(&self.former, &self.next);
        held.credentials.sign_in_as(role, current);
        held.overlap(role, Some(ending).filter(|login| phase.overlaps() && is_issued && login.user != role));
        if phase.retires() {
            drop(held.shares.insert(role.to_owned(), ShareCredentials::Login { password: self.standby.clone() }));
        }
    }
}

impl Replacement {
    pub(crate) fn new(held: &Instance, role: &str, object: &str, is_migrator: bool) -> Option<Self> {
        let mut random = UnwrapErr(SysRng);
        let logins = || {
            let (user, password) = held.login(role)?;
            Some((Login { user: user.to_owned(), object: object.to_owned(), password: password.clone() }, Login::generate(object)))
        };
        match held.engine()? {
            Engine::Postgres(_) if is_migrator => Some(Self::Migrator { former: held.share_secret(role, Generated::Password)?.clone(), next: draw(Generated::Password, &mut random) }),
            Engine::Postgres(_) => logins().map(|(former, next)| Self::Postgres(PostgresLogin { former, next, standby: draw(Generated::Password, &mut random) })),
            Engine::KeyValue(_) => logins().map(|(former, next)| Self::Valkey { former, next }),
            Engine::ObjectStorage(_) => {
                let former = BucketKey { id: held.share_secret(role, Generated::AccessKeyId)?.clone(), secret: held.share_secret(role, Generated::SecretAccessKey)?.clone() };
                Some(Self::Bucket { former, next: BucketKey::generate(&mut random) })
            }
            Engine::ReverseProxy => None,
        }
    }
}

impl Client {
    const fn postgres_login(&self) -> Option<(&str, &PostgresLogin)> { if let Replacement::Postgres(login) = &self.replacement { Some((self.role.as_str(), login)) } else { None } }

    fn settle(&self, held: &mut Instance, phase: Phase) {
        let (role, direction) = (self.role.as_str(), phase.direction());
        let is_issued = direction == Direction::Forward || !self.dormant;
        match &self.replacement {
            Replacement::Postgres(login) => login.settle(held, role, (phase, is_issued)),
            Replacement::Valkey { former, next } => {
                let (current, ending) = direction.current_and_ending(former, next);
                held.credentials.sign_in_as(role, current);
                held.overlap(role, (phase.overlaps() && is_issued).then_some(ending));
                drop(held.shares.insert(role.to_owned(), ShareCredentials::Login { password: current.password.clone() }));
            }
            Replacement::Bucket { former, next } => {
                let (current, ending) = direction.current_and_ending(former, next);
                drop(if phase.overlaps() { held.credentials.overlapping_keys.insert(role.to_owned(), ending.id.clone()) } else { held.credentials.overlapping_keys.remove(role) });
                drop(held.shares.insert(role.to_owned(), ShareCredentials::Key { id: current.id.clone(), secret: current.secret.clone() }));
            }
            Replacement::Migrator { next, .. } if phase.retires() => drop(held.shares.insert(role.to_owned(), ShareCredentials::Login { password: next.clone() })),
            Replacement::Migrator { .. } => (),
        }
    }

    pub(crate) fn is_recorded(&self, stored: &Instance, direction: Direction) -> bool {
        let has_secret = |field, expected: &SecretString| stored.share_secret(&self.role, field).is_some_and(|secret| secret.expose_secret() == expected.expose_secret());
        match &self.replacement {
            Replacement::Postgres(PostgresLogin { former, next, .. }) | Replacement::Valkey { former, next } => {
                let (current, _) = direction.current_and_ending(former, next);
                stored.login(&self.role).is_some_and(|(user, password)| user == current.user && password.expose_secret() == current.password.expose_secret())
            }
            Replacement::Bucket { former, next } => has_secret(Generated::AccessKeyId, &direction.current_and_ending(former, next).0.id),
            Replacement::Migrator { former, next } => has_secret(Generated::Password, direction.current_and_ending(former, next).0),
        }
    }
}

// --- [ADMINISTRATORS]

#[derive(Debug, Clone, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Administrator {
    Postgres { former: Login, next: Login, relays: BTreeMap<String, PostgresLogin> },
    Valkey { former: Login, next: Login },
    Bucket { former: BucketKey, next: BucketKey },
}

impl Administrator {
    pub(crate) const fn relays(&self) -> Option<&BTreeMap<String, PostgresLogin>> {
        match self {
            Self::Postgres { relays, .. } => Some(relays),
            Self::Valkey { .. } | Self::Bucket { .. } => None,
        }
    }

    fn settle(&self, held: &mut Instance, phase: Phase) {
        let mut sign_in = |(current, ending): (&Login, &Login), bootstrap: &str| {
            held.credentials.administrator = Some(current.user.clone()).filter(|user| user != bootstrap);
            held.secrets.insert(Generated::Password, current.password.clone());
            Authority::Login(ending.clone())
        };
        let former = match self {
            Self::Postgres { former, next, .. } => sign_in(phase.direction().current_and_ending(former, next), ADMINISTRATOR),
            Self::Valkey { former, next } => sign_in(phase.direction().current_and_ending(former, next), zirbana_valkey::ADMINISTRATOR),
            Self::Bucket { former, next } => {
                let (current, ending) = phase.direction().current_and_ending(former, next);
                held.secrets.extend([(Generated::AccessKeyId, current.id.clone()), (Generated::SecretAccessKey, current.secret.clone())]);
                Authority::Bucket(ending.clone())
            }
        };
        held.credentials.former_administrator = phase.overlaps().then_some(former);
        self.relays().into_iter().flatten().for_each(|(role, relay)| relay.settle(held, role, (phase, true)));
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

zirbana::Rewrite! { Infrastructure: Keys }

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
            let (generation, replacement) = (generation(self, &role)?, Replacement::new(self, &role, share.object(), false)?);
            let previous = self.credentials.generations.get(&role).copied();
            Some((generation, Client { owners: BTreeSet::from([share.owner.clone()]), object: share.object().to_owned(), role, dormant: false, replacement, generation: previous }))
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

    fn overlap(&mut self, role: &str, login: Option<&Login>) {
        drop(match login {
            Some(login) => self.credentials.overlapping_logins.insert(role.to_owned(), login.clone()),
            None => self.credentials.overlapping_logins.remove(role),
        });
    }
}

impl Snapshot {
    fn rotated<'state>(&'state self, instance: &Name) -> Option<&'state Service> {
        let replaced = self.record(&environment_address()).and_then(|record| Rotation::secrets(record.open()?.secrets.as_ref()?))?;
        replaced.services.iter().find(|service| *service.instance == *instance)
    }

    pub(crate) fn is_changing_account_key(&self) -> bool {
        let open = self.record(&environment_address()).and_then(Record::open);
        let is_retiring = open.and_then(|request| Rotation::receipt(request.receipt.as_ref()?)).is_some_and(|progress| progress.phase == Phase::Retiring);
        is_retiring && open.and_then(|request| Rotation::secrets(request.secrets.as_ref()?)).is_some_and(|replaced| replaced.account_key.is_some())
    }

    pub fn valid_clients<'state>(&'state self, instance: &'state Name) -> Result<(Vec<roles::Login<'state>>, Vec<ClientLogin<'state>>), DeploymentError> {
        let (stored, rotated) = (self.services.stored(instance)?, self.rotated(instance));
        let Credentials { overlapping_logins, passing, revoked, .. } = &stored.instance.credentials;
        let renewed = passing.values().chain(rotated.into_iter().flat_map(|service| &service.clients)).filter_map(Client::postgres_login);
        let relays = rotated.and_then(|service| service.administrator.as_ref()?.relays()).into_iter().flatten().map(|(role, login)| (role.as_str(), login));
        let renewed = renewed.chain(relays).flat_map(|(role, PostgresLogin { former, next, .. })| [(role, former), (role, next)]);
        let overlapping = overlapping_logins.iter().map(|(role, login)| (role.as_str(), login));
        let recorded = stored.instance.shares.keys().filter_map(|role| stored.instance.login(role).map(|(user, password)| (role.as_str(), roles::Login { user, password })));
        let revoked = revoked.iter().flat_map(|share| role_names(share).iter().map(str::to_owned).collect::<Vec<_>>()).chain(revoked.iter().cloned()).collect::<BTreeSet<_>>();
        let own = renewed.chain(overlapping).map(|(role, login)| (role, roles::Login::from(login))).chain(recorded).filter(|(role, _)| !revoked.contains(*role));
        let own = own.map(|(role, login)| (login.user, (role, login))).collect::<BTreeMap<_, _>>();
        let (roles, clients): (Vec<_>, Vec<_>) = own
            .into_values()
            .partition_map(|(role, login)| if login.user == role { Either::Left(login) } else { Either::Right(ClientLogin { login, principal: Cow::Borrowed(role), acts_as_principal: true }) });

        let lent = self.lent_logins(instance).filter(|(.., lent)| lent.stage != Stage::Ending).flat_map(|(object, lease, lent)| {
            let (Content::Database(_), Some(Credential::Database { login, reader, .. })) = (&object.content, &lent.credential) else { return Vec::new() };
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
        let administrators = self.rotated(instance).and_then(|service| if let Some(Administrator::Postgres { former, next, .. }) = &service.administrator { Some([former, next]) } else { None });
        let administrators = administrators.into_iter().flatten().map(roles::Login::from);
        let former = former_administrator.iter().filter_map(Authority::login).map(|(user, password)| roles::Login { user, password });
        Ok(ValidLogins {
            administrator: roles::Login { user, password },
            former_administrator: former.chain(administrators).find(|login| login.user != user),
            roles,
            clients,
            replication: replication.iter().map(roles::Login::from).collect(),
            router: router.iter().map(roles::Login::from).collect(),
        })
    }

    fn replace_credentials(&mut self, ReplacedCredentials { services, machines, .. }: &ReplacedCredentials, phase: Phase, rotation: Uuid) {
        services.iter().for_each(|service| self.services.instances.get_mut(&service.instance).into_iter().for_each(|held| service.settle(held, phase, rotation)));
        for (machine, keys) in machines.iter().filter(|(machine, keys)| keys.are_of(self.hosts.get(*machine))) {
            drop(match phase.direction().current_and_ending(keys.recorded.as_ref(), Some(&keys.successor)).0 {
                Some(key) => self.ssh_keys.insert(machine.clone(), key.clone()),
                None => self.ssh_keys.remove(machine),
            });
        }
    }
}
