use core::assert_matches;
use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::join_all;
use http::{Method, StatusCode};
use ipnet::Ipv4Net;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::ProptestConfig;
use proptest::sample::Index;
use proptest::test_runner::TestCaseError;
use proptest::{prop_assume, property_test};
use rstest::rstest;
use serde_json::Value;
use tempfile::TempDir;
use uuid::Uuid;
use zirbana::errors::{self, Site};
use zirbana::reference::{Address, Id, Kind, Producer, Segment};
use zirbana::resource::connection::Encoding;
use zirbana::route::{Route, Target};
use zirbana::{Document, literal};
use zirbana_accounts::ProviderError;
use zirbana_accounts_tests::{Cloud, Outcome, reply};
use zirbana_backup::{Problem, RepositoryError, Subject};
use zirbana_certificates::acme::{Basis, Renewal};
use zirbana_compute::addresses;
use zirbana_declarations::{
    AddressFamily, App, Backend, BackupSchedule, Binding, BootDisk, Challenge, Disk, Environment, Exposure, ExternalEndpoint, ExternalEndpointFields, HostedService, Instance, Machine,
    MachineConnection, Postgres, PostgresLimits, Process, ProgramFile, Property, Recovery, Replicas, ResourceKind, Rollout, Standbys, Unnamed, VolumeAccess, VolumeVersions, Vpc,
};
use zirbana_declarations::{
    acme, app, backend, backups, bucket, cluster, container, daemon, disk, disk_kind, dockerfile, environment, external_zone, identity, image, ingress, instance, join, json, k3s, kubernetes, local,
};
use zirbana_declarations::{aws, azure, cloudflare, digitalocean, google, neon, tailscale};
use zirbana_declarations::{
    machine, machine_pool, nat, nfs_export, node, objective, output, override_, place, postgres, probe, python, queue, reserved_address, route, secret, shared_filesystem, ssh_agent, stream, subnet,
    tree, volume, vpc, wireguard,
};
use zirbana_deployment::changes::observation::{Field, Reading};
use zirbana_deployment::definition::Language;
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::Run;
use zirbana_deployment::machines::hosts::Provision;
use zirbana_deployment::notes::{self, Note, Remedy, RenewalWindow, Unattended};
use zirbana_deployment::plan::report::local::{Effect, stated};
use zirbana_deployment::plan::report::{PartialPlan, Plan};
use zirbana_deployment::plan::rollouts::{self, Contention, Replacement, Step};
use zirbana_deployment::plan::values::State;
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::volumes::{Layout, Place, StoredVolume, VolumeKey};
use zirbana_deployment::state::work::certificates::{CertificateRequest, IssuedCertificate};
use zirbana_deployment::state::work::meshes::MeshConfiguration;
use zirbana_deployment::state::work::networks::{NetworkDetails, NetworkPart};
use zirbana_deployment::state::work::routes::{Carrier, Publication, Routes, Version};
use zirbana_deployment::state::work::sessions::HostAction;
use zirbana_deployment::state::work::storage::ReservedAddress;
use zirbana_deployment::state::work::{Infrastructure, Work};
use zirbana_deployment::{DeploymentError, Failure, FailureClass, SuggestedCall};
use zirbana_managed_databases::servers::Source;
use zirbana_placement::selection::Role;
use zirbana_placement::{MachineConflict, PlacementConflict, PlanError};
use zirbana_placement_tests::backends;
use zirbana_project_tests::document;
use zirbana_provisioning::graph::{Action, Change, DataEffect, Interruption, Reason, Wait};
use zirbana_provisioning::record::{self, Request};
use zirbana_reachability::paths::Encryption;
use zirbana_reverse_proxy::traefik::RouteState;
use zirbana_rollouts::copies::{Versions, Weight};
use zirbana_state::records::Revision;
use zirbana_virtual_networks::resources::Network;

use crate::definition::evaluated;
use crate::entrances::carried;
use crate::environments::{Checkout, OWNER, bought, certified, host, object, runtime, served_image, standing};
use crate::filesystems::filestore;
use crate::suppliers::{VIRTUAL_MACHINE, suppliers, vps};
use crate::{closed, server, supplied, unprivileged};

// --- [VALUES] --------------------------------------------------------------------------

const OFFICE: &str = "203.0.113.0/24";
const FORMER_MESH: &str = "`mesh:00000000-0000-0000-0000-000000000007`";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn reviewed(declared: &Backend, recorded: impl FnOnce(&mut Snapshot) -> Outcome) -> Outcome<Plan> {
    let mut plan = None;
    Checkout::with_suppliers(declared, async |checkout| {
        checkout.update(recorded).await??;
        plan = Some(checkout.inspect().await?);
        Ok(())
    })?;
    Ok(plan.ok_or("nothing was planned")?)
}

fn planned(declared: &Backend) -> Outcome<Plan> { reviewed(declared, |_| Ok(())) }

impl Checkout {
    async fn complete(&self, address: &str) -> Outcome {
        let Change { action, work, .. } = self.step(address).await?;
        self.place(address, Request { action, work, ..Request::completed((), ()) }).await
    }

    async fn settle(&self, plan: &Plan) -> Outcome {
        let changes = plan.changes.as_ref().ok_or_else(|| plan.to_string())?;
        let recorded = changes.changes().filter(|change| change.recorded);
        let requests = recorded.map(|change| (change.address.clone(), Request { action: change.action, work: change.work.clone(), ..Request::completed((), ()) })).collect_vec();
        Ok(self.update(|state| requests.into_iter().for_each(|(address, request)| state.place(&address, request))).await?)
    }

