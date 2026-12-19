# --- [DECLARATIONS] --------------------------------------------------------------------

from collections.abc import Callable, Mapping, Sequence
from typing import Literal, NewType, NotRequired, ReadOnly, TypedDict, cast, overload
from zirbana import _kernel
from zirbana._generated import _version

AppId = NewType("AppId", str)

ContainerId = NewType("ContainerId", str)

DaemonId = NewType("DaemonId", str)

EnvironmentId = NewType("EnvironmentId", str)

InstanceId = NewType("InstanceId", str)

MachineId = NewType("MachineId", str)

ZoneId = NewType("ZoneId", str)

class App(TypedDict):
    """An app of a backend: its identity and source, the parts it needs, the settings it reads, and the processes it runs."""

    id: AppId
    """Identity of this app: `app:` and the name its writer chose."""
    needs: NotRequired[Mapping[str, Request]]
    """Each share of a part this app requests, under the key its code reads it by."""
    processes: NotRequired[ReadOnly[Mapping[str, _kernel.Row[ProcessReference]]]]
    """Each process this app runs, by its name, each of which its builder returns with a reference that a place row and a route print."""
    settings: NotRequired[Mapping[str, Setting]]
    """Each setting this app reads, under its key."""
    source: Source
    """What the engine builds this app's image from."""

type Attempts = Literal["unlimited"] | int
"""How many starts a supervisor tries: a count, or no limit."""

class AwsEc2(TypedDict):
    """An EC2 instance type in an AWS region."""

    instanceType: str
    """The EC2 instance type, such as `c8g.large`."""
    region: str
    """The AWS region to query."""
    zone: NotRequired[str | None]
    """An Availability Zone in that region. Omit it to discover all zone offerings."""

class AwsObjectStorage(TypedDict):
    """Amazon S3 for app object storage in an AWS region."""

    region: str
    """The AWS region."""

type _AwsRdsClass = str
type _AwsRdsRegion = str
AwsRds = TypedDict("AwsRds", {"class": _AwsRdsClass, "region": _AwsRdsRegion})
"""Amazon RDS for PostgreSQL in an AWS region."""

class AwsS3(TypedDict):
    bucket: str
    region: NotRequired[str | None]
    """AWS region. When omitted the AWS SDK resolves the region."""

class AzureDnsZone(TypedDict):
    id: ZoneId
    """The identity of the zone, including its domain."""
    resourceGroup: str
    subscription: str

class AzureFlexibleServer(TypedDict):
    """Azure Database for PostgreSQL Flexible Server in a subscription and region."""

    region: str
    """The Azure location name."""
    size: str
    """The Flexible Server SKU name."""
    subscription: str
    """The Azure subscription ID."""
    tier: str
    """The Flexible Server SKU tier."""

class AzureVirtualMachine(TypedDict):
    """An Azure virtual machine size in a subscription and location."""

    region: str
    """The Azure location name to query."""
    size: str
    """The virtual machine SKU name."""
    subscription: str
    """The Azure subscription ID whose restrictions apply."""
    zone: NotRequired[str | None]
    """A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings."""

class BackblazeB2(TypedDict):
    """A bucket of Backblaze B2 a person named, in the region its key's account fixes, held as written for Backblaze to refuse."""

    bucket: str
    """Name of the bucket: 6 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, never starting `b2-`, unique across every account."""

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

type Capacity = CapacitySsh | CapacityDigitaloceanServer | CapacityAwsEc2 | CapacityAzureVirtualMachine | CapacityGoogleCompute | CapacityHostingerVps
"""What a machine runs on: a server a vendor rents, or a machine a project owns."""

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

class CloudflareR2(TypedDict):
    """A Cloudflare R2 bucket reached with native S3 credentials."""

    bucket: str
    """Name of the bucket: 3 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, unique within its account."""

class CloudflareZone(TypedDict):
    account: NotRequired[str | None]
    """The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain."""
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

    region: str
    """The DigitalOcean region slug."""
    size: str
    """The database plan size slug."""

class DigitaloceanServer(TypedDict):
    """A Droplet size and its optional region, resolved from DigitalOcean's current offerings."""

    region: NotRequired[str | None]
    """A region slug. Omit it to discover the size in every offered region."""
    size: str
    """The size slug of the Droplet."""

class DigitaloceanSpaces(TypedDict):
    """DigitalOcean Spaces for app object storage in a DigitalOcean region."""

    region: str
    """The Spaces region slug."""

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
    timeout: NotRequired[Duration | None]
    """How long one act of this definition can take, counted from the command's start: when it passes, the run stops waiting on each call and fails naming it.

    Unstated, a run ends at its invoker's deadline alone: the `INT` or `TERM` a person, an agent's client, or CI at its job's limit sends.
    """

class DomainZone(TypedDict):
    id: ZoneId
    """The identity of the zone, including its domain."""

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

