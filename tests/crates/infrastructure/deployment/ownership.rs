use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jiff::Timestamp;
use proptest::{prop_assert_ne, property_test};
use rstest::rstest;
use serde_json::json;
use uuid::Uuid;
use zirbana::errors::Subject;
use zirbana::hosting;
use zirbana::literal;
use zirbana::names::Domain;
use zirbana::provider::{Store, aws};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Origin, Segment};
use zirbana::volume::Storage;
use zirbana_accounts::ObjectReference;
use zirbana_accounts_tests::{Outcome, Shelf};
use zirbana_backup::{Archive, Expiry};
use zirbana_compute::machines::Machine;
use zirbana_declarations::digitalocean::{self, Launch};
use zirbana_declarations::{App, Backend, Binding, Container, Environment, Process, ResourceKind, Route, SealedFileIdentity, SecretSources, Unnamed, cloudflare};
use zirbana_declarations::{app, backend, bucket, container, environment, image, ingress, instance, machine, node, override_, postgres, route, sealed_file};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::definition::disclosure::Withheld;
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::ownership::checkout;
use zirbana_deployment::plan::inventory::Stays;
use zirbana_deployment::requests::Unary;
use zirbana_deployment::requests::machines::Replace;
use zirbana_deployment::retirement::report::{Settlement, Target};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::availability::{AwaitedArchive, AwaitedSource, Condition, Evidence, Fenced};
use zirbana_deployment::state::record::{Cluster, Engine, Instance, Location, Member, Ownership, Reader};
use zirbana_deployment::state::release::Replica;
use zirbana_deployment::state::replication::Replication;
use zirbana_deployment::state::volumes::{AnonymousVolume, Layout, MountPoint, NamedVolume, Place, Volumes};
use zirbana_deployment::state::work::databases::Share;
use zirbana_deployment::state::work::machines::MachineOrder;
use zirbana_deployment::state::work::routes::Announcement;
use zirbana_deployment::state::work::{Supplied, continuity};
use zirbana_dns::zones;
use zirbana_object_storage::servers;
use zirbana_placement::services::{self, ShareKind};
use zirbana_project_tests::document;
use zirbana_provisioning::record::Request;
use zirbana_state::StateFailure;

use crate::aliases::HOST_KEY;
use crate::environments::{Checkout, OWNER, bought, declared, naming, object, settled, unserved};
use crate::{closed, supplied, unprivileged};

// --- [VALUES] --------------------------------------------------------------------------

const BUCKET: &str = "app:shop/bucket:media";

const DATABASE: &str = "app:shop/database:db";

pub(crate) const SERVER: &str = "instance:store";

const ZONE: &str = "zone:example.com";

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) struct Stored<'server> {
    pub data: &'server str = DATABASE,
    pub machines: &'server [&'server str],
    pub protected: Option<&'server str> = None,
    pub readers: BTreeMap<String, Reader> = BTreeMap::new(),
}

impl Stored<'_> {
    pub(crate) async fn within(self, backend: &Backend) -> Outcome<Checkout> { Checkout::holding(document(backend)?, |state| self.record(state)).await }

    pub(crate) fn record(self, state: &mut Snapshot) -> Outcome {
        let Self { data, machines, protected, readers } = self;
        let machines = machines.iter().map(|machine| literal!(Id<Machine>, machine)).collect::<Vec<_>>();
        let writer = machines.first().ok_or("no machine runs the server")?;
        let (category, engine, held) = match data {
            BUCKET => (hosting::ResourceKind::Bucket, Engine::ObjectStorage(servers::Engine::Seaweedfs), Request::completed(share(data, "shop", Origin::Create, ShareKind::Prefix)?, ())),
            _ => {
                state.writers.insert(SERVER.parse()?, Replication::new(writer.clone(), "7-1-0/1000000".parse()?));
                let database = share(data, "shop", Origin::Create, ShareKind::Database { extensions: BTreeSet::new(), structure: None, .. })?;
                (hosting::ResourceKind::Postgres, Engine::Postgres(Some(Cluster { system: Some(7), ..Cluster::default() })), Request::completed(database, ()))
            }
        };
        let declared = protected.filter(|address| *address == SERVER).map(str::parse).transpose()?;
        let ownership = Ownership { category: category.into(), engine, declared, shares: [("shop".to_owned(), data.parse()?)].into(), readers, .. };
        let slot = |machine: &Id<{ Kind::Machine }>| (machines.len() > 1).then(|| machine.name().to_string());
        let members = machines.iter().map(|machine| (Location::Machine(machine.clone()), Member { slot: slot(machine), .. })).collect();
        state.services.instances.insert(literal!(Name, "store").into(), Instance { members, ownership: Some(Box::new(ownership)), .. });
        state.hosts.insert(writer.clone(), HOST_KEY.to_owned());
        machines.iter().try_for_each(|machine| volume_on(state, machine, SERVER))?;
        state.place(&data.parse()?, Request { protected: protected == Some(data), ..held });
        state.place(&format!("{SERVER}/runtime").parse()?, Request { protected: protected == Some(SERVER), ..Request::completed((), ()) });
        Ok(())
    }
}

