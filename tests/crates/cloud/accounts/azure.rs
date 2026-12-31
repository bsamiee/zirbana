use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_INTERFACES, ResourceType, VIRTUAL_MACHINES};
use zirbana_accounts::{Operation, Progress, ProviderError, Refusal, Scope};
use zirbana_accounts_tests::{Outcome, accounts, online};

use crate::fixtures::InTurn;

// --- [FIXTURES] ------------------------------------------------------------------------

const OURS: Uuid = Uuid::from_u128(1);
const THEIRS: Uuid = Uuid::from_u128(2);

fn refusal(code: &str) -> Value { json!({ "error": { "code": code, "message": "It was refused." } }) }

fn interface(etag: &str, owner: Uuid) -> Value { json!({ "id": "web", "etag": etag, "tags": { "owning-request": owner }, "properties": {} }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::starts_from_the_newer_revision(OURS, None, 2)]
#[case::leaves_the_resource_of_a_new_owner_alone(THEIRS, Some(Refusal::Foreign), 1)]
fn an_edit_that_lost_its_race(#[case] owner: Uuid, #[case] want: Option<Refusal>, #[case] written: usize) -> Outcome {
    let answers = [(200, interface("1", OURS)), (412, refusal("PreconditionFailed")), (200, interface("2", owner)), (200, interface("3", owner))];
    online(InTurn::new(answers), async |internet| {
        let edited = accounts::azure(Some("shop"), None)?.edit::<Value>(NETWORK_INTERFACES, "web", OURS, |_| Ok(())).await;
        assert_eq!((edited.as_ref().err().and_then(ProviderError::refusal), edited.is_ok(), internet.written()), (want, want.is_none(), written), "{edited:?}");
        Ok(())
    })
}

#[rstest]
#[case::refused(409, true)]
#[case::out_of_reach(403, false)]
fn an_operation_has_failed_when_its_address_answers_with_a_refusal(#[case] status: u16, #[case] has_failed: bool) -> Outcome {
    online(InTurn::new([(status, refusal("OperationNotAllowed"))]), async |_| {
        let operation = Operation::new("https://management.azure.com/subscriptions/prod/providers/Microsoft.Compute/locations/westus/operations/1");
        let progress = accounts::azure(None, None)?.status(&operation).await;
        assert_eq!(matches!(&progress, Ok(Progress::Failed { reason }) if reason.contains("It was refused.")), has_failed, "{progress:?}");
        Ok(())
    })
}

#[rstest]
#[case::resource("ResourceNotFound", true)]
#[case::group("ResourceGroupNotFound", true)]
#[case::subscription_out_of_reach("SubscriptionNotFound", false)]
fn a_subscription_out_of_reach_says_nothing_about_its_resources(#[case] code: &str, #[case] is_absent: bool) -> Outcome {
    online(InTurn::new([(404, refusal(code))]), async |_| {
        let subscription = accounts::azure(Some("shop"), None)?;
        let read = subscription.client.find::<Value>(&subscription.url(NETWORK_INTERFACES, "web")?).await;
        assert_eq!(matches!(read, Ok(None)), is_absent, "{read:?}");
        Ok(())
    })
}

#[test]
fn a_resource_path_is_encoded_once() -> Outcome {
    let subscription = accounts::azure(None, None)?;
    let address = |id: &str| subscription.url(ResourceType { name: "disks", ..VIRTUAL_MACHINES }, id);
    let read = address("/subscriptions/prod/resourceGroups/größe/providers/Microsoft.Compute/disks/data")?;
    assert_eq!(address(read.path())?, read);
    Ok(())
}
