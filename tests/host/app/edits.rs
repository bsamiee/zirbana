use core::assert_matches;
use core::error::Error;
use std::collections::BTreeSet;
use std::io;

use bollard::query_parameters::ListImagesOptions;
use rustix::fs::{CWD, Mode, mkfifoat};
use tokio::net::unix::pipe::OpenOptions;
use tokio::time::timeout;
use url::Url;
use zirbana::names::Name;
use zirbana::reference::{Address, Producer};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{
    App, Backend, Dockerfile, Lifecycle, Node, Process, ProcessHandle, ProcessRun, Ready, SealedFileIdentity, SecretSources, Stop, app, backend, dockerfile, granted, image, local, node, sealed_file,
    volume,
};
use zirbana_deployment::host::ownership::{NAMESPACE, checkout};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::{Current, Phase, Session};
use zirbana_docker::Label;
use zirbana_docker_tests::Object;

use crate::support::checkout::{Checkout, Up, container, module, page, served, serving, whole};
use crate::support::containers::Containers;
use crate::support::fixtures::{settles, until};
use crate::support::programs::{file_server, httpd, idle, idle_container, kill_on_stop, site};
use crate::support::{BUSYBOX, WITHIN, own, unique};

// --- [VALUES] --------------------------------------------------------------------------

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

fn web(trial: &Checkout, source: Node) -> io::Result<App> {
    [("package.json", MANIFEST), ("pnpm-lock.yaml", LOCKFILE), ("server.js", SERVER)].into_iter().try_for_each(|(name, text)| trial.write(&format!("web/{name}"), text))?;
    Ok(app("web", source))
}

fn serve() -> Process { Process::new().entry(["node", "server.js"]).port(8080).keep(Lifecycle::new().ready(Ready::http("/")).stop(Stop::new().within("2s"))) }

fn develop(program: &str) -> Process { serve().develop(["node", "--watch", program]) }

fn recipe(trial: &Checkout, build: &str) -> io::Result<Dockerfile> {
    let recipe = format!("FROM {BUSYBOX}\nARG ORIGIN\nCOPY . /shop\nRUN sh /shop/build.sh\nCMD [\"sh\", \"/shop/start.sh\"]\n");
    [("Dockerfile", recipe.as_str()), ("build.sh", build), ("start.sh", "exec httpd -f -p 8080 -h /shop")].into_iter().try_for_each(|(name, text)| trial.write(&format!("shop/{name}"), text))?;
    Ok(dockerfile("shop/Dockerfile"))
}

fn built(source: &Dockerfile) -> App { app("shop", source).processes("web", Process::new().port(8080).keep(kill_on_stop().ready(Ready::http("/").within("3s")))) }

// --- [OBSERVATIONS]

fn artifacts(app: &App) -> String { format!("{}/artifacts", app.address()) }

fn update<'session>(session: &'session Session, component: &str) -> Option<&'session Phase> { session.components.get(&component.parse::<Address>().ok()?)?.update.as_ref() }

fn has_failed(session: &Session, component: &str) -> bool { matches!(update(session, component), Some(Phase::Failed { .. })) }

async fn reloads(session: &Session, server: &ProcessHandle<String>, page_of_edit: &str) -> Outcome {
    settles(async || Ok(page(session, server).await.unwrap_or_default()), page_of_edit, "the development server").await
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DEFINITIONS]

