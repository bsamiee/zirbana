use core::{iter, num::NonZero};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::View;
use zirbana::app::{App, process::AppProcess};
use zirbana::declaration::Lookup;
use zirbana::delivery::Delivery;
use zirbana::environment::Environment;
use zirbana::hosting::{Place, Replicas, Workload};
use zirbana::machine::{MachineReference, assets::Asset};
use zirbana::names::Name;
use zirbana::network::{Subnet, Vpc};
use zirbana::overrides::Binding;
use zirbana::project::Document;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, ProcessReference, ResourceOptions, Rewrite, Rewriter, Segment};
use zirbana::resource::connection::Connection;
use zirbana::route::Route;
use zirbana_code_hosts::Commit;
use zirbana_state::records::{Fingerprint, Revision};

use super::inventory::Stays;
use crate::DeploymentError;
use crate::definition::target::Apps;
use crate::errors::failure::report;
use crate::errors::refused;
use crate::grants::borrowers;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::grants::StayingPrograms;
use crate::state::release::{Contents, Release, without_apps};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[report(Clone, Copy, PartialEq, Eq)]
pub struct VersionChange {
    pub from: Option<Uuid>,
    pub to: Option<Uuid>,
}

#[report(Clone, Default, PartialEq, Eq)]
#[serde(tag = "kind")]
pub enum Origin {
    #[default]
    Definition,
    History {
        release: Option<Revision>,
        restores: Uuid,
    },
    Environment {
        name: Name,
        staying: Apps,
    },
}

#[report(Clone, Default, PartialEq, Eq)]
pub struct Provenance {
    pub origin: Origin,
    pub commit: Option<Commit> = None,
    pub apps: BTreeMap<Id<{ Kind::App }>, VersionChange> = BTreeMap::new(),
}

impl Provenance {
    pub(crate) const fn restores(&self) -> Option<Uuid> {
        match &self.origin {
            Origin::History { restores, .. } => Some(*restores),
            Origin::Definition | Origin::Environment { .. } => None,
        }
    }

    pub(crate) fn delivery(&self) -> Option<Commit> { self.commit.filter(|_| self.restores().is_none()) }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseRequest {
    pub apps: Apps,
    pub provenance: Provenance,
    pub(crate) promoted: BTreeMap<Name, Release>,
    pub(crate) basis: Option<Fingerprint>,
}

impl From<&Apps> for ReleaseRequest {
    fn from(apps: &Apps) -> Self { Self { apps: apps.clone(), ..Self::default() } }
}

// --- [VERSIONS]

#[derive(Debug, derive_more::Deref)]
pub struct Intended<'definition> {
    pub document: Cow<'definition, Document>,
    #[deref]
    pub request: ReleaseRequest,
    pub(crate) releases: BTreeMap<Name, Release>,
    pub(crate) staying: Option<StayingPrograms>,
    pub(crate) users: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
}

impl Intended<'_> {
    pub(crate) fn restoring(state: &Snapshot, document: Document, releases: BTreeMap<Name, Release>) -> Self {
        Self { document: Cow::Owned(document), request: ReleaseRequest::default(), releases, staying: None, users: borrowers(&state.grants) }
    }

    pub(crate) const fn is_recorded(&self) -> bool { self.staying.is_none() }
    pub(crate) fn release_of(&self, owner: &Address) -> Option<&Release> { self.releases.get(owner.root().try_as_app_ref()?) }

    pub(crate) fn undeclared(&self) -> impl Iterator<Item = (Address, Stays)> {
        self.staying.iter().flat_map(|staying| &staying.programs).filter_map(|(owner, objects)| {
            let object = objects.first()?;
            Some((owner.clone(), Stays::Lent { object: object.clone(), users: self.users.get(object)?.clone() }))
        })
    }

    pub(crate) fn into_owned(self) -> Intended<'static> { Intended { document: Cow::Owned(self.document.into_owned()), ..self } }
}

// --- [COMPOSITION]

pub(crate) enum Versions {
    Declared,
    Recorded { releases: BTreeMap<Name, Release>, waiting: BTreeMap<Name, Release> },
    Returning(BTreeMap<Name, Release>),
    Selected(BTreeMap<Name, Release>),
}

