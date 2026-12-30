use core::assert_matches;
use core::convert::identity;
use core::error::Error;
use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use async_trait::async_trait;
use axum::http::{Method, StatusCode};
use axum::{Json, Router};
use bollard::models::{ContainerCreateBody, ContainerUpdateBody, VolumeCreateRequest};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::{nebts, nev};
use proptest::prelude::{ProptestConfig, prop_assert_eq};
use proptest::property_test;
use proptest::sample::Index;
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio::runtime::Builder;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana::container::Container;
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::file::ProgramFile;
use zirbana::hosting::{Instance, ResourceKind};
use zirbana::machine::assets::{Disk, DiskKind};
use zirbana::machine::{BootDisk, Capacity, Connection, Identity, Machine, Ssh};
use zirbana::provider::{Admission, aws, azure, digitalocean, google, hostinger, incus, neon};
use zirbana::quantities::{ComputeUnits, Size};
use zirbana::reference::{Address, Adoption, Kind, Origin, Producer, Segment};
use zirbana::resource::connection::Encoding;
use zirbana::{Document, Environment, literal};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Outcome, Reply, Request, Shelf, google_key, online, reply};
use zirbana_certificates::{Authority, Domain, Scope, SubjectName};
use zirbana_costs::rates::Rate;
use zirbana_deployment::accounts::AssetDetails;
use zirbana_deployment::changes::comparison::{Field, Reading};
use zirbana_deployment::continuity::ArchiveError;
use zirbana_deployment::definition::Language;
use zirbana_deployment::definition::disclosure::Kept;
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::development;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::machines::hosts::Provision;
use zirbana_deployment::plan::inventory::Inventory;
use zirbana_deployment::plan::notes::{self, Note};
use zirbana_deployment::plan::report::local::{Effect, guest, stated};
use zirbana_deployment::plan::report::{self, PartialPlan, Plan};
use zirbana_deployment::plan::rollouts::{Contention, Replacement, Rollout, VersionCopies};
use zirbana_deployment::plan::values::State;
use zirbana_deployment::plan::{Intended, Proposal, inspect};
use zirbana_deployment::state::work::certificates::{CertificateRequest, IssuedCertificate, Issuer, KeyMaterial, RenewalSchedule};
use zirbana_deployment::state::work::routes::{self, Publication};
use zirbana_deployment::state::work::sessions::HostAction;
use zirbana_deployment::state::work::{self, Disclosed, Infrastructure, Work};
use zirbana_deployment::{DeploymentError, Failure, FailureClass, SuggestedCall};
use zirbana_docker::projects::plan;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{ContainerSpec, Namespace, Project};
use zirbana_managed_databases::servers::Source;
use zirbana_placement::selection::{self, Role, Selection};
use zirbana_placement::{PlacementConflict, PlanError};
use zirbana_placement_tests::{Backend, backends, changed, deployed, observed, solved};
use zirbana_postgres::PostgresError;
use zirbana_postgres::databases::{self, DatabaseRefusal};
use zirbana_project_tests::decode;
use zirbana_provisioning::graph::{Action, Change, Graph, Interruption, Reason};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{self, Record};
use zirbana_registry::PinnedImage;
use zirbana_reverse_proxy::traefik::RouteState;
use zirbana_state::records::Revision;

use crate::definition::evaluated;
use crate::environments::{Checkout, WithImage, host, served_image};

// --- [FIXTURES] ------------------------------------------------------------------------

const PRODUCTION: &str = r#"{
    "schema": "<version>",
    "backend": "studio",
    "apps": [
        { "id": "app:worker", "source": { "python": { "path": "apps/worker" } } },
        { "id": "app:blog", "source": { "node": { "path": "apps/blog" } }, "resources": { "db": { "postgres": {} } } },
        {
            "id": "app:shop",
            "source": { "node": { "path": "apps/shop" } },
            "resources": { "db": { "postgres": {} } },
            "settings": { "banner": "value withheld", "private": { "secret": {} }, "title": "value withheld" },
            "files": { "/etc/shop/banner": "value withheld" },
            "processes": { "migrate": { "entry": ["npm", "run", "migrate"], "run": "release" }, "web": { "port": 3000 } }
        }
    ],
    "environments": [{
        "id": "environment:production",
        "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "203.0.113.7" } } }],
        "hosted": [{ "digitalocean.postgres": { "region": "nyc3", "size": "db-s-2vcpu-4gb" } }],
        "instances": [{ "id": "instance:main", "service": "postgres" }],
        "containers": [{
            "id": "container:search",
            "image": "busybox:1.37.0",
            "env": { "ACCESS": { "json": { "value": { "object": { "token": "value withheld" } } } }, "TOKEN": "value withheld" },
            "files": { "/etc/search/token": { "content": "value withheld", "owner": "search" } }
        }],
        "overrides": [{ "app": "app:shop", "settings": { "banner": "value withheld" } }]
    }]
}"#;

// --- [IMAGES]

fn search() -> Outcome<PinnedImage> { Ok(PinnedImage::new(&"ghcr.io/acme/search:2".parse()?, format!("sha256:{}", "9".repeat(64)).parse()?)) }

// --- [PLACEMENT]

fn reviewed(chosen: Address, inventory: Inventory) -> Outcome<Plan> {
    let document = decode(PRODUCTION)?;
    let environment = document.environments.first().ok_or("the production environment")?;
    let standing = selection::Change { chosen: Some(nebts!["app:blog".parse()?, "app:worker".parse()?, "container:search".parse()?]), .. };
    let before = changed(&document, environment, standing, observed(environment))?;
    let placement = changed(&document, environment, selection::Change { chosen: Some(nebts![chosen]), .. }, deployed(&before, observed(environment)))?;
    Ok(Plan::named((&document, environment), &placement, &[search()?], inventory, BTreeMap::new()))
}

fn unallocated(folder: &TempDir, project: &str) -> Result<(Capacity, AbortOnDropHandle<impl Sized + use<>>), DeploymentError> {
    let socket = folder.path().join("incus.sock");
    let (cpus, memory) = (NonZero::new(16), "64GiB".parse::<Size>()?);
    let supply = json!({ "cpu": { "architecture": "x86_64", "total": cpus }, "memory": { "total": memory.0, "used": 0 }, "resources": {} });
    let answering = Router::new().fallback(Json(json!({ "type": "sync", "metadata": supply })));
    let peer = AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(&socket)?, answering).into_future()));
    let capacity = Capacity::Incus(incus::Machine {
        endpoint: incus::Endpoint::Unix(socket.to_str().ok_or_else(|| io::Error::other(format!("Incus needs a UTF-8 socket path, got {}", socket.display())))?.parse()?),
        project: project.parse()?,
        cpus,
        memory: Some(memory),
        launch: Some(incus::Launch { image: "debian/13".parse()?, .. }),
        ..
    });
    Ok((capacity, peer))
}

async fn record(checkout: &Checkout, changes: &Graph<Infrastructure>) -> Result<(), DeploymentError> {
    let recorded = checkout.update(|state| {
        changes.changes().filter(|change| change.recorded).try_for_each(|change| {
            let record = state.records.entry(change.address.clone()).or_default();
            record.intend(&change.address, change.action, change.work.clone(), None, None)?;
            record.complete(Outputs::default());
            Ok::<_, DeploymentError>(())
        })
    });
    recorded.await?
}

fn released(version: &str, copies: usize, settings: &Value) -> Outcome<Document> {
    let source = json!({ "image": { "reference": format!("127.0.0.1:1/web@sha256:{}", "0".repeat(64)) } });
    let shop = json!({ "id": "app:shop", "source": source, "env": { "VERSION": version }, "processes": { "web": {} } });
    let web = json!({ "id": "machine:web", "capacity": { "ssh": { "host": "203.0.113.7" } } });
    let mut production = json!({ "id": "environment:production", "machines": [web], "place": [{ "workload": "app:shop/process:web", "replicas": copies }] });
    production.as_object_mut().into_iter().for_each(|production| production.extend(settings.as_object().cloned().unwrap_or_default()));
    Ok(decode(&json!({ "schema": "<version>", "backend": "studio", "apps": [shop], "environments": [production] }).to_string())?)
}

fn taking_over(running: Option<Document>, next: Document) -> Outcome<Plan> {
    let planning = async {
        let folder = TempDir::new_in("/tmp")?;
        let (capacity, _peer) = unallocated(&folder, "studio")?;
        let checkout = Checkout::of(next)?;
        let deployed = |document: Document| {
            let environments = document.environments.into_iter().map(|environment| Environment {
                machines: environment
                    .machines
                    .into_iter()
                    .map(|machine| Machine { capacity: capacity.clone(), connection: Connection { identity: Some(Identity::Agent { key: None, socket: None }), ..machine.connection }, ..machine })
                    .collect(),
                ..environment
            });
            Document { environments: environments.collect(), ..document }
        };
        let plan = async |document: Document| inspect(&Run::new("plan", checkout.host.started), &deployed(document), &checkout.environment, &Apps::new(), &checkout.host, false).await;
        if let Some(running) = running {
            let keyed = serde_path_to_error::deserialize(json!({ "release_key": "sealed with the same key" }))?;
            checkout.update(|state| *state = keyed).await?;
            let before = plan(running).await?.graph.ok_or("the changes of the first release")?;
            record(&checkout, &before.0).await?;
        }
        Ok::<_, Box<dyn Error>>(plan(checkout.document.clone()).await?)
    };
    Builder::new_current_thread().enable_all().build()?.block_on(planning)
}

