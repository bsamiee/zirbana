"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana import _values
lazy from zirbana import aws, azure, backblaze, cloudflare, digitalocean, doppler, github, google, granted, hostinger, incus, neon, netbird, tailscale, wireguard, connections
lazy from zirbana._lists import ListOf
lazy from zirbana._records import ArchiveDeletion, AutomaticRecovery, BackupSchedule, Bake, BaseBackups, BindingAdopt, BindingEndpoint, BindingExisting, BindingGranted, BootDisk, BuildContextApp, BuildContextFolder, BuildContextImage, BuildImages, BuilderBuildkit, BuilderMachine, Buildkit, BuildkitTls, Builds, BurnRate, CertificateAuthority, ContinuousArchiving, Copies, DiskPlacementResourceGroup, DiskPlacementStoragePool, DiskSlotDevice, DiskSlotLun, Docker, DockerfileDevelopment, ExtensionVersion, ExternalAccount, ExternalEndpoint, ExternalEndpointFields, FailoverMaxLag, Heartbeat, HostFile, HostIdentityHostAuthority, HostIdentityHostKey, Lifecycle, Limits, LiveExec, LiveGrpc, LiveHttp, LiveTcp, LivenessNotify, Logs, MachineConnection, Maintenance, PartitioningCount, PartitioningTime, PostgresCopies, PostgresLimits, Process, ProcessRunSchedule, ProcessRunSeed, ProgramFile, Rate, ReadyExec, ReadyGrpc, ReadyHttp, ReadyTcp, RegistryConnectionAuthority, Rehearsals, ReleaseLimits, ReloadCommand, ReloadSignal, RenamedConverted, RequestProcess, Rollout, ScalingTargetCpu, ScalingTargetMemory, ScalingTargetQueueAge, ScalingTargetRequests, Schedule, SealedFileIdentityFile, SecretSources, SignalLimit, SignalRetention, SshAlgorithms, Standbys, Stop, Structure, StructureAllow, Supervision, SystemPackages, Upkeep, VolumeAccessVersions, VolumeVersions
lazy from zirbana._values import Field, Join, Setting, join, setting
lazy from collections.abc import Mapping
lazy from string.templatelib import Template
lazy from typing import Any, Literal, NotRequired, overload, TypedDict

__all__ = [
    "Access",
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
    "Api",
    "App",
    "ArchiveDeletion",
    "Attempts",
    "AutomaticRecovery",
    "Autoscale",
    "Backend",
    "BackupSchedule",
    "Backups",
    "Bake",
    "Base",
    "Base64",
    "BaseBackups",
    "Binary",
    "BinaryFile",
    "Binding",
    "BindingAdopt",
    "BindingEndpoint",
    "BindingExisting",
    "BindingGranted",
    "BootDisk",
    "Bucket",
    "BuildContext",
    "BuildContextApp",
    "BuildContextFolder",
    "BuildContextImage",
    "BuildImages",
    "Builder",
    "BuilderBuildkit",
    "BuilderMachine",
    "Buildkit",
    "BuildkitTls",
    "Builds",
    "BurnRate",
    "Cache",
    "CalendarSpan",
    "Capacity",
    "CertificateAuthority",
    "Challenge",
    "Cluster",
    "ClusterDistribution",
    "Collection",
    "ComputeUnits",
    "Container",
    "ContinuousArchiving",
    "Copies",
    "Cpus",
    "Daemon",
    "DataOwner",
    "DatabaseUrl",
    "Days",
    "DefaultAlert",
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
    "DockerfileDevelopment",
    "Dotnet",
    "Duration",
    "Entrance",
    "Entry",
    "Environment",
    "EnvironmentAddress",
    "EnvironmentSecrets",
    "Expiring",
    "ExportLocation",
    "Expression",
    "Extension",
    "ExtensionVersion",
    "ExternalAccount",
    "ExternalEndpoint",
    "ExternalEndpointFields",
    "ExternalZone",
    "Failover",
    "FailoverMaxLag",
    "Field",
    "FileMode",
    "Files",
    "FilesystemSource",
    "Fraction",
    "Gateway",
    "Grant",
    "Grpc",
    "GrpcProbe",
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
    "Indicator",
    "Ingress",
    "Instance",
    "Interval",
    "IpNet",
    "Ipv4Net",
    "Ipv6Access",
    "Ipv6Net",
    "Join",
    "Json",
    "K3s",
    "K3sSetting",
    "Kubernetes",
    "Kv",
    "Lifecycle",
    "Lifetime",
    "Limits",
    "ListOf",
    "Live",
    "LiveExec",
    "LiveGrpc",
    "LiveHttp",
    "LiveTcp",
    "Liveness",
    "LivenessNotify",
    "Local",
    "LocalValue",
    "Logs",
    "Machine",
    "MachineConnection",
    "MachineImage",
    "MachinePool",
    "Maintenance",
    "Mesh",
    "Message",
    "MissedTimes",
    "Monitoring",
    "Nat",
    "NetworkProvider",
    "Nfs",
    "NfsExport",
    "Node",
    "Objective",
    "ObservationStore",
    "OnChange",
    "OpenBao",
    "Openapi",
    "Otlp",
    "OtlpProtocol",
    "Output",
    "Overlap",
    "Override",
    "Partitioning",
    "PartitioningCount",
    "PartitioningTime",
    "Place",
    "Postgres",
    "PostgresCopies",
    "PostgresLimits",
    "PostgresStore",
    "Probability",
    "Probe",
    "Process",
    "ProcessHandle",
    "ProcessReference",
    "ProcessRunSchedule",
    "ProcessRunSeed",
    "Producer",
    "ProgramFile",
    "Property",
    "PublicExpression",
    "PublicTree",
    "Python",
    "Queue",
    "Rate",
    "RatePeriod",
    "Readiness",
    "Ready",
    "ReadyExec",
    "ReadyGrpc",
    "ReadyHttp",
    "ReadyTcp",
    "Receive",
    "RecordedAddress",
    "Recovery",
    "RegistryConnection",
    "RegistryConnectionAuthority",
    "Rehearsals",
    "ReleaseLimits",
    "Reload",
    "ReloadCommand",
    "ReloadSignal",
    "Renamed",
    "RenamedConverted",
    "Renames",
    "Replicas",
    "Request",
    "RequestProcess",
    "RequestRate",
    "Requests",
    "ReservedAddress",
    "ResourceKind",
    "Restart",
    "RetireMachine",
    "Rollout",
    "Route",
    "Run",
    "Rust",
    "S3Compatible",
    "ScalingTarget",
    "ScalingTargetCpu",
    "ScalingTargetMemory",
    "ScalingTargetQueueAge",
    "ScalingTargetRequests",
    "Schedule",
    "SchemaAuthority",
    "Scope",
    "Scrape",
    "SealedFile",
    "SealedFileIdentity",
    "SealedFileIdentityFile",
    "Secret",
    "SecretSource",
    "SecretSources",
    "SelfHostedService",
    "ServiceReload",
    "Setting",
    "SettingValue",
    "Severity",
    "Share",
    "SharedFilesystem",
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
    "Standbys",
    "Start",
    "StaticRoute",
    "Stop",
    "StorageDisposition",
    "Store",
    "Stream",
    "Structure",
    "StructureAllow",
    "Subnet",
    "Supervision",
    "SystemPackages",
    "Telemetry",
    "Toml",
    "Tree",
    "Upkeep",
    "Visibility",
    "Volume",
    "VolumeAccess",
    "VolumeAccessVersions",
    "VolumeStorage",
    "VolumeVersions",
    "Vpc",
    "Weight",
    "Zone",
    "acme",
    "alert",
    "alert_mail",
    "alert_pager_duty",
    "alert_receiver",
    "alert_slack",
    "alert_webhook",
    "app",
    "autoscale",
    "aws",
    "azure",
    "backblaze",
    "backend",
    "backups",
    "base64",
    "binary",
    "bucket",
    "cache",
    "cloudflare",
    "cluster",
    "collection",
    "connections",
    "container",
    "daemon",
    "digitalocean",
    "disk",
    "disk_kind",
    "disk_snapshot",
    "dockerfile",
    "doppler",
    "dotnet",
    "entrance",
    "environment",
    "environment_secrets",
    "expiring",
    "external_zone",
    "files",
    "gateway",
    "github",
    "google",
    "grant",
    "granted",
    "grpc",
    "hostinger",
    "identity",
    "image",
    "incus",
    "ingress",
    "instance",
    "join",
    "json",
    "k3s",
    "kubernetes",
    "kv",
    "local",
    "local_value",
    "machine",
    "machine_image",
    "machine_pool",
    "monitoring",
    "nat",
    "neon",
    "netbird",
    "nfs",
    "nfs_export",
    "node",
    "objective",
    "observation_store",
    "open_bao",
    "openapi",
    "otlp",
    "output",
    "override",
    "place",
    "postgres",
    "postgres_store",
    "probe",
    "python",
    "queue",
    "receive",
    "requests",
    "reserved_address",
    "retire_machine",
    "route",
    "rust",
    "s3_compatible",
    "scrape",
    "sealed_file",
    "secret",
    "setting",
    "shared_filesystem",
    "ssh",
    "ssh_agent",
    "ssh_certificate",
    "static_route",
    "stream",
    "subnet",
    "tailscale",
    "telemetry",
    "toml",
    "volume",
    "vpc",
    "wireguard",
]


type Access = Literal["read", "write"]


type Address = str
"""Logical address of a declaration or of what an environment records for it, such as `app:shop/database:db` or `network:main/subnet:10.0.1.0/24`."""


type AddressFamily = Literal["ipv4", "ipv6"]


type Admission = Literal["runner"] | IpNet
"""An IPv4 range, or `runner` for the public address of the computer that applies."""


type AlertTransport = AlertWebhook | AlertSlack | AlertPagerDuty | AlertMail
"""Transport used to send alert notifications."""


type Api = Openapi | Grpc
"""Description of what a process answers."""


type Attempts = Literal["unlimited"] | int
"""Maximum start attempts. Accepts a positive count or `unlimited`."""


type Base = Node | Python | Dotnet | Rust
"""Source project built with its language toolchain and package manager."""


type Binary = Literal["present"] | BinaryFile
"""Source of the daemon executable."""


type Binding = BindingExisting | BindingAdopt | BindingGranted | BindingEndpoint
"""Object that satisfies a request: `existing` or `adopt` names one on the server that serves the app, `granted` one another environment grants, `endpoint` one elsewhere."""


type BuildContext = BuildContextApp | BuildContextFolder | BuildContextImage
"""Input of a Dockerfile beside its context."""


type Builder = Literal["local"] | BuilderMachine | BuilderBuildkit
"""Builder of container images, chosen independently of the machines that run them."""


type CalendarSpan = str
"""Span of the calendar in UTC, in whole hours, days and weeks or in whole months and years, such as `12 hours` or `1 month`."""


type Capacity = Ssh | digitalocean.Droplet | aws.Ec2 | azure.VirtualMachine | google.Compute | hostinger.Vps | incus.Machine
"""Server at a provider, or an existing machine reached over SSH."""


type Challenge = Literal["http", "dns"] | Zone
"""Proof that a hostname is yours, as a certificate authority asks for it."""


type ClusterDistribution = Kubernetes | K3s
"""Cluster your team runs, or K3s that the engine installs."""


type ComputeUnits = float
"""Compute units of Neon from 0.25 up, such as `0.25` or `2`. A unit has about 4 GB of memory with the CPU that goes with it."""


type Cpus = float
"""CPUs from 0.01 up, whole or in thousandths, such as `2` or `0.5`."""


type DataOwner = str
"""Owner of data elsewhere: an environment as `<backend>/<environment>`, or a team by its name, such as `billing`."""


