use core::num::NonZero;

use google_cloud_billing_v1::model::{GeoTaxonomy, Sku, geo_taxonomy::Type};
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts_tests::Outcome;
use zirbana_costs::prices::Measure::{self, Gibibyte, Gigabyte};
use zirbana_costs::prices::{Charge, Estimate, Price, Product, Term, Tier, TierRate};
use zirbana_costs::rates::Period::{self, Day, Hour, Month, Second, Year};
use zirbana_costs::rates::{Currency, Rate, Unrated};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod lists;

// --- [FIXTURES] ------------------------------------------------------------------------

fn usage(amount: &str, measure: Option<Measure>, period: Period) -> Outcome<Charge> { Ok(Charge::Usage { rate: Rate::new(amount.parse()?, Currency::USD, period)?, measure }) }

fn tier(from: &str, amount: &str, unit: &str) -> Outcome<Tier> { Ok(Tier { from: from.parse()?, amount: amount.parse()?, currency: "USD".to_owned(), unit: unit.to_owned(), monthly_cap: None }) }

fn price(charge: Charge) -> Price { Price { product: "server".to_owned(), charge } }

const MONTH: NonZero<u32> = NonZero::<u32>::MIN;
const YEAR: NonZero<u32> = NonZero::new(12).unwrap();

const fn term(amount: Decimal, count: NonZero<u32>) -> Term { Term { id: String::new(), amount, count, period: Month, .. } }

const fn prepaid(terms: Vec<Term>) -> Charge { Charge::Prepaid { currency: Currency::USD, terms } }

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
#[case::aws_server("Hrs", Some((None, Hour)))]
#[case::aws_disk("GB-Mo", Some((Some(Gibibyte), Month)))]
#[case::aws_cache("GB-Hours", Some((Some(Gibibyte), Hour)))]
#[case::aws_provisioned_iops("IOPS-Mo", Some((None, Month)))]
#[case::aws_provisioned_throughput("GiBps-mo", Some((None, Month)))]
#[case::aws_provisioned_throughput_of_a_filesystem("MiBps-Mo", Some((None, Month)))]
#[case::aws_capacity_unit("ACU-Hr", None)]
#[case::azure_server("1 Hour", Some((None, Hour)))]
#[case::azure_disk_of_one_tier("1/Month", Some((None, Month)))]
#[case::azure_disk_by_its_size("1 GiB/Hour", Some((Some(Gibibyte), Hour)))]
#[case::digitalocean_server("ITEM_PER_SECOND", Some((None, Second)))]
#[case::digitalocean_backup("PERCENTAGE_PER_ITEM", None)]
#[case::google_disk("GiBy.mo", Some((Some(Gibibyte), Month)))]
#[case::google_storage("GBy.d", Some((Some(Gigabyte), Day)))]
#[case::google_mebibytes("MiBy.h", None)]
#[case::google_request("count", None)]
fn the_unit_of_a_price_list_says_what_is_measured_and_over_which_time(#[case] unit: &str, #[case] want: Option<(Option<Measure>, Period)>) -> Outcome {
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
    assert_eq!(listed.ok().map(|price| price.charge), want.map(|amount| usage(amount, None, Hour)).transpose()?);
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
    let want = amount.map(str::parse).transpose()?.map(|amount| Charge::Metered { currency: Currency::USD, amount, measure: Gibibyte, tiers });
    assert_eq!(listed.ok().map(|price| price.charge), want, "{unit}");
    Ok(())
}

// --- [RATES]

#[rstest]
#[case::usage_by_the_piece(usage("0.00893", None, Hour), Ok(Decimal::new(893, 5)))]
#[case::usage_by_size(usage("1", Some(Gibibyte), Hour), Err(Unrated::Metered))]
#[case::term_of_a_year(Ok(prepaid(vec![term(Decimal::new(876, 1), YEAR)])), Ok(Decimal::new(1, 2)))]
#[case::terms_to_choose_from(Ok(prepaid(vec![term(Decimal::TEN, MONTH), term(Decimal::new(876, 1), YEAR)])), Err(Unrated::Terms(2)))]
fn a_price_answers_per_hour_or_says_why_it_cannot(#[case] charge: Outcome<Charge>, #[case] want: Result<Decimal, Unrated>) -> Outcome {
    assert_eq!(price(charge?).rate().map(Rate::hourly), want);
    Ok(())
}

