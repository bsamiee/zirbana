use core::{assert_matches, num::NonZero, time::Duration};
use std::collections::BTreeSet;

use http::{HeaderName, HeaderValue, StatusCode};
use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana_accounts_tests::{Cloud, Outcome, online, reply};
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::{GitHubError, RepositoryName};
use zirbana_code_hosts_tests::git;

use crate::{COMMIT, REPOSITORY, SHOP, open, run, shop, with_api, with_repository};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REPOSITORIES]

#[rstest]
#[case::page("https://github.com/acme/shop.js/")]
#[case::login("https://x-access-token:ghs_1@github.com/acme/shop.js.git")]
#[case::ssh("git@github.com:acme/shop.js.git")]
#[case::ssh_over_port_443("ssh://git@ssh.github.com:443/acme/shop.js.git")]
#[case::git("git://github.com/acme/shop.js.git")]
#[case::mixed_case_host("https://GitHub.com/acme/shop.js.git")]
#[case::other_host("https://gitlab.com/acme/shop.git", None)]
#[case::https_to_the_ssh_host("https://ssh.github.com/acme/shop.git", None)]
#[case::folder("/srv/github.com/acme/shop.git", None)]
#[case::pull_request_page("https://github.com/acme/shop/pull/3", None)]
fn an_address_names_a_repository_at_github_alone(#[case] address: &str, #[case(default(Some("acme/shop.js")))] expected: Option<&str>) {
    let found = RepositoryName::from_address(address);
    assert_eq!(found.as_ref().ok().map(ToString::to_string).as_deref(), expected, "{address}: {found:?}");
}

#[test]
fn the_origin_is_found_from_a_folder_inside_the_clone() -> Outcome {
    let folder = TempDir::new()?;
    git(folder.path(), &["init", "--quiet"])?;
    git(folder.path(), &["remote", "add", "origin", "git@github.com:acme/shop.git"])?;
    let inner = folder.path().join("apps/web");
    fs_err::create_dir_all(&inner)?;
    assert_eq!(RepositoryName::origin(&inner)?.to_string(), "acme/shop");
    Ok(())
}

#[test]
fn a_renamed_repository_is_read_by_its_id() -> Outcome {
    let renamed = shop(|objects| {
        objects.stock("repos/acme/store", &json!({ "id": REPOSITORY }));
        objects.stock(&format!("{SHOP}/pulls/7"), &json!({ "head": { "sha": COMMIT } }));
    });
    with_api(renamed, async |_, _, github, _| {
        let former = open("store").await?;
        assert_eq!((former.id(), former.pull(7_u64.try_into()?).await?.head.sha.to_string()), (github.id(), COMMIT.to_owned()));
        Ok(())
    })
}

#[test]
fn a_commit_of_another_repository_is_refused_before_it_is_read() -> Outcome {
    with_api(shop(|_| {}), async |_, _, github, commit| {
        let (foreign, scratch) = (Commit { repository: NonZero::<u64>::MIN, ..commit }, TempDir::new()?);
        let refused = (github.checkout(foreign, scratch.path()).await, github.merged_pulls(foreign, &[], "main").await);
        assert_matches!(refused, (Err(GitHubError::OtherRepository { .. }), Err(GitHubError::OtherRepository { .. })));
        Ok(())
    })
}

// --- [REVISIONS]

#[test]
fn a_branch_resolves_to_its_tip_whatever_its_name_holds() -> Outcome {
    with_repository([], async |repo| {
        let (earlier, shop) = (repo.commit("HEAD~1")?, repo.hosts.repository("acme/shop"));
        let branches = ["team/checkout/next", "fix#12%20&next"];
        branches.iter().try_for_each(|branch| git(&shop, &["branch", branch, "HEAD~1"]).map(drop))?;
        let [nested, reserved] = branches.map(|branch| repo.github.head(branch));
        assert_eq!([nested.await?, reserved.await?], [earlier; 2], "tips of {branches:?}");
        Ok(())
    })
}

