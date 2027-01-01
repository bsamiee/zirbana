use core::fmt::Display;
use core::time::Duration;
use core::{array, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use bollard::models::VolumeCreateRequest;
use futures::future::join_all;
use itertools::Itertools;
use rstest::rstest;
use sysexits::ExitCode;
use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout};
use zirbana::literal;
use zirbana::reference::{Address, Segment};
use zirbana_accounts_tests::Outcome;
use zirbana_backup::Archive;
use zirbana_declarations::{
    App, ArchiveDeletion, Backend, Binding, Instance, Lifecycle, Postgres, Process, Ready, ResourceKind, SelfHostedService, Signal, Stop, Unnamed, app, backups, bucket, container, daemon,
    environment, image, instance, kv, override_, postgres, volume,
};
use zirbana_deployment::host::ownership::Component;
use zirbana_deployment::retirement::report::{Reason, Settlement, Target};
use zirbana_deployment::retirement::{Applied, Retirement, report};
use zirbana_deployment::state::volumes::Place;
use zirbana_docker_tests::{Call, Outage};
use zirbana_faults::Fault;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_provisioning::graph;

use crate::support::checkout::revise;
use crate::support::deployment::{Deployment, HOST, servers};
use crate::support::fixtures::eventually;
use crate::support::machines::{DIRECT, Machine, private_url};
use crate::support::programs::{client, idle, idle_container, kill_on_stop, tenant};
use crate::support::stores::{Answer, Tenant, bucket_of, holding};
use crate::support::{BUSYBOX, Invocation, Variant, WITHIN, unique};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn stored(machine: &Machine) -> Outcome<BTreeMap<String, String>> {
    let stored = machine.docker.summaries().await?.into_iter().filter_map(|held| {
        let owner = Address::from(&Component::read(held.labels.as_ref())?);
        Some((owner.to_string(), held.mounts?.into_iter().find_map(|mount| mount.name)?))
    });
    Ok(stored.collect())
}

