use core::{future::ready, num::NonZero, slice};

use async_trait::async_trait;
use aws_sdk_efs::operation::describe_backup_policy::DescribeBackupPolicyError;
use aws_sdk_efs::operation::describe_file_system_policy::DescribeFileSystemPolicyError;
use aws_sdk_efs::operation::describe_file_systems::builders::DescribeFileSystemsFluentBuilder;
use aws_sdk_efs::operation::describe_mount_targets::builders::DescribeMountTargetsFluentBuilder;
use aws_sdk_efs::types::{BackupPolicy, FileSystemDescription, LifeCycleState, MountTargetDescription, Status, Tag, ThroughputMode};
use aws_sdk_efs::{Client, config::Builder};
use aws_smithy_types_convert::date_time::DateTimeExt;
use futures::future::{OptionFuture, join};
use futures::{StreamExt, TryStreamExt, stream, stream::BoxStream};
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use serde_with::{OneOrMany, serde_as};
use url::Host;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, AvailabilityZone, items, read_error, regional_domain, write_error};
use zirbana_accounts::aws_sdk::SafeMutationRetries;
use zirbana_accounts::{
    Discovery, Guarantees, Idempotency, Location, Lookup, MutationBatch, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, Supplier, http, observed,
    present,
};

use super::{Capabilities, Files, MountTarget, MountTargetChange, MountTargetRequest, Redundancy, Request, Service, SharedFilesystem, Snapshot, Throughput, Tls, foreign_service};
use crate::export::{Export, Transport, Version};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Aws;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
struct Policy {
    statement: Value,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

impl Policy {
    fn parse(text: &str) -> Result<Self, ProviderError> { http::parse(text.as_bytes()).map_err(ProviderError::sdk(PROVIDER, "decode the EFS file system policy")) }

    fn statements(&self) -> &[Value] { if let Value::Array(statements) = &self.statement { statements } else { slice::from_ref(&self.statement) } }

    fn requires_tls(&self) -> bool { self.statements().iter().any(|statement| Statement::deserialize(statement).is_ok_and(|statement| statement.denies_plain_connections())) }

    fn with_tls(self) -> Self {
        let denial = json!({ "Effect": "Deny", "Principal": { "AWS": "*" }, "Action": "*", "Condition": { "Bool": { "aws:SecureTransport": "false" } } });
        Self { statement: [self.statements(), &[denial]].concat().into(), ..self }
    }
}

impl Default for Policy {
    fn default() -> Self {
        let clients = json!({
            "Effect": "Allow",
            "Principal": { "AWS": "*" },
            "Action": ["elasticfilesystem:ClientMount", "elasticfilesystem:ClientRootAccess", "elasticfilesystem:ClientWrite"],
            "Condition": { "Bool": { "elasticfilesystem:AccessedViaMountTarget": "true" } }
        });
        Self { statement: clients, rest: Map::from_iter([("Version".to_owned(), "2012-10-17".into())]) }
    }
}

#[serde_as]
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Statement {
    effect: String,
    principal: Value,
    #[serde_as(as = "OneOrMany<_>")]
    action: Vec<String>,
    #[serde(default)]
    condition: Value,
}

impl Statement {
    fn denies_plain_connections(&self) -> bool {
        let covers_mounts = |action: &String| matches!(action.as_str(), "*" | "elasticfilesystem:*" | "elasticfilesystem:ClientMount");
        let is_plain = |secure: Value| self.condition == json!({ "Bool": { "aws:SecureTransport": secure } });
        let holds_for_plain = [json!("false"), json!(["false"]), json!(false), json!([false])].into_iter().any(is_plain);
        self.effect == "Deny" && is_everyone(&self.principal) && self.action.iter().any(covers_mounts) && holds_for_plain
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILESYSTEMS]

#[async_trait]
impl Supplier<SharedFilesystem> for Account {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

    fn capabilities(&self) -> Capabilities { Capabilities { takes_snapshots: false, .. } }

