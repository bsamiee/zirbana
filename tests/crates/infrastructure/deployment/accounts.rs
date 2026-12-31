use core::assert_matches;
use core::error::Error;
use core::iter;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use http::Method;
use ipnet::IpNet;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::nebts;
use rstest::rstest;
use secrecy::ExposeSecret;
use serde_json::Value;
use url::Host;
use zirbana::errors::{Site, Subject};
use zirbana::reference::{Address, Id, Kind, Origin};
use zirbana::{hosting, literal};
use zirbana_accounts::digitalocean::{Client, owner_tag};
use zirbana_accounts::reconciliation::Order;
use zirbana_accounts::{Identity, ObjectReference, Owner, ProviderError, Refusal};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, Unplugged, online};
use zirbana_compute::machines::{Lifecycle, Machine};
use zirbana_declarations::{
    App, ArchiveDeletion, Backend, BackupSchedule, Binding, BuildContext, Builder, Buildkit, BuildkitTls, Builds, Capacity, ContinuousArchiving, Environment, ExternalEndpoint, ExternalEndpointFields,
    PostgresCopies, Process, ResourceKind, SealedFileIdentity, SecretSources, StorageDisposition, Store, Unnamed, Vpc,
};
use zirbana_declarations::{
    app, backend, backups, bucket, collection, dockerfile, environment, files, instance, json, nat, node, observation_store, override_, postgres, reserved_address, s3_compatible, secret,
};
use zirbana_declarations::{aws, azure, backblaze, cloudflare, digitalocean, hostinger, neon, tailscale, wireguard};
use zirbana_declarations::{machine, retire_machine, sealed_file, ssh, subnet, telemetry, vpc};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::accounts::credentials::{ROOT_KEY, Secret};
use zirbana_deployment::accounts::requirements::{required, sanitizing, unheld};
use zirbana_deployment::accounts::{AccountError, Secrets};
use zirbana_deployment::host::Run;
use zirbana_deployment::retirement::report::{Allocation, Effect, Reason, ServerRemoval, Settlement};
use zirbana_deployment::rotation::Requested;
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::record::{Engine, Instance, Ownership, ShareCredentials};
use zirbana_deployment::state::work::machines::MachineOrder;
use zirbana_deployment::state::work::meshes::{ConnectedMesh, JoinedMesh, MembershipRequest, MeshConfiguration, WireguardNetwork};
use zirbana_deployment::state::work::networks::{NetworkDetails, NetworkPart};
use zirbana_deployment::state::work::rotation::Phase;
use zirbana_deployment::state::work::servers::{AdmittedMachine, HostedDetails, HostedServer, PoolAccess, PublicEndpoint, RestoredServer};
use zirbana_deployment::state::work::{Infrastructure, Supplied, Work};
use zirbana_dns::zones::Zone;
use zirbana_managed_databases::copies::CopyOrder;
use zirbana_managed_databases::servers::{self, Billing, CopyMethod, Copying, Point, Server};
use zirbana_mesh_networks::Membership;
use zirbana_mesh_networks::peers::Peer;
use zirbana_placement::connection::DatabaseEndpoint;
use zirbana_placement_tests::{observed, solved};
use zirbana_postgres::connection::{NamedPool, Pool, Tls};
use zirbana_project_tests::document;
use zirbana_provisioning::graph::{Action, Interruption};
use zirbana_provisioning::record::{self, Request};
use zirbana_virtual_networks::resources::Network;
use zirbana_virtual_networks::topology::{PartSpec, RouteTarget};

use crate::aliases::HOST_KEY;
use crate::environments::{Checkout, OWNER, bought, declared, naming, object, request, standing};
use crate::rotation::rotate;
use crate::suppliers::suppliers;
use crate::{closed, server, supplied, unprivileged};

// --- [MODULES] -------------------------------------------------------------------------

mod branches;
mod costs;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SERVER: &str = "9cc10173-e9ea-4176-9dbc-a4cee4c4ff30";

const PEERING: &str = "network:apps/peering:data";

const PORT: NonZero<u16> = NonZero::new(25_061).unwrap();

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DEFINITIONS]

fn tools(production: Environment) -> Backend { backend("tools").environments(production) }

fn portfolio() -> App {
    let source = node("./portfolio").secrets("NPM_TOKEN", secret(Unnamed)).secrets("DATABASE_URL", secret("STAGING_DB"));
    app("portfolio", source).settings("stripeKey", secret(Unnamed)).processes("web", Process::new())
}

fn sharing(production: Environment) -> Backend { tools(production).mesh(tailscale::tailnet("example.org")).state(cloudflare::r2("company-state")).hosted(digitalocean::spaces("sfo3")) }

fn storing() -> Backend {
    let worker = app("worker", node("./worker")).processes("work", Process::new()).resources("assets", bucket(Unnamed));
    let production = environment("production").apps(&worker).zone(cloudflare::zone("example.com")).machines(server("web", droplet()));
    let copies = backups(backblaze::b2("tools-backup")).schedule(BackupSchedule::new("1d", "7d"));
    tools(production.backup(copies)).hosted(digitalocean::spaces("sfo3").credential("MEDIA")).apps((portfolio(), worker))
}

fn building() -> Backend {
    let web = app("web", node("./web").secrets("NPM_TOKEN", secret("WEB_TOKEN"))).processes("serve", Process::new());
    let api = app("api", dockerfile("api/Dockerfile").contexts("ui", BuildContext::app(&web))).processes("serve", Process::new());
    let server = Buildkit::new("tcp://builder.internal:1234").tls(BuildkitTls::new().credential("BUILDER"));
    tools(environment("production").apps(&api).builds(Builds::new().builders(Builder::buildkit(server))).machines(closed("one"))).apps((web, api))
}

fn exporting(production: Environment) -> Backend {
    let (web, site) = (app("web", node("./web")).processes("web", Process::new()), app("site", files("./site")));
    tools(production.machines(closed("guest"))).apps((web, site)).telemetry(telemetry("https://collector.example.org").headers("authorization", "OTLP_TOKEN"))
}

