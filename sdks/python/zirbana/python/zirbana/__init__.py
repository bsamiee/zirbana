# --- [DECLARATIONS] ---------------------------------------------------------------------

"""Builders of a definition, and the shapes they return."""

from collections.abc import Callable, Mapping, MutableSequence, Sequence
from types import EllipsisType
from typing import Literal, NewType, NotRequired, ReadOnly, TypedDict, cast, overload
from zirbana import aws, azure, backblaze, cloudflare, digitalocean, doppler, github, google, hostinger, incus, netbird, tailscale
import zirbana._values

__all__ = ["AccountBucket", "Acme", "AddressAttachment", "AddressFamily", "AddressSource", "AddressSourceAdoptAddress", "AddressSourceAdoptAddressFields", "AddressSourceAllocateAddress", "AddressSourceAllocateAddressFields", "App", "AppId", "AppProcesses", "Asset", "AssetDisk", "AssetDiskSnapshot", "AssetMachineImage", "AssetReservedAddress", "Attempts", "AwsEc2", "AwsLaunch", "AwsRds", "AwsS3", "AzureDnsZone", "AzureFlexibleServer", "AzureLaunch", "AzureVirtualMachine", "AzureVmImage", "AzureVmImageId", "AzureVmImageMarketplace", "AzureVmImageMarketplaceFields", "BackupPolicy", "Base", "BaseDotnet", "BaseNode", "BasePython", "BaseRust", "Binary", "BinaryFile", "Bucket", "BucketAwsS3", "BucketBackblazeB2", "BucketCloudflareR2", "BucketS3Compatible", "Capacity", "CapacityAwsEc2", "CapacityAzureVirtualMachine", "CapacityDigitaloceanServer", "CapacityGoogleCompute", "CapacityHostingerVps", "CapacityIncusMachine", "CapacitySsh", "CloudflareZone", "Container", "ContainerId", "Crate", "Cron5", "Daemon", "DaemonId", "Days", "DigitaloceanPostgres", "DigitaloceanServer", "DigitaloceanZone", "Disk", "DiskAttachment", "DiskPlacement", "DiskPlacementResourceGroup", "DiskPlacementStoragePool", "DiskSlot", "DiskSlotDevice", "DiskSlotLun", "DiskSnapshot", "DiskSource", "DiskSourceAdoptDisk", "DiskSourceAdoptDiskFields", "DiskSourceNewDisk", "DiskSourceNewDiskFields", "DiskSourceRestoreDisk", "DiskSourceRestoreDiskFields", "Docker", "DockerStart", "Document", "Dotnet", "Duration", "Endpoint", "Environment", "EnvironmentId", "ExistingPolicy", "Exporter", "Extension", "ExtensionNameVersion", "Files", "GitHubDelivery", "GoogleCloudSql", "GoogleCompute", "GoogleDnsZone", "GoogleLaunch", "HostIdentity", "HostIdentityHostAuthority", "HostIdentityHostKey", "HostedService", "HostedServiceAwsObjectStorage", "HostedServiceAwsRds", "HostedServiceAzureFlexibleServer", "HostedServiceDigitaloceanPostgres", "HostedServiceDigitaloceanSpaces", "HostedServiceGoogleCloudSql", "HostingerLaunch", "HostingerVps", "Http", "Identity", "Image", "IncusEndpoint", "IncusEndpointHttps", "IncusEndpointUnix", "IncusLaunch", "IncusMachine", "Ingress", "Instance", "InstanceId", "InstanceServesItemQueue", "IpNet", "Ipv4Net", "Ipv6Net", "Keep", "Lifetime", "LifetimeExpiring", "LifetimeExpiringFields", "Limits", "Local", "Logs", "Machine", "MachineConnection", "MachineId", "MachineImage", "Move", "Nat", "Network", "NetworkNetbirdNetwork", "NetworkNetbirdNetworkFields", "NetworkProvider", "NetworkProviderAwsVpc", "NetworkProviderAwsVpcFields", "NetworkProviderAzureVirtualNetwork", "NetworkProviderAzureVirtualNetworkFields", "NetworkProviderDigitaloceanVpc", "NetworkProviderDigitaloceanVpcFields", "NetworkProviderGoogleVpc", "NetworkProviderGoogleVpcFields", "NetworkTailscaleTailnet", "NetworkTailscaleTailnetFields", "ObjectStorage", "Objects", "Once", "OnceSeed", "OnceSeedFields", "OtlpProtocol", "Override", "Package", "Place", "Postgres", "PostgresLimits", "PostgresSetting", "PreviewPolicy", "Process", "ProcessReference", "Queue", "QueueName", "Ready", "ReadyExecWithin", "ReadyHttpWithin", "ReadyTcpWithin", "Receive", "ReceiveQueue", "Redirect", "Renew", "Repository", "Request", "RequestBucket", "RequestIdentity", "RequestPostgres", "RequestQueue", "RequestQueueName", "RequestReceive", "RequestStream", "ReservedAddress", "ResourceKind", "Restart", "RetireMachine", "Route", "Route53Zone", "S3Compatible", "Scheduling", "SchemaRisk", "Scope", "Scrape", "SelfHostedService", "Server", "ServerAwsInstance", "ServerAzureVm", "ServerDigitaloceanDroplet", "ServerDigitaloceanDropletFields", "ServerExisting", "ServerExistingFields", "ServerGoogleInstance", "ServerHostingerOrder", "ServerIncusInstance", "Setting", "SettingSecret", "SettingSecretFields", "Signal", "Size", "SnapshotSource", "SnapshotSourceAdoptSnapshot", "SnapshotSourceAdoptSnapshotFields", "SnapshotSourceCopyDisk", "SnapshotSourceCopyDiskFields", "Source", "SourceFiles", "SourceImage", "Ssh", "SshAlgorithms", "SshIdentity", "SshIdentitySshAgent", "SshIdentitySshAgentFields", "SshIdentitySshCertificate", "SshIdentitySshCertificateFields", "Start", "StaticRoute", "Steady", "Stop", "StorageDisposition", "Stream", "Structure", "Subnet", "Telemetry", "Tunnel", "UserName", "VirtualNetwork", "Visibility", "Weekday", "Window", "WorkingDirectory", "Zone", "ZoneAwsRoute53", "ZoneAzureDns", "ZoneCloudflareZone", "ZoneDigitaloceanZone", "ZoneExternalZone", "ZoneExternalZoneFields", "ZoneGoogleDns", "ZoneId", "acme", "adopt_address", "adopt_disk", "adopt_snapshot", "allocate_address", "app", "aws", "azure", "backblaze", "backend", "bucket", "cache", "cloudflare", "container", "copy_disk", "daemon", "digitalocean", "disk", "disk_snapshot", "doppler", "dotnet", "environment", "ephemeral", "existing", "expiring", "external_zone", "file", "files", "github", "google", "hostinger", "identity", "image", "incus", "ingress", "instance", "kv", "local", "machine", "machine_image", "nat", "netbird", "new_disk", "node", "otlp", "override", "place", "postgres", "python", "queue", "receive", "redis", "reserved_address", "restore_disk", "retire_machine", "route", "rust", "rustfs", "s3_compatible", "scrape", "secret", "ssh", "ssh_agent", "ssh_certificate", "stable", "static_route", "stream", "subnet", "tailscale", "telemetry", "vpc"]

AppId = NewType("AppId", str)

ContainerId = NewType("ContainerId", str)

DaemonId = NewType("DaemonId", str)

EnvironmentId = NewType("EnvironmentId", str)

InstanceId = NewType("InstanceId", str)

MachineId = NewType("MachineId", str)

ZoneId = NewType("ZoneId", str)

class AccountBucket(TypedDict):
    """Existing bucket located by name in the provider account."""

    bucket: str
    """Provider-assigned bucket name."""
    credential: NotRequired[str | None]
    """Credential variable prefix for the bucket's account."""

class Acme(TypedDict):
    directory: NotRequired[Endpoint | None]
    """The ACME directory URL. Omit it to use the ingress provider's default."""
    email: str
    """Contact address for the ACME account."""

class AddressAttachment(TypedDict):
    interface: NotRequired[str | None]
    """Provider network interface ID. Specify it when the machine has no unique primary interface."""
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
    """Deployable application with a source, processes, resource requests, and settings."""

    id: AppId
    """Unique app name within the backend. The serialized ID starts with `app:`."""
    processes: NotRequired[ReadOnly[Mapping[str, zirbana._values.Row[ProcessReference]]]]
    """Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process."""
    resources: NotRequired[Mapping[str, Request]]
    """Resource and process requests keyed by the names the app uses to access them."""
    settings: NotRequired[Mapping[str, Setting]]
    """Application settings keyed by name. Plain values can be overridden per environment."""
    source: Source
    """Application build input, static files, or prebuilt image."""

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
"""Maximum start attempts. Accepts a positive count or `unlimited`."""

class AwsEc2(TypedDict):
    """An EC2 instance type in an AWS region."""

    credential: NotRequired[str | None]
    """Credential variable prefix for the AWS account."""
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
    securityGroups: NotRequired[MutableSequence[str] | tuple[str, ...]]
    sshKey: NotRequired[str | None]
    subnet: NotRequired[str | None]
    """An existing subnet ID. Omit when a declared subnet assigns this machine."""
    user: UserName
    """The SSH login provided by the selected AMI."""

AwsRds = TypedDict("AwsRds", {"class": str, "credential": NotRequired[str | None], "region": str})
"""Amazon RDS for PostgreSQL in an AWS region. Provisioning is unavailable."""

class AwsS3(TypedDict):
    bucket: str
    credential: NotRequired[str | None]
    """Prefix for this bucket's AWS credentials."""
    region: NotRequired[str | None]
    """AWS region. When omitted the AWS SDK resolves the region."""

class AzureDnsZone(TypedDict):
    credential: NotRequired[str | None]
    id: ZoneId
    """Zone domain, serialized as `zone:<domain>`."""
    resourceGroup: str
    subscription: str

class AzureFlexibleServer(TypedDict):
    """Azure Database for PostgreSQL Flexible Server. Provisioning is unavailable."""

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
    """Credential variable prefix for Azure."""
    region: str
    """The Azure location name to query."""
    size: str
    """The virtual machine SKU name."""
    subscription: str
    """Azure subscription used to discover available VM sizes."""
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

class BackupPolicy(TypedDict):
    """An explicit schedule and retention policy for database recovery copies in the selected bucket."""

    every: Duration
    """Time between scheduled backup attempts for one database."""
    keep: int
    """Number of completed recovery copies kept for each database."""

type Base = BaseNode | BasePython | BaseDotnet | BaseRust
"""Source project built with its language toolchain and package manager."""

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
"""Source of the daemon executable."""

class BinaryFile(TypedDict):
    """Upload an executable from the specified file path."""

    file: str

type Bucket = BucketBackblazeB2 | BucketCloudflareR2 | BucketAwsS3 | BucketS3Compatible
"""Existing object storage bucket for remote state or backups."""

type _BucketBackblazeB2BackblazeB2 = AccountBucket
BucketBackblazeB2 = TypedDict("BucketBackblazeB2", {"backblaze.b2": _BucketBackblazeB2BackblazeB2})
"""Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials."""

