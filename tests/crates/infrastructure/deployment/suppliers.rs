use http::Method;
use serde_json::{Value, json};
use zirbana_accounts_tests::{Answers, Bytes, Objects, Request, Shelf, Suppliers};
use zirbana_declarations::hostinger::{self, Order, Vps};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const VIRTUAL_MACHINE: &str = "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/virtualMachines/web";

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn suppliers(stock: impl Fn(&mut Objects) + Send + Sync + 'static) -> Suppliers<7> {
    let zone = |objects: &mut Objects| objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": "example.com" }));
    let team = move |objects: &mut Objects| {
        digitalocean(objects);
        stock(objects);
    };
    Suppliers([
        ("amazonaws.com", Box::new(Answers(amazon))),
        ("azure.com", Box::new(Shelf::azure(azure))),
        ("cloudflare.com", Box::new(Shelf::cloudflare(zone))),
        ("digitalocean.com", Box::new(Shelf::digitalocean(team))),
        ("googleapis.com", Box::new(Shelf::google(google))),
        ("hostinger.com", Box::new(Shelf::hostinger(|objects| objects.publish("catalog", &json!({ "metadata": { "cpus": "16", "memory": "65536", "disk_space": "1048576" } }))))),
        ("neon.tech", Box::new(Shelf::neon(|_| ()))),
    ])
}

pub(crate) fn vps() -> Vps { hostinger::vps("hostingercom-vps-kvm2").data_center(521).order(Order::new("hostingercom-vps-kvm2-usd-1m", 6523)) }

fn digitalocean(objects: &mut Objects) {
    let sku = |attributes: Value, unit: &str, rate: &str| json!({ "sku": "1", "attributes": attributes, "prices": [{ "currency": "USD", "unit": unit, "rate": rate }] });
    let plan = [("cpu_type", "Shared"), ("vcpu", "2"), ("memory_gb", "4")].map(|(name, value)| json!({ "name": name, "value": value }));
    objects.publish("pg", &sku(plan.into_iter().collect(), "ITEM_PER_HOUR", "0.08"));
    objects.publish("volume-volumes", &sku(json!([]), "GIB_PER_HOUR", "0.00015"));
    objects.publish("volume-volume-snapshots", &sku(json!([]), "GIB_PER_HOUR", "0.00009"));
    objects.publish("droplet-snapshots", &sku(json!([]), "GIB_PER_HOUR", "0.00008"));
    objects.publish("reserved-ips", &sku(json!([]), "HOUR", "0.00595"));
    let layouts = json!([{ "num_nodes": 2, "sizes": ["db-s-2vcpu-4gb"] }]);
    objects.publish("options", &json!({ "options": { "pg": { "regions": ["nyc3"], "versions": ["18"], "layouts": layouts } }, "version_availability": { "pg": [] } }));
    let limits = [("volume_count", "2", "count"), ("volume_global_capacity_bytes", "17592186044416", "bytes")];
    let limits = limits.map(|(resource, limit, unit)| json!({ "product": "volume", "resource": resource, "limit": limit, "unit": unit }));
    objects.publish("resource_limits", &json!({ "resource_limits": limits }));
    objects.stock("volumes", "volumes/logs", &json!({ "id": "logs", "name": "logs", "region": { "slug": "nyc3" } }));
}