fn copying(main: zirbana_declarations::Instance) -> Backend {
    let shop = app("shop", node("shop")).processes("web", Process::new()).resources("db", postgres().copies(PostgresCopies::new()));
    let copies = backups(backblaze::b2("tools-backup")).sanitized(BackupSchedule::new("1d", "7d")).branches(scaled().credential("COPIES"));
    tools(environment("production").machines(closed("web")).instances(main).backup(copies)).apps(shop)
}

fn archiving(store: impl Into<Store>, deletion: Option<&str>) -> Backend {
    let shop = app("shop", node("shop")).processes("web", Process::new()).resources("db", postgres());
    let copies = backups(store).continuous(ContinuousArchiving::new("14d"));
    let copies = deletion.into_iter().fold(copies, |copies, credential| copies.deletion(ArchiveDeletion::new(credential)));
    tools(environment("production").machines(closed("web")).backup(copies)).apps(shop)
}

fn elsewhere() -> zirbana_declarations::S3Compatible { s3_compatible("archives", "https://s3.example.org", "local") }

fn scaled() -> neon::Postgres { neon::postgres("aws-eu-central-1", neon::Autoscaling::new(0.25, 2.0)) }

fn main() -> zirbana_declarations::Instance { instance(ResourceKind::Postgres, "main") }

fn droplet() -> digitalocean::Droplet { digitalocean::droplet("s-1vcpu-1gb").region("fra1") }

fn retiring(capacity: impl Into<Capacity> + Clone) -> Environment {
    environment("production").retire_machines(retire_machine(server("web", capacity.clone()), capacity, "7").storage(StorageDisposition::Delete))
}

fn office(ranges: &[&str]) -> Vpc { vpc("office", "10.30.0.0/16").provider(digitalocean::vpc("fra1")).subnets(ranges.iter().map(|range| subnet(*range))) }

fn guarding(member: &zirbana_declarations::Machine) -> Vpc {
    vpc("office", "10.30.0.0/16").provider(digitalocean::vpc("fra1")).operators("198.51.100.0/24").subnets(subnet("10.30.1.0/24").machines(member))
}

fn data_network() -> Vpc { vpc("data", "10.1.0.0/16").provider(aws::vpc("eu-west-1").credential("UNSET")) }

fn apps_network(peers: Option<Vpc>) -> Vpc { vpc("apps", "10.0.0.0/16").provider(aws::vpc("eu-west-1").credential("UNSET")).peers(peers) }

fn leaving_by(size: i32) -> Environment { environment("production").networks(vpc("office", "10.30.0.0/16").provider(digitalocean::vpc("fra1")).subnets(subnet("10.30.1.0/24").nat(nat().size(size)))) }

fn launched() -> zirbana_declarations::Machine { machine("web", droplet().launch(digitalocean::Launch::new("debian-13-x64"))).connection(unprivileged()) }

fn hosting(admits: &[&str]) -> digitalocean::Postgres { digitalocean::postgres("fra1", "db-s-1vcpu-1gb").admits(admits.iter().copied()) }

pub(crate) fn primary() -> zirbana_declarations::Instance { main().major(18).hosted(hosting(&["203.0.113.0/24"])) }

fn hosted(production: Environment) -> Backend { tools(production.instances(primary())).apps(app("shop", node("./shop")).processes("web", Process::new()).resources("db", postgres())) }

// --- [OBJECTS]

fn left_by(work: impl Into<Work>, object: ObjectReference) -> Request<Infrastructure> {
    let (request, reason) = (Request::completed((), ()), "no capacity".to_owned());
    let outcome = Some(record::Outcome { at: request.at, result: Err(reason.clone()) });
    Request { id: OWNER, work: work.into(), orders: vec![Order::failed(OWNER, object, reason)], outcome, ..request }
}

fn droplets(objects: &mut Objects) {
    objects.publish("subnets", &json!({ "region": "fra1" }));
    objects.stock("droplets", "droplets/7", &json!({ "id": 7, "status": "off", "networks": { "v4": [], "v6": [] }, "region": { "slug": "fra1" }, "tags": [owner_tag(OWNER)] }));
}

fn database(objects: &mut Objects) {
    let server = json!({ "id": SERVER, "engine": "pg", "version": "18", "status": "online", "region": "fra1", "tags": [owner_tag(OWNER)] });
    objects.stock("databases", &format!("databases/{SERVER}"), &server);
}

// --- [CHECKOUTS]

impl Checkout {
    fn next(&self, production: Environment) -> Outcome<Self> { Ok(self.beside(document(&tools(production))?)?) }

    async fn holds(&self, address: &str) -> Outcome<bool> { Ok(self.state().await?.record(&address.parse()?).is_some_and(|record| !record.is_vacant())) }

    pub(crate) fn ordered(&self) -> Outcome<MachineOrder> {
        let environment = self.document.environments.first().ok_or("no declared environment")?;
        let retired = environment.retire_machines.iter().map(|retired| MachineOrder { capacity: retired.capacity.clone(), origin: Origin::Create, .. });
        Ok(environment.machines.iter().map(MachineOrder::from).chain(retired).next().ok_or("no declared machine")?)
    }
}

fn at(host: &str) -> Host<String> { Host::Domain(host.to_owned()) }

fn pool() -> NamedPool { NamedPool { host: at("db.example"), port: PORT, database: "pool-1".to_owned() } }

fn hosted_server(instance: zirbana_declarations::Instance, consumers: &[&str]) -> Outcome<HostedServer> {
    let provider = declared(environment("production").instances(instance))?.instances.pop().and_then(|instance| instance.hosted).ok_or("no hosted server")?;
    let consumers = consumers.iter().map(|machine| literal!(Id<Machine>, machine).into()).collect();
    let major = const { NonZero::new(18).unwrap() };
    Ok(HostedServer { instance: literal!(Name, "main").into(), resource: "db-0".to_owned(), provider, major, consumers, origin: Origin::Create, .. })
}

pub(crate) fn serving(instance: zirbana_declarations::Instance, account: &str, id: &str) -> Outcome<Request<Infrastructure>> {
    Ok(Request::completed(hosted_server(instance, &[])?, bought(object::<Server>(Some(account), id), HostedDetails { .. })))
}

