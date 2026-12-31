use core::assert_matches;
use core::error::Error;
use core::future::pending;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::VolumeCreateRequest;
use bollard::query_parameters::{EventsOptions, ListImagesOptions, RemoveVolumeOptions};
use futures::TryStreamExt;
use jiff::Timestamp;
use rustix::fs::{CWD, Mode, mkfifoat};
use tokio::net::unix::pipe::OpenOptions;
use tokio::time::timeout;
use url::Url;
use zirbana::names::Name;
use zirbana::reference::{Address, Producer};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{App, Backend, Lifecycle, Process, ProcessRun, Ready, SealedFileIdentity, SecretSources, Stop, app, backend, dockerfile, granted, image, local, node, sealed_file, volume};
use zirbana_deployment::host::ownership::{NAMESPACE, checkout};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::{Component, Current, Phase, Session};
use zirbana_docker::Label;
use zirbana_docker_tests::{Call, Object};
use zirbana_faults::Pause;

use crate::support::checkout::{Checkout, Up, component, container, module, page, served, serving};
use crate::support::containers::Containers;
use crate::support::fixtures::{eventually, settles, visited_every};
use crate::support::programs::{file_server, httpd, idle, idle_container, kill_on_stop, site};
use crate::support::{BUSYBOX, Invocation, WITHIN, own, unique};

// --- [VALUES] --------------------------------------------------------------------------

const LOCKFILE: &str = include_str!("../../crates/containers/build/host/fixtures/lone/pnpm-lock.yaml");

const MANIFEST: &str = r#"{ "packageManager": "pnpm@13.0.0-alpha.0", "type": "module" }"#;

const BUILD: &str = "import { randomUUID } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { title } from '../shared/title.js';
if (title === 'draft') throw new Error('no page for a draft');
writeFileSync('page.js', `export const page = () => '${title} ${randomUUID()}';`);
";

const MIGRATE: &str = "import { writeFileSync } from 'node:fs';
import { title } from '../shared/title.js';
if (title === 'unplanned') throw new Error('no schema for this title');
writeFileSync('/runs/schema', title);
";

const PREVIEW: &str = "import { readFileSync } from 'node:fs';
import { title } from '../shared/title.js';
const schema = readFileSync('/runs/schema', 'utf8');
export const page = () => `${title} on ${schema}, ${readFileSync('/runs/marks', 'utf8')}`;
";

const SERVER: &str = "import { createServer } from 'node:http';
import { page } from './page.js';
const server = createServer((_, answer) => answer.end(page())).listen(Number(process.env.PORT));
process.once('SIGTERM', () => server.close());
";

// --- [OBSERVATIONS] --------------------------------------------------------------------

fn artifacts(app: &App) -> String { format!("{}/artifacts", app.address()) }

fn update<'session>(session: &'session Session, address: &str) -> Option<&'session Phase> { component(session, address)?.update.as_ref().map(|update| &update.phase) }