    async fn scheduled(&self, apps: &Apps) -> Outcome<Option<Plan>> {
        let plan = self.planned(apps).await?;
        let is_apart = |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Machine { conflict: MachineConflict::Unreachable { .. }, .. } | PlacementConflict::Count { .. });
        match plan.inventory.unscheduled.as_ref().and_then(DeploymentError::find) {
            Some(PlanError::Conflicts(conflicts)) if conflicts.iter().all(is_apart) => Ok(None),
            _ => Ok(Some(plan)),
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DEFINITIONS]

fn media(size: &str) -> Environment { environment("production").shared_filesystems(shared_filesystem("media", regional(size).network("projects/shop/global/networks/default"))) }

fn studio(production: Environment) -> Backend { backend("studio").environments(production) }
fn serving(app: App) -> Backend { studio(environment("production").machines(server("vps", vps()))).apps(app) }
fn served(name: &str) -> App { app(name, image(served_image(name))) }
fn shop() -> App { served("shop") }
fn rds() -> aws::Rds { aws::rds("us-east-1", "db.t4g.micro") }
fn hosted(name: &str, server: impl Into<HostedService>) -> Instance { instance(ResourceKind::Postgres, name).major(18).hosted(server) }
fn hosting(server: impl Into<HostedService>) -> Environment { environment("production").instances(hosted("main", server)) }
fn regional(size: &str) -> google::Filestore { google::filestore("shop", google::Location::region("europe-west3")).size(size) }

fn trusting() -> Backend {
    let search = container("search", served_image("search")).files("/etc/ssl/authorities/main.pem", "x").files("/etc/ssl/main.pem", "x");
    studio(hosting(digitalocean::postgres("nyc3", "db-s-2vcpu-4gb")).machines(closed("web")).containers(search))
}

fn syncing() -> Backend {
    let web = app("web", node("web")).processes("web", Process::new().port(8080));
    let client = app("client", node("client")).resources("api", &web);
    let sync = daemon("sync", ["/bin/sync"]).env("URL", join!(web.select("web").url(), "/sync"));
    let edge = closed("web");
    studio(environment("production").machines(&edge).zone(external_zone("example.com")).ingress(ingress(&edge)).daemons(sync)).apps((web, client))
}

fn linking() -> Backend {
    let api = app("api", node("api")).processes("web", Process::new().port(8080)).processes("admin", Process::new().port(8081)).processes("tenant", Process::new().port(8082));
    let [web, admin, tenant] = ["web", "admin", "tenant"].map(|process| api.select(process));
    let site = app("site", node("site").env("PUBLIC_API", web.public_url()).env("ADMIN", admin.public_url()).env("TENANT", tenant.public_url()));
    let (edge, routes) = (closed("web"), (route(web), route(admin).subdomain("admin").exposure(Exposure::private()), route(tenant).subdomain("*")));
    studio(environment("production").machines(&edge).zone(external_zone("example.com")).ingress(ingress(&edge)).routes(routes)).apps((api, site))
}

fn owned() -> Backend {
    let volumes = [("/user", "www-data"), ("/group", "1000:staff"), ("/number", "1000:1001")].map(|(path, owner)| (path, volume(path.trim_start_matches('/')).owner(owner).mode("0770")));
    let reader = volumes.iter().fold(container("reader", served_image("reader")), |reader, (path, files)| reader.mounts(*path, files));
    studio(environment("production").machines(server("vps", vps())).containers(reader).volumes(volumes.map(|(_, files)| files)))
}

fn keeping(declare: fn(Disk) -> Disk) -> Backend {
    let web = machine("web", google::compute("shop", "us-east1-b", "e2-small"));
    studio(environment("production").machines(&web).disks(declare(disk("data", &web))))
}

fn launching(name: &str, image: &str) -> Machine {
    let launch = google::Launch::new(format!("projects/debian-cloud/global/images/family/{image}")).network("global/networks/default").external_ip(true);
    machine(name, google::compute("shop", "us-east1-b", "e2-small").launch(launch)).connection(unprivileged())
}

fn ranged() -> Backend {
    let machines = ["web", "api"].map(|name| launching(name, "debian-13"));
    let [front, spare] = [("front", &machines[0]), ("spare", &machines[1])].map(|(name, on)| reserved_address(name, on).family(AddressFamily::Ipv6));
    studio(environment("production").addresses([front, spare.detached(true)]).machines(machines))
}

fn extending() -> Backend {
    let [age, vector] = ["age", "vector"].map(|name| served(name).resources("db", postgres().extensions(name)));
    let jobs = served("jobs").resources("db", postgres()).resources("orders", queue(Unnamed)).processes("web", Process::new());
    let servers = [("age", &age), ("vector", &vector), ("jobs", &jobs)].map(|(name, app)| hosted(name, rds()).serves(app));
    studio(environment("production").machines(server("vps", vps())).instances(servers)).apps((age, vector, jobs))
}

fn metered() -> Backend {
    let [open, office, closed] = ["open", "office", "closed"].map(|name| served(name).resources("db", postgres()));
    let scaled = || neon::postgres("aws-eu-central-1", neon::Autoscaling::new(0.25, 2.0));
    let servers = [("open", &open, scaled()), ("office", &office, scaled().admits(OFFICE)), ("closed", &closed, scaled().admits([OFFICE; 0]))];
    studio(environment("production").machines(server("vps", vps())).instances(servers.map(|(name, app, server)| hosted(name, server).serves(app)))).apps((open, office, closed))
}

fn clustered(egress: &[&str]) -> Backend {
    let shop = shop().resources("db", postgres());
    let east = cluster("east", kubernetes().egress(egress.iter().copied()));
    studio(hosting(digitalocean::postgres("nyc3", "db-s-2vcpu-4gb")).place(place(&shop).on(&east)).clusters(east)).apps(shop)
}

fn offices() -> [Vpc; 2] { [("office", "10.30.0.0/16"), ("lab", "10.31.0.0/16")].map(|(name, range)| vpc(name, range).provider(digitalocean::vpc("fra1"))) }

fn unfit() -> Environment {
    let [office, lab] = offices();
    let droplet = digitalocean::droplet("s-1vcpu-1gb").region("fra1").launch(digitalocean::Launch::new("debian-13-x64"));
    let (web, api) = (machine("web", droplet.clone()).connection(unprivileged()).boot(BootDisk::new("50 GB")), server("api", droplet));
    environment("production").machines((web, api)).networks([office.subnets(["10.30.1.0/24", "10.30.2.0/26"].map(subnet)), lab.subnets(subnet("10.31.1.0/24").nat(nat()))])
}

fn relocated() -> Environment { environment("production").shared_filesystems(["media", "archive"].map(|name| shared_filesystem(name, nfs_export("nas.example.com:/media")))) }
fn archiving(production: Environment) -> Backend { studio(production.backup(backups(aws::s3("archives")).schedule(BackupSchedule::new("1d", "30d")))) }

fn versioned() -> Environment {
    let media = shared_filesystem("media", nfs_export("nas.example.com:/media"));
    let dataset = volume("dataset").storage(&media).access(VolumeAccess::versions(VolumeVersions::new("7d")));
    let reader = container("reader", served_image("reader")).mounts("/data", &dataset);
    environment("production").machines(server("vps", vps())).shared_filesystems(media).containers(reader).volumes(dataset)
}

fn building() -> Backend {
    let [shop, blog] = ["shop", "blog"].map(|name| app(name, dockerfile(format!("apps/{name}/Dockerfile"))).processes("web", Process::new()));
    let machines = ["vps", "box"].map(|name| server(name, vps()));
    let places = [place(&shop).on(&machines[0]), place(&blog).on(&machines).replicas(Replicas::each())];
    studio(environment("production").machines(machines).place(places)).apps((shop, blog))
}

fn resized(server: &str) -> Environment { environment("production").machines(machine("web", google::compute("shop", "us-east1-b", "n2-standard-4")).adopt(server)) }
fn resized_at_azure() -> Backend { studio(environment("production").machines(machine("web", azure::virtual_machine("prod", "westus", "Standard_D4s_v3")).adopt(VIRTUAL_MACHINE))) }

fn unattended() -> Backend {
    let (machines, pool) = (["web", "box"].map(|name| server(name, vps()).site(name)), machine_pool("burst", vps(), 2));
    let production = environment("production").machines(machines).machine_pools(pool).instances(instance(ResourceKind::Postgres, "main").standbys(Standbys::new(1).synchronous(1)));
    archiving(production.recovery(Recovery::manual()).objectives(objective("shop", probe("https://shop.example.com", "1m"), 0.99, "30d")))
}

fn voting() -> Backend {
    let [one, two, three] = ["one", "two", "three"].map(|name| server(name, vps()));
    let members = [one.site("attic"), two.site("attic"), three];
    let network = vpc("main", "10.20.0.0/16").subnets(subnet("10.20.1.0/24").machines(&members));
    studio(environment("production").recovery(Recovery::manual()).networks(network).clusters(cluster("nodes", k3s("v1.37.4+k3s1", &members))).machines(members))
}

fn released(version: &str, copies: u16, rollout: Option<Rollout>) -> Backend {
    let shop = shop().env("VERSION", version).processes("web", Process::new());
    let production = environment("production").machines(server("vps", vps())).place(place(shop.select("web")).replicas(copies));
    studio(production.overrides(rollout.map(|rollout| override_(&shop).rollout(rollout)))).apps(shop)
}

fn milling(serves: &str, call: Process, settle: fn(Environment) -> Environment) -> Backend {
    let mill = served("mill").processes("grind", Process::new().port(8080));
    let web = served("web").resources("db", postgres()).resources("mill", mill.select("grind")).processes("call", call);
    let [front, data, on] = ["front", "data", serves].map(|name| server(name, vps()));
    let rows = instance(ResourceKind::Postgres, "rows").serves(&web);
    let places = [place(&web).on(&front), place(mill.select("grind")).on(&on), place(&rows).on(&on)];
    let network = vpc("main", "10.20.0.0/16").subnets(subnet("10.20.1.0/24").machines((&front, &data)));
    studio(settle(environment("production").machines((front, data)).networks(network).instances(rows).place(places))).apps((web, mill))
}

fn clustering(production: Environment) -> Environment {
    let nodes = cluster("nodes", k3s("v1.37.4+k3s1", server("front", vps())));
    production.place(place(served("web").select("call")).on(&nodes)).clusters(nodes)
}

fn routing(production: Environment) -> Environment {
    production.zone(external_zone("shop.internal")).ingress(ingress(server("data", vps()))).routes(route(served("mill").select("grind")).exposure(Exposure::private()))
}

fn calling() -> Process { Process::new().env("SHOP", output("route:shop.internal", Property::Url)) }

fn fronting() -> Backend {
    let web = server("web", digitalocean::droplet("s-1vcpu-1gb").region("nyc3"));
    studio(environment("production").machines(&web).addresses(reserved_address("front", &web)))
}

fn publishing(challenge: Challenge, subdomains: &[&str]) -> Backend {
    let (edge, page) = (server("vps", vps()), container("page", served_image("page")).port(8080));
    let routes = subdomains.iter().map(|subdomain| route(&page).subdomain(*subdomain)).collect_vec();
    let entrance = ingress(&edge).certificates(acme("ops@example.com").challenge(challenge));
    studio(environment("production").zone(cloudflare::zone("example.com")).machines(edge).ingress(entrance).containers(page).routes(routes))
}

// --- [RECORDS]

fn tailnet(state: &mut Snapshot) -> Outcome {
    let former = document(&studio(environment("production")).mesh(tailscale::tailnet("example.org").credential("OFFICE")))?.mesh.ok_or("the former mesh")?;
    state.place(&Segment::Mesh(OWNER).into(), Request::completed(MeshConfiguration::Account(former), BTreeMap::new()));
    Ok(())
}

fn unpublished(state: &mut Snapshot) -> Outcome {
    let dataset = "volume:dataset".parse::<Id<{ Kind::Volume }>>()?;
    let place = Place::Directory { storage: literal!(Id<SharedFilesystem>, "media").into(), id: Uuid::from_u128(1), layout: Layout::Versions { published: None } };
    let stored = StoredVolume { volume: "dataset".to_owned(), archive: Some((&dataset).into()), place, .. };
    state.volumes.stored.insert(VolumeKey::Declared(dataset), stored);
    Ok(())
}

fn joined(state: &mut Snapshot) -> Outcome {
    [("network:office", "another", "vpc-1"), ("network:lab", "token", "vpc-2")].into_iter().try_for_each(|(address, account, id)| {
        state.place(&address.parse()?, standing::<NetworkPart>(bought(object::<Network>(Some(account), id), NetworkDetails { .. })));
        Ok(())
    })
}

fn front(state: &mut Snapshot, requests: impl FnOnce(Request<Infrastructure>) -> Vec<Request<Infrastructure>>) -> Outcome {
    let (ip, address) = ("203.0.113.7", "address:front".parse()?);
    let settled = standing::<ReservedAddress>(bought(object::<addresses::Address>(Some("token"), ip), Some(ip.parse()?)));
    requests(settled).into_iter().for_each(|request| state.place(&address, request));
    Ok(())
}

fn replaced(steps: &[(f64, usize, usize)], contentions: &[Contention]) -> Outcome<rollouts::Rollout> {
    let web = literal!(Name, "web");
    let steps = steps.iter().map(|&(weight, candidate, stable)| Ok(Step { weight: Weight::try_from(weight)?, copies: [(web.clone(), Versions { candidate, stable })].into(), undecided: None }));
    let interrupted = Some((web.clone(), contentions.iter().cloned().collect::<BTreeSet<_>>())).filter(|(_, contentions)| !contentions.is_empty());
    Ok(rollouts::Rollout::Replacement(Replacement { steps: steps.collect::<Outcome<_>>()?, bake: None, interrupted: interrupted.into_iter().collect(), conflicts: BTreeMap::new() }))
}

fn at(machine: &str) -> Address { Address::from(&literal!(Id<Machine>, machine)) }
fn admitting(admission: notes::Admission) -> Note { Note::Admission { server: Address::from(&literal!(Id<Instance>, "main")), admission } }
fn listed(source: Source) -> notes::Admission { notes::Admission::Listed { sources: [source].into(), awaited: BTreeSet::new(), removed: BTreeSet::new(), adopts: false } }

// --- [CERTIFICATES]

fn issue(state: &mut Snapshot, name: &str) -> Outcome {
    state.records.insert(format!("route:{name}/certificate").parse()?, certified(name)?);
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REVIEW]

#[test]
fn a_missing_entry_blocks_only_the_plan_that_deploys_its_app() -> Outcome {
    let shop = shop().processes("web", Process::new());
    Checkout::with_suppliers(&serving(shop).apps(app("worker", python("apps/worker"))), async |checkout| {
        let [shop, worker] = [literal!(Id<App>, "shop"), literal!(Id<App>, "worker")].map(|app| Apps::from([app]));
        let (plan, blocked) = (checkout.planned(&shop).await?, checkout.planned(&worker).await?);
        let step = plan.changes.as_ref().and_then(|changes| changes.find(&"app:shop/process:web".parse().ok()?));
        let is_named = |plan: &Plan| plan.unresolved().filter_map(|cause| Some(cause.site()?.to_string())).any(|at| at == "`app:worker/process:web`");
        assert_eq!((step.map(|step| step.action), is_named(&plan), is_named(&blocked)), (Some(Action::Create), false, true), "{plan} {blocked}");
        Ok(())
    })
}

#[test]
fn a_plan_withholds_text_and_tells_a_known_value_from_a_private_one_and_one_yet_to_come() -> Outcome {
    let vps = server("vps", vps());
    let sync = daemon("sync", ["/bin/sync"]).env("HOST", vps.host()).env("MODE", "value withheld").env("RETRIES", 3).env("TOKEN", secret("SYNC_TOKEN"));
    let search = container("search", served_image("search")).env("ACCESS", json(tree!({ "token": "value withheld" })));
    let search = search.files("/etc/search/token", ProgramFile::new("value withheld").owner("search"));
    let shop = shop().settings("banner", "value withheld").files("/etc/shop/banner", "value withheld").processes("web", Process::new());
    let production = environment("production").machines(vps).daemons(sync.files("/etc/sync/token", secret("SYNC_TOKEN"))).containers(search);
    let plan = planned(&studio(production.overrides(override_(&shop).settings("banner", "value withheld"))).apps(shop))?;
    let inputs = plan.inputs.get(&"daemon:sync".parse()?).ok_or("the variables of the daemon")?;
    let states = inputs.variables.iter().chain(&inputs.files).map(|(name, input)| (name.as_str(), input.encoding, input.state.clone())).collect_vec();
    let needs = BTreeMap::from([(Producer::Declared("machine:vps".parse()?), BTreeSet::from(["address".to_owned()]))]);
    let expected = [
        ("HOST", Encoding::Text, State::Pending { needs }),
        ("MODE", Encoding::Text, State::Known { value: None }),
        ("RETRIES", Encoding::Integer, State::Known { value: Some(3.into()) }),
        ("TOKEN", Encoding::Secret, State::Private),
        ("/etc/sync/token", Encoding::Secret, State::Private),
    ];
    assert_eq!(states, expected, "{plan}");
    let shown = format!("{plan}{plan:?}{}", serde_json::to_string(&plan)?);
    assert_eq!(["value withheld", "/etc/sync/token"].map(|text| shown.contains(text)), [false, true], "{shown}");
    Ok(())
}

#[test]
fn a_failure_names_the_lines_that_declare_it_also_within_a_partial_plan_that_advises_what_helps() -> Outcome {
    let root = TempDir::new_in("/tmp")?;
    let (host, file, production) = (host(root.path())?, Language::TypeScript.file(), literal!(Name, "production"));
    fs_err::write(
        root.path().join(file),
        r#"import { backend, environment, machine, ssh, volume } from "zirbana";
const data = volume("data");
const logs = volume("logs");
const staging = environment("staging", machine("preview", ssh("203.0.113.7")), volume("data"), volume("logs"));
export default backend("studio", staging, environment("production", machine("main", ssh("203.0.113.8")), data, logs));
"#,
    )?;
    let definition = evaluated(&host)?;
    let [data, logs] = ["volume:data", "volume:logs"].try_map(str::parse::<Address>)?;
    let refused = errors::Refusal { related: vec![logs.into()], ..Site::from(data).refuse("insufficient space") };
    let missing = RepositoryError::Archive { subject: Subject { service: "main".to_owned(), name: "cart".to_owned() }, id: Uuid::nil(), problem: Problem::Missing };
    let failures = [refused.into(), DeploymentError::reported(FailureClass::Unavailable, "no answer"), missing.into()];
    let run = Run::new("plan");
    let locating = async |failure: DeploymentError| definition.operate(&run, &host, &production, async |_| Err::<(), _>(failure)).await.err().ok_or("a refused operation succeeded");
    let failures = runtime()?.block_on(join_all(failures.map(locating))).into_iter().collect::<Result<Vec<_>, _>>()?;

    let mut partial = Checkout::declaring(&backend("studio").apps(app("shop", node("apps/shop"))))?.local()?;
    partial.inventory.failures.clone_from(&failures);
    let [partial, alone] = [PartialPlan(Arc::new(partial)).into(), DeploymentError::all(failures).err().ok_or("no failure")?].map(|failure| Failure::<Value>::new(&failure, None));
    let lines = |failure: &Failure<Value>| {
        let written = failure.diagnostics.iter().filter_map(|diagnostic| Some(iter::once(diagnostic.position.as_ref()?).chain(&diagnostic.related)));
        written.flatten().map(|at| (at.file.clone(), at.line.get())).collect_vec()
    };
    assert_eq!([lines(&partial), lines(&alone)], [(); 2].map(|()| vec![(file.into(), 2), (file.into(), 3)]), "{partial:?} {alone:?}");
    assert_matches!(partial.next.as_deref(), Some(SuggestedCall::BackupList(arguments)) if arguments.environment == production);
    Ok(())
}

#[rstest]
#[case::a_file_where_programs_find_a_certificate_authority(trusting(), &["`container:search` files./etc/ssl/authorities/main.pem"], &["`container:search` files./etc/ssl/main.pem"])]
#[case::the_fixed_port_of_a_process_that_a_route_leads_to(syncing(), &["`daemon:sync` env.URL.join.parts[0]"])]
#[case::a_public_url_that_a_private_route_or_a_wildcard_alone_would_give(
    linking(),
    &["`app:site` source.node.env.ADMIN", "`app:site` source.node.env.TENANT"],
    &["`app:site` source.node.env.PUBLIC_API"]
)]
#[case::an_owner_or_a_group_whose_number_each_image_decides(owned(), &["`volume:user`", "`volume:group`"], &["`volume:number`"])]
#[case::another_kind_for_a_disk_that_exists(keeping(|disk| disk.adopt("data").kind(disk_kind("pd-ssd")).detached(true)), &["`disk:data`"])]
#[case::and_not_the_kind_a_disk_has(keeping(|disk| disk.adopt("data").kind(disk_kind("pd-standard")).detached(true)), &[], &["`disk:data`"])]
#[case::an_existing_disk_that_nobody_attached(keeping(|disk| disk.existing("data")), &["`disk:data/attachment`"])]
#[case::an_ipv6_range_at_google_for_no_machine_that_the_plan_orders(ranged(), &["`address:spare`"], &["`address:front`"])]
#[case::a_filestore_in_no_network(studio(media("1TiB").shared_filesystems(shared_filesystem("archive", regional("1TiB")))), &["`shared-filesystem:archive`"], &["`shared-filesystem:media`"])]
#[case::an_extension_that_rds_lacks_and_queues_before_postgresql_19(extending(), &["`instance:age`", "`instance:jobs`"], &["`instance:vector`"])]
#[case::callers_that_the_plan_at_neon_cannot_restrict(metered(), &["`instance:office`", "`instance:closed`"], &["`instance:open`"])]
#[case::a_cluster_that_names_no_range_for_its_database(clustered(&[]), &["`instance:main`"])]
#[case::and_not_one_that_names_its_ranges(clustered(&[OFFICE, "2001:db8::/32"]), &[], &["`instance:main`"])]
#[case::a_former_mesh_without_its_login(studio(environment("production")), &[FORMER_MESH], _, tailnet)]
#[case::a_former_mesh_without_its_login_beside_the_next(studio(environment("production").mesh(wireguard::network().range("10.77.0.0/24"))), &[FORMER_MESH], _, tailnet)]
#[case::a_network_of_another_account(studio(environment("production").networks(offices())), &["`network:office`"], &["`network:lab`"], joined)]
#[case::each_subnet_gateway_and_server_that_its_supplier_lacks(
    studio(unfit()),
    &["`network:office/subnet:10.30.2.0/26`", "`network:lab/subnet:10.31.1.0/24/gateway`", "`machine:web`", "`machine:api`"],
    &["`network:office/subnet:10.30.1.0/24`", "`network:lab/subnet:10.31.1.0/24`"]
)]
#[case::another_source_for_a_shared_filesystem(studio(relocated()), &["`shared-filesystem:media`"], &["`shared-filesystem:archive`"], filestore)]
#[case::a_backup_schedule_without_durable_data(archiving(environment("production")), &["`environment:production` backup"])]
#[case::a_backup_schedule_for_a_database_that_its_supplier_hosts(
    archiving(hosting(digitalocean::postgres("nyc3", "db-s-2vcpu-4gb")).machines(server("vps", vps()))).apps(shop().resources("db", postgres())),
    &["`environment:production` backup"]
)]
#[case::and_not_one_for_a_volume_before_its_first_version(archiving(versioned()), &[], &["`environment:production` backup"], unpublished)]
#[case::a_pool_whose_key_nobody_has(studio(environment("production").machine_pools(machine_pool("burst", vps(), 2))), &["`machine:burst-1`"])]
fn a_plan_refuses(
    #[case] declared: Backend,
    #[case] refused: &[&str],
    #[case(default(&[]))] accepted: &[&str],
    #[case(default(|_: &mut Snapshot| Ok(())))] recorded: fn(&mut Snapshot) -> Outcome,
) -> Outcome {
    let plan = reviewed(&declared, recorded)?;
    let sites = plan.unresolved().filter(|cause| cause.class() == FailureClass::Refused).filter_map(|cause| Some(cause.site()?.to_string())).collect::<BTreeSet<_>>();
    assert_eq!(iter::chain(refused, accepted).filter(|site| sites.contains(**site)).collect_vec(), refused.iter().collect_vec(), "{plan}");
    Ok(())
}