fn copied(source: ObjectReference, method: CopyMethod, point: Point, since: Timestamp) -> CopyOrder {
    CopyOrder {
        source,
        point,
        since,
        copying: Copying { method, billing: Billing { .. }, .. },
        capacity: servers::Capacity { size: "db-s-1vcpu-1gb".to_owned(), nodes: None, storage_bytes: None, .. },
        network: None,
        sources: None,
        parameters: BTreeMap::new(),
        expires_at: None,
    }
}

// --- [NETWORKS]

async fn join(range: &str, members: &[&str]) -> Outcome {
    let (supplier, range) = (Client::connect("token")?, range.parse::<IpNet>()?);
    let held = supplier.list::<Value>(["vpcs"], []).await?;
    let network = held.first().and_then(|network| network["id"].as_str()).ok_or("no network")?;
    let subnets = supplier.list::<Value>(["vpcs", network, "subnets"], []).await?;
    let subnet = subnets.iter().find(|subnet| subnet["ip_range"] == json!(range)).and_then(|subnet| subnet["id"].as_str()).ok_or("no subnet")?;
    for member in members {
        supplier.submit(Method::POST, ["vpcs", network, "subnets", subnet, "members"], Some(&json!({ "urn": format!("do:{member}") }))).await?;
    }
    Ok(())
}

async fn ranges() -> Outcome<BTreeSet<String>> {
    let supplier = Client::connect("token")?;
    let networks = supplier.list::<Value>(["vpcs"], []).await?;
    let Some(network) = networks.first().and_then(|network| network["id"].as_str()) else { return Ok(BTreeSet::new()) };
    Ok(supplier.list::<Value>(["vpcs", network, "subnets"], []).await?.iter().filter_map(|subnet| subnet["ip_range"].as_str().map(str::to_owned)).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CREDENTIALS]

#[rstest]
#[case::by_a_machine_without_an_agent(
    sharing(environment("production").machines((machine("web-1", ssh("203.0.113.7")), closed("web-2")))),
    &["R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY", "R2_ENDPOINT", ROOT_KEY, "TAILSCALE_API_KEY", "SPACES_KEY", "SPACES_SECRET"],
    &["`machine:web-1`"]
)]
#[case::by_an_app_and_its_build(
    sharing(environment("production").machines(closed("web"))).apps(portfolio()),
    &["R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY", "R2_ENDPOINT", ROOT_KEY, "TAILSCALE_OAUTH_CLIENT_ID", "TAILSCALE_OAUTH_CLIENT_SECRET", "NPM_TOKEN", "DATABASE_URL"],
    &["`app:portfolio/setting:stripeKey`", "`app:portfolio`", "`instance:tools`"]
)]
#[case::by_each_supplier(storing(), &[], &["`environment:production`", "`instance:tools`", "`machine:web`", "`zone:example.com`"])]
#[case::by_the_writer_of_archives(storing(), &["CLOUDFLARE_API_TOKEN", "DIGITALOCEAN_ACCESS_TOKEN", "MEDIA_SPACES_KEY", "MEDIA_SPACES_SECRET"], &["`environment:production`"])]
#[case::by_a_hosted_bucket_under_its_prefix(
    storing(),
    &["CLOUDFLARE_API_TOKEN", "DIGITALOCEAN_TOKEN", "B2_APPLICATION_KEY_ID", "B2_APPLICATION_KEY", "SPACES_KEY", "SPACES_SECRET"],
    &["`instance:tools`"]
)]
#[case::by_an_app_read_as_a_context_and_a_buildkit_server(
    building(),
    &[],
    &["`app:api`", "`app:api`", "`app:web`"]
)]
#[case::by_the_state_and_the_mesh_of_an_empty_environment(sharing(environment("production")), &[], &["`instance:tools`", "the backend", "the backend", "the backend"])]
#[case::by_each_direct_exporter(exporting(environment("production").collection(collection())), &[], &["`app:web`", "the backend"])]
#[case::by_the_store_that_exports(
    exporting(environment("production").collection(collection().stores(observation_store(closed("guest"), "127.0.0.1:4318", "https://receiver.example.org")))),
    &[],
    &["the backend"]
)]
fn a_credential_is_missed(#[case] declared: Backend, #[case] held: &[&str], #[case] readers: &[&str]) -> Outcome {
    let document = document(&declared)?;
    let environment = document.environments.first().ok_or("no declared environment")?;
    let hosted = document.hosted.iter().map(|offering| (&document.backend, offering));
    let missing = unheld(required(&document, environment, hosted), |name| held.contains(&name), false).err();
    assert_eq!(missing.into_iter().flatten().map(|refusal| refusal.at.subject.to_string()).sorted().collect_vec(), readers);
    Ok(())
}

#[rstest]
#[case::by_nobody(main().hosted(scaled()), &[], &[""])]
#[case::by_a_controller_with_a_file_of_its_own(main().hosted(scaled()), &[("web", None)], &[])]
#[case::by_two_of_which_one_gets_no_login(
    main().hosted(scaled()),
    &[("ops", Some("")), ("web", None)],
    &["`machine:ops` `environment:production`", "`machine:ops` `environment:production`", "`machine:ops` `instance:main`"]
)]
#[case::without_the_login_of_the_branches(main().hosted(scaled()), &[("web", Some("NEON_API_KEY B2_APPLICATION_KEY_ID B2_APPLICATION_KEY"))], &["`machine:web` `environment:production`"])]
#[case::with_every_login(main().hosted(scaled()), &[("web", Some("NEON_API_KEY B2_APPLICATION_KEY_ID B2_APPLICATION_KEY COPIES_NEON_API_KEY"))], &[])]
#[case::from_a_machine_without_the_login_of_the_branches(main(), &[("web", Some("B2_APPLICATION_KEY_ID B2_APPLICATION_KEY"))], &["`machine:web` `environment:production`"])]
#[case::from_a_machine_with_every_login(main(), &[("web", Some("B2_APPLICATION_KEY_ID B2_APPLICATION_KEY COPIES_NEON_API_KEY"))], &[])]
fn sanitized_archives_are_made(#[case] main: zirbana_declarations::Instance, #[case] controllers: &[(&str, Option<&str>)], #[case] refused: &[&str]) -> Outcome {
    let document = document(&copying(main))?;
    let environment = document.environments.first().ok_or("no declared environment")?;
    let given = |names: &str| Secrets::new(names.split_whitespace().map(|name| (name.to_owned(), "token".into())).collect(), false);
    let controllers = controllers.iter().map(|(machine, names)| Ok((Id::parse_name(machine)?, names.map(given)))).collect::<Outcome<BTreeMap<_, _>>>()?;
    let servers = environment.instances.iter().map(|instance| (instance.id.name(), instance.hosted.as_ref()));
    let refusals = sanitizing(environment, servers, &controllers).err();
    assert_eq!(refusals.into_iter().flatten().map(|refusal| refusal.related.iter().map(Site::to_string).join(" ")).sorted().collect_vec(), refused);
    Ok(())
}

