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
use zirbana::errors::grouped;
use zirbana::grant::{Access, KnownSince, Terms};
use zirbana::names::{Name, VariableName};
use zirbana::overrides::{Binding, Override};
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Kind, RecordedAddress, Segment};
use zirbana::resource::connection::Property;
use zirbana::values::{Supplier, View};
use zirbana_docker::SharedNetwork;
use zirbana_placement::connection::CONTAINER_AUTHORITIES;
use zirbana_placement::placement::Placement;
use zirbana_provisioning::graph::{Action, Wait};
use zirbana_reachability::networks::Topology;
use zirbana_reachability::paths::{Admission, Caller, Encryption, Namespace, Path, Route, Server};
use zirbana_state::exchange::{self, Connection, ContractId, Holding, Import, Receipt, Use};

use super::Grants;
use super::supplies::ProgramConnection;
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::ownership;
use crate::network::connectivity::callers::CallerPath;
use crate::network::connectivity::{Probe, select};
use crate::state::Snapshot;
use crate::state::grants::{Backends, Demand};
use crate::state::release::Contents;
use crate::state::work::{Resource, Work};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ABSENCE]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MissingImport {
    pub contract: RecordedAddress,
    pub reason: Absence,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Absence {
    Ungranted,
    Unpinned { pin: RecordedAddress },
    Superseded { pin: RecordedAddress },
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
    fn of(contract: &RecordedAddress, absence: &exchange::Absence) -> Self {
        match absence {
            exchange::Absence::Ungranted => Self::Ungranted,
            exchange::Absence::Superseded { revision } => Self::Superseded { pin: pinned(contract, *revision) },
            exchange::Absence::Withdrawn => Self::Withdrawn,
            exchange::Absence::Revoked => Self::Revoked,
            exchange::Absence::Unissued => Self::Unissued,
            exchange::Absence::Unsealed => Self::Unsealed,
            exchange::Absence::Unannounced | exchange::Absence::Unread(_) => Self::Unread { reason: Report::new(absence).to_string() },
        }
    }
}

impl MissingImport {
    pub(crate) fn wait(&self) -> Wait {
        let value = match &self.reason {
            Absence::Ungranted | Absence::Withdrawn | Absence::Revoked | Absence::Withheld { .. } | Absence::Unread { .. } => "grant",
            Absence::Unpinned { .. } | Absence::Superseded { .. } => "revision",
            Absence::Unissued if KnownSince::of(self.contract.address.kind()) != Some(KnownSince::Login) => "address",
            Absence::Unissued | Absence::Unsealed => "login",
            Absence::Unlocated { .. } | Absence::Apart { .. } | Absence::Unadmitted { .. } => "path",
        };
        Wait::Values([value.to_owned()].into())
    }
}

impl fmt::Display for MissingImport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { contract, reason } = self;
        let RecordedAddress { producer, address, .. } = contract;
        let apply = fmt::from_fn(|out| write!(out, "`zirbana apply {}` at `{}`", producer.environment.name(), producer.backend));
        match reason {
            Absence::Ungranted => write!(
                out,
                "`{producer}` does not offer `{address}` to this environment yet. State the grant there and run {apply}. The next plan here names the revision to state. \
                 Until then an `apply` here goes on without this program, and lends what this environment grants"
            ),
            Absence::Unpinned { pin } => write!(out, "`{contract}` names no revision. Review the grant and state `{pin}`"),
            Absence::Superseded { pin } => write!(out, "`{producer}` no longer offers `{address}` at this revision. Review what changed and state `{pin}`"),
            Absence::Withdrawn => write!(out, "`{producer}` withdrew `{address}`"),
            Absence::Revoked => write!(out, "`{producer}` revoked the access of this environment to `{address}`"),
            Absence::Withheld { fields } => write!(out, "the grant of `{contract}` leaves out {}", fields.iter().format_with(", ", |field, out| out(&format_args!("`{}`", field.member())))),
            Absence::Unissued => {
                let step = fmt::from_fn(|out| match KnownSince::of(address.kind()) {
                    Some(KnownSince::Login) | None => write!(out, "issue its login of `{address}`"),
                    Some(KnownSince::Definition) => write!(out, "publish the address of `{address}`"),
                    Some(KnownSince::Order) => write!(out, "publish the address of `{address}` once it is ordered"),
                });
                write!(out, "waits for `{producer}` to {step}. An `apply` here asks for it and goes on without this program. Then the controller there does it, or {apply}")
            }
            Absence::Unsealed => write!(out, "`{producer}` seals its logins, and this environment has no state key to open one. Give the state or the exchange a store with a key"),
            Absence::Unlocated { target } => write!(out, "`{contract}` cannot be reached yet, as the addresses of {target} are not known before an apply reaches it"),
            Absence::Apart { target, networks, server } => write!(
                out,
                "no network connects {target} ({networks}) with the server of `{contract}` ({server}). Peer two of their networks, join both machines to one mesh, or run this program on that machine"
            ),
            Absence::Unadmitted { target } => write!(out, "waits for `{producer}` to admit {target} to the server of `{address}`, which the controller there does, or {apply}"),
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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<CallerPath<String>>,
}

impl fmt::Display for ImportReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { access, fields, object, missing, paths } = self;
        access.iter().try_for_each(|access| write!(out, " to {access}"))?;
        object.iter().try_for_each(|object| write!(out, ", now {object}"))?;
        let fields = fields.iter().format_with(", ", |field, out| out(&format_args!("{}", field.member())));
        write!(out, " [{fields}]")?;
        missing.iter().try_for_each(|missing| write!(out, "\n    {missing}"))?;
        paths.iter().try_for_each(|path| write!(out, "\n    {path}"))
    }
}

