use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use secrecy::ExposeSecret;
use zirbana::errors::Site;
use zirbana::hosting;
use zirbana::reference::{Address, Origin, Segment};
use zirbana::{View, literal};
use zirbana_accounts::digitalocean::{Team, owner_tag};
use zirbana_accounts::{Conclusion, Deadline, Evidence, Intent, ObjectReference, Owner, ProviderError, Refusal, Resource, Supplier};
use zirbana_accounts_tests::{Answers, Objects, Outcome, Shelf, online};
use zirbana_compute::LoginKey;
use zirbana_compute::machines::{self, Lifecycle, Machine, Size};
use zirbana_declarations::{
    ArchiveDeletion, Backend, BackupSchedule, Binding, BuildContext, Builder, Buildkit, BuildkitTls, Builds, Collection, ContinuousArchiving, Environment, ExternalEndpoint, ExternalEndpointFields,
    PostgresCopies, Process, ResourceKind, SealedFileIdentity, SecretSources, StorageDisposition, Store, Unnamed,
};
use zirbana_declarations::{
    app, backend, backups, bucket, collection, dockerfile, environment, files, ingress, instance, json, machine, node, observation_store, override_, postgres, reserved_address, retire_machine,
    s3_compatible, sealed_file, secret, ssh, telemetry,
};
use zirbana_declarations::{aws, azure, backblaze, cloudflare, digitalocean, hostinger, neon, tailscale};
use zirbana_deployment::accounts::credentials::{ROOT_KEY, Secret};
use zirbana_deployment::accounts::{MissingCredential, Secrets};
use zirbana_deployment::continuity::recovery::Retention;
use zirbana_deployment::continuity::sanitized::sanitizing;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::requirements::unheld;
use zirbana_deployment::retirement::report::{Effect, Reason, Removal, ServerRemoval};
use zirbana_deployment::rotation::{Course, Requested};
use zirbana_deployment::state::logins::Phase;
use zirbana_deployment::state::record::{Instance, Ownership};
use zirbana_deployment::state::work::machines::MachineOrder;
use zirbana_deployment::state::work::servers::{HostedDetails, HostedServer, RestoredServer};
use zirbana_deployment::state::work::{Infrastructure, Supplied, Work};
use zirbana_deployment::{DeploymentError, FailureClass};
use zirbana_dns::zones::Zone;
use zirbana_managed_databases::copies::CopyOrder;
use zirbana_managed_databases::servers::{self, Billing, CopyMethod, Copying, Point, Server};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_project_tests::document;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request, State};
use zirbana_state::StateKey;

use crate::environments::{Checkout, OWNER, bought, declared, naming, object, request, runtime, standing};
use crate::rotation::finish;
use crate::suppliers::{beside, suppliers, team};
use crate::{closed, server, supplied, unprivileged};

// --- [MODULES] -------------------------------------------------------------------------

mod branches;
mod costs;
mod networks;

// --- [VALUES] --------------------------------------------------------------------------

