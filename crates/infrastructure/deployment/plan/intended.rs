use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana::delivery::Delivery;
use zirbana::environment::Environment;
use zirbana::machine::MachineReference;
use zirbana::names::Name;
use zirbana::network::{Subnet, Vpc};
use zirbana::project::Document;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Rewrite, Rewriter, Segment};
use zirbana::route::Route;
use zirbana_state::Scope;

use super::inventory::Stays;
use crate::DeploymentError;
use crate::grants::{Grants, borrowers};
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::releases::rollback::{Counts, compose, pin_containers};
use crate::state::Snapshot;
use crate::state::grants::StayingPrograms;
use crate::state::release::{Contents, Release};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Intended<'definition> {
    pub document: Cow<'definition, Document>,
    pub environment: Name,
    pub(crate) releases: BTreeMap<Name, Release>,
    pub(crate) promoted: BTreeMap<Name, Release>,
    pub(crate) staying: StayingPrograms,
    pub(crate) users: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
}

#[derive(Default)]
struct References(BTreeSet<Address>);

impl Rewriter for References {
    fn address(&mut self, address: Address) -> Address {
        self.0.insert(address.root().clone().into());
        address
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'definition> Intended<'definition> {
    pub async fn read(run: &Run, document: &'definition Document, environment: &Name, host: &Host) -> Result<Self, DeploymentError> {
        let named = crate::definition::target::environment(document, environment)?;
        let operator = Operator::connecting(run, document, Some(named), host);
        let stated = || Self {
            document: Cow::Borrowed(document),
            environment: environment.clone(),
            releases: BTreeMap::new(),
            promoted: BTreeMap::new(),
            staying: StayingPrograms::default(),
            users: BTreeMap::new(),
        };
        let Ok(state) = run.bounded(async || operator.state().await).await else { return Ok(stated()) };
        if state.grants.is_empty() {
            return Ok(stated());
        }
        let observing = async || {
            let grants = Grants::read(&operator, Some(&state)).await;
            Ok::<_, DeploymentError>(grants.observed(&state, &grants.recorded(named, &state, Scope::everything())).await?)
        };
        let users = borrowers(&run.bounded(observing).await?.grants);
        let declared = declared(document, named);
        let declares = |owner: &Address| match Id::try_from(owner) {
            Ok(app) => named.runs(&app) && document.app(app.name()).is_some(),
            Err(_) => declared.contains(owner),
        };
        let staying = state.staying(&users, |owner| !declares(owner));
        if staying.programs.is_empty() {
            return Ok(Self { users, ..stated() });
        }
        let (document, releases) = keeping((document, named, &declared), &state, &staying.programs).map_err(|error| {
            let objects = staying.programs.values().flatten().collect::<BTreeSet<_>>();
            let named = objects.iter().format_with(", ", |object, out| out(&format_args!("{object}, in use by {}", users.get(*object).into_iter().flatten().format(" and "))));
            error.during(format!("keep {named}"))
        })?;
        Ok(Self { document: Cow::Owned(document), releases, staying, users, ..stated() })
    }

    pub(crate) fn undeclared(&self) -> impl Iterator<Item = (Address, Stays)> {
        self.staying.programs.iter().filter_map(|(owner, objects)| {
            let object = objects.first()?;
            Some((owner.clone(), Stays::Lent { object: object.clone(), users: self.users.get(object)?.clone() }))
        })
    }
}

// --- [KEPT_PROGRAMS]

fn declared(document: &Document, named: &Environment) -> BTreeSet<Address> {
    let retired = named.retire_machines.iter().map(|request| Address::from(&request.machine));
    document.declarations(Some(named)).into_iter().map(|declaration| declaration.address).chain(retired).collect()
}

fn references(value: impl Rewrite) -> BTreeSet<Address> {
    let mut references = References::default();
    drop(value.rewritten(&mut references));
    references.0
}

fn keeping(
    (document, named, declared): (&Document, &Environment, &BTreeSet<Address>),
    state: &Snapshot,
    owners: &BTreeMap<Address, BTreeSet<Address>>,
) -> Result<(Document, BTreeMap<Name, Release>), DeploymentError> {
    let unrecorded = Environment { id: named.id.clone(), .. };
    let prior = state.declared.as_deref().unwrap_or(&unrecorded);
    let apps = owners.keys().filter_map(|owner| Id::<{ Kind::App }>::try_from(owner).ok());
    let releases = apps.filter_map(|app| Some((app.name().clone(), Release::read(state.record(&Address::from(&app).child(Segment::Release))?.current.as_ref()?)?))).collect::<BTreeMap<_, _>>();
    let recorded = state.records.iter().filter(|(address, _)| owners.contains_key(&Address::from(address.root().clone()))).flat_map(|(_, record)| record.live()).collect::<Vec<_>>();
    let needed = recorded.iter().flat_map(|request| request.dependencies.iter().chain(&request.references)).map(|address| Address::from(address.root().clone()));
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
    let held = iter::successors(Some(first), |held| {
        let next = references(left(prior, held, declared)).into_iter().chain(held.iter().cloned()).collect::<BTreeSet<_>>();
        (next.len() > held.len()).then_some(next)
    });
    let mut kept = left(prior, &held.last().unwrap_or_default(), declared);
    pin_containers(state, &mut kept)?;
    let extended = Environment {
        zone: named.zone.clone().or_else(|| prior.zone.clone()),
        ingress,
        mesh: named.mesh.clone().or_else(|| prior.mesh.clone()),
        hosted: Some(&named.hosted).filter(|stated| !(stated.is_empty() && document.hosted.is_empty())).unwrap_or(&prior.hosted).clone(),
        machines: [named.machines.clone(), kept.machines].concat(),
        machine_pools: [named.machine_pools.clone(), kept.machine_pools].concat(),
        clusters: [named.clusters.clone(), kept.clusters].concat(),
        networks: joined(&named.networks, &kept.networks),
        disks: [named.disks.clone(), kept.disks].concat(),
        shared_filesystems: [named.shared_filesystems.clone(), kept.shared_filesystems].concat(),
        volumes: [named.volumes.clone(), kept.volumes].concat(),
        snapshots: [named.snapshots.clone(), kept.snapshots].concat(),
        addresses: [named.addresses.clone(), kept.addresses].concat(),
        images: [named.images.clone(), kept.images].concat(),
        instances: [named.instances.clone(), kept.instances].concat(),
        containers: [named.containers.clone(), kept.containers].concat(),
        daemons: [named.daemons.clone(), kept.daemons].concat(),
        routes: [named.routes.clone(), kept.routes].concat(),
        place: [named.place.clone(), kept.place].concat(),
        apps: named.apps.clone().map(|apps| apps.into_iter().chain(releases.values().map(|release| release.contents.app.id.clone())).collect()),
        ..named.clone()
    };
    let others = document.environments.iter().filter(|other| other.id != named.id).map(|other| Environment { id: other.id.clone(), .. });
    let extended =
        Document { delivery: document.delivery.clone().filter(|Delivery::GitHub(delivery)| delivery.production == named.id), environments: others.chain([extended]).collect(), ..document.clone() };
    let zoned = |release: &Release| {
        let routes = release.contents.routes.iter().map(|route| Route { zone: route.zone.clone().or_else(|| prior.zone.clone()), ..route.clone() });
        Release { contents: Contents { routes: routes.collect(), ..release.contents.clone() }, running: release.running.clone() }
    };
    let zoned = releases.iter().map(|(app, release)| (app.clone(), zoned(release))).collect();
    let (extended, _) = compose(&extended, named.id.name(), state, (zoned, BTreeMap::new()), (false, Counts::Recorded))?;
    Ok((extended, releases))
}

fn left(prior: &Environment, held: &BTreeSet<Address>, declared: &BTreeSet<Address>) -> Environment {
    let is_left = |address: Address| held.contains(&address) && !declared.contains(&address);
    let is_attached = |asset: Address, on: &Id<{ Kind::Machine }>| !declared.contains(&asset) && (held.contains(&asset) || is_left(on.into()));
    let is_container = |address: &Address| address.kind() == Kind::Container && is_left(address.clone());
    let is_program = |address: &Address| matches!(address.root(), Segment::App(_) | Segment::Container(_)) && is_left(address.root().clone().into());
    let networks = prior.networks.iter().filter_map(|network| {
        let is_named = is_left((&network.id).into());
        let subnets = network.subnets.iter().map(|subnet| {
            let members = subnet.machines.iter().filter(|member| match member {
                MachineReference::Machine(machine) => is_left(machine.into()),
                MachineReference::Pool(pool) => is_left(pool.into()),
            });
            Subnet { machines: members.cloned().collect(), ..subnet.clone() }
        });
        let subnets = subnets.filter(|subnet| is_named || !subnet.machines.is_empty()).collect::<Vec<_>>();
        let peers = network.peers.iter().filter(|_| is_named).cloned().collect();
        (is_named || !subnets.is_empty()).then(|| Vpc { subnets, peers, ..network.clone() })
    });
    Environment {
        id: prior.id.clone(),
        networks: networks.collect(),
        machines: rows(&prior.machines, |machine| is_left((&machine.id).into())),
        machine_pools: rows(&prior.machine_pools, |pool| is_left((&pool.id).into())),
        clusters: rows(&prior.clusters, |cluster| is_left((&cluster.id).into())),
        disks: rows(&prior.disks, |disk| is_attached((&disk.id).into(), &disk.on)),
        addresses: rows(&prior.addresses, |address| is_attached((&address.id).into(), &address.on)),
        shared_filesystems: rows(&prior.shared_filesystems, |filesystem| is_left((&filesystem.id).into())),
        volumes: rows(&prior.volumes, |volume| is_left((&volume.id).into())),
        snapshots: rows(&prior.snapshots, |snapshot| is_left((&snapshot.id).into())),
        images: rows(&prior.images, |image| is_left((&image.id).into())),
        instances: rows(&prior.instances, |instance| is_left((&instance.id).into())),
        containers: rows(&prior.containers, |container| is_left((&container.id).into())),
        daemons: rows(&prior.daemons, |daemon| is_left((&daemon.id).into())),
        routes: rows(&prior.routes, |route| route.target.declared().is_some_and(is_container)),
        place: rows(&prior.place, |rule| rule.workload.declared().is_some_and(is_program)),
        ..
    }
}

fn rows<T: Clone>(rows: &[T], is_left: impl Fn(&T) -> bool) -> Vec<T> { rows.iter().filter(|row| is_left(row)).cloned().collect() }

fn joined(stated: &[Vpc], kept: &[Vpc]) -> Vec<Vpc> {
    let joined = stated.iter().map(|network| {
        let former = kept.iter().filter(|held| held.id == network.id).flat_map(|held| &held.subnets).collect::<Vec<_>>();
        let subnets = network.subnets.iter().map(|subnet| {
            let members = former.iter().filter(|held| held.cidr == subnet.cidr).flat_map(|held| &held.machines);
            Subnet { machines: subnet.machines.iter().chain(members).cloned().collect(), ..subnet.clone() }
        });
        let gone = former.iter().copied().filter(|held| network.subnets.iter().all(|subnet| subnet.cidr != held.cidr)).cloned();
        Vpc { subnets: subnets.chain(gone).collect(), ..network.clone() }
    });
    let added = kept.iter().filter(|held| stated.iter().all(|network| network.id != held.id)).cloned();
    joined.chain(added).collect()
}
