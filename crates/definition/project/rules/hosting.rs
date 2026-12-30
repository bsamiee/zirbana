use itertools::Itertools;
use zirbana_rollouts::autoscaling::{Policy, Target};

use crate::app::{App, process::Process};
use crate::errors::{InvalidValue, Refusal, Site, grouped, listed, repeated};
use crate::hosting::{ComputeTargets, HostedService, Instance, Place, Replicas, ResourceKind, ServiceHost, Workload};
use crate::machine::MachineReference;
use crate::quantities::Duration;
use crate::reference::{Address, Id, Kind, ProcessReference, Segment};
use crate::resource::queue::Role;
use crate::rules::Scope;

// --- [TYPES] ---------------------------------------------------------------------------

enum Placed<'document> {
    Process(ProcessReference, Option<&'document Process>),
    Processes(Option<String>),
    Volume,
    Other,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INSTANCES]

pub(super) fn check_hosted(root: &Site, hosted: &[HostedService]) -> Vec<Refusal> {
    let rows = root.rows("hosted", hosted);
    let twice = repeated(rows.clone().map(|(at, offering)| (offering.terms().serves, at)), |service| format!("another hosted service already supplies `{service}`"));
    twice.into_iter().chain(rows.flat_map(|(at, offering)| offering.check(&at))).collect()
}

pub(super) fn check_instances<'app>(root: &Site, instances: &[Instance], apps: impl IntoIterator<Item = &'app App>, absent: impl Fn(&Id<{ Kind::App }>) -> Option<String>) -> Vec<Refusal> {
    let queues = apps.into_iter().flat_map(|app| {
        app.queues().map(move |(key, role, queue)| {
            let database = app.publishing_database(key).filter(|_| role == Role::Receiver);
            (queue, database.and_then(|database| app.address(database)))
        })
    });
    let databases = grouped::<_, _, Vec<_>>(queues);
    let rows = root.rows("instances", instances);
    let serving = rows.clone().flat_map(|(at, instance)| at.rows("serves", instance.serves.iter().flatten()).map(move |(at, serve)| (at, instance, serve)));
    let unserved = serving.clone().filter_map(|(at, Instance { id, service, .. }, serve)| {
        let reason = match serve.segments() {
            [Segment::App(_)] => {
                let refused = Id::<{ Kind::App }>::try_from(serve).map_or_else(|invalid| Some(invalid.to_string()), |app| absent(&app));
                refused.map(|reason| format!("{reason}, so `{id}` cannot serve it"))
            }
            [Segment::Queue(_)] if *service != ResourceKind::Postgres => Some(format!("PostgreSQL stores `{serve}`, and `{id}` serves `{service}`")),
            [Segment::Queue(_)] => match databases.get(serve).map(Vec::as_slice) {
                None => Some(format!("no app of {} requests `{serve}`, so `{id}` cannot serve it", root.subject)),
                Some([]) => None,
                Some([database, ..]) => Some(format!("`{serve}` is kept in `{database}` and goes where that app is served. Leave it out of `{id}`")),
            },
            _ => Some(format!("`{id}` can serve apps and named queues, and `{serve}` is neither")),
        };
        Some(at.refuse(reason?))
    });
    let twice = repeated(serving.map(|(at, instance, serve)| ((instance.service, serve), at)), |(service, serve)| format!("`{serve}` already has a `{service}` instance"));
    let general = rows.clone().filter(|(_, instance)| instance.serves.is_none()).map(|(at, instance)| (instance.service, at));
    let general = repeated(general, |service| format!("another `{service}` instance already takes what no `serves` names"));
    rows.flat_map(|(at, instance)| instance.check(&at)).chain(unserved).chain(twice).chain(general).collect()
}

// --- [PLACEMENT]

