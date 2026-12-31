use rstest::rstest;
use serde_json::json;
use zirbana_accounts::{Provider, ProviderError, hostinger::Subscription};

// --- [TESTS] ---------------------------------------------------------------------------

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