#[tokio::test]
async fn a_source_of_secrets_that_failed_is_read_again_within_the_run() -> Outcome {
    let source = SecretSources::new().suppliers(sealed_file("suppliers.age", SealedFileIdentity::file("suppliers.identity")));
    let checkout = Checkout::declaring(&backend("tools").secrets(source))?;
    let identity = age::pq::Identity::generate();
    fs_err::write(checkout.host.home.join("suppliers.identity"), identity.to_string().expose_secret())?;
    let sealed = age::encrypt(&identity.to_public(), &serde_json::to_vec(&json!({ "DIGITALOCEAN_TOKEN": "token" }))?)?;
    let read = async || Secrets::suppliers(&checkout.document, None, &checkout.host).await;
    let run = Run::new("plan", checkout.host.started);
    let reads = run.connected(async |_| {
        let before = tokio::join!(read(), read());
        fs_err::write(checkout.host.root.join("suppliers.age"), sealed)?;
        let after = read().await;
        fs_err::remove_file(checkout.host.root.join("suppliers.age"))?;
        Outcome::Ok((before, after, read().await))
    });
    let ((one, other), after, later) = reads.await?;
    assert_matches!((one, other), (Err(AccountError::Source(one)), Err(AccountError::Source(other))) if Arc::ptr_eq(&one, &other), "both waited for one read");
    let names = [after?, later?].map(|secrets| secrets.names.keys().cloned().collect_vec());
    assert_eq!(names, [["DIGITALOCEAN_TOKEN"], ["DIGITALOCEAN_TOKEN"]], "read once the file is there, and kept from then on");
    Ok(())
}

#[rstest]
#[case::nothing_set(aws::s3("state").into(), &[], true)]
#[case::nothing_set_under_a_prefix(aws::s3("state").credential("TEAM").into(), &[], false)]
#[case::half_a_key(aws::s3("state").into(), &["AWS_ACCESS_KEY_ID"], false)]
#[case::client_id_alone(azure::blob("shop", "state").into(), &["AZURE_CLIENT_ID"], true)]
#[case::client_id_beside_half_a_github_login(azure::blob("shop", "state").into(), &["AZURE_CLIENT_ID", "AZURE_GITHUB_TENANT_ID"], false)]
#[case::workload_identity_with_a_tenant_of_no_prefix(
    azure::blob("shop", "state").credential("TEAM").into(),
    &["TEAM_AZURE_CLIENT_ID", "TEAM_AZURE_FEDERATED_TOKEN_FILE", "AZURE_TENANT_ID"],
    false
)]
fn an_incomplete_login_never_falls_back_to_that_of_the_computer(#[case] store: Store, #[case] held: &[&str], #[case] signs_in: bool) -> Outcome {
    let store = document(&backend("tools").state(store))?.state.ok_or("no state store")?;
    let opened = unheld([(Secret::from(&store), Subject::Backend)], |name| held.contains(&name), true);
    assert_eq!(opened.is_ok(), signs_in, "{opened:?}");
    Ok(())
}

#[rstest]
#[case::a_key_at_amazon(archiving(aws::s3("archives").region("eu-central-1"), None), None)]
#[case::a_session_at_amazon(archiving(aws::s3("archives").region("eu-central-1"), None), Some("AWS_SESSION_TOKEN"))]
#[case::a_key_at_another_server(archiving(elsewhere(), None), None)]
#[case::a_session_at_another_server(archiving(elsewhere(), None), Some("S3_SESSION_TOKEN"))]
#[case::a_key_that_deletes(archiving(elsewhere(), Some("DELETE")), None)]
#[case::a_session_that_deletes(archiving(elsewhere(), Some("DELETE")), Some("DELETE_S3_SESSION_TOKEN"))]
fn continuous_archives_are_refused_with_a_login_that_ends(#[case] declared: Backend, #[case] session: Option<&str>) -> Outcome {
    const KEYS: [&str; 6] = ["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY", "DELETE_S3_ACCESS_KEY_ID", "DELETE_S3_SECRET_ACCESS_KEY"];
    const SESSIONS: [&str; 3] = ["AWS_SESSION_TOKEN", "S3_SESSION_TOKEN", "DELETE_S3_SESSION_TOKEN"];
    let login = iter::chain(KEYS.map(|name| (name, Some("trial"))), SESSIONS.map(|name| (name, session.filter(|held| *held == name)))).collect_vec();
    let planning = || {
        online(Unplugged, async |_| {
            let checkout = Checkout::declaring(&declared)?;
            let plan = checkout.inspect().await?;
            let is_refused = |failure: &DeploymentError| matches!(failure.find(), Some(ProviderError::Refused { resource, refusal: Refusal::Unsupported(_), .. }) if resource == "archives");
            assert_eq!(plan.inventory.failures.iter().any(is_refused), session.is_some(), "{plan}");
            Ok(())
        })
    };
    temp_env::with_vars(login, planning)
}

// --- [MACHINES]

