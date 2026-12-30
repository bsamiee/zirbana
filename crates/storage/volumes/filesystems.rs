use core::{future::ready, net::IpAddr, num::NonZero};
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytesize::GIB;
use futures::TryStreamExt;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use url::Host;
use zirbana_accounts::{Comparison, Difference, Fixed, Observation, Provider, ProviderError, Refusal, Resource, Supplier, SyncStatus, is_same};

use crate::export::{Export, Locality};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub(crate) mod aws;
#[cfg(feature = "azure")]
pub(crate) mod azure;
#[cfg(feature = "google")]
pub(crate) mod google;

// --- [VALUES] --------------------------------------------------------------------------

const AUTOMATIC_BACKUPS: &str = "automaticBackups";
const CAPACITY: &str = "capacity";
const IOPS: &str = "iops";
const SECURITY_GROUPS: &str = "securityGroups";
const THROUGHPUT: &str = "throughput";
const TLS: &str = "tls";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CAPABILITIES]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub mount_targets: MountTargets = MountTargets::PerZone,
    pub takes_snapshots: bool = true,
    pub requires_tls: bool = true,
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
    pub state: Option<State>,
    pub used_bytes: Option<u64> = None,
    #[schemars(with = "Option<String>")]
    pub created_at: Option<Timestamp>,
}

impl SharedFilesystem {
    #[must_use]
    pub fn export_at(&self, target: &Observation<MountTarget>) -> Option<Export> {
        let MountTarget { address, network, .. } = &target.observed;
        let address = address.filter(|_| target.ready)?;
        Some(Export { host: host(address), locality: Locality { network: network.clone(), zone: target.location.zone.clone() }, ..self.export.clone()? })
    }
}

impl Resource for SharedFilesystem {
    type Request<'input> = Request<'input>;
    type Change<'input> = Request<'input>;
    type Capabilities = Capabilities;

    const KIND: &'static str = "shared filesystem";
    const MANAGED: &'static [&'static str] = &[AUTOMATIC_BACKUPS, CAPACITY, IOPS, THROUGHPUT, TLS];

    fn compare(filesystem: &Observation<Self>, desired: &Request<'_>, _: Provider, capabilities: Capabilities) -> Comparison {
        let current = &filesystem.observed;
        let redundancy = difference("redundancy", Some(desired.redundancy), current.redundancy);
        let (placement, settings) = match desired.service {
            Service::AzureFiles { capacity, iops, throughput_mibps } => ([redundancy, None, None], [
                difference(CAPACITY, Some(allocated(capacity)), current.capacity),
                difference(IOPS, iops, current.iops),
                difference(THROUGHPUT, throughput_mibps.map(Throughput::Provisioned), current.throughput),
            ]),
            Service::Efs { throughput, automatic_backups } =>
                ([redundancy, None, None], [difference(THROUGHPUT, Some(throughput), current.throughput), difference(AUTOMATIC_BACKUPS, automatic_backups, current.automatic_backups), None]),
            Service::Filestore { capacity, iops, tier, network, .. } => {
                let name = |path: &'_ str| path.rsplit('/').next().map(str::to_owned);
                ([redundancy, difference("tier", tier, current.tier.as_deref()), difference("network", name(network), current.network.as_deref().and_then(name))], [
                    difference(CAPACITY, Some(allocated(capacity)), current.capacity),
                    difference(IOPS, iops, current.iops),
                    None,
                ])
            }
        };
        let refusal = match current.state {
            Some(State::Deleting) => Some(Refusal::State("it is being deleted")),
            Some(State::Native(_)) | None => placement.iter().any(Option::is_some).then_some(Refusal::Unsupported("the supplier has no call that changes its redundancy, tier or network")),
        };
        let tls = (capabilities.requires_tls && current.tls != Tls::Required).then(|| Difference::new(TLS, Tls::Required, current.tls));
        Comparison { refusal, is_changing: filesystem.is_pending(), differences: placement.into_iter().chain(settings).chain([tls]).flatten().collect() }
    }

    fn removal(filesystem: &Observation<Self>) -> SyncStatus {
        match &filesystem.observed {
            Self { state: Some(State::Deleting), .. } => SyncStatus::Progressing,
            Self { mount_targets: 1.., .. } => SyncStatus::Refused(Refusal::State("it still has a mount target")),
            Self { .. } => SyncStatus::OutOfSync,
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
    #[must_use]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Deleting,
    #[serde(untagged)]
    Native(String),
}

impl From<&str> for State {
    fn from(native: &str) -> Self { if native.eq_ignore_ascii_case("deleting") { Self::Deleting } else { Self::Native(native.to_owned()) } }
}

// --- [REQUESTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Request<'input> {
    pub redundancy: Redundancy,
    pub service: Service<'input>,
}

