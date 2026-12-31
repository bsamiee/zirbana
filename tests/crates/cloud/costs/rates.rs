use core::cmp::Ordering;
use core::num::NonZero;

use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts_tests::Outcome;
use zirbana_costs::rates::{Currency, Period, Rate, Unrated};

// --- [FIXTURES] ------------------------------------------------------------------------

fn dollars(hourly: &str) -> Outcome<Rate> { Ok(Rate::new(hourly.parse()?, Currency::USD, Period::Hour)?) }

fn euros(hourly: &str) -> Outcome<Rate> { Ok(Rate::new(hourly.parse()?, "EUR".parse()?, Period::Hour)?) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::second("0.0000024801587302", Period::Second, "0.008928571")]
#[case::day("0.6", Period::Day, "0.025")]
#[case::month_of_730_hours("300", Period::Month, "0.410958904")]
#[case::year("87.6", Period::Year, "0.01")]
fn an_amount_over_any_period_is_a_rate_per_hour(#[case] amount: &str, #[case] per: Period, #[case] want: &str) -> Outcome {
    assert_eq!(Rate::new(amount.parse()?, Currency::USD, per)?.hourly(), want.parse::<Decimal>()?, "{amount} per {per}");
    Ok(())
}

#[rstest]
#[case::by_the_month(300.0, Period::Month)]
#[case::by_the_week(10.0, Period::Week)]
#[case::by_the_second(0.000_002_480_158_730_2, Period::Second)]
fn a_declared_rate_is_written_as_somebody_declared_it(#[case] amount: f64, #[case] per: Period) -> Outcome {
    let declared = json!({ "amount": amount, "currency": "USD", "per": per });
    assert_eq!(json!(serde_path_to_error::deserialize::<_, Rate>(declared.clone())?), declared);
    Ok(())
}

#[rstest]
#[case::below_zero(json!({ "amount": -1, "currency": "USD", "per": "hour" }))]
#[case::with_a_cap_below_zero(json!({ "amount": 1, "currency": "USD", "per": "hour", "monthly": -1 }))]
#[case::currency_nobody_issues(json!({ "amount": 1, "currency": "FOO", "per": "hour" }))]
#[case::currency_in_small_letters(json!({ "amount": 1, "currency": "usd", "per": "hour" }))]
#[case::currency_by_its_sign(json!({ "amount": 1, "currency": "$", "per": "hour" }))]
fn a_rate_nobody_can_compare_is_refused(#[case] declared: Value) {
    let refused = serde_path_to_error::deserialize::<_, Rate>(declared.clone()).map_err(|error| error.inner().is_data());
    assert_eq!(refused, Err(true), "{declared}");
}

#[rstest]
#[case::whole(("0.1", Period::Hour), ("0.4", Period::Hour), 4)]
#[case::with_a_rest(("0.15", Period::Hour), ("0.4", Period::Hour), 2)]
#[case::dearer_than_the_limit(("0.41", Period::Hour), ("0.4", Period::Hour), 0)]
#[case::free(("0", Period::Hour), ("0.4", Period::Hour), u64::MAX)]
#[case::prices_and_budget_by_the_month(("50", Period::Month), ("200", Period::Month), 4)]
#[case::price_by_the_hour_and_budget_by_the_month(("0.1", Period::Hour), ("292", Period::Month), 4)]
#[case::price_by_the_week_and_budget_by_the_year(("7", Period::Week), ("3650", Period::Year), 10)]
fn a_limit_holds_as_many_as_it_pays_for(#[case] (each, per): (&str, Period), #[case] (limit, within): (&str, Period), #[case] want: u64) -> Outcome {
    let (amount, limit) = (each.parse()?, Rate::new(limit.parse()?, Currency::USD, within)?);
    let [same, other] = [Currency::USD, "EUR".parse()?].map(|currency| Rate::new(amount, currency, per));
    assert_eq!((same?.count_within(limit), other?.count_within(limit)), (Some(want), None), "{each} per {per}");
    Ok(())
}