// --- [VALUES]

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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Grants {
    // --- [RESOLUTION]

    fn import<'field>(&self, program: &Address, contract: &RecordedAddress, demanded: impl IntoIterator<Item = &'field Property>) -> Result<Import<'_, Backends>, Absence> {
        let reading = self.exchange.reading()?;
        let unpinned = || match reading.offers(&contract.producer, &contract.address).map(|mut offers| offers.next()) {
            Ok(Some((id, _))) => Absence::Unpinned { pin: pinned(contract, id.revision) },
            Ok(None) => Absence::Ungranted,
            Err(absence) => Absence::of(contract, &absence),
        };
        let id = identified(contract).ok_or_else(unpinned)?;
        let import = reading.import(program, &id).map_err(|absence| Absence::of(contract, &absence))?;
        let Terms { fields: granted, .. } = &import.contract.terms;
        let withheld = demanded.into_iter().copied().filter(|field| !granted.contains_key(field)).collect::<BTreeSet<_>>();
        withheld.is_empty().then_some(import).ok_or(Absence::Withheld { fields: withheld })
    }

    fn paths(&self, (program, target): (&Address, &ComputeTarget), producer: &EnvironmentAddress, server: &Server<String, EnvironmentAddress>) -> Result<NEVec<Path<String>>, Absence> {
        let (reading, project) = (self.exchange.reading()?, self.exchange.own().ok_or(Absence::Ungranted)?);
        let host = self.hosts.get(target).ok_or_else(|| Absence::Unlocated { target: target.clone() })?;
        let hosts = Topology::new(self.hosts.values().chain(reading.hosts(producer).into_iter().flat_map(BTreeMap::values)).cloned());
        let paths = hosts.paths(&Caller { host: &host.id, namespace: namespace(program), project }, server);
        let paths =
            paths.map_err(|apart| Absence::Apart { target: target.clone(), networks: apart.callers.iter().map(|caller| caller.attachments.as_str()).join(", "), server: apart.server.attachments })?;
        let open = paths.into_iter().filter(|path| path.admission == Admission::Open).collect();
        NEVec::try_from_vec(open).ok_or_else(|| Absence::Unadmitted { target: target.clone() })
    }

    pub(super) fn absences<'held>(
        &self,
        demands: impl Iterator<Item = (&'held Address, &'held BTreeMap<RecordedAddress, BTreeSet<Property>>, BTreeMap<ComputeTarget, usize>)>,
    ) -> BTreeMap<Address, BTreeSet<MissingImport>> {
        let absences = demands.map(|(program, contracts, on)| {
            let missing = contracts.iter().filter_map(|(contract, fields)| {
                let reached = self.import(program, contract, fields).and_then(|import| {
                    let Some(server) = import.supply.server() else { return Ok(()) };
                    on.keys().try_for_each(|target| self.paths((program, target), &contract.producer, server).map(drop))
                });
                Some(MissingImport { contract: contract.clone(), reason: reached.err()? })
            });
            (program.clone(), missing.collect::<BTreeSet<_>>())
        });
        absences.filter(|(_, missing)| !missing.is_empty()).collect()
    }

    pub(crate) fn missing(&self, placement: &Placement) -> BTreeMap<Address, BTreeSet<MissingImport>> {
        self.absences(self.demands.iter().map(|(program, contracts)| (program, contracts, placed(placement, program))))
    }

    pub(crate) fn waiting(&self, state: &Snapshot) -> BTreeMap<Address, BTreeSet<MissingImport>> {
        self.absences(state.waiting.iter().map(|(program, release)| (program, &release.imports, release.copies())))
    }

    pub(crate) fn receipts(&self, program: &Address) -> BTreeMap<RecordedAddress, Receipt> {
        let demanded = self.demands.get(program).into_iter().flatten();
        demanded.filter_map(|(contract, fields)| Some((contract.clone(), self.import(program, contract, fields).ok()?.receipt))).collect()
    }

    pub(super) fn brings_logins(&self, state: &Snapshot) -> bool {
        let missing = self.waiting(state);
        let starts = state.waiting.iter().any(|(program, release)| release.refused.is_none() && !missing.contains_key(program));
        let rolling = state.rolling_apps().map(|app| Address::from(&app)).collect::<BTreeSet<_>>();
        let outdated = state.imports().into_iter().filter(|(program, held)| {
            let received = self.receipts(program);
            !rolling.contains(program) && held.iter().any(|(contract, receipt)| received.get(contract).is_some_and(|next| next != receipt))
        });
        let outdated = outdated.filter_map(|(program, _)| {
            let on = state.uses().filter(|((user, _), _)| *user == program).flat_map(|(_, used)| used.on).map(|target| (target, 1)).collect::<BTreeMap<_, _>>();
            let (program, contracts) = self.demands.get_key_value(&program)?;
            Some((program, contracts, on))
        });
        let outdated = outdated.collect::<Vec<_>>();
        let replaced = outdated.len();
        starts || self.absences(outdated.into_iter()).len() < replaced
    }

    // --- [VALUES]

    pub(crate) fn field(
        &self,
        (program, target): (&Address, Option<&ComputeTarget>),
        (contract, field): (&RecordedAddress, Property),
        authorities: &str,
    ) -> Result<Option<SecretString>, DeploymentError> {
        let unsupplied = |reason| match reason {
            Absence::Unissued | Absence::Unlocated { .. } | Absence::Unadmitted { .. } => DeploymentError::unsupplied(contract.clone().into(), field.member()),
            reason => refused(program, MissingImport { contract: contract.clone(), reason }.to_string()),
        };
        let demanded = self.demands.get(program).and_then(|contracts| contracts.get(contract)).into_iter().flatten();
        let import = self.import(program, contract, demanded).map_err(unsupplied)?;
        let server = target.and_then(|target| Some((target, import.supply.server()?)));
        let paths = server.map(|(target, server)| self.paths((program, target), &contract.producer, server)).transpose().map_err(unsupplied)?;
        Ok(import.supply.connection(&authority_name(contract)?, import.credential.as_ref(), paths.as_ref().map(NEVec::first), authorities)?.values.remove(&field))
    }

    pub(crate) fn unplaced_field(&self, contract: &RecordedAddress, field: Property) -> Result<Option<SecretString>, DeploymentError> {
        let program = self.demands.iter().find(|(_, contracts)| contracts.contains_key(contract)).map(|(program, _)| program);
        let program = program.ok_or_else(|| DeploymentError::unsupplied(contract.clone().into(), field.member()))?;
        self.field((program, None), (contract, field), CONTAINER_AUTHORITIES)
    }

    pub(crate) async fn supply(&self, program: &Address, target: &ComputeTarget, probe: &Probe<'_>, authorities: &str) -> Result<Imports, DeploymentError> {
        let supplying = self.demands.get(program).into_iter().flat_map(BTreeMap::keys).map(async |contract| {
            let supplied = async {
                let announcement = self.exchange.announcement()?;
                let id = identified(contract).ok_or(Absence::Ungranted)?;
                let mut supplied = announcement.supply(program, [&id]).await.map_err(|refusal| Absence::of(contract, &refusal.absence))?;
                let connection = supplied.remove(&id).ok_or(Absence::Unissued)?;
                let paths = connection.supply.server().map(|server| self.paths((program, target), &contract.producer, server)).transpose()?;
                Ok((contract, (connection, paths)))
            };
            supplied.await.map_err(|reason| refused(program, MissingImport { contract: contract.clone(), reason }.to_string()))
        });
        let supplied = join_all(supplying).await.into_iter().collect::<Result<BTreeMap<_, _>, _>>()?;
        let selected = select(&target.into(), probe, supplied.iter().filter_map(|(contract, (_, paths))| Some((*contract, paths.clone()?))).collect()).await?;
        let read = supplied.iter().map(|(&contract, (Connection { supply, credential, .. }, _))| {
            let ProgramConnection { values, certificate } = supply.connection(&authority_name(contract)?, credential.as_ref(), selected.get(contract), authorities)?;
            Ok(((contract.clone(), values), certificate))
        });
        let (values, certificates): (BTreeMap<_, _>, Vec<_>) = read.collect::<Result<Vec<_>, DeploymentError>>()?.into_iter().unzip();
        let project = |of: &EnvironmentAddress| ownership::project(&of.backend, of.environment.name()).name;
        let bridged = selected.iter().filter(|(_, path)| path.route == Route::Bridge);
        let networks = bridged.filter_map(|(contract, _)| Some(SharedNetwork { owner: project(&contract.producer), peer: project(self.exchange.own()?) })).collect();
        Ok(Imports { values, certificates: certificates.into_iter().flatten().collect(), networks })
    }

    // --- [REPORTS]

    fn caller_paths(&self, contract: &RecordedAddress, object: &Address, placement: &Placement) -> Vec<CallerPath<String>> {
        let RecordedAddress { producer, .. } = contract;
        let lent = self.exchange.reading().ok().and_then(|reading| reading.hosts(producer).ok()).into_iter().flatten().map(|(target, host)| (&host.id, format!("{producer}/{target}")));
        let names = lent.chain(self.hosts.iter().map(|(target, host)| (&host.id, target.to_string()))).collect::<BTreeMap<_, _>>();
        let named = |host: String| names.get(&host).cloned().unwrap_or(host);
        let demands = self.demands.iter().filter_map(|(program, contracts)| Some((program, self.import(program, contract, contracts.get(contract)?).ok()?)));
        let paths = demands.flat_map(|(program, import)| {
            let callers = placed(placement, program).into_keys().filter_map(|target| {
                let server = import.supply.server()?;
                let paths = self.paths((program, &target), producer, server).ok()?;
                let (path, to) = (paths.first(), server.host.clone().map(named));
                Some(CallerPath { caller: program.clone(), server: object.clone(), from: (&target).into(), to, route: path.route.clone().identified(named), encryption: path.encryption() })
            });
            callers.collect::<Vec<_>>()
        });
        paths.filter(|path| path.encryption != Encryption::Local).collect()
    }

    pub(crate) fn contracts(&self, placement: &Placement) -> BTreeMap<RecordedAddress, ImportReport> {
        let missing = self.missing(placement);
        let absences = missing.values().flatten().map(|MissingImport { contract, reason }| (contract, reason)).collect::<BTreeMap<_, _>>();
        let offered = self.exchange.reading().into_iter().flat_map(exchange::Reading::contracts).collect::<Vec<_>>();
        let contracts = self.demands.values().flat_map(BTreeMap::keys).collect::<BTreeSet<_>>().into_iter().map(|address| {
            let is_named =
                |id: &ContractId<EnvironmentAddress>, object: &Address| id.producer == address.producer && address.revision.map_or_else(|| *object == address.address, |pinned| pinned == id.revision);
            let contract = offered.iter().find(|(id, contract, _)| is_named(id, &contract.object)).map(|(_, contract, _)| *contract);
            let terms = contract.map(|contract| &contract.terms);
            let paths = contract.map_or_default(|contract| self.caller_paths(address, &contract.object, placement));
            let object = contract.map(|contract| contract.object.clone()).filter(|object| *object != address.address);
            let missing = absences.get(address).map(|&reason| MissingImport { contract: address.clone(), reason: reason.clone() });
            (address.clone(), ImportReport { access: terms.map(|terms| terms.access), fields: terms.map_or_default(|terms| terms.fields.keys().copied().collect()), object, missing, paths })
        });
        contracts.collect()
    }

    // --- [USES]

    pub(super) fn planned_uses<'held>(&'held self, view: View<'held>, placement: &'held Placement) -> impl Iterator<Item = ((Address, ContractId<EnvironmentAddress>), Use<Backends>)> {
        let overrides = view.environment.map_or_default(|named| named.overrides.as_slice());
        self.demands.iter().flat_map(move |(program, contracts)| {
            let app = program.root().try_as_app_ref().and_then(|name| view.document.app(name));
            awaited(program, placed(placement, program), (app, overrides), contracts.keys())
        })
    }

    pub(crate) fn imported(&self, program: &Address) -> BTreeMap<RecordedAddress, BTreeSet<Property>> { self.demands.get(program).cloned().unwrap_or_default() }
}