#[test]
fn a_refused_filesystem_holds_no_app_back_that_never_mounts_it() -> Outcome {
    let beside = studio(relocated().machines(server("vps", vps()))).apps(shop().processes("web", Process::new()));
    let plan = reviewed(&beside, filestore)?;
    let step = plan.changes.as_ref().and_then(|changes| changes.find(&"app:shop/process:web".parse().ok()?));
    assert_eq!((plan.is_partial(), step.map(|step| step.action)), (true, Some(Action::Create)), "{plan}");
    Ok(())
}

#[rstest]
#[case::nobody_reaches_a_public_bucket(
    serving(shop().resources("media", bucket(Unnamed).public(true)).resources("files", bucket(Unnamed))),
    vec![Note::UnroutedBucket { bucket: Address::from(&literal!(Id<App>, "shop")).child(Segment::Bucket(literal!(Label, "media"))), machine: at("vps") }]
)]
#[case::a_lost_machine_takes_the_only_images_along(
    building(),
    vec![Note::UnsavedImages { machine: at("vps"), apps: [Address::from(&literal!(Id<App>, "shop"))].into() }]
)]
#[case::nothing_where_a_registry_holds_them(building().registry("127.0.0.1:1/shop"), vec![])]
#[case::the_default_group_reaches_a_new_rds_server(studio(hosting(rds())), vec![admitting(notes::Admission::DefaultSecurityGroup)])]
#[case::its_own_group_alone_reaches_a_new_rds_server(
    studio(hosting(rds().security_groups("sg-0a1b2c3d"))),
    vec![admitting(listed(Source::SecurityGroup("sg-0a1b2c3d".to_owned())))]
)]
#[case::the_ranges_of_a_cluster_reach_its_database(clustered(&[OFFICE, "2001:db8::/32"]), vec![admitting(listed(Source::Network(Ipv4Net::new_assert(Ipv4Addr::new(203, 0, 113, 0), 24).into())))])]
#[case::a_stop_empties_a_temporary_disk(resized_at_azure(), vec![Note::EmptiedDisk { machine: at("web") }])]
fn a_plan_says_that(#[case] declared: Backend, #[case] notes: Vec<Note>) -> Outcome {
    let plan = planned(&declared)?;
    let is_asked = |note: &&Note| matches!(note, Note::UnroutedBucket { .. } | Note::UnsavedImages { .. } | Note::Admission { .. } | Note::EmptiedDisk { .. });
    assert_eq!(plan.inventory.notes.iter().filter(is_asked).cloned().collect_vec(), notes, "{plan}");
    Ok(())
}