fn amazon(request: &Request<Bytes>) -> Option<Value> {
    let form = str::from_utf8(request.body()).ok()?;
    let Some(action) = form.split('&').find_map(|field| field.strip_prefix("Action=")) else {
        return Some(match (request.method(), request.uri().path()) {
            (&Method::GET, "/") => json!("198.51.100.9\n"),
            (_, "/2015-02-01/file-systems") => json!({ "FileSystems": [] }),
            _ => json!({ "PriceList": [], "Quotas": [] }),
        });
    };
    let result = match action {
        "GetCallerIdentity" => "<Account>123456789012</Account>",
        "DescribeOrderableDBInstanceOptions" => "<OrderableDBInstanceOptions><OrderableDBInstanceOption><EngineVersion>18.1</EngineVersion></OrderableDBInstanceOption></OrderableDBInstanceOptions>",
        "DescribeDBEngineVersions" =>
            "<DBEngineVersions><DBEngineVersion><EngineVersion>18.1</EngineVersion><DBParameterGroupFamily>postgres18</DBParameterGroupFamily></DBEngineVersion></DBEngineVersions>",
        "DescribeEngineDefaultParameters" =>
            "<EngineDefaults><Parameters><Parameter><ParameterName>rds.extensions</ParameterName><ParameterValue>hstore,vector</ParameterValue></Parameter></Parameters></EngineDefaults>",
        "DescribeVpcs" =>
            "<vpcSet><item><vpcId>vpc-1</vpcId><state>available</state><cidrBlock>10.0.0.0/16</cidrBlock><cidrBlockAssociationSet><item><cidrBlock>10.0.0.0/16</cidrBlock><cidrBlockState>\
             <state>associated</state></cidrBlockState></item></cidrBlockAssociationSet></item></vpcSet>",
        "DescribeSecurityGroups" => "<securityGroupInfo><item><groupId>sg-0</groupId><groupName>default</groupName><vpcId>vpc-1</vpcId></item></securityGroupInfo>",
        "DescribeSubnets" if form.contains("subnet-1") =>
            "<subnetSet><item><subnetId>subnet-1</subnetId><vpcId>vpc-1</vpcId><state>available</state><cidrBlock>10.0.1.0/24</cidrBlock><availabilityZone>eu-central-1a</availabilityZone>\
             <availabilityZoneId>euc1-az2</availabilityZoneId></item></subnetSet>",
        _ => "",
    };
    Some(json!(format!("<{action}Response><{action}Result>{result}</{action}Result>{result}</{action}Response>")))
}

fn azure(objects: &mut Objects) {
    let capabilities = [("vCPUs", "2"), ("MemoryGB", "8"), ("MaxResourceVolumeMB", "16384")].map(|(name, value)| json!({ "name": name, "value": value }));
    let size = json!({ "name": "Standard_D2s_v3", "resourceType": "virtualMachines", "capabilities": capabilities });
    objects.stock("skus", "subscriptions/prod/providers/microsoft.compute/skus/standard_d2s_v3", &size);
    let properties = json!({ "vmId": "web", "hardwareProfile": { "vmSize": "Standard_D2s_v3" } });
    let server = json!({ "id": VIRTUAL_MACHINE, "name": "web", "location": "westus", "properties": properties });
    objects.stock("virtualMachines", &VIRTUAL_MACHINE.trim_start_matches('/').to_ascii_lowercase(), &server);
}

fn google(objects: &mut Objects) {
    const ZONE: &str = "compute/v1/projects/shop/zones/us-east1-b";
    for (region, name, unit, nanos) in [
        ("us-east1", "E2 Instance Core running in South Carolina", "h", 21_811_590),
        ("us-east1", "E2 Instance Ram running in South Carolina", "GiBy.h", 2_923_530),
        ("us-east1", "Storage PD Capacity running in South Carolina", "GiBy.mo", 40_000_000),
        ("us-east1", "External IP Charge on a Standard VM running in South Carolina", "h", 5_000_000),
        ("europe-west3", "Network Inter Zone Data Transfer Out", "GiBy", 10_000_000),
    ] {
        objects.publish_sku("6F81-5844-456A", region, name, unit, &[(0, nanos)]);
    }
    objects.publish_sku("D97E-AB26-5D95", "europe-west3", "Filestore Capacity Regional and Enterprise Frankfurt", "GiBy.mo", &[(0, 450_000_000)]);
    objects.publish_quota("shop", "file.googleapis.com", "EnterpriseStorageGibPerRegion", &[("europe-west3", "4096")]);
    objects.stock("zones", ZONE, &json!({ "status": "UP" }));
    objects.stock("images", "compute/v1/projects/debian-cloud/global/images/family/debian-13", &json!({ "name": "debian-13" }));
    objects.stock("disks", &format!("{ZONE}/disks/data"), &json!({ "name": "data", "id": "7", "type": "zones/us-east1-b/diskTypes/pd-standard", "sizeGb": "10" }));
    for (status, storage) in [("RUNNING", "PERSISTENT"), ("RUNNING", "SCRATCH"), ("TERMINATED", "SCRATCH")] {
        let name = format!("{status}-{storage}").to_ascii_lowercase();
        let disks = [("PERSISTENT", true), (storage, false)].map(|(kind, boot)| json!({ "type": kind, "boot": boot }));
        let server = json!({ "name": name, "id": "7", "status": status, "machineType": "zones/us-east1-b/machineTypes/n2-standard-2", "disks": disks });
        objects.stock("instances", &format!("{ZONE}/instances/{name}"), &server);
    }
}
