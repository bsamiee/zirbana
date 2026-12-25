"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from collections.abc import Mapping
from typing import Literal, NotRequired, TypedDict
from zirbana._values import Children, Declaration, ListOf, build, copied, linked, sole
import zirbana._values

lazy from zirbana import aws, azure, backblaze, cloudflare, digitalocean, doppler, github, google, hostinger, incus, netbird, tailscale

__all__ = [
    "Acme",
    "Address",
    "AddressFamily",
    "App",
    "Attempts",
    "Backend",
    "BackupSchedule",
    "Backups",
    "Base",
    "Binary",
    "BinaryFile",
    "Bucket",
    "Cache",
    "Capacity",
    "Container",
    "Cpus",
    "Daemon",
    "DatabaseUrl",
    "Days",
    "Delivery",
    "Disk",
    "DiskPlacement",
    "DiskPlacementResourceGroup",
    "DiskPlacementStoragePool",
    "DiskSlot",
    "DiskSlotDevice",
    "DiskSlotLun",
    "DiskSnapshot",
    "Docker",
    "DockerStart",
    "Dotnet",
    "Duration",
    "Edge",
    "Environment",
    "Expiring",
    "Extension",
    "ExtensionNameVersion",
    "ExternalZone",
    "Files",
    "HostIdentity",
    "HostIdentityHostAuthority",
    "HostIdentityHostKey",
    "HostedService",
    "HttpProbe",
    "Identity",
    "Image",
    "ImageRepository",
    "Ingress",
    "Instance",
    "IpNet",
    "Ipv4Net",
    "Ipv6Net",
    "Kv",
    "Lifecycle",
    "Lifetime",
    "Limits",
    "ListOf",
    "Local",
    "Logs",
    "Machine",
    "MachineConnection",
    "MachineImage",
    "Mesh",
    "Nat",
    "NetworkProvider",
    "Node",
    "Origin",
    "Otlp",
    "OtlpProtocol",
    "Override",
    "Place",
    "Postgres",
    "PostgresLimits",
    "PostgresStore",
    "Process",
    "ProcessHandle",
    "ProcessReference",
    "ProcessRunSeed",
    "Python",
    "Queue",
    "Ready",
    "ReadyExec",
    "ReadyHttp",
    "ReadyTcp",
    "Receive",
    "Replicas",
    "Request",
    "RequestProcess",
    "ReservedAddress",
    "ResourceKind",
    "Restart",
    "RetireMachine",
    "Route",
    "Rust",
    "S3Compatible",
    "SchemaRisk",
    "Scope",
    "Scrape",
    "Secret",
    "SelfHostedService",
    "Setting",
    "SettingValue",
    "Signal",
    "Size",
    "SnapshotSource",
    "Source",
    "Ssh",
    "SshAgent",
    "SshAlgorithms",
    "SshCertificate",
    "SshIdentity",
    "Start",
    "StaticRoute",
    "Stop",
    "StorageDisposition",
    "Store",
    "Stream",
    "Structure",
    "Subnet",
    "Supervision",
    "Telemetry",
    "Visibility",
    "Volume",
    "Vpc",
    "Zone",
    "acme",
    "app",
    "aws",
    "azure",
    "backblaze",
    "backend",
    "backups",
    "binary",
    "bucket",
    "cache",
    "cloudflare",
    "container",
    "daemon",
    "digitalocean",
    "disk",
    "disk_snapshot",
    "doppler",
    "dotnet",
    "environment",
    "expiring",
    "external_zone",
    "files",
    "github",
    "google",
    "hostinger",
    "identity",
    "image",
    "incus",
    "ingress",
    "instance",
    "kv",
    "local",
    "machine",
    "machine_image",
    "nat",
    "netbird",
    "node",
    "otlp",
    "override",
    "place",
    "postgres",
    "postgres_store",
    "python",
    "queue",
    "receive",
    "reserved_address",
    "retire_machine",
    "route",
    "rust",
    "s3_compatible",
    "scrape",
    "secret",
    "ssh",
    "ssh_agent",
    "ssh_certificate",
    "static_route",
    "stream",
    "subnet",
    "tailscale",
    "telemetry",
    "volume",
    "vpc",
]


type Address = str
"""Logical address of a declaration or of what an environment records for it, such as `app:shop/database:db` or `network:main/subnet:10.0.1.0/24`."""


type AddressFamily = Literal["ipv4", "ipv6"]


type Attempts = Literal["unlimited"] | int
"""Maximum start attempts. Accepts a positive count or `unlimited`."""


class BackupSchedule(TypedDict):
    """An explicit schedule and retention policy for database recovery copies in the selected bucket."""

    every: Duration
    """Time between scheduled backup attempts for one database."""
    keep: int
    """Number of completed recovery copies kept for each database."""


type Base = Node | Python | Dotnet | Rust
"""Source project built with its language toolchain and package manager."""


type Binary = Literal["present"] | BinaryFile
"""Source of the daemon executable."""


type Capacity = Ssh | digitalocean.Droplet | aws.Ec2 | azure.VirtualMachine | google.Compute | hostinger.Vps | incus.Machine
"""Server at a provider, or an existing machine reached over SSH."""


type Cpus = float
"""CPUs from 0.01 up, whole or in thousandths, such as `2` or `0.5`."""


type DatabaseUrl = str
"""PostgreSQL connection URI without a password, such as `postgresql://zirbana@state.internal/deployments?sslmode=verify-full`."""


type Days = str
"""Whole days from 1 to 65535, such as `30d`. A day is 24 hours, so `720h` and `P30D` state the same."""


type Delivery = github.Delivery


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
"""Time above zero, such as `30s`, `1h 30m` or `2d`, or in ISO 8601 such as `PT30S`. Units run from weeks to microseconds. A day is 24 hours."""


type Edge = cloudflare.Tunnel


type Extension = str | ExtensionNameVersion
"""An extension name from the server catalog, optionally pinned to one of its versions."""


class ExtensionNameVersion(TypedDict):
    name: str
    version: str


type HostIdentity = HostIdentityHostKey | HostIdentityHostAuthority
"""OpenSSH host verification by pinned key or certificate authority."""


class HostIdentityHostAuthority(TypedDict):
    """OpenSSH public key of the authority trusted to sign host certificates."""

    hostAuthority: str


class HostIdentityHostKey(TypedDict):
    """Expected OpenSSH host public key."""

    hostKey: str


type HostedService = aws.Rds | azure.FlexibleServer | google.CloudSql | digitalocean.Postgres | aws.ObjectStorage | digitalocean.Spaces | cloudflare.ObjectStorage | doppler.Project
"""Hosted service for a resource category. Regional offerings specify their own provider and region."""


