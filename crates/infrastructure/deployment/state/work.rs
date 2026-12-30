use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::machine::Retirement;
use zirbana::names::Name;
use zirbana::provider::{DnsZone, Store};
use zirbana::reference::{Address, Origin, RecordedAddress};
use zirbana_accounts::ObjectReference;
use zirbana_certificates::acme::AccountKey;
use zirbana_placement::services::Delivery;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Graph;
use zirbana_provisioning::outputs;
use zirbana_provisioning::record::{Outcome, Record, Request};
use zirbana_provisioning::resources::Resources;
use zirbana_state::exchange;

use self::branches::{ArchiveServer, BranchStage};
use self::certificates::{AuthorityAccount, CertificateRequest, IssuedCertificate, KeyMaterial, OrderProgress, RegisteredAccount};
use self::clusters::{Cluster, ClusterDetails, ClusterTokens};
use self::continuity::{Archive, CompletedRestore, Copying, Load, LoadStage, Restoration, RestoreStage, StoredArchive, Submission};
use self::databases::{Database, Endpoint, Message, MoveStage, Share};
use self::duties::Duty;
use self::failover::{Takeover, TakeoverStage};
use self::filesystems::{
    DiskExport, ExportedDisk, FilesystemDetails, FilesystemMount, HostedFilesystem, MountStage, MountTarget, MountTargetDetails, MountedFilesystem, StoppingWriters, Unexport, Unmount,
    UnmountedFilesystem,
};
use self::lifecycle::{AdditionStage, ChangeStage, LossStage, MachineAddition, MachineChange, MachineLoss};
use self::machines::{Daemon, HostKey, HostRuntime, MachineOrder, RetiredMachine, Runtime, Unit, UnitSecrets};
use self::meshes::{ConnectedMesh, JoinedMesh, MembershipRequest, MembershipStage, MeshConfiguration};
use self::networks::{NetworkDetails, NetworkPart};
use self::observed::Observed;
use self::recovery::{RecoveredServer, ReturnStage, ServerReturn};
use self::registration::Registration;
use self::rotation::{PhaseProgress, ReplacedCredentials, Rotation};
use self::routes::{Announcement, HostnameRecords, Proxy, Routes, Tunnel};
use self::servers::{CopiedServer, CopyStage, Disposal, DisposedServer, HostedDetails, HostedServer, Replacement, ReplacementStage, RestoredServer, Server};
use self::sessions::{HostEffects, Parts};
use self::storage::{
    AddressDetails, AttachedServer, Attachment, Detachment, DetachmentStage, Disk, DiskDetails, Filesystem, Image, ImageDetails, MountedDisk, ReservedAddress, Snapshot, SnapshotDetails, Volume,
};
use self::workloads::{Artifacts, Attempt, Command, Commands, Container, Containers, Generation, Process, ProcessOutputs};
use self::zones::{ZoneMove, ZoneMoveStage};
use super::release::{Contents, RolloutStage, Running};
use crate::definition::disclosure::{Withheld, disclosed};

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
pub mod storage;
pub mod workloads;
pub mod zones;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RENAMES]

macro_rules! Rewrite {
    derive() ($($item:tt)+) => { zirbana::Rewrite! { $crate::state::work::Infrastructure; $($item)+ } };
}

// --- [KINDS]

#[diagnostic::on_unimplemented(
    message = "`{Self}` is no work of a kind in the table of `state/work.rs`",
    note = "a new kind takes one line there, `Case(Work) {{ receipt: …, supplied: … or outputs: …, secrets: … }}`, with the parts it has"
)]
pub(crate) trait Resource: Into<Work> + 'static {
    type Receipt;
    type Outputs;
    type Secrets;

    fn work(work: &Work) -> Option<&Self>;

    fn receipt(_: &Receipt) -> Option<&Self::Receipt> { None }

    fn outputs(_: &Outputs) -> Option<&Self::Outputs> { None }

    fn secrets(_: &Secrets) -> Option<&Self::Secrets> { None }

    fn into_outputs(_: Self::Outputs) -> Outputs { Outputs::None }

    fn into_secrets(_: Self::Secrets) -> Secrets { Secrets::None }

    fn complete(outputs: Self::Outputs, secrets: Self::Secrets) -> outputs::Outputs<Infrastructure> { outputs::Outputs::new(Self::into_outputs(outputs)).with_secrets(Self::into_secrets(secrets)) }
}

