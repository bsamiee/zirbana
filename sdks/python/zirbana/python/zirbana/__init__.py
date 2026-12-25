# --- [DECLARATIONS] ---------------------------------------------------------------------

"""Builders of a definition, and the shapes they return."""

from collections.abc import Mapping, MutableSequence, Sequence
from typing import Literal, NotRequired, TypedDict, cast
from zirbana import aws, azure, backblaze, cloudflare, digitalocean, doppler, github, google, hostinger, incus, netbird, tailscale
import zirbana._values

__all__ = ["AccountBucket", "Acme", "Address", "AddressFamily", "App", "Attempts", "Backend", "BackupSchedule", "Backups", "Base", "BaseDotnet", "BaseNode", "BasePython", "BaseRust", "Binary", "BinaryFile", "Bucket", "Capacity", "CapacityAwsEc2", "CapacityAzureVirtualMachine", "CapacityDigitaloceanDroplet", "CapacityGoogleCompute", "CapacityHostingerVps", "CapacityIncusMachine", "CapacitySsh", "Container", "Crate", "Daemon", "DatabaseUrl", "Days", "Delivery", "DeliveryGithubDelivery", "Disk", "DiskPlacement", "DiskPlacementResourceGroup", "DiskPlacementStoragePool", "DiskSlot", "DiskSlotDevice", "DiskSlotLun", "DiskSnapshot", "Docker", "DockerStart", "Duration", "Edge", "EdgeCloudflareTunnel", "Environment", "Extension", "ExtensionNameVersion", "Files", "HostIdentity", "HostIdentityHostAuthority", "HostIdentityHostKey", "HostedService", "HostedServiceAwsObjectStorage", "HostedServiceAwsRds", "HostedServiceAzureFlexibleServer", "HostedServiceCloudflareObjectStorage", "HostedServiceCloudflareObjectStorageFields", "HostedServiceDigitaloceanPostgres", "HostedServiceDigitaloceanSpaces", "HostedServiceDopplerProject", "HostedServiceDopplerProjectFields", "HostedServiceGoogleCloudSql", "HttpProbe", "Identity", "Image", "ImageRepository", "Ingress", "Instance", "IpNet", "Ipv4Net", "Ipv6Net", "KeySpace", "Lifecycle", "Lifetime", "LifetimeExpiring", "LifetimeExpiringFields", "Limits", "Local", "Logs", "Machine", "MachineConnection", "MachineImage", "Mesh", "MeshNetbirdNetwork", "MeshNetbirdNetworkFields", "MeshTailscaleTailnet", "MeshTailscaleTailnetFields", "Nat", "NetworkProvider", "NetworkProviderAwsVpc", "NetworkProviderAwsVpcFields", "NetworkProviderAzureVirtualNetwork", "NetworkProviderAzureVirtualNetworkFields", "NetworkProviderDigitaloceanVpc", "NetworkProviderDigitaloceanVpcFields", "NetworkProviderGoogleVpc", "NetworkProviderGoogleVpcFields", "ObjectStorage", "Origin", "Otlp", "OtlpProtocol", "Override", "Package", "Place", "Postgres", "PostgresLimits", "PostgresStore", "Process", "ProcessHandle", "ProcessReference", "ProcessRunSeed", "Queue", "Ready", "ReadyExec", "ReadyHttp", "ReadyTcp", "Receive", "Renew", "Replicas", "Request", "RequestBucket", "RequestCache", "RequestIdentity", "RequestKv", "RequestPostgres", "RequestProcess", "RequestQueue", "RequestReceive", "RequestStream", "ReservedAddress", "ResourceKind", "Restart", "RetireMachine", "Route", "S3Compatible", "Scheduling", "SchemaRisk", "Scope", "Scrape", "SelfHostedService", "Setting", "SettingSecret", "SettingSecretFields", "SettingValue", "Signal", "Size", "SnapshotSource", "Source", "SourceFiles", "SourceImage", "Ssh", "SshAlgorithms", "SshIdentity", "SshIdentitySshAgent", "SshIdentitySshAgentFields", "SshIdentitySshCertificate", "SshIdentitySshCertificateFields", "Start", "StaticRoute", "Stop", "StorageDisposition", "Store", "StoreAwsS3", "StoreAzureBlob", "StoreBackblazeB2", "StoreCloudflareR2", "StoreGoogleStorage", "StorePostgresStore", "StoreS3Compatible", "Stream", "Structure", "Subnet", "Supervision", "Telemetry", "Visibility", "Volume", "Vpc", "Zone", "ZoneAwsRoute53", "ZoneAzureDns", "ZoneCloudflareZone", "ZoneDigitaloceanZone", "ZoneExternalZone", "ZoneExternalZoneFields", "ZoneGoogleDns", "acme", "app", "aws", "azure", "backblaze", "backend", "backups", "binary", "bucket", "cache", "cloudflare", "container", "daemon", "digitalocean", "disk", "disk_snapshot", "doppler", "dotnet", "environment", "expiring", "external_zone", "files", "github", "google", "hostinger", "identity", "image", "incus", "ingress", "instance", "kv", "local", "machine", "machine_image", "nat", "netbird", "node", "otlp", "override", "place", "postgres", "postgres_store", "python", "queue", "receive", "reserved_address", "retire_machine", "route", "rust", "s3_compatible", "scrape", "secret", "ssh", "ssh_agent", "ssh_certificate", "static_route", "stream", "subnet", "tailscale", "telemetry", "volume", "vpc"]

class AccountBucket(TypedDict):
    """Existing bucket located by name in the provider account."""

    bucket: str
    """Provider-assigned bucket name."""
    credential: NotRequired[str]
    """Credential variable prefix for the bucket's account."""

class Acme(TypedDict):
    directory: NotRequired[str]
    """The ACME directory URL over HTTPS. Omit it to use the ingress provider's default."""
    email: str
    """Contact address for the ACME account."""

type Address = str
"""Logical address of a declaration or of what an environment records for it, such as `app:shop/database:db` or `network:main/subnet:10.0.1.0/24`."""

type AddressFamily = Literal["ipv4", "ipv6"]

class App(TypedDict):
    """Deployable application with a source, processes, resource requests, and settings."""

    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    id: str
    """Unique app name within the backend other than `pg`. The document writes it as `app:<name>`."""
    processes: NotRequired[Mapping[str, ProcessHandle]]
    """Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    resources: NotRequired[Mapping[str, Request | App | ProcessHandle]]
    """Resource and process requests keyed by the names the app uses to access them."""
    settings: NotRequired[Mapping[str, Setting]]
    """Application settings keyed by name. Plain values can be overridden per environment."""
    source: Source
    """Application build input, static files, or prebuilt image."""

type Attempts = Literal["unlimited"] | int
"""Maximum start attempts. Accepts a positive count or `unlimited`."""

class Backend(TypedDict):
    """Backend definition containing apps, environments, and defaults shared across deployments."""

    apps: NotRequired[Sequence[App]]
    """Apps defined in this backend. Named environments run every app by default."""
    backend: str
    """Backend name used to identify its deployments and resources."""
    delivery: NotRequired[Delivery]
    """How a code host promotes revisions and manages previews for this backend."""
    environments: NotRequired[Sequence[Environment]]
    """Named deployment environments, such as staging and production."""
    hosted: NotRequired[Sequence[HostedService]]
    """Default hosted services by resource category. Named environments can override individual categories."""
    local: NotRequired[Local]
    """Configuration for running the backend on the development computer."""
    network: NotRequired[Mesh]
    """Private connectivity shared across machines and CI."""
    registry: NotRequired[ImageRepository]
    """Repository that receives images built from this definition and the source of each, such as `ghcr.io/acme/shop`. An environment can name its own."""
    schema: str
    """Definition schema version emitted by the SDK."""
    state: NotRequired[Store]
    """Existing dedicated store for remote state. A bucket must support conditional object writes and be separate from the backup bucket."""
    telemetry: NotRequired[Telemetry]
    """Default OpenTelemetry export destination for application processes."""
    timeout: NotRequired[Duration]
    """Maximum duration of an engine operation, measured from command start. Omit to use the caller's deadlines and cancellation."""

class BackupSchedule(TypedDict):
    """An explicit schedule and retention policy for database recovery copies in the selected bucket."""

    every: Duration
    """Time between scheduled backup attempts for one database."""
    keep: int
    """Number of completed recovery copies kept for each database."""

class Backups(TypedDict):
    """Bucket and schedule for database recovery copies."""

    schedule: NotRequired[BackupSchedule]
    """Copies to take while the engine keeps running. Omit to take copies on request."""
    store: Store
    """Existing bucket, separate from the backend's state."""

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

    dotnet: Package

class BaseRust(TypedDict):
    """A crate folder of a Cargo workspace."""

    rust: Crate

type Binary = Literal["present"] | BinaryFile
"""Source of the daemon executable."""

class BinaryFile(TypedDict):
    """Upload an executable from the specified file path."""

    file: str

