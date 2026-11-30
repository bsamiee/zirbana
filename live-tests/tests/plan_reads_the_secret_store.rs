use std::env::VarError;
use std::io;
use std::process::Stdio;

use age::x25519::Identity;
use http_body_util::BodyExt as _;
use hyper::header::{AUTHORIZATION, CONTENT_TYPE};
use hyper::{Method, Request, StatusCode};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use rand::RngExt as _;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::ExposeSecret as _;
use serde::Deserialize;
use serde_json::json;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

use crate::support::built;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error("`{name}` is unset or not Unicode")]
    Unset { name: &'static str, source: VarError },
    #[error("`{method} {url}` answered {status}: {body}")]
    Answered { method: Method, url: String, status: StatusCode, body: String },
    #[error("`zirbana plan production --json` printed no plan this case reads")]
    Unplanned(#[source] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Request(#[from] hyper_util::client::legacy::Error),
    #[error(transparent)]
    Body(#[from] hyper::Error),
    #[error(transparent)]
    Http(#[from] hyper::http::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[tokio::test]
#[expect(clippy::disallowed_methods, reason = "Each vendor's credential reaches a trial through the variable the engine reads it from, which no argument of a test carries")]
async fn a_named_plan_reads_the_config_of_its_environment_and_refuses_each_failed_read_by_its_cause() -> Result<(), Untried> {
    #[derive(Debug, Deserialize)]
    struct Plan {
        placed: Vec<Row>,
        routes: Vec<Row>,
    }
    #[derive(Debug, PartialEq, Eq, Deserialize)]
    struct Row {
        kind: String,
        name: String,
        on: Option<String>,
    }
    const DOPPLER: &str = "https://api.doppler.com/v3";
    const CLOUDFLARE: &str = "https://api.cloudflare.com/client/v4";
    let variable = |name: &'static str| std::env::var(name).map_err(|source| Untried::Unset { name, source });
    let (doppler, cloudflare, account) = (variable("DOPPLER_TOKEN")?, variable("CLOUDFLARE_API_TOKEN")?, variable("CLOUDFLARE_ACCOUNT_ID")?);
    let client = Client::builder(TokioExecutor::new()).build::<_, String>(HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build());
    let called = async |token: &str, method: Method, url: String, body: String| {
        let request = Request::builder().method(method.clone()).uri(&url).header(AUTHORIZATION, format!("Bearer {token}")).header(CONTENT_TYPE, "application/json");
        let answer = client.request(request.body(body)?).await?;
        let status = answer.status();
        let text = String::from_utf8_lossy(&answer.into_body().collect().await?.to_bytes()).into_owned();
        if status.is_success() { Ok(()) } else { Err(Untried::Answered { method, url, status, body: text }) }
    };
    let project = format!("zirbana-trial-{}", hex::encode(UnwrapErr(SysRng).random::<[u8; 6]>()));
    let buckets = format!("{CLOUDFLARE}/accounts/{account}/r2/buckets");
    let engine = built("zirbana", &["--package", "zirbana-cli"], []).await?;
    let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let definition = format!(
        concat!(
            r#"export default {{ schema: "{version}", backend: "{project}", "#,
            r#"network: "tailscale.tailnet", forms: ["doppler.project", "cloudflare.r2"], "#,
            r#"environments: [{{ id: "environment:production", machines: [{{ id: "machine:web", capacity: {{ ssh: {{ host: "203.0.113.7" }} }} }}], "#,
            r#"containers: [{{ id: "container:search", image: "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6" }}] }}, "#,
            r#"{{ id: "environment:staging", machines: [{{ id: "machine:stage", capacity: {{ ssh: {{ host: "203.0.113.8" }} }} }}] }}] }};"#,
        ),
        version = env!("CARGO_PKG_VERSION"),
        project = project,
    );
    fs_err::tokio::write(root.path().join("backend.ts"), definition).await?;
    let planned = async |arguments: &[&str], given: Option<&str>| {
        let mut command = Command::new(engine.as_std_path());
        command.args(arguments).current_dir(root.path()).env_remove("DOPPLER_TOKEN").env_remove("ZIRBANA_LOG").stdin(Stdio::null());
        if let Some(value) = given {
            command.env("DOPPLER_TOKEN", value);
        }
        let output = command.output().await?;
        let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned());
        tokio::io::stdout().write_all(format!("zirbana {} ended with {}\n--- stdout\n{stdout}--- stderr\n{stderr}---\n", arguments.join(" "), output.status).as_bytes()).await?;
        io::Result::Ok((output.status.code(), stdout, stderr))
    };
    called(&doppler, Method::POST, format!("{DOPPLER}/projects"), json!({ "name": project }).to_string()).await?;
    let ran = async {
        let environment = json!({ "name": "production", "slug": "production" }).to_string();
        called(&doppler, Method::POST, format!("{DOPPLER}/environments?project={project}"), environment).await?;
        let set = async |secrets: serde_json::Value| {
            let body = json!({ "project": project, "config": "production", "secrets": secrets }).to_string();
            called(&doppler, Method::POST, format!("{DOPPLER}/configs/config/secrets"), body).await
        };
        let key = Identity::generate().to_string();
        set(json!({ "ZIRBANA_ROOT_KEY": key.expose_secret(), "TAILSCALE_API_KEY": "tskey-api-trial", "CLOUDFLARE_API_TOKEN": cloudflare })).await?;
        let lacking = planned(&["plan", "production"], Some(&doppler)).await?;
        set(json!({ "ZIRBANA_MACHINE_WEB_KEY": "-----BEGIN OPENSSH PRIVATE KEY-----" })).await?;
        called(&cloudflare, Method::POST, buckets.clone(), json!({ "name": format!("{project}-state") }).to_string()).await?;
        let holding = planned(&["plan", "production", "--json"], Some(&doppler)).await;
        let unbucketed = called(&cloudflare, Method::DELETE, format!("{buckets}/{project}-state"), String::new()).await;
        let (holding, ()) = (holding?, unbucketed?);
        let unconfigured = planned(&["plan", "staging"], Some(&doppler)).await?;
        let refused = planned(&["plan", "production"], Some("dp.st.zirbana-trial-refused")).await?;
        let unset = planned(&["plan", "production"], None).await?;
        let unheadable = planned(&["plan", "production"], Some("dp.st.zirbana-trial\n")).await?;
        Ok::<_, Untried>((lacking, holding, unconfigured, refused, unset, unheadable))
    }
    .await;
    let deleted = called(&doppler, Method::DELETE, format!("{DOPPLER}/projects/project"), json!({ "project": project }).to_string()).await;
    let ((lacking, holding, unconfigured, refused, unset, unheadable), ()) = (ran?, deleted?);

    let (status, stdout, stderr) = lacking;
    let missing = format!("`machine:web` names secret `ZIRBANA_MACHINE_WEB_KEY`, which the config `production` of Doppler's project `{project}` does not hold\n");
    assert_eq!((status, stdout, stderr.starts_with("error: the definition printed a document this engine refuses") && stderr.ends_with(&missing)), (Some(65), String::new(), true), "{stderr}");
    let (code, printed, said) = holding;
    assert_eq!((code, said.as_str()), (Some(0), ""), "every secret held, the environment is planned as placed");
    let Plan { placed, routes } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&printed)).map_err(Untried::Unplanned)?;
    let search = Row { kind: "container".to_owned(), name: "search".to_owned(), on: Some("web".to_owned()) };
    assert_eq!((placed.contains(&search), routes), (true, Vec::new()), "the container lands on the one machine of its environment: {placed:?}");
    let absent = format!("error: Doppler's read of the config `staging` of its project `{project}` answered 404 Not Found: Could not find requested config 'staging'\n");
    assert_eq!(unconfigured, (Some(65), String::new(), absent), "a config the project lacks, refused with Doppler's reason as data the document names");
    let unauthorized = format!("error: Doppler's read of the config `production` of its project `{project}` answered 401 Unauthorized: Invalid Auth token\n");
    assert_eq!(refused, (Some(77), String::new(), unauthorized), "a token Doppler refuses, refused as a permission");
    let unnamed = format!("error: `DOPPLER_TOKEN` is unset, where it reads the config `production` of Doppler project `{project}`\n");
    assert_eq!(unset, (Some(78), String::new(), unnamed), "no token, refused as configuration before any call");
    let unsendable = format!(
        "error: Doppler's read of the config `production` of its project `{project}` cannot send its token, which holds a byte no HTTP header carries: builder error: failed to parse header value\n"
    );
    assert_eq!(unheadable, (Some(78), String::new(), unsendable), "a token no header carries, refused as configuration before any call");
    Ok(())
}
