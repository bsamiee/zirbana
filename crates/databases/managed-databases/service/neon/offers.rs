use core::{convert::identity, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, sync::Arc};

use futures::future::join4;
use itertools::chain;
use reqwest::Method;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use zirbana_accounts::neon::{Account, PROVIDER, Plan};
use zirbana_accounts::{ProviderError, Scope, http};
use zirbana_costs::Partial;
use zirbana_costs::prices::{Measure, Price, Product, Quantity, Tier, UnitPrice};

use super::{Answer, Autoscaling};
use crate::offers::{Offer, Restriction, Terms};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Region {
    region_id: String,
}

#[derive(Deserialize)]
struct Majors {
    minimum: NonZero<u16>,
    maximum: NonZero<u16>,
    default: NonZero<u16>,
}

impl Majors {
    fn read(specification: &str) -> Result<Self, ProviderError> {
        let document = PROVIDER.decode::<Value>(&mut serde_json::Deserializer::from_str(specification))?;
        PROVIDER.decode(document.pointer("/components/schemas/PgVersion").unwrap_or(&Value::Null))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn find(account: &Account, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
    let Autoscaling { max: most, .. } = Autoscaling::parse(terms.size)?;
    let (organization, region) = (account.organization().await?, account.region()?);
    let query = [("org_id", organization.id.as_str())];
    let regions = account.client.get::<Answer<Vec<Region>>>(["regions"], &query);
    let specification = document(account, &["api_spec", "release", "v2.json"]);
    let extensions = document(account, &["docs", "extensions", "pg-extensions.md"]);
    let (regions, specification, prices, extensions) = join4(regions, specification, document(account, &["pricing.md"]), extensions).await;
    let is_offered = regions?.content.iter().any(|offered| offered.region_id == region);
    let majors = specification.and_then(|specification| Majors::read(&specification));
    let default_major = majors.as_ref().ok().map(|majors| majors.default);
    let major = terms.major.or(default_major);
    let staged = major
        .filter(|major| default_major.is_some_and(|default| *major > default))
        .map(|major| format!("Regions get PostgreSQL {major} one after the other, and Neon says which ones have it only when it refuses an order"));
    let unread = [("versions", majors.as_ref().err()), ("extensions", extensions.as_ref().err())];
    let unread = unread.into_iter().filter_map(|(subject, error)| Some(format!("The {subject} at Neon could not be read: {}", Report::new(error?))));
    let listed = extensions.as_ref().ok().zip(major).map(|(page, major)| {
        let offered = rows(page, &format!("PG{major}")).filter(|(_, version)| *version != "-");
        offered.flat_map(|(cells, _)| extension_names(&cells)).collect::<BTreeSet<_>>()
    });
    let plan = &organization.plan;
    let features = prices.as_ref().map(|page| rows(page, &plan.to_string()).filter_map(|(cells, cell)| Some((*cells.first()?, cell))).collect::<BTreeMap<_, _>>());
    let limits = ["Compute", "Autoscaling", "Scale to zero", "Storage", "History window", "Branches per project", "Public network transfer (egress)"];
    let limits = limits.into_iter().filter_map(|feature| Some((feature, features.as_ref().ok()?.get(feature).filter(|limit| !limit.starts_with('$'))?)));
    let limits = limits.map(|(feature, limit)| format!("{feature} on the {plan} plan of {organization}: {limit}"));
    let is_open = terms.admits && matches!(plan, Plan::Free | Plan::Launch);
    let restriction = is_open.then(|| Restriction::Restricted { reason: format!("the {plan} plan of {organization} has no allowed addresses, so its servers accept every address") });
    Ok(is_offered.then(|| Offer {
        engine: terms.engine,
        versions: majors.as_ref().ok().map(|Majors { minimum, maximum, .. }| (minimum.get()..=maximum.get()).map(|major| major.to_string()).collect()),
        default_major,
        high_availability: Some(false),
        replicas: Some(true),
        extensions: listed.filter(|listed| !listed.is_empty()),
        estimate: features.as_ref().map_err(|&failure| failure).map(|features| estimate(features, most)).into(),
        notes: chain!(limits, staged, unread).collect(),
        restrictions: restriction.into_iter().collect(),
        ..
    }))
}

async fn document(account: &Account, path: &[&str]) -> Result<Arc<str>, ProviderError> {
    let read = async || {
        let site = http::Client::hosted(PROVIDER, "https://neon.com/")?;
        let answer = site.send(site.request(Method::GET, path.iter().copied())?).await?;
        str::from_utf8(&answer.body).map(Arc::from).map_err(ProviderError::sdk(PROVIDER, "read its documentation"))
    };
    account.client.cache.get(&path.join("/"), read).await
}

fn rows<'page>(page: &'page str, heading: &str) -> impl Iterator<Item = (Vec<&'page str>, &'page str)> + use<'page> {
    let mut lines = page.lines().map(|line| Some(line.trim().strip_prefix('|')?.strip_suffix('|')?.split('|').map(str::trim).collect::<Vec<_>>()));
    let position = lines.find_map(|cells| cells?.iter().position(|cell| cell.eq_ignore_ascii_case(heading)));
    lines.skip(1).map_while(identity).filter_map(move |cells| {
        let cell = *cells.get(position?)?;
        Some((cells, cell))
    })
}

fn estimate(features: &BTreeMap<&str, &str>, most: f64) -> Partial<Price> {
    let units = Decimal::try_from(most).unwrap_or_default();
    let rows = [
        ("Price", "Price".to_owned(), Quantity::ONE),
        ("Compute", format!("Compute at {most} CU"), Quantity::Pieces(units)),
        ("Storage", "Storage".to_owned(), Quantity::Metered),
        ("Instant restore", "Instant restore".to_owned(), Quantity::Metered),
    ];
    let billed = rows.into_iter().filter(|(feature, ..)| features.get(feature).is_none_or(|cell| cell.contains('$')));
    billed.map(|(feature, name, quantity)| Product { name, unit_price: features.get(feature).and_then(|cell| unit_price(cell)), .. }.price(quantity)).collect()
}

fn unit_price(cell: &str) -> Option<UnitPrice> {
    let (amount, unit) = cell.strip_prefix('$')?.split_once('/')?;
    let unit = unit.split_whitespace().next()?;
    UnitPrice::listed(Measure::Gigabyte, [(Tier { from: Decimal::ZERO, amount: amount.parse().ok()?, .. }, "USD", unit.strip_prefix("CU-").unwrap_or(unit))])
}

fn extension_names(cells: &[&str]) -> Vec<String> {
    let title = cells.first().and_then(|title| title.trim_start_matches('[').split([']', ' ']).next()).map(|title| title.replace('\\', ""));
    let created = cells.iter().flat_map(|cell| cell.split("CREATE EXTENSION ").skip(1)).filter_map(|statement| {
        let name = statement.trim_start_matches("IF NOT EXISTS ").trim_start_matches('"');
        name.split(|letter: char| !matches!(letter, '_' | '-' | 'a'..='z' | '0'..='9')).next().map(str::to_owned)
    });
    iter::chain(title, created).filter(|name| !name.is_empty()).collect()
}
