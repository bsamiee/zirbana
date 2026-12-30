use core::num::NonZero;

use google_cloud_billing_v1::model::{GeoTaxonomy, Sku, geo_taxonomy::Type};
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts_tests::Outcome;
use zirbana_costs::prices::Measure::{self, Gibibyte, Gigabyte, Item};
use zirbana_costs::prices::{Charge, Estimate, Metered, Price, Product, Term, Tier, TierRate, Usage};
use zirbana_costs::rates::Period::{self, Day, Hour, Month, Second, Year};
use zirbana_costs::rates::{Currency, Rate, Unrated};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod lists;

// --- [FIXTURES] ------------------------------------------------------------------------

fn usage(amount: &str, measure: Measure, period: Period) -> Outcome<Charge> { Ok(Charge::Usage(Usage { amount: amount.parse()?, measure, period, .. })) }

fn tier(from: &str, amount: &str, unit: &str) -> Outcome<Tier> { Ok(Tier { from: from.parse()?, amount: amount.parse()?, currency: "USD".to_owned(), unit: unit.to_owned(), monthly_cap: None }) }

fn price(charge: Charge) -> Price { Price { product: "server".to_owned(), currency: Currency::USD, charge } }

const MONTH: NonZero<u32> = NonZero::<u32>::MIN;
const YEAR: NonZero<u32> = NonZero::new(12).unwrap();

const fn term(amount: Decimal, count: NonZero<u32>) -> Term { Term { id: String::new(), amount, count, period: Month, .. } }

fn sold(charge: &Charge) -> Product { Product { attributes: [].into(), regions: None, price: Ok(price(charge.clone())) } }

