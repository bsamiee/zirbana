use std::collections::BTreeSet;

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana::errors::{Refusal, Site, Subject, grouped};
use zirbana::hosting::{self, ResourceKind, SelfHostedService, ServiceKind, Workload};
use zirbana::values::View;
use zirbana::{environment::Environment, names::Name};
use zirbana::{project::Document, reference::Address};

use super::names::server;
use super::requests::{RequestedShare, requested};
use super::{Hosting, Instance, InstancePlacement, NativeNames, hosted_service};
use crate::catalog::{ServiceEngine, engines, interface, major};
use crate::placement::{Candidates, candidates};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MatchPriority {
    Named,
    App(usize),
    Category(usize),
}

impl MatchPriority {
    fn of(request: &RequestedShare, instance: &hosting::Instance) -> Option<Self> {
        let distance = category_rank(request.kind, instance.service)?;
        match &instance.serves {
            None => Some(Self::Category(distance)),
            Some(serves) if serves.contains(&request.address) => Some(Self::Named),
            Some(serves) => request.apps.iter().any(|app| serves.contains(app)).then_some(Self::App(distance)),
        }
    }
}

#[derive(Clone, Copy)]
struct InstanceRequest<'definition> {
    kind: ServiceKind,
    stated: Option<&'definition hosting::Instance>,
}

