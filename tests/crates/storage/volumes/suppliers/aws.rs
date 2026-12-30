use core::{num::NonZero, time::Duration};
use std::collections::BTreeMap;
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use reqwest::{Method, StatusCode, Url};
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::aws::{self, Account};
use zirbana_accounts::{Location, Lookup, Observation, ProviderError, Refusal, Supplier, aws_sdk::AccessKey, http::parse};
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Outcome, Reply, bought, online, reply};
use zirbana_volumes::filesystems::{Files, MountTarget, MountTargetChange, Redundancy, Request, Service, SharedFilesystem, Snapshot, Throughput, Tls};
use zirbana_volumes::{Host, Locality, Transport};

use super::{at, keeps_the_contract_of_filesystems, keeps_the_contract_of_mount_targets, merged, mounted, ordered};

// --- [VALUES] --------------------------------------------------------------------------

const EFS: Request<'static> = Request { redundancy: Redundancy::Regional, service: Service::Efs { throughput: Throughput::Elastic, automatic_backups: None } };

const FOREIGN: &str = "fs-0123456789abcdef0";

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Efs(Arc<Mutex<BTreeMap<String, Value>>>);

impl Efs {
    fn insert(&self, path: String, object: Value) { self.0.lock().insert(path, object); }

    fn listed(&self, collection: &str, matches: impl Fn(&Value) -> bool) -> Vec<Value> {
        let objects = self.0.lock();
        objects.iter().filter(|(path, object)| path.strip_prefix(collection).is_some_and(|id| !id.trim_start_matches('/').contains('/')) && matches(object)).map(|(_, object)| object.clone()).collect()
    }

    fn targets(&self, filesystem: &str) -> Vec<Value> { self.listed("mount-targets", |target| at(target, "/FileSystemId") == filesystem) }

    fn described(&self, filesystem: Value) -> Value {
        let targets = self.targets(at(&filesystem, "/FileSystemId").as_str().unwrap_or_default());
        merged(filesystem, json!({ "NumberOfMountTargets": targets.len() }))
    }

    fn filesystem(id: &str, body: &Value) -> Value {
        json!({
            "FileSystemId": id,
            "OwnerId": "123456789012",
            "CreationToken": at(body, "/CreationToken"),
            "CreationTime": 1_798_000_000,
            "LifeCycleState": "available",
            "NumberOfMountTargets": 0,
            "SizeInBytes": { "Value": 6_144 },
            "PerformanceMode": "generalPurpose",
            "ThroughputMode": body.get("ThroughputMode").cloned().unwrap_or_else(|| "bursting".into()),
            "ProvisionedThroughputInMibps": at(body, "/ProvisionedThroughputInMibps"),
            "AvailabilityZoneName": at(body, "/AvailabilityZoneName"),
            "Tags": body.get("Tags").cloned().unwrap_or_else(|| json!([])),
        })
    }

    fn mount(&self, filesystem: &str, subnet: &str, groups: &Value) -> Value {
        let id = format!("fsmt-{}", Uuid::new_v4().simple());
        let zone = subnet.trim_start_matches("subnet-");
        let target = json!({
            "MountTargetId": id,
            "FileSystemId": filesystem,
            "SubnetId": subnet,
            "LifeCycleState": "available",
            "IpAddress": format!("10.0.{}.5", subnet.len()),
            "AvailabilityZoneName": format!("eu-central-1{zone}"),
            "AvailabilityZoneId": format!("euc1-{zone}"),
            "VpcId": "vpc-1"
        });
        self.insert(format!("mount-targets/{id}/security-groups"), json!({ "SecurityGroups": groups }));
        self.insert(format!("mount-targets/{id}"), target.clone());
        target
    }

    fn policy(&self, filesystem: &str) -> Option<Value> { parse(at(self.0.lock().get(&format!("file-systems/{filesystem}/policy"))?, "/Policy").as_str()?.as_bytes()).ok() }
}

