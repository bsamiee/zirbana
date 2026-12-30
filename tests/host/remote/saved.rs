use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::process::Output;

use bollard::models::ContainerCreateBody;
use bollard::query_parameters::CreateContainerOptions;
use itertools::Itertools;
use rstest::rstest;
use rustix::process::Signal;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::state::DeploymentIdentity;
use zirbana_deployment::state::work::Disclosed;
use zirbana_faults::Fault;
use zirbana_postgres::schema::catalog::Work;
use zirbana_postgres::schema::changes::Step;
use zirbana_provisioning::graph::{Change, DataEffect};
use zirbana_state::{Scope, StateFailure};
use zirbana_state_tests::holder;

use crate::support::checkout::with;
use crate::support::deployment::{Deployment, answering, app, internet, unrouted};
use crate::support::machines::{Machine, creates_a_component};
use crate::support::{BUSYBOX, Report, interrupt_worker, succeeded};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Reviewed {
    changes: Vec<Change<Disclosed>>,
}

#[derive(Deserialize)]
struct History {
    revisions: Vec<Revision>,
}

#[derive(Deserialize)]
struct Revision {
    release: DeploymentIdentity,
    covers: BTreeSet<String>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

const SERVER: [&str; 2] = ["instance:rows", "instance:rows/container:pgbouncer"];

fn replicated(database: &Value) -> [Value; 2] {
    let environment = json!({
        "instances": [{ "id": "instance:rows", "service": "postgres", "serves": ["app:web"] }],
        "place": [{ "workload": "app:web/process:serve", "on": "machine:web", "replicas": 2 }]
    });
    [json!([app("web", &json!({ "db": { "postgres": database } }), &json!({ "serve": unrouted("rows") }))]), environment]
}

async fn review(shop: &Deployment) -> Result<Vec<Change<Disclosed>>, Box<dyn Error>> { Ok(read::<Reviewed>(shop.saved(&["plan", "--json", "production"]).await?.as_bytes())?.changes) }

async fn impersonate(machine: &Machine, container: &str) -> Result<(), Box<dyn Error>> {
    let original = machine.docker.api().inspect_container(container, None).await?;
    let (name, labels) = (original.name.ok_or("Docker omitted the name of a container")?, original.config.and_then(|config| config.labels));
    let command = ["sleep", "infinity"].map(str::to_owned);
    let body = ContainerCreateBody { image: Some(BUSYBOX.to_owned()), cmd: Some(command.into()), labels, stop_timeout: Some(1), ..ContainerCreateBody::default() };
    machine.docker.remove(container).await?;
    let options = CreateContainerOptions { name: Some(name.trim_start_matches('/').to_owned()), ..CreateContainerOptions::default() };
    let created = machine.docker.api().create_container(Some(options), body).await?;
    Ok(machine.docker.api().start_container(&created.id, None).await.map(drop)?)
}

async fn die_beside_its_server(shop: &Deployment) -> Result<BTreeMap<Address, String>, Box<dyn Error>> {
    let ([web], point) = (&shop.machines, Fault::CrashBefore.at(SERVER.len()));
    let _docker = web.intercept(&point, creates_a_component)?;
    let mut apply = shop.engine(&["apply", "--plan"]);
    assert!(interrupt_worker(&point, apply.arg(shop.path("plan.json")).envs(internet()), Signal::KILL).await?, "the release ended before {point}");
    let services = web.components().await?;
    assert_eq!(services.keys().map(ToString::to_string).collect::<Vec<_>>(), SERVER, "the release dies once its server runs and before its app does");
    Ok(services)
}

fn refusal(refused: &Output, changed: &str) -> (Option<ExitCode>, bool) {
    let names_it = [&refused.stdout, &refused.stderr].into_iter().any(|text| String::from_utf8_lossy(text).contains(changed));
    (ExitCode::try_from(refused.status).ok(), names_it)
}

fn program(address: &Address) -> String { address.to_string().split("/replica:").take(1).collect() }

fn started(before: &BTreeMap<Address, String>, after: &BTreeMap<Address, String>) -> Vec<String> {
    after.iter().filter(|(address, id)| before.get(*address) != Some(*id)).map(|(address, _)| program(address)).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::recorded(true)]
#[case::not_yet_recorded(false)]
#[tokio::test]
async fn a_release_that_died_finishes_from_another_checkout_on_the_database_it_made(#[case] is_recorded: bool) -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("resumed").await?;
    let [web] = &shop.machines;
    let [apps, environment] = replicated(&json!({}));
    shop.define(&apps, &environment)?;
    shop.saved(&["plan", "production"]).await?;
    let services = die_beside_its_server(&shop).await?;
    sqlx::raw_sql("SET ROLE web_db; CREATE TABLE kept AS SELECT 'kept' AS word").execute(&mut shop.postgres(web, "web_db").await?).await?;
    if !is_recorded {
        let database = "app:web/database:db".parse::<Address>()?;
        let claim = shop.store().open(&literal!(Name, "production"), Scope::everything(), &holder("apply")).await?;
        let forgotten = claim.update(|state| Ok::<_, StateFailure>(state.records.remove(&database))).await;
        claim.release().await?;
        assert!(forgotten?.is_some(), "the release that died had recorded its database");
    }

    let finished = Report::read(&shop.replayed().await?)?;
    let running = web.components().await?;
    let kept: String = sqlx::query_scalar("SELECT word FROM kept").fetch_one(&mut shop.postgres(web, "web_db").await?).await?;
    assert_eq!(kept, "kept");
    assert_eq!((started(&services, &running), running.len()), (["app:web/process:serve"; 2].map(str::to_owned).into(), 4), "both copies start beside the server that ran: {services:?}");

    let (repeated, events) = web.changes(async { Report::read(&shop.replayed().await?) }).await?;
    assert_eq!((events, &repeated.release), (Vec::new(), &finished.release), "the finished plan repeats its release without a change");
    let proposed = review(&shop).await?.into_iter().filter(|change| change.action.is_change()).map(|change| change.address).collect::<Vec<_>>();
    assert_eq!(proposed, Vec::<Address>::new(), "a new review finds nothing to do");
    finished.whole()?;
    repeated.whole()
}

#[tokio::test]
async fn a_release_that_died_is_not_finished_once_somebody_changed_what_it_had_made() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("overtaken").await?;
    let [web] = &shop.machines;
    let [apps, environment] = replicated(&json!({}));
    shop.define(&apps, &environment)?;
    shop.saved(&["plan", "production"]).await?;
    let services = die_beside_its_server(&shop).await?;
    let pooler = SERVER[1].parse::<Address>()?;
    impersonate(web, services.get(&pooler).ok_or("the pooler does not run")?).await?;