async fn placed(host: &Host, document: &Document, apps: &Apps) -> Result<Option<(Graph<Infrastructure>, Selection)>, DeploymentError> {
    let plan = inspect(&Run::new("plan", host.started), document, &literal!(Name, "production"), apps, host, false).await?;
    let is_apart = |conflict: &PlacementConflict| matches!(conflict, PlacementConflict::Unreachable { .. } | PlacementConflict::Count { .. });
    let is_separated = |unplaced: &PlanError| matches!(unplaced, PlanError::Conflicts(conflicts) if conflicts.iter().all(is_apart));
    match plan {
        Plan { graph: Some(Kept(changes)), scope: report::Scope::Named { selection, .. }, .. } => Ok(Some((changes, selection))),
        Plan { scope: report::Scope::Named { inventory, .. }, .. } if matches!(&inventory.unscheduled, Some(DeploymentError::Foreign(unplaced)) if unplaced.downcast_ref().is_some_and(is_separated)) =>
            Ok(None),
        unplanned => Err(DeploymentError::reported(FailureClass::Defect, unplanned.to_string())),
    }
}

fn changed_guest<const COUNT: usize>(change: fn(Map<String, Value>) -> zirbana_lima::Change, settings: [(&str, Value); COUNT]) -> Vec<Effect> {
    let settings = settings.map(|(name, value)| (name.to_owned(), value));
    guest(false, Some(&change(settings.into_iter().collect())), &[], &[])
}

// --- [SUPPLIERS]

const OFFICE: &str = "203.0.113.0/24";

#[derive(Debug)]
struct Databases(Shelf);

#[async_trait]
impl Cloud for Databases {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        match request.uri().path() {
            "/" => reply(StatusCode::OK, "198.51.100.9\n"),
            "/v2/databases/options" => reply(
                StatusCode::OK,
                json!({
                    "options": { "pg": { "regions": ["nyc3"], "versions": ["18"], "layouts": [{ "num_nodes": 2, "sizes": ["db-s-2vcpu-4gb"] }] } },
                    "version_availability": { "pg": [] }
                })
                .to_string(),
            ),
            "/v2/catalog/product-groups/pg/skus" => {
                let attributes = [("cpu_type", "Shared"), ("vcpu", "2"), ("memory_gb", "4")].map(|(name, value)| json!({ "name": name, "value": value }));
                let price = json!({ "currency": "USD", "rate": "0.08", "unit": "ITEM_PER_HOUR" });
                reply(StatusCode::OK, json!({ "skus": [{ "sku": "1-DO-PG", "attributes": attributes, "prices": [price] }], "next_page_token": "" }).to_string())
            }
            path if request.method() == Method::PUT && matches!(path.split('/').collect_tuple(), Some(("", "v2", "databases", id, "firewall")) if !id.is_empty()) => reply(StatusCode::FORBIDDEN, "{}"),
            _ => self.0.answer(request).await,
        }
    }

    async fn reset(&self) -> Outcome { self.0.reset().await }
}

#[derive(Debug)]
struct Rds;

#[async_trait]
impl Cloud for Rds {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        if request.uri().path().starts_with("/api/") {
            return Answers(vps_catalog).answer(request).await;
        }
        let form = str::from_utf8(request.body()).unwrap_or_default();
        let Some(action) = form.split('&').find_map(|field| field.strip_prefix("Action=")) else { return reply(StatusCode::OK, r#"{ "PriceList": [] }"#) };
        let result = match action {
            "GetCallerIdentity" => "<Account>123456789012</Account>",
            "DescribeOrderableDBInstanceOptions" =>
                "<OrderableDBInstanceOptions><OrderableDBInstanceOption><EngineVersion>18.1</EngineVersion></OrderableDBInstanceOption></OrderableDBInstanceOptions>",
            "DescribeDBEngineVersions" =>
                "<DBEngineVersions><DBEngineVersion><EngineVersion>18.1</EngineVersion><DBParameterGroupFamily>postgres18</DBParameterGroupFamily>\
                 </DBEngineVersion></DBEngineVersions>",
            "DescribeEngineDefaultParameters" =>
                "<EngineDefaults><Parameters><Parameter><ParameterName>rds.extensions</ParameterName><ParameterValue>hstore,vector</ParameterValue>\
                 </Parameter></Parameters></EngineDefaults>",
            "DescribeVpcs" => {
                let vpc = "<vpcSet><item><vpcId>vpc-1</vpcId><state>available</state><cidrBlock>10.0.0.0/16</cidrBlock><cidrBlockAssociationSet><item><cidrBlock>10.0.0.0/16</cidrBlock>\
                           <cidrBlockState><state>associated</state></cidrBlockState></item></cidrBlockAssociationSet></item></vpcSet>";
                return reply(StatusCode::OK, format!("<{action}Response>{vpc}</{action}Response>"));
            }
            "DescribeSecurityGroups" => {
                let group = "<securityGroupInfo><item><groupId>sg-0</groupId><groupName>default</groupName><vpcId>vpc-1</vpcId></item></securityGroupInfo>";
                return reply(StatusCode::OK, format!("<{action}Response>{group}</{action}Response>"));
            }
            _ => "",
        };
        reply(StatusCode::OK, format!("<{action}Response><{action}Result>{result}</{action}Result></{action}Response>"))
    }
}

#[derive(Debug)]
struct Published(Shelf);

#[async_trait]
impl Cloud for Published {
    async fn answer(&self, request: Request<Bytes>) -> Reply { if request.uri().path().starts_with("/api/") { Answers(vps_catalog).answer(request).await } else { self.0.answer(request).await } }

