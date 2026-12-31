use core::assert_matches;
use core::future::pending;
use core::iter;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{Tag, Tagging};
use itertools::Itertools;
use jiff::Timestamp;
use rustix::process::Signal;
use sqlx::Connection;
use sysexits::ExitCode;
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana::daemon::HostDuty;
use zirbana_accounts_tests::Outcome;
use zirbana_backup::{Archive, Extent, Need, Problem, RepositoryError, Versions};
use zirbana_backup_tests::{ArchiveStore, StoreCall, read};
use zirbana_declarations::{
    ArchiveDeletion, BackupSchedule, Binding, Copies, DiskFilesystem, DiskPlacement, Environment, PostgresCopies, Process, ResourceKind, Unnamed, Volume, VolumeAccess, app, backups, bucket, disk,
    environment, image, instance, kv, override_, place, postgres, queue, receive, shared_filesystem, volume,
};
use zirbana_deployment::continuity::Backups;
use zirbana_deployment::continuity::recovery::Forgotten;
use zirbana_deployment::continuity::recovery::data::Restored;
use zirbana_deployment::continuity::rehearsal::{self, Rehearsal};
use zirbana_deployment::continuity::removal::Removed;
use zirbana_deployment::development::copies::Copied;
use zirbana_deployment::images::{ImageReason, ImageReport};
use zirbana_deployment::plan::notes::Note;
use zirbana_deployment::state::work::continuity::{DataChange, RestoreOutcome, RestoredData};
use zirbana_docker::containers::State;
use zirbana_docker::containers::events::{Action, ContainerEvent};
use zirbana_docker_tests::{Call, events_during};
use zirbana_faults::{Fault, Pause};
use zirbana_object_storage::servers::Engine;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::backup::{Holding, InventoryDifference, Object, VerifiedRestore};
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::login;

use crate::support::checkout::Checkout;
use crate::support::deployment::{Deployment, RECEIPT_RESOLUTION};
use crate::support::fixtures::{eventually, settles};
use crate::support::machines::Machine;
use crate::support::programs::{idle, idle_container, kill_on_stop, tenant};
use crate::support::services::{database_server, recorded_port};
use crate::support::stores::{Tenant, WRITER, bucket_of, holding};
use crate::support::suppliers::Incus;
use crate::support::{BUSYBOX, Invocation, WITHIN, interrupt_worker};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<const MACHINES: usize> Deployment<MACHINES> {
    async fn give_up(&self) -> Outcome<Vec<RestoreOutcome>> {
        let ended = self.engine(&["backup", "restore", "production", "--withdraw", "--apply"]).recorded::<Restored>().await?;
        Ok(ended.outcomes.into_iter().map(|entry| entry.outcome).collect())
    }
}

fn identities(archives: &[Archive]) -> Vec<Uuid> { archives.iter().map(|archive| archive.id.uuid).collect() }

pub(super) fn is_replaced(events: &[ContainerEvent], former: &str, next: &str) -> bool {
    let moment = |id: &str, is_reached: fn(&Action) -> bool| events.iter().position(|event| event.id == id && is_reached(&event.action));
    let (ended, began) = (moment(former, |action| matches!(action, Action::Exited { .. })), moment(next, |action| *action == Action::Started));
    ended.zip(began).is_some_and(|(ended, began)| ended < began)
}

