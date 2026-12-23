# --- [DECLARATIONS] --------------------------------------------------------------------

"""Builders of a definition, and the shapes they return."""

from collections.abc import Callable, Mapping, Sequence
from types import EllipsisType
from typing import Literal, NewType, NotRequired, ReadOnly, TypedDict, cast, overload
from zirbana import aws, azure, backblaze, cloudflare, digitalocean, doppler, github, google, hostinger, incus, netbird, tailscale
import zirbana._values

__all__ = ["Acme", "AddressAttachment", "AddressFamily", "AddressSource", "AddressSourceAdoptAddress", "AddressSourceAdoptAddressFields", "AddressSourceAllocateAddress", "AddressSourceAllocateAddressFields", "App", "AppId", "AppProcesses", "Asset", "AssetDisk", "AssetDiskSnapshot", "AssetMachineImage", "AssetReservedAddress", "Attempts", "AwsEc2", "AwsLaunch", "AwsObjectStorage", "AwsRds", "AwsS3", "AzureDnsZone", "AzureFlexibleServer", "AzureLaunch", "AzureVirtualMachine", "AzureVmImage", "AzureVmImageId", "AzureVmImageMarketplace", "AzureVmImageMarketplaceFields", "BackblazeB2", "BackupPolicy", "Base", "BaseDotnet", "BaseNode", "BasePython", "BaseRust", "Binary", "BinaryFile", "Bucket", "BucketAwsS3", "BucketBackblazeB2", "BucketCloudflareR2", "BucketS3Compatible", "Capacity", "CapacityAwsEc2", "CapacityAzureVirtualMachine", "CapacityDigitaloceanServer", "CapacityGoogleCompute", "CapacityHostingerVps", "CapacityIncusMachine", "CapacitySsh", "CloudflareR2", "CloudflareZone", "Container", "ContainerId", "Crate", "Cron5", "Daemon", "DaemonId", "Days", "DigitaloceanPostgres", "DigitaloceanServer", "DigitaloceanSpaces", "DigitaloceanZone", "Disk", "DiskAttachment", "DiskPlacement", "DiskPlacementResourceGroup", "DiskPlacementStoragePool", "DiskSlot", "DiskSlotDevice", "DiskSlotLun", "DiskSnapshot", "DiskSource", "DiskSourceAdoptDisk", "DiskSourceAdoptDiskFields", "DiskSourceNewDisk", "DiskSourceNewDiskFields", "DiskSourceRestoreDisk", "DiskSourceRestoreDiskFields", "Docker", "DockerStart", "Document", "Dotnet", "Duration", "Endpoint", "Environment", "EnvironmentId", "ExistingPolicy", "Exporter", "Extension", "ExtensionNameVersion", "Files", "Form", "FormAwsObjectStorage", "FormAwsRds", "FormAzureFlexibleServer", "FormDigitaloceanPostgres", "FormDigitaloceanSpaces", "FormGoogleCloudSql", "GitHubDelivery", "GoogleCloudSql", "GoogleCompute", "GoogleDnsZone", "GoogleLaunch", "HostIdentity", "HostIdentityHostAuthority", "HostIdentityHostKey", "HostingerLaunch", "HostingerVps", "Http", "Identity", "Image", "IncusEndpoint", "IncusEndpointHttps", "IncusEndpointUnix", "IncusLaunch", "IncusMachine", "Ingress", "Instance", "InstanceId", "InstanceServesItemQueue", "IpNet", "Ipv4Net", "Ipv6Net", "Keep", "Lifetime", "LifetimeExpiring", "LifetimeExpiringFields", "Limits", "Local", "Logs", "Machine", "MachineConnection", "MachineId", "MachineImage", "Member", "Move", "Nat", "Network", "NetworkNetbirdNetwork", "NetworkNetbirdNetworkFields", "NetworkProvider", "NetworkProviderAwsVpc", "NetworkProviderAwsVpcFields", "NetworkProviderAzureVirtualNetwork", "NetworkProviderAzureVirtualNetworkFields", "NetworkProviderDigitaloceanVpc", "NetworkProviderDigitaloceanVpcFields", "NetworkProviderGoogleVpc", "NetworkProviderGoogleVpcFields", "NetworkTailscaleTailnet", "NetworkTailscaleTailnetFields", "Objects", "Once", "OtlpProtocol", "Override", "Package", "Part", "Place", "Postgres", "PostgresLimits", "PostgresSetting", "PreviewPolicy", "Process", "ProcessReference", "Queue", "QueueName", "Ready", "ReadyExecWithin", "ReadyHttpWithin", "ReadyTcpWithin", "Receive", "ReceiveQueue", "Redirect", "Renew", "Repository", "Request", "RequestBucket", "RequestIdentity", "RequestPostgres", "RequestQueue", "RequestQueueName", "RequestReceive", "RequestStream", "ReservedAddress", "Restart", "RetireMachine", "Route", "Route53Zone", "S3Compatible", "Scheduling", "SchemaRisk", "Scope", "Scrape", "Seed", "SeedTarget", "Server", "ServerAwsInstance", "ServerAzureVm", "ServerDigitaloceanDroplet", "ServerDigitaloceanDropletFields", "ServerExisting", "ServerExistingFields", "ServerGoogleInstance", "ServerHostingerOrder", "ServerIncusInstance", "Setting", "SettingSetting", "Signal", "Size", "SnapshotSource", "SnapshotSourceAdoptSnapshot", "SnapshotSourceAdoptSnapshotFields", "SnapshotSourceCopyDisk", "SnapshotSourceCopyDiskFields", "Source", "SourceFiles", "SourceImage", "Ssh", "SshAlgorithms", "SshIdentity", "SshIdentitySshAgent", "SshIdentitySshAgentFields", "SshIdentitySshCertificate", "SshIdentitySshCertificateFields", "Start", "StaticRoute", "Steady", "Stop", "StorageDisposition", "Stream", "Structure", "Subnet", "Telemetry", "Tunnel", "UserName", "VirtualNetwork", "Visibility", "Weekday", "Window", "WorkingDirectory", "Zone", "ZoneAwsRoute53", "ZoneAzureDns", "ZoneCloudflareZone", "ZoneDigitaloceanZone", "ZoneExternalZone", "ZoneExternalZoneFields", "ZoneGoogleDns", "ZoneId", "acme", "adopt_address", "adopt_disk", "adopt_snapshot", "allocate_address", "app", "aws", "azure", "backblaze", "backend", "bucket", "cache", "cloudflare", "container", "copy_disk", "daemon", "digitalocean", "disk", "disk_snapshot", "doppler", "dotnet", "environment", "ephemeral", "existing", "expiring", "external_zone", "file", "files", "github", "google", "hostinger", "identity", "image", "incus", "ingress", "instance", "kv", "machine", "machine_image", "nat", "netbird", "new_disk", "node", "otlp", "override", "place", "postgres", "python", "queue", "receive", "redis", "reserved_address", "restore_disk", "retire_machine", "route", "rust", "rustfs", "s3_compatible", "scrape", "secret", "setting", "ssh", "ssh_agent", "ssh_certificate", "stable", "static_route", "stream", "subnet", "tailscale", "telemetry", "vpc"]

AppId = NewType("AppId", str)

ContainerId = NewType("ContainerId", str)

DaemonId = NewType("DaemonId", str)

EnvironmentId = NewType("EnvironmentId", str)

InstanceId = NewType("InstanceId", str)

MachineId = NewType("MachineId", str)

ZoneId = NewType("ZoneId", str)

class Acme(TypedDict):
    directory: NotRequired[Endpoint | None]
    """The ACME directory URL. Omit it to use the ingress provider's default."""
    email: str
    """Contact address for the ACME account."""

class AddressAttachment(TypedDict):
    interface: NotRequired[str | None]
    """Provider interface identity when the machine has no unique primary interface."""
    machine: MachineId

type AddressFamily = Literal["ipv4", "ipv6"]

type AddressSource = AddressSourceAllocateAddress | AddressSourceAdoptAddress

class AddressSourceAllocateAddress(TypedDict):
    allocateAddress: AddressSourceAllocateAddressFields

class AddressSourceAllocateAddressFields(TypedDict):
    family: AddressFamily

class AddressSourceAdoptAddress(TypedDict):
    adoptAddress: AddressSourceAdoptAddressFields

class AddressSourceAdoptAddressFields(TypedDict):
    id: str

class App(TypedDict):
    """An app of a backend: its identity and source, the parts it needs, the settings it reads, and the processes it runs."""

    id: AppId
    """Identity of this app: `app:` and the name its writer chose."""
    needs: NotRequired[Mapping[str, Request]]
    """Each share of a part this app requests, under the key its code reads it by."""
    processes: NotRequired[ReadOnly[Mapping[str, zirbana._values.Row[ProcessReference]]]]
    """Each process this app runs, by its name, each of which its builder returns with a reference that a place row and a route print."""
    settings: NotRequired[Mapping[str, Setting]]
    """Each setting this app reads, under its key."""
    source: Source
    """What the engine builds this app's image from."""

type Asset = AssetDisk | AssetDiskSnapshot | AssetReservedAddress | AssetMachineImage

class AssetDisk(TypedDict):
    disk: Disk

class AssetDiskSnapshot(TypedDict):
    diskSnapshot: DiskSnapshot

class AssetReservedAddress(TypedDict):
    reservedAddress: ReservedAddress

class AssetMachineImage(TypedDict):
    machineImage: MachineImage

type Attempts = Literal["unlimited"] | int
"""How many starts a supervisor tries: a count, or no limit."""

class AwsEc2(TypedDict):
    """An EC2 instance type in an AWS region."""

    credential: NotRequired[str | None]
    """Prefix of the credential variables for this account."""
    instanceType: str
    """The EC2 instance type, such as `c8g.large`."""
    region: str
    """The AWS region to query."""
    zone: NotRequired[str | None]
    """An Availability Zone in that region. Omit it to discover all zone offerings."""

class AwsLaunch(TypedDict):
    """Provision an EC2 instance in the selected subnet from the specified AMI."""

    ami: str
    private: NotRequired[bool]
    publicIp: NotRequired[bool | None]
    """Assign a public IPv4 address. Omit to inherit the subnet setting."""
    securityGroups: NotRequired[Sequence[str]]
    sshKey: NotRequired[str | None]
    subnet: NotRequired[str | None]
    """An existing subnet ID. Omit when a declared subnet assigns this machine."""
    user: UserName
    """The SSH login provided by the selected AMI."""

class AwsObjectStorage(TypedDict):
    """Amazon S3 for app object storage in an AWS region."""

    credential: NotRequired[str | None]
    region: str
    """The AWS region."""

AwsRds = TypedDict("AwsRds", {"class": str, "credential": NotRequired[str | None], "region": str})
"""Amazon RDS for PostgreSQL in an AWS region."""

class AwsS3(TypedDict):
    bucket: str
    credential: NotRequired[str | None]
    """Prefix for this bucket's AWS credentials."""
    region: NotRequired[str | None]
    """AWS region. When omitted the AWS SDK resolves the region."""

class AzureDnsZone(TypedDict):
    credential: NotRequired[str | None]
    id: ZoneId
    """The identity of the zone, including its domain."""
    resourceGroup: str
    subscription: str

class AzureFlexibleServer(TypedDict):
    """Azure Database for PostgreSQL Flexible Server in a subscription and region."""

    credential: NotRequired[str | None]
    region: str
    """The Azure location name."""
    size: str
    """The Flexible Server SKU name."""
    subscription: str
    """The Azure subscription ID."""
    tier: str
    """The Flexible Server SKU tier."""

class AzureLaunch(TypedDict):
    """Provision a virtual machine with a caller-selected image."""

    image: AzureVmImage
    networkInterface: NotRequired[str | None]
    """The ARM resource ID of an existing network interface. Omit it to create one in the machine's network."""
    private: NotRequired[bool]
    resourceGroup: str
    user: UserName
    """Administrator username required by Azure for the VM."""

class AzureVirtualMachine(TypedDict):
    """An Azure virtual machine size in a subscription and location."""

    credential: NotRequired[str | None]
    """Prefix of the credential variables for this account."""
    region: str
    """The Azure location name to query."""
    size: str
    """The virtual machine SKU name."""
    subscription: str
    """The Azure subscription ID whose restrictions apply."""
    zone: NotRequired[str | None]
    """A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings."""

type AzureVmImage = AzureVmImageId | AzureVmImageMarketplace
"""An Azure image resource ID or a version of a platform image."""

class AzureVmImageId(TypedDict):
    id: str

class AzureVmImageMarketplace(TypedDict):
    marketplace: AzureVmImageMarketplaceFields

class AzureVmImageMarketplaceFields(TypedDict):
    offer: str
    publisher: str
    sku: str
    version: str

class BackblazeB2(TypedDict):
    """A bucket of Backblaze B2 a person named, in the region its key's account fixes, held as written for Backblaze to refuse."""

    bucket: str
    """Name of the bucket: 6 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, never starting `b2-`, unique across every account."""
    credential: NotRequired[str | None]
    """Prefix of the credential variables for this account."""

class BackupPolicy(TypedDict):
    """An explicit schedule and retention policy for database recovery copies in the selected bucket."""

    every: Duration
    """Time between scheduled backup attempts for one database."""
    keep: int
    """Number of completed recovery copies kept for each database."""

type Base = BaseNode | BasePython | BaseDotnet | BaseRust
"""A project folder on a named base, which the engine builds by its package manager's own recipe."""