type _BucketCloudflareR2CloudflareR2 = AccountBucket
BucketCloudflareR2 = TypedDict("BucketCloudflareR2", {"cloudflare.r2": _BucketCloudflareR2CloudflareR2})
"""Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials."""

type _BucketAwsS3AwsS3 = AwsS3
BucketAwsS3 = TypedDict("BucketAwsS3", {"aws.s3": _BucketAwsS3AwsS3})
"""An existing Amazon S3 bucket."""

type _BucketS3CompatibleS3Compatible = S3Compatible
BucketS3Compatible = TypedDict("BucketS3Compatible", {"s3.compatible": _BucketS3CompatibleS3Compatible})
"""Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`."""

type Capacity = CapacitySsh | CapacityDigitaloceanServer | CapacityAwsEc2 | CapacityAzureVirtualMachine | CapacityGoogleCompute | CapacityHostingerVps | CapacityIncusMachine
"""Provider offering or existing machine reached over SSH."""

class CapacitySsh(TypedDict):
    """Existing machine reached over SSH."""

    ssh: Ssh

type _CapacityDigitaloceanServerDigitaloceanServer = DigitaloceanServer
CapacityDigitaloceanServer = TypedDict("CapacityDigitaloceanServer", {"digitalocean.server": _CapacityDigitaloceanServerDigitaloceanServer})
"""DigitalOcean Droplet size and optional region."""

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

class CloudflareZone(TypedDict):
    account: NotRequired[str | None]
    """The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain."""
    credential: NotRequired[str | None]
    id: ZoneId
    """Zone domain, serialized as `zone:<domain>`."""

class Container(TypedDict):
    """Standalone Docker container with its own lifetime and restart policy."""

    command: NotRequired[MutableSequence[str] | tuple[str, ...] | None]
    """Command arguments replacing the image's default command. The image entry point still runs."""
    env: NotRequired[Mapping[str, str]]
    """Environment variables passed to the container."""
    id: ContainerId
    """Unique container name within its environment. The serialized ID starts with `container:`."""
    image: str
    """Container image reference."""
    keep: NotRequired[Keep]
    """Startup, restart, readiness, and shutdown settings."""
    lifetime: NotRequired[Lifetime]
    """Container removal policy. Defaults to `stable`."""
    logs: NotRequired[Logs]
    """Rotation policy for Docker's `json-file` logging driver."""
    port: NotRequired[int | None]
    """Listening port used by routes and readiness probes that omit a port."""

class Crate(TypedDict):
    """Build settings for a Rust crate and its executable."""

    bin: NotRequired[str | None]
    """Name of the executable to run in the image."""
    build: NotRequired[MutableSequence[str] | tuple[str, ...] | None]
    """Custom build command run after fetching dependencies. Replaces the default binary build."""
    cache: NotRequired[MutableSequence[str] | tuple[str, ...]]
    """Cache directories relative to the repository root, preserved between builds."""
    env: NotRequired[Mapping[str, str]]
    """Build environment variables mapped to plain app settings by setting key."""
    folder: str
    """Crate directory relative to the repository root."""

type Cron5 = str
"""A five-field GitHub Actions cron expression."""

class Daemon(TypedDict):
    """Native service managed by launchd on macOS or systemd on Linux."""

    after: NotRequired[Sequence[DaemonId]]
    """Daemons that must start before this one."""
    binary: NotRequired[Binary]
    """Executable source. Defaults to a program already installed on the host."""
    command: MutableSequence[str] | tuple[str, ...]
    """Executable and command arguments."""
    cwd: NotRequired[WorkingDirectory | None]
    """Working directory. Defaults to the engine directory for the service's scope."""
    env: NotRequired[Mapping[str, str]]
    """Process environment. The default `PATH` is used unless overridden here."""
    id: DaemonId
    """Unique daemon name within its environment. The serialized ID starts with `daemon:`."""
    keep: NotRequired[Keep]
    """Startup, restart, readiness, and shutdown settings."""
    limits: NotRequired[Limits]
    """Resource limits for the daemon."""
    logs: NotRequired[Logs]
    """File limits for launchd on macOS. Omit on Linux, where the journal controls retention."""
    scope: NotRequired[Scope | None]
    """Service manager scope. Defaults to the user scope locally and system scope in named environments."""
    user: NotRequired[UserName | None]
    """Username for a system service. Defaults to `root`."""

type Days = str
"""Positive duration in whole 24-hour days, for policies such as bucket expiration."""

class DigitaloceanPostgres(TypedDict):
    """DigitalOcean Managed PostgreSQL. New clusters require databases without extensions, schema files, queues or streams."""

    credential: NotRequired[str | None]
    region: str
    """The DigitalOcean region slug."""
    size: str
    """The database plan size slug."""

class DigitaloceanServer(TypedDict):
    """A Droplet size and its optional region, resolved from DigitalOcean's current offerings."""

    credential: NotRequired[str | None]
    """Credential variable prefix for DigitalOcean."""
    region: NotRequired[str | None]
    """A region slug. Omit it to discover the size in every offered region."""
    size: str
    """The size slug of the Droplet."""

class DigitaloceanZone(TypedDict):
    credential: NotRequired[str | None]
    id: ZoneId

class Disk(TypedDict):
    attachment: NotRequired[DiskAttachment | None]
    """Machine attachment for the disk. The machine and disk must have compatible provider accounts and locations."""
    credential: NotRequired[str | None]
    """Credential variable prefix for the disk. Omit to use the account selected by `scope`."""
    name: str
    placement: NotRequired[DiskPlacement | None]
    scope: MachineId
    """Machine declaration identifying the disk's provider and location. Disk lifetime is independent of the machine."""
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
    """Configuration for Docker on the development computer."""

    cpus: NotRequired[int | None]
    """Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default."""
    memory: NotRequired[Size | None]
    """Memory for the Linux guest on macOS. Omit to use Lima's default."""
    start: NotRequired[DockerStart | None]
    """Automatic Docker startup policy. Omit to start Docker on first use."""

type DockerStart = Literal["login"]
"""Automatic Docker startup policy for the development computer."""

class Document(TypedDict):
    """Backend definition containing apps, environments, and defaults shared across deployments."""

    apps: NotRequired[Sequence[App]]
    """Apps defined in this backend. Named environments run every app by default."""
    backend: str
    """Backend name used to identify its deployments and resources."""
    delivery: NotRequired[github.Delivery | None]
    """How a code host promotes revisions and manages previews for this backend."""
    environments: NotRequired[Sequence[Environment]]
    """Named deployment environments, such as staging and production."""
    hosted: NotRequired[Sequence[HostedService]]
    """Default hosted services by resource category. Named environments can override individual categories."""
    local: NotRequired[Local]
    """Configuration for running the backend on the development computer."""
    network: NotRequired[Network | None]
    """Private connectivity shared across machines and CI."""
    schema: str
    """Definition schema version emitted by the SDK."""
    state: NotRequired[Bucket | None]
    """Existing dedicated bucket for remote state. It must support conditional object writes and be separate from the backup bucket."""
    telemetry: NotRequired[Telemetry | None]
    """Default OpenTelemetry export destination for application processes."""
    timeout: NotRequired[Duration | None]
    """Maximum duration of an engine operation, measured from command start. Omit to use the caller's deadlines and cancellation."""

class Dotnet(TypedDict):
    """Build settings for a .NET project."""

    build: NotRequired[MutableSequence[str] | tuple[str, ...] | None]
    """Custom build command run after restore. Replaces `dotnet publish`."""
    cache: NotRequired[MutableSequence[str] | tuple[str, ...]]
    """Cache directories relative to the repository root, preserved between builds."""
    env: NotRequired[Mapping[str, str]]
    """Build environment variables mapped to plain app settings by setting key."""
    project: str
    """Project file path relative to the repository root."""

type Duration = str
"""Positive duration with microsecond precision. Accepts compact values such as `2d`, `30s`, and `1h 30m`, as well as ISO 8601 values such as `PT30S`. A day is 24 hours. Use fixed units such as days or hours."""

type Endpoint = str

class Environment(TypedDict):
    """Deployment environment with its own machines, services, application settings, and routes."""

    apps: NotRequired[Sequence[AppId] | None]
    """Nonempty list of apps to run in this environment. Omit to run every app in the backend."""
    backup: NotRequired[Bucket | None]
    """Existing bucket for database recovery copies. Required when `backupPolicy` is set."""
    backupPolicy: NotRequired[BackupPolicy | None]
    """Scheduled backup frequency and retained copies."""
    containers: NotRequired[Sequence[Container]]
    """Containers deployed in this environment."""
    daemons: NotRequired[Sequence[Daemon]]
    """Programs to run under the host service manager."""
    hosted: NotRequired[Sequence[HostedService]]
    """Hosted service overrides by resource category. Categories omitted here inherit the backend defaults."""
    id: EnvironmentId
    """Environment name. The serialized ID starts with `environment:`. `local` is reserved for development."""
    ingress: NotRequired[Ingress | None]
    """Stable entry point for routes in this environment."""
    instances: NotRequired[Sequence[Instance]]
    """Named service instances that can serve requests from more than one app."""
    label: NotRequired[str | None]
    """Label added to route subdomains so environments can share a DNS zone."""
    machineAssets: NotRequired[Sequence[Asset]]
    """Disks, snapshots, addresses, and images owned independently of any machine."""
    machines: NotRequired[Sequence[Machine]]
    """Machines available to this environment. Each machine belongs to one environment."""
    networks: NotRequired[Sequence[VirtualNetwork]]
    """Private address spaces, subnet membership and static routes. Each network has its own routing table."""
    place: NotRequired[Sequence[Place]]
    """Explicit workload and service placement rules. Omit a rule to let the engine choose placement."""
    postgres: NotRequired[Mapping[str, PostgresSetting]]
    """Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default."""
    prometheus: NotRequired[Sequence[Scrape]]
    """Prometheus endpoints to scrape while observing the environment."""
    retireMachines: NotRequired[Sequence[RetireMachine]]
    """Recorded machines to retire explicitly. Removing a machine from `machines` leaves it in place."""
    routes: NotRequired[Sequence[Route]]
    """Explicit hostname and path mappings for app processes, containers, and identity endpoints."""
    scheduling: NotRequired[Scheduling]
    """Scheduling mode. The current engine supports `machine`, which runs workloads on Docker Engine."""
    secretConfig: NotRequired[str | None]
    """Secrets configuration name. Defaults to the environment name."""
    selfHosted: NotRequired[Sequence[SelfHostedService]]
    """Overrides for default self-hosted service implementations."""
    settings: NotRequired[Sequence[Override]]
    """Plain setting overrides, grouped by app. Secret settings come from the secret store."""
    telemetry: NotRequired[Telemetry | None]
    """Override the telemetry collector for this environment."""
    window: NotRequired[Window | None]
    """UTC maintenance window for operations that pause writes."""
    zone: NotRequired[Zone | None]
    """Default DNS zone for routes that omit their own zone."""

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
"""Static files served from the repository or from a build output directory."""

