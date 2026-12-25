#![feature(default_field_values, error_reporter)]

use core::assert_matches;
use core::error::Error;
use core::future::{Ready, ready};
use std::collections::BTreeSet;
use std::error::Report;
use std::sync::Arc;

use google_cloud_billing_v1::client::CloudCatalog;
use google_cloud_billing_v1::model::{ListSkusRequest, ListSkusResponse};
use google_cloud_compute_v1::client::{MachineTypes, Projects, Regions, Reservations, Zones};
use google_cloud_compute_v1::model::quota::Metric;
use google_cloud_compute_v1::model::{MachineType, Project, Quota, Region, ReservationList, Zone, machine_types, projects, regions, reservations, zone, zones};
use google_cloud_gax::error::rpc::{Code, Status};
use google_cloud_gax::options::RequestOptions;
use google_cloud_gax::response::Response;
use jiff::Timestamp;
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use zirbana_accounts::google::{Client, Credential};
use zirbana_compute::machines::Size;
use zirbana_compute::offers::{Availability, Catalog, Location, LocationKind, Offer};
use zirbana_costs::prices::google::{covers, price, skus};
use zirbana_costs::prices::{Charge, Period, Price, PriceScope};

// --- [VALUES] --------------------------------------------------------------------------

const COMPUTE_ENGINE: &str = "6F81-5844-456A";
const PROJECT: &str = "media-prod";

const BELGIUM: (&str, &str) = ("europe-west1-b", "europe-west1");
const TURIN: (&str, &str) = ("europe-west12-a", "europe-west12");

const CORE_HOUR: Unit = Unit { usage: "h", base: "s", factor: 3_600.0 };
const GIB_HOUR: Unit = Unit { usage: "GiBy.h", base: "By.s", factor: 3_865_470_566_400.0 };
const GB_HOUR: Unit = Unit { usage: "GBy.h", base: "By.s", factor: 3_600_000_000_000.0 };

const E2_CORE: Meter = Meter { description: "E2 Instance Core running in EMEA", unit: CORE_HOUR, tiers: &[(0, Some(40_000_000))], .. };
const E2_RAM: Meter = Meter { description: "E2 Instance Ram running in EMEA", unit: GB_HOUR, tiers: &[(0, Some(20_000_000))], .. };
const M_CORE: Meter = Meter { description: "Memory-optimized Instance Core running in EMEA", unit: CORE_HOUR, tiers: &[(0, Some(40_000_000))], .. };
const M_RAM: Meter = Meter { description: "Memory-optimized Instance Ram running in EMEA", unit: GIB_HOUR, tiers: &[(0, Some(20_000_000))], .. };
const M2_CORE: Meter = Meter { description: "Memory Optimized Upgrade Premium for Memory-optimized Instance Core running in EMEA", unit: CORE_HOUR, tiers: &[(0, Some(60_000_000))], .. };
const M2_RAM: Meter = Meter { description: "Memory Optimized Upgrade Premium for Memory-optimized Instance Ram running in EMEA", unit: GB_HOUR, tiers: &[(0, Some(3_000_000))], .. };
const UNPRICED: &str = "E9B5-1B06-BBB4";
const UNPRICED_M2_RAM: Meter = Meter { id: Some(UNPRICED), tiers: &[(0, None)], ..M2_RAM };

const E2_MICRO: Shape = Shape { name: "e2-micro", vcpus: 2, gib: 1, shared: true };
const M1_ULTRAMEM: Shape = Shape { name: "m1-ultramem-160", vcpus: 160, gib: 3_844, shared: false };
const M2_ULTRAMEM: Shape = Shape { name: "m2-ultramem-208", vcpus: 208, gib: 5_888, shared: false };

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Shape {
    name: &'static str,
    vcpus: u32,
    gib: u32,
    shared: bool,
}

#[derive(Debug, Clone, Copy)]
struct Unit {
    usage: &'static str,
    base: &'static str,
    factor: f64,
}

