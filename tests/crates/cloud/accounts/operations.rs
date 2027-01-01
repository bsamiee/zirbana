use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, mem::discriminant, time::Duration};

use google_cloud_sql_v1::model::SqlInstancesPatchRequest;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::time::{Instant, advance};
use uuid::Uuid;
use zirbana_accounts::azure::NETWORK_INTERFACES;
use zirbana_accounts::google::{Mutation, Service};
use zirbana_accounts::{Limits, Location, Mutations, Operation, Progress, Provider, ProviderError, Refusal, Scope, Status, uncontended};
use zirbana_accounts_tests::{Outcome, accounts, online};

use crate::fixtures::in_turn;

// --- [VALUES] --------------------------------------------------------------------------

const OURS: Uuid = Uuid::from_u128(1);

// --- [FIXTURES] ------------------------------------------------------------------------

fn refusal(code: &str) -> Value { json!({ "error": { "code": code, "message": "It was refused." } }) }
fn neon_operation(status: &str) -> Value { json!({ "id": Uuid::from_u128(7), "project_id": "quiet-sun-1", "action": "delete_timeline", "status": status, "error": "no capacity" }) }
fn started() -> Value { json!({ "branch": {}, "operations": [neon_operation("running")] }) }
fn action(status: &str) -> (u16, Value) { (200, json!({ "action": { "id": 1, "status": status } })) }

fn overtaken_by(owner: Uuid) -> Vec<(u16, Value)> {
    let interface = |etag: &str, owner: Uuid| (200, json!({ "id": "web", "etag": etag, "tags": { "owning-request": owner }, "properties": {} }));
    vec![interface("1", OURS), (412, refusal("PreconditionFailed")), interface("2", owner), interface("3", owner)]
}

async fn edit_an_interface() -> Outcome<Operation> { Ok(accounts::azure(Some("shop"), None)?.edit::<Value>(NETWORK_INTERFACES, "web", OURS, |_| Ok(())).await?) }
async fn discard_an_interface() -> Outcome<Operation> { Ok(accounts::azure(Some("shop"), None)?.discard(NETWORK_INTERFACES, "web", None, OURS).await?) }
async fn patch_a_server() -> Outcome<Operation> { Ok(SqlInstancesPatchRequest::new().set_instance("db").submit(&accounts::google("shop", Location { .. })?).await?) }
async fn delete_a_branch() -> Outcome<Operation> { Ok(accounts::neon(None)?.client.delete(["projects", "quiet-sun-1", "branches", "br-1"]).await?) }

async fn at_azure() -> Outcome<(Box<dyn Scope>, Operation)> {
    let operation = Operation::new("https://management.azure.com/subscriptions/prod/providers/Microsoft.Compute/locations/westus/operations/1");
    Ok((Box::new(accounts::azure(None, None)?), operation))
}

async fn at_digitalocean() -> Outcome<(Box<dyn Scope>, Operation)> { Ok((Box::new(accounts::digitalocean(None)?), ["actions/1", "actions/2"].map(Operation::new).into_iter().collect())) }
async fn at_neon() -> Outcome<(Box<dyn Scope>, Operation)> { Ok((Box::new(accounts::neon(None)?), delete_a_branch().await?)) }

fn at_google(service: &Service, name: &str) -> Outcome<(Box<dyn Scope>, Operation)> {
    let project = accounts::google("shop", Location { .. })?;
    let operation = project.submitted(service, name.to_owned())?;
    Ok((Box::new(project), operation))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CHANGES]

#[rstest]
#[case::first_refused(&[&[Err(false)][..], &[Ok(())]], 1, Err(true))]
#[case::second_stage_refused(&[&[Ok(())][..], &[Err(false)], &[Ok(())]], 2, Err(false))]
#[case::refused_beside_an_accepted_one(&[&[Err(false), Ok(())][..], &[Ok(())]], 2, Err(false))]
#[case::lost_beside_a_refused_one(&[&[Err(false), Err(true)][..]], 2, Err(false))]
#[case::accepted(&[&[][..], &[Ok(()), Ok(())]], 2, Ok(()))]
#[tokio::test]
async fn mutations_stop_after_the_stage_that_fails(#[case] stages: &[&[Result<(), bool>]], #[case] sent: usize, #[case] want: Result<(), bool>) {
    let count = AtomicUsize::new(0);
    let send = async |answer: &Result<(), bool>| {
        count.fetch_add(1, Ordering::Relaxed);
        answer.map_err(|is_lost| if is_lost { ProviderError::TimedOut.unconfirmed() } else { Provider::Aws.refuse("the rule", Refusal::Absent) })
    };
    let mutations = stages.iter().fold(Mutations::new(), |mutations, stage| mutations.then(stage.iter().map(&send)));
    assert_eq!(count.load(Ordering::Relaxed), 0, "before the `await`");
    let answer = mutations.await;
    assert_eq!((answer.as_ref().map(drop).map_err(ProviderError::is_rejected), count.load(Ordering::Relaxed)), (want, sent), "{answer:?}");
}

