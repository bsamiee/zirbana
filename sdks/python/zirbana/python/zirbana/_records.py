"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

lazy import zirbana
lazy from zirbana._lists import ListOf
lazy from collections.abc import Mapping
lazy from string.templatelib import Template
lazy from typing import Any, Literal, NotRequired, overload, TypedDict

__all__ = [
    "ArchiveDeletion",
    "AutomaticRecovery",
    "BackupSchedule",
    "Bake",
    "BaseBackups",
    "BindingAdopt",
    "BindingEndpoint",
    "BindingExisting",
    "BindingGranted",
    "BootDisk",
    "BuildContextApp",
    "BuildContextFolder",
    "BuildContextImage",
    "BuildImages",
    "BuilderBuildkit",
    "BuilderMachine",
    "Buildkit",
    "BuildkitTls",
    "Builds",
    "BurnRate",
    "CertificateAuthority",
    "ContinuousArchiving",
    "Copies",
    "DiskPlacementResourceGroup",
    "DiskPlacementStoragePool",
    "DiskSlotDevice",
    "DiskSlotLun",
    "Docker",
    "DockerfileDevelopment",
    "ExtensionVersion",
    "ExternalAccount",
    "ExternalEndpoint",
    "ExternalEndpointFields",
    "FailoverMaxLag",
    "Heartbeat",
    "HostFile",
    "HostIdentityHostAuthority",
    "HostIdentityHostKey",
    "Lifecycle",
    "Limits",
    "LiveExec",
    "LiveGrpc",
    "LiveHttp",
    "LiveTcp",
    "LivenessNotify",
    "Logs",
    "MachineConnection",
    "Maintenance",
    "PartitioningCount",
    "PartitioningTime",
    "PostgresCopies",
    "PostgresLimits",
    "Process",
    "ProcessRunSchedule",
    "ProcessRunSeed",
    "ProgramFile",
    "Rate",
    "ReadyExec",
    "ReadyGrpc",
    "ReadyHttp",
    "ReadyTcp",
    "RegistryConnectionAuthority",
    "Rehearsals",
    "ReleaseLimits",
    "ReloadCommand",
    "ReloadSignal",
    "RenamedConverted",
    "RequestProcess",
    "Rollout",
    "ScalingTargetCpu",
    "ScalingTargetMemory",
    "ScalingTargetQueueAge",
    "ScalingTargetRequests",
    "Schedule",
    "SealedFileIdentityFile",
    "SecretSources",
    "SignalLimit",
    "SignalRetention",
    "SshAlgorithms",
    "Standbys",
    "Stop",
    "Structure",
    "StructureAllow",
    "Supervision",
    "SystemPackages",
    "Upkeep",
    "VolumeAccessVersions",
    "VolumeVersions",
]


class ArchiveDeletion(TypedDict, closed=True):
    credential: str
    """Credential variable prefix for deletion. The writer uses a different credential."""
    on: NotRequired[zirbana.Machine]
    """Machine that runs retention, for `continuous` too. It must not write archives. Omit to run retention through the operator."""


class AutomaticRecovery(TypedDict, closed=True):
    """How controllers recover a lost machine."""

    after: NotRequired[zirbana.Duration]
    """Time without contact to most controllers after which the machine counts as lost. Its supplier can confirm it earlier. Defaults to 2 minutes."""
    replace: NotRequired[bool]
    """Order a new server when the lost one is gone or does not start again. Servers with a paid term are never ordered this way. Defaults to true."""


class BackupSchedule(TypedDict, closed=True):
    """An explicit schedule and retention policy for recovery copies in the selected bucket."""

    every: zirbana.Interval
    """Time between scheduled backup attempts for one database or key-value store."""
    keep: zirbana.Duration
    """Time to keep each copy the schedule made, such as `30d`. The newest one stays, and copies made on request stay until you remove them."""
    within: NotRequired[zirbana.Duration]
    """Longest time one run may take before it is ended, so that it holds no later one back. Defaults to `every`, which it cannot exceed."""


class Bake(TypedDict, closed=True):
    """How long each step is watched, and what it is judged by."""

    time: zirbana.Duration
    """Time both versions serve at least before the next step, such as `10m`."""
    limits: NotRequired[zirbana.ReleaseLimits]
    """How much worse the new version may run. Above a limit the former one returns. Without limits the time alone passes."""
    within: NotRequired[zirbana.Duration]
    """Time from the beginning of a step within which its limits have to be decided, such as `2h`. The step goes on as soon as they are, and waits for a person after it. Defaults to `time`. Few requests reach the new version in a small step, so it needs the longest."""


