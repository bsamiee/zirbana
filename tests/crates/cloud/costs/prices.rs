use core::num::NonZero;

use google_cloud_billing_v1::model::{GeoTaxonomy, Sku, geo_taxonomy::Type};
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts_tests::Outcome;
use zirbana_costs::prices::Measure::{Gibibyte, Gigabyte};
use zirbana_costs::prices::Quantity::{Bytes, Metered, Pieces};
use zirbana_costs::prices::{Charge, CostError, Price, Product, Quantity, Term, Tier, UnitPrice};
use zirbana_costs::rates::Period::{Month, Year};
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

// --- [ORDERS]

#[rstest]
#[case::for_a_unit_of_another_size(&[(0, "USD", "MiBy.h")])]
#[case::twice_from_one_unit(&[(0, "USD", "h"), (0, "USD", "h")])]
#[case::in_two_currencies(&[(0, "USD", "h"), (10, "EUR", "h")])]
#[case::for_two_periods(&[(0, "USD", "h"), (10, "USD", "mo")])]
#[case::that_nobody_states(&[])]
fn amounts_that_are_no_rate_of_one_unit_have_no_price(#[case] rows: &[(u32, &str, &str)]) {
    let listed = rows.iter().zip(0_u32..).map(|(&(from, currency, unit), amount)| (Tier { from: from.into(), amount: amount.into(), .. }, currency, unit));
    assert_eq!(UnitPrice::listed(Gibibyte, listed), None);
}

#[rstest]
#[case::pieces("Hrs", &[("0", "0.1")], Pieces(3.into()), "219")]
#[case::pieces_past_a_free_allowance("Hrs", &[("30", "0.1"), ("0", "0")], Pieces(3.into()), "219")]
#[case::part_of_a_piece("Hrs", &[("0", "0.1")], Pieces(Decimal::new(25, 2)), "18.25")]
#[case::pieces_for_nothing("Hrs", &[("0", "0")], Pieces(3.into()), "0")]
#[case::pieces_at_one_amount_in_every_tier("Hrs", &[("20", "0.04"), ("100", "0.04")], Pieces(3.into()), "87.6")]
#[case::size_by_the_day("GBy.d", &[("0", "0.1")], Bytes(1_000_000_000.into()), "3.041666667")]
#[case::size_by_whole_gibibytes("GB-Mo", &[("0", "0.1")], Quantity::capacity(const { NonZero::new((10 << 30) + 1).unwrap() }), "1.1")]
#[case::memory_by_its_bytes("GB-Mo", &[("0", "0.1")], Bytes(GIBIBYTE * Decimal::new(15, 1)), "0.15")]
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
    assert_eq!(droplet.price(Pieces(3.into())).cost()?.over(Month), Decimal::from(18));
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
