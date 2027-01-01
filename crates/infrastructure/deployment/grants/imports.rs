use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::join_all;
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use uuid::Uuid;
use zirbana::View;
use zirbana::app::App;
use zirbana::declaration::Lookup;
use zirbana::errors::grouped;
use zirbana::grant::{KnownSince, Terms};
use zirbana::names::VariableName;
use zirbana::overrides::{Binding, Override};
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Kind, RecordedAddress, Segment};
use zirbana::resource::connection::Property;
use zirbana::values::Supplier;
use zirbana_docker::SharedNetwork;
use zirbana_placement::placement::Placement;
use zirbana_provisioning::graph::{Action, Wait};
use zirbana_reachability::networks::{Carrier, Topology};
use zirbana_reachability::paths::{Caller, Encryption, Namespace, Path};
use zirbana_state::exchange::{self, Connection, Contract, ContractId, Permit, Reading, Receipt, Use};

use super::Grants;
use super::supplies::ProgramConnection;
use crate::DeploymentError;
use crate::errors::failure::report;
use crate::errors::refused;
use crate::host::ownership;
use crate::network::connectivity::Probe;
use crate::network::connectivity::callers::CallerPath;
use crate::state::Snapshot;
use crate::state::grants::{Backends, Demand};
use crate::state::release::{Contents, WaitingVersion};
use crate::state::work::Work;

// --- [TYPES] ---------------------------------------------------------------------------

#[report(Clone, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub enum Absence {
    Ungranted,
    Unpinned { pin: RecordedAddress },
    Withdrawn,
    Revoked,
    Withheld { fields: BTreeSet<Property> },
    Unissued,
    Unsealed,
    Unlocated { target: ComputeTarget },
    Apart { target: ComputeTarget, networks: String, server: String },
    Unadmitted { target: ComputeTarget },
    Unread { reason: String },
}

impl Absence {
    fn new(contract: &RecordedAddress, absence: &exchange::Absence) -> Self {
        match absence {
            exchange::Absence::Ungranted => Self::Ungranted,
            exchange::Absence::Superseded { revision } => Self::Unpinned { pin: pinned(contract, *revision) },
            exchange::Absence::Withdrawn => Self::Withdrawn,
            exchange::Absence::Revoked => Self::Revoked,
            exchange::Absence::Unissued => Self::Unissued,
            exchange::Absence::Unsealed => Self::Unsealed,
            exchange::Absence::Unannounced | exchange::Absence::Unread(_) => Self::Unread { reason: Report::new(absence).to_string() },
        }
    }

    pub fn of(&self, contract: &RecordedAddress) -> impl fmt::Display {
        fmt::from_fn(move |out| {
            let RecordedAddress { producer, address, revision } = contract;
            let apply = fmt::from_fn(|out| write!(out, "`zirbana apply {}` at `{}`", producer.environment.name(), producer.backend));
            match self {
                Self::Ungranted => write!(
                    out,
                    "`{producer}` does not offer `{address}` to this environment yet. State the grant there and run {apply}. The next plan here names the revision to state. \
                     Until then an `apply` here goes on without this program, and lends what this environment grants"
                ),
                Self::Unpinned { pin } if revision.is_none() => write!(out, "`{contract}` names no revision. Review the grant and state `{pin}`"),
                Self::Unpinned { pin } => write!(out, "`{producer}` no longer offers `{address}` at this revision. Review what changed and state `{pin}`"),
                Self::Withdrawn => write!(out, "`{producer}` withdrew `{address}`"),
                Self::Revoked => write!(out, "`{producer}` revoked the access of this environment to `{address}`"),
                Self::Withheld { fields } => write!(out, "the grant of `{contract}` leaves out {}", fields.iter().format_with(", ", |field, out| out(&format_args!("`{}`", field.member())))),
                Self::Unissued => {
                    let step = fmt::from_fn(|out| match KnownSince::of(address.kind()) {
                        Some(KnownSince::Login) | None => write!(out, "issue its login of `{address}`"),
                        Some(KnownSince::Definition) => write!(out, "publish the address of `{address}`"),
                        Some(KnownSince::Order) => write!(out, "publish the address of `{address}` once it is ordered"),
                    });
                    write!(out, "waits for `{producer}` to {step}. An `apply` here asks for it and goes on without this program. Then the controller there does it, or {apply}")
                }
                Self::Unsealed => write!(out, "`{producer}` seals its logins, and this environment has no state key to open one. Give the state or the exchange a store with a key"),
                Self::Unlocated { target } => write!(out, "`{contract}` cannot be reached yet, as the addresses of {target} are not known before an apply reaches it"),
                Self::Apart { target, networks, server } => write!(
                    out,
                    "no network connects {target} ({networks}) with the server of `{contract}` ({server}). Peer two of their networks, join both machines to one mesh, \
                     or run this program on that machine"
                ),
                Self::Unadmitted { target } => write!(out, "waits for `{producer}` to admit {target} to the server of `{address}`, which the controller there does, or {apply}"),
                Self::Unread { reason } => write!(out, "what `{producer}` grants could not be read: {reason}"),
            }
        })
    }