    fn list(&self) -> Discovery<'_, SharedFilesystem> {
        self.discover(move |config| {
            let client = Client::new(&config);
            observed(self.limits(), filesystems(client.describe_file_systems()), move |native| observe_filesystem(self, client.clone(), native))
        })
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<SharedFilesystem>>, ProviderError> {
        match lookup {
            Lookup::Id(id) if self.location().region.is_some() => find_filesystem(self, |call| call.file_system_id(id)).await,
            Lookup::Id(_) | Lookup::Owner(_) => lookup.select(PROVIDER, self.list()).await,
        }
    }

    async fn find_order(&self, _: &Request<'_>, owner: Uuid) -> Result<Option<Observation<SharedFilesystem>>, ProviderError> {
        find_filesystem(self, |call| call.creation_token(owner.to_string())).await
    }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let Service::Efs { throughput, automatic_backups } = request.service else { return Err(foreign_service(PROVIDER)) };
        let zone = match request.redundancy {
            Redundancy::Regional => None,
            Redundancy::Zonal => Some(self.location().zone.clone().ok_or_else(|| PROVIDER.refuse("a zonal EFS filesystem", "it needs a zone"))?),
        };
        let (mode, rate) = throughput_mode(throughput);
        let call = write_client(self, self.location()).create_file_system().creation_token(owner.to_string()).encrypted(true).tags(tag(Owner::KEY, owner)?);
        let call = call.throughput_mode(mode).set_provisioned_throughput_in_mibps(rate).set_availability_zone_name(zone).set_backup(automatic_backups);
        call.send().await.map(|native| Submission::new(native.file_system_id, None)).map_err(write_error("create the EFS filesystem"))
    }

    async fn mark(&self, filesystem: &Observation<SharedFilesystem>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        tag_filesystem(self, &filesystem.location, &filesystem.identity.id, tag(Owner::KEY, owner)?).await
    }

    async fn apply(&self, filesystem: &Observation<SharedFilesystem>, desired: &Request<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Service::Efs { throughput, automatic_backups } = desired.service else { return Err(foreign_service(PROVIDER)) };
        let (id, client) = (&filesystem.identity.id, &write_client(self, &filesystem.location));
        let secured = (filesystem.observed.tls != Tls::Required).then(|| require_tls(client, id));
        let backed_up = automatic_backups.filter(|desired| filesystem.observed.automatic_backups != Some(*desired)).map(async |is_enabled| {
            let policy = BackupPolicy::builder().status(if is_enabled { Status::Enabled } else { Status::Disabled }).build();
            let policy = policy.map_err(ProviderError::sdk(PROVIDER, "state the backup policy of the EFS filesystem"))?;
            let call = client.put_backup_policy().file_system_id(id).backup_policy(policy);
            call.send().await.map(|_| None).map_err(write_error("change the backup policy of the EFS filesystem"))
        });
        let rated = Some(throughput).filter(|desired| filesystem.observed.throughput != Some(*desired)).map(async |throughput| {
            let (mode, rate) = throughput_mode(throughput);
            let call = client.update_file_system().file_system_id(id).throughput_mode(mode).set_provisioned_throughput_in_mibps(rate);
            call.send().await.map(|_| None).map_err(write_error("change the throughput of the EFS filesystem"))
        });
        MutationBatch::default().then(secured).await?.then(backed_up).await?.then(rated).await.map(|batch| batch.operation)
    }

    async fn delete(&self, filesystem: &Observation<SharedFilesystem>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = write_client(self, &filesystem.location).delete_file_system().file_system_id(&filesystem.identity.id);
        call.send().await.map(|_| None).map_err(write_error("delete the EFS filesystem"))
    }
}

fn write_client(account: &Account, location: &Location) -> Client { Client::from_conf(Builder::from(&account.at(location)).retry_classifier(SafeMutationRetries).build()) }

fn tag(key: &str, owner: Uuid) -> Result<Tag, ProviderError> { Tag::builder().key(key).value(owner.to_string()).build().map_err(ProviderError::sdk(PROVIDER, "name an owner on the EFS filesystem")) }

async fn tag_filesystem(account: &Account, location: &Location, id: &str, tag: Tag) -> Result<Option<Operation>, ProviderError> {
    write_client(account, location).tag_resource().resource_id(id).tags(tag).send().await.map(|_| None).map_err(write_error("tag the EFS filesystem"))
}

fn throughput_mode(throughput: Throughput) -> (ThroughputMode, Option<f64>) {
    match throughput {
        Throughput::Bursting => (ThroughputMode::Bursting, None),
        Throughput::Elastic => (ThroughputMode::Elastic, None),
        Throughput::Provisioned(rate) => (ThroughputMode::Provisioned, Some(rate.get().into())),
    }
}

pub(crate) fn filesystems(call: DescribeFileSystemsFluentBuilder) -> BoxStream<'static, Result<FileSystemDescription, ProviderError>> {
    items(call.into_paginator().items().send(), "list the EFS filesystems").try_filter(|native| ready(native.life_cycle_state != LifeCycleState::Deleted)).boxed()
}