class GitHubDelivery(TypedDict):
    """GitHub delivery settings. By default, use the Git repository's origin and default branch."""

    branch: NotRequired[str | None]
    """Production branch, using the repository's default when omitted."""
    drift: NotRequired[Cron5 | None]
    """Cron schedule for GitHub Actions to inspect drift and expire previews."""
    preview: NotRequired[PreviewPolicy | None]
    """Preview deployments for open pull requests and their expiration policy."""
    production: EnvironmentId
    """Environment deployed when a revision reaches the production branch."""
    repository: NotRequired[Repository | None]
    """Repository owned by the named GitHub user or organization."""
    runner: NotRequired[str | None]
    """GitHub Actions runner label for the workflow."""

class GoogleCloudSql(TypedDict):
    """Cloud SQL for PostgreSQL in a Google Cloud project and region. Provisioning is unavailable."""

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
    """Credential variable prefix for Google Cloud."""
    machineType: str
    """The Compute Engine machine type name."""
    project: str
    """The Google Cloud project ID."""
    zone: str
    """The Compute Engine zone to query."""

class GoogleDnsZone(TypedDict):
    credential: NotRequired[str | None]
    id: ZoneId
    """Zone domain, serialized as `zone:<domain>`."""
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
"""OpenSSH host verification by pinned key or certificate authority."""

class HostIdentityHostKey(TypedDict):
    """Expected OpenSSH host public key."""

    hostKey: str

class HostIdentityHostAuthority(TypedDict):
    """OpenSSH public key of the authority trusted to sign host certificates."""

    hostAuthority: str

type HostedService = HostedServiceAwsRds | HostedServiceAzureFlexibleServer | HostedServiceGoogleCloudSql | HostedServiceDigitaloceanPostgres | HostedServiceAwsObjectStorage | HostedServiceDigitaloceanSpaces | Literal["cloudflare.r2", "doppler.project"]
"""Hosted service for a resource category. Regional offerings specify their own provider and region."""

type _HostedServiceAwsRdsAwsRds = AwsRds
HostedServiceAwsRds = TypedDict("HostedServiceAwsRds", {"aws.rds": _HostedServiceAwsRdsAwsRds})

type _HostedServiceAzureFlexibleServerAzureFlexibleServer = AzureFlexibleServer
HostedServiceAzureFlexibleServer = TypedDict("HostedServiceAzureFlexibleServer", {"azure.flexibleServer": _HostedServiceAzureFlexibleServerAzureFlexibleServer})

type _HostedServiceGoogleCloudSqlGoogleCloudSql = GoogleCloudSql
HostedServiceGoogleCloudSql = TypedDict("HostedServiceGoogleCloudSql", {"google.cloudSql": _HostedServiceGoogleCloudSqlGoogleCloudSql})

type _HostedServiceDigitaloceanPostgresDigitaloceanPostgres = DigitaloceanPostgres
HostedServiceDigitaloceanPostgres = TypedDict("HostedServiceDigitaloceanPostgres", {"digitalocean.postgres": _HostedServiceDigitaloceanPostgresDigitaloceanPostgres})

type _HostedServiceAwsObjectStorageAwsObjectStorage = ObjectStorage
HostedServiceAwsObjectStorage = TypedDict("HostedServiceAwsObjectStorage", {"aws.objectStorage": _HostedServiceAwsObjectStorageAwsObjectStorage})
"""Amazon S3 for app object storage. Provisioning is unavailable."""

type _HostedServiceDigitaloceanSpacesDigitaloceanSpaces = ObjectStorage
HostedServiceDigitaloceanSpaces = TypedDict("HostedServiceDigitaloceanSpaces", {"digitalocean.spaces": _HostedServiceDigitaloceanSpacesDigitaloceanSpaces})
"""DigitalOcean Spaces for app object storage. Provisioning is unavailable."""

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
    """Credential variable prefix for Hostinger."""
    dataCenter: NotRequired[int | None]
    """The VPS data center ID. Omit it to discover every VPS data center the account can see."""
    plan: str
    """The billing catalog item ID of the VPS plan."""

type Http = str
"""HTTP probe path with an optional port prefix, such as `/health` or `:9100/metrics`."""

class Identity(TypedDict):
    """Identity provider registration for an app or native client."""

    callback: NotRequired[str | None]
    """Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE."""
    native: NotRequired[MutableSequence[Redirect] | tuple[Redirect, ...]]
    """Redirect URIs for an optional separate native client."""

class Image(TypedDict):
    """Prebuilt container image."""

    reference: str
    """Container image reference pinned by digest."""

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
    profiles: NotRequired[MutableSequence[str] | tuple[str, ...]]
    remote: NotRequired[Endpoint | None]
    user: NotRequired[UserName]

class IncusMachine(TypedDict):
    """Virtual machine capacity in an Incus project."""

    cpus: NotRequired[int | None]
    credential: NotRequired[str | None]
    endpoint: IncusEndpoint
    memoryBytes: NotRequired[int | None]
    """VM memory limit in bytes."""
    project: str

class Ingress(TypedDict):
    addresses: NotRequired[MutableSequence[str] | tuple[str, ...]]
    """Stable IPv4 and IPv6 addresses. An empty list asks for the machine's observed public addresses."""
    certificates: NotRequired[Acme | None]
    machine: MachineId
    """The machine holding the stable route endpoint."""
    ttl: NotRequired[int | None]
    """Time to live for managed DNS records, in seconds."""

class Instance(TypedDict):
    """Named service instance. Assign resources to it with `serves` and select its location with a placement rule."""

    id: InstanceId
    """Unique instance name within its environment. The serialized ID starts with `instance:`."""
    major: NotRequired[int | None]
    """Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider."""
    move: NotRequired[Move | None]
    """Data-transfer method when changing the instance's machine or provider. Available only in named environments."""
    serves: NotRequired[Sequence[InstanceServesItemQueue | AppId] | None]
    """Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. Named queues with their own database can be assigned to PostgreSQL."""
    service: ResourceKind
    """Resource category this instance serves, such as `postgres` or `bucket`."""

class InstanceServesItemQueue(TypedDict):
    """Named queue whose receiver has no PostgreSQL request. Assign the receiving app to place a queue that uses its database."""

    queue: ReadOnly[QueueName]

type IpNet = Ipv4Net | Ipv6Net
"""An IPv4 or IPv6 address with prefix length"""

type Ipv4Net = str
"""An IPv4 address with prefix length"""

type Ipv6Net = str
"""An IPv6 address with prefix length"""

class Keep(TypedDict):
    """Startup, restart, readiness, and shutdown settings for a daemon or container."""

    attempts: NotRequired[Attempts]
    """Maximum number of start attempts. Unlimited by default."""
    ready: NotRequired[Ready | None]
    """Readiness probe. A daemon or container is ready at startup by default."""
    restart: NotRequired[Restart | None]
    """Restart policy after exit. Daemons restart after failure, persistent containers restart after any exit, and ephemeral containers run once by default."""
    start: NotRequired[Start | None]
    """Start automatically at login for user daemons and at boot for system daemons and persistent containers. Ephemeral containers start on request."""
    stop: NotRequired[Stop]
    """Shutdown signal and grace period."""

type Lifetime = Literal["ephemeral", "stable"] | LifetimeExpiring
"""When the engine removes a container."""

class LifetimeExpiring(TypedDict):
    """Remove when the lifetime expires. The renewal rule can extend it."""

    expiring: LifetimeExpiringFields

class LifetimeExpiringFields(TypedDict):
    renew: NotRequired[Renew | None]
    """Event that renews the container's lifetime."""
    time: Duration
    """Lifetime before automatic removal."""

class Limits(TypedDict):
    """Resource limits for a native service."""

    cpus: NotRequired[int | None]
    """Maximum CPU allocation."""
    files: NotRequired[int | None]
    """Maximum open file descriptors."""
    memory: NotRequired[Size | None]
    """Maximum memory usage."""

class Local(TypedDict):
    """Development configuration for the computer running the engine."""

    containers: NotRequired[Sequence[Container]]
    """Containers to run on the development computer."""
    daemons: NotRequired[Sequence[Daemon]]
    """Programs to run under the development computer's service manager."""
    docker: NotRequired[Docker]
    """Docker startup and macOS Linux guest settings."""
    instances: NotRequired[Sequence[Instance]]
    """Named local service instances. Individual requests without an assignment get their own instance."""
    postgres: NotRequired[Mapping[str, PostgresSetting]]
    """Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default."""
    selfHosted: NotRequired[Sequence[SelfHostedService]]
    """Overrides for default self-hosted service implementations on the development computer."""

class Logs(TypedDict):
    """Log file limits for a Docker container or a launchd job."""

    maxFiles: NotRequired[int]
    """Maximum number of files including the active log. By default only the active log remains."""
    maxSize: NotRequired[Size]
    """Log size before rotation. Defaults to 50 MB."""

class Machine(TypedDict):
    """Machine available for deployment in an environment."""

    capacity: Capacity
    """Provider offering or existing machine reached over SSH."""
    connection: NotRequired[MachineConnection]
    """SSH authentication, host verification, routing, and connection settings."""
    id: MachineId
    """Unique machine name within the backend. The serialized ID starts with `machine:`."""
    server: NotRequired[Server | None]
    """Provider server to create or use. Without this field, provider capacity describes an offering for planning only."""

class MachineConnection(TypedDict):
    """SSH authentication, host verification, and connection settings."""

    algorithms: NotRequired[SshAlgorithms]
    """SSH algorithm preferences, ordered from most preferred to least preferred."""
    host: NotRequired[HostIdentity | None]
    """Expected SSH host key or certificate authority. Omit to record the host key on the first apply and require it on later connections."""
    identity: NotRequired[SshIdentity | None]
    """SSH login identity. Defaults to the private key stored under the machine name."""
    jump: NotRequired[MachineId | None]
    """Machine in this environment to use as an SSH jump host."""
    keepalive: NotRequired[Duration]
    """Interval of inactivity before sending an SSH keepalive. Defaults to 15 seconds."""
    sessions: NotRequired[int | None]
    """Maximum concurrent commands and streams on the connection. Defaults to workload demand, subject to the server's session limit."""
    timeout: NotRequired[Duration]
    """Timeout for connecting and authenticating. Defaults to 30 seconds."""
    unanswered: NotRequired[int]
    """Consecutive unanswered keepalives before disconnecting. Defaults to 3."""

class MachineImage(TypedDict):
    machine: MachineId
    """Stopped machine whose boot disk becomes the image."""
    name: str

type Move = Literal["physical", "logical", "copy", "import"]
"""Data-transfer method for a stateful service changing machines or providers."""

class Nat(TypedDict):
    address: NotRequired[str | None]
    """An allocated, unassigned public IPv4 address from the provider account."""
    existing: NotRequired[str | None]
    """Native identity of an existing NAT gateway to adopt."""
    size: NotRequired[int | None]
    """DigitalOcean NAT gateway size. Required when creating a gateway."""
    uplink: NotRequired[Ipv4Net | None]
    """Separate public subnet for providers that place NAT gateways outside the private subnet. Leave unset for DigitalOcean."""

type Network = NetworkTailscaleTailnet | NetworkNetbirdNetwork
"""Private connectivity over an existing overlay network."""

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
"""Cloud provider, account, and location of the private network. Supply an existing ID to adopt a network."""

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

class ObjectStorage(TypedDict):
    """Regional hosted object storage configuration for app buckets."""

    credential: NotRequired[str | None]
    """Credential variable prefix for the provider account."""
    region: str
    """Provider region for the bucket."""