    pub(crate) fn wait(&self, contract: &RecordedAddress) -> Wait {
        let value = match self {
            Self::Ungranted | Self::Withdrawn | Self::Revoked | Self::Withheld { .. } | Self::Unread { .. } => "grant",
            Self::Unpinned { .. } => "revision",
            Self::Unissued if KnownSince::of(contract.address.kind()) != Some(KnownSince::Login) => "address",
            Self::Unissued | Self::Unsealed => "login",
            Self::Unlocated { .. } | Self::Apart { .. } | Self::Unadmitted { .. } => "path",
        };
        Wait::Values([value.to_owned()].into())
    }
}

#[report(Clone, PartialEq, Eq)]
pub struct ImportReport {
    pub terms: Option<Terms> = None,
    pub object: Option<Address> = None,
    pub missing: Option<Absence> = None,
    pub paths: Vec<CallerPath<String>> = Vec::new(),
}

impl ImportReport {
    pub fn of(&self, contract: &RecordedAddress) -> impl fmt::Display {
        fmt::from_fn(move |out| {
            let Self { terms, object, missing, paths } = self;
            terms.iter().try_for_each(|terms| write!(out, " to {terms}"))?;
            object.iter().try_for_each(|object| write!(out, ", now {object}"))?;
            missing.iter().try_for_each(|missing| write!(out, "\n    {}", missing.of(contract)))?;
            paths.iter().try_for_each(|path| write!(out, "\n    {path}"))
        })
    }
}

#[derive(Debug, Default)]
pub(crate) struct Imports {
    connections: BTreeMap<RecordedAddress, ProgramConnection>,
    pub networks: BTreeSet<SharedNetwork>,
}

impl Imports {
    pub(crate) fn certificates(&self) -> impl Iterator<Item = (String, String)> { self.connections.values().filter_map(|connection| connection.certificate.clone()) }

    pub(crate) fn field(&self, contract: &RecordedAddress, field: Property) -> Result<Option<SecretString>, DeploymentError> {
        let connection = self.connections.get(contract).ok_or_else(|| DeploymentError::unresolved("a field another backend grants"))?;
        Ok(connection.values.get(&field).cloned())
    }

    pub(crate) fn variables(&self, view: &View<'_>, app: &App) -> Vec<(VariableName, SecretString)> {
        let bound = app.connections().filter_map(|connection| match view.binding(connection) {
            Some((_, Binding::Granted(contract))) => Some((&self.connections.get(contract)?.values, connection.fields())),
            _ => None,
        });
        bound.flat_map(|(values, fields)| fields.filter_map(|field| Some((field.variable, values.get(&field.property)?.clone())))).collect()
    }
}

struct Borrower<'held> {
    program: Address,
    app: Option<&'held App>,
    overrides: &'held [Override],
    copies: BTreeMap<ComputeTarget, usize>,
}

impl<'held> Borrower<'held> {
    fn new(program: Address, contents: Option<&'held Contents>, copies: BTreeMap<ComputeTarget, usize>) -> Self {
        Self { program, app: contents.map(|contents| &contents.app), overrides: contents.map_or(&[], |contents| contents.overrides.as_slice()), copies }
    }