class Bucket(TypedDict):
    """Object storage bucket with optional sharing, public reads, expiration, and object locks."""

    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    expire: NotRequired[Days]
    """Expire objects after this many whole days. Omit to keep objects until deleted."""
    lock: NotRequired[bool]
    """Prevent app credentials from deleting or replacing stored objects. Defaults to `false`."""
    name: NotRequired[str]
    """Shared bucket name. Omit to create a bucket private to the app."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    public: NotRequired[bool]
    """Allow unauthenticated object reads. Listing and writes still require credentials. Defaults to `false`."""

type Capacity = CapacitySsh | CapacityDigitaloceanDroplet | CapacityAwsEc2 | CapacityAzureVirtualMachine | CapacityGoogleCompute | CapacityHostingerVps | CapacityIncusMachine
"""Server at a provider, or an existing machine reached over SSH."""

class CapacitySsh(TypedDict):
    """Existing machine reached over SSH."""

    ssh: Ssh

type _CapacityDigitaloceanDropletDigitaloceanDroplet = digitalocean.Droplet
CapacityDigitaloceanDroplet = TypedDict("CapacityDigitaloceanDroplet", {"digitalocean.droplet": _CapacityDigitaloceanDropletDigitaloceanDroplet})

type _CapacityAwsEc2AwsEc2 = aws.Ec2
CapacityAwsEc2 = TypedDict("CapacityAwsEc2", {"aws.ec2": _CapacityAwsEc2AwsEc2})

type _CapacityAzureVirtualMachineAzureVirtualMachine = azure.VirtualMachine
CapacityAzureVirtualMachine = TypedDict("CapacityAzureVirtualMachine", {"azure.virtualMachine": _CapacityAzureVirtualMachineAzureVirtualMachine})

type _CapacityGoogleComputeGoogleCompute = google.Compute
CapacityGoogleCompute = TypedDict("CapacityGoogleCompute", {"google.compute": _CapacityGoogleComputeGoogleCompute})

type _CapacityHostingerVpsHostingerVps = hostinger.Vps
CapacityHostingerVps = TypedDict("CapacityHostingerVps", {"hostinger.vps": _CapacityHostingerVpsHostingerVps})

type _CapacityIncusMachineIncusMachine = incus.Machine
CapacityIncusMachine = TypedDict("CapacityIncusMachine", {"incus.machine": _CapacityIncusMachineIncusMachine})

class Container(TypedDict):
    """Standalone Docker container with its own lifetime and restart policy."""

    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    command: NotRequired[MutableSequence[str] | tuple[str, ...]]
    """Command arguments replacing the image's default command. The image entry point still runs."""
    env: NotRequired[Mapping[str, str]]
    """Environment variables passed to the container."""
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    id: str
    """Unique container name within its environment. The document writes it as `container:<name>`."""
    image: str
    """Container image reference."""
    keep: NotRequired[Supervision]
    """Startup, restart, readiness, and shutdown settings."""
    lifetime: NotRequired[Lifetime]
    """Container removal policy. Defaults to `stable`."""
    logs: NotRequired[Logs]
    """Rotation policy for Docker's `json-file` logging driver."""
    port: NotRequired[int]
    """Listening port used by routes and readiness probes that omit a port."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""

class Crate(TypedDict):
    """Build settings for a Rust crate and its executable."""

    bin: NotRequired[str]
    """Name of the executable to run in the image."""
    build: NotRequired[MutableSequence[str] | tuple[str, ...]]
    """Custom build command run after installing dependencies. Replaces the default build command."""
    cache: NotRequired[MutableSequence[str] | tuple[str, ...]]
    """Cache directories relative to the repository root, preserved between builds."""
    env: NotRequired[Mapping[str, str]]
    """Build environment. Every environment deploys the same build, so state values that differ between them as app settings."""
    path: str
    """Package folder, or a .NET project file, relative to the repository root."""

class Daemon(TypedDict):
    """Native service managed by launchd on macOS or systemd on Linux."""

    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    after: NotRequired[Sequence[Daemon]]
    """Daemons that must start before this one."""
    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    binary: NotRequired[Binary]
    """Executable source. Defaults to a program already installed on the host."""
    command: MutableSequence[str] | tuple[str, ...]
    """Executable and command arguments."""
    cwd: NotRequired[str]
    """Working directory. Defaults to the engine directory for the service's scope."""
    env: NotRequired[Mapping[str, str]]
    """Process environment. The default `PATH` is used unless overridden here."""
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    id: str
    """Unique daemon name within its environment. The document writes it as `daemon:<name>`."""
    keep: NotRequired[Supervision]
    """Startup, restart, readiness, and shutdown settings."""
    limits: NotRequired[Limits]
    """Resource limits for the daemon."""
    logs: NotRequired[Logs]
    """File limits for launchd on macOS. Omit on Linux, where the journal controls retention."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    scope: NotRequired[Scope]
    """Service manager scope. Defaults to the user scope locally and system scope in named environments."""
    user: NotRequired[str]
    """Username for a system service. Defaults to `root`."""

type DatabaseUrl = str
"""PostgreSQL connection URI without a password, such as `postgresql://zirbana@state.internal/deployments?sslmode=verify-full`."""

type Days = str
"""Positive duration in whole 24-hour days, for policies such as bucket expiration."""

type Delivery = DeliveryGithubDelivery

type _DeliveryGithubDeliveryGithubDelivery = github.Delivery
DeliveryGithubDelivery = TypedDict("DeliveryGithubDelivery", {"github.delivery": _DeliveryGithubDeliveryGithubDelivery})

class Disk(TypedDict):
    """Block storage that outlives its machine."""

    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str]
    """Credential variable prefix for the disk. Omit to use the account selected by `on`."""
    detached: NotRequired[bool]
    """Keep the disk in the machine's location without attaching it."""
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    id: str
    """Unique disk name within its environment. The document writes it as `disk:<name>`."""
    on: Machine
    """Machine to attach the disk to. It also selects the provider account and location."""
    placement: NotRequired[DiskPlacement]
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    size: NotRequired[Size]
    """Capacity. Required for a new disk. A larger size grows the disk."""
    slot: NotRequired[DiskSlot]
    snapshot: NotRequired[DiskSnapshot]
    """Snapshot whose contents a new disk starts with."""

type DiskPlacement = DiskPlacementResourceGroup | DiskPlacementStoragePool
"""Azure resource group or Incus storage pool that holds the disk."""

class DiskPlacementResourceGroup(TypedDict):
    resourceGroup: str

class DiskPlacementStoragePool(TypedDict):
    storagePool: str

type DiskSlot = DiskSlotDevice | DiskSlotLun
"""Position at which the provider attaches the disk."""

class DiskSlotDevice(TypedDict):
    device: str

class DiskSlotLun(TypedDict):
    lun: int

class DiskSnapshot(TypedDict):
    """Point-in-time copy of a disk."""

    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str]
    """Credential variable prefix for the snapshot. Omit to use the account selected by `source`."""
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    id: str
    """Unique snapshot name within its environment. The document writes it as `snapshot:<name>`."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    source: SnapshotSource

class Docker(TypedDict):
    """Configuration for Docker on the development computer."""

    cpus: NotRequired[int]
    """Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default."""
    memory: NotRequired[Size]
    """Memory for the Linux guest on macOS. Omit to use Lima's default."""
    start: NotRequired[DockerStart]
    """Automatic Docker startup policy. Omit to start Docker on first use."""

type DockerStart = Literal["login"]
"""Automatic Docker startup policy for the development computer."""

type Duration = str
"""Positive duration with microsecond precision. Accepts compact values such as `2d`, `30s`, and `1h 30m`, as well as ISO 8601 values such as `PT30S`. A day is 24 hours. Use fixed units such as days or hours."""

type Edge = EdgeCloudflareTunnel

type _EdgeCloudflareTunnelCloudflareTunnel = cloudflare.Tunnel
EdgeCloudflareTunnel = TypedDict("EdgeCloudflareTunnel", {"cloudflare.tunnel": _EdgeCloudflareTunnelCloudflareTunnel})

class Environment(TypedDict):
    """Deployment environment with its own machines, services, application settings, and routes."""

    addresses: NotRequired[Sequence[ReservedAddress]]
    """Public addresses owned independently of any machine."""
    apps: NotRequired[Sequence[App]]
    """Nonempty list of apps to run in this environment. Omit to run every app in the backend."""
    backup: NotRequired[Backups]
    """Destination and schedule of database recovery copies."""
    containers: NotRequired[Sequence[Container]]
    """Containers deployed in this environment."""
    daemons: NotRequired[Sequence[Daemon]]
    """Programs to run under the host service manager."""
    disks: NotRequired[Sequence[Disk]]
    """Disks owned independently of any machine."""
    hosted: NotRequired[Sequence[HostedService]]
    """Hosted service overrides by resource category. Categories omitted here inherit the backend defaults."""
    id: str
    """Unique environment name within the backend other than `local`. The document writes it as `environment:<name>`."""
    images: NotRequired[Sequence[MachineImage]]
    """Images captured from machines."""
    ingress: NotRequired[Ingress]
    """Stable entry point for routes in this environment."""
    instances: NotRequired[Sequence[Instance]]
    """Named service instances that can serve requests from more than one app."""
    label: NotRequired[str]
    """Label added to route subdomains so environments can share a DNS zone."""
    machines: NotRequired[Sequence[Machine]]
    """Machines available to this environment. Each machine belongs to one environment."""
    networks: NotRequired[Sequence[Vpc]]
    """Private address spaces, subnet membership and static routes. Each network has its own routing table."""
    overrides: NotRequired[Sequence[Override]]
    """Settings and native resources of one app that differ in this environment."""
    place: NotRequired[Sequence[Place]]
    """Explicit workload and service placement rules. Omit a rule to let the engine choose placement."""
    postgres: NotRequired[Mapping[str, SettingValue]]
    """Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default."""
    prometheus: NotRequired[Sequence[Scrape]]
    """Prometheus endpoints to scrape while observing the environment."""
    registry: NotRequired[ImageRepository]
    """Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`."""
    retireMachines: NotRequired[Sequence[RetireMachine]]
    """Recorded machines to retire explicitly. Removing a machine from `machines` leaves it in place."""
    routes: NotRequired[Sequence[Route]]
    """Explicit hostname and path mappings for app processes, containers, and identity endpoints."""
    scheduling: NotRequired[Scheduling]
    """Scheduling mode. The current engine supports `machine`, which runs workloads on Docker Engine."""
    secretConfig: NotRequired[str]
    """Secrets configuration name. Defaults to the environment name."""
    selfHosted: NotRequired[Sequence[SelfHostedService]]
    """Overrides for default self-hosted service implementations."""
    snapshots: NotRequired[Sequence[DiskSnapshot]]
    """Copies of disks."""
    telemetry: NotRequired[Telemetry]
    """Override the telemetry collector for this environment."""
    volumes: NotRequired[Sequence[Volume]]
    """Docker volumes that outlive the containers using them."""
    zone: NotRequired[Zone]
    """Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it."""

type Extension = str | ExtensionNameVersion
"""An extension name from the server catalog, optionally pinned to a PostgreSQL extension version."""

class ExtensionNameVersion(TypedDict):
    name: str
    version: str

type _FilesFolder = str
type _FilesFrom = Base
Files = TypedDict("Files", {"folder": _FilesFolder, "from": NotRequired[_FilesFrom]})
"""Static files served from the repository or from a build output directory."""

type HostIdentity = HostIdentityHostKey | HostIdentityHostAuthority
"""OpenSSH host verification by pinned key or certificate authority."""

class HostIdentityHostKey(TypedDict):
    """Expected OpenSSH host public key."""

    hostKey: str

class HostIdentityHostAuthority(TypedDict):
    """OpenSSH public key of the authority trusted to sign host certificates."""

    hostAuthority: str

type HostedService = HostedServiceAwsRds | HostedServiceAzureFlexibleServer | HostedServiceGoogleCloudSql | HostedServiceDigitaloceanPostgres | HostedServiceAwsObjectStorage | HostedServiceDigitaloceanSpaces | HostedServiceCloudflareObjectStorage | HostedServiceDopplerProject
"""Hosted service for a resource category. Regional offerings specify their own provider and region."""