#[rstest]
#[case::beside_what_is_declared(false, &[("7", None), ("8", Some("machine:web"))])]
#[case::among_what_is_undeclared(true, &[("7", None)])]
fn the_objects_of_an_account_show_a_changed_reference_to_a_borrowed_machine(#[case] undeclared: bool, #[case] want: &'static [(&'static str, Option<&'static str>)]) -> Outcome {
    let two = |objects: &mut Objects| [7, 8].into_iter().for_each(|id| objects.stock("droplets", &format!("droplets/{id}"), &json!({ "id": id, "region": { "slug": "fra1" } })));
    supplied(suppliers(two), async || {
        let checkout = Checkout::declaring(&tools(environment("production").machines(server("web", droplet()).existing("8"))))?;
        let former = ObjectReference { owner: None, ..object::<Machine>(Some("token"), "7") };
        checkout.place("machine:web", standing::<MachineOrder>(Supplied { object: former, origin: Origin::Existing("7".to_owned()), details: () })).await?;
        let (seen, _) = Box::pin(checkout.operator()?.account_objects(undeclared)).await?;
        let claims = seen.objects.into_iter().map(|object| (object.identity.id, object.address.map(|address| address.to_string()))).filter(|(id, _)| ["7", "8"].contains(&id.as_str()));
        let want = want.iter().map(|&(id, address)| (id.to_owned(), address.map(str::to_owned)));
        assert_eq!(claims.collect::<BTreeMap<_, _>>(), want.collect::<BTreeMap<_, _>>(), "{:?}", seen.unread);
        Ok(())
    })
}

#[rstest]
#[case::a_machine_of_its_own_account(
    Shelf::digitalocean(droplets),
    "droplets/7",
    retiring(droplet()),
    &[],
    |checkout: &Checkout| Ok(vec![("machine:web", Request::completed(checkout.ordered()?, bought(object::<Machine>(Some("token"), "7"), ())))]),
    true
)]
#[case::no_machine_of_another_account(
    Shelf::digitalocean(droplets),
    "droplets/7",
    retiring(droplet()),
    &[],
    |checkout: &Checkout| Ok(vec![("machine:web", Request::completed(checkout.ordered()?, bought(object::<Machine>(Some("another"), "7"), ())))]),
    false
)]
#[case::the_machine_of_a_failed_order(
    Shelf::digitalocean(droplets),
    "droplets/7",
    retiring(droplet()),
    &[],
    |checkout: &Checkout| Ok(vec![("machine:web", left_by(checkout.ordered()?, object::<Machine>(Some("token"), "7")))]),
    true
)]
#[case::the_database_server_of_a_failed_order(
    Shelf::digitalocean(database),
    "databases/9cc10173-e9ea-4176-9dbc-a4cee4c4ff30",
    environment("production"),
    &["instance:main/runtime"],
    |_: &Checkout| Ok(vec![("instance:main/runtime", left_by(hosted_server(primary(), &[])?, object::<Server>(Some("token"), SERVER)))]),
    true
)]
#[case::the_zone_of_a_failed_order(
    Shelf::cloudflare(|objects| objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": "example.com", "type": "internal" }))),
    "zones/shop",
    environment("production"),
    &["zone:example.com"],
    |_: &Checkout| {
        let zone = declared(environment("production").zone(cloudflare::zone("example.com")))?.zone.ok_or("no zone")?;
        Ok(vec![("zone:example.com", left_by(zone, object::<Zone>(Some("023e105f4ecef8ad9ca31a8372d0c353"), "shop")))])
    },
    true
)]
#[case::no_database_server_with_an_unfinished_restore(
    Shelf::digitalocean(database),
    "databases/9cc10173-e9ea-4176-9dbc-a4cee4c4ff30",
    environment("production"),
    &["instance:main/runtime"],
    |checkout: &Checkout| {
        let (order, server, since) = (hosted_server(primary(), &[])?, object::<Server>(Some("token"), SERVER), checkout.host.started);
        let copy = copied(server.clone(), CopyMethod::Restore, Point::Time(since), since);
        let restore = Request { outcome: None, ..request(Action::Create, RestoredServer { offering: order.provider.clone(), region: Some("fra1".to_owned()), copy, .. }) };
        Ok(vec![("instance:main/runtime", Request::completed(order, bought(server, HostedDetails { .. }))), ("instance:main/backup", restore)])
    },
    false
)]
fn a_removal_takes_along(
    #[case] shelf: Shelf,
    #[case] path: &str,
    #[case] production: Environment,
    #[case] data: &[&str],
    #[case] recorded: fn(&Checkout) -> Outcome<Vec<(&'static str, Request<Infrastructure>)>>,
    #[case] is_gone: bool,
) -> Outcome {
    let shelf = Arc::new(shelf);
    supplied(Arc::clone(&shelf), async || {
        let checkout = Checkout::declaring(&tools(production))?;
        let recorded = recorded(&checkout)?;
        let (owner, _) = *recorded.first().ok_or("nothing is recorded")?;
        for (address, request) in recorded {
            checkout.place(address, request).await?;
        }
        let removed = checkout.remove(naming(data)?).await;
        let is_absent = shelf.change(|objects| objects.get(path).is_none());
        assert_eq!([is_absent, !checkout.holds(owner).await?], [is_gone; 2], "{removed:?}");
        Ok(())
    })
}

#[test]
fn a_retired_prepaid_server_loses_its_renewal_and_runs_on() -> Outcome {
    let paid = Shelf::hostinger(|objects| {
        objects.publish("subscriptions", &json!({ "expires_at": "2126-03-27T11:54:22Z" }));
        objects.stock("virtual-machines", "api/vps/v1/virtual-machines/7", &json!({ "id": 7, "hostname": format!("{}.internal", Owner::name("vm", OWNER)) }));
    });
    supplied(paid, async || {
        let checkout = Checkout::declaring(&tools(retiring(hostinger::vps("KVM 2").data_center(521))))?;
        checkout.place("machine:web", Request::completed(checkout.ordered()?, bought(object::<Machine>(None, "7"), ()))).await?;
        let removals = checkout.removal(naming(&[])?).await?.removals;
        let server = removals.resources.get(&"machine:web".parse()?);
        assert_matches!(server, Some(Effect::Server(ServerRemoval { allocation: Some(Allocation { lifecycle: Lifecycle::Prepaid, .. }), .. })), "the plan says that it runs on");
        checkout.remove(naming(&[])?).await?;
        let account = zirbana_accounts::hostinger::Client::connect("token")?;
        let renewals = account.subscriptions().await?.into_iter().map(|subscription| subscription.is_auto_renewed).collect_vec();
        let servers = account.get::<Vec<Value>>(["vps", "v1", "virtual-machines"], &[]).await?;
        assert_eq!((renewals, servers.len(), checkout.holds("machine:web").await?), (vec![Some(false)], 1, false));
        Ok(())
    })
}

