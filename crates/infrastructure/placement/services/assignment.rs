use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use validated::Validated;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject, grouped, repeated};
use zirbana::hosting::{self, Replicas, ResourceKind, SelfHostedService, ServiceKind, Workload};
use zirbana::project::Document;
use zirbana::reference::{Address, Kind};

use super::names::derived;
use super::requests::{RequestedShare, connection_copies, owned, requested};
use super::{Hosting, Instance, InstancePlacement, NativeNames, Share, hosted_service};
use crate::catalog::{ServiceEngine, engines, interface, major, requirements};
use crate::placement::{Candidates, candidates};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Claim {
    Named,
    App(usize),
    Category(usize),
}

impl Claim {
    fn of(request: &RequestedShare<'_>, instance: &hosting::Instance) -> Option<Self> {
        let distance = distance(request.kind, instance.service)?;
        match &instance.serves {
            None => Some(Self::Category(distance)),
            Some(serves) if request.standalone_queue().is_some_and(|queue| serves.contains(queue)) => Some(Self::Named),
            Some(serves) => request.consumers.iter().any(|app| serves.contains(&Address::from(*app))).then_some(Self::App(distance)),
        }
    }
}

struct Group<'definition> {
    category: ServiceKind,
    address: Address,
    declared: Option<&'definition hosting::Instance>,
    shares: Vec<Share>,
}