const SERVER: &str = "9cc10173-e9ea-4176-9dbc-a4cee4c4ff30";
const DATABASES: &str = "instance:main/runtime";

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Checkout {
    pub(crate) async fn record_server(&self, server: zirbana_declarations::Machine, account: Option<&str>, id: &str) -> Outcome {
        self.place("machine:web", Request::completed(ordered(server)?, bought(object::<Machine>(account, id), ()))).await
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DEFINITIONS]

fn tools(production: Environment) -> Backend { backend("tools").environments(production) }

fn scaled() -> neon::Postgres { neon::postgres("aws-eu-central-1", neon::Autoscaling::new(0.25, 2.0)) }
fn main() -> zirbana_declarations::Instance { instance(ResourceKind::Postgres, "main") }
fn droplet() -> digitalocean::Droplet { digitalocean::droplet("s-1vcpu-1gb").region("fra1") }
fn hosted() -> zirbana_declarations::Instance { main().major(18).hosted(digitalocean::postgres("fra1", "db-s-1vcpu-1gb").admits("203.0.113.0/24")) }

fn retiring() -> Environment { environment("production").retire_machines(retire_machine("machine:web").storage(StorageDisposition::Delete)) }

fn company() -> Backend {
    let source = node("./web").secrets("NPM_TOKEN", secret(Unnamed)).secrets("DATABASE_URL", secret("STAGING_DB"));
    let (web, site) = (app("web", source).processes("serve", Process::new()), app("site", files("./site")));
    let api = app("api", dockerfile("api/Dockerfile").contexts("ui", BuildContext::app(&web))).settings("stripeKey", secret(Unnamed)).resources("assets", bucket(Unnamed));
    let api = api.processes("serve", Process::new());
    let (builder, entrance) = (Builder::buildkit(Buildkit::new("tcp://127.0.0.1:1").tls(BuildkitTls::new().credential("BUILDER"))), machine("web", ssh("127.0.0.1").port(1)));
    let production = environment("production").apps((&api, &site)).builds(Builds::new().builders(builder)).ingress(ingress(&entrance)).machines((entrance, server("edge", droplet())));
    let production = production.zone(cloudflare::zone("example.com")).backup(backups(backblaze::b2("tools-backup")).schedule(BackupSchedule::new("1d", "7d")));
    tools(production).mesh(tailscale::tailnet("example.org")).hosted(digitalocean::spaces("sfo3").credential("MEDIA")).apps((web, api, site))
}

fn observed(collecting: Collection) -> Backend {
    let observed = tools(environment("production").machines(closed("web")).collection(collecting)).telemetry(telemetry("https://collector.example.org").headers("authorization", "OTLP_TOKEN"));
    observed.apps(app("api", node("api")).processes("serve", Process::new()))
}

// --- [OBJECTS]

fn droplets(objects: &mut Objects) {
    objects.publish("subnets", &json!({ "region": "fra1" }));
    objects.stock("droplets/7", &json!({ "status": "off", "networks": { "v4": [], "v6": [] }, "region": { "slug": "fra1" }, "tags": [owner_tag(OWNER)] }));
}

fn zones(objects: &mut Objects) { objects.stock("zones/shop", &json!({ "type": "internal" })); }

fn databases(objects: &mut Objects) { objects.stock(&format!("databases/{SERVER}"), &json!({ "version": "18", "status": "online", "region": "fra1", "tags": [owner_tag(OWNER)] })); }

fn at_digitalocean(stock: impl Fn(&mut Objects) + Send + Sync + 'static, run: impl AsyncFnOnce(&Shelf) -> Outcome) -> Outcome {
    let shelf = team(stock);
    supplied(beside(&shelf), async || run(&shelf).await)
}

// --- [RECORDS]

fn ordered(server: zirbana_declarations::Machine) -> Outcome<MachineOrder> {
    let production = declared(&environment("production").machines(server))?;
    Ok(production.machines.first().map(MachineOrder::from).ok_or("no declared machine")?)
}

pub(crate) fn serving(instance: zirbana_declarations::Instance, account: &str, id: &str) -> Outcome<Request<Infrastructure>> {
    Ok(Request::completed(hosted_server(instance)?, bought(object::<Server>(Some(account), id), HostedDetails { .. })))
}

async fn left_by<T: Resource>(work: impl Into<Work>, supplier: &dyn Supplier<T>, ordered: T::Request<'_>, id: &str) -> Outcome<Request<Infrastructure>> {
    let (intent, lost) = (Intent::<T>::Create(&ordered), request(Action::Create, work));
    let mut order = intent.order(OWNER)?;
    let found = supplier.reconcile(intent, &mut order, Some(Evidence::Object(id)), &mut Deadline::after(Duration::from_mins(1))).await?;
    assert_matches!(found, Conclusion::Settled(Some(_)), "the object of the order stands at its supplier");
    Ok(Request { id: OWNER, orders: vec![order], state: State::Rejected { at: lost.at, reason: "no capacity".to_owned() }, ..lost })
}

fn hosted_server(instance: zirbana_declarations::Instance) -> Outcome<HostedServer> {
    let provider = declared(&environment("production").instances(instance))?.instances.pop().and_then(|instance| instance.hosted).ok_or("no hosted server")?;
    let major = const { NonZero::new(18).unwrap() };
    Ok(HostedServer { instance: literal!(Name, "main").into(), resource: "db-0".to_owned(), provider, major, consumers: BTreeSet::new(), origin: Origin::Create, .. })
}

fn copied(source: ObjectReference, method: CopyMethod) -> CopyOrder {
    let capacity = servers::Capacity { size: "db-s-1vcpu-1gb".to_owned(), nodes: None, storage_bytes: None, .. };
    let copying = Copying { method, billing: Billing { .. }, .. };
    CopyOrder { source, point: Point::Latest, since: Timestamp::now(), copying, capacity, network: None, sources: None, parameters: BTreeMap::new(), expires_at: None }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CREDENTIALS]

#[rstest]
#[case::of_its_suppliers_builders_archives_and_secrets(
    company(),
    &["app:api", "app:api/setting:stripeKey", "app:site", "app:web", "backend", "environment:production", "instance:bucket-app-api-assets", "machine:edge", "machine:web", "zone:example.com"],
    &[]
)]
#[case::of_the_collector_its_apps_export_to(observed(collection()), &["app:api", "backend"], &[])]
#[case::of_the_collector_a_store_exports_to(observed(collection().stores(observation_store(closed("web"), "127.0.0.1:4318", "https://receiver.example.org"))), &["backend"], &["app:api"])]
#[tokio::test]
async fn a_plan_names_each_reader_of_a_login_that_nobody_can_read(#[case] declared: Backend, #[case] readers: &[&str], #[case] others: &[&str]) -> Outcome {
    let absent = |name: &str| sealed_file(name, SealedFileIdentity::file("absent.identity"));
    let plan = Checkout::declaring(&declared.secrets(SecretSources::new().application(absent("application.age")).suppliers(absent("suppliers.age"))))?.inspect().await?;
    let refused = plan.unresolved().filter(|cause| cause.class() == FailureClass::Refused).filter_map(|cause| Some(cause.site()?.subject.to_string())).collect::<BTreeSet<_>>();
    assert_eq!(readers.iter().chain(others).filter(|reader| refused.contains(**reader)).collect_vec(), readers.iter().collect_vec(), "{plan}");
    Ok(())
}

