use core::{future::ready, num::NonZero};
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_efs::operation::describe_backup_policy::DescribeBackupPolicyError;
use aws_sdk_efs::operation::describe_file_system_policy::DescribeFileSystemPolicyError;
use aws_sdk_efs::operation::describe_file_systems::builders::DescribeFileSystemsFluentBuilder;
use aws_sdk_efs::operation::describe_mount_targets::builders::DescribeMountTargetsFluentBuilder;
use aws_sdk_efs::types::{BackupPolicy, FileSystemDescription, LifeCycleState, MountTargetDescription, Status, Tag, ThroughputMode};
use aws_sdk_efs::{Client, config::Builder};
use aws_smithy_types_convert::date_time::DateTimeExt;
use futures::future::{OptionFuture, join};
use futures::{Stream, StreamExt, TryFutureExt, TryStreamExt, stream, stream::BoxStream};
use rust_decimal::prelude::ToPrimitive;
use serde_json::{Value, json};
use url::Host;
use uuid::Uuid;
use zirbana_accounts::aws::ec2::Regional;
use zirbana_accounts::aws::{Account, PROVIDER, items, read_error, regional_domain, write_error};
use zirbana_accounts::aws_sdk::SafeMutationRetries;
use zirbana_accounts::aws_sdk::policies::{Effect, Policy, Statement};
use zirbana_accounts::{Condition, Discovery, Guarantees, Idempotency, Location, Mutations, Observation, Operation, Owner, ProviderError, Refusal, Scope, Submission, Supplier, http, present};

use super::{Capabilities, Files, MountTarget, MountTargetRequest, Redundancy, Request, Setting, SharedFilesystem, Snapshot, Tls};
use crate::export::{Export, Transport, Tunnel, Version};
use crate::throughput::Throughput;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCOUNTS]

fn writer(account: &Account, location: &Location) -> Client { Client::from_conf(Builder::from(&account.at(location)).retry_classifier(SafeMutationRetries).build()) }

fn tag(key: &str, owner: Uuid) -> Result<Tag, ProviderError> { Tag::builder().key(key).value(owner.to_string()).build().map_err(ProviderError::sdk(PROVIDER, "name an owner on the EFS filesystem")) }

async fn put_tag(account: &Account, location: &Location, filesystem: &str, tag: Tag) -> Result<Operation, ProviderError> {
    writer(account, location).tag_resource().resource_id(filesystem).tags(tag).send().await.map(|_| Operation::default()).map_err(write_error)
}

fn existing<Native: Send + 'static>(
    rows: impl Stream<Item = Result<Native, ProviderError>> + Send + 'static,
    state: fn(&Native) -> &LifeCycleState,
) -> BoxStream<'static, Result<Native, ProviderError>> {
    rows.filter_map(|row| ready(present(row).transpose())).try_filter(move |native| ready(*state(native) != LifeCycleState::Deleted)).boxed()
}

fn condition(state: &LifeCycleState, message: Option<String>) -> Condition {
    match state {
        LifeCycleState::Available => Condition::Ready,
        LifeCycleState::Deleting => Condition::Leaving,
        LifeCycleState::Error => Condition::Failed(message.unwrap_or_else(|| "EFS reports an error and names no reason".to_owned())),
        _ => Condition::Pending,
    }
}

// --- [FILESYSTEMS]

#[async_trait]
impl Supplier<SharedFilesystem> for Account {
    fn guarantees(&self) -> Guarantees { Guarantees { idempotency: Idempotency::Name, .. } }

    fn capabilities(&self) -> Capabilities { Capabilities { changeable: &[Setting::Throughput, Setting::AutomaticBackups, Setting::Tls], .. } }

    fn list(&self) -> Discovery<'_, SharedFilesystem> { discover_filesystems(self, |call| call) }

    async fn find_by_id(&self, id: &str) -> Result<Option<Observation<SharedFilesystem>>, ProviderError> {
        PROVIDER.unique(id, discover_filesystems(self, |call| call.file_system_id(id)).try_collect::<Vec<_>>().await?)
    }