impl<const MACHINES: usize> Deployment<MACHINES> {
    fn destroy(&self, data: impl IntoIterator<Item: Display>) -> Command {
        let mut command = self.engine(&["destroy", "production"]);
        command.args(data.into_iter().map(|address| format!("--delete={address}")));
        command
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTENT]

#[rstest]
#[case::on_seaweedfs_and_valkey(&[])]
#[case::on_rustfs_and_redis(&[SelfHostedService::Rustfs, SelfHostedService::Redis])]
#[tokio::test]
async fn what_was_named_goes_and_a_server_stays_with_what_others_have_on_it(#[case] engines: &[SelfHostedService]) -> Outcome {
    let shop = Deployment::start("disposed").await?;
    let [web] = &shop.machines;
    let groups = [("alone", &["web"][..]), ("shared", &["shop", "blog"]), ("foreign", &["desk"])].map(|(name, apps)| {
        let apps = apps.iter().map(|name| tenant(name).resources("files", bucket(Unnamed).lock(true)).processes("web", idle())).collect_vec();
        let servers = [(ResourceKind::Postgres, "rows"), (ResourceKind::Kv, "keys"), (ResourceKind::Bucket, "files")].map(|(kind, part)| instance(kind, format!("{name}-{part}")).serves(&apps));
        (apps, servers)
    });
    let deploy = async |groups: &[(Vec<App>, [Instance; 3])]| {
        let production = shop.production().instances(groups.iter().flat_map(|(_, servers)| servers)).self_hosted(engines.iter().copied());
        shop.deploy(&shop.backend().apps(groups.iter().flat_map(|(apps, _)| apps)).environments(production)).await
    };
    let administrator = async |neighbor: &str, name: &str| -> Outcome<Tenant> { Tenant::administrator(&web.docker, &shop.state().await?, neighbor, name).await?.through(web).await };

    deploy(&groups).await?;
    let desk = administrator("desk", "desk").await?;
    sqlx::query("CREATE DATABASE ledger_db").execute(&mut desk.session(None).await?).await?;
    desk.files.storage().s3().create_bucket().bucket("ledger-files").send().await?;
    for (neighbor, name) in [("web", "web"), ("shop", "shop"), ("shop", "blog"), ("desk", "desk"), ("desk", "ledger")] {
        administrator(neighbor, name).await?.write(name).await?;
    }
    let volumes = stored(web).await?;
    let left = volumes.iter().filter(|(server, _)| !server.starts_with("instance:alone-")).map(|(_, volume)| volume.clone()).collect::<BTreeSet<_>>();
    web.docker.kill(&web.copy("instance:foreign-rows").await?).await?;

    deploy(&[]).await?;
    shop.destroy([""; 0]).arg("--apply").text().await?;
    assert_eq!((volumes.len(), web.volumes().await?), (9, volumes.into_values().collect()), "nobody named any data");
    let named = ["web", "shop", "desk"].iter().flat_map(|app| ["database:db", "kv:cart", "bucket:files"].map(|data| format!("app:{app}/{data}"))).collect_vec();
    for attempt in ["first", "repeated"] {
        shop.destroy(&named).arg("--apply").text().await?;
        assert_eq!(web.volumes().await?, left, "after the {attempt} removal");
    }
    let refused = shop.destroy(["instance:shared-rows/runtime"]).arg("--apply").refused(ExitCode::DataErr).await;
    refused.map_err(|failure| format!("a server cannot go as a whole while an app has data on it: {failure}"))?;
    assert_eq!(web.volumes().await?, left, "after the refusal");

    let [_, others @ ..] = &groups;
    deploy(others).await?;
    for (neighbor, name, expected) in [("shop", "shop", None), ("shop", "blog", Some("blog")), ("desk", "desk", None), ("desk", "ledger", Some("ledger"))] {
        let found = administrator(neighbor, name).await?.read().await?;
        assert_eq!(found, array::repeat(Answer::from(expected.map(str::to_owned))), "database, keys and bucket of {name}");
    }
    Ok(())
}

#[tokio::test]
async fn a_removal_killed_at_a_server_and_after_each_volume_ends_with_the_same_command_and_a_damaged_server_stays_until_it_is_named_as_a_whole() -> Outcome {
    const DAMAGE: &str = r#"find "$(docker volume inspect --format '{{.Mountpoint}}' "$0")" -name pg_control -delete -print"#;
    let shop = Deployment::start("removal").await?;
    let [web] = &shop.machines;
    let storing = app("web", image(BUSYBOX)).resources("db", postgres()).resources("cart", kv()).processes("web", idle());
    let servers = [(ResourceKind::Postgres, "rows"), (ResourceKind::Kv, "keys")].map(|(kind, name)| instance(kind, name).serves(&storing));
    let [full, bare] = [shop.backend().apps(&storing).environments(shop.production().instances(&servers)), shop.backend().environments(shop.production())];
    let [rows, cart] = ["app:web/database:db", "app:web/kv:cart"];
    shop.deploy(&full).await?;
    shop.deploy(&bare).await?;
    let killed = async |fault: Fault, is_moment: fn(&Call) -> bool| -> Outcome<usize> {
        web.kill_worker(shop.destroy([rows, cart]).arg("--apply"), &fault.at(0), is_moment).await?;
        Ok(web.volumes().await?.len())
    };
    let left = [killed(Fault::CrashBefore, Call::is_stop).await?, killed(Fault::CrashAfter, Call::is_remove_volume).await?, killed(Fault::CrashAfter, Call::is_remove_volume).await?];
    assert_eq!(left, [2, 1, 0], "volumes once it died while a server says what it holds, and after each deletion nobody recorded");
    shop.destroy([rows, cart]).arg("--apply").text().await?;
    assert_eq!((web.volumes().await?, web.components().await?), (BTreeSet::new(), BTreeMap::new()), "after the last run");

    shop.deploy(&full).await?;
    let volumes = stored(web).await?;
    let damaged = volumes.get("instance:rows").filter(|_| volumes.len() == 2).ok_or_else(|| format!("the app has both servers again: {volumes:?}"))?;
    shop.deploy(&bare).await?;
    let lost = web.exec(&["sh", "-c", DAMAGE, damaged])?;
    assert!(!lost.is_empty(), "the server on {damaged} loses its control file");
    let (exit, Variant { value: Applied { outcomes, .. } }) = shop.destroy([rows]).arg("--apply").answered().await?;
    let unread = outcomes.iter().filter(|outcome| matches!(outcome.settlement, Settlement::Unavailable(_))).map(|outcome| outcome.target.to_string()).collect_vec();
    assert_eq!((exit == ExitCode::Ok, unread, web.volumes().await?), (false, vec![rows.to_owned()], volumes.values().cloned().collect()), "nobody can say what is on the damaged server: {outcomes:?}");
    shop.destroy([rows, cart, "instance:rows/runtime"]).arg("--apply").text().await?;
    assert_eq!(web.volumes().await?, BTreeSet::new(), "a damaged server goes as a whole");
    Ok(())
}

// --- [REQUESTS]

#[rstest]
#[case::with_all_workloads(&["destroy", "production", "--workloads", "--apply"], |_: &Deployment, served: Backend| served)]
#[case::from_the_definition(&["apply", "production"], |shop: &Deployment, _: Backend| shop.backend().environments(shop.production()))]
#[tokio::test]
async fn requests_to_an_app_that_leaves_go_on_for_its_drain_and_no_longer(#[case] command: &[&str], #[case] next: fn(&Deployment, Backend) -> Backend) -> Outcome {
    const ANSWER: &str = r#"read -r _ path _ && while read -r line && [ ${#line} -gt 1 ]; do :; done
        printf 'HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nbegun '
        [ "$path" != /slow ] || until [ -e /tmp/finish ]; do sleep 0.05; done
        [ "$path" != /endless ] || sleep infinity
        printf done"#;
    const PAST_THE_GRACE_OF_A_PROXY: Duration = Duration::from_secs(12);
    const DRAIN: Duration = Duration::from_secs(15);
    let shop = Deployment::start("requests").await?;
    let [web] = &shop.machines;
    let keep = Lifecycle::new().ready(Ready::tcp(8080)).drain(format!("{}s", DRAIN.as_secs())).stop(Stop::new().signal(Signal::Kill).within("1m"));
    let answering = app("web", image(BUSYBOX)).processes("web", Process::new().entry(["nc", "-lk", "-p", "8080", "-e", "sh", "-c", ANSWER]).port(8080).keep(keep));
    let served = shop.backend().apps(&answering).environments(shop.serving(&answering.select("web"), web));
    shop.deploy(&served).await?;
    let copies = web.components().await?.into_iter().filter(|(address, _)| matches!(address.root(), Segment::App(_))).map(|(_, id)| id).collect_vec();

    let client = web.browser(HOST).build()?;
    let ask = async |path: &str| client.get(private_url(HOST, path)).send().await;
    let (mut slow, mut endless) = (ask("/slow").await?, ask("/endless").await?);
    let begun = slow.chunk().await?.ok_or("the answer ended before it began")?;
    endless.chunk().await?.ok_or("the endless answer ended before it began")?;
    shop.declare(&next(&shop, served))?;
    let mut removing = shop.engine(command).start()?;
    removing.until(eventually(async || Ok(web.served(HOST).await.err().ok_or("the route still answers")?))).await??;

    let since = Instant::now();
    let finishing = async {
        sleep(PAST_THE_GRACE_OF_A_PROXY).await;
        join_all(copies.iter().map(|copy| web.run(copy, &["touch", "/tmp/finish"]))).await.iter().filter(|told| told.is_ok()).count()
    };
    let cutting = async { (endless.bytes().await, since.elapsed()) };
    let (removed, told, rest, (cut, after)) = timeout(WITHIN, async { tokio::join!(removing.text(), finishing, slow.bytes(), cutting) }).await?;
    assert_eq!([begun, rest?].concat(), b"begun done", "{told} of {} copies still ran {PAST_THE_GRACE_OF_A_PROXY:?} after the route was closed", copies.len());
    assert!(after < 2 * DRAIN, "a request without an end goes on for {after:?}, where the app states {DRAIN:?}: {cut:?}");
    removed?;
    assert_eq!(web.components().await?, BTreeMap::new());
    Ok(())
}

// --- [ADOPTION]

#[tokio::test]
async fn an_app_reads_a_database_made_elsewhere_takes_it_over_with_its_rows_and_neither_it_nor_its_archives_go_before_an_apply_lifts_their_protection() -> Outcome {
    const DATABASES: &str = "SELECT datname FROM pg_database WHERE NOT datistemplate AND datname <> 'postgres' ORDER BY datname";
    const OWNERS: &str = "SELECT pg_get_userbyid(datdba), tableowner FROM pg_database CROSS JOIN pg_tables WHERE datname = current_database() AND tablename = 'entry'";
    const IS_OPEN: &str = "SELECT EXISTS (SELECT FROM pg_roles WHERE rolname = 'web_db' AND rolcanlogin)";
    const ENTRIES: &str = "SELECT array_agg(n ORDER BY n) FROM entry";
    const DATA: &str = "app:web/database:db";
    let (shop, archive) = Deployment::start("adopted").await?.with_archives().await?;
    let [machine] = &shop.machines;
    let [blog, web] = ["blog", "web"].map(|name| client(name, ServiceEngine::Postgres).processes("web", idle()));
    let blog = blog.resources("db", postgres());
    let declaring = |database: Option<Postgres>, binding: Option<Binding>| {
        let apps = iter::once(blog.clone()).chain(database.map(|database| web.clone().resources("db", database))).collect_vec();
        let production = shop.production().instances(instance(ResourceKind::Postgres, "rows").serves(&apps)).overrides(binding.map(|binding| override_(&web).resources("db", binding)));
        shop.backend().apps(&apps).environments(production.backup(backups(bucket_of(&archive)).deletion(ArchiveDeletion::new("ARCHIVE_DELETE"))))
    };
    let asked = async |statement: &str| machine.psql(web.address(), DIRECT, statement).await;
    let owned = async || -> Outcome<[String; 3]> {
        let former = machine.psql(web.address(), "postgresql://ledger:before@rows/ledger", "SELECT 'open'").await;
        let refusal = former.or_else(|refusal| refusal.to_string().contains("password authentication failed").then(|| "closed".to_owned()).ok_or(refusal))?;
        Ok([machine.query("ledger", OWNERS).await?, refusal, machine.query(ADMINISTRATOR, IS_OPEN).await?])
    };

    shop.deploy(&declaring(None, None)).await?;
    machine.query("blog_db", "CREATE TABLE kept AS SELECT 'blog' AS word").await?;
    machine.query(ADMINISTRATOR, "CREATE ROLE ledger LOGIN PASSWORD 'before'; CREATE DATABASE ledger OWNER ledger").await?;
    machine.query("ledger", "CREATE TABLE entry (n int); INSERT INTO entry VALUES (1)").await?;

    shop.deploy(&declaring(Some(postgres()), Some(Binding::existing("ledger")))).await?;
    asked("INSERT INTO entry VALUES (2)").await?;
    let refusal = asked("CREATE TABLE mine (n int)").await.err().ok_or("the app defines a table in a database that it only reads")?;
    assert!(refusal.to_string().contains("permission denied for schema public"), "{refusal}");
    assert_eq!(owned().await?, ["ledger|postgres", "open", "t"], "`existing` leaves the database and its login to their owner");
    let archives = shop.back_up(&[]).await?;
    let subjects = archives.iter().map(|archive| archive.subject.to_string()).collect::<BTreeSet<_>>();
    assert_eq!(subjects, ["rows/blog_db", "rows/ledger"].map(str::to_owned).into(), "a backup holds also the database that an app only reads");

    shop.declare(&declaring(Some(postgres()), Some(Binding::adopt("ledger"))))?;
    let review = shop.review().await?;
    let adopted = review.reasons().into_iter().filter(|(_, reason)| matches!(reason, graph::Reason::Adopted(_))).map(|(address, _)| address.to_string()).collect_vec();
    assert_eq!(adopted, [DATA], "the plan says whose login gets another password");
    shop.converge().await?;
    asked("ALTER TABLE entry ADD COLUMN at timestamptz").await?;
    assert_eq!(owned().await?, ["ledger|ledger", "closed", "f"], "the former password and the app's earlier login are closed");

    shop.deploy(&declaring(Some(postgres().protect(true)), None)).await?;
    assert_eq!((asked(ENTRIES).await?.as_str(), machine.query(ADMINISTRATOR, DATABASES).await?.as_str()), ("{1,2}", "blog_db\nledger"), "the app keeps the database once `adopt` is gone");
    shop.deploy(&declaring(None, None)).await?;
    let volumes = machine.volumes().await?;
    let protected = archives.iter().find(|archive| archive.subject.name == "ledger").ok_or("the database has no archive")?;
    let removals = [shop.destroy([DATA]), shop.engine(&["backup", "remove", "production", &protected.subject.to_string(), &protected.id.to_string()])];
    for mut removal in removals {
        removal.arg("--apply").refused(ExitCode::DataErr).await?;
    }
    let ids = |archives: &[Archive]| archives.iter().map(|archive| archive.id.uuid).collect::<BTreeSet<_>>();
    assert_eq!((machine.volumes().await?, ids(&shop.archives().await?)), (volumes.clone(), ids(&archives)), "a refusal that deletes nothing");

    shop.deploy(&declaring(Some(postgres().protect(false)), None)).await?;
    assert_eq!(asked(ENTRIES).await?, "{1,2}", "the app returns to its rows");
    shop.deploy(&declaring(None, None)).await?;
    shop.destroy([DATA]).arg("--apply").text().await?;
    let left = [machine.query(ADMINISTRATOR, DATABASES).await?, machine.query("blog_db", "SELECT word FROM kept").await?];
    assert_eq!((left, machine.volumes().await?), (["blog_db", "blog"].map(str::to_owned), volumes), "nothing keeps it any longer, and its neighbor stays on the server they shared");
    Ok(())
}

#[tokio::test]
async fn an_app_whose_data_another_one_takes_over_reads_and_writes_until_its_own_next_release() -> Outcome {
    let shop = Deployment::start("handed-over").await?;
    let [web] = &shop.machines;
    let (rows, keys, files) = (postgres(), kv(), bucket(Unnamed));
    let [bare, api] = ["shop", "api"].map(|name| app(name, image(BUSYBOX)).processes("web", idle()));
    let owner = bare.clone().resources("db", &rows).resources("cart", &keys).resources("files", &files);
    let taking = api.clone().resources("db", postgres().aliases(owner.select(&rows).address()?)).resources("cart", kv().aliases(owner.select(&keys).address()?));
    let taking = taking.resources("files", bucket(Unnamed).aliases(owner.select(&files).address()?));
    let servers = servers().map(|server| server.serves([&bare, &api]));
    let declaring = |apps: [&App; 2]| shop.backend().apps(apps).environments(shop.production().instances(&servers));

    shop.deploy(&declaring([&owner, &api])).await?;
    let former = Tenant::recorded(&shop.state().await?, "shop")?.through(web).await?;
    former.write("first").await?;
    let copy = web.copy(bare.address()).await?;
    shop.declare(&declaring([&bare, &taking]))?;
    shop.engine(&["apply", "production", &api.address()]).text().await?;
    let next = Tenant::recorded(&shop.state().await?, "shop")?.through(web).await?;
    assert_eq!(
        (next.read().await?, former.read().await?, web.copy(bare.address()).await?),
        (holding(["first"; 3]), holding(["first"; 3]), copy),
        "the release of `api` leaves the running `shop` its logins"
    );
    former.write("second").await?;
    assert_eq!(next.read().await?, holding(["second"; 3]), "both write to the same data");

    shop.converge().await?;
    assert_eq!((next.read().await?, former.read().await?), (holding(["second"; 3]), array::repeat(Answer::Refused)), "no release holds the logins of `shop` any more");
    Ok(())
}

// --- [MACHINES]

#[tokio::test]
async fn a_server_of_the_team_that_left_the_definition_is_emptied_and_keeps_data_until_it_is_named() -> Outcome {
    const DATA: &str = "app:web/database:db";
    const COPY: &str = r#"sed '/^EnvironmentFile=/d' "$0" >"$1" && systemctl daemon-reload"#;
    let shop = Deployment::start("departed").await?;
    let [web] = &shop.machines;
    let [ours, theirs, every] = ["agent", "other.agent", "*"].map(|name| shop.unit(name));
    let [our_file, their_file] = [&ours, &theirs].map(|unit| format!("/etc/systemd/system/{unit}"));
    let units = || -> io::Result<BTreeSet<String>> { Ok(web.exec(&["find", "/etc/systemd/system", "-type", "f", "-name", &every])?.lines().map(str::to_owned).collect()) };
    let agent = daemon("agent", ["sleep", "infinity"]).keep(Lifecycle::new().ready(Ready::exec(["true"])));
    let storing = app("web", image(BUSYBOX)).resources("db", postgres()).processes("web", idle());
    shop.deploy(&shop.backend().apps(&storing).environments(shop.production().daemons(agent))).await?;
    web.exec(&["sh", "-ec", COPY, &our_file, &their_file])?;
    let (running, volumes) = (web.components().await?, web.volumes().await?);

    shop.deploy(&shop.backend().environments(environment("production"))).await?;
    assert_eq!((units()?, web.components().await?), (BTreeSet::from([our_file, their_file.clone()]), running), "an apply leaves the server as it is");
    for (named, left) in [(None, volumes), (Some(DATA), BTreeSet::new())] {
        shop.destroy(named).arg("--apply").text().await?;
        web.exec(&["systemctl", "restart", &theirs])?;
        assert_eq!((units()?, web.components().await?), (BTreeSet::from([their_file.clone()]), BTreeMap::new()), "only what somebody else installed runs on, once {named:?} was named");
        assert_eq!(web.volumes().await?, left, "data goes once it is named: {named:?}");
    }
    let Retirement { removals, outcomes, .. } = shop.destroy([""; 0]).answer().await?;
    assert_eq!((removals, outcomes), (Vec::new(), Vec::new()), "the server is forgotten with its last data");
    Ok(())
}

#[tokio::test]
async fn an_app_moves_to_the_next_server_with_its_archived_rows_once_a_dead_one_is_given_up() -> Outcome {
    let (shop, archive) = Deployment::on("dead", ["web", "edge"]).await?.with_archives().await?;
    let [web, edge] = &shop.machines;
    let storing = app("web", image(BUSYBOX)).resources("db", postgres()).processes("web", idle());
    let on = |machine: &Machine| {
        let production = environment("production").machines(machine).instances(instance(ResourceKind::Postgres, "rows").serves(&storing));
        shop.backend().apps(&storing).environments(production.backup(backups(bucket_of(&archive))))
    };
    shop.deploy(&on(web)).await?;
    web.query("web_db", "CREATE TABLE kept AS SELECT 'archived' AS word").await?;
    shop.back_up(&[]).await?;
    let _dead = web.interrupt(Outage::PowerLoss).await?;

    shop.declare(&on(edge))?;
    let refused = shop.apply().await?;
    assert_eq!((ExitCode::try_from(refused.exit), edge.components().await?), (Ok(ExitCode::DataErr), BTreeMap::new()), "the app starts empty before anybody gave its data up: {refused:?}");
    assert!(refused.failures().iter().any(|failure| failure.contains("instance:rows")), "nothing names the server whose data is on the dead machine: {refused:?}");
    let former = web.handle().address();
    shop.destroy(["app:web/database:db", &former]).arg("--apply").text().await?;
    shop.converge().await?;
    shop.restore(&["rows/web_db"]).text().await?;
    edge.copy(storing.address()).await?;
    assert_eq!(edge.query("web_db", "SELECT word FROM kept").await?, "archived", "the rows on the next server");
    let Retirement { removals, outcomes, .. } = shop.destroy([""; 0]).answer().await?;
    let targets = removals.iter().map(|removal| &removal.target).chain(outcomes.iter().map(|outcome| &outcome.target));
    let left = targets.map(ToString::to_string).filter(|target| target.contains(&former)).collect_vec();
    assert_eq!(left, [""; 0], "nothing of the dead server is remembered");
    Ok(())
}

// --- [CONTAINERS]

#[tokio::test]
async fn a_saved_removal_takes_no_volume_that_somebody_uses_or_made_again_since() -> Outcome {
    let shop = Deployment::start("reviewed").await?;
    let [web] = &shop.machines;
    let files = volume("files");
    let [first, second] =
        ["first", "second"].map(|name| container(name, ServiceEngine::ObjectStorage(zirbana_object_storage::Engine::Seaweedfs).image().to_string()).command("master").keep(kill_on_stop()));
    let writer = idle_container("writer").mounts("/data", &files);
    let owners = [(first.address(), &first), (second.address(), &second), (files.address(), &writer)];
    shop.deploy(&shop.backend().environments(shop.production().volumes(&files).containers([&first, &second, &writer]))).await?;
    let mut volumes = stored(web).await?;
    let owned = owners.each_ref().try_map(|(owner, user)| Some((owner.clone(), volumes.remove(&user.address())?))).ok_or("a container stores in no volume")?;
    let [(_, first), (_, second), (_, files)] = &owned;
    let whole = BTreeSet::from([first, second, files].map(Clone::clone));

    shop.deploy(&shop.backend().environments(shop.production())).await?;
    shop.destroy([""; 0]).arg("--apply").text().await?;
    assert_eq!((web.components().await?, web.volumes().await?), (BTreeMap::new(), whole.clone()), "containers go and what they stored stays");
    let Retirement { outcomes, .. } = shop.destroy([""; 0]).answer().await?;
    let told = outcomes.iter().filter_map(|outcome| match outcome {
        report::Outcome { target: Target::Volume { name, .. }, settlement: Settlement::Kept(Reason::Data(owners)) } => Some((owners.iter().join(", "), name.clone())),
        _ => None,
    });
    assert_eq!(told.collect::<BTreeMap<_, _>>(), owned.clone().into(), "a review says whose each volume is: {outcomes:?}");

    shop.destroy(owned.each_ref().map(|(owner, _)| owner)).arg("--out").arg(shop.path("plan.json")).text().await?;
    let reader = unique("reader");
    web.exec(&["docker", "run", "--name", &reader, "--volume", &format!("{files}:/data:ro"), BUSYBOX, "true"])?;
    let used = shop.replay().refused(ExitCode::DataErr).await;
    used.map_err(|failure| format!("a stopped container of somebody else mounts one since the review: {failure}"))?;
    assert_eq!(web.volumes().await?, whole, "after the refusal of a used volume");
    web.exec(&["docker", "rm", &reader])?;

    revise(&shop.store, &literal!(Name, "production"), |state| {
        state.volumes.stored.values_mut().filter(|held| held.volume == *first).for_each(|held| held.place = Place::Docker { created: None });
        Ok(())
    })
    .await?;
    shop.destroy(owned.each_ref().map(|(owner, _)| owner)).arg("--out").arg(shop.path("plan.json")).text().await?;
    let reader = unique("reader");
    web.exec(&["docker", "run", "--name", &reader, "--volume", &format!("{files}:/data:ro"), BUSYBOX, "true"])?;
    let used = shop.replay().refused(ExitCode::DataErr).await;
    used.map_err(|failure| format!("a stopped container of somebody else mounts one since the review: {failure}"))?;
    assert_eq!(web.volumes().await?, whole, "after the refusal of a used volume");
    web.exec(&["docker", "rm", &reader])?;

    for (volume, status, known) in [(first, ExitCode::TempFail, "by its labels alone"), (second, ExitCode::DataErr, "by the time of its creation")] {
        let original = web.docker.volume(volume).await?.ok_or("a reviewed volume is gone")?;
        web.docker.remove_volume(volume).await?;
        let labels = original.labels.into_iter().chain([("generation".to_owned(), unique("replacement"))]).collect();
        let made = web.docker.api().create_volume(VolumeCreateRequest { name: Some(volume.clone()), labels: Some(labels), ..VolumeCreateRequest::default() }).await?;
        let changed = shop.replay().refused(status).await;
        changed.map_err(|failure| format!("somebody made one again that is told apart {known}: {failure}"))?;
        let current = web.docker.volume(volume).await?.map(|volume| volume.labels);
        assert_eq!((web.volumes().await?, current.as_ref()), (whole.clone(), Some(&made.labels)), "nothing goes, also not what is as it was reviewed");
    }
    shop.destroy(["container:first", "volume:files"]).arg("--apply").text().await?;
    assert_eq!(web.volumes().await?, BTreeSet::from([second.clone()]), "the others go once they are named without it");
    Ok(())
}
