use core::assert_matches;
use core::error::Error;
use std::sync::Arc;

use hyper::{Method, Uri};
use itertools::Itertools;
use object_store::path::Path;
use serde_json::{Value, json};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::RunEvent;
use zirbana_deployment::releases::runs::{RunReport, RunState};
use zirbana_faults::Pause;
use zirbana_state::{Files, Partition, Scope};

use crate::support::deployment::{Deployment, app, unrouted};
use crate::support::{WITHIN, succeeded};

// --- [FIXTURES] ------------------------------------------------------------------------

fn awaits_a_task(_: &Method, uri: &Uri) -> bool { uri.path().ends_with("/wait") }

async fn within<T>(stage: &str, work: impl Future<Output = T>) -> Result<T, Box<dyn Error>> { timeout(WITHIN, work).await.map_err(|error| format!("{stage}: {error}").into()) }

fn queue(shop: &Deployment) -> Result<Partition, Box<dyn Error>> {
    let folder = EngineHome::User(shop.home.path()).path(Location::Store);
    let (backend, environment) = shop.project.name.rsplit_once('.').ok_or("the project has no environment")?;
    let root = Path::from(backend).join(environment).join("runs");
    Ok(Partition { store: Arc::new(Files::new(folder)), root, .. })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_run_taken_from_its_worker_waits_to_be_cancelled_and_goes_on_behind_its_events_once_it_is_resumed() -> Result<(), Box<dyn Error>> {
    let (shop, pause) = (Deployment::start("stopped").await?, Pause::before(0));
    let [web] = &shop.machines;
    shop.define(&json!([app("web", &json!({}), &json!({ "serve": unrouted("page"), "migrate": { "entry": ["true"], "run": "release" } }))]), &json!({}))?;
    let docker = web.intercept(&pause.point, awaits_a_task)?;
    let mut applying = shop.engine(&["apply", "production"]).spawn()?;
    let paused = within("the migration", pause.during(applying.wait())).await??;
    let runs = queue(&shop)?;
    let pending = runs.inspect::<Uuid, Value>().await?;
    let (&id, _) = pending.state.iter().exactly_one().map_err(|_| "expected one pending release")?;
    let operate = async |action: &str, options: &[&str]| -> Result<RunReport, Box<dyn Error>> {
        let mut command = shop.elsewhere(&[&["run", action, &id.to_string(), "production", "--json"][..], options].concat());
        Ok(read(succeeded(within(action, command.output()).await??)?.as_bytes())?)
    };
    assert_matches!(operate("resume", &[]).await?.status, RunState::Running { attempt: 1, .. }, "its worker has it");

    assert_matches!(runs.take_over(&Scope::write([id])).await?.as_slice(), [_]);
    paused.resume();
    let ended = within("the end of the worker", applying.wait_with_output()).await??;
    drop(docker);
    assert!(!ended.status.success(), "a stopped run reports a release: {ended:?}");
    let events = runs.child(&id.to_string()).child("events").document::<Vec<RunEvent>>("0").read().await?.unwrap_or_default();
    let cursor = events.last().ok_or("the first attempt recorded no events")?.sequence;

    let cancelled = operate("cancel", &[]).await?;
    assert_matches!(cancelled.status, RunState::Cancelled { .. } if cancelled.end == Some(cursor));
    assert!(runs.inspect::<Uuid, Value>().await?.state.is_empty(), "a finished run is still queued");
    operate("resume", &[]).await?;
    let report = operate("follow", &["--after", &cursor.to_string()]).await?;
    assert_matches!(report.status, RunState::Succeeded { .. });
    assert_eq!(report.events.first().map(|event| (event.attempt, event.sequence)), Some((2, cursor + 1)));
    Ok(())
}
