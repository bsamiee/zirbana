use itertools::Itertools;
use zirbana_rollouts::autoscaling::{Policy, Target};

use crate::app::{App, process::Process};
use crate::container::Container;
use crate::daemon::Daemon;
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject, repeated};
use crate::hosting::{ComputeTargets, Instance, Place, Replicas, ResourceKind, ServiceHost, ServiceKind, Workload};
use crate::machine::MachineReference;
use crate::names::Name;
use crate::quantities::Duration;
use crate::reference::{Address, ProcessReference, Segment};
use crate::resource::{postgres, queue::Role};
use crate::values::View;
use crate::volume::Volume;

// --- [TYPES] ---------------------------------------------------------------------------

enum Placed<'document> {
    Process(&'document App, ProcessReference, &'document Process),
    Several(String),
    Volume,
    Other,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(view: View<'_>) -> Vec<Refusal> {
    let (site, hosted) = view.environment.map_or_else(|| (Site::from(Subject::Backend), &view.document.hosted), |environment| (view.site(), &environment.hosted));
    let offerings = site.rows("hosted", hosted);
    let supplied = repeated(offerings.clone().map(|(at, offering)| (offering.terms().serves, at)), |service| format!("another hosted service already supplies `{service}`"));
    let instances = view.rows::<Instance>();
    let serving = instances.clone().flat_map(|(at, instance)| instance.serves.iter().flatten().map(move |serve| ((instance.service, serve), at.key("serves"))));
    let served = repeated(serving, |(service, serve)| format!("`{serve}` already has a `{service}` instance"));
    let general = instances.filter(|(_, instance)| instance.serves.is_none()).map(|(at, instance)| (instance.service, at));
    let general = repeated(general, |service| format!("another `{service}` instance already takes what no `serves` names"));
    let placed = view.environment.map_or_default(|environment| check_places(view, environment));
    offerings.flat_map(|(at, offering)| offering.check(&at)).chain(supplied).chain(served).chain(general).chain(placed).collect()
}

fn check_places(view: View<'_>, environment: &Environment) -> Vec<Refusal> {
    let places = view.site().rows("place", &environment.place);
    let twice = repeated(places.clone().map(|(at, place)| (&place.workload, at)), |workload| format!("another rule already places {workload}"));
    places.flat_map(|(at, place)| place.check(&at, view, environment)).chain(twice).collect()
}

// --- [INSTANCES]

