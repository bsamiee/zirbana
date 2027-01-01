use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jiff::Timestamp;
use proptest::{prop_assert_ne, property_test};
use rstest::rstest;
use serde_json::json;
use uuid::Uuid;
use zirbana::hosting;
use zirbana::literal;
use zirbana::names::Domain;
use zirbana::provider::{Store, aws};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Origin, Segment};
use zirbana::route::Visibility;
use zirbana::volume::Storage;
use zirbana_accounts::ObjectReference;
use zirbana_accounts_tests::{Outcome, Shelf};
use zirbana_backup::{Archive, Expiry};
use zirbana_compute::{fencing, machines::Machine};
use zirbana_declarations::digitalocean::{self, Launch};
use zirbana_declarations::{App, Backend, Binding, Bucket, Container, Environment, Process, ResourceKind, Route, SealedFileIdentity, SecretSources, Unnamed, cloudflare};
use zirbana_declarations::{app, backend, bucket, container, environment, image, ingress, instance, machine, node, override_, postgres, route, sealed_file};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::definition::disclosure::Withheld;
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::ownership::checkout;
use zirbana_deployment::plan::inventory::Stays;
use zirbana_deployment::retirement::report::{Reason, Settlement, Target};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::availability::{AwaitedArchive, AwaitedSource, Condition, Evidence, Fenced};
use zirbana_deployment::state::record::{Cluster, Engine, Instance, Location, Member, Ownership, Reader};
use zirbana_deployment::state::release::Replica;
use zirbana_deployment::state::replication::Replication;
use zirbana_deployment::state::volumes::{Layout, MountPoint, Place, StoredVolume, VolumeKey, Volumes};
use zirbana_deployment::state::work::databases::Share;
use zirbana_deployment::state::work::machines::MachineOrder;
use zirbana_deployment::state::work::routes::Announcement;
use zirbana_deployment::state::work::{Supplied, continuity};
use zirbana_dns::zones;
use zirbana_object_storage::servers;
use zirbana_placement::services::{self, DatabaseShare, ShareKind};
use zirbana_project_tests::document;
use zirbana_provisioning::record::Request;
use zirbana_state::StateFailure;

use crate::aliases::HOST_KEY;
use crate::environments::{Checkout, OWNER, bought, declared, is_refused, naming, object, settled, unserved};
use crate::{closed, supplied, unprivileged};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SERVER: &str = "instance:store";

const BUCKET: &str = "app:shop/bucket:media";
const DATABASE: &str = "app:shop/database:db";
const ZONE: &str = "zone:example.com";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Stored<'server> {
    pub data: &'server str = DATABASE,
    pub machines: &'server [&'server str],
    pub protected: Option<&'server str> = None,
    pub awaited: Option<&'server str> = None,
    pub readers: BTreeMap<String, Reader> = BTreeMap::new(),
}

