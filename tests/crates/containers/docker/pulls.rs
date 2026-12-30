use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, error::Error, num::NonZero};
use std::io;
use std::sync::{Arc, nonpoison::Mutex};

use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use itertools::Itertools;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio_util::task::AbortOnDropHandle;
use zirbana_docker::output::Stream;
use zirbana_docker::progress::{Event, Observer, Progress};
use zirbana_docker::{Docker, DockerError, Host};
use zirbana_registry::PinnedImage;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) struct Daemon {
    pub(super) docker: Docker,
    _home: TempDir,
    _serving: AbortOnDropHandle<io::Result<()>>,
}

pub(super) fn daemon(router: Router) -> Result<Daemon, Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    let serving = AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(&socket)?, router).into_future()));
    Ok(Daemon { docker: Docker::connect(Host::socket(&socket))?, _home: home, _serving: serving })
}

fn web() -> String { format!("ghcr.io/acme/web@sha256:{}", "0".repeat(64)) }

fn registry(answer: impl Fn(usize) -> String + Clone + Send + Sync + 'static, needed: usize) -> Router {
    let pulls = Arc::new(AtomicUsize::new(0));
    let pulled = Arc::clone(&pulls);
    let inspect = async move || {
        let is_there = pulled.load(Ordering::Relaxed) >= needed;
        let digest = format!("sha256:{}", "0".repeat(64));
        is_there.then(|| Json(json!({ "Id": digest }))).ok_or_else(|| (StatusCode::NOT_FOUND, Json(json!({ "message": "No such image" }))))
    };
    let create = async move || answer(pulls.fetch_add(1, Ordering::Relaxed));
    Router::new().route("/{version}/images/{name}/json", get(inspect)).route("/{version}/images/create", post(create))
}

fn lines(reports: impl IntoIterator<Item = Value>) -> String { reports.into_iter().format_with("", |report, write| write(&format_args!("{report}\r\n"))).to_string() }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_pull_outlasts_a_rate_limit_that_ends_within_a_minute() -> Result<(), Box<dyn Error>> {
    const LIMITED: usize = 5;
    let refusal = "failed to resolve reference \"docker.io/library/web\": unexpected status from HEAD request to https://registry-1.docker.io/v2/library/web/manifests/latest: 429 Too Many Requests";
    let answer = move |pull| lines((pull < LIMITED).then(|| json!({ "errorDetail": { "message": refusal }, "error": refusal })));
    let served = daemon(registry(answer, LIMITED + 1))?;
    let image = web().parse::<PinnedImage>()?;
    assert_eq!(served.docker.acquire(&image, None).await?.id, image.digest);
    Ok(())
}

#[tokio::test]
async fn a_pull_that_brings_another_image_is_refused() -> Result<(), Box<dyn Error>> {
    let (served, image) = (daemon(registry(|_| lines(None), usize::MAX))?, web().parse::<PinnedImage>()?);
    assert_matches!(served.docker.acquire(&image, None).await, Err(DockerError::ImageChanged { digest, .. }) if digest == image.digest);
    Ok(())
}

#[rstest]
#[case::complete(None, Event::Completed { cached: false })]
#[case::refused(Some("no space left on device"), Event::Failed { reason: format!("Docker could not pull `{}`: Docker stream error: no space left on device", web()) })]
#[tokio::test]
async fn a_pull_reports_each_layer_once_per_change_and_its_own_end(#[case] failure: Option<&'static str>, #[case] ending: Event) -> Result<(), Box<dyn Error>> {
    let status = |id: &str, status: &str, detail: Value| json!({ "id": id, "status": status, "progressDetail": detail });
    let reports = [
        json!({ "id": "latest", "status": "Pulling from library/web" }),
        status("aa", "Pulling fs layer", json!({})),
        status("bb", "Already exists", json!({})),
        status("bb", "Pulling fs layer", json!({})),
        status("aa", "Downloading", json!({ "current": 10, "total": 40 })),
        status("aa", "Downloading", json!({ "current": 10, "total": 40 })),
        status("aa", "Downloading", json!({ "current": 40, "total": 40 })),
        status("aa", "Download complete", json!({ "hidecounts": true })),
        status("aa", "Extracting", json!({ "current": 1, "units": "s" })),
        status("aa", "Extracting", json!({ "current": 2, "units": "s" })),
        status("bb", "Pull complete", json!({ "hidecounts": true })),
        status("aa", "Pull complete", json!({ "hidecounts": true })),
    ];
    let failed = failure.map(|message| json!({ "errorDetail": { "message": message }, "error": message }));
    let answer = move |_| lines(reports.iter().cloned().chain(failed.clone()));
    let (served, image) = (daemon(registry(answer, 1))?, web().parse::<PinnedImage>()?);
    let heard = Arc::new(Mutex::new(Vec::new()));
    let observer: Observer = {
        let heard = Arc::clone(&heard);
        Arc::new(move |progress| heard.lock().push(progress))
    };
    let pulled = served.docker.clone().observed(observer).acquire(&image, None).await;
    assert_eq!(pulled.is_err(), failure.is_some(), "{pulled:?}");
    let heard = heard.lock().iter().map(|Progress { step, event }| (step.name.clone(), step.parent.is_some(), event.clone())).collect::<Vec<_>>();
    let part = |name: &str, event: Event| (name.to_owned(), true, event);
    let whole = |event: Event| (format!("pulling {}", web()), false, event);
    let expected = [
        whole(Event::Started),
        whole(Event::Output { stream: Stream::Stdout, text: "Pulling from library/web".to_owned() }),
        part("aa", Event::Started),
        part("bb", Event::Started),
        part("bb", Event::Completed { cached: true }),
        part("aa", Event::Advanced { done: 10, total: NonZero::new(40) }),
        part("aa", Event::Advanced { done: 40, total: NonZero::new(40) }),
        part("aa", Event::Completed { cached: false }),
        part("extracting aa", Event::Started),
        part("extracting aa", Event::Completed { cached: false }),
        whole(ending),
    ];
    assert_eq!(heard, expected);
    Ok(())
}
