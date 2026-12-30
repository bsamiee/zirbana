use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use http::{HeaderName, StatusCode};
use jiff::Timestamp;
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Outcome, Reply, Request, online, reply};
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::actions::Run;
use zirbana_code_hosts::github::{GitHubError, RepositoryName};
use zirbana_code_hosts_tests::{State, git, pull};

use crate::{COMMIT, REPOSITORY, open, with_api};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Refusing {
    status: StatusCode,
    headers: &'static [(&'static str, &'static str)],
    documentation: String,
    requests: Arc<AtomicUsize>,
}

#[async_trait]
impl Cloud for Refusing {
    async fn answer(&self, _: Request<Bytes>) -> Reply {
        self.requests.fetch_add(1, Ordering::Relaxed);
        let mut refused = reply(self.status, json!({ "message": "refused", "documentation_url": self.documentation }).to_string());
        refused.headers_mut().extend(self.headers.iter().filter_map(|(name, value)| Some((name.parse::<HeaderName>().ok()?, value.parse().ok()?))));
        refused
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

const LIMITS: &str = "https://docs.github.com/rest/using-the-rest-api/rate-limits-for-the-rest-api";

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REPOSITORIES]

#[rstest]
#[case::https("https://github.com/acme/shop.js.git")]
#[case::page("https://github.com/acme/shop.js/")]
#[case::login("https://x-access-token:ghs_1@github.com/acme/shop.js.git")]
#[case::ssh("git@github.com:acme/shop.js.git")]
#[case::ssh_url("ssh://git@github.com/acme/shop.js.git")]
#[case::ssh_over_port_443("ssh://git@ssh.github.com:443/acme/shop.js.git")]
#[case::git("git://github.com/acme/shop.js.git")]
#[case::mixed_case_host("https://GitHub.com/acme/shop.js.git")]
#[case::other_host("https://gitlab.com/acme/shop.git", None)]
#[case::https_to_the_ssh_host("https://ssh.github.com/acme/shop.git", None)]
#[case::folder("/srv/github.com/acme/shop.git", None)]
#[case::owner_alone("https://github.com/acme", None)]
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
    let state = State { pulls: [(7, [pull(COMMIT, None)].into())].into(), ..State::default() };
    with_api(state, async |_, hosts, github, _| {
        let former = open("store").await?;
        hosts.state().repositories = vec![("acme/market", REPOSITORY)];
        assert_eq!((former.id(), former.pull(7_u64.try_into()?).await?.head.sha.as_str()), (github.id(), COMMIT), "acme/store renamed twice");
        Ok(())
    })
}

#[test]
fn a_commit_of_another_repository_is_refused_before_it_is_read() -> Outcome {
    with_api(State::default(), async |_, _, github, commit| {
        let (foreign, scratch) = (Commit { repository: NonZero::<u64>::MIN, ..commit }, TempDir::new()?);
        let refused = (github.checkout(foreign, None, scratch.path()).await, github.merged_pulls([foreign], "main").await);
        assert_matches!(refused, (Err(GitHubError::OtherRepository { .. }), Err(GitHubError::OtherRepository { .. })));
        Ok(())
    })
}

// --- [REVISIONS]

#[rstest]
#[case::nested("team/checkout/next", COMMIT)]
#[case::reserved_url_characters("fix#12%20&next", "6dcb09b5b57875f334f61aebed695e2e4193db5e")]
fn a_branch_resolves_to_its_tip(#[case] branch: &str, #[case] tip: &str) -> Outcome {
    let branches = Answers(|request| match request.uri().path() {
        "/repos/acme/shop" => Some(json!({ "id": REPOSITORY, "default_branch": "main", "clone_url": "https://github.com/acme/shop.git" })),
        "/repositories/1296269/git/ref/heads/team/checkout/next" => Some(json!({ "object": { "sha": COMMIT } })),
        "/repositories/1296269/git/ref/heads/fix%2312%2520&next" => Some(json!({ "object": { "sha": "6dcb09b5b57875f334f61aebed695e2e4193db5e" } })),
        _ => None,
    });
    online(branches, async |_| {
        assert_eq!(open("shop").await?.head(branch).await?.id.to_string(), tip, "{branch}");
        Ok(())
    })
}

#[test]
fn every_pull_request_that_merged_a_commit_into_the_branch_is_found() -> Outcome {
    let merged = |number: u64, branch: &str, at: Option<&str>| json!({ "number": number, "base": { "ref": branch, "sha": COMMIT, "repo": null }, "merged_at": at });
    let day = Some("2026-12-29T10:00:00Z");
    let elsewhere = (10..110).map(|number| merged(number, "release", day));
    let merges = [merged(1, "main", day), merged(2, "main", None)].into_iter().chain(elsewhere).chain([merged(3, "main", day)]).collect();
    with_api(State { merges: [(COMMIT.to_owned(), merges)].into(), ..State::default() }, async |_, _, github, commit| {
        let expected = [1_u64, 3].map(NonZero::try_from).into_iter().collect::<Result<BTreeSet<_>, _>>()?;
        assert_eq!(github.merged_pulls([commit], "main").await?, expected, "merged into main on two pages");
        Ok(())
    })
}