class Objects(TypedDict):
    """Object storage bucket with optional sharing, public reads, expiration, and object locks."""

    expire: NotRequired[Days | None]
    """Expire objects after this many whole days. Omit to keep objects until deleted."""
    lock: NotRequired[bool]
    """Prevent app credentials from deleting or replacing stored objects. Defaults to `false`."""
    name: NotRequired[str]
    """Shared bucket name. Omit to create a bucket private to the app."""
    public: NotRequired[bool]
    """Allow unauthenticated object reads. Listing and writes still require credentials. Defaults to `false`."""

type Once = bool | OnceSeed

class OnceSeed(TypedDict):
    seed: OnceSeedFields

class OnceSeedFields(TypedDict):
    database: str | RequestPostgres

type OtlpProtocol = Literal["grpc", "http/protobuf", "http/json"]

class Override(TypedDict):
    """Overrides for one app's plain settings in an environment."""

    app: AppId
    """App receiving the overrides."""
    values: Mapping[str, str]
    """Replacement values keyed by the app's declared setting names."""

class Package(TypedDict):
    """Build settings for a package in a Node.js or Python workspace."""

    build: NotRequired[MutableSequence[str] | tuple[str, ...] | None]
    """Custom build command run after installing workspace dependencies. Replaces the default build command."""
    cache: NotRequired[MutableSequence[str] | tuple[str, ...]]
    """Cache directories relative to the repository root, preserved between builds."""
    env: NotRequired[Mapping[str, str]]
    """Build environment variables mapped to plain app settings by setting key."""
    folder: str
    """Package directory relative to the repository root."""

class Place(TypedDict):
    """Placement rule for a workload or service instance, including its eligible destinations and replica count."""

    on: NotRequired[MachineId | Sequence[MachineId] | HostedService | None]
    """Eligible machines or a hosted service in the same category. Omit to use the configured hosted service or all machines in the environment."""
    replicas: NotRequired[int | None]
    """Total copies of a continuous process. Omit to run one per eligible machine. Other workloads support one copy. Hosted services manage their own replicas."""
    workload: ProcessReference | ContainerId | DaemonId | InstanceId | ResourceKind
    """Process, container, daemon, named instance, or resource category to place."""

class Postgres(TypedDict):
    """PostgreSQL database with its own connection settings, schema, and limits."""

    extensions: NotRequired[Sequence[Extension]]
    """PostgreSQL extensions to install. List each extension once."""
    limits: NotRequired[PostgresLimits]
    """Limits for this database's use of its PostgreSQL server."""
    queries: NotRequired[str | None]
    """Folder of named SQL statements relative to the Node or Python app. Generation describes them in an isolated PostgreSQL database."""
    settings: NotRequired[Mapping[str, PostgresSetting]]
    """Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration."""
    structure: NotRequired[str | Structure | None]
    """Desired schema, specified by a SQL folder path or a schema configuration with allowed changes."""

class PostgresLimits(TypedDict):
    """Connection and temporary disk space limits for one PostgreSQL database."""

    reservedConnections: NotRequired[int]
    """Extra direct connections reserved beyond one per app replica. Defaults to one."""
    tempFilePercent: NotRequired[int | None]
    """Percentage of free disk space available for temporary query files, divided among sessions. By default, all databases share half of the free space."""

type PostgresSetting = str | int | bool
"""A PostgreSQL setting. Use text for units, lists, decimal values and other PostgreSQL syntax."""

class PreviewPolicy(TypedDict):
    environment: EnvironmentId
    """Named environment to use as the preview template."""
    lifetime: Duration
    """Maximum lifetime from pull request creation."""

class Process(TypedDict):
    """Application process or one-time task. Continuous processes restart after exit."""

    cpus: NotRequired[int | None]
    """CPUs requested and limited per replica. Omit for no limit."""
    entry: NotRequired[MutableSequence[str] | tuple[str, ...] | None]
    """Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command."""
    gpus: NotRequired[int | None]
    """Number of GPUs required per replica. Omit to request none."""
    keep: NotRequired[Steady]
    """Readiness criteria and shutdown behavior."""
    memory: NotRequired[Size | None]
    """Memory requested and limited per replica. Omit for no limit."""
    once: NotRequired[Once]
    """Choose continuous execution, a task that runs once per release, or a seed task for an app-local PostgreSQL request."""
    port: NotRequired[int | None]
    """Listening port used by routes and portless readiness probes. Static file servers default to 8787. Tasks cannot listen on a port."""

class ProcessReference(TypedDict):
    """Reference to a process by app and process name. Use it in route and placement definitions."""

    app: AppId
    """App that declares the process."""
    process: str
    """Process name as declared in the app's `processes` map."""

type _QueueDatabase = str | RequestPostgres
type _QueueFrom = str | RequestPostgres
type _QueueRetention = Duration
Queue = TypedDict("Queue", {"database": NotRequired[_QueueDatabase], "from": NotRequired[_QueueFrom], "name": NotRequired[ReadOnly[str]], "retention": NotRequired[_QueueRetention]})
"""Job queue options, including identity, retention, and transactional database selection."""

class QueueName(Queue):
    name: ReadOnly[str]

type Ready = Literal["notify"] | ReadyHttpWithin | ReadyTcpWithin | ReadyExecWithin
"""When a started workload counts as ready: on the word of systemd's notify protocol, or once a probe answers."""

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

    exec: MutableSequence[str] | tuple[str, ...]
    """Command that succeeds."""
    within: NotRequired[Duration]
    """How long a start may take to pass its probe: 60 seconds unless stated."""

class Receive(TypedDict):
    """Receiver for a named queue. Jobs run in the app's chosen PostgreSQL database."""

    database: NotRequired[str | RequestPostgres | None]
    """This app's PostgreSQL request for processing jobs. Specify it when the app has more than one PostgreSQL request."""
    queue: ReceiveQueue
    """Named queue this app receives from."""

class ReceiveQueue(TypedDict):
    """Named queue this app receives from."""

    queue: ReadOnly[QueueName]

type Redirect = str
"""A redirect of a native client: an absolute URI of its own scheme or of `https`, or of `http` to `localhost` or a loopback address."""

type Renew = Literal["activity"]
"""Events that renew the lifetime of an expiring container."""

class Repository(TypedDict):
    name: str
    owner: str

type Request = RequestPostgres | RequestBucket | Literal["cache", "kv", "queue"] | RequestStream | RequestQueue | RequestReceive | RequestIdentity | ProcessReference
"""Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend."""

class RequestPostgres(TypedDict):
    """A PostgreSQL database."""

    postgres: Postgres

class RequestBucket(TypedDict):
    """Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app."""

    bucket: Objects

class RequestStream(TypedDict):
    """Append-only event stream with configurable retention."""

    stream: Stream

class RequestQueue(TypedDict):
    """Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs."""

    queue: ReadOnly[Queue]

class RequestReceive(TypedDict):
    """Receive and process jobs from a named queue. Exactly one app can receive from each named queue."""

    receive: Receive

class RequestIdentity(TypedDict):
    """Request sign-in for an app or native client. Identity provider deployment is unavailable."""

    identity: Identity

class ReservedAddress(TypedDict):
    attachment: NotRequired[AddressAttachment | None]
    credential: NotRequired[str | None]
    name: str
    resourceGroup: NotRequired[str | None]
    """Azure resource group for the public address. Omit elsewhere."""
    scope: MachineId
    """Machine declaration identifying the reserved address's provider and location."""
    source: AddressSource

type ResourceKind = Literal["postgres", "bucket", "cache", "kv", "stream", "identity"]
"""Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category."""

type Restart = Literal["never", "on-failure", "always"]
"""Restart policy after a daemon or container exits."""

class RetireMachine(TypedDict):
    capacity: Capacity
    """Account and location of the server to retire."""
    machine: MachineId
    providerId: str
    """Provider-assigned ID of the server to retire. The environment must already manage it."""
    storage: NotRequired[StorageDisposition]

class Route(TypedDict):
    """Map a hostname and path to an app process, container, or identity endpoint."""

    edge: NotRequired[cloudflare.Edge | None]
    path: NotRequired[str | None]
    """URL path prefix that matches the path and its descendants. Defaults to `/`."""
    subdomain: NotRequired[str | None]
    """Subdomain within the DNS zone. Defaults to the zone apex for workloads and `auth` for identity."""
    target: ProcessReference | ContainerId | Literal["identity"]
    """Process, container, or identity endpoint that receives matching requests."""
    timeout: NotRequired[Duration | None]
    """Time the reverse proxy waits for an upstream response. Omit to use the proxy's default."""
    visibility: NotRequired[Visibility]
    zone: NotRequired[Zone | None]
    """DNS zone override for this route. Defaults to the environment's zone."""

class Route53Zone(TypedDict):
    credential: NotRequired[str | None]
    hostedZone: str
    """The Route 53 hosted zone ID, which distinguishes zones with the same domain."""
    id: ZoneId
    """Zone domain, serialized as `zone:<domain>`."""
    region: NotRequired[str | None]
    """The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint."""

class S3Compatible(TypedDict):
    bucket: str
    credential: NotRequired[str | None]
    """Credential variable prefix for the S3-compatible store."""
    endpoint: Endpoint
    region: str

type Scheduling = Literal["machine", "cluster"]
"""Scheduling mode for environment workloads."""

type SchemaRisk = Literal["drop-schema", "drop-table", "drop-column", "drop-sequence", "drop-type", "alter-column-type", "restart-sequence"]

type Scope = Literal["user", "system"]
"""User or system service manager scope."""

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

type SelfHostedService = Literal["redis", "rustfs"]
"""Self-hosted service implementation that replaces the default for its category."""

type Server = ServerExisting | ServerDigitaloceanDroplet | ServerAwsInstance | ServerGoogleInstance | ServerAzureVm | ServerHostingerOrder | ServerIncusInstance
"""Provider server to create or use for a machine."""

class ServerExisting(TypedDict):
    existing: ServerExistingFields

class ServerExistingFields(TypedDict):
    id: str
    """Provider-assigned server ID, name, or resource path in the selected account."""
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

type Setting = SettingSecret | str
"""Application setting supplied as a plain value or retrieved from the secret store."""

class SettingSecret(TypedDict):
    """Value resolved from the environment's secret store."""

    secret: SettingSecretFields

class SettingSecretFields(TypedDict):
    pass

type Signal = Literal["HUP", "INT", "QUIT", "KILL", "USR1", "USR2", "TERM", "WINCH"]
"""Shutdown signal name without the `SIG` prefix."""

type Size = str
"""Positive byte count. Accepts bytes or SI and IEC units such as `50 MB` and `8GiB`."""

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
"""Application source to build, static files to serve, or an existing container image."""

class SourceFiles(TypedDict):
    """Static files served directly or produced by an app build."""

    files: Files

class SourceImage(TypedDict):
    """Existing container image pinned by digest."""

    image: Image

class Ssh(TypedDict):
    """Existing machine reached over SSH. The login user must have passwordless sudo. By default, use the private key stored under the machine name."""

    host: str
    """Hostname or IP address of the SSH server."""
    port: NotRequired[int]
    """SSH port. Defaults to 22."""
    user: NotRequired[UserName]
    """SSH username. Defaults to `root`."""