class Environment(TypedDict):
    """An environment of the backend, holding what its writer stated, each field left out at its own default or at the one the resolver derives."""

    apps: NotRequired[Sequence[AppId] | None]
    """Apps of the backend that run here, at least one: every app unless stated."""
    backup: NotRequired[Bucket | None]
    """Bucket every stateful part of this environment backs up into, where the plan warns of none."""
    containers: NotRequired[Sequence[Container]]
    """Containers of this environment."""
    daemons: NotRequired[Sequence[Daemon]]
    """Programs a host's supervisor runs here."""
    forms: NotRequired[Sequence[Form]]
    """Form of each category, and of each slot of the backend, where it differs here from the backend's `forms`."""
    id: EnvironmentId
    """Identity of this environment: `environment:` and the name its writer chose, which is never `local`."""
    instances: NotRequired[Sequence[Instance]]
    """Instances that need their own values, each replacing the instance its member derives here."""
    label: NotRequired[str | None]
    """Name prefixing each of its names, so it shares a zone and a list of routes with another environment."""
    machines: NotRequired[Sequence[Machine]]
    """Machines this environment places things on, each stated whole here and in no other environment."""
    members: NotRequired[Sequence[Member]]
    """Member serving each category in place of the catalog's default."""
    networks: NotRequired[Sequence[VirtualNetwork]]
    """Private address spaces, subnet membership and static routes. Each network has its own routing table."""
    place: NotRequired[Sequence[Place]]
    """Where a process, a container, a daemon, or an instance runs, and how many copies, beside the placement the engine derives and records."""
    postgres: NotRequired[Mapping[str, PostgresSetting]]
    """Server-start settings for PostgreSQL instances on machines in this environment."""
    routes: NotRequired[Sequence[Route]]
    """Host names and paths that reach a process, a container, or the directory, beside the routes the resolver derives."""
    scheduling: NotRequired[Scheduling]
    """Docker Engine on each machine, or one K3s cluster across them: `'machine'` unless stated."""
    settings: NotRequired[Sequence[Override]]
    """Values of an app's plain settings here, one row per app."""
    window: NotRequired[Window | None]
    """Hours in UTC when a step that pauses an instance's writes runs: the daily hour its instances took fewest writes, recorded and printed by every plan, unless stated."""
    zone: NotRequired[Zone | None]
    """Zone its routes, its directory, and its mail answer under, where a route names no zone of its own."""

type Extension = str | ExtensionNameVersion
"""An extension name from the server catalog, optionally pinned to a PostgreSQL extension version."""

class ExtensionNameVersion(TypedDict):
    name: str
    version: str

type _FilesFolder = str
type _FilesFrom = Base
Files = TypedDict("Files", {"folder": _FilesFolder, "from": NotRequired[_FilesFrom | None]})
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

class GoogleCloudSql(TypedDict):
    """Cloud SQL for PostgreSQL in a Google Cloud project and region."""

    project: str
    """The Google Cloud project ID."""
    region: str
    """The Google Cloud region."""
    tier: str
    """The Cloud SQL instance tier."""

class GoogleCompute(TypedDict):
    """A Compute Engine machine type in a Google Cloud project and zone."""

    machineType: str
    """The Compute Engine machine type name."""
    project: str
    """The Google Cloud project ID."""
    zone: str
    """The Compute Engine zone to query."""

class GoogleDnsZone(TypedDict):
    id: ZoneId
    """The identity of the zone, including its domain."""
    managedZone: str
    """The managed zone name or ID inside the project."""
    project: str

class HostingerVps(TypedDict):
    """A VPS plan in the Hostinger billing catalog."""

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

class Instance(TypedDict):
    """An instance a writer names, for a part that needs its own values."""

    id: InstanceId
    """Identity of this instance: `instance:` and the name its writer chose, its part no part of it."""
    major: NotRequired[int | None]
    """Major version it holds or raises, the one place a writer names a version, which a hosted form serves where its vendor serves it."""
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
    postgres: NotRequired[Mapping[str, PostgresSetting]]
    """Server-start settings for PostgreSQL instances on this computer."""

class Logs(TypedDict):
    """Log file limits for a Docker container or a launchd job."""

    maxFiles: NotRequired[int]
    """Maximum number of files including the active log. By default only the active log remains."""
    maxSize: NotRequired[Size]
    """Size at which a file rotates: 50 MB unless stated."""

class Machine(TypedDict):
    """A machine of an environment, and what it runs on."""

    capacity: Capacity
    """What it runs on: a server a vendor rents, or a machine a project owns."""
    id: MachineId
    """Identity of this machine: `machine:` and the name its writer chose."""
    server: NotRequired[Server | None]
    """An existing provider instance to use, or a server to provision. Without it a provider capacity only describes an offering."""

type Member = Literal["rustfs"]
"""A member of the catalog that serves its category in place of the category's default."""

type Move = Literal["physical", "logical", "copy", "import"]
"""How a stateful instance moves to another machine or form, from the closed set a writer states one from."""

type Network = NetworkTailscaleTailnet | NetworkNetbirdNetwork
"""Private access over an existing overlay. Independent of cloud and container networking."""

type _NetworkTailscaleTailnetFields = NetworkTailscaleTailnetFields
NetworkTailscaleTailnet = TypedDict("NetworkTailscaleTailnet", {"tailscale.tailnet": _NetworkTailscaleTailnetFields})

