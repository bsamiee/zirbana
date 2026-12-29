"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from collections.abc import Mapping
from typing import TypedDict
import zirbana

lazy from typing import Literal, NotRequired
lazy from zirbana._lists import ListOf

__all__ = [
    "ArchiveDeletion",
    "BackupSchedule",
    "BindingAdopt",
    "BindingEndpoint",
    "BindingExisting",
    "BindingGranted",
    "BootDisk",
    "BuildImages",
    "BurnRate",
    "Copies",
    "DiskPlacementResourceGroup",
    "DiskPlacementStoragePool",
    "DiskSlotDevice",
    "DiskSlotLun",
    "Docker",
    "DockerfileDevelopment",
    "ExtensionNameVersion",
    "ExternalEndpoint",
    "ExternalEndpointFields",
    "Heartbeat",
    "HostFile",
    "HostIdentityHostAuthority",
    "HostIdentityHostKey",
    "Lifecycle",
    "Limits",
    "Logs",
    "MachineConnection",
    "Maintenance",
    "Message",
    "PostgresCopies",
    "PostgresLimits",
    "Process",
    "ProcessRunSchedule",
    "ProcessRunSeed",
    "ProgramFile",
    "ReadyExec",
    "ReadyHttp",
    "ReadyTcp",
    "RegistryConnectionAuthority",
    "Rehearsals",
    "ReloadCommand",
    "ReloadSignal",
    "RequestProcess",
    "Schedule",
    "SealedFileIdentityFile",
    "SecretSources",
    "SignalLimit",
    "SignalRetention",
    "SshAlgorithms",
    "Stop",
    "Structure",
    "Subschema",
    "Supervision",
    "SystemPackages",
    "Upkeep",
]



class ArchiveDeletion(TypedDict):
    credential: str
    """Credential variable prefix for deletion. The writer uses a different credential."""
    on: NotRequired[zirbana.Machine]
    """Machine that runs retention. It must not write archives. Omit to run retention through the operator."""


class BackupSchedule(TypedDict):
    """An explicit schedule and retention policy for recovery copies in the selected bucket."""

    every: zirbana.Interval
    """Time between scheduled backup attempts for one database or key-value store."""
    keep: zirbana.Duration
    """Time to keep each copy the schedule made, such as `30d`. The newest one stays, and copies made on request stay until you remove them."""
    within: NotRequired[zirbana.Duration]
    """Longest time one run may take before it is ended, so that it holds no later one back. Defaults to `every`, which it cannot exceed."""


class BindingAdopt(TypedDict):
    """Database or bucket on that server to take over. The engine then manages it as one it created."""

    adopt: str


class BindingEndpoint(TypedDict):
    """Endpoint of an object nobody manages here."""

    endpoint: zirbana.ExternalEndpoint


class BindingExisting(TypedDict):
    """Database or bucket on that server to use. The engine gives the app a login and never changes or removes the object."""

    existing: str


class BindingGranted(TypedDict):
    """Object another environment grants to this one, at the revision you reviewed: `<backend>/<environment>/<address>@<revision>`."""

    granted: zirbana.RecordedAddress


class BootDisk(TypedDict):
    """Capacity and optional provider disk type for the boot disk of a new machine."""

    kind: NotRequired[zirbana.DiskKind]
    """Provider disk type. Incus uses the type of its storage pool. Azure boot disks take no provisioned IOPS or throughput."""
    size: zirbana.Size


class BuildImages(TypedDict):
    builder: str
    runtime: str


class BurnRate(TypedDict):
    budget: float
    """Fraction of the objective's error budget that can be used in both windows."""
    long: zirbana.Duration
    name: str
    severity: NotRequired[zirbana.Severity]
    short: zirbana.Duration


class Copies(TypedDict):
    """What a sanitized copy of an environment's data, from which a checkout or preview starts, leaves out."""

    omit: NotRequired[ListOf[str]]
    """Keys or object names that stay behind, such as `session:*`, as the app writes them."""


class DiskPlacementResourceGroup(TypedDict):
    resourceGroup: str


class DiskPlacementStoragePool(TypedDict):
    storagePool: str


class DiskSlotDevice(TypedDict):
    device: str


class DiskSlotLun(TypedDict):
    lun: int


class Docker(TypedDict):
    """Configuration for Docker on the development computer."""

    cpus: NotRequired[int]
    """Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default."""
    memory: NotRequired[zirbana.Size]
    """Memory for the Linux guest on macOS. Omit to use Lima's default."""
    start: NotRequired[zirbana.DockerStart]
    """Automatic Docker startup policy. Omit to start Docker on first use."""


