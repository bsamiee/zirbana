use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;

use bollard::models::ExecConfig;
use bollard::query_parameters::ListImagesOptions;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::time::timeout;
use url::Url;
use zirbana::names::Name;
use zirbana::reference::{Address, Producer};
use zirbana_deployment::host::ownership::{NAMESPACE, checkout};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::{Current, Phase, Session};
use zirbana_docker::Label;
use zirbana_docker_tests::Object;

use crate::support::checkout::{Checkout, Up, httpd, page, printing, serving, site, whole, with};
use crate::support::endpoint::local_docker;
use crate::support::fixtures::until;
use crate::support::{BUSYBOX, own, unique};

// --- [VALUES] --------------------------------------------------------------------------

const DEVELOP: &str = "app:web/process:develop";

const NOTES: &str = "app:notes/process:web";

const SERVE: &str = "app:web/process:serve";

const SHOP: &str = "app:shop/process:web";

const SHOP_IMAGE: &str = "app:shop/artifacts";

const SITE: &str = "app:site/process:web";

const WITHIN: Duration = Duration::from_secs(60);

const BUILD: &str = "import { randomUUID } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { title } from './title.js';
writeFileSync('page.js', `export const page = '${title} ${randomUUID()}';`);
";

const HANGS: &str = "exec sleep 600";

const LOCKFILE: &str = include_str!("../../crates/containers/build/host/fixtures/lone/pnpm-lock.yaml");

const MANIFEST: &str = r#"{ "packageManager": "pnpm@13.0.0-alpha.0", "type": "module" }"#;

const SERVER: &str = "import { createServer } from 'node:http';
import { page } from './page.js';
const server = createServer((_, answer) => answer.end(page)).listen(Number(process.env.PORT));
process.once('SIGTERM', () => server.close());
";

// --- [FIXTURES] ------------------------------------------------------------------------

fn compiling(trial: &Checkout) -> io::Result<()> {
    trial.write("web/build.js", BUILD)?;
    trial.write("web/title.js", "export const title = 'first';\n")?;
    trial.define(&json!({ "apps": [node(trial, &json!({ "path": "web", "build": ["node", "build.js"] }), &json!({ "serve": serve() }))?] }))
}

fn node(trial: &Checkout, source: &Value, processes: &Value) -> io::Result<Value> {
    [("package.json", MANIFEST), ("pnpm-lock.yaml", LOCKFILE), ("server.js", SERVER)].into_iter().try_for_each(|(name, text)| trial.write(&format!("web/{name}"), text))?;
    Ok(json!({ "id": "app:web", "source": { "node": source }, "processes": processes }))
}

async fn reloaded(session: &Session, word: &str) -> Result<Option<String>, Box<dyn Error>> { until(async || Ok(page(session, DEVELOP).await.ok()), |answer| answer.as_deref() == Some(word)).await }

fn serve() -> Value { json!({ "entry": ["node", "server.js"], "port": 8080, "keep": { "ready": { "http": "/" }, "stop": { "within": "2s" } } }) }

fn shop(trial: &Checkout, build: &str) -> io::Result<Value> {
    let recipe = format!("FROM {BUSYBOX}\nARG ORIGIN\nCOPY . /shop\nRUN sh /shop/build.sh\nCMD [\"sh\", \"/shop/start.sh\"]\n");
    [("Dockerfile", recipe.as_str()), ("build.sh", build), ("start.sh", "exec httpd -f -p 8080 -h /shop")].into_iter().try_for_each(|(name, text)| trial.write(&format!("shop/{name}"), text))?;
    let web = json!({ "port": 8080, "keep": { "ready": { "http": "/", "within": "3s" }, "stop": { "signal": "KILL" } } });
    Ok(json!({ "id": "app:shop", "source": { "dockerfile": { "path": "shop/Dockerfile" } }, "processes": { "web": web } }))
}