#[rstest]
#[case::by_the_piece(usage("7.3", None, Month), Some(("0.01", "hour")))]
#[case::by_size(usage("0.10", Some(Gibibyte), Month), Some(("0.1", "GiB per month")))]
#[case::up_to_a_cap(
    Rate::new(Decimal::new(14_286, 5), Currency::USD, Hour).and_then(|rate| rate.capped(96.into())).map(Charge::from).map_err(Into::into),
    Some(("0.14286", "hour with a cap of 96 USD a month each"))
)]
#[case::by_one_term(Ok(prepaid(vec![term(Decimal::new(876, 1), YEAR)])), Some(("87.6", "12 months")))]
#[case::by_a_term_nobody_chose(Ok(prepaid(vec![term(Decimal::TEN, MONTH), term(Decimal::new(876, 1), YEAR)])), None)]
#[case::by_what_is_sent(Ok(Charge::Metered { currency: Currency::USD, amount: Decimal::new(85, 3), measure: Gibibyte, tiers: vec![TierRate { from: 10_240.into(), amount: Decimal::new(65, 3) }] }),
    Some(("0.085", "GiB, 0.065 USD above 10240")))]
fn a_price_names_its_amount_and_what_that_pays_for(#[case] charge: Outcome<Charge>, #[case] want: Option<(&str, &str)>) -> Outcome {
    let paid = price(charge?).unit_price().map(|(amount, unit)| (amount.to_string(), unit));
    assert_eq!(paid, want.map(|(amount, unit)| (amount.to_owned(), unit.to_owned())));
    Ok(())
}

#[test]
fn a_whole_month_costs_the_cap_of_every_piece() -> Outcome {
    let server = price(Rate::new("0.14286".parse()?, Currency::USD, Hour)?.capped(96.into())?.into());
    assert_eq!([server.rate()?, server.times(2.into()).rate()?].map(|rate| rate.over(Month)), [Decimal::from(96), Decimal::from(192)]);
    Ok(())
}

#[test]
fn a_size_is_billed_by_whole_gibibytes_up_to_the_cap_of_as_many() -> Outcome {
    let rate = |hourly: &str, cap: Decimal| Outcome::Ok(Rate::new(hourly.parse()?, Currency::USD, Hour)?.capped(cap)?);
    let bytes = NonZero::new((1 << 30) + 1).ok_or("a size")?;
    let disk = price(Charge::Usage { rate: rate("0.1", Decimal::ONE)?, measure: Some(Gibibyte) });
    assert_eq!(disk.of_bytes(bytes).charge, rate("0.2", Decimal::TWO)?.into());
    Ok(())
}

#[test]
fn three_disks_cost_three_times_one_before_and_after_they_have_a_size() -> Outcome {
    let (disk, bytes) = (price(usage("0.1", Some(Gibibyte), Month)?), NonZero::new(10 << 30).ok_or("a size")?);
    assert_eq!(disk.clone().times(3.into()).charge, usage("0.3", Some(Gibibyte), Month)?);
    assert_eq!([disk.clone().times(3.into()).of_bytes(bytes).charge, disk.of_bytes(bytes).times(3.into()).charge], [usage("3", None, Month)?, usage("3", None, Month)?]);
    Ok(())
}

#[test]
fn an_amount_for_a_term_pays_for_as_many_terms_as_it_has_years() -> Outcome {
    let term = Term { id: String::new(), amount: 35.into(), count: NonZero::new(3).ok_or("a term")?, period: Year, .. };
    let yearly = Rate::new(35.into(), Currency::USD, Year)?;
    assert_eq!(price(prepaid(vec![term])).rate()?.count_within(yearly), Some(3));
    Ok(())
}

