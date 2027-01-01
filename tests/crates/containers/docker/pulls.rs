use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, error::Error, num::NonZero};
use std::collections::HashMap;
use std::sync::{Arc, nonpoison::Mutex};

use axum::extract::Query;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_docker::progress::{Activity, Event, Observer, Progress, Step, Steps, Transfer};
use zirbana_docker::{DockerError, Resource};
use zirbana_registry::PinnedImage;
use zirbana_terminal::console::OutputStream;

use crate::client::daemon;

// --- [FIXTURES] ------------------------------------------------------------------------

fn web() -> String { format!("ghcr.io/acme/web@sha256:{}", "0".repeat(64)) }
fn lines(reports: impl IntoIterator<Item = Value>) -> String { reports.into_iter().format_with("", |report, write| write(&format_args!("{report}\r\n"))).to_string() }
fn refused(message: &str) -> Value { json!({ "errorDetail": { "message": message }, "error": message }) }

fn registry(answer: impl Fn(usize, &str) -> String + Clone + Send + Sync + 'static, needed: usize) -> Router {
    let pulls = Arc::new(AtomicUsize::new(0));
    let pulled = Arc::clone(&pulls);
    let inspect = async move || {
        let is_there = pulled.load(Ordering::Relaxed) >= needed;
        let digest = format!("sha256:{}", "0".repeat(64));
        is_there.then(|| Json(json!({ "Id": digest }))).ok_or_else(|| (StatusCode::NOT_FOUND, Json(json!({ "message": "No such image" }))))
    };
    let create = async move |Query(options): Query<HashMap<String, String>>| answer(pulls.fetch_add(1, Ordering::Relaxed), options.get("fromImage").map_or_default(String::as_str));
    Router::new().route("/{version}/images/{name}/json", get(inspect)).route("/{version}/images/create", post(create))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_pull_outlasts_a_rate_limit_that_ends_within_a_minute() -> Result<(), Box<dyn Error>> {
    const LIMITED: &str =
        "failed to resolve reference \"docker.io/library/web\": unexpected status from HEAD request to https://registry-1.docker.io/v2/library/web/manifests/latest: 429 Too Many Requests";
    const REFUSALS: usize = 5;
    let answer = |pull, _: &str| lines((pull < REFUSALS).then(|| refused(LIMITED)));
    let served = daemon(registry(answer, REFUSALS + 1))?;
    let image = web().parse::<PinnedImage>()?;
    assert_eq!(served.docker.acquire(&image, None).await?.id, image.digest);
    Ok(())
}

#[rstest]
#[case::limits_its_requests("429 Too Many Requests", true)]
#[case::hides_the_image("403 Forbidden", false)]
#[tokio::test]
async fn an_image_comes_from_the_mirror_at_once_only_where_docker_hub(#[case] status: &'static str, #[case] is_mirrored: bool) -> Result<(), Box<dyn Error>> {
    let answer =
        move |_, from: &str| lines((!from.starts_with("mirror.gcr.io/library/web@")).then(|| refused(&format!("unexpected status from HEAD request to https://registry-1.docker.io: {status}"))));
    let served = daemon(registry(answer, 2))?;
    let image = format!("docker.io/library/web@sha256:{}", "0".repeat(64)).parse::<PinnedImage>()?;
    let acquired = served.docker.acquire(&image, None).await;
    assert_eq!(acquired.as_ref().is_ok_and(|held| held.id == image.digest), is_mirrored, "{acquired:?}");
    Ok(())
}

#[tokio::test]
async fn a_pull_that_brings_another_image_is_refused() -> Result<(), Box<dyn Error>> {
    let (served, image) = (daemon(registry(|_, _: &str| lines(None), usize::MAX))?, web().parse::<PinnedImage>()?);
    assert_matches!(served.docker.acquire(&image, None).await, Err(DockerError::InputChanged { resource }) if resource == Resource::Image(image.reference.whole()));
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
        status("aa", "Downloading", json!({ "current": 10, "total": 40 })),
        status("aa", "Downloading", json!({ "current": 10, "total": 40 })),
        status("aa", "Download complete", json!({ "hidecounts": true })),
        status("aa", "Extracting", json!({ "current": 1, "units": "s" })),
        status("aa", "Pull complete", json!({ "hidecounts": true })),
    ];
    let failed = failure.map(refused);
    let answer = move |_, _: &str| lines(reports.iter().cloned().chain(failed.clone()));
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
        whole(Event::Output { stream: OutputStream::Stdout, text: "Pulling from library/web".to_owned() }),
        part("aa", Event::Started),
        part("bb", Event::Started),
        part("bb", Event::Completed { cached: true }),
        part("aa", Event::Advanced { done: 10, total: NonZero::new(40) }),
        part("aa", Event::Completed { cached: false }),
        part("extracting aa", Event::Started),
        part("extracting aa", Event::Completed { cached: false }),
        whole(ending),
    ];
    assert_eq!(heard, expected);
    Ok(())
}

#[test]
fn a_build_shows_the_step_it_is_at_with_the_bytes_of_all_its_layers() {
    let at = |second| Timestamp::constant(second, 0);
    let activity = |step: &str, transfer: Option<(u64, u64)>, since| {
        let transfer = transfer.map(|(done_bytes, total_bytes)| Transfer { done_bytes, total_bytes: NonZero::new(total_bytes) });
        Some(Some(Activity { step: step.to_owned(), transfer, since: at(since) }))
    };
    let build = Step::new("api");
    let (base, install) = (build.part("sha256:1", "[1/2] FROM node"), build.part("sha256:2", "[2/2] RUN npm ci"));
    let [first, second] = ["sha256:3", "sha256:4"].map(|id| base.part(id, id));
    let loading = |transfer| activity(&base.name, transfer, 1);
    let reports = [
        (&build, Event::Started, activity("api", None, 0)),
        (&base, Event::Started, loading(None)),
        (&first, Event::Started, None),
        (&first, Event::advanced(40, 100), loading(Some((40, 100)))),
        (&second, Event::advanced(10, 50), loading(Some((50, 150)))),
        (&install, Event::Started, None),
        (&first, Event::Completed { cached: false }, loading(Some((110, 150)))),
        (&base, Event::Completed { cached: false }, activity(&install.name, None, 5)),
        (&build, Event::Failed { reason: "cancelled".to_owned() }, Some(None)),
    ];
    let mut steps = Steps::default();
    for ((step, event, want), second) in reports.into_iter().zip(0..) {
        let shown = steps.advance(Progress { step: step.clone(), event }, at(second)).then(|| steps.activity().cloned());
        assert_eq!(shown, want, "after {second} seconds");
    }
}

#[rstest]
#[case::sooner(99_999_999, false)]
#[case::after_a_tenth_of_a_second(100_000_000, true)]
fn transferred_bytes_are_shown_at_most_ten_times_a_second(#[case] nanoseconds: i32, #[case] is_shown: bool) {
    let mut steps = Steps::default();
    let reports = [(Event::Started, 0), (Event::advanced(40, 100), nanoseconds)];
    let shown = reports.map(|(event, nanoseconds)| steps.advance(Progress { step: Step::new("api"), event }, Timestamp::constant(0, nanoseconds)));
    assert_eq!(shown, [true, is_shown]);
}
