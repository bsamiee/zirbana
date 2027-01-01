use proptest::prelude::{Strategy, prop_assert, prop_assert_eq};
use proptest::{property_test, sample};
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::json;
use zirbana_accounts_tests::Outcome;
use zirbana_costs::rates::Period::{self, Day, Hour, Month, Week, Year};
use zirbana_costs::rates::{Cost, Currency, Rate};

// --- [VALUES] --------------------------------------------------------------------------

const PERIODS: [Period; 5] = [Hour, Day, Week, Month, Year];

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_near(left: Decimal, right: Decimal) -> bool { (left - right).abs() <= Decimal::new(1, 5) }

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) const fn dollars(amount: Decimal, per: Period) -> Rate { Rate { amount, currency: Currency::USD, per } }

fn amounts() -> impl Strategy<Value = Decimal> { (1_i64..100_000, 0_u32..=4).prop_map(|(digits, scale)| Decimal::new(digits, scale)) }
fn costs() -> impl Strategy<Value = Cost> { (amounts(), sample::select(&PERIODS)).prop_map(|(amount, per)| Cost::from(dollars(amount, per))) }

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn an_amount_costs_itself_over_its_own_period_and_adds_up_by_the_hours_of_any_other(#[strategy = amounts()] amount: Decimal, #[strategy = sample::select(&PERIODS)] per: Period) {
    let cost = Cost::from(dollars(amount, per));
    prop_assert!(is_near(cost.over(per), amount), "{cost} over a {per} is no {amount}");
    prop_assert!(is_near(cost.over(Day), cost.over(Hour) * Decimal::from(24)) && is_near(cost.over(Year), cost.over(Month) * Decimal::from(12)), "{cost}");
    prop_assert!(is_near(cost.over(Month), cost.over(Hour) * Decimal::from(730)), "{cost}");
}

#[property_test]
fn a_cap_ends_what_a_month_costs_and_no_shorter_time(#[strategy = costs()] cost: Cost, #[strategy = amounts()] cap: Decimal) {
    let capped = cost.capped(cap);
    prop_assert_eq!([capped.over(Hour), capped.over(Month)], [cost.over(Hour), cost.over(Month).min(cap)]);
    prop_assert!(is_near(capped.over(Year), capped.over(Month) * Decimal::from(12)), "{capped}");
}

#[property_test]
fn a_total_costs_the_sum_of_its_parts_over_any_period(#[strategy = [costs(), costs(), costs()]] parts: [Cost; 3], #[strategy = amounts()] cap: Decimal) {
    let [server, disk, address] = parts;
    let parts = [server.capped(cap), disk, address];
    let totals = Cost::totals(parts);
    prop_assert_eq!(totals.len(), 1);
    let sum = |period| (totals.iter().map(|total| total.over(period)).sum::<Decimal>(), parts.iter().map(|part| part.over(period)).sum::<Decimal>());
    prop_assert!([Hour, Day, Month].into_iter().map(sum).all(|(total, sum)| is_near(total, sum)), "{totals:?} is not the sum of {parts:?}");
}

#[property_test]
fn a_limit_pays_for_as_many_pieces_as_cost_that_much(
    #[strategy = costs()] piece: Cost,
    #[strategy = amounts()] cap: Decimal,
    #[strategy = 1_u64..1_000] count: u64,
    #[strategy = sample::select(&PERIODS)] per: Period,
) {
    let piece = piece.capped(cap);
    let limit = dollars(piece.times(count.into()).over(per), per);
    prop_assert_eq!(piece.count_within(limit), Some(count), "{} in {:?}", piece, limit);
    prop_assert_eq!(piece.times(Decimal::from(count) + Decimal::ONE).count_within(limit), Some(0));
}

#[rstest]
#[case::price_of_its_month("96", Month, 1)]
#[case::less_than_its_month("95.99", Month, 0)]
#[case::twelve_months("1152", Year, 1)]
#[case::price_of_its_hour("0.14286", Hour, 1)]
#[case::day_at_the_price_of_its_month("3.2", Day, 0)]
#[case::nothing("-1", Month, 0)]
fn a_droplet_fits_a_limit_on_whole_months_at_its_monthly_cap_alone(#[case] limit: &str, #[case] per: Period, #[case] want: u64) -> Outcome {
    let (droplet, limit) = (Cost::from(dollars("0.14286".parse()?, Hour)).capped(96.into()), dollars(limit.parse()?, per));
    assert_eq!(droplet.count_within(limit), Some(want), "{droplet} in {limit:?}");
    Ok(())
}

#[test]
fn a_total_has_one_cost_for_each_currency_and_none_for_what_is_free_beside_it() -> Outcome {
    let limit = Rate { currency: "EUR".parse()?, ..dollars(Decimal::TEN, Month) };
    let (euros, server, free) = (Cost::from(limit), Cost::from(dollars(8.into(), Month)), Cost::from(dollars(Decimal::ZERO, Hour)));
    assert_eq!(Cost::totals([server, euros, free, server]), [euros, server.times(2.into())]);
    assert_eq!([Cost::totals([free, euros]), Cost::totals([free, free]), Cost::totals([])], [vec![euros], vec![free], vec![]]);
    assert_eq!((free.count_within(limit), server.count_within(limit), free.count_within(dollars(Decimal::ONE, Month))), (None, None, Some(u64::MAX)), "nothing limits what is free");
    Ok(())
}

#[test]
fn a_declared_rate_is_written_as_somebody_declared_it() -> Outcome {
    let declared = json!({ "amount": 0.000_002_480_158_730_2, "currency": "USD", "per": "second" });
    assert_eq!(json!(serde_path_to_error::deserialize::<_, Rate>(declared.clone())?), declared);
    Ok(())
}