fn update<'session>(session: &'session Session, component: &Address) -> Option<&'session Phase> { session.components.get(component)?.update.as_ref() }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DEFINITIONS]

#[tokio::test]
async fn a_definition_with_another_backend_name_starts_nothing_and_stops_nothing() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "renamed")?;
    let renamed = unique("other").parse::<Name>()?;
    let other = checkout(&renamed, &fs_err::canonicalize(trial.root.path())?);
    own(&trial.docker, &[Object::Labelled(&NAMESPACE.key(Label::Project), &other.name)])?;
    let apps = json!([printing("site", "open")]);
    trial.define(&json!({ "apps": apps }))?;
    let mut up = Up::start(&mut trial.engine(&["up"])?).await?;
    whole(&up.session)?;
    let running = trial.components().await?;

    trial.define(&json!({ "backend": renamed, "apps": apps }))?;
    let refused = up.reports.until(|session| session.settled && session.failure.is_some()).await?;
    assert_eq!(trial.components().await?, running, "beside {:?}", refused.failure);
    assert_eq!(trial.docker.project_containers(&other).await?, [], "containers of a backend with the new name");
    trial.define(&json!({ "apps": apps }))?;
    whole(&up.reports.until(|session| session.settled && session.failure.is_none()).await?)?;
    assert_eq!(trial.components().await?, running, "once the name is back");
    up.interrupted().await
}

