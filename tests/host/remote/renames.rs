use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use itertools::Itertools;
use sysexits::ExitCode;
use zirbana::errors::grouped;
use zirbana::reference::Segment;
use zirbana_accounts_tests::Outcome;
use zirbana_backup::Archive;
use zirbana_declarations::{
    App, Instance, Process, ResourceKind, Unnamed, Visibility, Volume, app, backups, bucket, container, environment, external_zone, image, ingress, instance, place, postgres, route, volume,
};
use zirbana_deployment::continuity::Backups;
use zirbana_placement::catalog::ServiceEngine;

use crate::support::deployment::{Deployment, HOST};
use crate::support::machines::Machine;
use crate::support::programs::{idle, idle_container, kill_on_stop, site};
use crate::support::stores::bucket_of;
use crate::support::{BUSYBOX, Invocation};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn mark(machine: &Machine, container: &str, folder: &str) -> io::Result<String> {
    const KEEP: &str = r#"test -s "$1/mark" || cat /proc/sys/kernel/random/uuid > "$1/mark"; cat "$1/mark""#;
    machine.exec(&["docker", "exec", container, "sh", "-ec", KEEP, "sh", folder])
}

async fn marks(machine: &Machine) -> Outcome<BTreeMap<String, BTreeSet<String>>> {
    let running = machine.components().await?.into_iter().map(|(address, id)| Ok((address.root().to_string(), [mark(machine, &id, "/data")?])));
    Ok(grouped(running.collect::<io::Result<Vec<_>>>()?))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_rename_keeps_the_data_the_servers_the_route_and_the_history_of_an_app() -> Outcome {
    const ROLL_BACK: &[&str] = &["rollback", "production", "--apply"];
    let shop = Deployment::start("rename").await?;
    let [web] = &shop.machines;
    let serving = |app: &App, server: &Instance, machine: &zirbana_declarations::Machine| {
        let page = app.select("web");
        let production = environment("production").machines(machine).networks(shop.office_of([machine])).zone(external_zone(HOST)).ingress(ingress(machine));
        let placed = production.instances(server.clone().serves(app)).place(place(&page).on(machine).replicas(2)).routes(route(&page).visibility(Visibility::Private));
        shop.backend().apps(app).environments(placed)
    };
    let kept = async || -> Outcome<_> {
        let stored = web.query("shop_db", "SELECT word, ARRAY(SELECT datname::text FROM pg_database ORDER BY datname) FROM kept").await?;
        let servers = web.components().await?.into_iter().filter(|(address, _)| !matches!(address.root(), Segment::App(_))).map(|(_, id)| id).collect::<BTreeSet<_>>();
        Ok((stored, servers, web.volumes().await?))
    };
    let [main, shared] = ["main", "shared"].map(|name| instance(ResourceKind::Postgres, name));
    let (edge, renamed) = (web.called("edge"), site("orders", "second"));
    let orders = renamed.clone().resources("db", postgres());

    shop.deploy(&serving(&site("shop", "first").resources("db", postgres()), &shared, &web.handle())).await?;
    web.query("shop_db", "CREATE TABLE kept AS SELECT 'kept' AS word").await?;
    let before = kept().await?;

    shop.deploy(&serving(&orders.clone().aliases("app:shop"), &main.clone().aliases("instance:shared"), &edge.clone().aliases("machine:web"))).await?;
    assert_eq!((web.served(HOST).await?.as_str(), kept().await?), ("second", before.clone()), "servers and proxy run on, and no database is made beside the first");

    shop.declare(&serving(&orders, &main, &edge))?;
    let idle = shop.review().await?;
    let ((), changed) = web.changes(shop.converge()).await?;
    assert_eq!((idle.reasons(), changed), (BTreeMap::new(), Vec::new()), "nothing depends on the former names once they are applied: {:#?}", idle.drift);

    shop.engine(ROLL_BACK).text().await?;
    assert_eq!((web.served(HOST).await?.as_str(), kept().await?), ("first", before.clone()), "a release from before the rename returns with its database");

    shop.deploy(&serving(&renamed.clone().resources("ledger", postgres().aliases("app:orders/database:db")), &main, &edge)).await?;
    shop.engine(ROLL_BACK).refused(ExitCode::DataErr).await?;
    assert_eq!((web.served(HOST).await?.as_str(), kept().await?), ("second", before), "a release that knows the database by another key would start on an empty one");

    shop.declare(&serving(&renamed.resources("ledger", postgres()), &shared, &edge))?;
    let review = shop.review().await?;
    let is_told = review.failures.iter().any(|failure| ["instance:shared", "app:orders/database:ledger", "main"].iter().all(|named| failure.contains(named)));
    assert!(is_told, "another server under the first name would be empty, as the data is on `main`: {review:?}");
    Ok(())
}

#[tokio::test]
async fn what_apps_and_containers_store_follows_their_rename_and_stays_apart_from_their_namesakes() -> Outcome {
    let shop = Deployment::on("stored", ["web", "edge"]).await?;
    let ([web, edge], storing) = (&shop.machines, ServiceEngine::Seaweedfs.image().to_string());
    let storing_as = |owners: &[(&str, u16, Option<&str>)], on: &Machine| {
        let resting = Process::new().entry(["sleep", "infinity"]).keep(kill_on_stop());
        let apps = owners.iter().map(|(name, _, former)| app(*name, image(&storing)).processes("web", &resting).aliases(former.map(|former| format!("app:{former}")))).collect::<Vec<_>>();
        let containers = owners.iter().map(|(name, _, former)| container(*name, &storing).command("master").keep(kill_on_stop()).aliases(former.map(|former| format!("container:{former}"))));
        let containers = containers.collect::<Vec<_>>();
        let copies = iter::zip(&apps, owners).map(|(app, (_, copies, _))| place(app).on(on).replicas(*copies));
        let places = copies.chain(containers.iter().map(|container| place(container).on(on))).collect::<Vec<_>>();
        shop.backend().apps(&apps).environments(shop.production().containers(&containers).place(places))
    };
    let under = |marks: &BTreeMap<String, BTreeSet<String>>, name: &str| ["app", "container"].map(|kind| marks.get(&format!("{kind}:{name}")).cloned().unwrap_or_default());

    shop.deploy(&storing_as(&[("store", 2, None)], web)).await?;
    let first = under(&marks(web).await?, "store");
    assert_eq!(first.each_ref().map(BTreeSet::len), [2, 1], "each copy stores in a volume of its own");

    shop.deploy(&storing_as(&[("archive", 1, Some("store"))], web)).await?;
    let [copy, container] = under(&marks(web).await?, "archive");
    assert_eq!((copy.len(), copy.is_subset(&first[0]), &container), (1, true, &first[1]), "both find what they wrote");

    shop.deploy(&storing_as(&[("store", 2, None)], web)).await?;
    let namesakes = under(&marks(web).await?, "store");
    let taken = namesakes.iter().flatten().filter(|mark| first.iter().flatten().contains(mark)).collect::<Vec<_>>();
    assert_eq!((namesakes.each_ref().map(BTreeSet::len), taken), ([2, 1], Vec::new()), "others under the former name start empty");

    let both = [("archive", 2, None), ("store", 2, None)];
    shop.deploy(&storing_as(&both, web)).await?;
    let stored = marks(web).await?;
    assert_eq!([under(&stored, "archive"), under(&stored, "store")], [first, namesakes], "whoever returns finds what it wrote, also the copy that was gone");

    shop.declare(&storing_as(&both, edge))?;
    let review = shop.review().await?;
    let held = stored.keys().filter(|owner| review.failures.iter().any(|failure| failure.contains(owner.as_str()))).collect::<Vec<_>>();
    assert_eq!(held, stored.keys().collect::<Vec<_>>(), "what is stored on one machine holds its owner there: {review:?}");

    shop.deploy(&storing_as(&[], web)).await?;
    shop.deploy(&storing_as(&both, edge)).await?;
    let moved = marks(edge).await?;
    let taken = moved.values().flatten().filter(|mark| stored.values().flatten().contains(mark)).collect::<Vec<_>>();
    assert_eq!((moved.keys().collect::<Vec<_>>(), marks(web).await?), (stored.keys().collect::<Vec<_>>(), BTreeMap::new()), "all of them run on the other machine alone");
    assert_eq!(taken, [""; 0], "after an apply without them they start empty elsewhere: {moved:?}");
    Ok(())
}

#[tokio::test]
async fn a_renamed_volume_and_its_namesake_are_told_apart_after_their_records_are_lost() -> Outcome {
    let shop = Deployment::start("volumes").await?;
    let [web] = &shop.machines;
    let deploy = async |volumes: &[Volume]| -> Outcome<String> {
        let store = iter::zip(["/data", "/new"], volumes).fold(idle_container("store"), |store, (folder, volume)| store.mounts(folder, volume));
        shop.deploy(&shop.backend().environments(shop.production().containers(&store).volumes(volumes))).await?;
        web.copy(store.address()).await
    };
    let [archive, files] = ["archive", "files"].map(volume);
    let store = deploy(slice::from_ref(&files)).await?;
    let original = mark(web, &store, "/data")?;
    deploy(&[archive.clone().aliases("volume:files")]).await?;

    let volumes = [archive, files];
    let both = async || -> Outcome<_> {
        shop.lose_state()?;
        let store = deploy(&volumes).await?;
        Ok((mark(web, &store, "/data")?, mark(web, &store, "/new")?, web.volumes().await?))
    };
    let (kept, fresh, held) = both().await?;
    assert_eq!((&kept, kept == fresh, held.len()), (&original, false, 2), "the former name gets a volume of its own");
    assert_eq!(both().await?, (kept, fresh, held), "both survive a second loss");
    Ok(())
}

#[tokio::test]
async fn after_state_loss_a_reused_bucket_name_cannot_take_another_servers_archives() -> Outcome {
    let (shop, archives) = Deployment::start("histories").await?.with_archives().await?;
    let deploy = async |assignments: &[(&str, &str, Option<&str>)]| -> Outcome {
        let apps = assignments.iter().map(|(_, name, former)| app(*name, image(BUSYBOX)).resources("files", bucket(Unnamed)).processes("web", idle()).aliases(*former)).collect::<Vec<_>>();
        let servers = iter::zip(assignments, &apps).map(|((server, ..), app)| instance(ResourceKind::Bucket, *server).serves(app)).collect::<Vec<_>>();
        shop.deploy(&shop.backend().apps(&apps).environments(shop.production().instances(servers).backup(backups(bucket_of(&archives))))).await
    };
    let listed = async |address: &str| -> Outcome<Vec<Archive>> { Ok(shop.answer::<Backups>(&["backup", "list", "production", address]).await?.archives().cloned().collect()) };
    deploy(&[("first", "web", None)]).await?;
    let saved = shop.back_up(&["app:web/bucket:files"]).await?;
    assert_eq!(saved.len(), 1);
    deploy(&[("first", "archive", Some("app:web"))]).await?;
    deploy(&[("first", "archive", None), ("second", "web", None)]).await?;

    shop.lose_state()?;
    deploy(&[("first", "archive", None), ("second", "shop", Some("app:web"))]).await?;
    assert_eq!((listed("app:archive/bucket:files").await?, listed("app:shop/bucket:files").await?), (saved, Vec::new()), "archives stay with the server they came from");
    Ok(())
}
