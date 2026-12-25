use core::error::Error;

use axum::http::Uri;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use rstest::rstest;
use serde_json::{Value, json};
use tokio::net::UnixListener;
use tokio::process::Command;
use tokio_util::task::AbortOnDropHandle;
use zirbana::literal;
use zirbana::reference::{Address, LOCAL, ProcessReference};
use zirbana_deployment::ownership::{NAMESPACE, checkout};
use zirbana_docker::Label;
use zirbana_provisioning::graph::Action;
use zirbana_state::records::Fingerprint;

use super::{Answer, Project};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::of_the_task("app:site/process:migrate")]
#[case::of_its_app("app:site")]
fn logs_read_what_a_local_task_printed(#[case] asked: &str) -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(r#"apps: [{ id: "app:site", source: { node: { path: "./site" } }, processes: { migrate: { entry: ["true"], run: "release" } } }]"#)?;
    let task = "app:site/process:migrate".parse::<ProcessReference>()?;
    let owner = checkout(&literal!(Name, "tools"), &fs_err::canonicalize(&project.folder)?);
    let [ran, earlier] = ["9f0c", "77aa"].map(|run| format!("zirbana.{owner}.app.site.migrate.{run}"));
    project.record(LOCAL, |state| {
        let same = Fingerprint::of(&"first")?;
        let attempt = json!({ "purpose": { "release": { "contents": same, "data": same } }, "machine": null, "name": ran, "container": "migration", "exit": 1, "ran": ran });
        state.records.entry(Address::from(&task)).or_default().intend(Action::Run, Value::Null, attempt);
        Ok(())
    })?;
    let summary = |id: &str, name: &str| {
        let labels = json!({ NAMESPACE.key(Label::Project): owner.to_string(), NAMESPACE.key(Label::Name): name, "zirbana.application": task.hostname().to_string() });
        json!({ "Id": id, "Names": [format!("/{name}")], "State": "exited", "Labels": labels })
    };
    let held = json!([summary("migration", &ran), summary("earlier", &earlier)]);
    let router = Router::new().fallback(async move |request: Uri| -> Response {
        match request.path() {
            path if path.ends_with("/containers/json") => Json(held).into_response(),
            path if path.ends_with("/logs") => {
                let line = format!("2026-12-24T10:00:00.000000000Z printed by {}\n", path.rsplit('/').nth(1).unwrap_or_default());
                [&[1, 0, 0, 0], u32::try_from(line.len()).unwrap_or_default().to_be_bytes().as_slice(), line.as_bytes()].concat().into_response()
            }
            _ => Json(json!({})).into_response(),
        }
    });
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let answer = runtime.block_on(async {
        let _docker = AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(project.docker())?, router).into_future()));
        Command::from(project.engine(&["logs", asked])).output().await.map(Answer::from)
    })?;
    assert_eq!(answer, Answer { status: Some(0), stdout: "printed by migration\n".to_owned(), stderr: String::new() });
    Ok(())
}
