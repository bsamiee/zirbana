"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from collections.abc import Mapping
from typing import overload
from zirbana._values import Children, Declaration, build, copied, linked, sole
import zirbana._values

lazy from zirbana import aws, azure, backblaze, cloudflare, digitalocean, doppler, github, google, hostinger, incus, netbird, tailscale
lazy from zirbana._records import ArchiveDeletion, BackupSchedule, BootDisk, BuildImages, BurnRate, DiskPlacementResourceGroup, DiskPlacementStoragePool, DiskSlotDevice, DiskSlotLun, Docker, ExtensionNameVersion, Heartbeat, HostFile, HostIdentityHostAuthority, HostIdentityHostKey, Lifecycle, Limits, Logs, MachineConnection, Maintenance, Message, Origin, PostgresLimits, Process, ProcessRunSchedule, ProcessRunSeed, ReadyExec, ReadyHttp, ReadyTcp, RegistryConnectionAuthority, Rehearsals, RequestProcess, Schedule, SealedFileIdentityFile, SecretSources, SignalLimit, SignalRetention, SshAlgorithms, Stop, Structure, Supervision, SystemPackages, Upkeep
lazy from typing import Literal
lazy from zirbana._lists import ListOf

__all__ = [
    "Acme",
    "Address",
    "AddressFamily",
    "Admission",
    "Alert",
    "AlertMail",
    "AlertPagerDuty",
    "AlertReceiver",
    "AlertSlack",
    "AlertTransport",
    "AlertWebhook",
    "App",
    "AppSetting",
    "ArchiveDeletion",
    "Attempts",
    "Backend",
    "BackupSchedule",
    "Backups",
    "Base",
    "Binary",
    "BinaryFile",
    "BootDisk",
    "Bucket",
    "BuildImages",
    "BurnRate",
    "Cache",
    "Capacity",
    "Collection",
    "ConnectionField",
    "Container",
    "Cpus",
    "Daemon",
    "DatabaseUrl",
    "Days",
    "DefaultAlert",
    "Delivery",
    "Disk",
    "DiskFilesystem",
    "DiskKind",
    "DiskPlacement",
    "DiskPlacementResourceGroup",
    "DiskPlacementStoragePool",
    "DiskSlot",
    "DiskSlotDevice",
    "DiskSlotLun",
    "DiskSnapshot",
    "Docker",
    "DockerStart",
    "Dockerfile",
    "Dotnet",
    "Duration",
    "Edge",
    "Environment",
    "EnvironmentSecrets",
    "Expiring",
    "Extension",
    "ExtensionNameVersion",
    "ExternalZone",
    "Files",
    "Heartbeat",
    "HostFile",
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
    "Interval",
    "IpNet",
    "Ipv4Net",
    "Ipv6Net",
    "Join",
    "JsonType",
    "Kv",
    "Lifecycle",
    "Lifetime",
    "Limits",
    "ListOf",
    "Local",
    "LocalSetting",
    "Logs",
    "Machine",
    "MachineAddress",
    "MachineConnection",
    "MachineImage",
    "Maintenance",
    "Mesh",
    "Message",
    "MissedTimes",
    "Monitoring",
    "NamedSecret",
    "Nat",
    "NetworkProvider",
    "Node",
    "Objective",
    "ObservationStore",
    "OpenBao",
    "Origin",
    "Otlp",
    "OtlpProtocol",
    "Overlap",
    "Override",
    "Place",
    "Postgres",
    "PostgresLimits",
    "PostgresStore",
    "Process",
    "ProcessHandle",
    "ProcessReference",
    "ProcessRunSchedule",
    "ProcessRunSeed",
    "ProgramValue",
    "Property",
    "PublicUrl",
    "Python",
    "Queue",
    "Readiness",
    "Ready",
    "ReadyExec",
    "ReadyHttp",
    "ReadyTcp",
    "Receive",
    "RegistryConnection",
    "RegistryConnectionAuthority",
    "Rehearsals",
    "Replicas",
    "Request",
    "RequestProcess",
    "ReservedAddress",
    "ResourceKind",
    "Restart",
    "RetireMachine",
    "Route",
    "Run",
    "Rust",
    "S3Compatible",
    "Schedule",
    "SchemaRisk",
    "Scope",
    "Scrape",
    "SealedFile",
    "SealedFileIdentity",
    "SealedFileIdentityFile",
    "Secret",
    "SecretSource",
    "SecretSources",
    "SelfHostedService",
    "Setting",
    "SettingValue",
    "Severity",
    "Signal",
    "SignalLimit",
    "SignalRetention",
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
    "SystemPackages",
    "Telemetry",
    "Upkeep",
    "Visibility",
    "Volume",
    "Vpc",
    "Zone",
    "acme",
    "alert",
    "alert_mail",
    "alert_pager_duty",
    "alert_receiver",
    "alert_slack",
    "alert_webhook",
    "app",
    "app_setting",
    "aws",
    "azure",
    "backblaze",
    "backend",
    "backups",
    "binary",
    "bucket",
    "cache",
    "cloudflare",
    "collection",
    "connection_field",
    "container",
    "daemon",
    "digitalocean",
    "disk",
    "disk_kind",
    "disk_snapshot",
    "dockerfile",
    "doppler",
    "dotnet",
    "environment",
    "environment_secrets",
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
    "join",
    "kv",
    "local",
    "local_setting",
    "machine",
    "machine_address",
    "machine_image",
    "monitoring",
    "named_secret",
    "nat",
    "netbird",
    "node",
    "objective",
    "observation_store",
    "open_bao",
    "otlp",
    "override",
    "place",
    "postgres",
    "postgres_store",
    "public_url",
    "python",
    "queue",
    "receive",
    "reserved_address",
    "retire_machine",
    "route",
    "rust",
    "s3_compatible",
    "scrape",
    "sealed_file",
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


type Admission = Literal["runner"] | IpNet
"""An IPv4 range, or `runner` for the public address of the computer that applies."""


type AlertTransport = AlertWebhook | AlertSlack | AlertPagerDuty | AlertMail
"""Transport used to send alert notifications."""


type Attempts = Literal["unlimited"] | int
"""Maximum start attempts. Accepts a positive count or `unlimited`."""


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


type DefaultAlert = Literal["route-unreachable", "backup-late", "certificate-expiring", "disk-full", "dead-job", "relay-stuck", "restart-loop", "database-unreachable", "rehearsal-late", "drift"]


type Delivery = github.Delivery


type DiskFilesystem = Literal["ext4", "xfs"]


type DiskPlacement = DiskPlacementResourceGroup | DiskPlacementStoragePool
"""Azure resource group or Incus storage pool that holds the disk."""


type DiskSlot = DiskSlotDevice | DiskSlotLun
"""Position at which the provider attaches the disk."""


type DockerStart = Literal["login"]
"""Automatic Docker startup policy for the development computer."""


type Duration = str
"""Time above zero, such as `30s`, `1h 30m` or `2d`, or in ISO 8601 such as `PT30S`. Units run from weeks to microseconds. A day is 24 hours."""


type Edge = cloudflare.Tunnel


type Extension = str | ExtensionNameVersion
"""An extension name from the server catalog, optionally pinned to one of its versions."""


type HostIdentity = HostIdentityHostKey | HostIdentityHostAuthority
"""OpenSSH host verification by pinned key or certificate authority."""


type HostedService = aws.Rds | azure.FlexibleServer | google.CloudSql | digitalocean.Postgres | aws.ObjectStorage | digitalocean.Spaces | cloudflare.ObjectStorage
"""Hosted service for a resource category. Regional offerings specify their own provider and region."""


type HttpProbe = str
"""HTTP probe path with an optional port prefix, such as `/health` or `:9100/metrics`."""


type ImageRepository = str
"""Repository of an image registry without a tag or digest, such as `ghcr.io/acme/shop`."""


type Interval = str
"""Time between two runs that every day or every week repeats, so that no restart moves it. Accepts whole minutes that divide a day, such as `15m` and `6h`, and whole hours that divide a week, such as `7d`."""


type IpNet = Ipv4Net | Ipv6Net
"""An IPv4 or IPv6 address with prefix length"""


type Ipv4Net = str
"""An IPv4 address with prefix length"""


type Ipv6Net = str
"""An IPv6 address with prefix length"""


type JsonType = Literal["object", "array", "string", "number", "integer", "boolean", "null"]
"""Type of a JSON value."""


type Lifetime = Literal["stable"] | Expiring
"""When the engine removes a container."""


type Mesh = tailscale.Tailnet | netbird.Network
"""Private connectivity over an existing overlay network."""


type MissedTimes = Literal["newest", "all", "skip"]


type NetworkProvider = aws.Vpc | azure.VirtualNetwork | digitalocean.Vpc | google.Vpc
"""Cloud provider, account, and location of the private network."""


type OtlpProtocol = Literal["grpc", "http/protobuf", "http/json"]


type Overlap = Literal["skip", "queue", "allow"]


type ProcessReference = App | ProcessHandle
"""Address of an app's process, such as `app:shop/process:web`."""


type ProgramValue[Owner: App | None = App | None] = ConnectionField[Owner] | AppSetting[Owner] | NamedSecret | PublicUrl | MachineAddress | Join[Owner] | str
"""Environment value supplied to a program as text, a reference, or a join of values."""


type Property = Literal["host", "port", "user", "password", "database", "url", "poolUrl", "endpoint", "region", "bucket", "accessKeyId", "secretAccessKey", "forcePathStyle", "requestChecksumCalculation", "prefix", "store", "name", "app", "readUrl", "tls", "issuer", "discoveryUrl", "jwksUrl", "audience", "clientId", "clientSecret", "callback", "scopes"]


type Readiness = Literal["notify"] | Ready


type Ready = ReadyHttp | ReadyTcp | ReadyExec
"""The workload is ready once the probe answers."""


type RegistryConnection = Literal["http"] | RegistryConnectionAuthority
"""How the engine and the Docker of each machine connect to an image registry."""


type Replicas = Literal["each"] | int
"""Number of copies, or `each` for one on every eligible machine."""


type Request = Postgres | Bucket | Cache | Kv | Stream | Queue | Receive | Identity | RequestProcess
"""Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend."""


type ResourceKind = Literal["postgres", "bucket", "cache", "kv", "stream", "identity"]
"""Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category."""


type Restart = Literal["never", "on-failure", "always"]
"""Restart policy after a daemon exits."""


type Run = Literal["continuous", "manual"]


type SchemaRisk = Literal["drop-schema", "drop-table", "drop-column", "drop-sequence", "drop-type", "alter-column-type", "restart-sequence", "expose-rows"]


type Scope = Literal["user", "system"]
"""User or system service manager scope."""


type SealedFileIdentity = str | SealedFileIdentityFile
"""Location of the age post-quantum identity that opens the sealed file."""


type SecretSource = EnvironmentSecrets | SealedFile | doppler.Project | aws.SecretsManager | google.SecretManager | azure.KeyVault | OpenBao
"""Existing source of named secret values. The definition holds locations and credential variable names."""


type SelfHostedService = Literal["redis", "rustfs"]
"""Self-hosted service implementation that replaces the default for its category."""


type Setting = Secret | LocalSetting | SettingValue
"""Application setting supplied as a plain value or retrieved from the secret store."""


type SettingValue = str | int | bool
"""Text, a whole number or a boolean."""


type Severity = Literal["info", "warning", "error", "critical"]


type Signal = Literal["HUP", "INT", "QUIT", "KILL", "USR1", "USR2", "TERM", "WINCH"]
"""Shutdown signal name without the `SIG` prefix."""


type Size = str
"""Bytes above zero and below 8 EiB, as a plain count or with an SI or IEC unit such as `50 MB` or `8GiB`."""


type SnapshotSource = Disk | Machine
"""Disk to capture. For a snapshot that already exists, a machine in its account and location also locates it."""


type Source = Files | Dockerfile | Image | Base
"""Application source to build, static files to serve, or an existing container image."""


type SshIdentity = SshAgent | SshCertificate
"""Alternative SSH credentials for signing in to the machine."""


type Start = Literal["boot", "login", "manual"]
"""When a daemon starts."""


type StorageDisposition = Literal["retain", "delete"]


type Store = aws.S3 | cloudflare.R2 | backblaze.B2 | google.Storage | azure.Blob | S3Compatible | PostgresStore
"""Existing store for remote state or backups."""


type Visibility = Literal["public", "private"]


type Zone = cloudflare.Zone | digitalocean.Zone | aws.Route53 | google.Dns | azure.Dns | ExternalZone
"""DNS zone at its provider. Without `existing` or `adopt`, the engine reads the one public zone the account holds for this domain."""


class ProcessHandle(Declaration):
    """One of the processes of `app()`, for builders that take one."""

    __slots__ = ()


class Acme(Declaration):
    """ACME account that orders the TLS certificates of public routes."""

    __slots__ = ()



def acme(email: str, /, *, directory: str | None = None) -> Acme:
    """ACME account that orders the TLS certificates of public routes.

    Args:
        email: Contact address for the ACME account.
        directory: The ACME directory URL over HTTPS. Omit it to use the ingress provider's default.
    """
    return build(Acme, {"email": email, "directory": directory})


class Alert(Declaration):
    """Limit on a stored metric of this environment, which `telemetry alert` judges for each series of the metric."""

    __slots__ = ()



def alert(
    rule: str,
    metric: str,
    /,
    *,
    rate: bool | None = None,
    service: str | None = None,
    severity: Severity | None = None,
) -> Alert:
    """Limit on a stored metric of this environment, which `telemetry alert` judges for each series of the metric.

    Args:
        rule: Rule as name=above:limit:held:fresh-for, name=below:limit:held:fresh-for or name=absent:held. The name tells its alerts from those of the other rules.
        metric: Name of the metric whose series the rule judges.
        rate: Judge the growth of a counter per second in place of its value.
        service: Service whose series the rule judges. Defaults to every service of the environment.
        severity: Severity for receiver routing. Defaults to warning.
    """
    return build(Alert, {"rule": rule, "metric": metric, "rate": rate, "service": service, "severity": severity})


class AlertReceiver(Declaration):
    """Named destination for firing alerts and their recoveries."""

    __slots__ = ()



def alert_receiver(
    name: str,
    transport: AlertTransport,
    /,
    *,
    minimum: Severity | None = None,
    timeout: Duration | None = None,
) -> AlertReceiver:
    """Named destination for firing alerts and their recoveries.

    Args:
        minimum: Lowest severity to send to this receiver. Defaults to info.
        timeout: Time allowed for one delivery attempt. Defaults to the monitoring timeout.
    """
    return build(AlertReceiver, {"name": name, "transport": transport, "minimum": minimum, "timeout": timeout})


class AlertWebhook(Declaration):
    """POST a JSON notification to an HTTP or HTTPS receiver."""

    __slots__ = ()



def alert_webhook(endpoint: str, /, *, headers: Mapping[str, str] | None = None) -> AlertWebhook:
    """POST a JSON notification to an HTTP or HTTPS receiver.

    Args:
        headers: Request headers and the variable names that supply their values.
    """
    return build(AlertWebhook, {"endpoint": endpoint, "headers": headers}, tag="alertWebhook")


class AlertSlack(Declaration):
    """Post firing and recovery messages through a Slack incoming webhook."""

    __slots__ = ()



def alert_slack(url: str, /) -> AlertSlack:
    """Post firing and recovery messages through a Slack incoming webhook.

    Args:
        url: Variable holding the complete Slack incoming webhook URL.
    """
    return build(AlertSlack, {"url": url}, tag="alertSlack")


class AlertPagerDuty(Declaration):
    """Trigger and resolve through the PagerDuty Events API v2 integration."""

    __slots__ = ()



def alert_pager_duty(routing_key: str, /, *, endpoint: str | None = None) -> AlertPagerDuty:
    """Trigger and resolve through the PagerDuty Events API v2 integration.

    Args:
        routing_key: Variable holding the Events API v2 integration key.
        endpoint: Override the PagerDuty Events API v2 enqueue URL.
    """
    return build(AlertPagerDuty, {"routingKey": routing_key, "endpoint": endpoint}, tag="alertPagerDuty")


class AlertMail(Declaration):
    """Send a message through an SMTP relay for each firing alert and its recovery."""

    __slots__ = ()



def alert_mail(relay: str, from_: str, to: str, /) -> AlertMail:
    """Send a message through an SMTP relay for each firing alert and its recovery.

    Args:
        relay: Variable holding the SMTP relay URL, including credentials when required.
    """
    return build(AlertMail, {"relay": relay, "from": from_, "to": to}, tag="alertMail")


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
    env: Mapping[str, ProgramValue] | None = None,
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
        env: Environment variables for every process of this app.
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
            "env": env,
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
    registries: Mapping[str, RegistryConnection] | None = None,
    registry: ImageRepository | None = None,
    secrets: SecretSources | None = None,
    state: Store | None = None,
    timeout: Duration | None = None,
) -> Backend:
    """Backend definition containing apps, environments, and defaults shared across deployments.

    Args:
        backend: Backend name used to identify its deployments and resources.
        delivery: How a code host promotes revisions and manages previews for this backend.
        hosted: Default hosted services by resource category. Named environments can override individual categories.
        network: Private connectivity shared across machines and CI.
        registries: Registries that need another connection than HTTPS with a publicly trusted certificate, by the host that images name. `apply` sets up the Docker of each machine for them.
        registry: Repository that receives images built from this definition and the source of each, such as `ghcr.io/acme/shop`. An environment can name its own.
        secrets: Default sources for application values, supplier credentials and state credentials. Each unspecified scope uses the process environment.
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
            "registries": registries,
            "registry": registry,
            "secrets": secrets,
            "state": state,
            "timeout": timeout,
            "schema": "0.0.0",
        },
        declarations,
        one={Local: "local", Telemetry: "telemetry"},
        many={App: "apps", Environment: "environments"},
    )


class Backups(Declaration):
    """Store and policy for recovery copies of durable data."""

    __slots__ = ()



def backups(
    store: Store,
    /,
    *,
    deletion: ArchiveDeletion | None = None,
    lock: Duration | None = None,
    schedule: BackupSchedule | None = None,
) -> Backups:
    """Store and policy for recovery copies of durable data.

    Args:
        store: Existing bucket, separate from the backend's state.
        deletion: Distinct credential used to remove expired archives and unfinished uploads.
        lock: Duration of the object lock placed on every completed archive, starting at upload.
        schedule: Copies to take while the engine keeps running. Omit to take copies on request.
    """
    return build(Backups, {"store": store, "deletion": deletion, "lock": lock, "schedule": schedule})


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
    images: BuildImages | None = None,
    include_workspace_root: bool | None = None,
    packages: SystemPackages | None = None,
    secrets: ListOf[str] | None = None,
) -> Node:
    """A package folder of a Node project locked by pnpm, npm, Yarn or Bun. A process without an `entry` runs `npm start`.

    Args:
        path: Path of the project relative to the repository root.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment. Every environment deploys the same build, so state values that differ between them as app settings.
        images: Builder and runtime base images pinned by digest. The builder provides the project's tools.
        include_workspace_root: Install the dependencies of a pnpm workspace's root too, for a build that runs tools declared there. npm, Yarn and Bun always install them.
        packages: Debian packages installed in the builder or runtime image.
        secrets: Names of variables that hold secrets, such as the token of a private package registry. Every build step reads them, and the engine takes their values from where it reads app secrets.
    """
    return zirbana._values.build(
        Node,
        {
            "path": path,
            "build": build,
            "cache": cache,
            "env": env,
            "images": images,
            "includeWorkspaceRoot": include_workspace_root,
            "packages": packages,
            "secrets": secrets,
        },
        tag="node",
    )


class Python(Declaration):
    """A Python project folder locked by uv, Poetry or pip. Each process states its `entry`."""

    __slots__ = ()



def python(
    path: str,
    /,
    *,
    build: ListOf[str] | None = None,
    cache: ListOf[str] | None = None,
    env: Mapping[str, str] | None = None,
    images: BuildImages | None = None,
    packages: SystemPackages | None = None,
    secrets: ListOf[str] | None = None,
) -> Python:
    """A Python project folder locked by uv, Poetry or pip. Each process states its `entry`.

    Args:
        path: Path of the project relative to the repository root.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment. Every environment deploys the same build, so state values that differ between them as app settings.
        images: Builder and runtime base images pinned by digest. The builder provides the project's tools.
        packages: Debian packages installed in the builder or runtime image.
        secrets: Names of variables that hold secrets, such as the token of a private package registry. Every build step reads them, and the engine takes their values from where it reads app secrets.
    """
    return zirbana._values.build(
        Python,
        {
            "path": path,
            "build": build,
            "cache": cache,
            "env": env,
            "images": images,
            "packages": packages,
            "secrets": secrets,
        },
        tag="python",
    )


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
    images: BuildImages | None = None,
    packages: SystemPackages | None = None,
    secrets: ListOf[str] | None = None,
) -> Dotnet:
    """A .NET project file. A process without an `entry` runs the executable named after the file, unless `build` replaces the build.

    Args:
        path: Path of the project relative to the repository root.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment. Every environment deploys the same build, so state values that differ between them as app settings.
        images: Builder and runtime base images pinned by digest. The builder provides the project's tools.
        packages: Debian packages installed in the builder or runtime image.
        secrets: Names of variables that hold secrets, such as the token of a private package registry. Every build step reads them, and the engine takes their values from where it reads app secrets.
    """
    return zirbana._values.build(
        Dotnet,
        {
            "path": path,
            "build": build,
            "cache": cache,
            "env": env,
            "images": images,
            "packages": packages,
            "secrets": secrets,
        },
        tag="dotnet",
    )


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
    images: BuildImages | None = None,
    packages: SystemPackages | None = None,
    secrets: ListOf[str] | None = None,
) -> Rust:
    """A crate folder of a Cargo workspace. A process without an `entry` runs `bin`, unless `build` replaces the build.

    Args:
        path: Path of the project relative to the repository root.
        bin: Cargo binary to build, and to run in a process without an `entry`. Omit to build every binary of the crate.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build environment. Every environment deploys the same build, so state values that differ between them as app settings.
        images: Builder and runtime base images pinned by digest. The builder provides the project's tools.
        packages: Debian packages installed in the builder or runtime image.
        secrets: Names of variables that hold secrets, such as the token of a private package registry. Every build step reads them, and the engine takes their values from where it reads app secrets.
    """
    return zirbana._values.build(
        Rust,
        {
            "path": path,
            "bin": bin,
            "build": build,
            "cache": cache,
            "env": env,
            "images": images,
            "packages": packages,
            "secrets": secrets,
        },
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


class Collection(Declaration):
    """Continuous collection on the machines of an environment."""

    __slots__ = ()



def collection(
    *declarations: ObservationStore,
    every: Duration | None = None,
    retention: SignalRetention | None = None,
) -> Collection:
    """Continuous collection on the machines of an environment.

    Args:
        every: Time between samples on each machine.
        retention: Retention for observations on each collecting machine and at the team's store.
    """
    return build(Collection, {"every": every, "retention": retention}, declarations, one={ObservationStore: "store"})


class Container(Declaration):
    """Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request."""

    __slots__ = ()



def container(
    name: str,
    /,
    *,
    image: str,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    command: ListOf[str] | None = None,
    cpus: Cpus | None = None,
    env: Mapping[str, ProgramValue[App]] | None = None,
    existing: str | None = None,
    keep: Lifecycle | None = None,
    keep_running: bool | None = None,
    lifetime: Lifetime | None = None,
    logs: Logs | None = None,
    mark: str | None = None,
    memory: Size | None = None,
    mounts: Mapping[str, Volume] | None = None,
    port: int | None = None,
    protect: bool | None = None,
    run: Run | None = None,
    timeout: Duration | None = None,
) -> Container:
    """Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request.

    Args:
        name: Unique container name within its environment. The document writes it as `container:<name>`.
        image: Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        command: Command arguments replacing the image's default command. The image entry point still runs.
        cpus: CPUs requested and limited for this container. Omit for no limit.
        env: Environment variables passed to the container.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        keep: Readiness and shutdown settings.
        keep_running: Refuse a routed replacement that would have to stop the running container before its successor is ready.
        lifetime: Container removal policy. Defaults to `stable`.
        logs: Rotation policy for Docker's `json-file` logging driver.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        memory: Memory requested and limited for this container. Omit for no limit.
        mounts: Named volumes by absolute path in the container.
        port: Listening port used by routes and readiness.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        run: Run continuously or create a fresh container on request.
        timeout: Time an on-demand container may run before it is stopped.
    """
    return build(
        Container,
        {
            "id": f"container:{name}",
            "image": image,
            "adopt": adopt,
            "aliases": aliases,
            "command": command,
            "cpus": cpus,
            "env": env,
            "existing": existing,
            "keep": keep,
            "keepRunning": keep_running,
            "lifetime": lifetime,
            "logs": logs,
            "mark": mark,
            "memory": memory,
            "mounts": mounts,
            "port": port,
            "protect": protect,
            "run": run,
            "timeout": timeout,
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
    env: Mapping[str, ProgramValue[App]] | None = None,
    existing: str | None = None,
    keep: Supervision | None = None,
    limits: Limits | None = None,
    logs: Logs | None = None,
    mark: str | None = None,
    protect: bool | None = None,
    schedule: Schedule | None = None,
    scope: Scope | None = None,
    timeout: Duration | None = None,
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
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        schedule: Run the command to completion on a calendar instead of running as a continuous service.
        scope: Service manager scope. Defaults to the user scope locally and system scope in named environments.
        timeout: Time a scheduled command may run before it is stopped.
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
            "mark": mark,
            "protect": protect,
            "schedule": schedule,
            "scope": scope,
            "timeout": timeout,
            "user": user,
        },
    )


class Disk(Declaration):
    """Block storage that outlives its machine."""

    __slots__ = ()



def disk(
    name: str,
    /,
    *declarations: DiskKind,
    on: Machine,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    credential: str | None = None,
    detached: bool | None = None,
    existing: str | None = None,
    filesystem: DiskFilesystem | None = None,
    mark: str | None = None,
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
        credential: Credential variable prefix for a detached disk. Omit to use the account selected by `on`, which an attached disk always does.
        detached: Keep the disk in the machine's location without attaching it.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        filesystem: Filesystem to mount at boot and grow on the attached Linux machine. A blank new disk gets this filesystem. An existing filesystem keeps its data and must have this type.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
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
            "filesystem": filesystem,
            "mark": mark,
            "placement": placement,
            "protect": protect,
            "size": size,
            "slot": slot,
            "snapshot": snapshot,
        },
        declarations,
        one={DiskKind: "kind"},
    )


class DiskKind(Declaration):
    """Type and speed of a disk at AWS, Azure or Google Cloud."""

    __slots__ = ()



def disk_kind(name: str, /, *, iops: int | None = None, throughput: int | None = None) -> DiskKind:
    """Type and speed of a disk at AWS, Azure or Google Cloud.

    Args:
        name: Name of the type at the provider, such as `io2`, `Premium_LRS` or `pd-ssd`.
        iops: Provisioned IOPS, for a type that takes them.
        throughput: Provisioned throughput in MiB per second, or MB per second at Azure, for a type that takes it.
    """
    return build(DiskKind, {"name": name, "iops": iops, "throughput": throughput})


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
    mark: str | None = None,
    protect: bool | None = None,
) -> DiskSnapshot:
    """Point-in-time copy of a disk.

    Args:
        name: Unique snapshot name within its environment. The document writes it as `snapshot:<name>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        credential: Credential variable prefix for a snapshot that a machine locates. Omit to use the account selected by `source`. A snapshot of a disk is in the account of the disk.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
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
            "mark": mark,
            "protect": protect,
        },
    )


class Environment(Declaration):
    """Deployment environment with its own machines, services, application settings, and routes."""

    __slots__ = ()



def environment(
    name: str,
    /,
    *declarations: ReservedAddress | Alert | Backups | Collection | Container | Daemon | Disk | MachineImage | Ingress | Instance | Machine | Monitoring | Vpc | Objective | Override | Place | Scrape | AlertReceiver | RetireMachine | Route | DiskSnapshot | Telemetry | Volume,
    apps: ListOf[App] | None = None,
    billing_exports: Mapping[str, str] | None = None,
    hosted: ListOf[HostedService] | None = None,
    label: str | None = None,
    maintenance: Maintenance | None = None,
    operators: ListOf[IpNet] | None = None,
    postgres: Mapping[str, SettingValue] | None = None,
    registry: ImageRepository | None = None,
    secrets: SecretSources | None = None,
    self_hosted: ListOf[SelfHostedService] | None = None,
    zone: Zone | None = None,
) -> Environment:
    """Deployment environment with its own machines, services, application settings, and routes.

    Args:
        name: Unique environment name within the backend other than `local`. The document writes it as `environment:<name>`.
        apps: Apps to run in this environment. Omit to run every app in the backend. An empty list runs none, beside the containers and daemons.
        billing_exports: BigQuery table that receives the Cloud Billing export of each Google Cloud project, by project ID. `cost` reads the charges of the project there.
        hosted: Hosted service overrides by resource category. Categories omitted here inherit the backend defaults.
        label: Label added to route subdomains so environments can share a DNS zone.
        maintenance: Recurring window for security and Docker updates and the reboots they require.
        operators: SSH source CIDRs for host and provider firewalls. A network with its own operators uses those instead.
        postgres: Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default.
        registry: Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`.
        secrets: Secret source overrides for this environment, inheriting other scopes from the backend.
        self_hosted: Overrides for default self-hosted service implementations.
        zone: Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it.
    """
    return build(
        Environment,
        {
            "id": f"environment:{name}",
            "apps": apps,
            "billingExports": billing_exports,
            "hosted": hosted,
            "label": label,
            "maintenance": maintenance,
            "operators": operators,
            "postgres": postgres,
            "registry": registry,
            "secrets": secrets,
            "selfHosted": self_hosted,
            "zone": zone,
        },
        declarations,
        one={
            Backups: "backup",
            Collection: "collection",
            Ingress: "ingress",
            Monitoring: "monitoring",
            Telemetry: "telemetry",
        },
        many={
            ReservedAddress: "addresses",
            Alert: "alerts",
            Container: "containers",
            Daemon: "daemons",
            Disk: "disks",
            MachineImage: "images",
            Instance: "instances",
            Machine: "machines",
            Vpc: "networks",
            Objective: "objectives",
            Override: "overrides",
            Place: "place",
            Scrape: "prometheus",
            AlertReceiver: "receivers",
            RetireMachine: "retireMachines",
            Route: "routes",
            DiskSnapshot: "snapshots",
            Volume: "volumes",
        },
    )


class Ingress(Declaration):
    """Machine that receives the requests for every route, and the addresses that DNS records lead to."""

    __slots__ = ()



def ingress(
    machine: Machine,
    /,
    *declarations: Acme,
    addresses: ListOf[str] | None = None,
    ttl: int | None = None,
) -> Ingress:
    """Machine that receives the requests for every route, and the addresses that DNS records lead to.

    Args:
        machine: The machine holding the stable route endpoint.
        addresses: Stable IPv4 and IPv6 addresses that DNS records lead to. Omit to use the public addresses of the machine.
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
    cpus: Cpus | None = None,
    existing: str | None = None,
    hosted: HostedService | None = None,
    major: int | None = None,
    mark: str | None = None,
    memory: Size | None = None,
    protect: bool | None = None,
    serves: ListOf[App | Queue] | None = None,
    settings: Mapping[str, SettingValue] | None = None,
    volume: Volume | None = None,
) -> Instance:
    """Named service instance. Assign resources to it with `serves` and select its machine with a placement rule.

    Args:
        service: Resource category this instance serves, such as `postgres` or `bucket`.
        name: Unique instance name within its environment. The document writes it as `instance:<name>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        cpus: CPUs requested and limited for the self-hosted server. Omit for no limit.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        hosted: Hosted service that runs this instance. Omit to use the hosted service of the environment or backend for the category, or a machine.
        major: Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        memory: Memory requested and limited for the self-hosted server. Omit for its default allocation.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        serves: Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. A PostgreSQL instance takes a named queue whose receiving app has no database.
        settings: Startup settings of the selected self-hosted engine. PostgreSQL settings replace environment values of the same name.
        volume: Named volume for the self-hosted server's data directory.
    """
    return build(
        Instance,
        {
            "service": service,
            "id": f"instance:{name}",
            "adopt": adopt,
            "aliases": aliases,
            "cpus": cpus,
            "existing": existing,
            "hosted": hosted,
            "major": major,
            "mark": mark,
            "memory": memory,
            "protect": protect,
            "serves": serves,
            "settings": settings,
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
    secrets: SecretSource | None = None,
    self_hosted: ListOf[SelfHostedService] | None = None,
) -> Local:
    """Development configuration for the computer running the engine.

    Args:
        docker: Docker startup and macOS Linux guest settings.
        postgres: Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default.
        secrets: Source of application values on this computer. Omit to inherit the backend's application source.
        self_hosted: Overrides for default self-hosted service implementations on the development computer.
    """
    return build(
        Local,
        {"docker": docker, "postgres": postgres, "secrets": secrets, "selfHosted": self_hosted},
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
    boot: BootDisk | None = None,
    connection: MachineConnection | None = None,
    existing: str | None = None,
    mark: str | None = None,
    protect: bool | None = None,
    upkeep: Upkeep | None = None,
) -> Machine:
    """Machine available for deployment in an environment.

    Args:
        name: Unique machine name within the backend. The document writes it as `machine:<name>`.
        capacity: Server at a provider, or an existing machine reached over SSH.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        boot: Boot disk for a new AWS, Azure, Google Cloud or Incus machine.
        connection: SSH login, authentication, host verification, routing, and connection settings.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return build(
        Machine,
        {
            "id": f"machine:{name}",
            "capacity": capacity,
            "adopt": adopt,
            "aliases": aliases,
            "boot": boot,
            "connection": connection,
            "existing": existing,
            "mark": mark,
            "protect": protect,
            "upkeep": upkeep,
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
    mark: str | None = None,
    protect: bool | None = None,
) -> MachineImage:
    """Machine image captured from a boot disk.

    Args:
        name: Unique image name within its environment. The document writes it as `image:<name>`.
        machine: Stopped machine whose boot disk becomes the image. For an image that already exists, any machine in its account and location.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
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
            "mark": mark,
            "protect": protect,
        },
    )