#[test]
fn an_address_goes_to_a_server_that_nobody_has_signed_in_to() -> Outcome {
    let running = |objects: &mut Objects| {
        droplets(objects);
        objects.edit("droplets/7", &json!({ "status": "active" }));
    };
    let shelf = Arc::new(Shelf::digitalocean(running));
    supplied(Arc::clone(&shelf), async || {
        let web = launched();
        let checkout = Checkout::declaring(&tools(environment("production").machines(&web).addresses(reserved_address("front", &web))))?;
        checkout.place("machine:web", Request::completed(checkout.ordered()?, bought(object::<Machine>(Some("token"), "7"), ()))).await?;
        let applied = checkout.apply().await?;
        let holders = shelf.change(|objects| objects.rows("reserved_ips").map(|(_, address)| address["droplet_id"].clone()).collect_vec());
        assert_eq!(holders, [json!(7)], "{}", applied.plan);
        Ok(())
    })
}

// --- [NETWORKS]

#[rstest]
#[case::with_a_machine_that_leaves_too(&["10.30.1.0/24"], "10.30.2.0/24", &["droplet:7"], false)]
#[case::with_a_machine_of_somebody_else(&["10.30.1.0/24"], "10.30.2.0/24", &["droplet:7", "droplet:99"], true)]
#[case::of_a_whole_network_with_another_object_under_the_number_of_that_machine(&[], "10.30.0.0/16", &["droplet:7", "loadbalancer:7"], true)]
fn a_subnet_outlasts_a_removal(#[case] beside: &[&str], #[case] leaving: &str, #[case] members: &[&str], #[case] stays: bool) -> Outcome {
    supplied(suppliers(droplets), async || {
        let stated = iter::chain(beside, iter::once(&leaving).filter(|_| !beside.is_empty())).copied().collect_vec();
        let first = Checkout::declaring(&tools(environment("production").networks(office(&stated))))?;
        first.converge().await?;
        join(leaving, members).await?;
        let next = first.next(retiring(droplet()).networks((!beside.is_empty()).then(|| office(beside))))?;
        next.place("machine:web", Request::completed(next.ordered()?, bought(object::<Machine>(Some("token"), "7"), ()))).await?;
        let settled = next.remove(naming(&[])?).await?.outcomes;
        let is_kept = settled.iter().any(|outcome| matches!(outcome.settlement, Settlement::Kept(Reason::Unnamed(_))));
        assert_eq!((ranges().await?.contains(leaving), is_kept), (stays, stays), "{settled:?}");
        Ok(())
    })
}

#[rstest]
#[case::with_nobody_in_it(&[], &["10.30.1.0/24", "10.30.2.0/25", "10.30.3.0/24"])]
#[case::with_a_machine_of_somebody_else(&["droplet:99"], &["10.30.1.0/24", "10.30.2.0/24", "10.30.3.0/24"])]
fn a_new_subnet_takes_the_range_of_a_former_one(#[case] members: &[&str], #[case] want: &[&str]) -> Outcome {
    supplied(suppliers(droplets), async || {
        let first = Checkout::declaring(&tools(environment("production").networks(office(&["10.30.1.0/24", "10.30.2.0/24", "10.30.3.0/24"]))))?;
        first.converge().await?;
        join("10.30.2.0/24", members).await?;
        let applied = first.next(environment("production").networks(office(&["10.30.1.0/24", "10.30.2.0/25"])))?.converge().await;
        let held = ranges().await?;
        assert_eq!((held.iter().map(String::as_str).collect_vec().as_slice(), applied.is_ok()), (want, members.is_empty()), "{:?}", applied.err());
        Ok(())
    })
}