impl Group<'_> {
    fn engine(&self, members: &[SelfHostedService], at: &Site) -> Validated<ServiceEngine, Refusal> {
        let category = self.category.server();
        let selected = members.iter().copied().flat_map(engines).find_map(|(served, engine)| (served == category).then_some(engine)).or_else(|| interface(category).engine);
        let stated = selected.zip(self.declared.and_then(|instance| instance.major)).map(|(engine, stated)| (engine, stated, major(engine)));
        let version = stated
            .filter(|(_, stated, pinned)| stated != pinned)
            .map_or(Ok(()), |(engine, stated, pinned)| Err(at.key("major").refuse(format!("{engine} {stated} is unavailable. The catalog uses {pinned}"))));
        let available = selected.filter(|&engine| requirements(category, engine).is_some()).ok_or_else(|| {
            let server = selected.map_or_else(|| category.to_string(), |engine| engine.to_string());
            at.clone().refuse(format!("self-hosted {server} is unavailable"))
        });
        Validated::from(version).map2(Validated::from(available), |(), engine| engine)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn duplicate_self_hosted_services(within: &Site, members: &[SelfHostedService]) -> Vec<Refusal> {
    let list = within.key("selfHosted");
    let kinds = members.iter().enumerate().flat_map(|(index, &engine)| engines(engine).map(move |(kind, _)| (kind, index)));
    repeated(kinds.map(|(kind, index)| (kind, list.index(index))), |kind| format!("more than one engine serves {kind}"))
}

fn distance(category: ServiceKind, stated: ResourceKind) -> Option<usize> { [category, category.server()].into_iter().position(|served| served == ServiceKind::from(stated)) }

fn assigned<'definition, P>(
    requests: Vec<RequestedShare<'_>>,
    stated: &'definition [hosting::Instance],
    within: &Site,
    native: &NativeNames,
    place: impl Fn(&Group<'definition>, &Site) -> Validated<P, Refusal>,
) -> (Vec<Instance<P>>, Vec<Refusal>) {
    let list = within.key("instances");
    let rows = stated.iter().enumerate().map(|(index, instance)| (list.index(index).key("serves"), instance)).collect_vec();
    let unlisted = rows.iter().filter(|(_, instance)| instance.serves.is_none()).map(|(at, instance)| (ServiceKind::from(instance.service), [at.clone()]));
    let duplicates =
        grouped::<_, _, Vec<_>>(unlisted).into_iter().flat_map(|(kind, sites)| sites.into_iter().skip(1).map(move |at| at.refuse(format!("another {kind} instance has no `serves` list"))));
    let queues = requests.iter().filter_map(RequestedShare::standalone_queue).collect::<BTreeSet<_>>();
    let misplaced = rows.iter().filter_map(|(at, instance)| {
        let reason = instance.serves.iter().flatten().filter(|serve| serve.kind() == Kind::Queue).find_map(|queue| match instance.service {
            ResourceKind::Postgres => (!queues.contains(queue)).then(|| format!("choose the receiving app to place `{queue}` with its database")),
            _ => Some(format!("`{queue}` needs a PostgreSQL instance")),
        });
        Some(at.clone().refuse(reason?))
    });
    let refused = duplicates.chain(misplaced).collect_vec();

    let choices = requests.into_iter().map(|request| {
        let claims = rows.iter().filter_map(|(at, instance)| Some((Claim::of(&request, instance)?, at, &instance.id)));
        match claims.min_set_by_key(|(claim, ..)| *claim).as_slice() {
            [] => Ok((None, request)),
            [(.., id)] | [(Claim::Category(_), _, id), ..] => Ok((Some(*id), request)),
            several => {
                let related = several.iter().map(|&(_, at, _)| at.clone()).collect();
                Err(Refusal { related, ..Site::from(request.share.owner).refuse("more than one instance serves it") })
            }
        }
    });
    let (chosen, conflicts): (Vec<_>, Vec<_>) = choices.partition_result();
    let (alone, together): (Vec<_>, Vec<_>) = chosen.into_iter().partition_map(|(id, RequestedShare { kind, share, .. })| match id {
        Some(id) => Either::Right((id, [share])),
        None => Either::Left(Group { category: kind, address: share.owner.clone(), declared: None, shares: vec![share] }),
    });
    let mut together = grouped::<_, _, Vec<_>>(together);
    let named = stated.iter().map(|instance| {
        let shares = together.remove(&instance.id).unwrap_or_default();
        Group { category: instance.service.into(), address: Address::from(&instance.id), declared: Some(instance), shares }
    });

    let groups = alone.into_iter().chain(named).sorted_by_key(|group| (group.category.server(), group.declared.map(|instance| &instance.id)));
    let (instances, unplaced): (Vec<_>, Vec<_>) = groups
        .map(|group| {
            let at = Site::from(group.address.clone());
            let placed = place(&group, &at);
            let Group { category, address, declared, shares } = group;
            let category = category.server();
            let held = native.instances.get(&address).or_else(|| declared.map(|instance| instance.id.name())).cloned();
            let name = held.map_or_else(|| derived(category, Some(&address)), Ok).map_err(|invalid| at.refuse(invalid.to_string()));
            Validated::from(name).map2(placed, |name, placed| Instance { name, declared: declared.map(|instance| instance.id.clone()), category, shares, placed }).ok()
        })
        .partition_result();
    (instances, refused.into_iter().chain(conflicts).chain(unplaced.into_iter().flatten()).collect())
}

pub(crate) fn local_instances(document: &Document, native: &NativeNames) -> (Vec<Instance>, Vec<Refusal>) {
    let root = Site::from(Subject::Local);
    let (requests, unshared) = requested(&document.apps, &root.subject, native, &BTreeMap::new(), |app: &App| connection_copies(app.processes().map(|(_, process)| (&process.run, 1))));
    let (instances, unplaced) = assigned(requests, &document.local.instances, &root, native, |group, at| group.engine(&document.local.self_hosted, at));
    (instances, unshared.into_iter().chain(unplaced).collect())
}

pub(crate) fn instances<'scope>(
    document: &'scope Document,
    environment: &'scope Environment,
    native: &NativeNames,
    apps: impl IntoIterator<Item = &'scope App>,
    weight: impl Fn(&App) -> usize,
) -> (Vec<Instance<InstancePlacement<Candidates>>>, Vec<Refusal>) {
    let root = Site::from(&environment.id);
    let apps = apps.into_iter().collect_vec();
    let overridden = environment.overrides.iter().filter_map(|row| Some((row, apps.iter().find(|app| app.id == row.app)?)));
    let origins = overridden.flat_map(|(row, app)| row.resources.iter().filter_map(|(key, origin)| Some((owned(app, key, app.resources.get(key)?), origin.clone())))).collect();
    let (requests, unshared) = requested(apps, &root.subject, native, &origins, weight);

    let (places, members) = (root.key("place"), root.key("selfHosted"));
    let rows = environment.place.iter().enumerate().map(|(index, row)| (places.index(index), row)).collect_vec();
    let supplied = |category: ServiceKind, declared: Option<&'scope hosting::Instance>| {
        let claims = rows.iter().filter_map(|held @ (_, row)| {
            let claim = match &row.workload {
                Workload::Service(stated) => distance(category, *stated).map(Claim::Category),
                Workload::Declared(address) => declared.filter(|instance| Address::from(&instance.id) == *address).map(|_| Claim::Named),
            };
            Some((claim?, held))
        });
        let row = claims.min_by_key(|(claim, _)| *claim).map(|(_, held)| held);
        let shared = || hosted_service(document, environment, category.server()).filter(|_| row.is_none_or(|(_, row)| row.on.is_none()));
        (row, declared.and_then(|instance| instance.hosted.as_ref()).or_else(shared))
    };
    let (instances, unplaced) = assigned(requests, &environment.instances, &root, native, |group, at| {
        let (row, offering) = supplied(group.category, group.declared);
        let hosting = match offering {
            Some(offering) => {
                let copied = row.filter(|(_, row)| row.replicas != Replicas::default()).map(|(stated, _)| stated.key("replicas").refuse("a hosted service keeps its own copies"));
                Validated::from(copied.map_or_else(|| Ok(Hosting::Provider(offering.clone())), Err))
            }
            None => {
                let on = candidates(environment, &at.subject, row.map(|(stated, row)| (stated, *row)), 1);
                group.engine(&environment.self_hosted, at).map2(Validated::from(on), |engine, on| Hosting::Machine { engine, on })
            }
        };
        hosting.map(|hosting| InstancePlacement { hosting, major: group.declared.and_then(|instance| instance.major) })
    });
    let replaced = environment.self_hosted.iter().enumerate().filter_map(|(index, member)| {
        let offerings = engines(*member).flat_map(|(category, _)| {
            let stated = environment.instances.iter().filter(move |instance| category == ServiceKind::from(instance.service));
            iter::chain([None], stated.map(Some)).map(move |declared| supplied(category, declared).1)
        });
        let offerings = offerings.collect::<Option<Vec<_>>>()?;
        Some(members.index(index).refuse(format!("{} serves in its place", offerings.first()?)))
    });
    (instances, unshared.into_iter().chain(unplaced).chain(replaced).collect())
}
