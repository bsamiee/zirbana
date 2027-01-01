use core::{assert_matches, num::NonZero};
use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Lookup, Refusal, Supplier, http::parse};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, accounts, bought, online};
use zirbana_volumes::filesystems::{Files, MountTarget, MountTargetRequest, Redundancy, Request, SharedFilesystem, Tls};
use zirbana_volumes::{Host, Locality, Transport, Tunnel};

use super::{EFS, WITHIN, ordered};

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
        let account = &accounts::aws(internet, REGION).await;
        let filesystems: &dyn Supplier<SharedFilesystem> = account;
        let filesystem = filesystems.read(Lookup::Id("fs-1")).await?.ok_or("the filesystem is missing")?;
        assert_eq!((filesystem.observed.tls, filesystem.observed.automatic_backups), (Tls::Accepted, Some(false)), "before its change, in a region without AWS Backup");
        filesystems.apply(&filesystem, &EFS, Uuid::new_v4()).await?;
        let changed = policy("fs-1").ok_or("the policy is missing")?;
        assert_eq!((&changed["Id"], &changed["Statement"][0]), (&json!("team"), &readers), "{changed}");
        let open = bought(filesystems, EFS, Uuid::new_v4()).await?;
        let early = Supplier::<MountTarget>::check(account, &MountTargetRequest { filesystem: &open, subnet: "subnet-a", security_groups: None });
        assert_matches!(early.err().and_then(|error| error.refusal()), Some(Refusal::State(_)), "nobody mounts a new one while it takes plain connections");
        let fresh = ordered(filesystems, EFS).await?;
        let clients = policy(&fresh.identity.id).ok_or("the policy of a new filesystem is missing")?;
        assert_eq!((&clients["Statement"][0]["Effect"], clients["Statement"].as_array().map(Vec::len)), (&json!("Allow"), Some(2)), "an explicit policy replaces the default grant: {clients}");
        let secured = filesystems.read(Lookup::Id("fs-1")).await?.ok_or("the filesystem is missing")?;
        let found = [secured, fresh].map(|filesystem| (filesystem.observed.tls, filesystem.observed.automatic_backups));
        assert_eq!(found, [(Tls::Required, Some(false)); 2], "after their change, without backups that nobody ordered");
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
        let (filesystems, targets): (&dyn Supplier<SharedFilesystem>, &dyn Supplier<MountTarget>) = (account, account);
        let refused = filesystems.remove(&filesystems.record(&filesystem, filesystem.owning_request()).await?, Uuid::new_v4(), WITHIN).await;
        assert_matches!(refused.err().and_then(|error| error.refusal()), Some(Refusal::State(_)), "machines have it mounted");
        let groups = ["sg-1".to_owned()].into();
        let guarded = targets.change(&targets.record(&first, first.owning_request()).await?, &&groups, Uuid::new_v4(), WITHIN).await?;
        assert_eq!(guarded.observed.security_groups, Some(groups), "who reaches the target");
        Ok(())
    })
}

#[test]
fn an_efs_filesystem_of_one_zone_is_ordered_by_the_name_of_its_zone_with_the_backups_aws_turns_on() -> Outcome {
    let shelf = Arc::new(Shelf::aws(|objects| objects.stock("AvailabilityZones/euc1-az2", &json!({ "zoneId": "euc1-az2", "zoneName": "eu-central-1a" }))));
    online(Arc::clone(&shelf), async |internet| {
        let (account, zonal) = (accounts::aws(internet, REGION).await, Request { redundancy: Redundancy::Zonal, ..EFS });
        let [named, known, unknown] = ["eu-central-1a", "euc1-az2", "euc1-az9"].map(|zone| account.in_zone(Some(zone)));
        let [named, known, unknown]: [&dyn Supplier<SharedFilesystem>; 3] = [&named, &known, &unknown];
        for stated in [None, Some(true), Some(false)] {
            let filesystem = ordered(named, Request { automatic_backups: stated, ..zonal }).await?;
            assert_eq!(filesystem.observed.automatic_backups, Some(stated.unwrap_or(true)), "ordered with {stated:?}");
        }
        let id = known.create(zonal, Uuid::new_v4()).await?.id.ok_or("the filesystem has no ID")?;
        let zone = shelf.change(|objects| objects.get(&format!("file-systems/{id}")).map(|native| native["AvailabilityZoneName"].clone()));
        assert_eq!(zone, Some(json!("eu-central-1a")), "EFS takes no ID of a zone");
        let refusal = unknown.create(zonal, Uuid::new_v4()).await.err().and_then(|error| error.refusal());
        assert_matches!(refusal, Some(Refusal::Invalid(_)), "no zone has this ID");
        Ok(())
    })
}