pub(super) fn check(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { document, environment, site: root, .. } = scope;
    let places = root.rows("place", &environment.place);
    let twice = repeated(places.clone().map(|(at, place)| (&place.workload, at)), |workload| format!("another rule already places {workload}"));
    let unhosted = root.rows("instances", &environment.instances).filter_map(|(at, instance @ Instance { id, service, .. })| {
        let servers = instance.standbys?.servers();
        let at = at.key("standbys");
        match document.service_host(environment, (*service).into(), Some(instance)) {
            ServiceHost::Provider(offering) => Some(at.refuse(format!("{offering} runs `{id}`, and standbys need machines. Leave out `standbys`, or run the instance on machines"))),
            ServiceHost::Machines(Some(rule @ Place { on: Some(ComputeTargets::Machines(machines)), .. }))
                if machines.len() < servers && machines.iter().all(|target| matches!(target, MachineReference::Machine(_))) =>
            {
                let (placed, _) = places.clone().find(|(_, place)| *place == rule)?;
                Some(placed.key("on").refuse(format!("`{id}` takes {servers} machines with its standbys, and this rule names {}", machines.len())).beside(at))
            }
            ServiceHost::Machines(_) => None,
        }
    });
    unhosted.chain(places.clone().flat_map(|(at, place)| check_place(scope, &at, place))).chain(twice).collect()
}

fn check_place(scope: &Scope<'_>, at: &Site, Place { workload, on, replicas, memory, cpus, gpus, service }: &Place) -> Vec<Refusal> {
    let placed = find_placed(scope, workload);
    let copies = (*replicas != Replicas::default()).then_some("replicas");
    let sizes = [memory.map(|_| "memory"), cpus.map(|_| "cpus"), gpus.map(|_| "gpus")].into_iter().flatten();
    let uncopied = |field| (field, format!("{workload} takes no `replicas`. A continuous process does, and a PostgreSQL instance has `standbys`"));
    let unsizable = |field| (field, format!("a rule sizes the process of an app alone, and {workload} is none"));
    let unfit_fields = match &placed {
        Ok(Placed::Process(_, Some(process))) if process.run.is_task() => copies.map(uncopied).into_iter().collect(),
        Ok(Placed::Processes(Some(reason))) => copies.into_iter().chain(sizes).chain(service.as_ref().map(|_| "service")).map(|field| (field, reason.clone())).collect(),
        Ok(Placed::Volume | Placed::Other) => copies.map(uncopied).into_iter().chain(sizes.map(unsizable)).collect(),
        Ok(Placed::Process(..) | Placed::Processes(None)) | Err(_) => Vec::new(),
    };
    let offering = on.as_ref().and_then(|_| scope.environment.instances.iter().find(|instance| Workload::from(&instance.id) == *workload)?.hosted.as_ref());
    let supplied = offering.map(|held| ("on", format!("{held} runs {workload}, so no machine does. Leave out `on`, or `hosted` of the instance")));
    let unfit = match on {
        Some(ComputeTargets::Cluster(cluster)) if matches!(placed, Ok(Placed::Other)) => Some(("on", format!("`{cluster}` runs processes and holds their volumes, and {workload} needs a machine"))),
        Some(ComputeTargets::Cluster(cluster)) if *replicas == Replicas::Each => Some(("replicas", format!("`{cluster}` places copies by itself. State their number"))),
        Some(ComputeTargets::Machines(machines)) if *replicas == Replicas::Each => machines
            .iter()
            .find(|reference| matches!(reference, MachineReference::Pool(_)))
            .map(|pool| ("replicas", format!("`each` would keep every member of `{pool}`. State a number of copies, or a range"))),
        Some(ComputeTargets::Cluster(_) | ComputeTargets::Machines(_)) | None => None,
    };
    let is_outside = match &placed {
        Ok(Placed::Process(..)) => !matches!(on, Some(ComputeTargets::Cluster(_))),
        Ok(Placed::Volume | Placed::Other) => true,
        Ok(Placed::Processes(_)) | Err(_) => false,
    };
    let outside = service.as_ref().filter(|_| is_outside).map(|service| ("service", format!("`{service}` leads to pods, and this rule places no process in a cluster")));
    let unlocated = on.iter().flat_map(ComputeTargets::addresses).filter_map(|target| Some(("on", format!("{}, so {workload} cannot run there", scope.absent(target)?))));
    let scaled = match (replicas, &placed) {
        (Replicas::Autoscale(autoscale), Ok(Placed::Process(reference, process))) if process.is_none_or(|process| !process.run.is_task()) =>
            check_autoscale(autoscale, scope, &at.keys(&["replicas", "autoscale"]), reference),
        (Replicas::Autoscale(_) | Replicas::Each | Replicas::Count(_), _) => Vec::new(),
    };
    let refused = placed.err().map(|reason| ("workload", reason)).into_iter().chain(unfit_fields).chain(supplied).chain(unfit).chain(outside).chain(unlocated);
    let refused = refused.map(|(field, reason)| at.key(field).refuse(reason));
    refused.chain(scaled).chain(listed(&at.key("on"), on.iter().flat_map(ComputeTargets::addresses))).collect()
}

