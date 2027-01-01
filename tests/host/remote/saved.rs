use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ContainerCreateBody;
use bollard::query_parameters::CreateContainerOptions;
use itertools::Itertools;
use rstest::rstest;
use serde::Deserialize;
use sysexits::ExitCode;
use zirbana::literal;
use zirbana::reference::{Address, Id, Kind};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Backend, Environment, Postgres, Process, ResourceKind, Structure, StructureAllow, app, binary, cloudflare, daemon, image, ingress, instance, place, postgres, route};
use zirbana_faults::Fault;
use zirbana_postgres::schema::catalog::Work;
use zirbana_postgres::schema::changes::{Mode, Step};
use zirbana_provisioning::graph::DataEffect;
use zirbana_state::Scope;
use zirbana_state_tests::holder;

use crate::support::deployment::{Deployment, HOST, Plan};
use crate::support::machines::{Machine, creates_a_component};
use crate::support::programs::{idle_daemon, kill_on_stop, site, unrouted};
use crate::support::{BUSYBOX, Invocation};

// --- [VALUES] --------------------------------------------------------------------------

const PROCESS: &str = "app:web/process:web";
const DATABASE: &str = "app:web/database:db";
const POOLER: &str = "instance:rows/container:pgbouncer";
const REVIEW: &[&str] = &["plan", "production"];

// --- [OPERATIONS] ----------------------------------------------------------------------

fn started(before: &BTreeMap<Address, String>, after: &BTreeMap<Address, String>) -> Vec<String> {
    let new = after.iter().filter(|(address, id)| before.get(*address) != Some(*id));
    new.map(|(address, _)| address.to_string().split("/replica:").take(1).collect()).collect()
}

async fn impersonate(machine: &Machine, component: &str) -> Outcome {
    let (docker, container) = (machine.docker.api(), machine.copy(component).await?);
    let original = docker.inspect_container(&container, None).await?;
    let (name, labels) = (original.name.ok_or("Docker omitted the name of a container")?, original.config.and_then(|config| config.labels));
    machine.docker.remove(&container).await?;
    let command = ["tail", "-f", "/dev/null"].map(str::to_owned);
    let body = ContainerCreateBody { image: Some(BUSYBOX.to_owned()), cmd: Some(command.into()), labels, stop_timeout: Some(1), ..ContainerCreateBody::default() };
    let options = CreateContainerOptions { name: Some(name.trim_start_matches('/').to_owned()), ..CreateContainerOptions::default() };
    let created = docker.create_container(Some(options), body).await?;
    Ok(docker.start_container(&created.id, None).await.map(drop)?)
}