#[rstest]
#[case::nobody_attends_to_without_a_controller(
    unattended(),
    vec![Note::WithoutController { work: [Unattended::Pools, Unattended::Failover, Unattended::Alerts].into() }]
)]
#[case::one_loss_takes_from_a_cluster(
    voting(),
    vec![
        Note::UnknownSites { machines: [at("three")].into(), workloads: [Address::from(&literal!(Id<Cluster>, "nodes"))].into() },
        Note::SharedQuorum { cluster: Address::from(&literal!(Id<Cluster>, "nodes")), domain: "site attic".to_owned(), servers: 2, of: 3 }
    ]
)]
fn a_plan_says_what(#[case] declared: Backend, #[case] notes: Vec<Note>) -> Outcome {
    let plan = planned(&declared)?;
    let is_asked = |note: &&Note| matches!(note, Note::WithoutController { .. } | Note::UnknownSites { .. } | Note::SharedQuorum { .. });
    assert_eq!(plan.inventory.notes.iter().filter(is_asked).cloned().collect_vec(), notes, "{plan}");
    Ok(())
}

#[test]
fn a_plan_says_what_an_app_states_in_vain_for_the_server_of_another_team() -> Outcome {
    let shop = shop().resources("db", postgres().max_staleness("10s").limits(PostgresLimits::new().temp_files(0.2)));
    let billing = ExternalEndpoint::new(ExternalEndpointFields::new().url("postgresql://shop@billing.invalid/ledger"), "billing");
    let plan = planned(&studio(environment("production").machines(server("vps", vps())).overrides(override_(&shop).resources("db", Binding::endpoint(billing)))).apps(shop))?;
    let told = plan.inventory.notes.iter().filter(|note| matches!(note, Note::UnappliedFields { .. })).cloned().collect_vec();
    let fields = ["limits.tempFiles", "maxStaleness"].map(str::to_owned).into();
    assert_eq!(told, [Note::UnappliedFields { database: "app:shop/database:db".parse()?, owner: Some("billing".parse()?), fields }], "{plan}");
    Ok(())
}