impl Snapshot {
    pub(super) fn uses(&self) -> impl Iterator<Item = ((Address, ContractId<EnvironmentAddress>), Use<Backends>)> {
        let runs = |app: &Address| !self.is_stopped() && self.work(&app.child(Segment::Release)).is_some();
        let returnable = self.released().filter(move |(app, _)| runs(app)).map(|(app, request)| (app.clone(), &request.work, self.copies_of(request)));
        let running = self.records.iter().flat_map(|(address, record)| record.live().filter(|request| request.action != Action::Remove).map(move |request| (address, request)));
        let running = running.map(|(address, request)| {
            let copies = match &request.work {
                Work::Release(_) => return (Address::from(address.root().clone()), &request.work, self.copies_of(request)),
                Work::Container(container) => container.on.iter().cloned().counts(),
                Work::Daemon(daemon) => daemon.on.iter().cloned().map(ComputeTarget::from).counts(),
                _ => return (Address::from(address.root().clone()), &request.work, BTreeMap::new()),
            };
            (Address::from(address.root().clone()), &request.work, copies.into_iter().collect::<BTreeMap<_, _>>())
        });
        let waiting = self.waiting.iter().filter(|_| !self.is_stopped()).flat_map(|(program, release)| {
            let contents = Contents::work(&release.request.work);
            awaited(program, release.copies(), (contents.map(|contents| &contents.app), contents.map_or(&[], |contents| contents.overrides.as_slice())), release.imports.keys())
        });
        let released = returnable.chain(running).flat_map(|(program, work, copies)| {
            let release = Contents::work(work).map(|Contents { app, overrides, .. }| (app, overrides.as_slice()));
            work.imports().into_iter().flatten().filter_map(move |(contract, receipt)| {
                let reserved_connections = if copies.is_empty() { 0 } else { reserved_connections(release.map(|(app, _)| app), release.map_or(&[], |(_, overrides)| overrides), contract) };
                let demand = Demand { copies: copies.values().sum(), reserved_connections };
                let held = (!copies.is_empty()).then_some(receipt.generation).into_iter().collect();
                Some(((program.clone(), identified(contract)?), Use { on: copies.keys().cloned().collect(), demand, holding: Holding::Taken(held), yields: false }))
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
        last.filter_map(|(address, request)| Some((address.root().clone().into(), request.work.imports().filter(|imports| !imports.is_empty())?))).collect()
    }
}

fn awaited<'held>(
    program: &'held Address,
    copies: BTreeMap<ComputeTarget, usize>,
    (app, overrides): (Option<&'held App>, &'held [Override]),
    contracts: impl IntoIterator<Item = &'held RecordedAddress>,
) -> impl Iterator<Item = ((Address, ContractId<EnvironmentAddress>), Use<Backends>)> {
    contracts.into_iter().filter_map(move |contract| {
        let demand = Demand { copies: copies.values().sum(), reserved_connections: reserved_connections(app, overrides, contract) };
        Some(((program.clone(), identified(contract)?), Use { on: copies.keys().cloned().collect(), demand, holding: Holding::Awaited, yields: false }))
    })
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

fn authority_name(contract: &RecordedAddress) -> Result<Name, DeploymentError> { Ok(Name::try_new(format!("grant-{}", contract.revision.unwrap_or_default()))?) }

fn namespace(program: &Address) -> Namespace {
    match program.kind() {
        Kind::Daemon => Namespace::Host,
        _ => Namespace::Container,
    }
}

fn placed(placement: &Placement, program: &Address) -> BTreeMap<ComputeTarget, usize> {
    let resources = &placement.resources;
    let processes = placement.processes.iter().filter(|run| Address::from(&run.process.app) == *program).flat_map(|run| run.on.targets().map(|(on, copies)| (on, copies.get())));
    let containers = resources.containers.iter().filter(|container| Address::from(&container.id) == *program).map(|container| (container.on.clone().into(), 1));
    let daemons = resources.daemons.iter().filter(|daemon| Address::from(&daemon.id) == *program).map(|daemon| (daemon.on.clone().into(), 1));
    processes.chain(containers).chain(daemons).into_grouping_map().sum().into_iter().collect()
}

fn reserved_connections(app: Option<&App>, overrides: &[Override], contract: &RecordedAddress) -> u32 {
    let requests =
        app.into_iter().flat_map(|app| overrides.iter().filter(|row| row.app == app.id).flat_map(|row| &row.resources).filter_map(|(key, binding)| Some((app.resources.get(key)?, binding))));
    let bound = requests.filter(|(_, binding)| matches!(binding, Binding::Granted(address) if address == contract));
    let reserved = bound.filter_map(|(request, _)| Some(request.try_as_postgres_ref()?.limits.reserved_connections)).reduce(u32::saturating_add);
    reserved.unwrap_or_else(|| u32::from(contract.address.kind() == Kind::Database))
}