impl Stored<'_> {
    pub(crate) async fn within(self, backend: &Backend) -> Outcome<Checkout> { Checkout::holding(document(backend)?, |state| self.record(state)).await }

    pub(crate) fn record(self, state: &mut Snapshot) -> Outcome {
        let Self { data, machines, protected, awaited, readers } = self;
        let machines = machines.iter().map(|machine| literal!(Id<Machine>, machine)).collect::<Vec<_>>();
        let writer = machines.first().ok_or("no machine runs the server")?;
        let (category, engine, declared, held) = match data {
            BUCKET => (hosting::ResourceKind::Bucket, Engine::ObjectStorage(servers::Engine::Seaweedfs), None, Request::completed(share(data, "shop", Origin::Create, ShareKind::Prefix)?, ())),
            _ => {
                state.writers.insert(SERVER.parse()?, Replication::new(writer.clone(), "7-1-0/1000000".parse()?));
                let database = share(data, "shop", Origin::Create, ShareKind::Database(DatabaseShare { .. }))?;
                (hosting::ResourceKind::Postgres, Engine::Postgres(Some(Cluster { system: Some(7), ..Cluster::default() })), Some(SERVER.parse()?), Request::completed(database, ()))
            }
        };
        let ownership = Ownership { category: category.into(), engine, declared, shares: [("shop".to_owned(), data.parse()?)].into(), readers, .. };
        let slot = |machine: &Id<{ Kind::Machine }>| (machines.len() > 1).then(|| machine.name().to_string());
        let members = machines.iter().map(|machine| (Location::Machine(machine.clone()), Member { slot: slot(machine), .. })).collect();
        state.services.instances.insert(literal!(Name, "store").into(), Instance { members, ownership: Some(Box::new(ownership)), .. });
        state.hosts.insert(writer.clone(), HOST_KEY.to_owned());
        state.conditions.extend(awaited.map(awaiting).transpose()?.map(|condition| (writer.clone(), condition)));
        machines.iter().try_for_each(|machine| volume_on(state, machine, SERVER))?;
        state.place(&data.parse()?, Request { protected: protected == Some(data), ..held });
        state.place(&format!("{SERVER}/runtime").parse()?, Request { protected: protected == Some(SERVER), ..Request::completed((), ()) });
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn slots(state: &Snapshot) -> BTreeMap<String, Option<String>> {
    let members = state.services.instances.values().flat_map(|server| &server.members);
    members.map(|(location, member)| (location.to_string(), member.slot.clone())).collect()
}

const fn is_protected(reason: &Reason) -> bool { matches!(reason, Reason::Protected(_)) }

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn share(owner: &str, name: &str, origin: Origin, kind: ShareKind) -> Outcome<Share> {
    let declared = services::Share { owner: owner.parse()?, kind, native_name: name.to_owned(), origin, replicas: 0 };
    Ok(Share { declared, schema: None })
}

pub(crate) fn archives() -> Outcome<Withheld<Store>> { Ok(Store::Aws(aws::S3 { bucket: "archives".parse()?, .. }).into()) }

pub(crate) fn archive(service: &str, name: &str) -> Archive {
    let subject = zirbana_backup::Subject { service: service.to_owned(), name: name.to_owned() };
    Archive { subject, id: Uuid::nil().into(), captured: Timestamp::UNIX_EPOCH, expiry: Expiry::Scheduled, bytes: 1024, sha256: [0; 32], hold: None, description: json!({}) }
}

fn volume_on(state: &mut Snapshot, machine: &Id<{ Kind::Machine }>, owner: &str) -> Outcome {
    let replica = Replica { owner: owner.parse()?, target: Some(machine.clone().into()), number: None };
    state.volumes.stored.insert(MountPoint { replica, path: "/data".to_owned() }.into(), StoredVolume::in_docker(owner.replace([':', '/'], "."), None));
    Ok(())
}

fn named(volume: &str, storage: Storage, layout: Layout, machines: &[&str]) -> StoredVolume {
    let on = machines.iter().map(|machine| ComputeTarget::Machine(literal!(Id<Machine>, machine))).collect();
    StoredVolume { volume: volume.to_owned(), place: Place::Directory { storage, id: Uuid::from_u128(1), layout }, on, .. }
}

fn shared(volume: &str, machines: &[&str]) -> StoredVolume { named(volume, literal!(Id<SharedFilesystem>, "media").into(), Layout::Files { folder: Uuid::from_u128(2), several: true }, machines) }

fn awaiting(owner: &str) -> Outcome<Condition> {
    let awaited = AwaitedArchive { reservation: Uuid::nil(), store: archives()?, source: AwaitedSource::Archive(archive("store", "shop")), owners: BTreeSet::from([owner.parse()?]) };
    let lost = continuity::Data::Database(continuity::Database { instance: literal!(Name, "store").into(), name: "shop".to_owned() });
    Ok(Condition { awaiting: BTreeMap::from([(lost, awaited)]), ..Condition::default() })
}

fn shop() -> App { app("shop", image(unserved("shop"))) }
fn on(machine: &str) -> Environment { environment("production").machines(closed(machine)) }
fn store() -> zirbana_declarations::Instance { instance(ResourceKind::Postgres, "store") }
fn with_media(production: Environment, media: Bucket) -> Backend { backend("tools").apps(shop().resources("media", media)).environments(production) }

fn with_rows(production: Environment, store: zirbana_declarations::Instance) -> Backend {
    let shop = shop().resources("db", postgres());
    backend("tools").environments(production.instances(store.serves(&shop))).apps(shop)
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
    let missing = planned.unresolved().filter_map(|cause| cause.site()?.subject.try_as_declared()).filter(|address| matches!(address.root(), Segment::Zone(_)));
    assert_eq!(missing.collect::<Vec<_>>(), [ZONE.parse::<Address>()?]);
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
    assert!(is_refused(&checkout.remove(naming(&[ZONE])?).await, ZONE));
    let applied = checkout.apply().await?;
    assert_eq!(applied.plan.inventory.undeclared, BTreeMap::new());
    Ok(())
}

#[tokio::test]
async fn a_public_route_nobody_answers_is_named_once_and_forgotten() -> Outcome {
    const ROUTE: &str = "route:shop.example.com";
    let checkout = Checkout::declaring(&backend("tools").environments(environment("production")))?;
    checkout.place(ROUTE, settled(Announcement { zone: ZONE.parse()?, visibility: Visibility::Public, .. })).await?;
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
    const LEDGER: &str = "app:ledger/database:db";
    let (old, left, videos) = (literal!(Id<Machine>, "old"), declared(environment("production").machines(closed("old")))?, literal!(Id<Volume>, "videos"));
    let checkout = Stored { machines: &["old"], awaited: Some(LEDGER), .. }.within(&backend("tools").environments(environment("production"))).await?;
    let recording = checkout.update(|state| -> Outcome {
        state.declared = Some(Box::new(left));
        ["container:page", "app:shop/process:serve"].iter().try_for_each(|owner| volume_on(state, &old, owner))?;
        state.volumes.stored.insert(videos.clone().into(), shared("videos", &["old", "web"]));
        let fence = Fenced { evidence: Evidence::Supplier { server: "7".to_owned(), reports: fencing::Evidence::Gone }, at: Timestamp::UNIX_EPOCH };
        state.conditions.entry(old.clone()).or_default().fences.insert("instance:store/machine:old".parse()?, fence);
        Ok(())
    });
    recording.await??;
    let applied = checkout.remove(naming(&["machine:old"])?).await?;
    let state = checkout.state().await?;
    let storing = state.volumes.stored.keys().map(|key| Address::from(key).to_string()).collect::<Vec<_>>();
    assert_eq!((state.hosts.len(), storing, slots(&state).into_keys().collect::<Vec<_>>()), (0, vec![SERVER.to_owned(), videos.to_string()], vec!["machine:old".to_owned()]), "{applied}");
    assert_eq!(state.volumes.declared(&videos), Some(&shared("videos", &["web"])), "the volume it shared");
    assert_eq!(state.conditions, BTreeMap::from([(old, awaiting(LEDGER)?)]), "the archive that waits to be restored, without the fence");
    Ok(())
}

#[rstest]
#[case::a_docker_volume([(); 2].map(|()| StoredVolume::in_docker("files".to_owned(), Some(Timestamp::UNIX_EPOCH))))]
#[case::a_directory_of_a_disk(["first", "second"].map(|volume| named(volume, literal!(Id<Disk>, "data").into(), Layout::Files { folder: Uuid::new_v4(), several: false }, &["web"])))]
#[case::a_directory_of_a_shared_filesystem([("first", "web"), ("second", "edge")].map(|(volume, on)| shared(volume, &[on])))]
#[tokio::test]
async fn two_volumes_are_never_recorded_in_one_place(#[case] volumes: [StoredVolume; 2]) -> Outcome {
    let checkout = Checkout::declaring(&backend("tools").environments(environment("production")))?;
    let owners = ["first", "second"].map(|volume| VolumeKey::from(literal!(Id<Volume>, volume)));
    let recorded = checkout.update(|state| state.volumes.stored.extend(owners.into_iter().zip(volumes))).await;
    assert_matches!(recorded, Err(StateFailure::Conflict { .. }));
    assert_eq!(checkout.state().await?.volumes, Volumes::default());
    Ok(())
}

#[rstest]
#[case::a_bucket_still_protected(Stored { data: BUCKET, machines: &["old"], protected: Some(BUCKET), .. }, with_media(on("new"), bucket(Unnamed).protect(true)), BUCKET, is_protected)]
#[case::rows_on_a_server_still_protected(Stored { machines: &["old"], protected: Some(SERVER), .. }, with_rows(on("new"), store().protect(true)), DATABASE, is_protected)]
#[case::a_protected_bucket_left_out_of_its_app(
    Stored { data: BUCKET, machines: &["old"], protected: Some(BUCKET), .. },
    backend("tools").apps(shop()).environments(on("new")),
    BUCKET,
    is_protected
)]
#[case::rows_whose_machine_is_back(
    Stored { machines: &["old"], protected: Some(SERVER), .. },
    with_rows(on("old"), store().protect(false)),
    DATABASE,
    |reason: &Reason| matches!(reason, Reason::Stated(told) if told.starts_with("only retained data"))
)]
#[case::rows_whose_archive_waits_to_be_restored(
    Stored { machines: &["old"], protected: Some(SERVER), awaited: Some(DATABASE), .. },
    with_rows(on("new"), store().protect(false)),
    DATABASE,
    |reason: &Reason| matches!(reason, Reason::Restoring(..))
)]
#[case::the_copy_that_writes(
    Stored { machines: &["web", "db"], .. },
    with_rows(on("new"), store()),
    "instance:store/machine:web",
    |reason: &Reason| matches!(reason, Reason::Stated(told) if !told.starts_with("only retained data"))
)]
#[tokio::test]
async fn a_removal_refuses(#[case] recorded: Stored<'_>, #[case] declared: Backend, #[case] data: &str, #[case] is_its_reason: fn(&Reason) -> bool) -> Outcome {
    let kept = recorded.within(&declared).await?.remove(naming(&[data])?).await;
    assert!(is_refused(&kept, data) && kept.as_ref().err().and_then(DeploymentError::find).is_some_and(is_its_reason), "{kept:?}");
    Ok(())
}

