use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use uuid::Uuid;
use zirbana::grant::Access;
use zirbana::project::{Rename, Renames};
use zirbana::reference::Address;
use zirbana_placement::catalog::Generated;
use zirbana_placement::services::Share;
use zirbana_postgres::Demand;
use zirbana_postgres::connection::NamedPool;
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::roles::{Budget, IssuedLogin};
use zirbana_provisioning::outputs::Exposed;

use super::record::draw;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CREDENTIALS]

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Credential {
    pub login: Login,
    pub reader: Option<Login>,
    pub pool: Option<NamedPool>,
}

impl Credential {
    fn draw(access: Access, user: String) -> Self {
        let reader = match access {
            Access::Read => None,
            Access::Write => Some(Login::draw(format!("{user}_read"))),
        };
        Self { login: Login::draw(user), reader, pool: None }
    }

    fn passwords(&self) -> impl Iterator<Item = (&str, &SecretString)> { iter::chain([&self.login], &self.reader).filter_map(Login::password) }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Login {
    Password {
        user: String,
        #[serde_as(serialize_as = "Exposed")]
        password: SecretString,
    },
    Key {
        #[serde_as(serialize_as = "Exposed")]
        id: SecretString,
        #[serde_as(serialize_as = "Exposed")]
        secret: SecretString,
    },
}

impl Login {
    fn draw(user: String) -> Self { Self::Password { user, password: draw(Generated::Password, &mut UnwrapErr(SysRng)) } }

