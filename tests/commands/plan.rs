use core::error::Error;
use std::collections::BTreeSet;

use serde_json::{Value, json};
use zirbana::reference::{Address, LOCAL};
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::{Action, Graph, Reason};

use super::{Answer, Project, parsed};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn planned(project: &Project) -> Result<(Graph<Address, Value>, Value), Box<dyn Error>> {
    let answer = Answer::of(&mut project.engine(&["plan", "--json"]))?;
    assert_eq!(answer.status, Some(0), "{}", answer.stderr);
    let mut report = parsed(&answer.stdout)?;
    let changes = report.get_mut("changes").map_or_default(Value::take);
    Ok((serde_path_to_error::deserialize(changes)?, report))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_local_plan_names_the_servers_and_databases_it_makes_while_docker_is_absent() -> Result<(), Box<dyn Error>> {
    let shop = json!([{ "id": "app:shop", "source": { "node": { "path": "apps/shop" } }, "resources": { "db": { "postgres": {} } } }]);
    let (graph, report) = planned(&Project::declaring(&format!("apps: {shop}"))?)?;
    let created = graph.changes().filter(|change| change.action == Action::Create).map(|change| change.address.to_string()).collect::<BTreeSet<_>>();
    assert_eq!((report.get("observed"), created), (Some(&Value::Null), ["app:shop/database:db", "instance:main-app-shop-db/runtime"].map(str::to_owned).into()));
    Ok(())
}

#[test]
fn a_rotated_variable_changes_its_container_and_nothing_else() -> Result<(), Box<dyn Error>> {
    let definition = |token: &str| {
        let container = json!({ "id": "container:cache", "image": format!("cache.invalid/cache@sha256:{}", "0".repeat(64)), "env": { "TOKEN": token } });
        format!(r#"export default {{ schema: "{}", backend: "tools", local: {} }};"#, env!("CARGO_PKG_VERSION"), json!({ "containers": [container] }))
    };
    let project = Project::new(&[("backend.ts", &definition("first"))])?;
    let (missing, _) = planned(&project)?;
    project.record(LOCAL, |state| {
        for change in missing.changes() {
            let record = state.records.entry(change.address.clone()).or_default();
            record.intend(change.action, change.work.clone(), Value::Null);
            record.latest.iter_mut().for_each(|request| request.dependencies = change.needs().into_iter().cloned().collect());
            record.complete(Outputs::default());
        }
        Ok(())
    })?;
    let (standing, before) = planned(&project)?;
    fs_err::write(project.path("backend.ts"), definition("second"))?;
    let (rotated, after) = planned(&project)?;
    let declared = |graph: &Graph<Address, Value>| {
        graph.changes().filter(|change| matches!(change.reason, Reason::Declared(_))).map(|change| (change.address.to_string(), change.reason.clone())).collect::<Vec<_>>()
    };
    let rotation = ("container:cache".to_owned(), Reason::Declared(["environment".to_owned()].into()));
    assert_eq!((declared(&standing), declared(&rotated)), (Vec::new(), vec![rotation]), "what the declaration changes before and after the rotation");
    assert_eq!(before, after, "the rest of the report");
    Ok(())
}
