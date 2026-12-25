use core::assert_matches;

use http::StatusCode;
use rstest::rstest;
use zirbana_accounts::Provider;
use zirbana_accounts::http::Client;
use zirbana_accounts_tests::Outcome;
use zirbana_code_hosts::{GitHub, GitHubError};

use crate::hosting::{git, hosted};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::plain("next")]
#[case::with_slashes("team/checkout/next")]
#[case::with_the_signs_of_an_address("fix#12%20&next")]
fn a_branch_is_read_at_the_commit_it_points_to(#[case] branch: &str) -> Outcome {
    hosted([], async |hosted| {
        git(&hosted.repository("shop.git"), &["branch", branch, "HEAD~1"])?;
        assert_eq!(hosted.github.head(branch).await?, hosted.commit("shop.git", "HEAD~1")?, "{branch}");
        Ok(())
    })
}

#[test]
fn a_branch_that_holds_no_commit_is_refused() -> Outcome {
    hosted([], async |hosted| {
        let shop = hosted.repository("shop.git");
        git(&shop, &["tag", "--annotate", "--message", "Release", "release"])?;
        fs_err::copy(shop.join(".git/refs/tags/release"), shop.join(".git/refs/heads/release"))?;
        assert_matches!(hosted.github.head("release").await, Err(GitHubError::NotCommit(branch)) if branch == "release", "a branch at a tag object");
        assert_matches!(hosted.github.head("gone").await, Err(GitHubError::GitHub(error)) if error.status() == Some(StatusCode::NOT_FOUND), "a branch that is gone");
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
        let renamed = GitHub::open(Client::hosted(Provider::Github, "https://api.github.com")?, "acme", "store").await?;
        assert_eq!((renamed.id(), renamed.head("main").await?), (hosted.github.id(), hosted.github.head("main").await?), "acme/store, which is acme/shop now");
        Ok(())
    })
}

#[test]
fn a_commit_of_another_repository_is_never_fetched() -> Outcome {
    hosted([], async |hosted| {
        let lib = GitHub::open(Client::hosted(Provider::Github, "https://api.github.com")?, "acme", "lib").await?;
        let source = lib.commit(&git(&hosted.repository("lib.git"), &["rev-parse", "HEAD"])?)?;
        let refused = hosted.checkout(source, None).await;
        assert_matches!(refused, Err(GitHubError::WrongOrigin { source_id, available }) if (source_id, available) == (lib.id(), hosted.github.id()));
        assert_eq!(hosted.logins(), [].into(), "requests to a Git server");
        Ok(())
    })
}