#[diagnostic::on_unimplemented(
    message = "the receipt `{Self}` names no stage",
    note = "reports show `stage`, `exclusion` says how to end what keeps others from starting, and `effect` is what else the state changes when a request enters the stage"
)]
pub(crate) trait Staged {
    fn stage(&self) -> &'static str;

    fn exclusion(&self, environment: &Name) -> Option<String>;

    fn effect<'request>(&'request self, _: &'request Address, _: &'request Request<Infrastructure>) -> Option<Box<dyn FnOnce(&mut super::Snapshot) + 'request>> { None }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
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

macro_rules! kinds {
    (@part) => { () };
    (@part $part:ty) => { $part };
    ($($case:ident($work:ty) $({ $(receipt: $receipt:tt$(,)?)? $(supplied: $details:tt$(,)?)? $(outputs: $outputs:tt$(,)?)? $(secrets: $secrets:tt)? })?,)+) => {
        #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
        #[serde(rename_all = "camelCase")]
        pub enum Work {
            #[default]
            None,
            $($case($work),)+
        }

        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Rewrite)]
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
            pub(crate) fn settings(&self) -> Value {
                match self {
                    Self::None => Value::Null,
                    $(Self::$case(work) => encoded(work),)+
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

            pub(crate) fn settings(&self) -> Value {
                match self {
                    Self::None => Value::Null,
                    $($($(Self::$case(outputs) => encoded::<Supplied<$details>>(outputs),)? $(Self::$case(outputs) => encoded::<$outputs>(outputs),)?)?)+
                }
            }
        }

        impl Staged for Receipt {
            fn stage(&self) -> &'static str {
                match self {
                    $($($(Self::$case(receipt) => <$receipt as Staged>::stage(receipt),)?)?)+
                }
            }

            fn exclusion(&self, environment: &Name) -> Option<String> {
                match self {
                    $($($(Self::$case(receipt) => <$receipt as Staged>::exclusion(receipt, environment),)?)?)+
                }
            }

            fn effect<'request>(&'request self, address: &'request Address, request: &'request Request<Infrastructure>) -> Option<Box<dyn FnOnce(&mut $crate::state::Snapshot) + 'request>> {
                match self {
                    $($($(Self::$case(receipt) => <$receipt as Staged>::effect(receipt, address, request),)?)?)+
                }
            }
        }

        $(
            impl From<$work> for Work {
                fn from(work: $work) -> Self { Self::$case(work) }
            }

            impl Resource for $work {
                type Receipt = kinds!(@part $($($receipt)?)?);
                type Outputs = kinds!(@part $($(Supplied<$details>)? $($outputs)?)?);
                type Secrets = kinds!(@part $($($secrets)?)?);

                fn work(work: &Work) -> Option<&Self> { if let Work::$case(work) = work { Some(work) } else { None } }

                $(
                    $(
                        fn receipt(receipt: &Receipt) -> Option<&$receipt> { if let Receipt::$case(receipt) = receipt { Some(receipt) } else { None } }
                    )?

                    $(
                        fn outputs(outputs: &Outputs) -> Option<&Supplied<$details>> { if let Outputs::$case(outputs) = outputs { Some(outputs) } else { None } }

                        fn into_outputs(outputs: Supplied<$details>) -> Outputs { Outputs::$case(outputs) }
                    )?

                    $(
                        fn outputs(outputs: &Outputs) -> Option<&$outputs> { if let Outputs::$case(outputs) = outputs { Some(outputs) } else { None } }

                        fn into_outputs(outputs: $outputs) -> Outputs { Outputs::$case(outputs) }
                    )?

                    $(
                        fn secrets(secrets: &Secrets) -> Option<&$secrets> { if let Secrets::$case(secrets) = secrets { Some(secrets) } else { None } }

                        fn into_secrets(secrets: $secrets) -> Secrets { Secrets::$case(secrets) }
                    )?
                )?
            }

            $($(
                impl From<$receipt> for Receipt {
                    fn from(receipt: $receipt) -> Self { Self::$case(receipt) }
                }

                impl TryFrom<Receipt> for $receipt {
                    type Error = ();

                    fn try_from(receipt: Receipt) -> Result<Self, ()> { if let Receipt::$case(receipt) = receipt { Ok(receipt) } else { Err(()) } }
                }
            )?)?
        )+
    };
}