class BaseBackups(TypedDict, closed=True):
    """How often whole PostgreSQL servers are copied. Most copies hold only what changed since the one before."""

    every: NotRequired[zirbana.Interval]
    """Time between two base backups. Defaults to a day. A recovery replays the log since one of them, so a shorter time makes it faster."""
    full: NotRequired[zirbana.Duration]
    """Time between two full ones, and no less than `every`. Defaults to 7 days. A longer time uploads less, but a recovery reads more base backups, and the store holds expired ones for longer."""


class BindingAdopt(TypedDict, closed=True):
    """Database or bucket on that server to take over. The engine then manages it as one it created."""

    adopt: str


class BindingEndpoint(TypedDict, closed=True):
    """Endpoint of an object nobody manages here."""

    endpoint: zirbana.ExternalEndpoint


class BindingExisting(TypedDict, closed=True):
    """Database or bucket on that server to use. The engine gives the app a login and never changes or removes the object."""

    existing: str


class BindingGranted(TypedDict, closed=True):
    """Object another environment grants to this one, at the revision you reviewed: `<backend>/<environment>/<address>@<revision>`."""

    granted: zirbana.RecordedAddress


class BootDisk(TypedDict, closed=True):
    """Capacity and optional provider disk type for the boot disk of a new machine."""

    size: zirbana.Size
    kind: NotRequired[zirbana.DiskKind]
    """Provider disk type. Incus uses the type of its storage pool. Azure boot disks take no provisioned IOPS or throughput."""


class BuildContextApp(TypedDict, closed=True):
    """Image that another app of this backend builds or names, for the same platform."""

    app: zirbana.App


class BuildContextFolder(TypedDict, closed=True):
    """Folder relative to the repository root."""

    folder: str


class BuildContextImage(TypedDict, closed=True):
    """Existing container image pinned by digest."""

    image: str


class BuildImages(TypedDict, closed=True):
    builder: str
    runtime: str


class BuilderBuildkit(TypedDict, closed=True):
    """BuildKit server that the computer that deploys can reach."""

    buildkit: zirbana.Buildkit


class BuilderMachine(TypedDict, closed=True):
    """Docker of a machine in this environment, or of a server from one of its machine pools. A deployment that builds orders a member of the pool and gives it back afterwards. Neither runs a workload unless `place` names it."""

    machine: zirbana.Machine | zirbana.MachinePool


class Buildkit(TypedDict, closed=True):
    """Address and TLS settings of a BuildKit server."""

    endpoint: str
    """Address of the server, such as `tcp://builder.internal:1234` or `unix:///run/buildkit/buildkitd.sock`."""
    tls: NotRequired[zirbana.BuildkitTls]
    """TLS settings. Omit for a server that takes unencrypted connections."""


class BuildkitTls(TypedDict, closed=True):
    """Certificates of a connection to a BuildKit server."""

    authority: NotRequired[str]
    """Authority that signed the certificate of the server, stated by the content of its PEM file. Omit to trust the authorities of the system."""
    credential: NotRequired[str]
    """Prefix of the supplier secrets `<prefix>_CERTIFICATE` and `<prefix>_KEY`, with which the engine proves its identity. Omit when the server asks for none."""


class Builds(TypedDict, closed=True):
    """Where images are built and which finished steps builders share. An environment takes what it leaves out from the backend."""

    builders: NotRequired[ListOf[zirbana.Builder]]
    """Builders in order of preference. Each platform of an image goes to the first one that runs it without emulation. Without builders, images are built on the machines that run the app, which an empty list asks for too."""
    cache: NotRequired[zirbana.ImageRepository]
    """Repository in which builders keep finished steps for each other, such as `ghcr.io/acme/shop-cache`. It holds source files too. An empty builder then runs only the steps that changed. Omit to keep steps on the builder that ran them."""


class BurnRate(TypedDict, closed=True):
    name: str
    budget: float
    """Fraction of the objective's error budget that can be used in both windows."""
    short: zirbana.Duration
    long: zirbana.Duration
    severity: NotRequired[zirbana.Severity]


class CertificateAuthority(TypedDict, closed=True):
    """Certificate authority that issues over ACME, in place of Let's Encrypt."""

    directory: str
    """ACME directory URL over HTTPS."""
    externalAccount: NotRequired[zirbana.ExternalAccount]
    """Account your team has at the authority. Google Trust Services and ZeroSSL issue to such accounts alone. Omit for an authority that asks for none."""