async fn read_filesystem(call: DescribeFileSystemsFluentBuilder) -> Result<Option<FileSystemDescription>, ProviderError> { present(filesystems(call).try_next().await).map(Option::flatten) }

async fn find_filesystem(account: &Account, select: impl FnOnce(DescribeFileSystemsFluentBuilder) -> DescribeFileSystemsFluentBuilder) -> Result<Option<Observation<SharedFilesystem>>, ProviderError> {
    let client = Client::new(account.config());
    let native = read_filesystem(select(client.describe_file_systems())).await?;
    OptionFuture::from(native.map(|native| observe_filesystem(account, client, native))).await.transpose()
}

async fn observe_filesystem(account: &Account, client: Client, native: FileSystemDescription) -> Result<Observation<SharedFilesystem>, ProviderError> {
    let (id, state) = (native.file_system_id, native.life_cycle_state);
    let region = client.config().region().map_or_default(ToString::to_string);
    let name = format!("{id}.efs.{}", regional_domain(&region)?);
    let (policy, automatic_backups) = join(find_policy(&client, &id), has_automatic_backups(&client, &id)).await;
    let requires_tls = policy?.is_some_and(|policy| policy.requires_tls());
    let is_zonal = native.availability_zone_name.is_some();
    let rate = native.provisioned_throughput_in_mibps.and_then(|rate| NonZero::new(rate.ceil().to_u32()?));
    let observed = SharedFilesystem {
        redundancy: Some(if is_zonal { Redundancy::Zonal } else { Redundancy::Regional }),
        throughput: match native.throughput_mode {
            Some(ThroughputMode::Bursting) => Some(Throughput::Bursting),
            Some(ThroughputMode::Elastic) => Some(Throughput::Elastic),
            Some(ThroughputMode::Provisioned) => rate.map(Throughput::Provisioned),
            _ => None,
        },
        automatic_backups: Some(automatic_backups?),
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
        state: Some(state.as_str().into()),
        used_bytes: native.size_in_bytes.and_then(|size| size.value.try_into().ok()),
        created_at: native.creation_time.to_jiff().ok(),
        ..
    };
    Ok(Observation {
        name: native.name,
        location: Location { region: Some(region), zone: account.zone(AvailabilityZone { id: native.availability_zone_id.as_deref(), name: native.availability_zone_name.as_deref() }) },
        failure: (state == LifeCycleState::Error).then(|| "the EFS filesystem failed".to_owned()),
        ..Observation::new(&id, &id, Owner::among(native.tags.iter().map(|tag| (tag.key(), tag.value()))), state == LifeCycleState::Available, observed)
    })
}

// --- [BACKUPS]

async fn has_automatic_backups(client: &Client, id: &str) -> Result<bool, ProviderError> {
    let has_none = |failure: &DescribeBackupPolicyError| failure.is_policy_not_found() || failure.is_validation_exception();
    let answer = match client.describe_backup_policy().file_system_id(id).send().await {
        Err(failure) if failure.as_service_error().is_some_and(has_none) => return Ok(false),
        answer => answer.map_err(read_error("read the backup policy of the EFS filesystem"))?,
    };
    Ok(answer.backup_policy.is_some_and(|policy| matches!(policy.status, Status::Enabled | Status::Enabling)))
}

// --- [POLICIES]