class NetworkTailscaleTailnetFields(TypedDict):
    tailnet: str

type _NetworkNetbirdNetworkFields = NetworkNetbirdNetworkFields
NetworkNetbirdNetwork = TypedDict("NetworkNetbirdNetwork", {"netbird.network": _NetworkNetbirdNetworkFields})

class NetworkNetbirdNetworkFields(TypedDict):
    endpoint: str
    """Management API root, including its API path. Hosted and self-managed endpoints use the same contract."""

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
    settings: NotRequired[Mapping[str, PostgresSetting]]
    """Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration."""
    structure: NotRequired[str | Structure | None]
    """Wanted structure of the database, written as its folder alone or with the hazards a change may carry."""

type PostgresSetting = str | int | bool
"""A PostgreSQL setting. Use text for units, lists, decimal values and other PostgreSQL syntax."""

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
    once: NotRequired[bool]
    """Whether it runs once per release, to completion, in place of running continuously: `false` unless stated."""
    port: NotRequired[int | None]
    """Port it listens on, which a route reaches: none unless stated, so no route reaches it."""

class ProcessReference(TypedDict):
    """A process of an app, by the app's identity and the process's name, which the `app` builder attaches to each row it returns."""

    app: AppId
    """The app that declares it."""
    process: str
    """Its name under that app's `processes`."""

class Queue(TypedDict):
    """A queue an app requests by its name, its retention, its database, or more, each stated with a value: the backend's where it states a name, and its app's alone otherwise."""

    database: NotRequired[str | RequestPostgres]
    """The PostgreSQL request of its app its work commits in, where it holds several, which a builder takes as that request's value and prints as its key: a private queue's alone, since a named queue's receiver states its own."""
    name: NotRequired[ReadOnly[str]]
    """Name of the queue, under which the backend owns it."""
    retention: NotRequired[Duration]
    """How long finished and dead work is kept: 7 days unless stated."""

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

type Request = RequestPostgres | RequestBucket | Literal["cache", "kv", "queue"] | RequestStream | RequestQueue | RequestReceive | RequestIdentity
"""A share of a part an app requests: unnamed, it is private to its app, and a named bucket or queue belongs to the backend."""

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

type Restart = Literal["never", "on-failure", "always"]
"""Whether a kept thing starts again after it exits."""

class Route(TypedDict):
    """A host name and path under its environment's zone, or a zone of its own, that reach a process, a container, or the directory."""

    path: NotRequired[str | None]
    """Path from `/` it answers under, every path below it included: `/` unless stated."""
    subdomain: NotRequired[str | None]
    """Labels under the zone it answers: the zone's apex unless stated, and the directory's `auth`."""
    target: ProcessReference | ContainerId | Literal["identity"]
    """What it reaches, at that thing's `port`."""
    timeout: NotRequired[Duration | None]
    """How long the reverse proxy waits for an answer: its member's own unless stated."""
    zone: NotRequired[Zone | None]
    """Zone it answers under, where it is another than its environment's."""

class Route53Zone(TypedDict):
    hostedZone: str
    """The Route 53 hosted zone ID, which distinguishes zones with the same domain."""
    id: ZoneId
    """The identity of the zone, including its domain."""
    region: NotRequired[str | None]
    """The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint."""

class S3Compatible(TypedDict):
    bucket: str
    endpoint: str
    region: str

type Scheduling = Literal["machine", "cluster"]
"""How an environment places what runs on its machines."""

type Scope = Literal["user", "system"]
"""Whose supervisor runs a daemon."""

type Server = ServerExisting | ServerDigitaloceanDroplet
"""A server that supplies a machine's declared provider capacity."""

class ServerExisting(TypedDict):
    existing: ServerExistingFields

class ServerExistingFields(TypedDict):
    id: str
    """The Droplet ID, EC2 instance ID, Compute Engine instance name, Azure VM resource ID or Hostinger VPS ID."""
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
    vpc: NotRequired[str | None]
    """VPC UUID. Omit to use the regional default VPC."""

type Setting = SettingSetting | Literal["secret"]
"""A setting an app reads: a plain value with its default, or a secret the secret store holds."""

class SettingSetting(TypedDict):
    """A plain value, with its default."""

    setting: str

type Signal = Literal["HUP", "INT", "QUIT", "KILL", "USR1", "USR2", "TERM", "WINCH"]
"""A signal that asks a program to stop, by its name without `SIG`."""

type Size = str
"""A size above zero, as bytesize reads text: a count of bytes, or a number and a unit, SI (`'50 MB'`) or IEC (`'8GiB'`)."""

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

type Start = Literal["boot", "login", "manual"]
"""When a kept thing starts."""

class StaticRoute(TypedDict):
    to: IpNet
    via: MachineId
    """The next hop, a machine attached to this subnet."""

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

class Stream(TypedDict):
    """How long a stream keeps an entry no group read, each send trimming by it."""

    retention: NotRequired[Duration]
    """How long an entry no group read is kept: 7 days unless stated."""