class BaseNode(TypedDict):
    """A package folder of a pnpm workspace."""

    node: Package

class BasePython(TypedDict):
    """A project folder of a uv workspace."""

    python: Package

class BaseDotnet(TypedDict):
    """A .NET project file."""

    dotnet: Dotnet

class BaseRust(TypedDict):
    """A crate folder of a Cargo workspace."""

    rust: Crate

type Binary = Literal["present"] | BinaryFile
"""Where a daemon's program comes from."""

class BinaryFile(TypedDict):
    """A file the engine uploads, by its path."""

    file: str

type Bucket = BucketBackblazeB2 | BucketCloudflareR2 | BucketAwsS3 | BucketS3Compatible
"""An existing bucket at the named provider."""

type _BucketBackblazeB2BackblazeB2 = BackblazeB2
BucketBackblazeB2 = TypedDict("BucketBackblazeB2", {"backblaze.b2": _BucketBackblazeB2BackblazeB2})
"""A bucket of Backblaze B2, which holds a backup alone and serves no app's object storage."""

type _BucketCloudflareR2CloudflareR2 = CloudflareR2
BucketCloudflareR2 = TypedDict("BucketCloudflareR2", {"cloudflare.r2": _BucketCloudflareR2CloudflareR2})
"""A bucket of Cloudflare R2."""

type _BucketAwsS3AwsS3 = AwsS3
BucketAwsS3 = TypedDict("BucketAwsS3", {"aws.s3": _BucketAwsS3AwsS3})
"""An existing Amazon S3 bucket."""

type _BucketS3CompatibleS3Compatible = S3Compatible
BucketS3Compatible = TypedDict("BucketS3Compatible", {"s3.compatible": _BucketS3CompatibleS3Compatible})
"""An existing S3-compatible bucket whose store honors PutObject If-Match and If-None-Match."""

type Capacity = CapacitySsh | CapacityDigitaloceanServer | CapacityAwsEc2 | CapacityAzureVirtualMachine | CapacityGoogleCompute | CapacityHostingerVps | CapacityIncusMachine
"""What a machine runs on: a server a provider rents, or a machine a project owns."""

class CapacitySsh(TypedDict):
    """A machine a project owns, reached over SSH."""

    ssh: Ssh

type _CapacityDigitaloceanServerDigitaloceanServer = DigitaloceanServer
CapacityDigitaloceanServer = TypedDict("CapacityDigitaloceanServer", {"digitalocean.server": _CapacityDigitaloceanServerDigitaloceanServer})
"""A Droplet DigitalOcean rents, by its size and an optional region."""

type _CapacityAwsEc2AwsEc2 = AwsEc2
CapacityAwsEc2 = TypedDict("CapacityAwsEc2", {"aws.ec2": _CapacityAwsEc2AwsEc2})

type _CapacityAzureVirtualMachineAzureVirtualMachine = AzureVirtualMachine
CapacityAzureVirtualMachine = TypedDict("CapacityAzureVirtualMachine", {"azure.virtualMachine": _CapacityAzureVirtualMachineAzureVirtualMachine})

type _CapacityGoogleComputeGoogleCompute = GoogleCompute
CapacityGoogleCompute = TypedDict("CapacityGoogleCompute", {"google.compute": _CapacityGoogleComputeGoogleCompute})

type _CapacityHostingerVpsHostingerVps = HostingerVps
CapacityHostingerVps = TypedDict("CapacityHostingerVps", {"hostinger.vps": _CapacityHostingerVpsHostingerVps})

type _CapacityIncusMachineIncusMachine = IncusMachine
CapacityIncusMachine = TypedDict("CapacityIncusMachine", {"incus.machine": _CapacityIncusMachineIncusMachine})

class CloudflareR2(TypedDict):
    """A Cloudflare R2 bucket reached with native S3 credentials."""

    bucket: str
    """Name of the bucket: 3 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, unique within its account."""
    credential: NotRequired[str | None]
    """Prefix of the R2 endpoint and credential variables for this account."""

class CloudflareZone(TypedDict):
    account: NotRequired[str | None]
    """The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain."""
    credential: NotRequired[str | None]
    id: ZoneId
    """The identity of the zone, including its domain."""

class Container(TypedDict):
    """A Docker container for any purpose, with a lifetime."""

    command: NotRequired[Sequence[str] | None]
    """Arguments that replace its image's command, run through its image's entrypoint."""
    env: NotRequired[Mapping[str, str]]
    """Each variable its image reads, with its value."""
    id: ContainerId
    """Identity of this container: `container:` and the name its writer chose."""
    image: str
    """Image it runs."""
    keep: NotRequired[Keep]
    """How it is kept running."""
    lifetime: NotRequired[Lifetime]
    """When it stops existing: stable unless stated."""
    logs: NotRequired[Logs]
    """Its output, which Docker's `json-file` driver writes and rotates."""
    port: NotRequired[int | None]
    """Port it listens on, which a route to it and a `ready` probe naming no port reach."""

class Crate(TypedDict):
    """A crate folder and the binary its image runs, and how its build departs from building that binary."""

    bin: NotRequired[str | None]
    """Binary the image runs."""
    build: NotRequired[Sequence[str] | None]
    """Argument list run after the fetch, in place of building the binary."""
    cache: NotRequired[Sequence[str]]
    """Folders kept between builds, each from the repository's root."""
    env: NotRequired[Mapping[str, str | Setting]]
    """Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key."""
    folder: str
    """Crate folder, from the repository's root."""

type Cron5 = str
"""A five-field GitHub Actions cron expression."""

class Daemon(TypedDict):
    """A program the supervisor of its host runs directly: launchd on a Mac, systemd on Linux."""

    after: NotRequired[Sequence[DaemonId]]
    """Daemons it starts after."""
    binary: NotRequired[Binary]
    """Where its program comes from: present on its host unless stated."""
    command: Sequence[str]
    """Program and its arguments."""
    cwd: NotRequired[WorkingDirectory | None]
    """Folder it runs in: its scope's engine folder unless stated."""
    env: NotRequired[Mapping[str, str]]
    """Each variable it reads, with its value: `PATH` alone unless stated, which a stated `PATH` replaces."""
    id: DaemonId
    """Identity of this daemon: `daemon:` and the name its writer chose."""
    keep: NotRequired[Keep]
    """How it is kept running."""
    limits: NotRequired[Limits]
    """Resources it may hold."""
    logs: NotRequired[Logs]
    """File limits for launchd on macOS. Omit on Linux, where the journal controls retention."""
    scope: NotRequired[Scope | None]
    """Whose supervisor runs it, where its environment decides otherwise: its user's in `local`, and the system's on a machine."""
    user: NotRequired[UserName | None]
    """User it runs as, under system scope: root unless stated."""

type Days = str
"""A time of whole days above zero, read as a duration is and counted in days, as `expire` of a bucket holds it."""

class DigitaloceanPostgres(TypedDict):
    """DigitalOcean Managed PostgreSQL in a DigitalOcean region."""

    credential: NotRequired[str | None]
    region: str
    """The DigitalOcean region slug."""
    size: str
    """The database plan size slug."""

class DigitaloceanServer(TypedDict):
    """A Droplet size and its optional region, resolved from DigitalOcean's current offerings."""

    credential: NotRequired[str | None]
    """Prefix of the credential variables for this account."""
    region: NotRequired[str | None]
    """A region slug. Omit it to discover the size in every offered region."""
    size: str
    """The size slug of the Droplet."""

class DigitaloceanSpaces(TypedDict):
    """DigitalOcean Spaces for app object storage in a DigitalOcean region."""

    credential: NotRequired[str | None]
    region: str
    """The Spaces region slug."""

class DigitaloceanZone(TypedDict):
    credential: NotRequired[str | None]
    id: ZoneId

class Disk(TypedDict):
    attachment: NotRequired[DiskAttachment | None]
    """Attach the disk to this machine after verifying native ownership and locality."""
    credential: NotRequired[str | None]
    """Credential prefix for this disk. Omit to use the account selected by its scope."""
    name: str
    placement: NotRequired[DiskPlacement | None]
    scope: MachineId
    """Machine capacity declaration identifying this disk's provider and location. The disk can outlive the machine."""
    source: DiskSource

class DiskAttachment(TypedDict):
    machine: MachineId
    slot: NotRequired[DiskSlot | None]

type DiskPlacement = DiskPlacementResourceGroup | DiskPlacementStoragePool

class DiskPlacementResourceGroup(TypedDict):
    resourceGroup: str

class DiskPlacementStoragePool(TypedDict):
    storagePool: str

type DiskSlot = DiskSlotDevice | DiskSlotLun

class DiskSlotDevice(TypedDict):
    device: str

class DiskSlotLun(TypedDict):
    lun: int

class DiskSnapshot(TypedDict):
    name: str
    source: SnapshotSource

type DiskSource = DiskSourceNewDisk | DiskSourceAdoptDisk | DiskSourceRestoreDisk

class DiskSourceNewDisk(TypedDict):
    newDisk: DiskSourceNewDiskFields

class DiskSourceNewDiskFields(TypedDict):
    size: Size

class DiskSourceAdoptDisk(TypedDict):
    adoptDisk: DiskSourceAdoptDiskFields

class DiskSourceAdoptDiskFields(TypedDict):
    id: str
    size: NotRequired[Size | None]

class DiskSourceRestoreDisk(TypedDict):
    restoreDisk: DiskSourceRestoreDiskFields

class DiskSourceRestoreDiskFields(TypedDict):
    size: Size
    snapshot: str

class Docker(TypedDict):
    """Docker of this computer, as a writer departs from the engine's own choices."""

    cpus: NotRequired[int | None]
    """Processors for the Linux guest on macOS. Lima chooses the initial count when omitted."""
    memory: NotRequired[Size | None]
    """Memory for the Linux guest on macOS. Lima chooses the initial size when omitted."""
    start: NotRequired[DockerStart | None]
    """When Docker starts, where the engine starts it on first use otherwise."""

type DockerStart = Literal["login"]
"""When Docker of this computer starts, as a writer departs from its start on first use."""

class Document(TypedDict):
    """One backend as its definition printed it, holding what its writer stated and nothing else."""

    apps: NotRequired[Sequence[App]]
    """Apps of the backend, each of which every environment runs unless it narrows its apps."""
    backend: str
    """Name of the backend, which marks everything made for it."""
    delivery: NotRequired[github.Delivery | None]
    """How a code host promotes revisions and manages previews for this backend."""
    environments: NotRequired[Sequence[Environment]]
    """Environments of the backend beside `local`."""
    forms: NotRequired[Sequence[Form]]
    """Default hosted services for environments. Each environment may override a category or slot."""
    local: NotRequired[Local]
    """This computer, an environment every backend has whether or not it is stated."""
    network: NotRequired[Network | None]
    """Private connectivity shared across machines and CI."""
    schema: str
    """Release that printed this document."""
    state: NotRequired[Bucket | None]
    """An existing dedicated bucket supporting conditional object writes for remote state. Local state stays on this host."""
    telemetry: NotRequired[Telemetry | None]
    """Default OpenTelemetry export destination for application processes."""
    timeout: NotRequired[Duration | None]
    """How long one act of this definition can take, counted from the command's start: when it passes, the run stops waiting on each call and fails naming it.

    Unstated, a run ends at its invoker's deadline alone: the `INT` or `TERM` a person, an agent's client, or CI at its job's limit sends.
    """

class Dotnet(TypedDict):
    """A .NET project file, and how its build departs from `dotnet publish`."""

    build: NotRequired[Sequence[str] | None]
    """Argument list run after the restore, in place of `dotnet publish`."""
    cache: NotRequired[Sequence[str]]
    """Folders kept between builds, each from the repository's root."""
    env: NotRequired[Mapping[str, str | Setting]]
    """Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key."""
    project: str
    """Project file, from the repository's root."""

type Duration = str
"""A span of time above zero in whole microseconds, as jiff reads text: its friendly form (`'2d'`, `'30s'`, `'1h 30m'`) or ISO 8601 (`'PT30S'`).

A day counts 24 hours, so `'2d'` and `'48h'` are one length, a month or a year, whose length no count of days fixes, is refused, and so is a part of a microsecond, which PostgreSQL's `interval` and systemd's times cannot hold.
"""

type Endpoint = str

