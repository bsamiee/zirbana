use core::{num::NonZero, time::Duration};
use std::collections::BTreeMap;
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use google_cloud_filestore_v1::model::Instance;
use reqwest::{StatusCode, Url};
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::google::{Client, Credential, Project};
use zirbana_accounts::{Location, Lookup, Refusal, Supplier, http::parse};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, bought, google_key, online, reply};
use zirbana_volumes::filesystems::{Connection, Files, MountTarget, MountTargetRequest, Redundancy, Request, Service, SharedFilesystem, Snapshot};
use zirbana_volumes::{Locality, Transport};

use super::{TEBIBYTE, at, keeps_the_contract_of_filesystems, keeps_the_contract_of_snapshots, merged, ordered};

// --- [VALUES] --------------------------------------------------------------------------

const NETWORK: &str = "projects/shop/global/networks/default";

const FILESTORE: Request<'static> = filestore(None, NETWORK);

const FOREIGN: &str = "projects/shop/locations/europe-west3-a/instances/other";

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Filestore(Arc<Mutex<BTreeMap<String, Value>>>);

impl Filestore {
    fn children(&self, parent: &str, collection: &str) -> Vec<Value> {
        let (scope, location) = parent.rsplit_once('/').unwrap_or_default();
        let is_child = |name: &str| {
            let owner = name.rsplit_once(&format!("/{collection}/")).filter(|(_, id)| !id.contains('/')).map(|(owner, _)| owner);
            owner.is_some_and(|owner| if location == "-" { owner.starts_with(scope) } else { owner == parent })
        };
        self.0.lock().iter().filter(|(name, _)| is_child(name)).map(|(_, object)| object.clone()).collect()
    }

    fn instance(name: &str, body: &Value) -> Value {
        let mut instance = merged(body.clone(), json!({ "name": name, "state": "READY", "createTime": "2026-12-24T00:00:00.000000001Z" }));
        instance.pointer_mut("/networks/0").into_iter().for_each(|network| *network = merged(network.take(), json!({ "ipAddresses": ["10.0.0.2"] })));
        instance
    }

    fn operation(&self, scope: &str) -> Reply {
        let name = format!("{}/operations/{}", scope.split('/').take(4).collect::<Vec<_>>().join("/"), Uuid::new_v4());
        self.0.lock().insert(name.clone(), json!({ "name": name, "done": true, "response": { "@type": "type.googleapis.com/google.protobuf.Empty" } }));
        reply(StatusCode::OK, json!({ "name": name }).to_string())
    }
}

#[async_trait]
impl Cloud for Filestore {
    async fn answer(&self, request: zirbana_accounts_tests::Request<Bytes>) -> Reply {
        let Ok(address) = Url::parse("http://filestore").and_then(|root| root.join(&request.uri().to_string())) else { return reply(StatusCode::BAD_REQUEST, "{}") };
        let parameter = |name: &str| address.query_pairs().find(|(field, _)| field == name).map(|(_, value)| value.into_owned());
        let path = address.path().trim_start_matches("/v1/");
        let body = parse::<Value>(request.body()).unwrap_or_default();
        let (parent, collection) = path.rsplit_once('/').unwrap_or_default();
        let id = parameter("instanceId").or_else(|| parameter("snapshotId")).map(|id| format!("{path}/{id}"));
        let exists = |name: &str| self.0.lock().contains_key(name);
        let refused = |status: StatusCode| reply(status, json!({ "error": { "code": status.as_u16(), "message": path } }).to_string());
        match (request.method().as_str(), collection, id) {
            ("GET", "instances" | "snapshots", _) => reply(StatusCode::OK, json!({ (collection): self.children(parent, collection) }).to_string()),
            ("GET", ..) => self.0.lock().get(path).map_or_else(|| refused(StatusCode::NOT_FOUND), |object| reply(StatusCode::OK, object.to_string())),
            ("POST", _, Some(name)) if exists(&name) => refused(StatusCode::CONFLICT),
            ("POST", _, Some(name)) => {
                self.0.lock().insert(name.clone(), Self::instance(&name, &body));
                self.operation(path)
            }
            ("PATCH" | "DELETE", ..) if !exists(path) => refused(StatusCode::NOT_FOUND),
            ("PATCH", ..) => {
                let changes = parameter("updateMask").unwrap_or_default().split(',').map(|field| (field.to_owned(), at(&body, &format!("/{field}")).clone())).collect::<Value>();
                self.0.lock().entry(path.to_owned()).and_modify(|object| *object = merged(object.take(), changes));
                self.operation(path)
            }
            ("DELETE", ..) => {
                self.0.lock().retain(|name, _| name != path && !name.starts_with(&format!("{path}/")));
                self.operation(path)
            }
            _ => refused(StatusCode::BAD_REQUEST),
        }
    }