class Monitoring(Declaration):
    """Unattended alert policy and placement."""

    __slots__ = ()



def monitoring(
    *,
    disabled: ListOf[DefaultAlert] | None = None,
    heartbeat: Heartbeat | None = None,
    on: Machine | None = None,
    probe_from: Machine | None = None,
    rehearsals: Rehearsals | None = None,
    retain: Duration | None = None,
) -> Monitoring:
    """Unattended alert policy and placement.

    Args:
        disabled: Default rules to disable. A metric alert can also replace a default rule by name.
        heartbeat: Ping an external uptime receiver after a successful evaluation.
        on: Machine that keeps environment-wide alerts. Omit to use the shared observation store or the first reachable machine in name order.
        probe_from: Machine that probes routes from outside their ingress. Omit to use a different reachable machine in name order.
        rehearsals: Restore scheduled copies into disposable instances and report stale rehearsals.
        retain: Time to retain recovered alerts and their evidence. Omit to keep alert history for 90 days.
    """
    return build(
        Monitoring,
        {
            "disabled": disabled,
            "heartbeat": heartbeat,
            "on": on,
            "probeFrom": probe_from,
            "rehearsals": rehearsals,
            "retain": retain,
        },
    )


class Nat(Declaration):
    """Gateway through which machines without a public address reach the internet."""

    __slots__ = ()



