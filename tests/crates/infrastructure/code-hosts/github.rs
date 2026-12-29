use core::{assert_matches, fmt::Debug, future::ready, mem, num::NonZero};
use std::{io, sync::Arc};

use http::StatusCode;
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use url::Url;
use zirbana_accounts::{Provider, ProviderError, http::Client};
use zirbana_accounts_tests::{Answers, Internet, Loss, Outcome, online};
use zirbana_code_hosts::{Commit, CommitState, DeploymentState, GitHub, GitHubError, PublicationAttempt};
use zirbana_code_hosts_tests::{CodeHosts, State, git};
use zirbana_faults::{Fault, Line};

use crate::{PULL_NUMBER, open, with_repository};

// --- [FIXTURES] ------------------------------------------------------------------------

fn with_publisher(run: impl AsyncFnOnce(&Internet, &CodeHosts, &GitHub, Commit) -> Outcome) -> Outcome {
    let folder = TempDir::new()?;
    let hosts = CodeHosts::new(folder.path(), State { repositories: vec![("acme/shop", 1_296_269)], ..State::default() });
    online(hosts.clone(), async |internet| {
        let github = open("shop").await?;
        run(internet, &hosts, &github, github.commit("7638417db6d59f3c431d3e1f261cc637155684cd")?).await
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REVISIONS]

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

// --- [PUBLICATIONS]

#[test]
fn losing_authority_during_lookup_prevents_the_comment() -> Outcome {
    with_publisher(async |internet, hosts, github, source| {
        let pull = NonZero::<u64>::MIN;
        let observed = hosts.clone();
        let client = github.clone().fenced(move || {
            let listed = observed.state().comments.contains_key(&pull.get());
            ready((!listed).ok_or_else(|| io::Error::from(io::ErrorKind::PermissionDenied)))
        });
        let result = client.comment(PublicationAttempt::Initial, pull, &source.id.to_string()).await;
        assert_matches!((result, internet.written()), (Err(GitHubError::GitHub(ProviderError::NotSent(cause))), 0)
            if cause.downcast_ref::<io::Error>().is_some_and(|error| error.kind() == io::ErrorKind::PermissionDenied), "authority lost while listing comments for {source:?}");
        Ok(())
    })
}

#[test]
fn resuming_by_id_refuses_a_different_repository() -> Outcome {
    let replaced = Answers(|_| Some(json!({ "id": 2, "default_branch": "main", "clone_url": "https://github.com/acme/other.git" })));
    online(replaced, async |_| {
        let client = Client::hosted(Provider::Github, "https://api.github.com")?;
        let requested = NonZero::<u64>::MIN;
        assert_matches!(GitHub::by_id(client, requested).await, Err(GitHubError::WrongOrigin { source_id, available }) if source_id == requested && available.get() == 2);
        Ok(())
    })
}

#[rstest]
#[case::comment(async |github: &GitHub, attempt, _: Commit, log: &Url| github.comment(attempt, NonZero::<u64>::MIN, log.as_str()).await)]
#[case::deployment(async |github: &GitHub, attempt, source: Commit, _: &Url| github.deployment(attempt, source, "pull request", true, Some("run-42")).await)]
#[case::commit_status(async |github: &GitHub, attempt, source: Commit, log: &Url| github.commit_status(attempt, source, "preview", CommitState::Success, "Deployed", log).await)]
#[case::deployment_status(async |github: &GitHub, attempt, _: Commit, log: &Url| github.deployment_status(attempt, NonZero::<u64>::MIN, DeploymentState::Success, Some(log), None).await)]
fn a_lost_reply_recovers_a_publication_missing_from_the_first_lookup<T: Debug + PartialEq>(
    #[case] publish: impl AsyncFn(&GitHub, PublicationAttempt, Commit, &Url) -> Result<T, GitHubError>,
) -> Outcome {
    with_publisher(async |internet, hosts, github, source| {
        hosts.state().stale_reads = 1;
        let log = "https://github.com/acme/shop/actions/runs/42".parse()?;
        let lost = Arc::new(Line::new(Fault::Unanswered, 0));
        let recovered = internet.losing_writes(&lost, Loss::Closed, publish(github, PublicationAttempt::Initial, source, &log)).await?;
        {
            let mut state = hosts.state();
            assert_eq!((mem::take(&mut state.listed_latest), internet.written()), (true, 1), "confirmation before reopening {source:?}");
            state.stale_reads = 1
        };
        let reopened = open("shop").await?;
        let recorded = publish(&reopened, PublicationAttempt::Recovery, source, &log).await?;
        assert_eq!((recorded, hosts.state().listed_latest, internet.written()), (recovered, true, 0), "publication after reopening {source:?}");
        Ok(())
    })
}

#[test]
fn a_former_owner_can_find_a_cancelled_status_but_cannot_replace_it() -> Outcome {
    with_publisher(async |internet, hosts, github, source| {
        let id = NonZero::<u64>::MIN;
        let progress = async |client: &GitHub, attempt, state| client.deployment_status(attempt, id, state, None, None).await;
        let cancelled = Arc::new(Line::new(Fault::KilledAfter, 0));
        let posting = cancelled.until_killed(progress(github, PublicationAttempt::Initial, DeploymentState::InProgress));
        assert_matches!(internet.losing_writes(&cancelled, Loss::Closed, posting).await, None, "interrupted progress for {source:?}");
        hosts.state().stale_reads = 3;
        let former = github.clone().fenced(|| ready(Err(io::Error::from(io::ErrorKind::PermissionDenied))));
        progress(&former, PublicationAttempt::Recovery, DeploymentState::InProgress).await?;
        assert_eq!(internet.written(), 1, "recovering accepted progress for {source:?}");
        let refused = progress(&former, PublicationAttempt::Recovery, DeploymentState::Success).await;
        assert_matches!((refused, internet.written()), (Err(GitHubError::GitHub(ProviderError::NotSent(_))), 0), "stale success for {source:?}");
        Ok(())
    })
}

#[test]
fn recovery_refuses_to_repeat_a_deployment_without_a_task() -> Outcome {
    with_publisher(async |internet, hosts, github, source| {
        let deploy = async |repository: &GitHub, attempt| repository.deployment(attempt, source, "preview", true, None).await;
        let lost = Arc::new(Line::new(Fault::Unanswered, 0));
        let first = internet.losing_writes(&lost, Loss::Closed, deploy(github, PublicationAttempt::Initial)).await;
        assert_matches!((first, hosts.state().deployments.len(), internet.written()), (Err(GitHubError::GitHub(error)), 1, 1) if !error.is_rejected(), "lost deployment of {source:?}");
        let retry = deploy(&open("shop").await?, PublicationAttempt::Recovery).await;
        assert_matches!((retry, internet.written()), (Err(GitHubError::GitHub(error)), 0) if error.is_rejected() && error.refusal().is_some(), "recovery of {source:?}");
        Ok(())
    })
}

#[rstest]
#[case::repeated(r#"<?page=1>; rel="next""#, 1)]
#[case::ambiguous(r#"<?page=2&page=4>; rel="next""#, 1)]
#[case::duplicate_relation("<?page=1>; rel=last; REL=next", 1)]
#[case::duplicate_link("<?page=1>; rel=last, <?page=1>; rel=last", 1)]
#[case::missing_next(r#"<?page=2>; rel="last""#, 1)]
#[case::truncated_relation(r#"<?page=2>; rel="next"#, 101)]
#[case::empty_advertised_page(r#"<?page=2>; rel="next""#, 1)]
#[case::missing_tail(r#"<?page=2>; rel="next", <?page=3>; rel="last""#, 101)]
fn incomplete_pagination_leaves_comment_recovery_unresolved(#[case] links: &'static str, #[case] older: usize) -> Outcome {
    with_publisher(async |internet, hosts, github, source| {
        let pull = NonZero::<u64>::MIN;
        let body = source.id.to_string();
        let comment = github.comment(PublicationAttempt::Initial, pull, &body).await?;
        {
            let mut state = hosts.state();
            let prior = (2..).take(older).map(|id| json!({ "id": id, "body": id.to_string() }));
            state.comments.entry(pull.get()).or_default().extend(prior);
            state.stale_reads = 4;
            state.links = Some(links)
        };
        let retry = github.comment(PublicationAttempt::Recovery, pull, &body).await;
        assert_matches!((retry, internet.written()), (Err(GitHubError::GitHub(ProviderError::Sdk { .. })), 1), "incomplete lookup for comment {comment} with {links}");
        hosts.state().stale_reads = 0;
        assert_eq!((github.comment(PublicationAttempt::Recovery, pull, &body).await?, internet.written()), (comment, 0), "recovery after a complete lookup for comment {comment}");
        Ok(())
    })
}

#[test]
fn an_older_status_with_broken_pagination_cannot_authorize_a_new_post() -> Outcome {
    with_publisher(async |internet, hosts, github, source| {
        let id = NonZero::<u64>::MIN;
        let status = async |attempt, state| github.deployment_status(attempt, id, state, None, None).await;
        status(PublicationAttempt::Initial, DeploymentState::InProgress).await?;
        status(PublicationAttempt::Initial, DeploymentState::Success).await?;
        {
            let mut held = hosts.state();
            held.stale_reads = 4;
            held.links = Some(r#"<?page=1>; rel="next""#)
        };
        let retry = status(PublicationAttempt::Recovery, DeploymentState::Success).await;
        assert_matches!((retry, internet.written()), (Err(GitHubError::GitHub(ProviderError::Sdk { .. })), 2), "stale status for {source:?}");
        Ok(())
    })
}

#[rstest]
#[case::exact_page(100, None, 1)]
#[case::hidden_tail(101, None, 0)]
#[case::relative_link(101, Some(r#"<?labels=red,blue&page=2>; title="Older, archived"; rel="next"; type="application/json", <?page=2>; rel=last"#), 0)]
fn a_full_page_requires_reading_the_next_page_before_posting(#[case] count: u64, #[case] links: Option<&'static str>, #[case] posts: usize) -> Outcome {
    with_publisher(async |internet, hosts, github, source| {
        let pull = NonZero::<u64>::MIN;
        let text = |id: u64| format!("{} {id}", source.id);
        let history = (1..=count).map(|id| json!({ "id": id, "body": text(id) })).collect();
        hosts.state().comments.insert(pull.get(), history);
        hosts.state().links = links;
        let comment = github.comment(PublicationAttempt::Initial, pull, &text(101)).await?;
        assert_eq!((comment.get(), internet.written()), (101, posts), "after {count} comments");
        Ok(())
    })
}