type _HostedServiceAwsRdsAwsRds = aws.Rds
HostedServiceAwsRds = TypedDict("HostedServiceAwsRds", {"aws.rds": _HostedServiceAwsRdsAwsRds})

type _HostedServiceAzureFlexibleServerAzureFlexibleServer = azure.FlexibleServer
HostedServiceAzureFlexibleServer = TypedDict("HostedServiceAzureFlexibleServer", {"azure.flexibleServer": _HostedServiceAzureFlexibleServerAzureFlexibleServer})

type _HostedServiceGoogleCloudSqlGoogleCloudSql = google.CloudSql
HostedServiceGoogleCloudSql = TypedDict("HostedServiceGoogleCloudSql", {"google.cloudSql": _HostedServiceGoogleCloudSqlGoogleCloudSql})

type _HostedServiceDigitaloceanPostgresDigitaloceanPostgres = digitalocean.Postgres
HostedServiceDigitaloceanPostgres = TypedDict("HostedServiceDigitaloceanPostgres", {"digitalocean.postgres": _HostedServiceDigitaloceanPostgresDigitaloceanPostgres})

type _HostedServiceAwsObjectStorageAwsObjectStorage = ObjectStorage
HostedServiceAwsObjectStorage = TypedDict("HostedServiceAwsObjectStorage", {"aws.objectStorage": _HostedServiceAwsObjectStorageAwsObjectStorage})
"""Amazon S3 for app object storage. Provisioning is unavailable."""

type _HostedServiceDigitaloceanSpacesDigitaloceanSpaces = ObjectStorage
HostedServiceDigitaloceanSpaces = TypedDict("HostedServiceDigitaloceanSpaces", {"digitalocean.spaces": _HostedServiceDigitaloceanSpacesDigitaloceanSpaces})
"""DigitalOcean Spaces for app object storage. Provisioning is unavailable."""

type _HostedServiceCloudflareObjectStorageCloudflareObjectStorage = HostedServiceCloudflareObjectStorageFields
HostedServiceCloudflareObjectStorage = TypedDict("HostedServiceCloudflareObjectStorage", {"cloudflare.objectStorage": _HostedServiceCloudflareObjectStorageCloudflareObjectStorage})
"""Cloudflare R2 for app object storage. Provisioning is unavailable."""

class HostedServiceCloudflareObjectStorageFields(TypedDict):
    pass

type _HostedServiceDopplerProjectDopplerProject = HostedServiceDopplerProjectFields
HostedServiceDopplerProject = TypedDict("HostedServiceDopplerProject", {"doppler.project": _HostedServiceDopplerProjectDopplerProject})
"""A Doppler project named for the backend with one config per environment."""

class HostedServiceDopplerProjectFields(TypedDict):
    pass

type HttpProbe = str
"""HTTP probe path with an optional port prefix, such as `/health` or `:9100/metrics`."""

class Identity(TypedDict):
    """Identity provider registration for an app or native client."""

    callback: NotRequired[str]
    """Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE."""
    native: NotRequired[MutableSequence[str] | tuple[str, ...]]
    """Redirect URIs for an optional separate native client."""

class Image(TypedDict):
    """Prebuilt container image."""

    reference: str
    """Container image reference pinned by digest."""

type ImageRepository = str
"""Repository of an image registry without a tag or digest, such as `ghcr.io/acme/shop`."""

class Ingress(TypedDict):
    addresses: NotRequired[MutableSequence[str] | tuple[str, ...]]
    """Stable IPv4 and IPv6 addresses. An empty list asks for the machine's observed public addresses."""
    certificates: NotRequired[Acme]
    machine: Machine
    """The machine holding the stable route endpoint."""
    ttl: NotRequired[int]
    """Time to live for managed DNS records, in seconds."""

class Instance(TypedDict):
    """Named service instance. Assign resources to it with `serves` and select its machine with a placement rule."""

    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    hosted: NotRequired[HostedService]
    """Hosted service that runs this instance. Omit to use the environment's hosted service for the category, or its machines."""
    id: str
    """Unique instance name within its environment. The document writes it as `instance:<name>`."""
    major: NotRequired[int]
    """Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    serves: NotRequired[Sequence[App | RequestQueue]]
    """Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. Named queues with their own database can be assigned to PostgreSQL."""
    service: ResourceKind
    """Resource category this instance serves, such as `postgres` or `bucket`."""
    volume: NotRequired[Volume]
    """Volume holding the data of a self-hosted instance. Selecting a volume is unavailable."""

type IpNet = Ipv4Net | Ipv6Net
"""An IPv4 or IPv6 address with prefix length"""

type Ipv4Net = str
"""An IPv4 address with prefix length"""

type Ipv6Net = str
"""An IPv6 address with prefix length"""

class KeySpace(TypedDict):
    """Isolated keys and channels on a shared key-value server."""

    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""

class Lifecycle(TypedDict):
    """Readiness and shutdown settings for an application process."""

    ready: NotRequired[Ready]
    """Readiness probe. A running process is ready by default unless its source supplies a probe."""
    stop: NotRequired[Stop]
    """Shutdown signal and grace period."""

type Lifetime = Literal["ephemeral", "stable"] | LifetimeExpiring
"""When the engine removes a container."""

class LifetimeExpiring(TypedDict):
    """Remove when the lifetime expires. The renewal rule can extend it."""

    expiring: LifetimeExpiringFields

class LifetimeExpiringFields(TypedDict):
    renew: NotRequired[Renew]
    """Event that renews the container's lifetime."""
    time: Duration
    """Lifetime before automatic removal."""

class Limits(TypedDict):
    """Resource limits for a native service."""

    cpus: NotRequired[int]
    """Maximum CPU allocation."""
    files: NotRequired[int]
    """Maximum open file descriptors."""
    memory: NotRequired[Size]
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
    postgres: NotRequired[Mapping[str, SettingValue]]
    """Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default."""
    selfHosted: NotRequired[Sequence[SelfHostedService]]
    """Overrides for default self-hosted service implementations on the development computer."""
    volumes: NotRequired[Sequence[Volume]]
    """Docker volumes that outlive the containers using them."""

class Logs(TypedDict):
    """Log file limits for a Docker container or a launchd job."""

    maxFiles: NotRequired[int]
    """Maximum number of files including the active log. By default only the active log remains."""
    maxSize: NotRequired[Size]
    """Log size before rotation. Defaults to 50 MB."""

class Machine(TypedDict):
    """Machine available for deployment in an environment."""

    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    capacity: Capacity
    """Server at a provider, or an existing machine reached over SSH."""
    connection: NotRequired[MachineConnection]
    """SSH login, authentication, host verification, routing, and connection settings."""
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    id: str
    """Unique machine name within the backend. The document writes it as `machine:<name>`."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""

class MachineConnection(TypedDict):
    """SSH authentication, host verification, and connection settings."""

    algorithms: NotRequired[SshAlgorithms]
    """SSH algorithm preferences, ordered from most preferred to least preferred."""
    host: NotRequired[HostIdentity]
    """Expected SSH host key or certificate authority. Omit to record the host key on the first apply and require it on later connections."""
    identity: NotRequired[SshIdentity]
    """SSH login identity. Defaults to the private key stored under the machine name."""
    jump: NotRequired[Machine]
    """Machine in this environment to use as an SSH jump host."""
    keepalive: NotRequired[Duration]
    """Interval of inactivity before sending an SSH keepalive. Defaults to 15 seconds."""
    port: NotRequired[int]
    """SSH port on a provider's server. Defaults to 22."""
    private: NotRequired[bool]
    """Use a private address reachable from the engine. Defaults to the kind of address the server has."""
    sessions: NotRequired[int]
    """Maximum concurrent commands and streams on the connection. Defaults to workload demand, subject to the server's session limit."""
    timeout: NotRequired[Duration]
    """Timeout for connecting and authenticating. Defaults to 30 seconds."""
    unanswered: NotRequired[int]
    """Consecutive unanswered keepalives before disconnecting. Defaults to 3."""
    user: NotRequired[str]
    """Login on a provider's server. Defaults to `root`. AWS, Azure and Google need the login their image or launch supplies."""

class MachineImage(TypedDict):
    """Machine image captured from a boot disk."""

    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    id: str
    """Unique image name within its environment. The document writes it as `image:<name>`."""
    machine: Machine
    """Stopped machine whose boot disk becomes the image. For an image that already exists, any machine in its account and location."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""

type Mesh = MeshTailscaleTailnet | MeshNetbirdNetwork
"""Private connectivity over an existing overlay network."""

type _MeshTailscaleTailnetTailscaleTailnet = MeshTailscaleTailnetFields
MeshTailscaleTailnet = TypedDict("MeshTailscaleTailnet", {"tailscale.tailnet": _MeshTailscaleTailnetTailscaleTailnet})

class MeshTailscaleTailnetFields(TypedDict):
    credential: NotRequired[str]
    tailnet: str

type _MeshNetbirdNetworkNetbirdNetwork = MeshNetbirdNetworkFields
MeshNetbirdNetwork = TypedDict("MeshNetbirdNetwork", {"netbird.network": _MeshNetbirdNetworkNetbirdNetwork})

class MeshNetbirdNetworkFields(TypedDict):
    credential: NotRequired[str]
    endpoint: str
    """Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract."""

class Nat(TypedDict):
    address: NotRequired[str]
    """An allocated, unassigned public IPv4 address from the provider account."""
    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    size: NotRequired[int]
    """DigitalOcean NAT gateway size. Required when creating a gateway."""

type NetworkProvider = NetworkProviderAwsVpc | NetworkProviderAzureVirtualNetwork | NetworkProviderDigitaloceanVpc | NetworkProviderGoogleVpc
"""Cloud provider, account, and location of the private network."""

type _NetworkProviderAwsVpcAwsVpc = NetworkProviderAwsVpcFields
NetworkProviderAwsVpc = TypedDict("NetworkProviderAwsVpc", {"aws.vpc": _NetworkProviderAwsVpcAwsVpc})

class NetworkProviderAwsVpcFields(TypedDict):
    credential: NotRequired[str]
    region: str

type _NetworkProviderAzureVirtualNetworkAzureVirtualNetwork = NetworkProviderAzureVirtualNetworkFields
NetworkProviderAzureVirtualNetwork = TypedDict("NetworkProviderAzureVirtualNetwork", {"azure.virtualNetwork": _NetworkProviderAzureVirtualNetworkAzureVirtualNetwork})

class NetworkProviderAzureVirtualNetworkFields(TypedDict):
    credential: NotRequired[str]
    region: str
    resourceGroup: str
    subscription: str

type _NetworkProviderDigitaloceanVpcDigitaloceanVpc = NetworkProviderDigitaloceanVpcFields
NetworkProviderDigitaloceanVpc = TypedDict("NetworkProviderDigitaloceanVpc", {"digitalocean.vpc": _NetworkProviderDigitaloceanVpcDigitaloceanVpc})

class NetworkProviderDigitaloceanVpcFields(TypedDict):
    credential: NotRequired[str]
    region: str

type _NetworkProviderGoogleVpcGoogleVpc = NetworkProviderGoogleVpcFields
NetworkProviderGoogleVpc = TypedDict("NetworkProviderGoogleVpc", {"google.vpc": _NetworkProviderGoogleVpcGoogleVpc})

class NetworkProviderGoogleVpcFields(TypedDict):
    credential: NotRequired[str]
    project: str

class ObjectStorage(TypedDict):
    """Regional hosted object storage configuration for app buckets."""

    credential: NotRequired[str]
    """Credential variable prefix for the provider account."""
    region: str
    """Provider region for the bucket."""

class Origin(TypedDict):
    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""

class Otlp(TypedDict):
    endpoint: str
    """Exact endpoint for this signal, including its complete path for OTLP over HTTP."""
    protocol: NotRequired[OtlpProtocol]
    """Transport for this signal. Inherits the collector protocol when omitted."""

type OtlpProtocol = Literal["grpc", "http/protobuf", "http/json"]

class Override(TypedDict):
    """Values of one app that differ in an environment."""

    app: App
    """App receiving the overrides."""
    resources: NotRequired[Mapping[str, Origin]]
    """Databases and buckets made elsewhere on the server that serves the app, by the app's resource key. `existing` gives the app a login and changes nothing else. `adopt` takes over the object and the login with its name."""
    settings: NotRequired[Mapping[str, SettingValue]]
    """Replacement values keyed by the app's plain setting names."""

