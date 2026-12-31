use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::join_all;
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::declaration::Lookup;
use zirbana::errors::grouped;
use zirbana::grant::{KnownSince, Terms};
use zirbana::names::VariableName;
use zirbana::overrides::{Binding, Override};
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Kind, RecordedAddress, Segment};
use zirbana::resource::connection::Property;
use zirbana::values::{Supplier, View};
use zirbana_docker::SharedNetwork;
use zirbana_placement::placement::Placement;
use zirbana_provisioning::graph::{Action, Wait};
use zirbana_reachability::networks::{Carrier, Topology};
use zirbana_reachability::paths::{Admission, Caller, Encryption, Namespace, Path};
use zirbana_state::exchange::{self, Connection, Contract, ContractId, Holding, Receipt, Use};

use super::supplies::ProgramConnection;
use super::{Exchanged, Grants};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::ownership;
use crate::network::connectivity::Probe;
use crate::network::connectivity::callers::CallerPath;
use crate::state::Snapshot;
use crate::state::grants::{Backends, Demand};
use crate::state::release::{Contents, WaitingVersion};
use crate::state::work::Work;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ABSENCE]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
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
}

// --- [IMPORTS]

struct Import {
    connection: Connection<Backends>,
    paths: BTreeMap<ComputeTarget, Result<NEVec<Path<String>>, Absence>>,
}