class Structure(TypedDict):
    """Wanted structure of a database: a folder of SQL in its app's folder, and the hazards a change of it may carry."""

    allow: NotRequired[Sequence[str]]
    """Hazard kinds a change that loses data may carry, in the diff tool's own words."""
    folder: str
    """Folder of SQL."""

class Subnet(TypedDict):
    cidr: IpNet
    machines: NotRequired[Sequence[MachineId]]
    routes: NotRequired[Sequence[StaticRoute]]

type UserName = str
"""Name of a user of a host: one a daemon runs as, or one a machine is reached as."""

class VirtualNetwork(TypedDict):
    blocks: Sequence[IpNet]
    """Disjoint IPv4 or IPv6 CIDR blocks in this routing domain."""
    name: str
    subnets: NotRequired[Sequence[Subnet]]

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

type _ZoneDigitaloceanZoneDigitaloceanZone = DomainZone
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

    externalZone: DomainZone

class AppProcesses(App):
    processes: ReadOnly[Mapping[str, _kernel.Row[ProcessReference]]]

@overload
def app(name: str, source: Source, /, *, needs: Mapping[str, Request] | None = None, processes: Mapping[str, Process], settings: Mapping[str, Setting] | None = None) -> AppProcesses:
    ...
@overload
def app(name: str, source: Source, /, *, needs: Mapping[str, Request] | None = None, processes: Mapping[str, Process] | None = None, settings: Mapping[str, Setting] | None = None) -> App:
    ...
def app(name: str, source: Source, /, *, needs: Mapping[str, Request] | None = None, processes: Mapping[str, Process] | None = None, settings: Mapping[str, Setting] | None = None) -> App:
    """An app of a backend: its identity and source, the parts it needs, the settings it reads, and the processes it runs.

    Args:
        name: Identity of this app: `app:` and the name its writer chose.
        source: What the engine builds this app's image from.
        needs: Each share of a part this app requests, under the key its code reads it by.
        processes: Each process this app runs, by its name, each of which its builder returns with a reference that a place row and a route print.
        settings: Each setting this app reads, under its key.
    """
    return _kernel.written({"id": AppId(_kernel.named("app", name, "app", "name")), "source": _kernel.keyed(source, settings, [["files", "from", "node", "env", None], ["files", "from", "python", "env", None], ["files", "from", "dotnet", "env", None], ["files", "from", "rust", "env", None], ["node", "env", None], ["python", "env", None], ["dotnet", "env", None], ["rust", "env", None]]), **({"needs": _kernel.keyed(needs, needs, [[None, "queue", "database"], [None, "receive", "database"], [None, "receive", "queue", "queue", "database"]])} if needs is not None else {}), **({"processes": cast(Mapping[str, _kernel.Row[ProcessReference]], _kernel.attach(processes, lambda key: {"app": AppId(_kernel.named("app", name, "app", "name")), "process": key}, "app", "processes"))} if processes is not None else {}), **({"settings": settings} if settings is not None else {})})

def node(folder: str, /, *, build: Sequence[str] | None = None, cache: Sequence[str] | None = None, env: Mapping[str, Setting] | None = None) -> BaseNode:
    """A package folder of a pnpm workspace.

    Args:
        folder: Folder, from the repository's root.
        build: Argument list run after the install at the workspace root, in place of the base's own build.
        cache: Folders kept between builds, each from the repository's root.
        env: Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key.
    """
    return _kernel.written({"node": {"folder": folder, **({"build": build} if build is not None else {}), **({"cache": cache} if cache is not None else {}), **({"env": env} if env is not None else {})}})

def python(folder: str, /, *, build: Sequence[str] | None = None, cache: Sequence[str] | None = None, env: Mapping[str, Setting] | None = None) -> BasePython:
    """A project folder of a uv workspace.

    Args:
        folder: Folder, from the repository's root.
        build: Argument list run after the install at the workspace root, in place of the base's own build.
        cache: Folders kept between builds, each from the repository's root.
        env: Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key.
    """
    return _kernel.written({"python": {"folder": folder, **({"build": build} if build is not None else {}), **({"cache": cache} if cache is not None else {}), **({"env": env} if env is not None else {})}})

def dotnet(project: str, /, *, build: Sequence[str] | None = None, cache: Sequence[str] | None = None, env: Mapping[str, Setting] | None = None) -> BaseDotnet:
    """A .NET project file.

    Args:
        project: Project file, from the repository's root.
        build: Argument list run after the restore, in place of `dotnet publish`.
        cache: Folders kept between builds, each from the repository's root.
        env: Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key.
    """
    return _kernel.written({"dotnet": {"project": project, **({"build": build} if build is not None else {}), **({"cache": cache} if cache is not None else {}), **({"env": env} if env is not None else {})}})