    fn used(&self, contract: &RecordedAddress, taken: Option<BTreeSet<Uuid>>) -> Option<((Address, ContractId<EnvironmentAddress>), Use<Backends>)> {
        let rows = self
            .app
            .into_iter()
            .flat_map(|app| self.overrides.iter().filter(|row| row.app == app.id).flat_map(|row| &row.resources).filter_map(|(key, binding)| Some((app.resources.get(key)?, binding))));
        let bound = rows.filter(|(_, binding)| matches!(binding, Binding::Granted(address) if address == contract));
        let stated = bound.filter_map(|(request, _)| Some(request.try_as_postgres_ref()?.limits.reserved_connections)).reduce(u32::saturating_add);
        let reserved_connections = match stated {
            _ if self.copies.is_empty() => 0,
            Some(stated) => stated,
            None => (contract.address.kind() == Kind::Database).into(),
        };
        let demand = Demand { copies: self.copies.values().sum(), reserved_connections };
        Some(((self.program.clone(), identified(contract)?), Use { on: self.copies.keys().cloned().collect(), demand, taken, yields: false }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Grants {
    pub(crate) fn missing(&self, placement: &Placement) -> BTreeMap<Address, BTreeMap<RecordedAddress, Absence>> {
        let absent = self.demands.iter().map(|(program, contracts)| (program.clone(), self.absent(program, contracts, &placement.on(program).occupied().keys())));
        absent.filter(|(_, absent)| !absent.is_empty()).collect()
    }

    pub(crate) fn waiting(&self, state: &Snapshot) -> BTreeMap<Address, BTreeMap<RecordedAddress, Absence>> {
        let absent = state.waiting.iter().map(|(program, release)| (program.clone(), self.absent(program, &release.imports, &release.copies().keys())));
        absent.filter(|(_, absent)| !absent.is_empty()).collect()
    }

    pub(crate) fn receipts(&self, program: &Address) -> BTreeMap<RecordedAddress, Receipt> {
        let demanded = self.demands.get(program).into_iter().flatten();
        demanded.filter_map(|(contract, fields)| Some((contract.clone(), self.import(program, contract, fields).ok()?.receipt))).collect()
    }

    pub(super) fn brings_logins(&self, state: &Snapshot) -> bool {
        let starts = |(program, release): (&Address, &WaitingVersion)| release.refused.is_none() && self.absent(program, &release.imports, &release.copies().keys()).is_empty();
        let rolling = state.rolling_apps().map(|app| Address::from(&app)).collect::<BTreeSet<_>>();
        let renews = |(program, held): (Address, &BTreeMap<RecordedAddress, Receipt>)| {
            let received = self.receipts(&program);
            let is_outdated = !rolling.contains(&program) && held.iter().any(|(contract, receipt)| received.get(contract).is_some_and(|next| next != receipt));
            is_outdated
                && self.demands.get(&program).is_some_and(|contracts| {
                    let on = state.uses().filter(|((user, _), _)| *user == program).flat_map(|(_, used)| used.on).collect::<BTreeSet<_>>();
                    self.absent(&program, contracts, &on.iter()).is_empty()
                })
        };
        state.waiting.iter().any(starts) || state.imports().into_iter().any(renews)
    }

    fn import<'field>(&self, program: &Address, contract: &RecordedAddress, demanded: impl IntoIterator<Item = &'field Property>) -> Result<Connection<Backends>, Absence> {
        let reading = self.reading()?;
        let absent = |absence: exchange::Absence| Absence::new(contract, &absence);
        let Some(id) = identified(contract) else {
            let mut offered = reading.contracts(&contract.producer).map_err(absent)?.filter(|(_, offered)| offered.object == contract.address && offered.permit == Permit::Offered);
            return Err(offered.next().map_or(Absence::Ungranted, |(revision, _)| Absence::Unpinned { pin: pinned(contract, revision) }));
        };
        let connection = reading.import(program, &id).map_err(absent)?;
        let withheld = demanded.into_iter().copied().filter(|field| !connection.terms.fields.contains(field)).collect::<BTreeSet<_>>();
        withheld.is_empty().then_some(connection).ok_or(Absence::Withheld { fields: withheld })
    }

    fn reach(&self, program: &Address, contract: &RecordedAddress, connection: &Connection<Backends>, target: &ComputeTarget) -> Result<Option<NEVec<Path<String>>>, Absence> {
        let Some(server) = connection.supply.server() else { return Ok(None) };
        let (reading, host) = (self.reading()?, self.hosts.get(target).ok_or_else(|| Absence::Unlocated { target: target.clone() })?);
        let given = reading.hosts(&contract.producer).into_iter().flat_map(BTreeMap::values);
        let hosts = Topology::new(self.hosts.values().chain(given).cloned());
        let namespace = if program.kind() == Kind::Daemon { Namespace::Host } else { Namespace::Container };
        let paths = hosts.paths(&Caller { host: host.id.clone(), namespace, project: reading.participant.environment.clone() }, server).map_err(|_| {
            let serving = server.host.as_ref().and_then(|id| hosts.host(id));
            Absence::Apart { target: target.clone(), networks: host.to_string(), server: serving.map_or_else(|| "no reported address".to_owned(), ToString::to_string) }
        })?;
        let open = paths.into_iter().filter(|path| path.is_admitted).collect();
        NEVec::try_from_vec(open).map(Some).ok_or_else(|| Absence::Unadmitted { target: target.clone() })
    }

    fn absent<'on>(&self, program: &Address, contracts: &BTreeMap<RecordedAddress, BTreeSet<Property>>, on: &(impl Iterator<Item = &'on ComputeTarget> + Clone)) -> BTreeMap<RecordedAddress, Absence> {
        let supplied = |contract: &RecordedAddress, fields: &BTreeSet<Property>| {
            let connection = self.import(program, contract, fields)?;
            on.clone().try_for_each(|target| self.reach(program, contract, &connection, target).map(drop))
        };
        contracts.iter().filter_map(|(contract, fields)| Some((contract.clone(), supplied(contract, fields).err()?))).collect()
    }

    // --- [VALUES]

    pub(crate) fn field(&self, reader: Option<(&Address, &ComputeTarget)>, contract: &RecordedAddress, field: Property, authorities: &str) -> Result<Option<SecretString>, DeploymentError> {
        let unsupplied = || DeploymentError::unsupplied(contract.clone().into(), field.member());
        let mut demands = self.demands.iter().filter(|(program, _)| reader.is_none_or(|(reader, _)| reader == *program));
        let (program, fields) = demands.find_map(|(program, contracts)| Some((program, contracts.get(contract)?))).ok_or_else(unsupplied)?;
        let import = self.import(program, contract, fields).and_then(|connection| {
            let paths = reader.map_or(Ok(None), |(_, target)| self.reach(program, contract, &connection, target))?;
            Ok((connection, paths))
        });
        let (connection, paths) = import.map_err(|reason| match reason {
            Absence::Unissued | Absence::Unlocated { .. } | Absence::Unadmitted { .. } => unsupplied(),
            reason => refused(program, reason.of(contract).to_string()),
        })?;
        Ok(ProgramConnection::new(contract, &connection, paths.as_ref().map(NEVec::first), authorities)?.values.remove(&field))
    }

    pub(crate) async fn supply(&self, program: &Address, target: &ComputeTarget, probe: &Probe<'_>, authorities: &str) -> Result<Imports, DeploymentError> {
        let supplying = self.demands.get(program).into_iter().flat_map(BTreeMap::keys).map(async |contract| {
            let supplied = async {
                let reading = self.reading()?;
                let id = identified(contract).ok_or(Absence::Ungranted)?;
                let connection = reading.supply(program, &id).await.map_err(|absence| Absence::new(contract, &absence))?;
                let paths = self.reach(program, contract, &connection, target)?;
                Ok::<_, Absence>((connection, paths))
            };
            supplied.await.map(|import| (contract, import)).map_err(|reason| refused(program, reason.of(contract).to_string()))
        });
        let supplied = join_all(supplying).await.into_iter().collect::<Result<BTreeMap<_, _>, _>>()?;
        let selected = probe.select(&target.into(), supplied.iter().filter_map(|(contract, (_, paths))| Some((*contract, paths.clone()?))).collect()).await?;
        let read = supplied.iter().map(|(&contract, (connection, _))| Ok((contract.clone(), ProgramConnection::new(contract, connection, selected.get(contract), authorities)?)));
        let connections = read.collect::<Result<_, DeploymentError>>()?;
        let project = |of: &EnvironmentAddress| ownership::project(&of.backend, of.environment.name()).name;
        let bridged = selected.iter().filter(|(_, path)| path.route.carrier == Carrier::Bridge);
        let networks = bridged.filter_map(|(contract, _)| Some(SharedNetwork { owner: project(&contract.producer), peer: project(&self.reading().ok()?.participant.environment) })).collect();
        Ok(Imports { connections, networks })
    }

    // --- [REPORTS]

    pub(crate) fn contracts(&self, placement: &Placement) -> BTreeMap<RecordedAddress, ImportReport> {
        let demands = self.demands.iter().flat_map(|(program, contracts)| contracts.iter().map(move |(contract, fields)| (contract, [(program, Some(fields), placement.on(program).occupied())])));
        grouped::<_, _, Vec<_>>(demands).into_iter().map(|(address, programs)| (address.clone(), self.report(address, programs))).collect()
    }

    pub(super) fn report<'held>(
        &self,
        address: &RecordedAddress,
        programs: impl IntoIterator<Item = (&'held Address, Option<&'held BTreeSet<Property>>, BTreeMap<ComputeTarget, usize>)>,
    ) -> ImportReport {
        let contract = self.contract(address);
        let object = contract.map_or(&address.address, |contract| &contract.object);
        let given = self.reading().ok().and_then(|reading| reading.hosts(&address.producer).ok()).into_iter().flatten();
        let given = given.map(|(target, host)| (&host.id, format!("{}/{target}", address.producer)));
        let names = given.chain(self.hosts.iter().map(|(target, host)| (&host.id, target.to_string()))).collect::<BTreeMap<_, _>>();
        let named = |host: String| names.get(&host).cloned().unwrap_or(host);
        let reached = programs.into_iter().flat_map(|(program, fields, on)| match self.import(program, address, fields.into_iter().flatten()) {
            Err(absence) => vec![Err(absence)],
            Ok(connection) => {
                let to = connection.supply.server().and_then(|server| server.host.clone()).map(named);
                let paths = on.keys().filter_map(|from| {
                    let reached = self.reach(program, address, &connection, from).transpose()?;
                    Some(reached.map(|paths| {
                        let path = paths.first();
                        let (route, encryption) = (path.route.clone().identified(named), path.encryption());
                        CallerPath { caller: program.clone(), server: object.clone(), from: from.into(), to: to.clone(), route, encryption }
                    }))
                });
                paths.collect()
            }
        });
        let (paths, absences): (Vec<_>, Vec<_>) = reached.partition_result();
        ImportReport {
            terms: contract.map(|contract| contract.terms.clone()),
            object: (*object != address.address).then(|| object.clone()),
            missing: absences.into_iter().next(),
            paths: paths.into_iter().filter(|path| path.encryption != Encryption::Local).collect(),
        }
    }