def nat(
    *,
    addresses: ListOf[str] | None = None,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    existing: str | None = None,
    mark: str | None = None,
    protect: bool | None = None,
    size: int | None = None,
    uplink: IpNet | None = None,
) -> Nat:
    """Gateway through which machines without a public address reach the internet.

    Args:
        addresses: Allocated, unassigned public IPv4 addresses of the provider account. DigitalOcean takes one, Azure up to 16. Omit to let the provider choose.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        size: Size of a DigitalOcean gateway, required for a new one. The other providers sell no sizes.
        uplink: Range of the subnet that holds an AWS gateway, which has its own way to the internet. Required at AWS alone.
    """
    return build(
        Nat,
        {
            "addresses": addresses,
            "adopt": adopt,
            "aliases": aliases,
            "existing": existing,
            "mark": mark,
            "protect": protect,
            "size": size,
            "uplink": uplink,
        },
    )


class Objective(Declaration):
    """Availability objective for a probe, with error budget thresholds."""

    __slots__ = ()



def objective(
    name: str,
    endpoint: str,
    target: float,
    window: Duration,
    every: Duration,
    /,
    *,
    alerts: ListOf[BurnRate] | None = None,
    on: Machine | None = None,
    timeout: Duration | None = None,
) -> Objective:
    """Availability objective for a probe, with error budget thresholds.

    Args:
        endpoint: An HTTP, HTTPS, TCP, or TLS endpoint. TCP endpoints include the port.
        target: Expected available fraction over the window, such as 0.999.
        on: Machine that runs this probe. Defaults to the public route probe machine, then the monitoring machine.
        timeout: Maximum time to wait for an answer. Defaults to the check interval.
    """
    return build(
        Objective,
        {
            "name": name,
            "endpoint": endpoint,
            "target": target,
            "window": window,
            "every": every,
            "alerts": alerts,
            "on": on,
            "timeout": timeout,
        },
    )