def rust(folder: str, /, *, bin: str | None = None, build: Sequence[str] | None = None, cache: Sequence[str] | None = None, env: Mapping[str, Setting] | None = None) -> BaseRust:
    """A crate folder of a Cargo workspace.

    Args:
        folder: Crate folder, from the repository's root.
        bin: Binary the image runs.
        build: Argument list run after the fetch, in place of building the binary.
        cache: Folders kept between builds, each from the repository's root.
        env: Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key.
    """
    return _kernel.written({"rust": {"folder": folder, **({"bin": bin} if bin is not None else {}), **({"build": build} if build is not None else {}), **({"cache": cache} if cache is not None else {}), **({"env": env} if env is not None else {})}})

def file(file: str, /) -> BinaryFile:
    """A file the engine uploads, by its path."""
    return _kernel.written({"file": file})

def s3_compatible(bucket: str, /, *, endpoint: str, region: str) -> BucketS3Compatible:
    """An existing S3-compatible bucket whose store honors PutObject If-Match and If-None-Match."""
    return _kernel.written({"s3.compatible": {"bucket": bucket, "endpoint": endpoint, "region": region}})

def ssh(*, host: str, port: int | None = None, user: UserName | None = None) -> CapacitySsh:
    """A machine a project owns, reached over SSH.

    Args:
        host: Its IP address or host name.
        port: TCP port of its SSH server: 22 unless stated.
        user: User it is reached as: `root` unless stated.
    """
    return _kernel.written({"ssh": {"host": host, **({"port": port} if port is not None else {}), **({"user": user} if user is not None else {})}})

def container(name: str, /, *, command: Sequence[str] | None = None, env: Mapping[str, str] | None = None, image: str, keep: Keep | None = None, lifetime: Lifetime | None = None, logs: Logs | None = None, port: int | None = None) -> Container:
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
    return _kernel.written({"id": ContainerId(_kernel.named("container", name, "container", "name")), **({"command": command} if command is not None else {}), **({"env": env} if env is not None else {}), "image": image, **({"keep": keep} if keep is not None else {}), **({"lifetime": lifetime} if lifetime is not None else {}), **({"logs": logs} if logs is not None else {}), **({"port": port} if port is not None else {})})

def daemon(name: str, /, *, after: Sequence[Daemon] | None = None, binary: Binary | None = None, command: Sequence[str], cwd: WorkingDirectory | None = None, env: Mapping[str, str] | None = None, keep: Keep | None = None, limits: Limits | None = None, logs: Logs | None = None, scope: Scope | None = None, user: UserName | None = None) -> Daemon:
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
    return _kernel.written({"id": DaemonId(_kernel.named("daemon", name, "daemon", "name")), **({"after": cast(Sequence[DaemonId], _kernel.refer(after, _kernel.Accepted(each=_kernel.Accepted(kinds=("daemon",))), "daemon", "after"))} if after is not None else {}), **({"binary": binary} if binary is not None else {}), "command": command, **({"cwd": cwd} if cwd is not None else {}), **({"env": env} if env is not None else {}), **({"keep": keep} if keep is not None else {}), **({"limits": limits} if limits is not None else {}), **({"logs": logs} if logs is not None else {}), **({"scope": scope} if scope is not None else {}), **({"user": user} if user is not None else {})})

def backend(backend: str, /, *, apps: Sequence[App] | None = None, environments: Sequence[Environment] | None = None, forms: Sequence[Form] | None = None, local: Local | None = None, network: Network | None = None, state: Bucket | None = None, timeout: Duration | None = None) -> Document:
    """One backend as its definition printed it, holding what its writer stated and nothing else.

    Args:
        backend: Name of the backend, which marks everything made for it.
        apps: Apps of the backend, each of which every environment runs unless it narrows its apps.
        environments: Environments of the backend beside `local`.
        forms: Default hosted services for environments. Each environment may override a category or slot.
        local: This computer, an environment every backend has whether or not it is stated.
        network: Private connectivity shared across machines and CI.
        state: An existing dedicated bucket supporting conditional object writes for remote state. Local state stays on this host.
        timeout: How long one act of this definition can take, counted from the command's start: when it passes, the run stops waiting on each call and fails naming it.

            Unstated, a run ends at its invoker's deadline alone: the `INT` or `TERM` a person, an agent's client, or CI at its job's limit sends.
    """
    return _kernel.written({"backend": backend, **({"apps": apps} if apps is not None else {}), **({"environments": environments} if environments is not None else {}), **({"forms": forms} if forms is not None else {}), **({"local": local} if local is not None else {}), **({"network": network} if network is not None else {}), "schema": _version.version, **({"state": state} if state is not None else {}), **({"timeout": timeout} if timeout is not None else {})}, _kernel.Declared)