class Environment(TypedDict):
    """An environment of the backend, holding what its writer stated, each field left out at its own default or at the one the resolver derives."""

    apps: NotRequired[Sequence[AppId] | None]
    """Apps of the backend that run here, at least one: every app unless stated."""
    backup: NotRequired[Bucket | None]
    """Bucket every stateful part of this environment backs up into, where the plan warns of none."""
    backupPolicy: NotRequired[BackupPolicy | None]
    """Scheduled backup frequency and retained copies."""
    containers: NotRequired[Sequence[Container]]
    """Containers of this environment."""
    daemons: NotRequired[Sequence[Daemon]]
    """Programs a host's supervisor runs here."""
    forms: NotRequired[Sequence[Form]]
    """Form of each category, and of each slot of the backend, where it differs here from the backend's `forms`."""
    id: EnvironmentId
    """Identity of this environment: `environment:` and the name its writer chose, which is never `local`."""
    ingress: NotRequired[Ingress | None]
    """Stable entry point for routes in this environment."""
    instances: NotRequired[Sequence[Instance]]
    """Instances that need their own values, each replacing the instance its member derives here."""
    label: NotRequired[str | None]
    """Name prefixing each of its names, so it shares a zone and a list of routes with another environment."""
    machineAssets: NotRequired[Sequence[Asset]]
    """Disks, snapshots, addresses, and images owned independently of any machine."""
    machines: NotRequired[Sequence[Machine]]
    """Machines this environment places things on, each stated whole here and in no other environment."""
    members: NotRequired[Sequence[Member]]
    """Member serving each category in place of the catalog's default."""
    networks: NotRequired[Sequence[VirtualNetwork]]
    """Private address spaces, subnet membership and static routes. Each network has its own routing table."""
    place: NotRequired[Sequence[Place]]
    """Where a process, a container, a daemon, or an instance runs, and how many copies, beside the placement the engine derives and records."""
    postgres: NotRequired[Mapping[str, PostgresSetting]]
    """Server-start settings for PostgreSQL instances on machines in this environment, `idle_in_transaction_session_timeout` one minute unless stated."""
    prometheus: NotRequired[Sequence[Scrape]]
    """Prometheus endpoints to scrape while observing the environment."""
    retireMachines: NotRequired[Sequence[RetireMachine]]
    """Recorded machines to retire. Omitting a machine from the deployment never retires it."""
    routes: NotRequired[Sequence[Route]]
    """Host names and paths that reach a process, a container, or the directory, beside the routes the resolver derives."""
    scheduling: NotRequired[Scheduling]
    """Docker Engine on each machine, or one K3s cluster across them: `'machine'` unless stated."""
    secretConfig: NotRequired[str | None]
    """Name of the selected secrets configuration. When omitted the environment's own name is used."""
    settings: NotRequired[Sequence[Override]]
    """Values of an app's plain settings here, one row per app."""
    telemetry: NotRequired[Telemetry | None]
    """Override the telemetry collector for this environment."""
    window: NotRequired[Window | None]
    """Hours in UTC when a step that pauses an instance's writes runs: the daily hour its instances took fewest writes, recorded and printed by every plan, unless stated."""
    zone: NotRequired[Zone | None]
    """Zone its routes, its directory, and its mail answer under, where a route names no zone of its own."""

type ExistingPolicy = Literal["observe", "adopt", "resize"]

class Exporter(TypedDict):
    endpoint: Endpoint
    """Exact endpoint for this signal, including its complete path for OTLP over HTTP."""
    protocol: NotRequired[OtlpProtocol | None]
    """Transport for this signal. Inherits the collector protocol when omitted."""

type Extension = str | ExtensionNameVersion
"""An extension name from the server catalog, optionally pinned to a PostgreSQL extension version."""

class ExtensionNameVersion(TypedDict):
    name: str
    version: str

type _FilesFrom = Base
Files = TypedDict("Files", {"folder": str, "from": NotRequired[_FilesFrom | None]})
"""A folder of files a file server serves: one that needs no build, or the output folder of a base's build."""

type Form = FormAwsRds | FormAzureFlexibleServer | FormGoogleCloudSql | FormDigitaloceanPostgres | FormAwsObjectStorage | FormDigitaloceanSpaces | Literal["cloudflare.r2", "doppler.project"]
"""A hosted service selected for an app resource or backend slot. Each regional service names the scope of its own provider."""

type _FormAwsRdsAwsRds = AwsRds
FormAwsRds = TypedDict("FormAwsRds", {"aws.rds": _FormAwsRdsAwsRds})

type _FormAzureFlexibleServerAzureFlexibleServer = AzureFlexibleServer
FormAzureFlexibleServer = TypedDict("FormAzureFlexibleServer", {"azure.flexibleServer": _FormAzureFlexibleServerAzureFlexibleServer})

type _FormGoogleCloudSqlGoogleCloudSql = GoogleCloudSql
FormGoogleCloudSql = TypedDict("FormGoogleCloudSql", {"google.cloudSql": _FormGoogleCloudSqlGoogleCloudSql})

type _FormDigitaloceanPostgresDigitaloceanPostgres = DigitaloceanPostgres
FormDigitaloceanPostgres = TypedDict("FormDigitaloceanPostgres", {"digitalocean.postgres": _FormDigitaloceanPostgresDigitaloceanPostgres})

type _FormAwsObjectStorageAwsObjectStorage = AwsObjectStorage
FormAwsObjectStorage = TypedDict("FormAwsObjectStorage", {"aws.objectStorage": _FormAwsObjectStorageAwsObjectStorage})

type _FormDigitaloceanSpacesDigitaloceanSpaces = DigitaloceanSpaces
FormDigitaloceanSpaces = TypedDict("FormDigitaloceanSpaces", {"digitalocean.spaces": _FormDigitaloceanSpacesDigitaloceanSpaces})

class GitHubDelivery(TypedDict):
    """GitHub delivery settings. An omitted repository and branch use the repository origin and its default branch."""

    branch: NotRequired[str | None]
    """Production branch, using the repository's default when omitted."""
    drift: NotRequired[Cron5 | None]
    """Cron schedule for GitHub Actions to inspect drift and expire previews."""
    preview: NotRequired[PreviewPolicy | None]
    """Isolated deployments for open pull requests and when to retire them."""
    production: EnvironmentId
    """Environment to promote after a revision reaches the production branch."""
    repository: NotRequired[Repository | None]
    """Repository owned by the named GitHub user or organization."""
    runner: NotRequired[str | None]
    """GitHub Actions runner label for the workflow."""

class GoogleCloudSql(TypedDict):
    """Cloud SQL for PostgreSQL in a Google Cloud project and region."""

    credential: NotRequired[str | None]
    project: str
    """The Google Cloud project ID."""
    region: str
    """The Google Cloud region."""
    tier: str
    """The Cloud SQL instance tier."""

class GoogleCompute(TypedDict):
    """A Compute Engine machine type in a Google Cloud project and zone."""

    credential: NotRequired[str | None]
    """Prefix of the credential variables for this account."""
    machineType: str
    """The Compute Engine machine type name."""
    project: str
    """The Google Cloud project ID."""
    zone: str
    """The Compute Engine zone to query."""

class GoogleDnsZone(TypedDict):
    credential: NotRequired[str | None]
    id: ZoneId
    """The identity of the zone, including its domain."""
    managedZone: str
    """The managed zone name or ID inside the project."""
    project: str

class GoogleLaunch(TypedDict):
    """Provision a Compute Engine instance and boot disk on a selected network."""

    externalIp: NotRequired[bool]
    image: str
    """The source image resource path for the boot disk."""
    network: NotRequired[str | None]
    """An existing network resource path. Omit when a subnetwork identifies its network."""
    private: NotRequired[bool]
    subnetwork: NotRequired[str | None]
    user: UserName
    """The SSH user enrolled through instance metadata."""

type HostIdentity = HostIdentityHostKey | HostIdentityHostAuthority
"""What a machine proves its identity by, in OpenSSH form."""

class HostIdentityHostKey(TypedDict):
    """The host key it presents."""

    hostKey: str

class HostIdentityHostAuthority(TypedDict):
    """Public key of the authority that signs its host certificate."""

    hostAuthority: str

class HostingerLaunch(TypedDict):
    """Order and set up a prepaid VPS in the selected data center."""

    paymentMethod: NotRequired[int | None]
    postInstallScript: NotRequired[int | None]
    price: str
    """The catalog price item ID including the selected currency and prepaid term."""
    template: int
    user: NotRequired[UserName]

class HostingerVps(TypedDict):
    """A VPS plan in the Hostinger billing catalog."""

    credential: NotRequired[str | None]
    """Prefix of the credential variables for this account."""
    dataCenter: NotRequired[int | None]
    """The VPS data center ID. Omit it to discover every VPS data center the account can see."""
    plan: str
    """The billing catalog item ID of the VPS plan."""

type Http = str
"""Where an HTTP probe asks, written as a path with an optional port before it: `'/health'`, `':9100/metrics'`."""

class Identity(TypedDict):
    """The roles an app holds at its environment's directory beside a resource server's, each stated by its field."""

    callback: NotRequired[str | None]
    """Path of the app's sign-in callback, which makes it a sign-in client, confidential on an app with a process and public with PKCE on a `files` app."""
    native: NotRequired[Sequence[Redirect]]
    """Redirects of a native client, given a client of its own where it lists one: none unless stated."""

class Image(TypedDict):
    """An image a consumer builds by its own means, the one escape from the bases."""

    reference: str
    """The image, named by digest."""

type IncusEndpoint = IncusEndpointUnix | IncusEndpointHttps

class IncusEndpointUnix(TypedDict):
    unix: str

class IncusEndpointHttps(TypedDict):
    https: str

class IncusLaunch(TypedDict):
    """Provision a virtual machine from an Incus image."""

    image: str
    """The image fingerprint or alias."""
    network: NotRequired[str | None]
    pool: NotRequired[str | None]
    private: NotRequired[bool | None]
    """Use the guest's private address. Omit for the usual Incus private network."""
    profiles: NotRequired[Sequence[str]]
    remote: NotRequired[Endpoint | None]
    user: NotRequired[UserName]

class IncusMachine(TypedDict):
    """Capacity borrowed from an Incus project."""

    cpus: NotRequired[int | None]
    credential: NotRequired[str | None]
    endpoint: IncusEndpoint
    memoryBytes: NotRequired[int | None]
    """VM memory limit in bytes."""
    project: str

class Ingress(TypedDict):
    addresses: NotRequired[Sequence[str]]
    """Stable IPv4 and IPv6 addresses. An empty list asks for the machine's observed public addresses."""
    certificates: NotRequired[Acme | None]
    machine: MachineId
    """The machine holding the stable route endpoint."""
    ttl: NotRequired[int | None]
    """Time to live for managed DNS records, in seconds."""

class Instance(TypedDict):
    """An instance a writer names, for a part that needs its own values."""

    id: InstanceId
    """Identity of this instance: `instance:` and the name its writer chose, its part no part of it."""
    major: NotRequired[int | None]
    """Major version it holds or raises, the one place a writer names a version, which a hosted form serves where its provider serves it."""
    move: NotRequired[Move | None]
    """Method of the move a change of its machine or form takes, in place of the method the plan derives."""
    part: Part
    """Part it runs, by the word of its request's builder."""
    serves: NotRequired[Sequence[InstanceServesItemQueue | AppId] | None]
    """Apps and named queues whose shares sit on it, taken from the first instance of its member: every app unless stated."""

class InstanceServesItemQueue(TypedDict):
    """A queue the backend owns, as `needs` prints it."""

    queue: ReadOnly[QueueName]

type IpNet = Ipv4Net | Ipv6Net
"""An IPv4 or IPv6 address with prefix length"""

type Ipv4Net = str
"""An IPv4 address with prefix length"""

type Ipv6Net = str
"""An IPv6 address with prefix length"""

class Keep(TypedDict):
    """How a daemon or a container is kept: when it starts and starts again, how many starts its supervisor tries, when it counts as ready, and how it stops."""

    attempts: NotRequired[Attempts]
    """How many starts its supervisor tries: no limit unless stated."""
    ready: NotRequired[Ready | None]
    """When a started thing counts as ready, where none makes it ready once started."""
    restart: NotRequired[Restart | None]
    """Whether it starts again after it exits: on failure for a daemon, always for a stable or expiring container, and never for an ephemeral one, unless stated."""
    start: NotRequired[Start | None]
    """When it starts: at login under user scope and at boot under system scope for a daemon, at boot for a stable or expiring container, and at a stated act alone for an ephemeral one, unless stated."""
    stop: NotRequired[Stop]
    """How it is stopped."""

type Lifetime = Literal["ephemeral", "stable"] | LifetimeExpiring
"""When a container stops existing."""

class LifetimeExpiring(TypedDict):
    """Removed once a time passes, which a stated condition renews."""

    expiring: LifetimeExpiringFields

class LifetimeExpiringFields(TypedDict):
    renew: NotRequired[Renew | None]
    """What renews that time."""
    time: Duration
    """Time until it is removed."""

class Limits(TypedDict):
    """Resources a daemon may hold."""

    cpus: NotRequired[int | None]
    """Processors it may use."""
    files: NotRequired[int | None]
    """Files it may hold open."""
    memory: NotRequired[Size | None]
    """Memory it may hold."""

class Local(TypedDict):
    """What runs on this computer, the one implied machine of the environment every backend has."""

    containers: NotRequired[Sequence[Container]]
    """Containers this computer runs."""
    daemons: NotRequired[Sequence[Daemon]]
    """Programs the supervisor of this computer runs directly."""
    docker: NotRequired[Docker]
    """Docker of this computer: the size of the Linux guest of a Mac, and when Docker starts."""
    members: NotRequired[Sequence[Member]]
    """Service engines to use on this computer in place of catalog defaults."""
    postgres: NotRequired[Mapping[str, PostgresSetting]]
    """Server-start settings for PostgreSQL instances on this computer, `idle_in_transaction_session_timeout` one minute unless stated."""

class Logs(TypedDict):
    """Log file limits for a Docker container or a launchd job."""

    maxFiles: NotRequired[int]
    """Maximum number of files including the active log. By default only the active log remains."""
    maxSize: NotRequired[Size]
    """Size at which a file rotates: 50 MB unless stated."""

class Machine(TypedDict):
    """A machine of an environment, and what it runs on."""

    capacity: Capacity
    """What it runs on: a server a provider rents, or a machine a project owns."""
    connection: NotRequired[MachineConnection]
    """How SSH to it opens, where it departs from the key of the secret store and a direct route."""
    id: MachineId
    """Identity of this machine: `machine:` and the name its writer chose."""
    server: NotRequired[Server | None]
    """An existing provider instance to use, or a server to provision. Without it a provider capacity only describes an offering."""