#[test]
fn a_merged_group_names_each_pull_request_without_asking_for_what_one_of_them_brought() -> Outcome {
    const FIRST: &str = "1111111111111111111111111111111111111111";
    const SECOND: &str = "2222222222222222222222222222222222222222";
    const MERGE: &str = "3333333333333333333333333333333333333333";
    const SQUASH: &str = "4444444444444444444444444444444444444444";

    let hosts = Answers(|request| {
        let merged = |number: u64| json!([{ "number": number, "base": { "ref": "main", "sha": COMMIT, "repo": null }, "merged_at": "2026-12-29T10:00:00Z" }]);
        let path = request.uri().path();
        match path.strip_prefix("/repositories/1296269/").unwrap_or(path).split('/').collect::<Vec<_>>().as_slice() {
            ["", "repos", "acme", "shop"] => Some(json!({ "id": REPOSITORY, "default_branch": "main", "clone_url": "https://github.com/acme/shop.git" })),
            ["commits", MERGE, "pulls"] => Some(merged(7)),
            ["commits", SQUASH, "pulls"] => Some(merged(8)),
            ["pulls", "7", "commits"] => Some(json!([{ "sha": FIRST }, { "sha": SECOND }])),
            ["pulls", "8", "commits"] => Some(json!([{ "sha": COMMIT }])),
            _ => None,
        }
    });
    online(hosts, async |_| {
        let github = open("shop").await?;
        let commits = [FIRST, SECOND, MERGE, SQUASH].iter().map(|sha| github.commit(sha)).collect::<Result<Vec<_>, _>>()?;
        let expected = [7_u64, 8].map(NonZero::try_from).into_iter().collect::<Result<BTreeSet<_>, _>>()?;
        assert_eq!(github.merged_pulls(commits, "main").await?, expected, "a merge of two commits and a squash");
        Ok(())
    })
}

#[rstest]
#[case::running([(173, None)].into(), false)]
#[case::deleted(BTreeMap::new(), true)]
fn a_run_goes_on_until_it_has_a_conclusion_or_somebody_deletes_it(#[case] conclusions: BTreeMap<u64, Option<&'static str>>, #[case] has_ended: bool) -> Outcome {
    with_api(State { conclusions, ..State::default() }, async |_, _, github, _| {
        let run = Run { id: 173_u64.try_into()?, attempt: 2_u64.try_into()?, url: "https://github.com/acme/shop/actions/runs/173".parse()? };
        assert_eq!(github.has_ended(&run).await?, has_ended, "{run:?}");
        Ok(())
    })
}

// --- [LIMITS]

#[rstest]
#[case::spent(StatusCode::FORBIDDEN, &[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "4102444800")], "", Some(4_102_444_800))]
#[case::named_pause(StatusCode::TOO_MANY_REQUESTS, &[("retry-after", "3600")], "", None)]
#[case::unnamed(StatusCode::TOO_MANY_REQUESTS, &[], "", None)]
#[case::secondary(StatusCode::FORBIDDEN, &[("x-ratelimit-remaining", "12")], "#about-secondary-rate-limits", None)]
fn a_limit_says_until_when_and_is_asked_once(#[case] status: StatusCode, #[case] headers: &'static [(&'static str, &'static str)], #[case] section: &str, #[case] reset: Option<i64>) -> Outcome {
    let requests = Arc::new(AtomicUsize::new(0));
    let documentation = format!("{LIMITS}{section}");
    online(Refusing { status, headers, documentation, requests: Arc::clone(&requests) }, async |_| {
        let before = Timestamp::now();
        let error = open("shop").await.err().ok_or("a limited request succeeded")?;
        let GitHubError::Limited { until, .. } = error else { return Err(error.into()) };
        let least = match (reset, headers) {
            (Some(reset), _) => Timestamp::from_second(reset)?,
            (None, [("retry-after", _)]) => before + Duration::from_hours(1),
            (None, _) => before + Duration::from_mins(1),
        };
        assert!(least <= until && until <= least + Duration::from_mins(1), "{until} for a limit until {least}");
        assert_eq!(requests.load(Ordering::Relaxed), 1, "requests during the limit");
        Ok(())
    })
}

#[rstest]
#[case::lacking_right(StatusCode::FORBIDDEN, &[("x-ratelimit-remaining", "12")])]
#[case::unfinished_answer(StatusCode::ACCEPTED, &[])]
fn another_refusal_is_no_limit(#[case] status: StatusCode, #[case] headers: &'static [(&'static str, &'static str)]) -> Outcome {
    online(Refusing { status, headers, documentation: "https://docs.github.com/rest/repos/repos#get-a-repository".to_owned(), requests: Arc::default() }, async |_| {
        assert_matches!(open("shop").await, Err(GitHubError::GitHub(_)), "{status}");
        Ok(())
    })
}