impl Instance {
    pub(crate) fn check(&self, at: &Site, view: View<'_>) -> Vec<Refusal> {
        let Self { id, service, serves, hosted, volume, standbys, settings, .. } = self;
        let server = ServiceKind::from(*service).server();
        let is_postgres = server == ServiceKind::Resource(ResourceKind::Postgres);
        let host = view.service_host((*service).into(), Some(self));
        let misplaced = match (view.environment, hosted) {
            (None, Some(_)) => Some(format!("`{id}` runs on this computer. Omit `hosted`, or declare the instance in an environment")),
            _ => None,
        };
        let supplied = hosted.as_ref().map(|offering| (offering, offering.terms().serves)).filter(|(_, serves)| *serves != server);
        let refused = at.faults([
            (&["hosted"], misplaced),
            (&["hosted"], supplied.map(|(offering, serves)| format!("{offering} supplies `{serves}`, and `{id}` serves `{service}`"))),
            (&["standbys"], standbys.filter(|_| !is_postgres).map(|_| format!("PostgreSQL alone has standbys, and `{id}` serves `{service}`"))),
            (&["standbys"], standbys.and(volume.as_ref()).map(|volume| format!("each server keeps its data on a machine of its own, and `{volume}` stands on one. Leave out `standbys`, or `volume`"))),
            (
                &["standbys"],
                standbys
                    .and(host.provider())
                    .filter(|_| hosted.is_none() || view.environment.is_some())
                    .map(|offering| format!("{offering} runs `{id}`, and standbys need machines. Leave out `standbys`, or run the instance on machines")),
            ),
        ]);
        let few = standbys.and_then(|standbys| match host {
            ServiceHost::Machines(Some(Place { workload, on: Some(ComputeTargets::Machines(machines)), .. }))
                if machines.len() < standbys.servers() && machines.iter().all(|target| matches!(target, MachineReference::Machine(_))) =>
            {
                let (rule, _) = view.site().rows("place", &view.environment?.place).find(|(_, place)| place.workload == *workload)?;
                let reason = format!("`{id}` takes {} machines with its standbys, and this rule names {}", standbys.servers(), machines.len());
                Some(rule.key("on").refuse(reason).beside(at.key("standbys")))
            }
            ServiceHost::Machines(_) | ServiceHost::Provider(_) => None,
        });
        let unserved = serves.iter().flatten().filter_map(|serve| {
            let reason = match serve.segments() {
                [Segment::App(name)] => format!("{}, so `{id}` cannot serve it", view.app(name).err()?),
                [Segment::Queue(_)] if *service != ResourceKind::Postgres => format!("PostgreSQL stores `{serve}`, and `{id}` serves `{service}`"),
                [Segment::Queue(_)] => {
                    let requests = view.apps().flat_map(|app| app.queues().filter(|(.., queue)| queue == serve).map(move |(key, role, _)| (app, key, role))).collect_vec();
                    let received = requests.iter().filter(|(.., role)| *role == Role::Receiver).find_map(|(app, key, _)| app.address(app.publishing_database(key)?));
                    match received {
                        Some(database) => format!("`{serve}` is kept in `{database}` and goes where that app is served. Leave it out of `{id}`"),
                        None if requests.is_empty() => format!("no app of {} requests `{serve}`, so `{id}` cannot serve it", view.site().subject),
                        None => return None,
                    }
                }
                _ => format!("`{id}` can serve apps and named queues, and `{serve}` is neither"),
            };
            Some(at.key("serves").refuse(reason))
        });
        let offering = hosted.iter().flat_map(|offering| offering.check(&at.key("hosted")));
        let replication = standbys.iter().flat_map(|standbys| standbys.check(&at.key("standbys")));
        let configured = is_postgres.then_some(settings).into_iter().flat_map(|settings| postgres::check_settings(at.key("settings"), settings));
        refused.chain(few).chain(unserved).chain(offering).chain(replication).chain(configured).collect()
    }
}

// --- [PLACEMENT]

impl Place {
    fn check(&self, at: &Site, view: View<'_>, environment: &Environment) -> Vec<Refusal> {
        let Self { workload, on, replicas, memory, cpus, gpus, service } = self;
        let cluster = if let Some(ComputeTargets::Cluster(cluster)) = on { Some(cluster) } else { None };
        let placed = self.placed(view, environment);
        let copies = (*replicas != Replicas::default()).then_some("replicas");
        let sizes = [memory.map(|_| "memory"), cpus.map(|_| "cpus"), gpus.map(|_| "gpus")].into_iter().flatten();
        let uncopied = |field| (field, format!("{workload} takes no `replicas`. A continuous process does, and a PostgreSQL instance has `standbys`"));
        let unsizable = |field| (field, format!("a rule sizes the process of an app alone, and {workload} is none"));
        let unpodded = |service| ("service", format!("`{service}` leads to pods, and this rule places no process in a cluster"));
        let (refused, scaled) = match &placed {
            Err(reason) => (vec![("workload", reason.clone())], Vec::new()),
            Ok(Placed::Several(reason)) => (copies.into_iter().chain(sizes).chain(service.as_ref().map(|_| "service")).map(|field| (field, reason.clone())).collect(), Vec::new()),
            Ok(Placed::Process(app, reference, process)) => {
                let copied = copies.filter(|_| process.run.is_task()).map(uncopied);
                let scaled = if let Replicas::Autoscale(policy) = replicas
                    && !process.run.is_task()
                {
                    check_autoscale(policy, &at.keys(&["replicas", "autoscale"]), view, app, &environment.sized(reference, process), &reference.into())
                } else {
                    Vec::new()
                };
                (copied.into_iter().chain(service.as_ref().filter(|_| cluster.is_none()).map(unpodded)).collect(), scaled)
            }
            Ok(Placed::Volume | Placed::Other) => (copies.map(uncopied).into_iter().chain(sizes.map(unsizable)).chain(service.as_ref().map(unpodded)).collect(), Vec::new()),
        };
        let offering = on.as_ref().and_then(|_| view.list::<Instance>().iter().find(|instance| Workload::from(&instance.id) == *workload)?.hosted.as_ref());
        let supplied = offering.map(|held| ("on", format!("{held} runs {workload}, so no machine does. Leave out `on`, or `hosted` of the instance")));
        let unfit = match on {
            Some(ComputeTargets::Cluster(cluster)) if matches!(placed, Ok(Placed::Other)) =>
                Some(("on", format!("`{cluster}` runs processes and holds their volumes, and {workload} needs a machine"))),
            Some(ComputeTargets::Cluster(cluster)) if *replicas == Replicas::Each => Some(("replicas", format!("`{cluster}` places copies by itself. State their number"))),
            Some(ComputeTargets::Machines(machines)) if *replicas == Replicas::Each => {
                let pool = machines.iter().find(|reference| matches!(reference, MachineReference::Pool(_)));
                pool.map(|pool| ("replicas", format!("`each` would keep every member of `{pool}`. State a number of copies, or a range")))
            }
            Some(ComputeTargets::Cluster(_) | ComputeTargets::Machines(_)) | None => None,
        };
        let machines = if let Some(ComputeTargets::Machines(machines)) = on { Some(machines) } else { None };
        let absent = machines.into_iter().flatten().filter_map(|reference| view.lacks(reference)).chain(cluster.and_then(|cluster| view.usable(cluster).err()));
        let absent = absent.map(|reason| ("on", format!("{reason}, so {workload} cannot run there")));
        let refused = refused.into_iter().chain(supplied).chain(unfit).chain(absent).map(|(field, reason)| at.key(field).refuse(reason));
        refused.chain(scaled).collect()
    }