class ContinuousArchiving(TypedDict, closed=True):
    """Base backups of whole PostgreSQL servers with the write-ahead log (WAL) of every change since, both written by pgBackRest. `lock` does not cover them, but a default retention of the bucket does. The alert `recovery-point-late` fires while changes older than `recoveryPointObjective` are in no archive."""

    keep: zirbana.Days
    """How far back you can return, in whole days such as `14d`. The store also holds the full base backup this time starts from, which is older."""
    baseBackups: NotRequired[zirbana.BaseBackups]
    """Copies of whole servers from which a recovery starts, to replay the log from there."""
    recoveryPointObjective: NotRequired[zirbana.Duration]
    """Recovery point objective (RPO): the longest time whose changes may be lost with a server. Defaults to 5 minutes. A server with new changes uploads its log at least this often, so a shorter time stores more files."""


class Copies(TypedDict, closed=True):
    """What a sanitized copy of an environment's data, from which a checkout or preview starts, leaves out."""

    omit: NotRequired[ListOf[str]]
    """Keys or object names that stay behind, such as `session:*`, as the app writes them."""


class DiskPlacementResourceGroup(TypedDict, closed=True):
    resourceGroup: str


class DiskPlacementStoragePool(TypedDict, closed=True):
    storagePool: str


class DiskSlotDevice(TypedDict, closed=True):
    device: str


class DiskSlotLun(TypedDict, closed=True):
    lun: int


class Docker(TypedDict, closed=True):
    """Configuration for Docker on the development computer."""

    cpus: NotRequired[int]
    """Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default."""
    memory: NotRequired[zirbana.Size]
    """Memory for the Linux guest on macOS. Omit to use Lima's default."""
    start: NotRequired[zirbana.DockerStart]
    """Automatic Docker startup policy. Omit to start Docker on first use."""


class DockerfileDevelopment(TypedDict, closed=True):
    """Dockerfile stage for development and the source `up` copies into its containers."""

    sync: Mapping[str, str]
    """Absolute path in the container by folder or file of the build context, relative to the repository root. The image is built without them, so an edit there leaves it alone. Manifests and lockfiles stay in the build, and an edit of one builds it again, as every other edit in the context does."""
    target: NotRequired[str]
    """Stage with the dependencies and tools of development. Defaults to `target` of the Dockerfile."""


class ExtensionVersion(TypedDict, closed=True):
    name: str
    version: str


class ExternalAccount(TypedDict, closed=True):
    """Account at the authority to which it binds the ACME account (external account binding)."""

    id: str
    """Key ID that the authority issued."""
    key: str
    """Name of the supplier secret that holds the MAC key issued with the ID, in base64url as the authority shows it."""


class ExternalEndpoint(TypedDict, closed=True):
    """Endpoint of a database, cache, key-value store, bucket or program that runs elsewhere."""

    fields: zirbana.ExternalEndpointFields
    """Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`. State `authority` as one or more certificates in PEM. Each program that connects gets them in a file."""
    owner: zirbana.DataOwner
    """Who owns the data there."""
    account: NotRequired[str]
    """Supplier account the endpoint is expected in. `up` refuses a database server it finds in another one."""
    schema: NotRequired[zirbana.SchemaAuthority]
    """What the engine may change in the database. The default `read` changes nothing there. `reconcile` brings the declared structure, extensions and settings to it with the login of this endpoint."""


class ExternalEndpointFields(TypedDict, closed=True):
    """Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`. State `authority` as one or more certificates in PEM. Each program that connects gets them in a file."""

    accessKeyId: NotRequired[zirbana.Expression]
    app: NotRequired[zirbana.Expression]
    audience: NotRequired[zirbana.Expression]
    authority: NotRequired[zirbana.Expression]
    bucket: NotRequired[zirbana.Expression]
    callback: NotRequired[zirbana.Expression]
    clientId: NotRequired[zirbana.Expression]
    clientSecret: NotRequired[zirbana.Expression]
    database: NotRequired[zirbana.Expression]
    discoveryUrl: NotRequired[zirbana.Expression]
    endpoint: NotRequired[zirbana.Expression]
    forcePathStyle: NotRequired[zirbana.Expression]
    host: NotRequired[zirbana.Expression]
    issuer: NotRequired[zirbana.Expression]
    jwksUrl: NotRequired[zirbana.Expression]
    name: NotRequired[zirbana.Expression]
    password: NotRequired[zirbana.Expression]
    poolUrl: NotRequired[zirbana.Expression]
    port: NotRequired[zirbana.Expression]
    prefix: NotRequired[zirbana.Expression]
    publicUrl: NotRequired[zirbana.Expression]
    readUrl: NotRequired[zirbana.Expression]
    region: NotRequired[zirbana.Expression]
    requestChecksumCalculation: NotRequired[zirbana.Expression]
    scopes: NotRequired[zirbana.Expression]
    secretAccessKey: NotRequired[zirbana.Expression]
    store: NotRequired[zirbana.Expression]
    tls: NotRequired[zirbana.Expression]
    url: NotRequired[zirbana.Expression]
    user: NotRequired[zirbana.Expression]
    value: NotRequired[zirbana.Expression]