fn find_placed<'document>(scope: &Scope<'document>, workload: &Workload) -> Result<Placed<'document>, String> {
    let Some(address) = workload.declared() else { return Ok(Placed::Other) };
    let unread = |invalid: InvalidValue| invalid.to_string();
    match address.segments() {
        [Segment::App(_), Segment::Process(_)] => {
            let reference = ProcessReference::try_from(address).map_err(unread)?;
            scope.process(&reference).map(|process| Placed::Process(reference, process))
        }
        [Segment::App(_)] => {
            let Some(app) = scope.app(&Id::try_from(address).map_err(unread)?)? else { return Ok(Placed::Processes(None)) };
            Ok(match app.processes().exactly_one() {
                Ok((name, process)) => {
                    let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
                    let is_ruled = scope.environment.place.iter().any(|rule| rule.workload == Workload::from(&reference));
                    let elsewhere = is_ruled.then(|| format!("`{reference}` has a rule of its own. State it there"));
                    elsewhere.map_or(Placed::Process(reference, Some(process)), |reason| Placed::Processes(Some(reason)))
                }
                Err(several) =>
                    Placed::Processes(Some(format!("holds for one process, and `{address}` has {}. State it in the rule of one", several.map(|(name, _)| format!("`{name}`")).join(" and ")))),
            })
        }
        [Segment::Volume(_)] => scope.absent(address.clone()).map_or(Ok(Placed::Volume), Err),
        [Segment::Container(_) | Segment::Daemon(_) | Segment::Instance(_)] => scope.absent(address.clone()).map_or(Ok(Placed::Other), Err),
        _ => Err(format!("`{address}` is no app, process, container, daemon, volume or instance")),
    }
}

fn check_autoscale(policy: &Policy<Duration>, scope: &Scope<'_>, at: &Site, reference: &ProcessReference) -> Vec<Refusal> {
    let workload = Address::from(reference);
    let app = scope.running.iter().find(|app| app.id == reference.app);
    let declared = app.and_then(|app| Some((app, scope.environment.sized(reference, app.process(&reference.process)?))));
    let unmeasured = at.rows("targets", policy.targets()).filter_map(|(at, target)| {
        let (app, process) = declared.as_ref()?;
        let reason = match target {
            Target::Cpu(_) => process.cpus.is_none().then(|| format!("`{workload}` has no limit on CPUs to measure its use by. State `cpus`")),
            Target::Memory(_) => process.memory.is_none().then(|| format!("`{workload}` has no limit on memory to measure its use by. State `memory`")),
            Target::Requests(_) =>
                scope.routes.iter().all(|(_, routed)| routed.route.target.declared() != Some(&workload)).then(|| format!("no route leads to `{workload}`, so nothing counts its requests")),
            Target::QueueAge(_) => app.queues().all(|(_, role, _)| role != Role::Receiver).then(|| format!("`{}` receives no queue whose jobs could wait", app.id)),
        };
        Some(at.refuse(reason?))
    });
    unmeasured.collect()
}
