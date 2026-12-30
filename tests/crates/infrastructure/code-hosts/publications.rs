use core::{assert_matches, fmt::Debug, future::ready, mem, num::NonZero};
use std::io::{self, ErrorKind};

use rstest::rstest;
use serde_json::{Value, json};
use url::Url;
use zirbana_accounts::ProviderError;
use zirbana_accounts_tests::{Loss, Outcome};
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::{Attempt, Check, CheckOutput, CheckState, CommitState, CommitStatus, Conclusion, Deployment, DeploymentState, DeploymentStatus, DeploymentTier, GitHub, GitHubError};
use zirbana_code_hosts_tests::{State, comment};
use zirbana_faults::Fault;

use crate::{COMMIT, open, with_api};

// --- [FIXTURES] ------------------------------------------------------------------------

fn preview_check(state: CheckState) -> Check {
    let output = CheckOutput { title: "Preview".to_owned(), summary: "Two apps".to_owned(), .. };
    Check { name: "preview".to_owned(), external_id: "release-42".to_owned(), state, output: Some(output), .. }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RECOVERY]

#[rstest]
#[case::comment(async |github: &GitHub, attempt, _: Commit, log: &Url| github.comment(attempt, NonZero::<u64>::MIN, log.as_str()).await)]
#[case::deployment(async |github: &GitHub, attempt, commit: Commit, _: &Url| {
    github.deployment(attempt, commit, Deployment { environment: "pull request", task: "deploy:42", tier: Some(DeploymentTier::Transient), .. }).await
})]
#[case::deployment_status(async |github: &GitHub, attempt, _: Commit, log: &Url| {
    let status = DeploymentStatus { state: DeploymentState::Success, description: "Two apps".to_owned(), log: Some(log.clone()), .. };
    github.deployment_status(attempt, NonZero::<u64>::MIN, &status).await
})]
#[case::commit_status(async |github: &GitHub, attempt, commit: Commit, log: &Url| {
    let status = CommitStatus { context: "preview".to_owned(), state: CommitState::Success, description: "Deployed".to_owned(), log: Some(log.clone()) };
    github.commit_status(attempt, commit, &status).await
})]
fn a_lost_reply_recovers_a_publication_missing_from_the_first_lookup<T: Debug + PartialEq>(#[case] publish: impl AsyncFn(&GitHub, Attempt, Commit, &Url) -> Result<T, GitHubError>) -> Outcome {
    with_api(State { stale_reads: 1, ..State::default() }, async |internet, hosts, github, commit| {
        let log = "https://github.com/acme/shop/actions/runs/42".parse()?;
        let recovered = internet.losing_writes(&Fault::LostReply.at(0), Loss::Closed, publish(github, Attempt::First, commit, &log)).await?;
        {
            let mut state = hosts.state();
            assert_eq!((mem::take(&mut state.listed_latest), internet.written()), (true, 1), "confirmation before reopening {commit:?}");
            state.stale_reads = 1
        };
        let reopened = open("shop").await?;
        let recorded = publish(&reopened, Attempt::Repeated, commit, &log).await?;
        assert_eq!((recorded, hosts.state().listed_latest, internet.written()), (recovered, true, 0), "publication after reopening {commit:?}");
        Ok(())
    })
}

#[test]
fn a_former_owner_can_find_a_cancelled_status_but_cannot_replace_it() -> Outcome {
    let progress = |state| DeploymentStatus { state, .. };
    with_api(State::default(), async |internet, hosts, github, commit| {
        let (id, begun) = (NonZero::<u64>::MIN, progress(DeploymentState::InProgress));
        let cancelled = Fault::CrashAfter.at(0);
        let posting = cancelled.run(github.deployment_status(Attempt::First, id, &begun));
        assert_matches!(internet.losing_writes(&cancelled, Loss::Closed, posting).await, None, "interrupted progress for {commit:?}");
        hosts.state().stale_reads = 3;
        let former = github.clone().fenced(|| ready(Err(io::Error::from(ErrorKind::PermissionDenied))));
        former.deployment_status(Attempt::Repeated, id, &begun).await?;
        assert_eq!(internet.written(), 1, "recovering accepted progress for {commit:?}");
        let refused = former.deployment_status(Attempt::Repeated, id, &progress(DeploymentState::Success)).await;
        assert_matches!((refused, internet.written()), (Err(GitHubError::GitHub(ProviderError::NotSent(cause))), 0) if cause.kind() == ErrorKind::PermissionDenied, "stale success for {commit:?}");
        Ok(())
    })
}