#[rstest]
#[case::another_size_of_its_gateway(leaving_by(1), &[], leaving_by(2), "network:office/subnet:10.30.1.0/24/gateway")]
#[case::a_firewall_around_its_members(
    environment("production").networks(office(&["10.30.1.0/24"])),
    &["droplet:7"],
    environment("production").networks(guarding(&launched())).machines(launched()),
    "network:office/ingress"
)]
fn a_plan_warns_that_connections_can_break_for(#[case] former: Environment, #[case] members: &[&str], #[case] next: Environment, #[case] address: &str) -> Outcome {
    let publishing = |objects: &mut Objects| {
        droplets(objects);
        ["vpcs", "vpc_nat_gateways"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" })));
    };
    supplied(suppliers(publishing), async || {
        let first = Checkout::declaring(&tools(former))?;
        first.converge().await?;
        join("10.30.1.0/24", members).await?;
        let step = first.next(next)?.step(address).await?;
        assert_eq!((step.action.is_change(), step.interruption), (true, Interruption::Connections), "{step}");
        Ok(())
    })
}

#[rstest]
#[case::beside_a_member_elsewhere(Some(closed("desk")), &["0.0.0.0/0", "::/0"])]
#[case::around_all_members(None, &[])]
fn a_supplier_network_opens_the_port_of_a_mesh_once_a_member_stands_outside_of_it(#[case] elsewhere: Option<zirbana_declarations::Machine>, #[case] admitted: &[&str]) -> Outcome {
    let shelf = Arc::new(Shelf::digitalocean(droplets));
    supplied(Arc::clone(&shelf), async || {
        let web = server("web", droplet()).existing("7");
        let production = environment("production").networks(guarding(&web)).machines(web).machines(elsewhere).mesh(wireguard::network().port(51_999));
        let applied = Checkout::declaring(&tools(production))?.apply().await?;
        let rules = shelf.change(|objects| objects.rows("firewalls").filter_map(|(_, firewall)| firewall["inbound_rules"].as_array()).flatten().cloned().collect_vec());
        let opening = rules.iter().filter(|rule| rule["protocol"] == "udp" && rule["ports"] == "51999");
        let sources = opening.filter_map(|rule| rule["sources"]["addresses"].as_array()).flatten().filter_map(Value::as_str);
        assert_eq!(sources.sorted().collect_vec(), admitted, "{}", applied.plan);
        Ok(())
    })
}

#[rstest]
#[case::beside_one_that_stays(&["data"], &["machine:web"], &["machine:data", "machine:web"])]
#[case::with_the_other_one(&[], &["machine:data", "machine:web"], &[])]
fn a_silent_machine_leaves_its_mesh_once_every_silent_member_knows_or_goes_too(#[case] declared: &[&str], #[case] forgotten: &[&str], #[case] want: &[&str]) -> Outcome {
    const MEMBERS: [(&str, Ipv4Addr, &str); 2] =
        [("data", Ipv4Addr::new(10, 77, 0, 1), "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE="), ("web", Ipv4Addr::new(10, 77, 0, 2), "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=")];
    let meshed = |machines: &[&str]| tools(environment("production").machines(machines.iter().map(|name| closed(name))).mesh(wireguard::network().range("10.77.0.0/24")));
    Checkout::with_suppliers(&meshed(declared), async |checkout| {
        let (range, former) = ("10.77.0.0/24".parse()?, document(&meshed(&["data", "web"]))?.environments.pop().map(Box::new));
        let members = BTreeMap::from(MEMBERS.map(|(name, address, _)| (literal!(Id<Machine>, name), address)));
        let hosts = members.keys().map(|machine| (machine.clone(), HOST_KEY.to_owned())).collect_vec();
        let network = WireguardNetwork { range, port: NonZero::new(51_820).ok_or("a port")?, mtu: NonZero::new(1_280).ok_or("a size")?, members, .. };
        for (name, address, key) in MEMBERS {
            let addresses = nebts![IpAddr::V4(address)];
            let membership = Membership { member: object::<Peer>(Some("token"), key), name: name.to_owned(), interface: "wg0".to_owned(), addresses, ranges: [range.into()].into() };
            let joined = Request::completed(MembershipRequest::Wireguard { range, address }, JoinedMesh { request: OWNER, membership });
            checkout.place(&format!("machine:{name}/mesh:{OWNER}"), joined).await?;
        }
        checkout.place(&format!("mesh:{OWNER}"), Request::completed(MeshConfiguration::Wireguard(network), ConnectedMesh::Peers(BTreeMap::new()))).await?;
        checkout.update(|state| (state.declared = former, state.hosts.extend(hosts))).await?;
        let settled = checkout.remove(naming(forgotten)?).await?.outcomes;
        let state = checkout.state().await?;
        let joined = state.records.iter().filter(|(address, record)| address.kind() == Kind::Mesh && address.segments().len() > 1 && record.current.is_some());
        let joined = joined.map(|(address, _)| Address::from(address.root().clone()).to_string()).collect_vec();
        assert_eq!([state.hosts.keys().map(ToString::to_string).collect_vec(), joined], [want, want].map(|names| names.iter().map(|&name| name.to_owned()).collect_vec()), "{settled:?}");
        Ok(())
    })
}

#[rstest]
#[case::to_a_subnet_that_left("10.30.2.0/24", true)]
#[case::to_a_subnet_that_routes_otherwise_now("10.30.1.0/24", false)]
fn a_machine_forwards_while_a_recorded_route_table_outside_the_definition_leads_there(#[case] routed: &str, #[case] stays: bool) -> Outcome {
    const FORWARDING: &str = "machine:hub/forwarding";
    supplied(suppliers(droplets), async || {
        let hub = server("hub", droplet()).existing("7");
        let checkout = Checkout::declaring(&tools(environment("production").networks(guarding(&hub)).machines(hub)))?;
        let part = |spec| Request { work: NetworkPart { spec, provider: None, origin: None }.into(), ..Request::completed((), ()) };
        let routes = BTreeMap::from([("0.0.0.0/0".parse()?, RouteTarget::Machine("hub".to_owned()))]);
        checkout.place(FORWARDING, part(PartSpec::IpForwarding)).await?;
        let table = Request { dependencies: [FORWARDING.parse()?].into(), ..part(PartSpec::RouteTable { routes }) };
        checkout.place(&format!("network:office/subnet:{routed}/route-table"), table).await?;
        let plan = checkout.inspect().await?;
        let changes = plan.changes.as_ref().ok_or_else(|| plan.to_string())?;
        assert_eq!(changes.find(&FORWARDING.parse()?).is_none(), stays, "{plan}");
        Ok(())
    })
}

#[rstest]
#[case::stays_as_declared(vec![apps_network(Some(data_network())), data_network()], |standing: Request<Infrastructure>| vec![standing], &[])]
#[case::leaves_once_neither_side_declares_it(vec![apps_network(None), data_network()], |standing: Request<Infrastructure>| vec![standing], &[(PEERING, false)])]
#[case::leaves_before_its_network(vec![apps_network(None)], |standing: Request<Infrastructure>| vec![standing], &[("network:data", true), (PEERING, false)])]
#[case::stays_while_its_order_is_open(vec![apps_network(None)], |standing: Request<Infrastructure>| vec![Request { outcome: None, ..standing }], &[("network:data", true), (PEERING, true)])]
#[case::holds_no_network_after_a_refusal(
    vec![apps_network(None)],
    |standing: Request<Infrastructure>| vec![Request { outcome: Some(record::Outcome { at: standing.at, result: Err("peering limit".to_owned()) }), ..standing }],
    &[("network:data", false)]
)]
#[case::holds_no_network_after_its_removal(
    vec![apps_network(None)],
    |standing: Request<Infrastructure>| vec![standing, Request { action: Action::Remove, ..Request::completed((), ()) }],
    &[("network:data", false)]
)]
#[tokio::test]
async fn a_peering(#[case] networks: Vec<Vpc>, #[case] requests: fn(Request<Infrastructure>) -> Vec<Request<Infrastructure>>, #[case] left: &[(&str, bool)]) -> Outcome {
    let checkout = Checkout::declaring(&tools(environment("production").networks(networks)))?;
    let former = declared(environment("production").networks([apps_network(Some(data_network())), data_network()]))?;
    checkout.update(|state| state.declared = Some(Box::new(former))).await?;
    let standing = |address: &str| standing::<NetworkPart>(bought(object::<Network>(Some("token"), address), NetworkDetails { .. }));
    for network in ["network:apps", "network:data"] {
        checkout.place(network, standing(network)).await?;
    }
    let needs = ["network:apps", "network:data"].try_map(str::parse::<Address>)?;
    for request in requests(Request { dependencies: needs.into(), ..standing(PEERING) }) {
        checkout.place(PEERING, request).await?;
    }
    let kept = checkout.removal(naming(&[])?).await?.outcomes.into_iter().map(|outcome| (outcome.target.to_string(), matches!(outcome.settlement, Settlement::Kept(_))));
    let want = left.iter().map(|&(target, is_kept)| (target.to_owned(), is_kept));
    assert_eq!(kept.sorted().collect_vec(), want.sorted().collect_vec(), "true stays, false is asked of its supplier");
    Ok(())
}