impl Versions {
    pub(crate) fn compose(self, document: &Document, environment: &Name, state: &Snapshot) -> Result<(Document, BTreeMap<Name, Release>), DeploymentError> {
        let (is_whole, is_counted) = (!matches!(self, Self::Selected(_)), !matches!(self, Self::Returning(_)));
        let (releases, waiting) = match self {
            Self::Declared => return Ok((document.clone(), BTreeMap::new())),
            Self::Recorded { releases, waiting } => (releases, waiting),
            Self::Returning(releases) | Self::Selected(releases) => (releases, BTreeMap::new()),
        };
        let released = releases.keys().cloned().collect::<BTreeSet<_>>();
        let held = waiting.into_iter().chain(releases).collect::<BTreeMap<_, _>>();
        let mut composed = document.clone();
        composed.apps.retain(|app| !held.contains_key(app.id.name()));
        composed.apps.extend(held.values().map(|release| release.contents.app.clone()));
        let named = composed.environments.iter_mut().find(|declared| declared.id.name() == environment).ok_or_else(|| DeploymentError::unplanned(environment))?;
        let remaining = without_apps(named, |app| is_whole || held.contains_key(app));
        let recorded = |workload: &Address| {
            let (_, replicas) = state.replicas.iter().filter(|(process, _)| is_counted && workload.contains(process)).exactly_one().ok()?;
            NonZero::new(u16::try_from(replicas.desired.copies).ok()?).map(Replicas::Count)
        };
        let place = held.values().flat_map(|release| places(&release.contents, &named.place, recorded)).collect::<Vec<_>>();
        let apps = is_whole.then(|| held.values().map(|release| release.contents.app.id.clone()).collect());
        *named = Environment { apps: apps.or_else(|| named.apps.take()), ..remaining };
        named.place.extend(place);
        for Release { contents: Contents { overrides, routes, .. }, .. } in held.values() {
            named.overrides.extend_from_slice(overrides);
            named.routes.extend_from_slice(routes);
        }
        let mut project = composed.compile()?;
        let view = View::new(&project, project.environments.require(environment)?);
        let is_foreign = |connection: &Connection<'_>| matches!(view.binding(*connection), Some((_, Binding::Granted(_) | Binding::Endpoint(_))));
        let requested = project.apps.iter().filter(|app| released.contains(app.id.name()));
        let requested = requested.flat_map(App::connections).filter(|connection| !is_foreign(connection) && connection.request.options().is_some() && !connection.sends());
        let unrecorded = requested.map(Connection::address).find(|address| address.kind() != Kind::Cache && state.work(address).is_none());
        unrecorded.map_or(Ok(()), |address| Err(refused(&address, "was renamed or removed after that release, and a rollback creates no empty one in its place")))?;
        project.apps = project.apps.iter().map(|app| governed(app, document, state)).collect();
        Ok((project, held))
    }
}

#[derive(Default)]
struct References(BTreeSet<Address>);

impl Rewriter for References {
    fn address(&mut self, address: Address) -> Address {
        self.0.insert(address.owner());
        address
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Operator<'run> {
    pub(crate) async fn declared(&self) -> Result<Intended<'run>, DeploymentError> {
        let (document, staying) = (Cow::Borrowed(self.document), Some(StayingPrograms::default()));
        let stated = Intended { document, request: ReleaseRequest::default(), releases: BTreeMap::new(), staying, users: BTreeMap::new() };
        let Some(state) = self.state().await.ok().filter(|state| !state.grants.is_empty()) else { return Ok(stated) };
        let users = borrowers(&self.observed_grants(&state).await?);
        let retired = self.environment.retire_machines.iter().map(|request| Address::from(&request.machine));
        let declared = self.declarations().into_iter().map(|declaration| declaration.address).chain(retired).collect::<BTreeSet<_>>();
        let staying = state.staying(&users, |owner| !declared.contains(owner));
        if staying.programs.is_empty() {
            return Ok(Intended { users, ..stated });
        }
        let (document, releases) = keeping(self, &declared, &state, &staying.programs).map_err(|error| {
            let objects = staying.programs.values().flatten().collect::<BTreeSet<_>>();
            let named = objects.iter().format_with(", ", |object, out| out(&format_args!("{object}, in use by {}", users.get(*object).into_iter().flatten().format(" and "))));
            error.during(format!("keep {named}"))
        })?;
        Ok(Intended { document: Cow::Owned(document), releases, staying: Some(staying), users, ..stated })
    }
}