#[tokio::test]
async fn a_file_that_the_definition_reads_outside_git_breaks_and_repairs_it_beside_what_serves() -> Result<(), Box<dyn Error>> {
    const READING: &str = "import { readFileSync } from 'node:fs';\nconst title = readFileSync('title.txt', 'utf8');\nif (title === '') throw new Error('no title');\n";
    let trial = Checkout::new(&local_docker().await?, "ignored")?;
    trial.define(&json!({ "apps": [printing("site", "<title>")] }))?;
    let definition = fs_err::read_to_string(trial.root.path().join("backend.ts"))?.replace(r#""<title>""#, "title");
    [(".gitignore", "title.txt\n"), ("title.txt", "open"), ("backend.ts", &format!("{READING}{definition}"))].into_iter().try_for_each(|(file, text)| trial.write(file, text))?;
    std::process::Command::new("git").args(["init", "--quiet"]).arg(trial.root.path()).status()?.exit_ok()?;
    let mut up = Up::start(&mut trial.engine(&["up"])?).await?;
    whole(&up.session)?;
    let running = trial.components().await?;

    trial.write("title.txt", "")?;
    let broken = up.reports.until(|session| session.settled && session.failure.is_some()).await?;
    assert_eq!(trial.components().await?, running, "beside {:?}", broken.failure);
    assert_eq!(page(&broken, SITE).await?, "open", "beside {:?}", broken.failure);
    trial.write("title.txt", "closed")?;
    let repaired = up.reports.until(|session| session.settled && session.failure.is_none()).await?;
    whole(&repaired)?;
    assert_eq!(page(&repaired, SITE).await?, "closed");
    up.interrupted().await
}

#[tokio::test]
async fn an_app_a_process_and_a_container_go_with_their_declaration_while_the_rest_serves_on() -> Result<(), Box<dyn Error>> {
    const EXTRA: &str = "app:site/process:extra";
    const SEARCH: &str = "container:search";
    let trial = Checkout::new(&local_docker().await?, "leaving")?;
    let (site, notes) = (printing("site", "open"), printing("notes", "beside"));
    let extra = json!({ "entry": ["tail", "-f", "/dev/null"], "keep": { "stop": { "signal": "KILL" } } });
    let wider = with(site.clone(), &json!({ "processes": { "web": httpd(), "extra": extra } }));
    let search = json!({ "id": SEARCH, "image": BUSYBOX, "command": ["httpd", "-f"], "keep": { "stop": { "signal": "KILL" } } });
    trial.define(&json!({ "apps": [wider, notes], "local": { "containers": [search] } }))?;
    let mut up = Up::start(&mut trial.engine(&["up"])?).await?;
    whole(&up.session)?;
    let running = async || Ok::<_, Box<dyn Error>>(trial.components().await?.into_keys().collect::<Vec<_>>());
    assert_eq!(running().await?, [NOTES, EXTRA, SITE, SEARCH]);

    trial.define(&json!({ "apps": [site] }))?;
    let alone = up.reports.edited(&up.session).await?;
    whole(&alone)?;
    assert_eq!(running().await?, [SITE], "what runs once the others left the definition");
    let reported = [NOTES, EXTRA, SEARCH].into_iter().filter(|workload| serving(&alone, workload).is_ok()).collect::<Vec<_>>();
    assert_eq!(reported, [""; 0], "what the session still calls serving");
    assert_eq!(serving(&alone, SITE)?, serving(&up.session, SITE)?, "the process that stayed");

    let own = with(httpd(), &json!({ "files": { "/srv/index.html": "from the process" } }));
    trial.define(&json!({ "apps": [with(site, &json!({ "processes": { "web": own } })), notes] }))?;
    let both = up.reports.edited(&alone).await?;
    whole(&both)?;
    assert_eq!(page(&both, NOTES).await?, "beside", "an app that came back");
    assert_eq!(page(&both, SITE).await?, "from the process", "a file of the process in place of the one of its app");
    up.interrupted().await
}

// --- [SOURCES]

#[tokio::test]
async fn an_edited_source_takes_over_without_an_image_or_a_refused_request_and_an_edited_lockfile_builds_one() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "sources")?;
    let develop = with(serve(), &json!({ "develop": ["node", "--watch", "server.js"] }));
    let write = |word: &str| trial.write("web/page.js", &format!("export const page = '{word}';\n"));
    write("first")?;
    trial.define(&json!({ "apps": [node(&trial, &json!({ "path": "web" }), &json!({ "serve": serve(), "develop": develop }))?] }))?;
    let replaced = |earlier: &Session, later: &Session| {
        let container = |session: &Session, process: &str| serving(session, process).ok().and_then(|serving| serving.container.clone());
        [SERVE, DEVELOP].into_iter().filter(|process| container(earlier, process) != container(later, process)).collect::<Vec<_>>()
    };
    let images = async || {
        let filters = [("reference".to_owned(), vec![format!("{NAMESPACE}/{}/*", trial.project.name)])].into();
        let listed = trial.docker.api().list_images(Some(ListImagesOptions { filters: Some(filters), ..ListImagesOptions::default() })).await?;
        Ok::<_, Box<dyn Error>>(listed.into_iter().map(|image| image.id).collect::<BTreeSet<_>>())
    };
    let mut up = trial.up().await?;
    whole(&up.session)?;
    let built = images().await?;

    let answering = async {
        let mut answers = BTreeSet::new();
        while !answers.contains("second") {
            answers.insert(page(&up.session, SERVE).await?);
        }
        Ok::<_, Box<dyn Error>>(answers)
    };
    let (answers, written) = tokio::join!(timeout(WITHIN, answering), async { write("second") });
    written?;
    let answers = answers.map_err(|_| "the address never answered with the edit")??;
    assert_eq!(answers, BTreeSet::from(["first", "second"].map(str::to_owned)), "what the address answered while the versions changed");
    let second = up.reports.edited(&up.session).await?;
    whole(&second)?;
    assert_eq!(replaced(&up.session, &second), [SERVE], "processes with another container after an edit");
    assert_eq!(reloaded(&second, "second").await?.as_deref(), Some("second"), "the development server");
    assert_eq!(images().await?, built, "images after an edit");

    trial.write("notes.txt", "beside")?;
    let beside = up.reports.edited(&second).await?;
    whole(&beside)?;
    assert_eq!(replaced(&second, &beside), [""; 0], "processes with another container after an edit outside the app");
    write("third")?;
    let third = up.reports.edited(&beside).await?;
    whole(&third)?;
    assert_eq!(page(&third, SERVE).await?, "third");
    assert_eq!(replaced(&beside, &third), [SERVE], "processes with another container after the next edit");
    assert_eq!(reloaded(&third, "third").await?.as_deref(), Some("third"), "the development server after the next edit");

    trial.write("web/pnpm-lock.yaml", &format!("{LOCKFILE}\n"))?;
    let installed = up.reports.edited(&third).await?;
    whole(&installed)?;
    assert_eq!(page(&installed, SERVE).await?, "third");
    assert!(!images().await?.is_subset(&built), "an edited lockfile builds no image");
    up.interrupted().await
}