#[tokio::test]
async fn a_bucket_on_a_machine_that_is_gone_is_given_up_once_it_is_named() -> Outcome {
    let checkout = Stored { data: BUCKET, machines: &["old"], protected: Some(BUCKET), .. }.within(&with_media(on("new"), bucket(Unnamed).protect(false))).await?;
    let unnamed = checkout.remove(naming(&[])?).await?;
    assert_eq!(checkout.state().await?.volumes.stored.len(), 1, "data nobody named stays: {unnamed}");
    let applied = checkout.remove(naming(&[BUCKET])?).await?;
    let (target, state) = (Target::Resource(BUCKET.parse()?), checkout.state().await?);
    let settled = applied.outcomes.iter().filter(|outcome| outcome.target == target).map(|outcome| &outcome.settlement).collect::<Vec<_>>();
    assert_eq!((settled, state.volumes.stored.len(), state.services.is_empty()), (vec![&Settlement::Forgotten], 0, true), "{applied}");
    assert!(state.record(&BUCKET.parse()?).is_none_or(|held| held.current.is_none()), "{applied}");
    Ok(())
}

#[tokio::test]
async fn a_copy_of_data_is_given_up_alone() -> Outcome {
    let checkout = Stored { machines: &["web", "db"], .. }.within(&with_rows(on("new"), store())).await?;
    let applied = checkout.remove(naming(&["instance:store/machine:db"])?).await?;
    let state = checkout.state().await?;
    let volumes = state.volumes.stored.keys().filter_map(|key| key.try_as_image_ref()?.replica.machine().map(ToString::to_string)).collect::<Vec<_>>();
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
    let kept = checkout.remove(naming(&[BUCKET])?).await;
    assert!(is_refused(&kept, BUCKET) && kept.is_err_and(|failure| failure.to_string().contains(READER)));
    Ok(())
}