fn keeping(operator: &Operator<'_>, declared: &BTreeSet<Address>, state: &Snapshot, owners: &BTreeMap<Address, BTreeSet<Address>>) -> Result<(Document, BTreeMap<Name, Release>), DeploymentError> {
    let (document, named, empty) = (operator.document, operator.environment, Environment { id: operator.environment.id.clone(), .. });
    let mut prior = state.declared.as_deref().unwrap_or(&empty).clone();
    state.pin_containers(&mut prior)?;
    let apps = owners.keys().filter_map(|owner| Id::<{ Kind::App }>::try_from(owner).ok());
    let releases = apps.filter_map(|app| Some((app.name().clone(), Release::read(state.current(&Address::from(&app).child(Segment::Release))?)?))).collect::<BTreeMap<_, _>>();
    let recorded = state.live().filter(|(address, _)| owners.contains_key(&address.owner())).map(|(_, request)| request).collect::<Vec<_>>();
    let needed = recorded.iter().flat_map(|request| request.dependencies.iter().chain(&request.references)).map(Address::owner);
    let places = recorded.iter().flat_map(|request| state.copies_of(request).into_keys()).map(|target| Address::from(&target));
    let stated = releases.values().flat_map(|Release { contents: Contents { app, overrides, .. }, .. }| {
        let read = [references(app.clone()), references(overrides.clone())];
        read.into_iter().flatten()
    });
    let is_routed = |route: &Route| route.target.declared().is_some_and(|target| target.kind() == Kind::Container && owners.contains_key(target));
    let has_routes = releases.values().any(|release| !release.contents.routes.is_empty()) || prior.routes.iter().any(is_routed);
    let ingress = named.ingress.clone().or_else(|| prior.ingress.clone().filter(|_| has_routes));
    let entrances = ingress.clone().map_or_default(references);
    let first = owners.keys().cloned().chain(needed).chain(places).chain(stated).chain(entrances).collect::<BTreeSet<_>>();
    let needed = iter::successors(Some(first), |needed| {
        let next = references(beside(&empty, &prior, needed, declared)).into_iter().chain(needed.iter().cloned()).collect::<BTreeSet<_>>();
        (next.len() > needed.len()).then_some(next)
    });
    let extended = Environment {
        zone: named.zone.clone().or_else(|| prior.zone.clone()),
        ingress,
        mesh: named.mesh.clone().or_else(|| prior.mesh.clone()),
        hosted: Some(&named.hosted).filter(|stated| !(stated.is_empty() && document.hosted.is_empty())).unwrap_or(&prior.hosted).clone(),
        apps: named.apps.clone().map(|apps| apps.into_iter().chain(releases.values().map(|release| release.contents.app.id.clone())).collect()),
        ..beside(named, &prior, &needed.last().unwrap_or_default(), declared)
    };
    let others = document.environments.iter().filter(|other| other.id != named.id).map(|other| Environment { id: other.id.clone(), .. });
    let extended =
        Document { delivery: document.delivery.clone().filter(|Delivery::GitHub(delivery)| delivery.production == named.id), environments: others.chain([extended]).collect(), ..document.clone() };
    let mut zoned = releases.clone();
    zoned.values_mut().flat_map(|release| &mut release.contents.routes).filter(|route| route.zone.is_none()).for_each(|route| route.zone.clone_from(&prior.zone));
    let (extended, _) = Versions::Selected(zoned).compose(&extended, named.id.name(), state)?;
    Ok((extended, releases))
}

