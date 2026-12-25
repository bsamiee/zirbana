#![feature(default_field_values)]

mod assignments;
mod connections;
mod names;
mod network;
mod selection;
mod services;
mod supervision;

use nonempty_collections::NEVec;
use zirbana::app::App;
use zirbana::errors::{InvalidValue, Refusal};
use zirbana::project::DocumentError;
use zirbana_placement::PlanError;
use zirbana_placement::placement::{Candidates, Placement, placed};
use zirbana_placement::services::NativeNames;
use zirbana_placement_tests::{observed, solved};
use zirbana_project_tests::{checked, decode};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Value(#[from] InvalidValue),
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error("app connections refused: {0:?}")]
    Bindings(NEVec<PlanError>),
    #[error("the case holds no {0}")]
    Missing(&'static str),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn app(name: &str, resources: &str) -> String { format!(r#"{{"id":"app:{name}","source":{{"node":{{"path":"{name}"}}}},"resources":{{{resources}}}}}"#) }

fn sending_database(app: &App) -> Option<&'static str> { ["audit", "db"].into_iter().find(|key| app.resources.keys().any(|held| held.as_ref() == *key)) }

fn backend(stated: &str, machines: &[&str], apps: &[String], fields: &str) -> String {
    let machines = machines.iter().map(|name| format!(r#"{{"id":"machine:{name}","capacity":{{"ssh":{{"host":"{name}.example.net"}}}}}}"#)).collect::<Vec<_>>().join(",");
    let environment = format!(r#"{{"id":"environment:production","machines":[{machines}]{fields}}}"#);
    format!(r#"{{"schema":"<version>","backend":"studio"{stated},"apps":[{}],"environments":[{environment}]}}"#, apps.join(","))
}

fn production(apps: &[String], fields: &str) -> String { backend("", &["web"], apps, fields) }

fn planned(text: &str) -> Result<Result<Placement<Candidates, Candidates>, NEVec<Refusal>>, Failure> {
    let document = match checked(text)? {
        Ok(document) => document,
        Err(refusals) => return Ok(Err(refusals)),
    };
    let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
    Ok(placed(&document, environment, &NativeNames::default()))
}

fn realized(text: &str) -> Result<Placement, Failure> {
    let document = decode(text)?;
    let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
    Ok(solved(&document, environment, observed(environment))?)
}
