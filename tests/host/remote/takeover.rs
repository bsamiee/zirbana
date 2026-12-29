use core::error::Error;
use core::pin::pin;
use std::collections::BTreeMap;
use std::io;
use std::process::Output;
use std::sync::Arc;

use hyper::{Method, Uri};
use rstest::rstest;
use serde_json::json;
use tokio::time::timeout;
use zirbana_faults::{Fault, Line};

use crate::support::machine::{Machine, WITHIN, app};
use crate::support::succeeded;

// --- [FIXTURES] ------------------------------------------------------------------------

fn release(machine: &Machine, word: &str) -> io::Result<()> {
    let serving = format!("mkdir -p /www && printf {word} > /www/index.html && exec httpd -f -p 8080 -h /www");
    let serve = json!({ "entry": ["sh", "-c", serving], "port": 8080, "keep": { "ready": { "http": "/" }, "stop": { "signal": "KILL" } } });
    machine.define(&json!([app("web", &json!({}), &json!({ "serve": serve, "migrate": { "entry": ["true"], "run": "release" } }))]), &machine.routed("app:web/process:serve"))
}

fn waits_for_a_task(_: &Method, uri: &Uri) -> bool { uri.path().ends_with("/wait") }

fn creates_a_candidate(_: &Method, uri: &Uri) -> bool {
    uri.path().ends_with("/containers/create") && uri.query().is_some_and(|query| query.contains(".incoming.") && query.contains(".app.web.serve."))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::in_its_migration(waits_for_a_task)]
#[case::while_it_creates_a_candidate(creates_a_candidate)]
#[tokio::test]
async fn a_run_that_lost_its_environment_touches_only_what_it_made(#[case] is_held: fn(&Method, &Uri) -> bool) -> Result<(), Box<dyn Error>> {
    let machine = Machine::with_engine("takeover").await?;
    release(&machine, "first")?;
    machine.converge().await?;

    release(&machine, "second")?;
    let line = Arc::new(Line::new(Fault::Held, 0));
    machine.through(&line, is_held)?;
    let mut former = pin!(async { machine.engine(&["apply", "production"]).output().await });
    let early = timeout(WITHIN, line.until_killed(&mut former)).await?;
    assert!(early.is_none(), "the former run ended before it was held: {early:?}");
    succeeded(machine.engine(&["state", "unlock", "production"]).output().await?)?;
    release(&machine, "third")?;
    machine.converge().await?;

    let standing = async || -> Result<_, Box<dyn Error>> {
        let listed = machine.docker.project_containers(&machine.project).await?;
        Ok(listed.into_iter().map(|held| Some((held.id?, (held.names, held.state)))).collect::<Option<BTreeMap<_, _>>>().ok_or("Docker omitted a container identity")?)
    };
    let released = standing().await?;
    let (Output { status, stderr, .. }, changes) = machine
        .changes(async {
            line.release();
            Ok(timeout(WITHIN, former).await??)
        })
        .await?;
    let said = String::from_utf8_lossy(&stderr);
    assert!(!status.success(), "the former run reports a release: {said}");
    assert_eq!(standing().await?, released, "{changes:?}\n{said}");
    let touched = changes.iter().filter(|change| change.split_whitespace().nth(1).is_some_and(|id| released.contains_key(id))).collect::<Vec<_>>();
    assert_eq!((touched, machine.served("example.org").await?.as_str()), (Vec::new(), "third"), "{said}");
    machine.converge().await
}