class SshAlgorithms(TypedDict):
    """SSH algorithm preferences by category. Empty lists use the engine defaults."""

    cipher: NotRequired[MutableSequence[str] | tuple[str, ...]]
    compression: NotRequired[MutableSequence[str] | tuple[str, ...]]
    hostKey: NotRequired[MutableSequence[str] | tuple[str, ...]]
    keyExchange: NotRequired[MutableSequence[str] | tuple[str, ...]]
    mac: NotRequired[MutableSequence[str] | tuple[str, ...]]

type SshIdentity = SshIdentitySshAgent | SshIdentitySshCertificate
"""Alternative SSH credentials for signing in to the machine."""

class SshIdentitySshAgent(TypedDict):
    """Authenticate through a local SSH agent."""

    sshAgent: SshIdentitySshAgentFields

class SshIdentitySshAgentFields(TypedDict):
    key: NotRequired[str | None]
    """OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent."""
    socket: NotRequired[str | None]
    """SSH agent socket path. Defaults to `SSH_AUTH_SOCK`."""

class SshIdentitySshCertificate(TypedDict):
    """OpenSSH user certificate for the private key stored under the machine name."""

    sshCertificate: SshIdentitySshCertificateFields

class SshIdentitySshCertificateFields(TypedDict):
    certificate: str
    """Contents of the OpenSSH user certificate file, usually named `-cert.pub`."""

type Start = Literal["boot", "login", "manual"]
"""When a daemon or container starts."""

class StaticRoute(TypedDict):
    to: IpNet
    via: MachineId
    """The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet."""

class Steady(TypedDict):
    """Readiness and shutdown settings for an application process."""

    ready: NotRequired[Ready | None]
    """Readiness probe. A running process is ready by default unless its source supplies a probe."""
    stop: NotRequired[Stop]
    """Shutdown signal and grace period."""

class Stop(TypedDict):
    """Shutdown signal and time before forced termination."""

    signal: NotRequired[Signal | None]
    """Initial shutdown signal. Defaults to `TERM` or the container image's stop signal."""
    within: NotRequired[Duration]
    """Grace period before forced termination. Defaults to 10 seconds."""

type StorageDisposition = Literal["retain", "delete"]

type _StreamFrom = str | RequestPostgres
type _StreamRetention = Duration
type _StreamSize = Size
Stream = TypedDict("Stream", {"from": NotRequired[_StreamFrom], "partition": NotRequired[int], "retention": NotRequired[_StreamRetention], "size": NotRequired[_StreamSize]})
"""A stream with separate retained history and an optional transactional publishing database."""

class Structure(TypedDict):
    """SQL schema directory and reconciliation options."""

    allow: NotRequired[Sequence[SchemaRisk]]
    """Kinds of potentially destructive changes permitted when reconciling this database."""
    folder: str
    """SQL directory relative to the application source."""
    lockTimeout: NotRequired[Duration]
    """Maximum wait to acquire a statement lock before retrying. Defaults to 3 seconds."""

class Subnet(TypedDict):
    cidr: IpNet
    existing: NotRequired[str | None]
    """Native identity of an existing subnet to adopt."""
    location: NotRequired[str | None]
    """Provider availability zone or region for this subnet."""
    machines: NotRequired[Sequence[MachineId]]
    nat: NotRequired[Nat | None]
    """DigitalOcean NAT gateway for outbound traffic from this IPv4 subnet."""
    routes: NotRequired[Sequence[StaticRoute]]

class Telemetry(TypedDict):
    endpoint: Endpoint
    """Collector base URL. HTTP exporters append the path for each signal."""
    logs: NotRequired[Exporter | None]
    metrics: NotRequired[Exporter | None]
    protocol: NotRequired[OtlpProtocol | None]
    """Export transport. Defaults to OTLP over HTTP with binary protobuf."""
    request: NotRequired[Size | None]
    """Maximum export request size. Defaults to 64 MiB."""
    response: NotRequired[Size | None]
    """Maximum collector response size. Defaults to 4 MiB."""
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
    """Nonoverlapping IPv4 or IPv6 CIDR blocks for the network."""
    name: str
    operators: NotRequired[Sequence[IpNet]]
    """Source CIDRs for public SSH on a virtual network this environment creates. Required when a machine in the network exposes SSH."""
    peers: NotRequired[MutableSequence[str] | tuple[str, ...]]
    """Other networks in this environment to peer with. Declare each peering once."""
    provider: NotRequired[NetworkProvider | None]
    subnets: NotRequired[Sequence[Subnet]]

type Visibility = Literal["public", "private"]

type Weekday = Literal["mon", "tue", "wed", "thu", "fri", "sat", "sun"]
"""A day of the week, by its first three letters."""

class Window(TypedDict):
    """Weekly UTC maintenance window for operations that pause writes."""

    end: int
    """Exclusive end hour in UTC, from 0 through 23. An earlier end crosses midnight. Start and end must differ."""
    start: int
    """Inclusive start hour in UTC, from 0 through 23."""
    weekdays: Sequence[Weekday]
    """Weekdays on which the window starts. Specify at least one."""

type WorkingDirectory = str
"""A folder a daemon runs in: a path from `/` with no `..` name, no NUL character, and no whitespace at its end."""

type Zone = ZoneCloudflareZone | ZoneDigitaloceanZone | ZoneAwsRoute53 | ZoneGoogleDns | ZoneAzureDns | ZoneExternalZone
"""Existing DNS zone and the information needed to locate it at its provider."""

type _ZoneCloudflareZoneCloudflareZone = CloudflareZone
ZoneCloudflareZone = TypedDict("ZoneCloudflareZone", {"cloudflare.zone": _ZoneCloudflareZoneCloudflareZone})
"""Cloudflare zone located by exact domain and optional account."""

type _ZoneDigitaloceanZoneDigitaloceanZone = DigitaloceanZone
ZoneDigitaloceanZone = TypedDict("ZoneDigitaloceanZone", {"digitalocean.zone": _ZoneDigitaloceanZoneDigitaloceanZone})
"""DigitalOcean DNS zone in the account selected by the credentials."""

type _ZoneAwsRoute53AwsRoute53 = Route53Zone
ZoneAwsRoute53 = TypedDict("ZoneAwsRoute53", {"aws.route53": _ZoneAwsRoute53AwsRoute53})
"""Amazon Route 53 hosted zone located by its hosted zone ID."""

type _ZoneGoogleDnsGoogleDns = GoogleDnsZone
ZoneGoogleDns = TypedDict("ZoneGoogleDns", {"google.dns": _ZoneGoogleDnsGoogleDns})
"""A Cloud DNS managed zone in its Google Cloud project."""

type _ZoneAzureDnsAzureDns = AzureDnsZone
ZoneAzureDns = TypedDict("ZoneAzureDns", {"azure.dns": _ZoneAzureDnsAzureDns})
"""A public Azure DNS zone in its subscription and resource group."""

class ZoneExternalZone(TypedDict):
    """Domain managed outside the engine. DNS records are observed through DNS queries."""

    externalZone: ZoneExternalZoneFields

class ZoneExternalZoneFields(TypedDict):
    id: ZoneId
    """Zone domain, serialized as `zone:<domain>`."""

def acme(email: str, /, *, directory: Endpoint | None | EllipsisType = ...) -> Acme:
    return zirbana._values.written({"email": email, **({"directory": directory} if not (isinstance(directory, EllipsisType)) else {})})

def allocate_address(family: AddressFamily, /) -> AddressSourceAllocateAddress:
    return zirbana._values.written({"allocateAddress": {"family": family}})

def adopt_address(id: str, /) -> AddressSourceAdoptAddress:
    return zirbana._values.written({"adoptAddress": {"id": id}})

class AppProcesses(App):
    processes: ReadOnly[Mapping[str, zirbana._values.Row[ProcessReference]]]

@overload
def app(name: str, source: Source, /, *, processes: Mapping[str, Process], resources: Mapping[str, Request | zirbana._values.Row[ProcessReference] | App] | None = None, settings: Mapping[str, Setting] | None = None) -> AppProcesses:
    ...
@overload
def app(name: str, source: Source, /, *, processes: Mapping[str, Process] | None = None, resources: Mapping[str, Request | zirbana._values.Row[ProcessReference] | App] | None = None, settings: Mapping[str, Setting] | None = None) -> App:
    ...
def app(name: str, source: Source, /, *, processes: Mapping[str, Process] | None = None, resources: Mapping[str, Request | zirbana._values.Row[ProcessReference] | App] | None = None, settings: Mapping[str, Setting] | None = None) -> App:
    """Deployable application with a source, processes, resource requests, and settings.

    Args:
        name: Unique app name within the backend. The serialized ID starts with `app:`.
        source: Application build input, static files, or prebuilt image.
        processes: Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process.
        resources: Resource and process requests keyed by the names the app uses to access them.
        settings: Application settings keyed by name. Plain values can be overridden per environment.
    """
    return zirbana._values.written({"id": AppId(zirbana._values.named("app", name, "app", "name")), "source": source, **({"processes": cast(Mapping[str, zirbana._values.Row[ProcessReference]], zirbana._values.attach(zirbana._values.keyed(processes, resources, [[None, "once", "seed", "database"]]), lambda key: {"app": AppId(zirbana._values.named("app", name, "app", "name")), "process": key}, "app", "processes"))} if not (processes is None) else {}), **({"resources": zirbana._values.keyed(zirbana._values.project(resources), resources, [[None, "stream", "from"], [None, "queue", "database"], [None, "queue", "from"], [None, "receive", "database"]])} if not (resources is None) else {}), **({"settings": settings} if not (settings is None) else {})}, target=("processes", {"app": AppId(zirbana._values.named("app", name, "app", "name")), "process": "web"}))

def disk(name: str, scope: Machine, source: DiskSource, /, *, attachment: DiskAttachment | None | EllipsisType = ..., credential: str | None | EllipsisType = ..., placement: DiskPlacement | None | EllipsisType = ...) -> AssetDisk:
    return zirbana._values.written({"disk": {"name": name, "scope": cast(MachineId, zirbana._values.refer(scope, zirbana._values.Accepted(kinds=("machine",)), "disk", "scope")), "source": source, **({"attachment": attachment} if not (isinstance(attachment, EllipsisType)) else {}), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"placement": placement} if not (isinstance(placement, EllipsisType)) else {})}})

def disk_snapshot(name: str, source: SnapshotSource, /) -> AssetDiskSnapshot:
    return zirbana._values.written({"diskSnapshot": {"name": name, "source": source}})

def reserved_address(name: str, scope: Machine, source: AddressSource, /, *, attachment: AddressAttachment | None | EllipsisType = ..., credential: str | None | EllipsisType = ..., resource_group: str | None | EllipsisType = ...) -> AssetReservedAddress:
    return zirbana._values.written({"reservedAddress": {"name": name, "scope": cast(MachineId, zirbana._values.refer(scope, zirbana._values.Accepted(kinds=("machine",)), "reserved_address", "scope")), "source": source, **({"attachment": attachment} if not (isinstance(attachment, EllipsisType)) else {}), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"resourceGroup": resource_group} if not (isinstance(resource_group, EllipsisType)) else {})}})

def machine_image(name: str, machine: Machine, /) -> AssetMachineImage:
    return zirbana._values.written({"machineImage": {"name": name, "machine": cast(MachineId, zirbana._values.refer(machine, zirbana._values.Accepted(kinds=("machine",)), "machine_image", "machine"))}})

