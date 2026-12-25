use core::error::Error;

use serde_json::json;

use crate::support::machine::{Machine, answering, app, routed, unrouted};
use crate::support::succeeded;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_rollback_returns_the_changed_app_alone_and_the_next_one_returns_it_forward() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("return").await?;
    let unchanged = async || -> Result<Vec<String>, Box<dyn Error>> { Ok(machine.running().await?.into_iter().filter(|(unit, _)| !unit.starts_with("app.web.")).map(|(_, id)| id).collect()) };
    for word in ["first", "second"] {
        machine.define(&json!([app("blog", &json!({}), &json!({ "serve": unrouted("same") })), app("web", &json!({}), &json!({ "serve": answering(word) }))]), &routed("app:web/process:serve"))?;
        machine.converge().await?;
    }
    let beside = unchanged().await?;
    for word in ["first", "second"] {
        succeeded(machine.engine(&["rollback", "production", "--apply"]).output().await?)?;
        assert_eq!((machine.served("example.org").await?.as_str(), unchanged().await?), (word, beside.clone()));
    }
    machine.saved(&["rollback", "production"]).await?;
    succeeded(machine.replayed().await?)?;
    assert_eq!((machine.served("example.org").await?.as_str(), unchanged().await?), ("first", beside), "a saved rollback returns the release before the current one");
    let (_, changed) = machine.changes(async { succeeded(machine.replayed().await?) }).await?;
    assert_eq!(changed, Vec::<String>::new(), "a finished rollback repeats without a change");
    Ok(())
}