#[async_trait]
impl Cloud for Efs {
    async fn answer(&self, request: zirbana_accounts_tests::Request<Bytes>) -> Reply {
        let Ok(address) = Url::parse("http://efs").and_then(|root| root.join(&request.uri().to_string())) else { return reply(StatusCode::BAD_REQUEST, "{}") };
        let parameter = |name: &str| address.query_pairs().find(|(field, _)| field == name).map(|(_, value)| value.into_owned());
        let path = address.path().trim_start_matches("/2015-02-01/");
        let body = parse::<Value>(request.body()).unwrap_or_default();
        let missing = || reply(StatusCode::NOT_FOUND, "{}");
        let conflict = || reply(StatusCode::CONFLICT, "{}");
        let answered = |status: StatusCode, body: &Value| reply(status, body.to_string());
        match (request.method().as_str(), &*path.split('/').collect::<Vec<_>>()) {
            ("POST", ["", ""]) => reply(
                StatusCode::OK,
                "<GetCallerIdentityResponse><GetCallerIdentityResult><Arn>arn:aws:iam::123456789012:user/deploy</Arn>\
                 <UserId>deploy</UserId><Account>123456789012</Account></GetCallerIdentityResult></GetCallerIdentityResponse>",
            ),
            ("GET", ["file-systems"]) => {
                let (id, token) = (parameter("FileSystemId"), parameter("CreationToken"));
                let filesystems = self.listed("file-systems", |filesystem| {
                    id.as_deref().is_none_or(|id| at(filesystem, "/FileSystemId") == id) && token.as_deref().is_none_or(|token| at(filesystem, "/CreationToken") == token)
                });
                if id.is_some() && filesystems.is_empty() {
                    missing()
                } else {
                    answered(StatusCode::OK, &json!({ "FileSystems": filesystems.into_iter().map(|filesystem| self.described(filesystem)).collect::<Vec<_>>() }))
                }
            }
            ("GET", ["mount-targets"]) => {
                let (id, filesystem) = (parameter("MountTargetId"), parameter("FileSystemId"));
                let targets = self.listed("mount-targets", |target| {
                    id.as_deref().is_none_or(|id| at(target, "/MountTargetId") == id) && filesystem.as_deref().is_none_or(|owner| at(target, "/FileSystemId") == owner)
                });
                if id.is_some() && targets.is_empty() { missing() } else { answered(StatusCode::OK, &json!({ "MountTargets": targets })) }
            }
            ("GET", _) => {
                let status = |object: &Value| if object.get("__type").is_some() { StatusCode::BAD_REQUEST } else { StatusCode::OK };
                self.0.lock().get(path).map_or_else(|| reply(StatusCode::NOT_FOUND, json!({ "__type": "PolicyNotFound" }).to_string()), |object| answered(status(object), object))
            }
            ("POST", ["file-systems"]) if self.listed("file-systems", |filesystem| at(filesystem, "/CreationToken") == at(&body, "/CreationToken")).is_empty() => {
                let made = Self::filesystem(&format!("fs-{}", Uuid::new_v4().simple()), &body);
                let address = format!("file-systems/{}", at(&made, "/FileSystemId").as_str().unwrap_or_default());
                if at(&body, "/Backup").as_bool().unwrap_or_else(|| at(&body, "/AvailabilityZoneName").is_string()) {
                    self.insert(format!("{address}/backup-policy"), json!({ "BackupPolicy": { "Status": "ENABLED" } }));
                }
                self.insert(address, made.clone());
                answered(StatusCode::CREATED, &made)
            }
            ("POST", ["mount-targets"]) if self.listed("mount-targets", |target| ["/FileSystemId", "/SubnetId"].iter().all(|field| at(target, field) == at(&body, field))).is_empty() => {
                let [filesystem, subnet] = ["/FileSystemId", "/SubnetId"].map(|field| at(&body, field).as_str().unwrap_or_default());
                answered(StatusCode::OK, &self.mount(filesystem, subnet, &body.get("SecurityGroups").cloned().unwrap_or_else(|| json!(["sg-default"]))))
            }
            ("POST", ["file-systems" | "mount-targets"]) => conflict(),
            ("POST", ["resource-tags", id]) => self.0.lock().get_mut(&format!("file-systems/{id}")).map_or_else(missing, |filesystem| {
                let [present, given] = [at(filesystem, "/Tags"), at(&body, "/Tags")].map(|tags| tags.as_array().cloned().unwrap_or_default());
                let others = present.into_iter().filter(|tag| !given.iter().any(|other| at(other, "/Key") == at(tag, "/Key"))).collect::<Vec<_>>();
                let tags = [others, given].concat();
                *filesystem = merged(filesystem.take(), json!({ "Tags": tags }));
                reply(StatusCode::OK, "")
            }),
            ("PUT", ["file-systems", id]) => self.0.lock().get_mut(&format!("file-systems/{id}")).map_or_else(missing, |filesystem| {
                let [mode, rate] = ["/ThroughputMode", "/ProvisionedThroughputInMibps"].map(|field| at(&body, field));
                *filesystem = merged(filesystem.take(), json!({ "ThroughputMode": mode, "ProvisionedThroughputInMibps": rate }));
                answered(StatusCode::ACCEPTED, filesystem)
            }),
            ("PUT", ["file-systems", id, "policy"]) => {
                let policy = json!({ "FileSystemId": id, "Policy": at(&body, "/Policy") });
                self.insert(path.to_owned(), policy.clone());
                answered(StatusCode::OK, &policy)
            }
            ("PUT", ["file-systems", _, "backup-policy"]) => {
                let status = if at(&body, "/BackupPolicy/Status") == "ENABLED" { "ENABLING" } else { "DISABLING" };
                let policy = json!({ "BackupPolicy": { "Status": status } });
                self.insert(path.to_owned(), policy.clone());
                answered(StatusCode::OK, &policy)
            }
            ("PUT", ["mount-targets", _, "security-groups"]) => {
                self.insert(path.to_owned(), body);
                reply(StatusCode::NO_CONTENT, "")
            }
            ("DELETE", ["file-systems", id]) if !self.targets(id).is_empty() => conflict(),
            ("DELETE", _) => {
                let mut objects = self.0.lock();
                let exists = objects.remove(path).is_some();
                objects.retain(|child, _| !child.starts_with(&format!("{path}/")));
                if exists { reply(StatusCode::NO_CONTENT, "") } else { missing() }
            }
            _ => missing(),
        }
    }

