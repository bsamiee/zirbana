use core::{error::Error, iter, num::NonZero};
use std::{borrow::Cow, collections::BTreeMap, env, ffi::OsStr, path::Path};

use nonempty_collections::NEVec;
use rstest::rstest;
use serde_json::{Deserializer, Value, json};
use tempfile::TempDir;
use tokio::process::Command;
use tokio::runtime::Builder;
use url::form_urlencoded;
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, online};
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::Attempt;
use zirbana_code_hosts::github::actions::login::Login;
use zirbana_code_hosts::github::actions::workflow::{
    Access, Concurrency, Dispatch, Environment, Expression, Input, InputType, Job, Queue, Runner, Step, Trigger, Triggers, Work, Workflow, escape_pattern,
};
use zirbana_code_hosts::github::actions::{Context, Event};

use crate::{COMMIT, REPOSITORY, run};

// --- [VALUES] --------------------------------------------------------------------------

const HEAD: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
const REQUEST_TOKEN: &str = "actions-request-token";
const ASSERTION: &str = "header.claims.signature";
const ISSUED: &str = "issued-store-token";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn assignments(text: &str) -> BTreeMap<String, String> {
    let mut lines = text.split('\n');
    let next = || {
        let (name, delimiter) = lines.by_ref().find(|line| !line.is_empty())?.split_once("<<")?;
        let value = lines.by_ref().take_while(|line| *line != delimiter).collect::<Vec<_>>().join("\n");
        Some((name.to_owned(), value))
    };
    iter::from_fn(next).collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn in_job(event: &str, reference: &str, run: impl AsyncFnOnce(Context, &Path) -> Outcome) -> Outcome {
    let folder = TempDir::new()?;
    let [payload, output] = ["event.json", "output"].map(|name| folder.path().join(name));
    let contents = json!({
        "number": 1,
        "pull_request": { "number": 1, "created_at": "2011-01-26T19:01:12Z", "base": { "ref": "main", "sha": COMMIT }, "head": { "ref": "new-topic", "sha": HEAD } },
        "commits": [{ "id": HEAD }, { "id": COMMIT }],
        "inputs": { "from": "staging" },
        "merge_group": { "head_sha": COMMIT, "head_ref": reference, "base_ref": "refs/heads/release/1.2", "base_sha": HEAD }
    });
    fs_err::write(&payload, contents.to_string())?;
    let variables: [(&str, &OsStr); 11] = [
        ("GITHUB_ACTIONS", "true".as_ref()),
        ("GITHUB_SERVER_URL", "https://github.com".as_ref()),
        ("GITHUB_REPOSITORY", "acme/shop".as_ref()),
        ("GITHUB_REPOSITORY_ID", "1296269".as_ref()),
        ("GITHUB_RUN_ID", "173".as_ref()),
        ("GITHUB_RUN_ATTEMPT", "2".as_ref()),
        ("GITHUB_SHA", COMMIT.as_ref()),
        ("GITHUB_EVENT_NAME", event.as_ref()),
        ("GITHUB_REF", reference.as_ref()),
        ("GITHUB_EVENT_PATH", payload.as_ref()),
        ("GITHUB_OUTPUT", output.as_ref()),
    ];
    temp_env::with_vars(variables.map(|(name, value)| (name, Some(value))), || {
        Builder::new_current_thread().enable_all().build()?.block_on(async {
            let context = Context::current().await?.ok_or("no Actions job")?;
            run(context, &output).await
        })
    })
}

fn issued(request: &Request<Bytes>) -> Option<Value> {
    let header = |name: &str| request.headers().get(name)?.to_str().ok();
    let body = || serde_path_to_error::deserialize::<_, Value>(&mut Deserializer::from_slice(request.body())).ok();
    let asks = |parameters: [(&str, &str); 2]| form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes()).eq(parameters.map(|(name, value)| (Cow::from(name), Cow::from(value))));
    let (is_valid, answer) = match (header("host")?, request.uri().path()) {
        ("actions.test", "/token") =>
            (asks([("api-version", "2.0"), ("audience", "https://store.test")]) && header("authorization")?.strip_prefix("Bearer ") == Some(REQUEST_TOKEN), json!({ "value": ASSERTION })),
        ("api.doppler.com", "/v3/auth/oidc") => (body()? == json!({ "identity": "deployer", "token": ASSERTION }), json!({ "token": ISSUED })),
        ("bao.test", "/v1/auth/github/login") => (body()? == json!({ "role": "deployer", "jwt": ASSERTION }) && header("x-vault-namespace")? == "team", json!({ "auth": { "client_token": ISSUED } })),
        _ => return None,
    };
    is_valid.then_some(answer)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::branch("push", "refs/heads/release/1.2", |commits: [Commit; 2]| Event::Push { branch: Some("release/1.2".to_owned()), commits: commits.into() }, COMMIT)]