class DockerfileDevelopment(TypedDict):
    """Dockerfile stage for development and the source `up` copies into its containers."""

    sync: Mapping[str, zirbana.MountPath]
    """Absolute path in the container by folder or file of the build context, relative to the repository root. The image is built without them, so an edit there leaves it alone. Manifests and lockfiles stay in the build, and an edit of one builds it again, as every other edit in the context does."""
    target: NotRequired[str]
    """Stage with the dependencies and tools of development. Defaults to `target` of the Dockerfile."""


class ExtensionNameVersion(TypedDict):
    name: str
    version: str


class ExternalEndpoint(TypedDict):
    """Endpoint of a database, cache, key-value store, bucket or program that runs elsewhere."""

    account: NotRequired[str]
    """Supplier account the endpoint is expected in. `up` refuses a database server it finds in another one."""
    fields: zirbana.ExternalEndpointFields
    """Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`."""
    owner: zirbana.DataOwner
    """Who owns the data there."""
    schema: NotRequired[zirbana.SchemaAuthority]
    """What the engine may change in the database. The default `read` changes nothing there, and `reconcile` is refused so far."""


class ExternalEndpointFields(TypedDict):
    """Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`."""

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


class Heartbeat(TypedDict):
    endpoint: str
    """External endpoint that accepts an HTTP POST and reports missed pings."""
    every: zirbana.Duration
    """Minimum time between successful pings."""


class HostFile(TypedDict):
    """Contents and mode of a host file. Keep secrets in secret sources."""

    content: str
    mode: NotRequired[zirbana.FileMode]
    """Permissions. Defaults to `0644`."""


class HostIdentityHostAuthority(TypedDict):
    """OpenSSH public key of the authority trusted to sign host certificates."""

    hostAuthority: str


class HostIdentityHostKey(TypedDict):
    """Expected OpenSSH host public key."""

    hostKey: str


class Lifecycle(TypedDict):
    """Readiness and shutdown settings for an application process or container."""

    ready: NotRequired[zirbana.Ready]
    """Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs."""
    reload: NotRequired[zirbana.Reload]
    """How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`."""
    stop: NotRequired[zirbana.Stop]
    """Shutdown signal and grace period."""


class Limits(TypedDict):
    """Resource limits for a native service."""

    cpus: NotRequired[int]
    """Maximum CPU allocation."""
    files: NotRequired[int]
    """Maximum open file descriptors."""
    memory: NotRequired[zirbana.Size]
    """Maximum memory usage."""


class Logs(TypedDict):
    """Log file limits for a Docker container or a launchd job."""

    maxFiles: NotRequired[int]
    """Maximum number of files including the active log. By default only the active log remains."""
    maxSize: NotRequired[zirbana.Size]
    """Log size before rotation. Defaults to 50 MB."""


class MachineConnection(TypedDict):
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


class Maintenance(TypedDict):
    """Repeating window in which one enrolled machine at a time receives security updates, Docker updates and any reboot they require."""

    opens: str
    """Five-field cron expression in UTC, or with an IANA zone appended in brackets, such as `0 2 * * SUN [Europe/Vienna]`."""
    within: zirbana.Duration
    """How long the window stays open. Work already dispatched finishes before another host starts."""


Message = TypedDict("Message", {
    "$defs": """NotRequired[Mapping[str, zirbana.Subschema]]""",
    "$ref": """NotRequired[str]""",
    "additionalProperties": """NotRequired[bool | zirbana.Subschema]""",
    "anyOf": """NotRequired[ListOf[zirbana.Subschema]]""",
    "const": """NotRequired[zirbana.SettingValue]""",
    "description": """NotRequired[str]""",
    "enum": """NotRequired[ListOf[zirbana.SettingValue]]""",
    "items": """NotRequired[zirbana.Subschema]""",
    "oneOf": """NotRequired[ListOf[zirbana.Subschema]]""",
    "properties": """NotRequired[Mapping[str, zirbana.Subschema]]""",
    "required": """NotRequired[ListOf[str]]""",
    "type": """NotRequired[zirbana.JsonType]""",
})
"""JSON Schema of a message. State one type: `type` with its `properties` or `items`, `enum`, `const`, `anyOf`, `oneOf`, or a `$ref` to one of its `$defs`."""


class PostgresCopies(TypedDict):
    """What a sanitized copy of a database, from which a checkout or preview starts, leaves out and changes."""

    omit: NotRequired[ListOf[str]]
    """Tables whose rows stay behind, such as `audit.*`. The copy has them empty."""
    sanitize: NotRequired[str]
    """Folder of SQL files relative to the application source. They run in name order in an isolated server before `omit` empties its tables, as an administrator from whom row-level security hides nothing."""


