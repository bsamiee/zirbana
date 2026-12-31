use core::{future::ready, iter, net::IpAddr, num::NonZero};
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytesize::GIB;
use futures::TryStreamExt;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use url::Host;
use zirbana_accounts::{Comparison, Condition, Difference, Observation, Provider, ProviderError, Refusal, Resource, Supplier, SyncStatus};

use crate::export::{Export, Locality};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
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
    pub needed: &'static [SettingName] = &[],
    pub fixed: &'static [SettingName] = &[SettingName::Redundancy],
    pub changeable: &'static [SettingName] = &[],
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
    fn changes<'input>(&'input self, desired: Request<'input>, capabilities: Capabilities) -> impl Iterator<Item = (Setting<'input>, Option<Setting<'input>>)> {
        let tls = capabilities.changeable.contains(&SettingName::Tls).then_some((Setting::Tls(Tls::Required), Some(Setting::Tls(self.tls))));
        iter::chain(tls, desired.settings(Some(self))).filter(|(desired, current)| *current != Some(*desired))
    }

    pub fn export_at(&self, target: &Observation<MountTarget>) -> Option<Export> {
        let MountTarget { address, network, .. } = &target.observed;
        let address = address.filter(|_| target.is_ready())?;
        Some(Export { host: host(address), locality: Locality { network: network.clone(), zone: target.location.zone.clone() }, ..self.export.clone()? })
    }
}

impl Resource for SharedFilesystem {
    type Request<'input> = Request<'input>;
    type Change<'input> = Request<'input>;
    type Capabilities = Capabilities;

    const KIND: &'static str = "shared filesystem";
    const MANAGED: &'static [&'static str] = <SettingName as strum::VariantNames>::VARIANTS;

    fn compare(filesystem: &Observation<Self>, desired: &Request<'_>, capabilities: Capabilities) -> Comparison {
        let changes = filesystem.observed.changes(*desired, capabilities).collect::<Vec<_>>();
        let is_fixed = |(setting, _): &(Setting<'_>, _)| !capabilities.changeable.contains(&setting.into());
        let refusal = match filesystem.condition {
            Condition::Leaving => Some(Refusal::State("it is being deleted")),
            Condition::Ready | Condition::Pending | Condition::Failed(_) => changes.iter().any(is_fixed).then_some(Refusal::Unsupported("the supplier has no call that changes it")),
        };
        let differences = changes.into_iter().map(|(desired, current)| Difference::new(SettingName::from(desired).into_str(), desired, current)).collect();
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Throughput {
    Bursting,
    Elastic,
    Provisioned(NonZero<u32>),
}

impl Throughput {
    pub const fn provisioned(self) -> Option<NonZero<u32>> {
        match self {
            Self::Provisioned(rate) => Some(rate),
            Self::Bursting | Self::Elastic => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Tls {
    Accepted,
    Required,
    Unsupported,
}

// --- [SETTINGS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::EnumDiscriminants)]
#[serde(untagged)]
#[strum_discriminants(name(SettingName), vis(pub), derive(strum::IntoStaticStr, strum::VariantNames), strum(serialize_all = "camelCase", const_into_str))]
enum Setting<'input> {
    Redundancy(Redundancy),
    Tier(&'input str),
    Network(&'input str),
    Capacity(NonZero<u64>),
    Iops(NonZero<u32>),
    Throughput(Throughput),
    AutomaticBackups(bool),
    Tls(Tls),
}

// --- [REQUESTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Request<'input> {
    pub redundancy: Redundancy,
    pub tier: Option<&'input str> = None,
    pub connection: Option<Connection<'input>> = None,
    pub capacity: Option<NonZero<u64>> = None,
    pub iops: Option<NonZero<u32>> = None,
    pub throughput: Option<Throughput> = None,
    pub automatic_backups: Option<bool> = None,
}

impl<'input> Request<'input> {
    fn settings(self, filesystem: Option<&'input SharedFilesystem>) -> impl Iterator<Item = (Setting<'input>, Option<Setting<'input>>)> {
        const GIBIBYTE: NonZero<u64> = NonZero::new(GIB).unwrap();
        let settings = [
            [Some(self.redundancy), filesystem.and_then(|current| current.redundancy)].map(|redundancy| redundancy.map(Setting::Redundancy)),
            [self.tier, filesystem.and_then(|current| current.tier.as_deref())].map(|tier| tier.map(Setting::Tier)),
            [self.connection.map(|connection| connection.network), filesystem.and_then(|current| current.network.as_deref())]
                .map(|network| network.map(|path| Setting::Network(path.rsplit_once('/').map_or(path, |(_, name)| name)))),
            [self.capacity, filesystem.and_then(|current| current.capacity)].map(|capacity| capacity.map(|bytes| Setting::Capacity(bytes.div_ceil(GIBIBYTE).saturating_mul(GIBIBYTE)))),
            [self.iops, filesystem.and_then(|current| current.iops)].map(|iops| iops.map(Setting::Iops)),
            [self.throughput, filesystem.and_then(|current| current.throughput)].map(|throughput| throughput.map(Setting::Throughput)),
            [self.automatic_backups, filesystem.and_then(|current| current.automatic_backups)].map(|backups| backups.map(Setting::AutomaticBackups)),
        ];
        settings.into_iter().filter_map(|[desired, current]| Some((desired?, current)))
    }

    #[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
    fn check(self, provider: Provider, Capabilities { needed, fixed, changeable, .. }: Capabilities) -> Result<(), ProviderError> {
        let (stated, offered) = (self.settings(None).map(|(setting, _)| SettingName::from(setting)).collect::<Vec<_>>(), [needed, fixed, changeable].concat());
        let missing = needed.iter().filter(|name| !stated.contains(name)).map(|name| (name, Refusal::Invalid("an order has to state it")));
        let foreign = stated.iter().filter(|name| !offered.contains(name)).map(|name| (name, Refusal::Unsupported("the supplier has no such setting")));
        let refusal = missing.chain(foreign).next();
        refusal.map_or(Ok(()), |(name, refusal)| Err(provider.refuse(format_args!("the setting `{}` of a shared filesystem", name.into_str()), refusal)))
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
        let refuse = |refusal: Refusal| self.provider().refuse(&filesystem.identity.id, refusal);
        let unserved = if filesystem.is_pending() { Refusal::State("it is still being created") } else { Refusal::Unsupported("it serves no NFS 4") };
        let export = filesystem.observed.export.clone().ok_or_else(|| refuse(unserved))?;
        let exports = match Supplier::<SharedFilesystem>::capabilities(self).mount_targets {
            MountTargets::Included => vec![export],
            MountTargets::PerNetwork | MountTargets::PerZone => self.mount_targets(filesystem).await?.iter().filter_map(|target| filesystem.observed.export_at(target)).collect(),
        };
        Export::nearest(exports, client).ok_or_else(|| refuse(Refusal::State("no mount target of it is ready in the network of the machine")))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn host(address: IpAddr) -> Host {
    match address {
        IpAddr::V4(address) => Host::Ipv4(address),
        IpAddr::V6(address) => Host::Ipv6(address),
    }
}
