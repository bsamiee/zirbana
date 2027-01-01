use core::num::NonZero;

use google_cloud_billing_v1::model::{GeoTaxonomy, Sku, geo_taxonomy::Type};
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts_tests::Outcome;
use zirbana_costs::prices::Measure::{self, Gibibyte, Gigabyte};
use zirbana_costs::prices::Quantity::{Bytes, Metered, Pieces};
use zirbana_costs::prices::{Charge, CostError, Price, Product, Quantity, Term, Tier, UnitPrice};
use zirbana_costs::rates::Period::{self, Day, Hour, Month, Second, Year};
use zirbana_costs::rates::{Cost, Currency};
use zirbana_costs::{Gap, Incomplete, Partial};

use super::rates::dollars;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod lists;

// --- [VALUES] --------------------------------------------------------------------------

const GIBIBYTE: Decimal = Decimal::from_parts(1 << 30, 0, 0, false, 0);

// --- [FIXTURES] ------------------------------------------------------------------------

fn tiers(listed: &[(&str, &str)]) -> Outcome<Vec<Tier>> { listed.iter().map(|(from, amount)| Ok(Tier { from: from.parse()?, amount: amount.parse()?, .. })).collect() }

fn sold(name: &str, unit: &str, listed: &[(&str, &str)]) -> Outcome<Product> {
    let unit_price = UnitPrice::listed(Gibibyte, tiers(listed)?.into_iter().map(|tier| (tier, "USD", unit)));
    Ok(Product { name: name.to_owned(), unit_price, .. })
}

fn term(currency: Currency, amount: u32, years: u32) -> Outcome<Term> { Ok(Term { id: format!("{years}y"), currency, amount: amount.into(), count: years.try_into()?, period: Year, .. }) }
fn euro() -> Currency { "EUR".parse().unwrap_or(Currency::USD) }
fn prepaid(terms: Vec<Term>) -> Partial<Price> { Price { product: "plan".to_owned(), charge: Charge::Prepaid { terms } }.into() }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [UNITS]

#[rstest]
#[case::aws_server("Hrs", &[("0", "0.5")], (None, Some(Hour)), &[("0", "0.5")])]
#[case::aws_disk("GB-Mo", &[("0", "0.5")], (Some(Gibibyte), Some(Month)), &[("0", "0.5")])]
#[case::aws_iops("IOPS-Mo", &[("0", "0.5")], (None, Some(Month)), &[("0", "0.5")])]
#[case::aws_throughput("GiBps-mo", &[("0", "0.5")], (None, Some(Month)), &[("0", "0.5")])]
#[case::azure_disk_of_one_tier("1/Month", &[("0", "0.5")], (None, Some(Month)), &[("0", "0.5")])]
#[case::azure_disk_by_its_size("1 GiB/Hour", &[("0", "0.5")], (Some(Gibibyte), Some(Hour)), &[("0", "0.5")])]
#[case::digitalocean_server("ITEM_PER_SECOND", &[("0", "0.5")], (None, Some(Second)), &[("0", "0.5")])]
#[case::google_storage("GBy.d", &[("0", "0.5")], (Some(Gigabyte), Some(Day)), &[("0", "0.5")])]
#[case::traffic_in_tiers("1 GB", &[("0", "0.01"), ("1000000", "0.006")], (Some(Gibibyte), None), &[("0", "0.01"), ("1000000", "0.006")])]
#[case::unit_of_another_size("MiBy.h", &[("0", "0.5")])]
#[case::pack_of_requests("10K", &[("0", "0.5")])]
#[case::free("h", &[("0", "0")], (None, Some(Hour)), &[("0", "0")])]
#[case::allowance_as_a_free_tier("h", &[("0", "0"), ("30", "0.02")], (None, Some(Hour)), &[("30", "0.02")])]
#[case::tiers_in_another_order("h", &[("30", "0.02"), ("0", "0")], (None, Some(Hour)), &[("30", "0.02")])]
#[case::tiers_of_one_amount("h", &[("20", "0.04"), ("100", "0.04")], (None, Some(Hour)), &[("20", "0.04")])]
#[case::two_amounts_from_one_unit("h", &[("0", "0"), ("0", "0.02")])]
#[case::no_amount("h", &[])]
fn a_price_list_states_amounts_for_a_unit_past_its_free_allowance(
    #[case] unit: &str,
    #[case] listed: &[(&str, &str)],
    #[case(opt)] terms: Option<(Option<Measure>, Option<Period>)>,
    #[case(default(&[]))] charged: &[(&str, &str)],
) -> Outcome {
    let tiers = tiers(charged)?;
    let want = terms.map(|(measure, per)| UnitPrice { currency: Currency::USD, measure, per, tiers });
    assert_eq!(sold("server", unit, listed)?.unit_price, want, "{unit}");
    Ok(())
}

