use core::{assert_matches, num::NonZero, time::Duration};
use std::sync::Arc;

use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Lookup, Refusal, Supplier, http::parse};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, accounts, bought, online};
use zirbana_volumes::filesystems::{Files, MountTarget, MountTargetRequest, Redundancy, Request, SharedFilesystem, Throughput, Tls};
use zirbana_volumes::{Host, Locality, Transport};

use super::{EFS, ordered};

// --- [FIXTURES] ------------------------------------------------------------------------

const REGION: &str = "eu-central-1";

pub(super) fn filesystems(objects: &mut Objects) {
    for (subnet, zone, id) in [("subnet-a", "eu-central-1a", "euc1-az2"), ("subnet-b", "eu-central-1b", "euc1-az3")] {
        objects.stock("Subnets", &format!("Subnets/{subnet}"), &json!({ "subnetId": subnet, "vpcId": "vpc-1", "availabilityZone": zone, "availabilityZoneId": id }));
    }
    objects.stock("file-systems", "file-systems/fs-1", &json!({ "FileSystemId": "fs-1", "CreationToken": "console" }));
    let target = json!({
        "MountTargetId": "fsmt-1", "FileSystemId": "fs-1", "SubnetId": "subnet-b", "VpcId": "vpc-1", "AvailabilityZoneName": "eu-central-1b", "AvailabilityZoneId": "euc1-az3", "IpAddress": "10.0.1.5",
    });
    objects.stock("mount-targets", "mount-targets/fsmt-1", &target);
    objects.stock("security-groups", "mount-targets/fsmt-1/security-groups", &json!({ "SecurityGroups": ["sg-default"] }));
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_efs_filesystem_takes_no_connection_without_tls_and_keeps_the_policy_of_its_team() -> Outcome {
    let readers = json!({ "Effect": "Allow", "Principal": { "AWS": "arn:aws:iam::123456789012:role/readers" }, "Action": ["elasticfilesystem:ClientMount"] });
    let team = json!({ "Version": "2012-10-17", "Id": "team", "Statement": readers }).to_string();
    let shelf = Arc::new(Shelf::aws(move |objects| {
        filesystems(objects);
        objects.stock("policy", "file-systems/fs-1/policy", &json!({ "FileSystemId": "fs-1", "Policy": team }));
    }));
    let policy = |id: &str| shelf.change(|objects| parse::<Value>(objects.get(&format!("file-systems/{id}/policy"))?["Policy"].as_str()?.as_bytes()).ok());
    online(Arc::clone(&shelf), async |internet| {
        let filesystems: &dyn Supplier<SharedFilesystem> = &accounts::aws(internet, REGION).await;
        let filesystem = filesystems.read(Lookup::Id("fs-1")).await?.ok_or("the filesystem is missing")?;
        assert_eq!(filesystem.observed.tls, Tls::Accepted, "before its change");
        filesystems.apply(&filesystem, &EFS, Uuid::new_v4()).await?;
        let changed = policy("fs-1").ok_or("the policy is missing")?;
        assert_eq!((&changed["Id"], &changed["Statement"][0]), (&json!("team"), &readers), "{changed}");
        let fresh = ordered(filesystems, EFS).await?;
        let clients = policy(&fresh.identity.id).ok_or("the policy of a new filesystem is missing")?;
        assert_eq!((&clients["Statement"][0]["Effect"], clients["Statement"].as_array().map(Vec::len)), (&json!("Allow"), Some(2)), "an explicit policy replaces the default grant: {clients}");
        let secured = filesystems.read(Lookup::Id("fs-1")).await?.ok_or("the filesystem is missing")?;
        assert_eq!([secured.observed.tls, fresh.observed.tls], [Tls::Required; 2]);
        Ok(())
    })
}

#[test]
fn an_efs_mount_target_waits_for_tls_and_holds_up_the_removal_of_its_filesystem() -> Outcome {
    online(Shelf::aws(filesystems), async |internet| {
        let account = &accounts::aws(internet, REGION).await;
        let (filesystems, targets): (&dyn Supplier<SharedFilesystem>, &dyn Supplier<MountTarget>) = (account, account);
        let owner = Uuid::new_v4();
        let open = bought(filesystems, EFS, owner).await?;
        let early = targets.check(&MountTargetRequest { filesystem: &open, subnet: "subnet-a", security_groups: None }).err().and_then(|error| error.refusal());
        assert_matches!(early, Some(Refusal::State(_)), "a filesystem that takes plain connections");
        let filesystem = ordered(filesystems, EFS).await?;
        let target = bought(targets, MountTargetRequest { filesystem: &filesystem, subnet: "subnet-a", security_groups: None }, owner).await?;
        let reference = filesystems.record(&filesystem, filesystem.owning_request()).await?;
        internet.written();
        let refusal = filesystems.remove(&reference, owner).await.err().and_then(|error| error.refusal());
        assert_matches!((refusal, internet.written()), (Some(Refusal::State(_)), 0), "a mounted filesystem");
        let groups = ["sg-1".to_owned()].into();
        targets.apply(&target, &&groups, owner).await?;
        assert_eq!(targets.read(Lookup::Id(&target.identity.id)).await?.and_then(|target| target.observed.security_groups), Some(groups));
        targets.delete(&target, owner).await?;
        filesystems.remove(&reference, owner).await?;
        assert_eq!(filesystems.read(Lookup::Id(&filesystem.identity.id)).await?, None, "after its last mount target");
        Ok(())
    })
}

#[test]
fn a_machine_mounts_efs_from_its_own_zone_through_a_tunnel_to_the_filesystem() -> Outcome {
    online(Shelf::aws(filesystems), async |internet| {
        let account = &accounts::aws(internet, REGION).await;
        let filesystem = ordered(account, EFS).await?;
        let unserved = account.export(&filesystem, &Locality { .. }).await.err().and_then(|error| error.refusal());
        assert_matches!(unserved, Some(Refusal::State(_)), "without a mount target");
        let name = format!("{}.efs.{REGION}.amazonaws.com", filesystem.identity.id);
        assert_eq!(filesystem.observed.export.as_ref().map(|export| &export.host), Some(&Host::Domain(name.clone())));
        let mounted = async |subnet| bought::<MountTarget>(account, MountTargetRequest { filesystem: &filesystem, subnet, security_groups: None }, Uuid::new_v4()).await;
        let [first, second] = [mounted("subnet-a").await?, mounted("subnet-b").await?];
        for (zone, target) in [("euc1-az3", &second), ("euc1-az2", &first), ("euc1-az1", &first)] {
            let export = account.export(&filesystem, &Locality { zone: Some(zone.to_owned()), .. }).await?;
            assert_eq!((export.host.to_string(), &export.locality.zone), (target.observed.address.ok_or("no address")?.to_string(), &target.location.zone), "for a machine in {zone}");
            assert_eq!((export.transport, export.connections.map(NonZero::get)), (Transport::Tunnel { name: name.clone(), authority: None }, Some(1)));
        }
        Ok(())
    })
}

#[rstest]
#[case::elastic(Throughput::Elastic, "elastic", None)]
#[case::bursting(Throughput::Bursting, "bursting", None)]
#[case::provisioned(Throughput::Provisioned(const { NonZero::new(128).unwrap() }), "provisioned", Some(128.0))]
fn efs_moves_between_its_throughput_modes(#[case] throughput: Throughput, #[case] mode: &str, #[case] rate: Option<f64>) -> Outcome {
    let shelf = Arc::new(Shelf::aws(filesystems));
    online(Arc::clone(&shelf), async |internet| {
        let filesystems: &dyn Supplier<SharedFilesystem> = &accounts::aws(internet, REGION).await;
        for start in [Throughput::Elastic, Throughput::Provisioned(const { NonZero::new(64).unwrap() })] {
            let filesystem = ordered(filesystems, Request { throughput: Some(start), ..EFS }).await?;
            let reference = filesystems.record(&filesystem, filesystem.owning_request()).await?;
            let settled = filesystems.settle(&reference, &Request { throughput: Some(throughput), ..EFS }, Uuid::new_v4(), Duration::from_mins(1)).await?;
            let native = shelf.change(|objects| objects.get(&format!("file-systems/{}", filesystem.identity.id)).cloned()).ok_or("the filesystem is missing")?;
            assert_eq!((native["ThroughputMode"].as_str(), native["ProvisionedThroughputInMibps"].as_f64()), (Some(mode), rate), "from {start:?}");
            assert_eq!(settled.observed.throughput, Some(throughput), "from {start:?}");
        }
        Ok(())
    })
}

#[rstest]
#[case::left_to_aws_in_several_zones(Redundancy::Regional, None, false)]
#[case::left_to_aws_in_one_zone(Redundancy::Zonal, None, true)]
#[case::turned_on(Redundancy::Regional, Some(true), true)]
#[case::turned_off(Redundancy::Zonal, Some(false), false)]
fn efs_backs_a_filesystem_up_as_its_order_states_or_else_as_aws_decides(#[case] redundancy: Redundancy, #[case] stated: Option<bool>, #[case] kept: bool) -> Outcome {
    online(Shelf::aws(filesystems), async |internet| {
        let filesystems: &dyn Supplier<SharedFilesystem> = &accounts::aws(internet, REGION).await.in_zone(Some("eu-central-1a"));
        let request = |automatic_backups| Request { redundancy, automatic_backups, ..EFS };
        let filesystem = ordered(filesystems, request(stated)).await?;
        assert_eq!(filesystem.observed.automatic_backups, Some(kept), "as ordered");
        let changes = [None, Some(kept), Some(!kept)].map(|desired| filesystems.compare(&filesystem, &request(desired)).differences.into_iter().map(|difference| difference.field).collect::<Vec<_>>());
        assert_eq!(changes, [vec![], vec![], vec!["automaticBackups"]], "an order that leaves them out changes nothing");
        let reference = filesystems.record(&filesystem, filesystem.owning_request()).await?;
        for desired in [Some(!kept), None] {
            let settled = filesystems.settle(&reference, &request(desired), Uuid::new_v4(), Duration::from_mins(1)).await?;
            assert_eq!(settled.observed.automatic_backups, Some(!kept), "after {desired:?}");
        }
        Ok(())
    })
}

#[test]
fn an_efs_filesystem_of_one_zone_is_ordered_by_the_name_that_the_id_of_the_zone_stands_for() -> Outcome {
    let shelf = Arc::new(Shelf::aws(|objects| objects.stock("AvailabilityZones", "AvailabilityZones/euc1-az2", &json!({ "zoneId": "euc1-az2", "zoneName": "eu-central-1a" }))));
    online(Arc::clone(&shelf), async |internet| {
        let account = accounts::aws(internet, REGION).await;
        let [known, unknown] = ["euc1-az2", "euc1-az9"].map(|zone| account.in_zone(Some(zone)));
        let [known, unknown]: [&dyn Supplier<SharedFilesystem>; 2] = [&known, &unknown];
        let zonal = Request { redundancy: Redundancy::Zonal, ..EFS };
        let id = known.create(zonal, Uuid::new_v4()).await?.id.ok_or("the filesystem has no ID")?;
        let zone = shelf.change(|objects| objects.get(&format!("file-systems/{id}")).map(|native| native["AvailabilityZoneName"].clone()));
        assert_eq!(zone, Some(json!("eu-central-1a")), "EFS takes no ID of a zone");
        let refusal = unknown.create(zonal, Uuid::new_v4()).await.err().and_then(|error| error.refusal());
        assert_matches!(refusal, Some(Refusal::Invalid(_)), "no zone has this ID");
        Ok(())
    })
}

#[test]
fn a_region_without_aws_backup_backs_no_filesystem_up() -> Outcome {
    let shelf = Shelf::aws(|objects| {
        filesystems(objects);
        objects.stock("backup-policy", "file-systems/fs-1/backup-policy", &json!({ "__type": "ValidationException", "Message": "AWS Backup is not available in this region" }));
    });
    online(shelf, async |internet| {
        let filesystems: &dyn Supplier<SharedFilesystem> = &accounts::aws(internet, REGION).await;
        let filesystem = filesystems.read(Lookup::Id("fs-1")).await?.ok_or("the filesystem is missing")?;
        assert_eq!(filesystem.observed.automatic_backups, Some(false));
        Ok(())
    })
}