impl Deployment {
    async fn die_beside_the_server(&self) -> Outcome {
        const SERVER: [&str; 2] = ["instance:rows", POOLER];
        let [web] = &self.machines;
        self.saved(REVIEW).await?;
        web.kill_worker(self.replay().current_dir(&self.root), &Fault::CrashBefore.at(SERVER.len()), creates_a_component).await?;
        assert_eq!(web.addresses().await?, SERVER, "the release dies once its server runs and before its app does");
        Ok(())
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn storing(shop: &Deployment, word: &str, database: Postgres) -> Backend {
    const PRINT: &str = r#"echo "$0 $(hostname)" && exec tail -f /dev/null"#;
    let [web] = &shop.machines;
    let app = app("web", image(BUSYBOX)).resources("db", database).processes("web", Process::new().entry(["sh", "-c", PRINT, word]).keep(kill_on_stop()));
    let production = shop.production().instances(instance(ResourceKind::Postgres, "rows").serves(&app)).place(place(&app).on(web).replicas(2));
    shop.backend().apps(app).environments(production)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::with_all_it_recorded(&[])]
#[case::without_the_record_of_its_database(&[DATABASE])]
#[tokio::test]
async fn a_release_that_died_finishes_from_another_checkout_on_the_database_it_made(#[case] forgotten: &[&str]) -> Outcome {
    let shop = Deployment::start("resumed").await?;
    let [web] = &shop.machines;
    shop.declare(&storing(&shop, "first", postgres()))?;
    shop.die_beside_the_server().await?;
    web.query("web_db", "SET ROLE web_db; CREATE TABLE kept AS SELECT 'kept' AS word").await?;
    let services = web.components().await?;
    let forgotten = forgotten.iter().map(|address| address.parse::<Address>()).collect::<Result<Vec<_>, _>>()?;
    let claim = shop.store.open(&literal!(Name, "production"), Scope::everything(), &holder("apply")).await?;
    let recorded = claim.update(|state| forgotten.iter().filter(|address| state.records.remove(*address).is_some()).count()).await;
    claim.release().await?;
    assert_eq!(recorded?, forgotten.len(), "the release that died had recorded its database");

    let finished = shop.replay().report().await?;
    let running = web.components().await?;
    assert_eq!(web.query("web_db", "SELECT word FROM kept").await?, "kept");
    assert_eq!((started(&services, &running), running.len()), (vec![PROCESS.to_owned(); 2], 4), "both copies start beside the server that ran: {services:?}");
    let (repeated, events) = web.changes(async { shop.replay().report().await }).await?;
    assert_eq!((events, &repeated.outcome.release), (Vec::new(), &finished.outcome.release), "the finished plan repeats its release without a change");
    assert_eq!(shop.review().await?.reasons(), BTreeMap::new(), "a new review finds nothing to do");
    finished.whole()?;
    repeated.whole()
}

#[tokio::test]
async fn a_saved_plan_is_refused_once_somebody_changed_what_it_made_the_next_one_repairs_that_alone_and_a_saved_removal_leaves_the_data() -> Outcome {
    let shop = Deployment::start("reviewed").await?;
    let [web] = &shop.machines;
    let repaired = async |changed: &str, made: &[&str]| -> Outcome {
        let before = web.components().await?;
        let (refusal, events) = web.changes(async { shop.replay().refused(ExitCode::TempFail).await }).await?;
        assert_eq!((refusal.contains(changed), events), (true, Vec::new()), "nobody reviewed what became of {changed}: {refusal}");
        shop.saved(REVIEW).await?;
        shop.replay().text().await?;
        let after = web.components().await?;
        assert_eq!(started(&before, &after), made, "what is new beside what ran");
        assert_eq!(after.len(), 4, "two copies, their server and its pooler: {after:?}");
        Ok(())
    };
    shop.declare(&storing(&shop, "first", postgres()))?;
    shop.die_beside_the_server().await?;
    impersonate(web, POOLER).await?;
    repaired("instance:rows/runtime", &[PROCESS, PROCESS, POOLER]).await?;
    let (_, events) = web.changes(async { shop.replay().text().await }).await?;
    assert_eq!(events, [""; 0], "a machine that nobody changed keeps what the plan made");
    web.docker.remove(&web.copy(PROCESS).await?).await?;
    repaired(PROCESS, &[PROCESS]).await?;
    impersonate(web, POOLER).await?;
    repaired("instance:rows/runtime", &[POOLER]).await?;

    shop.deploy(&storing(&shop, "second", postgres())).await?;
    let process = PROCESS.parse::<Address>()?;
    let copies = web.components().await?.into_iter().filter(|(address, _)| process.contains(address)).map(|(address, id)| (address.to_string(), id.chars().take(12).collect::<String>())).collect_vec();
    let printed = shop.elsewhere(&["logs", "app:web", "production"]).text().await?;
    let expected = copies.iter().map(|(copy, hostname)| format!("machine:web/{copy} second {hostname}")).sorted().collect_vec();
    assert_eq!(
        (printed.lines().sorted().collect_vec(), copies.len()),
        (expected.iter().map(String::as_str).collect(), 2),
        "each line names the copy that printed it, and no copy of a former release prints"
    );
    let [(copy, hostname), _] = copies.as_slice() else { return Err(format!("two copies run: {copies:?}").into()) };
    assert_eq!(shop.elsewhere(&["connect", copy, "production", "--", "hostname"]).text().await?.trim(), hostname, "a command runs in the copy that serves");

    let volumes = web.volumes().await?;
    let (_, events) = web.changes(shop.saved(&["destroy", "production", "--workloads"])).await?;
    assert_eq!(events, [""; 0], "a review removes nothing");
    shop.replay().text().await?;
    assert_eq!((web.components().await?, web.volumes().await?, volumes.len()), (BTreeMap::new(), volumes, 1), "the server stops with the workloads, and its volume stays");
    Ok(())
}

#[tokio::test]
async fn a_reviewed_schema_change_is_refused_once_its_database_changed_and_the_next_review_shows_the_loss() -> Outcome {
    const TABLE: &str = "create table posts (id int primary key, body text);\n";
    const POSTS: &str = "SELECT row_to_json(posts) FROM posts";
    const ADD: &str = "ALTER TABLE public.posts ADD COLUMN stars integer";
    let shop = Deployment::start("columns").await?;
    let [web] = &shop.machines;
    let structure = Structure::new("./sql").allow(StructureAllow::new().drop_column("public.posts.likes"));
    let write = |sql: &str| {
        [&shop.root, &shop.runner].into_iter().try_for_each(|checkout| {
            fs_err::create_dir_all(checkout.path().join("sql"))?;
            fs_err::write(checkout.path().join("sql/posts.sql"), sql)
        })
    };
    let reviewed = async || -> Outcome<(Vec<(Mode, Vec<String>)>, DataEffect)> {
        let (plan, database) = (shop.engine(REVIEW).arg("--out").arg(shop.path("plan.json")).answer::<Plan>().await?, DATABASE.parse::<Address>()?);
        let change = plan.changes.as_ref().and_then(|graph| graph.find(&database)).ok_or("the review leaves the database out")?;
        let steps = change.observed.as_ref().and_then(|observed| observed.pointer("/database/schema/changes/change/steps")).ok_or("the review shows no steps")?;
        Ok((Vec::<Step>::deserialize(steps)?.into_iter().map(|step| (step.mode, step.statements)).collect(), change.data))
    };
    let altering = |statements: &[&str]| statements.iter().map(|&statement| (Mode::Transaction(Work::Definition), vec![statement.to_owned()])).collect_vec();
    write(TABLE)?;
    shop.deploy(&storing(&shop, "rows", postgres().structure(structure))).await?;
    web.query("web_db", "INSERT INTO posts VALUES (1, 'kept')").await?;
    write(&format!("{TABLE}alter table posts add column stars int;\n"))?;
    assert_eq!(reviewed().await?, (altering(&[ADD]), DataEffect::Retained));

    web.query("web_db", "ALTER TABLE posts ADD COLUMN likes int DEFAULT 7").await?;
    let refusal = shop.replay().refused(ExitCode::TempFail).await?;
    assert_eq!((refusal.contains(DATABASE), web.query("web_db", POSTS).await?.as_str()), (true, r#"{"id":1,"body":"kept","likes":7}"#), "nobody reviewed the loss of the new column: {refusal}");
    assert_eq!(reviewed().await?, (altering(&[ADD, "ALTER TABLE public.posts DROP COLUMN likes"]), DataEffect::Deleted), "what is added commits before anything is dropped");
    fs_err::write(shop.runner.path().join("sql/posts.sql"), format!("{TABLE}alter table posts add column later int;\n"))?;
    shop.replay().text().await?;
    assert_eq!(web.query("web_db", POSTS).await?, r#"{"id":1,"body":"kept","stars":null}"#, "the plan brings the files that were reviewed");
    Ok(())
}

#[tokio::test]
async fn a_reviewed_release_of_one_app_starts_what_that_app_needs_and_leaves_the_rest_alone() -> Outcome {
    let (shop, api) = (Deployment::start("partial").await?, site("api", "api"));
    let [web] = &shop.machines;
    let declare = |word: &str, production: Environment| shop.declare(&shop.backend().apps([&api, &unrouted("web", word).resources("api", &api)]).environments(production));
    let release = async |selected: &[&str]| -> Outcome {
        shop.saved(&[REVIEW, selected].concat()).await?;
        shop.replay().report().await?.whole()
    };
    let exporter = || web.exec(&["systemctl", "show", "--property=ActiveState,MainPID", &shop.unit("exporter")]);
    let both = ["app:api", "app:web"].try_map(str::parse::<Id<{ Kind::App }>>)?;
    let [called, caller] = ["app:api/process:web/replica:1", "app:web/process:web/replica:1"];

    declare("first", shop.production())?;
    release(&["app:web"]).await?;
    let (first, partial) = (web.components().await?, shop.last_release().await?);
    assert_eq!((web.addresses().await?, &partial.covers), (vec![called.to_owned(), caller.to_owned()], &both.clone().into()), "the app and what it calls");
    let ((), events) = web.changes(release(&[])).await?;
    let whole = shop.last_release().await?;
    assert_eq!((events, &whole.covers), (Vec::new(), &partial.covers), "everything runs already");
    assert_ne!(whole.release, partial.release, "a whole release is one of its own, also when nothing changes");

    declare("first", shop.production().daemons(idle_daemon("exporter")))?;
    release(&[]).await?;
    let installed = exporter()?;
    assert!(installed.contains("ActiveState=active"), "{installed}");
    let unrelated = shop.production().daemons(daemon("exporter", ["exporter"]).binary(binary("./bin/exporter"))).ingress(ingress(web)).zone(cloudflare::zone(HOST).credential("API"));
    declare("second", unrelated.routes(route(&api).edge(cloudflare::tunnel().credential("EDGE"))))?;
    release(&["app:web"]).await?;
    let second = web.components().await?;
    assert_eq!((started(&first, &second), second.len()), (vec![PROCESS.to_owned()], 2), "the route of the other app belongs to another release");
    assert_eq!(exporter()?, installed, "a daemon whose next program is missing here goes on as it is");
    let [_, alone] = both;
    assert_eq!(shop.last_release().await?.covers, BTreeSet::from([alone]));

    web.docker.remove(&web.copy(called).await?).await?;
    let (refusal, events) = web.changes(async { shop.replay().refused(ExitCode::TempFail).await }).await?;
    assert_eq!((refusal.contains("app:api"), events), (true, Vec::new()), "a finished release of one app starts no other: {refusal}");
    Ok(())
}
