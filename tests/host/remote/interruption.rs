use core::error::Error;
use std::sync::Arc;

use hyper::Method;
use serde_json::{Value, json};
use zirbana_faults::{Broken, Fault, Line, sweep};

use crate::support::machine::{Machine, answering, app, routed};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_release_killed_after_any_container_change_keeps_answering_and_the_next_apply_finishes_it() -> Result<(), Broken<Box<dyn Error>>> {
    sweep(Fault::KilledAfter, 4, async |line: &Arc<Line>| {
        let machine = Machine::start("cut").await?;
        let environment = routed("app:web/process:serve");
        let version = |word: &str| -> Value { json!([app("web", &json!({}), &json!({ "serve": answering(word), "migrate": { "entry": ["true"], "run": "release" } }))]) };
        machine.define(&version("first"), &environment)?;
        machine.converge().await?;
        assert_eq!(machine.served("example.org").await?, "first");

        machine.define(&version("second"), &environment)?;
        machine.through(line, |method, uri| *method != Method::GET && *method != Method::HEAD && uri.path().contains("/containers/") && !uri.path().ends_with("/exec"))?;
        drop(line.until_killed(machine.engine(&["apply", "production"]).output()).await);
        let during = machine.served("example.org").await?;
        assert!(["first", "second"].contains(&during.as_str()), "the route answers {during:?} after the kill");

        machine.through(&Arc::new(Line::intact()), |_, _| false)?;
        machine.converge().await?;
        let (served, running) = (machine.served("example.org").await?, machine.running().await?);
        assert_eq!((served.as_str(), running.keys().map(String::as_str).collect::<Vec<_>>()), ("second", vec!["app.web.serve.1", "app.web.serve.2", "ingress.proxy"]), "{running:?}");
        machine.converge().await?;
        assert_eq!(machine.running().await?, running, "a repeated apply changes nothing");
        Ok(())
    })
    .await
    .map(drop)
}