class Package(TypedDict):
    """Build settings for a project of the repository."""

    build: NotRequired[MutableSequence[str] | tuple[str, ...]]
    """Custom build command run after installing dependencies. Replaces the default build command."""
    cache: NotRequired[MutableSequence[str] | tuple[str, ...]]
    """Cache directories relative to the repository root, preserved between builds."""
    env: NotRequired[Mapping[str, str]]
    """Build environment. Every environment deploys the same build, so state values that differ between them as app settings."""
    path: str
    """Package folder, or a .NET project file, relative to the repository root."""

class Place(TypedDict):
    """Placement rule for a workload or service instance, including its eligible machines and replica count."""

    on: NotRequired[Machine | Sequence[Machine]]
    """Eligible machines. Omit to use every machine in the environment."""
    replicas: NotRequired[Replicas]
    """Copies of a continuous process. Defaults to 1. Other workloads support one copy. Hosted services manage their own replicas."""
    workload: ResourceKind | App | ProcessHandle | Container | Daemon | Instance
    """Process, container, daemon, named instance, or resource category to place."""

class Postgres(TypedDict):
    """PostgreSQL database with its own connection settings, schema, and limits."""

    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    extensions: NotRequired[MutableSequence[Extension] | tuple[Extension, ...]]
    """PostgreSQL extensions to install. List each extension once."""
    limits: NotRequired[PostgresLimits]
    """Limits for this database's use of its PostgreSQL server."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    queries: NotRequired[str]
    """Folder of named SQL statements relative to the Node or Python app. Generation describes them in an isolated PostgreSQL database."""
    settings: NotRequired[Mapping[str, SettingValue]]
    """Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration."""
    structure: NotRequired[str | Structure]
    """Desired schema, specified by a SQL folder path or a schema configuration with allowed changes."""

class PostgresLimits(TypedDict):
    """Connection and temporary disk space limits for one PostgreSQL database."""

    reservedConnections: NotRequired[int]
    """Extra direct connections reserved beyond one per app replica. Defaults to one."""
    tempFilePercent: NotRequired[int]
    """Percentage of free disk space available for temporary query files, divided among sessions. By default, all databases share half of the free space."""

class PostgresStore(TypedDict):
    credential: NotRequired[str]
    """Credential variable prefix for the login's password."""
    url: DatabaseUrl

class Process(TypedDict):
    """Application process or one-time task. Continuous processes restart after exit."""

    cpus: NotRequired[int]
    """CPUs requested and limited per replica. Omit for no limit."""
    entry: NotRequired[MutableSequence[str] | tuple[str, ...]]
    """Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command."""
    gpus: NotRequired[int]
    """Number of GPUs required per replica. Omit to request none."""
    keep: NotRequired[Lifecycle]
    """Readiness criteria and shutdown behavior."""
    memory: NotRequired[Size]
    """Memory requested and limited per replica. Omit for no limit."""
    port: NotRequired[int]
    """Listening port used by routes and portless readiness probes. Static file servers default to 8787. Tasks cannot listen on a port."""
    run: NotRequired[Literal["continuous", "release"] | ProcessRunSeed]
    """What runs the command: `continuous`, `release` for once before each release starts, or `seed` for once on a new database of this app."""

class ProcessRunSeed(TypedDict):
    seed: str | RequestPostgres

type ProcessReference = App | ProcessHandle
"""Address of an app's process, such as `app:shop/process:web`."""

class Queue(TypedDict):
    """Job queue. A name lets another app receive its jobs. A queue without a name belongs to its app."""

    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    database: NotRequired[str | RequestPostgres]
    """The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one."""
    name: NotRequired[str]
    """Name shared by sending and receiving apps."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    retention: NotRequired[Duration]
    """Retention of completed and dead-letter jobs. Defaults to 7 days."""

type Ready = Literal["notify"] | ReadyHttp | ReadyTcp | ReadyExec
"""When a started workload counts as ready: on the word of systemd's notify protocol, or once a probe answers."""

class ReadyHttp(TypedDict):
    """Ready once an HTTP request answers."""

    http: HttpProbe
    within: NotRequired[Duration]

class ReadyTcp(TypedDict):
    """Ready once a port accepts a connection."""

    tcp: int
    within: NotRequired[Duration]

class ReadyExec(TypedDict):
    """Ready once a command exits with success."""

    exec: MutableSequence[str] | tuple[str, ...]
    within: NotRequired[Duration]

class Receive(TypedDict):
    """Receiver for a named queue. Jobs run in the app's chosen PostgreSQL database."""

    database: NotRequired[str | RequestPostgres]
    """The app's PostgreSQL request for processing jobs. State it when the app has more than one."""
    queue: Queue
    """Named queue this app receives from."""

type Renew = Literal["activity"]
"""Events that renew the lifetime of an expiring container."""

type Replicas = Literal["each"] | int
"""Number of copies, or `each` for one on every eligible machine."""

type Request = RequestPostgres | RequestBucket | RequestCache | RequestKv | RequestStream | RequestQueue | RequestReceive | RequestIdentity | RequestProcess
"""Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend."""

class RequestPostgres(TypedDict):
    """A PostgreSQL database."""

    postgres: Postgres

class RequestBucket(TypedDict):
    """Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app."""

    bucket: Bucket

class RequestCache(TypedDict):
    """Cache with isolated keys and pub/sub channels. The server can evict cached keys."""

    cache: KeySpace

class RequestKv(TypedDict):
    """Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired."""

    kv: KeySpace

class RequestStream(TypedDict):
    """Append-only event stream with configurable retention."""

    stream: Stream

class RequestQueue(TypedDict):
    """Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs."""

    queue: Queue

class RequestReceive(TypedDict):
    """Receive and process jobs from a named queue. Exactly one app can receive from each named queue."""

    receive: Receive

class RequestIdentity(TypedDict):
    """Request sign-in for an app or native client. Identity provider deployment is unavailable."""

    identity: Identity

class RequestProcess(TypedDict):
    """Another app's process, reached through its address."""

    process: ProcessReference

class ReservedAddress(TypedDict):
    """Public address that outlives its machine."""

    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str]
    """Credential variable prefix for the address. Omit to use the account selected by `on`."""
    detached: NotRequired[bool]
    """Reserve the address in the machine's location without assigning it."""
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    family: NotRequired[AddressFamily]
    """Address family of a new address. Defaults to IPv4."""
    id: str
    """Unique address name within its environment. The document writes it as `address:<name>`."""
    interface: NotRequired[str]
    """Provider network interface ID. Specify it when the machine has no unique primary interface."""
    on: Machine
    """Machine to assign the address to. It also selects the provider account and location."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    resourceGroup: NotRequired[str]
    """Azure resource group for the public address. Omit elsewhere."""

type ResourceKind = Literal["postgres", "bucket", "cache", "kv", "stream", "identity"]
"""Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category."""

type Restart = Literal["never", "on-failure", "always"]
"""Restart policy after a daemon or container exits."""

class RetireMachine(TypedDict):
    capacity: Capacity
    """Account and location of the server to retire."""
    machine: Machine
    providerId: str
    """Provider-assigned ID of the server to retire. The environment must already manage it."""
    storage: NotRequired[StorageDisposition]

class Route(TypedDict):
    """Map a hostname and path to an app process, container, or identity endpoint."""

    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    edge: NotRequired[Edge]
    path: NotRequired[str]
    """URL path prefix that matches the path and its descendants. Defaults to `/`."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    subdomain: NotRequired[str]
    """Subdomain within the DNS zone. Defaults to the zone apex for workloads and `auth` for identity."""
    target: Literal["identity"] | App | ProcessHandle | Container
    """Process, container, or identity endpoint that receives matching requests."""
    timeout: NotRequired[Duration]
    """Time the reverse proxy waits for an upstream response. Omit to use the proxy's default."""
    visibility: NotRequired[Visibility]
    zone: NotRequired[Zone]
    """DNS zone override for this route. Defaults to the environment's zone."""

class S3Compatible(TypedDict):
    bucket: str
    credential: NotRequired[str]
    """Credential variable prefix for the S3-compatible store."""
    endpoint: str
    region: str

type Scheduling = Literal["machine", "cluster"]
"""Scheduling mode for environment workloads."""

type SchemaRisk = Literal["drop-schema", "drop-table", "drop-column", "drop-sequence", "drop-type", "alter-column-type", "restart-sequence"]

type Scope = Literal["user", "system"]
"""User or system service manager scope."""

class Scrape(TypedDict):
    """An application or service endpoint that publishes Prometheus metrics in this environment."""

    endpoint: str
    """Exact HTTP or HTTPS metrics endpoint, including its path."""
    maximum: NotRequired[Size]
    """Maximum response size to ingest from this endpoint."""
    service: str
    """Name identifying the service in the captured metrics."""
    timeout: NotRequired[Duration]
    """Time allowed for one scrape before recording the endpoint as unavailable."""