impl From<Request<'_>> for &'static str {
    fn from(request: Request<'_>) -> Self {
        match request.service {
            Service::AzureFiles { .. } | Service::Filestore { .. } => CAPACITY,
            Service::Efs { .. } => THROUGHPUT,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Service<'input> {
    AzureFiles { capacity: NonZero<u64>, iops: Option<NonZero<u32>>, throughput_mibps: Option<NonZero<u32>> },
    Efs { throughput: Throughput, automatic_backups: Option<bool> },
    Filestore { capacity: NonZero<u64>, iops: Option<NonZero<u32>>, tier: Option<&'input str>, network: &'input str, connection: Connection, range: Option<&'input str> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Connection {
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
    pub state: Option<State>,
}

#[derive(Debug, Clone, Copy)]
pub struct MountTargetRequest<'input> {
    pub filesystem: &'input Observation<SharedFilesystem>,
    pub subnet: &'input str,
    pub security_groups: Option<&'input BTreeSet<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MountTargetChange<'input> {
    pub security_groups: &'input BTreeSet<String>,
}

impl From<MountTargetChange<'_>> for &'static str {
    fn from(_: MountTargetChange<'_>) -> Self { SECURITY_GROUPS }
}

impl Resource for MountTarget {
    type Request<'input> = MountTargetRequest<'input>;
    type Change<'input> = MountTargetChange<'input>;

    const KIND: &'static str = "mount target";
    const MANAGED: &'static [&'static str] = &[SECURITY_GROUPS];

    fn compare(target: &Observation<Self>, desired: &MountTargetChange<'_>, _: Provider, (): ()) -> Comparison {
        let groups = difference(SECURITY_GROUPS, Some(desired.security_groups), target.observed.security_groups.as_ref());
        Comparison { is_changing: target.is_pending(), differences: Vec::from_iter(groups), ..Comparison::default() }
    }

    fn removal(target: &Observation<Self>) -> SyncStatus { removal(target.observed.state.as_ref()) }
}

// --- [SNAPSHOTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub filesystem: String,
    pub path: String,
    pub state: Option<State>,
    pub bytes: Option<u64>,
    #[schemars(with = "Option<String>")]
    pub created_at: Option<Timestamp>,
}

impl Resource for Snapshot {
    type Request<'input> = &'input Observation<SharedFilesystem>;
    type Change<'input> = Fixed;

    const KIND: &'static str = "filesystem snapshot";

    fn compare(_: &Observation<Self>, _: &Fixed, _: Provider, (): ()) -> Comparison { Comparison::default() }

    fn removal(snapshot: &Observation<Self>) -> SyncStatus { removal(snapshot.observed.state.as_ref()) }
}

// --- [EXPORTS]

#[async_trait]
pub trait Files: Supplier<SharedFilesystem> + Supplier<MountTarget> + Supplier<Snapshot> {
    async fn mount_targets(&self, filesystem: &Observation<SharedFilesystem>) -> Result<Vec<Observation<MountTarget>>, ProviderError> {
        let leads_there = |target: &Observation<MountTarget>| ready(is_same(self.provider(), &target.observed.filesystem, &filesystem.identity.id));
        Supplier::<MountTarget>::list(self).try_filter(leads_there).try_collect().await
    }

    async fn snapshots(&self, filesystem: &Observation<SharedFilesystem>) -> Result<Vec<Observation<Snapshot>>, ProviderError> {
        let is_of_it = |snapshot: &Observation<Snapshot>| ready(is_same(self.provider(), &snapshot.observed.filesystem, &filesystem.identity.id));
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

fn difference<Setting: PartialEq + Serialize>(field: &'static str, desired: Option<Setting>, current: Option<Setting>) -> Option<Difference> {
    desired.filter(|desired| current.as_ref() != Some(desired)).map(|desired| Difference::new(field, desired, current))
}

const fn allocated(bytes: NonZero<u64>) -> NonZero<u64> {
    const GIBIBYTE: NonZero<u64> = NonZero::new(GIB).unwrap();
    bytes.div_ceil(GIBIBYTE).saturating_mul(GIBIBYTE)
}

fn removal(state: Option<&State>) -> SyncStatus { if state == Some(&State::Deleting) { SyncStatus::Progressing } else { SyncStatus::OutOfSync } }

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn foreign_service(provider: Provider) -> ProviderError { provider.refuse("the shared filesystem", Refusal::Invalid("another supplier has its service")) }