#[rstest]
#[case::nothing_set(aws::s3("state").into(), &[], &[])]
#[case::nothing_set_under_a_prefix(aws::s3("state").credential("TEAM").into(), &[], &["backend"])]
#[case::half_a_key(aws::s3("state").into(), &["AWS_ACCESS_KEY_ID"], &["backend"])]
#[case::client_id_alone(azure::blob("shop", "state").into(), &["AZURE_CLIENT_ID"], &[])]
#[case::client_id_beside_half_a_github_login(azure::blob("shop", "state").into(), &["AZURE_CLIENT_ID", "AZURE_GITHUB_TENANT_ID"], &["backend"])]
#[case::workload_identity_with_a_tenant_of_no_prefix(
    azure::blob("shop", "state").credential("TEAM").into(),
    &["TEAM_AZURE_CLIENT_ID", "TEAM_AZURE_FEDERATED_TOKEN_FILE", "AZURE_TENANT_ID"],
    &["backend"]
)]
fn an_incomplete_login_never_falls_back_to_that_of_the_computer(#[case] store: Store, #[case] held: &[&str], #[case] readers: &[&str]) -> Outcome {
    let store = document(&backend("tools").state(store))?.state.ok_or("no state store")?;
    let held = Secrets::new(held.iter().map(|&name| (name.to_owned(), "token".into())).collect(), true);
    let refused = unheld([(Secret::from(&store), Segment::Backend.into())], &held);
    assert_eq!(refused.map(|refusal| refusal.at.subject.to_string()).collect_vec(), readers);
    Ok(())
}