// --- [DATABASES]

#[rstest]
#[case::without_a_pooler(PoolAccess::Direct, None)]
#[case::with_a_pooler_of_its_own(PoolAccess::Pooler { host: at("pool.example"), port: PORT }, Some(Pool::PgBouncer { host: at("pool.example"), port: PORT }))]
#[case::with_the_pool_of_its_login(
    PoolAccess::Logins([("shop_next".to_owned(), pool())].into()),
    Some(Pool::Named([("shop_db".to_owned(), [("shop_db".to_owned(), pool())].into())].into()))
)]
#[case::with_the_pool_of_a_former_login(PoolAccess::Logins([("shop_db".to_owned(), pool())].into()), Some(Pool::Named(BTreeMap::new())))]
fn the_state_alone_says_how_a_hosted_database_is_reached(#[case] pools: PoolAccess, #[case] want: Option<Pool>) -> Outcome {
    let document = document(&hosted(environment("production").machines(closed("web"))))?;
    let environment = document.environments.first().ok_or("no declared environment")?;
    let placement = solved(&document, environment, observed(environment))?;
    let instance = placement.resources.instances.iter().exactly_one().map_err(|_| "expected a single instance")?;
    let endpoint = PublicEndpoint { host: at("db.example"), port: PORT, tls: Tls::Authority("its certificate".to_owned()) };
    let credentials = serde_path_to_error::deserialize(json!({ "logins": { "shop_db": { "user": "shop_next", "object": "shop_db", "password": "hush" } } }))?;
    let login = ShareCredentials::Login { password: "former".into() };
    let mut state = Snapshot::default();
    assert!(state.database_endpoint(instance).is_none(), "a server nobody recorded");
    state.services.instances.insert(literal!(Name, "main").into(), Instance { shares: [("shop_db".to_owned(), login)].into(), credentials, .. });
    let mut reached = |pools| -> Outcome<_> {
        let details = HostedDetails { endpoint: Some(endpoint.clone()), pools, .. };
        state.place(&"instance:main/runtime".parse()?, Request::completed(hosted_server(primary(), &["web"])?, bought(object::<Server>(Some("token"), SERVER), details)));
        Ok(state.database_endpoint(instance).map(|DatabaseEndpoint { host, port, tls, pool }| (PublicEndpoint { host, port, tls }, pool)))
    };
    assert_eq!([reached(None)?, reached(Some(pools))?], [None, Some((endpoint, want))], "before its databases are made, and after");
    Ok(())
}

#[rstest]
#[case::the_server_it_has("203.0.113.0/24", Some("7"), true)]
#[case::the_server_before_it("203.0.113.0/24", Some("6"), false)]
#[case::no_server_yet("203.0.113.0/24", None, false)]
#[case::everyone("0.0.0.0/0", None, true)]
fn a_program_waits_until_its_hosted_server_admits_the_machine_it_runs_on(#[case] range: &str, #[case] admitted: Option<&str>, #[case] want: bool) -> Outcome {
    let (production, open) = (environment("production").machines((server("web", droplet()), server("desk", droplet()))), || main().major(18).hosted(hosting(&[range])));
    let (environment, mut state) = (&declared(production.instances(open()))?, Snapshot::default());
    let entry = |id: &str| AdmittedMachine { server: Some(Identity { id: id.to_owned(), immutable: id.to_owned() }), .. };
    let machines = admitted.map(|id| Ok::<_, Box<dyn Error>>((Id::parse_name("web")?, entry(id)))).transpose()?.into_iter().collect();
    let [address, web, desk] = ["instance:main/runtime", "machine:web", "machine:desk"].try_map(str::parse::<Address>)?;
    state.place(&web, standing::<MachineOrder>(bought(object::<Machine>(Some("token"), "7"), ())));
    state.place(&address, Request::completed(hosted_server(open(), &["web"])?, bought(object::<Server>(Some("token"), SERVER), HostedDetails { machines, .. })));
    let admits = [web, desk].map(|host| state.admits(environment, &address, &host));
    assert_eq!(admits, [want, true], "the machine of the app, and one no app of the server runs on");
    Ok(())
}

#[rstest]
#[case::the_administrator_of_a_hosted_server("instance:main/runtime", "instance:main/runtime")]
#[case::a_database_of_another_team("app:web/database:db", "app:web/database:db")]
#[case::an_app_with_a_database_of_another_team("app:web", "app:web/database:db")]
#[tokio::test]
async fn a_rotation_leaves_a_login_to_whoever_issues_it(#[case] selected: Address, #[case] left: Address) -> Outcome {
    let web = app("web", node("web")).processes("web", Process::new()).resources("db", postgres());
    let billing = ExternalEndpoint::new(ExternalEndpointFields::new().url("postgresql://web:indigo@billing.invalid:5432/web"), "billing");
    let bound = override_(&web).resources("db", Binding::endpoint(billing));
    let checkout = Checkout::declaring(&tools(environment("production").machines(closed("web")).overrides(bound)).apps(web))?;
    let ownership = Ownership { category: hosting::ResourceKind::Postgres.into(), engine: Engine::Postgres(None), .. };
    checkout.update(|state| state.services.instances.insert(literal!(Name, "main").into(), Instance { ownership: Some(Box::new(ownership)), .. })).await?;
    checkout.place("instance:main/runtime", serving(primary(), "token", SERVER)?).await?;
    let (receipt, failure) = rotate(&checkout, Requested { addresses: [selected].into(), ..Requested::default() }).await?;
    failure.map_or(Ok(()), Err)?;
    let unsupported = receipt.unsupported.into_keys().collect::<BTreeSet<_>>();
    assert_eq!((receipt.phase, receipt.addresses, unsupported), (Phase::Complete, BTreeSet::new(), [left].into()));
    Ok(())
}
