use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject, grouped, repeated};
use zirbana::hosting::{Replicas, SelfHostedService, ServiceKind, Workload};
use zirbana::project::Document;
use zirbana::reference::{Address, Kind};

use super::names::{derived, site};
use super::requests::{RequestedShare, connection_copies, owned, requested};
use super::{Hosting, Instance, InstancePlacement, NativeNames, ServicePlacement, Share, hosted_service};
use crate::catalog::{ServiceEngine, engines, interface, major, requirements};
use crate::placement::{Candidates, candidates};

// --- [TYPES] ---------------------------------------------------------------------------

struct Group<'definition> {
    kind: ServiceKind,
    engine: ServiceEngine,
    declaration: Option<&'definition zirbana::hosting::Instance>,
    shares: Vec<Share>,
}

impl Group<'_> {
    fn self_hosted(&self, at: &Site) -> Validated<ServiceEngine, Refusal> {
        let Self { kind, engine, declaration, .. } = self;
        let pinned = major(*engine);
        let stated = declaration.and_then(|instance| instance.major).filter(|stated| *stated != pinned);
        let version = stated.map(|stated| at.key("major").refuse(format!("{engine} {stated} is unavailable. The catalog uses {pinned}")));
        let unsupported = requirements(kind.server(), *engine).is_none().then(|| at.clone().refuse(format!("self-hosted {engine} is unavailable")));
        [version, unsupported].into_iter().flatten().map(Err).collect::<Validated<(), _>>().map(|()| *engine)
    }

    fn into_instance<P>(self, within: &Site, native: &NativeNames, place: impl FnOnce(&Self, &Site) -> Validated<P, Refusal>) -> Result<Instance<P>, NEVec<Refusal>> {
        let (at, category) = (site(self.declaration.map(|instance| &instance.id), &self.shares, &within.subject), self.kind.server());
        let declared = self.declaration.map(|instance| instance.id.clone());
        let held = declared.iter().map(Address::from).chain(self.shares.iter().map(|share| share.owner.clone())).find_map(|owner| native.instances.get(&owner)).cloned();
        let stated = held.or_else(|| declared.as_ref().map(|id| id.name().clone()));
        let name = stated.map_or_else(|| derived(category, self.shares.first().map(|share| &share.owner)), Ok).map_err(|invalid| at.clone().refuse(invalid.to_string()));
        let placed = place(&self, &at);
        Validated::from(name).map2(placed, |name, placed| Instance { name, declared, category, shares: self.shares, placed }).ok()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn duplicate_self_hosted_services(within: &Site, members: &[SelfHostedService]) -> Vec<Refusal> {
    let list = within.key("selfHosted");
    let kinds = members.iter().enumerate().flat_map(|(index, &engine)| engines(engine).map(move |(kind, _)| (kind, index)));
    repeated(kinds.map(|(kind, index)| (kind, list.index(index))), |kind| format!("more than one engine serves {kind}"))
}

fn grouped_shares<'definition>(
    requested: Vec<RequestedShare<'_>>,
    members: &[SelfHostedService],
    declared: &'definition [zirbana::hosting::Instance],
    within: &Site,
) -> (Vec<Group<'definition>>, Vec<Refusal>) {
    let at = |index| within.key("instances").index(index).key("serves");
    let declarations = declared.iter().enumerate().map(|(index, instance)| (index, ServiceKind::from(instance.service), instance));
    let defaults = grouped::<_, _, Vec<_>>(declarations.clone().filter(|(.., instance)| instance.serves.is_none()).map(|(index, kind, _)| (kind, [index])));
    let duplicates = defaults.iter().flat_map(|(kind, indices)| indices.iter().skip(1).map(move |&index| at(index).refuse(format!("another {kind} instance has no `serves` list"))));
    let queues = requested.iter().filter_map(RequestedShare::standalone_queue).collect::<BTreeSet<_>>();
    let misplaced = declarations.clone().filter_map(|(index, kind, instance)| {
        let reason = instance.serves.iter().flatten().filter(|serve| serve.kind() == Kind::Queue).find_map(|queue| match kind {
            ServiceKind::RelationalDatabase => (!queues.contains(queue)).then(|| format!("choose the receiving app to place `{queue}` with its database")),
            _ => Some(format!("`{queue}` needs a PostgreSQL instance")),
        });
        Some(at(index).refuse(reason?))
    });
    let claims = grouped::<_, _, Vec<_>>(declarations.clone().flat_map(|(index, kind, instance)| instance.serves.iter().flatten().map(move |serve| ((kind, serve.clone()), [index]))));
    let refused = duplicates.chain(misplaced).collect_vec();
    let assignments = requested.into_iter().map(|request| {
        let (kind, server) = (request.kind, request.kind.server());
        let claimed = |category, consumer| claims.get(&(category, consumer)).into_iter().flatten().copied();
        let serving = |category| request.consumers.iter().flat_map(move |app| claimed(category, Address::from(*app))).collect_vec();
        let consumers = [kind, server].into_iter().map(serving).find(|indices| !indices.is_empty()).unwrap_or_default();
        let queue = request.standalone_queue().into_iter().flat_map(|name| claimed(ServiceKind::RelationalDatabase, name.clone()));
        let stated = consumers
            .into_iter()
            .chain(queue)
            .unique()
            .sorted_unstable()
            .at_most_one()
            .map_err(|choices| Refusal { related: choices.map(at).collect(), ..Site::from(request.share.owner.clone()).refuse("more than one instance serves it") })?;
        let default = || [kind, server].iter().find_map(|category| defaults.get(category)?.first().copied());
        Ok((stated.or_else(default), request))
    });
    let (assigned, conflicts): (Vec<_>, Vec<_>) = assignments.partition_result();
    let (assigned, derived): (Vec<_>, Vec<_>) = assigned.into_iter().partition_map(|(index, RequestedShare { kind, share, .. })| match index {
        Some(index) => Either::Left((index, [share])),
        None => Either::Right((kind, None, vec![share])),
    });
    let mut assigned = grouped::<_, _, Vec<_>>(assigned);
    let explicit = declarations.map(|(index, kind, instance)| (kind, Some(instance), assigned.remove(&index).unwrap_or_default()));
    let groups = derived.into_iter().chain(explicit).filter_map(|(kind, declaration, shares)| {
        let selected = members.iter().copied().flat_map(engines).find(|(category, _)| *category == kind.server()).map(|(_, engine)| engine);
        let engine = selected.or_else(|| interface(kind.server()).engine)?;
        Some(Group { kind, engine, declaration, shares })
    });
    let groups = groups.sorted_by_key(|group| (group.kind.server(), group.engine, group.declaration.map(|instance| &instance.id))).collect();
    (groups, refused.into_iter().chain(conflicts).collect())
}

