use core::{iter, time::Duration};
use std::borrow::Cow;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Either;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Origin, RecordedAddress};
use zirbana_accounts::ObjectReference;
use zirbana_placement::candidates::Assignment;
use zirbana_placement::services::{Delivery, ShareKind};
use zirbana_provisioning::graph::{Action, Change, DataEffect, Graph, Interruption};
use zirbana_provisioning::outputs;
use zirbana_provisioning::record::{Outcome, Record, Request};
use zirbana_provisioning::resources::{Resource, Resources};
use zirbana_state::exchange;

use self::databases::{Message, Share};
use self::machines::UnitSecrets;
use self::observed::Observed;
use self::registration::Registration;
use self::steps::operation_timeout;
use self::workloads::{Containers, Generation, ProcessOutputs};
use super::release::{Contents, RolloutStage, Running};
use super::{is_operating, is_released};
use crate::definition::disclosure::disclosed;

// --- [MODULES] -------------------------------------------------------------------------

pub mod branches;
pub mod certificates;
pub mod clusters;
pub mod continuity;
pub mod databases;
pub mod duties;
pub mod failover;
pub mod filesystems;
pub mod lifecycle;
pub mod machines;
pub mod meshes;
pub mod networks;
pub mod observed;
pub mod recovery;
pub mod registration;
pub mod rotation;
pub mod routes;
pub mod servers;
pub mod sessions;
pub(crate) mod steps;
pub mod storage;
pub mod workloads;
pub mod zones;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RENAMES]

macro_rules! Rewrite {
    derive() ($($item:tt)+) => { zirbana::Rewrite! { $crate::state::work::Infrastructure; $($item)+ } };
}

// --- [STORED_VALUES]

