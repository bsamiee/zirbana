use core::{fmt, iter};

use proptest::array::uniform3;
use proptest::prelude::{Just, Strategy, any};
use proptest::sample::{Index, subsequence};
use proptest::{collection::vec, option};
use zirbana::{Document, environment::Environment};
use zirbana_declarations::{AppResourcesValue, Process, ProcessRun, ResourceKind, Unnamed};
use zirbana_declarations::{app, backend, bucket, cache, cloudflare, container, daemon, environment, ingress, instance, kv, machine};
use zirbana_declarations::{node, place, postgres, queue, receive, route, ssh, stream, subnet, vpc};
use zirbana_project_tests::document;

// --- [VALUES] --------------------------------------------------------------------------

const APPS: [&str; 4] = ["api", "blog", "desk", "shop"];

const FEATURES: [Feature; 3] = [Feature::Ingress, Feature::PinnedInstance, Feature::Programs];

const MACHINES: [&str; 3] = ["box", "far", "web"];

const REQUESTS: [(&str, fn(Option<&'static str>) -> AppResourcesValue); 8] = [
    ("audit", |_| postgres().into()),
    ("cache", |_| cache().into()),
    ("db", |_| postgres().into()),
    ("events", |database| database.map_or_else(stream, |key| stream().database(key)).into()),
    ("files", |_| bucket(Unnamed).into()),
    ("jobs", |database| database.map_or_else(|| queue(Unnamed), |key| queue(Unnamed).database(key)).into()),
    ("media", |_| bucket("media").into()),
    ("sessions", |_| kv().into()),
];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Backend {
    pub environment: Environment,
    pub document: Document,
}

impl fmt::Debug for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&serde_json::to_string(&self.document).map_err(|_| fmt::Error)?) }
}

#[derive(Debug, Clone, Copy)]
enum Feature {
    Ingress,
    PinnedInstance,
    Programs,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn backends() -> impl Strategy<Value = Backend> {
    let tasks = subsequence(vec![("migrate", ProcessRun::release()), ("work", ProcessRun::continuous())], 0..=2);
    let program = (subsequence(&REQUESTS[..], 0..=REQUESTS.len()), uniform3(any::<bool>()), tasks, any::<bool>(), 1_u16..=3);
    (vec(program, 1..=APPS.len()), option::of(any::<Index>())).prop_flat_map(|(programs, receiver)| {
        let receiver = receiver.map(|receiver| receiver.index(programs.len()));
        let apps = iter::zip(3000_u32.., APPS).zip(programs).enumerate().map(|(index, ((port, name), (requests, calls, tasks, sends, copies)))| {
            let database = requests.iter().map(|(key, _)| *key).find(|key| matches!(*key, "audit" | "db"));
            let mail = match receiver {
                Some(receiver) if receiver == index => Some(database.map_or_else(|| receive(queue("mail")), |key| receive(queue("mail")).database(key)).into()),
                Some(_) if sends => Some(database.map_or_else(|| queue("mail"), |key| queue("mail").database(key)).into()),
                Some(_) | None => None,
            };
            let called = APPS.into_iter().take(index).zip(calls).filter(|(_, is_called)| *is_called).map(|(called, _)| (called, app(called, node(called)).select("web").into()));
            let requested = requests.into_iter().map(|(key, request)| (key, request(database))).chain(called).chain(mail.map(|mail| ("mail", mail)));
            let declared = app(name, node(format!("apps/{name}"))).processes("web", Process::new().port(port));
            let declared = requested.fold(declared, |app, (key, request)| app.resources(key, request));
            (tasks.into_iter().fold(declared, |app, (task, run)| app.processes(task, Process::new().run(run))), copies)
        });
        let (apps, copies): (Vec<_>, Vec<_>) = apps.unzip();
        let server = option::of(subsequence(apps.clone(), 0..=apps.len()));
        let surroundings = (1..=MACHINES.len(), uniform3(server), option::of(Just(cloudflare::object_storage())), subsequence(&FEATURES[..], 0..=FEATURES.len()));
        surroundings.prop_map(move |(count, served, hosted, features)| {
            let machines = MACHINES.into_iter().take(count).map(|name| machine(name, ssh(format!("{name}.example.net")))).collect::<Vec<_>>();
            let kinds = [(ResourceKind::Postgres, "primary"), (ResourceKind::Cache, "fast"), (ResourceKind::Bucket, "store")];
            let instances = iter::zip(kinds, &served).filter_map(|((kind, name), served)| Some(served.as_ref()?.iter().fold(instance(kind, name), zirbana_declarations::Instance::serves)));
            let instances = instances.collect::<Vec<_>>();
            let copied = iter::zip(&apps, &copies).map(|(app, copies)| place(app.select("web")).replicas(*copies));
            let office = vpc("office", "10.30.0.0/16").subnets(subnet("10.30.1.0/24").machines(&machines));
            let production = environment("production").machines(&machines).networks(office).instances(&instances).place(copied);
            let production = features.into_iter().fold(production, |production, feature| match feature {
                Feature::Ingress => {
                    let routes = iter::zip(&apps, APPS).map(|(app, name)| route(app.select("web")).subdomain(name));
                    production.zone(cloudflare::zone("example.com")).ingress(ingress(machines.first())).routes(routes)
                }
                Feature::PinnedInstance => production.place(instances.first().zip(machines.last()).map(|(server, machine)| place(server).on(machine))),
                Feature::Programs => production.containers(container("search", "busybox:1.37.0")).daemons(daemon("agent", "agent")),
            });
            let drawn = document(&backend("studio").apps(&apps).hosted(hosted).environments(production)).ok();
            let drawn = drawn.and_then(|document| Some(Backend { environment: document.environments.first()?.clone(), document }));
            #[expect(clippy::expect_used, reason = "Each draw names what the same draw declares")]
            drawn.expect("a drawn backend compiles")
        })
    })
}
