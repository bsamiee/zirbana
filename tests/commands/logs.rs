use core::error::Error;

use axum::extract::Path;
use axum::routing::get;
use axum::{Json, Router};
use rstest::rstest;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::process::Command;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::{Address, LOCAL, ProcessReference};
use zirbana_deployment::host::ownership::{Component, NAMESPACE, checkout};
use zirbana_docker::Label;
use zirbana_provisioning::graph::Action;

use super::{CommandOutput, Project, serve};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::of_the_task(|task: &ProcessReference| Address::from(task))]
#[case::of_its_app(|task: &ProcessReference| Address::from(&task.app))]
#[tokio::test]
async fn logs_select_the_recorded_task_among_exited_containers(#[case] select: fn(&ProcessReference) -> Address) -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(&json!({ "apps": [{ "id": "app:site", "source": { "node": { "path": "./site" } }, "processes": { "migrate": { "entry": ["true"], "run": "release" } } }] }))?;
    let task = "app:site/process:migrate".parse::<ProcessReference>()?;
    let owner = checkout(&literal!(Name, "tools"), &fs_err::canonicalize(&project.folder)?);
    let asked = select(&task).to_string();
    let latest = Uuid::from_u128(1);
    let at = "2026-12-24T10:00:00.000000000Z";
    let (address, attempt) = (Address::from(&task), json!({ "started": { "purpose": { "seed": "app:site/database:db" }, "container": latest, "at": at } }));
    let running = project.update_state(LOCAL, |state| {
        state.records.entry(address.clone()).or_default().intend(&address, Action::Run, Value::Null, attempt, None)?;
        Ok(())
    });
    running.await?;
    let component = Component::Process { process: task.clone(), replica: None };
    let summary = |id: Uuid| {
        let name = owner.container_name(format_args!("app.{}.{id}", task.hostname()));
        let mut labels = owner.labels();
        labels.extend([(NAMESPACE.key(Label::Name), name.clone()), component.label()]);
        json!({ "Id": id, "Names": [format!("/{name}")], "State": "exited", "Labels": labels })
    };
    let held = [Uuid::nil(), latest, Uuid::max()].map(summary);
    let logs = async move |Path((_version, id)): Path<(String, Uuid)>| {
        let line = format!("{at} \"{id}\"\n");
        let length = u32::try_from(line.len()).map_err(|_| axum::http::StatusCode::PAYLOAD_TOO_LARGE)?;
        Ok::<_, axum::http::StatusCode>([&[1, 0, 0, 0], length.to_be_bytes().as_slice(), line.as_bytes()].concat())
    };
    let router = Router::new().route("/{version}/containers/json", get(async move || Json(held))).route("/{version}/containers/{id}/logs", get(logs)).fallback(async || Json(json!({})));
    let _docker = serve(&project.docker(), router)?;
    let answer = CommandOutput::from(Command::from(project.engine(&["logs", &asked])).output().await?);
    assert_eq!(answer.report::<Uuid>(ExitCode::Ok)?, latest, "{asked}");
    Ok(())
}