    async fn find_order(&self, _: &Request<'_>, owner: Uuid) -> Result<Option<Observation<SharedFilesystem>>, ProviderError> {
        discover_filesystems(self, |call| call.creation_token(owner.to_string())).try_next().await
    }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let zone = match request.redundancy {
            Redundancy::Regional => None,
            Redundancy::Zonal => Some(self.zone_name(None).await?.ok_or_else(|| PROVIDER.refuse("a zonal EFS filesystem", "it needs a zone"))?),
        };
        let (mode, rate) = request.throughput.map(throughput_mode).unzip();
        let call = writer(self, self.location()).create_file_system().creation_token(owner.to_string()).encrypted(true).tags(tag(Owner::KEY, owner)?);
        let call = call.set_throughput_mode(mode).set_provisioned_throughput_in_mibps(rate.flatten()).set_availability_zone_name(zone).set_backup(request.automatic_backups);
        call.send().await.map(|native| Submission::new(native.file_system_id, ())).map_err(write_error)
    }

    async fn mark(&self, filesystem: &Observation<SharedFilesystem>, owner: Uuid) -> Result<Operation, ProviderError> {
        put_tag(self, &filesystem.location, &filesystem.identity.id, tag(Owner::KEY, owner)?).await
    }

    async fn apply(&self, filesystem: &Observation<SharedFilesystem>, desired: &Request<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let (id, client) = (&filesystem.identity.id, &writer(self, &filesystem.location));
        let SharedFilesystem { tls, throughput, automatic_backups, .. } = &filesystem.observed;
        let policy = (*tls == Tls::Accepted).then(async || {
            let policy = json!(secured(find_policy(client, id).await?)).to_string();
            client.put_file_system_policy().file_system_id(id).policy(policy).send().await.map(drop).map_err(write_error)
        });
        let throughput = desired.throughput.filter(|desired| Some(*desired) != *throughput).map(async |throughput| {
            let (mode, rate) = throughput_mode(throughput);
            client.update_file_system().file_system_id(id).throughput_mode(mode).set_provisioned_throughput_in_mibps(rate).send().await.map(drop).map_err(write_error)
        });
        let backups = desired.automatic_backups.filter(|desired| Some(*desired) != *automatic_backups).map(async |is_enabled| {
            let policy = BackupPolicy::builder().status(if is_enabled { Status::Enabled } else { Status::Disabled }).build();
            let policy = policy.map_err(ProviderError::sdk(PROVIDER, "state the backup policy of the EFS filesystem"))?;
            client.put_backup_policy().file_system_id(id).backup_policy(policy).send().await.map(drop).map_err(write_error)
        });
        Mutations::new().then(policy).then(throughput).then(backups).await
    }

    async fn delete(&self, filesystem: &Observation<SharedFilesystem>, _: Uuid) -> Result<Operation, ProviderError> {
        writer(self, &filesystem.location).delete_file_system().file_system_id(&filesystem.identity.id).send().await.map(|_| Operation::default()).map_err(write_error)
    }
}

fn throughput_mode(throughput: Throughput) -> (ThroughputMode, Option<f64>) {
    match throughput {
        Throughput::Bursting => (ThroughputMode::Bursting, None),
        Throughput::Elastic => (ThroughputMode::Elastic, None),
        Throughput::Provisioned(rate) => (ThroughputMode::Provisioned, Some(rate.get().into())),
    }
}

fn discover_filesystems<'scope>(
    account: &'scope Account,
    select: impl Fn(DescribeFileSystemsFluentBuilder) -> DescribeFileSystemsFluentBuilder + Send + 'scope,
) -> Discovery<'scope, SharedFilesystem> {
    let rows = account.regional(move |config| filesystems(select(Client::new(&config).describe_file_systems())));
    rows.map_ok(move |row| observe_filesystem(account, row)).try_buffered(account.limits().concurrency.get()).boxed()
}