#[rstest]
#[case::over_an_open_network("data", Process::new(), |production: Environment| production, &[("app:mill/process:grind", Encryption::None), ("instance:rows", Encryption::Tls)])]
#[case::from_a_cluster_on_its_machine("data", Process::new(), clustering, &[("app:mill/process:grind", Encryption::None), ("instance:rows", Encryption::Tls)])]
#[case::over_a_mesh(
    "data",
    Process::new(),
    |production: Environment| production.mesh(wireguard::network().range("10.77.0.0/24")),
    &[("app:mill/process:grind", Encryption::Mesh), ("instance:rows", Encryption::Mesh)]
)]
#[case::by_the_url_of_a_private_route(
    "data",
    calling(),
    routing,
    &[("app:mill/process:grind", Encryption::None), ("instance:rows", Encryption::Tls), ("route:shop.internal", Encryption::Tls)]
)]
#[case::within_one_machine("front", Process::new(), |production: Environment| production, &[])]
fn a_plan_says_how_a_program_reaches_each_server_and_what_nothing_encrypts(
    #[case] serves: &str,
    #[case] call: Process,
    #[case] network: fn(Environment) -> Environment,
    #[case] reached: &[(&str, Encryption)],
) -> Outcome {
    let plan = planned(&milling(serves, call, network))?;
    let paths = plan.inventory.paths.iter().map(|path| (path.caller.to_string(), path.server.to_string(), path.encryption)).collect::<BTreeSet<_>>();
    assert_eq!(paths, reached.iter().map(|&(server, encryption)| ("app:web/process:call".to_owned(), server.to_owned(), encryption)).collect(), "{plan}");
    let servers = reached.iter().filter(|(_, encryption)| *encryption == Encryption::None).map(|(server, _)| server.parse()).collect::<Result<BTreeSet<Address>, _>>()?;
    let warned = (!servers.is_empty()).then(|| Note::UnencryptedPath { from: at("front"), to: at("data"), servers, remedy: Remedy::Declaration });
    let notes = plan.inventory.notes.iter().filter(|note| matches!(note, Note::UnencryptedPath { .. })).cloned().collect_vec();
    assert_eq!(notes, warned.as_slice(), "{plan}");
    Ok(())
}

#[rstest]
#[case::objects_by_age("bucket", vec![bucket(Unnamed).expire("7d").into(), bucket(Unnamed).expire("30d").into(), bucket(Unnamed).into()])]
#[case::objects_by_lock("bucket", vec![bucket(Unnamed).into(), bucket(Unnamed).lock(true).into()])]
#[case::records_by_age_with_a_week_as_default("stream", vec![stream().keep("3d").into(), stream().into(), stream().keep("9d").into()])]
#[case::records_by_size("stream", vec![stream().size("1GB").into(), stream().size("2GB").into(), stream().into()])]
#[case::jobs_by_age_with_a_week_as_default("queue", vec![queue(Unnamed).keep("3d").into(), queue(Unnamed).into(), queue(Unnamed).keep("9d").into()])]
fn a_plan_says_that_a_tighter_policy_alone_deletes_what_is_held(
    #[case] kind: &str,
    #[case] tightest_first: Vec<zirbana_declarations::Request>,
    #[values(None, Some(postgres()))] beside: Option<Postgres>,
) -> Outcome {
    let address = format!("app:web/{kind}:held");
    let policies = tightest_first.into_iter().map(|policy| serving(beside.iter().fold(app("web", node("apps/web")).resources("held", policy), |web, database| web.resources("db", database))));
    let policies = policies.map(|declared| document(&declared)).collect::<Result<Vec<_>, _>>()?;
    supplied(suppliers(|_| ()), async || {
        for (held, former) in policies.iter().enumerate() {
            let checkout = Checkout::of(former.clone())?;
            checkout.complete(&address).await?;
            for (stated, policy) in policies.iter().enumerate() {
                let next = checkout.beside(policy.clone())?.step(&address).await?;
                assert_eq!(next.data == DataEffect::Deleted, stated < held, "policy {stated} over policy {held}: {next}");
            }
        }
        Ok(())
    })
}

// --- [ORDERS]