#[rstest]
#[case::the_key_that_seals_it(ROOT_KEY)]
#[case::a_part_of_the_login_to_its_store("AWS_SECRET_ACCESS_KEY")]
fn a_state_is_not_opened_without(#[case] absent: &str) -> Outcome {
    let (checkout, key) = (Checkout::declaring(&tools(environment("production")).state(aws::s3("state")))?, StateKey::generate());
    let held = [("AWS_ACCESS_KEY_ID", "trial"), ("AWS_SECRET_ACCESS_KEY", "trial"), (ROOT_KEY, key.expose_secret())];
    let held = held.map(|(name, value)| (name, (name != absent).then_some(value)));
    let refused = temp_env::with_vars(held, || runtime()?.block_on(async { Outcome::Ok(checkout.operator()?.inspect(&checkout.environment).await.err()) }))?;
    let is_key = refused.as_ref().and_then(DeploymentError::find::<MissingCredential>).map(|MissingCredential(secret)| matches!(secret, Secret::Named(_)));
    assert_eq!(is_key, Some(absent == ROOT_KEY), "{refused:?}");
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
#[case::with_every_login(main().hosted(scaled()), &[("web", Some("NEON_API_KEY B2_APPLICATION_KEY_ID B2_APPLICATION_KEY COPIES_NEON_API_KEY"))], &[])]
#[case::from_a_machine_without_the_login_of_the_branches(main(), &[("web", Some("B2_APPLICATION_KEY_ID B2_APPLICATION_KEY"))], &["`machine:web` `environment:production`"])]
fn sanitized_archives_are_made(#[case] main: zirbana_declarations::Instance, #[case] controllers: &[(&str, Option<&str>)], #[case] refused: &[&str]) -> Outcome {
    let shop = app("shop", node("shop")).processes("web", Process::new()).resources("db", postgres().copies(PostgresCopies::new()));
    let copies = backups(backblaze::b2("tools-backup")).sanitized(BackupSchedule::new("1d", "7d")).branches(scaled().credential("COPIES"));
    let document = document(&tools(environment("production").machines(closed("web")).instances(main).backup(copies)).apps(shop))?;
    let environment = document.environments.first().ok_or("no declared environment")?;
    let given = |names: &str| Secrets::new(names.split_whitespace().map(|name| (name.to_owned(), "token".into())).collect(), false);
    let controllers = controllers.iter().map(|(machine, names)| (literal!(Id<Machine>, machine), names.map(given))).collect();
    let servers = environment.instances.iter().map(|instance| (instance.id.name(), instance.hosted.as_ref()));
    let refusals = sanitizing(environment, servers, &controllers).err();
    assert_eq!(refusals.into_iter().flatten().map(|refusal| refusal.related.iter().map(Site::to_string).join(" ")).sorted().collect_vec(), refused);
    Ok(())
}

#[tokio::test]
async fn a_source_of_secrets_that_failed_is_read_again_within_the_run_and_then_kept() -> Outcome {
    let source = SecretSources::new().application(sealed_file("application.age", SealedFileIdentity::file("application.identity")));
    let (checkout, key) = (Checkout::declaring(&backend("tools").secrets(source))?, StateKey::generate());
    fs_err::write(checkout.host.home.join("application.identity"), key.expose_secret())?;
    let sealed = key.expose_secret().parse::<StateKey>()?.readers().seal(&serde_json::to_vec(&json!({ "STRIPE_KEY": "token" }))?)?;
    let (view, run, file) = (View::local(&checkout.document), Run::new("plan"), checkout.host.root.join("application.age"));
    let reads = run.connected(async |run| {
        let read = async || Secrets::application(&view, run, &checkout.host).await.ok().map(|held| held.names.keys().cloned().collect_vec());
        let before = read().await;
        fs_err::write(&file, sealed)?;
        let after = read().await;
        fs_err::remove_file(&file)?;
        Outcome::Ok([before, after, read().await])
    });
    let held = Some(vec!["STRIPE_KEY".to_owned()]);
    assert_eq!(reads.await?, [None, held.clone(), held], "without the file, once it is there, and after it is gone");
    Ok(())
}

#[rstest]
#[case::that_writes("S3_SESSION_TOKEN")]
#[case::that_deletes("DELETE_S3_SESSION_TOKEN")]
fn continuous_archives_are_refused_with_a_login_that_ends(#[case] session: &str) -> Outcome {
    let login = ["S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY", "DELETE_S3_ACCESS_KEY_ID", "DELETE_S3_SECRET_ACCESS_KEY", session].map(|name| (name, Some("trial")));
    let planning = || {
        online(Answers(|_| None), async |_| {
            let shop = app("shop", node("shop")).processes("web", Process::new()).resources("db", postgres());
            let archives = backups(s3_compatible("archives", "https://s3.example.org", "local")).continuous(ContinuousArchiving::new("14d")).deletion(ArchiveDeletion::new("DELETE"));
            let plan = Checkout::declaring(&tools(environment("production").machines(closed("web")).backup(archives)).apps(shop))?.inspect().await?;
            let is_refused = |failure: &DeploymentError| matches!(failure.find(), Some(ProviderError::Refused { resource, refusal: Refusal::Unsupported(_), .. }) if resource == "archives");
            assert!(plan.inventory.failures.iter().any(is_refused), "{plan}");
            Ok(())
        })
    };
    temp_env::with_vars(login, planning)
}

// --- [OBJECTS]

#[test]
fn the_objects_of_an_account_show_a_changed_reference_to_a_borrowed_machine() -> Outcome {
    let two = |objects: &mut Objects| ["droplets/7", "droplets/8"].into_iter().for_each(|place| objects.stock(place, &json!({ "region": { "slug": "fra1" } })));
    supplied(suppliers(two), async || {
        let checkout = Checkout::with(&environment("production").machines(server("web", droplet()).existing("8")))?;
        let former = ObjectReference { owner: None, ..object::<Machine>(Some("token"), "7") };
        checkout.place("machine:web", standing::<MachineOrder>(Supplied { object: former, origin: Origin::Existing("7".to_owned()), details: () })).await?;
        let claims = async |undeclared| -> Outcome<_> {
            let (seen, _) = Box::pin(checkout.operator()?.account_objects(undeclared)).await?;
            let machines = seen.holdings.objects.into_iter().filter(|object| ["7", "8"].contains(&object.identity.id.as_str()));
            Ok(machines.map(|object| (object.identity.id, object.address.map(|address| address.to_string()))).sorted().collect_vec())
        };
        let (former, declared) = (("7".to_owned(), None), ("8".to_owned(), Some("machine:web".to_owned())));
        assert_eq!([claims(false).await?, claims(true).await?], [vec![former.clone(), declared], vec![former]], "all of them, and those nobody declares");
        Ok(())
    })
}

#[test]
fn an_address_goes_to_a_server_that_nobody_has_signed_in_to() -> Outcome {
    let running = |objects: &mut Objects| {
        droplets(objects);
        objects.edit("droplets/7", &json!({ "status": "active" }));
    };
    at_digitalocean(running, async |shelf| {
        let web = machine("web", droplet().launch(digitalocean::Launch::new("debian-13-x64"))).connection(unprivileged());
        let checkout = Checkout::with(&environment("production").machines(&web).addresses(reserved_address("front", &web)))?;
        checkout.record_server(web, Some("token"), "7").await?;
        let applied = checkout.apply().await?;
        let holders = shelf.change(|objects| objects.rows("reserved_ips").map(|(_, address)| address["droplet"]["id"].clone()).collect_vec());
        assert_eq!(holders, [json!(7)], "{}", applied.plan);
        Ok(())
    })
}

// --- [REMOVALS]

#[rstest]
#[case::the_server_it_retires(Shelf::digitalocean(droplets), retiring(), "machine:web", &[], "droplets", async || {
    Outcome::Ok(Request::completed(ordered(server("web", droplet()))?, bought(object::<Machine>(Some("token"), "7"), ())))
})]
#[case::the_server_of_a_failed_order(Shelf::digitalocean(droplets), retiring(), "machine:web", &[], "droplets", async || {
    let order = machines::MachineOrder { size: Size::Named("s-1vcpu-1gb".to_owned()), .. };
    let request = machines::Request { name: "web", order: &order, login: LoginKey { user: "deploy", public: "" }, .. };
    left_by::<Machine>(ordered(server("web", droplet()))?, &Team::connect("token", None)?, request, "7").await
})]
#[case::the_database_server_of_a_failed_order(Shelf::digitalocean(databases), environment("production"), DATABASES, &[DATABASES], "databases", async || {
    let capacity = servers::Capacity { size: "db-s-1vcpu-1gb".to_owned(), nodes: None, storage_bytes: None, .. };
    let origin = servers::Origin::Empty { engine: servers::Engine::Postgres, version: None, administrator: None };
    let request = servers::Request { name: "db-0", origin, capacity: &capacity, .. };
    left_by::<Server>(hosted_server(hosted())?, &Team::connect("token", None)?, request, SERVER).await
})]
#[case::the_zone_of_a_failed_order(Shelf::cloudflare(zones), environment("production"), "zone:example.com", &["zone:example.com"], "zones", async || {
    let zone = declared(&environment("production").zone(cloudflare::zone("example.com")))?.zone.ok_or("no zone")?;
    left_by::<Zone>(zone, &zirbana_accounts::cloudflare::Account::connect("token")?, "example.com", "shop").await
})]
fn a_removal_deletes(
    #[case] shelf: Shelf,
    #[case] production: Environment,
    #[case] address: &str,
    #[case] data: &[&str],
    #[case] kind: &str,
    #[case] recorded: impl AsyncFn() -> Outcome<Request<Infrastructure>>,
) -> Outcome {
    let shelf = Arc::new(shelf);
    supplied(Arc::clone(&shelf), async || {
        let checkout = Checkout::with(&production)?;
        checkout.place(address, recorded().await?).await?;
        let held = shelf.change(|objects| objects.counts());
        let removed = checkout.remove(naming(data)?).await;
        let left = shelf.change(|objects| objects.counts());
        let is_forgotten = checkout.state().await?.records.values().all(Record::is_vacant);
        assert_eq!((held.into_keys().filter(|kind| !left.contains_key(kind)).collect_vec(), is_forgotten), (vec![kind.to_owned()], true), "{removed:?}");
        Ok(())
    })
}