type HttpProbe = str
"""HTTP probe path with an optional port prefix, such as `/health` or `:9100/metrics`."""


type ImageRepository = str
"""Repository of an image registry without a tag or digest, such as `ghcr.io/acme/shop`."""


type IpNet = Ipv4Net | Ipv6Net
"""An IPv4 or IPv6 address with prefix length"""


type Ipv4Net = str
"""An IPv4 address with prefix length"""


type Ipv6Net = str
"""An IPv6 address with prefix length"""


class Lifecycle(TypedDict):
    """Readiness and shutdown settings for an application process."""

    ready: NotRequired[Ready]
    """Readiness probe. A running process is ready by default unless its source supplies a probe."""
    stop: NotRequired[Stop]
    """Shutdown signal and grace period."""


type Lifetime = Literal["ephemeral", "stable"] | Expiring
"""When the engine removes a container."""


class Limits(TypedDict):
    """Resource limits for a native service."""

    cpus: NotRequired[int]
    """Maximum CPU allocation."""
    files: NotRequired[int]
    """Maximum open file descriptors."""
    memory: NotRequired[Size]
    """Maximum memory usage."""


class Logs(TypedDict):
    """Log file limits for a Docker container or a launchd job."""

    maxFiles: NotRequired[int]
    """Maximum number of files including the active log. By default only the active log remains."""
    maxSize: NotRequired[Size]
    """Log size before rotation. Defaults to 50 MB."""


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
    """Use a private address reachable from the engine. Defaults to the kind a new server launches with. On a server that exists, a public address comes before a private one."""
    sessions: NotRequired[int]
    """Maximum concurrent commands and streams on the connection. Defaults to workload demand, subject to the server's session limit."""
    timeout: NotRequired[Duration]
    """Timeout for connecting and authenticating. Defaults to 30 seconds."""
    unanswered: NotRequired[int]
    """Consecutive unanswered keepalives before disconnecting. Defaults to 3."""
    user: NotRequired[str]
    """Login on a provider's server. Defaults to `root`. AWS, Azure and Google need the login their image or launch supplies."""


type Mesh = tailscale.Tailnet | netbird.Network
"""Private connectivity over an existing overlay network."""


type NetworkProvider = aws.Vpc | azure.VirtualNetwork | digitalocean.Vpc | google.Vpc
"""Cloud provider, account, and location of the private network."""


class Origin(TypedDict):
    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""


type OtlpProtocol = Literal["grpc", "http/protobuf", "http/json"]


class PostgresLimits(TypedDict):
    """Connection and temporary disk space limits for one PostgreSQL database."""

    reservedConnections: NotRequired[int]
    """Extra direct connections reserved beyond one per app replica. Defaults to one."""
    tempFilePercent: NotRequired[int]
    """Percentage of free disk space available for temporary query files, divided among sessions. By default, all databases share half of the free space."""


class Process(TypedDict):
    """Application process or one-time task. Continuous processes restart after exit."""

    cpus: NotRequired[Cpus]
    """CPUs requested and limited per replica, such as `2` or `0.5`. Omit for no limit."""
    entry: NotRequired[ListOf[str]]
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
    timeout: NotRequired[Duration]
    """Time one run of a task may take before it is stopped and counts as failed. Omit for no limit. Continuous processes take none."""


type ProcessReference = App | ProcessHandle
"""Address of an app's process, such as `app:shop/process:web`."""


class ProcessRunSeed(TypedDict):
    seed: str | Postgres


type Ready = Literal["notify"] | ReadyHttp | ReadyTcp | ReadyExec
"""When a started workload counts as ready: on the word of systemd's notify protocol, or once a probe answers."""


class ReadyExec(TypedDict):
    """Ready once a command exits with success."""

    exec: ListOf[str]
    within: NotRequired[Duration]


class ReadyHttp(TypedDict):
    """Ready once an HTTP request answers."""

    http: HttpProbe
    within: NotRequired[Duration]


class ReadyTcp(TypedDict):
    """Ready once a port accepts a connection."""

    tcp: int
    within: NotRequired[Duration]


type Replicas = Literal["each"] | int
"""Number of copies, or `each` for one on every eligible machine."""


type Request = Postgres | Bucket | Cache | Kv | Stream | Queue | Receive | Identity | RequestProcess
"""Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend."""


class RequestProcess(TypedDict):
    """Another app's process, reached through its address."""

    process: ProcessReference


type ResourceKind = Literal["postgres", "bucket", "cache", "kv", "stream", "identity"]
"""Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category."""


type Restart = Literal["never", "on-failure", "always"]
"""Restart policy after a daemon or container exits."""


type SchemaRisk = Literal["drop-schema", "drop-table", "drop-column", "drop-sequence", "drop-type", "alter-column-type", "restart-sequence"]


type Scope = Literal["user", "system"]
"""User or system service manager scope."""


type SelfHostedService = Literal["redis", "rustfs"]
"""Self-hosted service implementation that replaces the default for its category."""


type Setting = Secret | SettingValue
"""Application setting supplied as a plain value or retrieved from the secret store."""


type SettingValue = str | int | bool
"""Text, a whole number or a boolean."""


type Signal = Literal["HUP", "INT", "QUIT", "KILL", "USR1", "USR2", "TERM", "WINCH"]
"""Shutdown signal name without the `SIG` prefix."""


type Size = str
"""Bytes above zero and below 8 EiB, as a plain count or with an SI or IEC unit such as `50 MB` or `8GiB`."""


type SnapshotSource = Disk | Machine
"""Disk to capture. For a snapshot that already exists, a machine in its account and location also locates it."""


type Source = Files | Image | Base
"""Application source to build, static files to serve, or an existing container image."""


class SshAlgorithms(TypedDict):
    """SSH algorithm preferences by category. Empty lists use the engine defaults."""

    cipher: NotRequired[ListOf[str]]
    compression: NotRequired[ListOf[str]]
    hostKey: NotRequired[ListOf[str]]
    keyExchange: NotRequired[ListOf[str]]
    mac: NotRequired[ListOf[str]]


type SshIdentity = SshAgent | SshCertificate
"""Alternative SSH credentials for signing in to the machine."""


type Start = Literal["boot", "login", "manual"]
"""When a daemon or container starts."""


class Stop(TypedDict):
    """Shutdown signal and time before forced termination."""

    signal: NotRequired[Signal]
    """Initial shutdown signal. Defaults to `TERM` or the container image's stop signal."""
    within: NotRequired[Duration]
    """Grace period before forced termination. Defaults to 10 seconds."""


type StorageDisposition = Literal["retain", "delete"]


type Store = aws.S3 | cloudflare.R2 | backblaze.B2 | google.Storage | azure.Blob | S3Compatible | PostgresStore
"""Existing store for remote state or backups."""