type DatabaseUrl = str
"""PostgreSQL connection URI without a password, such as `postgresql://zirbana@state.internal/deployments?sslmode=verify-full`."""


type Days = str
"""Whole days from 1 to 65535, such as `30d`. A day is 24 hours, so `720h` and `P30D` state the same."""


type DefaultAlert = Literal[
                        "route-unreachable",
                        "backup-late",
                        "recovery-point-late",
                        "certificate-expiring",
                        "machine-silent",
                        "collection-late",
                        "disk-full",
                        "dead-job",
                        "relay-stuck",
                        "restart-loop",
                        "database-unreachable",
                        "rehearsal-late",
                        "drift",
                        "duty-failing",
                        "controller-silent",
                        "demand-unmet",
                    ]


type DiskFilesystem = Literal["ext4", "xfs"]


type DiskPlacement = DiskPlacementResourceGroup | DiskPlacementStoragePool
"""Azure resource group or Incus storage pool that holds the disk."""


type DiskSlot = DiskSlotDevice | DiskSlotLun
"""Position at which the provider attaches the disk."""


type DockerStart = Literal["login"]
"""Automatic Docker startup policy for the development computer."""


type Duration = str
"""Time above zero, such as `30s`, `1h 30m` or `2d`, or in ISO 8601 such as `PT30S`. Units run from weeks to microseconds. A day is 24 hours."""


type EnvironmentAddress = str
"""Environment of a backend, such as `shop/production`."""


type ExportLocation = str
"""Exported directory as `host:/path`, such as `nas.example.com:/archive`. An IPv6 address stands in brackets."""


type Expression = Output[Any] | Secret[Literal[True]] | LocalValue[Any] | Json[Any] | Toml[Any] | Base64[Any] | SettingValue | Field[Any] | Join[Any] | Setting[Any] | Template
"""Value a program, setting or build receives: a literal, a field of a declared object, a secret, a join of values, or structured data."""


type Entry = Expression | Secret
"""`Expression` for a place whose key names a value that has no name of its own, such as a setting of an app."""


type PublicExpression = Output[Literal["host", "port", "user", "database", "endpoint", "region", "bucket", "accessKeyId", "forcePathStyle", "requestChecksumCalculation", "prefix", "store", "name", "app", "tls", "authority", "issuer", "discoveryUrl", "jwksUrl", "audience", "clientId", "callback", "scopes", "publicUrl"]] | LocalValue[PublicExpression] | Json[PublicTree] | Toml[PublicTree] | Base64[PublicExpression] | SettingValue | Field[Literal["flag", "port", "text"]] | Join[PublicExpression] | Setting[PublicExpression]
"""`Expression` without a private value, for a place that everybody can read, such as a build argument."""


type Extension = ExtensionVersion | str
"""An extension name from the server catalog, optionally pinned to one of its versions."""


type Failover = Literal["manual", "lossless"] | FailoverMaxLag
"""How a standby takes the place of a lost writer. None does before the former writer is certain to write no more."""


type FileMode = str
"""POSIX permission bits in octal, such as `0640`."""


type FilesystemSource = Nfs | NfsExport | aws.Efs | azure.Files | google.Filestore
"""Where a shared filesystem keeps its files."""


type Fraction = float
"""Part of a whole, above zero and up to one, such as `0.5`."""


type GrpcProbe = str
"""Service to ask about after a slash, such as `/orders.v1.Orders`, with an optional port in front, as in `:9090/orders.v1.Orders`. A slash alone asks about the whole server. Without a slash, a server that has no health service passes too, once it answers."""


type HostIdentity = HostIdentityHostKey | HostIdentityHostAuthority
"""OpenSSH host verification by pinned key or certificate authority."""


type HostedService = aws.Rds | azure.FlexibleServer | google.CloudSql | digitalocean.Postgres | neon.Postgres | aws.ObjectStorage | digitalocean.Spaces | cloudflare.ObjectStorage
"""Hosted service for a resource category. Regional offerings specify their own provider and region."""


type HttpProbe = str
"""HTTP probe path with an optional port prefix, such as `/health` or `:9100/metrics`."""


type ImageRepository = str
"""Repository of an image registry without a tag or digest, such as `ghcr.io/acme/shop`."""


type Indicator = Probe | Requests
"""Answers that an objective counts."""


type Interval = str
"""Time between two runs that every day or every week repeats, so that no restart moves it. Accepts whole minutes that divide a day, such as `15m` and `6h`, and whole hours that divide a week, such as `7d`."""


type IpNet = Ipv4Net | Ipv6Net
"""An IPv4 or IPv6 address with prefix length"""


type Ipv4Net = str
"""An IPv4 address with prefix length"""


type Ipv6Access = Literal["internal", "external"]
"""Who can reach the IPv6 addresses of a subnet, where the firewall admits them."""


type Ipv6Net = str
"""An IPv6 address with prefix length"""


type K3sSetting = SettingValue | ListOf[SettingValue]
"""Value of a K3s option, or a list for an option that repeats."""


type Lifetime = Literal["stable"] | Expiring
"""When the engine removes a container."""


type Live = LiveHttp | LiveGrpc | LiveTcp | LiveExec
"""The workload is restarted once the probe has failed this many times in a row."""


type Liveness = LivenessNotify | Live


type Mesh = tailscale.Tailnet | netbird.Network | wireguard.Network
"""Encrypted network that connects the machines of an environment across suppliers."""


type Message = Mapping[str, object] | bool
"""JSON Schema of a message, as `schemars`, Pydantic, Zod or `JsonSchemaExporter` writes it. Draft 2020-12, with every `$ref` inside the schema itself."""


type MissedTimes = Literal["newest", "all", "skip"]


type NetworkProvider = aws.Vpc | azure.VirtualNetwork | digitalocean.Vpc | google.Vpc
"""Cloud provider, account, and location of the private network."""


type OnChange = Literal["restart", "reload", "none"]
"""What a program needs when this file alone changes."""


type OtlpProtocol = Literal["grpc", "http/protobuf", "http/json"]


type Overlap = Literal["skip", "queue", "allow"]


type Partitioning = PartitioningTime | PartitioningCount


type Probability = float
"""Probability above zero and below one."""


type ProcessReference = App | ProcessHandle
"""Address of an app's process, such as `app:shop/process:web`."""


type Producer = str
"""Object that supplies values: an address of this backend, or one another environment grants, written `<backend>/<environment>/<address>@<revision>`."""


type Property = Literal[
                    "host",
                    "port",
                    "user",
                    "password",
                    "database",
                    "url",
                    "poolUrl",
                    "endpoint",
                    "region",
                    "bucket",
                    "accessKeyId",
                    "secretAccessKey",
                    "forcePathStyle",
                    "requestChecksumCalculation",
                    "prefix",
                    "store",
                    "name",
                    "app",
                    "readUrl",
                    "tls",
                    "authority",
                    "issuer",
                    "discoveryUrl",
                    "jwksUrl",
                    "audience",
                    "clientId",
                    "clientSecret",
                    "callback",
                    "scopes",
                    "publicUrl",
                    "value",
                ]


type RatePeriod = Literal["second", "hour", "day", "week", "month", "year"]
"""Period of an amount. A month has 730 hours, and a year has twelve months."""


type Readiness = Literal["notify"] | Ready


type Ready = ReadyHttp | ReadyGrpc | ReadyTcp | ReadyExec
"""The workload is ready once the probe answers."""