// --- [PAGES]

#[test]
fn a_comment_on_a_later_page_is_found_by_the_link_to_it() -> Outcome {
    let history = (1..=250).map(|id| comment(id, &format!("{COMMIT} {id}"))).collect();
    with_api(State { comments: [(1, history)].into(), ..State::default() }, async |internet, _, github, _| {
        let found = github.comment(Attempt::First, NonZero::<u64>::MIN, &format!("{COMMIT} 250")).await?;
        assert_eq!((found.id.get(), internet.written()), (250, 0), "the last of three pages");
        Ok(())
    })
}

#[rstest]
#[case::read_before("<https://api.github.com/repositories/1296269/issues/1/comments?per_page=100>; rel=\"next\"")]
#[case::another_server("<https://api.example/repositories/1296269/issues/1/comments?after=100>; rel=\"next\"")]
#[case::cut_off("<https://api.github.com/repositories/1296269/issues/1/comments?after=100>; rel=\"next")]
fn a_link_that_cannot_be_followed_leaves_recovery_unresolved(#[case] links: &'static str) -> Outcome {
    with_api(State::default(), async |internet, hosts, github, _| {
        let pull = NonZero::<u64>::MIN;
        let posted = github.comment(Attempt::First, pull, COMMIT).await?;
        {
            let mut state = hosts.state();
            state.stale_reads = 1;
            state.links = Some(links)
        };
        let retry = github.comment(Attempt::Repeated, pull, COMMIT).await;
        assert_matches!((retry, internet.written()), (Err(GitHubError::GitHub(_)), 1), "incomplete lookup for {posted:?} with {links}");
        assert_eq!((github.comment(Attempt::Repeated, pull, COMMIT).await?, internet.written()), (posted, 0), "recovery after a complete lookup");
        Ok(())
    })
}

// --- [REVISIONS]

#[test]
fn a_check_goes_on_as_one_run_through_lost_replies() -> Outcome {
    with_api(State { stale_reads: 1, ..State::default() }, async |internet, hosts, github, commit| {
        let states = [CheckState::InProgress, CheckState::Completed(Conclusion::Success)];
        let lost = [Attempt::First, Attempt::Repeated].into_iter().zip(states);
        let mut runs = Vec::new();
        for (attempt, state) in lost {
            runs.push(internet.losing_writes(&Fault::LostReply.at(0), Loss::Closed, github.check(attempt, commit, &preview_check(state))).await?.get());
        }
        let other = Check { external_id: "release-43".to_owned(), ..preview_check(CheckState::Queued) };
        runs.push(github.check(Attempt::First, commit, &other).await?.get());
        let checks = hosts.state().checks.get(COMMIT).cloned().unwrap_or_default();
        let field = |check: &Value, name: &str| check.get(name).cloned().unwrap_or_default();
        let recorded = checks.iter().map(|check| ["external_id", "status", "conclusion"].map(|name| field(check, name))).collect::<Vec<_>>();
        let expected = [[json!("release-43"), json!("queued"), Value::Null], [json!("release-42"), json!("completed"), json!("success")]];
        assert_eq!((runs, recorded), (vec![1, 1, 2], expected.to_vec()), "{checks:?}");
        Ok(())
    })
}

#[test]
fn an_edited_comment_keeps_its_place() -> Outcome {
    let history = vec![comment(2, "second"), comment(1, "first")];
    with_api(State { comments: [(1, history)].into(), ..State::default() }, async |internet, hosts, github, _| {
        let edited = internet.losing_writes(&Fault::LostRequest.at(0), Loss::Closed, github.edit_comment(NonZero::<u64>::MIN, "first, edited")).await?;
        let texts = hosts.state().comments.get(&1).into_iter().flatten().filter_map(|comment| comment.get("body")?.as_str().map(str::to_owned)).collect::<Vec<_>>();
        assert_eq!((edited.body, texts), ("first, edited".to_owned(), ["second", "first, edited"].map(str::to_owned).to_vec()));
        Ok(())
    })
}
