use core::error::Error;
use core::pin::pin;
use std::io;
use std::process::Output;
use std::sync::Arc;

use hyper::{Method, Uri};
use jiff::Timestamp;
use rstest::rstest;
use serde_json::json;
use zirbana_faults::{Fault, Line};

use crate::support::machine::{Machine, answering, app, routed};

// --- [FIXTURES] ------------------------------------------------------------------------

fn release(machine: &Machine, word: &str) -> io::Result<()> {
    let processes = json!({ "serve": answering(word), "migrate": { "entry": ["true"], "run": "release" } });
    machine.define(&json!([app("web", &json!({}), &processes)]), &routed("app:web/process:serve"))
}

async fn succeeds(machine: &Machine, arguments: &[&str]) -> Result<(), Box<dyn Error>> {
    let Output { status, stderr, .. } = machine.engine(arguments).output().await?;
    status.success().ok_or_else(|| format!("{arguments:?}: {status}\n{}", String::from_utf8_lossy(&stderr)).into())
}

fn waits_for_a_task(_: &Method, uri: &Uri) -> bool { uri.path().ends_with("/wait") }

fn creates_a_candidate(method: &Method, uri: &Uri) -> bool { *method == Method::POST && uri.query().is_some_and(|query| query.contains("name=zirbana.replacement.") && query.contains(".app.web.serve.")) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::in_its_migration(waits_for_a_task)]
#[case::before_a_candidate(creates_a_candidate)]
#[tokio::test]
async fn a_run_that_lost_its_environment_touches_nothing_its_successor_released(#[case] is_held: fn(&Method, &Uri) -> bool) -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("takeover").await?;
    release(&machine, "first")?;
    machine.converge().await?;

    release(&machine, "second")?;
    let line = Arc::new(Line::new(Fault::Held, 0));
    machine.through(&line, is_held)?;
    let mut former = pin!(async { machine.engine(&["apply", "production"]).output().await });
    let early = line.until_killed(&mut former).await;
    assert!(early.is_none(), "the former run ended before it was held: {early:?}");
    succeeds(&machine, &["state", "unlock", "production"]).await?;
    release(&machine, "third")?;
    machine.converge().await?;
    let (running, since) = (machine.running().await?, Timestamp::now());

    line.release();
    let Output { status, stderr, .. } = former.await?;
    assert!(!status.success(), "the former run reports a release: {}", String::from_utf8_lossy(&stderr));
    assert_eq!((machine.changes(since)?, machine.running().await?), (Vec::new(), running), "what the former run said:\n{}", String::from_utf8_lossy(&stderr));
    assert_eq!(machine.served("example.org").await?, "third");
    machine.converge().await
}