#[test]
fn every_pull_request_that_a_push_merged_into_its_branch_is_found() -> Outcome {
    const BROUGHT: &str = "1111111111111111111111111111111111111111";
    const SQUASH: &str = "4444444444444444444444444444444444444444";
    let day = Some("2026-12-29T10:00:00Z");
    let merged = shop(move |objects| {
        for (sha, number, branch, at) in [(COMMIT, 7, "main", day), (SQUASH, 2, "main", None), (SQUASH, 5, "release", day), (SQUASH, 8, "main", day)] {
            objects.stock(&format!("{SHOP}/commits/{sha}/pulls/{number}"), &json!({ "merged_at": at, "base": { "ref": branch } }));
        }
        objects.stock(&format!("{SHOP}/pulls/7/commits/{BROUGHT}"), &json!({}));
    });
    with_api(merged, async |_, _, github, merge| {
        let (earlier, squash) = ([Commit { id: BROUGHT.parse()?, ..merge }, merge], Commit { id: SQUASH.parse()?, ..merge });
        let expected = [7_u64, 8].map(NonZero::try_from).into_iter().collect::<Result<BTreeSet<_>, _>>()?;
        assert_eq!(github.merged_pulls(squash, &earlier, "main").await?, expected, "a merge with the commit it brought, and a squash");
        Ok(())
    })
}

// --- [RUNS]

#[rstest]
#[case::without_a_conclusion(Some(json!({})), false)]
#[case::cancelled(Some(json!({ "conclusion": "cancelled" })), true)]
#[case::that_somebody_deleted(None, true)]
fn a_run_has_ended(#[case] stated: Option<Value>, #[case] expected: bool) -> Outcome {
    with_api(shop(move |objects| stated.iter().for_each(|run| objects.stock(&format!("{SHOP}/actions/runs/173"), run))), async |_, _, github, _| {
        assert_eq!(github.has_ended(&run(173)?).await?, expected);
        Ok(())
    })
}

// --- [LIMITS]

#[rstest]
#[case::spent(StatusCode::FORBIDDEN, &[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "4102444800")], "", |_: Timestamp| Timestamp::from_second(4_102_444_800).ok())]
#[case::named_pause(StatusCode::TOO_MANY_REQUESTS, &[("retry-after", "3600")], "", |before: Timestamp| Some(before + Duration::from_hours(1)))]
#[case::unnamed(StatusCode::TOO_MANY_REQUESTS, &[], "", |before: Timestamp| Some(before + Duration::from_mins(1)))]
#[case::secondary(StatusCode::FORBIDDEN, &[("x-ratelimit-remaining", "12")], "#about-secondary-rate-limits", |before: Timestamp| Some(before + Duration::from_mins(1)))]
#[case::lacking_right(StatusCode::FORBIDDEN, &[("x-ratelimit-remaining", "12")], "", |_: Timestamp| None)]
#[case::unfinished_answer(StatusCode::ACCEPTED, &[], "", |_: Timestamp| None)]
fn a_limit_says_until_when_and_is_asked_once(
    #[case] status: StatusCode,
    #[case] headers: &[(&'static str, &'static str)],
    #[case] section: &str,
    #[case] limit: fn(Timestamp) -> Option<Timestamp>,
) -> Outcome {
    let documentation = format!("https://docs.github.com/rest/using-the-rest-api/rate-limits-for-the-rest-api{section}");
    let mut refused = reply(status, json!({ "message": "refused", "documentation_url": documentation }).to_string());
    refused.headers_mut().extend(headers.iter().map(|&(name, value)| (HeaderName::from_static(name), HeaderValue::from_static(value))));
    online(shop(|_| {}).answering(1, move |_| Some(refused.clone())), async |_| {
        let expected = limit(Timestamp::now());
        match (open("shop").await, expected) {
            (Err(GitHubError::Limited { until, .. }), Some(least)) => assert!((least..=least + Duration::from_mins(1)).contains(&until), "{until} for a limit until {least}"),
            (Err(GitHubError::GitHub(_)), None) => {}
            (answer, _) => return Err(format!("{:?} for a limit until {expected:?}", answer.err()).into()),
        }
        Ok(())
    })
}
