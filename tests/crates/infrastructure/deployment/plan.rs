use core::assert_matches;
use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use http::{Method, StatusCode};
use ipnet::Ipv4Net;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::{nebts, nev};
use proptest::prelude::ProptestConfig;
use proptest::sample::Index;
use proptest::test_runner::TestCaseError;
use proptest::{prop_assume, property_test};
use rstest::rstest;
use serde_json::{Map, Value};
use tempfile::TempDir;
use uuid::Uuid;
use zirbana::declaration::Lookup;
use zirbana::errors::{Site, Subject};
use zirbana::reference::{Address, Kind, Producer, Segment};
use zirbana::resource::connection::Encoding;
use zirbana::route::{Route, Target};
use zirbana::values::View;
use zirbana::{Document, literal};
use zirbana_accounts_tests::{Cloud, Outcome, reply};
use zirbana_certificates::{Authority, Domain, Scope, SubjectName};
use zirbana_compute::addresses;
use zirbana_declarations::{
    App, AppResourcesValue, Backend, BootDisk, Capacity, Challenge, Disk, Environment, HostedService, Instance, Machine, MachineConnection, Postgres, Process, ProgramFile, Property, Replicas,
    ResourceKind, Rollout, Unnamed, Visibility,
};
use zirbana_declarations::{
    acme, app, backend, bucket, cluster, container, daemon, disk, disk_kind, dockerfile, environment, external_zone, identity, image, ingress, instance, join, json, kubernetes, local,
};
use zirbana_declarations::{aws, azure, cloudflare, digitalocean, google, neon, tailscale};
use zirbana_declarations::{
    machine, machine_pool, nfs_export, node, output, override_, place, postgres, python, queue, reserved_address, route, secret, shared_filesystem, ssh_agent, stream, subnet, tree, volume, vpc,
    wireguard,
};
use zirbana_deployment::RenewalWindow;
use zirbana_deployment::changes::comparison::{Field, Reading};
use zirbana_deployment::continuity::ArchiveError;
use zirbana_deployment::definition::Language;
use zirbana_deployment::definition::disclosure::Kept;
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::Run;
use zirbana_deployment::machines::hosts::Provision;
use zirbana_deployment::plan::inventory::Inventory;
use zirbana_deployment::plan::notes::{self, Note, Remedy};
use zirbana_deployment::plan::report::local::{Effect, guest, stated};
use zirbana_deployment::plan::report::{PartialPlan, Plan};
use zirbana_deployment::plan::rollouts::{self, Contention, Replacement, Step, VersionCopies};
use zirbana_deployment::plan::values::State;
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::work::certificates::{CertificateRequest, IssuedCertificate, Issuer, KeyMaterial, RenewalSchedule};
use zirbana_deployment::state::work::continuity::Data;
use zirbana_deployment::state::work::meshes::{ConnectedMesh, MeshConfiguration};
use zirbana_deployment::state::work::networks::{NetworkDetails, NetworkPart};
use zirbana_deployment::state::work::routes::{Carrier, Publication, Routes, Version};
use zirbana_deployment::state::work::sessions::HostAction;
use zirbana_deployment::state::work::storage::ReservedAddress;
use zirbana_deployment::state::work::{Infrastructure, Work};
use zirbana_deployment::{DeploymentError, Failure, FailureClass, SuggestedCall};
use zirbana_docker::Resource;
use zirbana_docker::projects::plan;
use zirbana_docker::projects::replacement::Handover;
use zirbana_managed_databases::servers::Source;
use zirbana_placement::selection::{self, Role};
use zirbana_placement::{PlacementConflict, PlanError};
use zirbana_placement_tests::{backends, changed, deployed, observed, solved};
use zirbana_postgres::PostgresError;
use zirbana_postgres::databases::Refusal;
use zirbana_project_tests::document;
use zirbana_provisioning::graph::{Action, Change, DataEffect, Graph, Interruption, Reason, Wait};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{self, Record, Request};
use zirbana_reachability::paths::Encryption;
use zirbana_reverse_proxy::traefik::RouteState;
use zirbana_rollouts::copies::Weight;
use zirbana_state::records::Revision;
use zirbana_virtual_networks::resources::Network;

use crate::definition::evaluated;
use crate::entrances::carried;
use crate::environments::{Checkout, OWNER, bought, host, object, request, runtime, served_image, standing};
use crate::filesystems::filestore;
use crate::suppliers::{VIRTUAL_MACHINE, suppliers, vps};
use crate::{closed, server, supplied};

// --- [VALUES] --------------------------------------------------------------------------

const OFFICE: &str = "203.0.113.0/24";

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DEFINITIONS]

fn studio(production: Environment) -> Backend { backend("studio").environments(production) }

fn signed_in(name: &str, capacity: impl Into<Capacity>) -> Machine { machine(name, capacity).connection(MachineConnection::new().user("deploy").identity(ssh_agent())) }

fn database(hosted: impl Into<HostedService>) -> Instance { instance(ResourceKind::Postgres, "main").major(18).hosted(hosted) }

fn trusting(path: &str) -> Backend {
    let search = container("search", served_image("search")).files(path, "x");
    studio(environment("production").machines(closed("web")).instances(database(digitalocean::postgres("nyc3", "db-s-2vcpu-4gb"))).containers(search))
}

fn syncing() -> Backend {
    let web = app("web", node("web")).processes("web", Process::new().port(8080));
    let client = app("client", node("client")).resources("api", &web);
    let sync = daemon("sync", ["/bin/sync"]).env("URL", join!(web.select("web").url(), "/sync"));
    let edge = closed("web");
    studio(environment("production").machines(&edge).zone(external_zone("example.com")).ingress(ingress(&edge)).daemons(sync)).apps((web, client))
}

fn linking() -> Backend {
    let api = app("api", node("api")).processes("web", Process::new().port(8080)).processes("admin", Process::new().port(8081));
    let [web, admin] = ["web", "admin"].map(|process| api.select(process));
    let site = app("site", node("site").env("PUBLIC_API", web.public_url()).env("ADMIN", admin.public_url()));
    let (edge, routes) = (closed("web"), (route(web), route(admin).subdomain("admin").visibility(Visibility::Private)));
    studio(environment("production").machines(&edge).zone(external_zone("example.com")).ingress(ingress(&edge)).routes(routes)).apps((api, site))
}

fn owned_by(owner: &str) -> Backend {
    let files = volume("files").owner(owner).mode("0770");
    studio(environment("production").machines(server("vps", vps())).containers(container("reader", served_image("reader")).mounts("/files", &files)).volumes(files))
}

fn keeping(declare: fn(Disk) -> Disk) -> Backend {
    let web = machine("web", google::compute("shop", "us-east1-b", "e2-small"));
    studio(environment("production").machines(&web).disks(declare(disk("data", &web))))
}