    async fn reset(&self) -> Outcome {
        self.0.lock().clear();
        self.insert(format!("file-systems/{FOREIGN}"), Self::filesystem(FOREIGN, &json!({ "CreationToken": "console" })));
        self.mount(FOREIGN, "subnet-z", &json!(["sg-default"]));
        Ok(())
    }

    fn writes(&self, request: &zirbana_accounts_tests::Request<Bytes>) -> bool { request.method() != Method::GET && request.uri().path() != "/" }
}

pub(super) async fn account(internet: &Internet) -> Account {
    let credential = aws::Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None });
    let config = aws::connect(credential, Some("eu-central-1")).await.into_builder().endpoint_url(&internet.address).build();
    Account::new(&config, Location { region: Some("eu-central-1".to_owned()), zone: None })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn efs_keeps_the_contract() -> Outcome {
    online(Efs::default(), async |internet| {
        let account = &account(internet).await;
        keeps_the_contract_of_filesystems(internet, account, EFS).await?;
        keeps_the_contract_of_mount_targets(internet, account, account, EFS, "subnet-a").await
    })
}

#[test]
fn an_efs_filesystem_takes_no_connection_without_tls_and_keeps_the_policy_of_its_team() -> Outcome {
    let efs = Efs::default();
    online(efs.clone(), async |internet| {
        let account = account(internet).await;
        let filesystems: &dyn Supplier<SharedFilesystem> = &account;
        let readers = json!({ "Effect": "Allow", "Principal": { "AWS": "arn:aws:iam::123456789012:role/readers" }, "Action": "elasticfilesystem:ClientMount" });
        efs.insert(format!("file-systems/{FOREIGN}/policy"), json!({ "FileSystemId": FOREIGN, "Policy": json!({ "Version": "2012-10-17", "Id": "team", "Statement": readers }).to_string() }));
        let filesystem = filesystems.read(Lookup::Id(FOREIGN)).await?.ok_or("the filesystem is missing")?;
        assert_eq!(filesystem.observed.tls, Tls::Accepted, "before its change");
        filesystems.apply(&filesystem, &EFS, Uuid::new_v4()).await?;
        let policy = efs.policy(FOREIGN).ok_or("the policy is missing")?;
        assert_eq!((at(&policy, "/Id"), at(&policy, "/Statement/0")), (&json!("team"), &readers), "{policy}");
        let fresh = ordered(filesystems, EFS).await?;
        let clients = efs.policy(&fresh.identity.id).ok_or("the policy of a new filesystem is missing")?;
        assert_eq!((at(&clients, "/Statement/0/Effect"), at(&clients, "/Statement").as_array().map(Vec::len)), (&json!("Allow"), Some(2)), "an explicit policy replaces the default grant: {clients}");
        let secured = filesystems.read(Lookup::Id(FOREIGN)).await?.ok_or("the filesystem is missing")?;
        assert_eq!([secured.observed.tls, fresh.observed.tls], [Tls::Required; 2]);
        Ok(())
    })
}