class ObservationStore(Declaration):
    """An OTLP receiver and observation history that the team can query."""

    __slots__ = ()



def observation_store(on: Machine, listen: str, endpoint: str, /) -> ObservationStore:
    """An OTLP receiver and observation history that the team can query.

    Args:
        on: Machine that serves the shared observation history.
        listen: IP address and port the receiver listens on, such as `10.20.0.4:4318` or `[::]:4318`.
        endpoint: Receiver base URL reachable from the collecting machines, app containers and team clients.
    """
    return build(ObservationStore, {"on": on, "listen": listen, "endpoint": endpoint})


class Otlp(Declaration):
    """OTLP endpoint that receives one signal in place of the collector."""

    __slots__ = ()



def otlp(endpoint: str, /, *, protocol: OtlpProtocol | None = None) -> Otlp:
    """OTLP endpoint that receives one signal in place of the collector.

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
    workload: ResourceKind | App | ProcessHandle | Container | Daemon | Instance | Volume,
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
        workload: Process, container, daemon, volume, named instance, or resource category to place.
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


class ConnectionField[Owner: App | None = App | None](Declaration):
    """Declaration that `connection_field()` makes."""

    __slots__ = ()


@overload
def connection_field(key: str,field: Property, /, *, app: App) -> ConnectionField[App]: ...
@overload
def connection_field(key: str, field: Property, /, *, app: App | None = None) -> ConnectionField: ...
def connection_field(key: str, field: Property, /, *, app: App | None = None) -> ConnectionField:
    """Declaration that `connection_field()` makes."""
    return build(ConnectionField, {"key": key, "field": field, "app": app}, tag="connectionField")


class AppSetting[Owner: App | None = App | None](Declaration):
    """Declaration that `app_setting()` makes."""

    __slots__ = ()


@overload
def app_setting(key: str, /, *, app: App) -> AppSetting[App]: ...
@overload
def app_setting(key: str, /, *, app: App | None = None) -> AppSetting: ...
def app_setting(key: str, /, *, app: App | None = None) -> AppSetting:
    """Declaration that `app_setting()` makes."""
    return build(AppSetting, {"key": key, "app": app}, tag="appSetting")


class NamedSecret(Declaration):
    """Declaration that `named_secret()` makes."""

    __slots__ = ()



def named_secret(name: str, /) -> NamedSecret:
    """Declaration that `named_secret()` makes."""
    return build(NamedSecret, {"name": name}, tag="namedSecret")


class PublicUrl(Declaration):
    """Declaration that `public_url()` makes."""

    __slots__ = ()



def public_url(domain: str, /, *, local: str | None = None) -> PublicUrl:
    """Declaration that `public_url()` makes."""
    return build(PublicUrl, {"domain": domain, "local": local}, tag="publicUrl")


class MachineAddress(Declaration):
    """Declaration that `machine_address()` makes."""

    __slots__ = ()



def machine_address(machine: Machine, /, *, local: str | None = None) -> MachineAddress:
    """Declaration that `machine_address()` makes."""
    return build(MachineAddress, {"machine": machine, "local": local}, tag="machineAddress")


class Join[Owner: App | None = App | None](Declaration):
    """Declaration that `join()` makes."""

    __slots__ = ()


@overload
def join(parts: ListOf[ProgramValue[App]], /) -> Join[App]: ...
@overload
def join(parts: ListOf[ProgramValue], /) -> Join: ...
def join(parts: ListOf[ProgramValue], /) -> Join:
    """Declaration that `join()` makes."""
    return build(Join, {"parts": parts}, tag="join")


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
    origins: ListOf[str] | None = None,
    protect: bool | None = None,
    public: bool | None = None,
) -> Bucket:
    """Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app.

    Args:
        name: Shared bucket name. Omit to create a bucket private to the app.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        expire: Expire objects after this many whole days. Omit to keep objects until deleted.
        lock: Keep app credentials from deleting or replacing stored objects. Each stays held until `expire`, for 36,500 days at most, even after `lock` is turned off. Defaults to `False`.
        origins: Web origins, such as `https://shop.example.com`, whose pages can read and write objects with a signed URL. Omit to answer no page.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        public: Allow object reads without credentials to everybody who reaches the store. On a machine that is its private addresses alone. Defaults to `False`.
    """
    return build(
        Bucket,
        {
            "name": name,
            "aliases": aliases,
            "expire": expire,
            "lock": lock,
            "origins": origins,
            "protect": protect,
            "public": public,
        },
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
    message: Message | None = None,
    protect: bool | None = None,
    retention: Duration | None = None,
    size: Size | None = None,
) -> Stream:
    """Append-only event stream with configurable retention.

    Args:
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        database: The app's PostgreSQL request it publishes from. Omit to use the app's only PostgreSQL request.
        entries_per_partition: Entries stored together in one partition. Retention and `size` remove whole partitions. Defaults to 200,000.
        message: Type of each record's payload, which the generated connection of each app carries. Without one, a payload is any JSON value.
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
            "message": message,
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
    message: Message | None = None,
    protect: bool | None = None,
    retention: Duration | None = None,
) -> Queue:
    """Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs.

    Args:
        name: Name shared by sending and receiving apps.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        database: The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one.
        message: Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        retention: Retention from completion or failure. Defaults to 7 days. Dead letters also wait for alert delivery or manual release.
    """
    return build(
        Queue,
        {
            "name": name,
            "aliases": aliases,
            "database": database,
            "message": message,
            "protect": protect,
            "retention": retention,
        },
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
    """Request sign-in for an app. Identity provider deployment is unavailable."""

    __slots__ = ()



def identity(*, callback: str | None = None) -> Identity:
    """Request sign-in for an app. Identity provider deployment is unavailable.

    Args:
        callback: Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE.
    """
    return build(Identity, {"callback": callback}, tag="identity")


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
    mark: str | None = None,
    protect: bool | None = None,
    resource_group: str | None = None,
) -> ReservedAddress:
    """Public address that outlives its machine.

    Args:
        name: Unique address name within its environment. The document writes it as `address:<name>`.
        on: Machine to assign the address to. It also selects the provider account and location.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        credential: Credential variable prefix for a detached address. Omit to use the account selected by `on`, which an attached address always does.
        detached: Reserve the address in the machine's location without assigning it.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        family: Address family of a new address. Defaults to IPv4.
        interface: Provider network interface ID. Specify it when the machine has no unique primary interface.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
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
            "mark": mark,
            "protect": protect,
            "resourceGroup": resource_group,
        },
    )


class RetireMachine(Declaration):
    """Server to remove from its provider account, declared where its machine was."""

    __slots__ = ()



def retire_machine(
    machine: Machine,
    capacity: Capacity,
    provider_id: str,
    /,
    *,
    storage: StorageDisposition | None = None,
) -> RetireMachine:
    """Server to remove from its provider account, declared where its machine was.

    Args:
        capacity: Account and location of the server to retire. At Hostinger, its renewal ends and it runs until its paid term is over.
        provider_id: Provider-assigned ID of the server to retire. The environment must already manage it.
        storage: What becomes of its disks. DigitalOcean, Hostinger and Incus delete the root disk with the server, so state `delete` there.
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