#[tokio::test]
async fn an_edit_replaces_its_own_app_alone_and_an_undone_one_brings_back_what_served() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "edits")?;
    let absent = json!({ "sealedFile": { "file": "absent.age", "identity": { "file": "absent.identity" } } });
    trial.define(&json!({ "apps": [site(&trial, "first")?, printing("notes", "beside")], "secrets": { "suppliers": absent, "application": absent } }))?;
    let mut up = trial.up().await?;
    whole(&up.session).map_err(|failure| format!("apps that take nothing from the absent files of secrets: {failure}"))?;

    trial.write("public/index.html", "second")?;
    let second = up.reports.edited(&up.session).await?;
    whole(&second)?;
    assert_eq!(page(&second, SITE).await?, "second");
    let process = SITE.parse::<Address>()?;
    trial.write("public/index.html", "third")?;
    up.reports.until(|session| update(session, &process).is_some()).await?;
    trial.write("public/index.html", "second")?;
    let undone = up.reports.until(|session| session.settled && session.revision == second.revision).await?;
    whole(&undone)?;
    assert_eq!(page(&undone, SITE).await?, "second", "after an edit that was undone while its container started");
    assert_eq!(serving(&undone, NOTES)?, serving(&up.session, NOTES)?, "the app beside it");
    up.interrupted().await
}

#[tokio::test]
async fn a_source_that_does_not_compile_leaves_the_last_version_serving_until_one_that_does() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "compile")?;
    compiling(&trial)?;
    let artifacts = "app:web/artifacts".parse::<Address>()?;
    let mut up = trial.up().await?;
    whole(&up.session)?;
    let compiled = page(&up.session, SERVE).await?;

    trial.write("web/title.js", "export const title = ;\n")?;
    let refused = up.reports.until(|session| session.settled && matches!(update(session, &artifacts), Some(Phase::Failed { .. }))).await?;
    assert_matches!(update(&refused, &artifacts), Some(Phase::Failed { failure }) if failure.message.contains("title.js"), "the compiler names the file");
    assert_eq!(serving(&refused, SERVE)?, serving(&up.session, SERVE)?, "the version that compiled");
    assert_eq!(page(&refused, SERVE).await?, compiled, "its page");
    trial.write("web/title.js", "export const title = 'second';\n")?;
    let repaired = up.reports.edited(&refused).await?;
    whole(&repaired)?;
    assert_eq!(page(&repaired, SERVE).await?.split(' ').next(), Some("second"));
    up.interrupted().await
}

