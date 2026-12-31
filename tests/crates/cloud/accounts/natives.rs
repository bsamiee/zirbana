use core::{assert_matches, convert::identity, num::NonZero};

use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_INTERFACES, ResourceType, VIRTUAL_MACHINES};
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::{
    Condition, Kind, Location, Observation, Provider, ProviderError, Refusal, Resource, Status, Supplier, aws, aws_sdk::policies::Statement, doppler, google, hostinger::Subscription, openbao,
};
use zirbana_accounts_tests::{Answers, Outcome, accounts, online};

use crate::fixtures::in_turn;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
struct Registry;

impl Resource for Registry {
    type Request<'input> = &'input str;

    const KIND: &'static str = "registry";

    fn name<'input>(name: &Self::Request<'input>) -> Option<&'input str> { Some(name) }
}

impl Kind<Team> for Registry {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collections: &["registries"], .. };

    fn observe(_: &Team, native: Value, (): &()) -> Result<Observation<Self>, ProviderError> {
        let name = native.get("name").and_then(Value::as_str).unwrap_or_default();
        Ok(Observation::new(name, name, None, Condition::Ready, Self))
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn find_at_azure() -> Outcome<Result<bool, ProviderError>> {
    let subscription = accounts::azure(Some("shop"), None)?;
    Ok(subscription.client.find::<Value>(&subscription.url(NETWORK_INTERFACES, "web")?).await.map(|found| found.is_some()))
}

async fn find_at_openbao() -> Outcome<Result<bool, ProviderError>> {
    let vault = openbao::Client::connect("https://vault.example".parse()?, "trial")?;
    Ok(vault.secret("kv", "services/api", NonZero::new(2), None).await.map(|found| found.is_some()))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REGIONS]

#[rstest]
#[case::no_region_yet("", "us-east-1", None)]
#[case::china("cn-north-1", "cn-northwest-1", Some("cn-north-1.amazonaws.com.cn"))]
fn a_region_stays_in_its_partition(#[case] region: &str, #[case] home: &str, #[case] domain: Option<&str>) {
    assert_eq!((aws::home_region(region).as_str(), aws::regional_domain(region).ok().as_deref()), (home, domain));
}

#[rstest]
#[case::region_of_the_zone(google::located, "europe-west1", true)]
#[case::another_region(google::located, "us-central1", false)]
#[case::zone_that_names_no_region(identity, "us-east-1", true)]
fn a_zone_at_google_keeps_objects_of_other_regions_out(#[case] select: fn(Location) -> Location, #[case] region: &str, #[case] contained: bool) {
    let selected = select(Location { region: None, zone: Some("europe-west1-b".to_owned()) });
    assert_eq!(selected.contains(&Location { region: Some(region.to_owned()), zone: None }), contained);
}

// --- [AMOUNTS]

#[rstest]
#[case::cents("USD", Some("17.99"))]
#[case::no_smaller_unit("JPY", Some("1799"))]
#[case::thousandths("KWD", Some("1.799"))]
#[case::no_currency_of_iso_4217("???", None)]
fn hostinger_states_an_amount_in_the_smallest_unit_of_its_currency(#[case] currency: &str, #[case] want: Option<&str>) -> Result<(), ProviderError> {
    let subscription = Provider::Hostinger.decode::<Subscription>(json!({ "id": "1", "currency_code": currency, "total_price": 1_799 }))?;
    assert_eq!(subscription.amount(subscription.total_price).map(|amount| amount.to_string()).as_deref(), want);
    Ok(())
}

// --- [POLICIES]

#[rstest]
#[case::anonymous(json!({ "Principal": "*" }), true, true)]
#[case::every_account(json!({ "Principal": { "AWS": ["*"] } }), true, true)]
#[case::every_federated_user(json!({ "Principal": { "Federated": "*" } }), true, false)]
#[case::all_but_one_role(json!({ "NotPrincipal": { "AWS": "arn:aws:iam::123456789012:role/readers" } }), true, false)]
#[case::one_role(json!({ "Principal": { "AWS": "arn:aws:iam::123456789012:role/readers" } }), false, false)]
fn a_statement_that_names_everyone_can_still_leave_somebody_out(#[case] principal: Value, #[case] names: bool, #[case] covers: bool) -> Result<(), ProviderError> {
    let fields = [("Effect".to_owned(), "Deny".into()), ("Action".to_owned(), "*".into())];
    let statement = Provider::Aws.decode::<Statement>(fields.into_iter().chain(principal.as_object().cloned().unwrap_or_default()).collect::<Value>())?;
    assert_eq!((statement.names_everyone(), statement.covers_everyone()), (names, covers), "{principal}");
    Ok(())
}

// --- [RESOURCES]

#[rstest]
#[case::resource_that_azure_lacks((404, json!({ "error": { "code": "ResourceNotFound", "message": "It was refused." } })), find_at_azure, Ok(false))]
#[case::subscription_out_of_reach((404, json!({ "error": { "code": "SubscriptionNotFound", "message": "It was refused." } })), find_at_azure, Err(Status::Forbidden))]
#[case::entry_that_openbao_lacks((404, json!({ "errors": [] })), find_at_openbao, Ok(false))]
#[case::mount_that_openbao_lacks((404, json!({ "errors": ["no handler for route"] })), find_at_openbao, Err(Status::Absent))]
#[case::deleted_version((404, json!({ "data": { "data": null, "metadata": { "version": 2, "deletion_time": "2026-12-01T00:00:00Z" } } })), find_at_openbao, Err(Status::Unreadable))]
#[case::newer_version((200, json!({ "data": { "data": { "PIN": "127493" }, "metadata": { "version": 3 } } })), find_at_openbao, Err(Status::Unreadable))]
#[case::value_that_is_no_text((200, json!({ "data": { "data": { "PIN": 127_493 }, "metadata": { "version": 2 } } })), find_at_openbao, Err(Status::Unreadable))]
fn what_nobody_can_use_is_not_absent_and_stays_out_of_the_failure(
    #[case] answer: (u16, Value),
    #[case] find: impl AsyncFn() -> Outcome<Result<bool, ProviderError>>,
    #[case] want: Result<bool, Status>,
) -> Outcome {
    online(in_turn([answer]), async |_| {
        let found = find().await?;
        assert!(!format!("{found:?}").contains("127493"), "{found:?}");
        assert_eq!(found.map_err(|failure| failure.status()), want);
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

#[test]
fn an_order_that_states_a_name_is_found_by_it_and_not_by_its_owner() -> Outcome {
    online(in_turn([(200, json!({ "registry": { "name": "shop" } }))]), async |_| {
        let found = Supplier::<Registry>::find_order(&accounts::digitalocean(None)?, &"shop", Uuid::from_u128(7)).await?;
        assert_eq!(found.map(|found| found.identity.id).as_deref(), Some("shop"));
        Ok(())
    })
}

// --- [SECRETS]

#[test]
fn a_download_holds_the_requested_config_or_none() -> Outcome {
    let production = Answers(|request| {
        let is_authorized = request.headers().get("authorization").is_some_and(|token| token == "Bearer dp.st.production.1");
        let query = request.uri().query().filter(|_| is_authorized && request.uri().path() == "/v3/configs/config/secrets/download")?;
        let identity = if query.contains("config=unnamed") { json!({}) } else { json!({ "DOPPLER_CONFIG": "production", "DOPPLER_PROJECT": "shop", "DATABASE_URL": "postgres://db" }) };
        (!query.contains("config=gone")).then_some(identity)
    });
    online(production, async |_| {
        let client = doppler::Client::connect("dp.st.production.1")?;
        assert_matches!(client.download("shop", "production").await?, Some(values) if values.contains_key("DATABASE_URL"));
        assert_matches!(client.download("shop", "gone").await?, None);
        for (project, config) in [("shop", "staging"), ("blog", "production")] {
            assert_matches!(client.download(project, config).await, Err(ProviderError::Refused { refusal: Refusal::Invalid(_), .. }));
        }
        assert_matches!(client.download("shop", "unnamed").await, Err(ProviderError::Unusable { provider: Provider::Doppler, .. }));
        Ok(())
    })
}

#[test]
fn an_entry_is_read_at_its_mount_namespace_and_version() -> Outcome {
    let vault = Answers(|request| {
        let is_selected = request.headers().get("X-Vault-Namespace").is_some_and(|namespace| namespace == "production");
        let is_entry = request.uri().path_and_query().is_some_and(|address| address == "/proxy/v1/team/kv/data/services/api?version=3");
        (is_entry && is_selected).then(|| json!({ "data": { "data": { "PORT": "5432" }, "metadata": { "version": 3 } } }))
    });
    online(vault, async |_| {
        let client = openbao::Client::connect("https://vault.example/proxy".parse()?, "trial")?;
        let found = client.secret("team/kv/", "services/api", NonZero::new(3), Some("production")).await?.ok_or("the entry is missing")?;
        assert_eq!((found.version.as_deref(), found.value.get("PORT").map(SecretString::expose_secret)), (Some("3"), Some("5432")));
        Ok(())
    })
}