fn extending(extension: &str) -> Backend {
    let shop = app("shop", node("apps/shop")).resources("db", postgres().extensions(extension));
    studio(environment("production").machines(server("vps", vps())).instances(database(aws::rds("us-east-1", "db.t4g.micro")))).apps(shop)
}

fn autoscaled(admits: Option<&[&str]>) -> Backend {
    let neon = neon::postgres("aws-eu-central-1", neon::Autoscaling::new(0.25, 2.0));
    studio(environment("production").instances(database(admits.into_iter().fold(neon, |neon, ranges| neon.admits(ranges.iter().copied())))))
}

fn clustered(egress: &[&str]) -> Backend {
    let shop = app("shop", node("apps/shop")).resources("db", postgres());
    let east = cluster("east", kubernetes().egress(egress.iter().copied()));
    studio(environment("production").place(place(&shop).on(&east)).clusters(east).instances(database(digitalocean::postgres("nyc3", "db-s-2vcpu-4gb")))).apps(shop)
}

fn storing(is_public: bool) -> Backend {
    let shop = app("shop", node("apps/shop")).resources("media", bucket(Unnamed).public(is_public));
    studio(environment("production").machines(server("vps", vps()))).apps(shop)
}

fn building(machines: &[&str]) -> Backend {
    let shop = app("shop", dockerfile("apps/shop/Dockerfile")).processes("web", Process::new());
    let machines = machines.iter().map(|name| server(name, vps()));
    studio(environment("production").machines(machines).place(place(shop.select("web")).replicas(Replicas::each()))).apps(shop)
}

fn grouped(security_groups: &[&str]) -> Backend { studio(environment("production").instances(database(aws::rds("us-east-1", "db.t4g.micro").security_groups(security_groups.iter().copied())))) }

fn launching(image: &str) -> google::Compute {
    let image = format!("projects/debian-cloud/global/images/family/{image}");
    google::compute("shop", "us-east1-b", "e2-small").launch(google::Launch::new(image).network("global/networks/default").external_ip(true))
}

fn attaching(disks: [&str; 2]) -> Environment {
    let web = machine("web", digitalocean::droplet("s-1vcpu-1gb").region("nyc3"));
    let disks = disks.map(|name| disk(name, &web).size("10GiB").detached(true));
    environment("production").machines(web).disks(disks)
}

pub(crate) fn media(size: &str) -> Environment {
    let filestore = google::filestore("shop", google::Location::region("europe-west3")).size(size).network("projects/shop/global/networks/default");
    environment("production").shared_filesystems(shared_filesystem("media", filestore))
}

fn relocated() -> Environment { environment("production").shared_filesystems(["media", "archive"].map(|name| shared_filesystem(name, nfs_export("nas.example.com:/media")))) }

fn networked() -> Environment { environment("production").networks(vpc("office", "10.30.0.0/16").provider(digitalocean::vpc("fra1"))) }

fn resized(server: &str) -> Environment { environment("production").machines(machine("web", google::compute("shop", "us-east1-b", "n2-standard-4")).adopt(server)) }

fn released(version: &str, copies: u16, rollout: Option<Rollout>) -> Backend {
    let shop = app("shop", image(served_image("shop"))).env("VERSION", version).processes("web", Process::new());
    let production = environment("production").machines(server("vps", vps())).place(place(shop.select("web")).replicas(copies));
    studio(production.overrides(rollout.map(|rollout| override_(&shop).rollout(rollout)))).apps(shop)
}

fn milling(serves: &str, call: Process, settle: fn(Environment) -> Environment) -> Backend {
    let mill = app("mill", image(served_image("mill"))).processes("grind", Process::new().port(8080));
    let web = app("web", image(served_image("web"))).resources("db", postgres()).resources("mill", mill.select("grind")).processes("call", call);
    let [front, data, on] = ["front", "data", serves].map(|name| server(name, vps()));
    let rows = instance(ResourceKind::Postgres, "rows").serves(&web);
    let places = [place(web.select("call")).on(&front), place(mill.select("grind")).on(&on), place(&rows).on(&on)];
    let network = vpc("main", "10.20.0.0/16").subnets(subnet("10.20.1.0/24").machines((&front, &data)));
    studio(settle(environment("production").machines((front, data)).networks(network).instances(rows).place(places))).apps((web, mill))
}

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

// --- [REVIEWS]

fn reviewed(chosen: Address) -> Outcome<Plan> {
    let (worker, shop) = (app("worker", python("apps/worker")), app("shop", node("apps/shop")).processes("web", Process::new().port(3000)));
    let document = document(&studio(environment("production").machines(closed("web"))).apps((worker, shop)))?;
    let environment = document.environments.first().ok_or("the production environment")?;
    let choosing = |chosen| selection::Change { chosen: Some(nebts![chosen]), .. };
    let before = changed(&document, environment, choosing("app:worker".parse()?), observed(environment))?;
    let placement = changed(&document, environment, choosing(chosen), deployed(&before, observed(environment)))?;
    let view = View { document: &document, environment: Some(environment) };
    Ok(Plan { selection: placement.selection.clone(), choices: placement.choices.clone(), ..Plan::new(view, &placement.intent) })
}

fn planned(declared: &Backend, judge: impl FnOnce(&Plan) -> Outcome) -> Outcome { Checkout::with_suppliers(declared, async |checkout| judge(&checkout.inspect().await?)) }

impl Checkout {
    pub(crate) async fn step(&self, address: &str) -> Outcome<Change<Infrastructure>> {
        let (plan, address) = (self.inspect().await?, address.parse::<Address>()?);
        let step = plan.graph.as_ref().and_then(|Kept(changes)| changes.find(&address)).cloned();
        Ok(step.ok_or_else(|| plan.to_string())?)
    }

    async fn complete(&self, address: &str) -> Outcome {
        let Change { action, work, .. } = self.step(address).await?;
        self.place(address, Request { action, work, ..Request::completed((), ()) }).await
    }
}

fn unrouted() -> Outcome<Note> { Ok(Note::UnroutedBucket { bucket: "app:shop/bucket:media".parse()?, machine: "machine:vps".parse()? }) }

fn unsaved() -> Outcome<Note> { Ok(Note::UnsavedImages { machine: "machine:vps".parse()?, apps: ["app:shop".parse()?].into() }) }

fn admitting(admission: notes::Admission) -> Outcome<Note> { Ok(Note::Admission { server: "instance:main".parse()?, admission }) }

fn listed(source: Source) -> notes::Admission { notes::Admission::Listed { sources: [source].into(), awaited: BTreeSet::new(), removed: BTreeSet::new(), adopts: false } }

fn tailnet(state: &mut Snapshot) -> Outcome {
    let former = document(&studio(environment("production")).mesh(tailscale::tailnet("example.org").credential("OFFICE")))?.mesh.ok_or("the former mesh")?;
    state.place(&Segment::Mesh(OWNER).into(), Request::completed(MeshConfiguration::Account(former), ConnectedMesh::Rules(BTreeMap::new())));
    Ok(())
}

