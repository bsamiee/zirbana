use core::iter;
use std::collections::BTreeMap;
use std::{env, os::unix::fs::PermissionsExt};

use async_trait::async_trait;
use axum::http::{StatusCode, header::AUTHORIZATION, header::HOST};
use itertools::Itertools;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::process::Command;
use url::form_urlencoded;
use zirbana::decoding::read;
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, online, reply};

use super::{CommandOutput, Project};

// --- [VALUES] --------------------------------------------------------------------------

const REQUEST_TOKEN: &str = "actions-request-token";
const ASSERTION: &str = "header.claims.signature";
const ISSUED: &str = "issued-store-token";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Generated {
    value: Workflow,
}

#[derive(Debug, Deserialize)]
struct Workflow {
    jobs: BTreeMap<String, Job>,
}

#[derive(Debug, Deserialize)]
struct Job {
    #[serde(default)]
    needs: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    concurrency: Option<Concurrency>,
    steps: Vec<Step>,
}

#[derive(Debug, Deserialize)]
struct Concurrency {
    group: String,
}

#[derive(Debug, Deserialize)]
struct Step {
    id: Option<String>,
    name: Option<String>,
    #[serde(default)]
    run: String,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Debug)]
struct TokenIssuers;

#[async_trait]
impl Cloud for TokenIssuers {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let header = |name: &str| request.headers().get(name).and_then(|value| value.to_str().ok());
        let body = read::<Value>(request.body()).ok();
        let answer = match (header(HOST.as_str()).unwrap_or_default(), request.uri().path()) {
            ("actions.test", "/token") => {
                let query = form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes()).into_owned().collect_vec();
                let expected = [("api-version", "2.0"), ("audience", "https://store.test")].map(|(name, value)| (name.to_owned(), value.to_owned()));
                (query == expected && header(AUTHORIZATION.as_str()) == Some("Bearer actions-request-token")).then(|| json!({ "value": ASSERTION }))
            }
            ("api.doppler.com", "/v3/auth/oidc") => (body == Some(json!({ "identity": "deployer", "token": ASSERTION }))).then(|| json!({ "token": ISSUED })),
            ("bao.test", "/v1/auth/github/login") =>
                (body == Some(json!({ "role": "deployer", "jwt": ASSERTION })) && header("x-vault-namespace") == Some("team")).then(|| json!({ "auth": { "client_token": ISSUED } })),
            _ => None,
        };
        answer.map_or_else(|| reply(StatusCode::FORBIDDEN, "{}"), |body| reply(StatusCode::OK, body.to_string()))
    }

    fn is_near(&self) -> bool { false }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn evaluated(text: &str, variables: &[(&str, &str)]) -> String {
    let operand = |operand: &str| match ["vars.", "secrets."].iter().find_map(|context| operand.trim().strip_prefix(context)) {
        Some(name) => variables.iter().find(|(variable, _)| *variable == name).map(|(_, value)| (*value).to_owned()),
        None => Some(operand.trim().trim_matches('\'').to_owned()),
    };
    let expression = |expression: &str| expression.trim().trim_matches(['(', ')']).split("||").find_map(operand).unwrap_or_default();
    let mut parts = text.split("${{");
    let start = parts.next().unwrap_or_default().to_owned();
    parts.fold(start, |resolved, part| part.split_once("}}").map_or_else(|| resolved.clone(), |(inner, rest)| format!("{resolved}{}{rest}", expression(inner))))
}