#[case::tag("push", "refs/tags/v1", |commits: [Commit; 2]| Event::Push { branch: None, commits: commits.into() }, COMMIT)]
#[case::pull_request("pull_request", "refs/pull/1/merge", |_: [Commit; 2]| Event::PullRequest { number: NonZero::<u64>::MIN }, HEAD)]
#[case::pull_request_target("pull_request_target", "refs/heads/main", |_: [Commit; 2]| Event::PullRequestTarget { number: NonZero::<u64>::MIN }, HEAD)]
#[case::merge_group("merge_group", "refs/heads/gh-readonly-queue/release/1.2/pr-1", |_: [Commit; 2]| Event::MergeGroup { base: "release/1.2".to_owned() }, COMMIT)]
#[case::dispatch("workflow_dispatch", "refs/heads/main", |_: [Commit; 2]| Event::WorkflowDispatch { inputs: [("from".to_owned(), "staging".to_owned())].into() }, COMMIT)]
fn a_job_runs_for_the_commit_its_event_is_about(#[case] name: &str, #[case] reference: &str, #[case] event: fn([Commit; 2]) -> Event, #[case] sha: &str) -> Outcome {
    in_job(name, reference, async |context, _| {
        let commit = |sha: &str| Ok::<_, Box<dyn Error>>(Commit { repository: REPOSITORY.try_into()?, id: sha.parse()? });
        assert_eq!((context.event, context.commit), (event([commit(HEAD)?, commit(COMMIT)?]), commit(sha)?), "{name} on {reference}");
        assert_eq!((context.run.attempt_url().as_str(), Attempt::from(&context.run), &context.run), ("https://github.com/acme/shop/actions/runs/173/attempts/2", Attempt::Repeated, &run(173)?));
        Ok(())
    })
}