    fn password(&self) -> Option<(&str, &SecretString)> {
        match self {
            Self::Password { user, password } => Some((user, password)),
            Self::Key { .. } => None,
        }
    }
}

// --- [LOGINS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Stage {
    Issuing,
    Active,
    Ending,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Home {
    share: String,
    database: String,
}

impl From<&Share> for Home {
    fn from(share: &Share) -> Self { Self { share: share.native_name.clone(), database: share.object().to_owned() } }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientLogin {
    generation: Uuid,
    stage: Stage,
    demand: Demand,
    home: Home,
    credential: Credential,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Client {
    access: Access,
    demand: Demand,
    home: Home,
    logins: Vec<ClientLogin>,
}

impl Client {
    pub(crate) fn credential(&self) -> Option<(Uuid, &Credential)> { self.logins.iter().rfind(|login| login.stage == Stage::Active).map(|login| (login.generation, &login.credential)) }

    // --- [TRANSITIONS]

    pub(crate) fn serve(&mut self, demand: Demand) {
        self.demand = demand;
        if self.logins.iter().all(|login| login.stage == Stage::Ending || login.home != self.home) {
            self.issue();
        }
    }

    pub(crate) fn issue(&mut self) {
        let is_pending = self.logins.iter().any(|login| login.stage == Stage::Issuing && login.home == self.home);
        self.logins.extend((!is_pending).then(|| {
            let generation = Uuid::new_v4();
            let credential = Credential::draw(self.access, format!("login_{}", generation.simple()));
            ClientLogin { generation, stage: Stage::Issuing, demand: self.demand, home: self.home.clone(), credential }
        }));
    }

    pub(crate) fn end_former(&mut self, has_left: impl Fn(Uuid) -> bool) {
        let active = self.logins.iter().rposition(|login| login.stage == Stage::Active && login.home == self.home).unwrap_or_default();
        self.logins.iter_mut().take(active).filter(|login| has_left(login.generation)).for_each(|login| login.stage = Stage::Ending);
    }

    fn end(&mut self) { self.logins.iter_mut().for_each(|login| login.stage = Stage::Ending); }
}

// --- [CLIENTS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoginReference {
    pub address: Address,
    revision: Uuid,
    generation: Uuid,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Clients(BTreeMap<Address, BTreeMap<Uuid, Client>>);

impl Rename for Clients {
    fn renamed(self, renames: &Renames) -> Self { Self(self.0.into_iter().map(|(address, revisions)| (address.renamed(renames), revisions)).collect()) }
}

impl Clients {
    pub(crate) const fn is_empty(&self) -> bool { self.0.is_empty() }

    pub(crate) fn get(&self, address: &Address, revision: Uuid) -> Option<&Client> { self.0.get(address)?.get(&revision) }

    fn logins(&self) -> impl Iterator<Item = (&Client, &ClientLogin)> { self.0.values().flat_map(BTreeMap::values).flat_map(|client| client.logins.iter().map(move |login| (client, login))) }

    // --- [TRANSITIONS]

    pub(crate) fn admit(&mut self, (address, revision): &(Address, Uuid), share: Option<&Share>, access: Access) -> Option<&mut Client> {
        let Some(share) = share else { return self.0.get_mut(address)?.get_mut(revision) };
        let client = self.0.entry(address.clone()).or_default().entry(*revision).or_insert_with(|| Client { access, demand: Demand::default(), home: share.into(), logins: Vec::new() });
        client.home = share.into();
        Some(client)
    }

    pub(crate) fn end_absent(&mut self, admitted: &BTreeSet<&(Address, Uuid)>) {
        let clients = self.0.iter_mut().flat_map(|(address, revisions)| revisions.iter_mut().map(move |(&revision, client)| ((address.clone(), revision), client)));
        clients.filter(|(key, _)| !admitted.contains(key)).for_each(|(_, client)| client.end());
    }

    pub(crate) fn is_settled(&self) -> bool { self.pending().chain(self.ending()).next().is_none() }

    pub(crate) fn pending(&self) -> impl Iterator<Item = LoginReference> {
        self.references(|client, login| match login.stage {
            Stage::Issuing => true,
            Stage::Active => login.demand != client.demand,
            Stage::Ending => false,
        })
    }

    pub(crate) fn ending(&self) -> impl Iterator<Item = LoginReference> { self.references(|_, login| login.stage == Stage::Ending) }

    fn references(&self, includes: impl Fn(&Client, &ClientLogin) -> bool + Copy) -> impl Iterator<Item = LoginReference> {
        self.0.iter().flat_map(move |(address, revisions)| {
            revisions.iter().flat_map(move |(&revision, client)| {
                let included = client.logins.iter().filter(move |login| includes(client, login));
                included.map(move |login| LoginReference { address: address.clone(), revision, generation: login.generation })
            })
        })
    }

    pub(crate) fn settle(&mut self, LoginReference { address, revision, generation }: &LoginReference) {
        if let Some(client) = self.0.get_mut(address).and_then(|revisions| revisions.get_mut(revision)) {
            client.logins.retain(|login| login.generation != *generation || login.stage != Stage::Ending);
            if let Some(login) = client.logins.iter_mut().find(|login| login.generation == *generation) {
                (login.stage, login.demand) = (Stage::Active, client.demand);
            }
        }
        self.prune();
    }

    pub(crate) fn release(&mut self, share: &str) {
        self.0.values_mut().flat_map(BTreeMap::values_mut).for_each(|client| client.logins.retain(|login| login.home.share != share));
        self.prune();
    }

    fn prune(&mut self) {
        self.0.values_mut().for_each(|revisions| revisions.retain(|_, client| !client.logins.is_empty()));
        self.0.retain(|_, revisions| !revisions.is_empty());
    }

    // --- [SERVERS]

    pub(crate) fn database_logins<'record>(&'record self, roles: impl Fn(&str) -> Option<&'record RoleNames>) -> impl Iterator<Item = IssuedLogin<'record>> {
        let serving = self.logins().filter(|(_, login)| login.stage != Stage::Ending);
        serving.filter_map(move |(client, login)| Some((client, login, roles(&login.home.share)?))).flat_map(|(client, login, roles)| {
            let principal = match client.access {
                Access::Read => &roles.reader,
                Access::Write => &roles.editor,
            };
            let (own, reader) = (login.credential.login.password(), login.credential.reader.as_ref().and_then(Login::password));
            let budgets = own.into_iter().flat_map(move |(user, password)| {
                iter::chain([(user, password, principal, Budget::Own(client.demand))], reader.map(|(reads, password)| (reads, password, &roles.reader, Budget::Reader(user))))
            });
            budgets.map(move |(user, password, principal, budget)| IssuedLogin { user, principal, password, database: &login.home.database, budget })
        })
    }

    pub(crate) fn ended_users(&self, LoginReference { address, revision, generation }: &LoginReference) -> impl Iterator<Item = &str> {
        let ended = self.get(address, *revision).into_iter().flat_map(|client| &client.logins).filter(|login| login.generation == *generation);
        ended.flat_map(|login| login.credential.passwords()).map(|(user, _)| user)
    }

    pub(crate) fn users(&self, database: &str) -> impl Iterator<Item = &str> {
        self.logins().filter(move |(_, login)| login.home.database == database).flat_map(|(_, login)| login.credential.passwords()).map(|(user, _)| user)
    }
}