#[derive(Debug, Clone, Copy)]
struct Meter {
    id: Option<&'static str> = None,
    description: &'static str,
    regions: &'static [&'static str] = &[BELGIUM.1],
    geography: Option<(&'static str, &'static [&'static str])> = None,
    usage: &'static str = "OnDemand",
    unit: Unit,
    tiers: &'static [(u32, Option<i32>)],
}

impl Meter {
    fn sku(self, position: usize) -> Value {
        let Self { id, description, regions, geography, usage, unit, tiers } = self;
        let tiers = tiers.iter().map(|(start, nanos)| json!({ "startUsageAmount": start, "unitPrice": nanos.map(|nanos| json!({ "currencyCode": "USD", "units": "0", "nanos": nanos })) }));
        json!({
            "skuId": id.map_or_else(|| position.to_string(), str::to_owned),
            "description": description,
            "category": { "resourceFamily": "Compute", "resourceGroup": if unit.base == "s" { "CPU" } else { "RAM" }, "usageType": usage },
            "serviceRegions": regions,
            "geoTaxonomy": geography.map(|(kind, places)| json!({ "type": kind, "regions": places })),
            "pricingInfo": [{
                "effectiveTime": "2026-12-01T00:00:00Z",
                "pricingExpression": { "usageUnit": unit.usage, "baseUnit": unit.base, "baseUnitConversionFactor": unit.factor, "tieredRates": tiers.collect::<Value>() }
            }]
        })
    }
}

#[derive(Debug)]
struct Cloud {
    machines: Vec<MachineType>,
    skus: ListSkusResponse,
}

fn answer<T>(found: Option<T>) -> Ready<google_cloud_gax::Result<Response<T>>> {
    ready(found.map(Response::from).ok_or_else(|| google_cloud_gax::error::Error::service(Status::default().set_code(Code::NotFound))))
}

impl google_cloud_compute_v1::stub::MachineTypes for Cloud {
    fn get(&self, req: machine_types::GetRequest, _: RequestOptions) -> impl Future<Output = google_cloud_gax::Result<Response<MachineType>>> {
        let listed = self.machines.iter().find(|machine| machine.name.as_ref() == Some(&req.machine_type));
        answer(listed.filter(|_| req.project == PROJECT && [BELGIUM.0, TURIN.0].contains(&req.zone.as_str())).cloned())
    }
}

impl google_cloud_compute_v1::stub::Zones for Cloud {
    fn get(&self, req: zones::GetRequest, _: RequestOptions) -> impl Future<Output = google_cloud_gax::Result<Response<Zone>>> {
        let found = [BELGIUM, TURIN].into_iter().find(|(zone, _)| req.project == PROJECT && *zone == req.zone);
        answer(found.map(|(zone, region)| Zone::new().set_name(zone).set_region(format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/regions/{region}")).set_status(zone::Status::Up)))
    }
}

impl google_cloud_compute_v1::stub::Projects for Cloud {
    fn get(&self, req: projects::GetRequest, _: RequestOptions) -> impl Future<Output = google_cloud_gax::Result<Response<Project>>> {
        answer((req.project == PROJECT).then(|| Project::new().set_name(PROJECT)))
    }
}

impl google_cloud_compute_v1::stub::Regions for Cloud {
    fn get(&self, req: regions::GetRequest, _: RequestOptions) -> impl Future<Output = google_cloud_gax::Result<Response<Region>>> {
        let is_known = req.project == PROJECT && [BELGIUM.1, TURIN.1].contains(&req.region.as_str());
        let quotas = [Metric::Cpus, Metric::M1Cpus, Metric::M2Cpus].map(|metric| Quota::new().set_metric(metric).set_limit(512.0).set_usage(0.0));
        answer(is_known.then(|| Region::new().set_name(req.region).set_quotas(quotas)))
    }
}

impl google_cloud_compute_v1::stub::Reservations for Cloud {
    fn list(&self, req: reservations::ListRequest, _: RequestOptions) -> impl Future<Output = google_cloud_gax::Result<Response<ReservationList>>> {
        answer((req.project == PROJECT).then(ReservationList::new))
    }
}

impl google_cloud_billing_v1::stub::CloudCatalog for Cloud {
    fn list_skus(&self, req: ListSkusRequest, _: RequestOptions) -> impl Future<Output = google_cloud_gax::Result<Response<ListSkusResponse>>> {
        answer((req.parent.strip_prefix("services/") == Some(COMPUTE_ENGINE) && req.currency_code == "USD").then(|| self.skus.clone()))
    }
}

fn catalog(meters: impl IntoIterator<Item = Meter>) -> Result<ListSkusResponse, serde_path_to_error::Error<serde_json::Error>> {
    let skus = meters.into_iter().enumerate().map(|(position, meter)| meter.sku(position)).collect::<Value>();
    serde_path_to_error::deserialize(json!({ "skus": skus }))
}

async fn client(shapes: impl IntoIterator<Item = Shape>, skus: ListSkusResponse) -> Result<Client, Box<dyn Error>> {
    let machines = shapes
        .into_iter()
        .map(|Shape { name, vcpus, gib, shared }| MachineType::new().set_name(name).set_guest_cpus(vcpus.cast_signed()).set_memory_mb((gib * 1_024).cast_signed()).set_is_shared_cpu(shared))
        .collect();
    let cloud = Arc::new(Cloud { machines, skus });
    let key = json!({ "client_email": "", "private_key_id": "", "private_key": "", "project_id": PROJECT });
    let client = Client::connect(Credential::ServiceAccount(&key.to_string()))?;
    drop(client.cached("", async || Ok(MachineTypes::from_stub::<Cloud>(Arc::clone(&cloud)))).await?);
    drop(client.cached("", async || Ok(Zones::from_stub::<Cloud>(Arc::clone(&cloud)))).await?);
    drop(client.cached("", async || Ok(Projects::from_stub::<Cloud>(Arc::clone(&cloud)))).await?);
    drop(client.cached("", async || Ok(Regions::from_stub::<Cloud>(Arc::clone(&cloud)))).await?);
    drop(client.cached("", async || Ok(Reservations::from_stub::<Cloud>(Arc::clone(&cloud)))).await?);
    drop(client.cached("", async || Ok(CloudCatalog::from_stub::<Cloud>(Arc::clone(&cloud)))).await?);
    Ok(client)
}

async fn quote(client: &Client, shape: Shape, zone: &str) -> Result<Offer, Box<dyn Error>> {
    let project = zirbana_accounts::google::Project { client: client.clone(), id: PROJECT.to_owned(), location: zirbana_accounts::Location { region: None, zone: Some(zone.to_owned()) } };
    Ok(project.offer(&Size::Named(shape.name.to_owned()), "2026-12-23T00:00:00Z".parse::<Timestamp>()?).await?)
}

async fn quote_in_both_orders(shape: Shape, meters: impl IntoIterator<Item = Meter>) -> Result<Offer, Box<dyn Error>> {
    let mut listed = catalog(meters)?;
    let forward = quote(&client([shape], listed.clone()).await?, shape, BELGIUM.0).await?;
    listed.skus.reverse();
    assert_eq!(quote(&client([shape], listed).await?, shape, BELGIUM.0).await?, forward, "{shape:?} from the reversed catalog");
    Ok(forward)
}

#[track_caller]
fn assert_hourly(offer: &Offer, want: Decimal) {
    let quoted = offer.prices.iter().map(|Price { scope, currency, amount, charge, period, count, first_amount, .. }| (*amount, currency.as_str(), *charge, *period, *count, *scope, *first_amount));
    assert_eq!(quoted.collect::<Vec<_>>(), [(want, "USD", Charge::Usage, Period::Hour, 1, PriceScope::Public, None)], "{offer:?}");
    assert_eq!(offer.price_warnings, Vec::<String>::new(), "{offer:?}");
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::quarter_core(E2_MICRO, "0.03147483648")]
#[case::half_core(Shape { name: "e2-small", gib: 2, ..E2_MICRO }, "0.06294967296")]
#[case::whole_shared_core(Shape { name: "e2-medium", gib: 4, ..E2_MICRO }, "0.12589934592")]
#[case::dedicated_cores(Shape { name: "e2-standard-2", vcpus: 2, gib: 8, shared: false }, "0.25179869184")]
#[case::upgrade_premium(M2_ULTRAMEM, "157.526575579136")]
#[case::no_upgrade_premium(M1_ULTRAMEM, "83.28")]
#[tokio::test]
async fn a_machine_costs_the_sum_of_its_billed_parts_in_any_catalog_order(#[case] shape: Shape, #[case] want: Decimal) -> Result<(), Box<dyn Error>> {
    let meters = [E2_CORE, E2_RAM, M_CORE, M_RAM, M2_CORE, M2_RAM]
        .into_iter()
        .flat_map(|meter| [meter, Meter { usage: "Preemptible", tiers: &[(0, Some(7_000_000))], ..meter }, Meter { regions: &[TURIN.1], tiers: &[(0, Some(90_000_000))], ..meter }]);
    let listed = quote_in_both_orders(shape, meters).await?;
    assert_hourly(&listed, want);
    assert_eq!((listed.hardware.vcpus, listed.hardware.memory_bytes), (Some(shape.vcpus), Some(u64::from(shape.gib) << 30)), "{shape:?}");
    Ok(())
}

#[rstest]
#[case::multi_regional(Meter { geography: Some(("MULTI_REGIONAL", &[TURIN.1, "europe-west8"])), ..E2_CORE })]
#[case::global_taxonomy(Meter { regions: &[], geography: Some(("GLOBAL", &[])), ..E2_CORE })]
#[case::global_service(Meter { regions: &["global"], ..E2_CORE })]
#[tokio::test]
async fn one_catalog_combines_a_shared_cpu_rate_with_regional_memory(#[case] cpu: Meter) -> Result<(), Box<dyn Error>> {
    let memory = Meter { regions: &[TURIN.1], tiers: &[(0, Some(30_000_000))], ..E2_RAM };
    let account = client([E2_MICRO], catalog([cpu, E2_RAM, memory])?).await?;
    assert_hourly(&quote(&account, E2_MICRO, BELGIUM.0).await?, "0.03147483648".parse()?);
    assert_hourly(&quote(&account, E2_MICRO, TURIN.0).await?, "0.04221225472".parse()?);
    Ok(())
}

#[rstest]
#[case::free_memory(E2_CORE.tiers, &[(0, Some(0))], "0.01")]
#[case::free_machine(&[(0, Some(0))], &[(0, Some(0))], "0")]
#[case::explicit_allowance(E2_CORE.tiers, &[(0, Some(0)), (30, Some(20_000_000))], "0.03147483648")]
#[case::implicit_allowance_and_equal_rates(&[(20, Some(40_000_000)), (100, Some(40_000_000))], E2_RAM.tiers, "0.03147483648")]
#[tokio::test]
async fn a_single_public_rate_excludes_shared_allowances(#[case] core: &'static [(u32, Option<i32>)], #[case] ram: &'static [(u32, Option<i32>)], #[case] want: Decimal) -> Result<(), Box<dyn Error>> {
    let account = client([E2_MICRO], catalog([Meter { tiers: core, ..E2_CORE }, Meter { tiers: ram, ..E2_RAM }])?).await?;
    assert_hourly(&quote(&account, E2_MICRO, BELGIUM.0).await?, want);
    Ok(())
}

#[rstest]
#[case::volume_discount(&[(0, Some(40_000_000)), (100, Some(20_000_000))])]
#[case::paid_then_free(&[(0, Some(40_000_000)), (100, Some(0))])]
#[case::discount_between_equal_rates(&[(20, Some(40_000_000)), (100, Some(20_000_000)), (200, Some(40_000_000))])]
#[case::conflicting_boundaries(&[(0, Some(0)), (0, Some(20_000_000))])]
#[tokio::test]
async fn a_graduated_or_ambiguous_meter_has_no_single_hourly_price(#[case] tiers: &'static [(u32, Option<i32>)]) -> Result<(), Box<dyn Error>> {
    let account = client([E2_MICRO], catalog([Meter { tiers, ..E2_CORE }, E2_RAM])?).await?;
    let found = quote(&account, E2_MICRO, BELGIUM.0).await?;
    assert_eq!(found.prices, [], "{tiers:?}");
    assert_matches!(found.price_warnings.as_slice(), [reason] if reason.contains(E2_CORE.description), "{found:?}");
    Ok(())
}

#[tokio::test]
async fn a_missing_tier_amount_affects_only_machines_using_that_meter() -> Result<(), Box<dyn Error>> {
    let account = client([M1_ULTRAMEM, M2_ULTRAMEM], catalog([M_CORE, M_RAM, M2_CORE, UNPRICED_M2_RAM])?).await?;
    assert_hourly(&quote(&account, M1_ULTRAMEM, BELGIUM.0).await?, "83.28".parse()?);
    let upgrade = quote(&account, M2_ULTRAMEM, BELGIUM.0).await?;
    assert_eq!(upgrade.prices, [], "{UNPRICED_M2_RAM:?}");
    assert_matches!(upgrade.price_warnings.as_slice(), [reason] if reason.contains(UNPRICED) && reason.contains(M2_RAM.description), "{upgrade:?}");
    Ok(())
}

#[tokio::test]
async fn a_regional_catalog_keeps_every_tier_and_reports_an_unreadable_rate_with_its_sku() -> Result<(), Box<dyn Error>> {
    let regional = Meter { geography: Some(("MULTI_REGIONAL", &[BELGIUM.1, TURIN.1])), tiers: &[(20, Some(40_000_000)), (100, Some(20_000_000))], ..M_CORE };
    let client = client([], catalog([regional, UNPRICED_M2_RAM])?).await?;
    let listed = skus(&client, COMPUTE_ENGINE, "USD").await?;
    let within = |region| listed.iter().filter(|sku| covers(sku, region)).collect::<Vec<_>>();
    assert_matches!(within(TURIN.1).as_slice(), [sku] if sku.description == M_CORE.description, "{regional:?}");
    let tiers = within(TURIN.1).into_iter().flat_map(|sku| &sku.pricing_info).filter_map(|info| info.pricing_expression.as_ref()).flat_map(|pricing| &pricing.tiered_rates);
    assert_eq!(tiers.filter_map(|tier| tier.unit_price.as_ref()).map(|rate| rate.nanos).collect::<Vec<_>>(), [40_000_000, 20_000_000], "{regional:?}");
    let unreadable = within(BELGIUM.1).into_iter().filter_map(|sku| price(sku).err()).map(|error| Report::new(error).to_string()).collect::<Vec<_>>();
    assert_matches!(unreadable.as_slice(), [graduated, unpriced] if graduated.contains(M_CORE.description) && unpriced.contains(UNPRICED), "{UNPRICED_M2_RAM:?}");
    Ok(())
}

#[rstest]
#[case::missing_premium(&[Meter { usage: "Preemptible", ..M2_RAM }, Meter { regions: &[TURIN.1], ..M2_RAM }])]
#[case::empty_schedule(&[Meter { tiers: &[], ..M2_RAM }], M2_RAM.description)]
#[case::unknown_unit(&[Meter { unit: Unit { usage: "count", ..GB_HOUR }, ..M2_RAM }], M2_RAM.description)]
#[case::competing_premiums(&[M2_RAM, Meter { tiers: &[(0, Some(50_000_000))], ..M2_RAM }])]
#[case::competing_base_rates(&[M2_RAM, Meter { tiers: &[(0, Some(50_000_000))], ..M_CORE }])]
#[case::unreadable_competitor(&[M2_RAM, UNPRICED_M2_RAM])]
#[tokio::test]
async fn missing_or_competing_meters_leave_the_machine_available_without_a_quote(#[case] evidence: &[Meter], #[case(default(M2_ULTRAMEM.name))] subject: &str) -> Result<(), Box<dyn Error>> {
    let meters = [M_CORE, M_RAM, M2_CORE].into_iter().chain(evidence.iter().copied());
    let found = quote_in_both_orders(M2_ULTRAMEM, meters).await?;
    let place = Location { kind: LocationKind::Zone { region: Some(BELGIUM.1.to_owned()) }, id: BELGIUM.0.to_owned(), availability: Availability::Offered };
    assert_eq!(found.locations, BTreeSet::from([place]), "{evidence:?}");
    assert_eq!((found.hardware.vcpus, found.hardware.memory_bytes), (Some(208), Some(6_322_191_859_712)), "{evidence:?}");
    assert_eq!(found.prices, [], "{evidence:?}");
    assert_matches!(found.price_warnings.as_slice(), [reason] if reason.contains(subject), "{found:?}");
    Ok(())
}