fn sku(unit: &str, tiers: &[(u32, Option<u64>)]) -> Outcome<Sku> {
    let money = |nanos: u64| json!({ "currencyCode": "USD", "units": (nanos / 1_000_000_000).to_string(), "nanos": nanos % 1_000_000_000 });
    let since = |time: &str, steps: &[(u32, Option<u64>)]| {
        let rates = steps.iter().map(|(start, nanos)| json!({ "startUsageAmount": start, "unitPrice": nanos.map(money) }));
        json!({ "effectiveTime": time, "pricingExpression": { "usageUnit": unit, "tieredRates": rates.collect::<Value>() } })
    };
    let pricing = [since("2026-11-01T00:00:00Z", &[(0, Some(9_000_000_000))]), since("2026-12-01T00:00:00Z", tiers)];
    Ok(serde_path_to_error::deserialize(json!({ "pricingInfo": pricing }))?)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [READING]

#[rstest]
#[case::aws_server("Hrs", Some((Item, Hour)))]
#[case::aws_disk("GB-Mo", Some((Gibibyte, Month)))]
#[case::aws_cache("GB-Hours", Some((Gibibyte, Hour)))]
#[case::aws_provisioned_iops("IOPS-Mo", Some((Item, Month)))]
#[case::aws_provisioned_throughput("GiBps-mo", Some((Item, Month)))]
#[case::aws_provisioned_throughput_of_a_filesystem("MiBps-Mo", Some((Item, Month)))]
#[case::aws_capacity_unit("ACU-Hr", None)]
#[case::azure_server("1 Hour", Some((Item, Hour)))]
#[case::azure_disk_of_one_tier("1/Month", Some((Item, Month)))]
#[case::azure_disk_by_its_size("1 GiB/Hour", Some((Gibibyte, Hour)))]
#[case::digitalocean_server("ITEM_PER_SECOND", Some((Item, Second)))]
#[case::digitalocean_backup("PERCENTAGE_PER_ITEM", None)]
#[case::google_disk("GiBy.mo", Some((Gibibyte, Month)))]
#[case::google_storage("GBy.d", Some((Gigabyte, Day)))]
#[case::google_mebibytes("MiBy.h", None)]
#[case::google_request("count", None)]
fn the_unit_of_a_price_list_says_what_is_measured_and_over_which_time(#[case] unit: &str, #[case] want: Option<(Measure, Period)>) -> Outcome {
    let listed = Price::listed("server".to_owned(), Gibibyte, [tier("0", "0.5", unit)?]);
    assert_eq!(listed.ok().map(|price| price.charge), want.map(|(measure, period)| usage("0.5", measure, period)).transpose()?, "{unit}");
    Ok(())
}

#[rstest]
#[case::free(&[("0", "0")], Some("0"))]
#[case::allowance_as_a_free_tier(&[("0", "0"), ("30", "0.02")], Some("0.02"))]
#[case::allowance_before_the_first_tier(&[("20", "0.04"), ("100", "0.04")], Some("0.04"))]
#[case::listed_in_another_order(&[("30", "0.02"), ("0", "0")], Some("0.02"))]
#[case::graduated(&[("20", "10"), ("100", "5")], None)]
#[case::discount_between_equal_rates(&[("0", "0.04"), ("100", "0.02"), ("200", "0.04")], None)]
#[case::free_past_a_paid_amount(&[("0", "0.04"), ("100", "0")], None)]
#[case::two_rates_from_one_amount(&[("0", "0"), ("0", "0.02")], None)]
#[case::no_rate(&[], None)]
fn a_product_has_a_price_only_if_everybody_pays_one_rate_past_the_free_allowance(#[case] tiers: &[(&str, &str)], #[case] want: Option<&str>) -> Outcome {
    let tiers = tiers.iter().map(|(from, amount)| tier(from, amount, "h")).collect::<Outcome<Vec<_>>>()?;
    let listed = Price::listed("server".to_owned(), Gigabyte, tiers);
    assert_eq!(listed.ok().map(|price| price.charge), want.map(|amount| usage(amount, Item, Hour)).transpose()?);
    Ok(())
}

#[rstest]
#[case::aws("GB", &[("0", "0.07")], Some("0.07"), &[])]
#[case::azure_in_tiers("1 GB", &[("0", "0.01"), ("1000000", "0.006"), ("5000000", "0.004")], Some("0.01"), &[("1000000", "0.006"), ("5000000", "0.004")])]
#[case::google_after_an_allowance("GiBy", &[("0", "0"), ("200", "0.085"), ("10240", "0.065")], Some("0.085"), &[("10240", "0.065")])]
#[case::free("GiBy", &[("0", "0")], Some("0"), &[])]
#[case::requests("10K", &[("0", "0.005")], None, &[])]
fn what_is_moved_costs_its_rate_whenever_that_happens(#[case] unit: &str, #[case] tiers: &[(&str, &str)], #[case] amount: Option<&str>, #[case] further: &[(&str, &str)]) -> Outcome {
    let listed = Price::listed("traffic".to_owned(), Gibibyte, tiers.iter().map(|(from, amount)| tier(from, amount, unit)).collect::<Outcome<Vec<_>>>()?);
    let tiers = further.iter().map(|(from, amount)| Ok(TierRate { from: from.parse()?, amount: amount.parse()? })).collect::<Outcome<Vec<_>>>()?;
    let want = amount.map(str::parse).transpose()?.map(|amount| Charge::Metered(Metered { amount, measure: Gibibyte, tiers }));
    assert_eq!(listed.ok().map(|price| price.charge), want, "{unit}");
    Ok(())
}

// --- [RATES]

#[rstest]
#[case::usage_below_its_monthly_cap(Charge::Usage(Usage { amount: Decimal::new(893, 5), period: Hour, monthly_cap: Some(Decimal::new(6, 0)), .. }), Ok(Decimal::new(893, 5)))]
#[case::usage_by_size(Charge::Usage(Usage { amount: Decimal::ONE, measure: Gibibyte, period: Hour, .. }), Err(Unrated::Unsized))]
#[case::term_of_a_year(Charge::Prepaid { terms: vec![term(Decimal::new(876, 1), YEAR)] }, Ok(Decimal::new(1, 2)))]
#[case::terms_to_choose_from(Charge::Prepaid { terms: vec![term(Decimal::TEN, MONTH), term(Decimal::new(876, 1), YEAR)] }, Err(Unrated::Terms(2)))]
fn a_price_answers_per_hour_or_says_why_it_cannot(#[case] charge: Charge, #[case] want: Result<Decimal, Unrated>) {
    assert_eq!(price(charge).rate().map(Rate::hourly), want);
}

#[test]
fn a_whole_month_costs_the_cap_of_every_piece() -> Outcome {
    let server = price(Charge::Usage(Usage { amount: "0.14286".parse()?, period: Hour, monthly_cap: Some(96.into()), .. }));
    assert_eq!([server.rate()?, server.times(2.into()).rate()?].map(|rate| rate.over(Month)), [Decimal::from(96), Decimal::from(192)]);
    Ok(())
}

#[test]
fn a_size_is_billed_by_whole_gibibytes_up_to_the_cap_of_as_many() -> Outcome {
    let disk = Usage { amount: Decimal::new(1, 1), measure: Gibibyte, period: Month, monthly_cap: Some(Decimal::ONE) };
    let bytes = NonZero::new((1 << 30) + 1).ok_or("a size")?;
    let want = Usage { amount: Decimal::new(2, 1), measure: Item, monthly_cap: Some(Decimal::TWO), ..disk };
    assert_eq!(price(Charge::Usage(disk)).of_bytes(bytes).charge, Charge::Usage(want));
    Ok(())
}

#[test]
fn three_disks_cost_three_times_one_before_and_after_they_have_a_size() -> Outcome {
    let (disk, bytes) = (price(usage("0.1", Gibibyte, Month)?), NonZero::new(10 << 30).ok_or("a size")?);
    assert_eq!(disk.clone().times(3.into()).charge, usage("0.3", Gibibyte, Month)?);
    assert_eq!([disk.clone().times(3.into()).of_bytes(bytes).charge, disk.of_bytes(bytes).times(3.into()).charge], [usage("3", Item, Month)?, usage("3", Item, Month)?]);
    Ok(())
}

#[test]
fn an_amount_for_a_term_pays_for_as_many_terms_as_it_has_years() -> Outcome {
    let term = Term { id: String::new(), amount: 35.into(), count: NonZero::new(3).ok_or("a term")?, period: Year, .. };
    let yearly = Rate::new(35.into(), Currency::USD, Year)?;
    assert_eq!(price(Charge::Prepaid { terms: vec![term] }).rate()?.count_within(yearly), Some(3));
    Ok(())
}

#[test]
fn an_estimate_adds_up_its_parts_and_is_unknown_without_one_of_them() -> Outcome {
    let (server, disk) = (sold(&usage("0.01", Item, Hour)?), sold(&usage("7.3", Item, Month)?));
    let [server, disk, ambiguous, unlisted] = [vec![&server], vec![&disk], vec![&server, &disk], Vec::new()].map(|products| Estimate::of("server", products));
    let rate = |parts: [&Estimate; 2]| parts.into_iter().cloned().sum::<Estimate>().rate().map(Rate::hourly).ok();
    assert_eq!(rate([&server, &disk]), Some(Decimal::new(2, 2)));
    assert_eq!([rate([&server, &ambiguous]), rate([&server, &unlisted])], [None, None], "{ambiguous} and {unlisted}");
    Ok(())
}

#[test]
fn an_estimate_leaves_its_total_open_and_names_apart_what_follows_from_use() -> Outcome {
    let traffic = Charge::Metered(Metered { amount: Decimal::new(1, 2), measure: Gibibyte, .. });
    let [throughput, storage, traffic] = [usage("7.3", Item, Month)?, usage("0.3", Gibibyte, Month)?, traffic].map(|charge| Estimate::from(price(charge)));
    let sum = |parts: &[&Estimate]| parts.iter().copied().cloned().sum::<Estimate>();
    let split = |estimate: &Estimate| (estimate.fixed().map(|rate| rate.map(Rate::hourly)), estimate.metered().count());
    let whole = sum(&[&throughput, &storage, &traffic]);
    assert_eq!([whole.rate(), sum(&[&throughput, &traffic]).rate()], [Err(Unrated::Unsized), Err(Unrated::Metered)], "a limit on cost must not take the fixed part for the whole");
    assert_eq!(split(&whole), (Ok(Some(Decimal::new(1, 2))), 2), "{whole}");
    assert_eq!([split(&storage), split(&Estimate::free("a mount target"))], [(Ok(None), 1), (Ok(Some(Decimal::ZERO)), 0)], "nothing fixed is not the same as free");
    let sized = whole.of_bytes(NonZero::new(10 << 30).ok_or("a size")?);
    assert_eq!(split(&sized), (Ok(Some(Decimal::new(14_109_589, 9))), 1), "a size says nothing on traffic: {sized}");
    Ok(())
}

// --- [GOOGLE]

#[rstest]
#[case::latest_rate(&[(0, Some(1_750_000_000))], Some("1.75"))]
#[case::tier_without_an_amount(&[(0, None), (30, Some(20_000_000))], None)]
fn a_google_meter_costs_its_latest_rate(#[case] tiers: &[(u32, Option<u64>)], #[case] want: Option<&str>) -> Outcome {
    let product = Product::from(&sku("GiBy.mo", tiers)?);
    assert_eq!(product.price.ok().map(|price| price.charge), want.map(|amount| usage(amount, Gibibyte, Month)).transpose()?);
    Ok(())
}

#[rstest]
#[case::several_regions(&["europe-west1"], Type::MultiRegional, &["europe-west12"], &["europe-west1", "europe-west12"])]
#[case::every_region(&[], Type::Global, &[], &["europe-west1", "europe-west12", "us-east1"])]
#[case::global_service(&["global"], Type::Unspecified, &[], &["europe-west1", "europe-west12", "us-east1"])]
#[case::no_region_stated(&[], Type::Unspecified, &[], &[])]
fn a_google_meter_prices_only_the_regions_it_is_sold_in(#[case] regions: &[&str], #[case] kind: Type, #[case] places: &[&str], #[case] want: &[&str]) {
    let geography = GeoTaxonomy::new().set_type(kind).set_regions(places.iter().copied());
    let product = Product::from(&Sku::new().set_service_regions(regions.iter().copied()).set_geo_taxonomy(geography));
    assert_eq!(["europe-west1", "europe-west12", "us-east1"].into_iter().filter(|region| product.is_sold_in(region)).collect::<Vec<_>>(), want, "{product:?}");
}