#[rstest]
#[case::text(json!("false"))]
#[case::boolean(json!(false))]
#[case::list(json!(["false"]))]
fn a_policy_that_already_denies_plain_connections_stays_as_its_team_wrote_it(#[case] secure: Value) -> Outcome {
    let efs = Efs::default();
    online(efs.clone(), async |internet| {
        let filesystems: &dyn Supplier<SharedFilesystem> = &account(internet).await;
        let denial = json!({ "Sid": "tls", "Effect": "Deny", "Principal": "*", "Action": ["elasticfilesystem:*"], "Condition": { "Bool": { "aws:SecureTransport": secure } } });
        efs.insert(format!("file-systems/{FOREIGN}/policy"), json!({ "FileSystemId": FOREIGN, "Policy": json!({ "Version": "2012-10-17", "Statement": [denial] }).to_string() }));
        let filesystem = filesystems.read(Lookup::Id(FOREIGN)).await?.ok_or("the filesystem is missing")?;
        assert!(!filesystems.compare(&filesystem, &EFS).differences.iter().any(|difference| difference.field == "tls"), "{:?}", filesystem.observed);
        Ok(())
    })
}

#[test]
fn an_efs_mount_target_waits_for_tls_and_holds_up_the_removal_of_its_filesystem() -> Outcome {
    online(Efs::default(), async |internet| {
        let account = &account(internet).await;
        let (filesystems, targets): (&dyn Supplier<SharedFilesystem>, &dyn Supplier<MountTarget>) = (account, account);
        let owner = Uuid::new_v4();
        let open = bought(filesystems, EFS, owner).await?;
        internet.written();
        let early = mounted(targets, &open, "subnet-a").await.err().and_then(|error| error.downcast_ref().and_then(ProviderError::refusal));
        assert!(matches!(early, Some(Refusal::State(_))) && internet.written() == 0, "a filesystem that takes plain connections: {early:?}");
        let filesystem = ordered(filesystems, EFS).await?;
        let target = mounted(targets, &filesystem, "subnet-a").await?;
        let reference = filesystems.record(&filesystem, filesystem.owning_request()).await?;
        internet.written();
        let refusal = filesystems.remove(&reference, owner).await.err().and_then(|error| error.refusal());
        assert!(matches!(refusal, Some(Refusal::State(_))) && internet.written() == 0, "a mounted filesystem: {refusal:?}");
        let groups = ["sg-1".to_owned()].into();
        targets.apply(&target, &MountTargetChange { security_groups: &groups }, owner).await?;
        let changed = targets.read(Lookup::Id(&target.identity.id)).await?.ok_or("the mount target is missing")?;
        assert_eq!(changed.observed.security_groups, Some(groups));
        targets.delete(&target, owner).await?;
        filesystems.remove(&reference, owner).await?;
        assert_eq!(filesystems.read(Lookup::Id(&filesystem.identity.id)).await?, None, "after its last mount target");
        Ok(())
    })
}

#[test]
fn a_machine_mounts_efs_from_its_own_zone_through_a_tunnel_to_the_filesystem() -> Outcome {
    online(Efs::default(), async |internet| {
        let account = &account(internet).await;
        let filesystem = ordered(account, EFS).await?;
        let unserved = account.export(&filesystem, &Locality { .. }).await.err().and_then(|error| error.refusal());
        assert!(matches!(unserved, Some(Refusal::State(_))), "without a mount target: {unserved:?}");
        let targets = [mounted(account, &filesystem, "subnet-a").await?, mounted(account, &filesystem, "subnet-bb").await?];
        for (zone, target) in [("euc1-bb", &targets[1]), ("euc1-a", &targets[0])] {
            let export = account.export(&filesystem, &Locality { zone: Some(zone.to_owned()), .. }).await?;
            let name = format!("{}.efs.eu-central-1.amazonaws.com", filesystem.identity.id);
            assert_eq!((export.host.to_string(), export.locality.zone.as_deref()), (target.observed.address.ok_or("no address")?.to_string(), Some(zone)));
            assert_eq!((export.transport, export.connections.map(NonZero::get)), (Transport::Tunnel { name: name.clone(), authority: None }, Some(1)));
            assert_eq!(filesystem.observed.export.as_ref().map(|export| &export.host), Some(&Host::Domain(name)));
        }
        Ok(())
    })
}