pub(crate) fn share(owner: &str, name: &str, origin: Origin, kind: ShareKind) -> Outcome<Share> {
    let declared = services::Share { owner: owner.parse()?, kind, native_name: name.to_owned(), origin, replicas: 0 };
    Ok(Share { declared, schema: None })
}

fn volume_on(state: &mut Snapshot, machine: &Id<{ Kind::Machine }>, owner: &str) -> Outcome {
    let replica = Replica { owner: owner.parse()?, target: Some(machine.clone().into()), number: None };
    state.volumes.anonymous.insert(MountPoint { replica, path: "/data".to_owned() }, AnonymousVolume { volume: owner.replace([':', '/'], "."), created: None });
    Ok(())
}

fn named(volume: &str, storage: Storage, layout: Layout, machines: &[&str]) -> NamedVolume {
    let on = machines.iter().map(|machine| ComputeTarget::Machine(literal!(Id<Machine>, machine))).collect();
    NamedVolume { volume: volume.to_owned(), place: Place::Directory { storage, id: Uuid::from_u128(1), layout }, on, .. }
}

fn shared(volume: &str, machines: &[&str]) -> NamedVolume { named(volume, literal!(Id<SharedFilesystem>, "media").into(), Layout::Files { folder: Uuid::from_u128(2), several: true }, machines) }

pub(crate) fn archives() -> Outcome<Withheld<Store>> { Ok(Store::Aws(aws::S3 { bucket: "archives".parse()?, .. }).into()) }

pub(crate) fn archive(service: &str, name: &str) -> Archive {
    let subject = zirbana_backup::Subject { service: service.to_owned(), name: name.to_owned() };
    Archive { subject, id: Uuid::nil(), captured: Timestamp::UNIX_EPOCH, expiry: Expiry::Scheduled, version: None, bytes: 1024, sha256: [0; 32], hold: None, description: json!({}) }
}

fn awaiting(owner: &str) -> Outcome<Condition> {
    let awaited = AwaitedArchive { reservation: Uuid::nil(), store: archives()?, source: AwaitedSource::Archive(archive("store", "shop")), owners: BTreeSet::from([owner.parse()?]) };
    let lost = continuity::Data::Database(continuity::Database { instance: literal!(Name, "store").into(), name: "shop".to_owned() });
    Ok(Condition { awaiting: BTreeMap::from([(lost, awaited)]), ..Condition::default() })
}

fn shop() -> App { app("shop", image(unserved("shop"))) }

fn slots(state: &Snapshot) -> BTreeMap<String, Option<String>> {
    let members = state.services.instances.values().flat_map(|server| &server.members);
    members.map(|(location, member)| (location.to_string(), member.slot.clone())).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CHECKOUTS]

#[property_test]
fn checkout_paths_with_the_same_folder_name_get_distinct_dns_names(#[strategy = "[a-zA-Z0-9_. \u{645}-]{1,80}"] folder: String) {
    let backend = literal!(Name, "tools");
    let [first, second] = ["/one/work", "/two/work"].map(|parent| Domain::try_new(checkout(&backend, &Path::new(parent).join(&folder)).container_name("web")));
    prop_assert_ne!(first?, second?);
}