    fn contract(&self, address: &RecordedAddress) -> Option<&Contract<Backends>> {
        let mut contracts = self.reading().ok()?.contracts(&address.producer).ok()?;
        contracts.find(|(revision, contract)| address.revision.map_or_else(|| contract.object == address.address, |pinned| pinned == *revision)).map(|(_, contract)| contract)
    }

    // --- [USES]

    pub(crate) fn uses(&self) -> impl Iterator<Item = (&Address, &ContractId<EnvironmentAddress>, &Use<Backends>)> { self.reading().ok().into_iter().flat_map(Reading::uses) }
    pub(crate) fn imported(&self, program: &Address) -> BTreeMap<RecordedAddress, BTreeSet<Property>> { self.demands.get(program).cloned().unwrap_or_default() }

    pub(super) fn planned_uses<'held>(&'held self, view: &'held View<'held>, placement: &'held Placement) -> impl Iterator<Item = ((Address, ContractId<EnvironmentAddress>), Use<Backends>)> {
        let overrides = view.environment.overrides.as_slice();
        self.demands.iter().flat_map(move |(program, contracts)| {
            let app = view.document.apps.find(&program.owner());
            let borrower = Borrower { program: program.clone(), app, overrides, copies: placement.on(program).occupied() };
            contracts.keys().filter_map(move |contract| borrower.used(contract, None))
        })
    }
}

