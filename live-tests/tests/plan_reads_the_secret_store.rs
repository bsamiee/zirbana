//! Slice S2 of `docs/research/phase-07-plan.md`, its live read: `zirbana plan <environment>` reads the config of the account's Doppler project
//! named for that environment with `DOPPLER_TOKEN`, through one `GET` of Doppler's secrets download, refuses each secret the environment wants
//! that the config lacks by name, plans it as placed once the config holds every one, and is refused with Doppler's own reason for a config the
//! project lacks and for a token Doppler refuses (decisions 191 and 192, gaps 04.2 01 to 04).
//!
//! The case makes its own project, `zirbana-trial-<12 hex digits>`, with an environment `production` and no `staging`, through Doppler's API,
//! which the engine never does (decision 191), and deletes it on every path out before it asserts. A person runs it with a token that makes and
//! deletes projects, a personal or a CLI token:
//! 1. Sets `DOPPLER_TOKEN`, as `DOPPLER_TOKEN=$(doppler configure get token --plain)` does
//! 2. Runs `cargo nextest run -P live -p zirbana-live-tests -E 'test(/^plan_reads_the_secret_store::/)'`

use std::env::VarError;
use std::io;
use std::process::Stdio;

use http_body_util::BodyExt as _;
use hyper::header::{AUTHORIZATION, CONTENT_TYPE};
use hyper::{Method, Request, StatusCode};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use rand::RngExt as _;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

use crate::support::built;

/// What fails the case before it asserts.
#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error("`DOPPLER_TOKEN` is unset or not Unicode")]
    Unset(#[from] VarError),
    /// A call of the case's own that Doppler refused, which leaves the project in its state at that call.
    #[error("Doppler answered {status} to `{method} {path}`: {body}")]
    Refused { method: Method, path: String, status: StatusCode, body: String },
    #[error(transparent)]
    Request(#[from] hyper_util::client::legacy::Error),
    #[error(transparent)]
    Body(#[from] hyper::Error),
    #[error(transparent)]
    Http(#[from] hyper::http::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[tokio::test]
#[expect(clippy::disallowed_methods, reason = "Doppler's token reaches a trial through the variable the engine reads it from, which no argument of a test carries")]
async fn a_named_plan_reads_the_config_of_its_environment_and_refuses_each_secret_it_lacks() -> Result<(), Untried> {
    const API: &str = "https://api.doppler.com/v3";
    let token = std::env::var("DOPPLER_TOKEN")?;
    let client = Client::builder(TokioExecutor::new()).build::<_, String>(HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build());
    // One call of Doppler's API under `path` with `body` as JSON, refused unless Doppler answers 200.
    let called = async |method: Method, path: &str, body: Value| {
        let request = Request::builder().method(method.clone()).uri(format!("{API}{path}")).header(AUTHORIZATION, format!("Bearer {token}")).header(CONTENT_TYPE, "application/json");
        let answer = client.request(request.body(body.to_string())?).await?;
        let status = answer.status();
        let text = String::from_utf8_lossy(&answer.into_body().collect().await?.to_bytes()).into_owned();
        if status == StatusCode::OK { Ok::<(), Untried>(()) } else { Err(Untried::Refused { method, path: path.to_owned(), status, body: text }) }
    };
    let project = format!("zirbana-trial-{}", hex::encode(UnwrapErr(SysRng).random::<[u8; 6]>()));
    let engine = built("zirbana", &["--package", "zirbana-cli"], []).await?;
    // The definition's folder sits in Cargo's folder of this workspace, where its runner finds the declaring package `zirbana` (decision 518):
    // `production` and `staging`, each an owned machine, under a store on B2.
    let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let definition = format!(
        concat!(
            r#"export default {{ schema: "{version}", backend: "tools", "#,
            r#"account: {{ secrets: {{ "doppler.project": {{ name: "{project}" }} }}, store: {{ "backblaze.b2": {{ bucket: "tools-state" }} }} }}, "#,
            r#"environments: [{{ id: "environment:production", machines: [{{ id: "machine:web", capacity: {{ ssh: {{ host: "203.0.113.7" }} }} }}], "#,
            r#"containers: [{{ id: "container:search", image: "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6" }}] }}, "#,
            r#"{{ id: "environment:staging", machines: [{{ id: "machine:stage", capacity: {{ ssh: {{ host: "203.0.113.8" }} }} }}] }}] }};"#,
        ),
        version = env!("CARGO_PKG_VERSION"),
        project = project,
    );
    fs_err::tokio::write(root.path().join("backend.ts"), definition).await?;
    // The exit code, stdout, and stderr of `zirbana plan <environment>` with `given` as `DOPPLER_TOKEN`, written to the case's own output for its
    // report.
    let planned = async |environment: &str, given: &str| {
        let output =
            Command::new(engine.as_std_path()).args(["plan", environment]).current_dir(root.path()).env("DOPPLER_TOKEN", given).env_remove("ZIRBANA_LOG").stdin(Stdio::null()).output().await?;
        let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned());
        tokio::io::stdout().write_all(format!("zirbana plan {environment} ended with {}\n--- stdout\n{stdout}--- stderr\n{stderr}---\n", output.status).as_bytes()).await?;
        io::Result::Ok((output.status.code(), stdout, stderr))
    };
    called(Method::POST, "/projects", json!({ "name": project })).await?;
    let ran = async {
        called(Method::POST, &format!("/environments?project={project}"), json!({ "name": "production", "slug": "production" })).await?;
        let set = async |secrets: Value| called(Method::POST, "/configs/config/secrets", json!({ "project": project, "config": "production", "secrets": secrets })).await;
        set(json!({ "ZIRBANA_ROOT_KEY": "AGE-SECRET-KEY-1TRIAL", "B2_APPLICATION_KEY_ID": "005trial", "B2_APPLICATION_KEY": "K005trial" })).await?;
        let lacking = planned("production", &token).await?;
        set(json!({ "ZIRBANA_MACHINE_WEB_KEY": "-----BEGIN OPENSSH PRIVATE KEY-----" })).await?;
        let holding = planned("production", &token).await?;
        let unconfigured = planned("staging", &token).await?;
        let refused = planned("production", "dp.st.zirbana-trial-refused").await?;
        Ok::<_, Untried>((lacking, holding, unconfigured, refused))
    }
    .await;
    let deleted = called(Method::DELETE, "/projects/project", json!({ "project": project })).await;
    let ((lacking, holding, unconfigured, refused), ()) = (ran?, deleted?);

    let (status, stdout, stderr) = lacking;
    let missing = format!("`machine:web` names secret `ZIRBANA_MACHINE_WEB_KEY`, which the config `production` of Doppler's project `{project}` does not hold\n");
    assert_eq!((status, stdout, stderr.starts_with("error: the definition printed a document this engine refuses") && stderr.ends_with(&missing)), (Some(65), String::new(), true), "{stderr}");
    assert_eq!(holding, (Some(0), "container search: on web\n".to_owned(), String::new()), "every secret held, the environment is planned as placed");
    let absent = format!("error: Doppler answered 404 Not Found to a read of the config `staging` of its project `{project}`: Could not find requested config 'staging'\n");
    assert_eq!(unconfigured, (Some(65), String::new(), absent), "a config the project lacks, refused with Doppler's reason as data the document names");
    let unauthorized = format!("error: Doppler answered 401 Unauthorized to a read of the config `production` of its project `{project}`: Invalid Auth token\n");
    assert_eq!(refused, (Some(77), String::new(), unauthorized), "a token Doppler refuses, refused as a permission");
    Ok(())
}