    let changed = web.components().await?;
    let (refused, events) = web.changes(shop.replayed()).await?;
    assert_eq!((refusal(&refused, "instance:rows/runtime"), events), ((Some(ExitCode::TempFail), true), Vec::new()), "nobody reviewed the program that stands in for the pooler: {refused:?}");
    shop.saved(&["plan", "production"]).await?;
    Report::read(&shop.replayed().await?)?.whole()?;
    let running = web.components().await?;
    assert_eq!(started(&changed, &running), ["app:web/process:serve", "app:web/process:serve", SERVER[1]], "the next plan starts the app and a pooler again, beside the server that ran");
    Ok(())
}

#[tokio::test]
async fn logs_name_each_copy_until_a_reviewed_removal_takes_the_workloads_and_leaves_their_data() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("removed").await?;
    let [web] = &shop.machines;
    let idle = |script: &str| json!({ "entry": ["sh", "-c", script], "keep": { "stop": { "signal": "KILL" } } });
    let store = with(idle("exec sleep infinity"), &json!({ "mounts": { "/data": "volume:data" } }));
    let place = json!([{ "workload": "app:web/process:serve", "on": "machine:web", "replicas": 2 }]);
    let serve = "app:web/process:serve".parse::<Address>()?;
    let copies = async || -> Result<Vec<(Address, String)>, Box<dyn Error>> { Ok(web.components().await?.into_iter().filter(|(address, _)| serve.contains(address)).collect()) };
    for release in ["first", "second"] {
        let processes = json!({ "serve": idle(&format!("echo {release} $(hostname); exec sleep infinity")), "store": store });
        shop.define(&json!([app("web", &json!({}), &processes)]), &json!({ "volumes": [{ "id": "volume:data" }], "place": place }))?;
        shop.converge().await?;
        let running = copies().await?;
        let printed = succeeded(shop.elsewhere(&["logs", "app:web", "production"]).output().await?)?;
        let hostnames = running.iter().map(|(copy, id)| format!("machine:web/{copy} {release} {}", id.chars().take(12).collect::<String>())).collect::<Vec<_>>();
        assert_eq!(
            (printed.lines().sorted_unstable().collect::<Vec<_>>(), running.len()),
            (hostnames.iter().map(String::as_str).collect(), 2),
            "each line names the copy that printed it, and no copy of a former release prints"
        );
    }
    let [(copy, id), _] = copies().await?.into_iter().collect_array().ok_or("two copies run")?;
    let inside = succeeded(shop.elsewhere(&["connect", &copy.to_string(), "production", "--", "hostname"]).output().await?)?;
    let volumes = web.volumes().await?;
    assert_eq!(id.get(..12), Some(inside.trim()), "a command runs in the copy that serves");

    let (_, events) = web.changes(shop.saved(&["destroy", "production", "--workloads"])).await?;
    assert_eq!(events, Vec::<String>::new(), "a review removes nothing");
    succeeded(shop.replayed().await?)?;
    assert_eq!((web.components().await?, web.volumes().await?, volumes.len()), (BTreeMap::new(), volumes, 1));
    Ok(())
}

