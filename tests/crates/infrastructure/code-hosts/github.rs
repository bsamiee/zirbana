use core::assert_matches;

use http::StatusCode;
use rstest::rstest;
use zirbana_accounts_tests::Outcome;
use zirbana_code_hosts::GitHubError;
use zirbana_code_hosts_tests::git;

use crate::hosting::{hosted, opened};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::plain("next")]
#[case::with_slashes("team/checkout/next")]
#[case::with_the_signs_of_an_address("fix#12%20&next")]
fn a_branch_is_read_at_the_commit_it_points_to(#[case] branch: &str) -> Outcome {
    hosted([], async |hosted| {
        git(&hosted.hosts.repository("acme/shop"), &["branch", branch, "HEAD~1"])?;
        assert_eq!(hosted.github.head(branch).await?, hosted.commit("HEAD~1")?, "{branch}");
        Ok(())
    })
}

#[test]
fn a_branch_that_is_gone_answers_as_absent() -> Outcome {
    hosted([], async |hosted| {
        assert_matches!(hosted.github.head("gone").await, Err(GitHubError::GitHub(error)) if error.status() == Some(StatusCode::NOT_FOUND));
        Ok(())
    })
}

#[test]
fn a_spent_allowance_says_when_it_returns() -> Outcome {
    hosted([], async |hosted| {
        hosted.hosts.state().spent = Some(1_347);
        let refused = hosted.github.pull(1_347.try_into()?).await;
        assert_matches!(refused, Err(GitHubError::Limited { until, .. }) if until.as_second() == 1_798_172_769);
        Ok(())
    })
}

#[test]
fn a_pull_request_outlives_the_repository_of_its_head() -> Outcome {
    hosted([], async |hosted| {
        let pull = hosted.github.pull(1_347.try_into()?).await?;
        let base = pull.base.repository.map(|base| base.id);
        assert_eq!((pull.is_open, pull.merged, base, pull.head.repository), (true, false, Some(hosted.github.id()), None), "{pull:?}");
        Ok(())
    })
}

#[test]
fn a_repository_keeps_its_identity_through_a_new_name() -> Outcome {
    hosted([], async |hosted| {
        let renamed = opened("acme", "store").await?;
        assert_eq!((renamed.id(), renamed.head("main").await?), (hosted.github.id(), hosted.github.head("main").await?), "acme/store, which is acme/shop now");
        Ok(())
    })
}

#[test]
fn a_commit_of_another_repository_is_never_fetched() -> Outcome {
    hosted([], async |hosted| {
        let lib = opened("acme", "lib").await?;
        let source = lib.commit(&git(&hosted.hosts.repository("acme/lib"), &["rev-parse", "HEAD"])?)?;
        let refused = hosted.checkout(source, None).await;
        assert_matches!(refused, Err(GitHubError::WrongOrigin { source_id, available }) if (source_id, available) == (lib.id(), hosted.github.id()));
        assert_eq!(hosted.hosts.state().logins, [].into(), "requests to a Git server");
        Ok(())
    })
}