async fn observe_filesystem(account: &Account, Regional { region, native, .. }: Regional<FileSystemDescription>) -> Result<Observation<SharedFilesystem>, ProviderError> {
    let id = &native.file_system_id;
    let name = format!("{id}.efs.{}", regional_domain(&region)?);
    let location = Location { zone: account.zone(native.availability_zone_id(), native.availability_zone_name()), region: Some(region) };
    let client = Client::new(&account.at(&location));
    let (policy, has_backups) = join(find_policy(&client, id), has_automatic_backups(&client, id)).await;
    let rate = native.provisioned_throughput_in_mibps.and_then(|rate| NonZero::new(rate.ceil().to_u32()?));
    let observed = SharedFilesystem {
        redundancy: Some(if native.availability_zone_name.is_some() { Redundancy::Zonal } else { Redundancy::Regional }),
        throughput: match native.throughput_mode {
            Some(ThroughputMode::Bursting) => Some(Throughput::Bursting),
            Some(ThroughputMode::Elastic) => Some(Throughput::Elastic),
            Some(ThroughputMode::Provisioned) => rate.map(Throughput::Provisioned),
            _ => None,
        },
        automatic_backups: Some(has_backups?),
        tls: if policy?.as_ref().is_some_and(requires_tls) { Tls::Required } else { Tls::Accepted },
        export: Some(Export { host: Host::Domain(name.clone()), path: "/".to_owned(), version: Version::V4_1, connections: NonZero::new(1), transport: Transport::Tunnel(Tunnel { name, .. }), .. }),
        mount_targets: native.number_of_mount_targets.try_into().unwrap_or_default(),
        used_bytes: native.size_in_bytes.as_ref().and_then(|size| size.value.try_into().ok()),
        created_at: native.creation_time.to_jiff().ok(),
        ..
    };
    let owner = Owner::among(native.tags.iter().map(|tag| (tag.key(), tag.value())));
    Ok(Observation { name: native.name, location, ..Observation::new(id, id, owner, condition(&native.life_cycle_state, None), observed) })
}

pub(crate) fn filesystems(call: DescribeFileSystemsFluentBuilder) -> BoxStream<'static, Result<FileSystemDescription, ProviderError>> {
    existing(items(call.into_paginator().items().send()), FileSystemDescription::life_cycle_state)
}

async fn read_filesystem(client: &Client, id: &str) -> Result<Option<FileSystemDescription>, ProviderError> { filesystems(client.describe_file_systems().file_system_id(id)).try_next().await }

// --- [BACKUPS]

async fn has_automatic_backups(client: &Client, id: &str) -> Result<bool, ProviderError> {
    let has_none = |failure: &DescribeBackupPolicyError| failure.is_policy_not_found() || failure.is_validation_exception();
    let answer = match client.describe_backup_policy().file_system_id(id).send().await {
        Err(failure) if failure.as_service_error().is_some_and(has_none) => return Ok(false),
        answer => answer.map_err(read_error)?,
    };
    Ok(answer.backup_policy.is_some_and(|policy| matches!(policy.status, Status::Enabled | Status::Enabling)))
}

// --- [POLICIES]

fn requires_tls(policy: &Policy) -> bool {
    let covers_mounts = |action: &String| matches!(action.as_str(), "*" | "elasticfilesystem:*" | "elasticfilesystem:ClientMount");
    let is_plain = |condition: &Value| [json!("false"), json!(["false"]), json!(false), json!([false])].into_iter().any(|secure| *condition == json!({ "Bool": { "aws:SecureTransport": secure } }));
    let denies = |Statement { effect, action, condition, .. }: &Statement| *effect == Effect::Deny && action.iter().any(covers_mounts) && condition.as_ref().is_some_and(is_plain);
    policy.statement.iter().any(|statement| denies(statement) && statement.covers_everyone())
}