fn office(state: &mut Snapshot, account: &str) -> Outcome {
    state.place(&"network:office".parse()?, standing::<NetworkPart>(bought(object::<Network>(Some(account), "vpc-1"), NetworkDetails { .. })));
    Ok(())
}

fn front(state: &mut Snapshot, requests: impl FnOnce(Request<Infrastructure>) -> Vec<Request<Infrastructure>>) -> Outcome {
    let (ip, address) = ("203.0.113.7", "address:front".parse()?);
    let settled = standing::<ReservedAddress>(bought(object::<addresses::Address>(Some("token"), ip), Some(ip.parse()?)));
    requests(settled).into_iter().for_each(|request| state.place(&address, request));
    Ok(())
}

fn replaced(steps: &[(f64, usize, usize)], contentions: &[Contention]) -> Outcome<rollouts::Rollout> {
    let web = literal!(Name, "web");
    let steps = steps.iter().map(|&(weight, candidate, stable)| Ok(Step { weight: Weight::try_from(weight)?, copies: [(web.clone(), VersionCopies { candidate, stable })].into(), undecided: None }));
    let interrupted = Some((web.clone(), contentions.iter().cloned().collect::<BTreeSet<_>>())).filter(|(_, contentions)| !contentions.is_empty());
    Ok(rollouts::Rollout::Replacement(Replacement { steps: steps.collect::<Outcome<_>>()?, bake: None, interrupted: interrupted.into_iter().collect(), conflicts: BTreeMap::new() }))
}

async fn settle(checkout: &Checkout, plan: &Plan) -> Outcome {
    let Some(Kept(changes)) = &plan.graph else { return Err(plan.to_string().into()) };
    let recorded = changes.changes().filter(|change| change.recorded);
    let requests = recorded.map(|change| (change.address.clone(), Request { action: change.action, work: change.work.clone(), ..Request::completed((), ()) })).collect_vec();
    Ok(checkout.update(|state| requests.into_iter().for_each(|(address, request)| state.place(&address, request))).await?)
}

async fn scheduled(checkout: &Checkout, apps: &Apps) -> Outcome<Option<Plan>> {
    let plan = checkout.planned(apps).await?;
    let is_apart = |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Unreachable { .. } | PlacementConflict::Count { .. });
    match plan.inventory.unscheduled.as_ref().and_then(DeploymentError::find) {
        Some(PlanError::Conflicts(conflicts)) if conflicts.iter().all(is_apart) => Ok(None),
        _ => Ok(Some(plan)),
    }
}

fn changed_guest<const COUNT: usize>(change: fn(Map<String, Value>) -> zirbana_lima::Change, settings: [(&str, Value); COUNT]) -> Vec<Effect> {
    guest(false, Some(&change(settings.map(|(name, value)| (name.to_owned(), value)).into_iter().collect())), &[], &[])
}

// --- [CERTIFICATES]

pub(crate) fn certified(name: &str) -> Outcome<Record<Infrastructure>> {
    let (at, names) = (Timestamp::now(), nebts![name.parse::<SubjectName>()?]);
    let validity = at..=at + SignedDuration::from_hours(90 * 24);
    let certificate = Authority::new("ca", nebts![Scope::from("example.com".parse::<Domain>()?)], &validity)?.issue(&names, &validity)?;
    let work = CertificateRequest { issuer: Issuer::Public { directory: "https://ca.example/directory".to_owned(), profile: None } };
    let issued = IssuedCertificate { names, fingerprint: certificate.fingerprint(), expires: *certificate.validity.end() };
    let outputs = Outputs::confidential::<CertificateRequest>(issued, KeyMaterial::Issued(certificate));
    Ok(Record { current: Some(Request { outcome: Some(record::Outcome { at, result: Ok(outputs) }), ..request(Action::Create, work) }), .. })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REVIEW]

#[rstest]
#[case::unrelated("app:shop", &[])]
#[case::selected("app:worker", &["`app:worker/process:web`"])]
fn a_missing_entry_blocks_only_the_plan_that_deploys_its_app(#[case] chosen: Address, #[case] want: &[&str]) -> Outcome {
    let plan = reviewed(chosen)?;
    assert_eq!(plan.unresolved().filter_map(|unresolved| Some(unresolved.at?.to_string())).collect_vec(), want, "{plan}");
    Ok(())
}

#[test]
fn a_plan_withholds_text_and_tells_a_known_value_from_a_private_one_and_one_yet_to_come() -> Outcome {
    let vps = server("vps", vps());
    let sync = daemon("sync", ["/bin/sync"]).env("HOST", vps.host()).env("MODE", "value withheld").env("RETRIES", 3).env("TOKEN", secret("SYNC_TOKEN"));
    let search = container("search", served_image("search")).env("ACCESS", json(tree!({ "token": "value withheld" })));
    let search = search.files("/etc/search/token", ProgramFile::new("value withheld").owner("search"));
    let shop = app("shop", image(served_image("shop"))).settings("banner", "value withheld").files("/etc/shop/banner", "value withheld").processes("web", Process::new());
    let production = environment("production").machines(vps).daemons(sync.files("/etc/sync/token", secret("SYNC_TOKEN"))).containers(search);
    planned(&studio(production.overrides(override_(&shop).settings("banner", "value withheld"))).apps(shop), |plan| {
        let inputs = plan.inputs.get(&"daemon:sync".parse()?).ok_or("the variables of the daemon")?;
        let states = inputs.variables.iter().chain(&inputs.files).map(|(name, input)| (name.as_str(), input.description.encoding, input.state.clone())).collect_vec();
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
    })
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
const staging = environment("staging", machine("preview", ssh({ host: "203.0.113.7" })), volume("data"), volume("logs"));
export default backend("studio", staging, environment("production", machine("main", ssh({ host: "203.0.113.8" })), data, logs));
"#,
    )?;
    let definition = evaluated(&host)?;
    let document = definition.document();
    let environment = document.environments.find(&production).ok_or("production")?;
    let [data, logs] = ["volume:data", "volume:logs"].try_map(str::parse::<Address>)?;
    let refused = zirbana::errors::Refusal { related: Box::new([logs.into()]), ..Site::from(data).refuse("insufficient space") };
    let mut inventory = Inventory::default();
    inventory.unscheduled = Some(refused.clone().into());
    inventory.failures.extend([DeploymentError::reported(FailureClass::Unavailable, "no answer"), ArchiveError::Missing(Box::new(Data::KeyValue(production.clone().into()))).into()]);
    let placement = solved(document, environment, observed(environment))?;
    let partial = Plan { inventory: Box::new(inventory), ..Plan::new(View { document, environment: Some(environment) }, &placement.intent) };
    let run = Run::new("plan", host.started);
    let locating = async |failure: DeploymentError| {
        let answered = definition.operate(&run, &host, &production, async |_| Err::<(), _>(failure)).await;
        answered.err().map(|failure| Failure::<Value>::from_error(&failure, None)).ok_or("a refused operation succeeded")
    };
    let (partial, shared) = (PartialPlan(Box::new(partial)).into(), Arc::new(DeploymentError::from(refused)).into());
    let [partial, shared] = runtime()?.block_on(async { [locating(partial).await, locating(shared).await] });
    let (partial, shared) = (partial?, shared?);
    let lines = |failure: &Failure<Value>| {
        let written = failure.diagnostics.iter().filter_map(|diagnostic| Some(iter::once(diagnostic.position.as_ref()?).chain(&diagnostic.related)));
        written.flatten().map(|at| (at.file.clone(), at.line.get())).collect_vec()
    };
    assert_eq!([lines(&partial), lines(&shared)], [(); 2].map(|()| vec![(file.into(), 2), (file.into(), 3)]), "{partial:?} {shared:?}");
    assert_matches!(partial.next.as_deref(), Some(SuggestedCall::BackupList(arguments)) if arguments.environment == production);
    Ok(())
}

