use core::{error::Error, iter, num::NonZero};
use std::{collections::BTreeMap, ffi::OsString, path::Path};

use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use tokio::runtime::Builder;
use zirbana_accounts_tests::Outcome;
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::Attempt;
use zirbana_code_hosts::github::actions::workflow::{Access, Concurrency, Dispatch, Environment, Expression, Filter, Input, InputType, Job, Queue, Runner, Step, Triggers, Workflow, escape_pattern};
use zirbana_code_hosts::github::actions::{Context, Event};
use zirbana_code_hosts_tests::pull;

use crate::{COMMIT, REPOSITORY};

// --- [FIXTURES] ------------------------------------------------------------------------

const HEAD: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";

fn in_job(event: &str, reference: &str, run: impl AsyncFnOnce(Context, &Path) -> Outcome) -> Outcome {
    let folder = TempDir::new()?;
    let [payload, output] = ["event.json", "output"].map(|name| folder.path().join(name));
    let contents = json!({
        "number": 1,
        "pull_request": pull(HEAD, Some(REPOSITORY)),
        "commits": [{ "id": HEAD }, { "id": COMMIT }],
        "inputs": { "from": "staging" },
        "merge_group": { "head_sha": COMMIT, "head_ref": reference, "base_ref": "refs/heads/release/1.2", "base_sha": HEAD }
    });
    fs_err::write(&payload, contents.to_string())?;
    let texts = [
        ("GITHUB_ACTIONS", "true"),
        ("GITHUB_SERVER_URL", "https://github.com"),
        ("GITHUB_REPOSITORY", "acme/shop"),
        ("GITHUB_REPOSITORY_ID", "1296269"),
        ("GITHUB_RUN_ID", "173"),
        ("GITHUB_RUN_ATTEMPT", "2"),
        ("GITHUB_SHA", COMMIT),
        ("GITHUB_EVENT_NAME", event),
        ("GITHUB_REF", reference),
    ];
    let files = [("GITHUB_EVENT_PATH", payload), ("GITHUB_OUTPUT", output.clone())];
    let variables = iter::chain(texts.map(|(name, text)| (name, Some(OsString::from(text)))), files.map(|(name, path)| (name, Some(path.into_os_string())))).collect::<Vec<_>>();
    temp_env::with_vars(variables, || {
        Builder::new_current_thread().enable_all().build()?.block_on(async {
            let context = Context::current().await?.ok_or("no Actions job")?;
            run(context, &output).await
        })
    })
}

fn assignments(text: &str) -> BTreeMap<String, String> {
    let mut lines = text.split('\n');
    let next = || {
        let (name, delimiter) = lines.by_ref().find(|line| !line.is_empty())?.split_once("<<")?;
        let value = lines.by_ref().take_while(|line| *line != delimiter).collect::<Vec<_>>().join("\n");
        Some((name.to_owned(), value))
    };
    iter::from_fn(next).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::branch("push", "refs/heads/release/1.2", Event::Push { branch: Some("release/1.2".to_owned()), commits: Vec::new() }, COMMIT)]
#[case::tag("push", "refs/tags/v1", Event::Push { branch: None, commits: Vec::new() }, COMMIT)]
#[case::pull_request("pull_request", "refs/pull/1/merge", Event::PullRequest { number: NonZero::<u64>::MIN }, HEAD)]
#[case::pull_request_target("pull_request_target", "refs/heads/main", Event::PullRequestTarget { number: NonZero::<u64>::MIN }, HEAD)]
#[case::merge_group("merge_group", "refs/heads/gh-readonly-queue/release/1.2/pr-1", Event::MergeGroup { base: "release/1.2".to_owned() }, COMMIT)]
#[case::dispatch("workflow_dispatch", "refs/heads/main", Event::WorkflowDispatch { inputs: [("from".to_owned(), "staging".to_owned())].into() }, COMMIT)]
#[case::unknown("release", "refs/tags/v1", Event::Other("release".to_owned()), COMMIT)]
fn a_job_runs_for_the_commit_its_event_is_about(#[case] name: &str, #[case] reference: &str, #[case] event: Event, #[case] sha: &str) -> Outcome {
    in_job(name, reference, async |context, _| {
        let commit = |sha: &str| Ok::<_, Box<dyn Error>>(Commit { repository: REPOSITORY.try_into()?, id: sha.parse()? });
        let expected = match event {
            Event::Push { branch, .. } => Event::Push { branch, commits: vec![commit(HEAD)?, commit(COMMIT)?] },
            event => event,
        };
        assert_eq!((&context.event, context.commit), (&expected, commit(sha)?), "{name} on {reference}");
        assert_eq!((context.run.attempt_url().as_str(), Attempt::from(&context.run)), ("https://github.com/acme/shop/actions/runs/173/attempts/2", Attempt::Repeated));
        Ok(())
    })
}

#[rstest]
#[case::empty("")]
#[case::json(r#"{"digest":"a<<b=c"}"#)]
#[case::lines("first\n\nthird\n")]
#[case::delimiters("EOF\nEOF_\nEOF____\nEOF")]
fn an_output_keeps_its_value_and_the_outputs_after_it(#[case] value: &str) -> Outcome {
    in_job("schedule", "refs/heads/main", async |context, output| {
        context.set_output("plan", value).await?;
        context.set_output("next", "1").await?;
        let expected = [("plan", value), ("next", "1")].map(|(name, text)| (name.to_owned(), text.to_owned()));
        assert_eq!(assignments(&fs_err::read_to_string(output)?), expected.into(), "{value:?}");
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
    let input = Input { kind: InputType::Choice { options: vec![named("staging")] }, required: true, default: Some("staging".into()), .. };
    let on = Triggers { push: Some(Filter { branches: vec![named("main")], .. }), workflow_dispatch: Some(Dispatch { inputs: [(named("from"), input)].into() }), .. };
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