fn written(archive: &[u8], kind: &str) -> Outcome<BTreeMap<PathBuf, u64>> {
    let mut archive = tar::Archive::new(archive);
    let files = archive.entries()?.map(|file| file.and_then(|file| Ok((file.path()?.into_owned(), file))));
    let chosen = files.filter_ok(|(path, _)| path.extension().is_some_and(|extension| extension == kind));
    let counts = chosen.map(|file| {
        let (path, file) = file?;
        Ok((path.with_extension(""), io::read_to_string(file)?.trim().parse()?))
    });
    counts.collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn removable(store: &ArchiveStore) -> zirbana_declarations::Backups { backups(bucket_of(store)).deletion(ArchiveDeletion::new("ARCHIVE_DELETE")) }

async fn write(machine: &Machine, mark: &str) -> Outcome { machine.inside("container:store", &format!("echo {mark} > /data/mark")).await.map(drop) }

async fn mark(machine: &Machine) -> Outcome<String> { machine.inside("container:store", "cat /data/mark").await }

fn reserves_an_archive(call: &StoreCall) -> bool { *call == StoreCall::Reservation(Extent::Archive) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_database_returns_to_what_a_lost_upload_had_archived_and_its_later_rows_stay_beside_it() -> Outcome {
    const ROWS: &str = "SELECT word FROM kept ORDER BY word";
    const DATA: &str = "rows/web_db";
    let (shop, stored) = Deployment::start("returned").await?.with_archives().await?;
    let [web] = &shop.machines;
    let apps = [("web", postgres()), ("desk", postgres().protect(true)), ("blog", postgres())].map(|(name, rows)| app(name, image(BUSYBOX)).resources("db", rows).processes("serve", idle()));
    let [_, desk, _] = &apps;
    let production = shop.production().instances(instance(ResourceKind::Postgres, "rows").serves(&apps)).overrides(override_(desk).resources("db", Binding::existing("web_db")));
    let proxy = stored.proxy().await?;
    shop.deploy(&shop.backend().apps(&apps).environments(production.backup(removable(&proxy.store)))).await?;
    web.query("web_db", "CREATE TABLE kept AS SELECT 'archived' AS word").await?;
    let state = shop.state().await?;
    let server = database_server(&state)?;
    let issued = server.login("blog_db").ok_or("the neighbor has no login")?;
    let mut neighbor = login(web.forward(recorded_port(server, PORT)?).await?, &issued.user, &issued.password, "blog_db").await?;
    sqlx::raw_sql("CREATE TABLE kept AS SELECT 'blog' AS word").execute(&mut neighbor).await?;

    let point = Fault::CrashAfter.at(0);
    let uploads = proxy.intercept(&point, StoreCall::is_upload).await?;
    assert_matches!(point.run(shop.back_up(&[DATA])).await, None, "the client is gone while its upload completes");
    drop(uploads);
    let lost = shop.archives().await?.into_iter().exactly_one()?;
    web.query("web_db", "UPDATE kept SET word = 'changed'; INSERT INTO kept VALUES ('current')").await?;
    let created = shop.back_up(&[DATA]).await?;
    assert_eq!(identities(&shop.archives().await?), [identities(&created), vec![lost.id.uuid]].concat(), "the new archive, then the one whose reply was lost");
    let id = lost.id.to_string();
    let removed = shop.engine(&["backup", "remove", "production", DATA, &id, "--apply"]).refused(ExitCode::DataErr).await;
    removed.map_err(|failure| format!("an app that only reads the database protects its archives: {failure}"))?;

    let running = web.components().await?;
    let (reviewed, interrupted) = web.changes(shop.review_restore(&[DATA, &id])).await?;
    let [RestoredData { change: DataChange::Postgres { objects, .. }, .. }] = reviewed.entries.as_slice() else {
        return Err(format!("a review of one database and the rows it changes: {reviewed:?}").into());
    };
    assert_eq!((interrupted, web.query("web_db", ROWS).await?.as_str()), (Vec::new(), "changed\ncurrent"), "a review interrupts nobody");
    let kept = objects.iter().find(|changed| changed.object == Object::Table("public.kept".to_owned()));
    assert_matches!(kept, Some(InventoryDifference { expected: Holding::Rows { rows: 1, .. }, actual: Holding::Rows { rows: 2, .. }, .. }), "{objects:?}");

    let (applied, events) = events_during(&web.docker, shop.replay().recorded::<Restored>()).await?;
    let (applied, restarted) = (applied?, web.components().await?);
    assert_eq!((&applied.restoration, restarted.keys().collect_vec()), (&*reviewed, running.keys().collect()), "another checkout carries out the review");
    let changed = iter::zip(&running, restarted.values()).filter(|((_, former), next)| former != next);
    let changed = changed.map(|((address, former), next)| (address.root().to_string(), is_replaced(&events, former, next))).collect_vec();
    let consumers = ["app:desk", "app:web"].map(|app| (app.to_owned(), true));
    assert_eq!(changed, consumers, "copies of both apps that use the database go before the exchange, new ones come after it, and nothing else is made again: {events:?}");
    let blog = web.copy("app:blog").await?;
    assert_eq!(events.iter().filter(|event| event.id == blog).count(), 0, "nothing happens to `blog`: {events:?}");
    let word: String = sqlx::query_scalar(ROWS).fetch_one(&mut neighbor).await?;
    assert_eq!(word, "blog", "a session of the neighbor goes on through the exchange beside it");
    assert_eq!(
        (applied.verified.values().map(|copy| copy.rows).collect_vec(), web.query("web_db", ROWS).await?.as_str()),
        (vec![1], "archived"),
        "the rows of the archive, counted before the exchange"
    );

    web.query("web_db", "INSERT INTO kept VALUES ('after')").await?;
    let (repeated, events) = web.changes(shop.replay().recorded::<Restored>()).await?;
    assert_eq!(
        ((&repeated.restoration, &repeated.retained), events, web.query("web_db", ROWS).await?.as_str()),
        ((&applied.restoration, &applied.retained), Vec::new(), "after\narchived"),
        "a repeated restore changes nothing"
    );
    let forgotten = shop.engine(&["backup", "forget", "production", &reviewed.id.to_string(), "--apply"]).refused(ExitCode::DataErr).await;
    forgotten.map_err(|failure| format!("the former rows stay until {}: {failure}", reviewed.keep_until))?;
    let former = applied.retained.into_iter().exactly_one()?;
    let closed = web.holds("postgres", &format!("datconnlimit = 0 FROM pg_database WHERE datname = '{}'", former.location)).await;
    closed.map_err(|failure| format!("somebody can still write to the rows the restore replaced: {failure}"))?;
    web.query("postgres", &format!(r#"CREATE DATABASE inspection TEMPLATE "{}""#, former.location)).await?;
    assert_eq!((former.data.to_string().as_str(), web.query("inspection", ROWS).await?.as_str()), (DATA, "changed\ncurrent"), "what the restore replaced");
    Ok(())
}

#[tokio::test]
async fn an_archive_loads_and_a_server_starts_on_a_machine_without_the_image_while_its_publisher_is_out_of_reach() -> Outcome {
    let (shop, registry) = Deployment::on("kept-image", ["web", "spare"]).await?.with_registry()?;
    let (shop, stored) = shop.with_archives().await?;
    let ([web, spare], published) = (&shop.machines, ServiceEngine::Postgres.image());
    let declaring = |homes: &[(&str, &Machine)]| {
        let production = shop.production().networks(shop.office()).registry(registry.repository("apps")).backup(backups(bucket_of(&stored)));
        let (backend, production) = homes.iter().fold((shop.backend(), production), |(backend, production), (name, on)| {
            let rows = app(*name, image(BUSYBOX)).resources("db", postgres()).processes("serve", idle());
            let server = instance(ResourceKind::Postgres, *name).serves(&rows);
            (backend.apps(&rows), production.place([place(&rows).on(*on), place(&server).on(*on)]).instances(&server))
        });
        backend.environments(production)
    };
    shop.deploy(&declaring(&[("web", web)])).await?;
    web.query("web_db", "CREATE TABLE kept AS SELECT 'archived' AS word").await?;
    let archive = shop.back_up(&[]).await?.into_iter().exactly_one()?;

    let (digest, subject) = (published.digest.to_string(), archive.subject.to_string());
    let report = shop.answer::<ImageReport>(&["images"]).await?;
    let absent = report.repositories.iter().flat_map(|repository| &repository.absent).collect_vec();
    let needs = report.repositories.iter().flat_map(|repository| &repository.needed).filter(|(image, _)| image.ends_with(&digest)).flat_map(|(_, needs)| needs);
    let subjects = needs.filter_map(|need| if let ImageReason::Archive { subject, .. } = &need.reason { Some(subject) } else { None });
    assert_eq!((absent, subjects.collect_vec()), (Vec::new(), vec![&subject]), "the registry of the environment has the image, for its archives alone: {report:?}");

    spare.exec(&["sh", "-c", r#"echo "0.0.0.0 $0" >>/etc/hosts"#, published.reference.registry()])?;
    spare.exec(&["docker", "image", "rm", "--force", &digest])?;
    let pulled = spare.exec(&["docker", "pull", "--quiet", &published.to_string()]);
    assert!(pulled.is_err(), "the publisher still answers this machine: {pulled:?}");
    let tested = shop.answer::<Rehearsal>(&["backup", "test", "production", "web/web_db", &archive.id.to_string(), "--machine", &spare.handle().address()]).await?;
    assert_matches!(tested.trial.checked, rehearsal::Restored::Postgres { restored: VerifiedRestore { rows: 1, .. }, .. }, "the one row of the archive: {tested}");

    spare.exec(&["docker", "image", "rm", "--force", &digest])?;
    shop.deploy(&declaring(&[("web", web), ("desk", spare)])).await?;
    spare.copy("instance:desk").await.map(drop).map_err(|failure| format!("a server starts there from the copy: {failure}").into())
}

#[tokio::test]
async fn programs_of_two_machines_stand_still_for_each_shared_volume_they_write_to_and_a_pause_by_somebody_else_is_waited_for_or_named() -> Outcome {
    const COUNT: &str = r#"dd if=/dev/urandom of="/media/$HOSTNAME.padding" bs=1M count=64 && count=0
        while :; do count=$((count + 1)); for file in first last; do for folder in /media /papers; do
            echo $count >"$folder/$HOSTNAME.new" && mv "$folder/$HOSTNAME.new" "$folder/$HOSTNAME.$file"
        done; done; done"#;
    const OVERLAP: Duration = Duration::from_secs(15);
    const TURNS: [Action; 4] = [Action::Paused, Action::Resumed, Action::Paused, Action::Resumed];
    let (shop, stored) = Deployment::on("moment", ["web", "edge", "files"]).await?.with_archives().await?;
    let [web, edge, files] = &shop.machines;
    let shared = shared_filesystem("files", files.export("/files")?);
    let volumes = ["media", "papers"].map(|name| volume(name).storage(&shared).access(VolumeAccess::shared()));
    let [first, second] = &volumes;
    let counting = Process::new().entry(["sh", "-c", COUNT]).mounts("/media", first).mounts("/papers", second).keep(kill_on_stop());
    let counter = app("web", image(BUSYBOX)).processes("count", counting);
    let production = shop.production().shared_filesystems(&shared).volumes(&volumes).place(place(&counter).on([web, edge]).replicas(2)).backup(backups(bucket_of(&stored)));
    shop.deploy(&shop.backend().apps(&counter).environments(production)).await?;
    let reached = async || -> Outcome<u64> {
        let counts = [web.inside(counter.address(), "cat /papers/$HOSTNAME.last").await?, edge.inside(counter.address(), "cat /papers/$HOSTNAME.last").await?];
        Ok(counts.try_map(|count| count.parse::<u64>())?.into_iter().sum())
    };
    eventually(&reached).await?;
    let [media, papers] = volumes.each_ref().map(Volume::address);
    let (program, running) = (web.copy(counter.address()).await?, [web.components().await?, edge.components().await?]);
    let state = async || -> Outcome<Option<State>> { Ok(web.docker.container(&program).await?.map(|held| held.state)) };
    let paused = async || -> Outcome { Ok((state().await? == Some(State::Paused)).ok_or("the program runs")?) };
    let create = |volumes: &[&str]| shop.engine(&[&["backup", "create", "production"][..], volumes].concat());
    let turns = |events: Vec<ContainerEvent>| events.into_iter().filter(|event| event.id == program).map(|event| event.action).collect_vec();

    let archiving = async {
        let held = web.hold(&mut create(&[]), Pause::before(0), Call::is_pause).await?;
        drop(timeout(OVERLAP, eventually(&paused)).await);
        let (creating, _passing) = held.resume();
        creating.text().await
    };
    let (created, events) = events_during(&web.docker, archiving).await?;
    created?;
    assert_eq!(turns(events), TURNS, "no volume is read in the pause of another one");
    let (repository, archives) = (shop.repository(&stored, "backups"), shop.archives().await?);
    assert_eq!(archives.iter().map(|archive| archive.subject.service.as_str()).sorted().collect_vec(), [&media, &papers], "each volume has one archive");
    for archive in &archives {
        let contents = read(&repository, archive).await?;
        let [first, last] = ["first", "last"].try_map(|kind| written(&contents, kind))?;
        let steps = first.iter().map(|(program, count)| count.checked_sub(*last.get(program)?)).collect_vec();
        assert_matches!(steps.as_slice(), [Some(0 | 1), Some(0 | 1)], "the files of each program are from one moment: {first:?} and {last:?} in {archive:?}");
    }
    let captured = reached().await?;
    eventually(async || Ok((reached().await? > captured).ok_or("the programs stand still after their files were captured")?)).await?;
    assert_eq!([web.components().await?, edge.components().await?], running, "nobody is started again for an archive");

    let archiving = async {
        let held = web.hold(&mut create(&[&media]), Pause::before(0), Call::is_pause).await?;
        let (overlapping, beside) = (async { eventually(&paused).await.map(|()| held.resume()) }, [papers.as_str()]);
        let (beside, overlapped) = tokio::join!(shop.back_up(&beside), overlapping);
        let (creating, _passing) = overlapped?;
        beside?;
        creating.text().await
    };
    let (created, events) = events_during(&web.docker, archiving).await?;
    created?;
    assert_eq!(turns(events), TURNS, "two commands that both saw the program running do not share a pause");

    web.docker.api().pause_container(&program).await?;
    let mut waiting = create(&[&media]).start()?;
    let ended = timeout(OVERLAP, waiting.until(pending::<!>())).await;
    assert!(ended.is_err(), "the program could go on at any moment, and the backup does not wait for that: {ended:?}");
    web.docker.api().unpause_container(&program).await?;
    waiting.text().await?;

    web.docker.api().pause_container(&program).await?;
    let told = create(&[&media]).refused(ExitCode::DataErr).await?;
    assert_eq!((told.contains("stay paused"), state().await?), (true, Some(State::Paused)), "who paused the program decides when it goes on: {told}");
    Ok(())
}

#[tokio::test]
async fn a_leader_stopped_while_it_captures_shared_files_wakes_their_program_and_archives_them_once_it_leads_again() -> Outcome {
    let (shop, stored) = Deployment::on("led", ["web", "files"]).await?.with_shared_state().await?.with_archives().await?;
    let [web, files] = &shop.machines;
    let shared = shared_filesystem("files", files.export("/files")?);
    let volumes = ["media", "papers"].map(|name| volume(name).storage(&shared).access(VolumeAccess::shared()));
    let [media, papers] = &volumes;
    let site = app("web", image(BUSYBOX)).processes("serve", idle().mounts("/media", media).mounts("/papers", papers));
    let production = shop.production().shared_filesystems(&shared).volumes(&volumes).place(place(&site).on(web));
    shop.deploy(&shop.backend().apps(&site).environments(production.backup(backups(bucket_of(&stored)).schedule(BackupSchedule::new("1d", "30d"))))).await?;
    web.inside(site.address(), "echo written >/media/word && echo written >/papers/word").await?;
    let repository = shop.repository(&stored, "backups");
    let archived = async || -> Outcome<BTreeSet<String>> { Ok(repository.list(None, Versions::Current).await?.archives.into_iter().map(|archive| archive.subject.service).collect()) };

    let pause = Pause::before(0);
    let interception = web.intercept(&pause.point, Call::is_pause)?;
    shop.install_controller(web).await?;
    let held = timeout(WITHIN, pause.during(pending::<!>())).await??;
    shop.stop_controller(web, || held.resume()).await?;
    drop(interception);
    let before = archived().await?;
    assert!(before.len() < volumes.len(), "the leader begins no other volume once it has to stop, and it has archived {before:?}\n{}", shop.controller_journals());
    eventually(async || web.inside(site.address(), "cat /media/word").await).await?;

    web.exec(&["systemctl", "start", &shop.controller_unit()])?;
    let each = BTreeSet::from(volumes.each_ref().map(Volume::address));
    settles(&archived, each, "volumes with an archive").await.map_err(|error| format!("{error}\n{}", shop.controller_journals()))?;
    eventually(async || web.inside(site.address(), "cat /papers/word").await).await.map(drop)
}

#[tokio::test]
async fn every_kind_of_data_comes_back_whole_and_a_checkout_gets_only_what_the_app_lets_out() -> Outcome {
    const SANITIZED: &str = "UPDATE kept SET mark = 'sanitized';";
    let (shop, stored) = Deployment::start("kinds").await?.with_archives().await?;
    let [web] = &shop.machines;
    let (rows, ledger) = (postgres().copies(PostgresCopies::new().sanitize("sanitize")), postgres());
    let (carts, files) = (kv().copies(Copies::new().omit("session:*")), bucket(Unnamed).copies(Copies::new().omit("exports/*")));
    let site = app("web", image(BUSYBOX)).resources("db", &rows).resources("cart", &carts).resources("files", &files).resources("ledger", &ledger).processes("serve", idle());
    let (rows, carts, files) = (site.select(&rows).address()?, site.select(&carts).address()?, site.select(&files).address()?);
    shop.write("sanitize/kept.sql", SANITIZED)?;
    shop.deploy(&shop.backend().apps(&site).environments(shop.production().backup(backups(bucket_of(&stored))))).await?;
    let data = Tenant::recorded(&shop.state().await?, "web")?.through(web).await?;
    data.write("archived").await?;
    data.set("session:1", "signed in").await?;
    let (objects, name) = (data.files.storage(), data.files.name());
    let export = async |author: &str| objects.s3().put_object().bucket(name).key("exports/all").metadata("author", author).body(ByteStream::from_static(b"everything")).send().await;
    export("archived").await?;

    let captured = shop.back_up(&[]).await?;
    assert_eq!(captured.len(), 4, "each resource has an archive of its own: {captured:?}");
    data.write("later").await?;
    export("later").await?;
    shop.restore(&[]).text().await?;
    assert_eq!(data.read().await?, holding(["archived", "archived", "later"]), "without a selection, databases and keys return together and files stay");

    shop.review_restore(&[&files]).await?;
    let tag = Tag::builder().key("editor").value("intervening").build()?;
    objects.s3().put_object_tagging().bucket(name).key("kept").tagging(Tagging::builder().tag_set(tag.clone()).build()?).send().await?;
    let (_, events) = web.changes(shop.replay().refused(ExitCode::DataErr)).await?;
    let tags = objects.s3().get_object_tagging().bucket(name).key("kept").send().await?;
    assert_eq!((events, tags.tag_set()), (Vec::new(), &[tag][..]), "a tag nobody reviewed keeps the bucket and its app as they are");
    shop.restore(&[&files]).text().await?;
    let exported = objects.s3().head_object().bucket(name).key("exports/all").send().await?;
    let author = exported.metadata().and_then(|metadata| metadata.get("author")).map(String::as_str);
    assert_eq!((data.read().await?, author), (holding(["archived"; 3]), Some("archived")), "objects return with what is said about them");

    let sanitized = shop.back_up(&["--sanitized"]).await?;
    let sources = sanitized.iter().map(|archive| archive.subject.service.as_str()).collect::<BTreeSet<_>>();
    assert_eq!(sources, BTreeSet::from([rows.as_str(), &carts, &files]), "nobody said what the ledger lets out");
    let repository = shop.repository(&stored, "sanitized");
    let holds = async |kind: &str, words: [&str; 2]| -> Outcome<[bool; 2]> {
        let archive = sanitized.iter().find(|archive| archive.subject.service == kind).ok_or("no sanitized archive")?;
        let contents = read(&repository, archive).await?;
        Ok(words.map(|word| contents.windows(word.len()).any(|window| window == word.as_bytes())))
    };
    assert_eq!([holds(&carts, ["kept", "session:1"]).await?, holds(&files, ["kept", "exports/all"]).await?], [[true, false]; 2], "carts and files, without sessions and exports");

    let checkout = Checkout::of_backend(shop.backend.clone()).await?;
    checkout.write("sanitize/kept.sql", SANITIZED)?;
    checkout.declare(&checkout.backend().apps(&site).environments(environment("production").backup(backups(bucket_of(&stored)))))?;
    let _session = checkout.session_process().await?;
    let copied = checkout.engine(&["copy", "production"]).envs(WRITER).answer::<Copied>().await?;
    assert_eq!(copied.empty, BTreeSet::from([site.select(&ledger).address()?.parse()?]), "the developer hears what they do not get");
    let up = checkout.up().await?;
    let branch = Tenant::recorded(&checkout.state().await?, "web")?;
    assert_eq!(branch.read().await?, holding(["sanitized", "archived", "archived"]), "the app of the checkout reads changed rows, and carts and files as they were");
    branch.write("developed").await?;
    assert_eq!([branch.read().await?, data.read().await?], [holding(["developed"; 3]), holding(["archived"; 3])], "nothing the developer writes reaches production");
    up.interrupted().await
}

#[tokio::test]
async fn files_have_one_command_at_a_time_and_go_back_to_their_program_when_a_restore_fails_dies_or_is_given_up() -> Outcome {
    let (shop, stored) = Deployment::start("files").await?.with_archives().await?;
    let ([web], files) = (&shop.machines, volume("files"));
    let (data, store) = (files.address(), idle_container("store").mounts("/data", &files));
    let production = shop.production().containers(&store).volumes(&files);
    let declare = |store: &ArchiveStore| shop.declare(&shop.backend().environments(production.clone().backup(removable(store).schedule(BackupSchedule::new("1d", "1us")))));
    declare(&stored)?;
    shop.converge().await?;
    write(web, "archived").await?;
    shop.perform(web, HostDuty::Backup)?;
    sleep(RECEIPT_RESOLUTION).await;
    write(web, "current").await?;
    shop.perform(web, HostDuty::Backup)?;
    let made = shop.archives().await?;
    let [current, archived] = made.as_array().ok_or_else(|| format!("the machine makes one archive each time its unit starts: {made:?}"))?;
    let prune = async || shop.engine(&["backup", "prune", "production", "--apply"]).text().await;
    let is_listed = async || -> Outcome<bool> { Ok(identities(&shop.archives().await?).contains(&archived.id.uuid)) };
    let rehearse = async |archive: &Archive| shop.answer::<Rehearsal>(&["backup", "test", "production", &data, &archive.id.to_string(), "--machine", &web.handle().address()]).await;
    rehearse(archived).await?;
    prune().await?;
    assert!(is_listed().await?, "the expired archive is the only one that was shown to come back");
    let Rehearsal { trial, .. } = rehearse(current).await?;
    assert_matches!(&trial.checked, rehearsal::Restored::Volume(held) if (held.files, held.bytes, held.uncovered) == (1, 8, 0), "the archive holds the one file with `current`, and it came back");
    let restore = |archive: &Archive| shop.restore(&[&data, &archive.id.to_string()]);

    let program = web.copy(store.address()).await?;
    web.docker.api().pause_container(&program).await?;
    let (_, events) = web.changes(restore(archived).refused(ExitCode::DataErr)).await?;
    web.docker.api().unpause_container(&program).await?;
    assert_eq!(events, Vec::<String>::new(), "somebody paused the writer for a reason of their own");

    let (proxy, upload) = (stored.proxy().await?, Pause::before(0));
    declare(&proxy.store)?;
    let uploads = proxy.intercept(&upload.point, StoreCall::is_upload).await?;
    let create = ["backup", "create", "production", &data];
    let mut creating = shop.engine(&create).start()?;
    let uploading = creating.paused(upload).await?;
    let (_, events) = web.changes(restore(archived).refused(ExitCode::TempFail)).await?;
    uploading.resume();
    creating.text().await?;
    assert_eq!((events, mark(web).await?.as_str()), (Vec::new(), "current"), "a restore beside a backup of the same files");

    let (saving, running) = (Pause::before(0), web.components().await?);
    drop(uploads);
    let reservations = proxy.intercept(&saving.point, reserves_an_archive).await?;
    let reviewed = shop.review_restore(&[&data, &archived.id.to_string()]).await?;
    let spaces = reviewed.entries.iter().map(|entry| entry.space.map(|space| (space.bytes, space.available.is_some()))).collect_vec();
    assert_eq!(spaces, [Some((9, true))], "the plan says what the file with `archived` needs and that it read the room there is");
    let mut restoring = shop.replay().start()?;
    let stopped = restoring.paused(saving).await?;
    let waits = async |command: &[&str]| shop.engine(command).refused(ExitCode::TempFail).await;
    let (backup, release) = tokio::join!(waits(&create), waits(&["apply", "production"]));
    backup?;
    release?;
    assert_eq!(web.components().await?, BTreeMap::new(), "nothing archives half a restore or starts its writers");
    let repository = shop.repository(&stored, "backups");
    let refused = repository.remove(&archived.subject, &archived.id).await;
    let Err(RepositoryError::Archive { problem: Problem::Needed(Need::Reserved { request }), .. }) = refused else {
        return Err(format!("removing an archive under restoration returned {refused:?}").into());
    };
    repository.release(&archived.subject, request).await?;
    stopped.resume();
    let failed = restoring.ended(WITHIN).await?;
    assert_eq!((ExitCode::try_from(failed.status), web.components().await?, mark(web).await?.as_str()), (Ok(ExitCode::TempFail), running, "current"), "the writer has its files back: {failed:?}");

    write(web, "later").await?;
    let (_, events) = web.changes(shop.replay().refused(ExitCode::DataErr)).await?;
    assert_eq!((events, mark(web).await?.as_str()), (Vec::new(), "later"), "the plan saved the files as they were before the writer went on");
    let restored = restore(archived).recorded::<Restored>().await?;
    assert_eq!(mark(web).await?, "archived");
    let former = restored.restoration.entries.iter().flat_map(|entry| &entry.former_archives).exactly_one().map_err(|former| format!("{} archives of the replaced files", former.count()))?;
    shop.restore(&[&data, &former.id.to_string()]).text().await?;
    assert_eq!(mark(web).await?, "later", "what a restore replaced can return");

    write(web, "current").await?;
    let (lasting, running) = (Pause::before(0), web.components().await?);
    drop(reservations);
    let reservations = proxy.intercept(&lasting.point, reserves_an_archive).await?;
    let mut restoring = restore(archived).start()?;
    let lost = restoring.paused(lasting).await?;
    drop((proxy, reservations, lost));
    let failed = restoring.ended(WITHIN).await?;
    assert_eq!(
        (failed.status.success(), web.components().await?, mark(web).await?.as_str()),
        (false, running.clone(), "current"),
        "the writer goes on once the archive store is out of reach: {failed:?}"
    );
    declare(&stored)?;
    shop.engine(&["backup", "restore", "production", "--withdraw"]).refused(ExitCode::DataErr).await.map_err(|open| format!("that restore has ended, so nobody has to give it up: {open}"))?;
    assert!(repository.is_reserved(&archived.subject, &archived.id).await?, "what it could not release without the store waits for a prune");

    repository.reserve(archived, Uuid::new_v4(), Extent::Subject).await?;
    let proxy = stored.proxy().await?;
    let moments: [(&str, fn(&StoreCall) -> bool); 3] = [("reservation", StoreCall::is_reservation), ("upload", StoreCall::is_upload), ("reservation of one archive", reserves_an_archive)];
    for (moment, is_moment) in moments {
        let point = Fault::CrashAfter.at(0);
        declare(&proxy.store)?;
        let _requests = proxy.intercept(&point, is_moment).await?;
        assert!(interrupt_worker(&point, &mut restore(archived), Signal::KILL).await?, "a restore dies at its first {moment}");
        declare(&stored)?;
        prune().await?;
        prune().await?;
        assert!(is_listed().await?, "an open restore still needs the expired archive, after its first {moment}");
        assert_eq!((shop.give_up().await?, web.components().await?, mark(web).await?.as_str()), (vec![RestoreOutcome::Undone], running.clone(), "current"), "given up after its first {moment}");
    }

    web.kill_worker(&mut restore(archived), &Fault::CrashAfter.at(0), Call::is_upload).await?;
    shop.engine(&["apply", "production"]).refused(ExitCode::DataErr).await.map_err(|failure| format!("nothing starts beside half a restore: {failure}"))?;
    assert_eq!((shop.give_up().await?, web.components().await?), (vec![RestoreOutcome::Lost], BTreeMap::new()), "the writer stays away from files nobody finished");
    let held = shop.apply().await?;
    assert_eq!(
        (held.failures(), held.withheld().contains(&store.address()), web.components().await?),
        (Vec::new(), true, BTreeMap::new()),
        "an apply says that the writer waits, and leaves it stopped as well: {held:?}"
    );
    shop.restore(&[]).text().await?;
    assert_eq!(mark(web).await?, "archived", "a restore without a selection finishes what was given up");
    prune().await?;
    assert!(
        !is_listed().await?,
        "no restore needs the expired archive any more, a newer one is proven, and neither one that ended without the store nor a request the environment never knew holds it"
    );
    Ok(())
}

#[tokio::test]
async fn files_on_a_disk_are_whole_wherever_their_restore_dies_and_no_other_copy_of_them_stays() -> Outcome {
    const FILES: &str = "find /var/lib/zirbana/disks -path '*/.volumes/*/files' -prune";
    let (shop, stored) = Deployment::start("exchanging").await?.with_archives().await?;
    let ([web], incus) = (&shop.machines, Incus::serve(&shop).await?);
    let media = disk("media", web).size("1GiB").filesystem(DiskFilesystem::Ext4).placement(DiskPlacement::storage_pool(Incus::POOL));
    let files = volume("files").storage(&media);
    let store = idle_container("store").mounts("/data", &files);
    let production = environment("production").machines(incus.adopted(web)).networks(shop.office()).disks(&media).volumes(&files).containers(&store);
    shop.deploy(&shop.backend().environments(production.backup(backups(bucket_of(&stored))))).await?;
    let data = files.address();
    write(web, "archived").await?;
    shop.back_up(&[&data]).await?;
    write(web, "current").await?;

    let (running, program) = (web.components().await?, web.copy(store.address()).await?);
    let copies = || web.exec(&["sh", "-c", &format!("{FILES} | wc -l")]);
    let given_up = async || -> Outcome<_> { Ok((shop.give_up().await?, mark(web).await?, web.components().await?, copies()?.trim().to_owned())) };
    web.exec(&["sh", "-c", &format!("mkdir /outside && mount --bind \"$({FILES})\" /outside")])?;
    let stops = {
        let (_docker, stops) = web.record(Call::is_stop)?;
        shop.restore(&[&data]).refused(ExitCode::DataErr).await?;
        stops.lock().clone()
    };
    assert_eq!((stops, mark(web).await?.as_str()), (Vec::new(), "current"), "a restore stops nothing while a program outside the project has the files");
    web.exec(&["umount", "/outside"])?;

    web.kill_worker(&mut shop.restore(&[&data]), &Fault::CrashAfter.at(0), Call::is_stop).await?;
    assert_eq!(copies()?.trim(), "2", "the archive is unpacked before its program stops");
    assert_eq!(given_up().await?, (vec![RestoreOutcome::Undone], "current".to_owned(), running.clone(), "1".to_owned()), "given up before the exchange");

    let starts = move |call: &Call| matches!(call, Call::Start { container } if *container == program);
    web.kill_worker(&mut shop.restore(&[&data]), &Fault::CrashBefore.at(0), starts).await?;
    assert_eq!(given_up().await?, (vec![RestoreOutcome::Restored], "archived".to_owned(), running, "1".to_owned()), "given up after the exchange");
    Ok(())
}

#[tokio::test]
async fn a_restore_killed_while_a_server_takes_its_copy_is_finished_or_given_up_and_former_data_goes_once_its_time_is_over() -> Outcome {
    const HOLD: &str = "BEGIN; LOCK TABLE pg_shdescription IN SHARE MODE";
    const WAITING: &str = "SELECT pid FROM pg_locks WHERE relation = 'pg_shdescription'::regclass AND NOT granted";
    let (shop, stored) = Deployment::start("exchanged").await?.with_archives().await?;
    let [web] = &shop.machines;
    let servers = [(ResourceKind::Kv, "keys"), (ResourceKind::Postgres, "rows"), (ResourceKind::Bucket, "files")].map(|(kind, name)| instance(kind, name));
    shop.deploy(&shop.backend().apps(tenant("web").processes("serve", idle())).environments(shop.production().instances(servers).backup(backups(bucket_of(&stored))))).await?;
    let data = Tenant::recorded(&shop.state().await?, "web")?.through(web).await?;
    data.write("archived").await?;
    shop.back_up(&[]).await?;
    data.write("current").await?;

    let until = Timestamp::now() + Duration::from_secs(30);
    let restore = || shop.engine(&["backup", "restore", "production", "--keep-until", &until.to_string(), "--apply"]);
    web.kill_worker(&mut restore(), &Fault::CrashAfter.at(0), Call::is_restart).await?;
    let restored = restore().recorded::<Restored>().await?;
    assert_eq!(data.read().await?, holding(["archived", "archived", "current"]), "the repeated command finishes both servers and leaves the files");
    let [rows, keys] = restored.retained.as_slice() else { return Err(format!("both servers keep what they held: {:?}", restored.retained).into()) };
    assert_eq!([rows, keys].map(|former| former.data.to_string()), ["rows/web_db", "keys"]);

    data.write("later").await?;
    let running = web.addresses().await?;
    let given_up = async || -> Outcome<_> { Ok((shop.give_up().await?, data.read().await?, web.addresses().await?)) };
    let loaded = web.hold(&mut shop.restore(&[]), Pause::before(0), Call::is_stop).await?;
    let mut holder = shop.postgres(web, "postgres").await?;
    sqlx::raw_sql(HOLD).execute(&mut holder).await?;
    let (mut restoring, passing) = loaded.resume();
    let exchanging = eventually(async || {
        let session = web.query("postgres", WAITING).await?;
        Ok((!session.is_empty()).then_some(session).ok_or("the restore does not exchange its databases")?)
    });
    let session = restoring.until(exchanging).await??;
    restoring.signal_worker(Signal::KILL)?;
    restoring.ended(WITHIN).await?;
    drop(passing);
    web.query("postgres", &format!("SELECT pg_terminate_backend({session})")).await?;
    holder.close().await?;
    assert_eq!(given_up().await?, (vec![RestoreOutcome::Undone; 2], holding(["later"; 3]), running.clone()), "neither server took its copy, and the app runs again");

    web.kill_worker(&mut shop.restore(&[]), &Fault::CrashBefore.at(0), Call::is_restart).await?;
    assert_eq!(
        given_up().await?,
        (vec![RestoreOutcome::Restored, RestoreOutcome::Undone], holding(["archived", "later", "later"]), running.clone()),
        "the rows were exchanged, the key-value server never took its copy, and the app runs again"
    );

    let restarted = Arc::new(AtomicBool::new(false));
    let cleans_up = move |call: &Call| {
        restarted.fetch_or(call.is_restart(), Ordering::Relaxed);
        restarted.load(Ordering::Relaxed) && matches!(call, Call::Remove { .. } | Call::RemoveNetwork { .. } | Call::RemoveVolume { .. })
    };
    web.kill_worker(&mut shop.restore(&[]), &Fault::CrashBefore.at(0), cleans_up).await?;
    assert_eq!(given_up().await?, (vec![RestoreOutcome::Restored; 2], holding(["archived", "archived", "later"]), running), "a server that serves its copy keeps it, and the app runs again");
    data.write("after").await?;

    sleep(Duration::try_from(until.duration_since(Timestamp::now())).unwrap_or_default()).await;
    let forgotten = shop.engine(&["backup", "forget", "production", &restored.restoration.id.to_string(), "--apply"]).recorded::<Forgotten>().await?;
    assert_eq!(forgotten.removed, restored.retained);
    let database = web.query("postgres", &format!("SELECT datname FROM pg_database WHERE datname = '{}'", rows.location)).await?;
    let folder = web.inside("instance:keys", &format!("[ -e '{}' ] || echo gone", keys.location)).await?;
    assert_eq!((database.as_str(), folder.as_str(), data.read().await?), ("", "gone", holding(["after"; 3])), "what the first restore replaced is gone, and what serves stays");
    Ok(())
}

#[tokio::test]
async fn a_restore_names_the_queue_whose_jobs_came_later_and_keeps_them_without_their_rows_once_that_is_accepted() -> Outcome {
    const DATA: &str = "rows/web_db";
    const PLACED: &str = "SELECT id FROM placed ORDER BY id";
    let (shop, stored) = Deployment::start("unsent").await?.with_archives().await?;
    let ([web], orders) = (&shop.machines, queue("orders"));
    let sender = app("web", image(BUSYBOX)).resources("db", postgres()).resources("orders", &orders).processes("serve", idle());
    let mail = app("mail", image(BUSYBOX)).resources("db", postgres()).resources("inbox", receive(&orders)).processes("serve", idle());
    let server = instance(ResourceKind::Postgres, "rows").serves([&sender, &mail]);
    shop.deploy(&shop.backend().apps([&sender, &mail]).environments(shop.production().instances(server).backup(backups(bucket_of(&stored))))).await?;
    let arrived = async |orders: &str| settles(async || web.query("mail_db", "SELECT message #>> '{}' FROM jobs.job ORDER BY 1").await, orders, "orders that arrived").await;
    web.query("web_db", "CREATE TABLE placed (id int)").await?;
    shop.back_up(&[DATA]).await?;
    web.query("web_db", "INSERT INTO placed VALUES (1); SELECT jobs.send('orders', '1')").await?;
    arrived("1").await?;

    let running = web.addresses().await?;
    let told = shop.restore(&[DATA]).refused(ExitCode::DataErr).await?;
    assert!(told.contains("--unsent orders"), "order 1 is at `mail`, and the archive lacks its row: {told}");
    assert_eq!((web.query("web_db", PLACED).await?.as_str(), web.addresses().await?), ("1", running), "a refused restore leaves the rows and starts their app again");

    shop.restore(&[DATA, "--unsent", "orders"]).text().await?;
    assert_eq!(web.query("web_db", PLACED).await?, "", "the rows of the archive");
    web.query("web_db", "INSERT INTO placed VALUES (2); SELECT jobs.send('orders', '2')").await?;
    arrived("1\n2").await
}

#[tokio::test]
async fn archives_stay_in_reach_in_a_store_that_was_left_and_a_reviewed_removal_takes_one_alone_through_a_renamed_volume_and_a_lost_reply() -> Outcome {
    let ((shop, left), second) = (Deployment::start("left").await?.with_archives().await?, ArchiveStore::start(Engine::Seaweedfs).await?);
    let proxy = left.proxy().await?;
    let first = &proxy.store;
    let ([web], files) = (&shop.machines, volume("files"));
    let declaring = |volumes: &[(&str, &Volume)], store: Option<&ArchiveStore>| {
        let keeper = volumes.iter().fold(idle_container("store"), |keeper, (folder, volume)| keeper.mounts(*folder, *volume));
        let production = shop.production().containers(keeper).volumes(volumes.iter().map(|(_, volume)| *volume));
        shop.backend().environments(store.map(removable).into_iter().fold(production, Environment::backup))
    };
    let data = files.address();
    let save = async |contents: &str| -> Outcome<Archive> {
        write(web, contents).await?;
        Ok(shop.back_up(&[&data]).await?.into_iter().exactly_one()?)
    };
    let listed = async || -> Outcome<_> {
        let Backups { stores } = shop.backups().await?;
        Ok(stores.iter().map(|store| (store.is_former, identities(&store.listing.archives))).collect_vec())
    };
    let alone = [("/data", &files)];
    shop.deploy(&declaring(&alone, Some(first))).await?;
    let older = save("older").await?;

    shop.declare(&declaring(&alone, Some(&second)))?;
    let (plan, prefix) = (shop.review().await?, format!("{}/production/", shop.backend));
    let is_left = |note: &Note| matches!(note, Note::LeftStore { store, prefix: left } if store.contains(&first.endpoint()) && *left == prefix);
    assert!(plan.notes.iter().any(is_left), "the plan names what stays where: {:?}", plan.notes);
    shop.converge().await?;
    let newer = save("newer").await?.id.uuid;
    assert_eq!(listed().await?, [(false, vec![newer]), (true, vec![older.id.uuid])]);
    let tested = shop.engine(&["backup", "test", "production", &data, &older.id.to_string(), "--machine", &web.handle().address()]).text().await;
    tested.map_err(|failure| format!("the older archive by its ID, which only the store that was left has: {failure}"))?;

    shop.deploy(&declaring(&alone, None)).await?;
    assert_eq!(listed().await?, [(true, vec![newer]), (true, vec![older.id.uuid])], "the store left last comes first");
    shop.engine(&["backup", "remove", "production", &data, &newer.to_string(), "--apply"]).text().await?;
    assert_eq!(listed().await?, [(true, vec![older.id.uuid])], "a store is forgotten with its last archive");
    let id = older.id.to_string();
    shop.restore(&[&data, &id]).text().await?;
    assert_eq!(mark(web).await?, "older");

    shop.deploy(&declaring(&alone, Some(first))).await?;
    shop.saved(&["backup", "remove", "production", &data, &id]).await?;
    let library = volume("library");
    let both = [("/data", &library), ("/new", &files)];
    shop.deploy(&declaring(&[("/data", &volume("library").aliases(&data))], Some(first))).await?;
    shop.deploy(&declaring(&both, Some(first))).await?;
    let list = |volume: &Volume| shop.engine(&["backup", "list", "production", &volume.address()]);
    list(&files).refused(ExitCode::DataErr).await?;
    shop.replay().refused(ExitCode::DataErr).await.map_err(|failure| format!("a new volume under the former name has no part in the archive: {failure}"))?;
    let renamed = list(&library).answer::<Backups>().await?;
    assert!(renamed.archives().contains(&older), "the archive went on with its volume: {renamed:?}");

    let point = Fault::CrashAfter.at(0);
    let _deletions = proxy.intercept(&point, StoreCall::is_deletion).await?;
    shop.saved(&["backup", "remove", "production", &library.address(), &id]).await?;
    assert!(interrupt_worker(&point, &mut shop.replay(), Signal::KILL).await?, "the removal dies before it hears that the archive is gone");
    let repeated = shop.replay().recorded::<Removed>().await?;
    assert!(repeated.was_absent, "{repeated}");
    let (key, storage) = (shop.repository(first, "backups").key(&older.subject, older.id.uuid), first.storage());
    let s3 = storage.s3();
    s3.put_object().bucket(ArchiveStore::BUCKET).key(&key).body(ByteStream::from_static(b"another")).send().await?;
    shop.replay().refused(ExitCode::DataErr).await?;
    let present = s3.get_object().bucket(ArchiveStore::BUCKET).key(&key).send().await?.body.collect().await?.to_vec();
    assert_eq!(present, b"another", "nobody reviewed what stands there now");
    Ok(())
}