    fn placed<'document>(&self, view: View<'document>, environment: &Environment) -> Result<Placed<'document>, String> {
        let Some(address) = self.workload.declared() else { return Ok(Placed::Other) };
        let of = |app: &'document App, name: &Name| Ok(Placed::Process(app, ProcessReference { app: app.id.clone(), process: name.clone() }, app.declared(name)?));
        match address.segments() {
            [Segment::App(app), Segment::Process(process)] => of(view.app(app)?, process),
            [Segment::App(app)] => {
                let app = view.app(app)?;
                match app.processes().exactly_one() {
                    Err(several) => {
                        let names = several.map(|(name, _)| format!("`{name}`")).join(" and ");
                        Ok(Placed::Several(format!("holds for one process, and `{address}` has {names}. State it in the rule of one")))
                    }
                    Ok((only, _)) => {
                        let own = address.child(Segment::Process(only.clone()));
                        let is_ruled = environment.place.iter().any(|rule| rule.workload.declared() == Some(&own));
                        if is_ruled { Ok(Placed::Several(format!("`{own}` has a rule of its own. State it there"))) } else { of(app, only) }
                    }
                }
            }
            [Segment::Volume(name)] => view.usable::<Volume>(name).map(|_| Placed::Volume),
            [Segment::Container(name)] => view.usable::<Container>(name).map(|_| Placed::Other),
            [Segment::Daemon(name)] => view.usable::<Daemon>(name).map(|_| Placed::Other),
            [Segment::Instance(name)] => view.usable::<Instance>(name).map(|_| Placed::Other),
            _ => Err(format!("`{address}` is no app, process, container, daemon, volume or instance")),
        }
    }
}

fn check_autoscale(policy: &Policy<Duration>, at: &Site, view: View<'_>, app: &App, process: &Process, workload: &Address) -> Vec<Refusal> {
    let is_routed = || view.addressed_routes().0.iter().any(|(_, routed)| routed.route.target.declared() == Some(workload));
    let unmeasured = at.rows("targets", policy.targets()).filter_map(|(at, target)| {
        let reason = match target {
            Target::Cpu(_) => process.cpus.is_none().then(|| format!("`{workload}` has no limit on CPUs to measure its use by. State `cpus`")),
            Target::Memory(_) => process.memory.is_none().then(|| format!("`{workload}` has no limit on memory to measure its use by. State `memory`")),
            Target::Requests(_) => (!is_routed()).then(|| format!("no route leads to `{workload}`, so nothing counts its requests")),
            Target::QueueAge(_) => app.queues().all(|(_, role, _)| role != Role::Receiver).then(|| format!("`{}` receives no queue whose jobs could wait", app.id)),
        };
        Some(at.refuse(reason?))
    });
    unmeasured.collect()
}