impl Snapshot {
    pub(super) fn uses(&self) -> impl Iterator<Item = ((Address, ContractId<EnvironmentAddress>), Use<Backends>)> {
        let runs = |app: &Address| !self.is_stopped() && self.work(&app.child(Segment::Release)).is_some();
        let returnable = self.released().filter(move |(app, _)| runs(app)).map(|(app, request)| (app, &request.work, self.copies_of(request)));
        let running = self.live().filter(|(_, request)| request.action != Action::Remove).map(|(address, request)| {
            let copies = match &request.work {
                Work::Release(_) => self.copies_of(request),
                work => work.machines().map(|on| (on.clone().into(), 1)).collect(),
            };
            (address.owner(), &request.work, copies)
        });
        let waiting = self.waiting.iter().filter(|_| !self.is_stopped()).flat_map(|(program, release)| {
            let borrower = Borrower::new(program.clone(), release.request.work_of::<Contents>(), release.copies());
            release.imports.keys().filter_map(move |contract| borrower.used(contract, None))
        });
        let released = returnable.chain(running).flat_map(|(program, work, copies)| {
            let borrower = Borrower::new(program, work.of::<Contents>(), copies);
            work.requirements().imports.iter().filter_map(move |(contract, receipt)| {
                let held = (!borrower.copies.is_empty()).then_some(receipt.generation).into_iter().collect();
                borrower.used(contract, Some(held))
            })
        });
        released.chain(waiting)
    }