pub(crate) fn local_instances(document: &Document, native: &NativeNames) -> (Vec<Instance>, Vec<Refusal>) {
    let root = Site::from(Subject::Local);
    let (requests, unshared) = requested(&document.apps, &root.subject, native, &BTreeMap::new(), |app: &App| connection_copies(app.processes().map(|(_, process)| (&process.run, 1))));
    let (groups, unassigned) = grouped_shares(requests, &document.local.self_hosted, &document.local.instances, &root);
    let (instances, unplaced): (Vec<_>, Vec<_>) = groups.into_iter().map(|group| group.into_instance(&root, native, Group::self_hosted)).partition_result();
    (instances, unshared.into_iter().chain(unassigned).chain(unplaced.into_iter().flatten()).collect())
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
    let (groups, unassigned) = grouped_shares(requests, &environment.self_hosted, &environment.instances, &root);
    let rows = environment.place.iter().enumerate().map(|(index, row)| (root.key("place").index(index), row)).collect_vec();
    let placing = |group: &Group<'_>| {
        let matching = |kind| rows.iter().filter(move |(_, row)| matches!(row.workload, Workload::Service(part) if ServiceKind::from(part) == kind)).collect_vec();
        let named = group.declaration.into_iter().flat_map(|instance| rows.iter().filter(move |(_, row)| row.workload == Workload::from(&instance.id)));
        let general = group.declaration.is_none_or(|instance| instance.serves.is_none()).then(|| [group.kind, group.kind.server()].map(matching).into_iter().find(|matched| !matched.is_empty()));
        named.chain(general.flatten().into_iter().flatten()).collect_vec()
    };
    let hosted = |group: &Group<'scope>| {
        let unplaced = placing(group).first().is_none_or(|(_, row)| row.on.is_none());
        group.declaration.and_then(|instance| instance.hosted.as_ref()).or_else(|| hosted_service(document, environment, group.kind.server()).filter(|_| unplaced))
    };
    let used = groups.iter().filter(|group| hosted(group).is_none()).map(|group| (group.kind.server(), group.engine)).collect::<BTreeSet<_>>();
    let (instances, unplaced): (Vec<_>, Vec<_>) = groups
        .into_iter()
        .map(|group| {
            group.into_instance(&root, native, |group, at| {
                let row = match placing(group).as_slice() {
                    [] => None,
                    [row] => Some(*row),
                    [(first, _), rest @ ..] => {
                        let related = rest.iter().map(|(site, _)| site.clone()).collect();
                        return Validated::fail(Refusal { related, ..first.clone().refuse(format!("{} is placed more than once", at.subject)) });
                    }
                };
                let hosting = match hosted(group) {
                    Some(offering) => {
                        let copied = row.filter(|(_, row)| row.replicas != Replicas::default());
                        Validated::from(copied.map_or(Ok(Hosting::Provider(offering.clone())), |(site, _)| Err(site.key("replicas").refuse("a hosted service keeps its own copies"))))
                    }
                    None => group.self_hosted(at).map2(Validated::from(candidates(environment, &at.subject, row.map(|(site, row)| (site, *row)), 1)), |engine, on| Hosting::Machine { engine, on }),
                };
                hosting.map(|hosting| InstancePlacement { hosting, major: group.declaration.and_then(|instance| instance.major) })
            })
        })
        .partition_result();
    let list = root.key("selfHosted");
    let replaced = environment.self_hosted.iter().enumerate().filter(|(_, engine)| !engines(**engine).any(|engine| used.contains(&engine))).filter_map(|(index, engine)| {
        let serving = |kind| instances.iter().filter(|instance| instance.category == kind).find_map(|instance| instance.placed.provider()).or_else(|| hosted_service(document, environment, kind));
        let offering = engines(*engine).find_map(|(kind, _)| serving(kind))?;
        Some(list.index(index).refuse(format!("{offering} serves in its place")))
    });
    let refusals = unshared.into_iter().chain(unassigned).chain(unplaced.into_iter().flatten()).chain(replaced).collect();
    (instances, refusals)
}