    async fn reset(&self) -> Outcome { self.0.reset().await }
}

pub(crate) fn supplied(peer: impl Cloud + 'static, run: impl AsyncFnOnce(&Host, Environment) -> Outcome) -> Outcome {
    let home = TempDir::new_in("/tmp")?;
    let host = host(home.path())?;
    let environment = Environment { id: "environment:production".parse()?, .. };
    temp_env::with_vars(["DIGITALOCEAN_TOKEN", "HOSTINGER_API_TOKEN", "SYNC_TOKEN", "ZIRBANA_MACHINE_VPS_KEY"].map(|name| (name, Some("token"))), || {
        online(peer, async |_| run(&host, environment).await)
    })
}

fn declared(environment: Environment) -> Outcome<Document> {
    let document = Document { environments: vec![environment], ..Document::new(literal!(Name, "studio")) };
    Ok(document.compile()?.into_document())
}

async fn planned(host: &Host, environment: Environment) -> Outcome<Plan> {
    let name = environment.id.name().clone();
    let document = declared(environment)?;
    Ok(inspect(&Run::new("plan", host.started), &document, &name, &Apps::new(), host, false).await?)
}

fn publishing(environment: impl FnOnce(Environment) -> Environment, challenge: &str, subdomains: &[&str], run: impl AsyncFnOnce(Checkout) -> Outcome) -> Outcome {
    let capacity = json!({ "hostinger.vps": { "plan": "kvm-2", "dataCenter": 9, "order": { "price": "kvm-2-usd-1m", "template": 1 } } });
    let production = json!({
        "id": "environment:production",
        "zone": { "cloudflare.zone": { "id": "zone:example.com" } },
        "machines": [{ "id": "machine:vps", "capacity": capacity }],
        "ingress": { "entrances": "machine:vps", "certificates": { "email": "ops@example.com", "challenge": challenge } },
        "containers": [{ "id": "container:page", "image": served_image("page"), "port": 8080 }],
        "routes": subdomains.iter().map(|subdomain| json!({ "target": "container:page", "subdomain": subdomain })).collect::<Value>()
    });
    let document = decode(&json!({ "schema": "<version>", "backend": "studio", "environments": [production] }).to_string())?;
    let production = document.environments.into_iter().next().map(environment).ok_or("the environment")?;
    let zone = Shelf::cloudflare(|objects| objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": "example.com" })));
    temp_env::with_var("CLOUDFLARE_API_TOKEN", Some("token"), || supplied(WithImage(Published(zone)), async |_, _| run(Checkout::of(declared(production)?)?).await))
}

pub(crate) fn certified(name: &str) -> Outcome<Record<Infrastructure>> {
    let (at, names) = (Timestamp::now(), nebts![name.parse::<SubjectName>()?]);
    let validity = at..=at + SignedDuration::from_hours(90 * 24);
    let certificate = Authority::new("ca", nebts![Scope::from("example.com".parse::<Domain>()?)], &validity)?.issue(&names, &validity)?;
    let work = CertificateRequest { issuer: Issuer::Public { directory: "https://ca.example/directory".to_owned(), profile: None } };
    let issued = IssuedCertificate { names, fingerprint: certificate.fingerprint(), expires: *certificate.validity.end() };
    let outputs = Outputs::new(work::Outputs::Certificate(issued)).with_secrets(work::Secrets::Certificate(KeyMaterial::Issued(certificate)));
    let outcome = Some(record::Outcome { at, result: Ok(outputs) });
    Ok(Record { current: Some(record::Request { id: Uuid::new_v4(), at, action: Action::Create, work: work.into(), basis: None, outcome, .. }), .. })
}

pub(crate) fn vps_catalog(request: &Request<Bytes>) -> Option<Value> {
    let price = json!({ "id": "kvm-2-usd-1m", "currency": "USD", "price": 1099, "first_period_price": 1099, "period": 1, "period_unit": "month" });
    match request.uri().path() {
        "/api/billing/v1/catalog" => Some(json!([{ "id": "kvm-2", "name": "KVM 2", "category": "VPS", "prices": [price], "metadata": { "cpus": "2", "memory": "8192", "disk_space": "102400" } }])),
        "/api/vps/v1/data-centers" => Some(json!([{ "id": 9, "name": "phx", "location": "us", "city": "Phoenix", "continent": "North America" }])),
        "/api/vps/v1/virtual-machines" => Some(json!([])),
        _ => None,
    }
}

fn azure_server(request: &Request<Bytes>) -> Option<Value> {
    const WEB: &str = "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/virtualMachines/web";
    let view = json!({ "statuses": [{ "code": "ProvisioningState/succeeded" }, { "code": "PowerState/running" }] });
    let properties = json!({ "vmId": "web", "provisioningState": "Succeeded", "hardwareProfile": { "vmSize": "Standard_D2s_v3" }, "storageProfile": { "osDisk": {} }, "instanceView": view });
    match request.uri().path() {
        WEB => Some(json!({ "id": WEB, "name": "web", "location": "westus", "properties": properties })),
        "/subscriptions/prod/providers/Microsoft.Compute/skus" => {
            let capabilities = [("vCPUs", "2"), ("MemoryGB", "8"), ("MaxResourceVolumeMB", "16384")].map(|(name, value)| json!({ "name": name, "value": value }));
            Some(json!({ "value": [{ "name": "Standard_D2s_v3", "resourceType": "virtualMachines", "capabilities": capabilities }] }))
        }
        _ => None,
    }
}

fn volumes(request: &Request<Bytes>) -> Option<Value> {
    match request.uri().path() {
        "/v2/account" => Some(json!({ "account": { "status": "active", "team": { "uuid": "1" } } })),
        "/v2/account/resource_limits" => Some(json!({ "resource_limits": [
            { "product": "volume", "resource": "volume_count", "limit": "2", "unit": "count" },
            { "product": "volume", "resource": "volume_global_capacity_bytes", "limit": "17592186044416", "unit": "bytes" }
        ] })),
        "/v2/volumes" => Some(json!({ "volumes": [{ "id": "logs", "name": "logs", "size_gigabytes": 10, "region": { "slug": "nyc3" } }] })),
        "/v2/catalog/product-groups/volume-volumes/skus" => {
            let price = json!({ "currency": "USD", "unit": "GIB_PER_HOUR", "rate": "0.00015", "monthly_cap": "0.10" });
            Some(json!({ "skus": [{ "sku": "volume", "attributes": [], "prices": [price] }], "next_page_token": "" }))
        }
        _ => None,
    }
}

fn disk(request: &Request<Bytes>) -> Option<Value> {
    const DATA: &str = "projects/shop/zones/us-east1-b/disks/data";
    let kind = "projects/shop/zones/us-east1-b/diskTypes/pd-standard";
    let is_asked = request.uri().path().strip_prefix("/compute/v1/") == Some(DATA);
    is_asked.then(|| json!({ "name": "data", "id": "7", "selfLink": DATA, "zone": "zones/us-east1-b", "type": kind, "status": "READY", "sizeGb": "10" }))
}

fn instances(request: &Request<Bytes>) -> Option<Value> {
    let path = request.uri().path().strip_prefix("/compute/v1/")?;
    let name = path.strip_prefix("projects/shop/zones/us-east1-b/instances/")?;
    let (status, storage) = name.split_once('-')?;
    let disks = [("persistent", true), (storage, false)].map(|(kind, boot)| json!({ "type": kind.to_uppercase(), "boot": boot }));
    let kind = "zones/us-east1-b/machineTypes/n2-standard-2";
    Some(json!({ "name": name, "id": "7", "selfLink": path, "zone": "zones/us-east1-b", "machineType": kind, "status": status.to_uppercase(), "disks": disks }))
}

fn compute_engine(request: &Request<Bytes>) -> Option<Value> {
    let meter = |(name, unit, nanos): (&str, &str, u32)| {
        let rate = json!({ "startUsageAmount": 0, "unitPrice": { "currencyCode": "USD", "units": "0", "nanos": nanos } });
        json!({
            "skuId": name, "description": format!("{name} running in South Carolina"), "category": { "usageType": "OnDemand" }, "serviceRegions": ["us-east1"],
            "pricingInfo": [{ "pricingExpression": { "usageUnit": unit, "tieredRates": [rate] } }]
        })
    };
    match request.uri().path() {
        "/compute/v1/projects/shop/zones/us-east1-b" => Some(json!({ "status": "UP" })),
        "/compute/v1/projects/shop/zones/us-east1-b/machineTypes/e2-small" => Some(json!({ "name": "e2-small", "guestCpus": 2, "memoryMb": 2_048, "isSharedCpu": true })),
        "/v1/services/6F81-5844-456A/skus" => {
            let machine = [("E2 Instance Core", "h", 21_811_590), ("E2 Instance Ram", "GiBy.h", 2_923_530)];
            let meters = [("Storage PD Capacity", "GiBy.mo", 40_000_000), ("External IP Charge on a Standard VM", "h", 5_000_000)].into_iter().chain(machine);
            Some(json!({ "skus": meters.map(meter).collect::<Value>() }))
        }
        "/compute/v1/projects/debian-cloud/global/images/family/debian-13" => Some(json!({ "name": "debian-13", "diskSizeGb": "10" })),
        path => path.ends_with("/instances").then(|| json!({ "items": [] })),
    }
}

fn misplaced(failure: &DeploymentError) -> Option<&Path> {
    match failure {
        DeploymentError::Shared(source) => misplaced(source),
        DeploymentError::Postgres(deref!(PostgresError::Database(DatabaseRefusal { reason: databases::Refusal::SchemaFile { path }, .. }))) => Some(path),
        _ => None,
    }
}

fn printed_total(plan: &Plan) -> String { plan.to_string().lines().find_map(|line| line.strip_prefix("total cost: ")).unwrap_or_default().to_owned() }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REVIEW]

#[rstest]
#[case::unrelated("app:shop", false)]
#[case::selected("app:worker", true)]
fn a_missing_entry_blocks_only_the_plan_that_deploys_its_app(#[case] chosen: Address, #[case] partial: bool) -> Outcome {
    let plan = reviewed(chosen, Inventory::default())?;
    let worker = plan.applications.get(&literal!(Name, "worker")).ok_or("running worker")?;
    let web = worker.processes.get(&literal!(Name, "web")).ok_or("worker process")?;
    let missing = Subject::Declared("app:worker/process:web".parse()?);
    assert_matches!(&web.unavailable, Some(PlanError::Unconnected { subject, .. }) if subject.as_ref() == &missing);
    assert_eq!(plan.is_partial(), partial, "{plan}");
    Ok(())
}

#[test]
fn a_plan_withholds_typed_text() -> Outcome {
    let plan = reviewed("app:shop".parse()?, Inventory::default())?;
    let disclosed = format!("{plan}{plan:?}{}", serde_json::to_string(&plan)?);
    assert!(!disclosed.contains("value withheld"), "{disclosed}");
    Ok(())
}

#[test]
fn a_plan_tells_a_known_value_from_a_private_one_and_one_a_new_server_has_yet_to_issue() -> Outcome {
    let order = hostinger::Order { price: "kvm-2-usd-1m".parse()?, template: NonZero::<u64>::MIN, .. };
    let capacity = Capacity::Hostinger(hostinger::Vps { plan: "kvm-2".parse()?, data_center: NonZero::new(9), order: Some(order), .. });
    let vps = Machine { id: "machine:vps".parse()?, capacity, .. };
    let env = json!({
        "HOST": { "output": { "from": "machine:vps", "field": "host" } },
        "MODE": "value withheld",
        "RETRIES": 3,
        "TOKEN": { "secret": { "name": "SYNC_TOKEN" } }
    });
    let token = json!({ "/etc/sync/token": { "secret": { "name": "SYNC_TOKEN" } } });
    let daemon = serde_path_to_error::deserialize(json!({ "id": "daemon:sync", "command": ["/bin/sync"], "env": env, "files": token }))?;
    supplied(Answers(vps_catalog), async |host, environment| {
        let plan = planned(host, Environment { machines: vec![vps], daemons: vec![daemon], ..environment }).await?;
        let inputs = plan.inputs.get(&"daemon:sync".parse()?).ok_or("the variables of the daemon")?;
        let states = inputs.variables.iter().chain(&inputs.files).map(|(name, input)| (name.as_str(), input.description.encoding, input.state.clone())).collect::<Vec<_>>();
        let needs = BTreeMap::from([(Producer::Declared("machine:vps".parse()?), BTreeSet::from(["address".to_owned()]))]);
        let expected = [
            ("HOST", Encoding::Text, State::Pending { needs }),
            ("MODE", Encoding::Text, State::Known { value: None }),
            ("RETRIES", Encoding::Integer, State::Known { value: Some(3.into()) }),
            ("TOKEN", Encoding::Secret, State::Private),
            ("/etc/sync/token", Encoding::Secret, State::Private),
        ];
        assert_eq!(states, expected, "{plan}");
        let shown = format!("{plan}{}", serde_json::to_string(&plan)?);
        assert_eq!(["value withheld", "/etc/sync/token"].map(|text| shown.contains(text)), [false, true], "{plan}");
        Ok(())
    })
}

#[test]
fn unscheduled_definition_failures_keep_their_source_positions() -> Outcome {
    let root = TempDir::new_in("/tmp")?;
    let host = host(root.path())?;
    let file = Language::TypeScript.file();
    fs_err::write(
        root.path().join(file),
        r#"import { backend, environment, machine, ssh, volume } from "zirbana";
const data = volume("data");
const logs = volume("logs");
const staging = environment("staging", machine("preview", ssh({ host: "203.0.113.7" })), volume("data"), volume("logs"));
export default backend("studio", staging, environment("production", machine("main", ssh({ host: "203.0.113.8" })), data, logs));
"#,
    )?;
    let definition = evaluated(&host)?;
    let document = definition.document();
    let environment = document.environment(&literal!(Name, "production")).ok_or("production")?;
    let placement = solved(document, environment, observed(environment))?;
    let related = Box::new([Site::from(Subject::Declared("volume:logs".parse()?))]);
    let refusal = Refusal { related, ..Site::from(Subject::Declared("volume:data".parse()?)).refuse("insufficient space") };
    let mut inventory = Inventory::default();
    inventory.unscheduled = Some(DeploymentError::Refused { refusals: nev![refusal], environment: None });
    let plan = Plan::named((document, environment), &placement, &[], inventory, BTreeMap::new());
    let error = definition.with_source(PartialPlan(Box::new(plan)).into());
    let failure = Failure::from_error(&error, None);
    let [diagnostic] = failure.diagnostics.as_array::<1>().ok_or_else(|| format!("{failure:?}"))?;
    let primary = diagnostic.position.as_ref().ok_or("data volume declaration")?;
    let positions = iter::once(primary).chain(&diagnostic.related).map(|at| (Path::new(&at.file), at.line.get())).collect::<Vec<_>>();
    assert_eq!(positions, [(Path::new(file), 2), (Path::new(file), 3)], "{diagnostic:?}");
    Ok(())
}

#[test]
fn a_partial_plan_advises_the_recovery_of_the_failure_that_has_one() -> Outcome {
    let mut unread = Inventory::default();
    unread.failures.extend([DeploymentError::reported(FailureClass::Unavailable, "no answer"), ArchiveError::Incomplete.into()]);
    let plan = reviewed("app:shop".parse()?, unread)?;
    assert_matches!(
        (plan.is_partial(), DeploymentError::from(PartialPlan(Box::new(plan))).advice()),
        (true, Some(SuggestedCall::BackupList(arguments))) if arguments.environment == literal!(Name, "production")
    );
    Ok(())
}

// --- [DATABASE_ACCESS]

#[test]
fn a_file_at_the_path_of_a_certificate_authority_is_refused_where_it_is_declared() -> Outcome {
    let postgres = digitalocean::Postgres { region: "nyc3".parse()?, size: "db-s-2vcpu-4gb".parse()?, .. };
    let database = Instance { service: ResourceKind::Postgres, id: "instance:main".parse()?, hosted: Some(postgres.into()), .. };
    let files = ["/etc/ssl/authorities/main.pem", "/etc/ssl/main.pem"].map(|path| Ok((path.parse()?, ProgramFile { content: "x".into(), .. })));
    let search = Container { files: files.into_iter().collect::<Outcome<_>>()?, ..Container::new("container:search".parse()?, "busybox:1.37.0".parse()?) };
    let web = Machine { id: "machine:web".parse()?, capacity: Capacity::Ssh(Ssh { host: "127.0.0.1".parse()?, port: Some(NonZero::<u16>::MIN), .. }), .. };
    let peer = Databases(Shelf::digitalocean(|objects| objects.publish("databases", &json!({ "status": "online" }))));
    supplied(peer, async |host, environment| {
        let plan = planned(host, Environment { machines: vec![web], instances: vec![database], containers: vec![search], ..environment }).await?;
        let failures = plan.inventory().ok_or("inventory")?.failures.iter();
        let refusals = failures.filter_map(|failure| if let DeploymentError::Refused { refusals, .. } = failure { Some(refusals) } else { None });
        let refused = refusals.flatten().map(|refusal| refusal.at.clone()).collect_vec();
        assert_eq!(refused, [Site::from(Subject::Declared("container:search".parse()?)).keys(&["files", "/etc/ssl/authorities/main.pem"])], "{plan}");
        Ok(())
    })
}

#[rstest]
#[case::empty(&[], Some(["198.51.100.9/32"].as_slice()))]
#[case::runner(&[OFFICE, "runner"], Some(["198.51.100.9/32", OFFICE].as_slice()))]
#[case::public(&[OFFICE, "0.0.0.0/0"], Some(["0.0.0.0/0"].as_slice()))]
#[case::unchanged(&[OFFICE], None)]
#[case::replaced(&["198.18.0.0/15"], Some(["198.18.0.0/15"].as_slice()))]
fn database_admission_distinguishes_declaration_edits_from_drift_after_denied_access(#[case] requested: &[&str], #[case] expected: Option<&[&str]>) -> Outcome {
    let instance = Instance { service: ResourceKind::Postgres, id: "instance:main".parse()?, major: NonZero::new(18), .. };
    let owner = Address::from(&instance.id);
    let address = owner.child(Segment::Runtime);
    let hosting = |admits: &[&str], environment: Environment| -> Outcome<Environment> {
        let admits = serde_path_to_error::deserialize::<_, Vec<Admission>>(json!(admits))?;
        let postgres = digitalocean::Postgres { region: "nyc3".parse()?, size: "db-s-2vcpu-4gb".parse()?, admits, .. };
        let database = Instance { hosted: Some(postgres.into()), ..instance.clone() };
        Ok(Environment { instances: vec![database], ..environment })
    };
    let before = [OFFICE];
    let peer = Databases(Shelf::digitalocean(|objects| {
        let connection = json!({ "host": "db.example.com", "port": 25_060, "user": "doadmin", "password": "secret", "database": "defaultdb" });
        objects.publish("databases", &json!({ "status": "online", "connection": connection }));
        objects.publish("ca", &json!({ "certificate": "YXV0aG9yaXR5" }));
    }));
    supplied(peer, async |host, environment| {
        let document = declared(hosting(&before, environment.clone())?)?;
        let run = Run::new("plan", host.started);
        let intended = Intended::read(&run, &document, environment.id.name(), host).await?;
        let proposal = Proposal::prepare(&run, &intended, &Apps::new(), host).await?;
        let outcome = Box::pin(proposal.apply(&Run::new("apply", Timestamp::now()))).await?.outcome;
        let errors = outcome.into_errors().collect::<Vec<_>>();
        assert_matches!(errors.as_slice(), [DeploymentError::At { subject: Subject::Declared(failed), source: deref!(DeploymentError::Provider(error)) }]
            if failed == &owner && error.status() == Some(StatusCode::FORBIDDEN));
        let plan = planned(host, hosting(requested, environment)?).await?;
        let graph = plan.changes.as_ref().ok_or("database plan")?;
        let server = graph.iter().find(|change| change.address == address).ok_or("database runtime")?;
        let drift = plan.drift.as_ref().ok_or("database observations")?;
        let field = "admits";
        let changes = drift.differences.iter().filter(|change| change.address == address).flat_map(|change| &change.fields).filter(|reading| reading.name == field);
        let ranges = |ranges: &[&str]| -> Outcome<Reading> {
            let sources = ranges.iter().map(|range| range.parse().map(Source::Network)).collect::<Result<BTreeSet<_>, _>>()?;
            Ok(Reading::Value(serde_json::to_value(sources)?))
        };
        let difference = expected
            .map(|accepted| -> Outcome<Field> {
                let recorded = ranges(&before)?;
                Ok(Field { name: field.to_owned(), declared: ranges(accepted)?, observed: recorded.clone(), recorded })
            })
            .transpose()?;
        assert_eq!(changes.cloned().collect_vec(), difference.as_slice(), "{plan}");
        assert_eq!((server.action, drift.is_drifted()), (expected.map_or(Action::Keep, |_| Action::Update), false), "{plan}");
        Ok(())
    })
}

#[rstest]
#[case::every_address(None, false)]
#[case::one_range(Some(OFFICE), true)]
fn a_plan_is_held_back_by_addresses_the_organization_cannot_restrict_at_neon(#[case] admitted: Option<&str>, #[case] is_held_back: bool) -> Outcome {
    let size = neon::Autoscaling { min: ComputeUnits::try_from(0.25)?, max: ComputeUnits::try_from(2.0)? };
    let admits = admitted.map(|range| range.parse().map(|range| vec![Admission::Range(range)])).transpose()?;
    let postgres = neon::Postgres { region: "aws-eu-central-1".parse()?, size, admits, .. };
    let database = Instance { service: ResourceKind::Postgres, id: "instance:main".parse()?, hosted: Some(postgres.into()), .. };
    temp_env::with_vars([("NEON_API_KEY", Some("token"))], || {
        supplied(Shelf::neon(|_| ()), async |host, environment| {
            let plan = planned(host, Environment { instances: vec![database], ..environment }).await?;
            assert_eq!(plan.is_partial(), is_held_back, "{plan}");
            Ok(())
        })
    })
}

#[rstest]
#[case::in_the_default_group(&[], notes::Admission::DefaultSecurityGroup)]
#[case::in_a_group_of_its_own(
    &["sg-0a1b2c3d"],
    notes::Admission::Listed { sources: [Source::SecurityGroup("sg-0a1b2c3d".to_owned())].into(), awaited: BTreeSet::new(), removed: BTreeSet::new(), adopts: false }
)]
fn a_plan_says_who_reaches_a_new_rds_server(#[case] groups: &[&str], #[case] admission: notes::Admission) -> Outcome {
    let security_groups = groups.iter().map(|group| group.parse()).collect::<Result<_, _>>()?;
    let postgres = aws::Rds { region: "us-east-1".parse()?, class: "db.t4g.micro".parse()?, security_groups, .. };
    let database = Instance { service: ResourceKind::Postgres, id: "instance:main".parse()?, major: NonZero::new(18), hosted: Some(postgres.into()), .. };
    temp_env::with_vars([("AWS_ACCESS_KEY_ID", Some("trial")), ("AWS_SECRET_ACCESS_KEY", Some("trial"))], || {
        supplied(Rds, async |host, environment| {
            let plan = planned(host, Environment { instances: vec![database], ..environment }).await?;
            assert!(plan.notes().contains(&Note::Admission { server: "instance:main".parse()?, admission }), "{plan}");
            Ok(())
        })
    })
}

