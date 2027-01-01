use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools, chain};
use uuid::Uuid;
use zirbana::grant::Access;
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind};
use zirbana_certificates::acme::AccountKey;
use zirbana_mesh_networks::Membership;
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::roles::{self, ClientLogin, ValidLogins};
use zirbana_provisioning::outputs::Secret;

use super::{Infrastructure, stored};
use crate::DeploymentError;
use crate::machines::connections::ManagedKey;
use crate::state::grants::{self, Content};
use crate::state::logins::{Credential, Direction, Phase};
use crate::state::record::Instance;
use crate::state::{Snapshot, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ROTATIONS]

#[stored]
pub struct Rotation {
    pub requested: BTreeSet<Address> = BTreeSet::new(),
    pub programs: BTreeSet<Address> = BTreeSet::new(),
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
}

#[stored(Default)]
pub struct ReplacedCredentials {
    pub(crate) machines: BTreeMap<Id<{ Kind::Machine }>, Keys> = BTreeMap::new(),
    pub(crate) meshes: BTreeMap<Uuid, BTreeMap<Id<{ Kind::Machine }>, Membership>> = BTreeMap::new(),
    pub account_key: Option<AccountKey> = None,
}

// --- [MACHINES]

#[stored]
pub(crate) struct Keys {
    pub host: Option<String>,
    pub former: Option<KeyLogin>,
    pub is_supplied: bool,
    pub recorded: Option<ManagedKey>,
    pub successor: ManagedKey,
}

impl Keys {
    pub(crate) fn are_of(&self, host: Option<&String>) -> bool { self.host.as_ref() == host }
}

#[stored]
pub(crate) struct KeyLogin {
    pub public: String,
    pub private: Option<Secret>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

zirbana::Rewrite! { Infrastructure: AccountKey }

impl Snapshot {
    pub fn valid_logins<'state>(&'state self, instance: &'state Name) -> Result<ValidLogins<'state>, DeploymentError> {
        let (stored, (roles, clients)) = (self.services.stored(instance)?, self.valid_clients(instance)?);
        let (former, members) = (stored.instance.administrator.as_ref().and_then(|login| login.other()?.try_as_password_ref()), stored.instance.member_logins.as_ref());
        Ok(ValidLogins {
            administrator: stored.administrator()?.into(),
            former_administrator: former.map(roles::Login::from),
            roles,
            clients,
            services: members.iter().flat_map(|members| members.services()).collect(),
        })
    }

    pub(crate) fn is_changing_account_key(&self) -> bool {
        let open = self.open(&environment_address());
        let is_retiring = open.and_then(|request| request.receipt_of::<Rotation>()).is_some_and(|progress| progress.phase == Phase::Retiring);
        is_retiring && open.and_then(|request| request.secrets_of::<Rotation>()).is_some_and(|replaced| replaced.account_key.is_some())
    }

    pub(crate) fn valid_clients<'state>(&'state self, instance: &'state Name) -> Result<(Vec<roles::Login<'state>>, Vec<ClientLogin<'state>>), DeploymentError> {
        let open = self.services.stored(instance)?.instance.logins.iter().filter(|(_, login)| !login.is_revoked);
        let own = open.flat_map(|(role, login)| login.valid().filter_map(Credential::try_as_password_ref).map(move |valid| (role.as_str(), roles::Login::from(valid))));
        let (roles, clients): (Vec<_>, Vec<_>) =
            own.partition_map(|(role, login)| if login.user == role { Either::Left(login) } else { Either::Right(ClientLogin { login, principal: Cow::Borrowed(role), acts_as_principal: true }) });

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

    pub(crate) fn replace_credentials(&mut self, ReplacedCredentials { machines, .. }: &ReplacedCredentials, phase: Phase) {
        self.services.instances.values_mut().flat_map(Instance::rotating_mut).filter_map(|login| login.next.as_mut()).for_each(|next| next.phase = phase);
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
