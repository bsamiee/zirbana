use core::fmt::{Debug, Display};
use core::{assert_matches, future::ready, num::NonZero};
use std::io::ErrorKind;

use http::{HeaderValue, StatusCode, header::LINK};
use itertools::Itertools;
use rstest::rstest;
use serde_json::json;
use zirbana_accounts::ProviderError;
use zirbana_accounts_tests::{Cloud, Objects, Outcome, online, reply};
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::{Attempt, Check, CheckState, CommitState, CommitStatus, Conclusion, Deployment, DeploymentState, DeploymentStatus, GitHub, GitHubError};

use crate::{COMMIT, SHOP, open, shop, with_api};

// --- [VALUES] --------------------------------------------------------------------------

const FIRST: NonZero<u64> = NonZero::<u64>::MIN;

// --- [FIXTURES] ------------------------------------------------------------------------

fn preview(release: &str, state: CheckState) -> Check { Check { name: "preview".to_owned(), external_id: release.to_owned(), state, .. } }

fn earlier(objects: &mut Objects) {
    (1..=100).for_each(|id| objects.stock(&format!("{SHOP}/issues/1/comments/{id}"), &json!({ "body": format!("comment {id}") })));
    ["release-1", "release-2"].iter().zip(1..).for_each(|(release, id)| objects.stock(&format!("{SHOP}/commits/{COMMIT}/check-runs/{id}"), &json!({ "name": "preview", "external_id": release })));
    objects.stock(&format!("{SHOP}/deployments/1"), &json!({}));
    objects.publish("lag", &json!(3));
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::comment_on_a_second_page("issues/1/comments", 100, "body", "Two apps", async |github: &GitHub, attempt, _: Commit| github.comment(attempt, FIRST, "Two apps").await)]
#[case::edited_comment("issues/1/comments", 0, "body", "Two apps", async |github: &GitHub, _: Attempt, _: Commit| github.edit_comment(FIRST, "Two apps").await)]
#[case::deployment("deployments", 1, "task", "deploy:42", async |github: &GitHub, attempt, commit: Commit| {
    github.deployment(attempt, commit, Deployment { environment: "pull request", task: "deploy:42", .. }).await
})]
#[case::deployment_status("deployments/1/statuses", 0, "description", "Two apps", async |github: &GitHub, attempt, _: Commit| {
    github.deployment_status(attempt, FIRST, &DeploymentStatus { state: DeploymentState::Success, description: "Two apps".to_owned(), .. }).await
})]
#[case::commit_status(format!("commits/{COMMIT}/statuses"), 0, "context", "preview", async |github: &GitHub, attempt, commit: Commit| {
    github.commit_status(attempt, commit, &CommitStatus { context: "preview".to_owned(), state: CommitState::Success, .. }).await
})]
#[case::check(format!("commits/{COMMIT}/check-runs"), 2, "external_id", "release-3", async |github: &GitHub, attempt, commit: Commit| {
    github.check(attempt, commit, &preview("release-3", CheckState::InProgress)).await
})]
#[case::check_that_ends_behind_a_newer_one(format!("commits/{COMMIT}/check-runs"), 0, "conclusion", "success", async |github: &GitHub, attempt, commit: Commit| {
    github.check(attempt, commit, &preview("release-1", CheckState::Completed(Conclusion::Success))).await
})]
fn an_answer_says_whether_a_record_is_shown_and_the_next_attempt_makes_no_second<T: Debug + PartialEq>(
    #[case] collection: impl Display,
    #[case] place: usize,
    #[case] field: &str,
    #[case] value: &str,
    #[case] publish: impl AsyncFn(&GitHub, Attempt, Commit) -> Result<T, GitHubError>,
) -> Outcome {
    let collection = format!("{SHOP}/{collection}");
    with_api(shop(earlier), async |internet, shelf, github, commit| {
        let shown = || shelf.change(|objects| objects.history(&collection).into_iter().positions(|record| record[field] == value).collect::<Vec<_>>());
        let publishing = internet.sweep(async |line| {
            internet.reset().await?;
            let first = line.during(publish(github, Attempt::First, commit)).await;
            assert_eq!(shown(), if first.is_ok() { vec![place] } else { vec![] }, "{line}: GitHub shows a new record three listings late, and the answer is {first:?}");
            let again = publish(github, Attempt::Repeated, commit).await?;
            assert_eq!((shown(), first.ok().is_none_or(|first| first == again)), (vec![place], true), "{line}: the next attempt is answered with {again:?}");
            Ok(())
        });
        publishing.await
    })
}

#[test]
fn a_former_owner_writes_nothing() -> Outcome {
    with_api(shop(|_| {}), async |internet, _, github, _| {
        let former = github.clone().fenced(|| ready(Err(ErrorKind::PermissionDenied.into())));
        assert_matches!((former.comment(Attempt::First, FIRST, COMMIT).await, internet.written()), (Err(GitHubError::GitHub(ProviderError::NotSent(_))), 0));
        Ok(())
    })
}

#[test]
fn an_unreadable_link_to_the_next_page_leaves_open_whether_a_comment_exists() -> Outcome {
    let linked = shop(|_| {}).answering(usize::MAX, |request| {
        let mut listing = reply(StatusCode::OK, "[]");
        listing.headers_mut().insert(LINK, HeaderValue::from_static("<https://api.github.com/repositories/1296269/issues/1/comments?page=2>; rel=\"next"));
        request.uri().path().ends_with("/comments").then_some(listing)
    });
    online(linked, async |internet| {
        let github = open("shop").await?;
        assert_matches!((github.comment(Attempt::First, FIRST, COMMIT).await, internet.written()), (Err(GitHubError::GitHub(_)), 0));
        Ok(())
    })
}