class Structure(TypedDict):
    """SQL schema directory and reconciliation options."""

    allow: NotRequired[ListOf[SchemaRisk]]
    """Kinds of potentially destructive changes permitted when reconciling this database."""
    folder: str
    """SQL directory relative to the application source."""
    lockTimeout: NotRequired[Duration]
    """Maximum wait to acquire a statement lock before retrying. Defaults to 3 seconds."""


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


type Visibility = Literal["public", "private"]


type Zone = cloudflare.Zone | digitalocean.Zone | aws.Route53 | google.Dns | azure.Dns | ExternalZone
"""DNS zone at its provider. Without `existing` or `adopt`, the engine reads the one public zone the account holds for this domain."""


class ProcessHandle(Declaration):
    """One of the processes of `app()`, for builders that take one."""

    __slots__ = ()


class Acme(Declaration):
    """Declaration that `acme()` makes."""

    __slots__ = ()


def acme(email: str, /, *, directory: str | None = None) -> Acme:
    """Declaration that `acme()` makes.

    Args:
        email: Contact address for the ACME account.
        directory: The ACME directory URL over HTTPS. Omit it to use the ingress provider's default.
    """
    return build(Acme, {"email": email, "directory": directory})


class App(Declaration):
    """Deployable application with a source, processes, resource requests, and settings."""

    __slots__ = ()
    _children: Mapping[str, ProcessHandle]

    @property
    def processes(self) -> Mapping[str, ProcessHandle]:
        """The processes by name. Without any stated, the only one is `web`."""
        return self._children


def app(
    name: str,
    source: Source,
    /,
    *,
    aliases: ListOf[Address] | None = None,
    processes: Mapping[str, Process] | None = None,
    protect: bool | None = None,
    resources: Mapping[str, Request | App | ProcessHandle] | None = None,
    settings: Mapping[str, Setting] | None = None,
) -> App:
    """Deployable application with a source, processes, resource requests, and settings.

    Args:
        name: Unique app name within the backend. The document writes it as `app:<name>`.
        source: Application build input, static files, or prebuilt image.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        processes: Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        resources: Resource and process requests keyed by the names the app uses to access them.
        settings: Application settings keyed by name. Plain values can be overridden per environment.
    """
    return build(
        App,
        {
            "id": f"app:{name}",
            "source": source,
            "aliases": aliases,
            "processes": processes,
            "protect": protect,
            "resources": linked(resources, "process", ProcessHandle),
            "settings": settings,
        },
        children=Children(field="processes", kind="process", implied="web", made=ProcessHandle),
    )


class Backend(Declaration):
    """Backend definition containing apps, environments, and defaults shared across deployments."""

    __slots__ = ()


def backend(
    backend: str,
    /,
    *declarations: App | Environment | Local | Telemetry,
    delivery: Delivery | None = None,
    hosted: ListOf[HostedService] | None = None,
    network: Mesh | None = None,
    registry: ImageRepository | None = None,
    state: Store | None = None,
    timeout: Duration | None = None,
) -> Backend:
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
    return build(
        Backend,
        {
            "backend": backend,
            "delivery": delivery,
            "hosted": hosted,
            "network": network,
            "registry": registry,
            "state": state,
            "timeout": timeout,
            "schema": "0.0.0",
        },
        declarations,
        one={Local: "local", Telemetry: "telemetry"},
        many={App: "apps", Environment: "environments"},
    )


class Backups(Declaration):
    """Bucket and schedule for database recovery copies."""

    __slots__ = ()


def backups(store: Store, /, *, schedule: BackupSchedule | None = None) -> Backups:
    """Bucket and schedule for database recovery copies.

    Args:
        store: Existing bucket, separate from the backend's state.
        schedule: Copies to take while the engine keeps running. Omit to take copies on request.
    """
    return build(Backups, {"store": store, "schedule": schedule})


class Node(Declaration):
    """A package folder of a Node project locked by pnpm, npm, Yarn or Bun. A process without an `entry` runs `npm start`."""

    __slots__ = ()


def node(
    path: str,
    /,
    *,
    build: ListOf[str] | None = None,
    cache: ListOf[str] | None = None,
    env: Mapping[str, str] | None = None,
) -> Node:
    """A package folder of a Node project locked by pnpm, npm, Yarn or Bun. A process without an `entry` runs `npm start`.

    Args:
        path: Package folder, or a .NET project file, relative to the repository root.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment. Every environment deploys the same build, so state values that differ between them as app settings.
    """
    return zirbana._values.build(Node, {"path": path, "build": build, "cache": cache, "env": env}, tag="node")


class Python(Declaration):
    """A project folder of a uv workspace. Each process states its `entry`."""

    __slots__ = ()


def python(
    path: str,
    /,
    *,
    build: ListOf[str] | None = None,
    cache: ListOf[str] | None = None,
    env: Mapping[str, str] | None = None,
) -> Python:
    """A project folder of a uv workspace. Each process states its `entry`.

    Args:
        path: Package folder, or a .NET project file, relative to the repository root.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment. Every environment deploys the same build, so state values that differ between them as app settings.
    """
    return zirbana._values.build(Python, {"path": path, "build": build, "cache": cache, "env": env}, tag="python")


class Dotnet(Declaration):
    """A .NET project file. A process without an `entry` runs the executable named after the file, unless `build` replaces the build."""

    __slots__ = ()


def dotnet(
    path: str,
    /,
    *,
    build: ListOf[str] | None = None,
    cache: ListOf[str] | None = None,
    env: Mapping[str, str] | None = None,
) -> Dotnet:
    """A .NET project file. A process without an `entry` runs the executable named after the file, unless `build` replaces the build.

    Args:
        path: Package folder, or a .NET project file, relative to the repository root.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment. Every environment deploys the same build, so state values that differ between them as app settings.
    """
    return zirbana._values.build(Dotnet, {"path": path, "build": build, "cache": cache, "env": env}, tag="dotnet")


class Rust(Declaration):
    """A crate folder of a Cargo workspace. A process without an `entry` runs `bin`, unless `build` replaces the build."""

    __slots__ = ()


def rust(
    path: str,
    /,
    *,
    bin: str | None = None,
    build: ListOf[str] | None = None,
    cache: ListOf[str] | None = None,
    env: Mapping[str, str] | None = None,
) -> Rust:
    """A crate folder of a Cargo workspace. A process without an `entry` runs `bin`, unless `build` replaces the build.

    Args:
        path: Package folder, or a .NET project file, relative to the repository root.
        bin: Cargo binary to build, and to run in a process without an `entry`. Omit to build every binary of the crate.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment. Every environment deploys the same build, so state values that differ between them as app settings.
    """
    return zirbana._values.build(
        Rust,
        {"path": path, "bin": bin, "build": build, "cache": cache, "env": env},
        tag="rust",
    )