class MachineConnection(TypedDict):
    """How SSH to a machine opens."""

    algorithms: NotRequired[SshAlgorithms]
    """Algorithms offered to the machine, by their SSH names and most preferred first."""
    host: NotRequired[HostIdentity | None]
    """What the machine proves itself by. Unless stated, the first `apply` learns its host key and later ones require it."""
    identity: NotRequired[SshIdentity | None]
    """What signs the login. Unless stated, it is the private key the secret store holds by machine name."""
    jump: NotRequired[MachineId | None]
    """Machine of this environment to connect through."""
    keepalive: NotRequired[Duration]
    """Silence after which the machine is asked whether it still answers: 15 seconds unless stated."""
    sessions: NotRequired[int | None]
    """Commands and streams open on it at once: as many as the work needs unless stated. OpenSSH accepts 10 by its own `MaxSessions`."""
    timeout: NotRequired[Duration]
    """Longest wait for one connection to open and log in: 30 seconds unless stated."""
    unanswered: NotRequired[int]
    """Unanswered questions that end the connection: 3 unless stated."""

class MachineImage(TypedDict):
    machine: MachineId
    """A stopped machine whose boot image is captured."""
    name: str

type Member = Literal["redis", "rustfs"]
"""A member of the catalog that serves its category in place of the category's default."""

type Move = Literal["physical", "logical", "copy", "import"]
"""How a stateful instance moves to another machine or form, from the closed set a writer states one from."""

class Nat(TypedDict):
    address: NotRequired[str | None]
    """An allocated, unassigned public IPv4 address from the provider account."""
    existing: NotRequired[str | None]
    """Native identity of an existing NAT gateway to adopt."""
    size: NotRequired[int | None]
    """Provider plan capacity, for providers that require a sized gateway."""
    uplink: NotRequired[Ipv4Net | None]
    """A separate provider subnet with public egress when the gateway must live outside this private subnet."""

type Network = NetworkTailscaleTailnet | NetworkNetbirdNetwork
"""Private access over an existing overlay. Independent of cloud and container networking."""

type _NetworkTailscaleTailnetFields = NetworkTailscaleTailnetFields
NetworkTailscaleTailnet = TypedDict("NetworkTailscaleTailnet", {"tailscale.tailnet": _NetworkTailscaleTailnetFields})

class NetworkTailscaleTailnetFields(TypedDict):
    credential: NotRequired[str | None]
    tailnet: str

type _NetworkNetbirdNetworkFields = NetworkNetbirdNetworkFields
NetworkNetbirdNetwork = TypedDict("NetworkNetbirdNetwork", {"netbird.network": _NetworkNetbirdNetworkFields})

class NetworkNetbirdNetworkFields(TypedDict):
    credential: NotRequired[str | None]
    endpoint: str
    """Management API root, including its API path. Hosted and self-managed endpoints use the same contract."""

type NetworkProvider = NetworkProviderAwsVpc | NetworkProviderAzureVirtualNetwork | NetworkProviderDigitaloceanVpc | NetworkProviderGoogleVpc
"""The provider, account and location of a private network. Supply an existing network ID to adopt it."""

type _NetworkProviderAwsVpcFields = NetworkProviderAwsVpcFields
NetworkProviderAwsVpc = TypedDict("NetworkProviderAwsVpc", {"aws.vpc": _NetworkProviderAwsVpcFields})

class NetworkProviderAwsVpcFields(TypedDict):
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    region: str

type _NetworkProviderAzureVirtualNetworkFields = NetworkProviderAzureVirtualNetworkFields
NetworkProviderAzureVirtualNetwork = TypedDict("NetworkProviderAzureVirtualNetwork", {"azure.virtualNetwork": _NetworkProviderAzureVirtualNetworkFields})

class NetworkProviderAzureVirtualNetworkFields(TypedDict):
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    region: str
    resourceGroup: str
    subscription: str

type _NetworkProviderDigitaloceanVpcFields = NetworkProviderDigitaloceanVpcFields
NetworkProviderDigitaloceanVpc = TypedDict("NetworkProviderDigitaloceanVpc", {"digitalocean.vpc": _NetworkProviderDigitaloceanVpcFields})

class NetworkProviderDigitaloceanVpcFields(TypedDict):
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    region: str

type _NetworkProviderGoogleVpcFields = NetworkProviderGoogleVpcFields
NetworkProviderGoogleVpc = TypedDict("NetworkProviderGoogleVpc", {"google.vpc": _NetworkProviderGoogleVpcFields})

class NetworkProviderGoogleVpcFields(TypedDict):
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    project: str

class Objects(TypedDict):
    """A bucket an app requests by its name, or by how its objects are served and kept, each option set with the engine's admin key and held by every form of object storage."""

    expire: NotRequired[Days | None]
    """Time in whole days after which an object expires: never unless stated."""
    lock: NotRequired[bool]
    """Whether no app key deletes, hides, or replaces what a key shows, from its first write until `expire` removes it: `false` unless stated."""
    name: NotRequired[str]
    """Name of the bucket, under which the backend owns it."""
    public: NotRequired[bool]
    """Whether anyone reads each object without signing, a listing and every write staying signed: `false` unless stated."""

type Once = bool | Seed

type OtlpProtocol = Literal["grpc", "http/protobuf", "http/json"]

class Override(TypedDict):
    """Values of one app's plain settings in an environment."""

    app: AppId
    """The app whose settings it overrides."""
    values: Mapping[str, str]
    """Text of each plain setting it overrides, by the setting's key."""

class Package(TypedDict):
    """A package or project folder of a Node or Python workspace, and how its build departs from its base's own."""

    build: NotRequired[Sequence[str] | None]
    """Argument list run after the install at the workspace root, in place of the base's own build."""
    cache: NotRequired[Sequence[str]]
    """Folders kept between builds, each from the repository's root."""
    env: NotRequired[Mapping[str, str | Setting]]
    """Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key."""
    folder: str
    """Folder, from the repository's root."""

type Part = Literal["postgres", "bucket", "cache", "kv", "stream", "identity"]
"""Part a request names by its builder's word, passed uncalled.

An instance runs one, and a place row places the instance its requests derive. A queue is none, since its share sits on PostgreSQL.
"""

class Place(TypedDict):
    """Where a thing of an environment runs, and how many copies run."""

    on: NotRequired[MachineId | Sequence[MachineId] | Form | None]
    """Where it runs, a hard constraint: a machine of its environment, a list of them, or a hosted form of the thing's category, every machine of its environment unless stated."""
    replicas: NotRequired[int | None]
    """How many copies run in all, a stateful instance's primary and its standbys: one on each machine `on` counts unless stated."""
    thing: ProcessReference | ContainerId | DaemonId | InstanceId | Part
    """What it places: a process of an app, a container, a daemon, an instance, or a part's builder passed uncalled for its derived instance."""

class Postgres(TypedDict):
    """A request of a PostgreSQL database."""

    extensions: NotRequired[Sequence[Extension]]
    """Extensions the database creates, each named once."""
    limits: NotRequired[PostgresLimits]
    """Share of its server the database may hold."""
    settings: NotRequired[Mapping[str, PostgresSetting]]
    """Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration."""
    structure: NotRequired[str | Structure | None]
    """Wanted structure of the database, written as its folder alone or with the hazards a change may carry."""

class PostgresLimits(TypedDict):
    """Share of a PostgreSQL server one database may hold."""

    reservedConnections: NotRequired[int]
    """Connections to the server kept for direct sessions beyond one for each replica of its app, one unless stated."""
    tempFilePercent: NotRequired[int | None]
    """Percent of the disk's free space its queries may fill with temporary files, divided among its sessions. Unless stated, the sessions of every database share half of the free space."""

type PostgresSetting = str | int | bool
"""A PostgreSQL setting. Use text for units, lists, decimal values and other PostgreSQL syntax."""

class PreviewPolicy(TypedDict):
    environment: EnvironmentId
    """Named environment to use as the preview template."""
    lifetime: Duration
    """Maximum lifetime from pull request creation."""

class Process(TypedDict):
    """A process of an app, as its writer departs from a run of its base's entry with no port, which restarts whenever it exits."""

    cpus: NotRequired[int | None]
    """Processors one copy needs, and may use: no limit unless stated."""
    entry: NotRequired[Sequence[str] | None]
    """Arguments it runs, the first a program or a file of app code inside the built app: its base's entry unless stated."""
    gpus: NotRequired[int | None]
    """GPUs one copy needs: none unless stated."""
    keep: NotRequired[Steady]
    """When a copy counts as ready, and how it stops: ready once started unless stated."""
    memory: NotRequired[Size | None]
    """Memory one copy needs, and may hold: no limit unless stated."""
    once: NotRequired[Once]
    """Run continuously, once per release, or once for the database named by an app-local PostgreSQL request."""
    port: NotRequired[int | None]
    """Port it listens on, which a route reaches: none unless stated, so no route reaches it."""

class ProcessReference(TypedDict):
    """A process of an app, by the app's identity and the process's name, which the `app` builder attaches to each row it returns."""

    app: AppId
    """The app that declares it."""
    process: str
    """Its name under that app's `processes`."""

type _QueueDatabase = str | RequestPostgres
type _QueueFrom = str | RequestPostgres
type _QueueRetention = Duration
Queue = TypedDict("Queue", {"database": NotRequired[_QueueDatabase], "from": NotRequired[_QueueFrom], "name": NotRequired[ReadOnly[str]], "retention": NotRequired[_QueueRetention]})
"""A queue an app requests by its name, its retention, its database, or more, each stated with a value: the backend's where it states a name, and its app's alone otherwise."""

class QueueName(Queue):
    name: ReadOnly[str]

type Ready = Literal["notify"] | ReadyHttpWithin | ReadyTcpWithin | ReadyExecWithin
"""When a started thing counts as ready: on the word of systemd's notify protocol, or once a probe answers."""

class ReadyHttpWithin(TypedDict):
    """Ready once an HTTP request answers."""

    http: Http
    """Where the request goes."""
    within: NotRequired[Duration]
    """How long a start may take to pass its probe: 60 seconds unless stated."""

class ReadyTcpWithin(TypedDict):
    """Ready once a port accepts a connection."""

    tcp: int
    """Port that accepts."""
    within: NotRequired[Duration]
    """How long a start may take to pass its probe: 60 seconds unless stated."""

class ReadyExecWithin(TypedDict):
    """Ready once a command exits with success."""

    exec: Sequence[str]
    """Command that succeeds."""
    within: NotRequired[Duration]
    """How long a start may take to pass its probe: 60 seconds unless stated."""

class Receive(TypedDict):
    """A named queue an app receives, as the backend's queue value prints it, and the PostgreSQL request of its own its work commits in."""

    database: NotRequired[str | RequestPostgres | None]
    """The PostgreSQL request of this app its work commits in, where it holds several, which a builder takes as that request's value and prints as its key."""
    queue: ReceiveQueue
    """The queue, as `needs` prints its value."""

class ReceiveQueue(TypedDict):
    """The queue, as `needs` prints its value."""

    queue: ReadOnly[QueueName]

type Redirect = str
"""A redirect of a native client: an absolute URI of its own scheme or of `https`, or of `http` to `localhost` or a loopback address."""

type Renew = Literal["activity"]
"""What renews an expiring container's time."""

class Repository(TypedDict):
    name: str
    owner: str

type Request = RequestPostgres | RequestBucket | Literal["cache", "kv", "queue"] | RequestStream | RequestQueue | RequestReceive | RequestIdentity | ProcessReference
"""A service share or process reference. An unnamed share is private to its app. A named bucket or queue belongs to the backend."""

class RequestPostgres(TypedDict):
    """A PostgreSQL database."""

    postgres: Postgres

class RequestBucket(TypedDict):
    """A bucket of object storage, with how its objects are served and kept, which the backend owns where it states a name and every app that passes it shares, and its app alone holds otherwise."""

    bucket: Objects

class RequestStream(TypedDict):
    """A stream, with how long it keeps an entry no group read."""

    stream: Stream

class RequestQueue(TypedDict):
    """A queue, which the backend owns where it states a name and every app that passes it sends to, and its app alone holds and receives otherwise."""

    queue: ReadOnly[Queue]

class RequestReceive(TypedDict):
    """A queue the backend owns, which this app alone receives and works, every other app naming it sending to it."""

    receive: Receive

class RequestIdentity(TypedDict):
    """The environment's directory, in the protocol roles this app holds: a resource server whose tokens it checks, and a sign-in client where it states one."""

    identity: Identity

class ReservedAddress(TypedDict):
    attachment: NotRequired[AddressAttachment | None]
    credential: NotRequired[str | None]
    name: str
    resourceGroup: NotRequired[str | None]
    """Azure resource group for the public address. Omit elsewhere."""
    scope: MachineId
    """Machine capacity identifying the provider and location of this address."""
    source: AddressSource

type Restart = Literal["never", "on-failure", "always"]
"""Whether a kept thing starts again after it exits."""

class RetireMachine(TypedDict):
    capacity: Capacity
    """The account and location of the recorded machine."""
    machine: MachineId
    providerId: str
    """The native resource identity to retire. It must be recorded under this environment's ownership."""
    storage: NotRequired[StorageDisposition]