#[rstest]
#[case::a_file_at_the_path_of_a_certificate_authority(trusting("/etc/ssl/authorities/main.pem"), "`container:search` files./etc/ssl/authorities/main.pem", true)]
#[case::a_file_beside_that_path(trusting("/etc/ssl/main.pem"), "`container:search` files./etc/ssl/main.pem", false)]
#[case::the_fixed_port_of_a_process_that_a_route_leads_to(syncing(), "`daemon:sync` env.URL.join.parts[0]", true)]
#[case::the_public_url_of_a_private_route(linking(), "`app:site` source.node.env.ADMIN", true)]
#[case::the_public_url_of_a_public_route(linking(), "`app:site` source.node.env.PUBLIC_API", false)]
#[case::an_owner_whose_number_each_image_decides(owned_by("www-data"), "`volume:files`", true)]
#[case::a_group_whose_number_each_image_decides(owned_by("1000:staff"), "`volume:files`", true)]
#[case::an_owner_and_a_group_by_number(owned_by("1000:1001"), "`volume:files`", false)]
#[case::another_kind_for_a_disk_that_exists(keeping(|disk| disk.adopt("data").kind(disk_kind("pd-ssd")).detached(true)), "`disk:data`", true)]
#[case::the_kind_a_disk_has(keeping(|disk| disk.adopt("data").kind(disk_kind("pd-standard")).detached(true)), "`disk:data`", false)]
#[case::an_existing_disk_that_nobody_attached(keeping(|disk| disk.existing("data")), "`disk:data/attachment`", true)]
#[case::an_extension_that_rds_lacks(extending("age"), "`instance:main`", true)]
#[case::an_extension_that_rds_lists(extending("vector"), "`instance:main`", false)]
#[case::ranges_that_the_organization_cannot_restrict_at_neon(autoscaled(Some(&[OFFICE])), "`instance:main`", true)]
#[case::its_own_machines_alone_at_neon(autoscaled(Some(&[])), "`instance:main`", true)]
#[case::every_address_at_neon(autoscaled(None), "`instance:main`", false)]
#[case::a_cluster_that_names_no_range_for_its_database(clustered(&[]), "`instance:main`", true)]
#[case::a_cluster_that_names_its_ranges(clustered(&[OFFICE, "2001:db8::/32"]), "`instance:main`", false)]
#[case::a_former_mesh_without_its_login(studio(environment("production")), "`mesh:00000000-0000-0000-0000-000000000007`", true, tailnet)]
#[case::a_former_mesh_without_its_login_beside_the_next(
    studio(environment("production").mesh(wireguard::network().range("10.77.0.0/24"))),
    "`mesh:00000000-0000-0000-0000-000000000007`",
    true,
    tailnet
)]
#[case::a_network_of_another_account(studio(networked()), "`network:office`", true, |state: &mut Snapshot| office(state, "another"))]
#[case::a_network_of_its_own_account(studio(networked()), "`network:office`", false, |state: &mut Snapshot| office(state, "token"))]
#[case::another_source_for_a_shared_filesystem(studio(relocated()), "`shared-filesystem:media`", true, filestore)]
#[case::any_source_for_a_new_filesystem_beside_it(studio(relocated()), "`shared-filesystem:archive`", false, filestore)]
#[case::a_pool_whose_key_nobody_has(studio(environment("production").machine_pools(machine_pool("burst", vps(), 2))), "`machine:burst-1`", true)]
fn a_plan_refuses(#[case] declared: Backend, #[case] site: &str, #[case] is_refused: bool, #[case(default(|_: &mut Snapshot| Ok(())))] recorded: fn(&mut Snapshot) -> Outcome) -> Outcome {
    Checkout::with_suppliers(&declared, async |checkout| {
        checkout.update(recorded).await??;
        let plan = checkout.inspect().await?;
        let mut refusals = plan.unresolved().filter(|unresolved| unresolved.class == FailureClass::Refused).filter_map(|refusal| refusal.at);
        assert_eq!(refusals.any(|at| at.to_string() == site), is_refused, "{plan}");
        Ok(())
    })
}

#[test]
fn a_refused_filesystem_holds_no_app_back_that_never_mounts_it() -> Outcome {
    let shop = app("shop", image(served_image("shop"))).processes("web", Process::new());
    let beside = studio(relocated().machines(server("vps", vps()))).apps(shop);
    Checkout::with_suppliers(&beside, async |checkout| {
        checkout.update(filestore).await??;
        let (is_partial, step) = (checkout.inspect().await?.is_partial(), checkout.step("app:shop/process:web").await?);
        assert_eq!((is_partial, step.action), (true, Action::Create), "{step}");
        Ok(())
    })
}

#[rstest]
#[case::nobody_reaches_a_public_bucket(storing(true), unrouted(), true)]
#[case::nothing_of_a_private_bucket(storing(false), unrouted(), false)]
#[case::a_lost_machine_takes_the_only_images_along(building(&["vps"]), unsaved(), true)]
#[case::nothing_where_two_machines_hold_them(building(&["vps", "box"]), unsaved(), false)]
#[case::nothing_where_a_registry_holds_them(building(&["vps"]).registry("127.0.0.1:1/shop"), unsaved(), false)]
#[case::the_default_group_reaches_a_new_rds_server(grouped(&[]), admitting(notes::Admission::DefaultSecurityGroup), true)]
#[case::its_own_group_alone_reaches_a_new_rds_server(grouped(&["sg-0a1b2c3d"]), admitting(listed(Source::SecurityGroup("sg-0a1b2c3d".to_owned()))), true)]
#[case::the_ranges_of_a_cluster_reach_its_database(
    clustered(&[OFFICE, "2001:db8::/32"]),
    admitting(listed(Source::Network(Ipv4Net::new_assert(Ipv4Addr::new(203, 0, 113, 0), 24).into()))),
    true
)]
fn a_plan_says_that(#[case] declared: Backend, #[case] note: Outcome<Note>, #[case] is_said: bool) -> Outcome {
    let note = note?;
    planned(&declared, |plan| {
        assert_eq!(plan.inventory.notes.contains(&note), is_said, "{plan}");
        Ok(())
    })
}

