use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::grant::Access;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::{Name, VariableName};
use zirbana::overrides::{Binding, Override};
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, RecordedAddress, Segment};
use zirbana::resource::connection::Property;
use zirbana::values::View;
use zirbana_docker::networks::SharedNetwork;
use zirbana_docker::{Docker, Project};
use zirbana_placement::connection::{self, DatabaseEndpoint, Endpoint};
use zirbana_placement::placement::Placement;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::reach::{Host, Reader};
use zirbana_postgres::connection::Tls;
use zirbana_provisioning::graph::Action;

use super::exchange::{Contract, Usage};
use super::reach::{Reached, Server, select};
use super::{Grants, Permit};
use crate::DeploymentError;
use crate::errors::refused;
use crate::state::Snapshot;
use crate::state::clients::{Credential, Login};
use crate::state::release::{Contents, Running};

// --- [VALUES] --------------------------------------------------------------------------

const TENANT: &str = "grant";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ABSENCE]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MissingImport {
    pub contract: RecordedAddress,
    pub reason: Absence,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Absence {
    Ungranted,
    Unpinned { pin: RecordedAddress },
    Superseded { pin: RecordedAddress },
    Withdrawn,
    Withheld { fields: BTreeSet<Property> },
    Unready,
    Unissued,
    Unreachable { reason: String },
    Unread { reason: String },
}

impl fmt::Display for MissingImport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { contract, reason } = self;
        let RecordedAddress { producer, address, .. } = contract;
        let apply = fmt::from_fn(|out| write!(out, "Run `zirbana apply {}` at `{}`", producer.environment.name(), producer.backend));
        match reason {
            Absence::Ungranted => write!(out, "`{producer}` does not grant `{address}` to this environment"),
            Absence::Unpinned { pin } => write!(out, "`{contract}` names no revision. Review the grant and state `{pin}`"),
            Absence::Superseded { pin } => write!(out, "`{producer}` no longer offers `{address}` at this revision. Review what changed and state `{pin}`"),
            Absence::Withdrawn => write!(out, "`{producer}` withdrew `{address}`"),
            Absence::Withheld { fields } => write!(out, "the grant of `{contract}` leaves out {}", fields.iter().format_with(", ", |field, out| out(&format_args!("`{}`", field.member())))),
            Absence::Unready => write!(out, "`{producer}` has granted `{address}` and not made it yet. {apply}"),
            Absence::Unissued => write!(out, "`{producer}` has issued no login of `{address}` to this environment yet. {apply}"),
            Absence::Unreachable { reason } => write!(out, "`{contract}` cannot be reached: {reason}"),
            Absence::Unread { reason } => write!(out, "what `{producer}` grants could not be read: {reason}"),
        }
    }
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct ImportReport {
    pub access: Option<Access>,
    pub fields: BTreeSet<Property>,
    pub object: Option<Address>,
    pub missing: Option<MissingImport>,
}

impl fmt::Display for ImportReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { access, fields, object, missing } = self;
        access.iter().try_for_each(|access| write!(out, " to {access}"))?;
        object.iter().try_for_each(|object| write!(out, ", now {object}"))?;
        let fields = fields.iter().format_with(", ", |field, out| out(&format_args!("{}", field.member())));
        write!(out, " [{fields}]")?;
        missing.iter().try_for_each(|missing| write!(out, "\n    {missing}"))
    }
}

// --- [IMPORTS]

#[derive(Debug, Clone)]
pub(crate) struct Import<'grants> {
    contract: &'grants Contract,
    server: &'grants Server,
    fields: BTreeSet<Property>,
    credential: Credential,
}

impl Import<'_> {
    fn values(&self, Reached { sockets, .. }: &Reached<'_>, access: connection::Access<'_>) -> Result<BTreeMap<Property, SecretString>, DeploymentError> {
        let Self { contract: Contract { identity, object, values, .. }, fields, credential: Credential { login, reader: reading, .. }, .. } = self;
        let (host, port) = sockets.first().cloned().ok_or_else(|| refused(object, "answers at no port"))?;
        let endpoint = Endpoint::Database(DatabaseEndpoint { host, port, tls: Tls::Disabled, pool: None });
        let (name, reader) = (Name::try_new(format!("{TENANT}-{identity}"))?, engine_role(TENANT, EngineRole::Reader));
        let credentials = BTreeMap::from([(TENANT, login.into()), (reader.as_str(), reading.as_ref().unwrap_or(login).into())]);
        let database = values.get(&Property::Database).map_or_default(String::as_str);
        let category = ServiceKind::Resource(ResourceKind::Postgres);
        Ok(connection::outputs(category, &name, &endpoint, (TENANT, database), &credentials, access, fields.iter().copied())?.into_iter().collect())
    }
}