#[test]
fn an_output_keeps_its_value_and_the_outputs_after_it() -> Outcome {
    in_job("schedule", "refs/heads/main", async |context, output| {
        let values = [("empty", ""), ("json", r#"{"digest":"a<<b=c"}"#), ("lines", "first\n\nthird\n"), ("delimiters", "EOF\nEOF_\nEOF____\nEOF"), ("last", "1")];
        for (name, value) in values {
            context.set_output(name, value).await?;
        }
        assert_eq!(assignments(&fs_err::read_to_string(output)?), values.map(|(name, value)| (name.to_owned(), value.to_owned())).into());
        Ok(())
    })
}

#[test]
fn a_branch_name_stands_for_itself_in_filters_and_conditions() {
    let branch = r"it's\a*b?c+d[e]f!g";
    assert_eq!((escape_pattern(branch), Expression::literal(branch).to_string()), (r"it's\\a\*b\?c\+d\[e\]f\!g".to_owned(), r"'it''s\a*b?c+d[e]f!g'".to_owned()));
}

#[test]
fn a_job_behind_a_deployment_reads_its_output() -> Outcome {
    let context = Expression::context;
    let (named, from) = (|name: &str| name.to_owned(), context("inputs.from"));
    let deploy = Job {
        runs_on: Runner::Group { group: named("deployers"), labels: vec![named("linux")] },
        environment: Some(Environment { name: named("production"), .. }),
        concurrency: Some(Concurrency { group: named("production"), .. }),
        permissions: [(named("contents"), Access::Read)].into(),
        outputs: [(named("waits_for"), context("steps.deploy.outputs.waits_for"))].into(),
        steps: vec![Step { id: Some(named("deploy")), env: [(named("SOURCE"), (from | Expression::literal("main")).embedded())].into(), ..Step::run(named("./deploy")) }],
        ..
    };
    let hold = Job {
        needs: vec![named("deploy")],
        condition: Some(!Expression::call("cancelled", []) & context("needs.deploy.outputs.waits_for").is_set()),
        runs_on: "ubuntu-latest".into(),
        concurrency: Some(Concurrency { group: named("hold"), queue: Queue::CancelInProgress }),
        permissions: [(named("deployments"), Access::Write)].into(),
        steps: vec![Step::uses("acme/hold@v1", [("environment", named("production"))])],
        ..
    };
    let input = Input { kind: InputType::Choice { options: NEVec::new(named("staging")) }, required: true, default: Some("staging".into()), .. };
    let on = Triggers { push: Some(Trigger { branches: vec![named("main")], .. }), workflow_dispatch: Some(Dispatch { inputs: [(named("from"), input)].into() }), .. };
    let workflow = Workflow { name: named("Deploy"), on, jobs: [(named("deploy"), deploy), (named("hold"), hold)].into(), .. };
    let expected = json!({
        "name": "Deploy",
        "on": {
            "push": { "branches": ["main"] },
            "workflow_dispatch": { "inputs": { "from": { "type": "choice", "options": ["staging"], "required": true, "default": "staging" } } }
        },
        "permissions": {},
        "jobs": {
            "deploy": {
                "runs-on": { "group": "deployers", "labels": ["linux"] },
                "environment": { "name": "production", "deployment": true },
                "concurrency": { "group": "production", "queue": "single" },
                "permissions": { "contents": "read" },
                "outputs": { "waits_for": "${{ steps.deploy.outputs.waits_for }}" },
                "steps": [{ "id": "deploy", "run": "./deploy", "shell": "bash", "env": { "SOURCE": "${{ (inputs.from || 'main') }}" } }]
            },
            "hold": {
                "if": "${{ (!(cancelled()) && needs.deploy.outputs.waits_for != '') }}",
                "needs": ["deploy"],
                "runs-on": ["ubuntu-latest"],
                "concurrency": { "group": "hold", "cancel-in-progress": true },
                "permissions": { "deployments": "write" },
                "steps": [{ "uses": "acme/hold@v1", "with": { "environment": "production" } }]
            }
        }
    });
    assert_eq!(serde_json::to_value(&workflow)?, expected);
    Ok(())
}

#[rstest]
#[case::doppler(Login::Doppler {
    identity: Expression::literal("deployer"),
    audience: Some(Expression::literal("https://store.test")),
    variable: Expression::literal("TEAM_TOKEN"),
})]
#[case::openbao(Login::OpenBao {
    address: Expression::literal("https://bao.test/"),
    mount: Expression::literal("github"),
    role: Expression::literal("deployer"),
    namespace: Some(Expression::literal("team")),
    audience: Some(Expression::literal("https://store.test")),
    variable: Expression::literal("TEAM_TOKEN"),
})]
fn a_store_login_exports_its_token_without_showing_any_in_the_process_list(#[case] login: Login) -> Outcome {
    let Step { work: Work::Run { run, .. }, env, .. } = Step::from(login) else { return Err("the login runs no script".into()) };
    let folder = TempDir::new()?;
    let [listed, exported] = ["listed", "exported"].map(|name| folder.path().join(name));
    let listing = ["curl", "jq"].map(|tool| format!("{tool}() {{ printf '%s\\n' \"$@\" >>\"$LISTED\"; command {tool} \"$@\"; }}\n"));
    let script = [listing.concat(), run].concat();
    online(Answers(issued), async |_| {
        let output = Command::new("bash")
            .args(["--noprofile", "--norc", "-eo", "pipefail", "-c", &script])
            .envs(env.iter().map(|(name, value)| (name, value.replace("${{ '", "").replace("' }}", ""))))
            .envs([("LISTED", &listed), ("GITHUB_ENV", &exported)])
            .env("CURL_CA_BUNDLE", env::var_os("SSL_CERT_FILE").ok_or("the internet states its authority")?)
            .env("ACTIONS_ID_TOKEN_REQUEST_URL", "https://actions.test/token?api-version=2.0")
            .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", REQUEST_TOKEN)
            .kill_on_drop(true)
            .output()
            .await?;
        assert_eq!((output.status.success(), str::from_utf8(&output.stdout)?), (true, format!("::add-mask::{ISSUED}\n").as_str()), "{output:?}");
        assert_eq!(fs_err::read_to_string(&exported)?, format!("TEAM_TOKEN={ISSUED}\n"));
        let listed = fs_err::read_to_string(&listed)?;
        let shown = [REQUEST_TOKEN, ASSERTION, ISSUED].into_iter().filter(|token| listed.contains(token)).collect::<Vec<_>>();
        assert_eq!(shown, [""; 0], "tokens in the process list");
        Ok(())
    })
}