#[test]
fn a_plan_says_that_a_machine_answers_what_its_own_security_groups_admit() -> Outcome {
    let [db, web] = [("db", None), ("web", Some("sg-1"))].map(|(name, group)| {
        let launch = aws::Launch::new("ami-1").security_groups(group);
        signed_in(name, aws::ec2("t3.small", "us-east-1").launch(launch))
    });
    let network = vpc("main", "10.0.0.0/16").provider(aws::vpc("us-east-1")).operators("203.0.113.7/32");
    let network = network.subnets(subnet("10.0.0.0/24").location("us-east-1a").machines((&db, &web)));
    planned(&studio(environment("production").machines((db, web)).networks(network)), |plan| {
        let observed = plan.inventory.connectivity.get(&literal!(Name, "main")).ok_or_else(|| plan.to_string())?;
        assert_eq!(observed.guarded, BTreeMap::from([(literal!(Name, "web"), vec!["sg-1".parse()?])]), "{plan}");
        Ok(())
    })
}

#[rstest]
#[case::over_an_open_network("data", |production: Environment| production, &[("app:mill/process:grind", Encryption::None), ("instance:rows", Encryption::Tls)])]
#[case::over_a_mesh(
    "data",
    |production: Environment| production.mesh(wireguard::network().range("10.77.0.0/24")),
    &[("app:mill/process:grind", Encryption::Mesh), ("instance:rows", Encryption::Mesh)]
)]
#[case::within_one_machine("front", |production: Environment| production, &[])]
fn a_plan_says_how_a_program_reaches_each_server_and_what_nothing_encrypts(#[case] serves: &str, #[case] network: fn(Environment) -> Environment, #[case] reached: &[(&str, Encryption)]) -> Outcome {
    planned(&milling(serves, Process::new(), network), |plan| {
        let paths = plan.inventory.paths.iter().map(|path| (path.caller.to_string(), path.server.to_string(), path.encryption)).collect::<BTreeSet<_>>();
        assert_eq!(paths, reached.iter().map(|&(server, encryption)| ("app:web/process:call".to_owned(), server.to_owned(), encryption)).collect(), "{plan}");
        let servers = reached.iter().filter(|(_, encryption)| *encryption == Encryption::None).map(|(server, _)| server.parse()).collect::<Result<BTreeSet<_>, _>>()?;
        let warned = (!servers.is_empty()).then(|| Outcome::Ok(Note::UnencryptedPath { from: "machine:front".parse()?, to: "machine:data".parse()?, servers, remedy: Remedy::Declaration }));
        let notes = plan.inventory.notes.iter().filter(|note| matches!(note, Note::UnencryptedPath { .. })).cloned().collect_vec();
        assert_eq!(notes, warned.transpose()?.as_slice(), "{plan}");
        Ok(())
    })
}

#[test]
fn a_program_that_reads_the_url_of_a_private_route_waits_for_its_certificate_and_reaches_the_entrance_over_tls() -> Outcome {
    const SHOP: &str = "route:shop.internal";
    let routed = |production: Environment| {
        let grind = app("mill", image(served_image("mill"))).select("grind");
        production.zone(external_zone("shop.internal")).ingress(ingress(server("data", vps()))).routes(route(grind).visibility(Visibility::Private))
    };
    planned(&milling("data", Process::new().env("SHOP", output(SHOP, Property::Url)), routed), |plan| {
        let paths = plan.inventory.paths.iter().filter(|path| path.server.to_string() == SHOP).map(|path| (path.caller.to_string(), path.encryption));
        assert_eq!(paths.collect_vec(), [("app:web/process:call".to_owned(), Encryption::Tls)], "{plan}");
        let [caller, certificate] = ["app:web/release", "route:shop.internal/certificate"].try_map(str::parse::<Address>)?;
        let waits = plan.changes.iter().filter_map(|graph| graph.waits().get(&caller)?.get(&certificate).cloned());
        assert_eq!(waits.collect_vec(), [Wait::Success], "{plan}");
        Ok(())
    })
}

#[rstest]
#[case::objects_get_an_age("bucket", bucket(Unnamed).into(), bucket(Unnamed).expire("30d").into(), true)]
#[case::objects_expire_sooner("bucket", bucket(Unnamed).expire("30d").into(), bucket(Unnamed).expire("7d").into(), true)]
#[case::objects_expire_later("bucket", bucket(Unnamed).expire("7d").into(), bucket(Unnamed).expire("30d").into(), false)]
#[case::objects_no_longer_expire("bucket", bucket(Unnamed).expire("30d").into(), bucket(Unnamed).into(), false)]
#[case::objects_get_a_lock("bucket", bucket(Unnamed).into(), bucket(Unnamed).lock(true).into(), false)]
#[case::objects_lose_their_lock("bucket", bucket(Unnamed).lock(true).into(), bucket(Unnamed).into(), true)]
#[case::records_leave_before_the_default_week("stream", stream().into(), stream().keep("3d").into(), true)]
#[case::records_stay_longer("stream", stream().keep("3d").into(), stream().keep("9d").into(), false)]
#[case::records_get_a_size("stream", stream().keep("9d").into(), stream().keep("9d").size("2GB").into(), true)]
#[case::records_get_a_smaller_size("stream", stream().size("2GB").into(), stream().size("1GB").into(), true)]
#[case::records_return_to_the_default_week("stream", stream().keep("9d").into(), stream().into(), true)]
#[case::jobs_leave_before_the_default_week("queue", queue(Unnamed).into(), queue(Unnamed).keep("3d").into(), true)]
#[case::jobs_stay_longer("queue", queue(Unnamed).keep("3d").into(), queue(Unnamed).keep("9d").into(), false)]
fn a_plan_says_when_another_policy_deletes_what_a_bucket_stream_or_queue_holds(
    #[case] kind: &str,
    #[case] held: AppResourcesValue,
    #[case] stated: AppResourcesValue,
    #[case] deletes: bool,
    #[values(None, Some(postgres()))] beside: Option<Postgres>,
) -> Outcome {
    let declaring = |policy: AppResourcesValue| {
        let web = beside.iter().fold(app("web", node("apps/web")).resources("held", policy), |web, database| web.resources("db", database));
        studio(environment("production").machines(server("vps", vps()))).apps(web)
    };
    Checkout::with_suppliers(&declaring(held), async |checkout| {
        let address = format!("app:web/{kind}:held");
        checkout.complete(&address).await?;
        let next = checkout.beside(document(&declaring(stated))?)?.step(&address).await?;
        assert_eq!(next.data == DataEffect::Deleted, deletes, "{next}");
        Ok(())
    })
}

