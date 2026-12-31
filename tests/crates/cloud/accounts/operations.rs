use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, mem::discriminant, time::Duration};

use google_cloud_sql_v1::model::SqlInstancesPatchRequest;
use reqwest::Method;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::time::{Instant, advance};
use uuid::Uuid;
use zirbana_accounts::azure::NETWORK_INTERFACES;
use zirbana_accounts::google::{Mutation, Service};
use zirbana_accounts::{Limits, Location, Mutations, Operation, Progress, Provider, ProviderError, Refusal, Scope, neon, uncontended};
use zirbana_accounts_tests::{Outcome, Shelf, accounts, online};

use crate::fixtures::{InTurn, answer, serve};

// --- [FIXTURES] ------------------------------------------------------------------------

fn refusal(code: &str) -> Value { json!({ "error": { "code": code, "message": "It was refused." } }) }

fn at_neon(status: &str) -> Value { json!({ "id": Uuid::from_u128(7), "project_id": "quiet-sun-1", "action": "delete_timeline", "status": status, "error": "no capacity" }) }

async fn discard_an_interface() -> Outcome<Operation> { Ok(accounts::azure(Some("shop"), None)?.discard(NETWORK_INTERFACES, "web", None, Uuid::from_u128(1)).await?) }

async fn patch_a_server() -> Outcome<Operation> { Ok(SqlInstancesPatchRequest::new().set_instance("db").submit(&accounts::google("shop", Location::default())?).await?) }

async fn delete_a_branch() -> Outcome<Operation> { Ok(accounts::neon(None)?.client.delete(["projects", "quiet-sun-1", "branches", "br-1"]).await?) }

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
#[case::azure(vec![(409, refusal("AnotherOperationInProgress")), (503, refusal("ServerIsBusy")), (204, Value::Null)], discard_an_interface)]
#[case::cloud_sql(
    vec![
        (409, json!({ "error": { "code": 409, "message": "Another operation was already in progress.", "errors": [{ "domain": "global", "reason": "operationInProgress" }] } })),
        (200, json!({ "name": "operation-2", "status": "PENDING" })),
    ],
    patch_a_server
)]
#[case::neon(
    vec![(423, json!({ "code": "", "message": "project already has running operations" })), (200, json!({ "branch": {}, "operations": [at_neon("scheduling")] }))],
    delete_a_branch
)]
fn a_change_waits_for_the_one_that_somebody_else_has_running(#[case] answers: Vec<(u16, Value)>, #[case] change: impl AsyncFn() -> Outcome<Operation>) -> Outcome {
    let sent = answers.len();
    online(InTurn::new(answers), async |internet| {
        change().await?;
        assert_eq!(internet.written(), sent);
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
    let result = uncontended(Limits::default(), |error| matches!(error.refusal(), Some(Refusal::State(_))), send).await;
    assert_matches!(result, Err(ProviderError::Refused { refusal: Refusal::State(_), .. }));
}

// --- [PROGRESS]

#[rstest]
#[case::under_way(&["in-progress"], Progress::Pending { after: None })]
#[case::with_a_failure_before_a_success(&["errored", "completed"], Progress::Failed { reason: String::new() })]
#[case::with_a_status_nobody_knows(&["paused", "completed"], Progress::Awaiting(String::new()))]
fn digitalocean_says_what_becomes_of_a_batch_of_actions(#[case] statuses: &'static [&'static str], #[case] want: Progress) -> Outcome {
    let actions = move || (1_u64..).zip(statuses);
    let shelf = Shelf::digitalocean(move |objects| actions().for_each(|(id, status)| objects.stock("actions", &format!("actions/{id}"), &json!({ "id": id, "status": status }))));
    online(shelf, async |_| {
        let batch = actions().map(|(id, _)| Operation::new(id)).collect::<Operation>();
        let progress = accounts::digitalocean(None)?.status(&batch).await?;
        assert_eq!(discriminant(&progress), discriminant(&want), "{progress:?}");
        Ok(())
    })
}

#[rstest]
#[case::queued("200 OK", "scheduling", Progress::Pending { after: None })]
#[case::cancelled("200 OK", "cancelled", Progress::Failed { reason: String::new() })]
#[case::with_a_status_nobody_knows("200 OK", "paused", Progress::Awaiting(String::new()))]
#[case::forgotten("404 Not Found", "finished", Progress::Expired)]
#[tokio::test]
async fn neon_says_what_becomes_of_an_operation(#[case] reply: &str, #[case] status: &str, #[case] want: Progress) -> Outcome {
    let started = json!({ "branch": {}, "operations": [at_neon("running")] });
    let (client, requests) = serve([answer("200 OK", &started.to_string()), answer(reply, &json!({ "operation": at_neon(status) }).to_string())])?;
    let account = neon::Account::new(client.into(), None, None);
    let operation = account.client.submit(Method::DELETE, ["projects", "quiet-sun-1", "branches", "br-1"], None::<&Value>).await?;
    let progress = account.status(&operation).await?;
    assert_eq!(discriminant(&progress), discriminant(&want), "{progress:?}");
    requests().map(drop)
}

#[rstest]
#[case::filestore(
    Service::Filestore,
    "projects/shop/locations/europe-west1/operations/operation-1",
    json!({ "done": true, "error": { "code": 8, "message": "no capacity" } }),
    "RESOURCE_EXHAUSTED: no capacity"
)]
#[case::cloud_sql(Service::Sql, "operation-1", json!({ "status": "DONE", "error": { "errors": [{ "code": "INTERNAL_ERROR", "message": "no capacity" }] } }), "INTERNAL_ERROR: no capacity")]
fn a_failed_operation_at_google_names_its_code_and_its_message(#[case] service: Service, #[case] operation: &str, #[case] answer: Value, #[case] reason: &str) -> Outcome {
    online(InTurn::new([(200, answer)]), async |_| {
        let project = accounts::google("shop", Location::default())?;
        let operation = project.submitted(&service, operation.to_owned())?;
        assert_eq!(project.status(&operation).await?, Progress::Failed { reason: reason.to_owned() });
        Ok(())
    })
}
