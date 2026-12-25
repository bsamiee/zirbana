use itertools::{Either, Itertools};
use validated::Validated;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject, grouped};
use zirbana::hosting::{self, ResourceKind, SelfHostedService, ServiceKind, Workload};
use zirbana::project::Document;
use zirbana::reference::Address;

use super::names::derived;
use super::requests::{RequestedShare, connection_copies, requested};
use super::{Hosting, Instance, InstancePlacement, NativeNames, hosted_service};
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
    fn of(request: &RequestedShare, instance: &hosting::Instance) -> Option<Self> {
        let distance = distance(request.kind, instance.service)?;
        match &instance.serves {
            None => Some(Self::Category(distance)),
            Some(serves) if serves.contains(&request.address) => Some(Self::Named),
            Some(serves) => request.apps.iter().any(|app| serves.contains(app)).then_some(Self::App(distance)),
        }
    }
}

#[derive(Clone, Copy)]
struct Selected<'definition> {
    kind: ServiceKind,
    stated: Option<&'definition hosting::Instance>,
}

impl Instance<Selected<'_>> {
    fn engine(&self, members: &[SelfHostedService], at: &Site) -> Result<ServiceEngine, Refusal> {
        let category = self.category;
        let selected = members.iter().copied().flat_map(engines).find_map(|(served, engine)| (served == category).then_some(engine)).or_else(|| interface(category).engine);
        let engine = selected.filter(|&engine| requirements(category, engine).is_some()).ok_or_else(|| {
            let server = selected.map_or_else(|| category.to_string(), |engine| engine.to_string());
            at.clone().refuse(format!("self-hosted {server} is unavailable"))
        })?;
        let pinned = major(engine);
        let other = self.placed.stated.and_then(|instance| instance.major).filter(|stated| *stated != pinned);
        other.map_or(Ok(engine), |stated| Err(at.key("major").refuse(format!("{engine} {stated} is unavailable. The catalog uses {pinned}"))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn distance(category: ServiceKind, stated: ResourceKind) -> Option<usize> { [category, category.server()].into_iter().position(|served| served == ServiceKind::from(stated)) }

fn selected<'definition>(requests: Vec<RequestedShare>, declared: &'definition [hosting::Instance], native: &NativeNames) -> (Vec<Instance<Selected<'definition>>>, Vec<Refusal>) {
    let chosen = requests.into_iter().map(|request| {
        let claims = declared.iter().filter_map(|instance| Some((Claim::of(&request, instance)?, instance)));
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
        let name = native.instances.get(&share.owner).cloned().unwrap_or_else(|| derived(kind.server(), &share.owner));
        Instance { name, declared: None, category: kind.server(), shares: vec![share], placed: Selected { kind, stated: None } }
    });
    let named = declared.iter().map(|instance| {
        let (id, kind) = (&instance.id, ServiceKind::from(instance.service));
        let name = native.instances.get(&Address::from(id)).unwrap_or_else(|| id.name()).clone();
        Instance { name, declared: Some(id.clone()), category: kind.server(), shares: shared.remove(id).unwrap_or_default(), placed: Selected { kind, stated: Some(instance) } }
    });
    let instances = alone.chain(named).sorted_by(|left, right| (left.category, &left.declared).cmp(&(right.category, &right.declared)));
    (instances.collect(), conflicts)
}

pub(crate) fn local_instances(document: &Document, native: &NativeNames) -> (Vec<Instance>, Vec<Refusal>) {
    let requests = requested(&document.apps, native, &[], |app| connection_copies(app.processes().map(|(_, process)| (&process.run, 1))));
    let (selected, conflicts) = selected(requests, &document.local.instances, native);
    let placed = selected.into_iter().map(|instance| {
        let engine = instance.engine(&document.local.self_hosted, &instance.site(&Subject::Local));
        engine.map(|placed| Instance { placed, ..instance })
    });
    let (instances, unplaced): (Vec<_>, Vec<_>) = placed.partition_result();
    (instances, conflicts.into_iter().chain(unplaced).collect())
}

pub(crate) fn instances<'scope>(
    document: &'scope Document,
    environment: &'scope Environment,
    native: &NativeNames,
    apps: impl IntoIterator<Item = &'scope App>,
    weight: impl Fn(&App) -> usize,
) -> (Vec<Instance<InstancePlacement<Candidates>>>, Vec<Refusal>) {
    let root = Site::from(&environment.id);
    let (selected, conflicts) = selected(requested(apps, native, &environment.overrides, weight), &environment.instances, native);
    let supplied = |Selected { kind, stated }: Selected<'scope>| {
        let claims = environment.place.iter().filter_map(|row| {
            let claim = match &row.workload {
                Workload::Service(category) => distance(kind, *category).map(Claim::Category),
                Workload::Declared(address) => stated.filter(|instance| Address::from(&instance.id) == *address).map(|_| Claim::Named),
            };
            Some((claim?, row))
        });
        let row = claims.min_by_key(|(claim, _)| *claim).map(|(_, row)| row);
        let shared = || hosted_service(document, environment, kind.server()).filter(|_| row.is_none_or(|row| row.on.is_none()));
        (row, stated.and_then(|instance| instance.hosted.as_ref()).or_else(shared))
    };
    let replaced = environment.self_hosted.iter().enumerate().filter_map(|(index, member)| {
        let served = selected.iter().filter(|instance| engines(*member).any(|(category, _)| category == instance.category));
        let offerings = served.map(|instance| supplied(instance.placed).1).collect::<Option<Vec<_>>>()?;
        Some(root.key("selfHosted").index(index).refuse(format!("{} serves in its place", offerings.first()?)))
    });
    let refused = conflicts.into_iter().chain(replaced).collect_vec();
    let placed = selected.into_iter().map(|instance| {
        let hosting = match supplied(instance.placed) {
            (_, Some(offering)) => Validated::Good(Hosting::Provider(offering.clone())),
            (row, None) => {
                let at = instance.site(&root.subject);
                let engine = Validated::from(instance.engine(&environment.self_hosted, &at));
                engine.map2(candidates(environment, &at.subject, row).into(), |engine, on| Hosting::Machine { engine, on })
            }
        };
        let major = instance.placed.stated.and_then(|stated| stated.major);
        hosting.map(|hosting| Instance { placed: InstancePlacement { hosting, major }, ..instance }).ok()
    });
    let (instances, unplaced): (Vec<_>, Vec<_>) = placed.partition_result();
    (instances, refused.into_iter().chain(unplaced.into_iter().flatten()).collect())
}
