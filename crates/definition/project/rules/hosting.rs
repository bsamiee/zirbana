use itertools::Itertools;
use zirbana_rollouts::autoscaling::{Policy, Target};

use crate::app::{App, process::Process};
use crate::container::Container;
use crate::daemon::Daemon;
use crate::environment::Environment;
use crate::errors::{Refusal, Site, repeated};
use crate::hosting::{ComputeTargets, HostedService, Instance, Place, Replicas, ResourceKind, ServiceHost, ServiceKind};
use crate::machine::MachineReference;
use crate::names::Name;
use crate::quantities::Duration;
use crate::reference::{Address, ProcessReference, Segment};
use crate::resource::{connection::Capability, postgres};
use crate::values::View;
use crate::volume::Volume;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(view: &View<'_>) -> Vec<Refusal> {
    let (site, Environment { hosted, place, postgres, .. }) = (view.site(), view.environment);
    let instances = view.rows::<Instance>();
    let serving = instances.clone().flat_map(|(at, instance)| instance.serves.iter().flatten().map(move |serve| ((instance.service, serve), at.key("serves"))));
    let served = repeated(serving, |(service, serve)| format!("`{serve}` already has a `{service}` instance"));
    let general = instances.filter(|(_, instance)| instance.serves.is_none()).map(|(at, instance)| (instance.service, at));
    let general = repeated(general, |service| format!("another `{service}` instance already takes what no `serves` names"));
    let places = site.rows("place", place);
    let twice = repeated(places.clone().map(|(at, place)| (&place.workload, at)), |workload| format!("another rule already places {workload}"));
    let placed = places.flat_map(|(at, place)| place.check(&at, view));
    check_offerings(&site, hosted).into_iter().chain(served).chain(general).chain(placed).chain(twice).chain(postgres::check_settings(site.key("postgres"), postgres)).collect()
}

pub(super) fn check_offerings(site: &Site, hosted: &[HostedService]) -> Vec<Refusal> {
    let offerings = site.rows("hosted", hosted);
    let supplied = repeated(offerings.clone().map(|(at, offering)| (offering.terms().serves, at)), |service| format!("another hosted service already supplies `{service}`"));
    offerings.flat_map(|(at, offering)| offering.check(&at)).chain(supplied).collect()
}

// --- [INSTANCES]