impl<'login> From<&'login Login> for connection::Credential<'login> {
    fn from(login: &'login Login) -> Self {
        match login {
            Login::Password { user, password } => Self::Login { user, password },
            Login::Key { id, secret } => Self::Key { id, secret },
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Imports {
    values: BTreeMap<RecordedAddress, BTreeMap<Property, SecretString>>,
    pub networks: BTreeSet<SharedNetwork>,
}

impl Imports {
    pub(crate) fn field(&self, contract: &RecordedAddress, field: Property) -> Result<Option<SecretString>, DeploymentError> {
        let values = self.values.get(contract).ok_or_else(|| DeploymentError::Unresolved("a field another backend grants"))?;
        Ok(values.get(&field).cloned())
    }

    pub(crate) fn variables(&self, view: View<'_>, app: &App) -> Vec<(VariableName, SecretString)> {
        let bound = app.connections().filter_map(|(key, connection)| match view.binding(app, key) {
            Some((_, Binding::Granted(contract))) => Some((self.values.get(contract)?, connection.fields)),
            _ => None,
        });
        bound.flat_map(|(values, fields)| fields.into_iter().filter_map(|field| Some((field.variable, values.get(&field.property)?.clone())))).collect()
    }
}

impl Grants {
    // --- [RESOLUTION]

    pub(crate) fn import(&self, owner: &Address, address: &RecordedAddress, fields: &BTreeSet<Property>) -> Result<Import<'_>, Absence> {
        let exchange = self.exchange.as_ref().ok_or_else(|| self.failure.clone().map_or(Absence::Ungranted, |reason| Absence::Unread { reason }))?;
        let contracts = match self.others.get(&address.producer) {
            Some(Ok(publication)) => &publication.contracts,
            Some(Err(reason)) => return Err(Absence::Unread { reason: reason.clone() }),
            None => return Err(Absence::Ungranted),
        };
        let offered = contracts.iter().find(|(_, contract)| contract.object == address.address && contract.consumers.get(&exchange.own).is_some_and(|admission| admission.permit == Permit::Offered));
        let offered = offered.map(|(&revision, _)| RecordedAddress { revision: Some(revision), ..address.clone() });
        let otherwise = |found: fn(RecordedAddress) -> Absence, none: Absence| offered.clone().map_or(none, found);
        let superseded = |none: Absence| otherwise(|pin| Absence::Superseded { pin }, none);
        let revision = address.revision.ok_or_else(|| otherwise(|pin| Absence::Unpinned { pin }, Absence::Ungranted))?;
        let admitted = contracts.get(&revision).and_then(|contract| Some((contract, contract.consumers.get(&exchange.own)?)));
        let (contract, admission) = admitted.ok_or_else(|| superseded(Absence::Ungranted))?;
        match admission.permit {
            Permit::Offered => (),
            Permit::Withdrawn if self.own.uses.get(owner).is_some_and(|uses| uses.contains_key(address)) => (),
            Permit::Withdrawn => return Err(superseded(Absence::Withdrawn)),
        }
        let withheld = fields.iter().copied().filter(|field| !contract.terms.fields.contains_key(field)).collect::<BTreeSet<_>>();
        withheld.is_empty().ok_or(Absence::Withheld { fields: withheld })?;
        let (server, issued) = (contract.server.as_ref().ok_or(Absence::Unready)?, admission.issued.as_ref().ok_or(Absence::Unissued)?);
        let credential = exchange.open_credential(issued).map_err(|failure| Absence::Unread { reason: failure.to_string() })?;
        Ok(Import { contract, server, fields: fields.clone(), credential })
    }

    pub(crate) fn field(&self, (owner, machine): (&Address, &Name), (contract, field): (&RecordedAddress, Property), access: connection::Access<'_>) -> Result<Option<SecretString>, DeploymentError> {
        let unissued = || DeploymentError::unsupplied(contract.clone().into(), field.member());
        let import = self.import(owner, contract, &BTreeSet::from([field])).map_err(|reason| match reason {
            Absence::Unready | Absence::Unissued => unissued(),
            reason => refused(owner, MissingImport { contract: contract.clone(), reason }.to_string()),
        })?;
        let reached = self.reached(&import, &contract.producer, (machine, self.own.machines.get(machine))).map_err(|_| unissued())?;
        Ok(import.values(reached.first(), access)?.remove(&field))
    }

    pub(crate) fn missing(&self, placement: Option<&Placement>) -> BTreeMap<Address, BTreeSet<MissingImport>> {
        let missing = self.demands.iter().map(|(owner, contracts)| {
            let absent = contracts.iter().filter_map(|(contract, fields)| {
                let reached = self.import(owner, contract, fields).and_then(|import| {
                    let machines = placement.map_or_default(|placement| placed(placement, owner));
                    machines.into_keys().try_for_each(|machine| self.reached(&import, &contract.producer, (machine.name(), self.own.machines.get(machine.name()))).map(drop))
                });
                Some(MissingImport { contract: contract.clone(), reason: reached.err()? })
            });
            (owner.clone(), absent.collect::<BTreeSet<_>>())
        });
        missing.filter(|(_, absent)| !absent.is_empty()).collect()
    }

    fn reached<'contract>(&self, import: &Import<'contract>, producer: &EnvironmentAddress, (machine, host): (&Name, Option<&Host>)) -> Result<NEVec<Reached<'contract>>, Absence> {
        let own = self.exchange.as_ref().map(|exchange| &exchange.own).ok_or(Absence::Ungranted)?;
        let host = host.ok_or_else(|| Absence::Unreachable { reason: format!("the addresses of machine:{machine} are not known before an apply reaches it") })?;
        import.server.reached((producer, own), (machine, host), Reader::Container).map_err(|unreached| Absence::Unreachable { reason: unreached.to_string() })
    }

    pub(crate) async fn supply(&self, owner: &Address, (machine, docker, project): (&Id<{ Kind::Machine }>, &Docker, &Project), access: connection::Access<'_>) -> Result<Imports, DeploymentError> {
        let host = (machine.name(), self.own.machines.get(machine.name()));
        let imported = self.demands.get(owner).into_iter().flatten().map(|(contract, fields)| {
            let import = self.import(owner, contract, fields).and_then(|import| Ok((contract, (self.reached(&import, &contract.producer, host)?, import))));
            import.map_err(|reason| refused(owner, MissingImport { contract: contract.clone(), reason }.to_string()))
        });
        let imported = imported.collect::<Result<BTreeMap<_, _>, _>>()?;
        if imported.is_empty() {
            return Ok(Imports::default());
        }
        let selected = select(docker, project, machine, imported.iter().map(|(contract, (reached, _))| (*contract, reached.clone())).collect()).await?;
        imported.into_iter().try_fold(Imports::default(), |mut imports, (contract, (_, import))| {
            if let Some(reached) = selected.get(contract) {
                imports.values.insert(contract.clone(), import.values(reached, access)?);
                imports.networks.extend(reached.network.clone());
            }
            Ok(imports)
        })
    }

    pub(crate) fn generation(&self, contract: &RecordedAddress) -> Option<Uuid> {
        let publication = self.others.get(&contract.producer)?.as_ref().ok()?;
        Some(publication.contracts.get(&contract.revision?)?.consumers.get(&self.exchange.as_ref()?.own)?.issued.as_ref()?.generation)
    }

    pub(crate) fn generations(&self, owner: &Address) -> BTreeMap<RecordedAddress, Option<Uuid>> {
        self.demands.get(owner).into_iter().flat_map(BTreeMap::keys).map(|contract| (contract.clone(), self.generation(contract))).collect()
    }

    pub(crate) fn contracts(&self, missing: &BTreeMap<Address, BTreeSet<MissingImport>>) -> BTreeMap<RecordedAddress, ImportReport> {
        let absences = missing.values().flatten().map(|MissingImport { contract, reason }| (contract, reason)).collect::<BTreeMap<_, _>>();
        let contracts = self.demands.values().flat_map(BTreeMap::keys).collect::<BTreeSet<_>>().into_iter().map(|address| {
            let offered = self.others.get(&address.producer).and_then(|read| read.as_ref().ok()).and_then(|publication| {
                let named = |(revision, contract): &(&Uuid, &Contract)| address.revision.map_or_else(|| contract.object == address.address, |pinned| pinned == **revision);
                publication.contracts.iter().find(named)
            });
            let terms = offered.map(|(_, contract)| &contract.terms);
            let object = offered.map(|(_, contract)| contract.object.clone()).filter(|object| *object != address.address);
            let missing = absences.get(address).map(|&reason| MissingImport { contract: address.clone(), reason: reason.clone() });
            (address.clone(), ImportReport { access: terms.map(|terms| terms.access), fields: terms.map_or_default(|terms| terms.fields.keys().copied().collect()), object, missing })
        });
        contracts.collect()
    }

    // --- [USES]

    pub(crate) fn planned_uses(&self, view: View<'_>, placement: &Placement, is_included: impl Fn(&Address) -> bool) -> BTreeMap<Address, BTreeMap<RecordedAddress, Usage>> {
        let overrides = view.environment.map_or_default(|named| named.overrides.as_slice());
        let planned = self.demands.iter().filter(|(owner, _)| is_included(owner)).map(|(owner, contracts)| {
            let on = placed(placement, owner).into_iter().map(|(machine, replicas)| (machine.name().clone(), replicas)).collect::<BTreeMap<_, _>>();
            let app = owner.root().try_as_app_ref().and_then(|name| view.document.app(name));
            let uses = contracts.keys().map(|contract| (contract.clone(), Usage { generation: None, on: on.clone(), reserved_connections: reserved_connections(app, overrides, contract) }));
            (owner.clone(), uses.collect())
        });
        planned.collect()
    }

    pub(crate) fn current_uses(state: &Snapshot) -> Result<BTreeMap<Address, BTreeMap<RecordedAddress, Usage>>, DeploymentError> {
        let current = |app: &Address| state.record(&app.child(Segment::Release)).and_then(|record| record.current.as_ref());
        let replaced = state.released().filter(|(app, request)| !state.is_stopped() && current(app).is_some_and(|current| current.work != request.work)).unique_by(|(app, _)| *app);
        let retained = replaced.map(|(app, request)| Ok((app.clone(), Contents::read(request)?.imports.into_keys().map(|contract| (contract, Usage::default())).collect::<Vec<_>>())));
        let running = state
            .apps()
            .flat_map(|(name, record)| record.live().filter(|request| request.action != Action::Remove).map(move |request| (Address::from(Segment::App(name.clone())), request)))
            .map(|(owner, request)| {
                let replicas = Running::read(request)?.map_or_default(|running| running.containers.into_keys().filter_map(|replica| replica.machine).counts());
                let (on, Contents { app, overrides, imports, .. }) = (replicas.into_iter().collect::<BTreeMap<_, _>>(), Contents::read(request)?);
                let uses = imports.into_iter().map(|(contract, generation)| {
                    let reserved_connections = reserved_connections(Some(&app), &overrides, &contract);
                    (contract, Usage { generation, on: on.clone(), reserved_connections })
                });
                Ok((owner, uses.collect()))
            });
        let apps = retained.chain(running).collect::<Result<Vec<_>, DeploymentError>>()?;
        Ok(joined(apps.into_iter().map(|(owner, uses)| (owner, uses.into_iter().collect()))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn joined(uses: impl IntoIterator<Item = (Address, BTreeMap<RecordedAddress, Usage>)>) -> BTreeMap<Address, BTreeMap<RecordedAddress, Usage>> {
    let uses = uses.into_iter().flat_map(|(owner, uses)| uses.into_iter().map(move |(contract, usage)| ((owner.clone(), contract), usage)));
    let joined = uses.into_grouping_map().reduce(|usage, _, other| usage.joined(other));
    grouped(joined.into_iter().map(|((owner, contract), usage)| (owner, [(contract, usage)])))
}

pub(super) fn demands(view: View<'_>) -> BTreeMap<Address, BTreeMap<RecordedAddress, BTreeSet<Property>>> {
    let requests = view.apps().flat_map(|app| {
        app.connections().filter_map(move |(key, connection)| match view.binding(app, key) {
            Some((_, Binding::Granted(contract))) => Some((Address::from(&app.id), [(contract.clone(), connection.fields.into_iter().map(|field| field.property).collect::<Vec<_>>())])),
            _ => None,
        })
    });
    let demands = grouped::<_, _, Vec<_>>(requests);
    demands.into_iter().map(|(owner, contracts)| (owner, grouped(contracts))).collect()
}

fn placed<'placement>(placement: &'placement Placement, owner: &Address) -> BTreeMap<&'placement Id<{ Kind::Machine }>, usize> {
    let processes = placement.processes.iter().filter(|run| Address::from(&run.process.app) == *owner).flat_map(|run| run.on.iter().map(|(machine, replicas)| (machine, replicas.get())));
    processes.into_grouping_map().sum().into_iter().collect()
}

fn reserved_connections(app: Option<&App>, overrides: &[Override], contract: &RecordedAddress) -> u32 {
    let requests =
        app.into_iter().flat_map(|app| overrides.iter().filter(|row| row.app == app.id).flat_map(|row| &row.resources).filter_map(|(key, binding)| Some((app.resources.get(key)?, binding))));
    let bound = requests.filter(|(_, binding)| matches!(binding, Binding::Granted(address) if address == contract));
    let reserved = bound.filter_map(|(request, _)| Some(request.try_as_postgres_ref()?.limits.reserved_connections)).reduce(u32::saturating_add);
    reserved.unwrap_or_else(|| u32::from(contract.address.kind() == Kind::Database))
}