// --- [ORDERS]

#[rstest]
#[case::a_server(environment("production").machines(server("vps", vps())), &[("machine:vps", Action::Create, true)])]
#[case::no_server_of_a_pool(environment("production").machine_pools(machine_pool("burst", vps(), 2).connection(MachineConnection::new().identity(ssh_agent()))), &[])]
#[case::no_server_of_a_pool_whose_key_nobody_has(environment("production").machine_pools(machine_pool("burst", vps(), 2)), &[])]
#[case::a_server_with_a_boot_disk_of_a_stated_size(
    environment("production").machines(signed_in("vps", launching("trixie")).boot(BootDisk::new("10GiB"))),
    &[("machine:vps", Action::Create, true)]
)]
#[case::a_server_with_a_boot_disk_of_the_size_of_its_image(environment("production").machines(signed_in("vps", launching("debian-13"))), &[("machine:vps", Action::Create, true)])]
#[case::a_server_whose_image_nobody_can_read(environment("production").machines(signed_in("vps", launching("trixie"))), &[("machine:vps", Action::Create, false)])]
#[case::a_shared_filesystem(media("1TiB"), &[("shared-filesystem:media", Action::Create, true)])]
#[case::a_zone_that_exists(environment("production").zone(cloudflare::zone("example.com").adopt("shop")), &[("zone:example.com", Action::Adopt, false)])]
fn a_plan_orders_and_has_a_total_once_it_knows_each_price(#[case] declared: Environment, #[case] orders: &[(&str, Action, bool)]) -> Outcome {
    planned(&studio(declared), |plan| {
        let graph = plan.changes.as_ref().ok_or_else(|| plan.to_string())?;
        let ordered = graph.changes().filter(|change| matches!(change.address.kind(), Kind::Machine | Kind::SharedFilesystem | Kind::Zone));
        let ordered = ordered.map(|change| (change.address.to_string(), change.action, change.cost.is_some())).collect_vec();
        assert_eq!(ordered, orders.iter().map(|&(address, action, is_priced)| (address.to_owned(), action, is_priced)).collect_vec(), "{plan}");
        assert_eq!(graph.cost().is_some(), orders.iter().all(|(.., is_priced)| *is_priced), "{plan}");
        Ok(())
    })
}

#[rstest]
#[case::of_disks(attaching(["data", "index"]))]
#[case::of_storage(media("5TiB"))]
fn a_plan_orders_nothing_beyond_the_quota_of_its_account(#[case] declared: Environment) -> Outcome {
    planned(&studio(declared), |plan| {
        let unscheduled = plan.inventory.unscheduled.as_ref().ok_or_else(|| plan.to_string())?;
        assert_matches!(unscheduled.find(), Some(PlanError::Conflicts(conflicts)) if conflicts.iter().all(|conflict| matches!(conflict, PlacementConflict::Quota { .. })), "{plan}");
        assert_eq!(plan.changes, None, "{plan}");
        Ok(())
    })
}

#[test]
fn a_mount_target_of_efs_follows_its_filesystem_into_each_stated_subnet() -> Outcome {
    planned(&studio(environment("production").shared_filesystems(shared_filesystem("assets", aws::efs("eu-central-1").subnets("subnet-1")))), |plan| {
        let [assets, target] = ["shared-filesystem:assets", "shared-filesystem:assets/subnet:10.0.1.0/24"].try_map(str::parse::<Address>)?;
        let changes = plan.changes.iter().flat_map(Graph::changes).map(|change| (&change.address, change.action, change.dependencies.contains_key(&assets)));
        assert_eq!(changes.collect_vec(), [(&assets, Action::Create, false), (&target, Action::Create, true)], "{plan}");
        Ok(())
    })
}

#[rstest]
#[case::whose_local_disk_the_stop_erases(studio(resized("running-scratch")), None, false)]
#[case::that_somebody_stopped(studio(resized("terminated-scratch")), Some(Provision::Resize), false)]
#[case::without_a_local_disk(studio(resized("running-persistent")), Some(Provision::Resize), false)]
#[case::that_another_environment_uses(
    studio(resized("running-persistent")).environments(environment("staging").machines(machine("api", google::compute("shop", "us-east1-b", "n2-standard-4")).adopt("running-persistent"))),
    None,
    false
)]
#[case::with_a_temporary_disk(
    studio(environment("production").machines(machine("web", azure::virtual_machine("prod", "westus", "Standard_D4s_v3")).adopt(VIRTUAL_MACHINE))),
    Some(Provision::Resize),
    true
)]
fn a_plan_stops_no_server_for_another_size_that_loses_data_or_serves_others(#[case] declared: Backend, #[case] provision: Option<Provision>, #[case] empties_a_disk: bool) -> Outcome {
    planned(&declared, |plan| {
        let resizing = plan.inventory.machines.get(&literal!(Name, "web")).ok_or_else(|| plan.to_string())?.provision;
        let emptied = Note::EmptiedDisk { machine: "machine:web".parse()? };
        assert_eq!((resizing, plan.inventory.notes.contains(&emptied)), (provision, empties_a_disk), "{plan}");
        Ok(())
    })
}

