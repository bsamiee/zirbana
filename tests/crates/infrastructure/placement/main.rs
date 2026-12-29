#![feature(default_field_values)]

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::errors::{InvalidValue, Refusal};
use zirbana::project::{Document, DocumentError};
use zirbana::{app::App, environment::Environment};
use zirbana::{reference::Address, resource::Request};
use zirbana_placement::PlanError;
use zirbana_placement::placement::{Intent, Placement, placed};
use zirbana_placement::services::NativeNames;
use zirbana_placement_tests::{observed, solved};
use zirbana_project_tests::{checked, decode};

// --- [MODULES] -------------------------------------------------------------------------

mod assignments;
mod connections;
mod names;
mod network;
mod reach;
mod selection;
mod services;
mod supervision;

// --- [VALUES] --------------------------------------------------------------------------

const DB: &str = r#""db":{"postgres":{}}"#;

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
    #[error(transparent)]
    Url(#[from] url::ParseError),
    #[error("app connections refused: {0:?}")]
    Bindings(NEVec<PlanError>),
    #[error("the case holds no {0}")]
    Missing(&'static str),
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn app(name: &str, resources: &str) -> String { format!(r#"{{"id":"app:{name}","source":{{"node":{{"path":"{name}"}}}},"resources":{{{resources}}}}}"#) }

fn web_app(name: &str, resources: &str, process: &str) -> String {
    format!(r#"{{"id":"app:{name}","source":{{"node":{{"path":"{name}"}}}},"resources":{{{resources}}},"processes":{{"web":{process}}}}}"#)
}

fn sending_database(app: &App) -> Option<Address> { app.resources.iter().find_map(|(key, request)| matches!(request, Request::Postgres(_)).then(|| request.address(&app.id, key))) }

fn backend(stated: &str, machines: &[&str], apps: &[String], fields: &str) -> String {
    let machines = machines.iter().map(|name| format!(r#"{{"id":"machine:{name}","capacity":{{"ssh":{{"host":"{name}.example.net"}}}}}}"#)).join(",");
    let environment = format!(r#"{{"id":"environment:production","machines":[{machines}]{fields}}}"#);
    format!(r#"{{"schema":"<version>","backend":"studio"{stated},"apps":[{}],"environments":[{environment}]}}"#, apps.join(","))
}

fn production(apps: &[String], fields: &str) -> String { backend("", &["web"], apps, fields) }

fn target(document: &Document) -> Result<&Environment, Failure> { document.environments.first().ok_or(Failure::Missing("environment")) }

fn planned(text: &str) -> Result<Result<Intent, NEVec<Refusal>>, Failure> {
    Ok(match checked(text)? {
        Ok(document) => placed(&document, target(&document)?, &NativeNames::default()),
        Err(refusals) => Err(refusals),
    })
}

fn realized(text: &str) -> Result<Placement, Failure> {
    let document = decode(text)?;
    let environment = target(&document)?;
    Ok(solved(&document, environment, observed(environment))?)
}