def scrape(
    endpoint: str,
    service: str,
    /,
    *,
    instance: str | None = None,
    maximum: Size | None = None,
    timeout: Duration | None = None,
) -> Scrape:
    """An application or service endpoint that publishes Prometheus metrics in this environment.

    Args:
        endpoint: Exact HTTP or HTTPS metrics endpoint, including its path.
        service: Service name in the captured metrics, and any name for a service outside this environment. Use an app's own name to read its metrics beside its containers.
        instance: Stable name for this endpoint within the service. Defaults to its host, port and path.
        maximum: Maximum response size to ingest from this endpoint. Defaults to 16 MiB.
        timeout: Time allowed for one scrape before recording the endpoint as unavailable. Defaults to the backend's `timeout`, then to one minute.
    """
    return build(
        Scrape,
        {"endpoint": endpoint, "service": service, "instance": instance, "maximum": maximum, "timeout": timeout},
    )


class EnvironmentSecrets(Declaration):
    """Read from the engine's process environment. Supplier and state clients can also use the machine's cloud identity."""

    __slots__ = ()



def environment_secrets() -> EnvironmentSecrets:
    """Read from the engine's process environment. Supplier and state clients can also use the machine's cloud identity."""
    return build(EnvironmentSecrets, {}, tag="environmentSecrets")