class Route(TypedDict):
    """A host name and path under its environment's zone, or a zone of its own, that reach a process, a container, or the directory."""

    edge: NotRequired[cloudflare.Edge | None]
    path: NotRequired[str | None]
    """Path from `/` it answers under, every path below it included: `/` unless stated."""
    subdomain: NotRequired[str | None]
    """Labels under the zone it answers: the zone's apex unless stated, and the directory's `auth`."""
    target: ProcessReference | ContainerId | Literal["identity"]
    """What it reaches, at that thing's `port`."""
    timeout: NotRequired[Duration | None]
    """How long the reverse proxy waits for an answer: its member's own unless stated."""
    visibility: NotRequired[Visibility]
    zone: NotRequired[Zone | None]
    """Zone it answers under, where it is another than its environment's."""

class Route53Zone(TypedDict):
    credential: NotRequired[str | None]
    hostedZone: str
    """The Route 53 hosted zone ID, which distinguishes zones with the same domain."""
    id: ZoneId
    """The identity of the zone, including its domain."""
    region: NotRequired[str | None]
    """The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint."""

class S3Compatible(TypedDict):
    bucket: str
    credential: NotRequired[str | None]
    """Prefix for this bucket's S3 credentials."""
    endpoint: Endpoint
    region: str

type Scheduling = Literal["machine", "cluster"]
"""How an environment places what runs on its machines."""

type SchemaRisk = Literal["drop-schema", "drop-table", "drop-column", "drop-sequence", "drop-type", "alter-column-type", "restart-sequence"]

type Scope = Literal["user", "system"]
"""Whose supervisor runs a daemon."""

class Scrape(TypedDict):
    """An application or service endpoint that publishes Prometheus metrics in this environment."""

    endpoint: Endpoint
    """Exact HTTP or HTTPS metrics endpoint, including its path."""
    maximum: NotRequired[Size | None]
    """Maximum response size to ingest from this endpoint."""
    service: str
    """Name identifying the service in the captured metrics."""
    timeout: NotRequired[Duration | None]
    """Time allowed for one scrape before recording the endpoint as unavailable."""

class Seed(TypedDict):
    seed: SeedTarget

class SeedTarget(TypedDict):
    database: str | RequestPostgres

type Server = ServerExisting | ServerDigitaloceanDroplet | ServerAwsInstance | ServerGoogleInstance | ServerAzureVm | ServerHostingerOrder | ServerIncusInstance
"""A server that supplies a machine's declared provider capacity."""

class ServerExisting(TypedDict):
    existing: ServerExistingFields

class ServerExistingFields(TypedDict):
    id: str
    """The Droplet ID, EC2 instance ID, Compute Engine instance name, Azure VM resource ID or Hostinger VPS ID."""
    policy: NotRequired[ExistingPolicy]
    port: NotRequired[int]
    private: NotRequired[bool]
    """Use a private address reachable from the engine."""
    user: NotRequired[UserName]

type _ServerDigitaloceanDropletFields = ServerDigitaloceanDropletFields
ServerDigitaloceanDroplet = TypedDict("ServerDigitaloceanDroplet", {"digitalocean.droplet": _ServerDigitaloceanDropletFields})

class ServerDigitaloceanDropletFields(TypedDict):
    image: str
    """An image slug or numeric ID in the declared region."""
    ipv6: NotRequired[bool]
    subnet: NotRequired[str | None]
    """An existing subnet UUID. Omit when a declared subnet assigns this machine."""
    vpc: NotRequired[str | None]
    """VPC UUID. Omit to use the regional default VPC."""

type _ServerAwsInstanceAwsInstance = AwsLaunch
ServerAwsInstance = TypedDict("ServerAwsInstance", {"aws.instance": _ServerAwsInstanceAwsInstance})

type _ServerGoogleInstanceGoogleInstance = GoogleLaunch
ServerGoogleInstance = TypedDict("ServerGoogleInstance", {"google.instance": _ServerGoogleInstanceGoogleInstance})

type _ServerAzureVmAzureVm = AzureLaunch
ServerAzureVm = TypedDict("ServerAzureVm", {"azure.vm": _ServerAzureVmAzureVm})

type _ServerHostingerOrderHostingerOrder = HostingerLaunch
ServerHostingerOrder = TypedDict("ServerHostingerOrder", {"hostinger.order": _ServerHostingerOrderHostingerOrder})

type _ServerIncusInstanceIncusInstance = IncusLaunch
ServerIncusInstance = TypedDict("ServerIncusInstance", {"incus.instance": _ServerIncusInstanceIncusInstance})

type Setting = SettingSetting | Literal["secret"]
"""A setting an app reads: a plain value with its default, or a secret the secret store holds."""

class SettingSetting(TypedDict):
    """A plain value, with its default."""

    setting: str

type Signal = Literal["HUP", "INT", "QUIT", "KILL", "USR1", "USR2", "TERM", "WINCH"]
"""A signal that asks a program to stop, by its name without `SIG`."""

type Size = str
"""A size above zero, as bytesize reads text: a count of bytes, or a number and a unit, SI (`'50 MB'`) or IEC (`'8GiB'`)."""

type SnapshotSource = SnapshotSourceCopyDisk | SnapshotSourceAdoptSnapshot

class SnapshotSourceCopyDisk(TypedDict):
    copyDisk: SnapshotSourceCopyDiskFields

class SnapshotSourceCopyDiskFields(TypedDict):
    disk: str

class SnapshotSourceAdoptSnapshot(TypedDict):
    adoptSnapshot: SnapshotSourceAdoptSnapshotFields

class SnapshotSourceAdoptSnapshotFields(TypedDict):
    credential: NotRequired[str | None]
    id: str
    scope: MachineId

type Source = SourceFiles | SourceImage | Base
"""What an app's image is built from: a project folder on a named base, a folder of files, or an image by digest."""

class SourceFiles(TypedDict):
    """A folder served as it is."""

    files: Files

class SourceImage(TypedDict):
    """An image built by a consumer's own means."""

    image: Image

class Ssh(TypedDict):
    """A machine a project owns, reached over SSH by a user who holds passwordless sudo there, its key held in the secret store by machine name."""

    host: str
    """Its IP address or host name."""
    port: NotRequired[int]
    """TCP port of its SSH server: 22 unless stated."""
    user: NotRequired[UserName]
    """User it is reached as: `root` unless stated."""

class SshAlgorithms(TypedDict):
    """SSH algorithms by kind. Those of an empty list are the engine's own choice."""

    cipher: NotRequired[Sequence[str]]
    compression: NotRequired[Sequence[str]]
    hostKey: NotRequired[Sequence[str]]
    keyExchange: NotRequired[Sequence[str]]
    mac: NotRequired[Sequence[str]]

type SshIdentity = SshIdentitySshAgent | SshIdentitySshCertificate
"""What signs an SSH login in place of the secret store's private key alone."""

class SshIdentitySshAgent(TypedDict):
    """An identity an SSH agent holds. No private key is asked for."""

    sshAgent: SshIdentitySshAgentFields

class SshIdentitySshAgentFields(TypedDict):
    key: NotRequired[str | None]
    """Public key of the identity in OpenSSH form, required where the agent holds more than one. A certificate the agent holds for it is preferred."""
    socket: NotRequired[str | None]
    """Socket of the agent: `SSH_AUTH_SOCK` unless stated."""

class SshIdentitySshCertificate(TypedDict):
    """An OpenSSH certificate of the secret store's private key."""

    sshCertificate: SshIdentitySshCertificateFields

class SshIdentitySshCertificateFields(TypedDict):
    certificate: str
    """The certificate, as its `-cert.pub` file holds it."""

type Start = Literal["boot", "login", "manual"]
"""When a kept thing starts."""

class StaticRoute(TypedDict):
    to: IpNet
    via: MachineId
    """The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet."""

class Steady(TypedDict):
    """How an app process is kept, as its writer departs from no probe and a stop's own defaults.

    It states when a copy counts as ready and how it stops, since a process restarts whenever it exits under every scheduling.
    """

    ready: NotRequired[Ready | None]
    """When a started copy counts as ready, where none makes it ready once started."""
    stop: NotRequired[Stop]
    """How it is stopped."""

class Stop(TypedDict):
    """How a kept thing is stopped."""

    signal: NotRequired[Signal | None]
    """Signal sent first, where its supervisor sends `TERM` or the image's own if none is stated."""
    within: NotRequired[Duration]
    """How long it may take to exit before it is killed: 10 seconds unless stated."""

type StorageDisposition = Literal["retain", "delete"]

type _StreamFrom = str | RequestPostgres
type _StreamRetention = Duration
Stream = TypedDict("Stream", {"from": NotRequired[_StreamFrom], "partition": NotRequired[int], "retention": NotRequired[_StreamRetention], "size": NotRequired[Size]})
"""A stream with separate retained history and an optional transactional publishing database."""

class Structure(TypedDict):
    """Wanted structure of a database: a folder of SQL in its app's folder, and the hazards a change of it may carry."""

    allow: NotRequired[Sequence[SchemaRisk]]
    """Kinds of potentially destructive changes permitted when reconciling this database."""
    folder: str
    """Folder of SQL."""

class Subnet(TypedDict):
    cidr: IpNet
    existing: NotRequired[str | None]
    """Native identity of an existing subnet to adopt."""
    location: NotRequired[str | None]
    """Provider availability zone or region for this subnet."""
    machines: NotRequired[Sequence[MachineId]]
    nat: NotRequired[Nat | None]
    """Managed IPv4 outbound translation for this subnet, with an optional fixed address."""
    routes: NotRequired[Sequence[StaticRoute]]

class Telemetry(TypedDict):
    endpoint: Endpoint
    """Collector base URL. HTTP exporters append the path for each signal."""
    logs: NotRequired[Exporter | None]
    metrics: NotRequired[Exporter | None]
    protocol: NotRequired[OtlpProtocol | None]
    """Export transport. Defaults to OTLP over HTTP with binary protobuf."""
    request: NotRequired[Size | None]
    """Largest batch the engine sends in one request: 64 MiB unless stated."""
    response: NotRequired[Size | None]
    """Largest reply the engine reads: 4 MiB unless stated."""
    traces: NotRequired[Exporter | None]

class Tunnel(TypedDict):
    cache: NotRequired[bool]
    """Enable Cloudflare caching where the origin's response permits it."""
    credential: NotRequired[str | None]
    """Credential prefix for the account managing this tunnel."""

type UserName = str
"""Name of a user of a host: one a daemon runs as, or one a machine is reached as."""

class VirtualNetwork(TypedDict):
    blocks: Sequence[IpNet]
    """Disjoint IPv4 or IPv6 CIDR blocks in this routing domain."""
    name: str
    operators: NotRequired[Sequence[IpNet]]
    """Ranges that reach SSH on machines of a network this environment creates: the address of the computer applying unless stated."""
    peers: NotRequired[Sequence[str]]
    """Other networks in this environment with an explicit peering relationship. One declaration owns each pair."""
    provider: NotRequired[NetworkProvider | None]
    subnets: NotRequired[Sequence[Subnet]]

type Visibility = Literal["public", "private"]

type Weekday = Literal["mon", "tue", "wed", "thu", "fri", "sat", "sun"]
"""A day of the week, by its first three letters."""

class Window(TypedDict):
    """Whole hours in UTC, on each of its weekdays, inside which a step that pauses an instance's writes runs."""

    end: int
    """Whole UTC hour it closes at, excluded, from 0 to 23 and other than `start`, below `start` where it closes past midnight."""
    start: int
    """Whole UTC hour it opens at, from 0 to 23."""
    weekdays: Sequence[Weekday]
    """Weekdays it opens on, at least one."""

type WorkingDirectory = str
"""A folder a daemon runs in: a path from `/` with no `..` name, no NUL character, and no whitespace at its end."""

type Zone = ZoneCloudflareZone | ZoneDigitaloceanZone | ZoneAwsRoute53 | ZoneGoogleDns | ZoneAzureDns | ZoneExternalZone
"""An existing DNS zone named by its domain and the provider locator that owns it."""

type _ZoneCloudflareZoneCloudflareZone = CloudflareZone
ZoneCloudflareZone = TypedDict("ZoneCloudflareZone", {"cloudflare.zone": _ZoneCloudflareZoneCloudflareZone})
"""A Cloudflare zone, resolved by exact domain and optional account."""

type _ZoneDigitaloceanZoneDigitaloceanZone = DigitaloceanZone
ZoneDigitaloceanZone = TypedDict("ZoneDigitaloceanZone", {"digitalocean.zone": _ZoneDigitaloceanZoneDigitaloceanZone})
"""A DNS domain in the DigitalOcean account authorized by the credential."""

type _ZoneAwsRoute53AwsRoute53 = Route53Zone
ZoneAwsRoute53 = TypedDict("ZoneAwsRoute53", {"aws.route53": _ZoneAwsRoute53AwsRoute53})
"""A Route 53 hosted zone, read by hosted zone ID with the AWS credential."""

type _ZoneGoogleDnsGoogleDns = GoogleDnsZone
ZoneGoogleDns = TypedDict("ZoneGoogleDns", {"google.dns": _ZoneGoogleDnsGoogleDns})
"""A Cloud DNS managed zone in its Google Cloud project."""

type _ZoneAzureDnsAzureDns = AzureDnsZone
ZoneAzureDns = TypedDict("ZoneAzureDns", {"azure.dns": _ZoneAzureDnsAzureDns})
"""A public Azure DNS zone in its subscription and resource group."""

class ZoneExternalZone(TypedDict):
    """An externally managed domain, observed through DNS without a provider credential."""

    externalZone: ZoneExternalZoneFields

class ZoneExternalZoneFields(TypedDict):
    id: ZoneId
    """The identity of the zone, including its domain."""