class BinaryFile(Declaration):
    """Upload an executable from a path relative to the project. It gets the name the daemon's command starts with."""

    __slots__ = ()


def binary(file: str, /) -> BinaryFile:
    """Upload an executable from a path relative to the project. It gets the name the daemon's command starts with."""
    return build(BinaryFile, {"file": file})


class Ssh(Declaration):
    """Existing machine reached over SSH."""

    __slots__ = ()


def ssh(*, host: str, port: int | None = None, user: str | None = None) -> Ssh:
    """Existing machine reached over SSH.

    Args:
        host: Hostname or IP address of the SSH server.
        port: SSH port. Defaults to 22.
        user: SSH username. Defaults to `root`.
    """
    return build(Ssh, {"host": host, "port": port, "user": user}, tag="ssh")


class Container(Declaration):
    """Standalone Docker container with its own lifetime and restart policy."""

    __slots__ = ()


def container(
    name: str,
    /,
    *,
    image: str,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    command: ListOf[str] | None = None,
    env: Mapping[str, str] | None = None,
    existing: str | None = None,
    keep: Supervision | None = None,
    lifetime: Lifetime | None = None,
    logs: Logs | None = None,
    port: int | None = None,
    protect: bool | None = None,
) -> Container:
    """Standalone Docker container with its own lifetime and restart policy.

    Args:
        name: Unique container name within its environment. The document writes it as `container:<name>`.
        image: Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        command: Command arguments replacing the image's default command. The image entry point still runs.
        env: Environment variables passed to the container.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        keep: Startup, restart, readiness, and shutdown settings.
        lifetime: Container removal policy. Defaults to `stable`.
        logs: Rotation policy for Docker's `json-file` logging driver.
        port: Listening port used by routes and readiness probes that omit a port.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return build(
        Container,
        {
            "id": f"container:{name}",
            "image": image,
            "adopt": adopt,
            "aliases": aliases,
            "command": command,
            "env": env,
            "existing": existing,
            "keep": keep,
            "lifetime": lifetime,
            "logs": logs,
            "port": port,
            "protect": protect,
        },
    )


class Daemon(Declaration):
    """Native service managed by launchd on macOS or systemd on Linux."""

    __slots__ = ()


def daemon(
    name: str,
    /,
    *,
    command: ListOf[str],
    adopt: str | None = None,
    after: ListOf[Daemon] | None = None,
    aliases: ListOf[Address] | None = None,
    binary: Binary | None = None,
    cwd: str | None = None,
    env: Mapping[str, str] | None = None,
    existing: str | None = None,
    keep: Supervision | None = None,
    limits: Limits | None = None,
    logs: Logs | None = None,
    protect: bool | None = None,
    scope: Scope | None = None,
    user: str | None = None,
) -> Daemon:
    """Native service managed by launchd on macOS or systemd on Linux.

    Args:
        name: Unique daemon name within its environment. The document writes it as `daemon:<name>`.
        command: Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        after: Daemons that must start before this one.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        binary: Executable source. Defaults to a program already installed on the host.
        cwd: Working directory. Defaults to the engine directory for the service's scope.
        env: Process environment. The default `PATH` is used unless overridden here.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        keep: Startup, restart, readiness, and shutdown settings.
        limits: Resource limits for the daemon.
        logs: File limits for launchd on macOS. Omit on Linux, where the journal controls retention.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        scope: Service manager scope. Defaults to the user scope locally and system scope in named environments.
        user: Username for a system service. Defaults to `root`.
    """
    return build(
        Daemon,
        {
            "id": f"daemon:{name}",
            "command": command,
            "adopt": adopt,
            "after": after,
            "aliases": aliases,
            "binary": binary,
            "cwd": cwd,
            "env": env,
            "existing": existing,
            "keep": keep,
            "limits": limits,
            "logs": logs,
            "protect": protect,
            "scope": scope,
            "user": user,
        },
    )


class Disk(Declaration):
    """Block storage that outlives its machine."""

    __slots__ = ()


def disk(
    name: str,
    /,
    *,
    on: Machine,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    credential: str | None = None,
    detached: bool | None = None,
    existing: str | None = None,
    placement: DiskPlacement | None = None,
    protect: bool | None = None,
    size: Size | None = None,
    slot: DiskSlot | None = None,
    snapshot: DiskSnapshot | None = None,
) -> Disk:
    """Block storage that outlives its machine.

    Args:
        name: Unique disk name within its environment. The document writes it as `disk:<name>`.
        on: Machine to attach the disk to. It also selects the provider account and location.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        credential: Credential variable prefix for the disk. Omit to use the account selected by `on`.
        detached: Keep the disk in the machine's location without attaching it.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        size: Capacity. Required for a new disk. A larger size grows the disk.
        snapshot: Snapshot whose contents a new disk starts with.
    """
    return build(
        Disk,
        {
            "id": f"disk:{name}",
            "on": on,
            "adopt": adopt,
            "aliases": aliases,
            "credential": credential,
            "detached": detached,
            "existing": existing,
            "placement": placement,
            "protect": protect,
            "size": size,
            "slot": slot,
            "snapshot": snapshot,
        },
    )


class DiskSnapshot(Declaration):
    """Point-in-time copy of a disk."""

    __slots__ = ()


def disk_snapshot(
    name: str,
    source: SnapshotSource,
    /,
    *,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    credential: str | None = None,
    existing: str | None = None,
    protect: bool | None = None,
) -> DiskSnapshot:
    """Point-in-time copy of a disk.

    Args:
        name: Unique snapshot name within its environment. The document writes it as `snapshot:<name>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        credential: Credential variable prefix for a snapshot that a machine locates. Omit to use the account selected by `source`. A snapshot of a disk is in the account of the disk.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return build(
        DiskSnapshot,
        {
            "id": f"snapshot:{name}",
            "source": source,
            "adopt": adopt,
            "aliases": aliases,
            "credential": credential,
            "existing": existing,
            "protect": protect,
        },
    )


class Environment(Declaration):
    """Deployment environment with its own machines, services, application settings, and routes."""

    __slots__ = ()


def environment(
    name: str,
    /,
    *declarations: ReservedAddress | Backups | Container | Daemon | Disk | MachineImage | Ingress | Instance | Machine | Vpc | Override | Place | Scrape | RetireMachine | Route | DiskSnapshot | Telemetry | Volume,
    apps: ListOf[App] | None = None,
    hosted: ListOf[HostedService] | None = None,
    label: str | None = None,
    postgres: Mapping[str, SettingValue] | None = None,
    registry: ImageRepository | None = None,
    secret_config: str | None = None,
    self_hosted: ListOf[SelfHostedService] | None = None,
    zone: Zone | None = None,
) -> Environment:
    """Deployment environment with its own machines, services, application settings, and routes.

    Args:
        name: Unique environment name within the backend other than `local`. The document writes it as `environment:<name>`.
        apps: Apps to run in this environment. Omit to run every app in the backend. An empty list runs none, beside the containers and daemons.
        hosted: Hosted service overrides by resource category. Categories omitted here inherit the backend defaults.
        label: Label added to route subdomains so environments can share a DNS zone.
        postgres: Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default.
        registry: Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`.
        secret_config: Secrets configuration name. Defaults to the environment name.
        self_hosted: Overrides for default self-hosted service implementations.
        zone: Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it.
    """
    return build(
        Environment,
        {
            "id": f"environment:{name}",
            "apps": apps,
            "hosted": hosted,
            "label": label,
            "postgres": postgres,
            "registry": registry,
            "secretConfig": secret_config,
            "selfHosted": self_hosted,
            "zone": zone,
        },
        declarations,
        one={Backups: "backup", Ingress: "ingress", Telemetry: "telemetry"},
        many={
            ReservedAddress: "addresses",
            Container: "containers",
            Daemon: "daemons",
            Disk: "disks",
            MachineImage: "images",
            Instance: "instances",
            Machine: "machines",
            Vpc: "networks",
            Override: "overrides",
            Place: "place",
            Scrape: "prometheus",
            RetireMachine: "retireMachines",
            Route: "routes",
            DiskSnapshot: "snapshots",
            Volume: "volumes",
        },
    )


class Ingress(Declaration):
    """Declaration that `ingress()` makes."""

    __slots__ = ()


def ingress(
    machine: Machine,
    /,
    *declarations: Acme,
    addresses: ListOf[str] | None = None,
    ttl: int | None = None,
) -> Ingress:
    """Declaration that `ingress()` makes.

    Args:
        machine: The machine holding the stable route endpoint.
        addresses: Stable IPv4 and IPv6 addresses that DNS records lead to. Omit to use the IP address the engine reaches the machine at.
        ttl: Time to live for managed DNS records, in seconds. Amazon Route 53, Cloud DNS, Azure DNS and DigitalOcean need one.
    """
    return build(
        Ingress,
        {"machine": machine, "addresses": addresses, "ttl": ttl},
        declarations,
        one={Acme: "certificates"},
    )


class Instance(Declaration):
    """Named service instance. Assign resources to it with `serves` and select its machine with a placement rule."""

    __slots__ = ()


def instance(
    service: ResourceKind,
    name: str,
    /,
    *,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    existing: str | None = None,
    hosted: HostedService | None = None,
    major: int | None = None,
    protect: bool | None = None,
    serves: ListOf[App | Queue] | None = None,
    volume: Volume | None = None,
) -> Instance:
    """Named service instance. Assign resources to it with `serves` and select its machine with a placement rule.

    Args:
        service: Resource category this instance serves, such as `postgres` or `bucket`.
        name: Unique instance name within its environment. The document writes it as `instance:<name>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        hosted: Hosted service that runs this instance. Omit to use the hosted service of the environment or backend for the category, or a machine.
        major: Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        serves: Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. A PostgreSQL instance takes a named queue whose receiving app has no database.
        volume: Volume holding the data of a self-hosted instance. Selecting a volume is unavailable.
    """
    return build(
        Instance,
        {
            "service": service,
            "id": f"instance:{name}",
            "adopt": adopt,
            "aliases": aliases,
            "existing": existing,
            "hosted": hosted,
            "major": major,
            "protect": protect,
            "serves": serves,
            "volume": volume,
        },
    )


class Expiring(Declaration):
    """Remove once the time has passed."""

    __slots__ = ()


def expiring(time: Duration, /, *, renew: bool | None = None) -> Expiring:
    """Remove once the time has passed.

    Args:
        time: Lifetime before automatic removal.
        renew: Start the time again at each new connection from outside the container's network. By default the time runs out regardless of use.
    """
    return build(Expiring, {"time": time, "renew": renew}, tag="expiring")


class Local(Declaration):
    """Development configuration for the computer running the engine."""

    __slots__ = ()


def local(
    *declarations: Container | Daemon | Instance | Volume,
    docker: Docker | None = None,
    postgres: Mapping[str, SettingValue] | None = None,
    self_hosted: ListOf[SelfHostedService] | None = None,
) -> Local:
    """Development configuration for the computer running the engine.

    Args:
        docker: Docker startup and macOS Linux guest settings.
        postgres: Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default.
        self_hosted: Overrides for default self-hosted service implementations on the development computer.
    """
    return build(
        Local,
        {"docker": docker, "postgres": postgres, "selfHosted": self_hosted},
        declarations,
        many={Container: "containers", Daemon: "daemons", Instance: "instances", Volume: "volumes"},
    )


class Machine(Declaration):
    """Machine available for deployment in an environment."""

    __slots__ = ()


def machine(
    name: str,
    capacity: Capacity,
    /,
    *,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    connection: MachineConnection | None = None,
    existing: str | None = None,
    protect: bool | None = None,
) -> Machine:
    """Machine available for deployment in an environment.

    Args:
        name: Unique machine name within the backend. The document writes it as `machine:<name>`.
        capacity: Server at a provider, or an existing machine reached over SSH.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        connection: SSH login, authentication, host verification, routing, and connection settings.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return build(
        Machine,
        {
            "id": f"machine:{name}",
            "capacity": capacity,
            "adopt": adopt,
            "aliases": aliases,
            "connection": connection,
            "existing": existing,
            "protect": protect,
        },
    )


class MachineImage(Declaration):
    """Machine image captured from a boot disk."""

    __slots__ = ()


def machine_image(
    name: str,
    machine: Machine,
    /,
    *,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    existing: str | None = None,
    protect: bool | None = None,
) -> MachineImage:
    """Machine image captured from a boot disk.

    Args:
        name: Unique image name within its environment. The document writes it as `image:<name>`.
        machine: Stopped machine whose boot disk becomes the image. For an image that already exists, any machine in its account and location.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return build(
        MachineImage,
        {
            "id": f"image:{name}",
            "machine": machine,
            "adopt": adopt,
            "aliases": aliases,
            "existing": existing,
            "protect": protect,
        },
    )


class Nat(Declaration):
    """Declaration that `nat()` makes."""

    __slots__ = ()


def nat(
    *,
    address: str | None = None,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    existing: str | None = None,
    protect: bool | None = None,
    size: int | None = None,
) -> Nat:
    """Declaration that `nat()` makes.

    Args:
        address: An allocated, unassigned public IPv4 address from the provider account.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        size: DigitalOcean NAT gateway size. Required when creating a gateway.
    """
    return build(
        Nat,
        {
            "address": address,
            "adopt": adopt,
            "aliases": aliases,
            "existing": existing,
            "protect": protect,
            "size": size,
        },
    )


class Otlp(Declaration):
    """Declaration that `otlp()` makes."""

    __slots__ = ()


def otlp(endpoint: str, /, *, protocol: OtlpProtocol | None = None) -> Otlp:
    """Declaration that `otlp()` makes.

    Args:
        endpoint: Exact endpoint for this signal, including its complete path for OTLP over HTTP.
        protocol: Transport for this signal. Inherits the collector protocol when omitted.
    """
    return build(Otlp, {"endpoint": endpoint, "protocol": protocol})


class Override(Declaration):
    """Values of one app that differ in an environment."""

    __slots__ = ()


def override(
    app: App,
    /,
    *,
    resources: Mapping[str, Origin] | None = None,
    settings: Mapping[str, SettingValue] | None = None,
) -> Override:
    """Values of one app that differ in an environment.

    Args:
        app: App receiving the overrides.
        resources: Databases and buckets made elsewhere on the server that serves the app, by the app's resource key. `existing` gives the app a login and changes nothing else. `adopt` takes over the object and the login with its name.
        settings: Replacement values keyed by the app's plain setting names.
    """
    return build(Override, {"app": app, "resources": resources, "settings": settings})


class Place(Declaration):
    """Placement rule for a workload or service instance, including its eligible machines, replica count and process size."""

    __slots__ = ()


def place(
    workload: ResourceKind | App | ProcessHandle | Container | Daemon | Instance,
    /,
    *,
    cpus: Cpus | None = None,
    gpus: int | None = None,
    memory: Size | None = None,
    on: Machine | ListOf[Machine] | None = None,
    replicas: Replicas | None = None,
) -> Place:
    """Placement rule for a workload or service instance, including its eligible machines, replica count and process size.

    Args:
        workload: Process, container, daemon, named instance, or resource category to place.
        cpus: CPUs requested and limited per replica of a process here. Omit to use what the process states for every environment.
        gpus: GPUs required per replica of a process here. Omit to use what the process states for every environment.
        memory: Memory requested and limited per replica of a process here. Omit to use what the process states for every environment.
        on: Eligible machines. Omit to use every machine in the environment. An instance with `hosted` takes no machine.
        replicas: Copies of a continuous process. Defaults to 1. Other workloads support one copy. Hosted services manage their own replicas.
    """
    return build(
        Place,
        {"workload": sole(workload), "cpus": cpus, "gpus": gpus, "memory": memory, "on": on, "replicas": replicas},
    )


class Postgres(Declaration):
    """A PostgreSQL database."""

    __slots__ = ()


def postgres(
    *,
    aliases: ListOf[Address] | None = None,
    extensions: ListOf[Extension] | None = None,
    limits: PostgresLimits | None = None,
    protect: bool | None = None,
    queries: str | None = None,
    settings: Mapping[str, SettingValue] | None = None,
    structure: str | Structure | None = None,
) -> Postgres:
    """A PostgreSQL database.

    Args:
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        extensions: PostgreSQL extensions to install. List each extension once, by its name or with one version.
        limits: Limits for this database's use of its PostgreSQL server.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        queries: Folder of named SQL statements relative to the Node or Python app. Generation describes them in an isolated PostgreSQL database.
        settings: Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration.
        structure: Desired schema, specified by a SQL folder path or a schema configuration with allowed changes.
    """
    return build(
        Postgres,
        {
            "aliases": aliases,
            "extensions": extensions,
            "limits": limits,
            "protect": protect,
            "queries": queries,
            "settings": settings,
            "structure": structure,
        },
        tag="postgres",
    )


class Bucket(Declaration):
    """Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app."""

    __slots__ = ()


def bucket(
    name: str | None = None,
    /,
    *,
    aliases: ListOf[Address] | None = None,
    expire: Days | None = None,
    lock: bool | None = None,
    protect: bool | None = None,
    public: bool | None = None,
) -> Bucket:
    """Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app.

    Args:
        name: Shared bucket name. Omit to create a bucket private to the app.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        expire: Expire objects after this many whole days. Omit to keep objects until deleted.
        lock: Keep app credentials from deleting or replacing stored objects. Each stays held until `expire`, for 36,500 days at most, even after `lock` is turned off. Defaults to `False`.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        public: Allow unauthenticated object reads. Listing and writes still require credentials. Defaults to `False`.
    """
    return build(
        Bucket,
        {"name": name, "aliases": aliases, "expire": expire, "lock": lock, "protect": protect, "public": public},
        tag="bucket",
    )


class Cache(Declaration):
    """Cache with isolated keys and pub/sub channels. The server can evict cached keys."""

    __slots__ = ()


def cache(*, aliases: ListOf[Address] | None = None, protect: bool | None = None) -> Cache:
    """Cache with isolated keys and pub/sub channels. The server can evict cached keys.

    Args:
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return build(Cache, {"aliases": aliases, "protect": protect}, tag="cache")


class Kv(Declaration):
    """Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired."""

    __slots__ = ()


def kv(*, aliases: ListOf[Address] | None = None, protect: bool | None = None) -> Kv:
    """Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired.

    Args:
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return build(Kv, {"aliases": aliases, "protect": protect}, tag="kv")


class Stream(Declaration):
    """Append-only event stream with configurable retention."""

    __slots__ = ()


def stream(
    *,
    aliases: ListOf[Address] | None = None,
    database: str | Postgres | None = None,
    entries_per_partition: int | None = None,
    protect: bool | None = None,
    retention: Duration | None = None,
    size: Size | None = None,
) -> Stream:
    """Append-only event stream with configurable retention.

    Args:
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        database: The app's PostgreSQL request it publishes from. Omit to use the app's only PostgreSQL request.
        entries_per_partition: Entries stored together in one partition. Retention and `size` remove whole partitions. Defaults to 200,000.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        retention: Retention for unread entries. Defaults to 7 days.
        size: Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit.
    """
    return build(
        Stream,
        {
            "aliases": aliases,
            "database": database,
            "entriesPerPartition": entries_per_partition,
            "protect": protect,
            "retention": retention,
            "size": size,
        },
        tag="stream",
    )


class Queue(Declaration):
    """Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs."""

    __slots__ = ()


def queue(
    name: str | None = None,
    /,
    *,
    aliases: ListOf[Address] | None = None,
    database: str | Postgres | None = None,
    protect: bool | None = None,
    retention: Duration | None = None,
) -> Queue:
    """Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs.

    Args:
        name: Name shared by sending and receiving apps.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        database: The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        retention: Retention of completed and dead-letter jobs. Defaults to 7 days.
    """
    return build(
        Queue,
        {"name": name, "aliases": aliases, "database": database, "protect": protect, "retention": retention},
        tag="queue",
        reference=None if name is None else f"queue:{name}",
    )


class Receive(Declaration):
    """Receive and process jobs from a named queue. Exactly one app can receive from each named queue."""

    __slots__ = ()


def receive(queue: Queue, /, *, database: str | Postgres | None = None) -> Receive:
    """Receive and process jobs from a named queue. Exactly one app can receive from each named queue.

    Args:
        queue: Named queue this app receives from.
        database: The app's PostgreSQL request for processing jobs. State it when the app has more than one.
    """
    return build(Receive, {"queue": copied(queue, ("database",)), "database": database}, tag="receive")


class Identity(Declaration):
    """Request sign-in for an app or native client. Identity provider deployment is unavailable."""

    __slots__ = ()


def identity(*, callback: str | None = None, native: ListOf[str] | None = None) -> Identity:
    """Request sign-in for an app or native client. Identity provider deployment is unavailable.

    Args:
        callback: Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE.
        native: Redirect URIs for an optional separate native client.
    """
    return build(Identity, {"callback": callback, "native": native}, tag="identity")


class ReservedAddress(Declaration):
    """Public address that outlives its machine."""

    __slots__ = ()


def reserved_address(
    name: str,
    /,
    *,
    on: Machine,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    credential: str | None = None,
    detached: bool | None = None,
    existing: str | None = None,
    family: AddressFamily | None = None,
    interface: str | None = None,
    protect: bool | None = None,
    resource_group: str | None = None,
) -> ReservedAddress:
    """Public address that outlives its machine.

    Args:
        name: Unique address name within its environment. The document writes it as `address:<name>`.
        on: Machine to assign the address to. It also selects the provider account and location.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        credential: Credential variable prefix for the address. Omit to use the account selected by `on`.
        detached: Reserve the address in the machine's location without assigning it.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        family: Address family of a new address. Defaults to IPv4.
        interface: Provider network interface ID. Specify it when the machine has no unique primary interface.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        resource_group: Azure resource group for the public address. Omit elsewhere.
    """
    return build(
        ReservedAddress,
        {
            "id": f"address:{name}",
            "on": on,
            "adopt": adopt,
            "aliases": aliases,
            "credential": credential,
            "detached": detached,
            "existing": existing,
            "family": family,
            "interface": interface,
            "protect": protect,
            "resourceGroup": resource_group,
        },
    )


class RetireMachine(Declaration):
    """Declaration that `retire_machine()` makes."""

    __slots__ = ()


def retire_machine(
    machine: Machine,
    capacity: Capacity,
    provider_id: str,
    /,
    *,
    storage: StorageDisposition | None = None,
) -> RetireMachine:
    """Declaration that `retire_machine()` makes.

    Args:
        capacity: Account and location of the server to retire.
        provider_id: Provider-assigned ID of the server to retire. The environment must already manage it.
        storage: What becomes of its disks. DigitalOcean and Incus delete the root disk with the server, so state `delete` there.
    """
    return build(
        RetireMachine,
        {"machine": machine, "capacity": capacity, "providerId": provider_id, "storage": storage},
    )


class Route(Declaration):
    """Map a hostname and path to an app process, container, or identity endpoint."""

    __slots__ = ()


def route(
    target: Literal["identity"] | App | ProcessHandle | Container,
    /,
    *,
    aliases: ListOf[Address] | None = None,
    edge: Edge | None = None,
    path: str | None = None,
    protect: bool | None = None,
    subdomain: str | None = None,
    timeout: Duration | None = None,
    visibility: Visibility | None = None,
    zone: Zone | None = None,
) -> Route:
    """Map a hostname and path to an app process, container, or identity endpoint.

    Args:
        target: Process, container, or identity endpoint that receives matching requests.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        edge: Edge network that publishes the route without opening a port of the ingress machine. Every public route of one hostname states the same edge.
        path: URL path prefix that matches the path and its descendants. Defaults to `/`.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        subdomain: Subdomain within the DNS zone. Defaults to the zone apex for workloads and `auth` for identity.
        timeout: Time the reverse proxy waits for an upstream response. Omit for no limit.
        visibility: Who the route answers. `public` publishes its hostname in the DNS zone. `private` answers only at the ingress machine's addresses in the environment's networks.
        zone: DNS zone override for this route. Defaults to the environment's zone.
    """
    return build(
        Route,
        {
            "target": sole(target),
            "aliases": aliases,
            "edge": edge,
            "path": path,
            "protect": protect,
            "subdomain": subdomain,
            "timeout": timeout,
            "visibility": visibility,
            "zone": zone,
        },
    )


class Scrape(Declaration):
    """An application or service endpoint that publishes Prometheus metrics in this environment."""

    __slots__ = ()


def scrape(endpoint: str, service: str, /, *, maximum: Size | None = None, timeout: Duration | None = None) -> Scrape:
    """An application or service endpoint that publishes Prometheus metrics in this environment.

    Args:
        endpoint: Exact HTTP or HTTPS metrics endpoint, including its path.
        service: Service name in the captured metrics, and any name for a service outside this environment. Use an app's own name to read its metrics beside its containers.
        maximum: Maximum response size to ingest from this endpoint. Defaults to 16 MiB.
        timeout: Time allowed for one scrape before recording the endpoint as unavailable. Defaults to the backend's `timeout`, then to one minute.
    """
    return build(Scrape, {"endpoint": endpoint, "service": service, "maximum": maximum, "timeout": timeout})


class Secret(Declaration):
    """Value resolved from the environment's secret store."""

    __slots__ = ()


def secret() -> Secret:
    """Value resolved from the environment's secret store."""
    return build(Secret, {}, tag="secret")


class Files(Declaration):
    """Static files served directly or produced by an app build."""

    __slots__ = ()


def files(folder: str, from_: Base | None = None, /) -> Files:
    """Static files served directly or produced by an app build.

    Args:
        folder: Directory to serve, relative to the repository root or the project built by `from_`.
        from_: Source project that builds the files to serve.
    """
    return build(Files, {"folder": folder, "from": from_}, tag="files")


class Image(Declaration):
    """Existing container image pinned by digest."""

    __slots__ = ()


def image(reference: str, /) -> Image:
    """Existing container image pinned by digest.

    Args:
        reference: Container image reference pinned by digest.
    """
    return build(Image, {"reference": reference}, tag="image")


class SshAgent(Declaration):
    """Authenticate through a local SSH agent."""

    __slots__ = ()


def ssh_agent(*, key: str | None = None, socket: str | None = None) -> SshAgent:
    """Authenticate through a local SSH agent.

    Args:
        key: OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent.
        socket: SSH agent socket path. Defaults to `SSH_AUTH_SOCK`.
    """
    return build(SshAgent, {"key": key, "socket": socket}, tag="sshAgent")


class SshCertificate(Declaration):
    """OpenSSH user certificate for the private key stored under the machine name."""

    __slots__ = ()


def ssh_certificate(certificate: str, /) -> SshCertificate:
    """OpenSSH user certificate for the private key stored under the machine name.

    Args:
        certificate: Contents of the OpenSSH user certificate file, usually named `-cert.pub`.
    """
    return build(SshCertificate, {"certificate": certificate}, tag="sshCertificate")


class StaticRoute(Declaration):
    """Declaration that `static_route()` makes."""

    __slots__ = ()


def static_route(to: IpNet, via: Machine, /) -> StaticRoute:
    """Declaration that `static_route()` makes.

    Args:
        via: The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet.
    """
    return build(StaticRoute, {"to": to, "via": via})


class S3Compatible(Declaration):
    """Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`."""

    __slots__ = ()


def s3_compatible(bucket: str, /, *, endpoint: str, region: str, credential: str | None = None) -> S3Compatible:
    """Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`.

    Args:
        endpoint: URL of the S3 API without the bucket, such as `https://fra1.digitaloceanspaces.com`.
        region: Region that signs the requests, as the store documents it.
        credential: Credential variable prefix for the S3-compatible store.
    """
    return build(
        S3Compatible,
        {"bucket": bucket, "endpoint": endpoint, "region": region, "credential": credential},
        tag="s3Compatible",
    )


class PostgresStore(Declaration):
    """Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`."""

    __slots__ = ()


def postgres_store(url: DatabaseUrl, /, *, credential: str | None = None) -> PostgresStore:
    """Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`.

    Args:
        credential: Credential variable prefix for the login's password.
    """
    return build(PostgresStore, {"url": url, "credential": credential}, tag="postgresStore")


class Subnet(Declaration):
    """Declaration that `subnet()` makes."""

    __slots__ = ()


def subnet(
    cidr: IpNet,
    /,
    *declarations: Nat | StaticRoute,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    existing: str | None = None,
    location: str | None = None,
    machines: ListOf[Machine] | None = None,
    protect: bool | None = None,
) -> Subnet:
    """Declaration that `subnet()` makes.

    Args:
        cidr: Range of the subnet inside a block of its network. New subnets take `/16` to `/28` at AWS and DigitalOcean, and up to `/29` at Azure and Google Cloud.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        location: AWS Availability Zone or Google Cloud region of the subnet, required for a new one. Omit it at other providers.
        machines: Machines with an address in the subnet. A provider's machine joins one subnet.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return build(
        Subnet,
        {
            "cidr": cidr,
            "adopt": adopt,
            "aliases": aliases,
            "existing": existing,
            "location": location,
            "machines": machines,
            "protect": protect,
        },
        declarations,
        one={Nat: "nat"},
        many={StaticRoute: "routes"},
    )