kinds! {
    // --- [WORKLOADS]

    Artifacts(Artifacts),
    Process(Process) { receipt: Attempt, outputs: ProcessOutputs, secrets: Command },
    Container(Container) { outputs: Containers, secrets: Command },
    Release(Contents) { receipt: RolloutStage, outputs: Running, secrets: Commands },

    // --- [SERVERS]

    Server(Server) { outputs: Containers },
    HostedServer(HostedServer) { supplied: HostedDetails },
    ArchiveServer(ArchiveServer) { receipt: BranchStage, supplied: () },
    RestoredServer(RestoredServer) { receipt: ReplacementStage, supplied: Replacement },
    CopiedServer(CopiedServer) { receipt: CopyStage },
    Disposal(Disposal) { outputs: DisposedServer },

    // --- [DATABASES]

    Database(Database),
    Share(Share),
    Message(Message) { receipt: MoveStage },
    Endpoint(Endpoint),

    // --- [MACHINES]

    Machine(MachineOrder) { supplied: () },
    Login(HostKey),
    Retirement(Retirement) { outputs: RetiredMachine },
    Runtime(Runtime) { outputs: HostRuntime },
    Daemon(Daemon) { outputs: Unit, secrets: UnitSecrets },
    Duty(Duty) { outputs: Unit, secrets: UnitSecrets },

    // --- [CLUSTERS]

    Cluster(Cluster) { outputs: ClusterDetails, secrets: ClusterTokens },

    // --- [LIFECYCLE]

    MachineAddition(MachineAddition) { receipt: AdditionStage },
    MachineLoss(MachineLoss) { receipt: LossStage },
    MachineChange(MachineChange) { receipt: ChangeStage },
    Takeover(Takeover) { receipt: TakeoverStage },

    // --- [STORAGE]

    Disk(Disk) { supplied: DiskDetails },
    Filesystem(Filesystem) { outputs: MountedDisk },
    Volume(Volume),
    Attachment(Attachment) { outputs: AttachedServer },
    Detachment(Detachment) { receipt: DetachmentStage },
    Snapshot(Snapshot) { supplied: SnapshotDetails },
    Image(Image) { supplied: ImageDetails },
    Address(ReservedAddress) { supplied: AddressDetails },

    // --- [SHARED_FILESYSTEMS]

    HostedFilesystem(HostedFilesystem) { supplied: FilesystemDetails },
    MountTarget(MountTarget) { supplied: MountTargetDetails },
    Export(DiskExport) { outputs: ExportedDisk },
    Unexport(Unexport),
    Mount(FilesystemMount) { receipt: MountStage, outputs: MountedFilesystem },
    Unmount(Unmount) { receipt: StoppingWriters, outputs: UnmountedFilesystem },

    // --- [NETWORKS]

    Network(NetworkPart) { supplied: NetworkDetails },
    Membership(MembershipRequest) { receipt: MembershipStage, outputs: JoinedMesh },
    Mesh(MeshConfiguration) { outputs: ConnectedMesh },
    Zone(DnsZone) { supplied: () },
    Tunnel(Tunnel) { supplied: () },
    Account(AuthorityAccount) { outputs: RegisteredAccount, secrets: AccountKey },
    Certificate(CertificateRequest) { receipt: OrderProgress, outputs: IssuedCertificate, secrets: KeyMaterial },
    Ingress(Proxy),
    Routes(Routes),
    Route(Announcement) { receipt: HostnameRecords, outputs: HostnameRecords },
    ZoneMove(ZoneMove) { receipt: ZoneMoveStage, outputs: ZoneMoveStage },

    // --- [CREDENTIALS]

    Rotation(Rotation) { receipt: PhaseProgress, secrets: ReplacedCredentials },

    // --- [CONTINUITY]

    Archive(Archive) { receipt: Submission, outputs: StoredArchive },
    Copying(Copying),
    Load(Load) { receipt: LoadStage },
    Restoration(Restoration) { receipt: RestoreStage, outputs: CompletedRestore },
    ServerRecovery(ServerReturn) { receipt: ReturnStage, outputs: RecoveredServer },

    // --- [SESSIONS]

    Parts(Parts),
    Effects(HostEffects),
}