#[tokio::test]
async fn a_reviewed_plan_is_refused_once_its_machine_changed_and_the_next_one_repairs_that_alone() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("reviewed").await?;
    let [web] = &shop.machines;
    let [apps, environment] = replicated(&json!({}));
    shop.define(&apps, &environment)?;
    shop.saved(&["plan", "production"]).await?;
    succeeded(shop.replayed().await?)?;

    let (_, events) = web.changes(async { succeeded(shop.replayed().await?) }).await?;
    assert_eq!(events, Vec::<String>::new(), "a machine that nobody changed keeps what the plan made");

    let repaired = async |lost: &Address, stale: &str| -> Result<(), Box<dyn Error>> {
        let changed = web.components().await?;
        let (refused, events) = web.changes(shop.replayed()).await?;
        assert_eq!((refusal(&refused, stale), events), ((Some(ExitCode::TempFail), true), Vec::new()), "{lost} changed since the review: {refused:?}");
        shop.saved(&["plan", "production"]).await?;
        succeeded(shop.replayed().await?)?;
        let running = web.components().await?;
        assert_eq!((started(&changed, &running), running.len()), (vec![program(lost)], 4), "two copies, their server and its pooler, of which one is new");
        Ok(())
    };
    let [copy, pooler] = ["app:web/process:serve/replica:2", SERVER[1]].try_map(str::parse::<Address>)?;
    let running = web.components().await?;
    web.docker.remove(running.get(&copy).ok_or("the second copy does not run")?).await?;
    repaired(&copy, "app:web/process:serve").await?;
    impersonate(web, running.get(&pooler).ok_or("the pooler does not run")?).await?;
    repaired(&pooler, "instance:rows/runtime").await?;
    Ok(())
}

#[tokio::test]
async fn a_reviewed_schema_change_is_refused_once_its_database_changed_and_the_next_review_shows_the_loss() -> Result<(), Box<dyn Error>> {
    const TABLE: &str = "create table posts (id int primary key, body text);\n";
    let shop = Deployment::start("columns").await?;
    let [web] = &shop.machines;
    let [apps, environment] = replicated(&json!({ "structure": { "folder": "./sql", "allow": { "drop-column": ["public.posts.likes"] } } }));
    shop.define(&apps, &environment)?;
    let write = |sql: &str| {
        [&shop.author, &shop.runner].into_iter().try_for_each(|checkout| {
            fs_err::create_dir_all(checkout.path().join("sql"))?;
            fs_err::write(checkout.path().join("sql/posts.sql"), sql)
        })
    };
    write(TABLE)?;
    shop.converge().await?;

    let mut database = shop.postgres(web, "web_db").await?;
    sqlx::raw_sql("INSERT INTO posts VALUES (1, 'kept')").execute(&mut database).await?;
    let mut posts = async || -> Result<Value, Box<dyn Error>> {
        let rows: String = sqlx::query_scalar("SELECT json_agg(posts ORDER BY id)::text FROM posts").fetch_one(&mut database).await?;
        Ok(read(rows.as_bytes())?)
    };
    let address = "app:web/database:db".parse::<Address>()?;
    let reviewed = async || -> Result<(Vec<Step>, DataEffect), Box<dyn Error>> {
        let change = review(&shop).await?.into_iter().filter(|change| change.address == address).exactly_one().map_err(|changes| format!("{} changes for {address}", changes.count()))?;
        let steps = change.observed.as_ref().and_then(|observed| observed.pointer("/database/schema/changes/change/steps/changes/steps")).ok_or("the review shows no steps")?;
        Ok((Deserialize::deserialize(steps)?, change.data))
    };
    let altering = |statements: &[&str]| statements.iter().map(|&statement| Step::Transaction { statements: vec![statement.to_owned()], work: Work::Definition }).collect::<Vec<_>>();
    let add = "ALTER TABLE public.posts ADD COLUMN stars integer";
    write(&format!("{TABLE}alter table posts add column stars int;\n"))?;
    assert_eq!(reviewed().await?, (altering(&[add]), DataEffect::Retained));

    sqlx::raw_sql("ALTER TABLE posts ADD COLUMN likes int DEFAULT 7").execute(&mut shop.postgres(web, "web_db").await?).await?;
    let refused = shop.replayed().await?;
    assert_eq!(
        (refusal(&refused, &address.to_string()), posts().await?),
        ((Some(ExitCode::TempFail), true), json!([{ "id": 1, "body": "kept", "likes": 7 }])),
        "nobody reviewed the loss of the new column: {refused:?}"
    );
    assert_eq!(reviewed().await?, (altering(&[add, "ALTER TABLE public.posts DROP COLUMN likes"]), DataEffect::Deleted), "what is added commits before anything is dropped");
    fs_err::write(shop.runner.path().join("sql/posts.sql"), format!("{TABLE}alter table posts add column later int;\n"))?;
    succeeded(shop.replayed().await?)?;
    assert_eq!(posts().await?, json!([{ "id": 1, "body": "kept", "stars": null }]), "the plan brings the files that were reviewed");
    Ok(())
}