#[rstest]
#[case::to_the_machines_of_its_apps(&[], Some(["198.51.100.9/32"].as_slice()))]
#[case::to_the_computer_that_applies(&[OFFICE, "runner"], Some(["198.51.100.9/32", OFFICE].as_slice()))]
#[case::to_everyone(&[OFFICE, "0.0.0.0/0"], Some(["0.0.0.0/0"].as_slice()))]
#[case::to_the_same_range(&[OFFICE], None)]
#[case::to_another_range(&["198.18.0.0/15"], Some(["198.18.0.0/15"].as_slice()))]
fn an_edit_of_who_reaches_a_hosted_server_is_planned_and_is_no_drift(#[case] admits: &[&str], #[case] declared: Option<&[&str]>) -> Outcome {
    let hosting = |admits: &[&str]| studio(environment("production").instances(database(digitalocean::postgres("nyc3", "db-s-2vcpu-4gb").admits(admits.iter().copied()))));
    let reading = |ranges: &[&str]| -> Outcome<Reading> { Ok(serde_json::to_value(ranges.iter().map(|range| range.parse().map(Source::Network)).collect::<Result<BTreeSet<_>, _>>()?)?.into()) };
    let stocked = suppliers(|objects| {
        objects.publish("databases", &json!({ "status": "online", "connection": { "database": "defaultdb" } }));
        objects.publish("ca", &json!({ "certificate": "YXV0aG9yaXR5" }));
    });
    let guarded = stocked.answering(usize::MAX, |request| (request.method() == Method::PUT && request.uri().path().ends_with("/firewall")).then(|| reply(StatusCode::FORBIDDEN, "{}")));
    supplied(guarded, async || {
        let checkout = Checkout::declaring(&hosting(&[OFFICE]))?;
        let failures = checkout.apply().await?.outcome.into_errors().collect_vec();
        assert_matches!(failures.as_slice(), [DeploymentError::At { source: deref!(DeploymentError::Provider(error)), .. }] if error.status() == Some(StatusCode::FORBIDDEN), "{failures:?}");
        let plan = checkout.beside(document(&hosting(admits))?)?.inspect().await?;
        let server = "instance:main/runtime".parse::<Address>()?;
        let drift = plan.drift.as_ref().ok_or_else(|| plan.to_string())?;
        let fields = drift.differences.iter().filter(|difference| difference.address == server).flat_map(|difference| &difference.fields).filter(|field| field.name == "admits");
        let (declared, held) = (declared.map(reading).transpose()?, reading(&[OFFICE])?);
        let edited = declared.map(|declared| Field { name: "admits".to_owned(), declared, recorded: held.clone(), observed: held });
        assert_eq!(fields.cloned().collect_vec(), edited.as_slice(), "{plan}");
        let change = plan.changes.as_ref().and_then(|graph| graph.find(&server)).map(|change| change.action);
        assert_eq!((change, drift.is_drifted()), (Some(edited.map_or(Action::Keep, |_| Action::Update)), false), "{plan}");
        Ok(())
    })
}

// --- [ROLLOUTS]

#[rstest]
#[case::of_the_first_release(None, released("1", 2, None), Some(Ok(rollouts::Rollout::First { copies: [(literal!(Name, "web"), 2)].into() })))]
#[case::of_another_number_of_copies(Some(released("1", 2, None)), released("1", 3, None), None)]
#[case::of_another_way_to_release(Some(released("1", 2, None)), released("1", 2, Some(Rollout::new().steps(0.5))), None)]
#[case::of_a_new_version(Some(released("1", 2, None)), released("2", 2, None), Some(replaced(&[(1.0, 2, 2)], &[])))]
#[case::in_steps(
    Some(released("1", 10, Some(Rollout::new().steps([0.1, 0.5])))),
    released("2", 10, Some(Rollout::new().steps([0.1, 0.5]))),
    Some(replaced(&[(0.1, 1, 10), (0.5, 5, 10), (1.0, 10, 10)], &[]))
)]
#[case::in_steps_of_one_copy(
    Some(released("1", 1, Some(Rollout::new().steps(0.1)))),
    released("2", 1, Some(Rollout::new().steps(0.1))),
    Some(replaced(&[(0.1, 1, 1), (1.0, 1, 1)], &[]))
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
            settle(&former, &former.inspect().await?).await?;
        }
        let plan = checkout.inspect().await?;
        assert_eq!(plan.rollouts.get(&literal!(Name, "shop")), rollout.as_ref(), "{plan}");
        Ok(())
    })
}

// --- [LOCAL]

#[rstest]
#[case::start_of_a_stopped_guest(changed_guest(zirbana_lima::Change::Start, []), Reason::Stopped, Interruption::None)]
#[case::restart_of_a_guest_with_older_settings(changed_guest(zirbana_lima::Change::Restart, []), Reason::Unfinished, Interruption::Service)]
#[case::edit_of_a_stopped_guest(changed_guest(zirbana_lima::Change::Start, [("cpus", json!(4))]), Reason::Declared(["cpus".to_owned()].into()), Interruption::None)]
#[case::edit_of_a_running_guest(changed_guest(zirbana_lima::Change::Restart, [("cpus", json!(4))]), Reason::Declared(["cpus".to_owned()].into()), Interruption::Service)]
#[case::settlement_beside_smaller_changes(
    [
        plan::Step { resources: nev![Resource::Volume("web".to_owned())], change: plan::Change::Provide(plan::Provision::Volume(Box::default())), .. },
        plan::Step {
            resources: nev![Resource::Replacement("web".to_owned())],
            change: plan::Change::Settle(BTreeMap::from([("web-1".to_owned(), Handover::Complete)])),
            interruption: plan::Interruption::Service,
            ..
        },
        plan::Step { resources: nev![Resource::Network("old".to_owned())], change: plan::Change::Remove(plan::Removal::Network { name: "old".to_owned(), id: "old".to_owned() }), .. },
    ].iter().flat_map(Effect::of).collect(),
    Reason::Requested,
    Interruption::Service
)]
#[case::connections_beside_queries(
    vec![
        Effect { action: HostAction::Update, subject: "reads".to_owned(), interruption: Interruption::Queries, .. },
        Effect { action: HostAction::Restart, subject: "pool".to_owned(), interruption: Interruption::Connections, .. },
    ],
    Reason::Requested,
    Interruption::Connections
)]
fn a_change_interrupts_as_much_as_the_worst_of_its_effects(#[case] effects: Vec<Effect>, #[case] reason: Reason, #[case] interruption: Interruption) {
    let runtime = Address::from(Segment::Machine(literal!(Name, "local"))).child(Segment::Runtime);
    let planned = stated(Change { address: runtime, action: Action::Check, reason: Reason::Standing, work: Work::None, .. }, &effects);
    assert_eq!((planned.reason, planned.interruption), (reason, interruption), "{effects:?}");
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
    let unresolved = plan.unresolved().map(|unresolved| (unresolved.at.map(|at| at.to_string()), unresolved.class)).collect_vec();
    assert_eq!(unresolved, blocked.map(|site| (Some(site.to_owned()), FailureClass::Refused)).into_iter().collect_vec(), "{plan}");
    Ok(())
}

#[test]
fn a_schema_nobody_can_read_or_run_whole_is_one_failure_of_its_own_database_in_a_local_plan() -> Outcome {
    const MISPLACED: [(&str, &str); 2] = [("nested", "archive/orders.sql"), ("spelled", "orders.SQL")];
    let structured = ["absent", "nested", "spelled"].map(|name| app(name, node(name)).resources("db", postgres().structure("./sql")));
    let shop = app("shop", node("shop")).resources("db", postgres());
    let checkout = Checkout::declaring(&backend("studio").local(local().instances(instance(ResourceKind::Postgres, "shared"))).apps(structured.into_iter().chain([shop])))?;
    for (app, file) in MISPLACED {
        let path = checkout.host.root.join(app).join("sql").join(file);
        fs_err::create_dir_all(path.parent().ok_or("the folder of a file")?)?;
        fs_err::write(path, "CREATE TABLE orders (id bigint PRIMARY KEY);")?;
    }
    let plan = checkout.local()?;
    let refused = plan.inventory.failures.iter().filter_map(|failure| {
        let DeploymentError::At { subject: Subject::Declared(owner), source } = failure else { return None };
        let misplaced = if let Some(PostgresError::Refusal { reason: Refusal::SchemaFile { path }, .. }) = source.find() { Some(path.as_path()) } else { None };
        Some((owner.to_string(), misplaced))
    });
    let expected = MISPLACED.map(|(app, file)| (app, Some(Path::new(file)))).into_iter().chain([("absent", None)]);
    assert_eq!(refused.collect::<BTreeSet<_>>(), expected.map(|(app, file)| (format!("app:{app}/database:db"), file)).collect(), "{plan}");
    Ok(())
}