class FailoverMaxLag(TypedDict, closed=True):
    """Let the controller promote the standby that has the most, unless it lacks more of the write-ahead log (WAL) than this, such as `16 MB`. The commits it lacks are lost. What the writer wrote after its last known position is lost too, and this size does not count it."""

    maxLag: zirbana.Size


class Heartbeat(TypedDict, closed=True):
    endpoint: str
    """External endpoint that accepts an HTTP POST and reports missed pings."""
    every: zirbana.Duration
    """Minimum time between successful pings."""


class HostFile(TypedDict, closed=True):
    """Contents and mode of a host file. Keep secrets in secret sources."""

    content: str
    mode: NotRequired[zirbana.FileMode]
    """Permissions. Defaults to `0644`."""


class HostIdentityHostAuthority(TypedDict, closed=True):
    """OpenSSH public key of the authority trusted to sign host certificates."""

    hostAuthority: str


class HostIdentityHostKey(TypedDict, closed=True):
    """Expected OpenSSH host public key."""

    hostKey: str


class Lifecycle(TypedDict, closed=True):
    """Readiness, liveness and shutdown settings for an application process or container."""

    drain: NotRequired[zirbana.Duration]
    """Time that open connections, such as WebSockets, may go on after a copy gets no new requests and before it is told to stop. It ends early once none is left. Defaults to the grace period of `stop`."""
    live: NotRequired[zirbana.Live]
    """Liveness probe. Its machine restarts the program after failures in a row, once its start is over. A probe that never passed restarts nothing. Ask the program alone. A probe that asks a database restarts the copies when the database is down, and belongs in `ready`. Local runs do not probe."""
    ready: NotRequired[zirbana.Ready]
    """Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs."""
    reload: NotRequired[zirbana.Reload]
    """How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`."""
    stop: NotRequired[zirbana.Stop]
    """Shutdown signal and grace period."""


class Limits(TypedDict, closed=True):
    """Resource limits for a native service."""

    cpus: NotRequired[int]
    """Maximum CPU allocation."""
    files: NotRequired[int]
    """Maximum open file descriptors."""
    memory: NotRequired[zirbana.Size]
    """Maximum memory usage."""


class LiveExec(TypedDict, closed=True):
    """Passes once a command exits with success."""

    exec: ListOf[str]
    every: NotRequired[zirbana.Duration]
    """Time between two probes. Defaults to `10s`."""
    failures: NotRequired[int]
    """Failures in a row before the restart. Defaults to 3."""
    within: NotRequired[zirbana.Duration]
    """Time one probe has to pass. Defaults to `2s`."""


class LiveGrpc(TypedDict, closed=True):
    """Passes once the gRPC health service of the server answers `SERVING`."""

    grpc: zirbana.GrpcProbe
    every: NotRequired[zirbana.Duration]
    """Time between two probes. Defaults to `10s`."""
    failures: NotRequired[int]
    """Failures in a row before the restart. Defaults to 3."""
    within: NotRequired[zirbana.Duration]
    """Time one probe has to pass. Defaults to `2s`."""


class LiveHttp(TypedDict, closed=True):
    """Passes once an HTTP request answers."""

    http: zirbana.HttpProbe
    every: NotRequired[zirbana.Duration]
    """Time between two probes. Defaults to `10s`."""
    failures: NotRequired[int]
    """Failures in a row before the restart. Defaults to 3."""
    within: NotRequired[zirbana.Duration]
    """Time one probe has to pass. Defaults to `2s`."""


class LiveTcp(TypedDict, closed=True):
    """Passes once a port accepts a connection."""

    tcp: int
    every: NotRequired[zirbana.Duration]
    """Time between two probes. Defaults to `10s`."""
    failures: NotRequired[int]
    """Failures in a row before the restart. Defaults to 3."""
    within: NotRequired[zirbana.Duration]
    """Time one probe has to pass. Defaults to `2s`."""


class LivenessNotify(TypedDict, closed=True):
    """Longest time between two `WATCHDOG=1` messages of the daemon to systemd, which restarts it after a longer silence."""

    notify: zirbana.Duration


class Logs(TypedDict, closed=True):
    """Log file limits for a Docker container or a launchd job."""

    maxFiles: NotRequired[int]
    """Maximum number of files including the active log. By default only the active log remains."""
    maxSize: NotRequired[zirbana.Size]
    """Log size before rotation. Defaults to 50 MB."""


