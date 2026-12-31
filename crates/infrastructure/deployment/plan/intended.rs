use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::delivery::Delivery;
use zirbana::environment::Environment;
use zirbana::machine::MachineReference;
use zirbana::names::Name;
use zirbana::network::{Subnet, Vpc};
use zirbana::project::Document;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Rewrite, Rewriter, Segment};
use zirbana::route::Route;
use zirbana_code_hosts::Commit;
use zirbana_state::Scope;
use zirbana_state::records::{Fingerprint, Revision};

use super::inventory::Stays;
use crate::DeploymentError;
use crate::definition::target::Apps;
use crate::grants::borrowers;
use crate::operator::Operator;
use crate::releases::versions::Versions;
use crate::state::Snapshot;
use crate::state::grants::StayingPrograms;
use crate::state::release::{Contents, Release};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VersionChange {
    pub from: Option<Uuid>,
    pub to: Option<Uuid>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Provenance {
    pub origin: Origin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<Commit>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub apps: BTreeMap<Id<{ Kind::App }>, VersionChange>,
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

    pub(crate) fn into_owned(self) -> Intended<'static> { Intended { document: Cow::Owned(self.document.into_owned()), ..self } }

    pub(crate) const fn is_recorded(&self) -> bool { self.staying.is_none() }

    pub(crate) fn release_of(&self, owner: &Address) -> Option<&Release> { self.releases.get(owner.root().try_as_app_ref()?) }

    pub(crate) fn undeclared(&self) -> impl Iterator<Item = (Address, Stays)> {
        self.staying.iter().flat_map(|staying| &staying.programs).filter_map(|(owner, objects)| {
            let object = objects.first()?;
            Some((owner.clone(), Stays::Lent { object: object.clone(), users: self.users.get(object)?.clone() }))
        })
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
        let stated =
            || Intended { document: Cow::Borrowed(self.document), request: ReleaseRequest::default(), releases: BTreeMap::new(), staying: Some(StayingPrograms::default()), users: BTreeMap::new() };
        let Ok(state) = self.state().await else { return Ok(stated()) };
        if state.grants.is_empty() {
            return Ok(stated());
        }
        let observing = async || {
            let grants = self.grants(Some(&state)).await;
            Ok::<_, DeploymentError>(grants.observed(&state, &grants.recorded(&state, Scope::everything())).await?)
        };
        let users = borrowers(&self.run.bounded(observing).await?.grants);
        let retired = self.environment.retire_machines.iter().map(|request| Address::from(&request.machine));
        let declared = self.declarations().into_iter().map(|declaration| declaration.address).chain(retired).collect::<BTreeSet<_>>();
        let staying = state.staying(&users, |owner| !declared.contains(owner));
        if staying.programs.is_empty() {
            return Ok(Intended { users, ..stated() });
        }
        let (document, releases) = keeping(self, &declared, &state, &staying.programs).map_err(|error| {
            let objects = staying.programs.values().flatten().collect::<BTreeSet<_>>();
            let named = objects.iter().format_with(", ", |object, out| out(&format_args!("{object}, in use by {}", users.get(*object).into_iter().flatten().format(" and "))));
            error.during(format!("keep {named}"))
        })?;
        Ok(Intended { document: Cow::Owned(document), releases, staying: Some(staying), users, ..stated() })
    }
}

// --- [KEPT_PROGRAMS]

fn references(value: impl Rewrite) -> BTreeSet<Address> {
    let mut references = References::default();
    drop(value.rewritten(&mut references));
    references.0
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
    let zoned = |release: &Release| {
        let routes = release.contents.routes.iter().map(|route| Route { zone: route.zone.clone().or_else(|| prior.zone.clone()), ..route.clone() });
        Release { contents: Contents { routes: routes.collect(), ..release.contents.clone() }, running: release.running.clone() }
    };
    let zoned = releases.iter().map(|(app, release)| (app.clone(), zoned(release))).collect();
    let (extended, _) = Versions::Selected(zoned).compose(&extended, named.id.name(), state)?;
    Ok((extended, releases))
}

fn beside(named: &Environment, prior: &Environment, needed: &BTreeSet<Address>, declared: &BTreeSet<Address>) -> Environment {
    fn rows<T: Clone>(named: &[T], prior: &[T], is_left: impl Fn(&T) -> bool) -> Vec<T> { named.iter().chain(prior.iter().filter(|row| is_left(row))).cloned().collect() }

    let is_left = |address: Address| needed.contains(&address) && !declared.contains(&address);
    let is_attached = |asset: Address, on: &Id<{ Kind::Machine }>| !declared.contains(&asset) && (needed.contains(&asset) || is_left(on.into()));
    let is_container = |address: &Address| address.kind() == Kind::Container && is_left(address.clone());
    let is_program = |address: &Address| matches!(address.root(), Segment::App(_) | Segment::Container(_)) && is_left(address.owner());
    let networks = prior.networks.iter().filter_map(|network| {
        let is_needed = is_left((&network.id).into());
        let subnets = network.subnets.iter().map(|subnet| {
            let pools = subnet.machines.iter().filter(|reference| matches!(reference, MachineReference::Pool(pool) if is_left(pool.into())));
            let members = prior.members(network, Some(subnet.cidr)).filter(|machine| is_left((&machine.id).into())).map(|machine| MachineReference::from(machine.id.clone()));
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
    Environment {
        networks: joined.into_iter().chain(networks.into_values()).collect(),
        machines: rows(&named.machines, &prior.machines, |machine| is_left((&machine.id).into())),
        machine_pools: rows(&named.machine_pools, &prior.machine_pools, |pool| is_left((&pool.id).into())),
        clusters: rows(&named.clusters, &prior.clusters, |cluster| is_left((&cluster.id).into())),
        disks: rows(&named.disks, &prior.disks, |disk| is_attached((&disk.id).into(), &disk.on)),
        addresses: rows(&named.addresses, &prior.addresses, |address| is_attached((&address.id).into(), &address.on)),
        shared_filesystems: rows(&named.shared_filesystems, &prior.shared_filesystems, |filesystem| is_left((&filesystem.id).into())),
        volumes: rows(&named.volumes, &prior.volumes, |volume| is_left((&volume.id).into())),
        snapshots: rows(&named.snapshots, &prior.snapshots, |snapshot| is_left((&snapshot.id).into())),
        images: rows(&named.images, &prior.images, |image| is_left((&image.id).into())),
        instances: rows(&named.instances, &prior.instances, |instance| is_left((&instance.id).into())),
        containers: rows(&named.containers, &prior.containers, |container| is_left((&container.id).into())),
        daemons: rows(&named.daemons, &prior.daemons, |daemon| is_left((&daemon.id).into())),
        routes: rows(&named.routes, &prior.routes, |route| route.target.declared().is_some_and(is_container)),
        place: rows(&named.place, &prior.place, |rule| rule.workload.declared().is_some_and(is_program)),
        ..named.clone()
    }
}