#[rstest]
#[case::by_the_ranges_it_declares(&["203.0.113.0/24", "2001:db8::/32"], Some("203.0.113.0/24"))]
#[case::not_without_a_range(&[], None)]
fn a_new_hosted_server_admits_a_cluster(#[case] egress: &[&str], #[case] admitted: Option<&str>) -> Outcome {
    let shop = json!({ "id": "app:shop", "source": { "node": { "path": "apps/shop" } }, "resources": { "db": { "postgres": {} } } });
    let database = json!({ "id": "instance:main", "service": "postgres", "major": 18, "hosted": { "digitalocean.postgres": { "region": "nyc3", "size": "db-s-2vcpu-4gb" } } });
    let cluster = json!({ "id": "cluster:east", "distribution": { "kubernetes": { "egress": egress } } });
    let place = json!([{ "workload": "app:shop", "on": "cluster:east" }]);
    let production = json!({ "id": "environment:production", "clusters": [cluster], "instances": [database], "place": place });
    let document = decode(&json!({ "schema": "<version>", "backend": "studio", "apps": [shop], "environments": [production] }).to_string())?;
    let sources = admitted.map(|range| range.parse().map(Source::Network)).transpose()?;
    supplied(Databases(Shelf::digitalocean(|_| ())), async |host, environment| {
        let plan = inspect(&Run::new("plan", host.started), &document, environment.id.name(), &Apps::new(), host, false).await?;
        let listed = sources.map(|source| notes::Admission::Listed { sources: [source].into(), awaited: BTreeSet::new(), removed: BTreeSet::new(), adopts: false });
        let got = plan.notes().iter().find_map(|note| if let Note::Admission { admission, .. } = note { Some(admission.clone()) } else { None });
        assert_eq!((got, plan.to_string().contains("declares no `egress`")), (listed, admitted.is_none()), "{plan}");
        Ok(())
    })
}

