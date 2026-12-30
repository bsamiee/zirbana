use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::literal;
use zirbana::reference::{Address, LOCAL};
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::development::inspect;
use zirbana_deployment::host::Run;
use zirbana_deployment::host::ownership::checkout;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::state::ClaimStore;
use zirbana_project_tests::decode;
use zirbana_provisioning::graph::DataEffect;
use zirbana_provisioning::outputs::Outputs;
use zirbana_state::{Files, Scope};

use crate::environments::{holder, host, runtime};
use crate::retirement::joined;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::objects_get_an_age("bucket", json!({}), json!({ "expire": "30d" }), true)]
#[case::objects_expire_sooner("bucket", json!({ "expire": "30d" }), json!({ "expire": "7d" }), true)]
#[case::objects_expire_later("bucket", json!({ "expire": "7d" }), json!({ "expire": "30d" }), false)]
#[case::objects_no_longer_expire("bucket", json!({ "expire": "30d" }), json!({}), false)]
#[case::objects_get_a_lock("bucket", json!({}), json!({ "lock": true }), false)]
#[case::objects_lose_their_lock("bucket", json!({ "lock": true }), json!({}), true)]
#[case::records_leave_before_the_default_week("stream", json!({}), json!({ "keep": "3d" }), true)]
#[case::records_stay_longer("stream", json!({ "keep": "3d" }), json!({ "keep": "9d" }), false)]
#[case::records_get_a_size("stream", json!({ "keep": "9d" }), json!({ "keep": "9d", "size": "2GB" }), true)]
#[case::records_get_a_smaller_size("stream", json!({ "size": "2GB" }), json!({ "size": "1GB" }), true)]
#[case::records_return_to_the_default_week("stream", json!({ "keep": "9d" }), json!({}), true)]
#[case::jobs_leave_before_the_default_week("queue", json!({}), json!({ "keep": "3d" }), true)]
#[case::jobs_stay_longer("queue", json!({ "keep": "3d" }), json!({ "keep": "9d" }), false)]
fn a_plan_says_when_another_policy_deletes_what_a_bucket_stream_or_queue_holds(
    #[case] kind: &str,
    #[case] held: Value,
    #[case] stated: Value,
    #[case] deletes: bool,
    #[values(json!({}), json!({ "db": { "postgres": {} } }))] beside: Value,
) -> Outcome {
    let home = TempDir::new_in("/tmp")?;
    let (host, backend, address) = (host(home.path())?, literal!(Name, "studio"), format!("app:web/{kind}:held").parse::<Address>()?);
    let project = checkout(&backend, &host.root).name;
    let store = ClaimStore::new(Files::new(EngineHome::User(&host.home).path(Location::Checkout { project: &project })), &backend, None);
    let changed = async |policy: &Value| -> Outcome<_> {
        let web = json!({ "id": "app:web", "source": { "node": { "path": "apps/web" } }, "resources": joined(&beside, &json!({ "held": { kind: policy } })) });
        let document = decode(&json!({ "schema": "<version>", "backend": backend, "apps": [web] }).to_string())?;
        let plan = inspect(&Run::new("plan", host.started), &document, &host).await?;
        let changes = plan.graph.as_ref().ok_or("the plan has no changes")?;
        Ok(changes.0.iter().find(|change| change.address == address).cloned().ok_or_else(|| format!("the plan omitted {address}"))?)
    };
    let endpoint = format!("unix://{}", home.path().join("docker.sock").display());
    let data = temp_env::with_vars([("DOCKER_CONTEXT", None), ("DOCKER_HOST", Some(endpoint))], || {
        runtime()?.block_on(async {
            let applied = changed(&held).await?;
            let claim = store.open(&literal!(Name, LOCAL), Scope::everything(), &holder()).await?;
            let recording = claim.update(|state| {
                let record = state.records.entry(address.clone()).or_default();
                record.intend(&address, applied.action, applied.work, None, None)?;
                record.complete(Outputs::default());
                Ok::<_, DeploymentError>(())
            });
            recording.await?;
            claim.release().await?;
            Outcome::Ok(changed(&stated).await?.data)
        })
    })?;
    assert_eq!(data == DataEffect::Deleted, deletes, "{data:?} once {held} becomes {stated} beside {beside}");
    Ok(())
}