#[tokio::test]
async fn a_development_server_gets_an_edit_that_does_not_compile_for_the_process_beside_it() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "draft")?;
    let title = |word: &str| trial.write("web/title.js", &format!("export const title = '{word}';\n"));
    title("first")?;
    trial.write("web/build.js", &format!("{BUILD}if (title === 'draft') throw new Error('no page for a draft');\n"))?;
    trial.write("web/preview.js", "import { title } from './title.js';\nexport const page = title;\n")?;
    trial.write("web/develop.js", &SERVER.replace("./page.js", "./preview.js"))?;
    trial.write("web/migrate.js", "console.log('migrated');\n")?;
    let develop = with(serve(), &json!({ "develop": ["node", "--watch", "develop.js"] }));
    let migrate = json!({ "entry": ["node", "migrate.js"], "run": "release" });
    trial.define(&json!({ "apps": [node(&trial, &json!({ "path": "web", "build": ["node", "build.js"] }), &json!({ "serve": serve(), "develop": develop, "migrate": migrate }))?] }))?;
    let artifacts = "app:web/artifacts".parse::<Address>()?;
    let mut up = trial.up().await?;
    whole(&up.session)?;

    title("draft")?;
    let refused = up.reports.until(|session| session.settled && matches!(update(session, &artifacts), Some(Phase::Failed { .. }))).await?;
    assert_matches!(update(&refused, &artifacts), Some(Phase::Failed { failure }) if failure.message.contains("no page for a draft"), "{refused:?}");
    assert_eq!(reloaded(&refused, "draft").await?.as_deref(), Some("draft"), "the development server, whose release task does not build either");
    assert_eq!(serving(&refused, SERVE)?, serving(&up.session, SERVE)?, "the version that compiled");
    title("second")?;
    let repaired = up.reports.edited(&refused).await?;
    whole(&repaired)?;
    assert_eq!(page(&repaired, SERVE).await?.split(' ').next(), Some("second"));
    assert_eq!(reloaded(&repaired, "second").await?.as_deref(), Some("second"), "the development server after the repair");
    up.interrupted().await
}

#[tokio::test]
async fn a_build_runs_again_for_an_edit_of_the_inputs_it_declares_and_for_no_edit_beside_them() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "inputs")?;
    trial.write("shared/title.js", "export const title = 'first';\n")?;
    trial.write("web/build.js", &BUILD.replace("./title.js", "../shared/title.js"))?;
    trial.define(&json!({ "apps": [node(&trial, &json!({ "path": "web", "build": ["node", "build.js"], "inputs": ["shared"] }), &json!({ "serve": serve() }))?] }))?;
    let mut up = trial.up().await?;
    whole(&up.session)?;

    trial.write("notes.txt", "beside")?;
    let beside = up.reports.edited(&up.session).await?;
    whole(&beside)?;
    assert_eq!(serving(&beside, SERVE)?, serving(&up.session, SERVE)?, "the process after an edit that its build does not read");
    trial.write("shared/title.js", "export const title = 'second';\n")?;
    let edited = up.reports.edited(&beside).await?;
    whole(&edited)?;
    assert_eq!(page(&edited, SERVE).await?.split(' ').next(), Some("second"), "the page after an edit of a folder that its build names");
    up.interrupted().await
}

#[tokio::test]
async fn a_version_compiles_once_for_the_sessions_that_follow_each_other() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "once")?;
    compiling(&trial)?;
    let _session = trial.session_process().await?;
    let up = trial.up().await?;
    whole(&up.session)?;
    let compiled = page(&up.session, SERVE).await?;
    up.interrupted().await?;
    trial.closed().await?;
    let archives = EngineHome::User(trial.home.path()).path(Location::Revisions { project: &trial.project.name });
    assert_eq!(fs_err::read_dir(archives)?.count(), 0, "archives after the session");

    let next = trial.up().await?;
    assert_eq!(page(&next.session, SERVE).await?, compiled, "the ID that the compile of the first session drew");
    next.interrupted().await
}

