use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, convert::identity, future::ready, iter::repeat_n, num::NonZero, time::Duration};
use std::{sync::Arc, time::SystemTime};

use aws_credential_types::{Credentials, credential_fn::provide_credentials_fn, provider::SharedCredentialsProvider};
use futures::TryStreamExt;
use jiff::Timestamp;
use object_store::ObjectStoreExt;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_INTERFACES, NetworkInterface, ResourceType, VIRTUAL_MACHINES};
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::object_store::{Bucket, Service};
use zirbana_accounts::{Condition, Kind, Location, Observation, Provider, ProviderError, Resource, Scope, Status, Supplier};
use zirbana_accounts::{aws, aws_sdk::AccessKey, aws_sdk::policies::Statement, doppler, google, hostinger::Subscription, neon, openbao};
use zirbana_accounts_tests::{Answers, Outcome, accounts, online};

use crate::fixtures::{answer, in_turn, serve};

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
    Ok(vault.secret("kv", "services/api", NonZero::new(2), None).await.map(|_| true))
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
#[case::entry_that_openbao_lacks((404, json!({ "errors": [] })), find_at_openbao, Err(Status::Absent))]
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
fn an_azure_object_goes_back_as_it_was_read_beside_what_changed() -> Outcome {
    let address = json!({ "publicIPAddress": { "id": "/web" }, "privateIPAllocationMethod": "Dynamic" });
    let read = json!({ "id": "/card", "properties": { "provisioningState": "Succeeded", "ipConfigurations": [{ "name": "primary", "properties": address }] } });
    let mut card = serde_path_to_error::deserialize::<_, zirbana_accounts::azure::Resource<NetworkInterface>>(read)?;
    card.properties.ip_configurations.iter_mut().for_each(|configuration| configuration.properties.public_ip_address = None);
    let (sent, cleared) = (json!(card), json!({ "publicIPAddress": null, "privateIPAllocationMethod": "Dynamic" }));
    let places = ["/properties/provisioningState", "/properties/ipConfigurations/0/properties", "/properties/enableIPForwarding"];
    assert_eq!(places.map(|place| sent.pointer(place)), [Some(&json!("Succeeded")), Some(&cleared), None], "{sent}");

    card.properties.ip_configurations.clear();
    assert_eq!(json!(card).pointer("/properties/ipConfigurations"), Some(&json!([])));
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

// --- [ORGANIZATIONS]

#[rstest]
#[case::that_repeats_its_cursor_on_the_last_page(vec![json!({ "rows": [1, 2], "pagination": { "cursor": "a" } }), json!({ "rows": [3], "pagination": { "cursor": "b" } })], Some("2"))]
#[case::without_a_limit(
    vec![json!({ "rows": [1, 2], "pagination": { "cursor": "a" } }), json!({ "rows": [3], "pagination": { "cursor": "b" } }), json!({ "rows": [], "pagination": { "cursor": "b" } })],
    None
)]
#[case::that_names_its_next_page(vec![json!({ "rows": [1], "pagination": { "next": "a" } }), json!({ "rows": [2, 3], "pagination": { "sort_by": "updated_at" } })], Some("2"))]
fn a_listing_of_neon_ends_with_its_last_page(#[case] pages: Vec<Value>, #[case] limit: Option<&'static str>) -> Outcome {
    online(in_turn(pages.into_iter().map(|page| (200, page))), async |_| {
        let rows = |page: Value| page["rows"].as_array().cloned().unwrap_or_default();
        let listed = accounts::neon(None)?.client.pages(["projects"], limit.map(|limit| ("limit", limit)), rows).try_collect::<Vec<_>>().await?;
        assert_eq!(listed, [1, 2, 3]);
        Ok(())
    })
}