def environment(name: str, /, *, apps: Sequence[App] | None = None, backup: Bucket | None = None, containers: Sequence[Container] | None = None, daemons: Sequence[Daemon] | None = None, forms: Sequence[Form] | None = None, instances: Sequence[Instance] | None = None, label: str | None = None, machines: Sequence[Machine] | None = None, members: Sequence[Member] | None = None, networks: Sequence[VirtualNetwork] | None = None, place: Sequence[Place] | None = None, postgres: Mapping[str, PostgresSetting] | None = None, routes: Sequence[Route] | None = None, scheduling: Scheduling | None = None, settings: Sequence[Override] | None = None, window: Window | None = None, zone: Zone | None = None) -> Environment:
    """An environment of the backend, holding what its writer stated, each field left out at its own default or at the one the resolver derives.

    Args:
        name: Identity of this environment: `environment:` and the name its writer chose, which is never `local`.
        apps: Apps of the backend that run here, at least one: every app unless stated.
        backup: Bucket every stateful part of this environment backs up into, where the plan warns of none.
        containers: Containers of this environment.
        daemons: Programs a host's supervisor runs here.
        forms: Form of each category, and of each slot of the backend, where it differs here from the backend's `forms`.
        instances: Instances that need their own values, each replacing the instance its member derives here.
        label: Name prefixing each of its names, so it shares a zone and a list of routes with another environment.
        machines: Machines this environment places things on, each stated whole here and in no other environment.
        members: Member serving each category in place of the catalog's default.
        networks: Private address spaces, subnet membership and static routes. Each network has its own routing table.
        place: Where a process, a container, a daemon, or an instance runs, and how many copies, beside the placement the engine derives and records.
        postgres: Server-start settings for PostgreSQL instances on machines in this environment.
        routes: Host names and paths that reach a process, a container, or the directory, beside the routes the resolver derives.
        scheduling: Docker Engine on each machine, or one K3s cluster across them: `'machine'` unless stated.
        settings: Values of an app's plain settings here, one row per app.
        window: Hours in UTC when a step that pauses an instance's writes runs: the daily hour its instances took fewest writes, recorded and printed by every plan, unless stated.
        zone: Zone its routes, its directory, and its mail answer under, where a route names no zone of its own.
    """
    return _kernel.written({"id": EnvironmentId(_kernel.named("environment", name, "environment", "name")), **({"apps": cast(Sequence[AppId], _kernel.refer(apps, _kernel.Accepted(each=_kernel.Accepted(kinds=("app",))), "environment", "apps"))} if apps is not None else {}), **({"backup": backup} if backup is not None else {}), **({"containers": containers} if containers is not None else {}), **({"daemons": daemons} if daemons is not None else {}), **({"forms": forms} if forms is not None else {}), **({"instances": instances} if instances is not None else {}), **({"label": label} if label is not None else {}), **({"machines": machines} if machines is not None else {}), **({"members": members} if members is not None else {}), **({"networks": networks} if networks is not None else {}), **({"place": place} if place is not None else {}), **({"postgres": postgres} if postgres is not None else {}), **({"routes": routes} if routes is not None else {}), **({"scheduling": scheduling} if scheduling is not None else {}), **({"settings": settings} if settings is not None else {}), **({"window": window} if window is not None else {}), **({"zone": zone} if zone is not None else {})})

def instance(part: Callable[..., RequestPostgres] | Callable[..., RequestBucket] | Callable[..., Literal["cache"]] | Callable[..., Literal["kv"]] | Callable[..., RequestStream] | Callable[..., RequestIdentity], name: str, /, *, major: int | None = None, move: Move | None = None, serves: Sequence[InstanceServesItemQueue | App] | None = None) -> Instance:
    """An instance a writer names, for a part that needs its own values.

    Args:
        part: Part it runs, by the word of its request's builder.
        name: Identity of this instance: `instance:` and the name its writer chose, its part no part of it.
        major: Major version it holds or raises, the one place a writer names a version, which a hosted form serves where its vendor serves it.
        move: Method of the move a change of its machine or form takes, in place of the method the plan derives.
        serves: Apps and named queues whose shares sit on it, taken from the first instance of its member: every app unless stated.
    """
    return _kernel.written({"part": cast(Part, _kernel.refer(part, _kernel.Accepted(builders=((postgres, "postgres"), (bucket, "bucket"), (cache, "cache"), (kv, "kv"), (stream, "stream"), (identity, "identity"))), "instance", "part")), "id": InstanceId(_kernel.named("instance", name, "instance", "name")), **({"major": major} if major is not None else {}), **({"move": move} if move is not None else {}), **({"serves": cast(Sequence[InstanceServesItemQueue | AppId], _kernel.refer(serves, _kernel.Accepted(each=_kernel.Accepted(kinds=("app",), tags=("queue",))), "instance", "serves"))} if serves is not None else {})})

def ephemeral() -> Literal["ephemeral"]:
    """Removed when it stops, or when its session's last connection closes."""
    return _kernel.written("ephemeral")

def expiring(time: Duration, /, *, renew: Renew | None = None) -> LifetimeExpiring:
    """Removed once a time passes, which a stated condition renews.

    Args:
        time: Time until it is removed.
        renew: What renews that time.
    """
    return _kernel.written({"expiring": {"time": time, **({"renew": renew} if renew is not None else {})}})

def stable() -> Literal["stable"]:
    """Removed by a stated act of a person alone."""
    return _kernel.written("stable")

def machine(name: str, capacity: Capacity, /, *, server: Server | None = None) -> Machine:
    """A machine of an environment, and what it runs on.

    Args:
        name: Identity of this machine: `machine:` and the name its writer chose.
        capacity: What it runs on: a server a vendor rents, or a machine a project owns.
        server: An existing provider instance to use, or a server to provision. Without it a provider capacity only describes an offering.
    """
    return _kernel.written({"id": MachineId(_kernel.named("machine", name, "machine", "name")), "capacity": capacity, **({"server": server} if server is not None else {})})

