use core::error::Error;

use axum::extract::Path;
use axum::routing::get;
use axum::{Json, Router};
use rstest::rstest;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::{net::UnixListener, process::Command};
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::{Address, LOCAL, ProcessReference};
use zirbana_deployment::ownership::{NAMESPACE, WorkloadLabel, checkout};
use zirbana_docker::Label;
use zirbana_provisioning::graph::Action;

use super::{CommandOutput, Project};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::of_the_task(|task: &ProcessReference| Address::from(task))]
#[case::of_its_app(|task: &ProcessReference| Address::from(&task.app))]
fn logs_select_the_recorded_task_among_exited_containers(#[case] select: fn(&ProcessReference) -> Address) -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(r#"apps: [{ id: "app:site", source: { node: { path: "./site" } }, processes: { migrate: { entry: ["true"], run: "release" } } }]"#)?;
    let task = "app:site/process:migrate".parse::<ProcessReference>()?;
    let owner = checkout(&literal!(Name, "tools"), &fs_err::canonicalize(&project.folder)?);
    let asked = select(&task).to_string();
    let latest = Uuid::from_u128(1);
    let at = "2026-12-24T10:00:00.000000000Z";
    project.update_state(LOCAL, |state| {
        let attempt = json!({ "started": { "purpose": { "seed": "app:site/database:db" }, "container": latest, "at": at } });
        let address = Address::from(&task);
        state.records.entry(address.clone()).or_default().intend(&address, Action::Run, Value::Null, attempt, None)?;
        Ok(())
    })?;
    let summary = |id: Uuid| {
        let name = owner.container_name(format_args!("app.{}.{id}", task.hostname()));
        let mut labels = owner.labels();
        labels.extend([(NAMESPACE.key(Label::Name), name.clone()), (NAMESPACE.key(WorkloadLabel::Application), task.hostname().to_string())]);
        json!({ "Id": id, "Names": [format!("/{name}")], "State": "exited", "Labels": labels })
    };
    let held = [Uuid::nil(), latest, Uuid::max()].map(summary);
    let logs = async move |Path((_version, id)): Path<(String, Uuid)>| {
        let line = format!("{at} \"{id}\"\n");
        let length = u32::try_from(line.len()).map_err(|_| axum::http::StatusCode::PAYLOAD_TOO_LARGE)?;
        Ok::<_, axum::http::StatusCode>([&[1, 0, 0, 0], length.to_be_bytes().as_slice(), line.as_bytes()].concat())
    };
    let router = Router::new().route("/{version}/containers/json", get(async move || Json(held))).route("/{version}/containers/{id}/logs", get(logs)).fallback(async || Json(json!({})));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let answer = runtime.block_on(async {
        let _docker = AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(project.docker())?, router).into_future()));
        Command::from(project.engine(&["logs", &asked])).output().await.map(CommandOutput::from)
    })?;
    assert_eq!(answer.report::<Uuid>(ExitCode::Ok)?, latest, "{asked}");
    Ok(())
}