#[rstest]
#[case::a_server(environment("production").machines(server("vps", vps())), &["machine:vps"])]
#[case::no_server_of_a_pool(environment("production").machine_pools(machine_pool("burst", vps(), 2).connection(MachineConnection::new().identity(ssh_agent()))), &[])]
#[case::no_server_of_a_pool_whose_key_nobody_has(environment("production").machine_pools(machine_pool("burst", vps(), 2)), &[])]
#[case::a_server_with_a_boot_disk_of_a_stated_size(environment("production").machines(launching("vps", "trixie").boot(BootDisk::new("10GiB"))), &["machine:vps"])]
#[case::a_server_with_a_boot_disk_of_the_size_of_its_image(environment("production").machines(launching("vps", "debian-13")), &["machine:vps"])]
#[case::a_server_whose_image_nobody_can_read(environment("production").machines(launching("vps", "trixie")), &[], &["machine:vps"])]
#[case::a_shared_filesystem(media("1TiB"), &["shared-filesystem:media"])]
#[case::a_zone_that_exists(environment("production").zone(cloudflare::zone("example.com").adopt("shop")), &[], &["zone:example.com"])]
fn a_plan_orders_and_has_a_total_once_it_knows_each_price(#[case] declared: Environment, #[case] priced: &[&str], #[case(default(&[]))] unpriced: &[&str]) -> Outcome {
    let plan = planned(&studio(declared))?;
    let graph = plan.changes.as_ref().ok_or_else(|| plan.to_string())?;
    let ordered = graph.changes().filter(|change| matches!(change.address.kind(), Kind::Machine | Kind::SharedFilesystem | Kind::Zone));
    let ordered = ordered.map(|change| (change.address.to_string(), change.cost.is_some())).collect_vec();
    let expected = iter::chain(priced.iter().map(|address| (address.to_string(), true)), unpriced.iter().map(|address| (address.to_string(), false))).collect_vec();
    assert_eq!((ordered, graph.cost().is_some()), (expected, unpriced.is_empty()), "{plan}");
    Ok(())
}

#[test]
fn a_plan_orders_nothing_beyond_the_quotas_of_its_accounts() -> Outcome {
    let web = machine("web", digitalocean::droplet("s-1vcpu-1gb").region("nyc3"));
    let disks = ["data", "index", "logs"].map(|name| disk(name, &web).size("10GiB").detached(true));
    let plan = planned(&studio(media("5TiB").machines(web).disks(disks)))?;
    let unscheduled = plan.inventory.unscheduled.as_ref().ok_or_else(|| plan.to_string())?;
    let Some(PlanError::Conflicts(conflicts)) = unscheduled.find() else { return Err(plan.to_string().into()) };
    let quotas = conflicts.iter().map(|conflict| if let PlacementConflict::Quota { name, .. } = conflict { Some(name.as_str()) } else { None }).collect::<BTreeSet<_>>();
    assert_eq!((quotas.len(), quotas.contains(&None), plan.changes.is_some()), (2, false, false), "of disks and of storage: {plan}");
    Ok(())
}

#[rstest]
#[case::the_mount_target_of_efs_until_its_filesystem_stands(
    studio(environment("production").shared_filesystems(shared_filesystem("assets", aws::efs("eu-central-1").subnets("subnet-1")))),
    &[("shared-filesystem:assets/subnet:10.0.1.0/24", "shared-filesystem:assets", Wait::Success)]
)]
#[case::a_program_that_reads_the_url_of_a_private_route_until_its_certificate_is_issued(
    milling("data", calling(), routing),
    &[("app:web/release", "route:shop.internal/certificate", Wait::Success)]
)]
#[case::a_name_until_its_certificate_is_issued_and_its_entrance_also_for_one_that_fails(
    publishing(Challenge::dns(), &["*", "api"]),
    &[
        ("container:page/ingress", "route:*.example.com/certificate", Wait::End),
        ("machine:vps/ingress", "route:*.example.com/certificate", Wait::End),
        ("route:*.example.com", "route:*.example.com/certificate", Wait::Success),
        ("route:api.example.com", "route:*.example.com/certificate", Wait::Success),
    ],
    |document: &mut Document, _: &mut Snapshot| {
        document.environments.iter_mut().for_each(|environment| environment.preview = true);
        Ok(())
    }
)]
#[case::a_name_that_goes_back_to_traefik_until_the_certificates_that_answered_for_it_have_left(
    publishing(Challenge::http(), &["www"]),
    &[
        ("route:*.example.com/certificate", "machine:vps/ingress", Wait::Release),
        ("route:www.example.com/certificate", "machine:vps/ingress", Wait::Release),
        ("route:www.example.com", "route:*.example.com/certificate", Wait::End),
        ("route:www.example.com", "route:www.example.com/certificate", Wait::End),
    ],
    |_: &mut Document, state: &mut Snapshot| ["www.example.com", "*.example.com"].into_iter().try_for_each(|name| issue(state, name))
)]
#[case::a_program_that_gives_an_address_up_until_another_answers_there(
    publishing(Challenge::http(), &["www"]),
    &[("container:former/ingress", "container:page/ingress", Wait::End)],
    |_: &mut Document, state: &mut Snapshot| {
        let served = Route { target: Target::Declared("container:former".parse()?), .. };
        let routes = Routes { hostnames: [("www.example.com".parse()?, vec![served])].into() };
        let split = BTreeMap::from([(Revision { at: Timestamp::UNIX_EPOCH, id: Uuid::nil() }, Version { weight: NonZero::<u32>::MIN, routes, .. })]);
        state.publications.insert("container:former/ingress".parse()?, Publication { file: "former".to_owned(), split, routes: RouteState::default(), clusters: RouteState::default(), .. });
        Ok(())
    }
)]
fn a_plan_holds_back(
    #[case] declared: Backend,
    #[case] waits: &[(&str, &str, Wait)],
    #[case(default(|_: &mut Document, _: &mut Snapshot| Ok(())))] standing: fn(&mut Document, &mut Snapshot) -> Outcome,
) -> Outcome {
    let (mut document, mut state) = (document(&declared)?, Snapshot::default());
    standing(&mut document, &mut state)?;
    supplied(suppliers(|_| ()), async || {
        let checkout = Checkout::of(document)?;
        checkout.update(|held| *held = state).await?;
        let plan = checkout.inspect().await?;
        let ordered = plan.changes.as_ref().ok_or_else(|| plan.to_string())?.waits();
        let found = waits.iter().map(|(later, earlier, _)| {
            let [later, earlier] = [later, earlier].try_map(|address| address.parse::<Address>())?;
            Ok(ordered.get(&later).and_then(|waits| waits.get(&earlier)).cloned())
        });
        assert_eq!(found.collect::<Outcome<Vec<_>>>()?, waits.iter().map(|(.., wait)| Some(wait.clone())).collect_vec(), "{waits:?} in {plan}");
        Ok(())
    })
}

#[rstest]
#[case::whose_local_disk_the_stop_erases(studio(resized("running-scratch")), None)]
#[case::that_somebody_stopped(studio(resized("terminated-scratch")), Some(Provision::Resize))]
#[case::without_a_local_disk(studio(resized("running-persistent")), Some(Provision::Resize))]
#[case::with_a_temporary_disk(resized_at_azure(), Some(Provision::Resize))]
#[case::that_another_environment_uses(
    studio(resized("running-persistent")).environments(environment("staging").machines(machine("api", google::compute("shop", "us-east1-b", "n2-standard-4")).adopt("running-persistent"))),
    None
)]
fn a_plan_stops_no_server_for_another_size_that_loses_data_or_serves_others(#[case] declared: Backend, #[case] provision: Option<Provision>) -> Outcome {
    let plan = planned(&declared)?;
    assert_eq!(plan.inventory.machines.get(&literal!(Name, "web")).map(|machine| machine.provision), Some(provision), "{plan}");
    Ok(())
}

