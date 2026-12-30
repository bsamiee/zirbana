use core::assert_matches;

use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Client, Credential, DISK_API, NETWORK_INTERFACES, ResourceType, Subscription};
use zirbana_accounts::{Location, ProviderError, Refusal};
use zirbana_accounts_tests::{Outcome, online};

use crate::fixtures::InTurn;

// --- [VALUES] --------------------------------------------------------------------------

const OURS: Uuid = Uuid::from_u128(1);
const THEIRS: Uuid = Uuid::from_u128(2);

// --- [FIXTURES] ------------------------------------------------------------------------

fn subscription() -> Result<Subscription, ProviderError> {
    let client = Client::connect(Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
    Ok(Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location::default() })
}

fn refusal(code: &str) -> Value { json!({ "error": { "code": code, "message": "It was refused." } }) }

fn interface(etag: &str, owner: Uuid) -> Value { json!({ "id": "web", "etag": etag, "tags": { "owning-request": owner }, "properties": {} }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_change_waits_for_the_one_another_client_has_running() -> Outcome {
    let answers = [(409, refusal("AnotherOperationInProgress")), (503, refusal("ServerIsBusy")), (204, Value::Null)];
    online(InTurn::new(answers), async |internet| {
        assert_eq!(subscription()?.discard(NETWORK_INTERFACES, "web", None, OURS).await?, None);
        assert_eq!(internet.written(), 3);
        Ok(())
    })
}

#[test]
fn an_edit_that_lost_its_race_starts_from_the_newer_revision() -> Outcome {
    let answers = [(200, interface("1", OURS)), (412, refusal("PreconditionFailed")), (200, interface("2", OURS)), (200, interface("3", OURS))];
    online(InTurn::new(answers), async |internet| {
        assert_eq!(subscription()?.edit::<Value>(NETWORK_INTERFACES, "web", OURS, |_| Ok(())).await?, None);
        assert_eq!(internet.written(), 2);
        Ok(())
    })
}

#[test]
fn an_edit_that_lost_its_race_leaves_the_resource_of_a_new_owner_alone() -> Outcome {
    let answers = [(200, interface("1", OURS)), (412, refusal("PreconditionFailed")), (200, interface("2", THEIRS))];
    online(InTurn::new(answers), async |internet| {
        let edited = subscription()?.edit::<Value>(NETWORK_INTERFACES, "web", OURS, |_| Ok(())).await;
        assert_matches!(edited, Err(ProviderError::Refused { refusal: Refusal::Foreign, .. }));
        assert_eq!(internet.written(), 1);
        Ok(())
    })
}

#[rstest]
#[case::resource("ResourceNotFound", true)]
#[case::group("ResourceGroupNotFound", true)]
#[case::subscription_out_of_reach("SubscriptionNotFound", false)]
fn a_subscription_out_of_reach_says_nothing_about_its_resources(#[case] code: &str, #[case] is_absent: bool) -> Outcome {
    online(InTurn::new([(404, refusal(code))]), async |_| {
        let subscription = subscription()?;
        let read = subscription.client.find::<Value>(&subscription.url(NETWORK_INTERFACES, "web")?).await;
        assert_eq!(matches!(read, Ok(None)), is_absent, "{read:?}");
        Ok(())
    })
}

#[test]
fn a_resource_path_is_encoded_once() -> Outcome {
    let subscription = subscription()?;
    let address = |id: &str| subscription.url(ResourceType { namespace: "Microsoft.Compute", name: "disks", version: DISK_API }, id);
    let read = address("/subscriptions/prod/resourceGroups/größe/providers/Microsoft.Compute/disks/data")?;
    assert_eq!(address(read.path())?, read);
    Ok(())
}
