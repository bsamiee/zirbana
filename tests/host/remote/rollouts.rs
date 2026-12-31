use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;
use std::process::Stdio;

use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use http::header::{CONNECTION, SEC_WEBSOCKET_KEY, SEC_WEBSOCKET_VERSION, UPGRADE};
use reqwest::Upgraded;
use rustix::process::Signal;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::host::progress::Progress;
use zirbana_deployment::releases::rollouts::{self, AppStatus, OpenRollout};
use zirbana_deployment::releases::runs::{RunReport, RunState};
use zirbana_deployment::state::replicas::Service;
use zirbana_rollouts::rollout::Analysis;

use crate::support::checkout::with;
use crate::support::deployment::{Deployment, eventually, internet, undisturbed};
use crate::support::machines::{Machine, private_url};
use crate::support::{Report, WITHIN, signal_worker};

// --- [VALUES] --------------------------------------------------------------------------

const HOST: &str = "example.org";

const SERVE: &str = "app:web/process:serve";

const RELEASE: &str = "app:web/release";

const NODE: &str = "public.ecr.aws/docker/library/node:27.0.0-alpha.0.5.0-trixie-slim@sha256:b8fe6a49fab81ac97faa05698809257f8d812d231a87a72bfd88da4f5cb51db5";

const HEALTHY: [StatusCode; 2] = [StatusCode::OK; 2];

const DRAIN: Duration = Duration::from_secs(20);

const SERVER: &str = r"
const { createHash } = require('node:crypto');
const { createServer } = require('node:http');
const [, version, page, health] = process.argv;
const frame = (opcode, payload) => Buffer.concat([Buffer.from([0x80 | opcode, payload.length]), payload]);
const sockets = new Set();
const server = createServer(({ url }, response) => response.writeHead(Number(url === '/health' ? health : page)).end(version));
server.on('upgrade', ({ headers }, socket) => {
    const accept = createHash('sha1').update(`${headers['sec-websocket-key']}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64');
    const write = () => socket.write(frame(1, Buffer.from(version)));
    const timer = setInterval(write, 500);
    socket.on('error', () => socket.destroy()).on('end', () => socket.end()).on('close', () => clearInterval(timer) ?? sockets.delete(socket)).resume();
    socket.write(`HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
    write();
    sockets.add(socket);
});
process.once('SIGTERM', () => {
    server.close();
    for (const socket of sockets) socket.end(frame(8, Buffer.from([1012 >> 8, 1012 & 0xff])));
});
server.listen(8080);
";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Status {
    app: AppStatus,
    serving: BTreeSet<Uuid>,
}

impl Status {
    fn analysis(&self) -> Option<&Analysis> { self.app.rollout.as_ref()?.stage.as_ref()?.analysis() }

    fn is_compared(&self) -> bool { self.analysis().is_some() }

    fn is_paused(&self) -> bool { self.app.rollout.as_ref().is_some_and(OpenRollout::is_paused) }