// --- [ROUTES]

#[rstest]
#[case::implied(|_: &App, _: &Container| Vec::new())]
#[case::stated(|shop: &App, search: &Container| vec![route(shop), route(search).zone(cloudflare::zone("example.net").credential("SEARCH"))])]
#[tokio::test]
async fn a_selected_app_requires_credentials_only_for_the_zone_it_publishes_in(#[case] routes: fn(&App, &Container) -> Vec<Route>) -> Outcome {
    let (web, search) = (closed("web"), container("search", "127.0.0.1:1/search").port(7700));
    let shop = app("shop", node("./shop")).processes("serve", Process::new().port(8080));
    let production = environment("production")
        .ingress(ingress(&web))
        .machines(&web)
        .secrets(SecretSources::new().suppliers(sealed_file("supplier.age", SealedFileIdentity::file("absent.identity"))))
        .zone(cloudflare::zone("example.com").credential("SHOP"))
        .routes(routes(&shop, &search))
        .containers(&search);
    let planned = Checkout::declaring(&backend("tools").apps(&shop).environments(production))?.planned(&Apps::from(["app:shop".parse()?])).await?;
    let missing = planned.inventory.missing.iter().filter_map(|missing| match &missing.refusal.at.subject {
        Subject::Declared(address) if matches!(address.root(), Segment::Zone(_)) => Some(address),
        _ => None,
    });
    assert_eq!(missing.collect::<Vec<_>>(), [&ZONE.parse::<Address>()?]);
    Ok(())
}

// --- [RETENTION]

#[rstest]
#[case::with_adopt_left_out(|zone: digitalocean::Zone| zone)]
#[case::under_existing(|zone: digitalocean::Zone| zone.existing("example.com"))]
#[tokio::test]
async fn a_zone_the_environment_uses_is_never_offered_for_deletion(#[case] stated: fn(digitalocean::Zone) -> digitalocean::Zone) -> Outcome {
    let adopted = declared(environment("production").zone(digitalocean::zone("example.com").adopt("example.com")))?.zone.ok_or("no zone is declared")?;
    let taken = Supplied { origin: Origin::Adopt { id: "example.com".to_owned(), mark: None }, ..bought(object::<zones::Zone>(None, "example.com"), ()) };
    let checkout = Checkout::declaring(&backend("tools").environments(environment("production").zone(stated(digitalocean::zone("example.com")))))?;
    checkout.place(ZONE, Request::completed(adopted, taken)).await?;
    assert_matches!(checkout.remove(naming(&[ZONE])?).await, Err(DeploymentError::Destination { name, .. }) if name == ZONE);
    let applied = checkout.apply().await?;
    assert_eq!(applied.plan.inventory.undeclared, BTreeMap::new());
    Ok(())
}

#[tokio::test]
async fn a_public_route_nobody_answers_is_named_once_and_forgotten() -> Outcome {
    const ROUTE: &str = "route:shop.example.com";
    let checkout = Checkout::declaring(&backend("tools").environments(environment("production")))?;
    checkout.place(ROUTE, settled(Announcement { zone: ZONE.parse()?, .. })).await?;
    let route = ROUTE.parse::<Address>()?;
    for (attempt, named) in [("first", BTreeMap::from([(route.clone(), Stays::Read)])), ("second", BTreeMap::new())] {
        let applied = checkout.apply().await?;
        assert_eq!((checkout.state().await?.record(&route).is_some(), &applied.plan.inventory.undeclared), (false, &named), "{attempt} apply");
    }
    Ok(())
}