impl Instance {
    pub(crate) fn check(&self, at: &Site, view: &View<'_>) -> Vec<Refusal> {
        let Self { id, service, serves, hosted, volume, standbys, settings, .. } = self;
        let server = ServiceKind::from(*service).server();
        let is_postgres = server == ServiceKind::Resource(ResourceKind::Postgres);
        let host = view.service_host((*service).into(), Some(self));
        let supplied = hosted.as_ref().map(|offering| (offering, offering.terms().serves)).filter(|(_, serves)| *serves != server);
        let refused = at.faults([
            (&["hosted"], hosted.as_ref().filter(|_| view.environment.is_local()).map(|_| format!("`{id}` runs on this computer. Omit `hosted`, or declare the instance in an environment"))),
            (&["hosted"], supplied.map(|(offering, serves)| format!("{offering} supplies `{serves}`, and `{id}` serves `{service}`"))),
            (&["standbys"], standbys.filter(|_| !is_postgres).map(|_| format!("PostgreSQL alone has standbys, and `{id}` serves `{service}`"))),
            (&["standbys"], standbys.and(volume.as_ref()).map(|volume| format!("each server keeps its data on a machine of its own, and `{volume}` stands on one. Leave out `standbys`, or `volume`"))),
            (
                &["standbys"],
                standbys
                    .and(host.try_as_provider())
                    .filter(|_| hosted.is_none() || !view.environment.is_local())
                    .map(|offering| format!("{offering} runs `{id}`, and standbys need machines. Leave out `standbys`, or run the instance on machines")),
            ),
        ]);
        let few = standbys.and_then(|standbys| match host {
            ServiceHost::Machines(Some(Place { workload, on: Some(ComputeTargets::Machines(machines)), .. }))
                if machines.len() < standbys.servers() && machines.iter().all(|target| matches!(target, MachineReference::Machine(_))) =>
            {
                let (rule, _) = view.site().rows("place", &view.environment.place).find(|(_, place)| place.workload == *workload)?;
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
                    let requests = view.apps().flat_map(|app| app.queues().filter(|(.., queue)| queue == serve).map(move |(key, capabilities, _)| (app, key, capabilities))).collect_vec();
                    let received = requests.iter().filter(|(.., capabilities)| capabilities.contains(&Capability::Receiver)).find_map(|(app, key, _)| app.address(app.publishing_database(key)?));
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
    fn check(&self, at: &Site, view: &View<'_>) -> Vec<Refusal> {
        let Self { workload, on, replicas, memory, cpus, gpus, service } = self;
        let (machines, cluster) = (on.as_ref().and_then(ComputeTargets::try_as_machines_ref), on.as_ref().and_then(ComputeTargets::try_as_cluster_ref));
        let placed = self.placed(view);
        let process = placed.as_ref().ok().and_then(|placed| placed.as_ref().ok());
        let unheld = |is_stated: bool| placed.as_ref().ok()?.as_ref().err().filter(|_| is_stated).cloned();
        let is_copied = *replicas != Replicas::default();
        let ended = process.filter(|(.., process)| is_copied && process.run.is_task()).map(|_| format!("{workload} runs to its end, and a process takes `replicas` only while it runs continuously"));
        let unpodded = service.as_ref().filter(|_| process.is_some() && cluster.is_none()).map(|service| format!("`{service}` leads to pods, and this rule places no process in a cluster"));
        let pool = machines.into_iter().flatten().find(|reference| matches!(reference, MachineReference::Pool(_)));
        let pooled = pool.map(|pool| format!("`each` would keep every member of `{pool}`. State a number of copies, or a range"));
        let every = cluster.map(|cluster| format!("`{cluster}` places copies by itself. State their number")).or(pooled);
        let offering = on.as_ref().and_then(|_| view.find::<Instance>(workload.declared()?)?.hosted.as_ref());
        let faults = at.faults([
            (&["workload"], placed.as_ref().err().cloned()),
            (&["replicas"], unheld(is_copied).or(ended)),
            (&["replicas"], every.filter(|_| *replicas == Replicas::Each)),
            (&["memory"], unheld(memory.is_some())),
            (&["cpus"], unheld(cpus.is_some())),
            (&["gpus"], unheld(gpus.is_some())),
            (&["service"], unheld(service.is_some()).or(unpodded)),
            (&["on"], offering.map(|held| format!("{held} runs {workload}, so no machine does. Leave out `on`, or `hosted` of the instance"))),
            (&["on"], cluster.filter(|_| placed.is_ok() && !workload.is_portable()).map(|cluster| format!("`{cluster}` runs processes and holds their volumes, and {workload} needs a machine"))),
        ]);
        let absent = machines.into_iter().flatten().filter_map(|reference| view.lacks(reference)).chain(cluster.and_then(|cluster| view.usable(cluster).err()));
        let absent = absent.map(|reason| at.key("on").refuse(format!("{workload} cannot run there: {reason}")));
        let scaled = match (process, replicas) {
            (Some((app, reference, process)), Replicas::Autoscale(policy)) if !process.run.is_task() =>
                check_autoscale(policy, &at.keys(&["replicas", "autoscale"]), view, app, &view.environment.sized(reference, process), &reference.into()),
            _ => Vec::new(),
        };
        faults.chain(absent).chain(scaled).collect()
    }

    fn placed<'document>(&self, view: &View<'document>) -> Result<Result<(&'document App, ProcessReference, &'document Process), String>, String> {
        let other = Err(format!("{} is no process of an app, which alone has copies, a size and a service in a rule. A PostgreSQL instance has `standbys`", self.workload));
        let Some(address) = self.workload.declared() else { return Ok(other) };
        let of = |app: &'document App, name: &Name| Ok(Ok((app, ProcessReference { app: app.id.clone(), process: name.clone() }, app.declared(name)?)));
        match address.segments() {
            [Segment::App(app), Segment::Process(process)] => of(view.app(app)?, process),
            [Segment::App(app)] => {
                let app = view.app(app)?;
                match app.processes().exactly_one() {
                    Err(several) => {
                        let names = several.map(|(name, _)| format!("`{name}`")).join(" and ");
                        Ok(Err(format!("holds for one process, and `{address}` has {names}. State it in the rule of one")))
                    }
                    Ok((only, _)) => {
                        let own = address.child(Segment::Process(only.clone()));
                        let is_ruled = view.environment.place.iter().any(|rule| rule.workload.declared() == Some(&own));
                        if is_ruled { Ok(Err(format!("`{own}` has a rule of its own. State it there"))) } else { of(app, only) }
                    }
                }
            }
            [Segment::Volume(name)] => view.usable::<Volume>(name).map(|_| other),
            [Segment::Container(name)] => view.usable::<Container>(name).map(|_| other),
            [Segment::Daemon(name)] => view.usable::<Daemon>(name).map(|_| other),
            [Segment::Instance(name)] => view.usable::<Instance>(name).map(|_| other),
            _ => Err(format!("`{address}` is no app, process, container, daemon, volume or instance")),
        }
    }
}

fn check_autoscale(policy: &Policy<Duration>, at: &Site, view: &View<'_>, app: &App, process: &Process, workload: &Address) -> Vec<Refusal> {
    let is_routed = || view.routes().any(|routed| routed.route.target.declared() == Some(workload));
    let unmeasured = at.rows("targets", policy.targets()).filter_map(|(at, target)| {
        let reason = match target {
            Target::Cpu(_) => process.cpus.is_none().then(|| format!("`{workload}` has no limit on CPUs to measure its use by. State `cpus`")),
            Target::Memory(_) => process.memory.is_none().then(|| format!("`{workload}` has no limit on memory to measure its use by. State `memory`")),
            Target::Requests(_) => (!is_routed()).then(|| format!("no route leads to `{workload}`, so nothing counts its requests")),
            Target::QueueAge(_) => app.queues().all(|(_, capabilities, _)| !capabilities.contains(&Capability::Receiver)).then(|| format!("`{}` receives no queue whose jobs could wait", app.id)),
        };
        Some(at.refuse(reason?))
    });
    unmeasured.collect()
}