fn secured(policy: Option<Policy>) -> Policy {
    let of_everyone = |effect, action: &[&str], condition: Value| Statement {
        effect,
        principal: Some(json!({ "AWS": "*" })),
        action: action.iter().map(|action| (*action).to_owned()).collect(),
        condition: Some(json!({ "Bool": condition })),
        ..Statement::default()
    };
    let clients = ["elasticfilesystem:ClientMount", "elasticfilesystem:ClientRootAccess", "elasticfilesystem:ClientWrite"];
    let Policy { statement, others } = policy.unwrap_or_else(|| vec![of_everyone(Effect::Allow, &clients, json!({ "elasticfilesystem:AccessedViaMountTarget": "true" }))].into());
    let denial = of_everyone(Effect::Deny, &["*"], json!({ "aws:SecureTransport": "false" }));
    Policy { statement: statement.into_iter().chain([denial]).collect(), others }
}

async fn find_policy(client: &Client, id: &str) -> Result<Option<Policy>, ProviderError> {
    let answer = match client.describe_file_system_policy().file_system_id(id).send().await {
        Err(failure) if failure.as_service_error().is_some_and(DescribeFileSystemPolicyError::is_policy_not_found) => return Ok(None),
        answer => answer.map_err(read_error)?,
    };
    answer.policy.map(|text| http::parse(text.as_bytes())).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the EFS file system policy"))
}

// --- [MOUNT_TARGETS]

#[async_trait]
impl Supplier<MountTarget> for Account {
    fn guarantees(&self) -> Guarantees { Guarantees { idempotency: Idempotency::Name, .. } }

    fn list(&self) -> Discovery<'_, MountTarget> { discover_targets(self, every_mount_target) }

    async fn find_by_id(&self, id: &str) -> Result<Option<Observation<MountTarget>>, ProviderError> {
        PROVIDER.unique(id, discover_targets(self, |client| mount_targets(client.describe_mount_targets().mount_target_id(id))).try_collect::<Vec<_>>().await?)
    }

    fn check(&self, MountTargetRequest { filesystem, .. }: &MountTargetRequest<'_>) -> Result<(), ProviderError> {
        let is_guarded = filesystem.owner.is_none() || filesystem.observed.tls == Tls::Required;
        is_guarded.ok_or_else(|| PROVIDER.refuse(&filesystem.identity.id, Refusal::State("it takes connections without TLS until its change is applied")))
    }

    async fn find_order(&self, request: &MountTargetRequest<'_>, _: Uuid) -> Result<Option<Observation<MountTarget>>, ProviderError> {
        Ok(self.mount_targets(request.filesystem).await?.into_iter().find(|target| target.observed.subnet.as_deref() == Some(request.subnet)))
    }

    async fn create(&self, MountTargetRequest { filesystem, subnet, security_groups }: MountTargetRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (id, location) = (&filesystem.identity.id, &filesystem.location);
        let mark = tag(&target_key(subnet), owner)?;
        let is_marked = read_filesystem(&Client::new(&self.at(location)), id).await?.is_some_and(|native| native.tags.contains(&mark));
        OptionFuture::from((!is_marked).then(|| put_tag(self, location, id, mark))).await.transpose()?;
        let groups = security_groups.map(|groups| groups.iter().cloned().collect());
        let created = writer(self, location).create_mount_target().file_system_id(id).subnet_id(subnet).set_security_groups(groups).send().await.map_err(write_error);
        created.map(|native| Submission::new(native.mount_target_id, ())).map_err(|error| if is_marked { error } else { error.unconfirmed() })
    }

    async fn mark(&self, target: &Observation<MountTarget>, owner: Uuid) -> Result<Operation, ProviderError> {
        let subnet = target.observed.subnet.as_deref().ok_or_else(|| ProviderError::incomplete(PROVIDER, &target.identity.id))?;
        put_tag(self, &target.location, &target.observed.filesystem, tag(&target_key(subnet), owner)?).await
    }

    async fn apply(&self, target: &Observation<MountTarget>, security_groups: &&BTreeSet<String>, _: Uuid) -> Result<Operation, ProviderError> {
        let groups = security_groups.iter().cloned().collect();
        let call = writer(self, &target.location).modify_mount_target_security_groups().mount_target_id(&target.identity.id).set_security_groups(Some(groups));
        call.send().await.map(|_| Operation::default()).map_err(write_error)
    }

