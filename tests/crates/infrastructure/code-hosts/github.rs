use core::assert_matches;

use http::StatusCode;
use rstest::rstest;
use zirbana_accounts_tests::Outcome;
use zirbana_code_hosts::GitHubError;
use zirbana_code_hosts_tests::git;

use crate::{PULL_NUMBER, open, with_repository};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_rename_preserves_the_repository_id_and_branch_head() -> Outcome {
    with_repository([], async |repo| {
        let previous = open("store").await?;
        assert_eq!((previous.id(), previous.head("main").await?), (repo.github.id(), repo.github.head("main").await?), "acme/store renamed to acme/shop");
        Ok(())
    })
}

#[rstest]
#[case::plain("next")]
#[case::nested("team/checkout/next")]
#[case::reserved_url_characters("fix#12%20&next")]
fn a_branch_resolves_to_its_tip(#[case] branch: &str) -> Outcome {
    with_repository([], async |repo| {
        git(&repo.hosts.repository("acme/shop"), &["branch", branch, "HEAD~1"])?;
        assert_eq!(repo.github.head(branch).await?, repo.commit("HEAD~1")?, "{branch}");
        Ok(())
    })
}

#[test]
fn a_missing_branch_returns_not_found() -> Outcome {
    with_repository([], async |repo| {
        assert_matches!(repo.github.head("gone").await, Err(GitHubError::GitHub(error)) if error.status() == Some(StatusCode::NOT_FOUND), "missing branch");
        Ok(())
    })
}

#[test]
fn a_pull_request_survives_deletion_of_its_head_repository() -> Outcome {
    with_repository([], async |repo| {
        let pull = repo.github.pull(PULL_NUMBER.try_into()?).await?;
        assert_eq!((pull.is_open, pull.merged, pull.base.repository.map(|base| base.id), pull.head.repository), (true, false, Some(repo.github.id()), None), "{pull:?}");
        Ok(())
    })
}

#[test]
fn a_rate_limit_reports_its_reset_time() -> Outcome {
    with_repository([], async |repo| {
        repo.hosts.state().spent = Some(PULL_NUMBER);
        let result = repo.github.pull(PULL_NUMBER.try_into()?).await;
        assert_matches!(result, Err(GitHubError::Limited { until, .. }) if until.as_second() == 1_798_172_769, "rate limit for pull request {PULL_NUMBER}");
        Ok(())
    })
}
