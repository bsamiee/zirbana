use core::{assert_matches, num::NonZero};

use futures::{StreamExt, TryStreamExt};
use rstest::rstest;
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

#[rstest]
#[case::by_its_name(None, json!({}))]
#[case::production(Some(DeploymentTier::Production), json!({ "transient_environment": false, "production_environment": true }))]
#[case::preview(Some(DeploymentTier::Transient), json!({ "transient_environment": true, "production_environment": false }))]
fn a_deployment_waits_for_no_check_and_keeps_its_payload(#[case] tier: Option<DeploymentTier>, #[case] environment: Value) -> Outcome {
    let payload = json!({ "app:web": "sha256:0a1b", "app:api": null });
    with_api(State::default(), async |_, hosts, github, commit| {
        github.deployment(Attempt::First, commit, Deployment { environment: "eu", task: "deploy:42", tier, payload: Some(&payload), .. }).await?;
        let mut created = hosts.state().deployments.first().and_then(Value::as_object).cloned().ok_or("GitHub holds no deployment")?;
        created.retain(|field, _| !["id", "sha", "html_url"].contains(&field.as_str()));
        let mut expected = json!({ "ref": COMMIT, "environment": "eu", "task": "deploy:42", "auto_merge": false, "required_contexts": [], "payload": payload });
        expected.as_object_mut().into_iter().for_each(|fields| fields.extend(environment.as_object().cloned().into_iter().flatten()));
        assert_eq!(Value::Object(created), expected, "{tier:?}");
        Ok(())
    })
}

#[test]
fn deactivation_leaves_failures_and_what_came_after_the_replacement_and_ends_at_the_first_inactive_deployment() -> Outcome {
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
        assert_eq!((record.id, record.commit, record.latest.map(|latest| latest.description)), (reopened, commit, Some("Waits for the certificate".to_owned())));
        let elsewhere = github.reopen_deployment(&run, commit, "staging", "").await;
        assert_matches!(elsewhere, Err(GitHubError::NotEnded { environment, .. }) if environment == "staging", "an environment the run deploys nothing to");
        Ok(())
    })
}