#[rstest]
#[case::it_has_to_choose_between(None, None, [true, true, false])]
#[case::of_which_one_is_declared(Some("org-2"), Some("org-2"), [false, true, false])]
#[case::beside_the_declared_one_it_does_not_reach(Some("org-3"), None, [false; 3])]
fn a_key_to_two_organizations_of_neon_orders_for_the_declared_one_alone(#[case] declared: Option<&str>, #[case] orders_for: Option<&str>, #[case] reached: [bool; 3]) -> Outcome {
    let organizations = json!([{ "id": "org-1", "name": "Shop", "plan": "launch" }, { "id": "org-2", "name": "Lab", "plan": "free" }]);
    online(in_turn([(200, json!({ "organizations": organizations }))]), async |_| {
        let account = neon::Account { id: declared.map(str::to_owned), ..accounts::neon(None)? };
        assert_eq!(account.account().await.ok().flatten().as_deref(), orders_for);
        assert_eq!([account.reaches("org-1").await?, account.reaches("org-2").await?, account.reaches("org-3").await?], reached);
        Ok(())
    })
}

// --- [SECRETS]

#[test]
fn a_download_holds_the_requested_config_or_fails() -> Outcome {
    let production = Answers(|request| {
        let is_authorized = request.headers().get("authorization").is_some_and(|token| token == "Bearer dp.st.production.1");
        let query = request.uri().query().filter(|_| is_authorized && request.uri().path() == "/v3/configs/config/secrets/download")?;
        let identity = if query.contains("config=unnamed") { json!({}) } else { json!({ "DOPPLER_CONFIG": "production", "DOPPLER_PROJECT": "shop", "DATABASE_URL": "postgres://db" }) };
        (!query.contains("config=gone")).then_some(identity)
    });
    online(production, async |_| {
        let client = doppler::Client::connect("dp.st.production.1")?;
        assert!(client.download("shop", "production").await?.contains_key("DATABASE_URL"));
        for (project, config, want) in [("shop", "staging", Status::Invalid), ("blog", "production", Status::Invalid), ("shop", "gone", Status::Absent), ("shop", "unnamed", Status::Unreadable)] {
            assert_eq!(client.download(project, config).await.err().map(|failure| failure.status()), Some(want), "{project} {config}");
        }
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
        let found = client.secret("team/kv/", "services/api", NonZero::new(3), Some("production")).await?;
        assert_eq!((found.version.as_deref(), found.value.get("PORT").map(SecretString::expose_secret)), (Some("3"), Some("5432")));
        Ok(())
    })
}

// --- [BUCKETS]

#[rstest]
#[case::that_ends_in_minutes(Duration::from_mins(4), 2)]
#[case::that_ends_in_an_hour(Duration::from_hours(1), 1)]
#[case::that_lasts(_, 1)]
#[tokio::test]
async fn an_s3_bucket_renews_a_credential_shortly_before_its_end(#[case(opt)] lifetime: Option<Duration>, #[case] want: usize) -> Outcome {
    let (server, all_answered) = serve(repeat_n(answer("404 Not Found", ""), 2))?;
    let endpoint = format!("http://{}", server.url([])?.authority());
    let key = AccessKey { id: "testing", secret: "testing", session_token: None };
    let issued = Arc::new(AtomicUsize::new(0));
    let (issuing, ending) = (Arc::clone(&issued), lifetime.map(|left| SystemTime::try_from(Timestamp::now() + left)).transpose()?);
    let issuer = provide_credentials_fn(move || {
        issuing.fetch_add(1, Ordering::Relaxed);
        ready(Ok(Credentials::new("testing", "testing", Some("session".to_owned()), ending, "cases")))
    });
    let config = key.config(&endpoint, "us-east-1").credentials_provider(SharedCredentialsProvider::new(issuer)).build();
    let bucket = Bucket { service: Service::S3 { region: "us-east-1".to_owned(), config: config.into() }, ..Bucket::s3(Provider::S3Compatible, &endpoint, "us-east-1", key, "media") };
    let store = bucket.object_store()?;
    for _ in 0..2 {
        assert_matches!(store.get(&"report".into()).await, Err(object_store::Error::NotFound { .. }));
    }
    assert_eq!(issued.load(Ordering::Relaxed), want);
    all_answered()
}