// --- [TRAFFIC]

#[rstest]
#[case::public(true)]
#[case::private(false)]
fn a_plan_says_that_no_route_leads_to_a_public_bucket(#[case] public: bool) -> Outcome {
    let shop = json!({ "id": "app:shop", "source": { "node": { "path": "apps/shop" } }, "resources": { "media": { "bucket": { "public": public } } } });
    let capacity = json!({ "hostinger.vps": { "plan": "kvm-2", "dataCenter": 9, "order": { "price": "kvm-2-usd-1m", "template": 1 } } });
    let production = json!({ "id": "environment:production", "machines": [{ "id": "machine:vps", "capacity": capacity }] });
    let document = decode(&json!({ "schema": "<version>", "backend": "studio", "apps": [shop], "environments": [production] }).to_string())?;
    supplied(Answers(vps_catalog), async |host, environment| {
        let plan = inspect(&Run::new("plan", host.started), &document, environment.id.name(), &Apps::new(), host, false).await?;
        let unrouted = plan.notes().iter().filter(|note| matches!(note, Note::UnroutedBucket { .. })).cloned().collect_vec();
        let named = Note::UnroutedBucket { bucket: "app:shop/bucket:media".parse()?, machine: "machine:vps".parse()? };
        assert_eq!(unrouted, public.then_some(named).as_slice(), "{plan}");
        Ok(())
    })
}

#[rstest]
#[case::on_one_machine(&["vps"], json!({}), true)]
#[case::on_two_machines(&["vps", "box"], json!({}), false)]
#[case::with_a_registry(&["vps"], json!({ "registry": "127.0.0.1:1/shop" }), false)]
fn a_plan_names_the_built_apps_whose_images_a_lost_machine_takes_along(#[case] machines: &[&str], #[case] settings: Value, #[case] is_alone: bool) -> Outcome {
    let shop = json!({ "id": "app:shop", "source": { "dockerfile": { "path": "apps/shop/Dockerfile" } }, "processes": { "web": {} } });
    let capacity = json!({ "hostinger.vps": { "plan": "kvm-2", "dataCenter": 9, "order": { "price": "kvm-2-usd-1m", "template": 1 } } });
    let machines = machines.iter().map(|name| json!({ "id": format!("machine:{name}"), "capacity": capacity, "connection": { "identity": { "sshAgent": {} } } })).collect_vec();
    let mut production = json!({ "id": "environment:production", "machines": machines, "place": [{ "workload": "app:shop/process:web", "replicas": "each" }] });
    production.as_object_mut().into_iter().for_each(|production| production.extend(settings.as_object().cloned().unwrap_or_default()));
    let document = decode(&json!({ "schema": "<version>", "backend": "studio", "apps": [shop], "environments": [production] }).to_string())?;
    supplied(Answers(vps_catalog), async |host, environment| {
        let plan = inspect(&Run::new("plan", host.started), &document, environment.id.name(), &Apps::new(), host, false).await?;
        let unsaved = plan.notes().iter().filter(|note| matches!(note, Note::UnsavedImages { .. })).cloned().collect_vec();
        let named = Note::UnsavedImages { machine: "machine:vps".parse()?, apps: BTreeSet::from(["app:shop".parse()?]) };
        assert_eq!(unsaved, is_alone.then_some(named).as_slice(), "{plan}");
        Ok(())
    })
}

#[test]
fn a_plan_says_that_a_machine_answers_what_its_own_security_groups_admit() -> Outcome {
    let machine = |id: &str, groups: &[&str]| {
        let launch = json!({ "ami": "ami-1", "securityGroups": groups });
        json!({ "id": id, "capacity": { "aws.ec2": { "region": "us-east-1", "instanceType": "t3.small", "launch": launch } }, "connection": { "user": "ubuntu" } })
    };
    let subnet = json!({ "cidr": "10.0.0.0/24", "location": "us-east-1a", "machines": ["machine:db", "machine:web"] });
    let network = json!({
        "id": "network:main", "provider": { "aws.vpc": { "region": "us-east-1" } }, "blocks": ["10.0.0.0/16"], "operators": ["203.0.113.7/32"], "subnets": [subnet]
    });
    let production = json!({ "id": "environment:production", "machines": [machine("machine:db", &[]), machine("machine:web", &["sg-1"])], "networks": [network] });
    let document = decode(&json!({ "schema": "<version>", "backend": "studio", "environments": [production] }).to_string())?;
    temp_env::with_vars([("AWS_ACCESS_KEY_ID", Some("trial")), ("AWS_SECRET_ACCESS_KEY", Some("trial"))], || {
        supplied(Rds, async |host, environment| {
            let printed = inspect(&Run::new("plan", host.started), &document, environment.id.name(), &Apps::new(), host, false).await?.to_string();
            let guarded = ["db", "web"].map(|name| printed.contains(&format!("  {name} answers what sg-1 admits")));
            assert_eq!(guarded, [false, true], "{printed}");
            Ok(())
        })
    })
}

// --- [ROLLOUTS]

#[rstest]
#[case::without_a_declaration(json!({}), 2, &[(1.0, 2, 2)], &[])]
#[case::in_steps(json!({ "steps": [0.1, 0.5] }), 10, &[(0.1, 1, 10), (0.5, 5, 10), (1.0, 10, 10)], &[])]
#[case::in_steps_of_one_copy(json!({ "steps": [0.1] }), 1, &[(0.1, 1, 1), (1.0, 1, 1)], &[])]
#[case::without_a_copy_beside_the_former_one(json!({ "surge": 0 }), 1, &[(1.0, 1, 0)], &[Contention::Surge])]
fn a_plan_lists_the_copies_of_each_step(#[case] rollout: Value, #[case] copies: usize, #[case] steps: &[(f64, usize, usize)], #[case] contentions: &[Contention]) -> Outcome {
    let settings = json!({ "overrides": [{ "app": "app:shop", "rollout": rollout }] });
    let plan = taking_over(Some(released("1", copies, &settings)?), released("2", copies, &settings)?)?;
    let Some(Rollout::Replacement(Replacement { steps: listed, interrupted, .. })) = plan.rollouts.get(&literal!(Name, "shop")) else { return Err(plan.to_string().into()) };
    let web = literal!(Name, "web");
    let listed = listed.iter().map(|step| (f64::from(step.weight), step.copies.get(&web).copied())).collect_vec();
    assert_eq!(listed, steps.iter().map(|&(weight, candidate, stable)| (weight, Some(VersionCopies { candidate, stable }))).collect_vec(), "{plan}");
    assert_eq!(interrupted.values().flatten().collect_vec(), contentions.iter().collect_vec(), "{plan}");
    Ok(())
}

#[rstest]
#[case::of_the_first_release(None, 2, json!({}), Some(Rollout::First { copies: [(literal!(Name, "web"), 2)].into() }))]
#[case::for_another_number_of_copies(Some(2), 3, json!({}), None)]
#[case::for_another_way_to_release(Some(2), 2, json!({ "overrides": [{ "app": "app:shop", "rollout": { "steps": [0.5] } }] }), None)]
fn a_release_without_a_copy_to_replace_has_no_steps(#[case] running: Option<usize>, #[case] copies: usize, #[case] settings: Value, #[case] rollout: Option<Rollout>) -> Outcome {
    let running = running.map(|copies| released("1", copies, &json!({}))).transpose()?;
    let plan = taking_over(running, released("1", copies, &settings)?)?;
    assert_eq!(plan.rollouts.get(&literal!(Name, "shop")), rollout.as_ref(), "{plan}");
    Ok(())
}

// --- [VOLUMES]

#[rstest]
#[case::by_number("1000", false)]
#[case::by_the_numbers_of_user_and_group("1000:1001", false)]
#[case::by_name("www-data", true)]
#[case::with_a_group_by_name("1000:staff", true)]
fn a_plan_refuses_an_owner_of_a_volume_whose_number_each_image_decides(#[case] owner: &str, #[case] is_refused: bool) -> Outcome {
    let reader = json!({ "id": "container:reader", "image": format!("127.0.0.1:1/reader@sha256:{}", "0".repeat(64)), "mounts": { "/files": "volume:files" } });
    let settings = json!({ "volumes": [{ "id": "volume:files", "owner": owner, "mode": "0770" }], "containers": [reader] });
    let plan = taking_over(None, released("1", 1, &settings)?)?;
    let files = "volume:files".parse::<Address>()?;
    let failures = plan.inventory().ok_or("inventory")?.failures.iter();
    let refused = failures.filter(|failure| matches!(failure, DeploymentError::Resource { address, .. } if **address == files)).count();
    assert_eq!(refused, usize::from(is_refused), "{plan}");
    Ok(())
}

// --- [ORDERS]

