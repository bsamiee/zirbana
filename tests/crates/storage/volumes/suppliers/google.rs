use core::{num::NonZero, time::Duration};
use std::sync::Arc;

use google_cloud_filestore_v1::model::Instance;
use rstest::rstest;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Location, Lookup, Supplier};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, accounts, online};
use zirbana_volumes::filesystems::{ConnectMode, Connection, Files, Redundancy, Request, SharedFilesystem};
use zirbana_volumes::{Locality, Network, Transport};

use super::{FILESTORE, TEBIBYTE, ordered};

// --- [VALUES] --------------------------------------------------------------------------

const FOREIGN: &str = "v1/projects/shop/locations/us-west1-a/instances/other";

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn instances(objects: &mut Objects) {
    let shares = json!([{ "name": "files", "capacityGb": "1024", "nfsExportOptions": [{ "ipRanges": ["10.0.0.0/24"], "accessMode": "READ_ONLY" }] }]);
    let instance = json!({
        "name": FOREIGN.trim_start_matches("v1/"), "state": "READY", "createTime": "2026-12-24T00:00:00.000000001Z", "tier": "ZONAL", "protocol": "NFS_V4_1",
        "labels": { "team": "media" }, "fileShares": shares, "networks": [{ "network": "default", "ipAddresses": ["10.0.0.3"] }],
    });
    objects.stock(FOREIGN, &instance);
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::zone(Redundancy::Zonal, None, "ZONAL", "us-west1-a", Some("us-west1-a"))]
#[case::region(Redundancy::Regional, None, "REGIONAL", "us-west1", None)]
#[case::named_tier(Redundancy::Regional, Some("ENTERPRISE"), "ENTERPRISE", "us-west1", None)]
fn a_filestore_instance_stands_in_its_location(#[case] redundancy: Redundancy, #[case] tier: Option<&str>, #[case] expected: &str, #[case] location: &str, #[case] zone: Option<&str>) -> Outcome {
    let shelf = Arc::new(Shelf::google(instances));
    online(Arc::clone(&shelf), async |_| {
        let project = &accounts::google("shop", Location { region: None, zone: Some("us-west1-a".to_owned()) })?;
        let connection = Connection { network: "projects/shop/global/networks/default", mode: ConnectMode::PrivateServiceAccess, range: Some("filestore") };
        let filesystem = ordered(project, Request { redundancy, tier, connection: Some(connection), capacity: Some(TEBIBYTE.saturating_add(1)), ..FILESTORE }).await?;
        assert_eq!(filesystem.observed.tier.as_deref(), Some(expected));
        assert!(filesystem.identity.id.starts_with(&format!("projects/shop/locations/{location}/")), "{}", filesystem.identity.id);
        let native = shelf.change(|objects| objects.get(&format!("v1/{}", filesystem.identity.id)).map(Instance::deserialize)).ok_or("the instance is missing")??;
        let networks = native.networks.iter().map(|network| (network.reserved_ip_range.as_str(), network.connect_mode.name())).collect::<Vec<_>>();
        let capacities = native.file_shares.iter().map(|share| share.capacity_gb).collect::<Vec<_>>();
        assert_eq!((networks, capacities), (vec![("filestore", Some("PRIVATE_SERVICE_ACCESS"))], vec![1_025]), "Filestore sells whole gibibytes");
        let export = project.export(&filesystem, &Locality { zone: Some("us-west1-b".to_owned()), .. }).await?;
        assert_eq!(export.options(const { NonZero::new(4).unwrap() }).collect::<Vec<_>>(), ["vers=4.1", "nconnect=4"]);
        assert_eq!((export.source().to_string().as_str(), export.locality.zone.as_deref(), &export.transport), ("10.0.0.2:/share", zone, &Transport::Plain { network: Network::Supplier }));
        Ok(())
    })
}

#[test]
fn a_change_of_capacity_and_iops_keeps_the_export_rules_and_labels_of_an_instance() -> Outcome {
    let shelf = Arc::new(Shelf::google(instances));
    online(Arc::clone(&shelf), async |internet| {
        let filesystems: &dyn Supplier<SharedFilesystem> = &accounts::google("shop", Location { region: None, zone: Some("us-west1-a".to_owned()) })?;
        let instance = filesystems.read(Lookup::Id("other")).await?.ok_or("the instance is missing")?;
        let reference = filesystems.record(&instance, Some(Uuid::new_v4())).await?;
        filesystems.adopt(&reference, None).await?;
        let capacity = const { NonZero::new(1_280 << 30).unwrap() };
        let desired = Request { capacity: Some(capacity), iops: NonZero::new(5_000), connection: None, ..FILESTORE };
        internet.written();
        let changed = filesystems.settle(&reference, &desired, Uuid::new_v4(), Duration::from_mins(5)).await?;
        let native = shelf.change(|objects| objects.get(FOREIGN).cloned()).ok_or("the instance is missing")?;
        assert_eq!((native["labels"]["team"].as_str(), native["fileShares"][0]["nfsExportOptions"][0]["ipRanges"][0].as_str()), (Some("media"), Some("10.0.0.0/24")), "{native}");
        assert_eq!((changed.observed.capacity, changed.observed.iops, internet.written()), (Some(capacity), NonZero::new(5_000), 1));
        Ok(())
    })
}