#[tokio::test]
async fn a_development_server_gets_an_edit_once_the_release_task_of_its_app_has_run_for_it() -> Result<(), Box<dyn Error>> {
    const MIGRATE: &str = "import { writeFileSync } from 'node:fs';
import { title } from './title.js';
if (title === 'unplanned') throw new Error('no schema for this title');
writeFileSync('/runs/schema', title);
";
    const PAGE: &str = "import { readFileSync } from 'node:fs';
import { title } from './title.js';
export const page = `${title} on ${readFileSync('/runs/schema', 'utf8')}`;
";
    let trial = Checkout::new(&local_docker().await?, "schema")?;
    let title = |word: &str| format!("export const title = '{word}';\n");
    [("migrate.js", MIGRATE), ("page.js", PAGE), ("title.js", &title("first"))].into_iter().try_for_each(|(name, text)| trial.write(&format!("web/{name}"), text))?;
    let mounts = json!({ "mounts": { "/runs": "volume:runs" } });
    let develop = with(with(serve(), &json!({ "develop": ["node", "--watch", "server.js"] })), &mounts);
    let migrate = with(json!({ "entry": ["node", "migrate.js"], "run": "release" }), &mounts);
    let web = node(&trial, &json!({ "path": "web" }), &json!({ "develop": develop, "migrate": migrate }))?;
    trial.define(&json!({ "apps": [web], "local": { "volumes": [{ "id": "volume:runs" }] } }))?;
    let task = "app:web/process:migrate".parse::<Address>()?;
    let mut up = trial.up().await?;
    whole(&up.session)?;
    assert_eq!(page(&up.session, DEVELOP).await?, "first on first");

    trial.write("web/title.js", &title("unplanned"))?;
    let refused = up.reports.until(|session| session.settled && matches!(update(session, &task), Some(Phase::Failed { .. }))).await?;
    let server = serving(&refused, DEVELOP)?.container.as_deref().ok_or("the session names no container")?;
    let reading = ExecConfig { cmd: Some(["cat", "title.js"].map(str::to_owned).into()), ..ExecConfig::default() };
    assert_eq!(String::from_utf8(trial.docker.output(server, reading).await?)?, title("first"), "what the server has of an edit whose release task failed");
    assert_eq!(page(&refused, DEVELOP).await?, "first on first", "beside the release task that failed");
    trial.write("web/title.js", &title("second"))?;
    let answer = until(async || Ok(page(&refused, DEVELOP).await.ok()), |answer| answer.as_ref().is_some_and(|answer| answer != "first on first")).await?;
    assert_eq!(answer.as_deref(), Some("second on second"), "the next answer of the server");
    whole(&up.reports.edited(&refused).await?)?;
    up.interrupted().await
}

// --- [FAILURES]

#[tokio::test]
async fn an_app_waits_for_one_that_does_not_build_and_starts_once_it_does() -> Result<(), Box<dyn Error>> {
    const CALLER: &str = "app:caller/process:web";
    let trial = Checkout::new(&local_docker().await?, "waiting")?;
    let caller = with(printing("caller", "called"), &json!({ "processes": { "web": with(httpd(), &json!({ "after": [SHOP] })) } }));
    trial.define(&json!({ "apps": [shop(&trial, "exit 1")?, caller, printing("notes", "beside")] }))?;
    let (artifacts, waiting, awaited) = (SHOP_IMAGE.parse::<Address>()?, CALLER.parse::<Address>()?, Producer::from(SHOP.parse::<Address>()?));
    let mut up = trial.up().await?;
    assert_matches!(update(&up.session, &artifacts), Some(Phase::Failed { .. }), "{:?}", up.session);
    assert_matches!(update(&up.session, &waiting), Some(Phase::Withheld { needs }) if needs.keys().eq([&awaited]), "{:?}", up.session);
    assert_eq!(page(&up.session, NOTES).await?, "beside");

    trial.write("shop/build.sh", "echo repaired > /shop/index.html")?;
    let repaired = up.reports.edited(&up.session).await?;
    whole(&repaired)?;
    assert_eq!(page(&repaired, SHOP).await?, "repaired\n");
    assert_eq!(page(&repaired, CALLER).await?, "called");
    up.interrupted().await
}