def acme(email: str, /, *, directory: Endpoint | None | EllipsisType = ...) -> Acme:
    return zirbana._values.written({"email": email, **({"directory": directory} if not (isinstance(directory, EllipsisType)) else {})})

def allocate_address(family: AddressFamily, /) -> AddressSourceAllocateAddress:
    return zirbana._values.written({"allocateAddress": {"family": family}})

def adopt_address(id: str, /) -> AddressSourceAdoptAddress:
    return zirbana._values.written({"adoptAddress": {"id": id}})

class AppProcesses(App):
    processes: ReadOnly[Mapping[str, zirbana._values.Row[ProcessReference]]]

@overload
def app(name: str, source: Source, /, *, needs: Mapping[str, Request | zirbana._values.Row[ProcessReference]] | None = None, processes: Mapping[str, Process], settings: Mapping[str, Setting] | None = None) -> AppProcesses:
    ...
@overload
def app(name: str, source: Source, /, *, needs: Mapping[str, Request | zirbana._values.Row[ProcessReference]] | None = None, processes: Mapping[str, Process] | None = None, settings: Mapping[str, Setting] | None = None) -> App:
    ...
def app(name: str, source: Source, /, *, needs: Mapping[str, Request | zirbana._values.Row[ProcessReference]] | None = None, processes: Mapping[str, Process] | None = None, settings: Mapping[str, Setting] | None = None) -> App:
    """An app of a backend: its identity and source, the parts it needs, the settings it reads, and the processes it runs.

    Args:
        name: Identity of this app: `app:` and the name its writer chose.
        source: What the engine builds this app's image from.
        needs: Each share of a part this app requests, under the key its code reads it by.
        processes: Each process this app runs, by its name, each of which its builder returns with a reference that a place row and a route print.
        settings: Each setting this app reads, under its key.
    """
    return zirbana._values.written({"id": AppId(zirbana._values.named("app", name, "app", "name")), "source": zirbana._values.keyed(source, settings, [["files", "from", "node", "env", None], ["files", "from", "python", "env", None], ["files", "from", "dotnet", "env", None], ["files", "from", "rust", "env", None], ["node", "env", None], ["python", "env", None], ["dotnet", "env", None], ["rust", "env", None]]), **({"needs": zirbana._values.keyed(zirbana._values.project(needs), needs, [[None, "stream", "from"], [None, "queue", "database"], [None, "queue", "from"], [None, "receive", "database"], [None, "receive", "queue", "queue", "database"], [None, "receive", "queue", "queue", "from"]])} if not (needs is None) else {}), **({"processes": cast(Mapping[str, zirbana._values.Row[ProcessReference]], zirbana._values.attach(zirbana._values.keyed(processes, needs, [[None, "once", "seed", "database"]]), lambda key: {"app": AppId(zirbana._values.named("app", name, "app", "name")), "process": key}, "app", "processes"))} if not (processes is None) else {}), **({"settings": settings} if not (settings is None) else {})})

def disk(name: str, scope: Machine, source: DiskSource, /, *, attachment: DiskAttachment | None | EllipsisType = ..., credential: str | None | EllipsisType = ..., placement: DiskPlacement | None | EllipsisType = ...) -> AssetDisk:
    return zirbana._values.written({"disk": {"name": name, "scope": cast(MachineId, zirbana._values.refer(scope, zirbana._values.Accepted(kinds=("machine",)), "disk", "scope")), "source": source, **({"attachment": attachment} if not (isinstance(attachment, EllipsisType)) else {}), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"placement": placement} if not (isinstance(placement, EllipsisType)) else {})}})

def disk_snapshot(name: str, source: SnapshotSource, /) -> AssetDiskSnapshot:
    return zirbana._values.written({"diskSnapshot": {"name": name, "source": source}})

def reserved_address(name: str, scope: Machine, source: AddressSource, /, *, attachment: AddressAttachment | None | EllipsisType = ..., credential: str | None | EllipsisType = ..., resource_group: str | None | EllipsisType = ...) -> AssetReservedAddress:
    return zirbana._values.written({"reservedAddress": {"name": name, "scope": cast(MachineId, zirbana._values.refer(scope, zirbana._values.Accepted(kinds=("machine",)), "reserved_address", "scope")), "source": source, **({"attachment": attachment} if not (isinstance(attachment, EllipsisType)) else {}), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"resourceGroup": resource_group} if not (isinstance(resource_group, EllipsisType)) else {})}})

def machine_image(name: str, machine: Machine, /) -> AssetMachineImage:
    return zirbana._values.written({"machineImage": {"name": name, "machine": cast(MachineId, zirbana._values.refer(machine, zirbana._values.Accepted(kinds=("machine",)), "machine_image", "machine"))}})

def node(folder: str, /, *, build: Sequence[str] | None | EllipsisType = ..., cache: Sequence[str] | None = None, env: Mapping[str, Setting] | None = None) -> BaseNode:
    """A package folder of a pnpm workspace.

    Args:
        folder: Folder, from the repository's root.
        build: Argument list run after the install at the workspace root, in place of the base's own build.
        cache: Folders kept between builds, each from the repository's root.
        env: Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key.
    """
    return zirbana._values.written({"node": {"folder": folder, **({"build": build} if not (isinstance(build, EllipsisType)) else {}), **({"cache": cache} if not (cache is None) else {}), **({"env": env} if not (env is None) else {})}})

def python(folder: str, /, *, build: Sequence[str] | None | EllipsisType = ..., cache: Sequence[str] | None = None, env: Mapping[str, Setting] | None = None) -> BasePython:
    """A project folder of a uv workspace.

    Args:
        folder: Folder, from the repository's root.
        build: Argument list run after the install at the workspace root, in place of the base's own build.
        cache: Folders kept between builds, each from the repository's root.
        env: Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key.
    """
    return zirbana._values.written({"python": {"folder": folder, **({"build": build} if not (isinstance(build, EllipsisType)) else {}), **({"cache": cache} if not (cache is None) else {}), **({"env": env} if not (env is None) else {})}})

def dotnet(project: str, /, *, build: Sequence[str] | None | EllipsisType = ..., cache: Sequence[str] | None = None, env: Mapping[str, Setting] | None = None) -> BaseDotnet:
    """A .NET project file.

    Args:
        project: Project file, from the repository's root.
        build: Argument list run after the restore, in place of `dotnet publish`.
        cache: Folders kept between builds, each from the repository's root.
        env: Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key.
    """
    return zirbana._values.written({"dotnet": {"project": project, **({"build": build} if not (isinstance(build, EllipsisType)) else {}), **({"cache": cache} if not (cache is None) else {}), **({"env": env} if not (env is None) else {})}})

def rust(folder: str, /, *, bin: str | None | EllipsisType = ..., build: Sequence[str] | None | EllipsisType = ..., cache: Sequence[str] | None = None, env: Mapping[str, Setting] | None = None) -> BaseRust:
    """A crate folder of a Cargo workspace.

    Args:
        folder: Crate folder, from the repository's root.
        bin: Binary the image runs.
        build: Argument list run after the fetch, in place of building the binary.
        cache: Folders kept between builds, each from the repository's root.
        env: Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key.
    """
    return zirbana._values.written({"rust": {"folder": folder, **({"bin": bin} if not (isinstance(bin, EllipsisType)) else {}), **({"build": build} if not (isinstance(build, EllipsisType)) else {}), **({"cache": cache} if not (cache is None) else {}), **({"env": env} if not (env is None) else {})}})

def file(file: str, /) -> BinaryFile:
    """A file the engine uploads, by its path."""
    return zirbana._values.written({"file": file})

def s3_compatible(bucket: str, /, *, credential: str | None | EllipsisType = ..., endpoint: Endpoint, region: str) -> BucketS3Compatible:
    """An existing S3-compatible bucket whose store honors PutObject If-Match and If-None-Match.

    Args:
        credential: Prefix for this bucket's S3 credentials.
    """
    return zirbana._values.written({"s3.compatible": {"bucket": bucket, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "endpoint": endpoint, "region": region}})

def ssh(*, host: str, port: int | None = None, user: UserName | None = None) -> CapacitySsh:
    """A machine a project owns, reached over SSH.

    Args:
        host: Its IP address or host name.
        port: TCP port of its SSH server: 22 unless stated.
        user: User it is reached as: `root` unless stated.
    """
    return zirbana._values.written({"ssh": {"host": host, **({"port": port} if not (port is None) else {}), **({"user": user} if not (user is None) else {})}})

def container(name: str, /, *, command: Sequence[str] | None | EllipsisType = ..., env: Mapping[str, str] | None = None, image: str, keep: Keep | None = None, lifetime: Lifetime | None = None, logs: Logs | None = None, port: int | None | EllipsisType = ...) -> Container:
    """A Docker container for any purpose, with a lifetime.

    Args:
        name: Identity of this container: `container:` and the name its writer chose.
        command: Arguments that replace its image's command, run through its image's entrypoint.
        env: Each variable its image reads, with its value.
        image: Image it runs.
        keep: How it is kept running.
        lifetime: When it stops existing: stable unless stated.
        logs: Its output, which Docker's `json-file` driver writes and rotates.
        port: Port it listens on, which a route to it and a `ready` probe naming no port reach.
    """
    return zirbana._values.written({"id": ContainerId(zirbana._values.named("container", name, "container", "name")), **({"command": command} if not (isinstance(command, EllipsisType)) else {}), **({"env": env} if not (env is None) else {}), "image": image, **({"keep": keep} if not (keep is None) else {}), **({"lifetime": lifetime} if not (lifetime is None) else {}), **({"logs": logs} if not (logs is None) else {}), **({"port": port} if not (isinstance(port, EllipsisType)) else {})})

def daemon(name: str, /, *, after: Sequence[Daemon] | None = None, binary: Binary | None = None, command: Sequence[str], cwd: WorkingDirectory | None | EllipsisType = ..., env: Mapping[str, str] | None = None, keep: Keep | None = None, limits: Limits | None = None, logs: Logs | None = None, scope: Scope | None | EllipsisType = ..., user: UserName | None | EllipsisType = ...) -> Daemon:
    """A program the supervisor of its host runs directly: launchd on a Mac, systemd on Linux.

    Args:
        name: Identity of this daemon: `daemon:` and the name its writer chose.
        after: Daemons it starts after.
        binary: Where its program comes from: present on its host unless stated.
        command: Program and its arguments.
        cwd: Folder it runs in: its scope's engine folder unless stated.
        env: Each variable it reads, with its value: `PATH` alone unless stated, which a stated `PATH` replaces.
        keep: How it is kept running.
        limits: Resources it may hold.
        logs: File limits for launchd on macOS. Omit on Linux, where the journal controls retention.
        scope: Whose supervisor runs it, where its environment decides otherwise: its user's in `local`, and the system's on a machine.
        user: User it runs as, under system scope: root unless stated.
    """
    return zirbana._values.written({"id": DaemonId(zirbana._values.named("daemon", name, "daemon", "name")), **({"after": cast(Sequence[DaemonId], zirbana._values.refer(after, zirbana._values.Accepted(each=zirbana._values.Accepted(kinds=("daemon",))), "daemon", "after"))} if not (after is None) else {}), **({"binary": binary} if not (binary is None) else {}), "command": command, **({"cwd": cwd} if not (isinstance(cwd, EllipsisType)) else {}), **({"env": env} if not (env is None) else {}), **({"keep": keep} if not (keep is None) else {}), **({"limits": limits} if not (limits is None) else {}), **({"logs": logs} if not (logs is None) else {}), **({"scope": scope} if not (isinstance(scope, EllipsisType)) else {}), **({"user": user} if not (isinstance(user, EllipsisType)) else {})})

def new_disk(size: Size, /) -> DiskSourceNewDisk:
    return zirbana._values.written({"newDisk": {"size": size}})

def adopt_disk(id: str, /, *, size: Size | None | EllipsisType = ...) -> DiskSourceAdoptDisk:
    return zirbana._values.written({"adoptDisk": {"id": id, **({"size": size} if not (isinstance(size, EllipsisType)) else {})}})

def restore_disk(snapshot: str, size: Size, /) -> DiskSourceRestoreDisk:
    return zirbana._values.written({"restoreDisk": {"snapshot": snapshot, "size": size}})

def backend(backend: str, /, *, apps: Sequence[App] | None = None, delivery: github.Delivery | None | EllipsisType = ..., environments: Sequence[Environment] | None = None, forms: Sequence[Form] | None = None, local: Local | None = None, network: Network | None | EllipsisType = ..., state: Bucket | None | EllipsisType = ..., telemetry: Telemetry | None | EllipsisType = ..., timeout: Duration | None | EllipsisType = ...) -> Document:
    """One backend as its definition printed it, holding what its writer stated and nothing else.

    Args:
        backend: Name of the backend, which marks everything made for it.
        apps: Apps of the backend, each of which every environment runs unless it narrows its apps.
        delivery: How a code host promotes revisions and manages previews for this backend.
        environments: Environments of the backend beside `local`.
        forms: Default hosted services for environments. Each environment may override a category or slot.
        local: This computer, an environment every backend has whether or not it is stated.
        network: Private connectivity shared across machines and CI.
        state: An existing dedicated bucket supporting conditional object writes for remote state. Local state stays on this host.
        telemetry: Default OpenTelemetry export destination for application processes.
        timeout: How long one act of this definition can take, counted from the command's start: when it passes, the run stops waiting on each call and fails naming it.

            Unstated, a run ends at its invoker's deadline alone: the `INT` or `TERM` a person, an agent's client, or CI at its job's limit sends.
    """
    return zirbana._values.written({"backend": backend, **({"apps": apps} if not (apps is None) else {}), **({"delivery": delivery} if not (isinstance(delivery, EllipsisType)) else {}), **({"environments": environments} if not (environments is None) else {}), **({"forms": forms} if not (forms is None) else {}), **({"local": local} if not (local is None) else {}), **({"network": network} if not (isinstance(network, EllipsisType)) else {}), "schema": "0.0.0", **({"state": state} if not (isinstance(state, EllipsisType)) else {}), **({"telemetry": telemetry} if not (isinstance(telemetry, EllipsisType)) else {}), **({"timeout": timeout} if not (isinstance(timeout, EllipsisType)) else {})}, zirbana._values.Declared)