#[rstest]
#[case::that_rds_lists("vector", false)]
#[case::that_rds_lacks("age", true)]
fn a_new_rds_server_is_refused_only_for_an_extension(#[case] extension: &str, #[case] is_refused: bool) -> Outcome {
    let shop = json!({ "id": "app:shop", "source": { "node": { "path": "apps/shop" } }, "resources": { "db": { "postgres": { "extensions": [extension] } } } });
    let database = json!({ "id": "instance:main", "service": "postgres", "major": 18, "hosted": { "aws.rds": { "region": "us-east-1", "class": "db.t4g.micro" } } });
    let capacity = json!({ "hostinger.vps": { "plan": "kvm-2", "dataCenter": 9, "order": { "price": "kvm-2-usd-1m", "template": 1 } } });
    let production = json!({ "id": "environment:production", "machines": [{ "id": "machine:vps", "capacity": capacity }], "instances": [database] });
    let document = decode(&json!({ "schema": "<version>", "backend": "studio", "apps": [shop], "environments": [production] }).to_string())?;
    temp_env::with_vars([("AWS_ACCESS_KEY_ID", Some("trial")), ("AWS_SECRET_ACCESS_KEY", Some("trial"))], || {
        supplied(Rds, async |host, environment| {
            let plan = inspect(&Run::new("plan", host.started), &document, environment.id.name(), &Apps::new(), host, false).await?;
            let is_admitted = plan.notes().contains(&Note::Admission { server: "instance:main".parse()?, admission: notes::Admission::DefaultSecurityGroup });
            assert_eq!((plan.to_string().contains(&format!("PostgreSQL 18 with `{extension}`")), is_admitted), (is_refused, !is_refused), "{plan}");
            Ok(())
        })
    })
}

#[test]
fn a_plan_says_that_another_size_empties_the_temporary_disk_of_a_server() -> Outcome {
    let origin = Origin::Adopt(Adoption { id: "/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/virtualMachines/web".to_owned(), .. });
    let capacity = Capacity::Azure(azure::VirtualMachine { subscription: "prod".parse()?, region: "westus".parse()?, size: "Standard_D4s_v3".parse()?, .. });
    let web = Machine { id: "machine:web".parse()?, capacity, origin, .. };
    temp_env::with_vars([("AZURE_ACCESS_TOKEN", Some("token")), ("AZURE_AUTHORITY_HOST", Some("login.microsoftonline.com"))], || {
        supplied(Answers(azure_server), async |host, environment| {
            let plan = planned(host, Environment { machines: vec![web], ..environment }).await?;
            let provision = plan.inventory().and_then(|inventory| inventory.machines.get(&literal!(Name, "web"))?.provision);
            assert_eq!(provision, Some(Provision::Resize), "{plan}");
            assert!(plan.notes().contains(&Note::EmptiedDisk { machine: "machine:web".parse()? }), "{plan}");
            Ok(())
        })
    })
}

#[rstest]
#[case::the_environment_declares(None, &[Action::Create])]
#[case::a_pool_may_order_later(Some("machine-pool:burst"), &[])]
fn an_apply_orders_a_server_that(#[case] pool: Option<&str>, #[case] orders: &[Action]) -> Outcome {
    let order = hostinger::Order { price: "kvm-2-usd-1m".parse()?, template: NonZero::<u64>::MIN, .. };
    let capacity = Capacity::Hostinger(hostinger::Vps { plan: "kvm-2".parse()?, data_center: NonZero::new(9), order: Some(order), .. });
    let vps = Machine { id: "machine:vps".parse()?, capacity, pool: pool.map(str::parse).transpose()?, .. };
    supplied(Answers(vps_catalog), async |host, environment| {
        let address = Address::from(&vps.id);
        let plan = planned(host, Environment { machines: vec![vps], ..environment }).await?;
        let graph = plan.changes.as_ref().ok_or_else(|| plan.to_string())?;
        let ordered = graph.changes().filter(|change| change.address == address).map(|change| change.action).collect::<Vec<_>>();
        assert_eq!(ordered, orders, "{plan}");
        Ok(())
    })
}

#[test]
fn what_a_supplier_does_not_report_holds_no_order_back() -> Outcome {
    let order = hostinger::Order { price: "kvm-2-usd-1m".parse()?, template: NonZero::<u64>::MIN, .. };
    let capacity = Capacity::Hostinger(hostinger::Vps { plan: "kvm-2".parse()?, data_center: NonZero::new(9), order: Some(order), .. });
    let vps = Machine { id: "machine:vps".parse()?, capacity, .. };
    supplied(Answers(vps_catalog), async |host, environment| {
        let address = Address::from(&vps.id);
        let plan = planned(host, Environment { machines: vec![vps], ..environment }).await?;
        let orders = plan.changes.iter().flat_map(Graph::changes).filter(|change| change.address == address).map(|change| change.action).collect::<Vec<_>>();
        assert_matches!((plan.is_partial(), orders.as_slice()), (false, [Action::Create]), "{plan}");
        Ok(())
    })
}

#[rstest]
#[case::whose_local_disk_the_stop_erases("running-scratch", None, &["stops server running-scratch", "discard its local storage", "Stop it after preserving that data"])]
#[case::that_somebody_stopped("terminated-scratch", None, &[])]
#[case::without_a_local_disk("running-persistent", None, &[])]
#[case::that_another_environment_uses("running-persistent", Some("environment:staging"), &["`web`", "also in use by machine:api in staging"])]
fn a_plan_stops_no_server_for_another_size_that_loses_data_or_serves_others(#[case] server: &str, #[case] other: Option<&str>, #[case] reasons: &[&str]) -> Outcome {
    let key = google_key("shop")?;
    let capacity = Capacity::Google(google::Compute { project: "shop".parse()?, zone: "us-east1-b".parse()?, machine_type: "n2-standard-4".parse()?, .. });
    let web = Machine { id: "machine:web".parse()?, capacity, origin: Origin::Adopt(Adoption { id: server.to_owned(), .. }), .. };
    let api = Machine { id: "machine:api".parse()?, ..web.clone() };
    let sharing = other.map(str::parse).transpose()?.map(|id| Environment { id, machines: vec![api], .. });
    temp_env::with_var("GOOGLE_SERVICE_ACCOUNT_JSON", Some(key), || {
        supplied(Answers(instances), async |host, environment| {
            let name = environment.id.name().clone();
            let environments = iter::once(Environment { machines: vec![web], ..environment }).chain(sharing).collect();
            let document = Document { environments, ..Document::new(literal!(Name, "studio")) }.compile()?.into_document();
            let plan = inspect(&Run::new("plan", host.started), &document, &name, &Apps::new(), host, false).await?;
            let inventory = plan.inventory().ok_or("server inventory")?;
            let provision = inventory.machines.get(&literal!(Name, "web")).ok_or("observed server")?.provision;
            let printed = plan.to_string();
            assert_eq!(provision, reasons.is_empty().then_some(Provision::Resize), "{plan}");
            assert!(reasons.iter().all(|reason| printed.contains(reason)), "the plan names {reasons:?}: {plan}");
            Ok(())
        })
    })
}

#[rstest]
#[case::as_it_was_ordered("pd-standard", false)]
#[case::changed("pd-ssd", true)]
fn a_plan_refuses_another_kind_for_a_disk_that_exists(#[case] kind: &str, #[case] is_refused: bool) -> Outcome {
    let key = google_key("shop")?;
    let capacity = Capacity::Google(google::Compute { project: "shop".parse()?, zone: "us-east1-b".parse()?, machine_type: "e2-small".parse()?, .. });
    let web = Machine { id: "machine:web".parse()?, capacity, .. };
    let origin = Origin::Adopt(Adoption { id: "data".to_owned(), .. });
    let data = Disk { id: "disk:data".parse()?, on: web.id.clone(), origin, kind: Some(DiskKind { name: kind.parse()?, .. }), detached: true, .. };
    temp_env::with_var("GOOGLE_SERVICE_ACCOUNT_JSON", Some(key), || {
        supplied(Answers(disk), async |host, environment| {
            let disk = Address::from(&data.id);
            let plan = planned(host, Environment { machines: vec![web], disks: vec![data], ..environment }).await?;
            let inventory = plan.inventory().ok_or("disk inventory")?;
            assert_matches!(inventory.assets.as_slice(), [(address, Some(observed))] if address == &disk && matches!(observed.observed, AssetDetails::Disk(_)), "{plan}");
            let drift = plan.drift.as_ref().ok_or("disk observations")?;
            let kinds = drift.differences.iter().filter(|change| change.address == disk).flat_map(|change| &change.fields).filter(|field| field.name == "kind");
            let changed = is_refused.then(|| Field { name: "kind".to_owned(), declared: json!(kind).into(), recorded: Reading::Unknown, observed: json!("pd-standard").into() });
            assert_eq!(kinds.cloned().collect_vec(), changed.as_slice(), "{plan}");
            let refusals = inventory
                .failures
                .iter()
                .filter(|failure| matches!(failure, DeploymentError::At { subject: Subject::Declared(owner), source: deref!(DeploymentError::Reported { .. }) } if owner == &disk));
            assert_eq!(refusals.count(), usize::from(is_refused), "{plan}");
            Ok(())
        })
    })
}

#[test]
fn new_disks_are_priced_and_refused_when_their_combined_quota_is_exhausted() -> Outcome {
    let capacity = Capacity::Digitalocean(digitalocean::Droplet { size: "s-1vcpu-1gb".parse()?, region: Some("nyc3".parse()?), .. });
    let web = Machine { id: "machine:web".parse()?, capacity, .. };
    let disks = ["disk:data", "disk:logs"].into_iter().map(|id| Ok(Disk { id: id.parse()?, on: web.id.clone(), size: Some("10GiB".parse()?), detached: true, .. })).collect::<Outcome<Vec<_>>>()?;
    supplied(Answers(volumes), async |host, environment| {
        let plan = planned(host, Environment { machines: vec![web], disks, ..environment }).await?;
        let inventory = plan.inventory().ok_or("disk inventory")?;
        let prices = inventory.disks.iter().map(|(name, estimate)| (name.clone(), estimate.rate().ok().map(Rate::hourly))).collect::<BTreeMap<_, _>>();
        let amount = Some("0.0015".parse()?);
        assert_eq!(prices, BTreeMap::from([(literal!(Name, "data"), amount), (literal!(Name, "logs"), amount)]));
        let Some(DeploymentError::Foreign(cause)) = &inventory.unscheduled else { return Err(plan.to_string().into()) };
        assert_matches!(cause.downcast_ref(), Some(PlanError::Conflicts(conflicts))
            if matches!(conflicts.iter().exactly_one(), Ok(PlacementConflict::Quota { remaining: 1, required: 2, .. })), "{plan}");
        Ok(())
    })
}