def node(folder: str, /, *, build: MutableSequence[str] | tuple[str, ...] | None | EllipsisType = ..., cache: MutableSequence[str] | tuple[str, ...] | None = None, env: Mapping[str, str] | None = None) -> BaseNode:
    """A package folder of a pnpm workspace.

    Args:
        folder: Package directory relative to the repository root.
        build: Custom build command run after installing workspace dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment variables mapped to plain app settings by setting key.
    """
    return zirbana._values.written({"node": {"folder": folder, **({"build": build} if not (isinstance(build, EllipsisType)) else {}), **({"cache": cache} if not (cache is None) else {}), **({"env": env} if not (env is None) else {})}})

def python(folder: str, /, *, build: MutableSequence[str] | tuple[str, ...] | None | EllipsisType = ..., cache: MutableSequence[str] | tuple[str, ...] | None = None, env: Mapping[str, str] | None = None) -> BasePython:
    """A project folder of a uv workspace.

    Args:
        folder: Package directory relative to the repository root.
        build: Custom build command run after installing workspace dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment variables mapped to plain app settings by setting key.
    """
    return zirbana._values.written({"python": {"folder": folder, **({"build": build} if not (isinstance(build, EllipsisType)) else {}), **({"cache": cache} if not (cache is None) else {}), **({"env": env} if not (env is None) else {})}})

def dotnet(project: str, /, *, build: MutableSequence[str] | tuple[str, ...] | None | EllipsisType = ..., cache: MutableSequence[str] | tuple[str, ...] | None = None, env: Mapping[str, str] | None = None) -> BaseDotnet:
    """A .NET project file.

    Args:
        project: Project file path relative to the repository root.
        build: Custom build command run after restore. Replaces `dotnet publish`.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment variables mapped to plain app settings by setting key.
    """
    return zirbana._values.written({"dotnet": {"project": project, **({"build": build} if not (isinstance(build, EllipsisType)) else {}), **({"cache": cache} if not (cache is None) else {}), **({"env": env} if not (env is None) else {})}})

def rust(folder: str, /, *, bin: str | None | EllipsisType = ..., build: MutableSequence[str] | tuple[str, ...] | None | EllipsisType = ..., cache: MutableSequence[str] | tuple[str, ...] | None = None, env: Mapping[str, str] | None = None) -> BaseRust:
    """A crate folder of a Cargo workspace.

    Args:
        folder: Crate directory relative to the repository root.
        bin: Name of the executable to run in the image.
        build: Custom build command run after fetching dependencies. Replaces the default binary build.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment variables mapped to plain app settings by setting key.
    """
    return zirbana._values.written({"rust": {"folder": folder, **({"bin": bin} if not (isinstance(bin, EllipsisType)) else {}), **({"build": build} if not (isinstance(build, EllipsisType)) else {}), **({"cache": cache} if not (cache is None) else {}), **({"env": env} if not (env is None) else {})}})

def file(file: str, /) -> BinaryFile:
    """Upload an executable from the specified file path."""
    return zirbana._values.written({"file": file})

def s3_compatible(bucket: str, /, *, credential: str | None | EllipsisType = ..., endpoint: Endpoint, region: str) -> BucketS3Compatible:
    """Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`.

    Args:
        credential: Credential variable prefix for the S3-compatible store.
    """
    return zirbana._values.written({"s3.compatible": {"bucket": bucket, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "endpoint": endpoint, "region": region}})

def ssh(*, host: str, port: int | None = None, user: UserName | None = None) -> CapacitySsh:
    """Existing machine reached over SSH.

    Args:
        host: Hostname or IP address of the SSH server.
        port: SSH port. Defaults to 22.
        user: SSH username. Defaults to `root`.
    """
    return zirbana._values.written({"ssh": {"host": host, **({"port": port} if not (port is None) else {}), **({"user": user} if not (user is None) else {})}})

def container(name: str, /, *, command: MutableSequence[str] | tuple[str, ...] | None | EllipsisType = ..., env: Mapping[str, str] | None = None, image: str, keep: Keep | None = None, lifetime: Lifetime | None = None, logs: Logs | None = None, port: int | None | EllipsisType = ...) -> Container:
    """Standalone Docker container with its own lifetime and restart policy.

    Args:
        name: Unique container name within its environment. The serialized ID starts with `container:`.
        command: Command arguments replacing the image's default command. The image entry point still runs.
        env: Environment variables passed to the container.
        image: Container image reference.
        keep: Startup, restart, readiness, and shutdown settings.
        lifetime: Container removal policy. Defaults to `stable`.
        logs: Rotation policy for Docker's `json-file` logging driver.
        port: Listening port used by routes and readiness probes that omit a port.
    """
    return zirbana._values.written({"id": ContainerId(zirbana._values.named("container", name, "container", "name")), **({"command": command} if not (isinstance(command, EllipsisType)) else {}), **({"env": env} if not (env is None) else {}), "image": image, **({"keep": keep} if not (keep is None) else {}), **({"lifetime": lifetime} if not (lifetime is None) else {}), **({"logs": logs} if not (logs is None) else {}), **({"port": port} if not (isinstance(port, EllipsisType)) else {})})

def daemon(name: str, /, *, after: Sequence[Daemon] | None = None, binary: Binary | None = None, command: MutableSequence[str] | tuple[str, ...], cwd: WorkingDirectory | None | EllipsisType = ..., env: Mapping[str, str] | None = None, keep: Keep | None = None, limits: Limits | None = None, logs: Logs | None = None, scope: Scope | None | EllipsisType = ..., user: UserName | None | EllipsisType = ...) -> Daemon:
    """Native service managed by launchd on macOS or systemd on Linux.

    Args:
        name: Unique daemon name within its environment. The serialized ID starts with `daemon:`.
        after: Daemons that must start before this one.
        binary: Executable source. Defaults to a program already installed on the host.
        command: Executable and command arguments.
        cwd: Working directory. Defaults to the engine directory for the service's scope.
        env: Process environment. The default `PATH` is used unless overridden here.
        keep: Startup, restart, readiness, and shutdown settings.
        limits: Resource limits for the daemon.
        logs: File limits for launchd on macOS. Omit on Linux, where the journal controls retention.
        scope: Service manager scope. Defaults to the user scope locally and system scope in named environments.
        user: Username for a system service. Defaults to `root`.
    """
    return zirbana._values.written({"id": DaemonId(zirbana._values.named("daemon", name, "daemon", "name")), **({"after": cast(Sequence[DaemonId], zirbana._values.refer(after, zirbana._values.Accepted(each=zirbana._values.Accepted(kinds=("daemon",))), "daemon", "after"))} if not (after is None) else {}), **({"binary": binary} if not (binary is None) else {}), "command": command, **({"cwd": cwd} if not (isinstance(cwd, EllipsisType)) else {}), **({"env": env} if not (env is None) else {}), **({"keep": keep} if not (keep is None) else {}), **({"limits": limits} if not (limits is None) else {}), **({"logs": logs} if not (logs is None) else {}), **({"scope": scope} if not (isinstance(scope, EllipsisType)) else {}), **({"user": user} if not (isinstance(user, EllipsisType)) else {})})

def new_disk(size: Size, /) -> DiskSourceNewDisk:
    return zirbana._values.written({"newDisk": {"size": size}})

def adopt_disk(id: str, /, *, size: Size | None | EllipsisType = ...) -> DiskSourceAdoptDisk:
    return zirbana._values.written({"adoptDisk": {"id": id, **({"size": size} if not (isinstance(size, EllipsisType)) else {})}})

def restore_disk(snapshot: str, size: Size, /) -> DiskSourceRestoreDisk:
    return zirbana._values.written({"restoreDisk": {"snapshot": snapshot, "size": size}})

def backend(backend: str, /, *declarations: App | Environment | Local, delivery: github.Delivery | None | EllipsisType = ..., hosted: Sequence[HostedService] | None = None, network: Network | None | EllipsisType = ..., state: Bucket | None | EllipsisType = ..., telemetry: Telemetry | None | EllipsisType = ..., timeout: Duration | None | EllipsisType = ...) -> Document:
    """Backend definition containing apps, environments, and defaults shared across deployments.

    Args:
        backend: Backend name used to identify its deployments and resources.
        delivery: How a code host promotes revisions and manages previews for this backend.
        hosted: Default hosted services by resource category. Named environments can override individual categories.
        network: Private connectivity shared across machines and CI.
        state: Existing dedicated bucket for remote state. It must support conditional object writes and be separate from the backup bucket.
        telemetry: Default OpenTelemetry export destination for application processes.
        timeout: Maximum duration of an engine operation, measured from command start. Omit to use the caller's deadlines and cancellation.
    """
    return zirbana._values.written({**zirbana._values.compose(declarations, {"app": "apps", "environment": "environments", "local": "local"}, "backend"), "backend": backend, **({"delivery": delivery} if not (isinstance(delivery, EllipsisType)) else {}), **({"hosted": hosted} if not (hosted is None) else {}), **({"network": network} if not (isinstance(network, EllipsisType)) else {}), "schema": "0.0.0", **({"state": state} if not (isinstance(state, EllipsisType)) else {}), **({"telemetry": telemetry} if not (isinstance(telemetry, EllipsisType)) else {}), **({"timeout": timeout} if not (isinstance(timeout, EllipsisType)) else {})}, zirbana._values.Declared)

