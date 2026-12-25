use core::error::Error;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use hyper::{Method, Uri};
use serde_json::{Value, json};
use zirbana_faults::{Broken, Fault, Line, sweep};

use crate::support::machine::{Machine, answering, app, routed};
use crate::support::unique;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn changes_the_release(method: &Method, uri: &Uri) -> bool {
    let is_named = uri.query().is_some_and(|query| query.starts_with("name="));
    *method != Method::GET && (is_named || uri.path().contains("/networks/") || ["/archive", "/stop", "/update"].iter().any(|change| uri.path().ends_with(change)))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_release_killed_after_any_change_keeps_answering_and_the_next_apply_finishes_it() -> Result<(), Broken<Box<dyn Error>>> {
    let environment = routed("app:web/process:serve");
    let version = |word: &str| -> Value { json!([app("web", &json!({}), &json!({ "serve": answering(word), "migrate": { "entry": ["true"], "run": "release" } }))]) };
    let idle = Mutex::new(Vec::<(Machine, String)>::new());
    sweep(Fault::KilledAfter, 4, async |line: &Arc<Line>| {
        let held = idle.lock().pop();
        let (machine, former) = match held {
            Some(held) => held,
            None => {
                let (machine, first) = (Machine::start("cut").await?, unique("version"));
                machine.define(&version(&first), &environment)?;
                machine.converge().await?;
                (machine, first)
            }
        };
        let next = unique("version");
        machine.define(&version(&next), &environment)?;
        machine.through(line, changes_the_release)?;
        drop(line.until_killed(machine.engine(&["apply", "production"]).output()).await);
        let during = machine.served("example.org").await?;
        assert!([&former, &next].contains(&&during), "the route answers {during:?} after the kill");

        machine.through(&Arc::new(Line::intact()), |_, _| false)?;
        machine.converge().await?;
        let running = machine.running().await?;
        assert_eq!((machine.served("example.org").await?, running.keys().map(String::as_str).collect::<Vec<_>>()), (next.clone(), vec!["app.web.serve.1", "app.web.serve.2", "ingress.proxy"]));
        idle.lock().push((machine, next));
        Ok(())
    })
    .await
    .map(drop)
}