def environment(name: str, /, *, apps: Sequence[App] | None | EllipsisType = ..., backup: Bucket | None | EllipsisType = ..., backup_policy: BackupPolicy | None | EllipsisType = ..., containers: Sequence[Container] | None = None, daemons: Sequence[Daemon] | None = None, forms: Sequence[Form] | None = None, ingress: Ingress | None | EllipsisType = ..., instances: Sequence[Instance] | None = None, label: str | None | EllipsisType = ..., machine_assets: Sequence[Asset] | None = None, machines: Sequence[Machine] | None = None, members: Sequence[Member] | None = None, networks: Sequence[VirtualNetwork] | None = None, place: Sequence[Place] | None = None, postgres: Mapping[str, PostgresSetting] | None = None, prometheus: Sequence[Scrape] | None = None, retire_machines: Sequence[RetireMachine] | None = None, routes: Sequence[Route] | None = None, scheduling: Scheduling | None = None, secret_config: str | None | EllipsisType = ..., settings: Sequence[Override] | None = None, telemetry: Telemetry | None | EllipsisType = ..., window: Window | None | EllipsisType = ..., zone: Zone | None | EllipsisType = ...) -> Environment:
    """An environment of the backend, holding what its writer stated, each field left out at its own default or at the one the resolver derives.

    Args:
        name: Identity of this environment: `environment:` and the name its writer chose, which is never `local`.
        apps: Apps of the backend that run here, at least one: every app unless stated.
        backup: Bucket every stateful part of this environment backs up into, where the plan warns of none.
        backup_policy: Scheduled backup frequency and retained copies.
        containers: Containers of this environment.
        daemons: Programs a host's supervisor runs here.
        forms: Form of each category, and of each slot of the backend, where it differs here from the backend's `forms`.
        ingress: Stable entry point for routes in this environment.
        instances: Instances that need their own values, each replacing the instance its member derives here.
        label: Name prefixing each of its names, so it shares a zone and a list of routes with another environment.
        machine_assets: Disks, snapshots, addresses, and images owned independently of any machine.
        machines: Machines this environment places things on, each stated whole here and in no other environment.
        members: Member serving each category in place of the catalog's default.
        networks: Private address spaces, subnet membership and static routes. Each network has its own routing table.
        place: Where a process, a container, a daemon, or an instance runs, and how many copies, beside the placement the engine derives and records.
        postgres: Server-start settings for PostgreSQL instances on machines in this environment, `idle_in_transaction_session_timeout` one minute unless stated.
        prometheus: Prometheus endpoints to scrape while observing the environment.
        retire_machines: Recorded machines to retire. Omitting a machine from the deployment never retires it.
        routes: Host names and paths that reach a process, a container, or the directory, beside the routes the resolver derives.
        scheduling: Docker Engine on each machine, or one K3s cluster across them: `'machine'` unless stated.
        secret_config: Name of the selected secrets configuration. When omitted the environment's own name is used.
        settings: Values of an app's plain settings here, one row per app.
        telemetry: Override the telemetry collector for this environment.
        window: Hours in UTC when a step that pauses an instance's writes runs: the daily hour its instances took fewest writes, recorded and printed by every plan, unless stated.
        zone: Zone its routes, its directory, and its mail answer under, where a route names no zone of its own.
    """
    return zirbana._values.written({"id": EnvironmentId(zirbana._values.named("environment", name, "environment", "name")), **({"apps": None if apps is None else cast(Sequence[AppId], zirbana._values.refer(apps, zirbana._values.Accepted(each=zirbana._values.Accepted(kinds=("app",))), "environment", "apps"))} if not (isinstance(apps, EllipsisType)) else {}), **({"backup": backup} if not (isinstance(backup, EllipsisType)) else {}), **({"backupPolicy": backup_policy} if not (isinstance(backup_policy, EllipsisType)) else {}), **({"containers": containers} if not (containers is None) else {}), **({"daemons": daemons} if not (daemons is None) else {}), **({"forms": forms} if not (forms is None) else {}), **({"ingress": ingress} if not (isinstance(ingress, EllipsisType)) else {}), **({"instances": instances} if not (instances is None) else {}), **({"label": label} if not (isinstance(label, EllipsisType)) else {}), **({"machineAssets": machine_assets} if not (machine_assets is None) else {}), **({"machines": machines} if not (machines is None) else {}), **({"members": members} if not (members is None) else {}), **({"networks": networks} if not (networks is None) else {}), **({"place": place} if not (place is None) else {}), **({"postgres": postgres} if not (postgres is None) else {}), **({"prometheus": prometheus} if not (prometheus is None) else {}), **({"retireMachines": retire_machines} if not (retire_machines is None) else {}), **({"routes": routes} if not (routes is None) else {}), **({"scheduling": scheduling} if not (scheduling is None) else {}), **({"secretConfig": secret_config} if not (isinstance(secret_config, EllipsisType)) else {}), **({"settings": settings} if not (settings is None) else {}), **({"telemetry": telemetry} if not (isinstance(telemetry, EllipsisType)) else {}), **({"window": window} if not (isinstance(window, EllipsisType)) else {}), **({"zone": zone} if not (isinstance(zone, EllipsisType)) else {})})

def otlp(endpoint: Endpoint, /, *, protocol: OtlpProtocol | None | EllipsisType = ...) -> Exporter:
    return zirbana._values.written({"endpoint": endpoint, **({"protocol": protocol} if not (isinstance(protocol, EllipsisType)) else {})})

def ingress(machine: Machine, /, *, addresses: Sequence[str] | None = None, certificates: Acme | None | EllipsisType = ..., ttl: int | None | EllipsisType = ...) -> Ingress:
    return zirbana._values.written({"machine": cast(MachineId, zirbana._values.refer(machine, zirbana._values.Accepted(kinds=("machine",)), "ingress", "machine")), **({"addresses": addresses} if not (addresses is None) else {}), **({"certificates": certificates} if not (isinstance(certificates, EllipsisType)) else {}), **({"ttl": ttl} if not (isinstance(ttl, EllipsisType)) else {})})

def instance(part: Callable[..., RequestPostgres] | Callable[..., RequestBucket] | Callable[..., Literal["cache"]] | Callable[..., Literal["kv"]] | Callable[..., RequestStream] | Callable[..., RequestIdentity], name: str, /, *, major: int | None | EllipsisType = ..., move: Move | None | EllipsisType = ..., serves: Sequence[InstanceServesItemQueue | App] | None | EllipsisType = ...) -> Instance:
    """An instance a writer names, for a part that needs its own values.

    Args:
        part: Part it runs, by the word of its request's builder.
        name: Identity of this instance: `instance:` and the name its writer chose, its part no part of it.
        major: Major version it holds or raises, the one place a writer names a version, which a hosted form serves where its provider serves it.
        move: Method of the move a change of its machine or form takes, in place of the method the plan derives.
        serves: Apps and named queues whose shares sit on it, taken from the first instance of its member: every app unless stated.
    """
    return zirbana._values.written({"part": cast(Part, zirbana._values.refer(part, zirbana._values.Accepted(builders=((postgres, "postgres"), (bucket, "bucket"), (cache, "cache"), (kv, "kv"), (stream, "stream"), (identity, "identity"))), "instance", "part")), "id": InstanceId(zirbana._values.named("instance", name, "instance", "name")), **({"major": major} if not (isinstance(major, EllipsisType)) else {}), **({"move": move} if not (isinstance(move, EllipsisType)) else {}), **({"serves": None if serves is None else cast(Sequence[InstanceServesItemQueue | AppId], zirbana._values.refer(serves, zirbana._values.Accepted(each=zirbana._values.Accepted(kinds=("app",), tags=("queue",))), "instance", "serves"))} if not (isinstance(serves, EllipsisType)) else {})})

def ephemeral() -> Literal["ephemeral"]:
    """Removed when it stops, or when its session's last connection closes."""
    return zirbana._values.written("ephemeral")

def expiring(time: Duration, /, *, renew: Renew | None | EllipsisType = ...) -> LifetimeExpiring:
    """Removed once a time passes, which a stated condition renews.

    Args:
        time: Time until it is removed.
        renew: What renews that time.
    """
    return zirbana._values.written({"expiring": {"time": time, **({"renew": renew} if not (isinstance(renew, EllipsisType)) else {})}})

def stable() -> Literal["stable"]:
    """Removed by a stated act of a person alone."""
    return zirbana._values.written("stable")

def machine(name: str, capacity: Capacity, /, *, connection: MachineConnection | None = None, server: Server | None | EllipsisType = ...) -> Machine:
    """A machine of an environment, and what it runs on.

    Args:
        name: Identity of this machine: `machine:` and the name its writer chose.
        capacity: What it runs on: a server a provider rents, or a machine a project owns.
        connection: How SSH to it opens, where it departs from the key of the secret store and a direct route.
        server: An existing provider instance to use, or a server to provision. Without it a provider capacity only describes an offering.
    """
    return zirbana._values.written({"id": MachineId(zirbana._values.named("machine", name, "machine", "name")), "capacity": capacity, **({"connection": connection} if not (connection is None) else {}), **({"server": server} if not (isinstance(server, EllipsisType)) else {})})

def redis() -> Literal["redis"]:
    """Use Redis for cache and durable key-value storage."""
    return zirbana._values.written("redis")

def rustfs() -> Literal["rustfs"]:
    """The member `rustfs`, for object storage."""
    return zirbana._values.written("rustfs")

def nat(*, address: str | None | EllipsisType = ..., existing: str | None | EllipsisType = ..., size: int | None | EllipsisType = ..., uplink: Ipv4Net | None | EllipsisType = ...) -> Nat:
    return zirbana._values.written({**({"address": address} if not (isinstance(address, EllipsisType)) else {}), **({"existing": existing} if not (isinstance(existing, EllipsisType)) else {}), **({"size": size} if not (isinstance(size, EllipsisType)) else {}), **({"uplink": uplink} if not (isinstance(uplink, EllipsisType)) else {})})

def override(app: App, values: Mapping[str, str], /) -> Override:
    """Values of one app's plain settings in an environment.

    Args:
        app: The app whose settings it overrides.
        values: Text of each plain setting it overrides, by the setting's key.
    """
    return zirbana._values.written({"app": cast(AppId, zirbana._values.refer(app, zirbana._values.Accepted(kinds=("app",)), "override", "app")), "values": values})

def place(thing: zirbana._values.Row[ProcessReference] | Container | Daemon | Instance | Callable[..., RequestPostgres] | Callable[..., RequestBucket] | Callable[..., Literal["cache"]] | Callable[..., Literal["kv"]] | Callable[..., RequestStream] | Callable[..., RequestIdentity], /, *, on: Machine | Sequence[Machine] | Form | None | EllipsisType = ..., replicas: int | None | EllipsisType = ...) -> Place:
    """Where a thing of an environment runs, and how many copies run.

    Args:
        thing: What it places: a process of an app, a container, a daemon, an instance, or a part's builder passed uncalled for its derived instance.
        on: Where it runs, a hard constraint: a machine of its environment, a list of them, or a hosted form of the thing's category, every machine of its environment unless stated.
        replicas: How many copies run in all, a stateful instance's primary and its standbys: one on each machine `on` counts unless stated.
    """
    return zirbana._values.written({"thing": cast(ProcessReference | ContainerId | DaemonId | InstanceId | Part, zirbana._values.refer(thing, zirbana._values.Accepted(kinds=("container", "daemon", "instance"), rows=True, builders=((postgres, "postgres"), (bucket, "bucket"), (cache, "cache"), (kv, "kv"), (stream, "stream"), (identity, "identity"))), "place", "thing")), **({"on": None if on is None else cast(MachineId | Sequence[MachineId] | Form, zirbana._values.refer(on, zirbana._values.Accepted(kinds=("machine",), words=("cloudflare.r2", "doppler.project"), tags=("aws.rds", "azure.flexibleServer", "google.cloudSql", "digitalocean.postgres", "aws.objectStorage", "digitalocean.spaces"), each=zirbana._values.Accepted(kinds=("machine",))), "place", "on"))} if not (isinstance(on, EllipsisType)) else {}), **({"replicas": replicas} if not (isinstance(replicas, EllipsisType)) else {})})

def postgres(*, extensions: Sequence[Extension] | None = None, limits: PostgresLimits | None = None, settings: Mapping[str, PostgresSetting] | None = None, structure: str | Structure | None | EllipsisType = ...) -> RequestPostgres:
    """A PostgreSQL database.

    Args:
        extensions: Extensions the database creates, each named once.
        limits: Share of its server the database may hold.
        settings: Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration.
        structure: Wanted structure of the database, written as its folder alone or with the hazards a change may carry.
    """
    return zirbana._values.written({"postgres": {**({"extensions": extensions} if not (extensions is None) else {}), **({"limits": limits} if not (limits is None) else {}), **({"settings": settings} if not (settings is None) else {}), **({"structure": structure} if not (isinstance(structure, EllipsisType)) else {})}})

