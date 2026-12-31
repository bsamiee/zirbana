use core::{future::ready, net::IpAddr, num::NonZero};
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytesize::GIB;
use futures::TryStreamExt;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use strum::VariantArray;
use url::Host;
use zirbana_accounts::{Comparison, Condition, Difference, Observation, Provider, ProviderError, Refusal, Resource, Supplier, SyncStatus};

use crate::export::{Export, Locality};
use crate::throughput::Throughput;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub(crate) mod aws;
#[cfg(feature = "azure")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
pub(crate) mod azure;
#[cfg(feature = "google")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
pub(crate) mod google;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CAPABILITIES]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub mount_targets: MountTargets = MountTargets::PerZone,
    pub needed: &'static [Setting] = &[],
    pub fixed: &'static [Setting] = &[Setting::Redundancy],
    pub changeable: &'static [Setting] = &[],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::IntoStaticStr, strum::VariantArray, strum::VariantNames)]
#[strum(serialize_all = "camelCase", const_into_str)]
pub enum Setting {
    Redundancy,
    Tier,
    Network,
    Capacity,
    Iops,
    Throughput,
    AutomaticBackups,
    Tls,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountTargets {
    Included,
    PerNetwork,
    PerZone,
}

// --- [FILESYSTEMS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SharedFilesystem {
    pub redundancy: Option<Redundancy>,
    pub tier: Option<String> = None,
    pub network: Option<String> = None,
    pub capacity: Option<NonZero<u64>> = None,
    pub iops: Option<NonZero<u32>> = None,
    pub throughput: Option<Throughput> = None,
    pub automatic_backups: Option<bool> = None,
    pub tls: Tls,
    pub export: Option<Export>,
    pub mount_targets: usize = 0,
    pub used_bytes: Option<u64> = None,
    #[schemars(with = "Option<String>")]
    pub created_at: Option<Timestamp>,
}

impl SharedFilesystem {
    pub fn exports<'target>(&self, targets: impl IntoIterator<Item = &'target Observation<MountTarget>>) -> impl Iterator<Item = Export> {
        let targets = targets.into_iter().filter(|target| target.is_ready()).filter_map(move |target| {
            let host = match target.observed.address? {
                IpAddr::V4(address) => Host::Ipv4(address),
                IpAddr::V6(address) => Host::Ipv6(address),
            };
            Some(Export { host, locality: Locality { network: target.observed.network.clone(), zone: target.location.zone.clone() }, ..self.export.clone()? })
        });
        self.export.clone().filter(|export| export.address().is_some()).into_iter().chain(targets)
    }
}

impl Resource for SharedFilesystem {
    type Request<'input> = Request<'input>;
    type Change<'input> = Request<'input>;
    type Capabilities = Capabilities;