class Telemetry(Declaration):
    """Declaration that `telemetry()` makes."""

    __slots__ = ()


def telemetry(
    endpoint: str,
    /,
    *,
    logs: Otlp | None = None,
    metrics: Otlp | None = None,
    protocol: OtlpProtocol | None = None,
    request: Size | None = None,
    response: Size | None = None,
    traces: Otlp | None = None,
) -> Telemetry:
    """Declaration that `telemetry()` makes.

    Args:
        endpoint: Collector base URL. HTTP exporters append the path for each signal.
        logs: Destination of logs. Defaults to the collector.
        metrics: Destination of metrics. Defaults to the collector.
        protocol: Export transport. Defaults to OTLP over HTTP with binary protobuf.
        request: Maximum export request size. Defaults to 64 MiB.
        response: Maximum collector response size. Defaults to 4 MiB.
        traces: Destination of traces. Defaults to the collector.
    """
    return build(
        Telemetry,
        {
            "endpoint": endpoint,
            "logs": logs,
            "metrics": metrics,
            "protocol": protocol,
            "request": request,
            "response": response,
            "traces": traces,
        },
    )


class Volume(Declaration):
    """Docker volume for the data of a service instance. It outlives the containers using it. Declared volumes are unavailable."""

    __slots__ = ()