class PostgresLimits(TypedDict):
    """Connection and temporary disk space limits for one PostgreSQL database."""

    reservedConnections: NotRequired[int]
    """Extra direct connections reserved beyond one per app replica. Defaults to one."""
    tempFilePercent: NotRequired[int]
    """Percentage of free disk space available for temporary query files, divided among sessions. By default, all databases share half of the free space."""


class Process(TypedDict):
    """Application process or one-time task. Continuous processes restart after exit."""

    after: NotRequired[ListOf[zirbana.App | zirbana.ProcessHandle | zirbana.Container | zirbana.Daemon]]
    """Processes, containers and daemons that must be ready before this one starts. An app stands for its only process."""
    cpus: NotRequired[zirbana.Cpus]
    """CPUs requested and limited per replica, such as `2` or `0.5`. Omit for no limit."""
    develop: NotRequired[ListOf[str]]
    """Development server to run in place of `entry` under `up`, such as `[\"pnpm\", \"dev\"]`. It gets edited files in place and reloads by itself. By default an edited version starts beside the running one and takes over once it is ready."""
    entry: NotRequired[ListOf[str]]
    """Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command."""
    env: NotRequired[Mapping[str, zirbana.Expression]]
    """Environment values for this process. These replace app environment values under the same variable names."""
    files: NotRequired[Mapping[str, zirbana.Expression | zirbana.ProgramFile]]
    """Files for this process, by absolute path in its container. These replace app files at the same path."""
    gpus: NotRequired[int]
    """Number of GPUs required per replica. Omit to request none."""
    inputs: NotRequired[ListOf[str]]
    """Files and folders whose changes run a release task again during development, relative to the repository root. By default every source file of the app counts."""
    keep: NotRequired[zirbana.Lifecycle]
    """Readiness criteria and shutdown behavior."""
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


class ProcessRunSchedule(TypedDict):
    schedule: zirbana.Schedule


class ProcessRunSeed(TypedDict):
    seed: str | zirbana.Postgres


class ProgramFile(TypedDict):
    """File a program reads, with its owner, its mode and what the program needs when it changes."""

    change: NotRequired[zirbana.OnChange]
    """What the program needs when the contents change while it runs. Another path, owner or mode restarts it."""
    content: zirbana.Expression
    """Contents of the file. One private part makes all of it private."""
    mode: NotRequired[zirbana.FileMode]
    """Permissions. Defaults to `0600` for private contents and `0644` for public ones."""
    owner: NotRequired[str]
    """Owner as `user` or `user:group`, each by name or number. Defaults to the user the program runs as."""


class ReadyExec(TypedDict):
    """Ready once a command exits with success."""

    exec: ListOf[str]
    within: NotRequired[zirbana.Duration]


class ReadyHttp(TypedDict):
    """Ready once an HTTP request answers."""

    http: zirbana.HttpProbe
    within: NotRequired[zirbana.Duration]


class ReadyTcp(TypedDict):
    """Ready once a port accepts a connection."""

    tcp: int
    within: NotRequired[zirbana.Duration]


class RegistryConnectionAuthority(TypedDict):
    """HTTPS with a certificate of the authority in this PEM file, stated by its content."""

    authority: str


class Rehearsals(TypedDict):
    every: zirbana.Interval
    """Time between rehearsal attempts for each archive subject."""
    freshFor: zirbana.Duration
    """Time since the last successful rehearsal before the alert fires."""
    on: NotRequired[zirbana.Machine]
    """Machine that runs disposable restorations. Defaults to the monitoring machine."""
    within: NotRequired[zirbana.Duration]
    """Maximum time for one rehearsal. Defaults to the interval between attempts."""


class ReloadCommand(TypedDict):
    """Command that reloads it and fails when it cannot."""

    command: ListOf[str]


class ReloadSignal(TypedDict):
    """Signal for its main process. Nothing reports when the program has handled it, so a readiness check right after it can still see the old state."""

    signal: zirbana.Signal


class RequestProcess(TypedDict):
    """Another app's process, reached through its address."""

    process: zirbana.ProcessReference


class Schedule(TypedDict):
    """A calendar command, with rules for runs missed during downtime and runs due while another is still active."""

    cron: str
    """Five-field cron expression with an optional time zone, such as `0 2 * * * [Europe/Vienna]`. The default zone is UTC."""
    missed: NotRequired[zirbana.MissedTimes]
    """Run the newest missed time, all missed times, or skip missed times."""
    overlap: NotRequired[zirbana.Overlap]
    """Skip a run when another is active, wait for the earlier one, or allow both to run."""


