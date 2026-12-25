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
    "BackupSchedule",
    "DiskPlacementResourceGroup",
    "DiskPlacementStoragePool",
    "DiskSlotDevice",
    "DiskSlotLun",
    "Docker",
    "ExtensionNameVersion",
    "HostIdentityHostAuthority",
    "HostIdentityHostKey",
    "Lifecycle",
    "Limits",
    "Logs",
    "MachineConnection",
    "Message",
    "Origin",
    "PostgresLimits",
    "Process",
    "ProcessRunSeed",
    "ReadyExec",
    "ReadyHttp",
    "ReadyTcp",
    "RegistryConnectionAuthority",
    "RequestProcess",
    "SshAlgorithms",
    "Stop",
    "Structure",
    "Supervision",
]



class BackupSchedule(TypedDict):
    """An explicit schedule and retention policy for recovery copies in the selected bucket."""

    every: zirbana.Interval
    """Time between scheduled backup attempts for one database or key-value store."""
    keep: zirbana.Duration
    """Time to keep each copy the schedule made, such as `30d`. The newest one stays, and copies made on request stay until you remove them."""
    within: NotRequired[zirbana.Duration]
    """Longest time one run may take before it is ended, so that it holds no later one back. Defaults to `every`, which it cannot exceed."""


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


class ExtensionNameVersion(TypedDict):
    name: str
    version: str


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


class Message(TypedDict):
    """JSON Schema of a value. State one type: `type` with its `properties` or `items`, `enum`, `const`, `anyOf` or `oneOf`."""

    anyOf: NotRequired[ListOf[zirbana.Message]]
    """Types it can have."""
    const: NotRequired[zirbana.SettingValue]
    """The one value it can have."""
    description: NotRequired[str]
    """Comment that the generated type carries."""
    enum: NotRequired[ListOf[zirbana.SettingValue]]
    """Every value it can have."""
    items: NotRequired[zirbana.Message]
    """Type of each item of an array."""
    oneOf: NotRequired[ListOf[zirbana.Message]]
    """Types it can have, exactly one at a time."""
    properties: NotRequired[Mapping[str, zirbana.Message]]
    """Fields of an object by name."""
    required: NotRequired[ListOf[str]]
    """Names of the fields that every object has. The others can be absent."""
    type: NotRequired[zirbana.JsonType]


class Origin(TypedDict):
    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""


class PostgresLimits(TypedDict):
    """Connection and temporary disk space limits for one PostgreSQL database."""

    reservedConnections: NotRequired[int]
    """Extra direct connections reserved beyond one per app replica. Defaults to one."""
    tempFilePercent: NotRequired[int]
    """Percentage of free disk space available for temporary query files, divided among sessions. By default, all databases share half of the free space."""


class Process(TypedDict):
    """Application process or one-time task. Continuous processes restart after exit."""

    cpus: NotRequired[zirbana.Cpus]
    """CPUs requested and limited per replica, such as `2` or `0.5`. Omit for no limit."""
    entry: NotRequired[ListOf[str]]
    """Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command."""
    gpus: NotRequired[int]
    """Number of GPUs required per replica. Omit to request none."""
    keep: NotRequired[zirbana.Lifecycle]
    """Readiness criteria and shutdown behavior."""
    memory: NotRequired[zirbana.Size]
    """Memory requested and limited per replica. Omit for no limit."""
    port: NotRequired[int]
    """Listening port used by routes and readiness. Static file servers default to 8787. Tasks cannot listen on a port."""
    run: NotRequired[Literal["continuous", "release"] | zirbana.ProcessRunSeed]
    """What runs the command: `continuous`, `release` for once before each release starts, or `seed` for once on a new database of this app."""
    timeout: NotRequired[zirbana.Duration]
    """Time one run of a task may take before it is stopped and counts as failed. Omit for no limit. Continuous processes take none."""


class ProcessRunSeed(TypedDict):
    seed: str | zirbana.Postgres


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


class RequestProcess(TypedDict):
    """Another app's process, reached through its address."""

    process: zirbana.ProcessReference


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


class Supervision(TypedDict):
    """Startup, restart, readiness, and shutdown settings for a daemon."""

    attempts: NotRequired[zirbana.Attempts]
    """Maximum number of start attempts. Unlimited by default."""
    ready: NotRequired[zirbana.Ready]
    """Readiness probe. A daemon is ready at startup by default."""
    restart: NotRequired[zirbana.Restart]
    """Restart policy after exit. Daemons restart after failure by default."""
    start: NotRequired[zirbana.Start]
    """Start automatically at login for user daemons and at boot for system daemons."""
    stop: NotRequired[zirbana.Stop]
    """Shutdown signal and grace period."""