fn beside(named: &Environment, prior: &Environment, needed: &BTreeSet<Address>, declared: &BTreeSet<Address>) -> Environment {
    let is_left = |address: &Address| needed.contains(address) && !declared.contains(address);
    let attached = prior.assets().filter(|asset| matches!(asset, Asset::Disk(_) | Asset::Address(_)) && asset.machine().is_some_and(|on| is_left(&on.into())));
    let attached = attached.map(Asset::address).filter(|asset| !declared.contains(asset)).collect::<BTreeSet<_>>();
    let is_program = |address: &Address| matches!(address.root(), Segment::App(_) | Segment::Container(_)) && is_left(&address.owner());
    let networks = prior.networks.iter().filter_map(|network| {
        let is_needed = is_left(&(&network.id).into());
        let subnets = network.subnets.iter().map(|subnet| {
            let pools = subnet.machines.iter().filter(|reference| matches!(reference, MachineReference::Pool(pool) if is_left(&pool.into())));
            let members = prior.members(network, Some(subnet.cidr)).filter(|machine| is_left(&(&machine.id).into())).map(|machine| MachineReference::from(machine.id.clone()));
            Subnet { machines: pools.cloned().chain(members).collect(), ..subnet.clone() }
        });
        let subnets = subnets.filter(|subnet| is_needed || !subnet.machines.is_empty()).collect::<Vec<_>>();
        let peers = network.peers.iter().filter(|_| is_needed).cloned().collect();
        (is_needed || !subnets.is_empty()).then(|| (&network.id, Vpc { subnets, peers, ..network.clone() }))
    });
    let mut networks = networks.collect::<BTreeMap<_, _>>();
    let joined = named.networks.iter().map(|network| {
        let mut former = networks.remove(&network.id).into_iter().flat_map(|former| former.subnets).map(|subnet| (subnet.cidr, subnet)).collect::<BTreeMap<_, _>>();
        let subnets = network.subnets.iter().map(|subnet| {
            let members = former.remove(&subnet.cidr).into_iter().flat_map(|former| former.machines);
            Subnet { machines: subnet.machines.iter().cloned().chain(members).collect(), ..subnet.clone() }
        });
        let subnets = subnets.collect_vec();
        Vpc { subnets: subnets.into_iter().chain(former.into_values()).collect(), ..network.clone() }
    });
    let joined = joined.collect_vec();
    let routes = prior.routes.iter().filter(|route| route.target.declared().is_some_and(|target| target.kind() == Kind::Container && is_left(target)));
    let place = prior.place.iter().filter(|rule| rule.workload.declared().is_some_and(is_program));
    Environment {
        networks: joined.into_iter().chain(networks.into_values()).collect(),
        routes: named.routes.iter().chain(routes).cloned().collect(),
        place: named.place.iter().chain(place).cloned().collect(),
        ..named.clone().retaining(prior, |address| is_left(address) || attached.contains(address))
    }
}

fn references(value: impl Rewrite) -> BTreeSet<Address> {
    let mut references = References::default();
    drop(value.rewritten(&mut references));
    references.0
}

pub(crate) fn governed(app: &App, document: &Document, state: &Snapshot) -> App {
    let current = document.apps.find(&app.id);
    let recorded = |address: &Address| ResourceOptions { protect: state.current(address).is_some_and(|request| request.protected), .. };
    let options = current.map_or_else(|| recorded(&Address::from(&app.id).child(Segment::Release)), |held| held.options.clone());
    let resources = app.connections().map(|connection| {
        let Connection { key, request, .. } = connection;
        let stated = current.and_then(|held| held.resources.get(key)?.options().cloned());
        (key.clone(), request.clone().managed(stated.unwrap_or_else(|| recorded(&connection.address()))))
    });
    App { resources: resources.collect(), options, ..app.clone() }
}

fn places(Contents { app, place, .. }: &Contents, declared: &[Place], recorded: impl Fn(&Address) -> Option<Replicas>) -> Vec<Place> {
    let own = Address::from(&app.id);
    let is_run = |workload: &Address| match workload.kind() {
        Kind::App => *workload == own,
        Kind::Process => ProcessReference::try_from(workload).is_ok_and(|reference| reference.app == app.id && app.process(&reference.process).is_some()),
        _ => app.connections().any(|connection| connection.address() == *workload),
    };
    let rules = |stated: &[Place]| stated.iter().filter_map(|rule| Some((rule.workload.declared().filter(|workload| is_run(workload))?.clone(), rule.clone()))).collect::<BTreeMap<_, _>>();
    let (declared, sized) = (rules(declared), rules(place));
    let counted = app.processes().map(AppProcess::address);
    let counted = counted.filter(|process| !declared.contains_key(&own) && recorded(process).is_some());
    let workloads = declared.keys().chain(sized.keys()).cloned().chain(counted).collect::<BTreeSet<_>>();
    let placed = workloads.into_iter().map(|workload| {
        let stated = declared.get(&workload);
        let replicas = match stated.map_or_default(|rule| rule.replicas.clone()) {
            count @ Replicas::Count(_) => recorded(&workload).unwrap_or(count),
            replicas @ (Replicas::Each | Replicas::Autoscale(_)) => replicas,
        };
        let size = sized.get(&workload).cloned().unwrap_or_else(|| Place { workload: Workload::Declared(workload.clone()), .. });
        Place { on: stated.and_then(|rule| rule.on.clone()), replicas, ..size }
    });
    placed.collect()
}