type RecordedAddress = str
"""Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""


type Recovery = Literal["manual"] | AutomaticRecovery
"""What controllers do when a machine is lost. By default they recover it as far as its supplier, its data and its price allow."""


type RegistryConnection = Literal["http"] | RegistryConnectionAuthority
"""How the engine, its builders and the Docker of each machine connect to an image registry."""


type Reload = ReloadSignal | ReloadCommand
"""How a program takes up a changed file while it runs."""


type Renamed = RenamedConverted | str


type Renames = Mapping[str, Renamed]


type Replicas = Literal["each"] | Autoscale | int
"""Number of copies, `each` for one on every eligible machine, or a range that follows the use of the process."""


type Request = RequestProcess | Postgres | Bucket | Cache | Kv | Stream | Queue | Receive | Identity
"""Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend."""


type RequestRate = float
"""Requests per second above zero, such as `50` or `0.2`."""


type ResourceKind = Literal["postgres", "bucket", "cache", "kv", "stream", "identity"]
"""Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category."""


type Restart = Literal["never", "on-failure", "always"]
"""Restart policy after a daemon exits."""


type Run = Literal["continuous", "manual"]


type ScalingTarget = ScalingTargetCpu | ScalingTargetMemory | ScalingTargetRequests | ScalingTargetQueueAge
"""Use of the copies of a program, and the value to keep it at."""


type SchemaAuthority = Literal["read", "reconcile"]


type Scope = Literal["user", "system"]
"""User or system service manager scope."""


type SealedFileIdentity = SealedFileIdentityFile | str
"""Location of the age post-quantum identity that opens the sealed file."""


type SecretSource = EnvironmentSecrets | SealedFile | doppler.Project | aws.SecretsManager | google.SecretManager | azure.KeyVault | OpenBao
"""Existing source of named secret values. The definition holds locations and credential variable names."""


type SelfHostedService = Literal["redis", "rustfs"]
"""Self-hosted service implementation that replaces the default for its category."""


type ServiceReload = Literal["notify"] | Reload
"""How a daemon takes up a changed file while it runs."""


type SettingValue = str | int | bool
"""Text, a whole number or a boolean."""


type Severity = Literal["info", "warning", "error", "critical"]


type Share = float
"""Fraction between zero and one."""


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


type Tree = Expression | float | None | Mapping[str, Tree] | ListOf[Tree]
"""Structured data: an object, a list, a number, `null`, or a value that keeps its type."""


type PublicTree = PublicExpression | float | None | Mapping[str, PublicTree] | ListOf[PublicTree]
"""`Tree` without a private value, for a place that everybody can read, such as a build argument."""


type Visibility = Literal["public", "private"]


type VolumeAccess = Literal["single-machine", "shared"] | VolumeAccessVersions
"""Machines that can mount a volume at one time."""


type VolumeStorage = Disk | SharedFilesystem
"""Disk or shared filesystem that holds a volume."""


type Weight = float
"""Part of the whole, above zero and up to one."""


type Zone = cloudflare.Zone | digitalocean.Zone | aws.Route53 | google.Dns | azure.Dns | ExternalZone
"""DNS zone at its provider. Without `existing` or `adopt`, the engine reads the one public zone the account holds for this domain."""


class ProcessHandle(_values.Declaration):
    """One of the processes of `app()`, for builders that take one."""

    __slots__ = ()
    _segment = "process"

    @property
    def host(self) -> Field[Literal["text"]]:
        return Field(self, "host")

    @property
    def port(self) -> Field[Literal["port"]]:
        return Field(self, "port")

    @property
    def public_url(self) -> Field[Literal["text"]]:
        return Field(self, "publicUrl")

    @property
    def url(self) -> Field[Literal["text"]]:
        return Field(self, "url")


class Acme(_values.Declaration):
    """Account at a certificate authority that orders TLS certificates."""

    __slots__ = ()


def acme(
    email: str,
    /,
    *,
    authority: CertificateAuthority | None = None,
    challenge: Challenge | None = None,
    profile: str | None = None,
) -> Acme:
    """Account at a certificate authority that orders TLS certificates.

    Args:
        email: Contact address for the ACME account.
        authority: Certificate authority to order from. Defaults to Let's Encrypt.
        challenge: How the authority sees that a hostname is yours. Defaults to `dns` for wildcards and beside a second entrance, and to `http` otherwise. Beside a wildcard, every hostname in a zone at its provider takes `dns` too.
        profile: Certificate profile that the authority offers. At Let's Encrypt, `shortlived` stands for certificates that last six days. Omit for the authority's default.
    """
    return _values.build(Acme, {"email": email, "authority": authority, "challenge": challenge, "profile": profile})


class Alert(_values.Declaration):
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
    return _values.build(
        Alert,
        {"rule": rule, "metric": metric, "rate": rate, "service": service, "severity": severity},
    )


class AlertReceiver(_values.Declaration):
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
    return _values.build(AlertReceiver, {"name": name, "transport": transport, "minimum": minimum, "timeout": timeout})


class AlertWebhook(_values.Declaration):
    """POST a JSON notification to an HTTP or HTTPS receiver."""

    __slots__ = ()


def alert_webhook(endpoint: str, /, *, headers: Mapping[str, str] | None = None) -> AlertWebhook:
    """POST a JSON notification to an HTTP or HTTPS receiver.

    Args:
        headers: Request headers and the variable names that supply their values.
    """
    return _values.build(AlertWebhook, {"endpoint": endpoint, "headers": headers}, tag="alertWebhook")


class AlertSlack(_values.Declaration):
    """Post firing and recovery messages through a Slack incoming webhook."""

    __slots__ = ()


def alert_slack(url: str, /) -> AlertSlack:
    """Post firing and recovery messages through a Slack incoming webhook.

    Args:
        url: Variable holding the complete Slack incoming webhook URL.
    """
    return _values.build(AlertSlack, {"url": url}, tag="alertSlack")


class AlertPagerDuty(_values.Declaration):
    """Trigger and resolve through the PagerDuty Events API v2 integration."""

    __slots__ = ()


def alert_pager_duty(routing_key: str, /, *, endpoint: str | None = None) -> AlertPagerDuty:
    """Trigger and resolve through the PagerDuty Events API v2 integration.

    Args:
        routing_key: Variable holding the Events API v2 integration key.
        endpoint: Override the PagerDuty Events API v2 enqueue URL.
    """
    return _values.build(AlertPagerDuty, {"routingKey": routing_key, "endpoint": endpoint}, tag="alertPagerDuty")


class AlertMail(_values.Declaration):
    """Send a message through an SMTP relay for each firing alert and its recovery."""

    __slots__ = ()


def alert_mail(relay: str, from_: str, to: str, /) -> AlertMail:
    """Send a message through an SMTP relay for each firing alert and its recovery.

    Args:
        relay: Variable holding the SMTP relay URL, including credentials when required.
    """
    return _values.build(AlertMail, {"relay": relay, "from": from_, "to": to}, tag="alertMail")


class Openapi(_values.Declaration):
    """HTTP operations of an OpenAPI document, version 3.0 to 3.2."""

    __slots__ = ()


def openapi(document: str, /, *, print: ListOf[str] | None = None) -> Openapi:
    """HTTP operations of an OpenAPI document, version 3.0 to 3.2.

    Args:
        document: Document as JSON or YAML, relative to the app's folder. Files it refers to stand in that folder too.
        print: Command that prints the document as JSON. It runs on your computer in the app's folder with the settings of the process, and `generate` writes what it prints into `document`. By default the file stays as you wrote it.
    """
    return _values.build(Openapi, {"document": document, "print": print}, tag="openapi")


class Grpc(_values.Declaration):
    """gRPC services of `.proto` files. The proxy and the readiness probe speak HTTP/2 without TLS to the process then."""

    __slots__ = ()


def grpc(protos: str, /) -> Grpc:
    """gRPC services of `.proto` files. The proxy and the readiness probe speak HTTP/2 without TLS to the process then.

    Args:
        protos: Folder of the `.proto` files, relative to the app's folder. Their imports start there.
    """
    return _values.build(Grpc, {"protos": protos}, tag="grpc")


class App(_values.Declaration):
    """Deployable application with a source, processes, resource requests, and settings."""

    __slots__ = ()
    _children: Mapping[str, ProcessHandle]

    @property
    def processes(self) -> Mapping[str, ProcessHandle]:
        """The processes by name. Without any stated, the only one is `web`."""
        return self._children

    def resource[Row: Postgres | Bucket | Cache | Kv | Stream | Queue | Receive | Identity](self, resource: Row, /) -> Row:
        """Select a resource by its declaration, to read its outputs elsewhere."""
        return _values.select(self, resource)

    def setting[Row: Setting[Any]](self, setting: Row, /) -> Row:
        """Select a setting by its declaration, to read its outputs elsewhere."""
        return _values.select(self, setting)


def app(
    name: str,
    source: Source,
    /,
    *,
    aliases: ListOf[Address] | None = None,
    env: Mapping[str, Expression] | None = None,
    files: Mapping[str, ProgramFile | Expression] | None = None,
    processes: Mapping[str, Process] | None = None,
    protect: bool | None = None,
    resources: Mapping[str, Request | App | ProcessHandle] | None = None,
    settings: Mapping[str, Entry] | None = None,
) -> App:
    """Deployable application with a source, processes, resource requests, and settings.

    Args:
        name: Unique app name within the backend. The document writes it as `app:<name>`.
        source: Application build input, static files, or prebuilt image.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        env: Environment variables for every process of this app.
        files: Files for every process of this app, by absolute path in its container. State the contents alone, or beside an owner and a mode.
        processes: Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        resources: Resource and process requests keyed by the names the app uses to access them.
        settings: Values the app reads by key, each with the type of its value. An environment can override them.
    """
    return _values.build(
        App,
        {
            "id": f"app:{name}",
            "source": source,
            "aliases": aliases,
            "env": env,
            "files": files,
            "processes": processes,
            "protect": protect,
            "resources": _values.linked(resources, "process", ProcessHandle),
            "settings": _values.owned(settings),
        },
        children=_values.Children(field="processes", kind="process", implied="web", made=ProcessHandle),
    )


class Backend(_values.Declaration):
    """Backend definition containing apps, environments, and defaults shared across deployments."""

    __slots__ = ()


def backend(
    backend: str,
    /,
    *declarations: App | Environment | Local | Telemetry,
    builds: Builds | None = None,
    delivery: github.Delivery | None = None,
    exchange: Store | None = None,
    hosted: ListOf[HostedService] | None = None,
    mesh: Mesh | None = None,
    registries: Mapping[str, RegistryConnection] | None = None,
    registry: ImageRepository | None = None,
    secrets: SecretSources | None = None,
    state: Store | None = None,
    timeout: Duration | None = None,
) -> Backend:
    """Backend definition containing apps, environments, and defaults shared across deployments.

    Args:
        backend: Backend name used to identify its deployments and resources.
        builds: Builders of images and the steps they share. An environment can state its own. By default, images are built on the machines that run them.
        delivery: How a code host promotes revisions and manages previews for this backend.
        exchange: Store through which environments of other backends read what this one grants. Defaults to `state`. State the same one in each backend that grants or uses.
        hosted: Default hosted services by resource category. Named environments can override individual categories.
        mesh: Encrypted network that the machines of each environment join. An environment can state its own.
        registries: Registries that need another connection than HTTPS with a publicly trusted certificate, by the host that images name. `apply` sets up the Docker of each machine for them, and `up` that of this computer.
        registry: Repository that receives images built from this definition and the source of each, such as `ghcr.io/acme/shop`. An environment can name its own.
        secrets: Default sources for application values, supplier credentials and state credentials. Each unspecified scope uses the process environment.
        state: Existing dedicated store for remote state. A bucket must support conditional object writes and be separate from the backup bucket.
        timeout: Maximum duration of an engine operation, measured from command start. Omit to use the caller's deadlines and cancellation.
    """
    return _values.build(
        Backend,
        {
            "backend": backend,
            "builds": builds,
            "delivery": delivery,
            "exchange": exchange,
            "hosted": hosted,
            "mesh": mesh,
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


class Backups(_values.Declaration):
    """Store and policy for recovery copies of durable data."""

    __slots__ = ()


def backups(
    store: Store,
    /,
    *,
    branches: HostedService | None = None,
    continuous: ContinuousArchiving | None = None,
    deletion: ArchiveDeletion | None = None,
    lock: Duration | None = None,
    sanitized: BackupSchedule | None = None,
    schedule: BackupSchedule | None = None,
) -> Backups:
    """Store and policy for recovery copies of durable data.

    Args:
        store: Existing bucket, separate from the backend's state.
        branches: Neon project of its own, stated as `neon.postgres`, in which previews and checkouts start within seconds. `backup create --sanitized` loads the sanitized archives of each PostgreSQL server into a branch there, and each preview or checkout is a branch of that one, which shares its storage. State another project than the one of an environment, as a key for Neon reaches a whole project. Omit to load archives into each preview and checkout.
        continuous: Archive every change of each PostgreSQL server on your machines, to return to any moment within `keep`. State `schedule` beside it, as sanitized archives and moves to another major version or supplier start from copies of single databases. Hosted servers have the recovery of their supplier. Omit to return to scheduled and requested copies alone.
        deletion: Distinct credential used to remove expired archives and unfinished uploads. Omit to keep them all.
        lock: Duration of the object lock placed on every completed archive, starting at upload. It leaves out the files of `continuous`, as pgBackRest locks none. A default retention of the bucket locks those too.
        sanitized: Sanitized archives to make while the engine keeps running, from which checkouts and previews start. They hold the resources that state `copies`. Machines make those of their own data, and a controller those of PostgreSQL at a supplier, on a temporary copy of the server there. Omit to make them on request.
        schedule: Copies to take while the engine keeps running, one of each database, key-value store, bucket and volume. Omit to take copies on request.
    """
    return _values.build(
        Backups,
        {
            "store": store,
            "branches": branches,
            "continuous": continuous,
            "deletion": deletion,
            "lock": lock,
            "sanitized": sanitized,
            "schedule": schedule,
        },
    )


class Node(_values.Declaration):
    """A package folder of a Node project locked by pnpm, npm, Yarn or Bun. A process without an `entry` runs `npm start`."""

    __slots__ = ()


def node(
    path: str,
    /,
    *,
    build: ListOf[str] | None = None,
    cache: ListOf[str] | None = None,
    env: Mapping[str, PublicExpression] | None = None,
    images: BuildImages | None = None,
    include_workspace_root: bool | None = None,
    inputs: ListOf[str] | None = None,
    packages: SystemPackages | None = None,
    secrets: Mapping[str, Entry] | None = None,
) -> Node:
    """A package folder of a Node project locked by pnpm, npm, Yarn or Bun. A process without an `entry` runs `npm start`.

    Args:
        path: Path of the project relative to the repository root.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`.
        images: Builder and runtime base images pinned by digest. The builder provides the project's tools.
        include_workspace_root: Install the dependencies of a pnpm workspace's root too, for a build that runs tools declared there. npm, Yarn and Bun always install them.
        inputs: Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again.
        packages: Debian packages installed in the builder or runtime image.
        secrets: Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable.
    """
    return _values.build(
        Node,
        {
            "path": path,
            "build": build,
            "cache": cache,
            "env": env,
            "images": images,
            "includeWorkspaceRoot": include_workspace_root,
            "inputs": inputs,
            "packages": packages,
            "secrets": secrets,
        },
        tag="node",
    )


class Python(_values.Declaration):
    """A Python project folder locked by uv, Poetry or pip. Each process states its `entry`."""

    __slots__ = ()


def python(
    path: str,
    /,
    *,
    build: ListOf[str] | None = None,
    cache: ListOf[str] | None = None,
    env: Mapping[str, PublicExpression] | None = None,
    images: BuildImages | None = None,
    inputs: ListOf[str] | None = None,
    packages: SystemPackages | None = None,
    secrets: Mapping[str, Entry] | None = None,
) -> Python:
    """A Python project folder locked by uv, Poetry or pip. Each process states its `entry`.

    Args:
        path: Path of the project relative to the repository root.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`.
        images: Builder and runtime base images pinned by digest. The builder provides the project's tools.
        inputs: Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again.
        packages: Debian packages installed in the builder or runtime image.
        secrets: Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable.
    """
    return _values.build(
        Python,
        {
            "path": path,
            "build": build,
            "cache": cache,
            "env": env,
            "images": images,
            "inputs": inputs,
            "packages": packages,
            "secrets": secrets,
        },
        tag="python",
    )


class Dotnet(_values.Declaration):
    """A .NET project file. A process without an `entry` runs the executable named after the file, unless `build` replaces the build."""

    __slots__ = ()


def dotnet(
    path: str,
    /,
    *,
    build: ListOf[str] | None = None,
    cache: ListOf[str] | None = None,
    env: Mapping[str, PublicExpression] | None = None,
    images: BuildImages | None = None,
    inputs: ListOf[str] | None = None,
    packages: SystemPackages | None = None,
    secrets: Mapping[str, Entry] | None = None,
) -> Dotnet:
    """A .NET project file. A process without an `entry` runs the executable named after the file, unless `build` replaces the build.

    Args:
        path: Path of the project relative to the repository root.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`.
        images: Builder and runtime base images pinned by digest. The builder provides the project's tools.
        inputs: Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again.
        packages: Debian packages installed in the builder or runtime image.
        secrets: Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable.
    """
    return _values.build(
        Dotnet,
        {
            "path": path,
            "build": build,
            "cache": cache,
            "env": env,
            "images": images,
            "inputs": inputs,
            "packages": packages,
            "secrets": secrets,
        },
        tag="dotnet",
    )


class Rust(_values.Declaration):
    """A crate folder of a Cargo workspace. A process without an `entry` runs `bin`, unless `build` replaces the build."""

    __slots__ = ()


def rust(
    path: str,
    /,
    *,
    bin: str | None = None,
    build: ListOf[str] | None = None,
    cache: ListOf[str] | None = None,
    env: Mapping[str, PublicExpression] | None = None,
    images: BuildImages | None = None,
    inputs: ListOf[str] | None = None,
    packages: SystemPackages | None = None,
    secrets: Mapping[str, Entry] | None = None,
) -> Rust:
    """A crate folder of a Cargo workspace. A process without an `entry` runs `bin`, unless `build` replaces the build.

    Args:
        path: Path of the project relative to the repository root.
        bin: Cargo binary to build, and to run in a process without an `entry`. Omit to build every binary of the crate.
        build: Custom build command run after installing dependencies. Replaces the default build command.
        cache: Cache directories relative to the repository root, preserved between builds.
        env: Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`.
        images: Builder and runtime base images pinned by digest. The builder provides the project's tools.
        inputs: Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again.
        packages: Debian packages installed in the builder or runtime image.
        secrets: Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable.
    """
    return _values.build(
        Rust,
        {
            "path": path,
            "bin": bin,
            "build": build,
            "cache": cache,
            "env": env,
            "images": images,
            "inputs": inputs,
            "packages": packages,
            "secrets": secrets,
        },
        tag="rust",
    )


class BinaryFile(_values.Declaration):
    """Upload an executable from a path relative to the project. It gets the name the daemon's command starts with."""

    __slots__ = ()