type SelfHostedService = Literal["redis", "rustfs"]
"""Self-hosted service implementation that replaces the default for its category."""

type Setting = SettingSecret | SettingValue
"""Application setting supplied as a plain value or retrieved from the secret store."""

class SettingSecret(TypedDict):
    """Value resolved from the environment's secret store."""

    secret: SettingSecretFields

class SettingSecretFields(TypedDict):
    pass

type SettingValue = str | int | bool
"""Text, a whole number or a boolean."""

type Signal = Literal["HUP", "INT", "QUIT", "KILL", "USR1", "USR2", "TERM", "WINCH"]
"""Shutdown signal name without the `SIG` prefix."""

type Size = str
"""Positive byte count. Accepts bytes or SI and IEC units such as `50 MB` and `8GiB`."""

type SnapshotSource = Disk | Machine
"""Disk to capture. For a snapshot that already exists, a machine in its account and location also locates it."""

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
    user: NotRequired[str]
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
    key: NotRequired[str]
    """OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent."""
    socket: NotRequired[str]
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
    via: Machine
    """The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet."""

class Stop(TypedDict):
    """Shutdown signal and time before forced termination."""

    signal: NotRequired[Signal]
    """Initial shutdown signal. Defaults to `TERM` or the container image's stop signal."""
    within: NotRequired[Duration]
    """Grace period before forced termination. Defaults to 10 seconds."""

type StorageDisposition = Literal["retain", "delete"]

type Store = StoreAwsS3 | StoreCloudflareR2 | StoreBackblazeB2 | StoreGoogleStorage | StoreAzureBlob | StoreS3Compatible | StorePostgresStore
"""Existing store for remote state or backups."""

type _StoreAwsS3AwsS3 = aws.S3
StoreAwsS3 = TypedDict("StoreAwsS3", {"aws.s3": _StoreAwsS3AwsS3})
"""An existing Amazon S3 bucket."""

type _StoreCloudflareR2CloudflareR2 = AccountBucket
StoreCloudflareR2 = TypedDict("StoreCloudflareR2", {"cloudflare.r2": _StoreCloudflareR2CloudflareR2})
"""Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials."""

type _StoreBackblazeB2BackblazeB2 = AccountBucket
StoreBackblazeB2 = TypedDict("StoreBackblazeB2", {"backblaze.b2": _StoreBackblazeB2BackblazeB2})
"""Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials."""

type _StoreGoogleStorageGoogleStorage = AccountBucket
StoreGoogleStorage = TypedDict("StoreGoogleStorage", {"google.storage": _StoreGoogleStorageGoogleStorage})
"""Existing Google Cloud Storage bucket."""

type _StoreAzureBlobAzureBlob = azure.Blob
StoreAzureBlob = TypedDict("StoreAzureBlob", {"azure.blob": _StoreAzureBlobAzureBlob})
"""Existing Azure Blob Storage container."""

class StoreS3Compatible(TypedDict):
    """Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`."""

    s3Compatible: S3Compatible

class StorePostgresStore(TypedDict):
    """Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`."""

    postgresStore: PostgresStore

class Stream(TypedDict):
    """A stream with separate retained history and an optional transactional publishing database."""

    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    database: NotRequired[str | RequestPostgres]
    """The app's PostgreSQL request it publishes from. Omit to use the app's only PostgreSQL request."""
    partition: NotRequired[int]
    """Entries per partition. Retention removes whole partitions. Defaults to 200,000."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    retention: NotRequired[Duration]
    """Retention for unread entries. Defaults to 7 days."""
    size: NotRequired[Size]
    """Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit."""

class Structure(TypedDict):
    """SQL schema directory and reconciliation options."""

    allow: NotRequired[Sequence[SchemaRisk]]
    """Kinds of potentially destructive changes permitted when reconciling this database."""
    folder: str
    """SQL directory relative to the application source."""
    lockTimeout: NotRequired[Duration]
    """Maximum wait to acquire a statement lock before retrying. Defaults to 3 seconds."""

class Subnet(TypedDict):
    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    cidr: IpNet
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    location: NotRequired[str]
    """Provider availability zone or region for this subnet."""
    machines: NotRequired[Sequence[Machine]]
    nat: NotRequired[Nat]
    """DigitalOcean NAT gateway for outbound traffic from this IPv4 subnet."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    routes: NotRequired[Sequence[StaticRoute]]

class Supervision(TypedDict):
    """Startup, restart, readiness, and shutdown settings for a daemon or container."""

    attempts: NotRequired[Attempts]
    """Maximum number of start attempts. Unlimited by default."""
    ready: NotRequired[Ready]
    """Readiness probe. A daemon or container is ready at startup by default."""
    restart: NotRequired[Restart]
    """Restart policy after exit. Daemons restart after failure, persistent containers restart after any exit, and ephemeral containers run once by default."""
    start: NotRequired[Start]
    """Start automatically at login for user daemons and at boot for system daemons and persistent containers. Ephemeral containers start on request."""
    stop: NotRequired[Stop]
    """Shutdown signal and grace period."""

class Telemetry(TypedDict):
    endpoint: str
    """Collector base URL. HTTP exporters append the path for each signal."""
    logs: NotRequired[Otlp]
    metrics: NotRequired[Otlp]
    protocol: NotRequired[OtlpProtocol]
    """Export transport. Defaults to OTLP over HTTP with binary protobuf."""
    request: NotRequired[Size]
    """Maximum export request size. Defaults to 64 MiB."""
    response: NotRequired[Size]
    """Maximum collector response size. Defaults to 4 MiB."""
    traces: NotRequired[Otlp]

type Visibility = Literal["public", "private"]

class Volume(TypedDict):
    """Docker volume that outlives the containers using it. Declared volumes are unavailable."""

    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    id: str
    """Unique volume name within its environment. The document writes it as `volume:<name>`."""
    on: NotRequired[Machine]
    """Machine holding the volume. Omit to use the machine of the workload that mounts it."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""

class Vpc(TypedDict):
    """Private address space with its subnets and routes."""

    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[Address] | tuple[Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    blocks: MutableSequence[IpNet] | tuple[IpNet, ...]
    """Nonoverlapping IPv4 or IPv6 CIDR blocks for the network."""
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    id: str
    """Unique network name within its environment. The document writes it as `network:<name>`."""
    operators: NotRequired[MutableSequence[IpNet] | tuple[IpNet, ...]]
    """Source CIDRs for public SSH on a virtual network this environment creates. Required when a machine in the network exposes SSH."""
    peers: NotRequired[Sequence[Vpc]]
    """Other networks in this environment to peer with. Declare each peering once."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    provider: NotRequired[NetworkProvider]
    subnets: NotRequired[Sequence[Subnet]]

type Zone = ZoneCloudflareZone | ZoneDigitaloceanZone | ZoneAwsRoute53 | ZoneGoogleDns | ZoneAzureDns | ZoneExternalZone
"""DNS zone at its provider. Without `existing` or `adopt`, the engine reads the zone the account serves for this domain."""

type _ZoneCloudflareZoneCloudflareZone = cloudflare.Zone
ZoneCloudflareZone = TypedDict("ZoneCloudflareZone", {"cloudflare.zone": _ZoneCloudflareZoneCloudflareZone})
"""Cloudflare zone located by exact domain and optional account."""

type _ZoneDigitaloceanZoneDigitaloceanZone = digitalocean.Zone
ZoneDigitaloceanZone = TypedDict("ZoneDigitaloceanZone", {"digitalocean.zone": _ZoneDigitaloceanZoneDigitaloceanZone})
"""DigitalOcean DNS zone in the account selected by the credentials."""

type _ZoneAwsRoute53AwsRoute53 = aws.Zone
ZoneAwsRoute53 = TypedDict("ZoneAwsRoute53", {"aws.route53": _ZoneAwsRoute53AwsRoute53})
"""Amazon Route 53 hosted zone. State its hosted zone ID as `existing` or `adopt`, as an account can hold several zones of one domain."""

type _ZoneGoogleDnsGoogleDns = google.Zone
ZoneGoogleDns = TypedDict("ZoneGoogleDns", {"google.dns": _ZoneGoogleDnsGoogleDns})
"""Cloud DNS managed zone in its Google Cloud project. State the managed zone name or ID as `existing` or `adopt`."""

type _ZoneAzureDnsAzureDns = azure.Zone
ZoneAzureDns = TypedDict("ZoneAzureDns", {"azure.dns": _ZoneAzureDnsAzureDns})
"""A public Azure DNS zone in its subscription and resource group."""

class ZoneExternalZone(TypedDict):
    """Domain managed outside the engine. DNS records are observed through DNS queries."""

    externalZone: ZoneExternalZoneFields

class ZoneExternalZoneFields(TypedDict):
    id: str
    """Domain of the zone. The document writes it as `zone:<domain>`."""

class ProcessHandle(zirbana._values.Written):
    """Process app() returned under a name, for builders that reference one."""

def acme(email: str, /, *, directory: str | None = None) -> Acme:
    return cast(Acme, zirbana._values.build({"builder":"acme","kind":"acme","arguments":["email"]}, {"email": email, "directory": directory}))

def app(name: str, source: Source, /, *, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, processes: Mapping[str, Process] | None = None, protect: bool | None = None, resources: Mapping[str, Request | App | ProcessHandle] | None = None, settings: Mapping[str, Setting] | None = None) -> App:
    """Deployable application with a source, processes, resource requests, and settings.

    Args:
        name: Unique app name within the backend other than `pg`. The document writes it as `app:<name>`.
        source: Application build input, static files, or prebuilt image.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        processes: Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
        resources: Resource and process requests keyed by the names the app uses to access them.
        settings: Application settings keyed by name. Plain values can be overridden per environment.
    """
    return cast(App, zirbana._values.build({"builder":"app","kind":"app","arguments":["id","source"],"identity":["id","app"],"converted":{"processes":{"children":{"kind":"process","implied":"web","field":"processes","row":"Process","builder":"app"}},"resources":{"linked":{"tag":"process","shape":"Request","child":{"kind":"process","implied":"web","field":"processes","row":"Process","builder":"app"}}}}}, {"id": name, "source": source, "aliases": aliases, "processes": processes, "protect": protect, "resources": resources, "settings": settings}))