#[rstest]
#[case::of_a_declared_size("trixie", Some("10GiB"), true)]
#[case::of_the_size_of_its_image("debian-13", None, true)]
#[case::of_an_image_nobody_can_read("trixie", None, false)]
fn a_machine_is_priced_only_with_the_boot_disk_its_supplier_bills_beside_it(#[case] image: &str, #[case] boot: Option<&str>, #[case] is_priced: bool) -> Outcome {
    let key = google_key("shop")?;
    let launch = google::Launch { image: format!("projects/debian-cloud/global/images/family/{image}").parse()?, network: Some("global/networks/default".parse()?), external_ip: true, .. };
    let capacity = Capacity::Google(google::Compute { project: "shop".parse()?, zone: "us-east1-b".parse()?, machine_type: "e2-small".parse()?, launch: Some(launch), .. });
    let boot = boot.map(str::parse::<Size>).transpose()?.map(|size| BootDisk { size, .. });
    let vps = Machine { id: "machine:vps".parse()?, capacity, boot, connection: Connection { user: Some("deploy".parse()?), .. }, .. };
    temp_env::with_var("GOOGLE_SERVICE_ACCOUNT_JSON", Some(key), || {
        supplied(Answers(compute_engine), async |host, environment| {
            let address = Address::from(&vps.id);
            let plan = planned(host, Environment { machines: vec![vps], ..environment }).await?;
            let costs = plan.changes.iter().flat_map(Graph::changes).filter(|change| change.address == address).map(|change| change.cost.is_some());
            assert_eq!(costs.collect::<Vec<_>>(), [is_priced], "{plan}");
            let total = printed_total(&plan);
            assert_eq!(total.starts_with("unknown") && total.contains("machine:vps"), !is_priced, "{plan}");
            Ok(())
        })
    })
}

#[test]
fn an_adopted_zone_without_a_known_price_leaves_the_total_unknown() -> Outcome {
    let zone = Shelf::cloudflare(|objects| objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": "example.com" })));
    temp_env::with_var("CLOUDFLARE_API_TOKEN", Some("token"), || {
        supplied(zone, async |host, Environment { id, .. }| {
            let production = json!({ "id": id, "zone": { "cloudflare.zone": { "id": "zone:example.com", "adopt": "shop" } } });
            let document = decode(&json!({ "schema": "<version>", "backend": "studio", "environments": [production] }).to_string())?;
            let plan = inspect(&Run::new("plan", host.started), &document, id.name(), &Apps::new(), host, false).await?;
            let graph = plan.changes.as_ref().ok_or("no changes for production")?;
            let adopted = graph.changes().filter(|change| change.address.kind() == Kind::Zone).map(|change| (change.action, change.cost.clone()));
            assert_eq!((adopted.collect::<Vec<_>>(), graph.cost()), (vec![(Action::Adopt, None)], None), "{plan}");
            assert!(printed_total(&plan).contains("zone:example.com"), "{plan}");
            Ok(())
        })
    })
}

// --- [LOCAL]

#[rstest]
#[case::start(plan::Run::Start)]
#[case::probe(plan::Run::Probe)]
fn a_kept_container_reports_both_the_resource_update_and_the_run(#[case] operation: plan::Run) -> Outcome {
    let project = Project::new(Namespace::new("local"), "shop");
    let spec = ContainerSpec::service(&project, "search", search()?, &[], ContainerCreateBody::default());
    let limits = Box::new(ContainerUpdateBody { memory: Some(512 << 20), ..ContainerUpdateBody::default() });
    let effects =
        |update, run| Effect::of(&plan::Change::Keep { id: spec.identity.clone(), spec: Box::new(spec.clone()), update, networks: None, files: None, run, interruption: plan::Interruption::None });
    let updating = effects(Some(limits.clone()), None);
    let running = effects(None, Some(operation));
    let combined = effects(Some(limits), Some(operation));
    assert_matches!((updating.as_slice(), running.as_slice()), ([resource], [task]) if resource.action != task.action && combined.iter().eq([resource, task]));
    Ok(())
}

#[rstest]
#[case::start_of_a_stopped_guest(changed_guest(zirbana_lima::Change::Start, []), Reason::Stopped, Interruption::None)]
#[case::restart_of_a_guest_with_older_settings(changed_guest(zirbana_lima::Change::Restart, []), Reason::Unfinished, Interruption::Service)]
#[case::edit_of_a_stopped_guest(changed_guest(zirbana_lima::Change::Start, [("cpus", json!(4))]), Reason::Declared(["cpus".to_owned()].into()), Interruption::None)]
#[case::edit_of_a_running_guest(changed_guest(zirbana_lima::Change::Restart, [("cpus", json!(4))]), Reason::Declared(["cpus".to_owned()].into()), Interruption::Service)]
#[case::settlement_beside_smaller_changes(
    [
        plan::Change::CreateVolume(Box::<VolumeCreateRequest>::default()),
        plan::Change::Settle { name: "web".to_owned(), transactions: BTreeMap::from([("web-1".to_owned(), Handover::Complete)]), interruption: plan::Interruption::Service },
        plan::Change::Remove(plan::Removal::Network { name: "old".to_owned(), id: "old".to_owned() }),
    ].iter().flat_map(Effect::of).collect(),
    Reason::Requested,
    Interruption::Service
)]
#[case::connections(
    vec![
        Effect { action: HostAction::Update, subject: "reads".to_owned(), interruption: Interruption::Queries, .. },
        Effect { action: HostAction::Restart, subject: "pool".to_owned(), interruption: Interruption::Connections, .. },
    ],
    Reason::Requested,
    Interruption::Connections
)]
#[case::queries(
    vec![Effect { action: HostAction::Update, subject: "reads".to_owned(), interruption: Interruption::Queries, .. }, Effect { action: HostAction::Create, subject: "index".to_owned(), .. }],
    Reason::Requested,
    Interruption::Queries
)]
fn a_change_interrupts_as_much_as_the_worst_of_its_effects(#[case] effects: Vec<Effect>, #[case] reason: Reason, #[case] interruption: Interruption) {
    let runtime = Address::from(Segment::Machine(literal!(Name, "local"))).child(Segment::Runtime);
    let planned = stated(Change { address: runtime, action: Action::Check, reason: Reason::Standing, work: Work::None, .. }, &effects);
    assert_eq!((planned.action, planned.reason, planned.interruption), (Action::Update, reason, interruption), "{effects:?}");
}

#[rstest]
#[case::alone(None)]
#[case::beside_unavailable_identity(Some(json!({ "id": "app:desk", "source": { "node": { "path": "apps/desk" } }, "resources": { "login": { "identity": {} } } })))]
fn an_offline_local_plan_keeps_the_independent_database_and_server(#[case] beside: Option<Value>) -> Outcome {
    let home = TempDir::new_in("/tmp")?;
    let host = host(home.path())?;
    let shop = json!({ "id": "app:shop", "source": { "node": { "path": "apps/shop" } }, "resources": { "db": { "postgres": {} } } });
    let blocked = beside.as_ref().map(|_| "instance:identity-app-desk-login".parse::<Address>()).transpose()?;
    let apps = iter::once(shop).chain(beside).collect::<Vec<_>>();
    let document = decode(&json!({ "schema": "<version>", "backend": "studio", "apps": apps }).to_string())?;
    let endpoint = format!("unix://{}", home.path().join("docker.sock").display());
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let plan = temp_env::with_vars([("DOCKER_CONTEXT", None), ("DOCKER_HOST", Some(endpoint))], || runtime.block_on(development::inspect(&Run::new("plan", host.started), &document, &host)))?;
    let graph = plan.changes.as_ref().ok_or("local changes")?;
    let commands =
        ["app:shop/database:db".parse::<Address>()?, "instance:main-app-shop-db/runtime".parse()?].map(|address| graph.iter().find(|change| change.address == address).map(|change| change.action));
    let report::Scope::Local { observed: None, failures, .. } = &plan.scope else { return Err(plan.to_string().into()) };
    let refused = failures.iter().filter_map(|failure| match failure {
        DeploymentError::At { subject: Subject::Declared(owner), source: deref!(DeploymentError::Refused { .. }) } => Some(owner),
        _ => None,
    });
    assert_eq!(refused.collect::<Vec<_>>(), blocked.iter().collect::<Vec<_>>(), "{plan}");
    assert_eq!((commands, plan.is_partial()), ([Some(Action::Create); 2], blocked.is_some()), "{plan}");
    Ok(())
}

#[test]
fn a_schema_nobody_can_read_or_run_whole_is_one_failure_of_its_own_database_in_a_local_plan() -> Outcome {
    const MISPLACED: [(&str, &str); 2] = [("nested", "archive/orders.sql"), ("spelled", "orders.SQL")];
    let home = TempDir::new_in("/tmp")?;
    let host = host(home.path())?;
    for (app, file) in MISPLACED {
        let path = home.path().join(app).join("sql").join(file);
        fs_err::create_dir_all(path.parent().ok_or("the folder of a file")?)?;
        fs_err::write(path, "CREATE TABLE orders (id bigint PRIMARY KEY);")?;
    }
    let app = |name: &str, database: Value| json!({ "id": format!("app:{name}"), "source": { "node": { "path": name } }, "resources": { "db": { "postgres": database } } });
    let structured = ["absent", "nested", "spelled"].map(|name| app(name, json!({ "structure": "./sql" })));
    let apps = structured.into_iter().chain([app("shop", json!({}))]).collect::<Vec<_>>();
    let local = json!({ "instances": [{ "service": "postgres", "id": "instance:shared" }] });
    let document = decode(&json!({ "schema": "<version>", "backend": "studio", "local": local, "apps": apps }).to_string())?;
    let endpoint = format!("unix://{}", home.path().join("docker.sock").display());
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let plan = temp_env::with_vars([("DOCKER_CONTEXT", None), ("DOCKER_HOST", Some(endpoint))], || runtime.block_on(development::inspect(&Run::new("plan", host.started), &document, &host)))?;
    let report::Scope::Local { failures, .. } = &plan.scope else { return Err(plan.to_string().into()) };
    let refused = failures.iter().filter_map(|failure| match failure {
        DeploymentError::At { subject: Subject::Declared(owner), source } => Some((owner.to_string(), misplaced(source))),
        _ => None,
    });
    let database = |app: &str| format!("app:{app}/database:db");
    let expected = MISPLACED.map(|(app, file)| (database(app), Some(Path::new(file)))).into_iter().chain([(database("absent"), None)]);
    assert_eq!(refused.sorted_unstable().collect_vec(), expected.sorted_unstable().collect_vec(), "{plan}");
    Ok(())
}