#[tokio::test]
async fn a_definition_that_breaks_or_takes_another_name_leaves_what_serves_until_it_is_right_again() -> Outcome {
    const READING: &str = "import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
const title = readFileSync('title.txt', 'utf8');
if (title === '') throw new Error('no title');
execFileSync('sh', ['-c', 'test ! -p ../gate || cat ../gate']);
";
    let (trial, renamed, site) = (Checkout::new("broken").await?, unique("other").parse::<Name>()?, site("site", "<title>"));
    let other = checkout(&renamed, &fs_err::canonicalize(trial.root.path())?);
    own(&trial.docker, &[Object::Labelled(&NAMESPACE.key(Label::Project), &other.name)])?;
    let declare = |backend: Backend| {
        let document = module(&backend.apps(&site).document()?);
        trial.write("backend.ts", &format!("{READING}{}", document.replace(r#""<title>""#, "title")))
    };
    [(".gitignore", "title.txt\n"), ("title.txt", "open")].into_iter().try_for_each(|(file, text)| trial.write(file, text))?;
    trial.track()?;
    declare(trial.backend())?;
    let mut up = trial.up().await?;
    let running = trial.docker.components().await?;

    trial.write("title.txt", "")?;
    let broken = up.until(|session| session.settled && session.failure.is_some()).await?;
    assert_eq!((trial.docker.components().await?, page(&broken, &site).await?.as_str()), (running, "open"), "beside {:?}", broken.failure);
    trial.write("title.txt", "closed")?;
    let repaired = up.until(|session| session.settled && session.failure.is_none()).await?;
    whole(&repaired)?;
    assert_eq!(page(&repaired, &site).await?, "closed", "after an edit of a file outside Git that the definition reads");

    let (gate, repository) = (trial.path("gate"), fs_err::read_to_string(trial.root.path().join(".git/config"))?);
    mkfifoat(CWD, &gate, Mode::RUSR | Mode::WUSR)?;
    trial.write("title.txt", "read twice")?;
    let reading = until(async || Ok(OpenOptions::new().open_sender(&gate).ok()), Option::is_some).await?.ok_or("nothing evaluates the definition after the edit")?;
    trial.write(".git/config", "[")?;
    let unreadable = up.until(|session| session.settled && session.failure.is_some()).await?;
    assert_eq!(page(&unreadable, &site).await?, "closed", "beside {:?}", unreadable.failure);
    fs_err::remove_file(gate)?;
    drop(reading);
    trial.write(".git/config", &repository)?;
    let read = up.until(|session| session.settled && session.failure.is_none()).await?;
    assert_eq!(page(&read, &site).await?, "read twice", "an edit whose first reading ended with a repository that nobody could open");

    let running = trial.docker.components().await?;
    declare(backend(renamed.to_string()))?;
    let refused = up.until(|session| session.settled && session.failure.is_some()).await?;
    assert_eq!(trial.docker.components().await?, running, "beside {:?}", refused.failure);
    assert_eq!(Containers::of(&trial.docker, &other).summaries().await?, [], "containers of a backend with the new name");
    declare(trial.backend())?;
    whole(&up.until(|session| session.settled && session.failure.is_none()).await?)?;
    assert_eq!(trial.docker.components().await?, running, "once the name is back");

    up.interrupted().await?;
    let again = trial.up().await?;
    assert_eq!(trial.docker.components().await?, running, "containers after `up` ended and started again within its grace period");
    again.interrupted().await
}

#[tokio::test]
async fn an_app_a_process_and_a_container_go_with_their_declaration_while_the_rest_serves_on() -> Outcome {
    let trial = Checkout::new("leaving").await?;
    let (open, notes, search) = (site("site", "open"), site("notes", "beside"), idle_container("search"));
    let wider = open.clone().processes("extra", idle());
    let [web, extra, beside] = [wider.select("web"), wider.select("extra"), notes.select("web")].map(|process| process.address());
    trial.declare(&trial.backend().apps([&wider, &notes]).local(local().containers(&search)))?;
    let mut up = trial.up().await?;
    assert_eq!(trial.docker.addresses().await?, [beside, extra, web.clone(), search.address()]);

    trial.declare(&trial.backend().apps(&open))?;
    let alone = up.edited().await?;
    assert_eq!(trial.docker.addresses().await?, [web], "what runs once the others left the definition");
    let reported = alone.components.iter().filter(|(_, component)| matches!(component.current, Current::Serving(_))).map(|(address, _)| address.to_string()).collect::<Vec<_>>();
    assert_eq!(reported, trial.docker.addresses().await?, "what the session still calls serving");
    assert_eq!(serving(&alone, &open)?, serving(&up.session, &open)?, "the process that stayed");

    let own = file_server("/srv").files("/srv/index.html", "from the process");
    trial.declare(&trial.backend().apps([app("site", image(BUSYBOX)).files("/srv/index.html", "from the app").processes("web", own), notes.clone()]))?;
    let both = up.edited().await?;
    assert_eq!(page(&both, &notes).await?, "beside", "an app that came back");
    assert_eq!(page(&both, &open).await?, "from the process", "a file of the process in place of the one of its app");
    up.interrupted().await
}

// --- [SOURCES]

#[tokio::test]
async fn an_edited_source_takes_over_without_an_image_or_a_refused_request_and_an_edited_lockfile_builds_one() -> Outcome {
    let trial = Checkout::new("sources").await?;
    let write = |word: &str| trial.write("web/page.js", &format!("export const page = '{word}';\n"));
    write("first")?;
    let web = web(&trial, node("web"))?.processes("serve", serve()).processes("develop", develop("server.js"));
    trial.declare(&trial.backend().apps(&web))?;
    let [server, watched] = ["serve", "develop"].map(|process| web.select(process));
    let replaced = |earlier: &Session, later: &Session| [&server, &watched].map(|process| container(earlier, process).ok() != container(later, process).ok());
    let images = async || -> Outcome<BTreeSet<String>> {
        let filters = Some([("reference".to_owned(), vec![format!("{NAMESPACE}/{}/*", trial.project.name)])].into());
        let listed = trial.docker.api().list_images(Some(ListImagesOptions { filters, ..ListImagesOptions::default() })).await?;
        Ok(listed.into_iter().map(|image| image.id).collect())
    };
    let mut up = trial.up().await?;
    let built = images().await?;

    let answering = async {
        let mut answers = BTreeSet::new();
        while !answers.contains("second") {
            answers.insert(page(&up.session, &server).await?);
        }
        Ok::<_, Box<dyn Error>>(answers)
    };
    let (answers, written) = tokio::join!(timeout(WITHIN, answering), async { write("second") });
    written?;
    let answers = answers.map_err(|_| "the address never answered with the edit")??;
    assert_eq!(answers, BTreeSet::from(["first", "second"].map(str::to_owned)), "what the address answered while the versions changed");
    let second = up.edited().await?;
    assert_eq!(replaced(&up.session, &second), [true, false], "whether the server and the one that watches its files have another container after an edit");
    reloads(&second, &watched, "second").await?;
    assert_eq!(images().await?, built, "images after an edit");

    trial.write("notes.txt", "beside")?;
    let beside = up.edited().await?;
    assert_eq!(replaced(&second, &beside), [false; 2], "after an edit outside the app");
    write("third")?;
    let third = up.edited().await?;
    assert_eq!(page(&third, &server).await?, "third");
    assert_eq!(replaced(&beside, &third), [true, false], "after the next edit");
    reloads(&third, &watched, "third").await?;

    trial.write("web/pnpm-lock.yaml", &format!("{LOCKFILE}\n"))?;
    assert_eq!(page(&up.edited().await?, &server).await?, "third");
    assert!(!images().await?.is_subset(&built), "an edited lockfile builds no image");
    up.interrupted().await
}

#[tokio::test]
async fn an_edit_replaces_its_own_app_alone_goes_when_it_is_undone_and_waits_for_no_wrong_argument_of_another_build() -> Outcome {
    let (trial, absent) = (Checkout::new("edits").await?, sealed_file("absent.age", SealedFileIdentity::file("absent.identity")));
    let (secrets, recipe) = (SecretSources::new().suppliers(&absent).application(&absent), recipe(&trial, "printf %s \"$ORIGIN\" > /shop/index.html")?);
    let (shop, site, notes) = (built(&recipe), trial.static_site("first")?, site("notes", "idle"));
    let declare = |origin: &App| {
        let origin = granted::process(origin.select("web").address()).public_url();
        trial.declare(&trial.backend().apps([built(&recipe.clone().env("ORIGIN", origin)), site.clone(), notes.clone()]).secrets(secrets.clone()))
    };
    declare(&shop)?;
    let started = Up::start(&mut trial.engine(&["up", &shop.address(), &site.address()])).await;
    let mut up = started.map_err(|failure| format!("apps that take nothing from the absent files of secrets: {failure}"))?;
    let origin = page(&up.session, &shop).await?;
    assert_eq!(origin.parse::<Url>()?.port(), Some(served(&up.session, &shop)?.port()), "the address that the first build of the checkout read: {origin}");

    trial.write("public/index.html", "second")?;
    let second = up.edited().await?;
    assert_eq!(page(&second, &site).await?, "second");
    trial.write("public/index.html", "third")?;
    up.until(|session| update(session, &site.select("web").address()).is_some()).await?;
    trial.write("public/index.html", "second")?;
    let undone = up.until(|session| session.settled && session.revision == second.revision).await?;
    whole(&undone)?;
    assert_eq!(page(&undone, &site).await?, "second", "after an edit that was undone while its container started");

    declare(&notes)?;
    let wrong = up.settled().await?;
    assert_matches!((&wrong.failure, update(&wrong, &artifacts(&shop))), (None, Some(Phase::Failed { .. })), "a process that does not run: {wrong:?}");
    trial.write("public/index.html", "fourth")?;
    let beside = up.settled().await?;
    assert_eq!(page(&beside, &site).await?, "fourth");
    assert_eq!((serving(&beside, &shop)?, page(&beside, &shop).await?), (serving(&up.session, &shop)?, origin), "the version of the other app that built last, and its page");
    up.interrupted().await
}

#[tokio::test]
async fn a_source_that_does_not_compile_leaves_the_last_version_serving_beside_a_development_server_that_gets_it() -> Outcome {
    let trial = Checkout::new("draft").await?;
    let title = |word: &str| trial.write("web/title.js", &format!("export const title = '{word}';\n"));
    title("first")?;
    trial.write("web/build.js", &format!("{BUILD}if (title === 'draft') throw new Error('no page for a draft');\n"))?;
    trial.write("web/preview.js", "import { title } from './title.js';\nexport const page = title;\n")?;
    trial.write("web/develop.js", &SERVER.replace("./page.js", "./preview.js"))?;
    trial.write("web/migrate.js", "console.log('migrated');\n")?;
    let migrate = Process::new().entry(["node", "migrate.js"]).run(ProcessRun::release());
    let web = web(&trial, node("web").build(["node", "build.js"]))?.processes("serve", serve()).processes("develop", develop("develop.js")).processes("migrate", migrate);
    trial.declare(&trial.backend().apps(&web))?;
    let (artifacts, server, watched) = (artifacts(&web), web.select("serve"), web.select("develop"));
    let mut up = trial.up().await?;
    let compiled = page(&up.session, &server).await?;

    title("draft")?;
    let refused = up.until(|session| session.settled && has_failed(session, &artifacts)).await?;
    assert_matches!(update(&refused, &artifacts), Some(Phase::Failed { failure }) if failure.message.contains("no page for a draft"), "{refused:?}");
    reloads(&refused, &watched, "draft").await?;
    assert_eq!((serving(&refused, &server)?, page(&refused, &server).await?), (serving(&up.session, &server)?, compiled), "the version that compiled, and its page");
    title("second")?;
    let repaired = up.edited().await?;
    assert_eq!(page(&repaired, &server).await?.split(' ').next(), Some("second"));
    reloads(&repaired, &watched, "second").await?;
    up.interrupted().await
}

#[tokio::test]
async fn a_build_and_a_release_task_run_again_for_an_edit_of_their_own_inputs_and_no_build_for_the_next_session() -> Outcome {
    let (trial, runs) = (Checkout::new("inputs").await?, volume("runs"));
    trial.write("shared/title.js", "export const title = 'first';\n")?;
    trial.write("web/build.js", &BUILD.replace("./title.js", "../shared/title.js"))?;
    trial.write("migrations/1.sql", "select 1;")?;
    let web = web(&trial, node("web").build(["node", "build.js"]).inputs("shared"))?.processes("serve", serve());
    let shop = app("shop", image(BUSYBOX))
        .processes("web", file_server("/runs").mounts("/runs", &runs))
        .processes("migrate", Process::new().entry(["sh", "-c", "echo ran >> /runs/index.html"]).run(ProcessRun::release()).inputs("migrations").mounts("/runs", &runs));
    trial.declare(&trial.backend().apps([&web, &shop]).local(local().volumes(&runs)))?;
    let _session = trial.session_process().await?;
    let mut up = trial.up().await?;
    let pages = async |session: &Session| -> Outcome<[String; 2]> { Ok([page(session, &web).await?, page(session, shop.select("web")).await?]) };
    let [first, ran] = pages(&up.session).await?;
    assert_eq!(ran, "ran\n");

    trial.write("notes.txt", "beside")?;
    assert_eq!(pages(&up.edited().await?).await?, [first, ran.clone()], "after an edit beside the inputs of both");
    trial.write("shared/title.js", "export const title = 'second';\n")?;
    let [second, still] = pages(&up.edited().await?).await?;
    assert_eq!((second.split(' ').next(), &still), (Some("second"), &ran), "after an edit of a folder that the build names");
    trial.write("migrations/2.sql", "select 2;")?;
    assert_eq!(pages(&up.edited().await?).await?, [second.clone(), "ran\nran\n".to_owned()], "after a new input of the task");

    up.interrupted().await?;
    trial.closed().await?;
    let archives = EngineHome::User(trial.home.path()).path(Location::Revisions { project: &trial.project.name });
    assert_eq!(fs_err::read_dir(archives)?.count(), 0, "archives after the session");
    let next = trial.up().await?;
    assert_eq!(page(&next.session, &web).await?, second, "the ID that the last compile of the first session drew");
    next.interrupted().await
}

#[tokio::test]
async fn a_development_server_gets_an_edit_once_the_release_task_of_its_app_has_run_for_it() -> Outcome {
    const MIGRATE: &str = "import { writeFileSync } from 'node:fs';
import { title } from './title.js';
if (title === 'unplanned') throw new Error('no schema for this title');
writeFileSync('/runs/schema', title);
";
    const PAGE: &str = "import { readFileSync } from 'node:fs';
import { title } from './title.js';
export const page = `${title} on ${readFileSync('/runs/schema', 'utf8')}`;
";
    let (trial, runs) = (Checkout::new("schema").await?, volume("runs"));
    let title = |word: &str| format!("export const title = '{word}';\n");
    [("migrate.js", MIGRATE), ("page.js", PAGE), ("title.js", &title("first"))].into_iter().try_for_each(|(name, text)| trial.write(&format!("web/{name}"), text))?;
    let migrate = Process::new().entry(["node", "migrate.js"]).run(ProcessRun::release()).mounts("/runs", &runs);
    let web = web(&trial, node("web"))?.processes("develop", develop("server.js").mounts("/runs", &runs)).processes("migrate", migrate);
    trial.declare(&trial.backend().apps(&web).local(local().volumes(&runs)))?;
    let (server, task) = (web.select("develop"), web.select("migrate").address());
    let mut up = trial.up().await?;
    assert_eq!(page(&up.session, &server).await?, "first on first");

    trial.write("web/title.js", &title("unplanned"))?;
    let refused = up.until(|session| session.settled && has_failed(session, &task)).await?;
    assert_eq!(trial.docker.run(container(&refused, &server)?, &["cat", "title.js"]).await?, title("first"), "what the server has of an edit whose release task failed");
    assert_eq!(page(&refused, &server).await?, "first on first", "beside the release task that failed");
    trial.write("web/title.js", &title("second"))?;
    let answer = until(async || Ok(page(&refused, &server).await.ok()), |answer| answer.as_ref().is_some_and(|answer| answer != "first on first")).await?;
    assert_eq!(answer.as_deref(), Some("second on second"), "the next answer of the server");
    up.edited().await?;
    up.interrupted().await
}

// --- [FAILURES]

#[tokio::test]
async fn a_version_that_cannot_build_or_serve_leaves_what_served_and_gives_way_to_the_next_edit() -> Outcome {
    let trial = Checkout::new("stuck").await?;
    let (shop, notes) = (built(&recipe(&trial, "exit 1")?), site("notes", "beside"));
    let caller = app("caller", image(BUSYBOX)).processes("web", httpd("called").port(8080).after(&shop));
    trial.declare(&trial.backend().apps([&shop, &caller, &notes]))?;
    let (artifacts, process, waiting) = (artifacts(&shop), shop.select("web").address(), caller.select("web").address());
    let awaited = Producer::from(process.parse::<Address>()?);
    let mut up = Up::open(&mut trial.engine(&["up"])).await?;
    assert!(has_failed(&up.session, &artifacts), "{:?}", up.session);
    assert_matches!(update(&up.session, &waiting), Some(Phase::Withheld { needs }) if needs.keys().eq([&awaited]), "{:?}", up.session);
    assert_eq!(page(&up.session, &notes).await?, "beside");

    trial.write("shop/build.sh", "echo first > /shop/index.html")?;
    let mut last = up.edited().await?;
    assert_eq!([page(&last, &shop).await?, page(&last, &caller).await?], ["first\n", "called"], "once it builds");
    let is_building = |session: &Session| matches!(update(session, &artifacts), Some(Phase::Preparing));
    let never_answers = |session: &Session| has_failed(session, &process);
    let endless: [(&str, &str, &str, &dyn Fn(&Session) -> bool); 2] =
        [("shop/build.sh", "echo second > /shop/index.html", "second\n", &is_building), ("shop/start.sh", "echo third > /shop/index.html; exec httpd -f -p 8080 -h /shop", "third\n", &never_answers)];
    for (script, repaired, next, is_stuck) in endless {
        let former = page(&last, &shop).await?;
        trial.write(script, HANGS)?;
        let stuck = up.until(|session| session.revision != last.revision && is_stuck(session)).await?;
        assert_eq!((serving(&stuck, &shop)?, page(&stuck, &shop).await?), (serving(&last, &shop)?, former), "the earlier version and its page, while {script} never ends");
        trial.write(script, repaired)?;
        last = up.edited().await?;
        assert_eq!(page(&last, &shop).await?, next, "after the repair of {script}");
    }

    trial.write("shop/build.sh", HANGS)?;
    up.until(|session| session.revision != last.revision && is_building(session)).await?;
    up.interrupted().await
}

#[tokio::test]
async fn a_process_that_ends_is_reported_with_its_last_lines_and_serves_again_at_its_address() -> Outcome {
    let trial = Checkout::new("ends").await?;
    let web = Process::new().entry(["sh", "-c", "trap 'echo out of paper; exit 3' TERM; httpd -f -p 8080 -h /srv & wait"]).port(8080);
    let migrate = Process::new().entry(["true"]).run(ProcessRun::release()).inputs("migrations");
    let shop = app("shop", image(BUSYBOX)).files("/srv/index.html", "open").processes("web", web).processes("migrate", migrate);
    trial.declare(&trial.backend().apps(&shop))?;
    trial.write("migrations/1.sql", "select 1;")?;
    let mut up = trial.up().await?;
    let (session, web) = (up.session.clone(), shop.select("web"));
    let process = web.address().parse::<Address>()?;
    let first = container(&session, &web)?;
    let answers = async |after: &Session, event: &str| -> Outcome {
        assert_eq!((&serving(after, &web)?.ports, page(after, &web).await?.as_str()), (&serving(&session, &web)?.ports, "open"), "after {event}");
        Ok(())
    };
    let has_ended = |session: &Session| matches!(session.components.get(&process).map(|component| &component.current), Some(Current::Exited { output, .. }) if !output.is_empty());

    trial.docker.run(first, &["sh", "-c", "(sleep 0.2; kill 1) > /dev/null 2>&1 &"]).await?;
    let crashed = up.until(has_ended).await?;
    assert_matches!(
        crashed.components.get(&process).map(|component| (&component.current, &component.update)),
        Some((Current::Exited { status: Some(3), output, .. }, None)) if output.last().is_some_and(|line| line == "out of paper"),
        "{crashed:?}"
    );
    answers(&up.until(|session| serving(session, &web).is_ok_and(|serving| serving.restarts == 1)).await?, "Docker started it again").await?;

    trial.docker.stop(first).await?;
    up.until(has_ended).await?;
    trial.write("migrations/2.sql", "select 2;")?;
    let edited = up.edited().await?;
    answers(&edited, "an edit that found it stopped").await?;

    let current = container(&edited, &web)?;
    trial.docker.remove(current).await?;
    answers(&up.until(|session| session.settled && container(session, &web).is_ok_and(|container| container != current)).await?, "somebody else removed it").await?;
    up.interrupted().await
}