#[rstest]
#[case::elastic(Throughput::Elastic, "elastic", None)]
#[case::bursting(Throughput::Bursting, "bursting", None)]
#[case::provisioned(NonZero::new(128).map_or(Throughput::Elastic, Throughput::Provisioned), "provisioned", Some(128.0))]
fn efs_moves_between_its_throughput_modes(#[case] throughput: Throughput, #[case] mode: &str, #[case] rate: Option<f64>) -> Outcome {
    let efs = Efs::default();
    online(efs.clone(), async |internet| {
        let account = account(internet).await;
        let filesystems: &dyn Supplier<SharedFilesystem> = &account;
        for start in [Throughput::Elastic, Throughput::Provisioned(const { NonZero::new(64).unwrap() })] {
            let filesystem = ordered(filesystems, Request { service: Service::Efs { throughput: start, automatic_backups: None }, ..EFS }).await?;
            let reference = filesystems.record(&filesystem, filesystem.owning_request()).await?;
            let settled = filesystems.settle(&reference, &Request { service: Service::Efs { throughput, automatic_backups: None }, ..EFS }, Uuid::new_v4(), Duration::from_mins(1)).await?;
            let native = efs.0.lock().get(&format!("file-systems/{}", filesystem.identity.id)).cloned().unwrap_or_default();
            assert_eq!((at(&native, "/ThroughputMode").as_str(), at(&native, "/ProvisionedThroughputInMibps").as_f64()), (Some(mode), rate), "from {start:?}");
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
    online(Efs::default(), async |internet| {
        let location = Location { region: Some("eu-central-1".to_owned()), zone: Some("eu-central-1a".to_owned()) };
        let filesystems: &dyn Supplier<SharedFilesystem> = &Account::new(account(internet).await.config(), location);
        let request = |automatic_backups| Request { redundancy, service: Service::Efs { throughput: Throughput::Elastic, automatic_backups } };
        let compared = |filesystem: &Observation<SharedFilesystem>, automatic_backups| {
            let differences = filesystems.compare(filesystem, &request(automatic_backups)).differences;
            differences.into_iter().map(|difference| difference.field.to_string()).collect::<Vec<_>>()
        };
        let filesystem = ordered(filesystems, request(stated)).await?;
        assert_eq!(filesystem.observed.automatic_backups, Some(kept), "as ordered");
        assert_eq!([None, Some(kept), Some(!kept)].map(|desired| compared(&filesystem, desired)), [vec![], vec![], vec!["automaticBackups".to_owned()]]);
        let reference = filesystems.record(&filesystem, filesystem.owning_request()).await?;
        for desired in [Some(!kept), None] {
            let settled = filesystems.settle(&reference, &request(desired), Uuid::new_v4(), Duration::from_mins(1)).await?;
            assert_eq!((settled.observed.automatic_backups, compared(&settled, None)), (Some(!kept), vec![]), "after {desired:?}");
        }
        Ok(())
    })
}

#[test]
fn a_region_without_aws_backup_backs_no_filesystem_up() -> Outcome {
    let efs = Efs::default();
    online(efs.clone(), async |internet| {
        let filesystems: &dyn Supplier<SharedFilesystem> = &account(internet).await;
        efs.insert(format!("file-systems/{FOREIGN}/backup-policy"), json!({ "__type": "ValidationException", "Message": "AWS Backup is not available in this region" }));
        let filesystem = filesystems.read(Lookup::Id(FOREIGN)).await?.ok_or("the filesystem is missing")?;
        assert_eq!(filesystem.observed.automatic_backups, Some(false));
        Ok(())
    })
}

#[test]
fn a_change_efs_has_no_call_for_is_refused_before_a_request_is_sent() -> Outcome {
    online(Efs::default(), async |internet| {
        let account = &account(internet).await;
        let (filesystems, snapshots): (&dyn Supplier<SharedFilesystem>, &dyn Supplier<Snapshot>) = (account, account);
        let filesystem = ordered(filesystems, EFS).await?;
        let reference = filesystems.record(&filesystem, filesystem.owning_request()).await?;
        internet.written();
        let zonal = Request { redundancy: Redundancy::Zonal, ..EFS };
        let refusals = [
            filesystems.change(&reference, &zonal, Uuid::new_v4()).await.err().and_then(|error| error.refusal()),
            snapshots.create(&filesystem, Uuid::new_v4()).await.err().and_then(|error| error.refusal()),
        ];
        assert!(matches!(refusals, [Some(Refusal::Unsupported(_)), Some(Refusal::Unsupported(_))]), "{refusals:?}");
        let differences = filesystems.compare(&filesystem, &zonal).differences;
        assert_eq!((differences.iter().map(|difference| &*difference.field).collect::<Vec<_>>(), internet.written()), (vec!["redundancy"], 0));
        Ok(())
    })
}