def backend(backend: str, /, *declarations: App | Environment | Local | Telemetry, delivery: Delivery | None = None, hosted: Sequence[HostedService] | None = None, network: Mesh | None = None, registry: ImageRepository | None = None, state: Store | None = None, timeout: Duration | None = None) -> Backend:
    """Backend definition containing apps, environments, and defaults shared across deployments.

    Args:
        backend: Backend name used to identify its deployments and resources.
        delivery: How a code host promotes revisions and manages previews for this backend.
        hosted: Default hosted services by resource category. Named environments can override individual categories.
        network: Private connectivity shared across machines and CI.
        registry: Repository that receives images built from this definition and the source of each, such as `ghcr.io/acme/shop`. An environment can name its own.
        state: Existing dedicated store for remote state. A bucket must support conditional object writes and be separate from the backup bucket.
        timeout: Maximum duration of an engine operation, measured from command start. Omit to use the caller's deadlines and cancellation.
    """
    return cast(Backend, zirbana._values.build({"builder":"backend","kind":"backend","arguments":["backend"],"constants":{"schema":"0.0.0"},"declarations":{"app":["apps"],"environment":["environments"],"local":"local","telemetry":"telemetry"}}, {"backend": backend, "delivery": delivery, "hosted": hosted, "network": network, "registry": registry, "state": state, "timeout": timeout}, declarations))

def backups(store: Store, /, *, schedule: BackupSchedule | None = None) -> Backups:
    """Bucket and schedule for database recovery copies.

    Args:
        store: Existing bucket, separate from the backend's state.
        schedule: Copies to take while the engine keeps running. Omit to take copies on request.
    """
    return cast(Backups, zirbana._values.build({"builder":"backups","kind":"backups","arguments":["store"]}, {"store": store, "schedule": schedule}))

def node(path: str, /, *, build: MutableSequence[str] | tuple[str, ...] | None = None, cache: MutableSequence[str] | tuple[str, ...] | None = None, env: Mapping[str, str] | None = None) -> BaseNode:
    """A package folder of a pnpm workspace.

    Args:
        path: Package folder, or a .NET project file, relative to the repository root.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment. Every environment deploys the same build, so state values that differ between them as app settings.
    """
    return cast(BaseNode, zirbana._values.build({"builder":"node","kind":"Base","tag":"node","arguments":["path"]}, {"path": path, "build": build, "cache": cache, "env": env}))

def python(path: str, /, *, build: MutableSequence[str] | tuple[str, ...] | None = None, cache: MutableSequence[str] | tuple[str, ...] | None = None, env: Mapping[str, str] | None = None) -> BasePython:
    """A project folder of a uv workspace.

    Args:
        path: Package folder, or a .NET project file, relative to the repository root.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment. Every environment deploys the same build, so state values that differ between them as app settings.
    """
    return cast(BasePython, zirbana._values.build({"builder":"python","kind":"Base","tag":"python","arguments":["path"]}, {"path": path, "build": build, "cache": cache, "env": env}))

def dotnet(path: str, /, *, build: MutableSequence[str] | tuple[str, ...] | None = None, cache: MutableSequence[str] | tuple[str, ...] | None = None, env: Mapping[str, str] | None = None) -> BaseDotnet:
    """A .NET project file.

    Args:
        path: Package folder, or a .NET project file, relative to the repository root.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment. Every environment deploys the same build, so state values that differ between them as app settings.
    """
    return cast(BaseDotnet, zirbana._values.build({"builder":"dotnet","kind":"Base","tag":"dotnet","arguments":["path"]}, {"path": path, "build": build, "cache": cache, "env": env}))

def rust(path: str, /, *, bin: str | None = None, build: MutableSequence[str] | tuple[str, ...] | None = None, cache: MutableSequence[str] | tuple[str, ...] | None = None, env: Mapping[str, str] | None = None) -> BaseRust:
    """A crate folder of a Cargo workspace.

    Args:
        path: Package folder, or a .NET project file, relative to the repository root.
        bin: Name of the executable to run in the image.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment. Every environment deploys the same build, so state values that differ between them as app settings.
    """
    return cast(BaseRust, zirbana._values.build({"builder":"rust","kind":"Base","tag":"rust","arguments":["path"]}, {"path": path, "bin": bin, "build": build, "cache": cache, "env": env}))

def binary(file: str, /) -> BinaryFile:
    """Upload an executable from the specified file path."""
    return cast(BinaryFile, zirbana._values.build({"builder":"binary","kind":"Binary","arguments":["file"]}, {"file": file}))

def ssh(*, host: str, port: int | None = None, user: str | None = None) -> CapacitySsh:
    """Existing machine reached over SSH.

    Args:
        host: Hostname or IP address of the SSH server.
        port: SSH port. Defaults to 22.
        user: SSH username. Defaults to `root`.
    """
    return cast(CapacitySsh, zirbana._values.build({"builder":"ssh","kind":"Capacity","tag":"ssh"}, {"host": host, "port": port, "user": user}))

def container(name: str, /, *, adopt: str | None = None, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, command: MutableSequence[str] | tuple[str, ...] | None = None, env: Mapping[str, str] | None = None, existing: str | None = None, image: str, keep: Supervision | None = None, lifetime: Lifetime | None = None, logs: Logs | None = None, port: int | None = None, protect: bool | None = None) -> Container:
    """Standalone Docker container with its own lifetime and restart policy.

    Args:
        name: Unique container name within its environment. The document writes it as `container:<name>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        command: Command arguments replacing the image's default command. The image entry point still runs.
        env: Environment variables passed to the container.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        image: Container image reference.
        keep: Startup, restart, readiness, and shutdown settings.
        lifetime: Container removal policy. Defaults to `stable`.
        logs: Rotation policy for Docker's `json-file` logging driver.
        port: Listening port used by routes and readiness probes that omit a port.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    """
    return cast(Container, zirbana._values.build({"builder":"container","kind":"container","arguments":["id"],"identity":["id","container"]}, {"id": name, "adopt": adopt, "aliases": aliases, "command": command, "env": env, "existing": existing, "image": image, "keep": keep, "lifetime": lifetime, "logs": logs, "port": port, "protect": protect}))

def daemon(name: str, /, *, adopt: str | None = None, after: Sequence[Daemon] | None = None, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, binary: Binary | None = None, command: MutableSequence[str] | tuple[str, ...], cwd: str | None = None, env: Mapping[str, str] | None = None, existing: str | None = None, keep: Supervision | None = None, limits: Limits | None = None, logs: Logs | None = None, protect: bool | None = None, scope: Scope | None = None, user: str | None = None) -> Daemon:
    """Native service managed by launchd on macOS or systemd on Linux.

    Args:
        name: Unique daemon name within its environment. The document writes it as `daemon:<name>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        after: Daemons that must start before this one.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        binary: Executable source. Defaults to a program already installed on the host.
        command: Executable and command arguments.
        cwd: Working directory. Defaults to the engine directory for the service's scope.
        env: Process environment. The default `PATH` is used unless overridden here.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        keep: Startup, restart, readiness, and shutdown settings.
        limits: Resource limits for the daemon.
        logs: File limits for launchd on macOS. Omit on Linux, where the journal controls retention.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
        scope: Service manager scope. Defaults to the user scope locally and system scope in named environments.
        user: Username for a system service. Defaults to `root`.
    """
    return cast(Daemon, zirbana._values.build({"builder":"daemon","kind":"daemon","arguments":["id"],"identity":["id","daemon"]}, {"id": name, "adopt": adopt, "after": after, "aliases": aliases, "binary": binary, "command": command, "cwd": cwd, "env": env, "existing": existing, "keep": keep, "limits": limits, "logs": logs, "protect": protect, "scope": scope, "user": user}))

def disk(name: str, /, *, adopt: str | None = None, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, credential: str | None = None, detached: bool | None = None, existing: str | None = None, on: Machine, placement: DiskPlacement | None = None, protect: bool | None = None, size: Size | None = None, slot: DiskSlot | None = None, snapshot: DiskSnapshot | None = None) -> Disk:
    """Block storage that outlives its machine.

    Args:
        name: Unique disk name within its environment. The document writes it as `disk:<name>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        credential: Credential variable prefix for the disk. Omit to use the account selected by `on`.
        detached: Keep the disk in the machine's location without attaching it.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        on: Machine to attach the disk to. It also selects the provider account and location.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
        size: Capacity. Required for a new disk. A larger size grows the disk.
        snapshot: Snapshot whose contents a new disk starts with.
    """
    return cast(Disk, zirbana._values.build({"builder":"disk","kind":"disk","arguments":["id"],"identity":["id","disk"]}, {"id": name, "adopt": adopt, "aliases": aliases, "credential": credential, "detached": detached, "existing": existing, "on": on, "placement": placement, "protect": protect, "size": size, "slot": slot, "snapshot": snapshot}))

def disk_snapshot(name: str, source: SnapshotSource, /, *, adopt: str | None = None, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, credential: str | None = None, existing: str | None = None, protect: bool | None = None) -> DiskSnapshot:
    """Point-in-time copy of a disk.

    Args:
        name: Unique snapshot name within its environment. The document writes it as `snapshot:<name>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        credential: Credential variable prefix for the snapshot. Omit to use the account selected by `source`.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    """
    return cast(DiskSnapshot, zirbana._values.build({"builder":"diskSnapshot","kind":"diskSnapshot","arguments":["id","source"],"identity":["id","snapshot"]}, {"id": name, "source": source, "adopt": adopt, "aliases": aliases, "credential": credential, "existing": existing, "protect": protect}))

def environment(name: str, /, *declarations: ReservedAddress | Backups | Container | Daemon | Disk | MachineImage | Ingress | Instance | Machine | Vpc | Override | Place | Scrape | RetireMachine | Route | DiskSnapshot | Telemetry | Volume, apps: Sequence[App] | None = None, hosted: Sequence[HostedService] | None = None, label: str | None = None, postgres: Mapping[str, SettingValue] | None = None, registry: ImageRepository | None = None, scheduling: Scheduling | None = None, secret_config: str | None = None, self_hosted: Sequence[SelfHostedService] | None = None, zone: Zone | None = None) -> Environment:
    """Deployment environment with its own machines, services, application settings, and routes.

    Args:
        name: Unique environment name within the backend other than `local`. The document writes it as `environment:<name>`.
        apps: Nonempty list of apps to run in this environment. Omit to run every app in the backend.
        hosted: Hosted service overrides by resource category. Categories omitted here inherit the backend defaults.
        label: Label added to route subdomains so environments can share a DNS zone.
        postgres: Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default.
        registry: Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`.
        scheduling: Scheduling mode. The current engine supports `machine`, which runs workloads on Docker Engine.
        secret_config: Secrets configuration name. Defaults to the environment name.
        self_hosted: Overrides for default self-hosted service implementations.
        zone: Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it.
    """
    return cast(Environment, zirbana._values.build({"builder":"environment","kind":"environment","arguments":["id"],"identity":["id","environment"],"declarations":{"backups":"backup","container":["containers"],"daemon":["daemons"],"disk":["disks"],"diskSnapshot":["snapshots"],"ingress":"ingress","instance":["instances"],"machine":["machines"],"machineImage":["images"],"override":["overrides"],"place":["place"],"reservedAddress":["addresses"],"retireMachine":["retireMachines"],"route":["routes"],"scrape":["prometheus"],"telemetry":"telemetry","volume":["volumes"],"vpc":["networks"]}}, {"id": name, "apps": apps, "hosted": hosted, "label": label, "postgres": postgres, "registry": registry, "scheduling": scheduling, "secretConfig": secret_config, "selfHosted": self_hosted, "zone": zone}, declarations))

