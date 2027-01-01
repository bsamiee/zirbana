use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;

use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use http::header::{CONNECTION, UPGRADE};
use reqwest::Upgraded;
use rustix::process::Signal;
use sysexits::ExitCode;
use tokio::io::AsyncReadExt;
use tokio::time::{Instant, timeout};
use uuid::Uuid;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Bake, Lifecycle, Process, Ready, ReleaseLimits, Rollout, Stop, app, collection, image, override_};
use zirbana_deployment::releases::rollouts::{self, AppStatus, OpenRollout};
use zirbana_deployment::releases::runs::{Action, RunReport, RunState};
use zirbana_deployment::state::replicas::Service;

use crate::support::deployment::{APPLY, Deployment, HOST};
use crate::support::fixtures::{eventually, undisturbed};
use crate::support::machines::{Machine, private_url};
use crate::support::{Invocation, Running, WITHIN};

// --- [VALUES] --------------------------------------------------------------------------

const HEALTHY: [StatusCode; 2] = [StatusCode::OK; 2];
const DRAIN: Duration = Duration::from_secs(20);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Status {
    app: AppStatus,
    serving: BTreeSet<Uuid>,
}

impl Status {
    fn settled(&self) -> Option<Uuid> { self.app.release.filter(|current| self.app.rollout.is_none() && self.serving.iter().eq([current])) }
    fn is_compared(&self) -> bool { self.app.rollout.iter().flat_map(|open| &open.stage).any(|stage| stage.since().is_some()) }
    fn is_paused(&self) -> bool { self.app.rollout.as_ref().is_some_and(OpenRollout::is_paused) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RELEASES]

async fn release(shop: &Deployment, action: &str) -> Outcome<Status> {
    let rollouts::Status { apps, places, .. } = shop.answer(&["release", action, "production", "app:web"]).await?;
    let serving = places.into_values().flatten().filter(|copy| copy.service == Service::Serving).map(|copy| copy.release).collect();
    Ok(Status { app: apps.into_values().next().ok_or("the answer lacks the app")?, serving })
}

async fn until(shop: &Deployment, is_reached: impl Fn(&Status) -> bool) -> Outcome<Status> { shop.until(WITHIN, async || release(shop, "status").await, is_reached).await }

async fn deployed(shop: &Deployment) -> Outcome<Uuid> {
    shop.converge().await?;
    let status = release(shop, "status").await?;
    Ok(status.settled().ok_or_else(|| format!("no release is the current one: {status:?}"))?)
}

// --- [VISITORS]

async fn pages(web: &Machine) -> Outcome<BTreeSet<String>> { Ok(stream::iter(0..8).then(async |_| web.served(HOST).await).try_collect().await?) }

async fn connected(web: &Machine, version: &str) -> Outcome<Upgraded> {
    let browser = web.browser(HOST).build()?;
    let connecting = async || {
        let asking = browser.get(private_url(HOST, "/")).header(CONNECTION, "Upgrade").header(UPGRADE, "websocket");
        let (mut socket, mut greeting) = (asking.send().await?.upgrade().await?, Vec::new());
        socket.read_buf(&mut greeting).await?;
        (greeting == version.as_bytes()).then_some(socket).ok_or_else(|| format!("a WebSocket to {version} began with {:?}", String::from_utf8_lossy(&greeting)).into())
    };
    eventually(connecting).await
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn declare(shop: &Deployment, version: &str, answers: [StatusCode; 2], rollout: Option<&Rollout>) -> io::Result<()> {
    const NODE: &str = "public.ecr.aws/docker/library/node:27.0.0-alpha.0.5.0-trixie-slim@sha256:b8fe6a49fab81ac97faa05698809257f8d812d231a87a72bfd88da4f5cb51db5";
    const SERVER: &str = r"
const { createServer } = require('node:http');
const [, version, page, health] = process.argv;
const server = createServer(({ url }, response) => response.writeHead(Number(url === '/health' ? health : page)).end(version));
server.on('upgrade', (_, socket) => {
    socket.on('error', () => socket.destroy()).on('end', () => socket.end()).resume();
    socket.write(`HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n${version}`);
    process.once('SIGTERM', () => socket.end('restart'));
});
process.once('SIGTERM', () => server.close());
server.listen(8080);
";
    let ([web], [page, health]) = (&shop.machines, answers.each_ref().map(StatusCode::as_str));
    let keep = Lifecycle::new().ready(Ready::http("/health").within("5m")).drain(format!("{}s", DRAIN.as_secs())).stop(Stop::new().within("5s"));
    let app = app("web", image(NODE)).processes("web", Process::new().entry(["node", "-e", SERVER, version, page, health]).port(8080).keep(keep));
    let judged = rollout.map(|rollout| override_(&app).rollout(rollout));
    shop.declare(&shop.backend().apps(&app).environments(shop.serving(&app, web).collection(collection().every("5s")).overrides(judged)))
}

fn rollout(bake: Bake) -> Rollout { Rollout::new().steps(0.5).bake(bake) }
fn within_errors() -> ReleaseLimits { ReleaseLimits::new().errors(0.2) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_unattended_release_above_its_error_limit_returns_for_good_while_an_open_websocket_lasts_for_its_drain_time() -> Outcome {
    const BROKEN: &str = "broken";
    let shop = Deployment::start("judged").await?.with_shared_state().await?;
    let ([web], judged) = (&shop.machines, rollout(Bake::new("5s").within("5m").limits(within_errors())));
    declare(&shop, "first", HEALTHY, Some(&judged))?;
    let former = deployed(&shop).await?;
    shop.install_controller(web).await?;

    let seen = RefCell::new(Vec::new());
    let visit = async || -> Outcome {
        let asked = Instant::now();
        let page = match web.served(HOST).await {
            Err(failure) if failure.status() == Some(StatusCode::INTERNAL_SERVER_ERROR) => BROKEN.to_owned(),
            served => served?,
        };
        seen.borrow_mut().push((asked, page));
        Ok(())
    };
    let unattended = async {
        declare(&shop, BROKEN, [StatusCode::INTERNAL_SERVER_ERROR, StatusCode::OK], Some(&judged))?;
        let mut applying = shop.engine(APPLY).start()?;
        let id = applying.submitted().await?;
        let mut socket = connected(web, BROKEN).await?;
        until(&shop, Status::is_compared).await?;
        applying.signal_worker(Signal::KILL)?;
        drop(applying);

        let mut farewell = String::new();
        let closing = async { timeout(WITHIN, socket.read_to_string(&mut farewell)).await.map(|read| read.map(|_| Instant::now())) };
        let (ended, returned) = tokio::join!(closing, until(&shop, |status| status.settled().is_some()));
        let (end, returned) = (ended??, returned?);
        let visits = seen.borrow().len();
        let last = seen.borrow().iter().rfind(|(_, page)| page == BROKEN).map(|(asked, _)| *asked).ok_or("nobody met the broken version")?;
        assert_eq!(returned.settled(), Some(former), "the former version is the current one, and nothing else serves: {returned:?}");
        assert_eq!(farewell, "restart", "the program closes the WebSocket itself, so its client connects again");
        assert!(end - last >= DRAIN, "the WebSocket ended {:?} after the broken version got its last visitor", end - last);

        declare(&shop, "mended", HEALTHY, Some(&judged))?;
        shop.hand_off().await?;
        until(&shop, |status| status.settled().is_some_and(|current| current != former)).await?;
        let killed: RunReport = shop.run(Action::Follow, id).answer().await?;
        assert_matches!(killed.status, RunState::Failed { .. }, "the controller ends the run whose worker died");
        Ok::<_, Box<dyn Error>>(visits)
    };
    let returned = undisturbed(visit, unattended).await?;

    let seen = seen.take();
    let (before, after) = seen.split_at(returned);
    assert_eq!(BTreeSet::from_iter(before.iter().map(|(_, page)| page.as_str())), BTreeSet::from(["first", BROKEN]), "each version answered its part of the visitors");
    assert_eq!(BTreeSet::from_iter(after.iter().map(|(_, page)| page.as_str())), BTreeSet::from(["first", "mended"]), "nobody meets the broken version again");
    assert_eq!(pages(web).await?, BTreeSet::from(["mended".to_owned()]), "a version within its limits gets everybody without a person");
    Ok(())
}

#[tokio::test]
async fn a_person_takes_a_watched_release_back_passes_one_that_waits_or_replaces_it_at_once_by_a_hotfix_and_a_script_tells_all_from_the_exit() -> Outcome {
    const RELEASE: &str = "app:web/release";
    let shop = Deployment::start("decided").await?;
    let ([web], unhurried, undecided) = (&shop.machines, rollout(Bake::new("10m")), rollout(Bake::new("1s").limits(within_errors())));
    let [first, second, third] = ["first", "second", "third"].map(|version| BTreeSet::from([version.to_owned()]));
    declare(&shop, "first", HEALTHY, Some(&unhurried))?;
    let former = deployed(&shop).await?;

    declare(&shop, "second", HEALTHY, Some(&unhurried))?;
    let following = shop.engine(APPLY).start()?;
    let watched = until(&shop, Status::is_compared).await?;
    let candidate = watched.app.rollout.as_ref().map(|open| open.release).ok_or("no release is open")?;
    assert_eq!((watched.app.release, watched.serving), (Some(former), BTreeSet::from([former, candidate])), "the host names both releases that serve there");
    assert_eq!(pages(web).await?, &first | &second, "each version gets its part of the visitors");
    let aborted = release(&shop, "abort").await?;
    assert_eq!((aborted.settled(), pages(web).await?), (Some(former), first), "the former version has every visitor again: {aborted:?}");
    let report = following.report().await?;
    let is_named = report.failures().iter().any(|failure| failure.contains(RELEASE));
    assert_eq!((ExitCode::try_from(report.exit), is_named), (Ok(ExitCode::DataErr), true), "the command that followed says that its release returned: {report:?}");

    declare(&shop, "third", HEALTHY, Some(&undecided))?;
    let report = shop.apply().await?;
    assert_eq!(
        (report.outcome.rolling().map(|(address, _)| address.to_string()).collect::<Vec<_>>(), report.failures()),
        (vec![RELEASE.to_owned()], Vec::new()),
        "without a visitor nobody can judge the version"
    );
    let waiting = release(&shop, "status").await?;
    assert!(waiting.is_paused(), "the step waits for a person: {waiting:?}");
    let whole = release(&shop, "continue").await?;
    assert_eq!((whole.is_paused(), whole.app.release, pages(web).await?), (true, Some(former), third.clone()), "the last step is watched too, and every visitor gets the new version: {whole:?}");
    let passed = release(&shop, "continue").await?;
    let current = passed.settled().filter(|release| *release != former).ok_or_else(|| format!("the former release is still the current one: {passed:?}"))?;
    assert_eq!(pages(web).await?, third);

    declare(&shop, "fourth", HEALTHY, Some(&undecided))?;
    shop.apply().await?;
    let aborted = release(&shop, "abort").await?;
    assert_eq!((aborted.settled(), pages(web).await?), (Some(current), third), "a release that waits for a person goes back without a controller too: {aborted:?}");
    shop.engine(&["release", "continue", "production", "app:web"]).refused(ExitCode::DataErr).await?;

    let replace = async |version: &str, open: Running| -> Outcome {
        declare(&shop, version, HEALTHY, None)?;
        let visit = async || -> Outcome { Ok((web.served(HOST).await? != "stuck").ok_or("a version that is not ready got a visitor")?) };
        undisturbed(visit, async { shop.elsewhere(APPLY).start()?.report().await?.whole() }).await?;
        assert_eq!(pages(web).await?, BTreeSet::from([version.to_owned()]), "the hotfix has every visitor");
        let status = release(&shop, "status").await?;
        assert!(status.settled().is_some(), "another release serves or stays open: {status:?}");
        let overtaken = open.report().await?;
        assert!(overtaken.failures().iter().any(|failure| failure.contains(RELEASE)), "the command before it says that its release was replaced: {overtaken:?}");
        Ok(())
    };
    let before = web.running().await?;
    declare(&shop, "stuck", [StatusCode::OK, StatusCode::SERVICE_UNAVAILABLE], Some(&unhurried))?;
    let stuck = shop.engine(APPLY).start()?;
    shop.until(WITHIN, async || web.running().await, |now| now.iter().any(|(name, copy)| before.get(name) != Some(copy))).await?;
    replace("fifth", stuck).await?;

    declare(&shop, "sixth", HEALTHY, Some(&unhurried))?;
    let watched = shop.engine(APPLY).start()?;
    until(&shop, Status::is_compared).await?;
    replace("seventh", watched).await
}