#[tokio::test]
async fn a_complete_apply_forgets_each_machine_it_no_longer_uses_unless_it_holds_data_or_was_made_here() -> Outcome {
    let (left, held) = (declared(environment("production").machines(closed("left")))?, declared(environment("production").machines(["made", "read"].map(closed)))?);
    let checkout = Stored { machines: &["store"], .. }.within(&backend("tools").environments(environment("production"))).await?;
    let recording = checkout.update(|state| {
        state.hosts.extend(["left", "made", "old", "read"].map(|machine| (literal!(Id<Machine>, machine), HOST_KEY.to_owned())));
        for (machine, (origin, owner)) in held.machines.iter().zip([(Origin::Create, Some(OWNER)), (Origin::Existing("1".to_owned()), None)]) {
            let server = Supplied { object: ObjectReference { owner, ..object::<Machine>(None, "1") }, origin, details: () };
            state.place(&(&machine.id).into(), Request::completed(MachineOrder::from(machine), server));
        }
        state.declared = Some(Box::new(left));
    });
    recording.await?;
    let applied = checkout.apply().await?;
    let state = checkout.state().await?;
    let [read, made] = ["machine:read", "machine:made"].map(|machine| machine.parse().map(|address| state.record(&address).is_some()));
    assert_eq!((state.hosts.keys().map(|machine| machine.name().as_ref()).collect::<Vec<&str>>(), read?, made?), (vec!["left", "made", "store"], false, true), "{}", applied.plan);
    let machines = applied.plan.inventory.undeclared.iter().filter(|(address, _)| address.kind() == Kind::Machine).map(|(address, stays)| (address.to_string(), stays));
    let want = [("machine:left", &Stays::Former), ("machine:old", &Stays::Read), ("machine:read", &Stays::Read)];
    assert_eq!(machines.collect::<Vec<_>>(), want.map(|(machine, stays)| (machine.to_owned(), stays)));
    Ok(())
}

#[tokio::test]
async fn a_server_of_the_team_that_left_is_forgotten_by_its_name_and_what_others_need_of_it_stays() -> Outcome {
    let (old, left, awaited) = (literal!(Id<Machine>, "old"), declared(environment("production").machines(closed("old")))?, awaiting("app:ledger/database:db")?);
    let checkout = Stored { machines: &["old"], .. }.within(&backend("tools").environments(environment("production"))).await?;
    let recording = checkout.update(|state| -> Outcome {
        state.declared = Some(Box::new(left));
        ["container:page", "app:shop/process:serve"].iter().try_for_each(|owner| volume_on(state, &old, owner))?;
        state.volumes.named.insert("volume:videos".parse()?, shared("videos", &["old", "web"]));
        let fence = Fenced { evidence: Evidence::Gone { server: "7".to_owned() }, at: Timestamp::UNIX_EPOCH };
        state.conditions.insert(old.clone(), Condition { fences: BTreeMap::from([("instance:store/machine:old".parse()?, fence)]), ..awaited.clone() });
        Ok(())
    });
    recording.await??;
    let unanswered = checkout.remove(naming(&[])?).await?;
    let state = checkout.state().await?;
    assert_eq!((unanswered.is_partial(), state.hosts.len(), state.volumes.anonymous.len()), (true, 1, 3), "a server that does not answer: {unanswered}");

    let applied = checkout.remove(naming(&["machine:old"])?).await?;
    let state = checkout.state().await?;
    let storing = state.volumes.anonymous.keys().map(|point| point.replica.owner.to_string()).collect::<Vec<_>>();
    assert_eq!((state.hosts.len(), storing, slots(&state).into_keys().collect::<Vec<_>>()), (0, vec![SERVER.to_owned()], vec!["machine:old".to_owned()]), "{applied}");
    assert_eq!(state.volumes.named.into_values().collect::<Vec<_>>(), [shared("videos", &["web"])], "the volume it shared");
    assert_eq!(state.conditions, BTreeMap::from([(old, awaited)]), "the archive that waits to be restored, without the fence");
    Ok(())
}

#[rstest]
#[case::a_docker_volume([(); 2].map(|()| NamedVolume { volume: "files".to_owned(), place: Place::Docker { created: Timestamp::UNIX_EPOCH }, .. }))]
#[case::a_directory_of_a_disk(["first", "second"].map(|volume| named(volume, literal!(Id<Disk>, "data").into(), Layout::Files { folder: Uuid::new_v4(), several: false }, &["web"])))]
#[case::a_directory_of_a_shared_filesystem([("first", "web"), ("second", "edge")].map(|(volume, on)| shared(volume, &[on])))]
#[tokio::test]
async fn two_volumes_are_never_recorded_in_one_place(#[case] volumes: [NamedVolume; 2]) -> Outcome {
    let checkout = Checkout::declaring(&backend("tools").environments(environment("production")))?;
    let owners = ["first", "second"].map(|volume| literal!(Id<Volume>, volume));
    let recorded = checkout.update(|state| state.volumes.named.extend(owners.into_iter().zip(volumes))).await;
    assert_matches!(recorded, Err(StateFailure::Conflict { .. }));
    assert_eq!(checkout.state().await?.volumes, Volumes::default());
    Ok(())
}