// --- [SELECTION]

#[property_test(config = ProptestConfig::with_cases(8))]
fn a_plan_for_one_app_changes_all_it_includes_and_no_other_record(#[strategy = backends()] backend: Backend, standing: [bool; 4], chosen: Index) {
    let chosen = chosen.get(&backend.document.apps).id.clone();
    let standing = backend.document.apps.iter().zip(standing).filter(|(_, stands)| *stands).map(|(app, _)| app.id.clone()).collect::<Apps>();
    let planning = async {
        let folder = TempDir::new_in("/tmp")?;
        let (unallocated, _peer) = unallocated(&folder, backend.document.backend.as_ref())?;
        let environment = backend.environment;
        let machines = environment.machines.into_iter().map(|machine| Machine {
            capacity: unallocated.clone(),
            connection: Connection { identity: Some(Identity::Agent { key: None, socket: None }), ..machine.connection },
            ..machine
        });
        let isolated = Environment { machines: machines.collect(), zone: None, ingress: None, routes: Vec::new(), containers: Vec::new(), daemons: Vec::new(), ..environment };
        let document = Document { hosted: Vec::new(), environments: vec![isolated], ..backend.document };
        let checkout = Checkout::of(document)?;
        if !standing.is_empty() {
            let Some((before, _)) = placed(&checkout.host, &checkout.document, &standing).await? else { return Ok(None) };
            record(&checkout, &before).await?;
        }
        placed(&checkout.host, &checkout.document, &[chosen.clone()].into()).await
    };
    let planned = Builder::new_current_thread().enable_all().build()?.block_on(planning)?;
    let (changes, selection) = planned.ok_or_else(|| TestCaseError::reject("apps that call each other stand on separate machines"))?;

    let included = selection.0.iter().filter_map(|(address, member)| (member.role == Role::Included).then_some(address));
    let outside = changes.changes().map(|change| &change.address).find(|address| !matches!(address.root(), Segment::Machine(_)) && !included.clone().any(|owner| owner.contains(address)));
    let left_out = included.filter(|address| address.kind() != Kind::Daemon).find(|wanted| !changes.iter().any(|change| wanted.contains(&change.address)));
    prop_assert_eq!((selection.role(&Address::from(&chosen)), outside, left_out), (Some(Role::Included), None, None), "plan for {} where {:?} stand", chosen, standing);
}

// --- [ENTRANCES]

#[test]
fn a_name_and_its_entrance_wait_for_the_wildcard_certificate_that_a_preview_has_for_all_its_names() -> Outcome {
    publishing(
        |environment| Environment { preview: true, ..environment },
        "dns",
        &["*", "api"],
        async |checkout| {
            let plan = inspect(&Run::new("plan", checkout.host.started), &checkout.document, &checkout.environment, &Apps::new(), &checkout.host, false).await?;
            let certificate = "route:*.example.com/certificate".parse::<Address>()?;
            let changes = plan.changes.as_ref().ok_or_else(|| plan.to_string())?;
            let waiting =
                |waits: fn(&Change<Disclosed>, &Address) -> bool| changes.iter().filter(|change| waits(change, &certificate)).map(|change| change.address.to_string()).collect::<BTreeSet<_>>();
            let (needing, following) = (waiting(|change, certificate| change.dependencies.contains_key(certificate)), waiting(|change, certificate| change.after.contains(certificate)));
            assert_eq!(needing, BTreeSet::from(["route:*.example.com", "route:api.example.com"].map(str::to_owned)), "{plan}");
            assert_eq!(following, BTreeSet::from(["container:page/ingress", "machine:vps/ingress"].map(str::to_owned)), "{plan}");
            Ok(())
        },
    )
}

#[test]
fn an_entrance_installs_a_certificate_that_the_same_apply_orders() -> Outcome {
    publishing(identity, "dns", &["www"], async |checkout| {
        let entrance = "machine:vps/ingress".parse::<Address>()?;
        let opening = async || {
            let plan = inspect(&Run::new("plan", checkout.host.started), &checkout.document, &checkout.environment, &Apps::new(), &checkout.host, false).await?;
            let Some(Kept(changes)) = &plan.graph else { return Err(plan.to_string().into()) };
            changes.iter().find(|change| change.address == entrance).cloned().ok_or_else(|| Box::<dyn Error>::from(plan.to_string()))
        };
        let first = opening().await?;
        let recorded = checkout.update(|state| {
            let record = state.records.entry(entrance.clone()).or_default();
            record.intend(&entrance, first.action, first.work.clone(), None, None)?;
            record.complete(Outputs::default());
            Ok::<_, DeploymentError>(())
        });
        recorded.await??;
        let next = opening().await?;
        assert_eq!((next.action, next.reason), (Action::Update, Reason::Required("route:www.example.com/certificate".to_owned())));
        Ok(())
    })
}

#[test]
fn a_program_that_gains_an_address_is_published_before_the_one_that_gives_it_up() -> Outcome {
    publishing(identity, "http", &["www"], async |checkout| {
        let [former, next] = ["container:former/ingress", "container:page/ingress"].map(str::parse::<Address>);
        let (former, next) = (former?, next?);
        let routes = serde_path_to_error::deserialize(json!({ "hostnames": { "www.example.com": [{ "target": "container:former" }] }, "edges": {} }))?;
        let version = routes::Version { weight: NonZero::<u32>::MIN, backends: BTreeMap::new(), routes };
        let split = BTreeMap::from([(Revision { at: Timestamp::UNIX_EPOCH, id: Uuid::nil() }, version)]);
        let publication = Publication { file: "former".to_owned(), split, former: None, routes: RouteState::Serving(BTreeMap::new()), clusters: RouteState::Serving(BTreeMap::new()) };
        checkout.update(|state| state.publications.insert(former.clone(), publication)).await?;
        let plan = inspect(&Run::new("plan", checkout.host.started), &checkout.document, &checkout.environment, &Apps::new(), &checkout.host, false).await?;
        let mut changes = plan.changes.iter().flat_map(Graph::changes);
        let leaving = changes.find(|change| change.address == former).ok_or_else(|| plan.to_string())?;
        assert_eq!((leaving.action, leaving.after.contains(&next)), (Action::Remove, true), "{plan}");
        Ok(())
    })
}

#[test]
fn a_plan_names_the_time_in_which_a_certificate_needs_an_apply() -> Outcome {
    publishing(identity, "dns", &["www"], async |checkout| {
        let (address, record) = ("route:www.example.com/certificate".parse::<Address>()?, certified("www.example.com")?);
        let issued = record.outputs().and_then(|outputs| if let work::Outputs::Certificate(issued) = &outputs.values { Some(issued.clone()) } else { None }).ok_or("the certificate")?;
        let at = issued.expires - SignedDuration::from_hours(48);
        let schedule = RenewalSchedule { fingerprint: issued.fingerprint, at, ask_again: at };
        checkout.update(|state| (state.records.insert(address.clone(), record), state.renewals.insert(address, schedule))).await?;
        let plan = inspect(&Run::new("plan", checkout.host.started), &checkout.document, &checkout.environment, &Apps::new(), &checkout.host, false).await?;
        let renewals = plan.notes().iter().filter(|note| matches!(note, Note::CertificateRenewals { .. })).map(ToString::to_string).collect_vec();
        assert_eq!(renewals, [format!("no controller is installed, so these certificates need an `apply` of the whole environment: `www.example.com` from {at} until {}", issued.expires)]);
        Ok(())
    })
}

#[test]
fn a_name_goes_back_to_traefik_after_the_certificates_that_answered_for_it_have_left() -> Outcome {
    publishing(identity, "http", &["www"], async |checkout| {
        let former = ["www.example.com", "*.example.com"].map(|name| Ok((format!("route:{name}/certificate").parse::<Address>()?, certified(name)?)));
        let former = former.into_iter().collect::<Outcome<BTreeMap<_, _>>>()?;
        checkout.update(|state| state.records.extend(former.clone())).await?;
        let plan = inspect(&Run::new("plan", checkout.host.started), &checkout.document, &checkout.environment, &Apps::new(), &checkout.host, false).await?;
        let changes = plan.changes.as_ref().ok_or_else(|| plan.to_string())?;
        let (name, entrance) = ("route:www.example.com".parse::<Address>()?, "machine:vps/ingress".parse::<Address>()?);
        let removed = changes.iter().filter(|change| change.action == Action::Remove && change.dependencies.contains_key(&entrance)).map(|change| &change.address).collect::<BTreeSet<_>>();
        assert_eq!(removed, former.keys().collect::<BTreeSet<_>>(), "{plan}");
        let returning = changes.iter().find(|change| change.address == name).ok_or_else(|| plan.to_string())?;
        assert_eq!(returning.after.iter().filter(|earlier| earlier.kind() == Kind::Certificate).collect::<BTreeSet<_>>(), removed, "{plan}");
        Ok(())
    })
}