fn is_everyone(principal: &Value) -> bool {
    match principal {
        Value::String(name) => name == "*",
        Value::Array(names) => names.iter().any(is_everyone),
        Value::Object(kinds) => kinds.get("AWS").is_some_and(is_everyone),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

async fn find_policy(client: &Client, id: &str) -> Result<Option<Policy>, ProviderError> {
    let answer = match client.describe_file_system_policy().file_system_id(id).send().await {
        Err(failure) if failure.as_service_error().is_some_and(DescribeFileSystemPolicyError::is_policy_not_found) => return Ok(None),
        answer => answer.map_err(read_error("read the EFS file system policy"))?,
    };
    answer.policy.map(|text| Policy::parse(&text)).transpose()
}

async fn require_tls(client: &Client, id: &str) -> Result<Option<Operation>, ProviderError> {
    let policy = find_policy(client, id).await?.unwrap_or_default().with_tls();
    let call = client.put_file_system_policy().file_system_id(id).policy(json!(policy).to_string());
    call.send().await.map(|_| None).map_err(write_error("require TLS from the clients of the EFS filesystem"))
}

// --- [MOUNT_TARGETS]

#[async_trait]
impl Supplier<MountTarget> for Account {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, MountTarget> {
        self.discover(move |config| {
            let client = Client::new(&config);
            let reader = client.clone();
            let targets = filesystems(client.describe_file_systems()).map_ok(move |filesystem| targets_of(&client, filesystem)).try_flatten();
            observed(self.limits(), targets.boxed(), move |(owner, native)| observe_mount_target(self, reader.clone(), owner, native))
        })
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<MountTarget>>, ProviderError> {
        match lookup {
            Lookup::Id(id) if self.location().region.is_some() => {
                let client = Client::new(self.config());
                let Some(native) = mount_targets(client.describe_mount_targets().mount_target_id(id)).try_next().await? else { return Ok(None) };
                let owner = read_filesystem(client.describe_file_systems().file_system_id(&native.file_system_id)).await?.and_then(|filesystem| owner_of_target(&filesystem, &native));
                observe_mount_target(self, client, owner, native).await.map(Some)
            }
            Lookup::Id(_) | Lookup::Owner(_) => lookup.select(PROVIDER, self.list()).await,
        }
    }

    async fn find_order(&self, request: &MountTargetRequest<'_>, _: Uuid) -> Result<Option<Observation<MountTarget>>, ProviderError> {
        Ok(self.mount_targets(request.filesystem).await?.into_iter().find(|target| target.observed.subnet.as_deref() == Some(request.subnet)))
    }

    async fn create(&self, MountTargetRequest { filesystem, subnet, security_groups }: MountTargetRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (id, location) = (&filesystem.identity.id, &filesystem.location);
        let is_guarded = filesystem.owner.is_none() || filesystem.observed.tls == Tls::Required;
        is_guarded.ok_or_else(|| PROVIDER.refuse(id, Refusal::State("it takes connections without TLS until its change is applied")))?;
        let mark = tag(&target_key(subnet), owner)?;
        let marked = read_filesystem(Client::new(&self.at(location)).describe_file_systems().file_system_id(id)).await?.is_some_and(|native| native.tags.contains(&mark));
        let marking = (!marked).then(|| tag_filesystem(self, location, id, mark));
        let MutationBatch { is_begun, .. } = MutationBatch::default().then(marking).await?;
        let groups = security_groups.map(|groups| groups.iter().cloned().collect());
        let call = write_client(self, location).create_mount_target().file_system_id(id).subnet_id(subnet).set_security_groups(groups);
        let created = call.send().await.map_err(write_error("create the EFS mount target"));
        created.map(|native| Submission::new(native.mount_target_id, None)).map_err(|error| if is_begun { error.unconfirmed() } else { error })
    }

    async fn mark(&self, target: &Observation<MountTarget>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let subnet = target.observed.subnet.as_deref().ok_or_else(|| ProviderError::incomplete(PROVIDER, &target.identity.id))?;
        tag_filesystem(self, &target.location, &target.observed.filesystem, tag(&target_key(subnet), owner)?).await
    }

    async fn apply(&self, target: &Observation<MountTarget>, desired: &MountTargetChange<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let groups = desired.security_groups.iter().cloned().collect();
        let call = write_client(self, &target.location).modify_mount_target_security_groups().mount_target_id(&target.identity.id).set_security_groups(Some(groups));
        call.send().await.map(|_| None).map_err(write_error("change the security groups of the EFS mount target"))
    }

    async fn delete(&self, target: &Observation<MountTarget>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = write_client(self, &target.location).delete_mount_target().mount_target_id(&target.identity.id);
        call.send().await.map(|_| None).map_err(write_error("delete the EFS mount target"))
    }
}

fn target_key(subnet: &str) -> String { format!("{}/{subnet}", Owner::KEY) }

fn owner_of_target(filesystem: &FileSystemDescription, target: &MountTargetDescription) -> Option<Owner> {
    let key = target_key(&target.subnet_id);
    filesystem.tags.iter().find(|tag| tag.key() == key).and_then(|tag| Owner::parse(tag.value()))
}

fn targets_of(client: &Client, filesystem: FileSystemDescription) -> BoxStream<'static, Result<(Option<Owner>, MountTargetDescription), ProviderError>> {
    let targets = mount_targets(client.describe_mount_targets().file_system_id(&filesystem.file_system_id));
    targets.map_ok(move |target| (owner_of_target(&filesystem, &target), target)).boxed()
}

pub(crate) fn mount_targets(call: DescribeMountTargetsFluentBuilder) -> BoxStream<'static, Result<MountTargetDescription, ProviderError>> {
    let listed = items(call.into_paginator().items().send(), "list the EFS mount targets").try_filter(|native| ready(native.life_cycle_state != LifeCycleState::Deleted));
    listed.filter_map(|row| ready(present(row).transpose())).boxed()
}

async fn observe_mount_target(account: &Account, client: Client, owner: Option<Owner>, native: MountTargetDescription) -> Result<Observation<MountTarget>, ProviderError> {
    let (id, state) = (native.mount_target_id, native.life_cycle_state);
    let is_available = state == LifeCycleState::Available;
    let read = is_available.then(|| client.describe_mount_target_security_groups().mount_target_id(&id).send());
    let groups = OptionFuture::from(read).await.map(|answer| answer.map_err(read_error("read the security groups of the EFS mount target"))).map(present).transpose()?.flatten();
    let addresses = [native.ip_address, native.ipv6_address];
    let observed = MountTarget {
        filesystem: native.file_system_id,
        subnet: Some(native.subnet_id),
        network: native.vpc_id,
        zone_name: native.availability_zone_name.clone(),
        address: addresses.into_iter().flatten().find_map(|address| address.parse().ok()),
        security_groups: groups.map(|answer| answer.security_groups.into_iter().collect()),
        state: Some(state.as_str().into()),
    };
    let failure = (state == LifeCycleState::Error).then(|| native.status_message.unwrap_or_else(|| "the EFS mount target failed".to_owned()));
    let zone = account.zone(AvailabilityZone { id: native.availability_zone_id.as_deref(), name: native.availability_zone_name.as_deref() });
    let region = client.config().region().map(ToString::to_string);
    Ok(Observation { location: Location { region, zone }, failure, ..Observation::new(&id, &id, owner, is_available, observed) })
}

#[async_trait]
impl Files for Account {
    async fn mount_targets(&self, filesystem: &Observation<SharedFilesystem>) -> Result<Vec<Observation<MountTarget>>, ProviderError> {
        let client = Client::new(&self.at(&filesystem.location));
        let Some(native) = read_filesystem(client.describe_file_systems().file_system_id(&filesystem.identity.id)).await? else { return Ok(Vec::new()) };
        let targets = targets_of(&client, native);
        observed(self.limits(), targets, |(owner, native)| observe_mount_target(self, client.clone(), owner, native)).try_collect().await
    }
}

// --- [SNAPSHOTS]

#[async_trait]
impl Supplier<Snapshot> for Account {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, Snapshot> { stream::empty().boxed() }

    async fn create(&self, filesystem: &Observation<SharedFilesystem>, _: Uuid) -> Result<Submission, ProviderError> { Err(without_snapshots(filesystem)) }
}

pub(crate) fn without_snapshots(filesystem: &Observation<SharedFilesystem>) -> ProviderError { PROVIDER.refuse(&filesystem.identity.id, Refusal::Unsupported("EFS takes no snapshots")) }