#[rstest]
#[case::a_bucket_of_one_app(BUCKET, BUCKET, |production: Environment, protect: bool| backend("tools").apps(shop().resources("media", bucket(Unnamed).protect(protect))).environments(production))]
#[case::a_database_of_a_protected_server(DATABASE, SERVER, |production: Environment, protect: bool| {
    let shop = shop().resources("db", postgres());
    backend("tools").environments(production.instances(instance(ResourceKind::Postgres, "store").serves(&shop).protect(protect))).apps(shop)
})]
#[tokio::test]
async fn data_on_a_machine_that_is_gone_is_given_up_by_name_once_nothing_holds_it(#[case] data: &str, #[case] protected: &str, #[case] stated: fn(Environment, bool) -> Backend) -> Outcome {
    let on = |machine| environment("production").machines(closed(machine));
    let released = Stored { data, machines: &["old"], protected: Some(protected), .. }.within(&stated(on("new"), false)).await?;
    let refusing =
        [("is still protected", stated(on("new"), true)), ("is left out of its app", backend("tools").apps(shop()).environments(on("new"))), ("has its machine back", stated(on("old"), false))];
    for (reason, backend) in &refusing {
        let kept = released.beside(document(backend)?)?.remove(naming(&[data])?).await;
        assert_matches!(kept, Err(DeploymentError::Destination { name, .. }) if name == data, "data recorded as protected that {reason}");
    }
    let (old, awaited) = (literal!(Id<Machine>, "old"), awaiting(data)?);
    released.update(|state| state.conditions.insert(old.clone(), awaited)).await?;
    assert_matches!(released.remove(naming(&[data])?).await, Err(DeploymentError::Destination { name, .. }) if name == data, "its archive waits to be restored");
    released.update(|state| state.conditions.remove(&old)).await?;
    let unnamed = released.remove(naming(&[])?).await?;
    assert_eq!(released.state().await?.volumes.anonymous.len(), 1, "data nobody named stays: {unnamed}");

    let applied = released.remove(naming(&[data])?).await?;
    let (target, state) = (Target::Resource(data.parse()?), released.state().await?);
    assert!(applied.outcomes.iter().any(|outcome| outcome.target == target && outcome.settlement == Settlement::Forgotten), "{applied}");
    let is_recorded = state.record(&data.parse()?).is_some_and(|held| held.current.is_some());
    assert_eq!((state.volumes.anonymous.len(), state.services.is_empty(), is_recorded, state.writers), (0, true, false, BTreeMap::new()), "{applied}");
    Ok(())
}

#[tokio::test]
async fn a_copy_of_data_is_given_up_alone_and_never_the_one_that_writes() -> Outcome {
    let shop = shop().resources("db", postgres());
    let production = environment("production").machines(closed("new")).instances(instance(ResourceKind::Postgres, "store").serves(&shop));
    let checkout = Stored { machines: &["web", "db"], .. }.within(&backend("tools").apps(shop).environments(production)).await?;
    let [writer, copy] = ["web", "db"].map(|machine| format!("{SERVER}/machine:{machine}"));
    assert_matches!(checkout.remove(naming(&[&writer])?).await, Err(DeploymentError::Destination { name, .. }) if name == writer);
    let applied = checkout.remove(naming(&[&copy])?).await?;
    let state = checkout.state().await?;
    let volumes = state.volumes.anonymous.keys().filter_map(|point| point.replica.machine().map(ToString::to_string)).collect::<Vec<_>>();
    assert_eq!((volumes, state.writers.len(), slots(&state).into_keys().collect::<Vec<_>>()), (vec!["web".to_owned()], 1, vec!["machine:web".to_owned()]), "{applied}");
    Ok(())
}

