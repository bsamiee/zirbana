use core::error::Error;
use std::collections::BTreeMap;
use std::process::Output;

use serde_json::{Value, json};

use crate::support::machine::{Machine, answering, app, routed, with};
use crate::support::succeeded;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn declared(name: &str, word: &str, task: Option<&str>) -> Value {
    let migrate = task.map(|command| json!({ "migrate": { "entry": [command], "run": "release" } })).unwrap_or_default();
    app(name, &json!({}), &with(json!({ "serve": answering(word) }), &migrate))
}

async fn oldest(machine: &Machine) -> Result<String, Box<dyn Error>> {
    let first = machine.state().await?.history().next_back().ok_or("nothing was released")?;
    Ok(first.apps.get("web").ok_or("the first release holds no web")?.to_string())
}

async fn beside_web(machine: &Machine) -> Result<BTreeMap<String, String>, Box<dyn Error>> { Ok(machine.running().await?.into_iter().filter(|(unit, _)| !unit.starts_with("app.web.")).collect()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_rollback_returns_the_changed_app_alone_and_the_next_one_returns_it_forward() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("return").await?;
    for word in ["first", "second"] {
        machine.define(&json!([declared("blog", "same", None), declared("web", word, None)]), &routed("app:web/process:serve"))?;
        machine.converge().await?;
    }
    let unchanged = beside_web(&machine).await?;
    for word in ["first", "second"] {
        succeeded(machine.engine(&["rollback", "production", "--apply"]).output().await?)?;
        assert_eq!((machine.served("example.org").await?.as_str(), beside_web(&machine).await?), (word, unchanged.clone()));
    }
    Ok(())
}

#[tokio::test]
async fn an_app_returns_by_its_own_release_past_a_task_of_its_neighbor() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("neighbor").await?;
    let route = routed("app:web/process:serve");
    machine.define(&json!([declared("blog", "first", None), declared("web", "first", None)]), &route)?;
    machine.converge().await?;
    let earlier = oldest(&machine).await?;
    machine.define(&json!([declared("blog", "second", Some("true")), declared("web", "second", None)]), &route)?;
    machine.converge().await?;
    assert_eq!(machine.served("example.org").await?, "second");

    let neighbor = beside_web(&machine).await?;
    succeeded(machine.engine(&["rollback", "production", "--apply", "--to", &earlier]).output().await?)?;
    assert_eq!((machine.served("example.org").await?.as_str(), beside_web(&machine).await?), ("first", neighbor));
    Ok(())
}

#[tokio::test]
async fn an_app_never_returns_past_a_task_of_its_own() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("passed-task").await?;
    for (word, task) in [("first", None), ("second", Some("true"))] {
        machine.define(&json!([declared("web", word, task)]), &routed("app:web/process:serve"))?;
        machine.converge().await?;
    }
    let Output { status, stderr, .. } = machine.engine(&["rollback", "production", "--apply"]).output().await?;
    let reason = String::from_utf8_lossy(&stderr);
    assert!(!status.success() && reason.contains("app:web/process:migrate"), "{status}\n{reason}");
    assert_eq!(machine.served("example.org").await?, "second");
    Ok(())
}