#[rstest]
#[case::to_the_machines_of_its_apps(&[], &["198.51.100.9/32"], Action::Update)]
#[case::to_the_computer_that_applies(&[OFFICE, "runner"], &["198.51.100.9/32", OFFICE], Action::Update)]
#[case::to_everyone(&[OFFICE, "0.0.0.0/0"], &["0.0.0.0/0"], Action::Update)]
#[case::to_the_same_range(&[OFFICE], &[OFFICE], Action::Keep)]
#[case::to_another_range(&["198.18.0.0/15"], &["198.18.0.0/15"], Action::Update)]
fn an_edit_of_who_reaches_a_hosted_server_is_planned_and_is_no_drift(#[case] admits: &[&str], #[case] ranges: &[&str], #[case] action: Action) -> Outcome {
    let admitting = |admits: &[&str]| studio(hosting(digitalocean::postgres("nyc3", "db-s-2vcpu-4gb").admits(admits.iter().copied())));
    let reading = |ranges: &[&str]| -> Outcome<Reading> { Ok(serde_json::to_value(ranges.iter().map(|range| range.parse().map(Source::Network)).collect::<Result<BTreeSet<_>, _>>()?)?.into()) };
    let stocked = suppliers(|objects| {
        objects.publish("databases", &json!({ "status": "online", "connection": { "database": "defaultdb" } }));
        objects.publish("ca", &json!({ "certificate": "YXV0aG9yaXR5" }));
    });
    let guarded = stocked.answering(usize::MAX, |request| (request.method() == Method::PUT && request.uri().path().ends_with("/firewall")).then(|| reply(StatusCode::FORBIDDEN, "{}")));
    supplied(guarded, async || {
        let checkout = Checkout::declaring(&admitting(&[OFFICE]))?;
        let failures = checkout.apply().await?.outcome.into_errors().collect_vec();
        assert_matches!(failures.as_slice(), [failure] if failure.find().map(ProviderError::status) == Some(zirbana_accounts::Status::Forbidden), "{failures:?}");
        let plan = checkout.beside(document(&admitting(admits))?)?.inspect().await?;
        let (server, held) = ("instance:main/runtime".parse::<Address>()?, reading(&[OFFICE])?);
        let drift = plan.drift.as_ref().ok_or_else(|| plan.to_string())?;
        let mut fields = drift.differences.get(&server).into_iter().flatten().filter(|field| field.name == "admits");
        let (declared, recorded, observed) = fields.next().map_or((&held, &held, &held), |Field { declared, recorded, observed, .. }| (declared, recorded, observed));
        let planned = plan.changes.as_ref().and_then(|graph| graph.find(&server)).map(|change| change.action);
        assert_eq!((declared, [recorded, observed], planned, drift.is_drifted()), (&reading(ranges)?, [&held; 2], Some(action), false), "{plan}");
        Ok(())
    })
}

// --- [ROLLOUTS]

#[rstest]
#[case::of_the_first_release(None, released("1", 2, None), Some(Ok(rollouts::Rollout::First { copies: [(literal!(Name, "web"), 2)].into() })))]
#[case::of_another_number_of_copies(Some(released("1", 2, None)), released("1", 3, None), None)]
#[case::of_another_way_to_release(Some(released("1", 2, None)), released("1", 2, Some(Rollout::new().steps(0.5))), None)]
#[case::in_steps(
    Some(released("1", 10, Some(Rollout::new().steps([0.1, 0.5])))),
    released("2", 10, Some(Rollout::new().steps([0.1, 0.5]))),
    Some(replaced(&[(0.1, 1, 10), (0.5, 5, 10), (1.0, 10, 10)], &[]))
)]
#[case::without_a_copy_beside_the_former_one(
    Some(released("1", 1, Some(Rollout::new().surge(0.0)))),
    released("2", 1, Some(Rollout::new().surge(0.0))),
    Some(replaced(&[(1.0, 1, 0)], &[Contention::Surge]))
)]
fn a_plan_lists_the_copies_of_each_step(#[case] running: Option<Backend>, #[case] next: Backend, #[case] rollout: Option<Outcome<rollouts::Rollout>>) -> Outcome {
    let rollout = rollout.transpose()?;
    Checkout::with_suppliers(&next, async |checkout| {
        if let Some(running) = running {
            let keyed = serde_path_to_error::deserialize(json!({ "release_key": "sealed with the same key" }))?;
            checkout.update(|state| *state = keyed).await?;
            let former = checkout.beside(document(&running)?)?;
            former.settle(&former.inspect().await?).await?;
        }
        let plan = checkout.inspect().await?;
        assert_eq!(plan.rollouts.get(&literal!(Name, "shop")), rollout.as_ref(), "{plan}");
        Ok(())
    })
}

// --- [LOCAL]

#[rstest]
#[case::of_its_service([Interruption::Connections, Interruption::Service, Interruption::None], Interruption::Service)]
#[case::of_connections_beside_queries([Interruption::Queries, Interruption::Connections, Interruption::None], Interruption::Connections)]
fn a_change_of_this_computer_is_the_worst_interruption(#[case] impacts: [Interruption; 3], #[case] worst: Interruption) {
    let effects = impacts.map(|interruption| Effect { action: HostAction::Update, subject: "docker".to_owned(), interruption, .. });
    let planned = stated(Change { address: at("local"), action: Action::Check, reason: Reason::Standing, work: Work::None, .. }, &effects);
    assert_eq!((planned.action, planned.interruption), (Action::Update, worst), "{effects:?}");
}

#[rstest]
#[case::alone(None, None)]
#[case::beside_an_identity_nobody_can_reach(Some(app("desk", node("apps/desk")).resources("login", identity())), Some("`instance:identity-app-desk-login`"))]
fn an_offline_local_plan_keeps_the_independent_database_and_server(#[case] beside: Option<App>, #[case] blocked: Option<&str>) -> Outcome {
    let shop = app("shop", node("apps/shop")).resources("db", postgres());
    let plan = Checkout::declaring(&backend("studio").apps(iter::once(shop).chain(beside)))?.local()?;
    let graph = plan.changes.as_ref().ok_or_else(|| plan.to_string())?;
    let created = graph.changes().filter(|change| change.action == Action::Create).map(|change| change.address.to_string()).collect::<BTreeSet<_>>();
    assert_eq!(["app:shop/database:db", "instance:main-app-shop-db/runtime"].map(|address| created.contains(address)), [true; 2], "{plan}");
    assert!(plan.inventory.notes.contains(&Note::SilentDocker), "{plan}");
    let unresolved = plan.unresolved().map(|cause| (cause.site().map(|at| at.to_string()), cause.class())).collect_vec();
    assert_eq!(unresolved, blocked.map(|site| (Some(site.to_owned()), FailureClass::Refused)).into_iter().collect_vec(), "{plan}");
    Ok(())
}

#[test]
fn a_local_plan_names_the_one_daemon_whose_program_this_computer_lacks() -> Outcome {
    let found = [daemon("found", ["syncd"]), daemon("absolute", ["/opt/sync/syncd"]), daemon("uploaded", ["relayd"]).binary("./bin/relayd")];
    let mut checkout = Checkout::declaring(&backend("studio").local(local().daemons(found.into_iter().chain([daemon("lacking", ["absent"])]))))?;
    fs_err::os::unix::fs::symlink("/bin/sh", checkout.host.home.join("syncd"))?;
    checkout.host.path = checkout.host.home.clone().into_os_string();
    let refused = checkout.local().err().ok_or("a plan for a program that nobody has")?;
    let sites = refused.causes().filter_map(|cause| Some(cause.find::<errors::Refusal>()?.at.to_string()));
    assert_eq!(sites.collect_vec(), ["`daemon:lacking` command[0]"], "{refused}");
    Ok(())
}

#[test]
fn a_schema_nobody_can_read_is_one_failure_of_its_own_database_in_a_local_plan() -> Outcome {
    let (absent, shop) = (app("absent", node("absent")).resources("db", postgres().structure("./sql")), app("shop", node("shop")).resources("db", postgres()));
    let plan = Checkout::declaring(&backend("studio").local(local().instances(instance(ResourceKind::Postgres, "shared"))).apps((absent, shop)))?.local()?;
    let failed = plan.inventory.failures.iter().flat_map(DeploymentError::causes).filter_map(|cause| Some(cause.site()?.subject.to_string()));
    assert_eq!(failed.collect_vec(), ["app:absent/database:db"], "{plan}");
    Ok(())
}