impl Import {
    fn reached(self) -> Result<(Connection<Backends>, BTreeMap<ComputeTarget, NEVec<Path<String>>>), Absence> {
        let paths = self.paths.into_iter().map(|(target, paths)| paths.map(|paths| (target, paths)));
        Ok((self.connection, paths.collect::<Result<_, _>>()?))
    }
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ImportReport {
    pub terms: Option<Terms>,
    pub object: Option<Address>,
    pub missing: Option<Absence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<CallerPath<String>>,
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
    values: BTreeMap<RecordedAddress, BTreeMap<Property, SecretString>>,
    pub certificates: BTreeMap<String, String>,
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

// --- [USES]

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

    fn used(&self, contract: &RecordedAddress, holding: Holding) -> Option<((Address, ContractId<EnvironmentAddress>), Use<Backends>)> {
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
        Some(((self.program.clone(), identified(contract)?), Use { on: self.copies.keys().cloned().collect(), demand, holding, yields: false }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Grants {
    // --- [RESOLUTION]

    fn import<'field>(
        &self,
        program: &Address,
        contract: &RecordedAddress,
        demanded: impl IntoIterator<Item = &'field Property>,
        on: impl IntoIterator<Item = ComputeTarget>,
    ) -> Result<Import, Absence> {
        let exchanged = self.exchanged()?;
        let absent = |absence: exchange::Absence| Absence::new(contract, &absence);
        let Some(id) = identified(contract) else {
            let (offered, _) = exchanged.reading.offers(&contract.producer, &contract.address).map_err(absent)?.next().ok_or(Absence::Ungranted)?;
            return Err(Absence::Unpinned { pin: pinned(contract, offered.revision) });
        };
        let connection = exchanged.reading.import(program, &id).map_err(absent)?;
        let withheld = demanded.into_iter().copied().filter(|field| !connection.terms.fields.contains_key(field)).collect::<BTreeSet<_>>();
        withheld.is_empty().ok_or(Absence::Withheld { fields: withheld })?;
        Ok(self.reach(exchanged, program, contract, connection, on))
    }

    fn reach(&self, exchanged: &Exchanged, program: &Address, contract: &RecordedAddress, connection: Connection<Backends>, on: impl IntoIterator<Item = ComputeTarget>) -> Import {
        let paths = connection.supply.server().map_or_default(|server| {
            let given = exchanged.reading.hosts(&contract.producer).into_iter().flat_map(BTreeMap::values);
            let hosts = Topology::new(self.hosts.values().chain(given).cloned());
            let namespace = if program.kind() == Kind::Daemon { Namespace::Host } else { Namespace::Container };
            let reached = on.into_iter().map(|target| {
                let paths = self.hosts.get(&target).ok_or_else(|| Absence::Unlocated { target: target.clone() }).and_then(|host| {
                    let paths = hosts.paths(&Caller { host: &host.id, namespace, project: &exchanged.participant.environment }, server).map_err(|_| {
                        let serving = server.host.as_ref().and_then(|id| hosts.host(id));
                        Absence::Apart { target: target.clone(), networks: host.to_string(), server: serving.map_or_else(|| "no reported address".to_owned(), ToString::to_string) }
                    })?;
                    let open = paths.into_iter().filter(|path| path.admission == Admission::Open).collect();
                    NEVec::try_from_vec(open).ok_or_else(|| Absence::Unadmitted { target: target.clone() })
                });
                (target, paths)
            });
            reached.collect()
        });
        Import { connection, paths }
    }

    pub(super) fn absence<'field>(
        &self,
        program: &Address,
        contract: &RecordedAddress,
        demanded: impl IntoIterator<Item = &'field Property>,
        on: impl IntoIterator<Item = ComputeTarget>,
    ) -> Option<Absence> {
        self.import(program, contract, demanded, on).and_then(Import::reached).err()
    }

    fn absent<'on>(&self, program: &Address, contracts: &BTreeMap<RecordedAddress, BTreeSet<Property>>, on: &(impl Iterator<Item = &'on ComputeTarget> + Clone)) -> BTreeMap<RecordedAddress, Absence> {
        contracts.iter().filter_map(|(contract, fields)| Some((contract.clone(), self.absence(program, contract, fields, on.clone().cloned())?))).collect()
    }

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
        demanded.filter_map(|(contract, fields)| Some((contract.clone(), self.import(program, contract, fields, []).ok()?.connection.receipt))).collect()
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

    // --- [VALUES]

    pub(crate) fn field(&self, reader: Option<(&Address, &ComputeTarget)>, contract: &RecordedAddress, field: Property, authorities: &str) -> Result<Option<SecretString>, DeploymentError> {
        let unsupplied = || DeploymentError::unsupplied(contract.clone().into(), field.member());
        let mut demands = self.demands.iter().filter(|(program, _)| reader.is_none_or(|(reader, _)| reader == *program));
        let (program, fields) = demands.find_map(|(program, contracts)| Some((program, contracts.get(contract)?))).ok_or_else(unsupplied)?;
        let import = self.import(program, contract, fields, reader.map(|(_, target)| target.clone())).and_then(Import::reached);
        let (connection, paths) = import.map_err(|reason| match reason {
            Absence::Unissued | Absence::Unlocated { .. } | Absence::Unadmitted { .. } => unsupplied(),
            reason => refused(program, reason.of(contract).to_string()),
        })?;
        Ok(ProgramConnection::new(contract, &connection, paths.values().next().map(NEVec::first), authorities)?.values.remove(&field))
    }

    pub(crate) async fn supply(&self, program: &Address, target: &ComputeTarget, probe: &Probe<'_>, authorities: &str) -> Result<Imports, DeploymentError> {
        let supplying = self.demands.get(program).into_iter().flat_map(BTreeMap::keys).map(async |contract| {
            let supplied = async {
                let exchanged = self.exchanged()?;
                let (announcement, id) = exchanged.announcement.as_ref().zip(identified(contract)).ok_or(Absence::Ungranted)?;
                let connection = announcement.supply(program, &id).await.map_err(|absence| Absence::new(contract, &absence))?;
                self.reach(exchanged, program, contract, connection, [target.clone()]).reached()
            };
            supplied.await.map(|import| (contract, import)).map_err(|reason| refused(program, reason.of(contract).to_string()))
        });
        let supplied = join_all(supplying).await.into_iter().collect::<Result<BTreeMap<_, _>, _>>()?;
        let selected = probe.select(&target.into(), supplied.iter().filter_map(|(contract, (_, paths))| Some((*contract, paths.get(target)?.clone()))).collect()).await?;
        let read = supplied.iter().map(|(&contract, (connection, _))| {
            let ProgramConnection { values, certificate } = ProgramConnection::new(contract, connection, selected.get(contract), authorities)?;
            Ok(((contract.clone(), values), certificate))
        });
        let (values, certificates): (BTreeMap<_, _>, Vec<_>) = read.collect::<Result<Vec<_>, DeploymentError>>()?.into_iter().unzip();
        let project = |of: &EnvironmentAddress| ownership::project(&of.backend, of.environment.name()).name;
        let bridged = selected.iter().filter(|(_, path)| path.route.carrier == Carrier::Bridge);
        let networks = bridged.filter_map(|(contract, _)| Some(SharedNetwork { owner: project(&contract.producer), peer: project(&self.exchanged().ok()?.participant.environment) })).collect();
        Ok(Imports { values, certificates: certificates.into_iter().flatten().collect(), networks })
    }

    // --- [REPORTS]

    pub(super) fn contract(&self, address: &RecordedAddress) -> Option<&Contract<Backends>> {
        let is_named =
            |id: &ContractId<EnvironmentAddress>, object: &Address| id.producer == address.producer && address.revision.map_or_else(|| *object == address.address, |pinned| pinned == id.revision);
        self.exchanged().ok()?.reading.contracts().find(|(id, contract, _)| is_named(id, &contract.object)).map(|(_, contract, _)| contract)
    }

    pub(crate) fn contracts(&self, placement: &Placement) -> BTreeMap<RecordedAddress, ImportReport> {
        let demands = self.demands.iter().flat_map(|(program, contracts)| contracts.iter().map(move |(contract, fields)| (contract, [(program, fields)])));
        let reports = grouped::<_, _, Vec<_>>(demands).into_iter().map(|(address, programs)| {
            let contract = self.contract(address);
            let object = contract.map_or(&address.address, |contract| &contract.object);
            let given = self.exchanged().ok().and_then(|exchanged| exchanged.reading.hosts(&address.producer).ok()).into_iter().flatten();
            let given = given.map(|(target, host)| (&host.id, format!("{}/{target}", address.producer)));
            let names = given.chain(self.hosts.iter().map(|(target, host)| (&host.id, target.to_string()))).collect::<BTreeMap<_, _>>();
            let named = |host: String| names.get(&host).cloned().unwrap_or(host);
            let reached = programs.into_iter().flat_map(|(program, fields)| match self.import(program, address, fields, placement.on(program).occupied().into_keys()) {
                Err(absence) => vec![Err(absence)],
                Ok(Import { connection, paths }) => {
                    let to = connection.supply.server().and_then(|server| server.host.clone()).map(named);
                    let paths = paths.into_iter().map(|(from, paths)| {
                        paths.map(|paths| {
                            let path = paths.first();
                            let (route, encryption) = (path.route.clone().identified(named), path.encryption());
                            CallerPath { caller: program.clone(), server: object.clone(), from: (&from).into(), to: to.clone(), route, encryption }
                        })
                    });
                    paths.collect()
                }
            });
            let (paths, absences): (Vec<_>, Vec<_>) = reached.partition_result();
            let report = ImportReport {
                terms: contract.map(|contract| contract.terms.clone()),
                object: (*object != address.address).then(|| object.clone()),
                missing: absences.into_iter().next(),
                paths: paths.into_iter().filter(|path| path.encryption != Encryption::Local).collect(),
            };
            (address.clone(), report)
        });
        reports.collect()
    }

    // --- [USES]

    pub(super) fn uses(&self) -> impl Iterator<Item = (&Address, &ContractId<EnvironmentAddress>, &Use<Backends>)> { self.exchanged().ok().into_iter().flat_map(|exchanged| exchanged.reading.uses()) }

    pub(super) fn planned_uses<'held>(&'held self, view: View<'held>, placement: &'held Placement) -> impl Iterator<Item = ((Address, ContractId<EnvironmentAddress>), Use<Backends>)> {
        let overrides = view.environment.map_or_default(|named| named.overrides.as_slice());
        self.demands.iter().flat_map(move |(program, contracts)| {
            let app = program.root().try_as_app_ref().and_then(|name| view.document.apps.find(name));
            let borrower = Borrower { program: program.clone(), app, overrides, copies: placement.on(program).occupied() };
            contracts.keys().filter_map(move |contract| borrower.used(contract, Holding::Awaited))
        })
    }