class MachineConnection(TypedDict, closed=True):
    """SSH authentication, host verification, and connection settings."""

    algorithms: NotRequired[zirbana.SshAlgorithms]
    """SSH algorithm preferences, ordered from most preferred to least preferred."""
    host: NotRequired[zirbana.HostIdentity]
    """Expected SSH host key or certificate authority. Omit to record the host key on the first apply and require it on later connections."""
    identity: NotRequired[zirbana.SshIdentity]
    """SSH login identity. Defaults to the private key stored under the machine name."""
    jump: NotRequired[zirbana.Machine]
    """Machine in this environment to use as an SSH jump host."""
    keepalive: NotRequired[zirbana.Duration]
    """Interval of inactivity before sending an SSH keepalive. Defaults to 15 seconds."""
    port: NotRequired[int]
    """SSH port on a provider's server. Defaults to 22. New servers listen on it from their first boot, on Hostinger only by a post-install script."""
    private: NotRequired[bool]
    """Use a private address reachable from the engine. Defaults to the kind a new server launches with. On a server that exists, a public address comes before a private one."""
    sessions: NotRequired[int]
    """Maximum concurrent commands on the connection. Defaults to 10, the limit of an OpenSSH server that states none."""
    timeout: NotRequired[zirbana.Duration]
    """Timeout for connecting and authenticating. Defaults to 30 seconds."""
    unanswered: NotRequired[int]
    """Consecutive unanswered keepalives before disconnecting. Defaults to 3."""
    user: NotRequired[str]
    """Login on a provider's server. Defaults to `root`. AWS needs it stated. Azure, DigitalOcean and Google need one other than `root`, which Hostinger creates only by a post-install script."""


class Maintenance(TypedDict, closed=True):
    """Repeating window in which one enrolled machine at a time receives security updates, Docker updates and any reboot they require."""

    opens: str
    """Five-field cron expression in UTC, or with an IANA zone appended in brackets, such as `0 2 * * SUN [Europe/Vienna]`."""
    within: zirbana.Duration
    """How long the window stays open. Work already dispatched finishes before another host starts."""


class PartitioningCount(TypedDict, closed=True):
    """Partitions by a growing number."""

    every: int
    """How many numbers one partition covers."""
    ahead: NotRequired[int]
    """How many numbers partitions cover in advance. Defaults to four partitions."""
    keep: NotRequired[int]
    """How far behind the newest rows a partition is dropped with its rows. Omit to keep all of them."""


class PartitioningTime(TypedDict, closed=True):
    """Partitions by a time, with their bounds in UTC."""

    every: zirbana.CalendarSpan
    """Time that one partition covers, such as `1 day` or `1 month`."""
    ahead: NotRequired[zirbana.CalendarSpan]
    """Time for which partitions exist in advance. Defaults to four partitions, and to two days at least."""
    keep: NotRequired[zirbana.CalendarSpan]
    """Age at which a partition is dropped with its rows. Omit to keep all of them."""


class PostgresCopies(TypedDict, closed=True):
    """What a sanitized copy of a database, from which a checkout or preview starts, leaves out and changes."""

    omit: NotRequired[ListOf[str]]
    """Tables whose rows stay behind, such as `audit.*`. The copy has them empty."""
    sanitize: NotRequired[str]
    """Folder of SQL files relative to the application source. They run in name order in an isolated server before `omit` empties its tables, as an administrator from whom row-level security hides nothing."""


class PostgresLimits(TypedDict, closed=True):
    """Limits for the connections and the disk space of one PostgreSQL database."""

    reservedConnections: NotRequired[int]
    """Extra direct connections reserved beyond one per app replica. Defaults to one."""
    tempFiles: NotRequired[zirbana.Fraction]
    """Part of the free disk for temporary files of queries, divided among the sessions. By default, all databases share half of it."""
    unusedSpace: NotRequired[zirbana.Fraction]
    """Part of a table that may be unused space before maintenance rewrites it, beside its readers and writers. Defaults to 0.5."""