def ingress(machine: Machine, /, *declarations: Acme, addresses: MutableSequence[str] | tuple[str, ...] | None = None, ttl: int | None = None) -> Ingress:
    return cast(Ingress, zirbana._values.build({"builder":"ingress","kind":"ingress","arguments":["machine"],"declarations":{"acme":"certificates"}}, {"machine": machine, "addresses": addresses, "ttl": ttl}, declarations))

def instance(service: ResourceKind, name: str, /, *, adopt: str | None = None, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, existing: str | None = None, hosted: HostedService | None = None, major: int | None = None, protect: bool | None = None, serves: Sequence[App | RequestQueue] | None = None, volume: Volume | None = None) -> Instance:
    """Named service instance. Assign resources to it with `serves` and select its machine with a placement rule.

    Args:
        service: Resource category this instance serves, such as `postgres` or `bucket`.
        name: Unique instance name within its environment. The document writes it as `instance:<name>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        hosted: Hosted service that runs this instance. Omit to use the environment's hosted service for the category, or its machines.
        major: Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
        serves: Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. Named queues with their own database can be assigned to PostgreSQL.
        volume: Volume holding the data of a self-hosted instance. Selecting a volume is unavailable.
    """
    return cast(Instance, zirbana._values.build({"builder":"instance","kind":"instance","arguments":["service","id"],"identity":["id","instance"]}, {"service": service, "id": name, "adopt": adopt, "aliases": aliases, "existing": existing, "hosted": hosted, "major": major, "protect": protect, "serves": serves, "volume": volume}))

def expiring(time: Duration, /, *, renew: Renew | None = None) -> LifetimeExpiring:
    """Remove when the lifetime expires. The renewal rule can extend it.

    Args:
        time: Lifetime before automatic removal.
        renew: Event that renews the container's lifetime.
    """
    return cast(LifetimeExpiring, zirbana._values.build({"builder":"expiring","kind":"Lifetime","tag":"expiring","arguments":["time"]}, {"time": time, "renew": renew}))

def local(*declarations: Container | Daemon | Instance | Volume, docker: Docker | None = None, postgres: Mapping[str, SettingValue] | None = None, self_hosted: Sequence[SelfHostedService] | None = None) -> Local:
    """Development configuration for the computer running the engine.

    Args:
        docker: Docker startup and macOS Linux guest settings.
        postgres: Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default.
        self_hosted: Overrides for default self-hosted service implementations on the development computer.
    """
    return cast(Local, zirbana._values.build({"builder":"local","kind":"local","declarations":{"container":["containers"],"daemon":["daemons"],"instance":["instances"],"volume":["volumes"]}}, {"docker": docker, "postgres": postgres, "selfHosted": self_hosted}, declarations))

def machine(name: str, capacity: Capacity, /, *, adopt: str | None = None, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, connection: MachineConnection | None = None, existing: str | None = None, protect: bool | None = None) -> Machine:
    """Machine available for deployment in an environment.

    Args:
        name: Unique machine name within the backend. The document writes it as `machine:<name>`.
        capacity: Server at a provider, or an existing machine reached over SSH.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        connection: SSH login, authentication, host verification, routing, and connection settings.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    """
    return cast(Machine, zirbana._values.build({"builder":"machine","kind":"machine","arguments":["id","capacity"],"identity":["id","machine"]}, {"id": name, "capacity": capacity, "adopt": adopt, "aliases": aliases, "connection": connection, "existing": existing, "protect": protect}))

def machine_image(name: str, machine: Machine, /, *, adopt: str | None = None, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, existing: str | None = None, protect: bool | None = None) -> MachineImage:
    """Machine image captured from a boot disk.

    Args:
        name: Unique image name within its environment. The document writes it as `image:<name>`.
        machine: Stopped machine whose boot disk becomes the image. For an image that already exists, any machine in its account and location.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    """
    return cast(MachineImage, zirbana._values.build({"builder":"machineImage","kind":"machineImage","arguments":["id","machine"],"identity":["id","image"]}, {"id": name, "machine": machine, "adopt": adopt, "aliases": aliases, "existing": existing, "protect": protect}))

def nat(*, address: str | None = None, adopt: str | None = None, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, existing: str | None = None, protect: bool | None = None, size: int | None = None) -> Nat:
    return cast(Nat, zirbana._values.build({"builder":"nat","kind":"nat"}, {"address": address, "adopt": adopt, "aliases": aliases, "existing": existing, "protect": protect, "size": size}))

def otlp(endpoint: str, /, *, protocol: OtlpProtocol | None = None) -> Otlp:
    return cast(Otlp, zirbana._values.build({"builder":"otlp","kind":"otlp","arguments":["endpoint"]}, {"endpoint": endpoint, "protocol": protocol}))

def override(app: App, /, *, resources: Mapping[str, Origin] | None = None, settings: Mapping[str, SettingValue] | None = None) -> Override:
    """Values of one app that differ in an environment.

    Args:
        app: App receiving the overrides.
        resources: Databases and buckets made elsewhere on the server that serves the app, by the app's resource key. `existing` gives the app a login and changes nothing else. `adopt` takes over the object and the login with its name.
        settings: Replacement values keyed by the app's plain setting names.
    """
    return cast(Override, zirbana._values.build({"builder":"override","kind":"override","arguments":["app"]}, {"app": app, "resources": resources, "settings": settings}))

def place(workload: ResourceKind | App | ProcessHandle | Container | Daemon | Instance, /, *, on: Machine | Sequence[Machine] | None = None, replicas: Replicas | None = None) -> Place:
    """Placement rule for a workload or service instance, including its eligible machines and replica count.

    Args:
        workload: Process, container, daemon, named instance, or resource category to place.
        on: Eligible machines. Omit to use every machine in the environment.
        replicas: Copies of a continuous process. Defaults to 1. Other workloads support one copy. Hosted services manage their own replicas.
    """
    return cast(Place, zirbana._values.build({"builder":"place","kind":"place","arguments":["workload"],"converted":{"workload":{"sole":{"kind":"process","implied":"web","field":"processes","row":"Process","builder":"app"}}}}, {"workload": workload, "on": on, "replicas": replicas}))

def postgres(*, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, extensions: MutableSequence[Extension] | tuple[Extension, ...] | None = None, limits: PostgresLimits | None = None, protect: bool | None = None, queries: str | None = None, settings: Mapping[str, SettingValue] | None = None, structure: str | Structure | None = None) -> RequestPostgres:
    """A PostgreSQL database.

    Args:
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        extensions: PostgreSQL extensions to install. List each extension once.
        limits: Limits for this database's use of its PostgreSQL server.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
        queries: Folder of named SQL statements relative to the Node or Python app. Generation describes them in an isolated PostgreSQL database.
        settings: Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration.
        structure: Desired schema, specified by a SQL folder path or a schema configuration with allowed changes.
    """
    return cast(RequestPostgres, zirbana._values.build({"builder":"postgres","kind":"Request","tag":"postgres"}, {"aliases": aliases, "extensions": extensions, "limits": limits, "protect": protect, "queries": queries, "settings": settings, "structure": structure}))

def bucket(name: str | None = None, /, *, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, expire: Days | None = None, lock: bool | None = None, protect: bool | None = None, public: bool | None = None) -> RequestBucket:
    """Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app.

    Args:
        name: Shared bucket name. Omit to create a bucket private to the app.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        expire: Expire objects after this many whole days. Omit to keep objects until deleted.
        lock: Prevent app credentials from deleting or replacing stored objects. Defaults to `false`.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
        public: Allow unauthenticated object reads. Listing and writes still require credentials. Defaults to `false`.
    """
    return cast(RequestBucket, zirbana._values.build({"builder":"bucket","kind":"Request","tag":"bucket","leading":"name"}, {"name": name, "aliases": aliases, "expire": expire, "lock": lock, "protect": protect, "public": public}))

def cache(*, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, protect: bool | None = None) -> RequestCache:
    """Cache with isolated keys and pub/sub channels. The server can evict cached keys.

    Args:
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    """
    return cast(RequestCache, zirbana._values.build({"builder":"cache","kind":"Request","tag":"cache"}, {"aliases": aliases, "protect": protect}))

def kv(*, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, protect: bool | None = None) -> RequestKv:
    """Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired.

    Args:
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    """
    return cast(RequestKv, zirbana._values.build({"builder":"kv","kind":"Request","tag":"kv"}, {"aliases": aliases, "protect": protect}))

def stream(*, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, database: str | RequestPostgres | None = None, partition: int | None = None, protect: bool | None = None, retention: Duration | None = None, size: Size | None = None) -> RequestStream:
    """Append-only event stream with configurable retention.

    Args:
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        database: The app's PostgreSQL request it publishes from. Omit to use the app's only PostgreSQL request.
        partition: Entries per partition. Retention removes whole partitions. Defaults to 200,000.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
        retention: Retention for unread entries. Defaults to 7 days.
        size: Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit.
    """
    return cast(RequestStream, zirbana._values.build({"builder":"stream","kind":"Request","tag":"stream"}, {"aliases": aliases, "database": database, "partition": partition, "protect": protect, "retention": retention, "size": size}))

def queue(name: str | None = None, /, *, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, database: str | RequestPostgres | None = None, protect: bool | None = None, retention: Duration | None = None) -> RequestQueue:
    """Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs.

    Args:
        name: Name shared by sending and receiving apps.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        database: The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
        retention: Retention of completed and dead-letter jobs. Defaults to 7 days.
    """
    return cast(RequestQueue, zirbana._values.build({"builder":"queue","kind":"Request","tag":"queue","leading":"name","shared":["name","queue"]}, {"name": name, "aliases": aliases, "database": database, "protect": protect, "retention": retention}))

