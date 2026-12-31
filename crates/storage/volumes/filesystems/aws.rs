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
use futures::{Stream, StreamExt, TryStreamExt, stream, stream::BoxStream};
use rust_decimal::prelude::ToPrimitive;
use serde_json::{Value, json};
use url::Host;
use uuid::Uuid;
use zirbana_accounts::aws::ec2::Regional;
use zirbana_accounts::aws::{Account, AvailabilityZone, items, read_error, regional_domain, write_error};
use zirbana_accounts::aws_sdk::SafeMutationRetries;
use zirbana_accounts::aws_sdk::policies::{Effect, Policy, Statement};
use zirbana_accounts::{
    Condition, Discovery, Guarantees, Idempotency, Kind, Location, Lookup, Mutations, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, Supplier,
    http, present,
};

use super::{Capabilities, Files, MountTarget, MountTargetRequest, Redundancy, Request, Setting, SettingName, SharedFilesystem, Snapshot, Throughput, Tls};
use crate::export::{Export, Transport, Version};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Aws;

const CAPABILITIES: Capabilities = Capabilities { changeable: &[SettingName::Throughput, SettingName::AutomaticBackups, SettingName::Tls], .. };

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NATIVES]

#[derive(Debug, Clone)]
pub struct FileSystem {
    location: Location,
    native: FileSystemDescription,
    requires_tls: bool,
    has_backups: bool,
}

#[derive(Debug, Clone)]
pub struct Target {
    location: Location,
    native: MountTargetDescription,
    owner: Option<Owner>,
    security_groups: Option<BTreeSet<String>>,
}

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

async fn read<T>(account: &Account, native: T::Native) -> Result<Observation<T>, ProviderError>
where
    T: Kind<Account, Related = ()>,
    Account: Natives<T::Native>,
{
    T::observe(account, T::complete(account, native).await?, &())
}

// --- [FILESYSTEMS]

#[async_trait]
impl Natives<FileSystem> for Account {
    type Endpoint = ();