def environment(name: str, /, *declarations: Container | Daemon | Instance | Machine, apps: Sequence[App] | None | EllipsisType = ..., backup: Bucket | None | EllipsisType = ..., backup_policy: BackupPolicy | None | EllipsisType = ..., hosted: Sequence[HostedService] | None = None, ingress: Ingress | None | EllipsisType = ..., label: str | None | EllipsisType = ..., machine_assets: Sequence[Asset] | None = None, networks: Sequence[VirtualNetwork] | None = None, place: Sequence[Place] | None = None, postgres: Mapping[str, PostgresSetting] | None = None, prometheus: Sequence[Scrape] | None = None, retire_machines: Sequence[RetireMachine] | None = None, routes: Sequence[Route] | None = None, scheduling: Scheduling | None = None, secret_config: str | None | EllipsisType = ..., self_hosted: Sequence[SelfHostedService] | None = None, settings: Sequence[Override] | None = None, telemetry: Telemetry | None | EllipsisType = ..., window: Window | None | EllipsisType = ..., zone: Zone | None | EllipsisType = ...) -> Environment:
    """Deployment environment with its own machines, services, application settings, and routes.

    Args:
        name: Environment name. The serialized ID starts with `environment:`. `local` is reserved for development.
        apps: Nonempty list of apps to run in this environment. Omit to run every app in the backend.
        backup: Existing bucket for database recovery copies. Required when `backupPolicy` is set.
        backup_policy: Scheduled backup frequency and retained copies.
        hosted: Hosted service overrides by resource category. Categories omitted here inherit the backend defaults.
        ingress: Stable entry point for routes in this environment.
        label: Label added to route subdomains so environments can share a DNS zone.
        machine_assets: Disks, snapshots, addresses, and images owned independently of any machine.
        networks: Private address spaces, subnet membership and static routes. Each network has its own routing table.
        place: Explicit workload and service placement rules. Omit a rule to let the engine choose placement.
        postgres: Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default.
        prometheus: Prometheus endpoints to scrape while observing the environment.
        retire_machines: Recorded machines to retire explicitly. Removing a machine from `machines` leaves it in place.
        routes: Explicit hostname and path mappings for app processes, containers, and identity endpoints.
        scheduling: Scheduling mode. The current engine supports `machine`, which runs workloads on Docker Engine.
        secret_config: Secrets configuration name. Defaults to the environment name.
        self_hosted: Overrides for default self-hosted service implementations.
        settings: Plain setting overrides, grouped by app. Secret settings come from the secret store.
        telemetry: Override the telemetry collector for this environment.
        window: UTC maintenance window for operations that pause writes.
        zone: Default DNS zone for routes that omit their own zone.
    """
    return zirbana._values.written({**zirbana._values.compose(declarations, {"container": "containers", "daemon": "daemons", "instance": "instances", "machine": "machines"}, "environment"), "id": EnvironmentId(zirbana._values.named("environment", name, "environment", "name")), **({"apps": None if apps is None else cast(Sequence[AppId], zirbana._values.refer(apps, zirbana._values.Accepted(each=zirbana._values.Accepted(kinds=("app",))), "environment", "apps"))} if not (isinstance(apps, EllipsisType)) else {}), **({"backup": backup} if not (isinstance(backup, EllipsisType)) else {}), **({"backupPolicy": backup_policy} if not (isinstance(backup_policy, EllipsisType)) else {}), **({"hosted": hosted} if not (hosted is None) else {}), **({"ingress": ingress} if not (isinstance(ingress, EllipsisType)) else {}), **({"label": label} if not (isinstance(label, EllipsisType)) else {}), **({"machineAssets": machine_assets} if not (machine_assets is None) else {}), **({"networks": networks} if not (networks is None) else {}), **({"place": place} if not (place is None) else {}), **({"postgres": postgres} if not (postgres is None) else {}), **({"prometheus": prometheus} if not (prometheus is None) else {}), **({"retireMachines": retire_machines} if not (retire_machines is None) else {}), **({"routes": routes} if not (routes is None) else {}), **({"scheduling": scheduling} if not (scheduling is None) else {}), **({"secretConfig": secret_config} if not (isinstance(secret_config, EllipsisType)) else {}), **({"selfHosted": self_hosted} if not (self_hosted is None) else {}), **({"settings": settings} if not (settings is None) else {}), **({"telemetry": telemetry} if not (isinstance(telemetry, EllipsisType)) else {}), **({"window": window} if not (isinstance(window, EllipsisType)) else {}), **({"zone": zone} if not (isinstance(zone, EllipsisType)) else {})})

def otlp(endpoint: Endpoint, /, *, protocol: OtlpProtocol | None | EllipsisType = ...) -> Exporter:
    return zirbana._values.written({"endpoint": endpoint, **({"protocol": protocol} if not (isinstance(protocol, EllipsisType)) else {})})

def ingress(machine: Machine, /, *, addresses: MutableSequence[str] | tuple[str, ...] | None = None, certificates: Acme | None | EllipsisType = ..., ttl: int | None | EllipsisType = ...) -> Ingress:
    return zirbana._values.written({"machine": cast(MachineId, zirbana._values.refer(machine, zirbana._values.Accepted(kinds=("machine",)), "ingress", "machine")), **({"addresses": addresses} if not (addresses is None) else {}), **({"certificates": certificates} if not (isinstance(certificates, EllipsisType)) else {}), **({"ttl": ttl} if not (isinstance(ttl, EllipsisType)) else {})})

def instance(service: Callable[..., RequestPostgres] | Callable[..., RequestBucket] | Callable[..., Literal["cache"]] | Callable[..., Literal["kv"]] | Callable[..., RequestStream] | Callable[..., RequestIdentity], name: str, /, *, major: int | None | EllipsisType = ..., move: Move | None | EllipsisType = ..., serves: Sequence[InstanceServesItemQueue | App] | None | EllipsisType = ...) -> Instance:
    """Named service instance. Assign resources to it with `serves` and select its location with a placement rule.

    Args:
        service: Resource category this instance serves, such as `postgres` or `bucket`.
        name: Unique instance name within its environment. The serialized ID starts with `instance:`.
        major: Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider.
        move: Data-transfer method when changing the instance's machine or provider. Available only in named environments.
        serves: Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. Named queues with their own database can be assigned to PostgreSQL.
    """
    return zirbana._values.written({"service": cast(ResourceKind, zirbana._values.refer(service, zirbana._values.Accepted(builders=((postgres, "postgres"), (bucket, "bucket"), (cache, "cache"), (kv, "kv"), (stream, "stream"), (identity, "identity"))), "instance", "service")), "id": InstanceId(zirbana._values.named("instance", name, "instance", "name")), **({"major": major} if not (isinstance(major, EllipsisType)) else {}), **({"move": move} if not (isinstance(move, EllipsisType)) else {}), **({"serves": None if serves is None else cast(Sequence[InstanceServesItemQueue | AppId], zirbana._values.refer(serves, zirbana._values.Accepted(each=zirbana._values.Accepted(kinds=("app",), tags=("queue",))), "instance", "serves"))} if not (isinstance(serves, EllipsisType)) else {})})

def ephemeral() -> Literal["ephemeral"]:
    """Remove when the container stops or the last session connection closes."""
    return "ephemeral"

def expiring(time: Duration, /, *, renew: Renew | None | EllipsisType = ...) -> LifetimeExpiring:
    """Remove when the lifetime expires. The renewal rule can extend it.

    Args:
        time: Lifetime before automatic removal.
        renew: Event that renews the container's lifetime.
    """
    return zirbana._values.written({"expiring": {"time": time, **({"renew": renew} if not (isinstance(renew, EllipsisType)) else {})}})

def stable() -> Literal["stable"]:
    """Keep until explicitly removed."""
    return "stable"

def local(*declarations: Container | Daemon | Instance, docker: Docker | None = None, postgres: Mapping[str, PostgresSetting] | None = None, self_hosted: Sequence[SelfHostedService] | None = None) -> Local:
    """Development configuration for the computer running the engine.

    Args:
        docker: Docker startup and macOS Linux guest settings.
        postgres: Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default.
        self_hosted: Overrides for default self-hosted service implementations on the development computer.
    """
    return zirbana._values.written({**zirbana._values.compose(declarations, {"container": "containers", "daemon": "daemons", "instance": "instances"}, "local"), **({"docker": docker} if not (docker is None) else {}), **({"postgres": postgres} if not (postgres is None) else {}), **({"selfHosted": self_hosted} if not (self_hosted is None) else {})}, declaration="local")

def machine(name: str, capacity: Capacity, /, *, connection: MachineConnection | None = None, server: Server | None | EllipsisType = ...) -> Machine:
    """Machine available for deployment in an environment.

    Args:
        name: Unique machine name within the backend. The serialized ID starts with `machine:`.
        capacity: Provider offering or existing machine reached over SSH.
        connection: SSH authentication, host verification, routing, and connection settings.
        server: Provider server to create or use. Without this field, provider capacity describes an offering for planning only.
    """
    return zirbana._values.written({"id": MachineId(zirbana._values.named("machine", name, "machine", "name")), "capacity": capacity, **({"connection": connection} if not (connection is None) else {}), **({"server": server} if not (isinstance(server, EllipsisType)) else {})})

def nat(*, address: str | None | EllipsisType = ..., existing: str | None | EllipsisType = ..., size: int | None | EllipsisType = ..., uplink: Ipv4Net | None | EllipsisType = ...) -> Nat:
    return zirbana._values.written({**({"address": address} if not (isinstance(address, EllipsisType)) else {}), **({"existing": existing} if not (isinstance(existing, EllipsisType)) else {}), **({"size": size} if not (isinstance(size, EllipsisType)) else {}), **({"uplink": uplink} if not (isinstance(uplink, EllipsisType)) else {})})

def override(app: App, values: Mapping[str, str], /) -> Override:
    """Overrides for one app's plain settings in an environment.

    Args:
        app: App receiving the overrides.
        values: Replacement values keyed by the app's declared setting names.
    """
    return zirbana._values.written({"app": cast(AppId, zirbana._values.refer(app, zirbana._values.Accepted(kinds=("app",)), "override", "app")), "values": values})

def place(workload: zirbana._values.Row[ProcessReference] | App | Container | Daemon | Instance | Callable[..., RequestPostgres] | Callable[..., RequestBucket] | Callable[..., Literal["cache"]] | Callable[..., Literal["kv"]] | Callable[..., RequestStream] | Callable[..., RequestIdentity], /, *, on: Machine | Sequence[Machine] | HostedService | None | EllipsisType = ..., replicas: int | None | EllipsisType = ...) -> Place:
    """Placement rule for a workload or service instance, including its eligible destinations and replica count.

    Args:
        workload: Process, container, daemon, named instance, or resource category to place.
        on: Eligible machines or a hosted service in the same category. Omit to use the configured hosted service or all machines in the environment.
        replicas: Total copies of a continuous process. Omit to run one per eligible machine. Other workloads support one copy. Hosted services manage their own replicas.
    """
    return zirbana._values.written({"workload": cast(ProcessReference | ContainerId | DaemonId | InstanceId | ResourceKind, zirbana._values.refer(workload, zirbana._values.Accepted(kinds=("container", "daemon", "instance"), rows=True, builders=((postgres, "postgres"), (bucket, "bucket"), (cache, "cache"), (kv, "kv"), (stream, "stream"), (identity, "identity"))), "place", "workload")), **({"on": None if on is None else cast(MachineId | Sequence[MachineId] | HostedService, zirbana._values.refer(on, zirbana._values.Accepted(kinds=("machine",), words=("cloudflare.r2", "doppler.project"), tags=("aws.rds", "azure.flexibleServer", "google.cloudSql", "digitalocean.postgres", "aws.objectStorage", "digitalocean.spaces"), each=zirbana._values.Accepted(kinds=("machine",))), "place", "on"))} if not (isinstance(on, EllipsisType)) else {}), **({"replicas": replicas} if not (isinstance(replicas, EllipsisType)) else {})})

def postgres(*, extensions: Sequence[Extension] | None = None, limits: PostgresLimits | None = None, queries: str | None | EllipsisType = ..., settings: Mapping[str, PostgresSetting] | None = None, structure: str | Structure | None | EllipsisType = ...) -> RequestPostgres:
    """A PostgreSQL database.

    Args:
        extensions: PostgreSQL extensions to install. List each extension once.
        limits: Limits for this database's use of its PostgreSQL server.
        queries: Folder of named SQL statements relative to the Node or Python app. Generation describes them in an isolated PostgreSQL database.
        settings: Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration.
        structure: Desired schema, specified by a SQL folder path or a schema configuration with allowed changes.
    """
    return zirbana._values.written({"postgres": {**({"extensions": extensions} if not (extensions is None) else {}), **({"limits": limits} if not (limits is None) else {}), **({"queries": queries} if not (isinstance(queries, EllipsisType)) else {}), **({"settings": settings} if not (settings is None) else {}), **({"structure": structure} if not (isinstance(structure, EllipsisType)) else {})}})