def volume(
    name: str,
    /,
    *,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    existing: str | None = None,
    on: Machine | None = None,
    protect: bool | None = None,
) -> Volume:
    """Docker volume for the data of a service instance. It outlives the containers using it. Declared volumes are unavailable.

    Args:
        name: Unique volume name within its environment. The document writes it as `volume:<name>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        on: Machine holding the volume. Omit to use the machine of the service instance that keeps its data there.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return build(
        Volume,
        {
            "id": f"volume:{name}",
            "adopt": adopt,
            "aliases": aliases,
            "existing": existing,
            "on": on,
            "protect": protect,
        },
    )


class Vpc(Declaration):
    """Private address space with its subnets and routes."""

    __slots__ = ()


def vpc(
    name: str,
    blocks: ListOf[IpNet],
    /,
    *declarations: Subnet,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    existing: str | None = None,
    operators: ListOf[IpNet] | None = None,
    peers: ListOf[Vpc] | None = None,
    protect: bool | None = None,
    provider: NetworkProvider | None = None,
) -> Vpc:
    """Private address space with its subnets and routes.

    Args:
        name: Unique network name within its environment. The document writes it as `network:<name>`.
        blocks: Nonoverlapping IPv4 or IPv6 CIDR blocks for the network. A new AWS VPC takes IPv4 blocks from `/16` to `/28`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        operators: Source CIDRs for public SSH on a virtual network this environment creates. Required when a machine in the network exposes SSH.
        peers: Other networks in this environment to peer with. Declare each peering once.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        provider: Provider, account and location of the network. Omit it for a private network that already connects the machines.
    """
    return build(
        Vpc,
        {
            "id": f"network:{name}",
            "blocks": blocks,
            "adopt": adopt,
            "aliases": aliases,
            "existing": existing,
            "operators": operators,
            "peers": peers,
            "protect": protect,
            "provider": provider,
        },
        declarations,
        many={Subnet: "subnets"},
    )


class ExternalZone(Declaration):
    """Domain managed outside the engine. DNS records are observed through DNS queries."""

    __slots__ = ()


def external_zone(domain: str, /) -> ExternalZone:
    """Domain managed outside the engine. DNS records are observed through DNS queries.

    Args:
        domain: Domain of the zone. The document writes it as `zone:<domain>`.
    """
    return build(ExternalZone, {"id": f"zone:{domain}"}, tag="externalZone")