class Process(TypedDict, closed=True):
    """Application process or one-time task. Continuous processes restart after exit."""

    after: NotRequired[ListOf[zirbana.App | zirbana.ProcessHandle | zirbana.Container | zirbana.Daemon]]
    """Processes, containers and daemons that must be ready before this one starts. An app stands for its only process."""
    api: NotRequired[zirbana.Api]
    """What the process answers on its port. Apps that name the process among their `resources` get a client with typed calls. By default they get its address alone."""
    cpus: NotRequired[zirbana.Cpus]
    """CPUs requested and limited per replica, such as `2` or `0.5`. Omit for no limit."""
    develop: NotRequired[ListOf[str]]
    """Development server to run in place of `entry` under `up`, such as `[\"pnpm\", \"dev\"]`. It gets edited files in place and reloads by itself. By default an edited version starts beside the running one and takes over once it is ready."""
    entry: NotRequired[ListOf[str]]
    """Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command."""
    env: NotRequired[Mapping[str, zirbana.Expression]]
    """Environment values for this process. These replace app environment values under the same variable names."""
    files: NotRequired[Mapping[str, zirbana.ProgramFile | zirbana.Expression]]
    """Files for this process, by absolute path in its container. These replace app files at the same path."""
    gpus: NotRequired[int]
    """Number of GPUs required per replica. Omit to request none."""
    inputs: NotRequired[ListOf[str]]
    """Files and folders whose changes run a release task again during development, relative to the repository root. By default every source file of the app counts."""
    keep: NotRequired[zirbana.Lifecycle]
    """Readiness, liveness and shutdown behavior."""
    memory: NotRequired[zirbana.Size]
    """Memory requested and limited per replica. Omit for no limit."""
    mounts: NotRequired[Mapping[str, zirbana.Volume]]
    """Named volumes by absolute path in the container."""
    port: NotRequired[int]
    """Listening port used by routes and readiness. Static file servers default to 8787. Tasks cannot listen on a port."""
    run: NotRequired[Literal["continuous", "release", "manual"] | zirbana.ProcessRunSeed | zirbana.ProcessRunSchedule]
    """Run continuously, once per release, as a seed for a new database, on a schedule, or on request."""
    timeout: NotRequired[zirbana.Duration]
    """Time one run of a task may take before it is stopped and counts as failed. Omit for no limit. Continuous processes take none."""


class ProcessRunSchedule(TypedDict, closed=True):
    schedule: zirbana.Schedule


class ProcessRunSeed(TypedDict, closed=True):
    seed: str | zirbana.Postgres


class ProgramFile(TypedDict, closed=True):
    """File a program reads, with its owner, its mode and what the program needs when it changes."""

    content: zirbana.Expression
    """Contents of the file. One private part makes all of it private."""
    change: NotRequired[zirbana.OnChange]
    """What the program needs when the contents change while it runs. Another path, owner or mode restarts it."""
    mode: NotRequired[zirbana.FileMode]
    """Permissions. Defaults to `0600` for private contents and `0644` for public ones."""
    owner: NotRequired[str]
    """Owner as `user` or `user:group`, each by name or number. Defaults to the user the program runs as."""


class Rate(TypedDict, closed=True):
    """What something costs over time."""

    amount: float
    """Amount in `currency`."""
    currency: str
    """Currency in which the supplier states its prices, such as `USD`."""
    per: zirbana.RatePeriod


class ReadyExec(TypedDict, closed=True):
    """Passes once a command exits with success."""

    exec: ListOf[str]
    within: NotRequired[zirbana.Duration]
    """Time to become ready after a start. Defaults to `1m`."""


class ReadyGrpc(TypedDict, closed=True):
    """Passes once the gRPC health service of the server answers `SERVING`."""

    grpc: zirbana.GrpcProbe
    within: NotRequired[zirbana.Duration]
    """Time to become ready after a start. Defaults to `1m`."""


class ReadyHttp(TypedDict, closed=True):
    """Passes once an HTTP request answers."""

    http: zirbana.HttpProbe
    within: NotRequired[zirbana.Duration]
    """Time to become ready after a start. Defaults to `1m`."""


class ReadyTcp(TypedDict, closed=True):
    """Passes once a port accepts a connection."""

    tcp: int
    within: NotRequired[zirbana.Duration]
    """Time to become ready after a start. Defaults to `1m`."""


class RegistryConnectionAuthority(TypedDict, closed=True):
    """HTTPS with a certificate of the authority in this PEM file, stated by its content."""

    authority: str


class Rehearsals(TypedDict, closed=True):
    every: zirbana.Interval
    """Time between rehearsal attempts for each archive subject."""
    freshFor: zirbana.Duration
    """Time since the last successful rehearsal before the alert fires."""
    on: NotRequired[zirbana.Machine]
    """Machine that runs disposable restorations. Defaults to the first shared store, or the first reachable machine in name order. Continuous archives are replayed on the disk of their own server."""
    within: NotRequired[zirbana.Duration]
    """Maximum time for one rehearsal. Defaults to the interval between attempts."""


