use core::iter;
use std::collections::BTreeSet;

use jiff::Timestamp;
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use tempfile::TempDir;
use uuid::{Uuid, uuid};
use zirbana::project::Version;
use zirbana::reference::{Address, Id, Origin};
use zirbana::{Document, Project, environment::Environment, literal, quantities::Size};
use zirbana_accounts::{Identity, ObjectReference, Owner, http::parse};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, google_key, online};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::inspect;
use zirbana_deployment::retirement::report::{Settlement, Target};
use zirbana_deployment::retirement::{Selection, plan};
use zirbana_deployment::state::work::filesystems::{FilesystemDetails, HostedFilesystem, NetworkReference, Service};
use zirbana_deployment::state::work::storage::{Location, ProviderScope};
use zirbana_deployment::state::work::{self, Supplied};
use zirbana_provisioning::graph::{Action, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_volumes::filesystems::{Redundancy, SharedFilesystem};

use crate::environments::{Checkout, host};

// --- [VALUES] --------------------------------------------------------------------------

const MEDIA: &str = "projects/shop/locations/europe-west3/instances/media";

const OWNER: Uuid = uuid!("6d1f0c52-93b7-4e08-a5c4-27e81b90d3f6");

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn media() -> Value {
    let source = json!({ "google.filestore": { "project": "shop", "location": { "region": "europe-west3" }, "size": "1TiB", "network": "projects/shop/global/networks/default" } });
    json!({
        "schema": Version::VERSION, "backend": "studio",
        "environments": [{ "id": "environment:production", "sharedFilesystems": [{ "id": "shared-filesystem:media", "source": source }] }]
    })
}

pub(crate) fn filestore<const LIMIT: u32>(request: &Request<Bytes>) -> Option<Value> {
    let sku = |name: &str, unit: &str, nanos: u32| {
        let price = json!({ "startUsageAmount": 0, "unitPrice": { "currencyCode": "USD", "units": "0", "nanos": nanos } });
        let pricing = json!([{ "pricingExpression": { "usageUnit": unit, "tieredRates": [price] } }]);
        json!({ "description": name, "skuId": name, "category": { "usageType": "OnDemand" }, "serviceRegions": ["europe-west3"], "pricingInfo": pricing })
    };
    match request.uri().path() {
        "/v1/services/D97E-AB26-5D95/skus" => Some(json!({ "skus": [sku("Filestore Capacity Regional and Enterprise Frankfurt", "GiBy.mo", 450_000_000)] })),
        "/v1/services/6F81-5844-456A/skus" => Some(json!({ "skus": [sku("Network Inter Zone Data Transfer Out", "GiBy", 10_000_000)] })),
        "/v1/projects/shop/locations/-/instances" => Some(json!({ "instances": [] })),
        "/v1/projects/shop/locations/global/services/file.googleapis.com/quotaInfos" => {
            let limit = json!({ "dimensions": { "region": "europe-west3" }, "details": { "value": LIMIT.to_string() }, "applicableLocations": ["europe-west3"] });
            Some(json!({ "quotaInfos": [{ "quotaId": "EnterpriseStorageGibPerRegion", "service": "file.googleapis.com", "dimensions": ["region"], "dimensionsInfos": [limit] }] }))
        }
        _ => None,
    }
}

fn frankfurt(request: &Request<Bytes>) -> Option<Value> {
    let Ok(query) = parse::<Value>(request.body()) else {
        let form = str::from_utf8(request.body()).ok()?;
        let subnet = "<subnetId>subnet-1</subnetId><vpcId>vpc-1</vpcId><state>available</state><cidrBlock>10.0.1.0/24</cidrBlock><availabilityZone>eu-central-1a</availabilityZone>";
        return match form.split('&').find_map(|field| field.strip_prefix("Action=")) {
            Some("GetCallerIdentity") => Some(json!("<GetCallerIdentityResponse><GetCallerIdentityResult><Account>123456789012</Account></GetCallerIdentityResult></GetCallerIdentityResponse>")),
            Some("DescribeSubnets") =>
                Some(json!(format!("<DescribeSubnetsResponse><subnetSet><item>{subnet}<availabilityZoneId>euc1-az2</availabilityZoneId></item></subnetSet></DescribeSubnetsResponse>"))),
            _ => (request.uri().path() == "/2015-02-01/file-systems").then(|| json!({ "FileSystems": [] })),
        };
    };
    let Some(filters) = query.get("Filters").and_then(Value::as_array) else {
        let limits = [("File systems per account", 1_000.0), ("Mount targets per VPC", 1_400.0)];
        return Some(json!({ "Quotas": limits.map(|(name, value)| json!({ "QuotaCode": name, "QuotaName": name, "Value": value })) }));
    };
    let stored = |access: &str| json!({ "regionCode": "eu-central-1", "storageClass": if access.is_empty() { "General Purpose" } else { "EFS Storage" }, "accessType": access });
    let products = [
        ("AmazonEFS", stored(""), "GB-Mo", "0.3600000000"),
        ("AmazonEFS", stored("Read"), "GB", "0.0400000000"),
        ("AmazonEFS", stored("Write"), "GB", "0.0700000000"),
        ("AWSDataTransfer", json!({ "transferType": "IntraRegion", "fromRegionCode": "eu-central-1", "toRegionCode": "eu-central-1" }), "GB", "0.0100000000"),
    ];
    let is_asked = |attributes: &Value, filter: &Value| filter.get("Field").and_then(Value::as_str).and_then(|field| attributes.get(field)) == filter.get("Value");
    let sold = products.into_iter().filter(|(service, attributes, ..)| query.get("ServiceCode").is_some_and(|asked| asked == service) && filters.iter().all(|filter| is_asked(attributes, filter)));
    let sold = sold.map(|(_, attributes, unit, amount)| {
        let rate = json!({ "rateCode": unit, "description": unit, "beginRange": "0", "endRange": "Inf", "unit": unit, "pricePerUnit": { "USD": amount }, "appliesTo": [] });
        json!({ "product": { "attributes": attributes }, "terms": { "OnDemand": { "term": { "priceDimensions": { "rate": rate }, "termAttributes": {} } } } }).to_string()
    });
    Some(json!({ "FormatVersion": "aws_v1", "PriceList": sold.collect::<Vec<_>>() }))
}

fn kept(request: &Request<Bytes>) -> Option<Value> {
    let instance = json!({
        "name": MEDIA, "state": "READY", "tier": "REGIONAL", "protocol": "NFS_V4_1", "labels": { (Owner::KEY): OWNER },
        "fileShares": [{ "name": "share", "capacityGb": "1024" }], "networks": [{ "network": "default", "ipAddresses": ["10.0.0.2"] }]
    });
    match request.uri().path().strip_prefix("/v1/")? {
        MEDIA => Some(instance),
        "projects/shop/locations/-/instances" => Some(json!({ "instances": [instance] })),
        path if path.strip_prefix(MEDIA) == Some("/snapshots") => Some(json!({ "snapshots": [{ "name": format!("{MEDIA}/snapshots/nightly"), "state": "READY" }] })),
        _ => None,
    }
}

async fn recorded() -> Outcome<Checkout> {
    let production = Environment { id: Id::parse_name("production")?, .. };
    let checkout = Checkout::of(Document { environments: vec![production], ..Document::new(literal!(Name, "studio")) })?;
    let service = Service::Filestore {
        region: Some("europe-west3".parse()?),
        size: Some("1TiB".parse::<Size>()?),
        iops: None,
        tier: None,
        network: Some(NetworkReference::Existing("projects/shop/global/networks/default".parse()?)),
        reserved_range: None,
    };
    let scope = ProviderScope { credential: None, location: Location::Google { project: "shop".to_owned(), zone: None } };
    let order = HostedFilesystem { scope, redundancy: Redundancy::Regional, service, origin: Origin::Create };
    let object = ObjectReference::new::<SharedFilesystem>(Identity { id: MEDIA.to_owned(), immutable: MEDIA.to_owned() }, Some(OWNER));
    let made = Outputs::new(work::Outputs::HostedFilesystem(Supplied { object, origin: Origin::Create, details: FilesystemDetails { capacity: None, exports: Vec::new() } }));
    let address = "shared-filesystem:media".parse::<Address>()?;
    let recording = checkout.update(|state| {
        let record = state.records.entry(address.clone()).or_default();
        record.intend(&address, Action::Create, order.into(), None, None).map(|_| record.complete(made))
    });
    recording.await??;
    Ok(checkout)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::with_room(filestore::<4_096>, true)]
#[case::beyond_the_limit_of_the_account(filestore::<512>, false)]
fn a_plan_orders_a_hosted_filesystem_with_its_price_and_within_the_limit_of_its_account(#[case] supplier: fn(&Request<Bytes>) -> Option<Value>, #[case] fits: bool) -> Outcome {
    let document = Project::from_json(media().to_string().as_bytes())?.into_document();
    let home = TempDir::new_in("/tmp")?;
    let host = host(home.path())?;
    temp_env::with_var("GOOGLE_SERVICE_ACCOUNT_JSON", Some(google_key("shop")?), || {
        online(Answers(supplier), async |_| {
            let plan = Box::pin(inspect(&Run::new("plan", host.started), &document, &literal!(Name, "production"), &Apps::new(), &host, false)).await?;
            let inventory = plan.inventory().ok_or("inventory")?;
            assert_eq!((inventory.failures.len(), inventory.unscheduled.is_none()), (0, fits), "{plan}");
            let address = "shared-filesystem:media".parse::<Address>()?;
            let ordered = plan.changes.iter().flat_map(Graph::changes).filter(|change| change.address == address);
            let ordered = ordered.map(|change| (change.action, change.cost.iter().flatten().map(|charge| (charge.amount.round_dp(6).normalize(), charge.by_use)).collect::<Vec<_>>()));
            let costs = vec![(Decimal::new(631_233, 6), false), (Decimal::new(1, 2), true)];
            assert_eq!(ordered.collect::<Vec<_>>(), if fits { vec![(Action::Create, costs)] } else { Vec::new() }, "{plan}");
            Ok(())
        })
    })
}

#[test]
fn a_plan_orders_a_mount_target_of_efs_in_each_stated_subnet_after_its_filesystem() -> Outcome {
    let source = json!({ "aws.efs": { "region": "eu-central-1", "subnets": ["subnet-1"] } });
    let document = json!({
        "schema": Version::VERSION, "backend": "studio",
        "environments": [{ "id": "environment:production", "sharedFilesystems": [{ "id": "shared-filesystem:assets", "source": source }] }]
    });
    let document = Project::from_json(document.to_string().as_bytes())?.into_document();
    let home = TempDir::new_in("/tmp")?;
    let host = host(home.path())?;
    temp_env::with_vars([("AWS_ACCESS_KEY_ID", Some("trial")), ("AWS_SECRET_ACCESS_KEY", Some("trial"))], || {
        online(Answers(frankfurt), async |_| {
            let plan = Box::pin(inspect(&Run::new("plan", host.started), &document, &literal!(Name, "production"), &Apps::new(), &host, false)).await?;
            assert_eq!(plan.inventory().ok_or("inventory")?.failures.len(), 0, "{plan}");
            let [assets, target] = ["shared-filesystem:assets", "shared-filesystem:assets/subnet:10.0.1.0/24"].map(str::parse::<Address>);
            let (assets, target) = (assets?, target?);
            let costs = plan.changes.iter().flat_map(Graph::changes).map(|change| {
                let costs = change.cost.iter().flatten().map(|charge| (charge.amount.normalize().to_string(), charge.by_use)).collect::<Vec<_>>();
                (change.address.clone(), change.action, change.dependencies.contains_key(&assets), costs)
            });
            let by_use = |amounts: &[&str]| amounts.iter().map(|amount| ((*amount).to_owned(), true)).collect::<Vec<_>>();
            let free = iter::once(("0".to_owned(), false)).chain(by_use(&["0.01"])).collect();
            let want = [(assets.clone(), Action::Create, false, by_use(&["0.36", "0.04", "0.07"])), (target, Action::Create, true, free)];
            assert_eq!(costs.collect::<Vec<_>>(), want, "{plan}");
            Ok(())
        })
    })
}

#[rstest]
#[case::unnamed(&[], false)]
#[case::named(&["shared-filesystem:media"], true)]
fn a_hosted_filesystem_that_left_the_definition_stays_until_it_is_named(#[case] data: &[&str], #[case] is_deleted: bool) -> Outcome {
    let data = data.iter().map(|address| address.parse()).collect::<Result<BTreeSet<Address>, _>>()?;
    temp_env::with_var("GOOGLE_SERVICE_ACCOUNT_JSON", Some(google_key("shop")?), || {
        online(Answers(kept), async |_| {
            let Checkout { document, environment, host, .. } = &recorded().await?;
            let planned = Box::pin(plan(&Run::new("destroy", Timestamp::now()), document, environment, host, Selection::Obsolete { data })).await?;
            let target = Target::Resource("shared-filesystem:media".parse()?);
            let deleted = planned.actions.iter().find(|(object, _)| *object == target).map(|(_, effect)| effect.to_string());
            let kept = planned.outcomes.iter().find(|outcome| outcome.target == target).map(|outcome| &outcome.settlement);
            assert_eq!(deleted, is_deleted.then(|| format!("delete {MEDIA} with its snapshots {MEDIA}/snapshots/nightly")), "{kept:?}");
            assert_eq!(matches!(kept, Some(Settlement::Kept(_))), !is_deleted, "{kept:?}");
            Ok(())
        })
    })
}

#[tokio::test]
async fn a_shared_filesystem_keeps_its_source_and_another_one_beside_it_takes_any() -> Outcome {
    let elsewhere = |id: &str| json!({ "id": id, "source": { "nfsExport": { "location": "nas.example.com:/media" } } });
    let document = json!({
        "schema": Version::VERSION, "backend": "studio",
        "environments": [{ "id": "environment:production", "sharedFilesystems": [elsewhere("shared-filesystem:media"), elsewhere("shared-filesystem:archive")] }]
    });
    let document = Project::from_json(document.to_string().as_bytes())?.into_document();
    let Checkout { environment, host, .. } = &recorded().await?;
    let plan = Box::pin(inspect(&Run::new("plan", host.started), &document, environment, &Apps::new(), host, false)).await?;
    let refused = plan.inventory().ok_or("inventory")?.failures.iter().filter_map(|failure| match failure {
        DeploymentError::Resource { address, .. } => Some(address.to_string()),
        _ => None,
    });
    assert_eq!(refused.collect::<Vec<_>>(), ["shared-filesystem:media"], "{plan}");
    Ok(())
}