def rustfs() -> Literal["rustfs"]:
    """The member `rustfs`, for object storage."""
    return _kernel.written("rustfs")

def override(app: App, values: Mapping[str, str], /) -> Override:
    """Values of one app's plain settings in an environment.

    Args:
        app: The app whose settings it overrides.
        values: Text of each plain setting it overrides, by the setting's key.
    """
    return _kernel.written({"app": cast(AppId, _kernel.refer(app, _kernel.Accepted(kinds=("app",)), "override", "app")), "values": values})

def place(thing: _kernel.Row[ProcessReference] | Container | Daemon | Instance | Callable[..., RequestPostgres] | Callable[..., RequestBucket] | Callable[..., Literal["cache"]] | Callable[..., Literal["kv"]] | Callable[..., RequestStream] | Callable[..., RequestIdentity], /, *, on: Machine | Sequence[Machine] | Form | None = None, replicas: int | None = None) -> Place:
    """Where a thing of an environment runs, and how many copies run.

    Args:
        thing: What it places: a process of an app, a container, a daemon, an instance, or a part's builder passed uncalled for its derived instance.
        on: Where it runs, a hard constraint: a machine of its environment, a list of them, or a hosted form of the thing's category, every machine of its environment unless stated.
        replicas: How many copies run in all, a stateful instance's primary and its standbys: one on each machine `on` counts unless stated.
    """
    return _kernel.written({"thing": cast(ProcessReference | ContainerId | DaemonId | InstanceId | Part, _kernel.refer(thing, _kernel.Accepted(kinds=("container", "daemon", "instance"), rows=True, builders=((postgres, "postgres"), (bucket, "bucket"), (cache, "cache"), (kv, "kv"), (stream, "stream"), (identity, "identity"))), "place", "thing")), **({"on": cast(MachineId | Sequence[MachineId] | Form, _kernel.refer(on, _kernel.Accepted(kinds=("machine",), words=("cloudflare.r2", "doppler.project"), tags=("aws.rds", "azure.flexibleServer", "google.cloudSql", "digitalocean.postgres", "aws.objectStorage", "digitalocean.spaces"), each=_kernel.Accepted(kinds=("machine",))), "place", "on"))} if on is not None else {}), **({"replicas": replicas} if replicas is not None else {})})

def postgres(*, extensions: Sequence[Extension] | None = None, settings: Mapping[str, PostgresSetting] | None = None, structure: str | Structure | None = None) -> RequestPostgres:
    """A PostgreSQL database.

    Args:
        extensions: Extensions the database creates, each named once.
        settings: Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration.
        structure: Wanted structure of the database, written as its folder alone or with the hazards a change may carry.
    """
    return _kernel.written({"postgres": {**({"extensions": extensions} if extensions is not None else {}), **({"settings": settings} if settings is not None else {}), **({"structure": structure} if structure is not None else {})}})

def bucket(name: str | None = None, /, *, expire: Days | None = None, lock: bool | None = None, public: bool | None = None) -> RequestBucket:
    """A bucket of object storage, with how its objects are served and kept, which the backend owns where it states a name and every app that passes it shares, and its app alone holds otherwise.

    Args:
        name: Name of the bucket, under which the backend owns it.
        expire: Time in whole days after which an object expires: never unless stated.
        lock: Whether no app key deletes, hides, or replaces what a key shows, from its first write until `expire` removes it: `false` unless stated.
        public: Whether anyone reads each object without signing, a listing and every write staying signed: `false` unless stated.
    """
    return _kernel.written({"bucket": {**({"name": name} if name is not None else {}), **({"expire": expire} if expire is not None else {}), **({"lock": lock} if lock is not None else {}), **({"public": public} if public is not None else {})}})

def cache() -> Literal["cache"]:
    """Key prefix on the server every app's cache shares, its keys evicted at any time, and pub/sub on its channels."""
    return _kernel.written("cache")

def kv() -> Literal["kv"]:
    """Key-value data kept until its time passes or a client deletes it, never evicted, sessions and locks among it."""
    return _kernel.written("kv")

def stream(*, retention: Duration | None = None) -> RequestStream:
    """A stream, with how long it keeps an entry no group read.

    Args:
        retention: How long an entry no group read is kept: 7 days unless stated.
    """
    return _kernel.written({"stream": {**({"retention": retention} if retention is not None else {})}})

class RequestQueueName(RequestQueue):
    queue: ReadOnly[QueueName]

@overload
def queue() -> Literal["queue"]:
    """A queue its app alone holds, kept at its default retention."""