fn failures(session: &Session) -> BTreeMap<String, &str> {
    let failed = session.components.iter().filter_map(|(address, component)| {
        let Phase::Failed { failure } = &component.update.as_ref()?.phase else { return None };
        Some((address.to_string(), failure.message.as_str()))
    });
    failed.collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_definition_takes_along_what_it_no_longer_names_and_one_that_breaks_or_takes_another_name_leaves_what_serves() -> Outcome {
    const READING: &str = "import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
const title = readFileSync('title.txt', 'utf8');
if (title === '') throw new Error('no title');
execFileSync('sh', ['-c', 'test ! -p ../gate || cat ../gate']);
";
    let (trial, renamed) = (Checkout::new("definitions").await?, unique("other").parse::<Name>()?);
    let other = checkout(&renamed, &fs_err::canonicalize(trial.root.path())?);
    own(&trial.docker, &[Object::Labelled(&NAMESPACE.key(Label::Project), &other.name)])?;
    let (notes, search) = (site("notes", "beside"), idle_container("search"));
    let site = app("site", image(BUSYBOX)).files("/srv/index.html", "from the app").processes("web", file_server("/srv").files("/srv/index.html", "<title>"));
    let declare = |backend: Backend| {
        let document = module(&backend.document()?);
        trial.write("backend.ts", &format!("{READING}{}", document.replace(r#""<title>""#, "title")))
    };
    [(".gitignore", "title.txt\n"), ("title.txt", "open")].into_iter().try_for_each(|(file, text)| trial.write(file, text))?;
    trial.track()?;
    let wider = site.clone().processes("extra", idle());
    let [web, extra, beside] = [wider.select("web"), wider.select("extra"), notes.select("web")].map(|process| process.address());
    declare(trial.backend().apps([&wider, &notes]).local(local().containers(&search)))?;
    let mut up = trial.up().await?;
    assert_eq!(trial.docker.addresses().await?, [beside, extra, web.clone(), search.address()]);

    declare(trial.backend().apps(&site))?;
    let alone = up.edited().await?;
    let named = alone.components.keys().map(Address::to_string).collect::<Vec<_>>();
    assert_eq!([trial.docker.addresses().await?, named], [[web.clone()], [web]], "what runs once the others left the definition, and what the session still names");
    assert_eq!((serving(&alone, &site)?, page(&alone, &site).await?.as_str()), (serving(&up.session, &site)?, "open"), "the process that stayed, with its own file in place of the one of its app");

    let running = trial.docker.components().await?;
    trial.write("title.txt", "")?;
    let broken = up.failed().await?;
    assert_eq!((trial.docker.components().await?, page(&broken, &site).await?.as_str()), (running, "open"), "beside {:?}", broken.failure);
    trial.write("title.txt", "closed")?;
    assert_eq!(page(&up.recovered().await?, &site).await?, "closed", "after an edit of a file outside Git that the definition reads");

    let (gate, repository) = (trial.path("gate"), fs_err::read_to_string(trial.root.path().join(".git/config"))?);
    mkfifoat(CWD, &gate, Mode::RUSR | Mode::WUSR)?;
    trial.write("title.txt", "read twice")?;
    let reading = eventually(async || Ok(OpenOptions::new().open_sender(&gate)?)).await.map_err(|unread| format!("nothing evaluates the definition after the edit: {unread}"))?;
    trial.write(".git/config", "[")?;
    let unreadable = up.failed().await?;
    assert_eq!(page(&unreadable, &site).await?, "closed", "beside {:?}", unreadable.failure);
    fs_err::remove_file(gate)?;
    drop(reading);
    trial.write(".git/config", &repository)?;
    assert_eq!(page(&up.recovered().await?, &site).await?, "read twice", "an edit whose first reading ended with a repository that nobody could open");

    let running = trial.docker.components().await?;
    declare(backend(renamed.to_string()).apps(&site))?;
    let refused = up.failed().await?;
    assert_eq!(trial.docker.components().await?, running, "beside {:?}", refused.failure);
    assert_eq!(Containers::of(&trial.docker, &other).summaries().await?, [], "containers of a backend with the new name");
    declare(trial.backend().apps([&site, &notes]))?;
    let back = up.recovered().await?;
    let whole = trial.docker.components().await?;
    assert!(running.iter().all(|(address, id)| whole.get(address) == Some(id)), "{running:?} once the name is back: {whole:?}");
    assert_eq!(page(&back, &notes).await?, "beside", "an app that came back");

    up.interrupted().await?;
    let again = trial.up().await?;
    assert_eq!(trial.docker.components().await?, whole, "containers after `up` ended and started again within its grace period");
    again.interrupted().await
}

#[tokio::test]
async fn an_edit_reaches_each_process_once_what_it_needs_has_run_and_nobody_is_refused_meanwhile() -> Outcome {
    let (trial, runs) = (Checkout::new("sources").await?, volume("runs"));
    let title = |word: &str| format!("export const title = '{word}';\n");
    let files = [
        ("migrations/1.sql", "select 1;"),
        ("shared/title.js", &title("first")),
        ("web/build.js", BUILD),
        ("web/develop.js", &SERVER.replace("./page.js", "./preview.js")),
        ("web/migrate.js", MIGRATE),
        ("web/package.json", MANIFEST),
        ("web/pnpm-lock.yaml", LOCKFILE),
        ("web/preview.js", PREVIEW),
        ("web/server.js", SERVER),
    ];
    files.into_iter().try_for_each(|(file, text)| trial.write(file, text))?;
    let server = || Process::new().entry(["node", "server.js"]).port(8080).keep(Lifecycle::new().ready(Ready::http("/")).stop(Stop::new().within("2s")));
    let task = |entry: [&str; 3]| Process::new().entry(entry).run(ProcessRun::release()).mounts("/runs", &runs);
    let web = app("web", node("web").build(["node", "build.js"]).inputs("shared"))
        .processes("serve", server())
        .processes("develop", server().develop(["node", "--watch", "develop.js"]).mounts("/runs", &runs))
        .processes("migrate", task(["sh", "-c", "exec node migrate.js"]))
        .processes("mark", task(["sh", "-c", "printf + >> /runs/marks"]).inputs("migrations"));
    trial.declare(&trial.backend().apps(&web).local(local().volumes(&runs)))?;
    let ([serve, develop], built, migrate) = (["serve", "develop"].map(|process| web.select(process)), artifacts(&web), web.select("migrate").address());
    let images = async || -> Outcome<BTreeSet<String>> {
        let filters = Some([("reference".to_owned(), vec![format!("{NAMESPACE}/{}/*", trial.project.name)])].into());
        let listed = trial.docker.api().list_images(Some(ListImagesOptions { filters, ..ListImagesOptions::default() })).await?;
        Ok(listed.into_iter().map(|image| image.id).collect())
    };
    let _session = trial.session_process().await?;
    let mut up = trial.up().await?;
    let (first, installed) = (up.session.clone(), images().await?);
    let (mut last, mut compiled) = (first.clone(), page(&first, &serve).await?);

    let edits: [(_, _, _, _, &[_]); 6] = [
        ("notes.txt", "beside the inputs of all".to_owned(), "first", "first on first, +", &[]),
        ("shared/title.js", title("second"), "second", "second on second, +", &[]),
        ("migrations/2.sql", "select 2;".to_owned(), "second", "second on second, ++", &[]),
        ("shared/title.js", title("draft"), "second", "draft on second, ++", &[(&built, "no page for a draft")]),
        ("shared/title.js", title("unplanned"), "second", "draft on second, ++", &[(&migrate, "no schema for this title")]),
        ("shared/title.js", title("third"), "third", "third on third, ++", &[]),
    ];
    let following = async {
        for (file, text, served, previewed, refusals) in edits {
            trial.write(file, &text)?;
            let next = up.settled().await?;
            let failures = failures(&next);
            let is_told = refusals.iter().all(|(address, reason)| failures.get(*address).is_some_and(|told| told.contains(reason)));
            assert!(is_told && failures.len() == refusals.len(), "{failures:?} in place of {refusals:?} after {text}");
            settles(async || Ok(page(&next, &develop).await.unwrap_or_default()), previewed, &format!("the development server after {text}")).await?;
            let held = trial.docker.run(container(&next, &develop)?, &["cat", "../shared/title.js"]).await?;
            assert_eq!(held, title(previewed.split(' ').next().unwrap_or_default()), "what the development server has after {text}");
            let (page, is_new) = (page(&next, &serve).await?, !compiled.starts_with(served));
            let replaced = [&serve, &develop].try_map(|process| Outcome::Ok(container(&next, process)? != container(&last, process)?))?;
            assert_eq!((page.starts_with(served), page != compiled, replaced), (true, is_new, [is_new, false]), "{compiled}, then {page} after {text}: compiled again, and in another container");
            (last, compiled) = (next, page);
        }
        assert_eq!(images().await?, installed, "images after edits of sources");
        trial.write("web/pnpm-lock.yaml", &format!("{LOCKFILE}\n"))?;
        let page = page(&up.edited().await?, &serve).await?;
        assert!(page.starts_with("third") && !images().await?.is_subset(&installed), "an edited lockfile builds an image for {page}");
        Ok::<_, Box<dyn Error>>(page)
    };
    let compiled = visited_every(Duration::from_millis(1), async || page(&first, &serve).await.map(drop), following).await?;

    up.interrupted().await?;
    trial.closed().await?;
    let archives = EngineHome::User(trial.home.path()).path(Location::Revisions { project: &trial.project.name });
    assert_eq!(fs_err::read_dir(archives)?.count(), 0, "archives after the session");
    let next = trial.up().await?;
    assert_eq!(page(&next.session, &serve).await?, compiled, "the ID that the last compile of the first session drew");
    next.interrupted().await
}

#[tokio::test]
async fn a_version_that_cannot_build_or_serve_holds_back_who_waits_for_it_alone_and_gives_way_to_the_next_edit() -> Outcome {
    const HANGS: &str = "exec sleep 600";
    let (trial, absent) = (Checkout::new("builds").await?, sealed_file("absent.age", SealedFileIdentity::file("absent.identity")));
    let recipe = format!("FROM {BUSYBOX}\nARG ORIGIN\nCOPY . /shop\nRUN sh /shop/build.sh\nCMD [\"sh\", \"/shop/start.sh\"]\n");
    let files = [("shop/build.sh", "printf %s \"$ORIGIN\" > /shop/index.html"), ("shop/start.sh", "exec httpd -f -p 8080 -h /shop"), ("shop/Dockerfile", &recipe)];
    files.into_iter().try_for_each(|(file, text)| trial.write(file, text))?;
    let shop = |origin: &str| {
        let source = dockerfile("shop/Dockerfile").env("ORIGIN", granted::process(origin).public_url());
        app("shop", source).processes("web", Process::new().port(8080).keep(kill_on_stop().ready(Ready::http("/").within("3s"))))
    };
    let (notes, site) = (site("notes", "idle"), trial.static_site("first")?);
    let idle = notes.select("web").address();
    let process = shop(&idle).select("web").address();
    let caller = app("caller", image(BUSYBOX)).processes("web", httpd("called").port(8080).after(shop(&process)));
    let secrets = SecretSources::new().suppliers(&absent).application(&absent);
    let declare = |origin: &str| trial.declare(&trial.backend().apps([&shop(origin), &site, &caller, &notes]).secrets(secrets.clone()));
    let (shop, awaited) = (shop(&process), Producer::from(process.parse::<Address>()?));
    declare(&idle)?;

    let mut up = Up::open(&mut trial.engine(&["up", &shop.address(), &site.address(), &caller.address()])).await?;
    let assert_held = |session: &Session| {
        let failed = failures(session).into_keys().collect::<Vec<_>>();
        assert!(session.failure.is_none() && failed == [artifacts(&shop)], "an app whose build reads the address of a process that does not run: {session:?}");
        assert_matches!(update(session, &caller.select("web").address()), Some(Phase::Withheld { needs }) if needs.keys().eq([&awaited]), "{session:?}");
    };
    assert_held(&up.session);
    assert_eq!(page(&up.session, &site).await?, "first", "an app that takes nothing from the absent files of secrets");
    trial.write("public/index.html", "second")?;
    let second = up.settled().await?;
    assert_held(&second);
    assert_eq!(page(&second, &site).await?, "second");
    trial.write("public/index.html", "third")?;
    up.until(|session| update(session, &site.select("web").address()).is_some()).await?;
    trial.write("public/index.html", "second")?;
    let undone = up.until(|session| session.settled && session.revision == second.revision).await?;
    assert_eq!(page(&undone, &site).await?, "second", "after an edit that was undone while its container started");

    declare(&process)?;
    let mut last = up.edited().await?;
    let origin = page(&last, &shop).await?;
    assert_eq!(origin.parse::<Url>()?.port(), Some(served(&last, &shop)?.port()), "the address that the first build of the checkout read: {origin}");
    assert_eq!(page(&last, &caller).await?, "called", "once it builds");
    let is_building = |session: &Session| matches!(update(session, &artifacts(&shop)), Some(Phase::Preparing));
    let never_answers = |session: &Session| failures(session).contains_key(&process);
    let endless: [(&str, &str, &str, &dyn Fn(&Session) -> bool); 2] =
        [("shop/build.sh", "echo second > /shop/index.html", "second\n", &is_building), ("shop/start.sh", "echo third > /shop/index.html; exec httpd -f -p 8080 -h /shop", "third\n", &never_answers)];
    for (script, repaired, next, is_stuck) in endless {
        let former = page(&last, &shop).await?;
        trial.write(script, HANGS)?;
        let stuck = up.until(|session| session.revision != last.revision && is_stuck(session)).await?;
        assert_eq!((serving(&stuck, &shop)?, page(&stuck, &shop).await?), (serving(&last, &shop)?, former), "the earlier version and its page, while {script} never ends");
        trial.write(script, repaired)?;
        last = up.edited().await?;
        assert_eq!((page(&last, &shop).await?.as_str(), serving(&last, &site)?), (next, serving(&undone, &site)?), "after the repair of {script}, beside an app without an edit");
    }

    trial.write("shop/build.sh", HANGS)?;
    up.until(|session| session.revision != last.revision && is_building(session)).await?;
    up.interrupted().await
}

#[tokio::test]
async fn a_process_that_ends_is_told_with_its_last_lines_and_serves_again_at_its_address_though_docker_was_away() -> Outcome {
    let (trial, migrate) = (Checkout::new("ends").await?, Process::new().entry(["true"]).run(ProcessRun::release()).inputs("migrations"));
    let web = Process::new().entry(["sh", "-c", "trap 'echo out of paper; exit 3' TERM; httpd -f -p 8080 -h /srv & wait"]).port(8080);
    let shop = app("shop", image(BUSYBOX)).files("/srv/index.html", "open").processes("web", web).processes("migrate", migrate);
    trial.declare(&trial.backend().apps(&shop))?;
    trial.write("migrations/1.sql", "select 1;")?;
    let (proxy, docker, web) = (trial.proxy()?, trial.docker.api(), shop.select("web"));
    let _session = trial.session_through(&proxy.socket).await?;
    let mut up = Up::start(trial.engine(&["up"]).through(&proxy.socket)).await?;
    let (started, process) = (up.session.clone(), web.address());
    let first = container(&started, &web)?;
    let answers = async |after: &Session, event: &str| -> Outcome {
        assert_eq!((&serving(after, &web)?.ports, page(after, &web).await?.as_str()), (&serving(&started, &web)?.ports, "open"), "after {event}");
        Ok(())
    };
    let is_down = |session: &Session| serving(session, &web).is_err();
    let is_out_of_paper = |session: &Session| {
        let told = component(session, &process);
        matches!(told, Some(Component { current: Current::Exited { status: Some(3), output, .. }, update: None, .. }) if output.last().is_some_and(|line| line == "out of paper"))
    };

    trial.docker.run(first, &["sh", "-c", "(sleep 0.2; kill 1) > /dev/null 2>&1 &"]).await?;
    let crashed = up.until(is_down).await?;
    assert!(is_out_of_paper(&crashed), "{crashed:?}");
    answers(&up.until(|session| serving(session, &web).is_ok_and(|serving| serving.restarts == 1)).await?, "Docker started it again").await?;
    trial.docker.remove(first).await?;
    let replaced = up.until(|session| session.settled && container(session, &web).is_ok_and(|container| container != first)).await?;
    answers(&replaced, "somebody else removed it").await?;

    let current = container(&replaced, &web)?;
    docker.pause_container(current).await?;
    let _absent = proxy.withdraw()?;
    let (marker, pauses) = (unique("events"), HashMap::from([("container".to_owned(), vec![current.to_owned()]), ("event".to_owned(), vec!["pause".to_owned()])]));
    let dropping = async {
        loop {
            let now = Timestamp::now();
            let until = Some(format!("{}.{:09}", now.as_second(), now.subsec_nanosecond()));
            if pin!(docker.events(Some(EventsOptions { until, filters: Some(pauses.clone()), ..EventsOptions::default() }))).try_next().await?.is_none() {
                break Ok::<_, Box<dyn Error>>(());
            }
            docker.create_volume(VolumeCreateRequest { name: Some(marker.clone()), ..VolumeCreateRequest::default() }).await?;
            docker.remove_volume(&marker, None::<RemoveVolumeOptions>).await?;
        }
    };
    timeout(WITHIN, dropping).await??;
    let listing = Pause::after(1);
    let _listing = proxy.intercept(&listing.point, |call| matches!(call, Call::Read { path } if path == "/containers/json"))?;
    let listed = timeout(WITHIN, listing.during(pending::<()>())).await.map_err(|_| "the session and `up` never listed the containers again")??;
    docker.unpause_container(current).await?;
    listed.resume();
    answers(&replaced, "Docker dropped the events of its pause").await?;

    let absent = proxy.withdraw()?;
    trial.docker.stop(current).await?;
    drop(absent);
    let told = up.until(|session| container(session, &web).ok() != Some(current)).await?;
    assert!(is_out_of_paper(&told), "the first that `up` says of a container that somebody stopped while Docker was away: {told:?}");
    assert_eq!(trial.docker.addresses().await?, [""; 0], "what `up` starts in its place");
    trial.write("migrations/2.sql", "select 2;")?;
    answers(&up.edited().await?, "the next edit").await?;
    up.interrupted().await
}