#[test]
fn a_price_in_two_currencies_or_units_is_none() -> Outcome {
    let rows = |currency, unit| Outcome::Ok(tiers(&[("0", "1"), ("10", "2")])?.into_iter().zip([("USD", "h"), (currency, unit)]).map(|(tier, (currency, unit))| (tier, currency, unit)));
    let listed = [rows("USD", "h")?, rows("EUR", "h")?, rows("USD", "mo")?].map(|rows| UnitPrice::listed(Gibibyte, rows).is_some());
    assert_eq!(listed, [true, false, false]);
    Ok(())
}

// --- [ORDERS]

#[rstest]
#[case::pieces("Hrs", &[("0", "0.1")], Pieces(3.into()), "219")]
#[case::size_by_whole_gibibytes("GB-Mo", &[("0", "0.1")], Quantity::capacity(const { NonZero::new((10 << 30) + 1).unwrap() }), "1.1")]
#[case::memory_by_its_bytes("GB-Mo", &[("0", "0.1")], Bytes(GIBIBYTE * Decimal::new(15, 1)), "0.15")]
#[case::part_of_a_piece("Hrs", &[("0", "0.1")], Pieces(Decimal::new(25, 2)), "18.25")]
#[case::size_that_follows_from_use("GB-Mo", &[("0", "0.1")], Metered)]
#[case::traffic("GB", &[("0", "0.1")], Bytes(GIBIBYTE))]
#[case::size_priced_by_the_piece("Hrs", &[("0", "0.1")], Bytes(GIBIBYTE))]
#[case::rate_that_falls_with_the_use_of_the_whole_account("GB-Mo", &[("0", "0.1"), ("100", "0.05")], Bytes(GIBIBYTE))]
fn an_order_costs_its_quantity_or_what_it_uses(#[case] unit: &str, #[case] listed: &[(&str, &str)], #[case] quantity: Quantity, #[case(opt)] monthly: Option<&str>) -> Outcome {
    let price = sold("order", unit, listed)?.price(quantity);
    let want = monthly.map(str::parse::<Decimal>).transpose()?.ok_or(CostError::Metered);
    assert_eq!(price.cost().map(|cost| cost.over(Month).round_dp(9)), want, "{price}");
    Ok(())
}

#[test]
fn every_piece_has_the_monthly_cap_of_one() -> Outcome {
    let listed = Tier { from: Decimal::ZERO, amount: "0.0000024801587302".parse()?, monthly_cap: Some(6.into()), .. };
    let droplet = Product { name: "s-1vcpu-1gb".to_owned(), unit_price: UnitPrice::listed(Gigabyte, [(listed, "USD", "ITEM_PER_SECOND")]), .. };
    assert_eq!(droplet.price(Pieces(3.into())).cost()?, Cost::from(dollars("0.0000024801587302".parse()?, Second)).capped(6.into()).times(3.into()));
    Ok(())
}

// --- [ESTIMATES]