#[tokio::test]
async fn a_bucket_another_app_uses_outlasts_the_app_that_owned_it() -> Outcome {
    const READER: &str = "app:api/bucket:files";
    let api = app("api", image(unserved("api"))).resources("files", bucket(Unnamed));
    let production = environment("production").machines(closed("store")).overrides(override_(&api).resources("files", Binding::existing("shop")));
    let readers = BTreeMap::from([("api-files".to_owned(), Reader { owner: READER.parse()?, object: "shop".to_owned() })]);
    let checkout = Stored { data: BUCKET, machines: &["store"], readers, .. }.within(&backend("tools").apps([shop(), api]).environments(production)).await?;
    checkout.place(READER, Request::completed(share(READER, "api-files", Origin::Existing("shop".to_owned()), ShareKind::Prefix)?, ())).await?;
    assert_matches!(checkout.remove(naming(&[BUCKET])?).await, Err(DeploymentError::Destination { name, reason }) if name == BUCKET && reason.contains(READER));
    Ok(())
}

// --- [MACHINES]

#[rstest]
#[case::of_its_only_machine(&["web"], Some(&[("machine:edge", None)][..]))]
#[case::of_the_first_of_two(&["web", "db"], Some(&[("machine:db", Some("db")), ("machine:edge", Some("web"))][..]))]
#[case::to_one_that_has_a_server_too(&["web", "edge"], None)]
#[tokio::test]
async fn a_server_and_its_slot_follow_the_new_name_of_a_machine(#[case] machines: &[&str], #[case] want: Option<&[(&str, Option<&str>)]>) -> Outcome {
    let shop = shop().resources("db", postgres());
    let main = instance(ResourceKind::Postgres, "main").aliases(SERVER).serves(&shop);
    let production = environment("production").machines(closed("edge").aliases("machine:web")).instances(main);
    let checkout = Stored { machines, protected: Some(SERVER), .. }.within(&backend("tools").apps(shop).environments(production)).await?;
    let followed = match checkout.store.clone().renaming(&checkout.document).read(&checkout.environment).await {
        Err(StateFailure::Conflict { .. }) => None,
        renamed => Some(renamed?),
    };
    let followed = followed.map(|state| (state.writers.iter().map(|(server, held)| (server.to_string(), held.writer.to_string())).collect::<Vec<_>>(), slots(&state)));
    let want = want.map(|slots| slots.iter().map(|(machine, slot)| ((*machine).to_owned(), slot.map(str::to_owned))).collect());
    assert_eq!(followed, want.map(|slots| (vec![("instance:main".to_owned(), "machine:edge".to_owned())], slots)));
    Ok(())
}

#[rstest]
#[case::with_the_only_copy(&["web"], false)]
#[case::with_one_of_two_copies(&["web", "edge"], true)]
fn a_lost_machine_needs_an_archive_only_for_data_that_no_other_machine_holds(#[case] machines: &[&str], #[case] is_replaceable: bool) -> Outcome {
    let shop = shop().resources("db", postgres());
    let web = machine("web", digitalocean::droplet("s-1vcpu-1gb").region("fra1").launch(Launch::new("ubuntu-24-04-x64"))).connection(unprivileged());
    let production = environment("production").machines(web).instances(instance(ResourceKind::Postgres, "store").serves(&shop));
    let backend = backend("tools").apps(shop).environments(production);
    supplied(Shelf::digitalocean(|_| ()), async || {
        let checkout = Stored { machines, .. }.within(&backend).await?;
        checkout.place("machine:web", Request::completed(checkout.ordered()?, bought(object::<Machine>(Some("token"), "7"), ()))).await?;
        let request = Replace { environment: checkout.environment.clone(), machine: "machine:web".parse()?, abandon: Vec::new(), apply: false };
        let answered = Box::pin(request.answer(&checkout.operator()?)).await.and_then(|answer| DeploymentError::all(answer.failures));
        assert_eq!(answered.is_ok(), is_replaceable, "{answered:?}");
        Ok(())
    })
}