#[test]
fn a_retired_prepaid_server_loses_its_renewal_and_runs_on() -> Outcome {
    let shelf = Arc::new(Shelf::hostinger(|objects| {
        objects.publish("subscriptions", &json!({ "expires_at": "2126-03-27T11:54:22Z" }));
        objects.stock("api/vps/v1/virtual-machines/7", &json!({ "hostname": format!("{}.internal", Owner::name("vm", OWNER)) }));
    }));
    supplied(Arc::clone(&shelf), async || {
        let checkout = Checkout::with(&retiring())?;
        checkout.record_server(server("web", hostinger::vps("KVM 2").data_center(521)), None, "7").await?;
        let planned = checkout.removal(naming(&[])?).await?.removals;
        let is_prepaid = |removal: &Removal| matches!(removal.effect, Effect::Server(ServerRemoval { lifecycle: Lifecycle::Prepaid { .. }, .. }));
        assert_eq!(planned.iter().map(is_prepaid).collect_vec(), [true], "the plan says that it runs on: {planned:?}");
        checkout.remove(naming(&[])?).await?;
        let renewals = zirbana_accounts::hostinger::Client::connect("token")?.subscriptions().await?.into_iter().map(|subscription| subscription.is_auto_renewed).collect_vec();
        let is_forgotten = checkout.state().await?.records.values().all(Record::is_vacant);
        assert_eq!((renewals, shelf.change(|objects| objects.counts()["virtual-machines"]), is_forgotten), (vec![Some(false)], 1, true));
        Ok(())
    })
}