class SealedFile(Declaration):
    """An age file relative to the project folder, holding a JSON object of string values."""

    __slots__ = ()



def sealed_file(file: str, identity: SealedFileIdentity, /) -> SealedFile:
    """An age file relative to the project folder, holding a JSON object of string values."""
    return build(SealedFile, {"file": file, "identity": identity}, tag="sealedFile")


class OpenBao(Declaration):
    """An OpenBao KV v2 entry holding string values."""

    __slots__ = ()



def open_bao(
    endpoint: str,
    mount: str,
    path: str,
    /,
    *,
    namespace: str | None = None,
    token: str | None = None,
    version: int | None = None,
) -> OpenBao:
    """An OpenBao KV v2 entry holding string values.

    Args:
        namespace: Namespace containing the mount.
        token: Variable holding the OpenBao token. Omit to read BAO_TOKEN.
        version: Version number. Omit to read the current entry.
    """
    return build(
        OpenBao,
        {
            "endpoint": endpoint,
            "mount": mount,
            "path": path,
            "namespace": namespace,
            "token": token,
            "version": version,
        },
        tag="openBao",
    )


class Secret(Declaration):
    """Value resolved from the environment's secret store, under its stated name or the scoped app variable."""

    __slots__ = ()



def secret(name: str | None = None, /) -> Secret:
    """Value resolved from the environment's secret store, under its stated name or the scoped app variable."""
    return build(Secret, {"name": name}, tag="secret")