#[rstest]
#[case::at_azure(vec![(409, refusal("AnotherOperationInProgress")), (503, refusal("ServerIsBusy")), (204, Value::Null)], discard_an_interface, 3)]
#[case::at_cloud_sql(
    vec![
        (409, json!({ "error": { "code": 409, "message": "Another operation was already in progress.", "errors": [{ "domain": "global", "reason": "operationInProgress" }] } })),
        (200, json!({ "name": "operation-2", "status": "PENDING" })),
    ],
    patch_a_server,
    2
)]
#[case::at_neon(
    vec![(423, json!({ "code": "", "message": "project already has running operations" })), (200, json!({ "branch": {}, "operations": [neon_operation("scheduling")] }))],
    delete_a_branch,
    2
)]
#[case::which_left_a_newer_revision(overtaken_by(OURS), edit_an_interface, 2)]
#[case::which_left_a_new_owner(overtaken_by(Uuid::from_u128(2)), edit_an_interface, 1, Some(Refusal::Foreign))]
fn a_change_waits_for_another_one_and_starts_from_what_it_left(
    #[case] answers: Vec<(u16, Value)>,
    #[case] change: impl AsyncFn() -> Outcome<Operation>,
    #[case] written: usize,
    #[case(default(None))] want: Option<Refusal>,
) -> Outcome {
    online(in_turn(answers), async |internet| {
        let changed = change().await;
        let refusal = changed.as_ref().err().and_then(|failure| failure.downcast_ref::<ProviderError>()?.refusal());
        assert_eq!((refusal, changed.is_ok(), internet.written()), (want, want.is_none(), written), "{changed:?}");
        Ok(())
    })
}

#[tokio::test(start_paused = true)]
async fn a_change_refused_until_its_time_is_over_goes_out_no_more() {
    let start = Instant::now();
    let send = async || match start.elapsed() {
        Duration::ZERO => {
            advance(Limits::default().contention.saturating_sub(Duration::from_millis(1))).await;
            Err(Provider::Azure.refuse("disk", Refusal::State("busy")))
        }
        _ => Ok(()),
    };
    let result = uncontended(Limits::default(), Status::Conflict, send).await;
    assert_matches!(result, Err(ProviderError::Refused { refusal: Refusal::State(_), .. }));
}

// --- [PROGRESS]

#[rstest]
#[case::refused_at_azure_once_it_ran(vec![(409, refusal("OperationNotAllowed"))], at_azure, Some(Progress::Failed { reason: "It was refused.".to_owned() }))]
#[case::out_of_reach_at_azure(vec![(403, refusal("OperationNotAllowed"))], at_azure, None)]
#[case::one_of_two_under_way(vec![action("in-progress"), action("completed")], at_digitalocean, Some(Progress::Pending { after: None }))]
#[case::one_of_two_failed(vec![action("errored"), action("completed")], at_digitalocean, Some(Progress::Failed { reason: String::new() }))]
#[case::with_a_status_nobody_knows(vec![action("paused"), action("completed")], at_digitalocean, Some(Progress::Awaiting(String::new())))]
#[case::queued_at_neon(vec![(200, started()), (200, json!({ "operation": neon_operation("scheduling") }))], at_neon, Some(Progress::Pending { after: None }))]
#[case::cancelled_at_neon(vec![(200, started()), (200, json!({ "operation": neon_operation("cancelled") }))], at_neon, Some(Progress::Failed { reason: "no capacity".to_owned() }))]
#[case::forgotten_by_neon(vec![(200, started()), (404, Value::Null)], at_neon, Some(Progress::Expired))]
#[case::failed_at_filestore(
    vec![(200, json!({ "done": true, "error": { "code": 8, "message": "no capacity" } }))],
    async || at_google(&Service::Filestore, "projects/shop/locations/europe-west1/operations/operation-1"),
    Some(Progress::Failed { reason: "RESOURCE_EXHAUSTED: no capacity".to_owned() })
)]
#[case::failed_at_cloud_sql(
    vec![(200, json!({ "status": "DONE", "error": { "errors": [{ "code": "INTERNAL_ERROR", "message": "no capacity" }] } }))],
    async || at_google(&Service::Sql, "operation-1"),
    Some(Progress::Failed { reason: "INTERNAL_ERROR: no capacity".to_owned() })
)]
fn an_operation_ends_as_its_supplier_says(#[case] answers: Vec<(u16, Value)>, #[case] begin: impl AsyncFn() -> Outcome<(Box<dyn Scope>, Operation)>, #[case] want: Option<Progress>) -> Outcome {
    online(in_turn(answers), async |_| {
        let (account, operation) = begin().await?;
        let progress = account.status(&operation).await;
        let is_told = match (&progress, &want) {
            (Ok(Progress::Failed { reason }), Some(Progress::Failed { reason: cause })) => reason.contains(cause),
            (progress, want) => progress.as_ref().ok().map(discriminant) == want.as_ref().map(discriminant),
        };
        assert!(is_told, "{progress:?}");
        Ok(())
    })
}