def bucket(name: str | None = None, /, *, expire: Days | None | EllipsisType = ..., lock: bool | None = None, public: bool | None = None) -> RequestBucket:
    """Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app.

    Args:
        name: Shared bucket name. Omit to create a bucket private to the app.
        expire: Expire objects after this many whole days. Omit to keep objects until deleted.
        lock: Prevent app credentials from deleting or replacing stored objects. Defaults to `false`.
        public: Allow unauthenticated object reads. Listing and writes still require credentials. Defaults to `false`.
    """
    return zirbana._values.written({"bucket": {**({"name": name} if not (name is None) else {}), **({"expire": expire} if not (isinstance(expire, EllipsisType)) else {}), **({"lock": lock} if not (lock is None) else {}), **({"public": public} if not (public is None) else {})}})

def cache() -> Literal["cache"]:
    """Cache with isolated keys and pub/sub channels. The server can evict cached keys."""
    return "cache"

def kv() -> Literal["kv"]:
    """Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired."""
    return "kv"

def stream(*, from_: str | RequestPostgres | None = None, partition: int | None = None, retention: Duration | None = None, size: Size | None = None) -> RequestStream:
    """Append-only event stream with configurable retention.

    Args:
        from_: PostgreSQL request for transactional publishing through its outbox. Omit to use the app's sole PostgreSQL request when one exists.
        partition: Entries per partition. Retention removes whole partitions. Defaults to 200,000.
        retention: Retention for unread entries. Defaults to 7 days.
        size: Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit.
    """
    return zirbana._values.written({"stream": {**({"from": from_} if not (from_ is None) else {}), **({"partition": partition} if not (partition is None) else {}), **({"retention": retention} if not (retention is None) else {}), **({"size": size} if not (size is None) else {})}})

class RequestQueueName(RequestQueue):
    queue: ReadOnly[QueueName]

@overload
def queue() -> Literal["queue"]:
    """A queue its app alone holds, kept at its default retention."""
@overload
def queue(name: str, /, *, from_: str | RequestPostgres | None = None, retention: Duration | None = None) -> RequestQueueName:
    ...
@overload
def queue(*, database: str | RequestPostgres, retention: Duration | None = None) -> RequestQueue:
    ...
@overload
def queue(*, database: str | RequestPostgres | None = None, retention: Duration) -> RequestQueue:
    ...
@overload
def queue(*, database: str | RequestPostgres | None = None, retention: Duration | None = None) -> Literal["queue"] | RequestQueue:
    ...
def queue(name: str | None = None, /, *, database: str | RequestPostgres | None = None, from_: str | RequestPostgres | None = None, retention: Duration | None = None) -> Literal["queue"] | RequestQueue:
    """Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs.

    Args:
        name: Name shared by sending and receiving apps. Omit for an app-private queue.
        database: PostgreSQL request used by a private queue. For a named queue, configure the receiving database on `receive`.
        from_: PostgreSQL request for transactional sending. Specify it when the sending app has more than one PostgreSQL request. The receiver chooses its database separately.
        retention: Retention of completed and dead-letter jobs. Defaults to 7 days.
    """
    return zirbana._values.written("queue" if name is None and database is None and from_ is None and retention is None else {"queue": {**({"name": name} if not (name is None) else {}), **({"database": database} if not (database is None) else {}), **({"from": from_} if not (from_ is None) else {}), **({"retention": retention} if not (retention is None) else {})}})

def receive(queue: ReceiveQueue, /, *, database: str | RequestPostgres | None | EllipsisType = ...) -> RequestReceive:
    """Receive and process jobs from a named queue. Exactly one app can receive from each named queue.

    Args:
        queue: Named queue this app receives from.
        database: This app's PostgreSQL request for processing jobs. Specify it when the app has more than one PostgreSQL request.
    """
    return zirbana._values.written({"receive": {"queue": zirbana._values.shared(queue, "queue", "from"), **({"database": database} if not (isinstance(database, EllipsisType)) else {})}})

def identity(*, callback: str | None | EllipsisType = ..., native: MutableSequence[Redirect] | tuple[Redirect, ...] | None = None) -> RequestIdentity:
    """Request sign-in for an app or native client. Identity provider deployment is unavailable.

    Args:
        callback: Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE.
        native: Redirect URIs for an optional separate native client.
    """
    return zirbana._values.written({"identity": {**({"callback": callback} if not (isinstance(callback, EllipsisType)) else {}), **({"native": native} if not (native is None) else {})}})

def retire_machine(machine: Machine, capacity: Capacity, provider_id: str, /, *, storage: StorageDisposition | None = None) -> RetireMachine:
    return zirbana._values.written({"machine": cast(MachineId, zirbana._values.refer(machine, zirbana._values.Accepted(kinds=("machine",)), "retire_machine", "machine")), "capacity": capacity, "providerId": provider_id, **({"storage": storage} if not (storage is None) else {})})

def route(target: zirbana._values.Row[ProcessReference] | App | Container | Callable[..., RequestIdentity], /, *, edge: cloudflare.Edge | None | EllipsisType = ..., path: str | None | EllipsisType = ..., subdomain: str | None | EllipsisType = ..., timeout: Duration | None | EllipsisType = ..., visibility: Visibility | None = None, zone: Zone | None | EllipsisType = ...) -> Route:
    """Map a hostname and path to an app process, container, or identity endpoint.

    Args:
        target: Process, container, or identity endpoint that receives matching requests.
        path: URL path prefix that matches the path and its descendants. Defaults to `/`.
        subdomain: Subdomain within the DNS zone. Defaults to the zone apex for workloads and `auth` for identity.
        timeout: Time the reverse proxy waits for an upstream response. Omit to use the proxy's default.
        zone: DNS zone override for this route. Defaults to the environment's zone.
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

def redis() -> Literal["redis"]:
    """Use Redis for cache and durable key-value storage."""
    return "redis"

def rustfs() -> Literal["rustfs"]:
    """RustFS object storage. Self-hosted deployment with RustFS is unavailable."""
    return "rustfs"

def existing(id: str, /, *, policy: ExistingPolicy | None = None, port: int | None = None, private: bool | None = None, user: UserName | None = None) -> ServerExisting:
    return zirbana._values.written({"existing": {"id": id, **({"policy": policy} if not (policy is None) else {}), **({"port": port} if not (port is None) else {}), **({"private": private} if not (private is None) else {}), **({"user": user} if not (user is None) else {})}})

def secret() -> SettingSecret:
    """Value resolved from the environment's secret store."""
    return zirbana._values.written({"secret": {}})

def copy_disk(disk: str, /) -> SnapshotSourceCopyDisk:
    return zirbana._values.written({"copyDisk": {"disk": disk}})

def adopt_snapshot(scope: Machine, id: str, /, *, credential: str | None | EllipsisType = ...) -> SnapshotSourceAdoptSnapshot:
    return zirbana._values.written({"adoptSnapshot": {"scope": cast(MachineId, zirbana._values.refer(scope, zirbana._values.Accepted(kinds=("machine",)), "adopt_snapshot", "scope")), "id": id, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {})}})

def files(folder: str, from_: Base | None | EllipsisType = ..., /) -> SourceFiles:
    """Static files served directly or produced by an app build.

    Args:
        folder: Directory to serve, relative to the repository root or the project built by `from`.
        from_: Source project that builds the files to serve.
    """
    return zirbana._values.written({"files": {"folder": folder, **({"from": from_} if not (isinstance(from_, EllipsisType)) else {})}})

def image(reference: str, /) -> SourceImage:
    """Existing container image pinned by digest.

    Args:
        reference: Container image reference pinned by digest.
    """
    return zirbana._values.written({"image": {"reference": reference}})

def ssh_agent(*, key: str | None | EllipsisType = ..., socket: str | None | EllipsisType = ...) -> SshIdentitySshAgent:
    """Authenticate through a local SSH agent.

    Args:
        key: OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent.
        socket: SSH agent socket path. Defaults to `SSH_AUTH_SOCK`.
    """
    return zirbana._values.written({"sshAgent": {**({"key": key} if not (isinstance(key, EllipsisType)) else {}), **({"socket": socket} if not (isinstance(socket, EllipsisType)) else {})}})

def ssh_certificate(certificate: str, /) -> SshIdentitySshCertificate:
    """OpenSSH user certificate for the private key stored under the machine name.

    Args:
        certificate: Contents of the OpenSSH user certificate file, usually named `-cert.pub`.
    """
    return zirbana._values.written({"sshCertificate": {"certificate": certificate}})

def static_route(to: IpNet, via: Machine, /) -> StaticRoute:
    return zirbana._values.written({"to": to, "via": cast(MachineId, zirbana._values.refer(via, zirbana._values.Accepted(kinds=("machine",)), "static_route", "via"))})

def subnet(cidr: IpNet, /, *, existing: str | None | EllipsisType = ..., location: str | None | EllipsisType = ..., machines: Sequence[Machine] | None = None, nat: Nat | None | EllipsisType = ..., routes: Sequence[StaticRoute] | None = None) -> Subnet:
    return zirbana._values.written({"cidr": cidr, **({"existing": existing} if not (isinstance(existing, EllipsisType)) else {}), **({"location": location} if not (isinstance(location, EllipsisType)) else {}), **({"machines": cast(Sequence[MachineId], zirbana._values.refer(machines, zirbana._values.Accepted(each=zirbana._values.Accepted(kinds=("machine",))), "subnet", "machines"))} if not (machines is None) else {}), **({"nat": nat} if not (isinstance(nat, EllipsisType)) else {}), **({"routes": routes} if not (routes is None) else {})})

def telemetry(endpoint: Endpoint, /, *, logs: Exporter | None | EllipsisType = ..., metrics: Exporter | None | EllipsisType = ..., protocol: OtlpProtocol | None | EllipsisType = ..., request: Size | None | EllipsisType = ..., response: Size | None | EllipsisType = ..., traces: Exporter | None | EllipsisType = ...) -> Telemetry:
    return zirbana._values.written({"endpoint": endpoint, **({"logs": logs} if not (isinstance(logs, EllipsisType)) else {}), **({"metrics": metrics} if not (isinstance(metrics, EllipsisType)) else {}), **({"protocol": protocol} if not (isinstance(protocol, EllipsisType)) else {}), **({"request": request} if not (isinstance(request, EllipsisType)) else {}), **({"response": response} if not (isinstance(response, EllipsisType)) else {}), **({"traces": traces} if not (isinstance(traces, EllipsisType)) else {})})

def vpc(name: str, blocks: Sequence[IpNet], /, *, operators: Sequence[IpNet] | None = None, peers: MutableSequence[str] | tuple[str, ...] | None = None, provider: NetworkProvider | None | EllipsisType = ..., subnets: Sequence[Subnet] | None = None) -> VirtualNetwork:
    return zirbana._values.written({"name": name, "blocks": blocks, **({"operators": operators} if not (operators is None) else {}), **({"peers": peers} if not (peers is None) else {}), **({"provider": provider} if not (isinstance(provider, EllipsisType)) else {}), **({"subnets": subnets} if not (subnets is None) else {})})

def external_zone(domain: str, /) -> ZoneExternalZone:
    """Domain managed outside the engine. DNS records are observed through DNS queries.

    Args:
        domain: Zone domain, serialized as `zone:<domain>`.
    """
    return zirbana._values.written({"externalZone": {"id": ZoneId(zirbana._values.named("zone", domain, "external_zone", "domain"))}})
