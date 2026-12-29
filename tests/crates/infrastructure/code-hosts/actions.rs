use core::{iter, num::NonZero};
use std::{collections::BTreeMap, ffi::OsString, path::Path};

use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use tokio::runtime::Builder;
use zirbana_accounts_tests::Outcome;
use zirbana_code_hosts::actions::workflow::{Expression, escape_pattern};
use zirbana_code_hosts::actions::{Context, Event};
use zirbana_code_hosts_tests::pull;

// --- [FIXTURES] ------------------------------------------------------------------------

const PUSHED: &str = "7638417db6d59f3c431d3e1f261cc637155684cd";
const HEAD: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
const REPOSITORY: u64 = 1_296_269;

fn in_job(event: &str, reference: &str, run: impl AsyncFnOnce(Context, &Path) -> Outcome) -> Outcome {
    let folder = TempDir::new()?;
    let [payload, output] = ["event.json", "output"].map(|name| folder.path().join(name));
    fs_err::write(&payload, json!({ "number": 1, "pull_request": pull(HEAD, Some(REPOSITORY)) }).to_string())?;
    let texts = [
        ("GITHUB_ACTIONS", "true"),
        ("GITHUB_SERVER_URL", "https://github.com"),
        ("GITHUB_REPOSITORY", "acme/shop"),
        ("GITHUB_REPOSITORY_ID", "1296269"),
        ("GITHUB_RUN_ID", "173"),
        ("GITHUB_RUN_ATTEMPT", "2"),
        ("GITHUB_SHA", PUSHED),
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
#[case::branch("push", "refs/heads/release/1.2", Event::Push { branch: Some("release/1.2".to_owned()) }, PUSHED)]
#[case::tag("push", "refs/tags/v1", Event::Push { branch: None }, PUSHED)]
#[case::pull_request("pull_request", "refs/pull/1/merge", Event::PullRequest { number: NonZero::<u64>::MIN }, HEAD)]
#[case::pull_request_target("pull_request_target", "refs/heads/main", Event::PullRequestTarget { number: NonZero::<u64>::MIN }, HEAD)]
#[case::merge_group("merge_group", "refs/heads/gh-readonly-queue/main/pr-1", Event::Other("merge_group".to_owned()), PUSHED)]
fn a_job_runs_for_the_commit_its_event_is_about(#[case] name: &str, #[case] reference: &str, #[case] event: Event, #[case] sha: &str) -> Outcome {
    in_job(name, reference, async |context, _| {
        let Context { run, event: reported, commit } = context;
        assert_eq!((reported, commit.id.to_string(), commit.repository.get()), (event, sha.to_owned(), REPOSITORY), "{name} on {reference}");
        assert_eq!(run.attempt_url().as_str(), "https://github.com/acme/shop/actions/runs/173/attempts/2");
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
    let branch = "it's+new";
    assert_eq!((escape_pattern(branch), Expression::literal(branch).to_string()), (r"it's\+new".to_owned(), "'it''s+new'".to_owned()));
}