#[rstest]
#[case::price_of_its_month("96", Period::Month, 1)]
#[case::less_than_its_month("95.99", Period::Month, 0)]
#[case::three_months_of_it("288", Period::Month, 3)]
#[case::twelve_months("1152", Period::Year, 1)]
#[case::price_of_its_hour("0.14286", Period::Hour, 1)]
#[case::less_than_its_hour("0.14", Period::Hour, 0)]
#[case::day_at_the_full_price("3.42864", Period::Day, 1)]
#[case::day_at_the_price_of_its_month("3.2", Period::Day, 0)]
fn a_cap_counts_for_a_limit_on_whole_months_alone(#[case] limit: &str, #[case] within: Period, #[case] want: u64) -> Outcome {
    let server = dollars("0.14286")?.capped(96.into())?;
    assert_eq!(server.count_within(Rate::new(limit.parse()?, Currency::USD, within)?), Some(want), "{server} in {limit} per {within}");
    Ok(())
}

#[test]
fn a_cap_stays_through_sums_and_multiples_and_is_written_beside_the_hour() -> Outcome {
    let (server, disk) = (dollars("0.14286")?.capped(96.into())?, Rate::new(8.into(), Currency::USD, Period::Month)?);
    let both = server.plus(disk)?;
    let months = |amount: u32| Outcome::Ok(Rate::new(amount.into(), Currency::USD, Period::Month)?);
    assert_eq!([both.count_within(months(104)?), both.count_within(months(103)?), both.times(3.into()).count_within(months(312)?)], [Some(1), Some(0), Some(1)], "{both}");
    assert_eq!(json!(server), json!({ "amount": 0.142_86, "currency": "USD", "per": "hour", "monthly": 96.0 }));
    assert_eq!(json!(dollars("0.1")?.capped(96.into())?), json!({ "amount": 0.1, "currency": "USD", "per": "hour" }), "73 a month never reach the cap");
    Ok(())
}

#[test]
fn rates_compare_and_add_up_within_one_currency() -> Outcome {
    let (server, disk, address) = (dollars("0.0104")?, Rate::new(8.into(), Currency::USD, Period::Month)?, euros("0.005")?);
    let monthly = |amount: &str| Outcome::Ok(Rate::new(amount.parse()?, Currency::USD, Period::Month)?);
    assert_eq!(Rate::sum([Ok(server), Ok(disk)]), Ok(monthly("15.592")?));
    assert_eq!(server.plus(disk)?.count_within(monthly("155.92")?), Some(10), "ten of both cost ten times their sum");
    let (thirds, sevenths) = (disk.split(NonZero::new(3).ok_or("parts")?), disk.split(NonZero::new(7).ok_or("parts")?));
    assert_eq!(
        [thirds.count_within(disk), sevenths.count_within(disk), thirds.plus(sevenths)?.times(21.into()).count_within(disk.times(Decimal::TEN))],
        [Some(3), Some(7), Some(1)],
        "parts add up to the whole"
    );
    assert_eq!(Rate::sum([Ok(server), Ok(address)]), Err(Unrated::Currencies(Currency::USD, address.currency())));
    assert_eq!(Rate::sum([Ok(server), Err(Unrated::Metered), Ok(disk)]), Err(Unrated::Metered));
    assert_eq!(Rate::sum([Ok(Rate::free(Currency::USD)), Ok(address), Ok(Rate::free(Currency::USD))]), Ok(address), "nothing costs the same in every currency");
    assert_eq!(Rate::sum([]), Err(Unrated::Unknown(Vec::new())));
    assert_eq!(Rate::by_currency([server, address, disk.times(Decimal::TWO)]), [address, monthly("23.592")?]);
    assert_eq!([server.partial_cmp(&disk), server.partial_cmp(&address)], [Some(Ordering::Less), None]);
    Ok(())
}