class ReleaseLimits(TypedDict, closed=True):
    """How much worse than its predecessor a release may run."""

    confidence: NotRequired[zirbana.Probability]
    """Probability with which a release that keeps the limits is never called worse. Defaults to 0.95."""
    errors: NotRequired[zirbana.Share]
    """Share of failed requests above that of the predecessor, such as 0.01."""
    latency: NotRequired[zirbana.Share]
    """Rise of the latency percentile over that of the predecessor, such as 0.2 for a fifth. No limit below the width of the buckets that count latencies can be kept."""
    percentile: NotRequired[zirbana.Probability]
    """Percentile that `latency` limits. Defaults to 0.95."""
    restarts: NotRequired[int]
    """Restarts of copies that were ready before."""


class ReloadCommand(TypedDict, closed=True):
    """Command that reloads it and fails when it cannot."""

    command: ListOf[str]


class ReloadSignal(TypedDict, closed=True):
    """Signal for its main process. Nothing reports when the program has handled it, so a readiness check right after it can still see the old state."""

    signal: zirbana.Signal


class RenamedConverted(TypedDict, closed=True):
    to: str
    up: str
    down: str


class RequestProcess(TypedDict, closed=True):
    """Another app's process, reached through its address."""

    process: zirbana.ProcessReference


class Rollout(TypedDict, closed=True):
    """How a new version takes over from the one that runs."""

    bake: NotRequired[zirbana.Bake]
    """Watch every step, the last one included, before the release goes on."""
    steps: NotRequired[ListOf[zirbana.Weight]]
    """Growing parts of the copies, and of the visitors of a routed process, that the new version gets before it gets all, such as `[0.1, 0.5]`."""
    surge: NotRequired[zirbana.Share]
    """Copies that may run beyond the declared number meanwhile, as a share of it. By default every former copy stays until the last step has passed. At 0, one former copy stops before each new one starts."""


class ScalingTargetCpu(TypedDict, closed=True):
    """Part of its CPU limit that a copy uses, at most 0.9."""

    cpu: zirbana.Weight


class ScalingTargetMemory(TypedDict, closed=True):
    """Part of its memory limit that a copy uses, at most 0.9."""

    memory: zirbana.Weight


class ScalingTargetQueueAge(TypedDict, closed=True):
    """Age that the oldest job ready for the program may reach."""

    queueAge: zirbana.Duration


class ScalingTargetRequests(TypedDict, closed=True):
    """Requests per second that a copy gets."""

    requests: zirbana.RequestRate


class Schedule(TypedDict, closed=True):
    """A calendar command, with rules for runs missed during downtime and runs due while another is still active."""

    cron: str
    """Five-field cron expression with an optional time zone, such as `0 2 * * * [Europe/Vienna]`. The default zone is UTC."""
    missed: NotRequired[zirbana.MissedTimes]
    """Run the newest missed time, all missed times, or skip missed times."""
    overlap: NotRequired[zirbana.Overlap]
    """Skip a run when another is active, wait for the earlier one, or allow both to run."""


class SealedFileIdentityFile(TypedDict, closed=True):
    file: str
    """Identity file relative to the engine user's home directory."""


class SecretSources(TypedDict, closed=True):
    """Independent sources for application values and for the credentials of suppliers, state and exchange. Omitted environment fields inherit the backend's choice."""

    application: NotRequired[zirbana.SecretSource]
    """Program settings, build inputs, telemetry headers and alert destinations."""
    exchange: NotRequired[zirbana.SecretSource]
    """Credentials of the store in `exchange`. Omit to use those of `state`."""
    state: NotRequired[zirbana.SecretSource]
    """State store credentials and the `ZIRBANA_ROOT_KEY` identity."""
    suppliers: NotRequired[zirbana.SecretSource]
    """Machine keys, cloud and registry logins, archive and deletion credentials."""


class SignalLimit(TypedDict, closed=True):
    age: NotRequired[zirbana.Duration]
    """Maximum age from receipt."""
    backlog: NotRequired[zirbana.Size]
    """Maximum compressed bytes awaiting export per destination. Oldest deliveries drop first."""
    size: NotRequired[zirbana.Size]
    """Maximum total compressed payload bytes. Omit to limit by age alone."""


class SignalRetention(TypedDict, closed=True):
    logs: NotRequired[zirbana.SignalLimit]
    metrics: NotRequired[zirbana.SignalLimit]
    traces: NotRequired[zirbana.SignalLimit]


class SshAlgorithms(TypedDict, closed=True):
    """SSH algorithm preferences by category. Empty lists use the engine defaults."""

    cipher: NotRequired[ListOf[str]]
    compression: NotRequired[ListOf[str]]
    hostKey: NotRequired[ListOf[str]]
    keyExchange: NotRequired[ListOf[str]]
    mac: NotRequired[ListOf[str]]