    pub(crate) fn imported(&self, program: &Address) -> BTreeMap<RecordedAddress, BTreeSet<Property>> { self.demands.get(program).cloned().unwrap_or_default() }
}

impl Snapshot {
    pub(super) fn uses(&self) -> impl Iterator<Item = ((Address, ContractId<EnvironmentAddress>), Use<Backends>)> {
        let runs = |app: &Address| !self.is_stopped() && self.work(&app.child(Segment::Release)).is_some();
        let returnable = self.released().filter(move |(app, _)| runs(app)).map(|(app, request)| (app, &request.work, self.copies_of(request)));
        let running = self.records.iter().flat_map(|(address, record)| record.live().filter(|request| request.action != Action::Remove).map(move |request| (address, request)));
        let running = running.map(|(address, request)| {
            let copies = match &request.work {
                Work::Release(_) => self.copies_of(request),
                work => work.machines().map(|on| (on.clone().into(), 1)).collect(),
            };
            (Address::from(address.root().clone()), &request.work, copies)
        });
        let waiting = self.waiting.iter().filter(|_| !self.is_stopped()).flat_map(|(program, release)| {
            let borrower = Borrower::new(program.clone(), release.request.work_of::<Contents>(), release.copies());
            release.imports.keys().filter_map(move |contract| borrower.used(contract, Holding::Awaited))
        });
        let released = returnable.chain(running).flat_map(|(program, work, copies)| {
            let borrower = Borrower::new(program, work.of::<Contents>(), copies);
            work.requirements().imports.iter().filter_map(move |(contract, receipt)| {
                let held = (!borrower.copies.is_empty()).then_some(receipt.generation).into_iter().collect();
                borrower.used(contract, Holding::Taken(held))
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
            holding: match (one.holding, other.holding) {
                (Holding::Awaited, holding) | (holding, Holding::Awaited) => holding,
                (Holding::Taken(one), Holding::Taken(other)) => Holding::Taken(&one | &other),
            },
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
        last.filter_map(|(address, request)| Some((address.root().clone().into(), Some(request.work.requirements().imports).filter(|imports| !imports.is_empty())?))).collect()
    }
}

pub(super) fn demands(view: View<'_>) -> BTreeMap<Address, BTreeMap<RecordedAddress, BTreeSet<Property>>> {
    let requested = view.apps().flat_map(|app| {
        app.connections().filter_map(move |(key, connection)| match view.binding(app, key) {
            Some((_, Binding::Granted(contract))) => Some((Address::from(&app.id), (contract.clone(), connection.fields.into_iter().map(|field| field.property).collect::<Vec<_>>()))),
            _ => None,
        })
    });
    let read = view.programs().into_iter().flat_map(|program| {
        let fields = program.fields().filter_map(|field| if let Supplier::Granted(contract) = field.supplier { Some((contract.clone(), vec![field.output.field])) } else { None });
        fields.map(|demand| (Address::from(program.address.root().clone()), demand)).collect::<Vec<_>>()
    });
    let demands = grouped::<_, _, Vec<_>>(requested.chain(read).map(|(program, demand)| (program, [demand])));
    demands.into_iter().map(|(program, contracts)| (program, grouped(contracts))).collect()
}

pub(super) fn identified(contract: &RecordedAddress) -> Option<ContractId<EnvironmentAddress>> { Some(ContractId { producer: contract.producer.clone(), revision: contract.revision? }) }

fn pinned(contract: &RecordedAddress, revision: Uuid) -> RecordedAddress { RecordedAddress { revision: Some(revision), ..contract.clone() } }
