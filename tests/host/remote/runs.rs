use core::assert_matches;
use core::error::Error;
use std::sync::Arc;

use hyper::{Method, Uri};
use itertools::Itertools;
use jiff::Timestamp;
use object_store::path::Path;
use rustix::process::Signal;
use serde_json::json;
use sysexits::ExitCode;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::reference::Address;
use zirbana_deployment::FailureClass;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::{Phase, Progress, RunEvent};
use zirbana_deployment::releases::runs::{RunReport, RunState};
use zirbana_faults::Pause;
use zirbana_state::{Files, Partition, Scope};

use crate::support::deployment::{Deployment, WITHIN, app, eventually, unrouted};
use crate::support::{Report, signal_worker, succeeded};

// --- [FIXTURES] ------------------------------------------------------------------------

fn awaits_a_task(_: &Method, uri: &Uri) -> bool { uri.path().ends_with("/wait") }

async fn within<T>(stage: &str, work: impl Future<Output = T>) -> Result<T, Box<dyn Error>> { timeout(WITHIN, work).await.map_err(|error| format!("{stage}: {error}").into()) }

fn queue(shop: &Deployment) -> Result<Partition, Box<dyn Error>> {
    let folder = EngineHome::User(&shop.path("home")).path(Location::Store);
    let (backend, environment) = shop.project.name.rsplit_once('.').ok_or("the project has no environment")?;
    let root = Path::from(backend).join(environment).join("runs");
    Ok(Partition { store: Arc::new(Files::new(folder)), root, .. })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_worker_that_lost_its_event_page_and_its_place_in_the_queue_keeps_its_partial_result_and_leaves_no_run_behind() -> Result<(), Box<dyn Error>> {
    let (shop, pause) = (Deployment::start("progress").await?, Pause::before(0));
    let [web] = &shop.machines;
    shop.define(&json!([app("web", &json!({}), &json!({ "migrate": { "entry": ["false"], "run": "release" } }))]), &json!({}))?;
    let _docker = web.intercept(&pause.point, awaits_a_task)?;
    let mut applying = shop.engine(&["apply", "production", "--progress", "json", "--json"]).spawn()?;
    let mut progress = BufReader::new(applying.stderr.take().ok_or("the client has no progress stream")?).lines();
    let paused = timeout(WITHIN, pause.during(applying.wait())).await??;
    let first = timeout(WITHIN, progress.next_line()).await??.ok_or("the task ended without progress")?;
    let Progress::Run { id, environment } = read::<Progress>(first.as_bytes())? else { return Err(first.into()) };
    let task = "app:web/process:migrate".parse::<Address>()?;
    timeout(WITHIN, async {
        while let Some(frame) = progress.next_line().await? {
            if let Progress::RunEvent { id: observed, event, .. } = read::<Progress>(frame.as_bytes())?
                && observed == id
                && event.address == task
                && matches!(event.phase, Phase::Started { .. })
            {
                return Ok::<_, Box<dyn Error>>(());
            }
        }
        Err("the worker stopped before recording the task".into())
    })
    .await??;
    let runs = queue(&shop)?;
    let queued = Scope::write([id]);
    assert_matches!(runs.take_over(&queued).await?.as_slice(), [_]);
    let events = runs.child(&id.to_string()).child("events");
    let root = events.stored().await?.into_iter().exactly_one().map_err(|_| "expected one page of task events")?;
    let events = Partition { root, ..events };
    let holder = events.take_over(&Scope::everything()).await?.into_iter().exactly_one().map_err(|_| "expected a progress writer")?;
    let page = events.claim::<u64, RunEvent>(Scope::everything(), &holder).await?;
    let (&last, _) = page.found().iter().next_back().ok_or("the reported event was not stored")?;
    paused.resume();
    let stopped = timeout(WITHIN, applying.wait_with_output()).await??;
    let mut follow = shop.elsewhere(&["run", "follow", &id.to_string(), environment.as_ref(), "--json"]);
    let held: RunReport = read(succeeded(timeout(WITHIN, follow.output()).await??)?.as_bytes())?;
    drop(page);
    assert_eq!(ExitCode::try_from(stopped.status), Ok(ExitCode::DataErr), "{stopped:?}");
    let RunState::Failed { failure } = held.status else { return Err(held.to_string().into()) };
    assert_eq!((failure.class, failure.run.map(|run| run.id), held.end), (FailureClass::Refused, Some(id), None));
    let partial = failure.partial.ok_or("lost the task result when the progress writer was displaced")?;
    let report: Report = serde_path_to_error::deserialize(partial.get("value").ok_or("missing partial deployment")?)?;
    let attached = Report::read(&stopped)?;
    assert_matches!(report.failures.as_slice(), [_, ..]);
    assert_eq!((report.release, report.withheld), (attached.release, attached.withheld));
    let ended: RunReport = read(succeeded(timeout(WITHIN, follow.output()).await??)?.as_bytes())?;
    assert_eq!((ended.cursor, ended.end), (last, Some(last)));
    eventually(async || runs.read::<Uuid, Timestamp>(&queued).await?.get(&id).is_none().ok_or_else(|| format!("finished run {id} is still queued").into())).await
}

#[tokio::test]
async fn a_run_keeps_its_worker_without_its_place_in_the_queue_and_changes_no_state_beside_a_writer_of_its_records() -> Result<(), Box<dyn Error>> {
    let (shop, pause) = (Deployment::start("stopped").await?, Pause::before(0));
    let [web] = &shop.machines;
    shop.define(&json!([app("web", &json!({}), &json!({ "serve": unrouted("page"), "migrate": { "entry": ["true"], "run": "release" } }))]), &json!({}))?;
    let docker = web.intercept(&pause.point, awaits_a_task)?;
    let mut applying = shop.engine(&["apply", "production"]).spawn()?;
    let paused = within("the migration", pause.during(applying.wait())).await??;
    let runs = queue(&shop)?;
    let pending = runs.inspect::<Uuid, Timestamp>().await?;
    let (&id, _) = pending.state.iter().exactly_one().map_err(|_| "expected one pending release")?;
    let [(worker, _)] = pending.claims.as_array().ok_or("expected one release worker")?;
    let resume = async || -> Result<RunReport, Box<dyn Error>> {
        let mut command = shop.elsewhere(&["run", "resume", &id.to_string(), "production", "--json"]);
        Ok(read(succeeded(within("a resumption", command.output()).await??)?.as_bytes())?)
    };
    let lost = runs.take_over(&Scope::write([id])).await?;
    assert_matches!((lost.as_slice(), resume().await?.status), ([_], RunState::Running { attempt: 1, .. }));
    signal_worker(&applying, Signal::INT)?;
    paused.resume();
    let ended = within("the end of the interrupted apply", applying.wait_with_output()).await??;
    drop(docker);
    assert!(!ended.status.success(), "a stopped run reports a release: {ended:?}");

    let events = runs.child(&id.to_string()).child("events");
    let root = events.stored().await?.into_iter().exactly_one().map_err(|_| "expected one page of release events")?;
    let page = Partition { root, ..events }.claim::<u64, RunEvent>(Scope::everything(), worker).await?;
    let (&cursor, _) = page.found().iter().next_back().ok_or("the first attempt recorded no events")?;
    let mut cancel = shop.elsewhere(&["run", "cancel", &id.to_string(), "production", "--json"]);
    let refused = within("a cancel beside a held event page", cancel.output()).await??;
    let held = resume().await;
    page.release().await?;
    assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::TempFail), "{refused:?}");
    assert_matches!(held?.status, RunState::Running { attempt: 1, .. });
    let queue = runs.claim::<Uuid, Timestamp>(Scope::write([id]), worker).await?;
    let blocked = within("a cancel beside a held queue", cancel.output()).await??;
    queue.release().await?;
    assert_eq!(ExitCode::try_from(blocked.status), Ok(ExitCode::TempFail), "{blocked:?}");
    let cancelled: RunReport = read(succeeded(within("a cancel of the interrupted run", cancel.output()).await??)?.as_bytes())?;
    assert_matches!(cancelled.status, RunState::Cancelled { .. } if cancelled.end == Some(cursor));
    resume().await?;
    let mut follow = shop.elsewhere(&["run", "follow", &id.to_string(), "production", "--after", &cursor.to_string(), "--json"]);
    let report: RunReport = read(succeeded(within("the end of the resumed run", follow.output()).await??)?.as_bytes())?;
    assert_matches!(report.status, RunState::Succeeded { .. });
    assert_eq!(report.events.first().map(|event| (event.attempt, event.sequence)), Some((2, cursor + 1)));
    Ok(())
}