// --- [MACHINES]

#[tokio::test]
async fn a_server_and_its_slot_follow_the_new_name_of_a_machine_unless_that_has_a_server_too() -> Outcome {
    let production = environment("production").machines(closed("edge").aliases("machine:web"));
    let declared = with_rows(production, instance(ResourceKind::Postgres, "main").aliases(SERVER));
    let renamed = async |machines: &[&str]| -> Outcome<_> {
        let checkout = Stored { machines, protected: Some(SERVER), .. }.within(&declared).await?;
        Ok(checkout.store.clone().renaming(&checkout.document).read(&checkout.environment).await)
    };
    let alone = BTreeMap::from([("machine:edge".to_owned(), None)]);
    let first = BTreeMap::from([("machine:db".to_owned(), Some("db".to_owned())), ("machine:edge".to_owned(), Some("web".to_owned()))]);
    for (machines, want) in [(&["web"][..], alone), (&["web", "db"], first)] {
        let state = renamed(machines).await??;
        let writers = state.writers.iter().map(|(server, held)| [server.to_string(), held.writer.to_string()]).collect::<Vec<_>>();
        assert_eq!((writers, slots(&state)), (vec![["instance:main", "machine:edge"].map(str::to_owned)], want), "{machines:?}");
    }
    assert_matches!(renamed(&["web", "edge"]).await?, Err(StateFailure::Conflict { .. }));
    Ok(())
}

#[test]
fn a_lost_machine_needs_an_archive_only_for_data_that_no_other_machine_holds() -> Outcome {
    let web = machine("web", digitalocean::droplet("s-1vcpu-1gb").region("fra1").launch(Launch::new("ubuntu-24-04-x64"))).connection(unprivileged());
    let declared = with_rows(environment("production").machines(web), store());
    supplied(Shelf::digitalocean(|_| ()), async || {
        let replaces = async |machines: &[&str]| -> Outcome<_> {
            let checkout = Stored { machines, .. }.within(&declared).await?;
            checkout.record_server(Some("token"), "7").await?;
            let (operator, web) = (checkout.operator()?, "machine:web".parse()?);
            Ok(Box::pin(operator.replace_server(&web, BTreeSet::new(), false)).await.and_then(|(_, failure)| DeploymentError::all(failure)))
        };
        let (only, one_of_two) = (replaces(&["web"]).await?, replaces(&["web", "edge"]).await?);
        assert_eq!((is_refused(&only, "machine:web"), one_of_two.is_ok()), (true, true), "{only:?}, and beside another copy {one_of_two:?}");
        Ok(())
    })
}