class LocalSetting(Declaration):
    """Plain value with a different value of the same type on the development computer."""

    __slots__ = ()



def local_setting(value: SettingValue, local: SettingValue, /) -> LocalSetting:
    """Plain value with a different value of the same type on the development computer."""
    return build(LocalSetting, {"value": value, "local": local}, tag="localSetting")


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


class Dockerfile(Declaration):
    """Build an existing Dockerfile. A process without an `entry` runs the image command."""

    __slots__ = ()



def dockerfile(
    path: str,
    /,
    *,
    context: str | None = None,
    env: Mapping[str, str] | None = None,
    secrets: ListOf[str] | None = None,
    target: str | None = None,
) -> Dockerfile:
    """Build an existing Dockerfile. A process without an `entry` runs the image command.

    Args:
        path: Path of the Dockerfile relative to the repository root.
        context: Build context relative to the repository root. Defaults to the Dockerfile's folder.
        env: Build arguments read by `ARG` instructions.
        secrets: BuildKit secret IDs read by `RUN --mount=type=secret`. Values come from the app secret source.
        target: Dockerfile stage to export. Defaults to the final stage.
    """
    return build(
        Dockerfile,
        {"path": path, "context": context, "env": env, "secrets": secrets, "target": target},
        tag="dockerfile",
    )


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
    """Range of addresses that a subnet reaches through a machine of its network."""

    __slots__ = ()