@overload
def queue(name: str, /, *, retention: Duration | None = None) -> RequestQueueName:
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
def queue(name: str | None = None, /, *, database: RequestPostgres | None = None, retention: Duration | None = None) -> Literal["queue"] | RequestQueue:
    """A queue, which the backend owns where it states a name and every app that passes it sends to, and its app alone holds and receives otherwise.

    Args:
        name: Name of the queue, under which the backend owns it.
        database: The PostgreSQL request of its app its work commits in, where it holds several, which a builder takes as that request's value and prints as its key: a private queue's alone, since a named queue's receiver states its own.
        retention: How long finished and dead work is kept: 7 days unless stated.
    """
    return _kernel.written("queue" if name is None and database is None and retention is None else {"queue": {**({"name": name} if name is not None else {}), **({"database": database} if database is not None else {}), **({"retention": retention} if retention is not None else {})}})

def receive(queue: ReceiveQueue, /, *, database: RequestPostgres | None = None) -> RequestReceive:
    """A queue the backend owns, which this app alone receives and works, every other app naming it sending to it.

    Args:
        queue: The queue, as `needs` prints its value.
        database: The PostgreSQL request of this app its work commits in, where it holds several, which a builder takes as that request's value and prints as its key.
    """
    return _kernel.written({"receive": {"queue": queue, **({"database": database} if database is not None else {})}})

def identity(*, callback: str | None = None, native: Sequence[Redirect] | None = None) -> RequestIdentity:
    """The environment's directory, in the protocol roles this app holds: a resource server whose tokens it checks, and a sign-in client where it states one.

    Args:
        callback: Path of the app's sign-in callback, which makes it a sign-in client, confidential on an app with a process and public with PKCE on a `files` app.
        native: Redirects of a native client, given a client of its own where it lists one: none unless stated.
    """
    return _kernel.written({"identity": {**({"callback": callback} if callback is not None else {}), **({"native": native} if native is not None else {})}})

def route(target: _kernel.Row[ProcessReference] | Container | Callable[..., RequestIdentity], /, *, path: str | None = None, subdomain: str | None = None, timeout: Duration | None = None, zone: Zone | None = None) -> Route:
    """A host name and path under its environment's zone, or a zone of its own, that reach a process, a container, or the directory.

    Args:
        target: What it reaches, at that thing's `port`.
        path: Path from `/` it answers under, every path below it included: `/` unless stated.
        subdomain: Labels under the zone it answers: the zone's apex unless stated, and the directory's `auth`.
        timeout: How long the reverse proxy waits for an answer: its member's own unless stated.
        zone: Zone it answers under, where it is another than its environment's.
    """
    return _kernel.written({"target": cast(ProcessReference | ContainerId | Literal["identity"], _kernel.refer(target, _kernel.Accepted(kinds=("container",), rows=True, builders=((identity, "identity"),)), "route", "target")), **({"path": path} if path is not None else {}), **({"subdomain": subdomain} if subdomain is not None else {}), **({"timeout": timeout} if timeout is not None else {}), **({"zone": zone} if zone is not None else {})})

def existing(id: str, /, *, port: int | None = None, private: bool | None = None, user: UserName | None = None) -> ServerExisting:
    return _kernel.written({"existing": {"id": id, **({"port": port} if port is not None else {}), **({"private": private} if private is not None else {}), **({"user": user} if user is not None else {})}})

def setting(setting: str, /) -> SettingSetting:
    """A plain value, with its default."""
    return _kernel.written({"setting": setting})

def secret() -> Literal["secret"]:
    """A value never written in code."""
    return _kernel.written("secret")

def files(folder: str, from_: Base | None = None, /) -> SourceFiles:
    """A folder served as it is.

    Args:
        folder: Folder served, from the repository's root, or inside the output of `from`.
        from_: Base whose build writes the folder.
    """
    return _kernel.written({"files": {"folder": folder, **({"from": from_} if from_ is not None else {})}})

def image(reference: str, /) -> SourceImage:
    """An image built by a consumer's own means.

    Args:
        reference: The image, named by digest.
    """
    return _kernel.written({"image": {"reference": reference}})

def static_route(to: IpNet, via: Machine, /) -> StaticRoute:
    return _kernel.written({"to": to, "via": cast(MachineId, _kernel.refer(via, _kernel.Accepted(kinds=("machine",)), "static_route", "via"))})

def subnet(cidr: IpNet, /, *, machines: Sequence[Machine] | None = None, routes: Sequence[StaticRoute] | None = None) -> Subnet:
    return _kernel.written({"cidr": cidr, **({"machines": cast(Sequence[MachineId], _kernel.refer(machines, _kernel.Accepted(each=_kernel.Accepted(kinds=("machine",))), "subnet", "machines"))} if machines is not None else {}), **({"routes": routes} if routes is not None else {})})

def vpc(name: str, blocks: Sequence[IpNet], /, *, subnets: Sequence[Subnet] | None = None) -> VirtualNetwork:
    return _kernel.written({"name": name, "blocks": blocks, **({"subnets": subnets} if subnets is not None else {})})

def external_zone(domain: str, /) -> ZoneExternalZone:
    """An externally managed domain, observed through DNS without a provider credential.

    Args:
        domain: The identity of the zone, including its domain.
    """
    return _kernel.written({"externalZone": {"id": ZoneId(_kernel.named("zone", domain, "external_zone", "domain"))}})