    async fn reset(&self) -> Outcome {
        let shares = json!([{ "name": "files", "capacityGb": "1024", "nfsExportOptions": [{ "ipRanges": ["10.0.0.0/24"], "accessMode": "READ_ONLY" }] }]);
        let foreign = json!({ "tier": "ZONAL", "protocol": "NFS_V4_1", "labels": { "team": "media" }, "fileShares": shares, "networks": [{ "network": "default" }] });
        *self.0.lock() = [(FOREIGN.to_owned(), Self::instance(FOREIGN, &foreign))].into();
        Ok(())
    }
}

const fn filestore(tier: Option<&'static str>, network: &'static str) -> Request<'static> {
    Request { redundancy: Redundancy::Zonal, service: Service::Filestore { capacity: TEBIBYTE, iops: None, tier, network, connection: Connection::DirectPeering, range: None } }
}

pub(super) fn project() -> Outcome<Project> {
    let client = Client::connect(Credential::ServiceAccount(&google_key("shop")?))?;
    Ok(Project { client, id: "shop".to_owned(), location: Location { region: Some("europe-west3".to_owned()), zone: Some("europe-west3-a".to_owned()) } })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn filestore_keeps_the_contract() -> Outcome {
    online(Filestore::default(), async |internet| {
        let project = &project()?;
        keeps_the_contract_of_filesystems(internet, project, FILESTORE).await?;
        keeps_the_contract_of_snapshots(internet, project, project, FILESTORE).await
    })
}

#[rstest]
#[case::zone(Redundancy::Zonal, None, "ZONAL", "europe-west3-a", Some("europe-west3-a"))]
#[case::region(Redundancy::Regional, None, "REGIONAL", "europe-west3", None)]
#[case::named_tier(Redundancy::Regional, Some("ENTERPRISE"), "ENTERPRISE", "europe-west3", None)]
fn a_filestore_instance_stands_in_its_location(#[case] redundancy: Redundancy, #[case] tier: Option<&str>, #[case] expected: &str, #[case] location: &str, #[case] zone: Option<&str>) -> Outcome {
    let filestore = Filestore::default();
    online(filestore.clone(), async |_| {
        let project = &project()?;
        let service = Service::Filestore { capacity: TEBIBYTE, iops: None, tier, network: NETWORK, connection: Connection::PrivateServiceAccess, range: Some("filestore") };
        let filesystem = ordered(project, Request { redundancy, service }).await?;
        let native = filestore.0.lock().get(&filesystem.identity.id).cloned().ok_or("the instance is missing")?;
        let native = Instance::deserialize(&native)?;
        let network = native.networks.first().ok_or("the instance stands in no network")?;
        let connection = (network.reserved_ip_range.as_str(), network.connect_mode.name());
        assert_eq!((native.tier.name(), native.protocol.name(), connection), (Some(expected), Some("NFS_V4_1"), ("filestore", Some("PRIVATE_SERVICE_ACCESS"))));
        let export = project.export(&filesystem, &Locality { zone: Some("europe-west3-b".to_owned()), .. }).await?;
        assert_eq!((export.source().to_string().as_str(), export.locality.zone.as_deref()), ("10.0.0.2:/share", zone));
        assert!(matches!(export.transport, Transport::Plain { .. }), "{:?}", export.transport);
        assert!(filesystem.identity.id.starts_with(&format!("projects/shop/locations/{location}/")), "{}", filesystem.identity.id);
        Ok(())
    })
}

#[test]
fn a_change_of_capacity_and_iops_keeps_the_export_rules_and_labels_of_an_instance() -> Outcome {
    let filestore = Filestore::default();
    online(filestore.clone(), async |internet| {
        let filesystems: &dyn Supplier<SharedFilesystem> = &project()?;
        let instance = filesystems.read(Lookup::Id("other")).await?.ok_or("the instance is missing")?;
        let reference = filesystems.record(&instance, Some(Uuid::new_v4())).await?;
        filesystems.adopt(&reference, None).await?;
        let capacity = const { NonZero::new(1_280 << 30).unwrap() };
        let service = Service::Filestore { capacity, iops: NonZero::new(5_000), tier: None, network: "default", connection: Connection::DirectPeering, range: None };
        internet.written();
        let changed = filesystems.settle(&reference, &Request { service, ..FILESTORE }, Uuid::new_v4(), Duration::from_mins(5)).await?;
        let native = filestore.0.lock().get(FOREIGN).cloned().ok_or("the instance is missing")?;
        assert_eq!((at(&native, "/labels/team").as_str(), at(&native, "/fileShares/0/nfsExportOptions/0/ipRanges/0").as_str()), (Some("media"), Some("10.0.0.0/24")), "{native}");
        assert_eq!((changed.observed.capacity, changed.observed.iops, internet.written()), (Some(capacity), NonZero::new(5_000), 1));
        Ok(())
    })
}

#[rstest]
#[case::redundancy(Request { redundancy: Redundancy::Regional, ..FILESTORE }, "redundancy")]
#[case::tier(filestore(Some("ENTERPRISE"), NETWORK), "tier")]
#[case::network(filestore(None, "projects/shop/global/networks/media"), "network")]
fn an_instance_is_replaced_for_another(#[case] desired: Request<'static>, #[case] field: &str) -> Outcome {
    online(Filestore::default(), async |_| {
        let filesystems: &dyn Supplier<SharedFilesystem> = &project()?;
        let filesystem = ordered(filesystems, FILESTORE).await?;
        let comparison = filesystems.compare(&filesystem, &desired);
        assert_eq!(comparison.differences.iter().map(|difference| &*difference.field).collect::<Vec<_>>(), [field]);
        assert!(matches!(comparison.refusal, Some(Refusal::Unsupported(_))), "{:?}", comparison.refusal);
        Ok(())
    })
}

#[test]
fn a_filestore_snapshot_is_read_below_the_mount() -> Outcome {
    online(Filestore::default(), async |_| {
        let project = &project()?;
        let (snapshots, filesystem): (&dyn Supplier<Snapshot>, _) = (project, ordered(project, FILESTORE).await?);
        let snapshot = bought(snapshots, &filesystem, Uuid::from_u128(1)).await?;
        assert_eq!(snapshot.observed.path, ".snapshot/snapshot-00000000000000000000000000000001");
        let other = ordered(project, FILESTORE).await?;
        bought(snapshots, &other, Uuid::from_u128(2)).await?;
        assert_eq!(project.snapshots(&filesystem).await?, [snapshot], "those of the other instance are not its own");
        Ok(())
    })
}

#[test]
fn filestore_orders_no_mount_target() -> Outcome {
    online(Filestore::default(), async |internet| {
        let project = &project()?;
        let filesystem = ordered(project, FILESTORE).await?;
        let targets: &dyn Supplier<MountTarget> = project;
        internet.written();
        let request = MountTargetRequest { filesystem: &filesystem, subnet: "default", security_groups: None };
        let refusal = targets.create(request, Uuid::new_v4()).await.err().and_then(|error| error.refusal());
        assert!(matches!(refusal, Some(Refusal::Unsupported(_))) && internet.written() == 0, "{refusal:?}");
        Ok(())
    })
}