    pub(super) fn announced(
        &self,
        planned: impl IntoIterator<Item = ((Address, ContractId<EnvironmentAddress>), Use<Backends>)>,
    ) -> BTreeMap<(Address, ContractId<EnvironmentAddress>), Use<Backends>> {
        let joined = self.uses().chain(planned).into_grouping_map().reduce(|one, _, other| Use {
            on: &one.on | &other.on,
            demand: Demand { copies: one.demand.copies.max(other.demand.copies), reserved_connections: one.demand.reserved_connections.max(other.demand.reserved_connections) },
            taken: one.taken.into_iter().chain(other.taken).reduce(|one, other| &one | &other),
            ..one
        });
        let marked = joined.into_iter().map(|(key, used)| {
            let yields = self.yielding.contains_key(&key.0);
            (key, Use { yields, ..used })
        });
        marked.collect()
    }

    pub(super) fn imports(&self) -> BTreeMap<Address, &BTreeMap<RecordedAddress, Receipt>> {
        let last = self.records.iter().filter_map(|(address, record)| Some((address, record.last().filter(|request| request.action != Action::Remove)?)));
        last.filter_map(|(address, request)| Some((address.owner(), Some(request.work.requirements().imports).filter(|imports| !imports.is_empty())?))).collect()
    }
}

pub(super) fn demands(view: &View<'_>) -> BTreeMap<Address, BTreeMap<RecordedAddress, BTreeSet<Property>>> {
    let requested = view.apps().flat_map(App::connections).filter_map(|connection| match view.binding(connection) {
        Some((_, Binding::Granted(contract))) => Some((Address::from(&connection.app.id), (contract.clone(), connection.fields().map(|field| field.property).collect::<Vec<_>>()))),
        _ => None,
    });
    let read = view.programs().into_iter().flat_map(|program| {
        let fields = program.fields().filter_map(|field| if let Supplier::Granted(contract) = field.supplier { Some((contract.clone(), vec![field.output.field])) } else { None });
        fields.map(|demand| (program.address.owner(), demand)).collect::<Vec<_>>()
    });
    let demands = grouped::<_, _, Vec<_>>(requested.chain(read).map(|(program, demand)| (program, [demand])));
    demands.into_iter().map(|(program, contracts)| (program, grouped(contracts))).collect()
}

pub(super) fn identified(contract: &RecordedAddress) -> Option<ContractId<EnvironmentAddress>> { Some(ContractId { producer: contract.producer.clone(), revision: contract.revision? }) }

fn pinned(contract: &RecordedAddress, revision: Uuid) -> RecordedAddress { RecordedAddress { revision: Some(revision), ..contract.clone() } }