class Standbys(TypedDict, closed=True):
    """PostgreSQL servers that repeat every change of the writer, the one server that apps write to. Each holds all of its data, on a machine of its own."""

    count: int
    """Number of standbys. The instance takes one machine more, for the writer."""
    failover: NotRequired[zirbana.Failover]
    """How a standby takes the place of a lost writer. Defaults to `lossless` with `synchronous`, and to `manual` without it."""
    synchronous: NotRequired[int]
    """Standbys that must have a commit on disk before the app hears that it succeeded, up to `count`. Defaults to 0, where no commit waits and the last ones can be lost with the writer. From 1 on, losing the writer loses no such commit, but writes wait while fewer standbys answer. State fewer than `count`, so that one can fail without stopping them."""


class Stop(TypedDict, closed=True):
    """Shutdown signal and time before forced termination."""

    signal: NotRequired[zirbana.Signal]
    """Initial shutdown signal. Defaults to `TERM` or the container image's stop signal."""
    within: NotRequired[zirbana.Duration]
    """Grace period before forced termination. Defaults to 10 seconds."""


class Structure(TypedDict, closed=True):
    """SQL schema directory and reconciliation options."""

    folder: str
    """SQL directory relative to the application source."""
    allow: NotRequired[zirbana.StructureAllow]
    """Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused."""
    lockTimeout: NotRequired[zirbana.Duration]
    """Longest time the app waits for a change of the schema. A change that finds no moment for its lock in that time tries again. Defaults to 3 seconds."""
    partitions: NotRequired[Mapping[str, zirbana.Partitioning]]
    """Tables partitioned by range whose partitions are created ahead of time and dropped by age. The SQL directory declares the table without partitions."""
    renames: NotRequired[zirbana.Renames]
    """New names by the former identity of an object as a plan prints it, such as `public.orders.note` or `public.total(integer)`. While a release that knows the former name can still run, both names work. Several former names can lead to one, for environments at different releases. Entries can stay after the rename."""


StructureAllow = TypedDict("StructureAllow", {
    "alter-column-type": NotRequired["ListOf[str]"],
    "drop-column": NotRequired["ListOf[str]"],
    "drop-schema": NotRequired["ListOf[str]"],
    "drop-sequence": NotRequired["ListOf[str]"],
    "drop-table": NotRequired["ListOf[str]"],
    "drop-type": NotRequired["ListOf[str]"],
    "expose-rows": NotRequired["ListOf[str]"],
    "restart-sequence": NotRequired["ListOf[str]"],
}, closed=True)
"""Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused."""


class Supervision(TypedDict, closed=True):
    """Startup, restart, readiness, liveness and shutdown settings for a daemon."""

    attempts: NotRequired[zirbana.Attempts]
    """Maximum number of start attempts. Unlimited by default."""
    live: NotRequired[zirbana.Liveness]
    """How its machine tells that the daemon hangs, and restarts it: a probe that has passed before, or the time after which systemd misses its notification. Ask the program alone, as a probe that asks a database restarts the daemon when the database is down. Local runs do not probe."""
    ready: NotRequired[zirbana.Readiness]
    """Readiness probe. A daemon is ready at startup by default."""
    reload: NotRequired[zirbana.ServiceReload]
    """How the daemon takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. `notify` needs `ready` to be `notify` as well."""
    restart: NotRequired[zirbana.Restart]
    """Restart policy after exit. Daemons restart after failure by default."""
    start: NotRequired[zirbana.Start]
    """Start automatically at login for user daemons and at boot for system daemons."""
    stop: NotRequired[zirbana.Stop]
    """Shutdown signal and grace period."""


class SystemPackages(TypedDict, closed=True):
    builder: NotRequired[ListOf[str]]
    runtime: NotRequired[ListOf[str]]


class Upkeep(TypedDict, closed=True):
    """Packages, files, kernel settings and inbound traffic the engine maintains on this Linux host."""

    files: NotRequired[Mapping[str, zirbana.HostFile]]
    """Plain text files, keyed by absolute host path. Removing a path leaves its file in place."""
    firewall: NotRequired[bool]
    """Use a host firewall with the same SSH operators and public routes as the provider. Requires nftables and systemd."""
    packages: NotRequired[ListOf[str]]
    """Native package names to keep installed. Removing a name leaves its package installed."""
    sysctls: NotRequired[Mapping[str, str]]
    """Kernel settings written to the running kernel and kept at boot. Removing a setting clears its boot declaration."""


class VolumeAccessVersions(TypedDict, closed=True):
    """Let programs on several machines read one published version. Programs change to another version one copy after the other."""

    versions: zirbana.VolumeVersions


class VolumeVersions(TypedDict, closed=True):
    """Published versions of a volume. Programs read them, and none writes to them."""

    keep: zirbana.Duration
    """Time to keep a version after its last use, such as `30d`."""