def static_route(to: IpNet, via: Machine, /) -> StaticRoute:
    """Range of addresses that a subnet reaches through a machine of its network.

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
    """Address range of a network, with the machines and routes in it."""

    __slots__ = ()



def subnet(
    cidr: IpNet,
    /,
    *declarations: Nat | StaticRoute,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    existing: str | None = None,
    ipv6: bool | None = None,
    location: str | None = None,
    machines: ListOf[Machine] | None = None,
    mark: str | None = None,
    protect: bool | None = None,
) -> Subnet:
    """Address range of a network, with the machines and routes in it.

    Args:
        cidr: Range of the subnet inside a block of its network. New subnets take `/16` to `/28` at AWS and DigitalOcean, and up to `/29` at Azure and Google Cloud.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        ipv6: Give the subnet a part of the IPv6 range that AWS picks for the network, beside its `cidr`.
        location: AWS Availability Zone or Google Cloud region of the subnet, required for a new one. Omit it at other providers.
        machines: Machines with an address in the subnet. A provider's machine joins one subnet.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return build(
        Subnet,
        {
            "cidr": cidr,
            "adopt": adopt,
            "aliases": aliases,
            "existing": existing,
            "ipv6": ipv6,
            "location": location,
            "machines": machines,
            "mark": mark,
            "protect": protect,
        },
        declarations,
        one={Nat: "nat"},
        many={StaticRoute: "routes"},
    )


class Telemetry(Declaration):
    """OpenTelemetry collector that receives the metrics, logs and traces of every app."""

    __slots__ = ()



def telemetry(
    endpoint: str,
    /,
    *,
    headers: Mapping[str, str] | None = None,
    logs: Otlp | None = None,
    metrics: Otlp | None = None,
    protocol: OtlpProtocol | None = None,
    request: Size | None = None,
    response: Size | None = None,
    traces: Otlp | None = None,
) -> Telemetry:
    """OpenTelemetry collector that receives the metrics, logs and traces of every app.

    Args:
        endpoint: Collector base URL. HTTP exporters append the path for each signal.
        headers: Request headers the collector asks for, such as an API key, each with the name of the secret that holds its value. No plan, state or log shows the value.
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
            "headers": headers,
            "logs": logs,
            "metrics": metrics,
            "protocol": protocol,
            "request": request,
            "response": response,
            "traces": traces,
        },
    )


class Volume(Declaration):
    """Named storage that outlives the workloads mounting it."""

    __slots__ = ()



def volume(
    name: str,
    /,
    *,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    disk: Disk | None = None,
    existing: str | None = None,
    mark: str | None = None,
    protect: bool | None = None,
) -> Volume:
    """Named storage that outlives the workloads mounting it.

    Args:
        name: Unique volume name within its environment. The document writes it as `volume:<name>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        disk: Disk holding this volume. It must be attached with a filesystem. Omit for storage on the chosen machine's Docker engine.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return build(
        Volume,
        {
            "id": f"volume:{name}",
            "adopt": adopt,
            "aliases": aliases,
            "disk": disk,
            "existing": existing,
            "mark": mark,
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
    ipv6: bool | None = None,
    mark: str | None = None,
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
        ipv6: Have AWS pick an IPv6 range for the network, beside its `blocks`. Azure takes one you state in `blocks`.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        operators: SSH source CIDRs for this network, in place of the environment's operators. Required for public SSH on a new provider network when the environment has none.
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
            "ipv6": ipv6,
            "mark": mark,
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