fn generated(project: &Project, arguments: &[&str]) -> Outcome<Workflow> { Ok(CommandOutput::capture(&mut project.engine(arguments))?.report::<Generated>(ExitCode::Ok)?.value) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::doppler("Sign in to Doppler", &[("DOPPLER_SERVICE_IDENTITY_ID", "deployer"), ("DOPPLER_OIDC_AUDIENCE", "https://store.test")], "DOPPLER_TOKEN")]
#[case::openbao(
    "Sign in to OpenBao",
    &[
        ("BAO_ADDR", "https://bao.test/"),
        ("BAO_JWT_MOUNT", "github"),
        ("BAO_JWT_ROLE", "deployer"),
        ("BAO_NAMESPACE", "team"),
        ("BAO_OIDC_AUDIENCE", "https://store.test"),
        ("BAO_TOKEN_VARIABLE", "TEAM_TOKEN"),
    ],
    "TEAM_TOKEN"
)]
fn a_store_login_exports_its_token_without_showing_any_in_the_process_list(#[case] login: &str, #[case] variables: &[(&str, &str)], #[case] exported: &str) -> Outcome {
    let project = Project::new(&[("backend.ts", "")])?;
    let arguments = ["delivery", "--json", "pipeline", "--no-definition", "--environment", "production", "--branch", "main", "--runner", "ubuntu-latest", "--engine-version", "1.2.3"];
    let workflow = generated(&project, &arguments)?;
    let step = workflow.jobs.into_values().flat_map(|job| job.steps).find(|step| step.name.as_deref() == Some(login)).ok_or(login)?;
    let [tools, log, environment] = ["tools", "arguments", "environment"].map(|name| project.home.path().join(name));
    fs_err::create_dir(&tools)?;
    for tool in ["curl", "jq"].map(|tool| tools.join(tool)) {
        fs_err::write(&tool, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >>'{}'\nPATH=${{PATH#*:}} exec \"${{0##*/}}\" \"$@\"\n", log.display()))?;
        fs_err::set_permissions(&tool, PermissionsExt::from_mode(0o700))?;
    }
    online(TokenIssuers, async |_| {
        let path = env::var_os("PATH").ok_or("missing PATH")?;
        let output = Command::new("bash")
            .args(["--noprofile", "--norc", "-eo", "pipefail", "-c", &step.run])
            .envs(step.env.iter().map(|(name, value)| (name, evaluated(value, variables))))
            .env("PATH", env::join_paths(iter::chain([tools], env::split_paths(&path)))?)
            .env("CURL_CA_BUNDLE", env::var_os("SSL_CERT_FILE").ok_or("the internet states its authority")?)
            .env("GITHUB_ENV", &environment)
            .env("ACTIONS_ID_TOKEN_REQUEST_URL", "https://actions.test/token?api-version=2.0")
            .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", REQUEST_TOKEN)
            .kill_on_drop(true)
            .output()
            .await?;
        assert_eq!((output.status.success(), str::from_utf8(&output.stdout)?), (true, format!("::add-mask::{ISSUED}\n").as_str()), "{output:?}");
        assert_eq!(fs_err::read_to_string(environment)?, format!("{exported}={ISSUED}\n"));
        let listed = fs_err::read_to_string(log)?;
        let shown = [REQUEST_TOKEN, ASSERTION, ISSUED].into_iter().filter(|token| listed.contains(token)).collect_vec();
        assert_eq!(shown, Vec::<&str>::new(), "tokens in the process list during `{login}`");
        Ok(())
    })
}

#[test]
fn a_pipeline_plans_production_from_the_release_that_staging_completed() -> Outcome {
    let project = Project::new(&[("backend.ts", "")])?;
    let generate = |from: &'static str| {
        ["delivery", "--json", "--from", from, "pipeline", "--no-definition", "--environment", "production", "--branch", "main", "--runner", "ubuntu-latest", "--engine-version", "1.2.3"]
    };
    let jobs = generated(&project, &generate("staging"))?.jobs;
    let stages = ["plan-staging", "promote-staging", "plan-production", "promote-production"].map(|name| {
        let Job { needs, env, concurrency, .. } = jobs.get(name)?;
        let variable = |name: &str| env.get(name).map(String::as_str);
        let tested = (variable("ZIRBANA_DELIVERY_ENVIRONMENT"), variable("ZIRBANA_DELIVERY_FROM"), variable("ZIRBANA_DELIVERY_RELEASE"));
        Some((needs.iter().map(String::as_str).collect_vec(), concurrency.as_ref()?.group.as_str(), tested))
    });
    let release = Some("${{ needs.promote-staging.outputs.release }}");
    let expected = [
        (vec![], "delivery-staging", (Some("staging"), None, None)),
        (vec!["plan-staging"], "delivery-staging", (Some("staging"), None, None)),
        (vec!["promote-staging"], "delivery-production", (Some("production"), Some("staging"), release)),
        (vec!["promote-staging", "plan-production"], "delivery-production", (Some("production"), Some("staging"), release)),
    ];
    assert_eq!(stages, expected.map(Some), "{:?}", jobs.keys());
    let itself = CommandOutput::capture(&mut project.engine(&generate("production")))?;
    assert_eq!(itself.status, Ok(ExitCode::DataErr), "production promotes nothing to itself: {itself:?}");
    Ok(())
}

#[test]
fn a_preview_that_starts_with_data_reads_its_archives_with_the_login_of_its_github_environment() -> Outcome {
    let machines = |name: &str| json!([{ "id": format!("machine:{name}"), "capacity": { "ssh": { "host": "203.0.113.7" } } }]);
    let store = json!({ "s3Compatible": { "bucket": "archives", "endpoint": "https://objects.test", "region": "here", "credential": "ARCHIVES" } });
    let preview = json!({ "environment": "environment:staging", "lifetime": "7d", "data": "environment:production" });
    let declared = json!({
        "apps": [{ "id": "app:web", "source": { "node": { "path": "./web" } }, "resources": { "db": { "postgres": { "copies": {} } } } }],
        "environments": [
            { "id": "environment:production", "machines": machines("production"), "backup": { "store": store } },
            { "id": "environment:staging", "machines": machines("staging") }
        ],
        "delivery": { "github.delivery": { "production": "environment:production", "preview": preview } }
    });
    let project = Project::declaring(&declared)?;
    let arguments = ["delivery", "--json", "pipeline", "--language", "typescript", "--branch", "main", "--runner", "ubuntu-latest", "--engine-version", "1.2.3"];
    let mut workflow = generated(&project, &arguments)?;
    let step = workflow.jobs.remove("preview").into_iter().flat_map(|job| job.steps).find(|step| step.id.as_deref() == Some("delivery")).ok_or("the preview job delivers")?;
    let secrets = [("ARCHIVES_S3_ACCESS_KEY_ID", "reader"), ("ARCHIVES_S3_SECRET_ACCESS_KEY", "reader-secret")];
    let tools = project.home.path().join("tools");
    fs_err::create_dir(&tools)?;
    fs_err::write(tools.join("zirbana"), "#!/bin/sh\nexec env\n")?;
    fs_err::set_permissions(tools.join("zirbana"), PermissionsExt::from_mode(0o700))?;
    let path = env::var_os("PATH").ok_or("missing PATH")?;
    let mut delivering = std::process::Command::new("bash");
    delivering.args(["--noprofile", "--norc", "-eo", "pipefail", "-c", &step.run]).envs(step.env.iter().map(|(name, value)| (name, evaluated(value, &secrets))));
    let given = CommandOutput::capture(delivering.env("PATH", env::join_paths(iter::chain([tools], env::split_paths(&path)))?))?;
    let archives = given.stdout.lines().filter(|line| line.contains("ARCHIVES_")).map(str::to_owned).sorted().collect_vec();
    assert_eq!((&given.status, archives), (&Ok(ExitCode::Ok), secrets.map(|(name, value)| format!("{name}={value}")).to_vec()), "what the engine gets from {step:?}");
    Ok(())
}