// --- [DRIFT]

#[rstest]
#[case::a_lost_address(fronting(), |state: &mut Snapshot| front(state, |settled| vec![settled]), "address:front", true)]
#[case::a_lost_address_under_an_open_change(
    fronting(),
    |state: &mut Snapshot| front(state, |settled| vec![settled.clone(), Request { id: Uuid::nil(), outcome: None, ..settled }]),
    "address:front",
    false
)]
#[case::the_routes_of_an_entrance(studio(environment("production").machines(closed("web"))), |state: &mut Snapshot| carried(state, Carrier::Entrance), "machine:web/ingress", false)]
#[case::the_routes_between_programs(studio(environment("production").machines(closed("web"))), |state: &mut Snapshot| carried(state, Carrier::ServiceProxy), "machine:web/services", false)]
#[case::a_daemon_without_its_inputs(syncing(), |_: &mut Snapshot| Ok(()), "daemon:sync", false)]
fn a_drift_review_cannot_read(#[case] declared: Backend, #[case] recorded: fn(&mut Snapshot) -> Outcome, #[case] address: Address, #[case] is_drifted: bool) -> Outcome {
    Checkout::with_suppliers(&declared, async |checkout| {
        checkout.update(recorded).await??;
        let report = checkout.drift().await?;
        let is_shown = report.differences.iter().any(|difference| difference.address == address);
        let is_unread = report.unread.iter().any(|entry| entry.address.as_ref() == Some(&address));
        assert_eq!((is_shown, is_unread), (is_drifted, true), "{report}");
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
            let Some(former) = scheduled(&checkout, &standing).await? else { return Ok(()) };
            settle(&checkout, &former).await?;
        }
        let Some(plan) = scheduled(&checkout, &[chosen.clone()].into()).await? else { return Ok(()) };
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

#[test]
fn a_name_and_its_entrance_wait_for_the_wildcard_certificate_that_a_preview_has_for_all_its_names() -> Outcome {
    Checkout::with_suppliers(&publishing(Challenge::dns(), &["*", "api"]), async |mut checkout| {
        checkout.document.environments.iter_mut().for_each(|environment| environment.preview = true);
        let (plan, certificate) = (checkout.inspect().await?, "route:*.example.com/certificate".parse::<Address>()?);
        let waiting = plan.changes.iter().flat_map(|graph| graph.iter()).filter_map(|change| {
            let needs = change.dependencies.contains_key(&certificate);
            (needs || change.after.contains(&certificate)).then(|| (change.address.to_string(), needs))
        });
        let want = [("container:page/ingress", false), ("machine:vps/ingress", false), ("route:*.example.com", true), ("route:api.example.com", true)];
        assert_eq!(waiting.sorted().collect_vec(), want.map(|(address, needs)| (address.to_owned(), needs)), "a name needs its certificate, and its entrance follows one that fails too: {plan}");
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
fn a_program_that_gains_an_address_is_published_before_the_one_that_gives_it_up() -> Outcome {
    const FORMER: &str = "container:former/ingress";
    Checkout::with_suppliers(&publishing(Challenge::http(), &["www"]), async |checkout| {
        let former = FORMER.parse::<Address>()?;
        let served = Route { target: Target::Declared("container:former".parse()?), .. };
        let routes = Routes { hostnames: [("www.example.com".parse()?, vec![served])].into(), .. };
        let split = BTreeMap::from([(Revision { at: Timestamp::UNIX_EPOCH, id: Uuid::nil() }, Version { weight: NonZero::<u32>::MIN, routes, .. })]);
        let publication = Publication { file: "former".to_owned(), split, routes: RouteState::default(), clusters: RouteState::default(), .. };
        checkout.update(|state| state.publications.insert(former, publication)).await?;
        let leaving = checkout.step(FORMER).await?;
        assert_eq!((leaving.action, leaving.after.contains(&"container:page/ingress".parse::<Address>()?)), (Action::Remove, true), "{leaving}");
        Ok(())
    })
}

#[test]
fn a_plan_names_the_time_in_which_a_certificate_needs_an_apply() -> Outcome {
    Checkout::with_suppliers(&publishing(Challenge::dns(), &["www"]), async |checkout| {
        let (address, record) = ("route:www.example.com/certificate".parse::<Address>()?, certified("www.example.com")?);
        let IssuedCertificate { fingerprint, expires, .. } = record.outputs_of::<CertificateRequest>().cloned().ok_or("the certificate")?;
        let at = expires - SignedDuration::from_hours(48);
        checkout.update(|state| (state.records.insert(address.clone(), record), state.renewals.insert(address, RenewalSchedule { fingerprint, at, ask_again: at }))).await?;
        let plan = checkout.inspect().await?;
        let certificates = BTreeMap::from([("www.example.com".parse()?, RenewalWindow { from: at, until: expires })]);
        assert!(plan.inventory.notes.contains(&Note::CertificateRenewals { certificates, is_attended: false }), "{plan}");
        Ok(())
    })
}

#[test]
fn a_name_goes_back_to_traefik_after_the_certificates_that_answered_for_it_have_left() -> Outcome {
    Checkout::with_suppliers(&publishing(Challenge::http(), &["www"]), async |checkout| {
        let former = ["www.example.com", "*.example.com"].map(|name| Ok((format!("route:{name}/certificate").parse::<Address>()?, certified(name)?)));
        let former = former.into_iter().collect::<Outcome<BTreeMap<_, _>>>()?;
        checkout.update(|state| state.records.extend(former.clone())).await?;
        let plan = checkout.inspect().await?;
        let changes = plan.changes.as_ref().ok_or_else(|| plan.to_string())?;
        let [name, entrance] = ["route:www.example.com", "machine:vps/ingress"].try_map(str::parse::<Address>)?;
        let removed = changes.iter().filter(|change| change.action == Action::Remove && change.dependencies.contains_key(&entrance)).map(|change| &change.address).collect::<BTreeSet<_>>();
        assert_eq!(removed, former.keys().collect::<BTreeSet<_>>(), "{plan}");
        let returning = changes.find(&name).ok_or_else(|| plan.to_string())?;
        assert_eq!(returning.after.iter().filter(|earlier| earlier.kind() == Kind::Certificate).collect::<BTreeSet<_>>(), removed, "{plan}");
        Ok(())
    })
}