#[tokio::test]
async fn a_build_reads_the_address_of_its_app_and_a_wrong_argument_holds_back_no_edit_beside_it() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "argument")?;
    let (shop, site) = (shop(&trial, "printf %s \"$ORIGIN\" > /shop/index.html")?, site(&trial, "first")?);
    let define = |origin: &str| {
        let env = json!({ "ORIGIN": { "output": { "from": origin, "field": "publicUrl" } } });
        let shop = with(shop.clone(), &json!({ "source": { "dockerfile": { "path": "shop/Dockerfile", "env": env } } }));
        trial.define(&json!({ "apps": [shop, site, printing("notes", "idle")] }))
    };
    define(SHOP)?;
    let mut up = Up::start(&mut trial.engine(&["up", "app:shop", "app:site"])?).await?;
    whole(&up.session)?;
    let origin = page(&up.session, SHOP).await?;
    let port = serving(&up.session, SHOP)?.ports.first().map(|published| published.host.port());
    assert_eq!(origin.parse::<Url>()?.port(), port, "the address that the first build of the checkout read: {origin}");

    define(NOTES)?;
    let artifacts = SHOP_IMAGE.parse::<Address>()?;
    let wrong = up.reports.edited(&up.session).await?;
    assert_matches!((&wrong.failure, update(&wrong, &artifacts)), (None, Some(Phase::Failed { .. })), "a process that does not run: {wrong:?}");
    trial.write("public/index.html", "second")?;
    let beside = up.reports.edited(&wrong).await?;
    assert_eq!(page(&beside, SITE).await?, "second");
    assert_eq!(serving(&beside, SHOP)?, serving(&up.session, SHOP)?, "the last version of the app with the wrong argument");
    assert_eq!(page(&beside, SHOP).await?, origin, "its page");
    up.interrupted().await
}

#[rstest]
#[case::a_build_that_never_ends("shop/build.sh", "echo second > /shop/index.html", SHOP_IMAGE, |phase: &Phase| matches!(phase, Phase::Preparing))]
#[case::a_program_that_never_answers("shop/start.sh", "echo second > /shop/index.html; exec httpd -f -p 8080 -h /shop", SHOP, |phase: &Phase| matches!(phase, Phase::Failed { .. }))]
#[tokio::test]
async fn a_version_that_cannot_serve_leaves_the_earlier_one_and_gives_way_to_the_next_edit(
    #[case] script: &str,
    #[case] repaired: &str,
    #[case] component: &str,
    #[case] is_stuck: fn(&Phase) -> bool,
) -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "stuck")?;
    trial.define(&json!({ "apps": [shop(&trial, "echo first > /shop/index.html")?] }))?;
    let (artifacts, component) = (SHOP_IMAGE.parse::<Address>()?, component.parse::<Address>()?);
    let mut up = trial.up().await?;
    whole(&up.session)?;

    trial.write(script, HANGS)?;
    let stuck = up.reports.until(|session| session.revision != up.session.revision && update(session, &component).is_some_and(is_stuck)).await?;
    assert_eq!(serving(&stuck, SHOP)?, serving(&up.session, SHOP)?, "the earlier version");
    assert_eq!(page(&stuck, SHOP).await?, "first\n", "its page");
    trial.write(script, repaired)?;
    let next = up.reports.edited(&stuck).await?;
    whole(&next)?;
    assert_eq!(page(&next, SHOP).await?, "second\n");

    trial.write("shop/build.sh", HANGS)?;
    up.reports.until(|session| session.revision != next.revision && matches!(update(session, &artifacts), Some(Phase::Preparing))).await?;
    up.interrupted().await
}

