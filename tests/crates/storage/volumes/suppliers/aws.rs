use core::{assert_matches, num::NonZero};
use std::sync::Arc;

use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Lookup, Refusal, Supplier, http::parse};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, accounts, bought, online};
use zirbana_volumes::filesystems::{Files, MountTarget, MountTargetRequest, Redundancy, Request, SharedFilesystem, Tls};
use zirbana_volumes::{Host, Locality, Transport, Tunnel};

use super::{EFS, ordered};

// --- [VALUES] --------------------------------------------------------------------------

const REGION: &str = "eu-central-1";

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn filesystems(objects: &mut Objects) {
    for (subnet, zone, id) in [("subnet-a", "eu-central-1a", "euc1-az2"), ("subnet-b", "eu-central-1b", "euc1-az3")] {
        objects.stock(&format!("Subnets/{subnet}"), &json!({ "subnetId": subnet, "vpcId": "vpc-1", "availabilityZone": zone, "availabilityZoneId": id }));
    }
    objects.stock("file-systems/fs-1", &json!({ "FileSystemId": "fs-1", "CreationToken": "console" }));
    let target = json!({
        "MountTargetId": "fsmt-1", "FileSystemId": "fs-1", "SubnetId": "subnet-b", "VpcId": "vpc-1", "AvailabilityZoneName": "eu-central-1b", "AvailabilityZoneId": "euc1-az3", "IpAddress": "10.0.1.5",
    });
    objects.stock("mount-targets/fsmt-1", &target);
    objects.stock("mount-targets/fsmt-1/security-groups", &json!({ "SecurityGroups": ["sg-default"] }));
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_efs_filesystem_takes_no_connection_without_tls_and_keeps_the_policy_of_its_team() -> Outcome {
    let readers = json!({ "Effect": "Allow", "Principal": { "AWS": "arn:aws:iam::123456789012:role/readers" }, "Action": ["elasticfilesystem:ClientMount"] });
    let team = json!({ "Version": "2012-10-17", "Id": "team", "Statement": readers }).to_string();
    let shelf = Arc::new(Shelf::aws(move |objects| {
        filesystems(objects);
        objects.stock("file-systems/fs-1/policy", &json!({ "FileSystemId": "fs-1", "Policy": team }));
        objects.stock("file-systems/fs-1/backup-policy", &json!({ "__type": "ValidationException", "Message": "AWS Backup is not available in this region" }));
    }));
    let policy = |id: &str| shelf.change(|objects| parse::<Value>(objects.get(&format!("file-systems/{id}/policy"))?["Policy"].as_str()?.as_bytes()).ok());
    online(Arc::clone(&shelf), async |internet| {
        let filesystems: &dyn Supplier<SharedFilesystem> = &accounts::aws(internet, REGION).await;
        let filesystem = filesystems.read(Lookup::Id("fs-1")).await?.ok_or("the filesystem is missing")?;
        assert_eq!((filesystem.observed.tls, filesystem.observed.automatic_backups), (Tls::Accepted, Some(false)), "before its change, in a region without AWS Backup");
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
            let options = export.options(const { NonZero::new(4).unwrap() }).collect::<Vec<_>>();
            assert_eq!((options, export.transport), (vec!["vers=4.1".to_owned()], Transport::Tunnel(Tunnel { name: name.clone(), .. })), "a tunnel carries one connection");
        }
        Ok(())
    })
}

#[rstest]
#[case::in_several_zones(Redundancy::Regional, false)]
#[case::in_one_zone(Redundancy::Zonal, true)]
fn efs_backs_a_new_filesystem_up_as_its_order_states_or_else_as_aws_decides(#[case] redundancy: Redundancy, #[case] is_usual: bool) -> Outcome {
    online(Shelf::aws(filesystems), async |internet| {
        let filesystems: &dyn Supplier<SharedFilesystem> = &accounts::aws(internet, REGION).await.in_zone(Some("eu-central-1a"));
        for stated in [None, Some(true), Some(false)] {
            let filesystem = ordered(filesystems, Request { redundancy, automatic_backups: stated, ..EFS }).await?;
            assert_eq!(filesystem.observed.automatic_backups, Some(stated.unwrap_or(is_usual)), "ordered with {stated:?}");
        }
        Ok(())
    })
}

#[test]
fn an_efs_filesystem_of_one_zone_is_ordered_by_the_name_that_the_id_of_the_zone_stands_for() -> Outcome {
    let shelf = Arc::new(Shelf::aws(|objects| objects.stock("AvailabilityZones/euc1-az2", &json!({ "zoneId": "euc1-az2", "zoneName": "eu-central-1a" }))));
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