class SealedFileIdentityFile(TypedDict):
    file: str
    """Identity file relative to the engine user's home directory."""


class SecretSources(TypedDict):
    """Independent sources for application values and for the credentials of suppliers, state and exchange. Omitted environment fields inherit the backend's choice."""

    application: NotRequired[zirbana.SecretSource]
    """Program settings, build inputs, telemetry headers and alert destinations."""
    exchange: NotRequired[zirbana.SecretSource]
    """Credentials of the store in `exchange`. Omit to use those of `state`."""
    state: NotRequired[zirbana.SecretSource]
    """State store credentials and the `ZIRBANA_ROOT_KEY` identity."""
    suppliers: NotRequired[zirbana.SecretSource]
    """Machine keys, cloud and registry logins, archive and deletion credentials."""


class SignalLimit(TypedDict):
    age: NotRequired[zirbana.Duration]
    """Maximum age from receipt."""
    backlog: NotRequired[zirbana.Size]
    """Maximum compressed bytes awaiting export per destination. Oldest deliveries drop first."""
    size: NotRequired[zirbana.Size]
    """Maximum total compressed payload bytes. Omit to limit by age alone."""


class SignalRetention(TypedDict):
    logs: NotRequired[zirbana.SignalLimit]
    metrics: NotRequired[zirbana.SignalLimit]
    traces: NotRequired[zirbana.SignalLimit]


class SshAlgorithms(TypedDict):
    """SSH algorithm preferences by category. Empty lists use the engine defaults."""

    cipher: NotRequired[ListOf[str]]
    compression: NotRequired[ListOf[str]]
    hostKey: NotRequired[ListOf[str]]
    keyExchange: NotRequired[ListOf[str]]
    mac: NotRequired[ListOf[str]]


class Stop(TypedDict):
    """Shutdown signal and time before forced termination."""

    signal: NotRequired[zirbana.Signal]
    """Initial shutdown signal. Defaults to `TERM` or the container image's stop signal."""
    within: NotRequired[zirbana.Duration]
    """Grace period before forced termination. Defaults to 10 seconds."""


class Structure(TypedDict):
    """SQL schema directory and reconciliation options."""

    allow: NotRequired[ListOf[zirbana.SchemaRisk]]
    """Kinds of potentially destructive changes permitted when reconciling this database."""
    folder: str
    """SQL directory relative to the application source."""
    lockTimeout: NotRequired[zirbana.Duration]
    """Longest wait of one statement for a lock that blocks the app. Defaults to 3 seconds."""


Subschema = TypedDict("Subschema", {
    "$ref": """NotRequired[str]""",
    "additionalProperties": """NotRequired[bool | zirbana.Subschema]""",
    "anyOf": """NotRequired[ListOf[zirbana.Subschema]]""",
    "const": """NotRequired[zirbana.SettingValue]""",
    "description": """NotRequired[str]""",
    "enum": """NotRequired[ListOf[zirbana.SettingValue]]""",
    "items": """NotRequired[zirbana.Subschema]""",
    "oneOf": """NotRequired[ListOf[zirbana.Subschema]]""",
    "properties": """NotRequired[Mapping[str, zirbana.Subschema]]""",
    "required": """NotRequired[ListOf[str]]""",
    "type": """NotRequired[zirbana.JsonType]""",
})
"""JSON Schema of a part of a message. State one type, as for the message itself."""


class Supervision(TypedDict):
    """Startup, restart, readiness, and shutdown settings for a daemon."""

    attempts: NotRequired[zirbana.Attempts]
    """Maximum number of start attempts. Unlimited by default."""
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


class SystemPackages(TypedDict):
    builder: NotRequired[ListOf[str]]
    runtime: NotRequired[ListOf[str]]


class Upkeep(TypedDict):
    """Packages, files, kernel settings and inbound traffic the engine maintains on this Linux host."""

    files: NotRequired[Mapping[str, zirbana.HostFile]]
    """Plain text files, keyed by absolute host path. Removing a path leaves its file in place."""
    firewall: NotRequired[bool]
    """Use a host firewall with the same SSH operators and public routes as the provider. Requires nftables and systemd."""
    packages: NotRequired[ListOf[str]]
    """Native package names to keep installed. Removing a name leaves its package installed."""
    sysctls: NotRequired[Mapping[str, str]]
    """Kernel settings written to the running kernel and kept at boot. Removing a setting clears its boot declaration."""