def binary(file: str, /) -> BinaryFile:
    """Upload an executable from a path relative to the project. It gets the name the daemon's command starts with."""
    return _values.build(BinaryFile, {"file": file})


class Ssh(_values.Declaration):
    """Existing machine reached over SSH."""

    __slots__ = ()


def ssh(*, host: str, port: int | None = None, user: str | None = None) -> Ssh:
    """Existing machine reached over SSH.

    Args:
        host: Hostname or IP address of the SSH server.
        port: SSH port. Defaults to 22.
        user: SSH username. Defaults to `root`.
    """
    return _values.build(Ssh, {"host": host, "port": port, "user": user}, tag="ssh")


class Cluster(_values.Declaration):
    """Kubernetes cluster that can run apps of this environment, with their tasks and volumes. Select it with a placement rule."""

    __slots__ = ()


def cluster(
    name: str,
    distribution: ClusterDistribution,
    /,
    *,
    aliases: ListOf[Address] | None = None,
    namespace: str | None = None,
    protect: bool | None = None,
) -> Cluster:
    """Kubernetes cluster that can run apps of this environment, with their tasks and volumes. Select it with a placement rule.

    Args:
        name: Unique cluster name within its environment. The document writes it as `cluster:<name>`.
        distribution: Cluster your team runs, or K3s that the engine installs on machines of this environment.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        namespace: Existing namespace for the objects of this environment. Omit to create one named after the backend and the environment.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return _values.build(
        Cluster,
        {
            "id": f"cluster:{name}",
            "distribution": distribution,
            "aliases": aliases,
            "namespace": namespace,
            "protect": protect,
        },
    )


class Kubernetes(_values.Declaration):
    """Cluster your team runs. The engine changes its own objects there and leaves nodes, add-ons and other workloads alone. Supply its kubeconfig as `ZIRBANA_CLUSTER_<NAME>_KUBECONFIG`."""

    __slots__ = ()


def kubernetes(*, context: str | None = None, egress: ListOf[IpNet] | None = None) -> Kubernetes:
    """Cluster your team runs. The engine changes its own objects there and leaves nodes, add-ons and other workloads alone. Supply its kubeconfig as `ZIRBANA_CLUSTER_<NAME>_KUBECONFIG`.

    Args:
        context: Context of the kubeconfig. Omit to use its current context.
        egress: Source ranges of connections that leave the cluster. Databases and firewalls outside it admit these ranges. With a range of a declared network, its programs reach the machines there at private addresses.
    """
    return _values.build(Kubernetes, {"context": context, "egress": egress}, tag="kubernetes")


class K3s(_values.Declaration):
    """K3s on machines of this environment. The engine installs its members, upgrades and replaces them one at a time and keeps the quorum of its control plane."""

    __slots__ = ()


def k3s(
    version: str,
    servers: ListOf[Machine],
    /,
    *,
    agents: ListOf[Machine] | None = None,
    pods: Ipv4Net | None = None,
    services: Ipv4Net | None = None,
    settings: Mapping[str, K3sSetting] | None = None,
) -> K3s:
    """K3s on machines of this environment. The engine installs its members, upgrades and replaces them one at a time and keeps the quorum of its control plane.

    Args:
        version: Release to run, such as `v1.37.4+k3s1`. Change it to upgrade, by one minor version at a time.
        servers: Machines of the control plane, each with a copy of the cluster's state. Three keep it available after losing one, five after losing two.
        agents: Machines that run workloads alone.
        pods: IPv4 range of the pods, of which each member takes a `/24`. It overlaps no network that the members reach. A cluster keeps the range it started with.
        services: IPv4 range of the services. It overlaps no network that the members reach. A cluster keeps the range it started with.
        settings: Further options of K3s for every member, by their names in its configuration file, such as `kube-apiserver-arg`. K3s checks their values when a member starts, and only logs a warning for a name it does not know. The engine refuses the options it sets itself. By default, `disable` leaves out Traefik and the load balancer of K3s.
    """
    return _values.build(
        K3s,
        {
            "version": version,
            "servers": servers,
            "agents": agents,
            "pods": pods,
            "services": services,
            "settings": settings,
        },
        tag="k3s",
    )


class Collection(_values.Declaration):
    """Continuous collection on the machines of an environment."""

    __slots__ = ()


def collection(
    *declarations: ObservationStore,
    every: Duration | None = None,
    keep: SignalRetention | None = None,
) -> Collection:
    """Continuous collection on the machines of an environment.

    Args:
        every: Time between samples on each machine.
        keep: How long each collecting machine and the team's stores keep observations, and how many bytes of them.
    """
    return _values.build(Collection, {"every": every, "keep": keep}, declarations, many={ObservationStore: "stores"})


class Container(_values.Declaration):
    """Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request."""

    __slots__ = ()
    _segment = "container"

    @property
    def host(self) -> Field[Literal["text"]]:
        return Field(self, "host")

    @property
    def port(self) -> Field[Literal["port"]]:
        return Field(self, "port")

    @property
    def public_url(self) -> Field[Literal["text"]]:
        return Field(self, "publicUrl")

    @property
    def url(self) -> Field[Literal["text"]]:
        return Field(self, "url")


def container(
    name: str,
    /,
    *,
    image: str,
    adopt: str | None = None,
    after: ListOf[App | ProcessHandle | Container | Daemon] | None = None,
    aliases: ListOf[Address] | None = None,
    command: ListOf[str] | None = None,
    cpus: Cpus | None = None,
    env: Mapping[str, Expression] | None = None,
    existing: str | None = None,
    files: Mapping[str, ProgramFile | Expression] | None = None,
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
        after: Processes, containers and daemons that must be ready before this one starts. An app stands for its only process.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        command: Command arguments replacing the image's default command. The image entry point still runs.
        cpus: CPUs requested and limited for this container. Omit for no limit.
        env: Environment variables passed to the container.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        files: Files for the container, by absolute path. State the contents alone, or beside an owner and a mode.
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
    return _values.build(
        Container,
        {
            "id": f"container:{name}",
            "image": image,
            "adopt": adopt,
            "after": after,
            "aliases": aliases,
            "command": command,
            "cpus": cpus,
            "env": env,
            "existing": existing,
            "files": files,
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


class Daemon(_values.Declaration):
    """Native service managed by launchd on macOS or systemd on Linux."""

    __slots__ = ()


def daemon(
    name: str,
    /,
    *,
    command: ListOf[str],
    adopt: str | None = None,
    after: ListOf[App | ProcessHandle | Container | Daemon] | None = None,
    aliases: ListOf[Address] | None = None,
    binary: Binary | None = None,
    cwd: str | None = None,
    env: Mapping[str, Expression] | None = None,
    existing: str | None = None,
    files: Mapping[str, ProgramFile | Expression] | None = None,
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
        after: Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        binary: Executable source. Defaults to a program already installed on the host.
        cwd: Working directory. Defaults to the engine directory for the service's scope.
        env: Process environment. The default `PATH` is used unless overridden here.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        files: Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change.
        keep: Startup, restart, readiness, liveness and shutdown settings.
        limits: Resource limits for the daemon.
        logs: File limits for launchd on macOS. Omit on Linux, where the journal controls retention.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        schedule: Run the command to completion on a calendar instead of running as a continuous service.
        scope: Service manager scope. Defaults to the user scope locally and system scope in named environments.
        timeout: Time a scheduled command may run before it is stopped.
        user: Username for a system service. Defaults to `root`.
    """
    return _values.build(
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
            "files": files,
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


class Disk(_values.Declaration):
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
    return _values.build(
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


class DiskKind(_values.Declaration):
    """Type and speed of a disk at AWS, Azure or Google Cloud."""

    __slots__ = ()


def disk_kind(name: str, /, *, iops: int | None = None, throughput: int | None = None) -> DiskKind:
    """Type and speed of a disk at AWS, Azure or Google Cloud.

    Args:
        name: Name of the type at the provider, such as `io2`, `Premium_LRS` or `pd-ssd`.
        iops: Provisioned IOPS, for a type that takes them.
        throughput: Provisioned throughput in MiB per second, or MB per second at Azure, for a type that takes it.
    """
    return _values.build(DiskKind, {"name": name, "iops": iops, "throughput": throughput})


class DiskSnapshot(_values.Declaration):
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
    return _values.build(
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


class Entrance(_values.Declaration):
    """Machine that receives requests at addresses other than its own, as behind address translation or a load balancer."""

    __slots__ = ()


def entrance(machine: Machine, addresses: ListOf[str], /) -> Entrance:
    """Machine that receives requests at addresses other than its own, as behind address translation or a load balancer.

    Args:
        addresses: Stable IPv4 and IPv6 addresses that DNS records lead to, in place of the public addresses of the machine.
    """
    return _values.build(Entrance, {"machine": machine, "addresses": addresses})


class Environment(_values.Declaration):
    """Deployment environment with its own machines, services, application settings, and routes."""

    __slots__ = ()


def environment(
    name: str,
    /,
    *declarations: ReservedAddress | Alert | Backups | Cluster | Collection | Container | Daemon | Disk | Grant | MachineImage | Ingress | Instance | MachinePool | Machine | Monitoring | Vpc | Objective | Override | Place | Scrape | AlertReceiver | RetireMachine | Route | SharedFilesystem | DiskSnapshot | Telemetry | Volume,
    apps: ListOf[App] | None = None,
    billing_exports: Mapping[str, str] | None = None,
    builds: Builds | None = None,
    hosted: ListOf[HostedService] | None = None,
    label: str | None = None,
    maintenance: Maintenance | None = None,
    mesh: Mesh | None = None,
    operators: ListOf[IpNet] | None = None,
    postgres: Mapping[str, SettingValue] | None = None,
    recovery: Recovery | None = None,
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
        builds: Builders and shared steps of this environment. What it leaves out comes from the backend's `builds`.
        hosted: Hosted service overrides by resource category. Categories omitted here inherit the backend defaults.
        label: Label added to route subdomains so environments can share a DNS zone.
        maintenance: Recurring window for security and Docker updates and the reboots they require.
        mesh: Encrypted network that the machines of this environment join. Defaults to the backend's `mesh`.
        operators: SSH source CIDRs for host and provider firewalls. A network with its own operators uses those instead.
        postgres: Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default.
        recovery: What controllers do when a machine is lost. State `manual` to leave each act to a person.
        registry: Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`.
        secrets: Secret source overrides for this environment, inheriting other scopes from the backend.
        self_hosted: Overrides for default self-hosted service implementations.
        zone: Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it.
    """
    return _values.build(
        Environment,
        {
            "id": f"environment:{name}",
            "apps": apps,
            "billingExports": billing_exports,
            "builds": builds,
            "hosted": hosted,
            "label": label,
            "maintenance": maintenance,
            "mesh": mesh,
            "operators": operators,
            "postgres": postgres,
            "recovery": recovery,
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
            Cluster: "clusters",
            Container: "containers",
            Daemon: "daemons",
            Disk: "disks",
            Grant: "grants",
            MachineImage: "images",
            Instance: "instances",
            MachinePool: "machinePools",
            Machine: "machines",
            Vpc: "networks",
            Objective: "objectives",
            Override: "overrides",
            Place: "place",
            Scrape: "prometheus",
            AlertReceiver: "receivers",
            RetireMachine: "retireMachines",
            Route: "routes",
            SharedFilesystem: "sharedFilesystems",
            DiskSnapshot: "snapshots",
            Volume: "volumes",
        },
    )


class Output[Contents](_values.Unresolved[Contents], _values.Declaration):
    """Field of a declared object, resolved for the program that reads it."""

    __slots__ = ()


def output[Field: Property](from_: Producer, field: Field, /) -> Output[Field]:
    """Field of a declared object, resolved for the program that reads it.

    Args:
        from_: Object that supplies the value, such as `app:shop/database:db`, `app:shop/process:web` or `machine:web`.
        field: Field of that object, such as `poolUrl`.
    """
    return _values.build(Output, {"from": from_, "field": field}, tag="output")


class Secret[Named: bool = bool](_values.Unresolved[Named], _values.Declaration):
    """Entry of the application secret source."""

    __slots__ = ()


@overload
def secret(name: str, /) -> Secret[Literal[True]]: ...
@overload
def secret() -> Secret[Literal[False]]: ...
def secret(name: str | None = None, /) -> Secret:
    """Entry of the application secret source.

    Args:
        name: Name of the entry. Omit it in an app setting to read the variable scoped to the app and its key, or in a build secret to read the entry with the name of that secret.
    """
    return _values.build(Secret, {"name": name}, tag="secret")


class LocalValue[Contents](_values.Unresolved[Contents], _values.Declaration):
    """Value with another one of the same type on the development computer."""

    __slots__ = ()


def local_value[Value: Entry, Local: Entry](value: Value, local: Local, /) -> LocalValue[Value | Local]:
    """Value with another one of the same type on the development computer.

    Args:
        value: Value in named environments.
        local: Value on the development computer.
    """
    return _values.build(LocalValue, {"value": value, "local": local}, tag="localValue")


class Json[Contents](_values.Unresolved[Contents], _values.Declaration):
    """Structured data as JSON text, each value with its type. Readers of YAML take it too."""

    __slots__ = ()


def json[Value: Tree](value: Value, /) -> Json[Value]:
    """Structured data as JSON text, each value with its type. Readers of YAML take it too.

    Args:
        value: Data to write.
    """
    return _values.build(Json, {"value": _values.Data(value)}, tag="json")


class Toml[Contents](_values.Unresolved[Contents], _values.Declaration):
    """Structured data as a TOML document, each value with its type."""

    __slots__ = ()


def toml[Value: Tree](value: Value, /) -> Toml[Value]:
    """Structured data as a TOML document, each value with its type.

    Args:
        value: Object to write. TOML has no `null`.
    """
    return _values.build(Toml, {"value": _values.Data(value)}, tag="toml")


class Base64[Contents](_values.Unresolved[Contents], _values.Declaration):
    """Bytes that Base64 text stands for, such as a keystore from a secret store."""

    __slots__ = ()


def base64[Value: Entry](value: Value, /) -> Base64[Value]:
    """Bytes that Base64 text stands for, such as a keystore from a secret store.

    Args:
        value: Base64 text. It can have line breaks and leave out its padding.
    """
    return _values.build(Base64, {"value": value}, tag="base64")


class Nfs(_values.Declaration):
    """Disk whose files the engine serves over NFS from the machine it is attached to."""

    __slots__ = ()


def nfs(disk: Disk, /) -> Nfs:
    """Disk whose files the engine serves over NFS from the machine it is attached to.

    Args:
        disk: Disk that holds the files. It needs a `filesystem`.
    """
    return _values.build(Nfs, {"disk": disk}, tag="nfs")


class NfsExport(_values.Declaration):
    """Directory that an NFS server outside this environment exports."""

    __slots__ = ()


def nfs_export(location: ExportLocation, /) -> NfsExport:
    """Directory that an NFS server outside this environment exports."""
    return _values.build(NfsExport, {"location": location}, tag="nfsExport")


class Gateway(_values.Declaration):
    """Gateway of a Kubernetes cluster that answers public routes, as the Gateway API declares it. Your team runs it with its addresses, certificates and trusted proxies. DNS records lead to the addresses it reports."""

    __slots__ = ()


def gateway(cluster: Cluster, name: str, listener: str, /, *, namespace: str | None = None) -> Gateway:
    """Gateway of a Kubernetes cluster that answers public routes, as the Gateway API declares it. Your team runs it with its addresses, certificates and trusted proxies. DNS records lead to the addresses it reports.

    Args:
        name: Name of the `Gateway` object.
        listener: Listener of the gateway that takes the routes.
        namespace: Namespace of the gateway. Defaults to the one with the objects of this environment.
    """
    return _values.build(Gateway, {"cluster": cluster, "name": name, "listener": listener, "namespace": namespace})


class Grant(_values.Declaration):
    """Object of this environment that environments of other backends can use. Each gets a login of its own."""

    __slots__ = ()


def grant(
    from_: Postgres | Bucket | Cache | Kv | Stream | Queue | Receive | Identity | App | ProcessHandle | Container | Machine,
    /,
    *,
    to: ListOf[EnvironmentAddress],
    access: Access | None = None,
    fields: ListOf[Property] | None = None,
) -> Grant:
    """Object of this environment that environments of other backends can use. Each gets a login of its own.

    Args:
        from_: Database, cache, key-value store or bucket of an app, a shared bucket, or a process, container or machine.
        to: Environments that can use it, as `<backend>/<environment>`.
        access: What they can do with the data. Defaults to `read`.
        fields: Fields they can read. Omit to grant the whole connection, which a request of another backend needs. A process or container gives its `publicUrl`, a machine its `host`.
    """
    return _values.build(Grant, {"from": _values.sole(from_), "to": to, "access": access, "fields": fields})


class Probe(_values.Declaration):
    """Checks of an endpoint, one in each interval. Any failure in an interval counts once."""

    __slots__ = ()


def probe(endpoint: str, every: Duration, /, *, on: Machine | None = None, timeout: Duration | None = None) -> Probe:
    """Checks of an endpoint, one in each interval. Any failure in an interval counts once.

    Args:
        endpoint: An HTTP, HTTPS, TCP, or TLS endpoint. TCP endpoints include the port.
        on: Machine that runs this probe. Defaults to the machine that probes routes.
        timeout: Maximum time to wait for an answer. Defaults to the check interval.
    """
    return _values.build(Probe, {"endpoint": endpoint, "every": every, "on": on, "timeout": timeout}, tag="probe")


class Requests(_values.Declaration):
    """Requests that visitors send to a process or container over its routes, counted by the proxy. An answer with status 500 or above is bad."""

    __slots__ = ()


def requests(to: App | ProcessHandle | Container, /, *, within: Duration | None = None) -> Requests:
    """Requests that visitors send to a process or container over its routes, counted by the proxy. An answer with status 500 or above is bad.

    Args:
        within: Time within which an answer is good, such as `300ms`. Omit to count failures alone.
    """
    return _values.build(Requests, {"to": _values.sole(to), "within": within}, tag="requests")


class Ingress(_values.Declaration):
    """Entrances that receive the requests for every route, and what holds for all of them."""

    __slots__ = ()


def ingress(
    entrances: Machine | Entrance | Gateway | ListOf[Machine | Entrance | Gateway],
    /,
    *declarations: Acme,
    trusted_proxies: ListOf[IpNet] | None = None,
    ttl: int | None = None,
) -> Ingress:
    """Entrances that receive the requests for every route, and what holds for all of them.

    Args:
        entrances: Machines that answer the requests, each with all routes and certificates, and gateways of Kubernetes clusters. DNS records lead to every one of them. Several keep the routes up when one is lost. State a machine with `addresses` where others than its own lead to it.
        trusted_proxies: Address ranges of proxies and load balancers in front of the entrances. Apps get the address and scheme of a visitor from what these forward. The same headers from anybody else are dropped. Omit when visitors connect directly.
        ttl: Time to live for managed DNS records, in seconds. Amazon Route 53, Cloud DNS, Azure DNS and DigitalOcean need one.
    """
    return _values.build(
        Ingress,
        {"entrances": entrances, "trustedProxies": trusted_proxies, "ttl": ttl},
        declarations,
        one={Acme: "certificates"},
    )


class Instance(_values.Declaration):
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
    standbys: Standbys | None = None,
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
        standbys: More PostgreSQL servers that repeat every change of this one. One of them can take its place when it is lost, and they answer the reads of apps that state `max_staleness`. Each keeps its data on a machine of its own, so leave out `hosted` and `volume`. A development computer runs one server without them. Omit to run one server.
        volume: Named volume for the self-hosted server's data directory.
    """
    return _values.build(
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
            "standbys": standbys,
            "volume": volume,
        },
    )


class Expiring(_values.Declaration):
    """Remove once the time has passed."""

    __slots__ = ()


def expiring(time: Duration, /, *, renew: bool | None = None) -> Expiring:
    """Remove once the time has passed.

    Args:
        time: Lifetime before automatic removal.
        renew: Start the time again at each new connection from outside the container's network. By default the time runs out regardless of use.
    """
    return _values.build(Expiring, {"time": time, "renew": renew}, tag="expiring")


class Local(_values.Declaration):
    """Development configuration for the computer running the engine."""

    __slots__ = ()


def local(
    *declarations: Container | Daemon | Instance | Override | Volume,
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
    return _values.build(
        Local,
        {"docker": docker, "postgres": postgres, "secrets": secrets, "selfHosted": self_hosted},
        declarations,
        many={
            Container: "containers",
            Daemon: "daemons",
            Instance: "instances",
            Override: "overrides",
            Volume: "volumes",
        },
    )


class Machine(_values.Declaration):
    """Machine available for deployment in an environment."""

    __slots__ = ()
    _segment = "machine"

    @property
    def host(self) -> Field[Literal["text"]]:
        return Field(self, "host")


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
    site: str | None = None,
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
        site: Place that fails as a whole, such as a building or a rack. Copies and standbys are spread over machines whose sites differ. Defaults to the zone or region that the supplier names. Over SSH it is unknown until you state it.
    """
    return _values.build(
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
            "site": site,
            "upkeep": upkeep,
        },
    )


class MachineImage(_values.Declaration):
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
    return _values.build(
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


class MachinePool(_values.Declaration):
    """Machines that the engine orders while the others lack room, and retires once the work fits without them. Members are named after the pool, such as `machine:burst-1`."""

    __slots__ = ()


def machine_pool(
    name: str,
    capacity: Capacity,
    max: int,
    /,
    *,
    aliases: ListOf[Address] | None = None,
    boot: BootDisk | None = None,
    connection: MachineConnection | None = None,
    min: int | None = None,
    protect: bool | None = None,
    site: str | None = None,
    spend: Rate | None = None,
    stabilization: Duration | None = None,
    upkeep: Upkeep | None = None,
) -> MachinePool:
    """Machines that the engine orders while the others lack room, and retires once the work fits without them. Members are named after the pool, such as `machine:burst-1`.

    Args:
        name: Unique machine-pool name within the backend. The document writes it as `machine-pool:<name>`.
        capacity: Server that each member is, with its `launch` or `order`.
        max: Most members at one time.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        boot: Boot disk of each member at AWS, Azure, Google Cloud or Incus.
        connection: SSH login, authentication, host verification, routing, and connection settings of each member.
        min: Members to keep while the work fits without them. Defaults to none.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        site: Place that fails as a whole and holds every member, such as a building. Defaults to the zone or region that the supplier names for each.
        spend: Most that all members may cost together. The engine then orders no member without a known price in this currency. Omit to limit their number alone.
        stabilization: Time for which the work has to fit without a member before it leaves. Defaults to 10 minutes.
    """
    return _values.build(
        MachinePool,
        {
            "id": f"machine-pool:{name}",
            "capacity": capacity,
            "max": max,
            "aliases": aliases,
            "boot": boot,
            "connection": connection,
            "min": min,
            "protect": protect,
            "site": site,
            "spend": spend,
            "stabilization": stabilization,
            "upkeep": upkeep,
        },
    )


class Monitoring(_values.Declaration):
    """Unattended alert policy and placement."""

    __slots__ = ()


def monitoring(
    *,
    disabled: ListOf[DefaultAlert] | None = None,
    heartbeat: Heartbeat | None = None,
    keep: Duration | None = None,
    probe_from: Machine | None = None,
    rehearsals: Rehearsals | None = None,
) -> Monitoring:
    """Unattended alert policy and placement.

    Args:
        disabled: Default rules to disable. A metric alert can also replace a default rule by name.
        heartbeat: Ping an external uptime receiver after a successful evaluation.
        keep: Time to keep recovered alerts and their evidence. Omit for 90 days.
        probe_from: Machine that probes routes and objectives from outside their entrances. Omit to use the first shared store that is no entrance and answers, or the first other machine in name order.
        rehearsals: Restore scheduled copies into disposable instances, and with `continuous` replay each PostgreSQL server to its newest instant beside it. Reports stale rehearsals.
    """
    return _values.build(
        Monitoring,
        {"disabled": disabled, "heartbeat": heartbeat, "keep": keep, "probeFrom": probe_from, "rehearsals": rehearsals},
    )


class Nat(_values.Declaration):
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
        uplink: Range of another subnet that holds the AWS gateway and has its own way to the internet. State it for a subnet in a constrained Availability Zone, where AWS supports no gateway.
    """
    return _values.build(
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


class Objective(_values.Declaration):
    """Share of answers that has to be good, with error budget thresholds."""

    __slots__ = ()


def objective(
    name: str,
    of: Indicator,
    target: float,
    window: Duration,
    /,
    *,
    alerts: ListOf[BurnRate] | None = None,
) -> Objective:
    """Share of answers that has to be good, with error budget thresholds.

    Args:
        of: Answers it counts: those of a probe, or those to the requests of visitors.
        target: Expected fraction of good answers over the window, such as 0.999.
    """
    return _values.build(Objective, {"name": name, "of": of, "target": target, "window": window, "alerts": alerts})


class ObservationStore(_values.Declaration):
    """An OTLP receiver and observation history that the team can query."""

    __slots__ = ()


def observation_store(on: Machine, listen: str, endpoint: str, /) -> ObservationStore:
    """An OTLP receiver and observation history that the team can query.

    Args:
        on: Machine that serves the shared observation history.
        listen: IP address and port the receiver listens on, such as `10.20.0.4:4318` or `[::]:4318`.
        endpoint: Receiver base URL reachable from the collecting machines, app containers and team clients.
    """
    return _values.build(ObservationStore, {"on": on, "listen": listen, "endpoint": endpoint})


class Otlp(_values.Declaration):
    """OTLP endpoint that receives one signal in place of the collector."""

    __slots__ = ()


def otlp(endpoint: str, /, *, protocol: OtlpProtocol | None = None) -> Otlp:
    """OTLP endpoint that receives one signal in place of the collector.

    Args:
        endpoint: Exact endpoint for this signal, including its complete path for OTLP over HTTP.
        protocol: Transport for this signal. Inherits the collector protocol when omitted.
    """
    return _values.build(Otlp, {"endpoint": endpoint, "protocol": protocol})


class Override(_values.Declaration):
    """What differs for one app where it runs."""

    __slots__ = ()


def override(
    app: App,
    /,
    *,
    resources: Mapping[str, Binding | granted.Bucket | granted.Cache | granted.Database | granted.Kv] | None = None,
    rollout: Rollout | None = None,
    settings: Mapping[str, Expression] | None = None,
) -> Override:
    """What differs for one app where it runs.

    Args:
        app: App receiving the overrides.
        resources: Objects this backend does not create, by the app's resource key: one on the server that serves the app, one another environment grants, or an endpoint elsewhere.
        rollout: How a new release takes over from the one that runs. By default all its copies start, get every visitor once they are ready, and the former ones stop.
        settings: Values that replace those of the app's settings under the same keys, each of the same type.
    """
    return _values.build(
        Override,
        {"app": app, "resources": _values.recorded(resources, "granted"), "rollout": rollout, "settings": settings},
    )


class Place(_values.Declaration):
    """Placement rule for a workload or service instance, including where it can run, its replica count and process size."""

    __slots__ = ()


def place(
    workload: ResourceKind | App | ProcessHandle | Container | Daemon | Instance | Volume,
    /,
    *,
    cpus: Cpus | None = None,
    gpus: int | None = None,
    memory: Size | None = None,
    on: Machine | MachinePool | Cluster | ListOf[Machine | MachinePool | Cluster] | None = None,
    replicas: Replicas | None = None,
    service: str | None = None,
) -> Place:
    """Placement rule for a workload or service instance, including where it can run, its replica count and process size.

    Args:
        workload: App, process, container, daemon, volume, named instance, or resource category to place. The `on` of an app holds for each of its processes, tasks included, whose own rule states none. Its other fields count and size its only process. A volume without a rule goes where the rules of the programs that mount it agree.
        cpus: CPUs requested and limited per replica of a process here. Omit to use what the process states for every environment.
        gpus: GPUs required per replica of a process here. Omit to use what the process states for every environment.
        memory: Memory requested and limited per replica of a process here. Omit to use what the process states for every environment.
        on: Eligible machines and machine pools, or one cluster for a process or a volume. Omit to use every machine in the environment that is reserved for nothing else, and its machine pools for a continuous process that keeps no data on a machine. An instance with `hosted` takes no machine. One with `standbys` takes one more than their `count`.
        replicas: Copies of a continuous process, as a count or as a range that follows its use. Defaults to 1. Other workloads support one copy, and a PostgreSQL instance has `standbys`. Hosted services manage their own replicas.
        service: Existing Kubernetes service in the namespace that leads to this process from now on. The engine changes nothing of it but the pods it selects, and gives it back once the process or this field leaves.
    """
    return _values.build(
        Place,
        {
            "workload": workload,
            "cpus": cpus,
            "gpus": gpus,
            "memory": memory,
            "on": on,
            "replicas": replicas,
            "service": service,
        },
    )


class Autoscale(_values.Declaration):
    """Range of copies whose count follows the use of a program."""

    __slots__ = ()


def autoscale(
    min: int,
    max: int,
    targets: ListOf[ScalingTarget],
    /,
    *,
    stabilization: Duration | None = None,
) -> Autoscale:
    """Range of copies whose count follows the use of a program.

    Args:
        min: Fewest copies. With `0`, the program has no copy until a job waits for it, which takes a `queueAge` target.
        max: Most copies.
        targets: Use that the copies should have on average. The target that takes the most copies decides their count.
        stabilization: Time for which fewer copies have to suffice before any stops. Defaults to 5 minutes. More copies start at once.
    """
    return _values.build(
        Autoscale,
        {"min": min, "max": max, "targets": targets, "stabilization": stabilization},
        tag="autoscale",
    )


class Postgres(_values.ServiceRequest["connections.RelationalDatabase"]):
    """A PostgreSQL database."""

    __slots__ = ()
    _segment = "database"

    @property
    def authority(self) -> Field[Literal["text"]]:
        return Field(self, "authority")

    @property
    def database(self) -> Field[Literal["text"]]:
        return Field(self, "database")

    @property
    def host(self) -> Field[Literal["text"]]:
        return Field(self, "host")

    @property
    def password(self) -> Field[Literal["secret"]]:
        return Field(self, "password")

    @property
    def pool_url(self) -> Field[Literal["secret"]]:
        return Field(self, "poolUrl")

    @property
    def port(self) -> Field[Literal["port"]]:
        return Field(self, "port")

    @property
    def read_url(self) -> Field[Literal["secret"]]:
        return Field(self, "readUrl")

    @property
    def tls(self) -> Field[Literal["flag"]]:
        return Field(self, "tls")

    @property
    def url(self) -> Field[Literal["secret"]]:
        return Field(self, "url")

    @property
    def user(self) -> Field[Literal["text"]]:
        return Field(self, "user")


def postgres(
    *,
    aliases: ListOf[Address] | None = None,
    copies: PostgresCopies | None = None,
    extensions: ListOf[Extension] | None = None,
    limits: PostgresLimits | None = None,
    max_staleness: Duration | None = None,
    protect: bool | None = None,
    queries: str | None = None,
    settings: Mapping[str, SettingValue] | None = None,
    structure: Structure | str | None = None,
) -> Postgres:
    """A PostgreSQL database.

    Args:
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        copies: How to make a sanitized copy of this database. State `{}` to copy it unchanged. Omit to keep its rows where they are, so a copy starts with the schema and seeds.
        extensions: PostgreSQL extensions to install. List each extension once, by its name or with one version.
        limits: Limits for this database's use of its PostgreSQL server.
        max_staleness: How old the data may be that `readUrl` returns, such as `10s`. Standbys at most this far behind the writer then answer, and the writer where there is none. A read can miss a commit from just before it. Omit to read from the writer.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        queries: Folder of named SQL statements relative to the app. Generation describes them in an isolated PostgreSQL database and writes a typed function for each.
        settings: Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration.
        structure: Desired schema, specified by a SQL folder path or a schema configuration with renames, allowed changes and partitions.
    """
    return _values.build(
        Postgres,
        {
            "aliases": aliases,
            "copies": copies,
            "extensions": extensions,
            "limits": limits,
            "maxStaleness": max_staleness,
            "protect": protect,
            "queries": queries,
            "settings": settings,
            "structure": structure,
        },
        tag="postgres",
    )


class Bucket[Named: bool = bool](_values.ServiceRequest["connections.ObjectStorage"], _values.Marker[Named]):
    """Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app."""

    __slots__ = ()
    _segment = "bucket"

    @property
    def access_key_id(self) -> Field[Literal["text"]]:
        return Field(self, "accessKeyId")

    @property
    def authority(self) -> Field[Literal["text"]]:
        return Field(self, "authority")

    @property
    def bucket(self) -> Field[Literal["text"]]:
        return Field(self, "bucket")

    @property
    def endpoint(self) -> Field[Literal["text"]]:
        return Field(self, "endpoint")

    @property
    def force_path_style(self) -> Field[Literal["flag"]]:
        return Field(self, "forcePathStyle")

    @property
    def region(self) -> Field[Literal["text"]]:
        return Field(self, "region")

    @property
    def request_checksum_calculation(self) -> Field[Literal["text"]]:
        return Field(self, "requestChecksumCalculation")

    @property
    def secret_access_key(self) -> Field[Literal["secret"]]:
        return Field(self, "secretAccessKey")

    @property
    def tls(self) -> Field[Literal["flag"]]:
        return Field(self, "tls")


@overload
def bucket(
    name: str,
    /,
    *,
    aliases: ListOf[Address] | None = None,
    copies: Copies | None = None,
    expire: Days | None = None,
    lock: bool | None = None,
    origins: ListOf[str] | None = None,
    protect: bool | None = None,
    public: bool | None = None,
) -> Bucket[Literal[True]]: ...
@overload
def bucket(
    *,
    aliases: ListOf[Address] | None = None,
    copies: Copies | None = None,
    expire: Days | None = None,
    lock: bool | None = None,
    origins: ListOf[str] | None = None,
    protect: bool | None = None,
    public: bool | None = None,
) -> Bucket[Literal[False]]: ...
def bucket(
    name: str | None = None,
    /,
    *,
    aliases: ListOf[Address] | None = None,
    copies: Copies | None = None,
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
        copies: What a sanitized copy of these objects leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty.
        expire: Expire objects after this many whole days. Omit to keep objects until deleted.
        lock: Keep app credentials from deleting or replacing stored objects. Each stays held until `expire`, for 36,500 days at most, even after `lock` is turned off. Defaults to `False`.
        origins: Web origins, such as `https://shop.example.com`, whose pages can read and write objects with a signed URL. Omit to answer no page.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        public: Allow object reads without credentials to everybody who reaches the store. On a machine that is its private addresses alone. Defaults to `False`.
    """
    return _values.build(
        Bucket,
        {
            "name": name,
            "aliases": aliases,
            "copies": copies,
            "expire": expire,
            "lock": lock,
            "origins": origins,
            "protect": protect,
            "public": public,
        },
        tag="bucket",
        reference=None if name is None else f"bucket:{name}",
    )


class Cache(_values.ServiceRequest["connections.Cache"]):
    """Cache with isolated keys and pub/sub channels. The server can evict cached keys."""

    __slots__ = ()
    _segment = "cache"

    @property
    def authority(self) -> Field[Literal["text"]]:
        return Field(self, "authority")

    @property
    def host(self) -> Field[Literal["text"]]:
        return Field(self, "host")

    @property
    def password(self) -> Field[Literal["secret"]]:
        return Field(self, "password")

    @property
    def port(self) -> Field[Literal["port"]]:
        return Field(self, "port")

    @property
    def prefix(self) -> Field[Literal["text"]]:
        return Field(self, "prefix")

    @property
    def tls(self) -> Field[Literal["flag"]]:
        return Field(self, "tls")

    @property
    def url(self) -> Field[Literal["secret"]]:
        return Field(self, "url")

    @property
    def user(self) -> Field[Literal["text"]]:
        return Field(self, "user")


def cache(*, aliases: ListOf[Address] | None = None, protect: bool | None = None) -> Cache:
    """Cache with isolated keys and pub/sub channels. The server can evict cached keys.

    Args:
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return _values.build(Cache, {"aliases": aliases, "protect": protect}, tag="cache")


class Kv(_values.ServiceRequest["connections.KeyValue"]):
    """Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired."""

    __slots__ = ()
    _segment = "kv"

    @property
    def authority(self) -> Field[Literal["text"]]:
        return Field(self, "authority")

    @property
    def host(self) -> Field[Literal["text"]]:
        return Field(self, "host")

    @property
    def password(self) -> Field[Literal["secret"]]:
        return Field(self, "password")

    @property
    def port(self) -> Field[Literal["port"]]:
        return Field(self, "port")

    @property
    def prefix(self) -> Field[Literal["text"]]:
        return Field(self, "prefix")

    @property
    def tls(self) -> Field[Literal["flag"]]:
        return Field(self, "tls")

    @property
    def url(self) -> Field[Literal["secret"]]:
        return Field(self, "url")

    @property
    def user(self) -> Field[Literal["text"]]:
        return Field(self, "user")


def kv(*, aliases: ListOf[Address] | None = None, copies: Copies | None = None, protect: bool | None = None) -> Kv:
    """Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired.

    Args:
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        copies: What a sanitized copy of these keys leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return _values.build(Kv, {"aliases": aliases, "copies": copies, "protect": protect}, tag="kv")


class Stream(_values.ServiceRequest["connections.Stream"]):
    """Append-only event stream that keeps its entries for a declared time."""

    __slots__ = ()
    _segment = "stream"

    @property
    def app(self) -> Field[Literal["text"]]:
        return Field(self, "app")

    @property
    def name(self) -> Field[Literal["text"]]:
        return Field(self, "name")

    @property
    def pool_url(self) -> Field[Literal["secret"]]:
        return Field(self, "poolUrl")

    @property
    def store(self) -> Field[Literal["text"]]:
        return Field(self, "store")

    @property
    def tls(self) -> Field[Literal["flag"]]:
        return Field(self, "tls")

    @property
    def url(self) -> Field[Literal["secret"]]:
        return Field(self, "url")


def stream(
    *,
    aliases: ListOf[Address] | None = None,
    database: str | Postgres | None = None,
    entries_per_partition: int | None = None,
    keep: Duration | None = None,
    message: Message | None = None,
    protect: bool | None = None,
    size: Size | None = None,
) -> Stream:
    """Append-only event stream that keeps its entries for a declared time.

    Args:
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        database: The app's PostgreSQL request it publishes from. Omit to use the app's only PostgreSQL request.
        entries_per_partition: Entries stored together in one partition. `keep` and `size` remove whole partitions. Defaults to 200,000.
        keep: Time to keep an entry, read or not. Defaults to 7 days.
        message: Type of each record's payload, which the generated connection of each app carries. Without one, a payload is any JSON value.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        size: Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit.
    """
    return _values.build(
        Stream,
        {
            "aliases": aliases,
            "database": database,
            "entriesPerPartition": entries_per_partition,
            "keep": keep,
            "message": message,
            "protect": protect,
            "size": size,
        },
        tag="stream",
    )


class Queue[Named: bool = bool](_values.ServiceRequest["connections.Queue"], _values.Marker[Named]):
    """Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs."""

    __slots__ = ()
    _segment = "queue"

    @property
    def name(self) -> Field[Literal["text"]]:
        return Field(self, "name")

    @property
    def pool_url(self) -> Field[Literal["secret"]]:
        return Field(self, "poolUrl")

    @property
    def store(self) -> Field[Literal["text"]]:
        return Field(self, "store")

    @property
    def tls(self) -> Field[Literal["flag"]]:
        return Field(self, "tls")

    @property
    def url(self) -> Field[Literal["secret"]]:
        return Field(self, "url")


@overload
def queue(
    name: str,
    /,
    *,
    aliases: ListOf[Address] | None = None,
    database: str | Postgres | None = None,
    keep: Duration | None = None,
    message: Message | None = None,
    protect: bool | None = None,
) -> Queue[Literal[True]]: ...
@overload
def queue(
    *,
    aliases: ListOf[Address] | None = None,
    database: str | Postgres | None = None,
    keep: Duration | None = None,
    message: Message | None = None,
    protect: bool | None = None,
) -> Queue[Literal[False]]: ...
def queue(
    name: str | None = None,
    /,
    *,
    aliases: ListOf[Address] | None = None,
    database: str | Postgres | None = None,
    keep: Duration | None = None,
    message: Message | None = None,
    protect: bool | None = None,
) -> Queue:
    """Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs.

    Args:
        name: Name shared by sending and receiving apps.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        database: The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one.
        keep: Time to keep a job after it completes or fails. Defaults to 7 days. Dead letters also wait for alert delivery or manual release.
        message: Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return _values.build(
        Queue,
        {"name": name, "aliases": aliases, "database": database, "keep": keep, "message": message, "protect": protect},
        tag="queue",
        reference=None if name is None else f"queue:{name}",
    )


class Receive(_values.ServiceRequest["connections.Queue"]):
    """Receive and process jobs from a named queue. Exactly one app can receive from each named queue."""

    __slots__ = ()
    _segment = "queue"

    @property
    def name(self) -> Field[Literal["text"]]:
        return Field(self, "name")

    @property
    def pool_url(self) -> Field[Literal["secret"]]:
        return Field(self, "poolUrl")

    @property
    def store(self) -> Field[Literal["text"]]:
        return Field(self, "store")

    @property
    def tls(self) -> Field[Literal["flag"]]:
        return Field(self, "tls")

    @property
    def url(self) -> Field[Literal["secret"]]:
        return Field(self, "url")


def receive(queue: Queue[Literal[True]], /, *, database: str | Postgres | None = None) -> Receive:
    """Receive and process jobs from a named queue. Exactly one app can receive from each named queue.

    Args:
        queue: Named queue this app receives from.
        database: The app's PostgreSQL request for processing jobs. State it when the app has more than one.
    """
    return _values.build(Receive, {"queue": _values.copied(queue, ("database",)), "database": database}, tag="receive")


class Identity(_values.Declaration):
    """Request sign-in for an app. Identity provider deployment is unavailable."""

    __slots__ = ()
    _segment = "identity"

    @property
    def audience(self) -> Field[Literal["text"]]:
        return Field(self, "audience")

    @property
    def callback(self) -> Field[Literal["text"]]:
        return Field(self, "callback")

    @property
    def client_id(self) -> Field[Literal["text"]]:
        return Field(self, "clientId")

    @property
    def client_secret(self) -> Field[Literal["secret"]]:
        return Field(self, "clientSecret")

    @property
    def discovery_url(self) -> Field[Literal["text"]]:
        return Field(self, "discoveryUrl")

    @property
    def issuer(self) -> Field[Literal["text"]]:
        return Field(self, "issuer")

    @property
    def jwks_url(self) -> Field[Literal["text"]]:
        return Field(self, "jwksUrl")

    @property
    def scopes(self) -> Field[Literal["text"]]:
        return Field(self, "scopes")

    @property
    def tls(self) -> Field[Literal["flag"]]:
        return Field(self, "tls")


def identity(*, callback: str | None = None) -> Identity:
    """Request sign-in for an app. Identity provider deployment is unavailable.

    Args:
        callback: Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE.
    """
    return _values.build(Identity, {"callback": callback}, tag="identity")


class ReservedAddress(_values.Declaration):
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
    return _values.build(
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


class RetireMachine(_values.Declaration):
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
    return _values.build(
        RetireMachine,
        {"machine": machine, "capacity": capacity, "providerId": provider_id, "storage": storage},
    )


class Route(_values.Declaration):
    """Map a hostname and path to an app process, container, or identity endpoint."""

    __slots__ = ()


def route(
    target: Literal["identity"] | App | ProcessHandle | Container,
    /,
    *,
    aliases: ListOf[Address] | None = None,
    edge: cloudflare.Tunnel | None = None,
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
        edge: Edge network that publishes the route without opening a port of an entrance. Every public route of one hostname states the same edge.
        path: URL path prefix that matches the path and its descendants. Defaults to `/`.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        subdomain: Subdomain within the DNS zone. `*` answers for every name one level below the zone that no other route names, and `*.eu` for those below `eu`. Defaults to the zone apex for workloads and `auth` for identity.
        timeout: Time the reverse proxy waits for an upstream response. Omit for no limit.
        visibility: Who the route answers. `public` publishes its hostname in the DNS zone. `private` answers over HTTPS at port 8443 of the addresses the entrances have in the environment's networks, and a DNS zone at its provider leads the hostname there.
        zone: DNS zone override for this route. Defaults to the environment's zone.
    """
    return _values.build(
        Route,
        {
            "target": _values.sole(target),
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


class Scrape(_values.Declaration):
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
    return _values.build(
        Scrape,
        {"endpoint": endpoint, "service": service, "instance": instance, "maximum": maximum, "timeout": timeout},
    )


class EnvironmentSecrets(_values.Declaration):
    """Read from the engine's process environment. Supplier and state clients can also use the machine's cloud identity."""

    __slots__ = ()


def environment_secrets() -> EnvironmentSecrets:
    """Read from the engine's process environment. Supplier and state clients can also use the machine's cloud identity."""
    return _values.build(EnvironmentSecrets, {}, tag="environmentSecrets")


class SealedFile(_values.Declaration):
    """An age file relative to the project folder, holding a JSON object of string values."""

    __slots__ = ()


def sealed_file(file: str, identity: SealedFileIdentity, /) -> SealedFile:
    """An age file relative to the project folder, holding a JSON object of string values."""
    return _values.build(SealedFile, {"file": file, "identity": identity}, tag="sealedFile")


class OpenBao(_values.Declaration):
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
        token: Variable holding the OpenBao token. Omit to read `BAO_TOKEN`.
        version: Version number. Omit to read the current entry.
    """
    return _values.build(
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


class SharedFilesystem(_values.Declaration):
    """Filesystem that several machines mount over NFS. State it as `storage` of a volume."""

    __slots__ = ()


def shared_filesystem(
    name: str,
    source: FilesystemSource,
    /,
    *,
    aliases: ListOf[Address] | None = None,
    protect: bool | None = None,
) -> SharedFilesystem:
    """Filesystem that several machines mount over NFS. State it as `storage` of a volume.

    Args:
        name: Unique shared-filesystem name within its environment. The document writes it as `shared-filesystem:<name>`.
        source: Disk of this environment, directory of an NFS server outside it, or filesystem of a supplier.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return _values.build(
        SharedFilesystem,
        {"id": f"shared-filesystem:{name}", "source": source, "aliases": aliases, "protect": protect},
    )


class Files(_values.Declaration):
    """Static files served directly or produced by an app build."""

    __slots__ = ()


def files(folder: str, from_: Base | None = None, /) -> Files:
    """Static files served directly or produced by an app build.

    Args:
        folder: Directory to serve, relative to the repository root or the project built by `from_`.
        from_: Source project that builds the files to serve.
    """
    return _values.build(Files, {"folder": folder, "from": from_}, tag="files")


class Dockerfile(_values.Declaration):
    """Build an existing Dockerfile. A process without an `entry` runs the image command."""

    __slots__ = ()


def dockerfile(
    path: str,
    /,
    *,
    context: str | None = None,
    contexts: Mapping[str, BuildContext] | None = None,
    develop: DockerfileDevelopment | None = None,
    env: Mapping[str, PublicExpression] | None = None,
    secrets: Mapping[str, Entry] | None = None,
    target: str | None = None,
) -> Dockerfile:
    """Build an existing Dockerfile. A process without an `entry` runs the image command.

    Args:
        path: Path of the Dockerfile relative to the repository root.
        context: Build context relative to the repository root. Defaults to the Dockerfile's folder.
        contexts: Further inputs by the name that `FROM` and `COPY --from` read. A name the Dockerfile uses for an image or a stage takes its place.
        develop: What `up` builds and which source it keeps outside the image. By default each edit builds the image.
        env: Build arguments read by `ARG` instructions. They take what is known before anything starts, such as settings and public URLs. Everyone who can read the image can read them, so mount a private value in `secrets`.
        secrets: Private values by the ID that `RUN --mount=type=secret` reads. The image keeps none of them. A `secret` without a name reads the entry with the name of the ID.
        target: Dockerfile stage to export. Defaults to the final stage.
    """
    return _values.build(
        Dockerfile,
        {
            "path": path,
            "context": context,
            "contexts": contexts,
            "develop": develop,
            "env": env,
            "secrets": secrets,
            "target": target,
        },
        tag="dockerfile",
    )


class Image(_values.Declaration):
    """Existing container image pinned by digest."""

    __slots__ = ()


def image(reference: str, /) -> Image:
    """Existing container image pinned by digest.

    Args:
        reference: Container image reference pinned by digest.
    """
    return _values.build(Image, {"reference": reference}, tag="image")


class SshAgent(_values.Declaration):
    """Authenticate through a local SSH agent."""

    __slots__ = ()


def ssh_agent(*, key: str | None = None, socket: str | None = None) -> SshAgent:
    """Authenticate through a local SSH agent.

    Args:
        key: OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent.
        socket: SSH agent socket path. Defaults to `SSH_AUTH_SOCK`.
    """
    return _values.build(SshAgent, {"key": key, "socket": socket}, tag="sshAgent")


class SshCertificate(_values.Declaration):
    """OpenSSH user certificate for the private key stored under the machine name."""

    __slots__ = ()


def ssh_certificate(certificate: str, /) -> SshCertificate:
    """OpenSSH user certificate for the private key stored under the machine name.

    Args:
        certificate: Contents of the OpenSSH user certificate file, usually named `-cert.pub`.
    """
    return _values.build(SshCertificate, {"certificate": certificate}, tag="sshCertificate")


class StaticRoute(_values.Declaration):
    """Range of addresses that a subnet reaches through a machine of its network."""

    __slots__ = ()


def static_route(to: IpNet, via: Machine, /) -> StaticRoute:
    """Range of addresses that a subnet reaches through a machine of its network.

    Args:
        via: The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet.
    """
    return _values.build(StaticRoute, {"to": to, "via": via})


class S3Compatible(_values.Declaration):
    """Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`."""

    __slots__ = ()


def s3_compatible(bucket: str, /, *, endpoint: str, region: str, credential: str | None = None) -> S3Compatible:
    """Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`.

    Args:
        endpoint: URL of the S3 API without the bucket, such as `https://fra1.digitaloceanspaces.com`.
        region: Region that signs the requests, as the store documents it.
        credential: Credential variable prefix for the S3-compatible store.
    """
    return _values.build(
        S3Compatible,
        {"bucket": bucket, "endpoint": endpoint, "region": region, "credential": credential},
        tag="s3Compatible",
    )


class PostgresStore(_values.Declaration):
    """Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`."""

    __slots__ = ()


def postgres_store(url: DatabaseUrl, /, *, credential: str | None = None) -> PostgresStore:
    """Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`.

    Args:
        credential: Credential variable prefix for the login's password.
    """
    return _values.build(PostgresStore, {"url": url, "credential": credential}, tag="postgresStore")


class Subnet(_values.Declaration):
    """Address range of a network, with the machines and routes in it."""

    __slots__ = ()


def subnet(
    cidr: IpNet,
    /,
    *declarations: Nat | StaticRoute,
    adopt: str | None = None,
    aliases: ListOf[Address] | None = None,
    existing: str | None = None,
    ipv6: Ipv6Access | None = None,
    location: str | None = None,
    machines: ListOf[Machine | MachinePool] | None = None,
    mark: str | None = None,
    protect: bool | None = None,
) -> Subnet:
    """Address range of a network, with the machines and routes in it.

    Args:
        cidr: Range of the subnet inside a block of its network. New subnets take `/16` to `/28` at AWS and DigitalOcean, and up to `/29` at Azure and Google Cloud.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        ipv6: Give the subnet an IPv6 range beside its `cidr`, at AWS or Google Cloud. Google Cloud never takes it back.
        location: AWS Availability Zone or Google Cloud region of the subnet, required for a new one. Omit it at other providers.
        machines: Machines with an address in the subnet, and pools whose members get one. A provider's machine joins one subnet.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return _values.build(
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


class Telemetry(_values.Declaration):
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
    return _values.build(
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


class Volume(_values.Declaration):
    """Named storage that outlives the workloads mounting it."""

    __slots__ = ()


def volume(
    name: str,
    /,
    *,
    access: VolumeAccess | None = None,
    aliases: ListOf[Address] | None = None,
    mode: FileMode | None = None,
    owner: str | None = None,
    protect: bool | None = None,
    size: Size | None = None,
    storage: VolumeStorage | None = None,
) -> Volume:
    """Named storage that outlives the workloads mounting it.

    Args:
        name: Unique volume name within its environment. The document writes it as `volume:<name>`.
        access: Machines that can mount the volume at one time. Defaults to `single-machine`. On machines, the other choices need a shared filesystem as `storage`.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        mode: Permissions of the volume's root directory. They are set when the directory is created and when you change them. What programs change stays.
        owner: Owner of the volume's root directory in numbers, as `user` or `user:group`. It is set when the directory is created and when you change it. What programs change stays.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        size: Space for everything the volume holds: all versions it keeps, and a restore beside the present data. A cluster requests it for the volume's claim, and grows it when you raise it. Docker sets no limit on a machine. Leave it out beside `storage`.
        storage: Disk or shared filesystem that holds the volume. Omit to keep it where its programs run: in Docker on their machine, or in the default storage of their cluster.
    """
    return _values.build(
        Volume,
        {
            "id": f"volume:{name}",
            "access": access,
            "aliases": aliases,
            "mode": mode,
            "owner": owner,
            "protect": protect,
            "size": size,
            "storage": storage,
        },
    )


class Vpc(_values.Declaration):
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
        ipv6: Have AWS or Google Cloud pick an IPv6 range for the network, beside its `blocks`. Azure takes one you state in `blocks`.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        operators: SSH source CIDRs for this network, in place of the environment's operators. Required for public SSH on a new provider network when the environment has none.
        peers: Other networks in this environment to peer with. Declare each peering once.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
        provider: Provider, account and location of the network. Omit it for a private network that already connects the machines.
    """
    return _values.build(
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


class ExternalZone(_values.Declaration):
    """Domain managed outside the engine. DNS records are observed through DNS queries."""

    __slots__ = ()


def external_zone(domain: str, /) -> ExternalZone:
    """Domain managed outside the engine. DNS records are observed through DNS queries.

    Args:
        domain: Domain of the zone. The document writes it as `zone:<domain>`.
    """
    return _values.build(ExternalZone, {"id": f"zone:{domain}"}, tag="externalZone")