    const KIND: &'static str = "shared filesystem";
    const MANAGED: &'static [&'static str] = <Setting as strum::VariantNames>::VARIANTS;

    fn review(request: &Request<'_>, provider: Provider, Capabilities { needed, fixed, changeable, .. }: Capabilities) -> Result<(), ProviderError> {
        let stated = json!(request);
        let refusal = Setting::VARIANTS.iter().find_map(|setting| match stated.get(setting.into_str()) {
            None | Some(Value::Null) => needed.contains(setting).then_some((setting, Refusal::Invalid("an order has to state it"))),
            Some(_) => (![needed, fixed, changeable].concat().contains(setting)).then_some((setting, Refusal::Unsupported("the supplier has no such setting"))),
        });
        refusal.map_or(Ok(()), |(setting, refusal)| Err(provider.refuse(format_args!("the setting `{}` of a shared filesystem", setting.into_str()), refusal)))
    }

    fn completion<'input>(request: &Self::Request<'input>) -> Option<Self::Change<'input>> { Some(*request) }

    fn compare(filesystem: &Observation<Self>, desired: &Request<'_>, capabilities: Capabilities) -> Comparison {
        let filesystems = [&desired.filesystem(Some(&filesystem.observed)), &filesystem.observed].map(|filesystem| json!(filesystem));
        let changes = Setting::VARIANTS.iter().filter_map(|setting| {
            let [desired, observed] = filesystems.each_ref().map(|filesystem| filesystem.get(setting.into_str()));
            (desired != observed).then(|| (setting, Difference::new(setting.into_str(), desired, observed)))
        });
        let (changes, differences): (Vec<_>, Vec<_>) = changes.unzip();
        let refusal = match filesystem.condition {
            Condition::Leaving => Some(Refusal::State("it is being deleted")),
            Condition::Ready | Condition::Pending | Condition::Failed(_) =>
                changes.iter().any(|setting| !capabilities.changeable.contains(setting)).then_some(Refusal::Unsupported("the supplier has no call that changes it")),
        };
        Comparison { refusal, is_changing: filesystem.is_pending(), differences }
    }

    fn removal(filesystem: &Observation<Self>) -> SyncStatus {
        match (&filesystem.condition, filesystem.observed.mount_targets) {
            (Condition::Leaving, _) => SyncStatus::Progressing,
            (Condition::Ready | Condition::Pending | Condition::Failed(_), 1..) => SyncStatus::Refused(Refusal::State("it still has a mount target")),
            (Condition::Ready | Condition::Pending | Condition::Failed(_), 0) => SyncStatus::OutOfSync,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Redundancy {
    Regional,
    Zonal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Tls {
    Accepted,
    Required,
    Unsupported,
}

// --- [REQUESTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Request<'input> {
    pub redundancy: Redundancy,
    pub tier: Option<&'input str> = None,
    #[serde(flatten)]
    pub connection: Option<Connection<'input>> = None,
    pub capacity: Option<NonZero<u64>> = None,
    pub iops: Option<NonZero<u32>> = None,
    pub throughput: Option<Throughput> = None,
    pub automatic_backups: Option<bool> = None,
}

impl Request<'_> {
    pub(crate) fn filesystem(self, current: Option<&SharedFilesystem>) -> SharedFilesystem {
        const GIBIBYTE: NonZero<u64> = NonZero::new(GIB).unwrap();
        let name = |network: &str| network.rsplit('/').next().map(str::to_owned);
        let current = current.cloned().unwrap_or(SharedFilesystem { redundancy: None, tls: Tls::Required, export: None, created_at: None, .. });
        let network = self.connection.map(|connection| connection.network).filter(|network| current.network.as_deref().and_then(name) != name(network));
        SharedFilesystem {
            redundancy: Some(self.redundancy),
            tier: self.tier.map(str::to_owned).or(current.tier),
            network: network.map(str::to_owned).or(current.network),
            capacity: self.capacity.map(|bytes| bytes.div_ceil(GIBIBYTE).saturating_mul(GIBIBYTE)).or(current.capacity),
            iops: self.iops.or(current.iops),
            throughput: self.throughput.or(current.throughput),
            automatic_backups: self.automatic_backups.or(current.automatic_backups),
            tls: current.tls.max(Tls::Required),
            ..current
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Connection<'input> {
    pub network: &'input str,
    pub mode: ConnectMode,
    pub range: Option<&'input str> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ConnectMode {
    DirectPeering,
    PrivateServiceAccess,
}

// --- [MOUNT_TARGETS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MountTarget {
    pub filesystem: String,
    pub subnet: Option<String>,
    pub network: Option<String>,
    #[schemars(description = "Name that the account gives to the zone of the target, which its location states by ID.")]
    pub zone_name: Option<String> = None,
    pub address: Option<IpAddr>,
    pub security_groups: Option<BTreeSet<String>>,
}

#[derive(Debug, Clone, Copy)]
pub struct MountTargetRequest<'input> {
    pub filesystem: &'input Observation<SharedFilesystem>,
    pub subnet: &'input str,
    pub security_groups: Option<&'input BTreeSet<String>>,
}

impl Resource for MountTarget {
    type Request<'input> = MountTargetRequest<'input>;
    type Change<'input> = &'input BTreeSet<String>;

    const KIND: &'static str = "mount target";
    const MANAGED: &'static [&'static str] = &["securityGroups"];

    fn compare(target: &Observation<Self>, security_groups: &&BTreeSet<String>, (): ()) -> Comparison {
        let groups = Difference::new("securityGroups", security_groups, &target.observed.security_groups);
        Comparison { is_changing: target.is_pending(), ..Comparison::of(SyncStatus::OutOfSync, groups) }
    }
}

// --- [SNAPSHOTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub filesystem: String,
    pub path: String,
    pub bytes: Option<u64>,
    #[schemars(with = "Option<String>")]
    pub created_at: Option<Timestamp>,
}

impl Resource for Snapshot {
    type Request<'input> = &'input Observation<SharedFilesystem>;

    const KIND: &'static str = "filesystem snapshot";
}

// --- [EXPORTS]

#[async_trait]
pub trait Files: Supplier<SharedFilesystem> + Supplier<MountTarget> + Supplier<Snapshot> {
    async fn mount_targets(&self, filesystem: &Observation<SharedFilesystem>) -> Result<Vec<Observation<MountTarget>>, ProviderError> {
        let leads_there = |target: &Observation<MountTarget>| ready(target.observed.filesystem.eq_ignore_ascii_case(&filesystem.identity.id));
        Supplier::<MountTarget>::list(self).try_filter(leads_there).try_collect().await
    }

    async fn snapshots(&self, filesystem: &Observation<SharedFilesystem>) -> Result<Vec<Observation<Snapshot>>, ProviderError> {
        let is_of_it = |snapshot: &Observation<Snapshot>| ready(snapshot.observed.filesystem.eq_ignore_ascii_case(&filesystem.identity.id));
        Supplier::<Snapshot>::list(self).try_filter(is_of_it).try_collect().await
    }

    async fn export(&self, filesystem: &Observation<SharedFilesystem>, client: &Locality) -> Result<Export, ProviderError> {
        let refusal = match &filesystem.observed.export {
            None if filesystem.is_pending() => Refusal::State("it is still being created"),
            None => Refusal::Unsupported("it serves no NFS 4"),
            Some(_) => Refusal::State("no mount target of it is ready in the network of the machine"),
        };
        let exports = filesystem.observed.exports(&self.mount_targets(filesystem).await?).collect::<Vec<_>>();
        Export::nearest(exports, client).ok_or_else(|| self.provider().refuse(&filesystem.identity.id, refusal))
    }
}