impl Instance<InstanceRequest<'_>> {
    fn engine(&self, members: &[SelfHostedService], at: &Site) -> Result<ServiceEngine, Refusal> {
        let category = self.category;
        let selected = members.iter().copied().flat_map(engines).find_map(|(served, engine)| (served == category).then_some(engine));
        let engine = selected.or_else(|| interface(category).engine).ok_or_else(|| at.clone().refuse(format!("no server supplies {category}")))?;
        let pinned = major(engine);
        let other = self.placed.stated.and_then(|instance| instance.major).filter(|stated| *stated != pinned);
        other.map_or(Ok(engine), |stated| Err(at.key("major").refuse(format!("{engine} {stated} is unavailable. The catalog uses {pinned}"))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn category_rank(category: ServiceKind, stated: ResourceKind) -> Option<usize> { [category, category.server()].into_iter().position(|served| served == ServiceKind::from(stated)) }

fn select_instances<'definition>(requests: Vec<RequestedShare>, declared: &'definition [hosting::Instance], native: &NativeNames) -> (Vec<Instance<InstanceRequest<'definition>>>, Vec<Refusal>) {
    let chosen = requests.into_iter().map(|request| {
        let claims = declared.iter().filter_map(|instance| Some((MatchPriority::of(&request, instance)?, instance)));
        match claims.min_set_by_key(|(claim, _)| *claim).as_slice() {
            [] => Ok((None, request)),
            [(_, instance)] => Ok((Some(*instance), request)),
            several => {
                let related = several.iter().map(|(_, instance)| Site::from(&instance.id).key("serves")).collect();
                Err(Refusal { related, ..Site::from(request.share.owner).refuse("more than one instance serves it") })
            }
        }
    });
    let (chosen, conflicts): (Vec<_>, Vec<_>) = chosen.partition_result();
    let (alone, shared): (Vec<_>, Vec<_>) = chosen.into_iter().partition_map(|(stated, RequestedShare { kind, share, .. })| match stated {
        None => Either::Left((kind, share)),
        Some(instance) => Either::Right((&instance.id, [share])),
    });
    let mut shared = grouped::<_, _, Vec<_>>(shared);
    let alone = alone.into_iter().map(|(kind, share)| {
        let name = native.instances.get(&share.owner).cloned().unwrap_or_else(|| server(kind.server(), &share.owner));
        Instance::inferred(name, kind.server(), vec![share], InstanceRequest { kind, stated: None })
    });
    let named = declared.iter().map(|instance| {
        let (id, kind) = (&instance.id, ServiceKind::from(instance.service));
        let name = native.instances.get(&Address::from(id)).unwrap_or_else(|| id.name()).clone();
        Instance {
            name,
            declared: Some(id.clone()),
            category: kind.server(),
            shares: shared.remove(id).unwrap_or_default(),
            placed: InstanceRequest { kind, stated: Some(instance) },
            memory: instance.memory,
            cpus: instance.cpus,
            volume: instance.volume.clone(),
            settings: instance.settings.clone(),
        }
    });
    let requested = alone.chain(named).collect_vec();
    let occupied = requested.iter().map(|instance| &instance.name).collect::<BTreeSet<_>>();
    let retained = native.retained.iter().filter(|(name, _)| !occupied.contains(name));
    let retained = retained.map(|(name, &kind)| Instance::inferred(name.clone(), kind.server(), Vec::new(), InstanceRequest { kind, stated: None })).collect_vec();
    let instances = requested.into_iter().chain(retained).sorted_by(|left, right| (left.category, &left.declared).cmp(&(right.category, &right.declared)));
    (instances.collect(), conflicts)
}

pub(crate) fn local_instances(document: &Document, native: &NativeNames) -> (Vec<Instance>, Vec<Refusal>) {
    let requests = requested(View { document, environment: None }, native, |_, _| 1);
    let (selected, conflicts) = select_instances(requests, &document.local.instances, native);
    let placed = selected.into_iter().map(|instance| {
        let engine = instance.engine(&document.local.self_hosted, &instance.site(&Subject::Local));
        engine.and_then(|placed| {
            supported(&instance, Some(placed).filter(|chosen| chosen.is_runnable()), &Subject::Local).map(|()| Instance { placed, ..instance }.with_defaults(&document.local.postgres))
        })
    });
    let (instances, unplaced): (Vec<_>, Vec<_>) = placed.partition_result();
    (instances, conflicts.into_iter().chain(unplaced).collect())
}

pub(crate) fn instances<'scope>(
    document: &'scope Document,
    environment: &'scope Environment,
    native: &NativeNames,
    copies: impl Fn(&Name, &Name) -> usize,
) -> (Vec<Instance<InstancePlacement<Candidates>>>, Vec<Refusal>) {
    let root = Site::from(&environment.id);
    let (selected, conflicts) = select_instances(requested(View { document, environment: Some(environment) }, native, copies), &environment.instances, native);
    let hosting_overrides = |InstanceRequest { kind, stated }: InstanceRequest<'scope>| {
        let claims = environment.place.iter().filter_map(|row| {
            let claim = match &row.workload {
                Workload::Service(category) => category_rank(kind, *category).map(MatchPriority::Category),
                Workload::Declared(address) => stated.filter(|instance| Address::from(&instance.id) == *address).map(|_| MatchPriority::Named),
            };
            Some((claim?, row))
        });
        let row = claims.min_by_key(|(claim, _)| *claim).map(|(_, row)| row);
        let shared = || hosted_service(document, environment, kind.server()).filter(|_| row.is_none_or(|row| row.on.is_none()));
        (row, stated.and_then(|instance| instance.hosted.as_ref()).or_else(shared))
    };
    let replaced = environment.self_hosted.iter().enumerate().filter_map(|(index, member)| {
        let mut served = selected.iter().filter(|instance| engines(*member).any(|(category, _)| category == instance.category));
        let first = hosting_overrides(served.next()?.placed).1?;
        served.all(|instance| hosting_overrides(instance.placed).1.is_some()).then(|| root.key("selfHosted").index(index).refuse(format!("{first} serves in its place")))
    });
    let refused = conflicts.into_iter().chain(replaced).collect_vec();
    let placed = selected.into_iter().map(|instance| {
        let hosting = match hosting_overrides(instance.placed) {
            (_, Some(offering)) => Validated::Good(Hosting::Provider(offering.clone())),
            (row, None) => {
                let at = instance.site(&root.subject);
                let engine = Validated::from(instance.engine(&environment.self_hosted, &at));
                engine.map2(candidates(environment, &at.subject, row).into(), Hosting::run_by)
            }
        };
        let major = instance.placed.stated.and_then(|stated| stated.major);
        hosting.ok().and_then(|hosting| {
            let engine = match &hosting {
                Hosting::Machine { engine, .. } => Some(*engine),
                Hosting::Provider(_) | Hosting::Unserved(_) => None,
            };
            supported(&instance, engine, &root.subject).map_err(NEVec::new)?;
            Ok(Instance { placed: InstancePlacement { hosting, major }, ..instance }.with_defaults(&environment.postgres))
        })
    });
    let (instances, unplaced): (Vec<_>, Vec<_>) = placed.partition_result();
    (instances, refused.into_iter().chain(unplaced.into_iter().flatten()).collect())
}

fn supported<P>(instance: &Instance<P>, engine: Option<ServiceEngine>, within: &Subject) -> Result<(), Refusal> {
    let at = instance.site(within);
    match engine {
        Some(engine) => instance
            .settings
            .iter()
            .find(|(name, value)| !engine.accepts(name, value))
            .map_or(Ok(()), |(name, value)| Err(at.keys(&["settings", name]).refuse(format!("{engine} does not take `{name}` with value `{value}` in this deployment")))),
        None => {
            let options = instance.memory.is_some() || instance.cpus.is_some() || instance.volume.is_some() || !instance.settings.is_empty();
            (!options).then_some(()).ok_or_else(|| at.refuse("memory, CPU, volume and startup settings require a self-hosted server"))
        }
    }
}