#[tokio::test]
async fn a_process_that_ends_is_reported_with_its_last_lines_and_serves_again_at_its_address() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "ends")?;
    let entry = ["sh", "-c", "trap 'echo out of paper; exit 3' TERM; httpd -f -p 8080 -h /srv & wait"];
    let processes = json!({ "web": { "entry": entry, "port": 8080 }, "migrate": { "entry": ["true"], "run": "release", "inputs": ["migrations"] } });
    trial.define(&json!({ "apps": [with(printing("shop", "open"), &json!({ "processes": processes }))] }))?;
    trial.write("migrations/1.sql", "select 1;")?;
    let mut up = trial.up().await?;
    whole(&up.session)?;
    let (first, process) = (serving(&up.session, SHOP)?, SHOP.parse::<Address>()?);
    let container = first.container.as_deref().ok_or("the session names no container")?;
    let has_ended = |session: &Session| matches!(session.components.get(&process).map(|component| &component.current), Some(Current::Exited { output, .. }) if !output.is_empty());

    let crash = ["sh", "-c", "(sleep 0.2; kill 1) > /dev/null 2>&1 &"].map(str::to_owned);
    trial.docker.output(container, ExecConfig { cmd: Some(crash.into()), ..ExecConfig::default() }).await?;
    let crashed = up.reports.until(has_ended).await?;
    assert_matches!(
        crashed.components.get(&process).map(|component| (&component.current, &component.update)),
        Some((Current::Exited { status: Some(3), output, .. }, None)) if output.last().is_some_and(|line| line == "out of paper"),
        "{crashed:?}"
    );
    let returned = up.reports.until(|session| serving(session, SHOP).is_ok_and(|serving| serving.restarts == 1)).await?;
    assert_eq!(serving(&returned, SHOP)?.ports, first.ports, "after Docker started it again");
    assert_eq!(page(&returned, SHOP).await?, "open", "after Docker started it again");

    trial.docker.stop(container).await?;
    let stopped = up.reports.until(has_ended).await?;
    trial.write("migrations/2.sql", "select 2;")?;
    let edited = up.reports.edited(&stopped).await?;
    whole(&edited)?;
    assert_eq!(serving(&edited, SHOP)?.ports, first.ports, "after an edit that found it stopped");
    assert_eq!(page(&edited, SHOP).await?, "open", "after an edit that found it stopped");

    let current = serving(&edited, SHOP)?.container.as_deref().ok_or("the session names no container")?;
    trial.docker.remove(current).await?;
    let replaced = up.reports.until(|session| session.settled && serving(session, SHOP).is_ok_and(|serving| serving.container.as_deref() != Some(current))).await?;
    assert_eq!(serving(&replaced, SHOP)?.ports, first.ports, "after somebody else removed it");
    assert_eq!(page(&replaced, SHOP).await?, "open", "after somebody else removed it");
    up.interrupted().await
}

#[tokio::test]
async fn a_release_task_runs_again_for_an_edit_of_its_own_inputs_alone() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "inputs")?;
    let mounts = json!({ "/runs": "volume:runs" });
    let web = with(httpd(), &json!({ "entry": ["httpd", "-f", "-p", "8080", "-h", "/runs"], "mounts": mounts }));
    let migrate = json!({ "entry": ["sh", "-c", "echo ran >> /runs/index.html"], "run": "release", "inputs": ["migrations"], "mounts": mounts });
    let shop = json!({ "id": "app:shop", "source": { "image": { "reference": BUSYBOX } }, "processes": { "web": web, "migrate": migrate } });
    trial.define(&json!({ "apps": [shop], "local": { "volumes": [{ "id": "volume:runs" }] } }))?;
    trial.write("migrations/1.sql", "select 1;")?;
    let mut up = trial.up().await?;
    whole(&up.session)?;
    assert_eq!(page(&up.session, SHOP).await?, "ran\n");

    trial.write("notes.txt", "beside")?;
    let beside = up.reports.edited(&up.session).await?;
    whole(&beside)?;
    assert_eq!(page(&beside, SHOP).await?, "ran\n", "after an edit beside its inputs");
    trial.write("migrations/2.sql", "select 2;")?;
    let migrated = up.reports.edited(&beside).await?;
    whole(&migrated)?;
    assert_eq!(page(&migrated, SHOP).await?, "ran\nran\n", "after a new input");
    up.interrupted().await
}