    async fn delete(&self, target: &Observation<MountTarget>, _: Uuid) -> Result<Operation, ProviderError> {
        writer(self, &target.location).delete_mount_target().mount_target_id(&target.identity.id).send().await.map(|_| Operation::default()).map_err(write_error)
    }
}

fn target_key(subnet: &str) -> String { format!("{}/{subnet}", Owner::KEY) }

fn discover_targets<'scope>(account: &'scope Account, list: impl Fn(&Client) -> BoxStream<'static, Result<MountTargetDescription, ProviderError>> + Send + 'scope) -> Discovery<'scope, MountTarget> {
    let rows = account.regional(move |config| list(&Client::new(&config)));
    rows.map_ok(move |row| observe_target(account, row)).try_buffered(account.limits().concurrency.get()).boxed()
}

async fn observe_target(account: &Account, Regional { region, native, .. }: Regional<MountTargetDescription>) -> Result<Observation<MountTarget>, ProviderError> {
    let location = Location { zone: account.zone(native.availability_zone_id(), native.availability_zone_name()), region: Some(region) };
    let (client, id) = (Client::new(&account.at(&location)), native.mount_target_id);
    let is_available = native.life_cycle_state == LifeCycleState::Available;
    let groups = is_available.then(|| client.describe_mount_target_security_groups().mount_target_id(&id).send().map_err(read_error));
    let (filesystem, groups) = join(read_filesystem(&client, &native.file_system_id), OptionFuture::from(groups)).await;
    let key = target_key(&native.subnet_id);
    let owner = filesystem?.and_then(|filesystem| filesystem.tags.iter().find(|tag| tag.key() == key).and_then(|tag| Owner::parse(tag.value())));
    let observed = MountTarget {
        filesystem: native.file_system_id,
        subnet: Some(native.subnet_id),
        network: native.vpc_id,
        zone_name: native.availability_zone_name,
        address: [native.ip_address, native.ipv6_address].into_iter().flatten().find_map(|address| address.parse().ok()),
        security_groups: groups.and_then(|answer| present(answer).transpose()).transpose()?.map(|answer| answer.security_groups.into_iter().collect()),
    };
    Ok(Observation { location, ..Observation::new(&id, &id, owner, condition(&native.life_cycle_state, native.status_message), observed) })
}

pub(crate) fn mount_targets(call: DescribeMountTargetsFluentBuilder) -> BoxStream<'static, Result<MountTargetDescription, ProviderError>> {
    existing(items(call.into_paginator().items().send()), MountTargetDescription::life_cycle_state)
}

pub(crate) fn every_mount_target(client: &Client) -> BoxStream<'static, Result<MountTargetDescription, ProviderError>> {
    const CONCURRENT_READS: usize = 8;
    let reader = client.clone();
    let mounted = filesystems(client.describe_file_systems()).map_ok(move |filesystem| mount_targets(reader.describe_mount_targets().file_system_id(filesystem.file_system_id)));
    mounted.try_flatten_unordered(CONCURRENT_READS).boxed()
}

#[async_trait]
impl Files for Account {
    async fn mount_targets(&self, filesystem: &Observation<SharedFilesystem>) -> Result<Vec<Observation<MountTarget>>, ProviderError> {
        let id = &filesystem.identity.id;
        let account = &Self::new(self.config(), Location { region: filesystem.location.region.clone(), ..self.location().clone() });
        discover_targets(account, |client| mount_targets(client.describe_mount_targets().file_system_id(id))).try_collect().await
    }
}

// --- [SNAPSHOTS]

#[async_trait]
impl Supplier<Snapshot> for Account {
    fn guarantees(&self) -> Guarantees { Guarantees { .. } }

    fn list(&self) -> Discovery<'_, Snapshot> { stream::empty().boxed() }

    fn check(&self, filesystem: &&Observation<SharedFilesystem>) -> Result<(), ProviderError> { Err(without_snapshots(filesystem)) }
}

pub(crate) fn without_snapshots(filesystem: &Observation<SharedFilesystem>) -> ProviderError { PROVIDER.refuse(&filesystem.identity.id, Refusal::Unsupported("EFS takes no snapshots")) }