    const fn is_settled(&self) -> bool { self.app.rollout.is_none() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RELEASES]

async fn release(shop: &Deployment, action: &str) -> Outcome<Status> {
    let rollouts::Status { apps, places, .. } = shop.answer(&["release", action, "production", "app:web"]).await?;
    let serving = places.into_values().flatten().filter(|copy| copy.service == Service::Serving).map(|copy| copy.release).collect();
    Ok(Status { app: apps.into_values().next().ok_or("the answer lacks the app")?, serving })
}

async fn until(shop: &Deployment, is_reached: impl Fn(&Status) -> bool) -> Outcome<Status> {
    let mut last = None;
    let reaching = async {
        loop {
            let status = release(shop, "status").await?;
            if is_reached(&status) {
                break Ok::<_, Box<dyn Error>>(status);
            }
            last = Some(status);
            sleep(Duration::from_millis(250)).await;
        }
    };
    let reached = timeout(WITHIN, reaching).await;
    reached.unwrap_or_else(|elapsed| Err(format!("the release stays as it is: {elapsed}, {last:?}\n{}", shop.controller_journals()).into()))
}

fn applying(shop: &Deployment) -> io::Result<Child> { shop.engine(&["apply", "production", "--json"]).envs(internet()).spawn() }

async fn ended(command: Child) -> Outcome<Report> { Report::read(&timeout(WITHIN, command.wait_with_output()).await??) }

// --- [VISITORS]

async fn pages(web: &Machine) -> Outcome<BTreeSet<String>> { Ok(stream::iter(0..8).then(async |_| web.served(HOST).await).try_collect().await?) }

async fn connected(web: &Machine, version: &str) -> Outcome<WebSocketStream<Upgraded>> {
    let browser = web.browser(HOST).build()?;
    let connecting = async || {
        let asking = browser.get(private_url(HOST, "/")).header(CONNECTION, "Upgrade").header(UPGRADE, "websocket");
        let answer = asking.header(SEC_WEBSOCKET_VERSION, "13").header(SEC_WEBSOCKET_KEY, generate_key()).send().await?;
        let mut socket = WebSocketStream::from_raw_socket(answer.upgrade().await?, Role::Client, None).await;
        match socket.next().await.transpose()? {
            Some(Message::Text(greeting)) if greeting.as_str() == version => Ok(socket),
            other => Err(format!("a WebSocket to {version} began with {other:?}").into()),
        }
    };
    eventually(connecting).await
}

async fn closed(mut socket: WebSocketStream<Upgraded>) -> Outcome<(Instant, CloseCode)> {
    const SILENCE: Duration = Duration::from_secs(10);
    loop {
        match timeout(SILENCE, socket.next()).await.map_err(|elapsed| format!("an open WebSocket went silent: {elapsed}"))?.transpose()? {
            Some(Message::Text(_)) => (),
            Some(Message::Close(Some(frame))) => break Ok((Instant::now(), frame.code)),
            other => break Err(format!("a WebSocket ended with {other:?}").into()),
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn define(shop: &Deployment, version: &str, answers: [StatusCode; 2], rollout: &Value) -> io::Result<()> {
    let [page, health] = answers.each_ref().map(StatusCode::as_str);
    let keep = json!({ "ready": { "http": "/health", "within": "5m" }, "drain": format!("{}s", DRAIN.as_secs()), "stop": { "within": "5s" } });
    let serve = json!({ "entry": ["node", "-e", SERVER, version, page, health], "port": 8080, "keep": keep });
    let web = json!({ "id": "app:web", "source": { "image": { "reference": NODE } }, "processes": { "serve": serve } });
    let environment = json!({ "collection": { "every": "5s" }, "overrides": [{ "app": "app:web", "rollout": rollout }] });
    shop.define(&json!([web]), &with(shop.routed(SERVE), &environment))
}

fn unhurried() -> Value { json!({ "steps": [0.5], "bake": { "time": "10m" } }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_unattended_release_above_its_error_limit_returns_for_good_while_an_open_websocket_lasts_for_its_drain_time() -> Outcome {
    const BROKEN: &str = "broken";
    let shop = Deployment::start("judged").await?.with_shared_state().await?;
    let [web] = &shop.machines;
    let judged = json!({ "steps": [0.5], "bake": { "time": "5s", "within": "5m", "limits": { "errors": 0.2 } } });
    define(&shop, "first", HEALTHY, &judged)?;
    shop.converge().await?;
    shop.install_controller(web).await?;
    let former = release(&shop, "status").await?.app.release.ok_or("the first release is not recorded")?;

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
        define(&shop, BROKEN, [StatusCode::INTERNAL_SERVER_ERROR, StatusCode::OK], &judged)?;
        let mut command = shop.engine(&["apply", "production", "--progress", "json"]).envs(internet()).stdout(Stdio::null()).spawn()?;
        let mut progress = BufReader::new(command.stderr.take().ok_or("the apply has no progress stream")?).lines();
        let first = timeout(WITHIN, progress.next_line()).await??.ok_or("the apply ended without progress")?;
        let Progress::Run { id, .. } = read(first.as_bytes())? else { return Err(first.into()) };
        let socket = connected(web, BROKEN).await?;
        until(&shop, Status::is_compared).await?;
        signal_worker(command.id(), Signal::KILL)?;
        command.kill().await?;

        let (ended, returned) = tokio::join!(closed(socket), until(&shop, Status::is_settled));
        let ((end, code), returned) = (ended?, returned?);
        let visits = seen.borrow().len();
        let last = seen.borrow().iter().rfind(|(_, page)| page == BROKEN).map(|(asked, _)| *asked).ok_or("nobody met the broken version")?;
        assert_eq!((returned.app.release, returned.serving), (Some(former), BTreeSet::from([former])), "the former version is the current one, and nothing else serves");
        assert_eq!(code, CloseCode::Restart, "the program closes the WebSocket itself, so its client connects again");
        assert!(end - last >= DRAIN, "the WebSocket ended {:?} after the broken version got its last visitor", end - last);

        define(&shop, "mended", HEALTHY, &judged)?;
        shop.hand_off().await?;
        until(&shop, |status| status.is_settled() && status.app.release != Some(former)).await?;
        let killed: RunReport = shop.answer(&["run", "follow", &id.to_string(), "production"]).await?;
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
async fn a_person_takes_a_watched_release_back_or_passes_one_that_waits_and_a_script_tells_both_from_the_exit() -> Outcome {
    let shop = Deployment::start("decided").await?;
    let [web] = &shop.machines;
    let [first, second, third] = ["first", "second", "third"].map(|version| BTreeSet::from([version.to_owned()]));
    define(&shop, "first", HEALTHY, &unhurried())?;
    shop.converge().await?;
    let former = release(&shop, "status").await?.app.release.ok_or("the first release is not recorded")?;

    define(&shop, "second", HEALTHY, &unhurried())?;
    let following = applying(&shop)?;
    let watched = until(&shop, Status::is_compared).await?;
    let candidate = watched.app.rollout.as_ref().map(|open| open.release).ok_or("no release is open")?;
    assert_eq!((watched.app.release, watched.serving), (Some(former), BTreeSet::from([former, candidate])), "the host names both releases that serve there");
    assert_eq!(pages(web).await?, &first | &second, "each version gets its part of the visitors");
    let aborted = release(&shop, "abort").await?;
    assert_eq!((aborted.is_settled(), aborted.app.release, aborted.serving), (true, Some(former), BTreeSet::from([former])));
    assert_eq!(pages(web).await?, first, "the former version has every visitor again");
    let report = ended(following).await?;
    let is_named = report.failures.iter().any(|failure| failure.contains(RELEASE));
    assert_eq!((report.status.map(ExitCode::try_from), is_named), (Some(Ok(ExitCode::DataErr)), true), "the command that followed says that its release returned: {report:?}");

    let undecided = json!({ "steps": [0.5], "bake": { "time": "1s", "limits": { "errors": 0.2 } } });
    define(&shop, "third", HEALTHY, &undecided)?;
    let report = shop.apply().await?;
    assert_eq!((report.rolling.keys().map(String::as_str).collect::<Vec<_>>(), report.failures), (vec![RELEASE], Vec::new()), "without a visitor nobody can judge the version");
    let waiting = release(&shop, "status").await?;
    assert!(waiting.is_paused(), "the step waits for a person: {waiting:?}");
    let whole = release(&shop, "continue").await?;
    assert_eq!((whole.is_paused(), whole.app.release, pages(web).await?), (true, Some(former), third.clone()), "the last step is watched too, and every visitor gets the new version: {whole:?}");
    let passed = release(&shop, "continue").await?;
    let current = passed.app.release.filter(|release| *release != former).ok_or_else(|| format!("the former release is still the current one: {passed:?}"))?;
    assert_eq!((passed.is_settled(), passed.serving), (true, BTreeSet::from([current])));
    assert_eq!(pages(web).await?, third);

    define(&shop, "fourth", HEALTHY, &undecided)?;
    shop.apply().await?;
    let aborted = release(&shop, "abort").await?;
    assert_eq!((aborted.is_settled(), aborted.app.release, aborted.serving), (true, Some(current), BTreeSet::from([current])), "a release that waits for a person goes back without a controller too");
    assert_eq!(pages(web).await?, third);
    let repeated = timeout(WITHIN, shop.engine(&["release", "continue", "production", "app:web"]).envs(internet()).output()).await??;
    assert_eq!(ExitCode::try_from(repeated.status), Ok(ExitCode::DataErr), "no release waits any more: {repeated:?}");
    Ok(())
}

#[tokio::test]
async fn a_hotfix_serves_at_once_while_the_release_before_it_does_not_start_or_is_still_watched() -> Outcome {
    let shop = Deployment::start("hotfix").await?;
    let [web] = &shop.machines;
    define(&shop, "first", HEALTHY, &unhurried())?;
    shop.converge().await?;

    let replace = async |version: &str, open: Child| -> Outcome {
        define(&shop, version, HEALTHY, &Value::Null)?;
        let visit = async || -> Outcome { Ok((web.served(HOST).await? != "stuck").ok_or("a version that is not ready got a visitor")?) };
        let hotfix = async { ended(shop.elsewhere(&["apply", "production", "--json"]).envs(internet()).spawn()?).await?.whole() };
        undisturbed(visit, hotfix).await?;
        assert_eq!(pages(web).await?, BTreeSet::from([version.to_owned()]), "the hotfix has every visitor");
        let status = release(&shop, "status").await?;
        let current = status.app.release.ok_or("no release is the current one")?;
        assert_eq!((status.is_settled(), status.serving), (true, BTreeSet::from([current])), "no other release serves or stays open");
        let overtaken = ended(open).await?;
        assert!(overtaken.failures.iter().any(|failure| failure.contains(RELEASE)), "the command before it says that its release was replaced: {overtaken:?}");
        Ok(())
    };

    let running = web.running().await?.len();
    define(&shop, "stuck", [StatusCode::OK, StatusCode::SERVICE_UNAVAILABLE], &unhurried())?;
    let stuck = applying(&shop)?;
    eventually(async || Ok((web.running().await?.len() > running).ok_or("no copy of the new version runs")?)).await?;
    replace("second", stuck).await?;

    define(&shop, "third", HEALTHY, &unhurried())?;
    let watched = applying(&shop)?;
    until(&shop, Status::is_compared).await?;
    replace("fourth", watched).await
}
