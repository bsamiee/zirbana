use futures::TryStreamExt;
use rstest::rstest;
use serde_json::json;
use zirbana_accounts_tests::{Objects, Outcome};
use zirbana_code_hosts::github::{Attempt, Deployment, DeploymentState, DeploymentStatus, DeploymentTier};

use crate::{COMMIT, SHOP, shop, with_api};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::whose_tier_github_derives("production", None, DeploymentState::Success)]
#[case::of_visitors("eu", Some(DeploymentTier::Production), DeploymentState::Success)]
#[case::of_a_pull_request("eu", Some(DeploymentTier::Transient), DeploymentState::Success)]
#[case::of_testers("production", Some(DeploymentTier::NonProduction), DeploymentState::Inactive)]
fn after_the_next_success_a_deployment(#[case] environment: &str, #[case] tier: Option<DeploymentTier>, #[case] former: DeploymentState) -> Outcome {
    with_api(shop(|_| {}), async |_, _, github, commit| {
        for task in ["first", "second"] {
            let id = github.deployment(Attempt::First, commit, Deployment { environment, task, tier, .. }).await?;
            github.deployment_status(Attempt::First, id, &DeploymentStatus { state: DeploymentState::Success, .. }).await?;
        }
        let shown = github.deployments(environment).map_ok(|record| record.status.state).try_collect::<Vec<_>>().await?;
        assert_eq!(shown, [DeploymentState::Success, former]);
        Ok(())
    })
}

#[test]
fn deactivation_goes_back_to_the_first_inactive_deployment_and_leaves_failures() -> Outcome {
    let histories = |objects: &mut Objects| {
        let histories = [(9, "pr-7", "waiting"), (8, "pr-8", "success"), (5, "pr-7", "success"), (4, "pr-7", "failure"), (3, "pr-7", "success"), (2, "pr-7", "inactive"), (1, "pr-7", "success")];
        for (id, environment, state) in histories {
            let place = format!("{SHOP}/deployments/{id}");
            objects.stock(&place, &json!({ "sha": COMMIT, "environment": environment }));
            objects.stock(&format!("{place}/statuses/1"), &json!({ "state": state }));
        }
    };
    with_api(shop(histories), async |internet, _, github, _| {
        github.deactivate("pr-7", Some(5_u64.try_into()?), None).await?;
        let (waiting, success, failure, inactive) = (DeploymentState::Other("waiting".to_owned()), DeploymentState::Success, DeploymentState::Failure, DeploymentState::Inactive);
        let expected = [(9, waiting), (5, success.clone()), (4, failure), (3, inactive.clone()), (2, inactive), (1, success)];
        let shown = github.deployments("pr-7").map_ok(|record| (record.id.get(), record.status.state)).try_collect::<Vec<_>>().await?;
        assert_eq!((shown, internet.written()), (expected.to_vec(), 1), "one deployment is ended");
        github.deployment_status(Attempt::First, 3_u64.try_into()?, &DeploymentStatus { state: DeploymentState::Success, .. }).await?;
        assert_eq!(internet.written(), 0, "a late success for a deployment that ended");
        Ok(())
    })
}