def receive(queue: RequestQueue, /, *, database: str | RequestPostgres | None = None) -> RequestReceive:
    """Receive and process jobs from a named queue. Exactly one app can receive from each named queue.

    Args:
        queue: Named queue this app receives from.
        database: The app's PostgreSQL request for processing jobs. State it when the app has more than one.
    """
    return cast(RequestReceive, zirbana._values.build({"builder":"receive","kind":"Request","tag":"receive","arguments":["queue"],"converted":{"queue":{"copied":{"tag":"queue","dropped":["database"]}}}}, {"queue": queue, "database": database}))

def identity(*, callback: str | None = None, native: MutableSequence[str] | tuple[str, ...] | None = None) -> RequestIdentity:
    """Request sign-in for an app or native client. Identity provider deployment is unavailable.

    Args:
        callback: Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE.
        native: Redirect URIs for an optional separate native client.
    """
    return cast(RequestIdentity, zirbana._values.build({"builder":"identity","kind":"Request","tag":"identity"}, {"callback": callback, "native": native}))

def reserved_address(name: str, /, *, adopt: str | None = None, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, credential: str | None = None, detached: bool | None = None, existing: str | None = None, family: AddressFamily | None = None, interface: str | None = None, on: Machine, protect: bool | None = None, resource_group: str | None = None) -> ReservedAddress:
    """Public address that outlives its machine.

    Args:
        name: Unique address name within its environment. The document writes it as `address:<name>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        credential: Credential variable prefix for the address. Omit to use the account selected by `on`.
        detached: Reserve the address in the machine's location without assigning it.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        family: Address family of a new address. Defaults to IPv4.
        interface: Provider network interface ID. Specify it when the machine has no unique primary interface.
        on: Machine to assign the address to. It also selects the provider account and location.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
        resource_group: Azure resource group for the public address. Omit elsewhere.
    """
    return cast(ReservedAddress, zirbana._values.build({"builder":"reservedAddress","kind":"reservedAddress","arguments":["id"],"identity":["id","address"]}, {"id": name, "adopt": adopt, "aliases": aliases, "credential": credential, "detached": detached, "existing": existing, "family": family, "interface": interface, "on": on, "protect": protect, "resourceGroup": resource_group}))

def retire_machine(machine: Machine, capacity: Capacity, provider_id: str, /, *, storage: StorageDisposition | None = None) -> RetireMachine:
    return cast(RetireMachine, zirbana._values.build({"builder":"retireMachine","kind":"retireMachine","arguments":["machine","capacity","providerId"]}, {"machine": machine, "capacity": capacity, "providerId": provider_id, "storage": storage}))

def route(target: Literal["identity"] | App | ProcessHandle | Container, /, *, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, edge: Edge | None = None, path: str | None = None, protect: bool | None = None, subdomain: str | None = None, timeout: Duration | None = None, visibility: Visibility | None = None, zone: Zone | None = None) -> Route:
    """Map a hostname and path to an app process, container, or identity endpoint.

    Args:
        target: Process, container, or identity endpoint that receives matching requests.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        path: URL path prefix that matches the path and its descendants. Defaults to `/`.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
        subdomain: Subdomain within the DNS zone. Defaults to the zone apex for workloads and `auth` for identity.
        timeout: Time the reverse proxy waits for an upstream response. Omit to use the proxy's default.
        zone: DNS zone override for this route. Defaults to the environment's zone.
    """
    return cast(Route, zirbana._values.build({"builder":"route","kind":"route","arguments":["target"],"converted":{"target":{"sole":{"kind":"process","implied":"web","field":"processes","row":"Process","builder":"app"}}}}, {"target": target, "aliases": aliases, "edge": edge, "path": path, "protect": protect, "subdomain": subdomain, "timeout": timeout, "visibility": visibility, "zone": zone}))

def scrape(endpoint: str, service: str, /, *, maximum: Size | None = None, timeout: Duration | None = None) -> Scrape:
    """An application or service endpoint that publishes Prometheus metrics in this environment.

    Args:
        endpoint: Exact HTTP or HTTPS metrics endpoint, including its path.
        service: Name identifying the service in the captured metrics.
        maximum: Maximum response size to ingest from this endpoint.
        timeout: Time allowed for one scrape before recording the endpoint as unavailable.
    """
    return cast(Scrape, zirbana._values.build({"builder":"scrape","kind":"scrape","arguments":["endpoint","service"]}, {"endpoint": endpoint, "service": service, "maximum": maximum, "timeout": timeout}))

def secret() -> SettingSecret:
    """Value resolved from the environment's secret store."""
    return cast(SettingSecret, zirbana._values.build({"builder":"secret","kind":"Setting","tag":"secret"}, {}))

def files(folder: str, from_: Base | None = None, /) -> SourceFiles:
    """Static files served directly or produced by an app build.

    Args:
        folder: Directory to serve, relative to the repository root or the project built by `from`.
        from_: Source project that builds the files to serve.
    """
    return cast(SourceFiles, zirbana._values.build({"builder":"files","kind":"Source","tag":"files","arguments":["folder","from"]}, {"folder": folder, "from": from_}))

def image(reference: str, /) -> SourceImage:
    """Existing container image pinned by digest.

    Args:
        reference: Container image reference pinned by digest.
    """
    return cast(SourceImage, zirbana._values.build({"builder":"image","kind":"Source","tag":"image","arguments":["reference"]}, {"reference": reference}))

def ssh_agent(*, key: str | None = None, socket: str | None = None) -> SshIdentitySshAgent:
    """Authenticate through a local SSH agent.

    Args:
        key: OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent.
        socket: SSH agent socket path. Defaults to `SSH_AUTH_SOCK`.
    """
    return cast(SshIdentitySshAgent, zirbana._values.build({"builder":"sshAgent","kind":"SshIdentity","tag":"sshAgent"}, {"key": key, "socket": socket}))

def ssh_certificate(certificate: str, /) -> SshIdentitySshCertificate:
    """OpenSSH user certificate for the private key stored under the machine name.

    Args:
        certificate: Contents of the OpenSSH user certificate file, usually named `-cert.pub`.
    """
    return cast(SshIdentitySshCertificate, zirbana._values.build({"builder":"sshCertificate","kind":"SshIdentity","tag":"sshCertificate","arguments":["certificate"]}, {"certificate": certificate}))

def static_route(to: IpNet, via: Machine, /) -> StaticRoute:
    return cast(StaticRoute, zirbana._values.build({"builder":"staticRoute","kind":"staticRoute","arguments":["to","via"]}, {"to": to, "via": via}))

def s3_compatible(bucket: str, /, *, credential: str | None = None, endpoint: str, region: str) -> StoreS3Compatible:
    """Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`.

    Args:
        credential: Credential variable prefix for the S3-compatible store.
    """
    return cast(StoreS3Compatible, zirbana._values.build({"builder":"s3Compatible","kind":"Store","tag":"s3Compatible","arguments":["bucket"]}, {"bucket": bucket, "credential": credential, "endpoint": endpoint, "region": region}))

def postgres_store(url: DatabaseUrl, /, *, credential: str | None = None) -> StorePostgresStore:
    """Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`.

    Args:
        credential: Credential variable prefix for the login's password.
    """
    return cast(StorePostgresStore, zirbana._values.build({"builder":"postgresStore","kind":"Store","tag":"postgresStore","arguments":["url"]}, {"url": url, "credential": credential}))

def subnet(cidr: IpNet, /, *declarations: Nat | StaticRoute, adopt: str | None = None, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, existing: str | None = None, location: str | None = None, machines: Sequence[Machine] | None = None, protect: bool | None = None) -> Subnet:
    return cast(Subnet, zirbana._values.build({"builder":"subnet","kind":"subnet","arguments":["cidr"],"declarations":{"nat":"nat","staticRoute":["routes"]}}, {"cidr": cidr, "adopt": adopt, "aliases": aliases, "existing": existing, "location": location, "machines": machines, "protect": protect}, declarations))

def telemetry(endpoint: str, /, *, logs: Otlp | None = None, metrics: Otlp | None = None, protocol: OtlpProtocol | None = None, request: Size | None = None, response: Size | None = None, traces: Otlp | None = None) -> Telemetry:
    return cast(Telemetry, zirbana._values.build({"builder":"telemetry","kind":"telemetry","arguments":["endpoint"]}, {"endpoint": endpoint, "logs": logs, "metrics": metrics, "protocol": protocol, "request": request, "response": response, "traces": traces}))

def volume(name: str, /, *, adopt: str | None = None, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, existing: str | None = None, on: Machine | None = None, protect: bool | None = None) -> Volume:
    """Docker volume that outlives the containers using it. Declared volumes are unavailable.

    Args:
        name: Unique volume name within its environment. The document writes it as `volume:<name>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        on: Machine holding the volume. Omit to use the machine of the workload that mounts it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    """
    return cast(Volume, zirbana._values.build({"builder":"volume","kind":"volume","arguments":["id"],"identity":["id","volume"]}, {"id": name, "adopt": adopt, "aliases": aliases, "existing": existing, "on": on, "protect": protect}))

def vpc(name: str, blocks: MutableSequence[IpNet] | tuple[IpNet, ...], /, *declarations: Subnet, adopt: str | None = None, aliases: MutableSequence[Address] | tuple[Address, ...] | None = None, existing: str | None = None, operators: MutableSequence[IpNet] | tuple[IpNet, ...] | None = None, peers: Sequence[Vpc] | None = None, protect: bool | None = None, provider: NetworkProvider | None = None) -> Vpc:
    """Private address space with its subnets and routes.

    Args:
        name: Unique network name within its environment. The document writes it as `network:<name>`.
        blocks: Nonoverlapping IPv4 or IPv6 CIDR blocks for the network.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        operators: Source CIDRs for public SSH on a virtual network this environment creates. Required when a machine in the network exposes SSH.
        peers: Other networks in this environment to peer with. Declare each peering once.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    """
    return cast(Vpc, zirbana._values.build({"builder":"vpc","kind":"vpc","arguments":["id","blocks"],"identity":["id","network"],"declarations":{"subnet":["subnets"]}}, {"id": name, "blocks": blocks, "adopt": adopt, "aliases": aliases, "existing": existing, "operators": operators, "peers": peers, "protect": protect, "provider": provider}, declarations))

def external_zone(domain: str, /) -> ZoneExternalZone:
    """Domain managed outside the engine. DNS records are observed through DNS queries.

    Args:
        domain: Domain of the zone. The document writes it as `zone:<domain>`.
    """
    return cast(ZoneExternalZone, zirbana._values.build({"builder":"externalZone","kind":"Zone","tag":"externalZone","arguments":["id"],"identity":["id","zone"]}, {"id": domain}))