def bucket(name: str | None = None, /, *, expire: Days | None | EllipsisType = ..., lock: bool | None = None, public: bool | None = None) -> RequestBucket:
    """A bucket of object storage, with how its objects are served and kept, which the backend owns where it states a name and every app that passes it shares, and its app alone holds otherwise.

    Args:
        name: Name of the bucket, under which the backend owns it.
        expire: Time in whole days after which an object expires: never unless stated.
        lock: Whether no app key deletes, hides, or replaces what a key shows, from its first write until `expire` removes it: `false` unless stated.
        public: Whether anyone reads each object without signing, a listing and every write staying signed: `false` unless stated.
    """
    return zirbana._values.written({"bucket": {**({"name": name} if not (name is None) else {}), **({"expire": expire} if not (isinstance(expire, EllipsisType)) else {}), **({"lock": lock} if not (lock is None) else {}), **({"public": public} if not (public is None) else {})}})

def cache() -> Literal["cache"]:
    """Key prefix on the server every app's cache shares, its keys evicted at any time, and pub/sub on its channels."""
    return zirbana._values.written("cache")

def kv() -> Literal["kv"]:
    """Key-value data kept until its time passes or a client deletes it, never evicted, sessions and locks among it."""
    return zirbana._values.written("kv")

def stream(*, from_: RequestPostgres | None = None, partition: int | None = None, retention: Duration | None = None, size: Size | None = None) -> RequestStream:
    """A stream, with how long it keeps an entry no group read.

    Args:
        from_: The app's PostgreSQL request that publishes through its outbox. The sole PostgreSQL request is used when omitted.
        partition: Entries of one partition, which retention drops whole: 200,000 unless stated.
        retention: How long an entry no group read is kept: 7 days unless stated.
        size: Bytes the stream keeps, past which its oldest partitions are dropped whole: no limit unless stated.
    """
    return zirbana._values.written({"stream": {**({"from": from_} if not (from_ is None) else {}), **({"partition": partition} if not (partition is None) else {}), **({"retention": retention} if not (retention is None) else {}), **({"size": size} if not (size is None) else {})}})

class RequestQueueName(RequestQueue):
    queue: ReadOnly[QueueName]

@overload
def queue() -> Literal["queue"]:
    """A queue its app alone holds, kept at its default retention."""
@overload
def queue(name: str, /, *, from_: RequestPostgres | None = None, retention: Duration | None = None) -> RequestQueueName:
    ...
@overload
def queue(*, database: RequestPostgres, retention: Duration | None = None) -> RequestQueue:
    ...
@overload
def queue(*, database: RequestPostgres | None = None, retention: Duration) -> RequestQueue:
    ...
@overload
def queue(*, database: RequestPostgres | None = None, retention: Duration | None = None) -> Literal["queue"] | RequestQueue:
    ...
def queue(name: str | None = None, /, *, database: RequestPostgres | None = None, from_: RequestPostgres | None = None, retention: Duration | None = None) -> Literal["queue"] | RequestQueue:
    """A queue, which the backend owns where it states a name and every app that passes it sends to, and its app alone holds and receives otherwise.

    Args:
        name: Name of the queue, under which the backend owns it.
        database: The PostgreSQL request of its app its work commits in, where it holds several, which a builder takes as that request's value and prints as its key: a private queue's alone, since a named queue's receiver states its own.
        from_: The sender app's own PostgreSQL request, as its value or key. Required when the app has more than one PostgreSQL request. A receiver chooses its database independently.
        retention: How long finished and dead work is kept: 7 days unless stated.
    """
    return zirbana._values.written("queue" if name is None and database is None and from_ is None and retention is None else {"queue": {**({"name": name} if not (name is None) else {}), **({"database": database} if not (database is None) else {}), **({"from": from_} if not (from_ is None) else {}), **({"retention": retention} if not (retention is None) else {})}})

def receive(queue: ReceiveQueue, /, *, database: RequestPostgres | None | EllipsisType = ...) -> RequestReceive:
    """A queue the backend owns, which this app alone receives and works, every other app naming it sending to it.

    Args:
        queue: The queue, as `needs` prints its value.
        database: The PostgreSQL request of this app its work commits in, where it holds several, which a builder takes as that request's value and prints as its key.
    """
    return zirbana._values.written({"receive": {"queue": queue, **({"database": database} if not (isinstance(database, EllipsisType)) else {})}})

def identity(*, callback: str | None | EllipsisType = ..., native: Sequence[Redirect] | None = None) -> RequestIdentity:
    """The environment's directory, in the protocol roles this app holds: a resource server whose tokens it checks, and a sign-in client where it states one.

    Args:
        callback: Path of the app's sign-in callback, which makes it a sign-in client, confidential on an app with a process and public with PKCE on a `files` app.
        native: Redirects of a native client, given a client of its own where it lists one: none unless stated.
    """
    return zirbana._values.written({"identity": {**({"callback": callback} if not (isinstance(callback, EllipsisType)) else {}), **({"native": native} if not (native is None) else {})}})

def retire_machine(machine: Machine, capacity: Capacity, provider_id: str, /, *, storage: StorageDisposition | None = None) -> RetireMachine:
    return zirbana._values.written({"machine": cast(MachineId, zirbana._values.refer(machine, zirbana._values.Accepted(kinds=("machine",)), "retire_machine", "machine")), "capacity": capacity, "providerId": provider_id, **({"storage": storage} if not (storage is None) else {})})

def route(target: zirbana._values.Row[ProcessReference] | Container | Callable[..., RequestIdentity], /, *, edge: cloudflare.Edge | None | EllipsisType = ..., path: str | None | EllipsisType = ..., subdomain: str | None | EllipsisType = ..., timeout: Duration | None | EllipsisType = ..., visibility: Visibility | None = None, zone: Zone | None | EllipsisType = ...) -> Route:
    """A host name and path under its environment's zone, or a zone of its own, that reach a process, a container, or the directory.

    Args:
        target: What it reaches, at that thing's `port`.
        path: Path from `/` it answers under, every path below it included: `/` unless stated.
        subdomain: Labels under the zone it answers: the zone's apex unless stated, and the directory's `auth`.
        timeout: How long the reverse proxy waits for an answer: its member's own unless stated.
        zone: Zone it answers under, where it is another than its environment's.
    """
    return zirbana._values.written({"target": cast(ProcessReference | ContainerId | Literal["identity"], zirbana._values.refer(target, zirbana._values.Accepted(kinds=("container",), rows=True, builders=((identity, "identity"),)), "route", "target")), **({"edge": edge} if not (isinstance(edge, EllipsisType)) else {}), **({"path": path} if not (isinstance(path, EllipsisType)) else {}), **({"subdomain": subdomain} if not (isinstance(subdomain, EllipsisType)) else {}), **({"timeout": timeout} if not (isinstance(timeout, EllipsisType)) else {}), **({"visibility": visibility} if not (visibility is None) else {}), **({"zone": zone} if not (isinstance(zone, EllipsisType)) else {})})

def scrape(endpoint: Endpoint, service: str, /, *, maximum: Size | None | EllipsisType = ..., timeout: Duration | None | EllipsisType = ...) -> Scrape:
    """An application or service endpoint that publishes Prometheus metrics in this environment.

    Args:
        endpoint: Exact HTTP or HTTPS metrics endpoint, including its path.
        service: Name identifying the service in the captured metrics.
        maximum: Maximum response size to ingest from this endpoint.
        timeout: Time allowed for one scrape before recording the endpoint as unavailable.
    """
    return zirbana._values.written({"endpoint": endpoint, "service": service, **({"maximum": maximum} if not (isinstance(maximum, EllipsisType)) else {}), **({"timeout": timeout} if not (isinstance(timeout, EllipsisType)) else {})})

def existing(id: str, /, *, policy: ExistingPolicy | None = None, port: int | None = None, private: bool | None = None, user: UserName | None = None) -> ServerExisting:
    return zirbana._values.written({"existing": {"id": id, **({"policy": policy} if not (policy is None) else {}), **({"port": port} if not (port is None) else {}), **({"private": private} if not (private is None) else {}), **({"user": user} if not (user is None) else {})}})

def setting(setting: str, /) -> SettingSetting:
    """A plain value, with its default."""
    return zirbana._values.written({"setting": setting})

def secret() -> Literal["secret"]:
    """A value never written in code."""
    return zirbana._values.written("secret")

def copy_disk(disk: str, /) -> SnapshotSourceCopyDisk:
    return zirbana._values.written({"copyDisk": {"disk": disk}})

def adopt_snapshot(scope: Machine, id: str, /, *, credential: str | None | EllipsisType = ...) -> SnapshotSourceAdoptSnapshot:
    return zirbana._values.written({"adoptSnapshot": {"scope": cast(MachineId, zirbana._values.refer(scope, zirbana._values.Accepted(kinds=("machine",)), "adopt_snapshot", "scope")), "id": id, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {})}})

def files(folder: str, from_: Base | None | EllipsisType = ..., /) -> SourceFiles:
    """A folder served as it is.

    Args:
        folder: Folder served, from the repository's root, or inside the output of `from`.
        from_: Base whose build writes the folder.
    """
    return zirbana._values.written({"files": {"folder": folder, **({"from": from_} if not (isinstance(from_, EllipsisType)) else {})}})

def image(reference: str, /) -> SourceImage:
    """An image built by a consumer's own means.

    Args:
        reference: The image, named by digest.
    """
    return zirbana._values.written({"image": {"reference": reference}})

def ssh_agent(*, key: str | None | EllipsisType = ..., socket: str | None | EllipsisType = ...) -> SshIdentitySshAgent:
    """An identity an SSH agent holds. No private key is asked for.

    Args:
        key: Public key of the identity in OpenSSH form, required where the agent holds more than one. A certificate the agent holds for it is preferred.
        socket: Socket of the agent: `SSH_AUTH_SOCK` unless stated.
    """
    return zirbana._values.written({"sshAgent": {**({"key": key} if not (isinstance(key, EllipsisType)) else {}), **({"socket": socket} if not (isinstance(socket, EllipsisType)) else {})}})

def ssh_certificate(certificate: str, /) -> SshIdentitySshCertificate:
    """An OpenSSH certificate of the secret store's private key.

    Args:
        certificate: The certificate, as its `-cert.pub` file holds it.
    """
    return zirbana._values.written({"sshCertificate": {"certificate": certificate}})

def static_route(to: IpNet, via: Machine, /) -> StaticRoute:
    return zirbana._values.written({"to": to, "via": cast(MachineId, zirbana._values.refer(via, zirbana._values.Accepted(kinds=("machine",)), "static_route", "via"))})

def subnet(cidr: IpNet, /, *, existing: str | None | EllipsisType = ..., location: str | None | EllipsisType = ..., machines: Sequence[Machine] | None = None, nat: Nat | None | EllipsisType = ..., routes: Sequence[StaticRoute] | None = None) -> Subnet:
    return zirbana._values.written({"cidr": cidr, **({"existing": existing} if not (isinstance(existing, EllipsisType)) else {}), **({"location": location} if not (isinstance(location, EllipsisType)) else {}), **({"machines": cast(Sequence[MachineId], zirbana._values.refer(machines, zirbana._values.Accepted(each=zirbana._values.Accepted(kinds=("machine",))), "subnet", "machines"))} if not (machines is None) else {}), **({"nat": nat} if not (isinstance(nat, EllipsisType)) else {}), **({"routes": routes} if not (routes is None) else {})})

def telemetry(endpoint: Endpoint, /, *, logs: Exporter | None | EllipsisType = ..., metrics: Exporter | None | EllipsisType = ..., protocol: OtlpProtocol | None | EllipsisType = ..., request: Size | None | EllipsisType = ..., response: Size | None | EllipsisType = ..., traces: Exporter | None | EllipsisType = ...) -> Telemetry:
    return zirbana._values.written({"endpoint": endpoint, **({"logs": logs} if not (isinstance(logs, EllipsisType)) else {}), **({"metrics": metrics} if not (isinstance(metrics, EllipsisType)) else {}), **({"protocol": protocol} if not (isinstance(protocol, EllipsisType)) else {}), **({"request": request} if not (isinstance(request, EllipsisType)) else {}), **({"response": response} if not (isinstance(response, EllipsisType)) else {}), **({"traces": traces} if not (isinstance(traces, EllipsisType)) else {})})

def vpc(name: str, blocks: Sequence[IpNet], /, *, operators: Sequence[IpNet] | None = None, peers: Sequence[str] | None = None, provider: NetworkProvider | None | EllipsisType = ..., subnets: Sequence[Subnet] | None = None) -> VirtualNetwork:
    return zirbana._values.written({"name": name, "blocks": blocks, **({"operators": operators} if not (operators is None) else {}), **({"peers": peers} if not (peers is None) else {}), **({"provider": provider} if not (isinstance(provider, EllipsisType)) else {}), **({"subnets": subnets} if not (subnets is None) else {})})

def external_zone(domain: str, /) -> ZoneExternalZone:
    """An externally managed domain, observed through DNS without a provider credential.

    Args:
        domain: The identity of the zone, including its domain.
    """
    return zirbana._values.written({"externalZone": {"id": ZoneId(zirbana._values.named("zone", domain, "external_zone", "domain"))}})
