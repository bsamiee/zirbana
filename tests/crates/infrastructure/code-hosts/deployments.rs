use core::{assert_matches, num::NonZero};

use futures::{StreamExt, TryStreamExt};
use serde_json::{Value, json};
use zirbana_accounts_tests::Outcome;
use zirbana_code_hosts::github::actions::Run;
use zirbana_code_hosts::github::{Attempt, Deployment, DeploymentState, DeploymentStatus, DeploymentTier, GitHubError};
use zirbana_code_hosts_tests::State;

use crate::{COMMIT, with_api};

// --- [FIXTURES] ------------------------------------------------------------------------

fn deployment(id: u64, environment: &str) -> Value { json!({ "id": id, "sha": COMMIT, "environment": environment, "task": "deploy" }) }

fn statuses(log: &str, states: &[&str]) -> Vec<Value> { states.iter().map(|state| json!({ "state": state, "description": "", "log_url": log, "environment_url": "" })).collect() }

fn states(state: &State, id: u64) -> Vec<String> { state.deployment_statuses.get(&id).into_iter().flatten().filter_map(|status| status.get("state")?.as_str().map(str::to_owned)).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_tier_says_which_deployments_github_ends_by_itself() -> Outcome {
    with_api(State::default(), async |_, hosts, github, commit| {
        for (task, tier) in [("by its name", None), ("live", Some(DeploymentTier::Production)), ("preview", Some(DeploymentTier::Transient))] {
            github.deployment(Attempt::First, commit, Deployment { environment: "eu", task, tier, .. }).await?;
        }
        let flags = hosts.state().deployments.iter().map(|record| ["production_environment", "transient_environment"].map(|flag| record.get(flag).and_then(Value::as_bool))).collect::<Vec<_>>();
        assert_eq!(flags, [[Some(false), Some(true)], [Some(true), Some(false)], [None, None]], "a preview, a production and an environment of no tier");
        Ok(())
    })
}

#[test]
fn deactivation_goes_back_to_the_first_inactive_deployment_and_leaves_failures() -> Outcome {
    let histories: [(u64, &str, &[&str]); 7] =
        [(9, "pr-7", &["waiting"]), (8, "pr-8", &["success"]), (5, "pr-7", &["success"]), (4, "pr-7", &["failure"]), (3, "pr-7", &["success"]), (2, "pr-7", &["inactive"]), (1, "pr-7", &["success"])];
    let state = State {
        deployments: histories.map(|(id, environment, _)| deployment(id, environment)).into(),
        deployment_statuses: histories.map(|(id, _, states)| (id, statuses("", states))).into(),
        ..State::default()
    };
    with_api(state, async |internet, hosts, github, _| {
        github.deactivate("pr-7", Some(5_u64.try_into()?), None).await?;
        let reported = histories.map(|(id, ..)| states(&hosts.state(), id));
        assert_eq!(reported.each_ref().map(|states| states.join(" ")), ["waiting", "success", "success", "failure", "inactive success", "inactive", "success"]);
        internet.written();
        github.deployment_status(Attempt::First, 3_u64.try_into()?, &DeploymentStatus { state: DeploymentState::Success, .. }).await?;
        assert_eq!(internet.written(), 0, "a late success for a deployment that ended");
        Ok(())
    })
}

#[test]
fn a_deployment_goes_on_after_the_job_that_actions_made_it_for() -> Outcome {
    let run = |id: u64| format!("https://github.com/acme/shop/actions/runs/{id}");
    let logs = [(9, format!("{}/job/2", run(1730))), (8, format!("{}/job/1", run(173)))];
    let state = State {
        deployments: vec![deployment(9, "production"), deployment(8, "production")],
        deployment_statuses: logs.each_ref().map(|(id, log)| (*id, statuses(log, &["success", "in_progress"]))).into(),
        stale_reads: 2,
        ..State::default()
    };
    with_api(state, async |internet, hosts, github, commit| {
        let run = Run { id: 173_u64.try_into()?, attempt: NonZero::<u64>::MIN, url: run(173).parse()? };
        let reopened = github.reopen_deployment(&run, commit, "production", "Waits for the certificate").await?;
        let again = github.reopen_deployment(&run, commit, "production", "Waits for the certificate").await?;
        let histories = [9, 8].map(|id| states(&hosts.state(), id).join(" "));
        assert_eq!((reopened.get(), again.get(), internet.written()), (8, 8, 1), "status of the deployment that ended, posted once");
        assert_eq!(histories, ["success in_progress", "in_progress success in_progress"], "deployments of runs 1730 and 173");

        let record = github.deployments("production").skip(1).boxed_local().try_next().await?.ok_or("GitHub lists the deployment")?;
        assert_eq!((record.id, record.commit, record.status.description.as_str()), (reopened, commit, "Waits for the certificate"));
        let elsewhere = github.reopen_deployment(&run, commit, "staging", "").await;
        assert_matches!(elsewhere, Err(GitHubError::NotEnded { environment, .. }) if environment == "staging", "an environment the run deploys nothing to");
        Ok(())
    })
}