#[test]
fn a_hosted_server_stays_while_an_unfinished_restore_reads_it() -> Outcome {
    supplied(Shelf::digitalocean(databases), async || {
        let (checkout, source) = (Checkout::with(&environment("production"))?, object::<Server>(Some("token"), SERVER));
        let restore = RestoredServer { offering: hosted_server(hosted())?.provider, copy: copied(source, CopyMethod::Restore), .. };
        checkout.place(DATABASES, serving(hosted(), "token", SERVER)?).await?;
        checkout.place("instance:main/backup", request(Action::Create, restore)).await?;
        let refused = checkout.remove(naming(&[DATABASES])?).await;
        assert_matches!(refused.as_ref().err().and_then(DeploymentError::find), Some(Reason::Restoring(_, Retention::Source)), "{refused:?}");
        Ok(())
    })
}

// --- [DATABASES]

#[rstest]
#[case::the_administrator_of_a_hosted_server(DATABASES, DATABASES)]
#[case::a_database_of_another_team("app:web/database:db", "app:web/database:db")]
#[case::an_app_with_a_database_of_another_team("app:web", "app:web/database:db")]
#[tokio::test]
async fn a_rotation_leaves_a_login_to_whoever_issues_it(#[case] selected: &str, #[case] left: &str) -> Outcome {
    let [selected, left] = [selected, left].try_map(str::parse::<Address>)?;
    let web = app("web", node("web")).processes("web", Process::new()).resources("db", postgres());
    let billing = ExternalEndpoint::new(ExternalEndpointFields::new().url("postgresql://web:indigo@billing.invalid:5432/web"), "billing");
    let bound = override_(&web).resources("db", Binding::endpoint(billing));
    let checkout = Checkout::declaring(&tools(environment("production").machines(closed("web")).overrides(bound)).apps(web))?;
    let ownership = Ownership { category: hosting::ResourceKind::Postgres.into(), engine: ServiceEngine::Postgres, .. };
    checkout.update(|state| state.services.instances.insert(literal!(Name, "main").into(), Instance { ownership: Some(Box::new(ownership)), .. })).await?;
    checkout.place(DATABASES, serving(hosted(), "token", SERVER)?).await?;
    let rotated = finish(&checkout, Requested { course: Course::Renew([selected].into()), ..Requested::default() }).await?;
    assert_eq!((rotated.phase, rotated.addresses, rotated.unsupported.into_keys().collect()), (Phase::Complete, BTreeSet::new(), BTreeSet::from([left])));
    Ok(())
}
