use core::time::Duration;

use ipnet::IpNet;
use uuid::Uuid;
use zirbana::names::{Domain, Hostname, Name};
use zirbana::reference::{Address, Segment};

// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! segment {
    (read $kind:ident) => { Segment::$kind };
    (read $kind:ident $field:ident) => { Segment::$kind($field) };
    (read [$($kind:ident)|+] $field:ident) => { $field @ ($(Segment::$kind(_))|+) };
    (write $kind:ident) => { Segment::$kind };
    (write $kind:ident $field:ident) => { Segment::$kind($field.clone()) };
    (write [$($kind:ident)|+] $field:ident) => { $field.clone() };
}

macro_rules! steps {
    ($($case:ident $(($($field:ident: $type:ty),+))? = $root:tt $(($owner:ident))? $(/ $part:tt $(($name:ident))?)* $(, $minutes:literal min)? $(, $free:ident)?;)+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(crate) enum StepKind<'address> {
            $($case $(($(&'address $type),+))?,)+
            Share(&'address Address),
            Queue(&'address Address),
        }

        impl<'address> StepKind<'address> {
            pub(crate) fn of(address: &'address Address) -> Option<Self> {
                match address.segments() {
                    [Segment::Operation, ..] => None,
                    $([segment!(read $root $($owner)?) $(, segment!(read $part $($name)?))*] => Some(Self::$case $(($($field),+))?),)+
                    [.., Segment::Database(_) | Segment::Cache(_) | Segment::Kv(_) | Segment::Bucket(_) | Segment::Identity(_)] => Some(Self::Share(address)),
                    [.., Segment::Queue(_) | Segment::Stream(_)] => Some(Self::Queue(address)),
                    _ => None,
                }
            }

            const fn minutes(self) -> u64 {
                match self {
                    Self::Account | Self::Asset(Segment::Address(_)) => 5,
                    Self::Asset(Segment::Disk(_)) => 10,
                    Self::Asset(_) => 60,
                    $($(Self::$case { .. } => $minutes,)?)+
                    _ => 0,
                }
            }

            pub(crate) const fn is_free(self) -> bool {
                match self {
                    $($(Self::$case { .. } => ${ignore($free)} true,)?)+
                    _ => false,
                }
            }
        }

        impl From<StepKind<'_>> for Address {
            fn from(kind: StepKind<'_>) -> Self {
                match kind {
                    $(StepKind::$case $(($($field),+))? => Self::from(segment!(write $root $($owner)?)).join([$(segment!(write $part $($name)?)),*]),)+
                    StepKind::Share(address) | StepKind::Queue(address) => address.clone(),
                }
            }
        }
    };
}

steps! {
    // --- [ENVIRONMENT]

    Account = Ingress / Certificate;
    DataCopy = Backup;

    // --- [NETWORKS]

    Network(network: Name) = Network(network), 10 min, free;
    Subnet(network: Name, range: IpNet) = Network(network) / Subnet(range), 10 min, free;
    Gateway(network: Name, range: IpNet) = Network(network) / Subnet(range) / Gateway, 15 min;
    RouteTable(network: Name, range: IpNet) = Network(network) / Subnet(range) / RouteTable, 5 min, free;
    Peering(network: Name, peer: Name) = Network(network) / Peering(peer), 10 min, free;
    Firewall(network: Name) = Network(network) / Ingress, 5 min, free;
    FirewallRelease(network: Name) = Network(network) / Ingress / Release, 5 min;

    // --- [MESHES]

    Mesh(mesh: Uuid) = Mesh(mesh), 5 min, free;
    MeshRelease(mesh: Uuid) = Mesh(mesh) / Release, 5 min;

    // --- [STORAGE]

    Asset(asset: Segment) = [Disk | Snapshot | Address | Image](asset);
    Attachment(asset: Segment) = [Disk | Snapshot | Address | Image](asset) / Attachment, 10 min, free;
    AttachmentRelease(asset: Segment) = [Disk | Snapshot | Address | Image](asset) / Attachment / Release, 15 min;
    Filesystem(disk: Name) = Disk(disk) / Filesystem, 10 min;
    Volume(volume: Name) = Volume(volume);
    VolumeMount(volume: Name, machine: Name) = Volume(volume) / Machine(machine);

    // --- [SHARED_FILESYSTEMS]

    SharedFilesystem(filesystem: Name) = SharedFilesystem(filesystem), 20 min;
    SharedFilesystemRelease(filesystem: Name) = SharedFilesystem(filesystem) / Release, 10 min;
    MountTarget(filesystem: Name, range: IpNet) = SharedFilesystem(filesystem) / Subnet(range), 10 min;
    Mount(filesystem: Name, machine: Name) = SharedFilesystem(filesystem) / Machine(machine), 10 min;
    MountRelease(filesystem: Name, machine: Name) = SharedFilesystem(filesystem) / Machine(machine) / Release, 10 min;

    // --- [MACHINES]

    Machine(machine: Name) = Machine(machine), 15 min;
    Forwarding(machine: Name) = Machine(machine) / Forwarding, 5 min, free;
    Membership(machine: Name, mesh: Uuid) = Machine(machine) / Mesh(mesh), 15 min, free;
    Runtime(machine: Name) = Machine(machine) / Runtime, 15 min;
    Services(machine: Name) = Machine(machine) / Services;
    MachineCertificate(machine: Name) = Machine(machine) / Certificate, 5 min;
    Daemons(machine: Name) = Machine(machine) / Daemons;
    Duty(machine: Name, duty: Name) = Machine(machine) / Daemon(duty);
    MachineArtifacts(machine: Name) = Machine(machine) / Artifacts;
    Proxy(machine: Name) = Machine(machine) / Ingress, free;
    ProxyRelease(machine: Name) = Machine(machine) / Ingress / Release;
    MachineRelease(machine: Name) = Machine(machine) / Release;

    // --- [CLUSTERS]

    Cluster(cluster: Name) = Cluster(cluster), 60 min;
    ClusterRelease(cluster: Name) = Cluster(cluster) / Release;

    // --- [SERVERS]

    Server(server: Name) = Instance(server), 45 min;
    ServerRuntime(server: Name) = Instance(server) / Runtime, 45 min;
    ServerBackup(server: Name) = Instance(server) / Backup, 45 min;
    ServerCertificate(server: Name) = Instance(server) / Certificate, 5 min;
    ServerRelease(server: Name) = Instance(server) / Release;
    Member(server: Name, machine: Name) = Instance(server) / Machine(machine);
    MemberCertificate(server: Name, machine: Name) = Instance(server) / Machine(machine) / Certificate, 5 min;

    // --- [WORKLOADS]

    Artifacts(app: Name) = App(app) / Artifacts;
    Process(app: Name, process: Name) = App(app) / Process(process);
    Release(app: Name) = App(app) / Release;
    Publication(owner: Segment) = [App | Container](owner) / Ingress, free;
    Container(container: Name) = Container(container);
    Daemon(daemon: Name) = Daemon(daemon);

    // --- [NAMES]

    Zone(zone: Domain) = Zone(zone);
    Tunnel(zone: Domain) = Zone(zone) / Tunnel, 5 min, free;
    Connector(zone: Domain) = Zone(zone) / Tunnel / Runtime, 15 min;
    Route(hostname: Hostname) = Route(hostname), 15 min, free;
    Certificate(hostname: Hostname) = Route(hostname) / Certificate, 5 min;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn operation_timeout(address: &Address) -> Duration {
    let ordered = address.order().map(|(resource, _)| resource);
    Duration::from_mins(StepKind::of(ordered.as_ref().unwrap_or(address)).map_or(0, StepKind::minutes))
}