    fn rows(&self, (): (), _: Option<Lookup<'_>>) -> BoxStream<'_, Result<FileSystem, ProviderError>> { file_systems(self, |call| call) }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<FileSystem>, ProviderError> { PROVIDER.unique(id, file_systems(self, |call| call.file_system_id(id)).try_collect::<Vec<_>>().await?) }

    async fn tag<T: Sync>(&self, (): (), found: &Observation<T>, owner: Uuid) -> Result<Operation, ProviderError> { put_tag(self, &found.location, &found.identity.id, tag(Owner::KEY, owner)?).await }

    async fn erase<T: Sync>(&self, (): (), found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> {
        writer(self, &found.location).delete_file_system().file_system_id(&found.identity.id).send().await.map(|_| Operation::default()).map_err(write_error)
    }
}

#[async_trait]
impl Kind<Account> for SharedFilesystem {
    type Native = FileSystem;

    const ENDPOINT: () = ();
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn capabilities() -> Capabilities { CAPABILITIES }

    async fn complete(account: &Account, filesystem: FileSystem) -> Result<FileSystem, ProviderError> {
        let (client, id) = (Client::new(&account.at(&filesystem.location)), &filesystem.native.file_system_id);
        let (policy, has_backups) = join(find_policy(&client, id), has_automatic_backups(&client, id)).await;
        Ok(FileSystem { requires_tls: policy?.as_ref().is_some_and(requires_tls), has_backups: has_backups?, ..filesystem })
    }

    fn observe(_: &Account, FileSystem { location, native, requires_tls, has_backups }: FileSystem, (): &()) -> Result<Observation<Self>, ProviderError> {
        let id = native.file_system_id;
        let name = format!("{id}.efs.{}", regional_domain(location.region.as_deref().unwrap_or_default())?);
        let rate = native.provisioned_throughput_in_mibps.and_then(|rate| NonZero::new(rate.ceil().to_u32()?));
        let observed = Self {
            redundancy: Some(if native.availability_zone_name.is_some() { Redundancy::Zonal } else { Redundancy::Regional }),
            throughput: match native.throughput_mode {
                Some(ThroughputMode::Bursting) => Some(Throughput::Bursting),
                Some(ThroughputMode::Elastic) => Some(Throughput::Elastic),
                Some(ThroughputMode::Provisioned) => rate.map(Throughput::Provisioned),
                _ => None,
            },
            automatic_backups: Some(has_backups),
            tls: if requires_tls { Tls::Required } else { Tls::Accepted },
            export: Some(Export {
                host: Host::Domain(name.clone()),
                path: "/".to_owned(),
                version: Version::V4_1,
                connections: NonZero::new(1),
                transport: Transport::Tunnel { name, authority: None },
                ..
            }),
            mount_targets: native.number_of_mount_targets.try_into().unwrap_or_default(),
            used_bytes: native.size_in_bytes.and_then(|size| size.value.try_into().ok()),
            created_at: native.creation_time.to_jiff().ok(),
            ..
        };
        let owner = Owner::among(native.tags.iter().map(|tag| (tag.key(), tag.value())));
        Ok(Observation { name: native.name, location, ..Observation::new(&id, &id, owner, condition(&native.life_cycle_state, None), observed) })
    }

    fn check(_: &Account, request: &Request<'_>) -> Result<(), ProviderError> { request.check(PROVIDER, CAPABILITIES) }

    async fn find_order(account: &Account, _: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let ordered = file_systems(account, |call| call.creation_token(owner.to_string()));
        ordered.map_ok(|native| read::<Self>(account, native)).try_buffered(account.limits().concurrency.get()).boxed().try_next().await
    }

    async fn create(account: &Account, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let zone = match request.redundancy {
            Redundancy::Regional => None,
            Redundancy::Zonal => Some(account.zone_name().await?.ok_or_else(|| PROVIDER.refuse("a zonal EFS filesystem", "it needs a zone"))?),
        };
        let (mode, rate) = request.throughput.map(throughput_mode).unzip();
        let call = writer(account, account.location()).create_file_system().creation_token(owner.to_string()).encrypted(true).tags(tag(Owner::KEY, owner)?);
        let call = call.set_throughput_mode(mode).set_provisioned_throughput_in_mibps(rate.flatten()).set_availability_zone_name(zone).set_backup(request.automatic_backups);
        call.send().await.map(|native| Submission::new(native.file_system_id, ())).map_err(write_error)
    }

    async fn apply(account: &Account, filesystem: &Observation<Self>, desired: &Request<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let (id, client) = (&filesystem.identity.id, &writer(account, &filesystem.location));
        let changes = filesystem.observed.changes(*desired, CAPABILITIES).map(async |(change, _)| match change {
            Setting::Tls(_) => {
                let policy = json!(secured(find_policy(client, id).await?)).to_string();
                client.put_file_system_policy().file_system_id(id).policy(policy).send().await.map(drop).map_err(write_error)
            }
            Setting::AutomaticBackups(is_enabled) => {
                let policy = BackupPolicy::builder().status(if is_enabled { Status::Enabled } else { Status::Disabled }).build();
                let policy = policy.map_err(ProviderError::sdk(PROVIDER, "state the backup policy of the EFS filesystem"))?;
                client.put_backup_policy().file_system_id(id).backup_policy(policy).send().await.map(drop).map_err(write_error)
            }
            Setting::Throughput(throughput) => {
                let (mode, rate) = throughput_mode(throughput);
                client.update_file_system().file_system_id(id).throughput_mode(mode).set_provisioned_throughput_in_mibps(rate).send().await.map(drop).map_err(write_error)
            }
            Setting::Redundancy(_) | Setting::Tier(_) | Setting::Network(_) | Setting::Capacity(_) | Setting::Iops(_) => Ok(()),
        });
        Mutations::new().then_each(changes).await
    }
}

fn throughput_mode(throughput: Throughput) -> (ThroughputMode, Option<f64>) {
    match throughput {
        Throughput::Bursting => (ThroughputMode::Bursting, None),
        Throughput::Elastic => (ThroughputMode::Elastic, None),
        Throughput::Provisioned(rate) => (ThroughputMode::Provisioned, Some(rate.get().into())),
    }
}

fn file_systems<'scope>(
    account: &'scope Account,
    select: impl Fn(DescribeFileSystemsFluentBuilder) -> DescribeFileSystemsFluentBuilder + Send + 'scope,
) -> BoxStream<'scope, Result<FileSystem, ProviderError>> {
    let placed = move |Regional { region, native, .. }: Regional<FileSystemDescription>| {
        let zone = account.zone(AvailabilityZone { id: native.availability_zone_id(), name: native.availability_zone_name() });
        FileSystem { location: Location { region: Some(region), zone }, native, requires_tls: false, has_backups: false }
    };
    account.regional(move |config| filesystems(select(Client::new(&config).describe_file_systems()))).map_ok(placed).boxed()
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
impl Natives<Target> for Account {
    type Endpoint = ();

    fn rows(&self, (): (), _: Option<Lookup<'_>>) -> BoxStream<'_, Result<Target, ProviderError>> { targets(self, every_mount_target) }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<Target>, ProviderError> {
        PROVIDER.unique(id, targets(self, |client| mount_targets(client.describe_mount_targets().mount_target_id(id))).try_collect::<Vec<_>>().await?)
    }

    async fn erase<T: Sync>(&self, (): (), found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> {
        writer(self, &found.location).delete_mount_target().mount_target_id(&found.identity.id).send().await.map(|_| Operation::default()).map_err(write_error)
    }
}

#[async_trait]
impl Kind<Account> for MountTarget {
    type Native = Target;

    const ENDPOINT: () = ();
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    async fn complete(account: &Account, target: Target) -> Result<Target, ProviderError> {
        let (client, native) = (Client::new(&account.at(&target.location)), &target.native);
        let is_available = native.life_cycle_state == LifeCycleState::Available;
        let groups = is_available.then(|| client.describe_mount_target_security_groups().mount_target_id(&native.mount_target_id).send());
        let (filesystem, groups) = join(read_filesystem(&client, &native.file_system_id), OptionFuture::from(groups)).await;
        let key = target_key(&native.subnet_id);
        let owner = filesystem?.and_then(|filesystem| filesystem.tags.iter().find(|tag| tag.key() == key).and_then(|tag| Owner::parse(tag.value())));
        let groups = groups.map(|answer| present(answer.map_err(read_error))).transpose()?.flatten();
        Ok(Target { owner, security_groups: groups.map(|answer| answer.security_groups.into_iter().collect()), ..target })
    }

    fn observe(_: &Account, Target { location, native, owner, security_groups }: Target, (): &()) -> Result<Observation<Self>, ProviderError> {
        let id = native.mount_target_id;
        let observed = Self {
            filesystem: native.file_system_id,
            subnet: Some(native.subnet_id),
            network: native.vpc_id,
            zone_name: native.availability_zone_name,
            address: [native.ip_address, native.ipv6_address].into_iter().flatten().find_map(|address| address.parse().ok()),
            security_groups,
        };
        Ok(Observation { location, ..Observation::new(&id, &id, owner, condition(&native.life_cycle_state, native.status_message), observed) })
    }

    fn check(_: &Account, MountTargetRequest { filesystem, .. }: &MountTargetRequest<'_>) -> Result<(), ProviderError> {
        let is_guarded = filesystem.owner.is_none() || filesystem.observed.tls == Tls::Required;
        is_guarded.ok_or_else(|| PROVIDER.refuse(&filesystem.identity.id, Refusal::State("it takes connections without TLS until its change is applied")))
    }

    async fn find_order(account: &Account, request: &MountTargetRequest<'_>, _: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        Ok(account.mount_targets(request.filesystem).await?.into_iter().find(|target| target.observed.subnet.as_deref() == Some(request.subnet)))
    }

    async fn create(account: &Account, MountTargetRequest { filesystem, subnet, security_groups }: MountTargetRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (id, location) = (&filesystem.identity.id, &filesystem.location);
        let mark = tag(&target_key(subnet), owner)?;
        let is_marked = read_filesystem(&Client::new(&account.at(location)), id).await?.is_some_and(|native| native.tags.contains(&mark));
        OptionFuture::from((!is_marked).then(|| put_tag(account, location, id, mark))).await.transpose()?;
        let groups = security_groups.map(|groups| groups.iter().cloned().collect());
        let created = writer(account, location).create_mount_target().file_system_id(id).subnet_id(subnet).set_security_groups(groups).send().await.map_err(write_error);
        created.map(|native| Submission::new(native.mount_target_id, ())).map_err(|error| if is_marked { error } else { error.unconfirmed() })
    }

    async fn mark(account: &Account, target: &Observation<Self>, owner: Uuid) -> Result<Operation, ProviderError> {
        let subnet = target.observed.subnet.as_deref().ok_or_else(|| ProviderError::incomplete(PROVIDER, &target.identity.id))?;
        put_tag(account, &target.location, &target.observed.filesystem, tag(&target_key(subnet), owner)?).await
    }

    async fn apply(account: &Account, target: &Observation<Self>, security_groups: &&BTreeSet<String>, _: Uuid) -> Result<Operation, ProviderError> {
        let groups = security_groups.iter().cloned().collect();
        let call = writer(account, &target.location).modify_mount_target_security_groups().mount_target_id(&target.identity.id).set_security_groups(Some(groups));
        call.send().await.map(|_| Operation::default()).map_err(write_error)
    }
}

fn target_key(subnet: &str) -> String { format!("{}/{subnet}", Owner::KEY) }

fn targets<'scope>(
    account: &'scope Account,
    list: impl Fn(&Client) -> BoxStream<'static, Result<MountTargetDescription, ProviderError>> + Send + 'scope,
) -> BoxStream<'scope, Result<Target, ProviderError>> {
    let placed = move |Regional { region, native, .. }: Regional<MountTargetDescription>| {
        let zone = account.zone(AvailabilityZone { id: native.availability_zone_id(), name: native.availability_zone_name() });
        Target { location: Location { region: Some(region), zone }, native, owner: None, security_groups: None }
    };
    account.regional(move |config| list(&Client::new(&config))).map_ok(placed).boxed()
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
        let targets = targets(account, |client| mount_targets(client.describe_mount_targets().file_system_id(id)));
        targets.map_ok(|native| read::<MountTarget>(account, native)).try_buffered(account.limits().concurrency.get()).try_collect().await
    }
}

// --- [SNAPSHOTS]

#[async_trait]
impl Supplier<Snapshot> for Account {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, Snapshot> { stream::empty().boxed() }

    fn check(&self, filesystem: &&Observation<SharedFilesystem>) -> Result<(), ProviderError> { Err(without_snapshots(filesystem)) }
}

pub(crate) fn without_snapshots(filesystem: &Observation<SharedFilesystem>) -> ProviderError { PROVIDER.refuse(&filesystem.identity.id, Refusal::Unsupported("EFS takes no snapshots")) }