macro_rules! stored {
    attr(stage $(, $derive:path)*) { $(#[$attr:meta])* $vis:vis enum $name:ident { $($cases:tt)* } } => {
        $crate::state::work::stored! { @enum (strum::IntoStaticStr $(, $derive)*) #[strum(serialize_all = "camelCase", const_into_str)] $(#[$attr])* $vis enum $name { $($cases)* } }

        impl $name {
            pub(crate) const fn stage(&self) -> &'static str { self.into_str() }
        }
    };
    attr($($derive:path),*) { $(#[$attr:meta])* $vis:vis enum $($shape:tt)* } => { $crate::state::work::stored! { @enum ($($derive),*) $(#[$attr])* $vis enum $($shape)* } };
    attr(flattened $(, $derive:path)*) { $($shape:tt)* } => { $crate::state::work::stored! { @struct [] ($($derive),*) $($shape)* } };
    attr($($derive:path),*) { $($shape:tt)* } => { $crate::state::work::stored! { @struct [deny_unknown_fields] ($($derive),*) $($shape)* } };
    (@struct [$($strict:ident)?] ($($derive:path),*) $(#[$attr:meta])* $vis:vis struct $name:ident $(<$param:ident = $argument:ty>)? {
        $($(#[$rule:meta])* $seen:vis $field:ident: $type:ty $(= $default:expr)?),* $(,)?
    }) => {
        ::pastey::paste! {
            #[serde_with::skip_serializing_none]
            #[serde_with::serde_as]
            #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, $crate::state::work::Rewrite $(, $derive)*)]
            #[serde(rename_all = "camelCase" $(, $strict)?)]
            $(#[$attr])*
            $vis struct $name $(<$param = $argument>)? {
                $($(#[$rule])* $(#[serde(
                    default = "<" $name " as crate::state::work::FieldDefault<" ${index(1)} ">>::value",
                    skip_serializing_if = "<" $name " as crate::state::work::FieldDefault<" ${index(1)} ">>::is_value"
                )] ${ignore($default)})? $seen $field: $type $(= $default)?),*
            }
        }

        $($(impl $crate::state::work::FieldDefault<{ ${index(1)} }> for $name {
            type Value = $type;

            fn value() -> $type { $default }
        })?)*
    };
    (@enum ($($derive:path),*) $($shape:tt)*) => {
        #[serde_with::serde_as]
        #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, $crate::state::work::Rewrite $(, $derive)*)]
        #[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
        $($shape)*
    };
}

pub(crate) trait FieldDefault<const FIELD: usize> {
    type Value: PartialEq;

    fn value() -> Self::Value;

    fn is_value(value: &Self::Value) -> bool { *value == Self::value() }
}

// --- [KINDS]

#[stored]
pub struct Supplied<Details = ()> {
    pub object: ObjectReference,
    pub origin: Origin,
    pub details: Details,
}

impl<Details> Supplied<Details> {
    pub(crate) fn new(earlier: Option<&Self>, object: ObjectReference, stated: &Origin, details: Details) -> Self {
        Self { object, origin: sustained(earlier.map(|earlier| &earlier.origin), stated).clone(), details }
    }
}

#[derive(Clone, Copy, derive_more::From)]
pub(crate) enum Place<'work> {
    Machine(&'work Id<{ Kind::Machine }>),
    Assigned(&'work Assignment),
}

#[derive(Clone, Copy)]
pub(crate) struct Requirements<'work> {
    pub on: Place<'work> = Place::Assigned(&Assignment(BTreeMap::new())),
    pub credentials: &'work BTreeSet<Generation> = &BTreeSet::new(),
    pub imports: &'work BTreeMap<RecordedAddress, exchange::Receipt> = &BTreeMap::new(),
}

macro_rules! kinds {
    (@or) => { () };
    (@or $part:ty) => { $part };
    (@part $union:ident::$case:ident, $read:ident, $write:ident, $part:ty) => {
        fn $read(parts: &$union) -> Option<&$part> { if let $union::$case(part) = parts { Some(part) } else { None } }

        fn $write(part: $part) -> $union { $union::$case(part) }
    };
    (@table $($case:ident($work:path $({ $($requirement:ident),+ })?) => ($interruption:ident, $data:ident) $({
        $(by: $supplier:ident,)? $(receipt: $receipt:ty,)? $(exclusion: $exclusion:path,)? $(effect: $effect:path,)? $(supplied: $details:ty,)? $(outputs: $outputs:ty,)? $(secrets: $secrets:ty,)?
    })?,)+) => {
        #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite, derive_more::From)]
        #[serde(rename_all = "camelCase")]
        pub enum Work {
            #[default]
            None,
            $($case($work),)+
        }

        #[derive(Clone, Copy)]
        pub(crate) enum SupplierKind {
            $($($(${ignore($supplier)} $case,)? $(${ignore($details)} $case,)?)?)+
        }

        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Rewrite, derive_more::From, derive_more::TryInto)]
        #[serde(rename_all = "camelCase")]
        pub enum Receipt {
            $($($($case($receipt),)?)?)+
        }

        #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
        #[serde(rename_all = "camelCase")]
        pub enum Outputs {
            #[default]
            None,
            $($($($case(Supplied<$details>),)? $($case($outputs),)?)?)+
        }

        #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Rewrite)]
        #[serde(rename_all = "camelCase")]
        pub enum Secrets {
            #[default]
            None,
            $($($($case($secrets),)?)?)+
        }

        impl Work {
            pub(crate) fn requirements(&self) -> Requirements<'_> {
                match self {
                    $($(Self::$case($work { $($requirement,)+ .. }) => Requirements { $($requirement: $requirement.into(),)+ .. },)?)+
                    _ => Requirements { .. },
                }
            }

            pub(crate) const fn usual_effects(&self) -> (Interruption, DataEffect) {
                match self {
                    Self::None => (Interruption::None, DataEffect::Retained),
                    $(Self::$case(_) => (Interruption::$interruption, DataEffect::$data),)+
                }
            }

            pub(crate) const fn at_supplier(&self) -> Option<SupplierKind> {
                match self {
                    $($($(Self::$case(_) => ${ignore($supplier)} Some(SupplierKind::$case),)? $(Self::$case(_) => ${ignore($details)} Some(SupplierKind::$case),)?)?)+
                    _ => None,
                }
            }

            pub(crate) const fn is_supplied(&self) -> bool {
                match self {
                    $($($(Self::$case(_) => ${ignore($details)} true,)?)?)+
                    _ => false,
                }
            }
        }

        impl Receipt {
            pub(crate) fn stage(&self) -> &'static str {
                match self {
                    $($($(Self::$case(receipt) => ${ignore($receipt)} receipt.stage(),)?)?)+
                }
            }

            pub(super) fn exclusion(&self, environment: &Name) -> Option<String> {
                match self {
                    $($($(Self::$case(receipt) => $exclusion(receipt, environment),)?)?)+
                    _ => None,
                }
            }

            pub(super) fn effect<'request>(&'request self, address: &'request Address, request: &'request Request<Infrastructure>) -> Option<Box<dyn FnOnce(&mut super::Snapshot) + 'request>> {
                match self {
                    $($($(Self::$case(receipt) => $effect(receipt, address, request).map(|effect| Box::new(effect) as Box<dyn FnOnce(&mut super::Snapshot) + 'request>),)?)?)+
                    _ => None,
                }
            }
        }

        impl Outputs {
            pub(crate) const fn supplied(&self) -> Option<(&ObjectReference, &Origin)> {
                match self {
                    $($($(Self::$case(Supplied::<$details> { object, origin, .. }) => Some((object, origin)),)?)?)+
                    _ => None,
                }
            }
        }

        $(impl Resource<Infrastructure> for $work {
            type Receipt = kinds!(@or $($($receipt)?)?);
            type Outputs = kinds!(@or $($(Supplied<$details>)? $($outputs)?)?);
            type Secrets = kinds!(@or $($($secrets)?)?);

            fn work(work: &Work) -> Option<&Self> { if let Work::$case(work) = work { Some(work) } else { None } }

            $(
                $(
                    fn receipt(receipt: &Receipt) -> Option<&$receipt> { if let Receipt::$case(receipt) = receipt { Some(receipt) } else { None } }

                    fn into_receipt(receipt: $receipt) -> Option<Receipt> { Some(receipt.into()) }
                )?
                $(kinds! { @part Outputs::$case, outputs, into_outputs, Supplied<$details> })?
                $(kinds! { @part Outputs::$case, outputs, into_outputs, $outputs })?
                $(kinds! { @part Secrets::$case, secrets, into_secrets, $secrets })?
            )?
        })+
    };
    ($($case:ident $work:tt => $effects:tt $({ $($parts:tt)+ })?,)+) => { kinds! { @table $($case $work => $effects $({ $($parts)+, })?,)+ } };
}

kinds! {
    // --- [WORKLOADS]

    Artifacts(workloads::Artifacts) => (None, Retained),
    Process(workloads::Process) => (Connections, Retained) { receipt: workloads::Attempt, effect: workloads::Attempt::effect, outputs: ProcessOutputs, secrets: Option<Registration> },
    Container(workloads::Container { on, credentials, imports }) => (Connections, Retained) { outputs: Containers, secrets: Option<Registration> },
    Release(Contents { credentials, imports }) => (Connections, Retained) { receipt: RolloutStage, outputs: Running, secrets: BTreeMap<Address, Registration> },

    // --- [SERVERS]

    Server(servers::Server { on }) => (Service, Retained) { outputs: Containers },
    HostedServer(servers::HostedServer) => (Connections, Retained) { supplied: servers::HostedDetails },
    ArchiveServer(branches::ArchiveServer) => (None, Copied) { supplied: () },
    RestoredServer(servers::RestoredServer) => (None, Retained) { receipt: servers::ReplacementStage, effect: servers::ReplacementStage::effect, supplied: servers::Replacement },
    ServerCopy(servers::ServerCopy) => (None, Copied) { receipt: servers::CopyStage, supplied: () },
    Disposal(servers::Disposal) => (Service, Retained) { outputs: zirbana::reference::RecordedName },

    // --- [DATABASES]

    Share(Share) => (None, Retained),
    Message(Message) => (None, Retained) { receipt: databases::MoveStage },
    Endpoint(databases::Endpoint) => (None, Retained),

    // --- [MACHINES]

    Machine(machines::MachineOrder) => (Service, Retained) { supplied: () },
    Login(machines::HostKey) => (Service, Retained),
    Retirement(zirbana::machine::Retirement) => (Service, Retained) { by: Supplier, outputs: Option<ObjectReference> },
    Runtime(machines::Runtime) => (Unknown, Retained) { outputs: machines::HostRuntime },
    Daemon(machines::Daemon { on, credentials, imports }) => (Service, Retained) { outputs: machines::Unit, secrets: UnitSecrets },
    Duty(duties::Duty) => (Service, Retained) { outputs: machines::Unit, secrets: UnitSecrets },

    // --- [CLUSTERS]

    Cluster(clusters::Cluster) => (None, None) { by: Supplier, outputs: clusters::ClusterDetails, secrets: clusters::ClusterTokens },

    // --- [LIFECYCLE]

    MachineOperation(lifecycle::MachineOperation) => (None, Retained) { receipt: lifecycle::MachineStage },
    Takeover(failover::Takeover) => (Service, Retained) { receipt: failover::TakeoverStage },

    // --- [STORAGE]

    Disk(storage::Disk) => (None, None) { supplied: storage::DiskDetails },
    Filesystem(storage::Filesystem { on }) => (None, Retained) { outputs: storage::MountedDisk },
    Volume(storage::Volume { on }) => (None, Retained),
    Attachment(storage::Attachment { on }) => (None, Retained) { by: Supplier, outputs: storage::AttachedServer },
    Detachment(storage::Detachment) => (None, Retained) { by: Supplier, receipt: storage::DetachmentStage },
    Snapshot(storage::Snapshot) => (None, Copied) { supplied: () },
    Image(storage::Image) => (None, Copied) { supplied: () },
    Address(storage::ReservedAddress) => (None, None) { supplied: Option<core::net::IpAddr> },

    // --- [SHARED_FILESYSTEMS]

    HostedFilesystem(filesystems::HostedFilesystem) => (None, Retained) { supplied: filesystems::FilesystemDetails },
    MountTarget(filesystems::MountTarget) => (None, Retained) { supplied: filesystems::MountTargetDetails },
    Export(filesystems::DiskExport { on }) => (None, Retained) { outputs: filesystems::ExportedDisk },
    Unexport(filesystems::Unexport { on }) => (Service, Retained),
    Mount(filesystems::FilesystemMount { on }) => (None, Retained) { receipt: filesystems::MountStage, outputs: filesystems::MountedFilesystem },
    Unmount(filesystems::Unmount { on }) => (Service, Retained) { receipt: filesystems::UnmountStage, outputs: continuity::PausedWriters },

    // --- [NETWORKS]

    Network(networks::NetworkPart) => (None, Retained) { supplied: networks::NetworkDetails },
    Membership(meshes::MembershipRequest) => (Connections, None) { receipt: meshes::MembershipStage, outputs: meshes::JoinedMesh },
    Mesh(meshes::MeshConfiguration) => (None, None) { outputs: meshes::ConnectedMesh },
    Zone(zirbana::provider::DnsZone) => (None, Retained) { supplied: () },
    Tunnel(routes::Tunnel) => (None, Retained) { supplied: () },
    Account(certificates::AuthorityAccount) => (None, None) { by: Supplier, outputs: certificates::RegisteredAccount, secrets: zirbana_certificates::acme::AccountKey },
    Certificate(certificates::CertificateRequest) => (None, None) { receipt: certificates::OrderProgress, outputs: certificates::IssuedCertificate, secrets: certificates::KeyMaterial },
    Ingress(routes::Proxy) => (None, Retained),
    Routes(routes::Routes) => (Connections, None),
    Route(routes::Announcement) => (None, Retained) { receipt: routes::HostnameRecords, outputs: routes::HostnameRecords },
    ZoneMove(zones::ZoneMove) => (None, Retained) { receipt: zones::ZoneMoveStage, effect: zones::ZoneMoveStage::effect, outputs: zones::ZoneMoveStage },

    // --- [CREDENTIALS]

    Rotation(rotation::Rotation) => (None, Retained) {
        receipt: rotation::PhaseProgress, exclusion: rotation::PhaseProgress::exclusion, effect: rotation::PhaseProgress::effect, secrets: rotation::ReplacedCredentials
    },

    // --- [CONTINUITY]

    Copying(continuity::Copying) => (None, Copied),
    Load(continuity::Load) => (None, Retained) { receipt: continuity::LoadStage, effect: continuity::LoadStage::effect },
    Restoration(continuity::Restoration) => (None, Retained) {
        receipt: continuity::RestoreStage, exclusion: continuity::exclusion, effect: continuity::RestoreStage::effect, outputs: continuity::CompletedRestore
    },
    ServerRecovery(recovery::ServerReturn) => (Service, Retained) { receipt: recovery::ReturnStage, exclusion: continuity::exclusion, outputs: recovery::RecoveredServer },

    // --- [SESSIONS]

    Parts(sessions::Parts) => (Service, Retained),
    Effects(sessions::HostEffects) => (Unknown, Retained),
}

impl Resource<Infrastructure> for () {
    type Outputs = ();
    type Receipt = ();
    type Secrets = ();

    fn work(work: &Work) -> Option<&Self> { matches!(work, Work::None).then_some(&()) }
}

impl From<()> for Work {
    fn from((): ()) -> Self { Self::None }
}

impl Work {
    pub(crate) fn of<K: Resource<Infrastructure>>(&self) -> Option<&K> { K::work(self) }

    pub(crate) fn settings(&self) -> Value { settings(self) }

    pub(crate) fn machines(&self) -> impl Iterator<Item = &Id<{ Kind::Machine }>> {
        match self.requirements().on {
            Place::Machine(machine) => Either::Left(iter::once(machine)),
            Place::Assigned(assignment) => Either::Right(assignment.machines()),
        }
    }

    pub(crate) fn queue<'work>(&'work self, address: &'work Address) -> Option<(&'work str, &'work Address, &'work Delivery)> {
        let bound = || self.of::<Share>()?.kind.messages().find(|message| message.name == *address);
        let message = self.of::<Message>().map(|Message { name, store, delivery }| (name.as_str(), store, delivery));
        message.or_else(|| bound().map(|message| (message.native_name.as_str(), address, &message.delivery)))
    }
}

impl Outputs {
    pub(crate) fn settings(&self) -> Value { settings(self) }

    pub(crate) fn object(&self) -> Option<&ObjectReference> { self.supplied().map(|(object, _)| object) }

    pub(crate) const fn containers(&self) -> Option<&Containers> {
        if let Self::Process(ProcessOutputs::Copies(containers)) | Self::Container(containers) | Self::Server(containers) = self { Some(containers) } else { None }
    }
}

impl Secrets {
    pub(crate) const fn registration(&self) -> Option<&Registration> {
        match self {
            Self::Process(registration) | Self::Container(registration) | Self::Daemon(UnitSecrets { registration, .. }) | Self::Duty(UnitSecrets { registration, .. }) => registration.as_ref(),
            Self::None | Self::Release(_) | Self::Cluster(_) | Self::Account(_) | Self::Certificate(_) | Self::Rotation(_) => None,
        }
    }

    pub(crate) fn registrations(&self) -> impl Iterator<Item = (&Address, &Registration)> { if let Self::Release(registrations) = self { Some(registrations) } else { None }.into_iter().flatten() }
}

// --- [DEPLOYMENTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Infrastructure;

impl Resources for Infrastructure {
    type Address = Address;
    type Observed = Observed;
    type Outputs = Outputs;
    type Receipt = Receipt;
    type Scope = Address;
    type Secrets = Secrets;
    type Supplied = ObjectReference;
    type Work = Work;

    fn supplied(outputs: &outputs::Outputs<Self>) -> Option<ObjectReference> { outputs.values.object().cloned() }

    fn object(outputs: &outputs::Outputs<Self>) -> Option<&ObjectReference> { outputs.values.object() }

    fn native_fields(observed: &Observed) -> Result<Value, serde_json::Error> { Ok(observed.native_fields()) }

    fn supersedes(address: &Address, action: Action, work: &Work) -> bool {
        let changes_in_place = match work {
            Work::Membership(_) | Work::Release(_) | Work::Endpoint(_) | Work::Message(_) => true,
            Work::Share(share) => match share.kind {
                ShareKind::Database { .. } => true,
                ShareKind::Bucket(_) | ShareKind::Prefix | ShareKind::Identity(_) => false,
            },
            _ => false,
        };
        action == Action::Remove && is_released(address) || changes_in_place
    }

    fn within(address: &Address) -> Option<Duration> { Some(operation_timeout(address)).filter(|limit| !limit.is_zero()) }
}

zirbana::Rewrite! {
    Infrastructure:
    [u8; 32], i32,
    ObjectReference,
    exchange::Receipt,
    secrecy::SecretString,
    zirbana_accounts::Identity,
    zirbana_certificates::Trust,
    zirbana_maintenance::Maintenance,
    zirbana_provisioning::outputs::Secret,
    zirbana_service_manager::ServiceId,
    zirbana_state::Holder,
    zirbana_state::records::Fingerprint,
    zirbana_state::records::Revision,
}

// --- [REPORTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, JsonSchema)]
pub struct Disclosed;

impl Resources for Disclosed {
    type Address = Address;
    type Observed = Value;
    type Outputs = Value;
    type Receipt = Stage;
    type Scope = Address;
    type Supplied = ObjectReference;
    type Work = Value;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(transparent)]
pub struct Stage(Cow<'static, str>);

impl Stage {
    fn of(receipt: &Receipt) -> Self { Self(Cow::Borrowed(receipt.stage())) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

impl super::Snapshot {
    pub(super) fn entry(&mut self, address: &Address) -> Entry<'_, Address, Record<Infrastructure>> {
        if is_operating(address) { self.operations.entry(address.subject()) } else { self.records.entry(address.clone()) }
    }

    pub fn place(&mut self, address: &Address, request: Request<Infrastructure>) {
        let record = self.entry(address).or_default();
        record.place(Request { basis: request.basis.or_else(|| record.basis()), protected: request.protected || record.is_protected(), ..request });
    }

    pub(crate) fn change(&self, address: Address, action: Action, work: Work) -> Change<Infrastructure> { Change::over(self.record(&address), address, action, work) }

    pub(crate) fn work_of<K: Resource<Infrastructure>>(&self, address: &Address) -> Option<&K> { self.record(address)?.work_of::<K>() }

    pub(crate) fn outputs<K: Resource<Infrastructure>>(&self, address: &Address) -> Option<&K::Outputs> { self.record(address)?.outputs_of::<K>() }

    pub(crate) fn secrets<K: Resource<Infrastructure>>(&self, address: &Address) -> Option<&K::Secrets> { self.record(address)?.secrets_of::<K>() }

    pub(crate) fn stands_on(&self, address: &Address, machine: &Id<{ Kind::Machine }>) -> bool { self.work(address).is_some_and(|work| work.machines().any(|on| on == machine)) }

    pub(crate) fn works<K: Resource<Infrastructure>>(&self) -> impl Iterator<Item = (&Address, &K)> { self.records.iter().filter_map(|(address, record)| Some((address, record.work_of::<K>()?))) }
}

pub(super) fn sustained<'origin>(earlier: Option<&'origin Origin>, stated: &'origin Origin) -> &'origin Origin {
    earlier.filter(|origin| matches!((stated, origin), (Origin::Create, Origin::Adopt { .. }))).unwrap_or(stated)
}

// --- [REPORTS]

impl Disclosed {
    pub(crate) fn graph(graph: Graph<Infrastructure>) -> Graph<Self> { graph.map(|_, work| disclosed(work).settings(), |observed| encoded(&disclosed(observed))) }

    pub(crate) fn record(record: Record<Infrastructure>) -> Record<Self> { record.map(Self::request) }

    fn request(request: Request<Infrastructure>) -> Request<Self> {
        Request {
            work: disclosed(request.work).settings(),
            receipt: request.receipt.as_ref().map(Stage::of),
            secrets: None,
            outcome: request.outcome.map(|Outcome { at, result }| Outcome { at, result: result.map(Self::outputs) }),
            ..request
        }
    }

    fn outputs(outputs: outputs::Outputs<Infrastructure>) -> outputs::Outputs<Self> { outputs::Outputs::new(disclosed(outputs.values).settings()) }
}

fn encoded<T: Serialize>(settings: &T) -> Value { serde_json::to_value(settings).unwrap_or_else(|error| Value::from(format!("cannot be encoded: {error}"))) }

fn settings(case: &impl Serialize) -> Value { if let Value::Object(case) = encoded(case) { case.into_iter().next().map_or_default(|(_, settings)| settings) } else { Value::Null } }

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use {Rewrite, stored};