#[test]
fn an_estimate_adds_up_its_parts_and_is_unknown_without_one_of_them() -> Outcome {
    let (server, disk) = (sold(&usage("0.01", None, Hour)?), sold(&usage("7.3", None, Month)?));
    let [server, disk, ambiguous, unlisted] = [vec![&server], vec![&disk], vec![&server, &disk], Vec::new()].map(|products| Estimate::of("server", products));
    let rate = |parts: [&Estimate; 2]| parts.into_iter().cloned().sum::<Estimate>().rate().map(Rate::hourly).ok();
    assert_eq!(rate([&server, &disk]), Some(Decimal::new(2, 2)));
    assert_eq!([rate([&server, &ambiguous]), rate([&server, &unlisted])], [None, None], "{ambiguous} and {unlisted}");
    let disk_alone = [Estimate::default(), disk].into_iter().sum::<Estimate>();
    assert_eq!((disk_alone.fixed(), disk_alone.gaps.len()), (None, 1), "a server nobody prices does not cost what its disk does: {disk_alone}");
    Ok(())
}

#[test]
fn an_estimate_is_read_back_as_it_was_written() -> Outcome {
    let server = Rate::new("0.14286".parse()?, Currency::USD, Hour)?.capped(96.into())?.into();
    let traffic = Charge::Metered { currency: Currency::USD, amount: Decimal::new(85, 3), measure: Gibibyte, tiers: vec![TierRate { from: 10_240.into(), amount: Decimal::new(65, 3) }] };
    let plan = prepaid(vec![Term { first_amount: Some(Decimal::ONE), ..term(Decimal::new(876, 1), YEAR) }]);
    let written = [server, usage("0.1", Some(Gigabyte), Month)?, traffic, plan].map(|charge| Estimate::from(price(charge))).into_iter().sum::<Estimate>().omit(["taxes".to_owned()]);
    assert_eq!(serde_path_to_error::deserialize::<_, Estimate>(json!(written))?, written);
    Ok(())
}

#[test]
fn an_estimate_leaves_its_total_open_and_names_apart_what_follows_from_use() -> Outcome {
    let traffic = Charge::Metered { currency: Currency::USD, amount: Decimal::new(1, 2), measure: Gibibyte, .. };
    let [throughput, storage, traffic] = [usage("7.3", None, Month)?, usage("0.3", Some(Gibibyte), Month)?, traffic].map(|charge| Estimate::from(price(charge)));
    let sum = |parts: &[&Estimate]| parts.iter().copied().cloned().sum::<Estimate>();
    let split = |estimate: &Estimate| (estimate.fixed().map(Rate::hourly), estimate.metered().count());
    let whole = sum(&[&throughput, &storage, &traffic]);
    assert_eq!([whole.rate(), sum(&[&throughput, &traffic]).rate()], [Err(Unrated::Metered), Err(Unrated::Metered)], "a limit on cost must not take the fixed part for the whole");
    assert_eq!(split(&whole), (Some(Decimal::new(1, 2)), 2), "{whole}");
    assert_eq!([split(&storage), split(&Estimate::free("a mount target"))], [(None, 1), (Some(Decimal::ZERO), 0)], "nothing fixed is not the same as free");
    let sized = whole.of_bytes(NonZero::new(10 << 30).ok_or("a size")?);
    assert_eq!(split(&sized), (Some(Decimal::new(14_109_589, 9)), 1), "a size says nothing on traffic: {sized}");
    Ok(())
}

// --- [GOOGLE]

#[rstest]
#[case::latest_rate(&[(0, Some(1_750_000_000))], Some("1.75"))]
#[case::tier_without_an_amount(&[(0, None), (30, Some(20_000_000))], None)]
fn a_google_meter_costs_its_latest_rate(#[case] tiers: &[(u32, Option<u64>)], #[case] want: Option<&str>) -> Outcome {
    let product = Product::from(&sku("GiBy.mo", tiers)?);
    assert_eq!(product.price.ok().map(|price| price.charge), want.map(|amount| usage(amount, Some(Gibibyte), Month)).transpose()?);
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