impl Work {
    pub(crate) const fn credentials(&self) -> Option<&BTreeSet<Generation>> {
        if let Self::Release(Contents { credentials, .. }) | Self::Container(Container { credentials, .. }) | Self::Daemon(Daemon { credentials, .. }) = self { Some(credentials) } else { None }
    }

    pub(crate) fn queue<'work>(&'work self, address: &'work Address) -> Option<(&'work str, &'work Address, &'work Delivery)> {
        match self {
            Self::Message(Message { name, store, delivery }) => Some((name, store, delivery)),
            Self::Database(database) => database.messages.iter().find(|message| message.name == *address).map(|message| (message.native_name.as_str(), address, &message.delivery)),
            _ => None,
        }
    }

    pub(crate) const fn imports(&self) -> Option<&BTreeMap<RecordedAddress, exchange::Receipt>> {
        if let Self::Release(Contents { imports, .. }) | Self::Container(Container { imports, .. }) | Self::Daemon(Daemon { imports, .. }) = self { Some(imports) } else { None }
    }
}

impl Outputs {
    pub(crate) fn object(&self) -> Option<&ObjectReference> { self.supplied().map(|(object, _)| object) }

    pub(crate) fn engine(&self) -> Option<&str> { if let Self::Runtime(runtime) = self { runtime.engine.as_deref() } else { None } }

    pub(crate) const fn containers(&self) -> Option<&Containers> {
        if let Self::Process(ProcessOutputs::Copies(containers)) | Self::Container(containers) | Self::Server(containers) = self { Some(containers) } else { None }
    }
}

impl Secrets {
    pub(crate) const fn registration(&self) -> Option<&Registration> {
        match self {
            Self::Process(Command { registration }) | Self::Container(Command { registration }) | Self::Daemon(UnitSecrets { registration, .. }) | Self::Duty(UnitSecrets { registration, .. }) =>
                registration.as_ref(),
            Self::None | Self::Release(_) | Self::Cluster(_) | Self::Account(_) | Self::Certificate(_) | Self::Rotation(_) => None,
        }
    }

    pub(crate) fn registrations(&self) -> impl Iterator<Item = (&Address, &Registration)> {
        if let Self::Release(Commands { registrations }) = self { Some(registrations) } else { None }.into_iter().flatten()
    }
}

impl<'outputs> TryFrom<&'outputs Outputs> for &'outputs ObjectReference {
    type Error = ();

    fn try_from(outputs: &'outputs Outputs) -> Result<Self, ()> { outputs.object().ok_or(()) }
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

    fn native_fields(observed: &Observed) -> Result<Value, serde_json::Error> { Ok(observed.native_fields()) }
}