// --- [DRIFT]

#[rstest]
#[case::a_lost_address(fronting(), |state: &mut Snapshot| front(state, |settled| vec![settled]), "address:front", &["address:front"])]
#[case::a_lost_address_under_an_open_change(
    fronting(),
    |state: &mut Snapshot| front(state, |settled| vec![settled.clone(), Request { id: Uuid::nil(), state: record::State::Open(record::Open { .. }), ..settled }]),
    "address:front"
)]
#[case::the_routes_of_an_entrance(studio(environment("production").machines(closed("web"))), |state: &mut Snapshot| carried(state, Carrier::Entrance), "machine:web/ingress")]
#[case::the_routes_between_programs(studio(environment("production").machines(closed("web"))), |state: &mut Snapshot| carried(state, Carrier::ServiceProxy), "machine:web/services")]
#[case::a_daemon_without_its_inputs(syncing(), |_: &mut Snapshot| Ok(()), "daemon:sync")]
fn a_drift_review_cannot_read(#[case] declared: Backend, #[case] recorded: fn(&mut Snapshot) -> Outcome, #[case] address: Address, #[case(default(&[]))] drifted: &[&str]) -> Outcome {
    Checkout::with_suppliers(&declared, async |checkout| {
        checkout.update(recorded).await??;
        let report = checkout.drift().await?;
        let shown = report.differences.keys().filter(|shown| **shown == address).map(ToString::to_string).collect_vec();
        assert_eq!(shown, drifted, "{report}");
        assert!(report.unread.iter().any(|entry| entry.address.as_ref() == Some(&address)), "{report}");
        Ok(())
    })
}

// --- [SELECTION]

#[property_test(config = ProptestConfig::with_cases(8))]
fn a_plan_for_one_app_changes_all_it_includes_and_no_other_record(#[strategy = backends()] drawn: zirbana_placement_tests::Backend, standing: [bool; 4], chosen: Index) {
    let apps = &drawn.document.apps;
    let chosen = chosen.get(apps).id.clone();
    let standing = apps.iter().zip(standing).filter(|(_, stands)| *stands).map(|(app, _)| app.id.clone()).collect::<Apps>();
    let mut is_compared = false;
    let planning = Checkout::with_suppliers(&studio(environment("production").machines(server("vps", vps()))), async |sample| {
        let sample = sample.document.environments.first().and_then(|environment| environment.machines.first()).ok_or("the declared server")?;
        let machines = drawn.environment.machines.iter().map(|machine| zirbana::machine::Machine { capacity: sample.capacity.clone(), connection: sample.connection.clone(), ..machine.clone() });
        let isolated = zirbana::Environment { machines: machines.collect(), zone: None, ingress: None, routes: Vec::new(), containers: Vec::new(), daemons: Vec::new(), ..drawn.environment.clone() };
        let checkout = Checkout::of(Document { hosted: Vec::new(), environments: vec![isolated], ..drawn.document.clone() })?;
        if !standing.is_empty() {
            let Some(former) = checkout.scheduled(&standing).await? else { return Ok(()) };
            checkout.settle(&former).await?;
        }
        let Some(plan) = checkout.scheduled(&[chosen.clone()].into()).await? else { return Ok(()) };
        let (changes, selection) = (plan.changes.as_ref().ok_or_else(|| plan.to_string())?, &plan.selection);
        let included = selection.0.iter().filter_map(|(address, member)| (member.role == Role::Included).then_some(address));
        let is_outside = |address: &&Address| !matches!(address.root(), Segment::Machine(_)) && !included.clone().any(|owner| owner.contains(address));
        let outside = changes.changes().map(|change| &change.address).find(is_outside);
        let left_out = included.clone().filter(|address| address.kind() != Kind::Daemon).find(|wanted| !changes.iter().any(|change| wanted.contains(&change.address)));
        assert_eq!((selection.role(&Address::from(&chosen)), outside, left_out), (Some(Role::Included), None, None), "plan for {chosen} where {standing:?} stand");
        is_compared = true;
        Ok(())
    });
    planning.map_err(|failure| TestCaseError::fail(failure.to_string()))?;
    prop_assume!(is_compared, "apps that call each other stand on separate machines");
}

// --- [ENTRANCES]

#[rstest]
#[case::ordered_first(&[], Action::Create)]
#[case::ordered_before_another_name_came(&["admin.example.com"], Action::Update)]
fn a_preview_has_one_certificate_for_all_its_names_whichever_app_an_apply_takes(#[case] standing: &[&str], #[case] want: Action, #[values(&[], &["app:web"])] chosen: &[&str]) -> Outcome {
    let [(admin, inside), (web, page)] = ["admin", "web"].map(|name| {
        let served = app(name, image(served_image(name))).processes("serve", Process::new().port(8080));
        let named = route(served.select("serve")).subdomain(name);
        (served, named)
    });
    let edge = server("vps", vps());
    let entrance = ingress(&edge).certificates(acme("ops@example.com").challenge(Challenge::dns()));
    let production = environment("production").zone(cloudflare::zone("example.com")).machines(edge).ingress(entrance).routes((inside, page));
    Checkout::with_suppliers(&studio(production).apps((admin, web)), async |mut checkout| {
        checkout.document.environments.iter_mut().for_each(|environment| environment.preview = true);
        let claim = checkout.preview(&checkout.environment).await?;
        for name in standing {
            let mut state = Snapshot::default();
            issue(&mut state, name)?;
            claim.set(format!("route:{name}").parse()?, Some(state)).await?;
        }
        claim.release().await?;
        let plan = checkout.planned(&chosen.iter().map(|app| app.parse()).collect::<Result<Apps, _>>()?).await?;
        let ordered = plan.changes.iter().flat_map(|graph| graph.iter()).filter(|change| change.address.root().try_as_route_ref().is_some() && change.address.kind() == Kind::Certificate);
        assert_eq!(ordered.map(|change| (change.address.to_string(), change.action)).collect_vec(), [("route:admin.example.com/certificate".to_owned(), want)], "{plan}");
        Ok(())
    })
}

#[test]
fn an_entrance_installs_a_certificate_that_the_same_apply_orders() -> Outcome {
    const ENTRANCE: &str = "machine:vps/ingress";
    Checkout::with_suppliers(&publishing(Challenge::dns(), &["www"]), async |checkout| {
        checkout.complete(ENTRANCE).await?;
        let next = checkout.step(ENTRANCE).await?;
        assert_eq!((next.action, next.reason), (Action::Update, Reason::Required("route:www.example.com/certificate".to_owned())));
        Ok(())
    })
}

#[test]
fn a_plan_names_the_time_in_which_a_certificate_needs_an_apply() -> Outcome {
    Checkout::with_suppliers(&publishing(Challenge::dns(), &["www"]), async |checkout| {
        let (address, record) = ("route:www.example.com/certificate".parse::<Address>()?, certified("www.example.com")?);
        let IssuedCertificate { fingerprint, expires, .. } = record.outputs_of::<CertificateRequest>().cloned().ok_or("the certificate")?;
        let at = expires - SignedDuration::from_hours(48);
        checkout
            .update(|state| (state.records.insert(address.clone(), record), state.renewals.insert(address, Renewal { fingerprint, at, ask_again: at, basis: Basis::Window { explanation: None } })))
            .await?;
        let plan = checkout.inspect().await?;
        let certificates = BTreeMap::from([("www.example.com".parse()?, RenewalWindow { from: at, until: expires })]);
        assert!(plan.inventory.notes.contains(&Note::CertificateRenewals { certificates, is_attended: false }), "{plan}");
        Ok(())
    })
}
