use core::error::Error;
use std::sync::Arc;

use rstest::rstest;
use rustix::process::Signal;
use serde_json::json;
use zirbana_faults::{Fault, Line};
use zirbana_provisioning::record::Record;

use crate::support::machine::{Machine, answering, app, unrouted};
use crate::support::{interrupt_worker, succeeded};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_rollback_returns_the_changed_app_alone_and_the_next_one_returns_it_forward() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("return").await?;
    let unchanged = async || -> Result<Vec<String>, Box<dyn Error>> { Ok(machine.running().await?.into_iter().filter(|(unit, _)| !unit.starts_with("app.web.")).map(|(_, id)| id).collect()) };
    for word in ["first", "second"] {
        machine
            .define(&json!([app("blog", &json!({}), &json!({ "serve": unrouted("same") })), app("web", &json!({}), &json!({ "serve": answering(word) }))]), &machine.routed("app:web/process:serve"))?;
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

#[rstest]
#[case::a_rollback(&["rollback", "production", "--apply"], false, ["first", "second"])]
#[case::a_rollback_of_one_app(&["rollback", "production", "--apply", "--to"], true, ["first", "second"])]
#[case::an_apply(&["apply", "production"], false, ["second", "first"])]
#[tokio::test]
async fn a_rollback_goes_on_with_the_target_of_an_interrupted_one(#[case] interrupted: &[&str], #[case] is_chosen: bool, #[case] returned: [&str; 2]) -> Result<(), Box<dyn Error>> {
    let (machine, line) = (Machine::start("resumed").await?, Arc::new(Line::new(Fault::KilledAfter, 0)));
    let define = |word: &str| machine.define(&json!([app("web", &json!({}), &json!({ "serve": answering(word) }))]), &machine.routed("app:web/process:serve"));
    define("first")?;
    machine.converge().await?;
    let first = machine.state().await?.record(&"app:web/release".parse()?).and_then(Record::basis).ok_or("the first release is not recorded")?.to_string();
    define("second")?;
    machine.converge().await?;
    define("third")?;
    machine.through(&line, |_, uri| uri.path().ends_with("/containers/create"))?;
    assert!(interrupt_worker(&line, machine.engine(interrupted).args(is_chosen.then_some(&first)), Signal::KILL).await?, "the run ends with its first container");
    machine.reconnect()?;
    for word in returned {
        succeeded(machine.engine(&["rollback", "production", "--apply"]).output().await?)?;
        assert_eq!(machine.served("example.org").await?, word);
    }
    Ok(())
}