zirbana::Rewrite! {
    Infrastructure:
    [u8; 32], i32,
    ObjectReference, Withheld<Store>,
    secrecy::SecretString,
    nonempty_collections::NEBTreeSet<zirbana_certificates::SubjectName>,
    std::ffi::OsString,
    zirbana_accounts::Identity,
    zirbana_backup::Archive,
    zirbana_backup::Subject,
    zirbana_build::Sources,
    zirbana_certificates::Trust,
    zirbana_certificates::Certificate,
    zirbana_certificates::PrivateKey,
    zirbana_certificates::acme::AccountKey,
    zirbana_certificates::acme::Order,
    zirbana_code_hosts::Commit,
    zirbana_compute::disks::Image,
    zirbana_compute::disks::Snapshot,
    zirbana_compute::hardware::DiskKind,
    zirbana_dns::Publication,
    zirbana_dns::moves::Move,
    zirbana_firewall::Policy,
    zirbana_jobs::postgres::schema::Discarded,
    zirbana_k3s::configuration::TokenHash,
    zirbana_maintenance::Maintenance,
    zirbana_managed_databases::copies::CopyOrder,
    zirbana_managed_databases::copies::Cutoff,
    zirbana_managed_databases::servers::Source,
    zirbana_mesh_networks::Membership,
    zirbana_object_storage::BucketRestore,
    zirbana_object_storage::servers::Engine,
    zirbana_postgres::Demand,
    zirbana_postgres::backup::ExcludedExtension,
    zirbana_postgres::connection::NamedPool,
    zirbana_postgres::connection::Tls,
    zirbana_postgres::docker::ArchiveReader,
    zirbana_postgres::docker::Cleared,
    zirbana_postgres::docker::Restoration,
    zirbana_postgres::docker::Restoration<zirbana_postgres::docker::Installed>,
    zirbana_postgres::docker::Successor,
    zirbana_postgres::docker::Successor<zirbana_postgres::docker::Ready>,
    zirbana_postgres::docker::Successor<zirbana_postgres::docker::Recovered>,
    zirbana_postgres::docker::Successor<zirbana_postgres::docker::Serving>,
    zirbana_postgres::docker::SuccessorStage,
    zirbana_postgres::installation::Installation,
    zirbana_postgres::pgbackrest::Recovery,
    zirbana_postgres::replication::Election,
    zirbana_postgres::replication::LastPosition,
    zirbana_postgres::replication::Loss,
    zirbana_postgres::replication::Position,
    zirbana_postgres::replication::Quorum,
    zirbana_provisioning::outputs::Secret,
    zirbana_reachability::networks::Attachment,
    zirbana_reverse_proxy::traefik::Change,
    zirbana_reverse_proxy::traefik::Routes,
    zirbana_rollouts::rollout::Rollout,
    zirbana_service_manager::ServiceId,
    zirbana_volumes::Export,
    zirbana_volumes::VersionId,
    zirbana_volumes::filesystems::Redundancy,
    zirbana_volumes::filesystems::Throughput,
    zirbana_volumes::mounts::DiskFilesystem,
    zirbana_volumes::mounts::Format,
    zirbana_volumes::mounts::Mount,
    zirbana_state::Holder,
    exchange::Receipt,
    zirbana_state::records::Fingerprint,
    zirbana_state::records::Revision,
    zirbana_valkey::Engine,
    zirbana_valkey::container::Capacity,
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

// --- [OUTPUTS]

pub(crate) trait Settled {
    fn settled(&self) -> Option<&outputs::Outputs<Infrastructure>>;

    fn outputs_of<K: Resource>(&self) -> Option<&K::Outputs> { K::outputs(&self.settled()?.values) }

    fn secrets_of<K: Resource>(&self) -> Option<&K::Secrets> { K::secrets(&self.settled()?.secrets) }
}

impl Settled for outputs::Outputs<Infrastructure> {
    fn settled(&self) -> Option<&Self> { Some(self) }
}

impl Settled for Request<Infrastructure> {
    fn settled(&self) -> Option<&outputs::Outputs<Infrastructure>> { self.outputs() }
}

impl Settled for Record<Infrastructure> {
    fn settled(&self) -> Option<&outputs::Outputs<Infrastructure>> { self.outputs() }
}

impl<E> Settled for Step<'_, Infrastructure, E> {
    fn settled(&self) -> Option<&outputs::Outputs<Infrastructure>> { self.current() }
}

impl super::Snapshot {
    pub(crate) fn outputs<K: Resource>(&self, address: &Address) -> Option<&K::Outputs> { self.record(address)?.outputs_of::<K>() }

    pub(crate) fn secrets<K: Resource>(&self, address: &Address) -> Option<&K::Secrets> { self.record(address)?.secrets_of::<K>() }
}

pub(super) fn sustained<'origin>(earlier: Option<&'origin Origin>, stated: &'origin Origin) -> &'origin Origin {
    earlier.filter(|origin| matches!((stated, origin), (Origin::Create, Origin::Adopt(_)))).unwrap_or(stated)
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

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use Rewrite;