#[rstest]
#[case::what_is_due(&["disk", "server"], Ok("21.9"), vec!["21.9"])]
#[case::something_by_use(&["server", "traffic"], Err(CostError::Metered), vec!["14.6"])]
#[case::nothing_but_use(&["traffic"], Err(CostError::Metered), vec![])]
#[case::something_free(&["address"], Ok("0"), vec!["0"])]
#[case::another_currency(&["server", "support"], Err(CostError::Currencies(euro(), Currency::USD)), vec!["10", "14.6"])]
#[case::a_term_to_choose(&["server", "plan"], Err(CostError::Terms(2)))]
#[case::a_part_without_a_price(&["server", "license"], Err(CostError::Unknown(Incomplete([Gap::Omitted("license".to_owned())].into()))))]
fn an_estimate_costs_what_all_its_parts_do(#[case] parts: &[&str], #[case] total: Result<&str, CostError>, #[case(opt)] fixed: Option<Vec<&str>>) -> Outcome {
    let part = |part: &&str| -> Outcome<Partial<Price>> {
        Ok(match *part {
            "server" => sold("server", "Hrs", &[("0", "0.02")])?.price(Quantity::ONE),
            "disk" => sold("disk", "GB-Mo", &[("0", "0.073")])?.price(Bytes(GIBIBYTE * Decimal::ONE_HUNDRED)),
            "traffic" => sold("traffic", "GB", &[("0", "0.01")])?.price(Metered),
            "address" => Price::free("an address").into(),
            "support" => prepaid(vec![term(euro(), 120, 1)?]),
            "plan" => prepaid(vec![term(Currency::USD, 120, 1)?, term(Currency::USD, 200, 2)?]),
            license => Gap::Omitted(license.to_owned()).into(),
        })
    };
    let estimate = parts.iter().map(part).collect::<Outcome<Vec<_>>>()?.into_iter().collect::<Partial<Price>>();
    let monthly = |cost: Cost| cost.over(Month).round_dp(9).normalize().to_string();
    assert_eq!(estimate.cost().map(monthly), total.map(ToOwned::to_owned), "{estimate}");
    let due = estimate.fixed().ok().map(|costs| costs.into_iter().map(monthly).collect::<Vec<_>>());
    assert_eq!(due, fixed.map(|amounts| amounts.into_iter().map(str::to_owned).collect()), "{estimate}");
    Ok(())
}

#[test]
fn an_estimate_names_one_product_or_why_it_is_none() -> Outcome {
    let (server, unreadable) = (sold("server", "Hrs", &[("0", "0.02")])?, sold("server", "10K", &[("0", "0.02")])?);
    let found = |products: &[&Product]| {
        let estimate = Partial::of("server", products.iter().copied(), Quantity::ONE);
        (estimate.items.len(), estimate.gaps.len(), estimate.is_read())
    };
    assert_eq!([found(&[&server]), found(&[]), found(&[&server, &server]), found(&[&unreadable])], [(1, 0, true), (0, 1, true), (2, 1, true), (0, 1, true)]);
    Ok(())
}

#[test]
fn a_saved_estimate_equals_the_one_that_was_reviewed() -> Outcome {
    let third = Price { product: "share".to_owned(), charge: Charge::Usage { cost: Cost::from(dollars(Decimal::ONE / Decimal::from(3), Month)).capped(Decimal::new(3, 1)) } };
    let traffic = sold("traffic", "GB", &[("0", "0"), ("200", "0.085"), ("10240", "0.065")])?.price(Metered);
    let plan = prepaid(vec![Term { first_amount: Some(Decimal::new(876, 1)), ..term(Currency::USD, 120, 1)? }]);
    let written = [third.into(), traffic, plan].into_iter().collect::<Partial<Price>>().omit(["taxes".to_owned()]);
    assert_eq!(serde_path_to_error::deserialize::<_, Partial<Price>>(json!(written))?, written);
    Ok(())
}

// --- [GOOGLE]

#[test]
fn a_google_meter_costs_its_latest_amount() -> Outcome {
    let since = |time: &str, units: u32, nanos: u32| {
        let rates = json!([{ "startUsageAmount": 0, "unitPrice": { "currencyCode": "USD", "units": units.to_string(), "nanos": nanos } }]);
        json!({ "effectiveTime": time, "pricingExpression": { "usageUnit": "GiBy.mo", "tieredRates": rates } })
    };
    let pricing = [since("2026-11-01T00:00:00Z", 9, 0), since("2026-12-01T00:00:00Z", 1, 750_000_000)].into_iter().collect::<Value>();
    let meter = Product::from(&serde_path_to_error::deserialize::<_, Sku>(json!({ "pricingInfo": pricing }))?);
    assert_eq!(meter.unit_price, Some(UnitPrice { currency: Currency::USD, measure: Some(Gibibyte), per: Some(Month), tiers: tiers(&[("0", "1.75")])? }));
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