#[tokio::test]
async fn a_reviewed_release_of_one_app_starts_what_that_app_needs_and_leaves_the_rest_alone() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("partial").await?;
    let [web] = &shop.machines;
    let define = |word: &str, environment: &Value| {
        let caller = app("web", &json!({ "api": { "process": "app:api/process:serve" } }), &json!({ "serve": unrouted(word) }));
        shop.define(&json!([app("api", &json!({}), &json!({ "serve": answering("api") })), caller]), environment)
    };
    let release = async |selected: &[&str]| -> Result<(), Box<dyn Error>> {
        shop.saved(&[&["plan", "production"][..], selected].concat()).await?;
        Report::read(&shop.replayed().await?)?.whole()
    };
    let [api, caller] = ["app:api/process:serve/replica:1", "app:web/process:serve/replica:1"].try_map(str::parse::<Address>)?;
    let newest = async || -> Result<Revision, Box<dyn Error>> {
        let History { revisions } = shop.answer(&["state", "history", "production", "--limit", "1"]).await?;
        Ok(revisions.into_iter().exactly_one().map_err(|revisions| format!("{} newest releases", revisions.count()))?)
    };
    let daemon = |fields: &Value| json!({ "daemons": [with(json!({ "id": "daemon:exporter" }), fields)] });
    let exporter = || web.exec(&["systemctl", "show", "--property=ActiveState,MainPID", &format!("{}exporter.service", service_prefix(&shop.project))]);

    let both = BTreeSet::from(["app:api", "app:web"].map(str::to_owned));
    define("first", &json!({}))?;
    release(&["app:web"]).await?;
    let (first, partial) = (web.components().await?, newest().await?);
    assert_eq!((first.keys().collect::<Vec<_>>(), &partial.covers), (vec![&api, &caller], &both), "the app and what it calls");
    let ((), events) = web.changes(release(&[])).await?;
    let whole = newest().await?;
    assert_eq!((events, &whole.covers), (Vec::new(), &both), "everything runs already");
    assert_ne!(whole.release, partial.release, "a whole release is one of its own, also when nothing changes");

    define("first", &daemon(&json!({ "command": ["sleep", "infinity"] })))?;
    release(&[]).await?;
    let installed = exporter()?;
    assert!(installed.contains("ActiveState=active"), "{installed}");
    let unrelated = json!({
        "ingress": { "entrances": "machine:web" },
        "zone": { "cloudflare.zone": { "id": "zone:example.org", "credential": "API" } },
        "routes": [{ "target": "app:api/process:serve", "edge": { "cloudflare.tunnel": { "credential": "EDGE" } } }],
    });
    define("second", &with(daemon(&json!({ "command": ["exporter"], "binary": { "file": "./bin/exporter" } })), &unrelated))?;
    release(&["app:web"]).await?;
    let second = web.components().await?;
    assert_eq!((started(&first, &second), second.len()), (vec![program(&caller)], 2), "the route of the other app belongs to another release");
    assert_eq!(exporter()?, installed, "a daemon whose next program is missing here goes on as it is");
    assert_eq!(newest().await?.covers, BTreeSet::from(["app:web".to_owned()]));

    web.docker.remove(second.get(&api).ok_or("the called app does not run")?).await?;
    let (refused, events) = web.changes(shop.replayed()).await?;
    assert_eq!((refusal(&refused, "app:api"), events), ((Some(ExitCode::TempFail), true), Vec::new()), "a finished release of one app starts no other: {refused:?}");
    Ok(())
}
