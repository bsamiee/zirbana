"""Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types."""

from dataclasses import dataclass
from typing import Final, Generic, Literal, NotRequired, TypeVar, TypedDict


type JsonValue = bool | int | float | str | list[JsonValue] | dict[str, JsonValue] | None


_Input = TypeVar("_Input")
_Output_co = TypeVar("_Output_co", covariant=True)


@dataclass(frozen=True, slots=True)
class Operation(Generic[_Input, _Output_co]):
    name: str


type ZoneVisibility = Literal["public", "private"] | str



class ZoneSurvey(TypedDict):
    managed: list[str]
    resources: list[SurveyedZone]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]



class Written(TypedDict):
    files: list[str]
    removed: list[str]
    kept: list[str]
    refreshed: list[str]



class Writers(TypedDict):
    containers: list[str]
    daemons: list[ServiceId]



class WorkloadRunsInput(TypedDict, closed=True):
    workload: str
    environment: NotRequired[str]
    limit: NotRequired[int]
    """(default: 10)"""



class WorkloadRunStatusUnknown(TypedDict):
    state: Literal["unknown"]
    reason: str
    output: str | None



class WorkloadRunStatusStopping(TypedDict):
    state: Literal["stopping"]
    began: str | None
    reason: StatusStop



class WorkloadRunStatusStarting(TypedDict):
    state: Literal["starting"]
    sent: str



class WorkloadRunStatusSkipped(TypedDict):
    state: Literal["skipped"]
    reason: Skip



class WorkloadRunStatusRunning(TypedDict):
    state: Literal["running"]
    began: str



class WorkloadRunStatusQueued(TypedDict):
    state: Literal["queued"]



class WorkloadRunStatusExited(TypedDict):
    state: Literal["exited"]
    ended: str
    code: int | None
    signal: int | None
    timedOut: bool
    output: str | None
    reason: str | None


type WorkloadRunStatus = WorkloadRunStatusExited | WorkloadRunStatusStopping | WorkloadRunStatusUnknown | WorkloadRunStatusStarting | WorkloadRunStatusRunning | WorkloadRunStatusSkipped | WorkloadRunStatusQueued



class WorkloadRunInput(TypedDict, closed=True):
    workload: str
    environment: NotRequired[str]
    id: NotRequired[str | None]



class WorkloadRun(TypedDict):
    id: str
    workload: str
    target: str | None
    requested: str
    due: str | None
    status: WorkloadRunStatus



class WorkloadHistory(TypedDict):
    environment: str
    workload: str
    runs: list[WorkloadRun]



class WorkerStatistics(TypedDict):
    id: str
    queue: str
    group: str | None
    origin: WorkerOrigin | None
    replica: str | None
    version: str | None
    slots: int
    settled: int
    handled: str
    handling: list[str]
    settling: list[str]
    is_leasing: bool
    is_leaving: bool
    drain: WorkerDrain | None



class WorkerOrigin(TypedDict):
    process: str
    release: str



class WorkerDrain(TypedDict):
    handling_remaining: str
    remaining: str



class WithheldSnapshot(TypedDict):
    archive_owners: NotRequired[dict[str, str]]
    changed_by: NotRequired[dict[str, str]]
    checkout: NotRequired[Checkout | None]
    conditions: NotRequired[dict[str, SnapshotCondition]]
    copy: NotRequired[DataCopy | None]
    declared: NotRequired[Environment | None]
    draining: NotRequired[dict[str, str]]
    entrances: NotRequired[dict[str, SnapshotEntrance]]
    former_stores: NotRequired[dict[str, FormerStore]]
    hosts: NotRequired[dict[str, str]]
    last_runs: NotRequired[dict[str, TaskRun]]
    maintenance: NotRequired[dict[str, WithheldMaintenance]]
    plans: NotRequired[dict[str, SavedPlan]]
    releases: NotRequired[dict[str, Deployments]]
    replicas: NotRequired[dict[str, WithheldReplicas]]
    rollback_hold: NotRequired[str | None]
    services: NotRequired[SnapshotRecord]
    stopped: NotRequired[str | None]
    volumes: NotRequired[Volumes]
    writers: NotRequired[dict[str, Replication]]



class WithheldReplicas(TypedDict):
    desired: DesiredCopies
    drained: NotRequired[list[str]]
    members: NotRequired[dict[str, ReplicasMember]]
    places: NotRequired[dict[str, int]]



class WithheldMaintenance(TypedDict):
    at: str
    due: str
    unresolved: NotRequired[list[str]]



class WithdrawnData(TypedDict):
    data: Data
    machines: list[str]
    owners: list[str]
    outcome: RestoreOutcome



class WithdrawalCauseUnserving(TypedDict):
    kind: Literal["unserving"]
    evidence: str



class WithdrawalCauseUnreached(TypedDict):
    kind: Literal["unreached"]
    evidence: str



class WithdrawalCauseUndeclared(TypedDict):
    kind: Literal["undeclared"]



class WithdrawalCauseRequested(TypedDict):
    kind: Literal["requested"]
    holder: InspectionHolder



class WithdrawalCauseLost(TypedDict):
    kind: Literal["lost"]



class WithdrawalCauseLeaving(TypedDict):
    kind: Literal["leaving"]


type WithdrawalCause = WithdrawalCauseUnserving | WithdrawalCauseUnreached | WithdrawalCauseRequested | WithdrawalCauseLost | WithdrawalCauseLeaving | WithdrawalCauseUndeclared



class Window(TypedDict):
    opens: str
    closes: str



class WalSenderStatus(TypedDict):
    client: str
    state: WalSenderState
    sync_state: SyncState
    write_lag: float | None
    flush_lag: float | None
    replay_lag: float | None
    replay_lag_bytes: int | None


type WalSenderState = Literal["startup", "backup", "catchup", "streaming", "stopping", "unknown"] | str



class WalSender(TypedDict):
    pid: int
    application: str | None
    status: WalSenderStatus | None


type WalReceiverStatus = Literal["starting", "connecting", "streaming", "waiting", "restarting", "stopping", "stopped", "unknown"] | str



class WalActivity(TypedDict):
    records: int
    bytes: int
    full_page_images: int
    buffers_full: int
    reset: str | None



class WaitingApp(TypedDict):
    since: str
    missing: dict[str, Absence]
    refused: RefusedStart | None
    failedTasks: list[str]



class Waiting(TypedDict):
    since: str
    reason: str
    awaited: Awaited



class WaitValues(TypedDict):
    values: list[str]


type WaitName = Literal["end", "success", "release", "restore"] | str


type WaitEventType = Literal["Activity", "Buffer", "Client", "Extension", "IO", "IPC", "Lock", "LWLock", "Timeout", "unknown"] | str


type Wait = WaitValues | WaitName



class VpcSubnet(TypedDict):
    """Address range of a network, with the machines and routes in it."""

    cidr: str
    """Range of the subnet inside a block of its network. New subnets take `/16` to `/28` at AWS and DigitalOcean, and up to `/29` at Azure and Google Cloud."""
    machines: list[str]
    """Machines with an address in the subnet, and pools whose members get one. A provider's machine joins one subnet. (default: [])"""
    routes: list[StaticRoute]
    """(default: [])"""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    ipv6: NotRequired[SubnetIpv6Access | None]
    """Give the subnet an IPv6 range beside its `cidr`, at AWS or Google Cloud. Google Cloud never takes it back."""
    location: NotRequired[str | None]
    """AWS Availability Zone or Google Cloud region of the subnet, required for a new one. Omit it at other providers."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    nat: NotRequired[Nat | None]
    """NAT gateway for outbound traffic from this IPv4 subnet."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""



class Vpc(TypedDict):
    """Private address space with its subnets and routes."""

    id: str
    blocks: list[str]
    """Nonoverlapping IPv4 or IPv6 CIDR blocks for the network. A new AWS VPC takes IPv4 blocks from `/16` to `/28`."""
    ipv6: bool
    """Have AWS or Google Cloud pick an IPv6 range for the network, beside its `blocks`. Azure takes one you state in `blocks`. (default: false)"""
    subnets: list[VpcSubnet]
    """(default: [])"""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    operators: NotRequired[list[str]]
    """SSH source CIDRs for this network, in place of the environment's operators. Required for public SSH on a new provider network when the environment has none."""
    peers: NotRequired[list[str]]
    """Other networks in this environment to peer with. Declare each peering once."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    provider: NotRequired[NetworkProvider | None]
    """Provider, account and location of the network. Omit it for a private network that already connects the machines."""



class Volumes(TypedDict):
    anonymous: NotRequired[list[list[MountPoint | AnonymousVolume]]]
    moves: NotRequired[dict[str, Move]]
    named: NotRequired[dict[str, NamedVolume]]



class VolumeVersionsListing(TypedDict):
    volume: str
    versions: dict[str, Version]



class VolumeVersionsInput(TypedDict, closed=True):
    environment: str
    volume: str



class VolumeVersions(TypedDict):
    """Published versions of a volume. Programs read them, and none writes to them."""

    keep: str
    """Time to keep a version after its last use, such as `30d`."""



class VolumeSource(TypedDict):
    volume: str
    readOnly: NotRequired[bool]
    subpath: NotRequired[str | None]



class VolumeSelectInput(TypedDict, closed=True):
    environment: str
    volume: str
    version: str
    apply: NotRequired[bool]
    """(default: false)"""



class VolumePublishInput(TypedDict, closed=True):
    environment: str
    volume: str
    source: str
    apply: NotRequired[bool]
    """(default: false)"""



class VolumePlaceDockerFields(TypedDict):
    created: str



class VolumePlaceDocker(TypedDict):
    docker: VolumePlaceDockerFields



class VolumePlaceDirectoryFields(TypedDict):
    storage: str
    id: str
    layout: VolumeLayout



class VolumePlaceDirectory(TypedDict):
    directory: VolumePlaceDirectoryFields



class VolumePlaceClaimFields(TypedDict):
    uid: str



class VolumePlaceClaim(TypedDict):
    claim: VolumePlaceClaimFields


type VolumePlace = VolumePlaceDocker | VolumePlaceClaim | VolumePlaceDirectory


_VolumeMoveTransfer = TypedDict("_VolumeMoveTransfer", {
    "from": str,
})


class VolumeMoveTransfer(_VolumeMoveTransfer):
    volume: str
    to: str
    course: Course
    applied: bool
    readers: Readers
    copy: NotRequired[Upload | None]


type VolumeMoveStageName = Literal["copying", "following"] | str



class VolumeMoveStageMovedFields(TypedDict):
    at: str



class VolumeMoveStageMoved(TypedDict):
    moved: VolumeMoveStageMovedFields


type VolumeMoveStage = VolumeMoveStageMoved | VolumeMoveStageName



class VolumeMoveInput(TypedDict, closed=True):
    environment: str
    volume: str
    apply: NotRequired[bool]
    """(default: false)"""
    forget: NotRequired[bool]
    """(default: false)"""
    withdraw: NotRequired[bool]
    """(default: false)"""



class VolumeLayoutVersionsFields(TypedDict):
    published: VolumeLayoutPublished | None



class VolumeLayoutVersions(TypedDict):
    versions: VolumeLayoutVersionsFields



class VolumeLayoutPublished(TypedDict):
    version: str
    folder: str



class VolumeLayoutFilesFields(TypedDict):
    folder: str
    several: bool



class VolumeLayoutFiles(TypedDict):
    files: VolumeLayoutFilesFields


type VolumeLayout = VolumeLayoutFiles | VolumeLayoutVersions



class VolumeAccessVersions(TypedDict):
    """Let programs on several machines read one published version. Programs change to another version one copy after the other."""

    versions: VolumeVersions


type VolumeAccessName = Literal["single-machine", "shared"] | str


type VolumeAccess = VolumeAccessVersions | VolumeAccessName
"""Machines that can mount a volume at one time."""



class VersionPlanOriginHistory(TypedDict):
    kind: Literal["history"]
    release: OriginRevision | None
    restores: str
    source: str | None



class VersionPlanOriginEnvironment(TypedDict):
    kind: Literal["environment"]
    name: str
    staying: list[str]


type VersionPlanOrigin = VersionPlanOriginHistory | VersionPlanOriginEnvironment



class VersionPlan(TypedDict):
    backend: str
    environment: str
    origin: VersionPlanOrigin
    basis: str
    moves: dict[str, str]
    apps: dict[str, VersionChange]
    selected: list[str]



class VersionCopies(TypedDict):
    candidate: int
    stable: int


_VersionChange = TypedDict("_VersionChange", {
    "from": str | None,
})


class VersionChange(_VersionChange):
    to: str | None



class Version(TypedDict):
    files: int
    bytes: int
    published: str
    selected: bool
    readers: list[str]
    keptUntil: NotRequired[str | None]



class VerifiedRestore(TypedDict):
    relations: int
    rows: int
    large_objects: int
    changed: list[InventoryDifference]
    excluded: NotRequired[list[ExcludedExtension]]



class VerdictWithin(TypedDict):
    within: list[VerdictMeasure]



class VerdictMeasureRestarts(TypedDict):
    signal: Literal["restarts"]
    candidate: int
    limit: int



class VerdictMeasureLatency(TypedDict):
    signal: Literal["latency"]
    percentile: float
    candidate: VerdictMeasureInterval
    stable: VerdictMeasureInterval
    limit: float



class VerdictMeasureInterval(TypedDict):
    low: TelemetryRetentionDuration
    high: TelemetryRetentionDuration



class VerdictMeasureErrors(TypedDict):
    signal: Literal["errors"]
    candidate: MeasureInterval
    stable: MeasureInterval
    limit: float


type VerdictMeasure = VerdictMeasureLatency | VerdictMeasureErrors | VerdictMeasureRestarts



class VerdictInconclusive(TypedDict):
    inconclusive: list[VerdictGap]



class VerdictGapUnread(TypedDict):
    unread: GapSignal



class VerdictGapUndecided(TypedDict):
    undecided: VerdictMeasure



class VerdictGapCoarse(TypedDict):
    coarse: VerdictMeasure


type VerdictGap = VerdictGapUnread | VerdictGapUndecided | VerdictGapCoarse



class VerdictExceeded(TypedDict):
    exceeded: list[VerdictMeasure]


type Verdict = VerdictWithin | VerdictExceeded | VerdictInconclusive


_Validity = TypedDict("_Validity", {
    "from": str,
})


class Validity(_Validity):
    until: str



class Usage(TypedDict):
    ownBytes: int
    promisedBytes: int



class Upload(TypedDict):
    on: str
    versions: int
    files: int
    bytes: int
    missingBytes: int
    availableBytes: int



class Upkeep(TypedDict):
    """Packages, files, kernel settings and inbound traffic the engine maintains on this Linux host."""

    packages: list[str]
    """Native package names to keep installed. Removing a name leaves its package installed. (default: [])"""
    files: dict[str, HostFile]
    """Plain text files, keyed by absolute host path. Removing a path leaves its file in place. (default: {})"""
    sysctls: dict[str, str]
    """Kernel settings written to the running kernel and kept at boot. Removing a setting clears its boot declaration. (default: {})"""
    firewall: bool
    """Use a host firewall with the same SSH operators and public routes as the provider. Requires nftables and systemd. (default: false)"""



class UpdateOutcomeStopped(TypedDict):
    kind: Literal["stopped"]
    reason: str
    repeats: bool



class UpdateOutcomeRestarted(TypedDict):
    kind: Literal["restarted"]



class UpdateOutcomeRestartDue(TypedDict):
    kind: Literal["restartDue"]



class UpdateOutcomeDeferred(TypedDict):
    kind: Literal["deferred"]
    reason: str



class UpdateOutcomeCompleted(TypedDict):
    kind: Literal["completed"]


type UpdateOutcome = UpdateOutcomeStopped | UpdateOutcomeDeferred | UpdateOutcomeCompleted | UpdateOutcomeRestarted | UpdateOutcomeRestartDue



class UpSession(TypedDict):
    revision: str | None
    settled: bool
    components: dict[str, Component]
    files: list[str]
    telemetry: str | None
    failure: Failure[None] | None



class UpInput(TypedDict, closed=True):
    names: NotRequired[list[str]]
    """Addresses of the apps, processes, containers, daemons and resources to start, with everything they need. Everything by default (default: [])"""
    schedules: NotRequired[bool]
    """Let scheduled processes, daemons and queues run in a checkout that holds a copy, from their next time on (default: false)"""


type UnobservedName = Literal["unwatched", "isolated"] | str



class UnobservedBehind(TypedDict):
    behind: str


type Unobserved = UnobservedBehind | UnobservedName



class UnmetDemand(TypedDict):
    since: str
    copies: UnmetCopies



class UnmetCopies(TypedDict):
    desired: int
    placed: int
    limits: list[PlacementConflict]


type UnitResult = Literal["success", "resources", "protocol", "timeout", "exit-code", "signal", "core-dump", "watchdog", "exec-condition", "oom-kill", "start-limit-hit"] | str



class Uninstall(TypedDict):
    units: list[str]
    paths: list[str]
    docker: DockerCleanup



class UnfinishedWithheld(TypedDict):
    withheld: dict[str, Wait]



class UnfinishedRolling(TypedDict):
    rolling: OpenRollout



class UnfinishedPending(TypedDict):
    pending: Failure[None]



class UnfinishedFailed(TypedDict):
    failed: Failure[None]


type Unfinished = UnfinishedPending | UnfinishedFailed | UnfinishedWithheld | UnfinishedRolling



class UndecidedUntil(TypedDict):
    until: str


type Undecided = UndecidedUntil | Literal["forever"]



class UnavailableReading(TypedDict):
    error: str


type Unattended = Literal["workloads", "rollouts", "autoscaling", "pools", "recovery", "failover", "alerts"] | str



class TreeValueObject(TypedDict):
    """Data by key."""

    object: dict[str, Tree]



class TreeValueArray(TypedDict):
    """Data in order."""

    array: list[Tree]


type TreeValue = TreeValueObject | TreeValueArray | float | Expression
"""Structured data: an object, a list, a number, `null`, or a value that keeps its type."""


type Tree = TreeValue | None
"""Structured data: an object, a list, a number, `null`, or a value that keeps its type."""



class TraceSpan(TypedDict):
    id: str
    parent: str | None
    depth: int
    name: str
    kind: str
    namespace: str | None
    environment: str | None
    service: str | None
    start: str
    duration_ns: int
    failed: bool
    message: str | None
    attributes: dict[str, JsonValue]
    events: list[TraceEvent]
    checkout: NotRequired[str | None]
    container: NotRequired[str | None]
    deployment: NotRequired[str | None]
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    process: NotRequired[str | None]
    session: NotRequired[str | None]
    version: NotRequired[str | None]



class TraceEvent(TypedDict):
    at: str
    namespace: str | None
    environment: str | None
    service: str | None
    name: str | None
    severity: int | None
    level: str | None
    span: str | None
    body: JsonValue
    exception: TelemetryException | None
    attributes: dict[str, JsonValue]
    checkout: NotRequired[str | None]
    container: NotRequired[str | None]
    deployment: NotRequired[str | None]
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    process: NotRequired[str | None]
    session: NotRequired[str | None]
    version: NotRequired[str | None]



class Trace(TypedDict):
    id: str
    start: str
    duration_ns: int
    spans: list[TraceSpan]
    events: list[TraceEvent]



class TimeoutSeconds(TypedDict):
    tcp: int | None
    udp: int | None
    icmp: int | None


_TierRate = TypedDict("_TierRate", {
    "from": float,
})


class TierRate(_TierRate):
    amount: float



class ThresholdState(TypedDict):
    threshold: Threshold
    latest: list[str | float] | None



class ThresholdLimit(TypedDict):
    limit: Limit



class ThresholdAbsentFields(TypedDict):
    held: TelemetryRetentionDuration



class ThresholdAbsent(TypedDict):
    absent: ThresholdAbsentFields


type Threshold = ThresholdLimit | ThresholdAbsent



class TermsFields(TypedDict):
    accessKeyId: NotRequired[Encoding]
    app: NotRequired[Encoding]
    audience: NotRequired[Encoding]
    authority: NotRequired[Encoding]
    bucket: NotRequired[Encoding]
    callback: NotRequired[Encoding]
    clientId: NotRequired[Encoding]
    clientSecret: NotRequired[Encoding]
    database: NotRequired[Encoding]
    discoveryUrl: NotRequired[Encoding]
    endpoint: NotRequired[Encoding]
    forcePathStyle: NotRequired[Encoding]
    host: NotRequired[Encoding]
    issuer: NotRequired[Encoding]
    jwksUrl: NotRequired[Encoding]
    name: NotRequired[Encoding]
    password: NotRequired[Encoding]
    poolUrl: NotRequired[Encoding]
    port: NotRequired[Encoding]
    prefix: NotRequired[Encoding]
    publicUrl: NotRequired[Encoding]
    readUrl: NotRequired[Encoding]
    region: NotRequired[Encoding]
    requestChecksumCalculation: NotRequired[Encoding]
    scopes: NotRequired[Encoding]
    secretAccessKey: NotRequired[Encoding]
    store: NotRequired[Encoding]
    tls: NotRequired[Encoding]
    url: NotRequired[Encoding]
    user: NotRequired[Encoding]
    value: NotRequired[Encoding]



class Terms(TypedDict):
    access: GrantAccess
    fields: TermsFields



class Term(TypedDict):
    id: str
    """Name of the term in an order."""
    amount: float
    """Amount of each renewal."""
    count: int
    period: RatePeriod
    firstAmount: NotRequired[float | None]
    """Amount of the first term, when it differs."""



class TelemetrySloInput(TypedDict, closed=True):
    objective: str
    name: str
    location: str
    namespace: str
    environment: str
    target: float
    alerts: NotRequired[list[str]]
    """(default: [])"""
    every: NotRequired[str]
    """(default: \"1m\")"""
    history: NotRequired[str | None]
    until: NotRequired[str | None]
    webhook: NotRequired[str | None]
    webhookTimeout: NotRequired[str]
    """(default: \"10s\")"""
    window: NotRequired[str]
    """(default: \"168h\")"""


type TelemetrySignal = Literal["metrics", "logs", "traces"] | str



class TelemetryServeInput(TypedDict, closed=True):
    bind: NotRequired[str]
    """(default: \"127.0.0.1:4318\")"""
    history: NotRequired[str | None]
    inFlight: NotRequired[int | None]
    otlp: NotRequired[str | None]
    requestBytes: NotRequired[str | None]
    requestTimeout: NotRequired[str | None]



class TelemetryRetentionInput(TypedDict, closed=True):
    abandon: NotRequired[str | None]
    history: NotRequired[str | None]
    keep: NotRequired[list[str]]



class TelemetryRetentionDuration(TypedDict):
    secs: int
    nanos: int



class TelemetryReleasesInput(TypedDict, closed=True):
    environment: str
    history: NotRequired[str | None]
    otlp: NotRequired[bool]
    """(default: false)"""



class TelemetryQueryInput(TypedDict, closed=True):
    after: NotRequired[int | None]
    attributes: NotRequired[list[str]]
    baseline: NotRequired[str | None]
    before: NotRequired[int | None]
    checkout: NotRequired[str | None]
    container: NotRequired[str | None]
    contains: NotRequired[str | None]
    deployment: NotRequired[str | None]
    environment: NotRequired[str | None]
    event: NotRequired[str | None]
    history: NotRequired[str | None]
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    kind: NotRequired[QueryKind | None]
    limit: NotRequired[int | None]
    metric: NotRequired[str | None]
    namespace: NotRequired[str | None]
    process: NotRequired[str | None]
    route: NotRequired[str | None]
    service: NotRequired[str | None]
    session: NotRequired[str | None]
    severity: NotRequired[LogSeverity | None]
    shared: NotRequired[str | None]
    signal: NotRequired[TelemetrySignal | None]
    since: NotRequired[str | None]
    step: NotRequired[str | None]
    target: NotRequired[str | None]
    trace: NotRequired[str | None]
    until: NotRequired[str | None]



class TelemetryProbeInput(TypedDict, closed=True):
    name: str
    location: str
    namespace: str
    environment: str
    endpoint: str
    every: NotRequired[str]
    """(default: \"1m\")"""
    history: NotRequired[str | None]
    http: NotRequired[HttpArguments | None]
    """What is asked of an HTTP or HTTPS address, and which statuses are accepted"""
    timeout: NotRequired[str | None]



class TelemetryException(TypedDict):
    kind: str | None
    function: str | None
    file: str | None
    frame: str | None
    message: str | None



class TelemetryAlertInput(TypedDict, closed=True):
    environment: str
    end: NotRequired[list[str]]
    history: NotRequired[str | None]
    until: NotRequired[str | None]
    webhook: NotRequired[str | None]
    webhookTimeout: NotRequired[str]
    """(default: \"10s\")"""



class TelemetryAlert(TypedDict):
    rule: str
    subject: dict[str, str]
    state: AlertState
    severity: Severity
    since: str | None
    evidence: ThresholdState



class Telemetry(TypedDict):
    """OpenTelemetry collector that receives the metrics, logs and traces of every app."""

    endpoint: str
    """Collector base URL. HTTP exporters append the path for each signal."""
    headers: dict[str, str]
    """Request headers the collector asks for, such as an API key, each with the name of the secret that holds its value. No plan, state or log shows the value. (default: {})"""
    logs: NotRequired[Otlp | None]
    """Destination of logs. Defaults to the collector."""
    metrics: NotRequired[Otlp | None]
    """Destination of metrics. Defaults to the collector."""
    protocol: NotRequired[OtlpProtocol | None]
    """Export transport. Defaults to OTLP over HTTP with binary protobuf."""
    request: NotRequired[str | None]
    """Maximum export request size. Defaults to 64 MiB."""
    response: NotRequired[str | None]
    """Maximum collector response size. Defaults to 4 MiB."""
    traces: NotRequired[Otlp | None]
    """Destination of traces. Defaults to the collector."""



class TaskRun(TypedDict):
    purpose: Purpose
    id: str
    at: str
    exit: NotRequired[Exit | None]
    target: NotRequired[str | None]
    timeout: NotRequired[str | None]



class TargetVolumeFields(TypedDict):
    machine: str
    name: str



class TargetVolume(TypedDict):
    volume: TargetVolumeFields



class TargetResource(TypedDict):
    resource: str



class TargetProgramFields(TypedDict):
    cluster: str
    name: str



class TargetProgram(TypedDict):
    program: TargetProgramFields



class TargetNetworkFields(TypedDict):
    machine: str
    name: str
    id: str



class TargetNetwork(TypedDict):
    network: TargetNetworkFields



class TargetContainerFields(TypedDict):
    machine: str
    name: str
    id: str



class TargetContainer(TypedDict):
    container: TargetContainerFields


type Target = TargetResource | TargetContainer | TargetNetwork | TargetVolume | TargetProgram



class TakenSnapshot(TypedDict):
    name: str
    taken: str
    isComplete: bool



class SystemPackages(TypedDict):
    builder: list[str]
    """(default: [])"""
    runtime: list[str]
    """(default: [])"""



class SyncStatusRefused(TypedDict):
    refused: Refusal


type SyncStatusName = Literal["synced", "progressing", "out-of-sync"] | str


type SyncStatus = SyncStatusRefused | SyncStatusName


type SyncState = Literal["async", "potential", "sync", "quorum", "unknown"] | str



class Swap(TypedDict):
    totalBytes: int
    freeBytes: int



class SuspendTimeoutAfter(TypedDict):
    after: str


type SuspendTimeout = SuspendTimeoutAfter | Literal["never"]



class SurveyedZone(TypedDict):
    identity: InventoryObjectIdentity
    location: Location
    """(default: {})"""
    condition: ObservedAssetDetailsCondition
    observed: PlanZone
    holder: SurveyedNetworkHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    name: NotRequired[str | None]
    owner: NotRequired[str | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]



class SurveyedSubnet(TypedDict):
    identity: InventoryObjectIdentity
    location: Location
    """(default: {})"""
    condition: ObservedAssetDetailsCondition
    observed: ObservedResourceSubnet
    holder: SurveyedNetworkHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    name: NotRequired[str | None]
    owner: NotRequired[str | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]



class SurveyedSnapshot(TypedDict):
    identity: InventoryObjectIdentity
    location: Location
    """(default: {})"""
    condition: ObservedAssetDetailsCondition
    observed: ObservedAssetDetailsSnapshot
    holder: SurveyedNetworkHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    name: NotRequired[str | None]
    owner: NotRequired[str | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]



class SurveyedServer(TypedDict):
    identity: InventoryObjectIdentity
    location: Location
    """(default: {})"""
    condition: ObservedAssetDetailsCondition
    observed: Server
    holder: SurveyedNetworkHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    name: NotRequired[str | None]
    owner: NotRequired[str | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]



class SurveyedNetworkHolderOther(TypedDict):
    other: str


type SurveyedNetworkHolderName = Literal["project", "nobody", "unrecorded"] | str



class SurveyedNetworkHolderAnother(TypedDict):
    another: str


type SurveyedNetworkHolder = SurveyedNetworkHolderAnother | SurveyedNetworkHolderOther | SurveyedNetworkHolderName



class SurveyedNetwork(TypedDict):
    identity: InventoryObjectIdentity
    location: Location
    """(default: {})"""
    condition: ObservedAssetDetailsCondition
    observed: ObservedResourceNetwork
    holder: SurveyedNetworkHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    name: NotRequired[str | None]
    owner: NotRequired[str | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]



class SurveyedMachine(TypedDict):
    identity: InventoryObjectIdentity
    location: Location
    """(default: {})"""
    condition: ObservedAssetDetailsCondition
    observed: Machine
    holder: SurveyedNetworkHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    name: NotRequired[str | None]
    owner: NotRequired[str | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]



class SurveyedImage(TypedDict):
    identity: InventoryObjectIdentity
    location: Location
    """(default: {})"""
    condition: ObservedAssetDetailsCondition
    observed: ObservedAssetDetailsImage
    holder: SurveyedNetworkHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    name: NotRequired[str | None]
    owner: NotRequired[str | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]



class SurveyedDisk(TypedDict):
    identity: InventoryObjectIdentity
    location: Location
    """(default: {})"""
    condition: ObservedAssetDetailsCondition
    observed: ObservedAssetDetailsDisk
    holder: SurveyedNetworkHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    name: NotRequired[str | None]
    owner: NotRequired[str | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]



class SurveyedAddress(TypedDict):
    identity: InventoryObjectIdentity
    location: Location
    """(default: {})"""
    condition: ObservedAssetDetailsCondition
    observed: ObservedAssetDetailsAddress
    holder: SurveyedNetworkHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    name: NotRequired[str | None]
    owner: NotRequired[str | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


type SupervisionReadiness = Literal["notify"] | Ready



class SupervisionLivenessNotify(TypedDict):
    """Longest time between two `WATCHDOG=1` messages of the daemon to systemd, which restarts it after a longer silence."""

    notify: str


type SupervisionLiveness = SupervisionLivenessNotify | Live


type SummaryPhase = Literal["preparing", "ready", "removing"] | str
"""Auto-generated discriminant enum variants"""


_SuggestedRun = TypedDict("_SuggestedRun", {
    "in": NotRequired["SuggestedPlace | None"],
})


class SuggestedRun(_SuggestedRun):
    id: str
    environment: str


_SuggestedRemoval = TypedDict("_SuggestedRemoval", {
    "in": NotRequired["SuggestedPlace | None"],
})


class SuggestedRemoval(_SuggestedRemoval):
    environment: str
    delete: NotRequired[list[str]]
    workloads: NotRequired[bool]



class SuggestedPlace(TypedDict):
    directory: str



class SuggestedCallStateRepair(TypedDict):
    name: Literal["state-repair"]
    arguments: SuggestedArguments



class SuggestedCallStateInspect(TypedDict):
    name: Literal["state-inspect"]
    arguments: SuggestedArguments



class SuggestedCallStateHistory(TypedDict):
    name: Literal["state-history"]
    arguments: SuggestedArguments



class SuggestedCallRunResume(TypedDict):
    name: Literal["run-resume"]
    arguments: SuggestedRun



class SuggestedCallRunCancel(TypedDict):
    name: Literal["run-cancel"]
    arguments: SuggestedRun



class SuggestedCallReleaseStatus(TypedDict):
    name: Literal["release-status"]
    arguments: SuggestedArguments



class SuggestedCallPlan(TypedDict):
    name: Literal["plan"]
    arguments: SuggestedArguments



class SuggestedCallDestroy(TypedDict):
    name: Literal["destroy"]
    arguments: SuggestedRemoval



class SuggestedCallBackupList(TypedDict):
    name: Literal["backup-list"]
    arguments: SuggestedArguments


type SuggestedCall = SuggestedCallPlan | SuggestedCallDestroy | SuggestedCallStateInspect | SuggestedCallStateHistory | SuggestedCallStateRepair | SuggestedCallBackupList | SuggestedCallReleaseStatus | SuggestedCallRunResume | SuggestedCallRunCancel


_SuggestedArguments = TypedDict("_SuggestedArguments", {
    "in": NotRequired[SuggestedPlace | None],
})


class SuggestedArguments(_SuggestedArguments):
    environment: str



class Subscription(TypedDict):
    id: str
    name: str | None
    status: str | None
    billingCurrency: str | None
    totalPrice: str | None
    renewalPrice: str | None
    billingPeriod: str | None
    """Time between two charges, such as `1 month`."""
    isAutoRenewed: bool | None
    createdAt: str | None
    nextBillingAt: str | None
    expiresAt: str | None



class SubnetSurvey(TypedDict):
    managed: list[str]
    resources: list[SurveyedSubnet]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]


type SubnetIpv6Access = Literal["internal", "external"] | str
"""Who can reach the IPv6 addresses of a subnet, where the firewall admits them."""



class Subject(TypedDict):
    service: str
    name: str


StructureAllow = TypedDict("StructureAllow", {
    "alter-column-type": NotRequired[list[str]],
    "drop-column": NotRequired[list[str]],
    "drop-schema": NotRequired[list[str]],
    "drop-sequence": NotRequired[list[str]],
    "drop-table": NotRequired[list[str]],
    "drop-type": NotRequired[list[str]],
    "expose-rows": NotRequired[list[str]],
    "restart-sequence": NotRequired[list[str]],
})
"""Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused. (default: {})"""



class Structure(TypedDict):
    """SQL schema directory and reconciliation options."""

    folder: str
    """SQL directory relative to the application source."""
    lockTimeout: str
    """Longest time the app waits for a change of the schema. A change that finds no moment for its lock in that time tries again. Defaults to 3 seconds. (default: \"3s\")"""
    renames: Renames
    """New names by the former identity of an object as a plan prints it, such as `public.orders.note` or `public.total(integer)`. While a release that knows the former name can still run, both names work. Several former names can lead to one, for environments at different releases. Entries can stay after the rename. (default: {})"""
    allow: StructureAllow
    """Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused. (default: {})"""
    partitions: dict[str, Partitioning]
    """Tables partitioned by range whose partitions are created ahead of time and dropped by age. The SQL directory declares the table without partitions. (default: {})"""



class StreamStatistics(TypedDict):
    name: str
    paused: bool
    retired: bool
    next_position: int
    partition_size: int
    pending: int



class StreamOrigin(TypedDict):
    group: str
    position: int



class Stream(TypedDict):
    """A stream with separate retained history and an optional transactional publishing database."""

    keep: str
    """Time to keep an entry, read or not. Defaults to 7 days. (default: \"168h\")"""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    database: NotRequired[str | None]
    """The app's PostgreSQL request it publishes from. Omit to use the app's only PostgreSQL request."""
    entriesPerPartition: NotRequired[int | None]
    """Entries stored together in one partition. `keep` and `size` remove whole partitions. Defaults to 200,000."""
    message: NotRequired[Message | None]
    """Type of each record's payload, which the generated connection of each app carries. Without one, a payload is any JSON value."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    size: NotRequired[str | None]
    """Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit."""



class StoredSignal(TypedDict):
    signal: TelemetrySignal
    sequence: int | None



class StoredSeries(TypedDict):
    name: str
    unit: str
    instrument: Instrument
    resource: dict[str, JsonValue]
    attributes: dict[str, JsonValue]
    samples: list[CopyUsageSample]



class StoredBatch(TypedDict):
    sequence: int
    received: str
    batch: Batch
    traces: list[str]



class StoreS3Compatible(TypedDict):
    """Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`."""

    s3Compatible: S3Compatible



class StorePostgresStore(TypedDict):
    """Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`."""

    postgresStore: PostgresStore


StoreGoogleStorage = TypedDict("StoreGoogleStorage", {
    "google.storage": "AccountBucket",
})
"""Existing Google Cloud Storage bucket."""


StoreCloudflareR2 = TypedDict("StoreCloudflareR2", {
    "cloudflare.r2": "AccountBucket",
})
"""Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials."""


StoreBackblazeB2 = TypedDict("StoreBackblazeB2", {
    "backblaze.b2": "AccountBucket",
})
"""Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials."""


StoreAzureBlob = TypedDict("StoreAzureBlob", {
    "azure.blob": "AzureBlob",
})
"""Existing Azure Blob Storage container."""


StoreAwsS3 = TypedDict("StoreAwsS3", {
    "aws.s3": "AwsS3",
})
"""An existing Amazon S3 bucket."""


type Store = StoreAwsS3 | StoreCloudflareR2 | StoreBackblazeB2 | StoreGoogleStorage | StoreAzureBlob | StoreS3Compatible | StorePostgresStore
"""Existing store for remote state or backups."""



class StorageLocal(TypedDict):
    local: int



class StorageIncluded(TypedDict):
    included: int


type StorageDisposition = Literal["retain", "delete"] | str



class StorageAttachmentLimitFields(TypedDict):
    total_bytes: int
    devices: int | None


StorageAttachmentLimit = TypedDict("StorageAttachmentLimit", {
    "attachment-limit": StorageAttachmentLimitFields,
})


type Storage = StorageIncluded | StorageLocal | StorageAttachmentLimit


type StopWithdrawal = Literal["removed", "recovery"] | str



class Step(TypedDict):
    weight: float
    copies: dict[str, VersionCopies]
    undecided: NotRequired[Undecided | None]



class StaysProtected(TypedDict):
    protected: str


type StaysName = Literal["undeclared", "data", "awaited", "read", "former"] | str



class StaysLentFields(TypedDict):
    object: str
    users: list[str]



class StaysLent(TypedDict):
    lent: StaysLentFields


type Stays = StaysProtected | StaysLent | StaysName


type StatusStop = Literal["timeout"] | StopWithdrawal



class Statistics(TypedDict):
    at: str
    runs_schedules: bool
    queues: list[QueueStatistics]
    streams: list[StreamStatistics]
    consumer_groups: list[GroupStatistics]
    outboxes: list[OutboxStatistics]
    workers: list[WorkerStatistics]



class StaticRoute(TypedDict):
    """Range of addresses that a subnet reaches through a machine of its network."""

    to: str
    via: str
    """The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet."""



class StatementCharge(TypedDict):
    chargePeriodStart: str
    chargeCategory: ChargeCategory
    billedCost: str
    billingCurrency: str
    consumedQuantity: str | None
    consumedUnit: str | None
    serviceName: str | None
    regionId: str | None
    skuId: str | None
    resourceId: str | None
    owner: str | None
    resourceGroup: str | None
    subAccountId: str | None
    chargeDescription: str | None
    estimated: bool
    """(default: false)"""



class Statement(TypedDict):
    charges: list[StatementCharge]
    gaps: list[OfferingGap]
    """Charges that nobody reports, and reads that failed."""
    balances: NotRequired[list[Balance]]
    billingAccountIds: NotRequired[list[str]]
    """Accounts that pay the charges. A Google Cloud project has several after it moved between them."""
    projectBilling: NotRequired[ProjectBilling | None]
    subscriptions: NotRequired[list[Subscription]]



class StateUnlockInput(TypedDict, closed=True):
    environment: str
    addresses: NotRequired[list[str]]
    """(default: [])"""



class StateShareInput(TypedDict, closed=True):
    readers: str



class StateSettleInput(TypedDict, closed=True):
    environment: str
    request: str
    absent: NotRequired[bool]
    """(default: false)"""
    id: NotRequired[str | None]



class StateRepairRecovery(TypedDict):
    environment: str
    machine: str | None
    pending: DeploymentIdentity | None
    unrecorded: list[str]
    resources: dict[str, RequestSettlement]



class StateRepairInput(TypedDict, closed=True):
    environment: str
    machine: NotRequired[str | None]



class StateRecord(TypedDict):
    basis: str
    revisions: list[Committed]
    pending: DeploymentIdentity | None
    applied: DeploymentIdentity | None
    objects: dict[str, str]
    records: dict[str, InspectionRecord]
    contents: WithheldSnapshot
    rotation: NotRequired[Rotated | None]



class StateMoveInput(TypedDict, closed=True):
    to: StateDestination



class StateInspectInput(TypedDict, closed=True):
    environment: str



class StateHistoryInput(TypedDict, closed=True):
    environment: str
    limit: NotRequired[int | None]



class StateHistory(TypedDict):
    environment: str
    revisions: list[Committed]


type StateDestination = Literal["local"] | Store



class StateAuthorityInput(TypedDict, closed=True):
    environment: str



class StateAdoptInput(TypedDict, closed=True):
    environment: str
    machine: str


type Start = Literal["boot", "login", "manual"] | str
"""When a daemon starts."""


type StandbysFailoverName = Literal["manual", "lossless"] | str



class StandbysFailoverMaxLag(TypedDict):
    """Let the controller promote the standby that has the most, unless it lacks more of the write-ahead log (WAL) than this, such as `16 MB`. The commits it lacks are lost. What the writer wrote after its last known position is lost too, and this size does not count it."""

    maxLag: str


type StandbysFailover = StandbysFailoverMaxLag | StandbysFailoverName
"""How a standby takes the place of a lost writer. None does before the former writer is certain to write no more."""



class Standbys(TypedDict):
    """PostgreSQL servers that repeat every change of the writer, the one server that apps write to. Each holds all of its data, on a machine of its own."""

    count: int
    """Number of standbys. The instance takes one machine more, for the writer."""
    synchronous: int
    """Standbys that must have a commit on disk before the app hears that it succeeded, up to `count`. Defaults to 0, where no commit waits and the last ones can be lost with the writer. From 1 on, losing the writer loses no such commit, but writes wait while fewer standbys answer. State fewer than `count`, so that one can fail without stopping them. (default: 0)"""
    failover: NotRequired[StandbysFailover | None]
    """How a standby takes the place of a lost writer. Defaults to `lossless` with `synchronous`, and to `manual` without it."""



class Standby(TypedDict):
    receiver: WalReceiverStatus | None
    is_disconnected: bool
    is_paused: bool
    replay_backlog_bytes: int | None
    replay_delay: float | None


type Stage = Literal["workload", "service-frontend", "service", "network"] | str



class SshIdentitySshCertificateFields(TypedDict):
    certificate: str
    """Contents of the OpenSSH user certificate file, usually named `-cert.pub`."""



class SshIdentitySshCertificate(TypedDict):
    """OpenSSH user certificate for the private key stored under the machine name."""

    sshCertificate: SshIdentitySshCertificateFields



class SshIdentitySshAgentFields(TypedDict):
    key: NotRequired[str | None]
    """OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent."""
    socket: NotRequired[str | None]
    """SSH agent socket path. Defaults to `SSH_AUTH_SOCK`."""



class SshIdentitySshAgent(TypedDict):
    """Authenticate through a local SSH agent."""

    sshAgent: SshIdentitySshAgentFields


type SshIdentity = SshIdentitySshAgent | SshIdentitySshCertificate
"""Alternative SSH credentials for signing in to the machine."""



class SshAlgorithms(TypedDict):
    """SSH algorithm preferences by category. Empty lists use the engine defaults."""

    keyExchange: list[str]
    """(default: [])"""
    hostKey: list[str]
    """(default: [])"""
    cipher: list[str]
    """(default: [])"""
    mac: list[str]
    """(default: [])"""
    compression: list[str]
    """(default: [])"""



class Ssh(TypedDict):
    """Existing machine reached over SSH. The login user must have passwordless sudo. By default, use the private key stored under the machine name."""

    host: str
    """Hostname or IP address of the SSH server."""
    port: NotRequired[int | None]
    """SSH port. Defaults to 22."""
    user: NotRequired[str | None]
    """SSH username. Defaults to `root`."""


type Spacing = Literal["linear", "logarithmic"] | str


type Software = OfferEngine | str



class SnapshotSurvey(TypedDict):
    managed: list[str]
    resources: list[SurveyedSnapshot]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]



class SnapshotRecord(TypedDict):
    instances: dict[str, RecordInstance]



class SnapshotEntrance(TypedDict):
    exposure: Exposure
    hostnames: list[str]
    connections: NotRequired[OpenConnections | None]
    unconnected: NotRequired[list[str]]
    withdrawal: NotRequired[EntranceWithdrawal | None]



class SnapshotCondition(TypedDict):
    awaiting: NotRequired[list[list[Data | AwaitedArchive]]]
    fences: NotRequired[dict[str, Fenced]]
    idleSince: NotRequired[str | None]
    updated: NotRequired[HostUpdate | None]


type SlotStateName = Literal["active", "synced", "inactive"] | str



class SlotStateInvalid(TypedDict):
    invalid: str


type SlotState = SlotStateInvalid | SlotStateName


type SkipName = Literal["missed", "overlap"] | str


type Skip = SkipName | StopWithdrawal



class Silence(TypedDict):
    definition: str
    rule: str | None
    subject: dict[str, str]
    until: str
    created: str
    reason: str | None



class SignalRetention(TypedDict):
    metrics: SignalLimit
    """(default: {\"age\":\"168h\",\"backlog\":\"268435456\"})"""
    logs: SignalLimit
    """(default: {\"age\":\"168h\",\"backlog\":\"268435456\"})"""
    traces: SignalLimit
    """(default: {\"age\":\"168h\",\"backlog\":\"268435456\"})"""



class SignalLimit(TypedDict):
    age: str
    """Maximum age from receipt. (default: \"168h\")"""
    backlog: str
    """Maximum compressed bytes awaiting export per destination. Oldest deliveries drop first. (default: \"268435456\")"""
    size: NotRequired[str | None]
    """Maximum total compressed payload bytes. Omit to limit by age alone."""


type Side = Literal["above", "below"] | str



class SharedFilesystem(TypedDict):
    """Filesystem that several machines mount over NFS. State it as `storage` of a volume."""

    id: str
    source: FilesystemSource
    """Disk of this environment, directory of an NFS server outside it, or filesystem of a supplier."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""



class ShareCredentialsLoginFields(TypedDict):
    password: str



class ShareCredentialsLogin(TypedDict):
    login: ShareCredentialsLoginFields



class ShareCredentialsKeyFields(TypedDict):
    id: str
    secret: str



class ShareCredentialsKey(TypedDict):
    key: ShareCredentialsKeyFields


type ShareCredentials = ShareCredentialsLogin | ShareCredentialsKey


type Severity = Literal["info", "warning", "error", "critical"] | str



class SettlementUnavailable(TypedDict):
    unavailable: str



class SettlementReasonUnretired(TypedDict):
    unretired: str



class SettlementReasonUnrecorded(TypedDict):
    unrecorded: str | None



class SettlementReasonUnnamed(TypedDict):
    unnamed: str



class SettlementReasonStored(TypedDict):
    stored: str



class SettlementReasonStated(TypedDict):
    stated: str



class SettlementReasonShared(TypedDict):
    shared: str



class SettlementReasonRestoring(TypedDict):
    restoring: list[str | Retention]



class SettlementReasonProtected(TypedDict):
    protected: str


type SettlementReasonName = Literal["declared", "session", "ingress", "ingress-owner", "recovery", "transition", "unidentified", "auto-remove", "vanished", "undeclared", "ordered"] | str



class SettlementReasonMoving(TypedDict):
    moving: list[str]



class SettlementReasonHolding(TypedDict):
    holding: list[str]



class SettlementReasonGrantedFields(TypedDict):
    object: str
    users: list[str]



class SettlementReasonGranted(TypedDict):
    granted: SettlementReasonGrantedFields



class SettlementReasonData(TypedDict):
    data: list[str]



class SettlementReasonCrossed(TypedDict):
    crossed: list[str]



class SettlementReasonAttached(TypedDict):
    attached: list[str]



class SettlementReasonArchivedFields(TypedDict):
    store: str
    prefix: str



class SettlementReasonArchived(TypedDict):
    archived: SettlementReasonArchivedFields


type SettlementReason = SettlementReasonData | SettlementReasonStored | SettlementReasonUnrecorded | SettlementReasonAttached | SettlementReasonShared | SettlementReasonArchived | SettlementReasonProtected | SettlementReasonGranted | SettlementReasonRestoring | SettlementReasonHolding | SettlementReasonCrossed | SettlementReasonMoving | SettlementReasonUnretired | SettlementReasonUnnamed | SettlementReasonStated | SettlementReasonName


type SettlementName = Literal["removed", "absent", "forgotten", "released", "emptied"] | str



class SettlementKept(TypedDict):
    kept: SettlementReason


type Settlement = SettlementKept | SettlementUnavailable | SettlementName



class SettingChanges(TypedDict):
    reload: list[str]
    restart: list[str]
    reconnect: list[str]
    loaded: bool
    """(default: false)"""
    afterReplay: NotRequired[list[str]]


type SessionState = Literal["starting", "active", "idle", "idle in transaction", "idle in transaction (aborted)", "fastpath function call", "disabled", "unknown"] | str



class ServingPublished(TypedDict):
    port: int
    host: str
    url: str | None



class ServiceStatus(TypedDict):
    process: ProcessState
    active: ActiveState | None
    enabled: bool | None
    restarts: int | None
    finished: bool
    needs_reload: bool
    masked: bool
    fragment: str | None
    drop_ins: list[str]
    exited_at: NotRequired[str | None]
    last: NotRequired[str | None]
    memory_bytes: NotRequired[int | None]
    next: NotRequired[str | None]
    result: NotRequired[UnitResult | None]
    since: NotRequired[str | None]



class ServiceSharePrefix(TypedDict):
    owner: str
    name: str
    replicas: int
    kind: Literal["prefix"]
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""



class ServiceShareIdentity(TypedDict):
    """Identity provider registration for an app."""

    owner: str
    name: str
    replicas: int
    kind: Literal["identity"]
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    callback: NotRequired[str | None]
    """Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""


type ServiceShareDatabaseSettingsValue = str | int | bool



class ServiceShareDatabase(TypedDict):
    owner: str
    name: str
    replicas: int
    kind: Literal["database"]
    extensions: list[Extension]
    settings: dict[str, ServiceShareDatabaseSettingsValue]
    structure: Structure | None
    limits: PostgresLimits
    messages: list[MessageBinding]
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""



class ServiceShareBucket(TypedDict):
    owner: str
    name: str
    replicas: int
    kind: Literal["bucket"]
    public: bool
    expire: str | None
    lock: bool
    origins: list[str]
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""


type ServiceShare = ServiceShareDatabase | ServiceShareBucket | ServiceSharePrefix | ServiceShareIdentity


type ServiceReload = Literal["notify"] | Reload
"""How a daemon takes up a changed file while it runs."""



class ServiceLevelObjective(TypedDict):
    name: str
    target: float
    window: TelemetryRetentionDuration
    interval: TelemetryRetentionDuration


type ServiceKindName = Literal["queue", "process", "reverse-proxy"] | str


type ServiceKind = ServiceKindName | ResourceKind



class ServiceId(TypedDict):
    name: str
    scope: DaemonInstanceScope


type ServiceEngine = Literal["postgres", "valkey", "redis", "seaweedfs", "rustfs", "traefik", "zitadel", "cloudflared"] | str



class ServerSurvey(TypedDict):
    managed: list[str]
    resources: list[SurveyedServer]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]


type ServerRole = Literal["primary", "replica", "unknown"] | str



class ServerRemoval(TypedDict):
    provider: Provider
    id: str
    immutable_id: str
    storage: StorageDisposition
    volumes: list[str]
    allocation: Allocation | None



class ServerRecovery(TypedDict):
    target: RecoveryTarget
    timeline: int
    reaches: str
    backup: BaseBackup



class ServerBranch(TypedDict):
    environment: str
    offering: HostedService
    major: int
    archive: ObjectReference
    archives: dict[str, BranchedArchive]
    expires: str
    longest: NotRequired[str | None]



class ServerArchive(TypedDict):
    instance: str
    intervals: list[RecoverableInterval]
    problems: NotRequired[list[str]]


type ServerAdmissionName = Literal["everyone", "defaultSecurityGroup"] | str



class ServerAdmissionListedFields(TypedDict):
    sources: list[FirewallSource]
    awaited: list[str]
    removed: list[FirewallSource]
    adopts: bool



class ServerAdmissionListed(TypedDict):
    listed: ServerAdmissionListedFields


type ServerAdmission = ServerAdmissionListed | ServerAdmissionName



class Server(TypedDict):
    engine: Software
    version: str | None
    capacity: CopyOrderCapacity | None
    state: str | None
    role: ServerRole
    network: CopyOrderNetwork | None
    sources: list[FirewallSource] | None
    endpoints: list[Endpoint]
    administrator: NotRequired[AdministratorLogin | None]
    createdAt: NotRequired[str | None]
    expiresAt: NotRequired[str | None]
    parent: NotRequired[str | None]
    retention: NotRequired[str | None]
    zone: NotRequired[str | None]


type SelfHostedService = Literal["redis", "rustfs"] | str
"""Self-hosted service implementation that replaces the default for its category."""



class SelectorResource(TypedDict):
    resource: str



class SelectorDatabase(TypedDict):
    database: Database


type Selector = SelectorDatabase | SelectorResource



class SelectionObsoleteFields(TypedDict):
    data: list[str]



class SelectionObsolete(TypedDict):
    obsolete: SelectionObsoleteFields


type Selection = SelectionObsolete | Literal["workloads"]



class SelectedArchiveContinuous(TypedDict):
    data: Data
    kind: Literal["continuous"]
    until: str
    timeline: int
    baseBackup: str



class SelectedArchiveArchive(TypedDict):
    data: Data
    kind: Literal["archive"]
    archive: str
    taken: str


type SelectedArchive = SelectedArchiveContinuous | SelectedArchiveArchive



class SecretSources(TypedDict):
    """Independent sources for application values and for the credentials of suppliers, state and exchange. Omitted environment fields inherit the backend's choice."""

    application: NotRequired[SecretSource | None]
    """Program settings, build inputs, telemetry headers and alert destinations."""
    exchange: NotRequired[SecretSource | None]
    """Credentials of the store in `exchange`. Omit to use those of `state`."""
    state: NotRequired[SecretSource | None]
    """State store credentials and the `ZIRBANA_ROOT_KEY` identity."""
    suppliers: NotRequired[SecretSource | None]
    """Machine keys, cloud and registry logins, archive and deletion credentials."""



class SecretSourceSealedFileFields(TypedDict):
    file: str
    identity: SealedFileIdentity



class SecretSourceSealedFile(TypedDict):
    """An age file relative to the project folder, holding a JSON object of string values."""

    sealedFile: SecretSourceSealedFileFields



class SecretSourceOpenBaoFields(TypedDict):
    endpoint: str
    mount: str
    path: str
    namespace: NotRequired[str | None]
    """Namespace containing the mount."""
    token: NotRequired[str | None]
    """Variable holding the OpenBao token. Omit to read `BAO_TOKEN`."""
    version: NotRequired[int | None]
    """Version number. Omit to read the current entry."""



class SecretSourceOpenBao(TypedDict):
    """An OpenBao KV v2 entry holding string values."""

    openBao: SecretSourceOpenBaoFields



class SecretSourceGoogleSecretManagerFields(TypedDict):
    secret: str
    """Full secret resource name, such as projects/my-project/secrets/application."""
    credential: NotRequired[str | None]
    """Credential variable prefix. Omit to allow Google Application Default Credentials."""
    endpoint: NotRequired[str | None]
    """API endpoint for a regional secret. Omit to use the global endpoint."""
    version: NotRequired[str | None]
    """Version number or alias. Omit to read latest."""


SecretSourceGoogleSecretManager = TypedDict("SecretSourceGoogleSecretManager", {
    "google.secretManager": SecretSourceGoogleSecretManagerFields,
})
"""A Google Secret Manager version holding a JSON object of string values."""


SecretSourceEnvironmentSecretsFields = TypedDict("SecretSourceEnvironmentSecretsFields", {})



class SecretSourceEnvironmentSecrets(TypedDict):
    """Read from the engine's process environment. Supplier and state clients can also use the machine's cloud identity."""

    environmentSecrets: SecretSourceEnvironmentSecretsFields



class SecretSourceDopplerProjectFields(TypedDict):
    project: str
    config: str
    token: NotRequired[str | None]
    """Variable holding the Doppler token. Omit to read `DOPPLER_TOKEN`."""


SecretSourceDopplerProject = TypedDict("SecretSourceDopplerProject", {
    "doppler.project": SecretSourceDopplerProjectFields,
})
"""Secret values of an existing Doppler project and config."""



class SecretSourceAzureKeyVaultFields(TypedDict):
    vault: str
    secret: str
    credential: NotRequired[str | None]
    """Credential variable prefix. Omit to allow the machine's Azure identity."""
    version: NotRequired[str | None]
    """Version identifier. Omit to read the current version."""


SecretSourceAzureKeyVault = TypedDict("SecretSourceAzureKeyVault", {
    "azure.keyVault": SecretSourceAzureKeyVaultFields,
})
"""An Azure Key Vault secret holding a JSON object of string values."""



class SecretSourceAwsSecretsManagerFields(TypedDict):
    secret: str
    """Secret name or ARN."""
    credential: NotRequired[str | None]
    """Credential variable prefix. Omit to allow the machine's AWS identity."""
    region: NotRequired[str | None]
    """AWS region. Omit to use the region of the active AWS configuration."""
    stage: NotRequired[str | None]
    """Version stage. Omit to read AWSCURRENT."""


SecretSourceAwsSecretsManager = TypedDict("SecretSourceAwsSecretsManager", {
    "aws.secretsManager": SecretSourceAwsSecretsManagerFields,
})
"""An AWS Secrets Manager secret holding a JSON object of string values."""


type SecretSource = SecretSourceEnvironmentSecrets | SecretSourceSealedFile | SecretSourceDopplerProject | SecretSourceAwsSecretsManager | SecretSourceGoogleSecretManager | SecretSourceAzureKeyVault | SecretSourceOpenBao
"""Existing source of named secret values. The definition holds locations and credential variable names."""



class Secret(TypedDict):
    name: NotRequired[str | None]
    """Name of the entry. Omit it in an app setting to read the variable scoped to the app and its key, or in a build secret to read the entry with the name of that secret."""


type SearchInterruption = Literal["time", "nodes"] | str



class SealedFileIdentityFile(TypedDict):
    file: str
    """Identity file relative to the engine user's home directory."""


type SealedFileIdentity = SealedFileIdentityFile | str
"""Location of the age post-quantum identity that opens the sealed file."""



class Scrape(TypedDict):
    """An application or service endpoint that publishes Prometheus metrics in this environment."""

    endpoint: str
    """Exact HTTP or HTTPS metrics endpoint, including its path."""
    service: str
    """Service name in the captured metrics, and any name for a service outside this environment. Use an app's own name to read its metrics beside its containers."""
    instance: NotRequired[str | None]
    """Stable name for this endpoint within the service. Defaults to its host, port and path."""
    maximum: NotRequired[str | None]
    """Maximum response size to ingest from this endpoint. Defaults to 16 MiB."""
    timeout: NotRequired[str | None]
    """Time allowed for one scrape before recording the endpoint as unavailable. Defaults to the backend's `timeout`, then to one minute."""



class SchemaConflictIncompatible(TypedDict):
    incompatible: list[str]


type SchemaConflict = SchemaConflictIncompatible | Literal["unrecorded"]


type SchemaAuthority = Literal["read", "reconcile"] | str



class Schema(TypedDict):
    owner: str
    digest: str
    instance: NotRequired[str | None]



class Schedule(TypedDict):
    """A calendar command, with rules for runs missed during downtime and runs due while another is still active."""

    cron: str
    """Five-field cron expression with an optional time zone, such as `0 2 * * * [Europe/Vienna]`. The default zone is UTC."""
    missed: MissedTimes
    """Run the newest missed time, all missed times, or skip missed times. (default: \"newest\")"""
    overlap: Overlap
    """Skip a run when another is active, wait for the earlier one, or allow both to run. (default: \"skip\")"""



class ScalingCauseTarget(TypedDict):
    target: ScalingCauseScalingTarget



class ScalingCauseScalingTargetRequests(TypedDict):
    """Requests per second that a copy gets."""

    requests: float



class ScalingCauseScalingTargetQueueAge(TypedDict):
    """Age that the oldest job ready for the program may reach."""

    queueAge: TelemetryRetentionDuration



class ScalingCauseScalingTargetMemory(TypedDict):
    """Part of its memory limit that a copy uses, at most 0.9."""

    memory: float



class ScalingCauseScalingTargetCpu(TypedDict):
    """Part of its CPU limit that a copy uses, at most 0.9."""

    cpu: float


type ScalingCauseScalingTarget = ScalingCauseScalingTargetCpu | ScalingCauseScalingTargetMemory | ScalingCauseScalingTargetRequests | ScalingCauseScalingTargetQueueAge
"""Use of the copies of a program, and the value to keep it at."""


type ScalingCause = ScalingCauseTarget | Literal["declared"]



class SavedPlan(TypedDict):
    saved: InspectionHolder
    revision: OriginRevision
    fingerprint: str
    basis: Basis
    images: NotRequired[dict[str, PlannedImage]]
    releases: NotRequired[list[str]]



class SampleServerSample(TypedDict):
    time: str
    version: int
    max_connections: int
    reserved_connections: int
    backends: list[BackendCount]
    exhausted_roles: dict[str, int]
    oldest: Oldest | None
    oldest_lock_wait: LockWait | None
    prepared_transactions: list[PreparedTransaction]
    wal_senders: list[WalSender]
    standby: Standby | None
    replication_slots: list[ReplicationSlot]
    maintenance: list[str]
    pending_restart: list[str]
    databases: dict[str, DatabaseActivity]
    checksums: Checksums | None
    locks: dict[str, LockActivity]
    checkpoints: Checkpoints
    wal: WalActivity
    archiver: ArchiverActivity | None



class S3Compatible(TypedDict):
    bucket: str
    endpoint: str
    """URL of the S3 API without the bucket, such as `https://fra1.digitaloceanspaces.com`."""
    region: str
    """Region that signs the requests, as the store documents it."""
    credential: NotRequired[str | None]
    """Credential variable prefix for the S3-compatible store."""



class RunStateSucceeded(TypedDict):
    state: Literal["succeeded"]
    result: ApplyReport



class RunStateRunning(TypedDict):
    state: Literal["running"]
    worker: str
    attempt: int



class RunStateQueued(TypedDict):
    state: Literal["queued"]



class RunStateFailed(TypedDict):
    state: Literal["failed"]
    failure: Failure[ApplyReport]



class RunStateCancelling(TypedDict):
    state: Literal["cancelling"]



class RunStateCancelled(TypedDict):
    state: Literal["cancelled"]
    failure: Failure[ApplyReport] | None


type RunState = RunStateRunning | RunStateSucceeded | RunStateFailed | RunStateCancelled | RunStateQueued | RunStateCancelling



class RunResumeInput(TypedDict, closed=True):
    id: str
    after: NotRequired[int | None]
    environment: NotRequired[str]



class RunReport(TypedDict):
    environment: str
    id: str
    status: RunState
    updatedAt: str
    supersedes: str | None
    cursor: int
    end: int | None
    events: list[RunEvent]



class RunHandle(TypedDict):
    environment: str
    id: str



class RunFollowInput(TypedDict, closed=True):
    id: str
    after: NotRequired[int | None]
    environment: NotRequired[str]



class RunEvent(TypedDict):
    attempt: int
    sequence: int
    at: str
    address: str
    phase: ProgressPhase



class RunCancelInput(TypedDict, closed=True):
    id: str
    after: NotRequired[int | None]
    environment: NotRequired[str]


type Run = Literal["continuous", "manual"] | str


type RouteVisibility = Literal["public", "private"] | str



class RouteTableRoute(TypedDict):
    destination: str
    id: str
    nextHop: NextHop | None
    owned: bool
    ready: bool



class RouteTable(TypedDict):
    network: str
    subnets: list[str]
    routes: list[RouteTableRoute]
    inherited: list[RouteTableRoute]



class RouteStatistics(TypedDict):
    namespace: str | None
    environment: str | None
    service: str | None
    kind: str
    route: str | None
    method: str | None
    latency: Latency | None
    baseline: Latency | None
    checkout: NotRequired[str | None]
    container: NotRequired[str | None]
    deployment: NotRequired[str | None]
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    process: NotRequired[str | None]
    session: NotRequired[str | None]
    version: NotRequired[str | None]



class RouteAttachment(TypedDict):
    range: str
    address: NotRequired[str | None]



class Rotation(TypedDict):
    cluster: str
    applied: bool



class Rotated(TypedDict):
    environment: str
    id: str
    phase: PlanPhase
    addresses: list[str]
    apps: list[str]
    workloads: list[str]
    consumers: dict[str, list[str]]
    unrenewed: list[str]
    unsupported: dict[str, str]



class RotateReportRotated(TypedDict):
    kind: Literal["rotated"]
    value: Rotated



class RotateReportPlan(TypedDict):
    kind: Literal["plan"]
    value: RotatePlan


type RotateReport = RotateReportPlan | RotateReportRotated



class RotatePlan(TypedDict):
    environment: str
    id: str | None
    phase: PlanPhase
    addresses: list[str]
    programs: dict[str, PlanInterruption]
    machines: list[str]
    pending: list[PendingWork]
    unsupported: dict[str, str]
    retained: list[str]
    refusals: dict[str, str]



class RotateInput(TypedDict, closed=True):
    environment: str
    addresses: NotRequired[list[str]]
    """(default: [])"""
    apply: NotRequired[bool]
    """(default: false)"""
    id: NotRequired[str | None]
    interrupt: NotRequired[bool]
    """(default: false)"""
    withdraw: NotRequired[bool]
    """(default: false)"""



class RolloutCauseRequested(TypedDict):
    requested: str



class RolloutCauseFailed(TypedDict):
    failed: str



class RolloutCauseExceeded(TypedDict):
    exceeded: list[VerdictMeasure]


type RolloutCause = RolloutCauseExceeded | RolloutCauseFailed | RolloutCauseRequested
"""Why the former version returns."""



class RollbackInput(TypedDict, closed=True):
    environment: str
    out: NotRequired[str | None]
    to: NotRequired[str | None]



class RollbackBlocked(TypedDict):
    blocked: list[str]


type Rollback = RollbackBlocked | Literal["possible"]
"""Whether the former version can serve again, and what prevents it."""


type RewrittenWithheld = Store | None



class RewrittenShared(TypedDict):
    backend: str
    completed: list[Partition]
    remaining: list[Partition]
    readers: str


_RewrittenMoved = TypedDict("_RewrittenMoved", {
    "from": RewrittenWithheld,
})


class RewrittenMoved(_RewrittenMoved):
    backend: str
    completed: list[Partition]
    remaining: list[Partition]
    to: RewrittenWithheld


type Rewritten = RewrittenMoved | RewrittenShared



class RevocationReport(TypedDict):
    environment: str
    object: str
    consumer: str
    outcome: Revocation
    programs: dict[str, ProgramUse]
    isOffered: bool
    isStopped: bool


type Revocation = Literal["planned", "ended", "ending", "withdrawing", "withdrawn"] | str



class ReviewedRelease(TypedDict):
    fingerprint: str
    scope: BasisScope



class Returned(TypedDict):
    release: str
    at: str
    reason: str



class Retry(TypedDict):
    tries: int
    after: str



class RetirementOutcome(TypedDict):
    target: Target
    settlement: Settlement



class Retirement(TypedDict):
    backend: str
    environment: str
    selection: Selection
    basis: Basis
    engines: dict[str, str]
    changes: Graph
    withdrawals: dict[str, list[str]]
    yielding: dict[str, list[str]]
    removals: Removals
    outcomes: list[RetirementOutcome]



class RetireMachine(TypedDict):
    """Server to remove from its provider account, declared where its machine was."""

    machine: str
    capacity: MachinePoolCapacity
    """Account and location of the server to retire. At Hostinger, its renewal ends and it runs until its paid term is over."""
    providerId: str
    """Provider-assigned ID of the server to retire. The environment must already manage it."""
    storage: StorageDisposition
    """What becomes of its disks. DigitalOcean, Hostinger and Incus delete the root disk with the server, so state `delete` there. (default: \"retain\")"""


type RetentionName = Literal["source", "restoring", "lost"] | str



class RetentionFormer(TypedDict):
    former: str


type Retention = RetentionFormer | RetentionName



class RetainedArchive(TypedDict):
    subject: Subject
    id: str
    captured: str
    expiry: Expiry
    bytes: int
    sha256: str
    hold: Hold | None
    description: JsonValue
    need: Need
    version: NotRequired[str | None]



class Resumed(TypedDict):
    environment: str
    rollback: str | None


ResultOfOutputsOrStringOk = TypedDict("ResultOfOutputsOrStringOk", {
    "Ok": "Outputs",
})


ResultOfOutputsOrStringErr = TypedDict("ResultOfOutputsOrStringErr", {
    "Err": str,
})


type ResultOfOutputsOrString = ResultOfOutputsOrStringOk | ResultOfOutputsOrStringErr



class RestrictionUnlistedFields(TypedDict):
    major: int



class RestrictionUnlisted(TypedDict):
    unlisted: RestrictionUnlistedFields



class RestrictionRestrictedFields(TypedDict):
    reason: str



class RestrictionRestricted(TypedDict):
    restricted: RestrictionRestrictedFields



class RestrictionOutdatedFields(TypedDict):
    major: int
    oldest: int



class RestrictionOutdated(TypedDict):
    outdated: RestrictionOutdatedFields


type Restriction = RestrictionUnlisted | RestrictionOutdated | RestrictionRestricted | Literal["unversioned"]



class RestoredWithdrawn(TypedDict):
    kind: Literal["withdrawn"]
    instance: str
    server: str
    applied: NotRequired[ApplyApplied | None]
    unstarted: NotRequired[list[Failure[None]]]



class RestoredServerOrder(TypedDict):
    offering: HostedService
    copy: CopyOrder
    region: NotRequired[str | None]
    unsent: NotRequired[list[str]]



class RestoredServer(TypedDict):
    kind: Literal["server"]
    id: str
    backend: str
    environment: str
    instance: str
    machine: str
    owners: list[str]
    successor: JsonValue
    keepUntil: str
    end: RecoveryEnd
    isServing: bool
    formerDirectory: str
    logins: RecoveredLogins
    applied: NotRequired[ApplyApplied | None]
    unsent: NotRequired[list[str]]
    unstarted: NotRequired[list[Failure[None]]]



class RestoredHosted(TypedDict):
    kind: Literal["hosted"]
    instance: str
    server: ObjectReference
    former: ObjectReference
    applied: NotRequired[ApplyApplied | None]
    returnedDatabases: NotRequired[list[str]]
    unstarted: NotRequired[list[Failure[None]]]



class RestoredData(TypedDict):
    kind: Literal["data"]
    id: str
    backend: str
    environment: str
    store: Store
    scope: RestoreScope
    keepUntil: str
    entries: list[Entry]
    outcomes: list[WithdrawnData]
    retained: list[FormerDatabase]
    applied: NotRequired[ApplyApplied | None]
    reached: NotRequired[dict[str, RecoveryEnd]]
    unrelayed: NotRequired[list[Database]]
    unsent: NotRequired[list[str]]
    unstarted: NotRequired[list[Failure[None]]]
    verified: NotRequired[dict[str, VerifiedRestore]]
    withdrawn: NotRequired[str | None]


type Restored = RestoredServer | RestoredData | RestoredHosted | RestoredWithdrawn



class RestoreWithdrawal(TypedDict):
    id: str
    backend: str
    environment: str
    remains: Remains



class RestoreSourceContinuous(TypedDict):
    kind: Literal["continuous"]
    recovery: ServerRecovery
    machine: str



class RestoreSourceArchive(TypedDict):
    kind: Literal["archive"]
    archive: Archive
    on: str


type RestoreSource = RestoreSourceArchive | RestoreSourceContinuous



class RestoreServer(TypedDict):
    kind: Literal["server"]
    id: str
    backend: str
    environment: str
    instance: str
    machine: str
    owners: list[str]
    successor: JsonValue
    keepUntil: str
    unsent: NotRequired[list[str]]



class RestoreScopeServer(TypedDict):
    server: str



class RestoreScopeSelected(TypedDict):
    selected: Selector


type RestoreScopeName = Literal["databases", "machineRecovery"] | str


type RestoreScope = RestoreScopeSelected | RestoreScopeServer | RestoreScopeName



class RestoreReportWithdrawal(TypedDict):
    kind: Literal["withdrawal"]
    value: RestoreWithdrawal



class RestoreReportPlan(TypedDict):
    kind: Literal["plan"]
    value: Restore



class RestoreReportHostedBackups(TypedDict):
    kind: Literal["hostedBackups"]
    value: Restorable


type RestoreReport = RestoreReportPlan | RestoreReportWithdrawal | RestoreReportHostedBackups


type RestoreOutcome = Literal["restored", "undone", "lost", "undecided", "unreached"] | str



class RestoreHosted(TypedDict):
    kind: Literal["hosted"]
    backend: str
    environment: str
    instance: str
    address: str
    provider: Provider
    order: RestoredServerOrder
    databases: list[str]
    borrowers: NotRequired[list[str]]



class RestoreData(TypedDict):
    kind: Literal["data"]
    id: str
    backend: str
    environment: str
    store: Store
    scope: RestoreScope
    keepUntil: str
    entries: list[Entry]
    unsent: NotRequired[list[str]]



class RestoreConditions(TypedDict):
    provider: Provider
    add: Enforcement | None
    replace: Enforcement | None
    remove: Enforcement | None
    etagOmissions: list[ObjectProperty]


type Restore = RestoreServer | RestoreData | RestoreHosted



class Restoration(TypedDict):
    id: str
    system: int
    database: str
    former: int
    limit: int
    stage: None



class Restorable(TypedDict):
    instance: str
    provider: Provider
    server: str
    backups: list[Backup]


type Restart = Literal["never", "on-failure", "always"] | str
"""Restart policy after a daemon exits."""



class ResourceOptions(TypedDict):
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""



class ResourceOfferEstimate(TypedDict):
    prices: list[Price]
    """Prices of the parts, which add up."""
    priceGaps: NotRequired[list[OfferingGap]]
    """Parts without a price: those no list states, and those of a list that could not be read."""



class ResourceOffer(TypedDict):
    database: NotRequired[Offer | None]
    price: NotRequired[ResourceOfferEstimate | None]
    quotas: NotRequired[list[Quota] | None]
    unread: NotRequired[str | None]


type ResourceKind = Literal["postgres", "bucket", "cache", "kv", "stream", "identity"] | str
"""Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category."""



class ResourceKeyPartSubnet(TypedDict):
    subnet: str



class ResourceKeyPartRouteTable(TypedDict):
    routeTable: str



class ResourceKeyPartPeering(TypedDict):
    peering: str



class ResourceKeyPartNatGateway(TypedDict):
    natGateway: str


type ResourceKeyPartName = Literal["network", "firewall", "ingress"] | str



class ResourceKeyPartIpForwarding(TypedDict):
    ipForwarding: str


type ResourceKeyPart = ResourceKeyPartSubnet | ResourceKeyPartNatGateway | ResourceKeyPartPeering | ResourceKeyPartIpForwarding | ResourceKeyPartRouteTable | ResourceKeyPartName



class ResourceKey(TypedDict):
    part: ResourceKeyPart
    network: str



class ReservedAddress(TypedDict):
    """Public address that outlives its machine."""

    id: str
    on: str
    """Machine to assign the address to. It also selects the provider account and location."""
    family: AddressFamily
    """Address family of a new address. Defaults to IPv4. (default: \"ipv4\")"""
    detached: bool
    """Reserve the address in the machine's location without assigning it. (default: false)"""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str | None]
    """Credential variable prefix for a detached address. Omit to use the account selected by `on`, which an attached address always does."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    interface: NotRequired[str | None]
    """Provider network interface ID. Specify it when the machine has no unique primary interface."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    resourceGroup: NotRequired[str | None]
    """Azure resource group for the public address. Omit elsewhere."""



class Reservation(TypedDict):
    id: str
    account: str
    zone: str
    available: int
    observed: str



class RequiredSpace(TypedDict):
    bytes: int
    available: NotRequired[int | None]



class RequestWithdrawalRequested(TypedDict):
    requested: str


type RequestWithdrawal = RequestWithdrawalRequested | Literal["superseded"]


type RequestSource = Literal["proxy", "app", "spans"] | str



class RequestSettlementWaitingFields(TypedDict):
    since: str
    reason: str



class RequestSettlementWaiting(TypedDict):
    waiting: RequestSettlementWaitingFields



class RequestSettlementSettledFields(TypedDict):
    object: str | None



class RequestSettlementSettled(TypedDict):
    settled: RequestSettlementSettledFields



class RequestSettlementOpenFields(TypedDict):
    reason: str



class RequestSettlementOpen(TypedDict):
    open: RequestSettlementOpenFields



class RequestSettlementClosedFields(TypedDict):
    reason: str
    left: str | None
    risk: str | None



class RequestSettlementClosed(TypedDict):
    closed: RequestSettlementClosedFields


type RequestSettlement = RequestSettlementSettled | RequestSettlementClosed | RequestSettlementWaiting | RequestSettlementOpen



class RequestPeriod(TypedDict):
    through: str
    counted_after: str
    outcomes: RequestOutcomes
    latencies: Histogram



class RequestOutcomes(TypedDict):
    succeeded: int
    failed: int
    unknown: int



class RequestOutcome(TypedDict):
    at: str
    result: ResultOfOutputsOrString



class RepositoryReport(TypedDict):
    repository: str
    needed: dict[str, list[ImageNeed]]
    absent: list[str]
    """Needed images that the registry does not have"""
    unneeded: dict[str, list[str]]
    """Images that nothing needs, with their tags"""
    removed: list[str]
    foreign: int
    """How many images stay as the backend did not make them"""
    listsUntagged: bool
    failure: Failure[None] | None



class ReportUnread(TypedDict):
    reason: str
    address: NotRequired[str | None]



class ReportSummary(TypedDict):
    environment: str
    production: str
    template: str
    pull: int
    repository: int
    revision: str
    expires: str
    phase: SummaryPhase
    urls: list[str]



class ReportBilling(TypedDict):
    dates: RangeOfString
    accounts: list[BillingAccount]
    unread: list[str]



class ReplicationSlot(TypedDict):
    name: str
    state: SlotState
    inactive_duration: float | None
    retained_wal_bytes: int | None
    safe_wal_bytes: int | None



class ReplicationFailover(TypedDict):
    former: str
    divergence: str
    loss: LostCommits
    evidence: Evidence
    at: str



class Replication(TypedDict):
    writer: str
    system: int
    timeline: int
    failovers: NotRequired[list[ReplicationFailover]]
    quorum: NotRequired[Quorum | None]



class ReplicasMember(TypedDict):
    release: str
    settings: str
    on: str
    since: str
    copies: MemberCopies
    drain: str
    service: MemberService
    addresses: NotRequired[list[str] | None]
    fits: NotRequired[list[str]]
    id: NotRequired[str | None]
    ports: NotRequired[dict[str, int]]
    retry: NotRequired[Retry | None]
    volumes: NotRequired[dict[str, VolumeSource]]



class Replica(TypedDict):
    owner: str
    number: NotRequired[int | None]
    target: NotRequired[str | None]


type Replay = Literal["queued", "unavailable", "key_in_use"] | str


type ReplacementCause = Literal["drain", "replacement", "resize", "retirement", "return", "update"] | str



class Repetition(TypedDict):
    backend: str
    environment: str
    task: str
    request: str
    moves: dict[str, str]
    last: TaskRun
    output: NotRequired[str | None]



class RepeatInput(TypedDict, closed=True):
    task: str
    environment: str
    out: NotRequired[str | None]


_RenewalWindow = TypedDict("_RenewalWindow", {
    "from": str,
})


class RenewalWindow(_RenewalWindow):
    until: str


type Renames = dict[str, Renamed]



class RenamedConverted(TypedDict):
    to: str
    up: str
    down: str


type Renamed = RenamedConverted | str



class RemovedCopy(TypedDict):
    server: str
    source: str
    copy: str
    copying: Copying
    data: Cutoff



class RemovalsForgottenMachine(TypedDict):
    machine: str



class RemovalsForgottenCluster(TypedDict):
    cluster: list[str]


type RemovalsForgotten = RemovalsForgottenMachine | RemovalsForgottenCluster | Literal["namespace"]



class Removals(TypedDict):
    docker: list[DockerRemoval]
    programs: list[ProgramRemoval]
    resources: dict[str, Effect]



class Removal(TypedDict):
    backend: str
    environment: str
    store: Store
    source: ArchivedSource
    subject: Subject
    archive: str
    bytes: int | None
    digest: str | None
    captured: str | None



class RemedyRelocationFields(TypedDict):
    cluster: str



class RemedyRelocation(TypedDict):
    relocation: RemedyRelocationFields



class RemedyMembershipFields(TypedDict):
    mesh: str



class RemedyMembership(TypedDict):
    membership: RemedyMembershipFields



class RemedyAgreementFields(TypedDict):
    producer: str



class RemedyAgreement(TypedDict):
    agreement: RemedyAgreementFields


type Remedy = RemedyMembership | RemedyAgreement | RemedyRelocation | Literal["declaration"]



class RemainsServer(TypedDict):
    kind: Literal["server"]
    instance: str
    machine: str
    keepsRecovered: bool



class RemainsHosted(TypedDict):
    kind: Literal["hosted"]
    instance: str
    point: Point
    source: str
    replacements: list[str]



class RemainsData(TypedDict):
    kind: Literal["data"]
    outcomes: list[WithdrawnData]


type Remains = RemainsHosted | RemainsServer | RemainsData



class ReloadSignal(TypedDict):
    """Signal for its main process. Nothing reports when the program has handled it, so a readiness check right after it can still see the old state."""

    signal: LifecycleSignal



class ReloadCommand(TypedDict):
    """Command that reloads it and fails when it cannot."""

    command: list[str]


type Reload = ReloadSignal | ReloadCommand
"""How a program takes up a changed file while it runs."""



class ReleaseStatusInput(TypedDict, closed=True):
    environment: str
    apps: NotRequired[list[str]]
    """(default: [])"""



class ReleaseStatistics(TypedDict):
    deployment: str | None
    latest: str | None
    latest_batch: int
    source: RequestSource | None
    periods: dict[str, RequestPeriod]
    restarts: dict[str, int]



class ReleaseResumeInput(TypedDict, closed=True):
    environment: str



class ReleaseLimits(TypedDict):
    """How much worse than its predecessor a release may run."""

    percentile: float
    """Percentile that `latency` limits. Defaults to 0.95. (default: 0.95)"""
    confidence: float
    """Probability with which a release that keeps the limits is never called worse. Defaults to 0.95. (default: 0.95)"""
    errors: NotRequired[float | None]
    """Share of failed requests above that of the predecessor, such as 0.01."""
    latency: NotRequired[float | None]
    """Rise of the latency percentile over that of the predecessor, such as 0.2 for a fifth. No limit below the width of the buckets that count latencies can be kept."""
    restarts: NotRequired[int | None]
    """Restarts of copies that were ready before."""



class ReleaseContinueInput(TypedDict, closed=True):
    environment: str
    app: str



class ReleaseAbortStatus(TypedDict):
    environment: str
    apps: dict[str, AppStatus]
    places: dict[str, list[CopyStatus]]
    unread: NotRequired[dict[str, Failure[None]]]



class ReleaseAbortInput(TypedDict, closed=True):
    environment: str
    app: str
    reason: NotRequired[str | None]


type Relation = Literal["runs", "needs", "configures", "serves", "uses", "calls", "references", "follows", "runs-on"] | str



class ReindexInput(TypedDict, closed=True):
    database: NotRequired[Database | None]
    environment: NotRequired[str]



class RehearsedVolume(TypedDict):
    kind: Literal["volume"]
    id: str
    files: int
    bytes: int
    uncovered: int



class RehearsedSnapshot(TypedDict):
    database: str
    captured: str
    system: int
    image: str
    settings: dict[str, str]
    excluded: NotRequired[list[ExcludedExtension]]



class RehearsedRecovered(TypedDict):
    kind: Literal["recovered"]
    end: RecoveryEnd



class RehearsedPostgres(TypedDict):
    kind: Literal["postgres"]
    source: RehearsedSnapshot
    restored: VerifiedRestore



class RehearsedKeyValue(TypedDict):
    kind: Literal["keyValue"]
    source: Dataset
    keys: int



class RehearsedBucket(TypedDict):
    kind: Literal["bucket"]
    objects: int
    bytes: int


type Rehearsed = RehearsedVolume | RehearsedPostgres | RehearsedKeyValue | RehearsedBucket | RehearsedRecovered



class Rehearsals(TypedDict):
    every: str
    """Time between rehearsal attempts for each archive subject."""
    freshFor: str
    """Time since the last successful rehearsal before the alert fires."""
    on: NotRequired[str | None]
    """Machine that runs disposable restorations. Defaults to the first shared store, or the first reachable machine in name order. Continuous archives are replayed on the disk of their own server."""
    within: NotRequired[str | None]
    """Maximum time for one rehearsal. Defaults to the interval between attempts."""



class Rehearsal(TypedDict):
    data: Data
    subject: Subject
    name: str
    instant: str
    took: str
    checked: Rehearsed
    machine: NotRequired[str | None]



class RegistryConnectionAuthority(TypedDict):
    """HTTPS with a certificate of the authority in this PEM file, stated by its content."""

    authority: str


type RegistryConnection = RegistryConnectionAuthority | Literal["http"]
"""How the engine, its builders and the Docker of each machine connect to an image registry."""



class RefusedStart(TypedDict):
    at: str
    reasons: dict[str, str]



class RefusedEngine(TypedDict):
    version: str
    since: str
    reason: str



class RefusedBatch(TypedDict):
    sequence: int
    signal: TelemetrySignal
    records: int
    reason: str



class RefusalUnsupported(TypedDict):
    unsupported: str



class RefusalState(TypedDict):
    state: str


type RefusalName = Literal["absent", "replaced", "foreign", "unproven"] | str



class RefusalInvalid(TypedDict):
    invalid: str


type Refusal = RefusalState | RefusalUnsupported | RefusalInvalid | RefusalName



class RecoveryTargetPosition(TypedDict):
    position: str



class RecoveryTargetInstantFields(TypedDict):
    at: str
    timeline: int | None



class RecoveryTargetInstant(TypedDict):
    instant: RecoveryTargetInstantFields


type RecoveryTarget = RecoveryTargetInstant | RecoveryTargetPosition | Literal["newest"]



class RecoveryEnd(TypedDict):
    timeline: int
    position: str
    committed: str | None
    reached: Reached



class RecoveredLogins(TypedDict):
    ended: list[str]
    passwordless: list[str]
    withheld: list[str]


_RecoverableInterval = TypedDict("_RecoverableInterval", {
    "from": str,
})


class RecoverableInterval(_RecoverableInterval):
    timeline: int
    until: str
    isCurrent: bool
    baseBackups: list[str]
    images: NotRequired[list[str]]



class RecordSetFields(TypedDict):
    name: str
    type: str
    values: list[str]
    proxied: NotRequired[bool]
    ttl: NotRequired[int | None]



class RecordRequest(TypedDict):
    id: str
    at: str
    release: str | None
    action: Action
    work: JsonValue
    inputs: dict[str, ObjectReference]
    dependencies: list[str]
    references: list[str]
    scope: str | None
    protected: bool
    basis: str | None
    receipt: str | None
    outcome: RequestOutcome | None
    has_ordered: NotRequired[bool]
    orders: NotRequired[list[JsonValue]]
    waiting: NotRequired[Waiting | None]
    withdrawal: NotRequired[RequestWithdrawal | None]


type RecordInstanceStartupValue = str | int | bool



class RecordInstance(TypedDict):
    secrets: dict[str, str]
    shares: dict[str, ShareCredentials]
    copies: NotRequired[dict[str, int]]
    cpus: NotRequired[float | None]
    members: NotRequired[dict[str, InstanceMember]]
    memory: NotRequired[str | None]
    ownership: NotRequired[Ownership | None]
    poolers: NotRequired[dict[str, Pooler]]
    startup: NotRequired[dict[str, RecordInstanceStartupValue]]



class RecipientDelivery(TypedDict):
    delivery: str
    queued: str
    state: DeliveryState
    at: str
    outcome: str | None
    notice: Notice | None
    attempts: int
    completedParts: int
    inDoubt: bool



class Recipient(TypedDict):
    receiver: str
    firing: RecipientDelivery
    recovery: RecipientDelivery | None



class ReceivedQueue(TypedDict):
    """Named queue as its receiver states it. Name, message, `keep` and options match those of the apps that send to it."""

    name: str
    """Name shared by sending and receiving apps."""
    keep: str
    """Time to keep a job after it completes or fails. Defaults to 7 days. Dead letters also wait for alert delivery or manual release. (default: \"168h\")"""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    message: NotRequired[Message | None]
    """Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""



class Receive(TypedDict):
    """Receiver for a named queue. Jobs run in the app's chosen PostgreSQL database."""

    queue: ReceivedQueue
    """Named queue this app receives from."""
    database: NotRequired[str | None]
    """The app's PostgreSQL request for processing jobs. State it when the app has more than one."""



class Rebuilt(TypedDict):
    databases: dict[str, OutdatedIndexes]



class Rebound(TypedDict):
    folder: str
    former: str
    docker: CheckoutDocker



class RebindInput(TypedDict, closed=True):
    engine: str
    folder: NotRequired[str | None]



class ReadyTcp(TypedDict):
    """Passes once a port accepts a connection."""

    tcp: int
    within: NotRequired[str]
    """Time to become ready after a start. Defaults to `1m`."""



class ReadyHttp(TypedDict):
    """Passes once an HTTP request answers."""

    http: str
    within: NotRequired[str]
    """Time to become ready after a start. Defaults to `1m`."""



class ReadyGrpc(TypedDict):
    """Passes once the gRPC health service of the server answers `SERVING`."""

    grpc: str
    within: NotRequired[str]
    """Time to become ready after a start. Defaults to `1m`."""



class ReadyExec(TypedDict):
    """Passes once a command exits with success."""

    exec: list[str]
    within: NotRequired[str]
    """Time to become ready after a start. Defaults to `1m`."""


type Ready = ReadyHttp | ReadyGrpc | ReadyTcp | ReadyExec
"""The workload is ready once the probe answers."""


type ReadingSource = Literal["certificate", "container", "containers", "daemon", "docker", "hosted-postgres", "host", "key-value", "liveness", "pgbouncer", "placements", "postgres", "postgres-archive", "postgres-sizes", "postgres-state", "prometheus", "queue", "route", "route-traffic", "services"] | str


type ReadingSampleServerSampleInfoValue = int | bool | str



class ReadingSampleServerSample(TypedDict):
    time: str
    info: dict[str, ReadingSampleServerSampleInfoValue]
    databases: dict[str, Keyspace]



class ReadingSamplePostgres(TypedDict):
    postgres: SampleServerSample



class ReadingSamplePooler(TypedDict):
    pooler: PoolerSample



class ReadingSampleMetrics(TypedDict):
    metrics: list[JsonValue]



class ReadingSampleListing(TypedDict):
    listing: int



class ReadingSampleKeyValue(TypedDict):
    keyValue: ReadingSampleServerSample



class ReadingSampleHost(TypedDict):
    host: HostSample



class ReadingSampleExposition(TypedDict):
    exposition: Batch



class ReadingSampleDatabases(TypedDict):
    databases: DatabaseSizes



class ReadingSampleContainer(TypedDict):
    container: ContainerUsage


type ReadingSample = ReadingSampleHost | ReadingSampleListing | ReadingSampleContainer | ReadingSamplePostgres | ReadingSampleDatabases | ReadingSamplePooler | ReadingSampleKeyValue | ReadingSampleExposition | ReadingSampleMetrics



class Readers(TypedDict):
    processes: list[str]
    containers: list[str]



class Reader(TypedDict):
    owner: str
    object: str


type Reached = Literal["target", "endOfWal"] | str


type RatePeriod = Literal["second", "hour", "day", "week", "month", "year"] | str
"""Period of an amount. A month has 730 hours, and a year has twelve months."""



class Rate(TypedDict):
    """What something costs over time."""

    amount: float
    """Amount in `currency`."""
    currency: str
    """Currency in which the supplier states its prices, such as `USD`."""
    per: RatePeriod
    monthly: NotRequired[float | None]
    """Amount for a whole month, where a cap makes it less than the hours add up to."""



class RangeOfString(TypedDict):
    start: str
    end: str



class QuoteListingMachine(TypedDict):
    machine: Offering



class QuoteListingDatabase(TypedDict):
    database: Offer



class QuoteListingAsset(TypedDict):
    asset: ResourceOfferEstimate


type QuoteListing = QuoteListingMachine | QuoteListingAsset | QuoteListingDatabase



class Quote(TypedDict):
    resources: list[str]
    product: str
    account: str | None
    evidence: EvidenceOfListing



class QuotaScope(TypedDict):
    provider: Provider
    account: str
    region: str | None



class Quota(TypedDict):
    scope: QuotaScope
    name: str
    used: int
    limit: int
    required: int
    observed: str
    countsReservations: bool
    """(default: false)"""



class Quorum(TypedDict):
    timeline: int
    voters: list[str]
    synchronous: int



class QueueVersionInput(TypedDict, closed=True):
    address: str
    version: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    group: NotRequired[str | None]



class QueueStatusInput(TypedDict, closed=True):
    address: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]



class QueueStatus(TypedDict):
    destination: str
    signal: TelemetrySignal
    pending: int
    history: int
    bytes: int
    dropped: int
    refused: int
    oldest: str | None
    attempted: str | None
    available: str | None
    failure: str | None



class QueueStatistics(TypedDict):
    name: str
    ready: int
    delayed: int
    leased: int
    suspended: int
    paused: bool
    retired: bool
    dead: int
    oldest_ready: str | None



class QueueSeekInput(TypedDict, closed=True):
    address: str
    group: str
    position: str
    """Start, end or an unsigned stream position"""
    database: NotRequired[Database | None]
    environment: NotRequired[str]



class QueueResolveInput(TypedDict, closed=True):
    address: str
    message: str
    resolution: ConflictResolution
    database: NotRequired[Database | None]
    environment: NotRequired[str]



class QueueReport[T](TypedDict):
    address: str
    databases: list[DatabaseReport[T]]



class QueueReplayInput(TypedDict, closed=True):
    address: str
    letter: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]



class QueueReleaseInput(TypedDict, closed=True):
    address: str
    letter: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]



class QueuePauseInput(TypedDict, closed=True):
    address: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    resume: NotRequired[bool]
    """(default: false)"""



class QueueJobInput(TypedDict, closed=True):
    address: str
    job: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]



class QueueForgetInput(TypedDict, closed=True):
    address: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]



class QueueDiscardInput(TypedDict, closed=True):
    address: str
    letter: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]



class QueueDeadInput(TypedDict, closed=True):
    address: str
    after: NotRequired[str | None]
    cause: NotRequired[DeadLetterCause | None]
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    group: NotRequired[str | None]
    key: NotRequired[str | None]
    limit: NotRequired[int | None]



class QueueConflictsInput(TypedDict, closed=True):
    address: str
    after: NotRequired[str | None]
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    limit: NotRequired[int | None]



class QueueCancelInput(TypedDict, closed=True):
    address: str
    job: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]



class QueueActivity(TypedDict):
    statistics: Statistics
    open_work: list[OpenWork]
    moving: OpenMove | None



class Queue(TypedDict):
    """Job queue. A name lets another app receive its jobs. A queue without a name belongs to its app."""

    keep: str
    """Time to keep a job after it completes or fails. Defaults to 7 days. Dead letters also wait for alert delivery or manual release. (default: \"168h\")"""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    database: NotRequired[str | None]
    """The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one."""
    message: NotRequired[Message | None]
    """Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value."""
    name: NotRequired[str | None]
    """Name shared by sending and receiving apps."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""


type QueryReport = PageOfStoredBatch | PageOfCopyUsage | PageOfErrorGroup | PageOfQueueStatus | PageOfReleaseStatistics | PageOfRouteStatistics | PageOfStoredSeries | PageOfTrace


type QueryKind = Literal["batches", "copies", "errors", "exports", "releases", "routes", "series", "services", "traces"]



class PurposeSeed(TypedDict):
    seed: str



class PurposeReleaseFields(TypedDict):
    contents: str
    data: str



class PurposeRelease(TypedDict):
    release: PurposeReleaseFields


type Purpose = PurposeRelease | PurposeSeed



class PublishedService(TypedDict):
    instance: str
    port: int
    endpoint: str



class PublishedCopy(TypedDict):
    resources: dict[str, CopiedResource]
    expires: NotRequired[str | None]
    schedules: NotRequired[str | None]



class Publication(TypedDict):
    volume: str
    version: str
    readers: Readers
    interrupted: list[str]
    deleted: list[str]
    applied: bool
    former: NotRequired[str | None]
    upload: NotRequired[Upload | None]


type PublicAccessBlock = Literal["blockPublicAcls", "blockPublicPolicy", "ignorePublicAcls", "restrictPublicBuckets"] | str



class PrunedSubject(TypedDict):
    store: Store
    folder: str
    subject: Subject
    expired: list[Archive]
    remaining: list[RetainedArchive]
    restorableSince: str | None
    findings: list[Failure[None]]



class PrunedServer(TypedDict):
    store: Store
    instance: str
    isRemoved: bool
    expired: list[str]
    remaining: list[str]
    recoverableSince: NotRequired[str | None]



class Pruned(TypedDict):
    applied: bool
    subjects: list[PrunedSubject]
    failures: list[Failure[None]]
    forgotten: NotRequired[list[Store]]
    servers: NotRequired[list[PrunedServer]]



class PruneRemoved(TypedDict):
    engines: list[str]
    checkouts: list[str]
    readings: int



class PruneInput(TypedDict, closed=True):
    system: NotRequired[bool]
    """(default: false)"""


type Provision = Literal["allocate", "initialize", "adopt", "resize", "start"] | str


type Provider = Literal["aws", "azure", "backblaze", "cloudflare", "digitalocean", "doppler", "github", "google", "hostinger", "incus", "neon", "netbird", "open-bao", "rustfs", "s3-compatible", "seaweedfs", "tailscale"] | str



class ProtocolUdp(TypedDict):
    udp: str



class ProtocolTcp(TypedDict):
    tcp: str


type ProtocolName = Literal["icmp", "any"] | str


type Protocol = ProtocolTcp | ProtocolUdp | ProtocolName


type Property = Literal["host", "port", "user", "password", "database", "url", "poolUrl", "endpoint", "region", "bucket", "accessKeyId", "secretAccessKey", "forcePathStyle", "requestChecksumCalculation", "prefix", "store", "name", "app", "readUrl", "tls", "authority", "issuer", "discoveryUrl", "jwksUrl", "audience", "clientId", "clientSecret", "callback", "scopes", "publicUrl", "value"] | str


_PromoteInput = TypedDict("_PromoteInput", {
    "from": str,
})


class PromoteInput(_PromoteInput, closed=True):
    to: str
    apps: NotRequired[list[str]]
    """(default: [])"""
    out: NotRequired[str | None]



class ProjectBilling(TypedDict):
    projectId: str
    billingEnabled: bool



class ProgressWritten(TypedDict):
    kind: Literal["written"]
    address: str
    path: str



class ProgressTakeover(TypedDict):
    kind: Literal["takeover"]
    environment: str
    id: str



class ProgressSettled(TypedDict):
    kind: Literal["settled"]



class ProgressServerCopy(TypedDict):
    kind: Literal["serverCopy"]
    address: str
    source: str
    copying: Copying
    price: str



class ProgressRunEvent(TypedDict):
    kind: Literal["runEvent"]
    environment: str
    id: str
    attempt: int
    sequence: int
    at: str
    address: str
    phase: ProgressPhase



class ProgressRun(TypedDict):
    kind: Literal["run"]
    environment: str
    id: str



class ProgressRevision(TypedDict):
    kind: Literal["revision"]
    revision: str | None



class ProgressResend(TypedDict):
    kind: Literal["resend"]
    receiver: str
    delivery: str
    occurrence: str
    part: int



class ProgressPhaseWithheld(TypedDict):
    status: Literal["withheld"]
    needs: dict[str, Wait]



class ProgressPhaseWaiting(TypedDict):
    status: Literal["waiting"]
    needs: dict[str, Wait]
    reason: str | None
    retryIn: TelemetryRetentionDuration | None



class ProgressPhaseSubmitted(TypedDict):
    status: Literal["submitted"]
    object: str | None



class ProgressPhaseStarted(TypedDict):
    status: Literal["started"]
    request: str
    resumed: bool



class ProgressPhasePreparing(TypedDict):
    status: Literal["preparing"]



class ProgressPhasePending(TypedDict):
    status: Literal["pending"]
    reason: str



class ProgressPhaseFailed(TypedDict):
    status: Literal["failed"]
    failure: Failure[None]



class ProgressPhaseCompleted(TypedDict):
    status: Literal["completed"]



class ProgressPhaseAdvanced(TypedDict):
    status: Literal["advanced"]
    activity: Activity


type ProgressPhase = ProgressPhaseWaiting | ProgressPhaseStarted | ProgressPhaseSubmitted | ProgressPhaseAdvanced | ProgressPhasePending | ProgressPhaseFailed | ProgressPhaseWithheld | ProgressPhasePreparing | ProgressPhaseCompleted



class ProgressOutput(TypedDict):
    kind: Literal["output"]
    address: str
    text: str



class ProgressFailed(TypedDict):
    kind: Literal["failed"]
    failure: Failure[None]



class ProgressException(TypedDict):
    kind: Literal["exception"]
    address: str
    exception: AppException



class ProgressDashboard(TypedDict):
    kind: Literal["dashboard"]
    url: str



class ProgressCurrent(TypedDict):
    kind: Literal["current"]
    address: str
    current: Current



class ProgressChange(TypedDict):
    kind: Literal["change"]
    address: str
    phase: ProgressPhase



class ProgressBucketRestore(TypedDict):
    kind: Literal["bucketRestore"]
    address: str
    conditions: RestoreConditions



class ProgressActivity(TypedDict):
    kind: Literal["activity"]
    address: str
    activity: Activity | None


type Progress = ProgressRunEvent | ProgressResend | ProgressServerCopy | ProgressRun | ProgressTakeover | ProgressChange | ProgressCurrent | ProgressActivity | ProgressOutput | ProgressException | ProgressWritten | ProgressBucketRestore | ProgressRevision | ProgressDashboard | ProgressFailed | ProgressSettled



class ProgramUse(TypedDict):
    on: list[str]
    copies: int
    isWaiting: bool
    yields: bool



class ProgramRemoval(TypedDict):
    cluster: str
    name: str
    owner: str | None
    program: ClusterProgram



class ProgramFile(TypedDict):
    """File a program reads, with its owner, its mode and what the program needs when it changes."""

    content: Expression
    """Contents of the file. One private part makes all of it private."""
    change: OnChange
    """What the program needs when the contents change while it runs. Another path, owner or mode restarts it. (default: \"restart\")"""
    mode: NotRequired[str | None]
    """Permissions. Defaults to `0600` for private contents and `0644` for public ones."""
    owner: NotRequired[str | None]
    """Owner as `user` or `user:group`, each by name or number. Defaults to the user the program runs as."""



class Program(TypedDict):
    pid: int
    name: str



class ProcessStateRunningFields(TypedDict):
    pid: int



class ProcessStateRunning(TypedDict):
    running: ProcessStateRunningFields


type ProcessState = ProcessStateRunning | ExitStatus | Literal["not-loaded"]



class ProcessLifecycle(TypedDict):
    """Readiness, liveness and shutdown settings for an application process or container."""

    stop: LifecycleStop
    """Shutdown signal and grace period. (default: {\"within\":\"10s\"})"""
    drain: NotRequired[str | None]
    """Time that open connections, such as WebSockets, may go on after a copy gets no new requests and before it is told to stop. It ends early once none is left. Defaults to the grace period of `stop`."""
    live: NotRequired[Live | None]
    """Liveness probe. Its machine restarts the program after failures in a row, once its start is over. A probe that never passed restarts nothing. Ask the program alone. A probe that asks a database restarts the copies when the database is down, and belongs in `ready`. Local runs do not probe."""
    ready: NotRequired[Ready | None]
    """Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs."""
    reload: NotRequired[Reload | None]
    """How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`."""



class ProbeIdentity(TypedDict):
    namespace: str
    environment: str
    name: str
    location: str



class PriceUsage(TypedDict):
    """What something costs over time."""

    product: str
    charge: Literal["usage"]
    amount: float
    """Amount in `currency`."""
    currency: str
    """Currency in which the supplier states its prices, such as `USD`."""
    per: RatePeriod
    measure: NotRequired[PriceMeasure | None]
    """Size that the rate pays for. Without one, it pays for one piece."""
    monthly: NotRequired[float | None]
    """Amount for a whole month, where a cap makes it less than the hours add up to."""



class PricePrepaid(TypedDict):
    product: str
    charge: Literal["prepaid"]
    currency: str
    terms: list[Term]



class PriceMetered(TypedDict):
    """Charged for what is read, written or sent, whenever that happens."""

    product: str
    charge: Literal["metered"]
    currency: str
    amount: float
    measure: PriceMeasure
    tiers: NotRequired[list[TierRate]]
    """Other amounts for what goes beyond a quantity."""


type PriceMeasure = Literal["gibibyte", "gigabyte"] | str


type Price = PriceUsage | PriceMetered | PricePrepaid



class PreviewRemoveRemoved(TypedDict):
    environment: str
    preview: str
    found: bool
    pending: bool
    outcomes: list[RetirementOutcome]



class PreviewRemoveInput(TypedDict, closed=True):
    environment: str
    preview: str



class PreviewListInput(TypedDict, closed=True):
    environment: str



class Pressure(TypedDict):
    some: dict[str, float]
    full: NotRequired[dict[str, float] | None]



class PreparedTransaction(TypedDict):
    name: str
    database: str
    duration: float


type PowerState = Literal["starting", "running", "paused", "stopping", "shut-down", "stopped", "suspended", "deleting", "deleted", "unknown"] | str


type PostgresStructure = Structure | str
"""Desired schema, specified by a SQL folder path or a schema configuration with renames, allowed changes and partitions."""



class PostgresStore(TypedDict):
    url: str
    credential: NotRequired[str | None]
    """Credential variable prefix for the login's password."""


type PostgresSettingsValue = str | int | bool



class PostgresLimits(TypedDict):
    """Limits for the connections and the disk space of one PostgreSQL database."""

    reservedConnections: int
    """Extra direct connections reserved beyond one per app replica. Defaults to one. (default: 1)"""
    unusedSpace: float
    """Part of a table that may be unused space before maintenance rewrites it, beside its readers and writers. Defaults to 0.5. (default: 0.5)"""
    tempFiles: NotRequired[float | None]
    """Part of the free disk for temporary files of queries, divided among the sessions. By default, all databases share half of it."""



class PostgresCopies(TypedDict):
    """What a sanitized copy of a database, from which a checkout or preview starts, leaves out and changes."""

    omit: list[str]
    """Tables whose rows stay behind, such as `audit.*`. The copy has them empty. (default: [])"""
    sanitize: NotRequired[str | None]
    """Folder of SQL files relative to the application source. They run in name order in an isolated server before `omit` empties its tables, as an administrator from whom row-level security hides nothing."""



class Postgres(TypedDict):
    """PostgreSQL database with its own connection settings, schema, and limits."""

    extensions: list[Extension]
    """PostgreSQL extensions to install. List each extension once, by its name or with one version. (default: [])"""
    settings: dict[str, PostgresSettingsValue]
    """Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration. (default: {})"""
    limits: PostgresLimits
    """Limits for this database's use of its PostgreSQL server. (default: {\"reservedConnections\":1,\"unusedSpace\":0.5})"""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    copies: NotRequired[PostgresCopies | None]
    """How to make a sanitized copy of this database. State `{}` to copy it unchanged. Omit to keep its rows where they are, so a copy starts with the schema and seeds."""
    maxStaleness: NotRequired[str | None]
    """How old the data may be that `readUrl` returns, such as `10s`. Standbys at most this far behind the writer then answer, and the writer where there is none. A read can miss a commit from just before it. Omit to read from the writer."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    queries: NotRequired[str | None]
    """Folder of named SQL statements relative to the app. Generation describes them in an isolated PostgreSQL database and writes a typed function for each."""
    structure: NotRequired[PostgresStructure | None]
    """Desired schema, specified by a SQL folder path or a schema configuration with renames, allowed changes and partitions."""



class Position(TypedDict):
    file: str
    line: int



class PoolerSample(TypedDict):
    time: str
    pools: list[Pool]
    paused: list[str]



class Pooler(TypedDict):
    port: int
    isReady: NotRequired[bool]


type PoolAccess = Literal["session", "transaction", "reading"] | str



class Pool(TypedDict):
    database: str
    access: PoolAccess
    user: str
    limit: int | None
    active_clients: int
    waiting_clients: int
    active_servers: int
    idle_servers: int
    starting_servers: int
    oldest_wait: TelemetryRetentionDuration



class PointTime(TypedDict):
    time: str



class PointBackup(TypedDict):
    backup: str


type Point = PointBackup | PointTime | Literal["latest"]



class PodStatusUnready(TypedDict):
    state: Literal["unready"]
    obstacle: str
    node: NotRequired[str | None]



class PodStatusReady(TypedDict):
    state: Literal["ready"]
    node: NotRequired[str | None]



class PodStatusEnding(TypedDict):
    state: Literal["ending"]
    node: NotRequired[str | None]


type PodStatus = PodStatusUnready | PodStatusReady | PodStatusEnding



class PlannedImage(TypedDict):
    repository: str
    capture: str
    image: NotRequired[str | None]



class PlanZone(TypedDict):
    domain: str
    provider: Provider | None
    account: str | None
    status: str | None
    visibility: ZoneVisibility | None
    nameServers: list[str]



class PlanVolume(TypedDict):
    id: str
    on: NotRequired[list[str]]
    storage: NotRequired[str | None]


type PlanServiceSettingsValue = str | int | bool



class PlanService(TypedDict):
    name: str
    category: ServiceKind
    shares: list[ServiceShare]
    hosting: Hosting
    major: int | None
    bridge: dict[str, str]
    proxy: str | None
    ready: dict[str, Ready]
    roles: dict[str, dict[str, list[str]]]
    cpus: NotRequired[float | None]
    declared: NotRequired[str | None]
    memory: NotRequired[str | None]
    settings: NotRequired[dict[str, PlanServiceSettingsValue]]
    volume: NotRequired[str | None]



class PlanRolloutUnchanged(TypedDict):
    kind: Literal["unchanged"]



class PlanRolloutReplacement(TypedDict):
    kind: Literal["replacement"]
    steps: list[Step]
    bake: NotRequired[Bake | None]
    conflicts: NotRequired[dict[str, SchemaConflict]]
    interrupted: NotRequired[dict[str, list[Contention]]]



class PlanRolloutFirst(TypedDict):
    kind: Literal["first"]
    copies: dict[str, int]


type PlanRollout = PlanRolloutFirst | PlanRolloutReplacement | PlanRolloutUnchanged


type PlanPhase = Literal["issuing", "moving", "retiring", "complete", "returning", "withdrawing", "withdrawn"] | str



class PlanNetwork(TypedDict):
    observed: list[list[ResourceKey | ObservedResource]]
    changes: list[list[ResourceKey | Action]]
    guarded: NotRequired[dict[str, list[str]]]
    internetAccess: NotRequired[InternetAccess | None]



class PlanMember(TypedDict):
    role: MemberRole
    because: list[MemberReason]



class PlanMachine(TypedDict):
    capacity: str
    observed: Offering | None
    host: NotRequired[HostFacts | None]
    provision: NotRequired[Provision | None]
    requested: NotRequired[Demand | None]
    server: NotRequired[ObservedMachine | None]
    services: NotRequired[dict[str, MachineService]]


type PlanInterruption = Literal["none", "queries", "connections", "service", "unknown"] | str



class PlanInput(TypedDict, closed=True):
    apps: NotRequired[list[str]]
    """(default: [])"""
    environment: NotRequired[str]
    out: NotRequired[str | None]


type PlanDaemonSupervisionReadiness = Literal["notify"] | Ready



class PlanDaemonSupervisionLivenessNotify(TypedDict):
    """Longest time between two `WATCHDOG=1` messages of the daemon to systemd, which restarts it after a longer silence."""

    notify: str


type PlanDaemonSupervisionLiveness = PlanDaemonSupervisionLivenessNotify | Live



class PlanDaemonSupervision(TypedDict):
    """Startup, restart, readiness, liveness and shutdown settings for a daemon."""

    start: Start
    """Start automatically at login for user daemons and at boot for system daemons."""
    restart: Restart
    """Restart policy after exit. Daemons restart after failure by default."""
    attempts: Attempts
    """Maximum number of start attempts. Unlimited by default. (default: \"unlimited\")"""
    stop: LifecycleStop
    """Shutdown signal and grace period. (default: {\"within\":\"10s\"})"""
    live: NotRequired[PlanDaemonSupervisionLiveness | None]
    """How its machine tells that the daemon hangs, and restarts it: a probe that has passed before, or the time after which systemd misses its notification. Ask the program alone, as a probe that asks a database restarts the daemon when the database is down. Local runs do not probe."""
    ready: NotRequired[PlanDaemonSupervisionReadiness | None]
    """Readiness probe. A daemon is ready at startup by default."""
    reload: NotRequired[ServiceReload | None]
    """How the daemon takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. `notify` needs `ready` to be `notify` as well."""



class PlanChange(TypedDict):
    configuration: HostedServer
    object: ObjectReference | None
    server: ObservedServer | None
    firewall: ChangeFirewall | None
    differs: list[ChangePart]
    refusal: Refusal | None
    isUnfinished: bool


_PlanCallerPath = TypedDict("_PlanCallerPath", {
    "from": str,
})


class PlanCallerPath(_PlanCallerPath):
    caller: str
    server: str
    route: CallerPathRoute
    encryption: Encryption
    to: NotRequired[str | None]



class Plan(TypedDict):
    backend: str
    environment: str
    changes: Graph | None
    applications: dict[str, Application]
    instances: dict[str, PlanService]
    containers: list[PlacedContainer]
    daemons: list[PlacedDaemon]
    basis: str | None
    ingress: Ingress | None
    machines: dict[str, PlanMachine]
    buckets: list[BucketEvidence]
    missing: list[str]
    declaredNetworks: list[Vpc]
    platforms: dict[str, list[str]]
    zones: list[ObservedZone]
    overlay: str | None
    failures: list[str]
    artifacts: NotRequired[dict[str, AppImage]]
    assets: NotRequired[dict[str, ObservedAssetDetails | None]]
    awaitingRestore: NotRequired[dict[str, dict[str, Wait]]]
    backup: NotRequired[EnvironmentBackups]
    backupCoverage: NotRequired[Coverage]
    choices: NotRequired[dict[str, Choice]]
    connectivity: NotRequired[dict[str, PlanNetwork]]
    copies: NotRequired[dict[str, CopiedResource]]
    drift: NotRequired[DriftReport | None]
    exec: NotRequired[dict[str, list[str]]]
    exposures: NotRequired[dict[str, Exposure]]
    holdings: NotRequired[list[Holdings]]
    images: NotRequired[list[str]]
    imports: NotRequired[dict[str, ImportReport]]
    inputs: NotRequired[dict[str, Inputs]]
    managed: NotRequired[dict[str, PlanChange]]
    notes: NotRequired[list[Note]]
    observed: NotRequired[dict[str, ObservedContainer]]
    offers: NotRequired[dict[str, ResourceOffer]]
    paths: NotRequired[list[PlanCallerPath]]
    renamed: NotRequired[dict[str, str]]
    rollouts: NotRequired[dict[str, PlanRollout]]
    routes: NotRequired[list[Addressed]]
    schemas: NotRequired[list[Schema]]
    selection: NotRequired[dict[str, PlanMember]]
    undeclared: NotRequired[dict[str, Stays]]
    unscheduled: NotRequired[str | None]
    volumes: NotRequired[list[PlanVolume]]



class PlacementConflictUntried(TypedDict):
    untried: SearchInterruption



class PlacementConflictUnsuitableFields(TypedDict):
    workload: str
    machine: str
    reason: str



class PlacementConflictUnsuitable(TypedDict):
    unsuitable: PlacementConflictUnsuitableFields



class PlacementConflictUnreachableFields(TypedDict):
    workload: str
    machine: str
    destination: str



class PlacementConflictUnreachable(TypedDict):
    unreachable: PlacementConflictUnreachableFields



class PlacementConflictUnpricedFields(TypedDict):
    pool: str
    machine: str
    currency: str



class PlacementConflictUnpriced(TypedDict):
    unpriced: PlacementConflictUnpricedFields



class PlacementConflictUnknown(TypedDict):
    unknown: str



class PlacementConflictTakenFields(TypedDict):
    machine: str
    port: int
    claim: DefinitionSite



class PlacementConflictTaken(TypedDict):
    taken: PlacementConflictTakenFields



class PlacementConflictStranded(TypedDict):
    stranded: MemberLink



class PlacementConflictStoredFields(TypedDict):
    workload: str
    at: str
    to: str



class PlacementConflictStored(TypedDict):
    stored: PlacementConflictStoredFields



class PlacementConflictSpendFields(TypedDict):
    pool: str
    members: int



class PlacementConflictSpend(TypedDict):
    spend: PlacementConflictSpendFields



class PlacementConflictQuotaFields(TypedDict):
    scope: str
    name: str
    required: int
    remaining: int



class PlacementConflictQuota(TypedDict):
    quota: PlacementConflictQuotaFields



class PlacementConflictPortFields(TypedDict):
    machine: str
    port: int
    claims: list[DefinitionSite]



class PlacementConflictPort(TypedDict):
    port: PlacementConflictPortFields



class PlacementConflictMembersFields(TypedDict):
    pool: str
    members: int



class PlacementConflictMembers(TypedDict):
    members: PlacementConflictMembersFields



class PlacementConflictJoint(TypedDict):
    joint: list[str]



class PlacementConflictInvalid(TypedDict):
    invalid: DefinitionRefusal



class PlacementConflictCountFields(TypedDict):
    workload: str
    copies: int
    assigned: int



class PlacementConflictCount(TypedDict):
    count: PlacementConflictCountFields



class PlacementConflictConnectionsFields(TypedDict):
    database: str
    copies: int
    most: int



class PlacementConflictConnections(TypedDict):
    connections: PlacementConflictConnectionsFields



class PlacementConflictCapacityFields(TypedDict):
    machine: str
    resource: ComputeResource
    needed: dict[str, int]
    held: dict[str, int]
    observed: int | None
    others: int | None



class PlacementConflictCapacity(TypedDict):
    capacity: PlacementConflictCapacityFields



class PlacementConflictApartFields(TypedDict):
    workload: str
    cluster: str | None
    volume: str
    held: str | None



class PlacementConflictApart(TypedDict):
    apart: PlacementConflictApartFields


type PlacementConflict = PlacementConflictUnknown | PlacementConflictStranded | PlacementConflictInvalid | PlacementConflictCount | PlacementConflictUnsuitable | PlacementConflictStored | PlacementConflictApart | PlacementConflictUnreachable | PlacementConflictCapacity | PlacementConflictPort | PlacementConflictTaken | PlacementConflictQuota | PlacementConflictMembers | PlacementConflictSpend | PlacementConflictUnpriced | PlacementConflictConnections | PlacementConflictJoint | PlacementConflictUntried



class Placement(TypedDict):
    network: str
    subnet: str | None
    defaultGateway: bool
    """(default: false)"""


type PlacedDaemonFilesValue = ProgramFile | Expression



class PlacedDaemon(TypedDict):
    on: str | None
    id: str
    command: list[str]
    """Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there."""
    binary: Binary
    """Executable source. Defaults to a program already installed on the host. (default: \"present\")"""
    scope: DaemonInstanceScope
    """Service manager scope. Defaults to the user scope locally and system scope in named environments."""
    limits: Limits
    """Resource limits for the daemon. (default: {})"""
    keep: PlanDaemonSupervision
    """Startup, restart, readiness, liveness and shutdown settings. (default: {\"attempts\":\"unlimited\",\"restart\":null,\"start\":null,\"stop\":{\"within\":\"10s\"}})"""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    after: NotRequired[list[str]]
    """Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    cwd: NotRequired[str | None]
    """Working directory. Defaults to the engine directory for the service's scope."""
    env: NotRequired[dict[str, Expression]]
    """Process environment. The default `PATH` is used unless overridden here."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    files: NotRequired[dict[str, PlacedDaemonFilesValue]]
    """Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change."""
    logs: NotRequired[Logs | None]
    """File limits for launchd on macOS. Omit on Linux, where the journal controls retention."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    schedule: NotRequired[Schedule | None]
    """Run the command to completion on a calendar instead of running as a continuous service."""
    timeout: NotRequired[str | None]
    """Time a scheduled command may run before it is stopped."""
    user: NotRequired[str | None]
    """Username for a system service. Defaults to `root`."""


type PlacedContainerFilesValue = ProgramFile | Expression



class PlacedContainer(TypedDict):
    on: str | None
    id: str
    image: str
    """Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time."""
    lifetime: Lifetime
    """Container removal policy. Defaults to `stable`. (default: \"stable\")"""
    run: Run
    """Run continuously or create a fresh container on request. (default: \"continuous\")"""
    keep: ApplicationProcessLifecycle
    """Readiness and shutdown settings."""
    logs: Logs
    """Rotation policy for Docker's `json-file` logging driver. (default: {\"maxFiles\":1,\"maxSize\":\"50000000\"})"""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    after: NotRequired[list[str]]
    """Processes, containers and daemons that must be ready before this one starts. An app stands for its only process."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    command: NotRequired[list[str] | None]
    """Command arguments replacing the image's default command. The image entry point still runs."""
    cpus: NotRequired[float | None]
    """CPUs requested and limited for this container. Omit for no limit."""
    env: NotRequired[dict[str, Expression]]
    """Environment variables passed to the container."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    files: NotRequired[dict[str, PlacedContainerFilesValue]]
    """Files for the container, by absolute path. State the contents alone, or beside an owner and a mode."""
    keepRunning: NotRequired[bool]
    """Refuse a routed replacement that would have to stop the running container before its successor is ready."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    memory: NotRequired[str | None]
    """Memory requested and limited for this container. Omit for no limit."""
    mounts: NotRequired[dict[str, str]]
    """Named volumes by absolute path in the container."""
    port: NotRequired[int | None]
    """Listening port used by routes and readiness."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    timeout: NotRequired[str | None]
    """Time an on-demand container may run before it is stopped."""



class PlaceReplicasAutoscale(TypedDict):
    autoscale: Autoscale


type PlaceReplicas = PlaceReplicasAutoscale | Literal["each"] | int
"""Number of copies, `each` for one on every eligible machine, or a range that follows the use of the process."""


type PlaceAvailability = Literal["offered", "unknown", "unavailable"] | str


type Permit = Literal["offered", "withdrawn", "revoked"] | str



class PendingWorkRunFields(TypedDict):
    workload: str
    id: str



class PendingWorkRun(TypedDict):
    run: PendingWorkRunFields



class PendingWorkCopies(TypedDict):
    copies: str



class PendingWorkBackup(TypedDict):
    backup: str


type PendingWork = PendingWorkRun | PendingWorkBackup | PendingWorkCopies



class PendingEffect(TypedDict):
    key: str
    name: str
    parent: str | None
    receipt: str | None



class Peering(TypedDict):
    network: str
    remote: str
    integrity: Integrity
    """(default: \"intact\")"""



class PauseIrreversibleFields(TypedDict):
    measures: list[VerdictMeasure]
    obstacles: list[str]



class PauseIrreversible(TypedDict):
    irreversible: PauseIrreversibleFields



class PauseInconclusive(TypedDict):
    inconclusive: list[VerdictGap]


type Pause = PauseInconclusive | PauseIrreversible
"""Why a step waits for a person."""



class PassedRefused(TypedDict):
    refused: PlacementConflict


type PassedName = Literal["cordoned", "equal", "better"] | str



class PassedMember(TypedDict):
    member: str



class PassedIncomparableFields(TypedDict):
    machine: str
    rate: Rate | None



class PassedIncomparable(TypedDict):
    incomparable: PassedIncomparableFields



class PassedFewerFields(TypedDict):
    goal: Goal
    held: int
    kept: int



class PassedFewer(TypedDict):
    fewer: PassedFewerFields



class PassedCosts(TypedDict):
    costs: Rate


type Passed = PassedRefused | PassedMember | PassedFewer | PassedCosts | PassedIncomparable | PassedName



class PartitioningTime(TypedDict):
    """Partitions by a time, with their bounds in UTC."""

    every: str
    """Time that one partition covers, such as `1 day` or `1 month`."""
    ahead: NotRequired[str | None]
    """Time for which partitions exist in advance. Defaults to four partitions, and to two days at least."""
    keep: NotRequired[str | None]
    """Age at which a partition is dropped with its rows. Omit to keep all of them."""



class PartitioningCount(TypedDict):
    """Partitions by a growing number."""

    every: int
    """How many numbers one partition covers."""
    ahead: NotRequired[int | None]
    """How many numbers partitions cover in advance. Defaults to four partitions."""
    keep: NotRequired[int | None]
    """How far behind the newest rows a partition is dropped with its rows. Omit to keep all of them."""


type Partitioning = PartitioningTime | PartitioningCount



class PartitionPreviewIndex(TypedDict):
    kind: Literal["previewIndex"]



class PartitionPreview(TypedDict):
    kind: Literal["preview"]
    name: str



class PartitionEnvironment(TypedDict):
    kind: Literal["environment"]
    name: str


type Partition = PartitionEnvironment | PartitionPreview | PartitionPreviewIndex



class PageOfTrace(TypedDict):
    since: str
    until: str
    after: int
    records: list[Trace]
    omitted: NotRequired[Omitted | None]



class PageOfStoredSeries(TypedDict):
    since: str
    until: str
    after: int
    records: list[StoredSeries]
    omitted: NotRequired[Omitted | None]



class PageOfStoredBatch(TypedDict):
    since: str
    until: str
    after: int
    records: list[StoredBatch]
    omitted: NotRequired[Omitted | None]



class PageOfRouteStatistics(TypedDict):
    since: str
    until: str
    after: int
    records: list[RouteStatistics]
    omitted: NotRequired[Omitted | None]



class PageOfReleaseStatistics(TypedDict):
    since: str
    until: str
    after: int
    records: list[ReleaseStatistics]
    omitted: NotRequired[Omitted | None]



class PageOfQueueStatus(TypedDict):
    since: str
    until: str
    after: int
    records: list[QueueStatus]
    omitted: NotRequired[Omitted | None]



class PageOfErrorGroup(TypedDict):
    since: str
    until: str
    after: int
    records: list[ErrorGroup]
    omitted: NotRequired[Omitted | None]



class PageOfCopyUsage(TypedDict):
    since: str
    until: str
    after: int
    records: list[CopyUsage]
    omitted: NotRequired[Omitted | None]



class Package(TypedDict):
    """Build settings for a project of the repository."""

    path: str
    """Path of the project relative to the repository root."""
    cache: list[str]
    """Cache directories relative to the repository root, preserved between builds. (default: [])"""
    env: dict[str, Expression]
    """Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`. (default: {})"""
    secrets: dict[str, Expression]
    """Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable. (default: {})"""
    build: NotRequired[list[str] | None]
    """Custom build command run after installing dependencies. Replaces the default build command."""
    images: NotRequired[BuildImages | None]
    """Builder and runtime base images pinned by digest. The builder provides the project's tools."""
    inputs: NotRequired[list[str] | None]
    """Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again."""
    packages: NotRequired[SystemPackages | None]
    """Debian packages installed in the builder or runtime image."""



class OwnershipEnginePostgres(TypedDict):
    postgres: EngineCluster | None


OwnershipEngineObjectStorage = TypedDict("OwnershipEngineObjectStorage", {
    "object-storage": "InstanceEngine",
})


OwnershipEngineKeyValue = TypedDict("OwnershipEngineKeyValue", {
    "key-value": "DatasetEngine",
})


type OwnershipEngine = OwnershipEnginePostgres | OwnershipEngineKeyValue | OwnershipEngineObjectStorage | Literal["reverse-proxy"]



class Ownership(TypedDict):
    category: ServiceKind
    engine: OwnershipEngine
    declared: str | None
    shares: dict[str, str]
    former: NotRequired[dict[str, str]]
    readers: NotRequired[dict[str, Reader]]



class OverrideRollout(TypedDict):
    """How a new version takes over from the one that runs."""

    bake: NotRequired[Bake | None]
    """Watch every step, the last one included, before the release goes on."""
    steps: NotRequired[list[float]]
    """Growing parts of the copies, and of the visitors of a routed process, that the new version gets before it gets all, such as `[0.1, 0.5]`."""
    surge: NotRequired[float | None]
    """Copies that may run beyond the declared number meanwhile, as a share of it. By default every former copy stays until the last step has passed. At 0, one former copy stops before each new one starts."""



class Override(TypedDict):
    """What differs for one app where it runs."""

    app: str
    """App receiving the overrides."""
    settings: dict[str, Expression]
    """Values that replace those of the app's settings under the same keys, each of the same type. (default: {})"""
    resources: dict[str, Binding]
    """Objects this backend does not create, by the app's resource key: one on the server that serves the app, one another environment grants, or an endpoint elsewhere. (default: {})"""
    rollout: NotRequired[OverrideRollout | None]
    """How a new release takes over from the one that runs. By default all its copies start, get every visitor once they are ready, and the former ones stop."""


type Overlap = Literal["skip", "queue", "allow"] | str



class Outputs(TypedDict):
    values: JsonValue


_Output = TypedDict("_Output", {
    "from": str,
})


class Output(_Output):
    field: Property
    """Field of that object, such as `poolUrl`."""



class OutdatedIndexes(TypedDict):
    indexes: list[OutdatedIndex]
    uncovered: list[str]



class OutdatedIndex(TypedDict):
    name: str
    extensions: list[str]
    bytes: int



class OutboxStatistics(TypedDict):
    queue: str
    destination: str | None
    is_relayed: bool
    pending: int
    conflicts: int
    oldest_pending: str | None



class Outage(TypedDict):
    began: str
    recovered: str | None
    measured: ObjectiveReportAvailability
    causes: list[str]


type OtlpProtocol = Literal["grpc", "http/protobuf", "http/json"] | str



class Otlp(TypedDict):
    """OTLP endpoint that receives one signal in place of the collector."""

    endpoint: str
    """Exact endpoint for this signal, including its complete path for OTLP over HTTP."""
    protocol: NotRequired[OtlpProtocol | None]
    """Transport for this signal. Inherits the collector protocol when omitted."""


OsStringWindows = TypedDict("OsStringWindows", {
    "Windows": list[int],
})


OsStringUnix = TypedDict("OsStringUnix", {
    "Unix": list[int],
})


type OsString = OsStringUnix | OsStringWindows



class Original(TypedDict):
    first: str
    last: str
    waited: str
    connected: list[Connection]



class OriginRevision(TypedDict):
    at: str
    id: str



class OperationRevision(TypedDict):
    etag: str
    version: str | None
    modified: list[int] | None
    properties: list[int]



class OperationResultFailed[T](TypedDict):
    status: Literal["failed"]
    failure: Failure[T]



class OperationResultCompleted[T](TypedDict):
    status: Literal["completed"]
    result: T


type OperationResult[T] = OperationResultCompleted[T] | OperationResultFailed[T]



class OpenWork(TypedDict):
    queue: str
    group: str | None
    version: str | None
    leased: int
    suspended: int
    waiting: int
    next_visible: str | None
    origins: list[WorkerOrigin]



class OpenRollout(TypedDict):
    release: str
    stage: NotRequired[AppStatusRollout | None]
    waiting: NotRequired[Waiting | None]


_OpenMove = TypedDict("_OpenMove", {
    "from": "Database | None",
})


class OpenMove(_OpenMove):
    to: Database | None
    stage: MoveStage



class OpenFailover(TypedDict):
    stage: str
    waiting: NotRequired[Waiting | None]



class OpenConnections(TypedDict):
    count: int
    at: str


type OnChange = Literal["restart", "reload", "none"] | str
"""What a program needs when this file alone changes."""



class OmittedRecords(TypedDict):
    kind: Literal["records"]
    value: int



class OmittedBefore(TypedDict):
    kind: Literal["before"]
    value: int


type Omitted = OmittedRecords | OmittedBefore



class OldestSession(TypedDict):
    pid: int
    database: str | None
    role: str | None
    application: str | None
    status: BackendStatus | None
    transaction_duration: float | None
    statement_duration: float | None



class Oldest(TypedDict):
    transaction: OldestSession | None
    statement: OldestSession | None



class OfferingPlace(TypedDict):
    availability: PlaceAvailability
    country: NotRequired[str | None]
    """Country of a data center."""
    region: NotRequired[str | None]
    zone: NotRequired[str | None]



class OfferingGapUnread(TypedDict):
    """What could not be read this time."""

    unread: str



class OfferingGapOmitted(TypedDict):
    """What nobody states, so asking again changes nothing."""

    omitted: str


type OfferingGap = OfferingGapOmitted | OfferingGapUnread



class Offering(TypedDict):
    provider: Provider
    name: str
    storage: Storage | None
    locations: list[OfferingPlace]
    prices: list[Price]
    """Prices of the parts, which add up."""
    architectures: NotRequired[list[str]]
    freeTierEligible: NotRequired[bool | None]
    gpus: NotRequired[int | None]
    hardwareWarning: NotRequired[str | None]
    hostResources: NotRequired[HostResources | None]
    limitGaps: NotRequired[list[OfferingGap]]
    """Limits that the provider does not publish, and quotas and reservations that could not be read."""
    memoryBytes: NotRequired[int | None]
    notes: NotRequired[list[str]]
    priceGaps: NotRequired[list[OfferingGap]]
    """Parts without a price: those no list states, and those of a list that could not be read."""
    quotas: NotRequired[list[Quota]]
    reservations: NotRequired[list[Reservation]]
    vcpus: NotRequired[int | None]


type OfferEngine = Literal["postgres", "valkey"] | str



class Offer(TypedDict):
    engine: OfferEngine
    versions: list[str] | None
    zones: list[str]
    storage: list[str]
    highAvailability: bool | None
    replicas: bool | None
    memoryBytes: int | None
    vcpus: int | None
    prices: list[Price]
    """Prices of the parts, which add up."""
    defaultMajor: NotRequired[int | None]
    extensions: NotRequired[list[str] | None]
    notes: NotRequired[list[str]]
    priceGaps: NotRequired[list[OfferingGap]]
    """Parts without a price: those no list states, and those of a list that could not be read."""
    restrictions: NotRequired[list[Restriction]]



class Occurrence(TypedDict):
    occurrence: str
    alert: AlertIdentity
    severity: Severity
    state: AlertState
    opened: str
    through: str
    acknowledged: str | None
    evidence: JsonValue
    recipients: dict[str, Recipient]



class ObservedZone(TypedDict):
    identity: InventoryObjectIdentity
    location: Location
    """(default: {})"""
    condition: ObservedAssetDetailsCondition
    observed: PlanZone
    name: NotRequired[str | None]
    owner: NotRequired[str | None]
    revision: NotRequired[str | None]



class ObservedServer(TypedDict):
    identity: InventoryObjectIdentity
    location: Location
    """(default: {})"""
    condition: ObservedAssetDetailsCondition
    observed: Server
    name: NotRequired[str | None]
    owner: NotRequired[str | None]
    revision: NotRequired[str | None]


type ObservedResourceSubnetIpv6Access = Literal["internal", "external"] | str



class ObservedResourceSubnet(TypedDict):
    network: str
    prefixes: list[str]
    ipv6: ObservedResourceSubnetIpv6Access | None
    location: str | None
    default: bool



class ObservedResourceNetwork(TypedDict):
    prefixes: list[str]
    account: str | None
    region: str | None
    default: bool
    """(default: false)"""



class ObservedResource(TypedDict):
    identity: InventoryObjectIdentity
    location: Location
    """(default: {})"""
    condition: ObservedAssetDetailsCondition
    observed: NetworkResource
    name: NotRequired[str | None]
    owner: NotRequired[str | None]
    revision: NotRequired[str | None]



class ObservedMachine(TypedDict):
    identity: InventoryObjectIdentity
    location: Location
    """(default: {})"""
    condition: ObservedAssetDetailsCondition
    observed: Machine
    name: NotRequired[str | None]
    owner: NotRequired[str | None]
    revision: NotRequired[str | None]



class ObservedContainer(TypedDict):
    status: str | None
    health: str | None
    exitCode: int | None
    ports: dict[str, list[str]]



class ObservedAssetDetailsSnapshot(TypedDict):
    bytes: int | None
    source: str | None
    created_at: str | None
    kind: NotRequired[str | None]



class ObservedAssetDetailsImage(TypedDict):
    architecture: str | None
    minimum_disk_bytes: int | None
    created_at: str | None



class ObservedAssetDetailsDiskDiskKind(TypedDict):
    name: str
    iops: NotRequired[int | None]
    throughput: NotRequired[int | None]



class ObservedAssetDetailsDisk(TypedDict):
    bytes: int | None
    attached: list[DiskAttachment]
    default_interface: NotRequired[str | None]
    kind: NotRequired[ObservedAssetDetailsDiskDiskKind | None]


type ObservedAssetDetailsConditionName = Literal["ready", "pending", "leaving"] | str



class ObservedAssetDetailsConditionFailed(TypedDict):
    failed: str


type ObservedAssetDetailsCondition = ObservedAssetDetailsConditionFailed | ObservedAssetDetailsConditionName



class ObservedAssetDetailsAddress(TypedDict):
    ip: str | None
    attached: list[DiskAttachment]
    replaces: NotRequired[str | None]



class ObservedAssetDetails(TypedDict):
    identity: InventoryObjectIdentity
    location: Location
    """(default: {})"""
    condition: ObservedAssetDetailsCondition
    observed: AssetDetails
    name: NotRequired[str | None]
    owner: NotRequired[str | None]
    revision: NotRequired[str | None]



class ObservationStore(TypedDict):
    """An OTLP receiver and observation history that the team can query."""

    on: str
    """Machine that serves the shared observation history."""
    listen: str
    """IP address and port the receiver listens on, such as `10.20.0.4:4318` or `[::]:4318`."""
    endpoint: str
    """Receiver base URL reachable from the collecting machines, app containers and team clients."""



class ObjectiveReportAvailability(TypedDict):
    available: int
    failed: int
    unobserved: int



class ObjectiveReport(TypedDict):
    probe: ProbeIdentity
    objective: ServiceLevelObjective
    through: str
    measured: ObjectiveReportAvailability
    availability: float | None
    state: AlertState
    budget_consumed: float
    outages: list[Outage]
    alerts: list[BurnRateState]



class ObjectiveBurnRate(TypedDict):
    name: str
    budget: float
    """Fraction of the objective's error budget that can be used in both windows."""
    short: str
    long: str
    severity: Severity
    """(default: \"warning\")"""



class Objective(TypedDict):
    """Share of answers that has to be good, with error budget thresholds."""

    name: str
    of: Indicator
    """Answers it counts: those of a probe, or those to the requests of visitors."""
    target: float
    """Expected fraction of good answers over the window, such as 0.999."""
    window: str
    alerts: list[ObjectiveBurnRate]
    """(default: [])"""



class ObjectStorage(TypedDict):
    """Regional hosted object storage configuration for app buckets."""

    region: str
    """Provider region for the bucket."""
    credential: NotRequired[str | None]
    """Credential variable prefix for the provider account."""



class ObjectReference(TypedDict):
    kind: str
    identity: InventoryObjectIdentity
    account: NotRequired[str | None]
    owner: NotRequired[str | None]
    scope: NotRequired[NativeScope | None]


type ObjectProperty = Literal["contentType", "contentEncoding", "contentDisposition", "contentLanguage", "cacheControl", "expires", "websiteRedirect", "userMetadata", "tags", "versionId", "lastModified", "retention", "legalHold", "eventHold"] | str



class ObjectLockSettings(TypedDict):
    enabled: bool
    mode: str | None
    days: int | None
    years: int | None
    eventHoldDays: int | None
    eventHoldYears: int | None



class ObjectDifference(TypedDict):
    object: str
    archive: JsonValue
    current: JsonValue



class Notice(TypedDict):
    severity: Severity
    evidence: JsonValue



class NoteYieldingUse(TypedDict):
    kind: Literal["yieldingUse"]
    object: str
    users: list[str]



class NoteWithoutRetention(TypedDict):
    kind: Literal["withoutRetention"]



class NoteWithoutData(TypedDict):
    kind: Literal["withoutData"]
    owner: str
    environment: str



class NoteWithoutController(TypedDict):
    kind: Literal["withoutController"]
    work: list[Unattended]



class NoteWiderRules(TypedDict):
    kind: Literal["widerRules"]
    mesh: str
    rules: list[str]



class NoteWidenedSchema(TypedDict):
    kind: Literal["widenedSchema"]
    app: str
    database: str
    objects: list[str]



class NoteVaryingQuota(TypedDict):
    kind: Literal["varyingQuota"]
    scope: str
    name: str
    remaining: int



class NoteUnusedVolume(TypedDict):
    kind: Literal["unusedVolume"]
    name: str
    content: str



class NoteUnsavedImages(TypedDict):
    kind: Literal["unsavedImages"]
    machine: str
    apps: list[str]



class NoteUnroutedBucket(TypedDict):
    kind: Literal["unroutedBucket"]
    bucket: str
    machine: str



class NoteUnreadTraffic(TypedDict):
    kind: Literal["unreadTraffic"]
    app: str
    reason: str



class NoteUnreadQuota(TypedDict):
    kind: Literal["unreadQuota"]
    order: str
    reason: str



class NoteUnreadGrants(TypedDict):
    kind: Literal["unreadGrants"]
    reason: str



class NoteUnreadEntrance(TypedDict):
    kind: Literal["unreadEntrance"]
    entrance: str



class NoteUnplacedCopies(TypedDict):
    kind: Literal["unplacedCopies"]
    process: str
    placed: int
    desired: int
    limits: list[str]



class NoteUnmanagedName(TypedDict):
    kind: Literal["unmanagedName"]
    hostname: str
    addresses: list[str]



class NoteUnlistedQuota(TypedDict):
    kind: Literal["unlistedQuota"]
    order: str



class NoteUnknownSites(TypedDict):
    kind: Literal["unknownSites"]
    machines: list[str]
    workloads: list[str]



class NoteUnfinishedPlacement(TypedDict):
    kind: Literal["unfinishedPlacement"]


_NoteUnencryptedPath = TypedDict("_NoteUnencryptedPath", {
    "from": str,
})


class NoteUnencryptedPath(_NoteUnencryptedPath):
    kind: Literal["unencryptedPath"]
    to: str
    servers: list[str]
    remedy: Remedy



class NoteUnencryptedMount(TypedDict):
    kind: Literal["unencryptedMount"]
    filesystem: str
    machines: list[str]


_NoteUnencryptedImport = TypedDict("_NoteUnencryptedImport", {
    "from": str,
})


class NoteUnencryptedImport(_NoteUnencryptedImport):
    kind: Literal["unencryptedImport"]
    contract: str
    remedy: Remedy



class NoteUndeliveredMessages(TypedDict):
    kind: Literal["undeliveredMessages"]
    sender: Database
    receiver: Database
    reason: str



class NoteUnarchived(TypedDict):
    kind: Literal["unarchived"]
    data: Selector
    archive: MissingArchive



class NoteSilentDocker(TypedDict):
    kind: Literal["silentDocker"]



class NoteSharedServer(TypedDict):
    kind: Literal["sharedServer"]
    server: str
    environments: list[str]



class NoteSharedQuorum(TypedDict):
    kind: Literal["sharedQuorum"]
    cluster: str
    domain: str
    servers: int
    of: int



class NoteSharedPooler(TypedDict):
    kind: Literal["sharedPooler"]
    database: str
    consumers: list[str]



class NoteSharedArchives(TypedDict):
    kind: Literal["sharedArchives"]
    machine: str
    domain: str
    data: list[str]



class NoteScheduled(TypedDict):
    kind: Literal["scheduled"]
    process: str
    cluster: str
    guarantees: list[Guarantee]



class NoteRevokedGrant(TypedDict):
    kind: Literal["revokedGrant"]
    object: str
    consumers: list[str]



class NoteRestartedProgram(TypedDict):
    kind: Literal["restartedProgram"]
    machine: str
    restart: str



class NoteResizedMachine(TypedDict):
    kind: Literal["resizedMachine"]
    machine: str
    follows: str | None
    alone: list[str]



class NoteRemainingBackups(TypedDict):
    kind: Literal["remainingBackups"]
    filesystem: str



class NoteRelayedTraffic(TypedDict):
    kind: Literal["relayedTraffic"]
    relay: str
    pairs: list[list[str]]



class NoteReadOnlyTask(TypedDict):
    kind: Literal["readOnlyTask"]
    task: str
    endpoint: str



class NotePartitionsByApply(TypedDict):
    kind: Literal["partitionsByApply"]
    endpoint: str
    tables: list[str]



class NoteOverlappingRange(TypedDict):
    kind: Literal["overlappingRange"]
    mesh: str
    cluster: str
    range: str



class NoteOrderedBuilder(TypedDict):
    kind: Literal["orderedBuilder"]
    pool: str
    apps: list[str]



class NoteOpenMountTarget(TypedDict):
    kind: Literal["openMountTarget"]
    target: str
    network: str



class NoteMissingBucket(TypedDict):
    kind: Literal["missingBucket"]
    bucket: str
    name: str



class NoteMeshPrerequisites(TypedDict):
    kind: Literal["meshPrerequisites"]
    mesh: str
    needs: list[str]



class NoteLeftStore(TypedDict):
    kind: Literal["leftStore"]
    store: str
    prefix: str



class NoteLeftOutSeed(TypedDict):
    kind: Literal["leftOutSeed"]
    task: str
    endpoint: str



class NoteKeptSchema(TypedDict):
    kind: Literal["keptSchema"]
    database: str
    fields: list[str]



class NoteExternalPolicy(TypedDict):
    kind: Literal["externalPolicy"]
    mesh: str
    link: str | None
    additions: str



class NoteExcludedData(TypedDict):
    kind: Literal["excludedData"]
    data: Exclusion



class NoteEmptiedDisk(TypedDict):
    kind: Literal["emptiedDisk"]
    machine: str


_NoteDueMove = TypedDict("_NoteDueMove", {
    "from": str,
})


class NoteDueMove(_NoteDueMove):
    kind: Literal["dueMove"]
    volume: str
    to: str



class NoteDelegatedName(TypedDict):
    kind: Literal["delegatedName"]
    hostname: str
    records: list[Alias]



class NoteDatabaseMembers(TypedDict):
    kind: Literal["databaseMembers"]
    server: str
    members: list[DatabaseMember]
    synchronous: int



class NoteClusterFindings(TypedDict):
    kind: Literal["clusterFindings"]
    subject: str
    cluster: str
    findings: list[str]



class NoteClosedSsh(TypedDict):
    kind: Literal["closedSsh"]



class NoteClosedPort(TypedDict):
    kind: Literal["closedPort"]
    machine: str
    port: int
    callers: list[str]
    manager: str | None



class NoteCertificateRenewals(TypedDict):
    kind: Literal["certificateRenewals"]
    certificates: dict[str, RenewalWindow]
    isAttended: bool



class NoteAwaitedVersion(TypedDict):
    kind: Literal["awaitedVersion"]
    volume: str
    programs: list[str]



class NoteAttendedFailover(TypedDict):
    kind: Literal["attendedFailover"]
    server: str
    machines: list[str]



class NoteAdmission(TypedDict):
    kind: Literal["admission"]
    server: str
    admission: ServerAdmission


type Note = NoteUnplacedCopies | NoteSharedQuorum | NoteClosedPort | NoteUnencryptedPath | NoteResizedMachine | NoteVaryingQuota | NoteDueMove | NoteDatabaseMembers | NoteScheduled | NoteClusterFindings | NoteExternalPolicy | NoteOverlappingRange | NoteUnencryptedImport | NoteWidenedSchema | NoteUndeliveredMessages | NoteSharedArchives | NoteRestartedProgram | NoteOrderedBuilder | NoteUnreadQuota | NoteAwaitedVersion | NoteUnknownSites | NoteAttendedFailover | NoteUnsavedImages | NoteMeshPrerequisites | NoteRelayedTraffic | NoteWiderRules | NoteUnencryptedMount | NoteOpenMountTarget | NoteDelegatedName | NoteUnmanagedName | NoteCertificateRenewals | NoteUnreadTraffic | NoteUnroutedBucket | NoteMissingBucket | NoteUnusedVolume | NoteKeptSchema | NoteWithoutData | NoteAdmission | NoteUnarchived | NoteLeftStore | NoteRevokedGrant | NoteSharedPooler | NoteSharedServer | NoteYieldingUse | NoteReadOnlyTask | NoteLeftOutSeed | NotePartitionsByApply | NoteEmptiedDisk | NoteUnlistedQuota | NoteRemainingBackups | NoteWithoutController | NoteUnreadEntrance | NoteExcludedData | NoteUnreadGrants | NoteClosedSsh | NoteSilentDocker | NoteUnfinishedPlacement | NoteWithoutRetention



class NodePackage(TypedDict):
    """Build settings for a Node package."""

    path: str
    """Path of the project relative to the repository root."""
    cache: list[str]
    """Cache directories relative to the repository root, preserved between builds. (default: [])"""
    env: dict[str, Expression]
    """Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`. (default: {})"""
    secrets: dict[str, Expression]
    """Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable. (default: {})"""
    includeWorkspaceRoot: bool
    """Install the dependencies of a pnpm workspace's root too, for a build that runs tools declared there. npm, Yarn and Bun always install them. (default: false)"""
    build: NotRequired[list[str] | None]
    """Custom build command run after installing dependencies. Replaces the default build command."""
    images: NotRequired[BuildImages | None]
    """Builder and runtime base images pinned by digest. The builder provides the project's tools."""
    inputs: NotRequired[list[str] | None]
    """Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again."""
    packages: NotRequired[SystemPackages | None]
    """Debian packages installed in the builder or runtime image."""



class NextServer(TypedDict):
    id: NotRequired[str | None]



class NextHopPeering(TypedDict):
    peering: str



class NextHopNatGateway(TypedDict):
    natGateway: str



class NextHopMachine(TypedDict):
    machine: str



class NextHopInternetGateway(TypedDict):
    internetGateway: str



class NextHopInterface(TypedDict):
    interface: str



class NextHopAddress(TypedDict):
    address: str


type NextHop = NextHopAddress | NextHopInterface | NextHopInternetGateway | NextHopMachine | NextHopNatGateway | NextHopPeering



class NetworkSurvey(TypedDict):
    managed: list[str]
    resources: list[SurveyedNetwork]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]



class NetworkResourceSubnet(TypedDict):
    subnet: ObservedResourceSubnet



class NetworkResourceRouteTable(TypedDict):
    routeTable: RouteTable



class NetworkResourcePeering(TypedDict):
    peering: Peering



class NetworkResourceNetwork(TypedDict):
    network: ObservedResourceNetwork



class NetworkResourceNatGateway(TypedDict):
    natGateway: NatGateway



class NetworkResourceIpForwarding(TypedDict):
    ipForwarding: IpForwarding



class NetworkResourceFirewall(TypedDict):
    firewall: InternetAccessFirewall


type NetworkResource = NetworkResourceNetwork | NetworkResourceSubnet | NetworkResourceFirewall | NetworkResourceNatGateway | NetworkResourcePeering | NetworkResourceIpForwarding | NetworkResourceRouteTable



class NetworkProviderGoogleVpcFields(TypedDict):
    project: str
    credential: NotRequired[str | None]


NetworkProviderGoogleVpc = TypedDict("NetworkProviderGoogleVpc", {
    "google.vpc": NetworkProviderGoogleVpcFields,
})
"""Google Cloud VPC network of a project. Each of its subnets states a region."""



class NetworkProviderDigitaloceanVpcFields(TypedDict):
    region: str
    credential: NotRequired[str | None]


NetworkProviderDigitaloceanVpc = TypedDict("NetworkProviderDigitaloceanVpc", {
    "digitalocean.vpc": NetworkProviderDigitaloceanVpcFields,
})
"""DigitalOcean VPC network in one region."""



class NetworkProviderAzureVirtualNetworkFields(TypedDict):
    subscription: str
    resourceGroup: str
    region: str
    credential: NotRequired[str | None]


NetworkProviderAzureVirtualNetwork = TypedDict("NetworkProviderAzureVirtualNetwork", {
    "azure.virtualNetwork": NetworkProviderAzureVirtualNetworkFields,
})
"""Azure virtual network in one region of a resource group."""



class NetworkProviderAwsVpcFields(TypedDict):
    region: str
    credential: NotRequired[str | None]


NetworkProviderAwsVpc = TypedDict("NetworkProviderAwsVpc", {
    "aws.vpc": NetworkProviderAwsVpcFields,
})
"""Amazon VPC in one region."""


type NetworkProvider = NetworkProviderAwsVpc | NetworkProviderAzureVirtualNetwork | NetworkProviderDigitaloceanVpc | NetworkProviderGoogleVpc
"""Cloud provider, account, and location of the private network."""



class NetworkInterface(TypedDict):
    id: str
    primary: bool


type NeonSuspendTimeout = Literal["never"] | str
"""Time such as `5m`, or `never` for compute that always runs."""



class NeonPostgres(TypedDict):
    """PostgreSQL in a Neon project of its own. Its compute follows the load and suspends while nobody uses it. New servers run PostgreSQL 18 unless the instance states `major`, take queues and streams from PostgreSQL 19, and require databases without schema files. A database with queues or streams keeps its compute running."""

    region: str
    """The Neon region ID, such as `aws-eu-central-1`."""
    size: NeonAutoscaling
    """Range of compute units that the server scales within. Equal limits keep one size."""
    admits: NotRequired[list[Admission] | None]
    """Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. An empty list admits those machines alone. Requires a Neon plan with IP Allow. Omit to accept every address, with the password and TLS as protection."""
    credential: NotRequired[str | None]
    """Credential variable prefix for Neon."""
    organization: NotRequired[str | None]
    """Neon organization ID. Omit it when the API key reaches exactly one organization."""
    suspendTimeout: NotRequired[NeonSuspendTimeout | None]
    """Time without use after which compute suspends, or `never`. The next connection starts it again. Omit to leave the setting of the server as it is, which for a new one is the default of your Neon plan."""



class NeonAutoscaling(TypedDict):
    """Smallest and largest compute of a Neon server."""

    min: float
    max: float



class NeedUntil(TypedDict):
    until: str



class NeedReservedFields(TypedDict):
    request: str



class NeedReserved(TypedDict):
    reserved: NeedReservedFields



class NeedReleasedFields(TypedDict):
    request: str



class NeedReleased(TypedDict):
    released: NeedReleasedFields


type NeedName = Literal["recent", "requested", "proven"] | str



class NeedHeld(TypedDict):
    held: Hold


type Need = NeedUntil | NeedHeld | NeedReserved | NeedReleased | NeedName



class NativeScope(TypedDict):
    provider: str
    location: Location



class NatGateway(TypedDict):
    integrity: Integrity
    """(default: \"intact\")"""
    size: int | None
    placements: list[Placement]
    uplink: str | None
    addresses: list[str]
    timeouts: TimeoutSeconds



class Nat(TypedDict):
    """Gateway through which machines without a public address reach the internet."""

    addresses: list[str]
    """Allocated, unassigned public IPv4 addresses of the provider account. DigitalOcean takes one, Azure up to 16. Omit to let the provider choose. (default: [])"""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    size: NotRequired[int | None]
    """Size of a DigitalOcean gateway, required for a new one. The other providers sell no sizes."""
    uplink: NotRequired[str | None]
    """Range of another subnet that holds the AWS gateway and has its own way to the internet. State it for a subnet in a constrained Availability Zone, where AWS supports no gateway."""



class NamedVolume(TypedDict):
    volume: str
    place: VolumePlace
    archive: NotRequired[str | None]
    on: NotRequired[list[str]]


type MoveStage = Literal["reserved", "closing", "frozen", "copied"] | str



class Move(TypedDict):
    to: str
    since: str
    beside: NamedVolume
    stage: VolumeMoveStage



class MountStatus(TypedDict):
    filesystem: str
    server: str
    encryption: str
    isMounted: bool
    address: NotRequired[str | None]



class MountPoint(TypedDict):
    replica: Replica
    path: str



class Monitoring(TypedDict):
    """Unattended alert policy and placement."""

    disabled: list[DefaultAlert]
    """Default rules to disable. A metric alert can also replace a default rule by name. (default: [])"""
    heartbeat: NotRequired[Heartbeat | None]
    """Ping an external uptime receiver after a successful evaluation."""
    keep: NotRequired[str | None]
    """Time to keep recovered alerts and their evidence. Omit for 90 days."""
    probeFrom: NotRequired[str | None]
    """Machine that probes routes and objectives from outside their entrances. Omit to use the first shared store that is no entrance and answers, or the first other machine in name order."""
    rehearsals: NotRequired[Rehearsals | None]
    """Restore scheduled copies into disposable instances, and with `continuous` replay each PostgreSQL server to its newest instant beside it. Reports stale rehearsals."""


type MissingArchive = Literal["destination", "schedule"] | str


type MissedTimes = Literal["newest", "all", "skip"] | str



class MetricsInput(TypedDict, closed=True):
    environment: NotRequired[str]
    history: NotRequired[str | None]
    otlp: NotRequired[bool]
    """(default: false)"""
    retain: NotRequired[bool]
    """(default: false)"""



class MetricsCollection(TypedDict):
    namespace: str
    environment: str
    machines: dict[str, MachineSample]
    prometheus: list[CollectionReading]



class MessageBindingStreamFields(TypedDict):
    retention: str
    partition: int | None
    size: str | None



class MessageBindingStream(TypedDict):
    name: str
    native: str
    stream: MessageBindingStreamFields



class MessageBindingQueueFields(TypedDict):
    retention: str
    senders: dict[str, DirectSender]



class MessageBindingQueue(TypedDict):
    name: str
    native: str
    queue: MessageBindingQueueFields



class MessageBindingForwarded(TypedDict):
    name: str
    native: str
    forwarded: str


type MessageBinding = MessageBindingQueue | MessageBindingStream | MessageBindingForwarded


type Message = bool | dict[str, JsonValue]
"""JSON Schema of a message, as `schemars`, Pydantic, Zod or `JsonSchemaExporter` writes it. Draft 2020-12, with every `$ref` inside the schema itself."""



class MeshWireguardNetworkFields(TypedDict):
    port: int
    """UDP port at which machines reach each other. `apply` opens it in the networks it creates, and on machines with `upkeep.firewall` for the others alone. (default: 51820)"""
    mtu: int
    """Largest packet inside the network in bytes. The default passes every usual path. State `1420` where all machines reach each other with packets of 1500 bytes, and up to `8921` in a network with jumbo frames. (default: 1280)"""
    range: NotRequired[str | None]
    """Private IPv4 range that numbers the machines, such as `10.77.0.0/24`. By default, the engine picks one that no machine and no declared network uses, and keeps it."""
    relay: NotRequired[str | None]
    """Machine that forwards between two others when neither has an address that the other reaches. It can read what it forwards."""


MeshWireguardNetwork = TypedDict("MeshWireguardNetwork", {
    "wireguard.network": MeshWireguardNetworkFields,
})
"""WireGuard network between the machines themselves, without an account. Each machine makes its private key and keeps it."""



class MeshTailscaleTailnetFields(TypedDict):
    tailnet: str
    credential: NotRequired[str | None]
    tags: NotRequired[list[str]]
    """Tags with which machines join. The policy file of the tailnet has to name an owner for each. Without a tag, a machine belongs to the user of the credential, and its login expires."""


MeshTailscaleTailnet = TypedDict("MeshTailscaleTailnet", {
    "tailscale.tailnet": MeshTailscaleTailnetFields,
})
"""Tailscale network, reached with the account that owns it."""



class MeshNetbirdNetworkFields(TypedDict):
    endpoint: str
    """Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract."""
    credential: NotRequired[str | None]
    groups: NotRequired[list[str]]
    """Names of the groups that machines join. Policies of the network admit these groups."""


MeshNetbirdNetwork = TypedDict("MeshNetbirdNetwork", {
    "netbird.network": MeshNetbirdNetworkFields,
})
"""NetBird network, hosted or on your own server."""


type Mesh = MeshTailscaleTailnet | MeshNetbirdNetwork | MeshWireguardNetwork
"""Encrypted network that connects the machines of an environment across suppliers."""



class Memory(TypedDict):
    totalBytes: int
    availableBytes: int | None
    swap: NotRequired[Swap | None]



class MemberStatus(TypedDict):
    votes: bool
    release: NotRequired[str | None]



class MemberServiceStopped(TypedDict):
    state: Literal["stopped"]



class MemberServiceStarting(TypedDict):
    state: Literal["starting"]
    until: str



class MemberServiceServing(TypedDict):
    state: Literal["serving"]



class MemberServiceLeaving(TypedDict):
    state: Literal["leaving"]
    until: str


type MemberService = MemberServiceStarting | MemberServiceLeaving | MemberServiceServing | MemberServiceStopped


type MemberRole = Literal["included", "required", "affected"] | str


type MemberReasonName = Literal["chosen", "absent", "retained"] | str


type MemberReason = MemberLink | MemberReasonName


_MemberLink = TypedDict("_MemberLink", {
    "from": str,
})


class MemberLink(_MemberLink):
    relation: Relation
    to: str



class MemberDuty(TypedDict):
    settings: str
    engine: str



class MemberCopiesNumbered(TypedDict):
    numbered: int



class MemberCopiesCountedFields(TypedDict):
    wanted: int
    ready: int
    until: str | None



class MemberCopiesCounted(TypedDict):
    counted: MemberCopiesCountedFields


type MemberCopies = MemberCopiesNumbered | MemberCopiesCounted



class Measurements(TypedDict):
    time: str
    cpu: dict[str, JsonValue]
    cores: Cores | None
    online_cpus: int | None
    throttling: dict[str, int | None] | None
    memory_bytes: int | None
    working_set_bytes: int | None
    rss_bytes: int | None
    memory_limit_hits: int | None
    minor_faults: int | None
    major_faults: int | None
    tasks: int | None
    networks: dict[str, dict[str, int | None]] | None
    disk_bytes: list[dict[str, JsonValue]] | None



class MeasureInterval(TypedDict):
    low: float
    high: float


type Manager = Literal["launchd", "systemd"] | str



class MaintenanceReport(TypedDict):
    environment: str
    window: Window | None
    hosts: dict[str, HostUpdate]
    pending: str | None
    deferred: dict[str, str]



class MaintainInput(TypedDict, closed=True):
    environment: str



class MachineSurvey(TypedDict):
    managed: list[str]
    resources: list[SurveyedMachine]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]



class MachineStatusOrdered(TypedDict):
    requiresAction: bool
    missesController: bool
    state: Literal["ordered"]
    since: str
    awaiting: NotRequired[list[Data]]
    contact: NotRequired[Contact | None]
    entrance: NotRequired[ClosedEntrance | None]
    fences: NotRequired[dict[str, Fenced]]
    mounts: NotRequired[list[MountStatus]]
    stage: NotRequired[str | None]
    successor: NotRequired[NextServer | None]
    updated: NotRequired[HostUpdate | None]
    waiting: NotRequired[Waiting | None]



class MachineStatusOff(TypedDict):
    requiresAction: bool
    missesController: bool
    state: Literal["off"]
    since: str
    awaiting: NotRequired[list[Data]]
    contact: NotRequired[Contact | None]
    entrance: NotRequired[ClosedEntrance | None]
    fences: NotRequired[dict[str, Fenced]]
    mounts: NotRequired[list[MountStatus]]
    stage: NotRequired[str | None]
    successor: NotRequired[NextServer | None]
    updated: NotRequired[HostUpdate | None]
    waiting: NotRequired[Waiting | None]



class MachineStatusLost(TypedDict):
    requiresAction: bool
    missesController: bool
    state: Literal["lost"]
    since: str
    confirmation: Confirmation
    awaiting: NotRequired[list[Data]]
    contact: NotRequired[Contact | None]
    entrance: NotRequired[ClosedEntrance | None]
    fences: NotRequired[dict[str, Fenced]]
    mounts: NotRequired[list[MountStatus]]
    stage: NotRequired[str | None]
    successor: NotRequired[NextServer | None]
    updated: NotRequired[HostUpdate | None]
    waiting: NotRequired[Waiting | None]



class MachineStatusInput(TypedDict, closed=True):
    environment: str



class MachineStatusCordoned(TypedDict):
    requiresAction: bool
    missesController: bool
    state: Literal["cordoned"]
    cause: ReplacementCause
    since: str
    awaiting: NotRequired[list[Data]]
    contact: NotRequired[Contact | None]
    entrance: NotRequired[ClosedEntrance | None]
    fences: NotRequired[dict[str, Fenced]]
    mounts: NotRequired[list[MountStatus]]
    stage: NotRequired[str | None]
    successor: NotRequired[NextServer | None]
    updated: NotRequired[HostUpdate | None]
    waiting: NotRequired[Waiting | None]



class MachineStatusActive(TypedDict):
    requiresAction: bool
    missesController: bool
    state: Literal["active"]
    awaiting: NotRequired[list[Data]]
    contact: NotRequired[Contact | None]
    entrance: NotRequired[ClosedEntrance | None]
    fences: NotRequired[dict[str, Fenced]]
    mounts: NotRequired[list[MountStatus]]
    stage: NotRequired[str | None]
    successor: NotRequired[NextServer | None]
    updated: NotRequired[HostUpdate | None]
    waiting: NotRequired[Waiting | None]



class MachineStatusAbsent(TypedDict):
    requiresAction: bool
    missesController: bool
    state: Literal["absent"]
    awaiting: NotRequired[list[Data]]
    contact: NotRequired[Contact | None]
    entrance: NotRequired[ClosedEntrance | None]
    fences: NotRequired[dict[str, Fenced]]
    mounts: NotRequired[list[MountStatus]]
    stage: NotRequired[str | None]
    successor: NotRequired[NextServer | None]
    updated: NotRequired[HostUpdate | None]
    waiting: NotRequired[Waiting | None]


type MachineStatus = MachineStatusCordoned | MachineStatusLost | MachineStatusOrdered | MachineStatusOff | MachineStatusAbsent | MachineStatusActive



class MachineService(TypedDict):
    image: str
    created: NotRequired[str | None]
    disk: NotRequired[DiskSpace | None]
    extensions: NotRequired[dict[str, list[ExtensionChange]] | None]
    outdatedCollations: NotRequired[dict[str, str]]
    outdatedIndexes: NotRequired[dict[str, OutdatedIndexes]]
    parameters: NotRequired[SettingChanges | None]
    pull: NotRequired[bool | None]
    runningImage: NotRequired[str | None]
    unresolvedMaintenance: NotRequired[dict[str, list[str]]]
    volume: NotRequired[str | None]



class MachineSample(TypedDict):
    host: CollectionReading
    readings: list[CollectionReading]



class MachineReturnInput(TypedDict, closed=True):
    environment: str
    machine: str



class MachineReport(TypedDict):
    environment: str
    machines: dict[str, MachineStatus]



class MachineReplaceReplacementOrdered(TypedDict):
    environment: str
    machine: str
    requiresAction: bool
    missesController: bool
    isOnlyEntrance: bool
    isPlanned: bool
    applied: bool
    state: Literal["ordered"]
    since: str
    abandoned: NotRequired[list[str]]
    archives: NotRequired[list[SelectedArchive]]
    awaiting: NotRequired[list[Data]]
    contact: NotRequired[Contact | None]
    entrance: NotRequired[ClosedEntrance | None]
    fences: NotRequired[dict[str, Fenced]]
    mounts: NotRequired[list[MountStatus]]
    stage: NotRequired[str | None]
    successor: NotRequired[NextServer | None]
    updated: NotRequired[HostUpdate | None]
    waiting: NotRequired[Waiting | None]



class MachineReplaceReplacementOff(TypedDict):
    environment: str
    machine: str
    requiresAction: bool
    missesController: bool
    isOnlyEntrance: bool
    isPlanned: bool
    applied: bool
    state: Literal["off"]
    since: str
    abandoned: NotRequired[list[str]]
    archives: NotRequired[list[SelectedArchive]]
    awaiting: NotRequired[list[Data]]
    contact: NotRequired[Contact | None]
    entrance: NotRequired[ClosedEntrance | None]
    fences: NotRequired[dict[str, Fenced]]
    mounts: NotRequired[list[MountStatus]]
    stage: NotRequired[str | None]
    successor: NotRequired[NextServer | None]
    updated: NotRequired[HostUpdate | None]
    waiting: NotRequired[Waiting | None]



class MachineReplaceReplacementLost(TypedDict):
    environment: str
    machine: str
    requiresAction: bool
    missesController: bool
    isOnlyEntrance: bool
    isPlanned: bool
    applied: bool
    state: Literal["lost"]
    since: str
    confirmation: Confirmation
    abandoned: NotRequired[list[str]]
    archives: NotRequired[list[SelectedArchive]]
    awaiting: NotRequired[list[Data]]
    contact: NotRequired[Contact | None]
    entrance: NotRequired[ClosedEntrance | None]
    fences: NotRequired[dict[str, Fenced]]
    mounts: NotRequired[list[MountStatus]]
    stage: NotRequired[str | None]
    successor: NotRequired[NextServer | None]
    updated: NotRequired[HostUpdate | None]
    waiting: NotRequired[Waiting | None]



class MachineReplaceReplacementCordoned(TypedDict):
    environment: str
    machine: str
    requiresAction: bool
    missesController: bool
    isOnlyEntrance: bool
    isPlanned: bool
    applied: bool
    state: Literal["cordoned"]
    cause: ReplacementCause
    since: str
    abandoned: NotRequired[list[str]]
    archives: NotRequired[list[SelectedArchive]]
    awaiting: NotRequired[list[Data]]
    contact: NotRequired[Contact | None]
    entrance: NotRequired[ClosedEntrance | None]
    fences: NotRequired[dict[str, Fenced]]
    mounts: NotRequired[list[MountStatus]]
    stage: NotRequired[str | None]
    successor: NotRequired[NextServer | None]
    updated: NotRequired[HostUpdate | None]
    waiting: NotRequired[Waiting | None]



class MachineReplaceReplacementActive(TypedDict):
    environment: str
    machine: str
    requiresAction: bool
    missesController: bool
    isOnlyEntrance: bool
    isPlanned: bool
    applied: bool
    state: Literal["active"]
    abandoned: NotRequired[list[str]]
    archives: NotRequired[list[SelectedArchive]]
    awaiting: NotRequired[list[Data]]
    contact: NotRequired[Contact | None]
    entrance: NotRequired[ClosedEntrance | None]
    fences: NotRequired[dict[str, Fenced]]
    mounts: NotRequired[list[MountStatus]]
    stage: NotRequired[str | None]
    successor: NotRequired[NextServer | None]
    updated: NotRequired[HostUpdate | None]
    waiting: NotRequired[Waiting | None]



class MachineReplaceReplacementAbsent(TypedDict):
    environment: str
    machine: str
    requiresAction: bool
    missesController: bool
    isOnlyEntrance: bool
    isPlanned: bool
    applied: bool
    state: Literal["absent"]
    abandoned: NotRequired[list[str]]
    archives: NotRequired[list[SelectedArchive]]
    awaiting: NotRequired[list[Data]]
    contact: NotRequired[Contact | None]
    entrance: NotRequired[ClosedEntrance | None]
    fences: NotRequired[dict[str, Fenced]]
    mounts: NotRequired[list[MountStatus]]
    stage: NotRequired[str | None]
    successor: NotRequired[NextServer | None]
    updated: NotRequired[HostUpdate | None]
    waiting: NotRequired[Waiting | None]


type MachineReplaceReplacement = MachineReplaceReplacementCordoned | MachineReplaceReplacementLost | MachineReplaceReplacementOrdered | MachineReplaceReplacementOff | MachineReplaceReplacementAbsent | MachineReplaceReplacementActive



class MachineReplaceInput(TypedDict, closed=True):
    environment: str
    machine: str
    abandon: NotRequired[list[str]]
    """(default: [])"""
    apply: NotRequired[bool]
    """(default: false)"""



class MachineRecoveryGroup(TypedDict):
    group: str


MachineRecoveryFormerHost = TypedDict("MachineRecoveryFormerHost", {
    "former-host": str,
})


type MachineRecovery = MachineRecoveryFormerHost | MachineRecoveryGroup | Literal["capacity"]



class MachinePoolCapacitySsh(TypedDict):
    """Existing machine reached over SSH."""

    ssh: Ssh


MachinePoolCapacityIncusMachine = TypedDict("MachinePoolCapacityIncusMachine", {
    "incus.machine": "IncusMachine",
})


MachinePoolCapacityHostingerVps = TypedDict("MachinePoolCapacityHostingerVps", {
    "hostinger.vps": "HostingerVps",
})


MachinePoolCapacityGoogleCompute = TypedDict("MachinePoolCapacityGoogleCompute", {
    "google.compute": "GoogleCompute",
})


MachinePoolCapacityDigitaloceanDroplet = TypedDict("MachinePoolCapacityDigitaloceanDroplet", {
    "digitalocean.droplet": "DigitaloceanDroplet",
})


MachinePoolCapacityAzureVirtualMachine = TypedDict("MachinePoolCapacityAzureVirtualMachine", {
    "azure.virtualMachine": "AzureVirtualMachine",
})


MachinePoolCapacityAwsEc2 = TypedDict("MachinePoolCapacityAwsEc2", {
    "aws.ec2": "AwsEc2",
})


type MachinePoolCapacity = MachinePoolCapacitySsh | MachinePoolCapacityDigitaloceanDroplet | MachinePoolCapacityAwsEc2 | MachinePoolCapacityAzureVirtualMachine | MachinePoolCapacityGoogleCompute | MachinePoolCapacityHostingerVps | MachinePoolCapacityIncusMachine
"""Server at a provider, or an existing machine reached over SSH."""



class MachinePool(TypedDict):
    """Machines that the engine orders while the others lack room, and retires once the work fits without them. Members are named after the pool, such as `machine:burst-1`."""

    id: str
    capacity: MachinePoolCapacity
    """Server that each member is, with its `launch` or `order`."""
    max: int
    """Most members at one time."""
    min: int
    """Members to keep while the work fits without them. Defaults to none. (default: 0)"""
    stabilization: str
    """Time for which the work has to fit without a member before it leaves. Defaults to 10 minutes. (default: \"10m\")"""
    connection: MachineConnection
    """SSH login, authentication, host verification, routing, and connection settings of each member. (default: {\"algorithms\":{\"cipher\":[],\"compression\":[],\"hostKey\":[],\"keyExchange\":[],\"mac\":[]},\"keepalive\":\"15s\",\"timeout\":\"30s\",\"unanswered\":3})"""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    boot: NotRequired[BootDisk | None]
    """Boot disk of each member at AWS, Azure, Google Cloud or Incus."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    site: NotRequired[str | None]
    """Place that fails as a whole and holds every member, such as a building. Defaults to the zone or region that the supplier names for each."""
    spend: NotRequired[Rate | None]
    """Most that all members may cost together. The engine then orders no member without a known price in this currency. Omit to limit their number alone."""
    upkeep: NotRequired[Upkeep]



class MachineLifecyclePersistentFields(TypedDict):
    local: LocalStorage



class MachineLifecyclePersistent(TypedDict):
    persistent: MachineLifecyclePersistentFields


type MachineLifecycleName = Literal["ephemeral", "prepaid"] | str


type MachineLifecycle = MachineLifecyclePersistent | MachineLifecycleName



class MachineFenceInput(TypedDict, closed=True):
    environment: str
    machine: str
    off: NotRequired[bool]
    """(default: false)"""



class MachineDrainInput(TypedDict, closed=True):
    environment: str
    machine: str
    off: NotRequired[bool]
    """(default: false)"""



class MachineDisk(TypedDict):
    id: str | None
    interface: str | None
    retention: DiskRetention
    boot: bool



class MachineConnection(TypedDict):
    """SSH authentication, host verification, and connection settings."""

    timeout: str
    """Timeout for connecting and authenticating. Defaults to 30 seconds. (default: \"30s\")"""
    keepalive: str
    """Interval of inactivity before sending an SSH keepalive. Defaults to 15 seconds. (default: \"15s\")"""
    unanswered: int
    """Consecutive unanswered keepalives before disconnecting. Defaults to 3. (default: 3)"""
    algorithms: SshAlgorithms
    """SSH algorithm preferences, ordered from most preferred to least preferred. (default: {\"cipher\":[],\"compression\":[],\"hostKey\":[],\"keyExchange\":[],\"mac\":[]})"""
    host: NotRequired[HostIdentity | None]
    """Expected SSH host key or certificate authority. Omit to record the host key on the first apply and require it on later connections."""
    identity: NotRequired[SshIdentity | None]
    """SSH login identity. Defaults to the private key stored under the machine name."""
    jump: NotRequired[str | None]
    """Machine in this environment to use as an SSH jump host."""
    port: NotRequired[int | None]
    """SSH port on a provider's server. Defaults to 22. New servers listen on it from their first boot, on Hostinger only by a post-install script."""
    private: NotRequired[bool | None]
    """Use a private address reachable from the engine. Defaults to the kind a new server launches with. On a server that exists, a public address comes before a private one."""
    sessions: NotRequired[int | None]
    """Maximum concurrent commands on the connection. Defaults to 10, the limit of an OpenSSH server that states none."""
    user: NotRequired[str | None]
    """Login on a provider's server. Defaults to `root`. AWS needs it stated. Azure, DigitalOcean and Google need one other than `root`, which Hostinger creates only by a post-install script."""



class MachineApplied(TypedDict):
    host: str
    services: list[PublishedService]
    processes: list[Launch]



class Machine(TypedDict):
    state: str
    power: PowerState
    lifecycle: MachineLifecycle
    disks: list[MachineDisk]
    interfaces: list[NetworkInterface]
    public: list[str]
    private: list[str]
    architectures: NotRequired[list[str]]
    gpus: NotRequired[int | None]
    hardwareWarning: NotRequired[str | None]
    memoryBytes: NotRequired[int | None]
    recovery: NotRequired[MachineRecovery | None]
    size: NotRequired[str | None]
    vcpus: NotRequired[int | None]



class LostCommitsExactlyFields(TypedDict):
    bytes: int
    until: str



class LostCommitsExactly(TypedDict):
    exactly: LostCommitsExactlyFields



class LostCommitsAtLeastFields(TypedDict):
    bytes: int
    until: str
    at: str



class LostCommitsAtLeast(TypedDict):
    atLeast: LostCommitsAtLeastFields


type LostCommits = LostCommitsExactly | LostCommitsAtLeast | Literal["nothing"]



class LogsInput(TypedDict, closed=True):
    name: str
    environment: NotRequired[str]
    since: NotRequired[str | None]
    tail: NotRequired[int | None]
    """Show only the last lines of each container, or every line with null (default: 100)"""
    timestamps: NotRequired[bool]
    """(default: false)"""
    until: NotRequired[str | None]



class Logs(TypedDict):
    """Log file limits for a Docker container or a launchd job."""

    maxSize: str
    """Log size before rotation. Defaults to 50 MB. (default: \"50000000\")"""
    maxFiles: int
    """Maximum number of files including the active log. By default only the active log remains. (default: 1)"""


type LoginStage = Literal["waiting", "issued", "ending"] | str


type LogSeverity = Literal["trace", "debug", "info", "warn", "error", "fatal"]



class LockWait(TypedDict):
    duration: float
    blockers: int
    has_prepared_blocker: bool
    blocker: OldestSession | None



class LockActivity(TypedDict):
    waits: int
    wait_duration: float
    fastpath_exceeded: int
    reset: str | None



class Location(TypedDict):
    region: NotRequired[str | None]
    zone: NotRequired[str | None]



class LocalValue(TypedDict):
    value: Expression
    """Value in named environments."""
    local: Expression
    """Value on the development computer."""


type LocalStorage = Literal["none", "temporary", "data"] | str


type LocalPostgresValue = str | int | bool



class LocalDocker(TypedDict):
    """Configuration for Docker on the development computer."""

    cpus: NotRequired[int | None]
    """Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default."""
    memory: NotRequired[str | None]
    """Memory for the Linux guest on macOS. Omit to use Lima's default."""
    start: NotRequired[DockerStart | None]
    """Automatic Docker startup policy. Omit to start Docker on first use."""



class Local(TypedDict):
    """Development configuration for the computer running the engine."""

    selfHosted: list[SelfHostedService]
    """Overrides for default self-hosted service implementations on the development computer. (default: [])"""
    instances: list[EnvironmentInstance]
    """Named local service instances. Individual requests without an assignment get their own instance. (default: [])"""
    volumes: list[EnvironmentVolume]
    """Named volumes held by the development computer's Docker engine. (default: [])"""
    docker: LocalDocker
    """Docker startup and macOS Linux guest settings. (default: {})"""
    postgres: dict[str, LocalPostgresValue]
    """Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default. (default: {})"""
    overrides: list[Override]
    """Settings of one app that differ here, and the objects its requests are bound to. (default: [])"""
    containers: list[EnvironmentContainer]
    """Containers to run on the development computer. (default: [])"""
    daemons: list[EnvironmentDaemon]
    """Programs to run under the development computer's service manager. (default: [])"""
    secrets: NotRequired[SecretSource | None]
    """Source of application values on this computer. Omit to inherit the backend's application source."""



class LiveTcp(TypedDict):
    """Passes once a port accepts a connection."""

    tcp: int
    every: NotRequired[str]
    """Time between two probes. Defaults to `10s`."""
    failures: NotRequired[int]
    """Failures in a row before the restart. Defaults to 3."""
    within: NotRequired[str]
    """Time one probe has to pass. Defaults to `2s`."""



class LiveHttp(TypedDict):
    """Passes once an HTTP request answers."""

    http: str
    every: NotRequired[str]
    """Time between two probes. Defaults to `10s`."""
    failures: NotRequired[int]
    """Failures in a row before the restart. Defaults to 3."""
    within: NotRequired[str]
    """Time one probe has to pass. Defaults to `2s`."""



class LiveGrpc(TypedDict):
    """Passes once the gRPC health service of the server answers `SERVING`."""

    grpc: str
    every: NotRequired[str]
    """Time between two probes. Defaults to `10s`."""
    failures: NotRequired[int]
    """Failures in a row before the restart. Defaults to 3."""
    within: NotRequired[str]
    """Time one probe has to pass. Defaults to `2s`."""



class LiveExec(TypedDict):
    """Passes once a command exits with success."""

    exec: list[str]
    every: NotRequired[str]
    """Time between two probes. Defaults to `10s`."""
    failures: NotRequired[int]
    """Failures in a row before the restart. Defaults to 3."""
    within: NotRequired[str]
    """Time one probe has to pass. Defaults to `2s`."""


type Live = LiveHttp | LiveGrpc | LiveTcp | LiveExec
"""The workload is restarted once the probe has failed this many times in a row."""



class Listed(TypedDict):
    environment: str
    previews: list[ReportSummary]


type LinkState = Literal["UP", "DOWN", "LOWERLAYERDOWN", "DORMANT", "TESTING", "NOTPRESENT", "UNKNOWN"] | str



class Limits(TypedDict):
    """Resource limits for a native service."""

    cpus: NotRequired[int | None]
    """Maximum CPU allocation."""
    files: NotRequired[int | None]
    """Maximum open file descriptors."""
    memory: NotRequired[str | None]
    """Maximum memory usage."""



class Limit(TypedDict):
    side: Side
    value: float
    held: TelemetryRetentionDuration
    fresh_for: TelemetryRetentionDuration



class LifetimeExpiringFields(TypedDict):
    time: str
    """Lifetime before automatic removal."""
    renew: NotRequired[bool]
    """Start the time again at each new connection from outside the container's network. By default the time runs out regardless of use."""



class LifetimeExpiring(TypedDict):
    """Remove once the time has passed."""

    expiring: LifetimeExpiringFields


type Lifetime = LifetimeExpiring | Literal["stable"]
"""When the engine removes a container."""



class LifecycleStop(TypedDict):
    """Shutdown signal and time before forced termination."""

    within: str
    """Grace period before forced termination. Defaults to 10 seconds. (default: \"10s\")"""
    signal: NotRequired[LifecycleSignal | None]
    """Initial shutdown signal. Defaults to `TERM` or the container image's stop signal."""


type LifecycleSignal = Literal["HUP", "INT", "QUIT", "KILL", "USR1", "USR2", "TERM", "WINCH"] | str
"""Shutdown signal name without the `SIG` prefix."""



class LentObject(TypedDict):
    object: str
    consumer: str
    terms: Terms
    permit: Permit
    logins: list[LoginStage]
    programs: dict[str, ProgramUse]
    unusedSince: NotRequired[str | None]



class Launch(TypedDict):
    reference: str
    target: str | None
    replica: int | None
    copies: int
    id: str
    release: str | None
    port: int | None
    image: str
    endpoint: str | None



class LatencyEstimate(TypedDict):
    value: float
    low: float | None
    high: float | None



class Latency(TypedDict):
    succeeded: int
    failed: int
    unknown: int
    p50: LatencyEstimate | None
    p95: LatencyEstimate | None
    p99: LatencyEstimate | None


type Language = Literal["typescript", "python", "csharp", "rust"]



class Kv(TypedDict):
    """Durable key-value storage with isolated keys and pub/sub channels."""

    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    copies: NotRequired[BucketCopies | None]
    """What a sanitized copy of these keys leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""



class Kubernetes(TypedDict):
    """Cluster your team runs. The engine changes its own objects there and leaves nodes, add-ons and other workloads alone. Supply its kubeconfig as `ZIRBANA_CLUSTER_<NAME>_KUBECONFIG`."""

    egress: list[str]
    """Source ranges of connections that leave the cluster. Databases and firewalls outside it admit these ranges. With a range of a declared network, its programs reach the machines there at private addresses. (default: [])"""
    context: NotRequired[str | None]
    """Context of the kubeconfig. Omit to use its current context."""



class Keyspace(TypedDict):
    keys: int
    expires: int
    avg_ttl: int
    hashes_with_expiring_fields: int


type K3sSettingItem = str | int | bool


type K3sSetting = str | int | bool | list[K3sSettingItem]
"""Value of a K3s option, or a list for an option that repeats."""



class K3s(TypedDict):
    """K3s on machines of this environment. The engine installs its members, upgrades and replaces them one at a time and keeps the quorum of its control plane."""

    version: str
    """Release to run, such as `v1.37.4+k3s1`. Change it to upgrade, by one minor version at a time."""
    servers: list[str]
    """Machines of the control plane, each with a copy of the cluster's state. Three keep it available after losing one, five after losing two."""
    agents: list[str]
    """Machines that run workloads alone. (default: [])"""
    pods: str
    """IPv4 range of the pods, of which each member takes a `/24`. It overlaps no network that the members reach. A cluster keeps the range it started with. (default: \"10.42.0.0/16\")"""
    services: str
    """IPv4 range of the services. It overlaps no network that the members reach. A cluster keeps the range it started with. (default: \"10.43.0.0/16\")"""
    settings: dict[str, K3sSetting]
    """Further options of K3s for every member, by their names in its configuration file, such as `kube-apiserver-arg`. K3s checks their values when a member starts, and only logs a warning for a name it does not know. The engine refuses the options it sets itself. By default, `disable` leaves out Traefik and the load balancer of K3s. (default: {})"""



class Join(TypedDict):
    parts: list[Expression]



class JobStatusPendingFields(TypedDict):
    leased: bool



class JobStatusPending(TypedDict):
    pending: JobStatusPendingFields



class JobStatusFailedFields(TypedDict):
    at: str
    cause: DeadLetterCause
    failure: NotRequired[str | None]



class JobStatusFailed(TypedDict):
    failed: JobStatusFailedFields



class JobStatusCompletedFields(TypedDict):
    at: str



class JobStatusCompleted(TypedDict):
    completed: JobStatusCompletedFields



class JobStatusCancelledFields(TypedDict):
    at: str



class JobStatusCancelled(TypedDict):
    cancelled: JobStatusCancelledFields


type JobStatus = JobStatusPending | JobStatusCompleted | JobStatusFailed | JobStatusCancelled



class IpForwarding(TypedDict):
    network: str
    enabled: bool
    marked: bool
    nextHops: list[NextHop]



class InventoryObjectIdentity(TypedDict):
    id: str
    immutable: str



class InventoryInput(TypedDict, closed=True):
    environment: str
    undeclared: NotRequired[bool]
    """(default: false)"""



class InventoryDifferenceInventoryObjectTable(TypedDict):
    kind: Literal["table"]
    name: str



class InventoryDifferenceInventoryObjectSubscription(TypedDict):
    kind: Literal["subscription"]
    name: str



class InventoryDifferenceInventoryObjectSequence(TypedDict):
    kind: Literal["sequence"]
    name: str



class InventoryDifferenceInventoryObjectMaterializedView(TypedDict):
    kind: Literal["materialized-view"]
    name: str



class InventoryDifferenceInventoryObjectLocale(TypedDict):
    kind: Literal["locale"]
    name: str



class InventoryDifferenceInventoryObjectLargeObjects(TypedDict):
    kind: Literal["large-objects"]



class InventoryDifferenceInventoryObjectExtensionTable(TypedDict):
    kind: Literal["extension-table"]
    name: str



class InventoryDifferenceInventoryObjectExtension(TypedDict):
    kind: Literal["extension"]
    name: str



class InventoryDifferenceInventoryObjectContents(TypedDict):
    kind: Literal["contents"]
    name: str


type InventoryDifferenceInventoryObject = InventoryDifferenceInventoryObjectLocale | InventoryDifferenceInventoryObjectSequence | InventoryDifferenceInventoryObjectTable | InventoryDifferenceInventoryObjectContents | InventoryDifferenceInventoryObjectExtensionTable | InventoryDifferenceInventoryObjectExtension | InventoryDifferenceInventoryObjectMaterializedView | InventoryDifferenceInventoryObjectSubscription | InventoryDifferenceInventoryObjectLargeObjects



class InventoryDifference(TypedDict):
    object: InventoryDifferenceInventoryObject
    expected: JsonValue
    actual: JsonValue



class Inventory(TypedDict):
    machines: MachineSurvey
    disks: DiskSurvey | None
    snapshots: SnapshotSurvey | None
    images: ImageSurvey | None
    addresses: AddressSurvey | None



class InternetAccessFirewall(TypedDict):
    subnets: list[str] | None
    ingress: list[IngressRule]
    blocked: list[list[IngressRule | str]]
    unmanaged: list[IngressRule]
    undecoded: list[str]
    exposes_machines: NotRequired[bool]
    guards: NotRequired[dict[str, str]]
    internet_gateway: NotRequired[str | None]



class InternetAccess(TypedDict):
    operators: list[IngressRule]
    desired: list[IngressRule]
    ready: bool
    observed: InternetAccessFirewall



class InterfaceLink(TypedDict):
    kind: NotRequired[str | None]



class InterfaceAddress(TypedDict):
    ip: str
    prefix: int
    scope: AddressScope | None
    dadFailed: NotRequired[bool]
    deprecated: NotRequired[bool]
    temporary: NotRequired[bool]
    tentative: NotRequired[bool]



class InterfaceActivity(TypedDict):
    receivedBytes: int
    receiveErrors: int
    sentBytes: int
    sendErrors: int



class Interface(TypedDict):
    index: int
    name: str
    mtu: int | None
    state: LinkState
    """(default: \"UNKNOWN\")"""
    addresses: list[InterfaceAddress]
    """(default: [])"""
    link: NotRequired[InterfaceLink | None]


type Integrity = Literal["intact", "stale", "ended"] | str


type Instrument = Literal["counter", "up_down_counter", "gauge", "delta", "up_down_delta"] | str



class InstanceMember(TypedDict):
    directory: NotRequired[str | None]
    duty: NotRequired[MemberDuty | None]
    fronts: NotRequired[dict[str, int]]
    hasCertificate: NotRequired[bool]
    ports: NotRequired[dict[str, int]]
    slot: NotRequired[str | None]
    volume: NotRequired[VolumeSource | None]


type InstanceEngine = Literal["seaweedfs", "rustfs"] | str



class InspectionRecord(TypedDict):
    current: RecordRequest | None
    abandoned: list[RecordRequest]
    latest: RecordRequest | None



class InspectionHolder(TypedDict):
    user: str
    host: str
    program: str
    command: str
    started: str



class Inspection(TypedDict):
    backend: str
    environment: str
    holders: list[InspectionHolder]
    state: StateRecord | None
    readers: NotRequired[str | None]



class Inputs(TypedDict):
    files: NotRequired[dict[str, Input]]
    variables: NotRequired[dict[str, Input]]



class InputVaries(TypedDict):
    type: Encoding
    declared: str
    state: Literal["varies"]
    content: NotRequired[str | None]
    sources: NotRequired[list[InputSource]]



class InputSourceSecret(TypedDict):
    secret: str



class InputSourceOutput(TypedDict):
    output: Output


type InputSource = InputSourceOutput | InputSourceSecret



class InputPrivate(TypedDict):
    type: Encoding
    declared: str
    state: Literal["private"]
    content: NotRequired[str | None]
    sources: NotRequired[list[InputSource]]



class InputPending(TypedDict):
    type: Encoding
    declared: str
    state: Literal["pending"]
    needs: dict[str, list[str]]
    content: NotRequired[str | None]
    sources: NotRequired[list[InputSource]]



class InputNull(TypedDict):
    type: Encoding
    declared: str
    state: Literal["null"]
    content: NotRequired[str | None]
    sources: NotRequired[list[InputSource]]


type InputKnownValue = str | int | bool



class InputKnown(TypedDict):
    type: Encoding
    declared: str
    state: Literal["known"]
    content: NotRequired[str | None]
    sources: NotRequired[list[InputSource]]
    value: NotRequired[InputKnownValue | None]



class InputFailed(TypedDict):
    type: Encoding
    declared: str
    state: Literal["failed"]
    reason: str
    content: NotRequired[str | None]
    sources: NotRequired[list[InputSource]]


type Input = InputPending | InputFailed | InputKnown | InputPrivate | InputNull | InputVaries



class InitInstallation(TypedDict):
    file: str
    excluded: list[str]
    backend: str
    apps: dict[str, str]
    skipped: dict[str, str]
    environment: str | None
    domain: str | None



class InitInput(TypedDict, closed=True):
    app: NotRequired[str | None]
    language: NotRequired[Language | None]
    name: NotRequired[str | None]
    port: NotRequired[int | None]
    remote: NotRequired[DeploymentServer | None]
    """The machine to deploy to"""



class IngressRule(TypedDict):
    protocol: Protocol
    source: str


type IngressEntrancesItem = Gateway | IngressEntrance | str


type IngressEntrances = Gateway | IngressEntrance | str | list[IngressEntrancesItem]
"""Machines that answer the requests, each with all routes and certificates, and gateways of Kubernetes clusters. DNS records lead to every one of them. Several keep the routes up when one is lost. State a machine with `addresses` where others than its own lead to it."""



class IngressEntrance(TypedDict):
    """Machine that receives requests at addresses other than its own, as behind address translation or a load balancer."""

    machine: str
    addresses: list[str]
    """Stable IPv4 and IPv6 addresses that DNS records lead to, in place of the public addresses of the machine."""



class Ingress(TypedDict):
    """Entrances that receive the requests for every route, and what holds for all of them."""

    entrances: IngressEntrances
    """Machines that answer the requests, each with all routes and certificates, and gateways of Kubernetes clusters. DNS records lead to every one of them. Several keep the routes up when one is lost. State a machine with `addresses` where others than its own lead to it."""
    certificates: NotRequired[Acme | None]
    """Account that orders the certificates of public routes, and of private routes in a zone at its provider. Omit to answer public routes over HTTP. The environment's own authority issues to all other private routes."""
    trustedProxies: NotRequired[list[str]]
    """Address ranges of proxies and load balancers in front of the entrances. Apps get the address and scheme of a visitor from what these forward. The same headers from anybody else are dropped. Omit when visitors connect directly."""
    ttl: NotRequired[int | None]
    """Time to live for managed DNS records, in seconds. Amazon Route 53, Cloud DNS, Azure DNS and DigitalOcean need one."""



class IndicatorRequestsFields(TypedDict):
    to: str
    within: NotRequired[str | None]
    """Time within which an answer is good, such as `300ms`. Omit to count failures alone."""



class IndicatorRequests(TypedDict):
    """Requests that visitors send to a process or container over its routes, counted by the proxy. An answer with status 500 or above is bad."""

    requests: IndicatorRequestsFields



class IndicatorProbeFields(TypedDict):
    endpoint: str
    """An HTTP, HTTPS, TCP, or TLS endpoint. TCP endpoints include the port."""
    every: str
    on: NotRequired[str | None]
    """Machine that runs this probe. Defaults to the machine that probes routes."""
    timeout: NotRequired[str | None]
    """Maximum time to wait for an answer. Defaults to the check interval."""



class IndicatorProbe(TypedDict):
    """Checks of an endpoint, one in each interval. Any failure in an interval counts once."""

    probe: IndicatorProbeFields


type Indicator = IndicatorProbe | IndicatorRequests
"""Answers that an objective counts."""



class IncusMachine(TypedDict):
    """Virtual machine in an Incus project. Without `launch`, the plan reads its capacity and creates nothing."""

    endpoint: IncusEndpoint
    project: str
    cpus: NotRequired[int | None]
    credential: NotRequired[str | None]
    launch: NotRequired[IncusLaunch | None]
    """Image and network of the VM to create."""
    memory: NotRequired[str | None]
    """Memory limit of the VM."""
    pool: NotRequired[str | None]
    """Storage pool of the machine's independent disks."""



class IncusLaunch(TypedDict):
    """Image and network of an Incus VM to create."""

    image: str
    """The image fingerprint or alias."""
    profiles: list[str]
    """Incus profiles. Omit to use those of the image, or `default`. (default: [])"""
    network: NotRequired[str | None]
    """An existing Incus network. Omit to use the network of the profiles."""
    remote: NotRequired[str | None]
    """Simple streams server that holds the image. Omit to use an image of the Incus server."""



class IncusEndpointUnix(TypedDict):
    unix: str



class IncusEndpointHttps(TypedDict):
    https: str


type IncusEndpoint = IncusEndpointUnix | IncusEndpointHttps


_ImportReportCallerPathRoute = TypedDict("_ImportReportCallerPathRoute", {
    "from": list[str] | None,
})


class ImportReportCallerPathRoute(_ImportReportCallerPathRoute):
    through: str | None
    carrier: Carrier
    to: RouteAttachment | None


_ImportReportCallerPath = TypedDict("_ImportReportCallerPath", {
    "from": str,
})


class ImportReportCallerPath(_ImportReportCallerPath):
    caller: str
    server: str
    route: ImportReportCallerPathRoute
    encryption: Encryption
    to: NotRequired[str | None]



class ImportReport(TypedDict):
    missing: NotRequired[Absence | None]
    object: NotRequired[str | None]
    paths: NotRequired[list[ImportReportCallerPath]]
    terms: NotRequired[Terms | None]



class Import(TypedDict):
    environment: str
    releases: list[Deployment]
    exported: dict[str, Export]



class ImagesInput(TypedDict, closed=True):
    apply: NotRequired[bool]
    """(default: false)"""



class ImageSurvey(TypedDict):
    managed: list[str]
    resources: list[SurveyedImage]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]



class ImageReport(TypedDict):
    backend: str
    applied: bool
    repositories: list[RepositoryReport]
    obstacles: list[ImageObstacle]



class ImageReasonRelease(TypedDict):
    release: list[Consumer]



class ImageReasonPlanFields(TypedDict):
    id: str
    saved: InspectionHolder



class ImageReasonPlan(TypedDict):
    plan: ImageReasonPlanFields



class ImageReasonArchiveFields(TypedDict):
    subject: str
    until: str



class ImageReasonArchive(TypedDict):
    archive: ImageReasonArchiveFields


type ImageReason = ImageReasonArchive | ImageReasonRelease | ImageReasonPlan | Literal["definition"]



class ImageObstacleUnsharedFields(TypedDict):
    backend: str



class ImageObstacleUnshared(TypedDict):
    unshared: ImageObstacleUnsharedFields



class ImageObstacleUnreadFields(TypedDict):
    subject: str
    failure: Failure[None]



class ImageObstacleUnread(TypedDict):
    unread: ImageObstacleUnreadFields



class ImageObstacleClaimedFields(TypedDict):
    subject: str
    holder: InspectionHolder



class ImageObstacleClaimed(TypedDict):
    claimed: ImageObstacleClaimedFields


type ImageObstacle = ImageObstacleUnread | ImageObstacleClaimed | ImageObstacleUnshared



class ImageNeed(TypedDict):
    environment: Partition | None
    owner: str
    reason: ImageReason



class HttpArguments(TypedDict, closed=True):
    expectFrom: NotRequired[str | None]
    expectTo: NotRequired[str | None]
    headers: NotRequired[list[str]]
    method: NotRequired[str | None]



class HostingerVps(TypedDict):
    """A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing."""

    plan: str
    """The billing catalog item ID of the VPS plan."""
    credential: NotRequired[str | None]
    """Credential variable prefix for Hostinger."""
    dataCenter: NotRequired[int | None]
    """The VPS data center ID. Omit it to discover every VPS data center the account can see. Required with `order`."""
    order: NotRequired[HostingerOrder | None]



class HostingerOrder(TypedDict):
    """Purchase and set up a prepaid VPS in the selected data center."""

    price: str
    """The catalog price item ID including the selected currency and prepaid term."""
    template: int
    paymentMethod: NotRequired[int | None]
    postInstallScript: NotRequired[int | None]



class HostingUnserved(TypedDict):
    unserved: ServiceEngine



class HostingProviderFields(TypedDict):
    offering: HostedService
    major: int | None



class HostingProvider(TypedDict):
    provider: HostingProviderFields



class HostingMachinesFields(TypedDict):
    engine: ServiceEngine
    on: list[str]



class HostingMachines(TypedDict):
    machines: HostingMachinesFields


type Hosting = HostingMachines | HostingProvider | HostingUnserved


HostedServiceNeonPostgres = TypedDict("HostedServiceNeonPostgres", {
    "neon.postgres": NeonPostgres,
})


HostedServiceGoogleCloudSql = TypedDict("HostedServiceGoogleCloudSql", {
    "google.cloudSql": "GoogleCloudSql",
})


HostedServiceDigitaloceanSpaces = TypedDict("HostedServiceDigitaloceanSpaces", {
    "digitalocean.spaces": ObjectStorage,
})
"""DigitalOcean Spaces for app object storage. Provisioning is unavailable."""


HostedServiceDigitaloceanPostgres = TypedDict("HostedServiceDigitaloceanPostgres", {
    "digitalocean.postgres": "DigitaloceanPostgres",
})


HostedServiceCloudflareObjectStorageFields = TypedDict("HostedServiceCloudflareObjectStorageFields", {})


HostedServiceCloudflareObjectStorage = TypedDict("HostedServiceCloudflareObjectStorage", {
    "cloudflare.objectStorage": HostedServiceCloudflareObjectStorageFields,
})
"""Cloudflare R2 for app object storage. Provisioning is unavailable."""


HostedServiceAzureFlexibleServer = TypedDict("HostedServiceAzureFlexibleServer", {
    "azure.flexibleServer": "AzureFlexibleServer",
})


HostedServiceAwsRds = TypedDict("HostedServiceAwsRds", {
    "aws.rds": "AwsRds",
})


HostedServiceAwsObjectStorage = TypedDict("HostedServiceAwsObjectStorage", {
    "aws.objectStorage": ObjectStorage,
})
"""Amazon S3 for app object storage. Provisioning is unavailable."""


type HostedService = HostedServiceAwsRds | HostedServiceAzureFlexibleServer | HostedServiceGoogleCloudSql | HostedServiceDigitaloceanPostgres | HostedServiceNeonPostgres | HostedServiceAwsObjectStorage | HostedServiceDigitaloceanSpaces | HostedServiceCloudflareObjectStorage
"""Hosted service for a resource category. Regional offerings specify their own provider and region."""



class HostedServerOrigin(TypedDict):
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""



class HostedServer(TypedDict):
    instance: str
    resource: str
    provider: HostedService
    major: int
    consumers: list[str]
    origin: HostedServerOrigin
    branch: NotRequired[ServerBranch | None]



class HostUpdate(TypedDict):
    hostKey: str
    at: str
    outcome: UpdateOutcome


type HostSetting = Literal["mounts", "exports", "firewall", "sysctls"] | str


type HostSampleUptimeSeconds = UnavailableReading | float


type HostSamplePressureMemory = Pressure | UnavailableReading


type HostSamplePressureIo = Pressure | UnavailableReading


type HostSamplePressureCpu = Pressure | UnavailableReading



class HostSamplePressure(TypedDict):
    cpu: NotRequired[HostSamplePressureCpu]
    io: NotRequired[HostSamplePressureIo]
    memory: NotRequired[HostSamplePressureMemory]


type HostSampleMemory = Memory | UnavailableReading


type HostSampleLoad = UnavailableReading | list[float]


type HostSampleInterfaces = UnavailableReading | dict[str, InterfaceActivity]


type HostSampleFilesystems = UnavailableReading | list[Filesystem]


type HostSampleDistribution = Distribution | UnavailableReading


type HostSampleDisks = UnavailableReading | dict[str, DiskActivity]


type HostSampleCpus = UnavailableReading | int


type HostSampleCpuSeconds = UnavailableReading | dict[str, float]


type HostSampleBootId = UnavailableReading | str



class HostSample(TypedDict):
    observed: str
    architecture: str
    operatingSystem: str
    kernel: str
    distribution: HostSampleDistribution
    bootId: HostSampleBootId
    cpus: HostSampleCpus
    memory: HostSampleMemory
    load: HostSampleLoad
    pressure: HostSamplePressure
    uptimeSeconds: HostSampleUptimeSeconds
    cpuSeconds: HostSampleCpuSeconds
    disks: HostSampleDisks
    interfaces: HostSampleInterfaces
    filesystems: HostSampleFilesystems



class HostRuntimeUnused(TypedDict):
    state: Literal["unused"]



class HostRuntimeUnread(TypedDict):
    state: Literal["unread"]
    reason: str


type HostRuntimeAnsweringUsage = Usage | UnavailableReading


type HostRuntimeAnsweringMissingRegistries = UnavailableReading | list[str]


type HostRuntimeAnsweringFilesystem = Filesystem | UnavailableReading


type HostRuntimeAnsweringContainers = UnavailableReading | dict[str, DockerContainer]


type HostRuntimeAnsweringAccelerators = Accelerators | UnavailableReading



class HostRuntimeAnswering(TypedDict):
    state: Literal["answering"]
    id: str | None
    name: str | None
    version: str | None
    architecture: str
    cpus: int | None
    memoryBytes: int | None
    filesystem: HostRuntimeAnsweringFilesystem
    missingRegistries: HostRuntimeAnsweringMissingRegistries
    containers: HostRuntimeAnsweringContainers
    accelerators: NotRequired[HostRuntimeAnsweringAccelerators | None]
    usage: NotRequired[HostRuntimeAnsweringUsage | None]
    warnings: NotRequired[list[str]]



class HostRuntimeAbsent(TypedDict):
    state: Literal["absent"]
    reason: str


type HostRuntime = HostRuntimeAnswering | HostRuntimeAbsent | HostRuntimeUnread | HostRuntimeUnused



class HostResources(TypedDict):
    architecture: str
    cpuThreads: int
    gpus: int | None
    memoryBytes: int
    usedMemoryBytes: int
    observed: str



class HostIdentityHostKey(TypedDict):
    """Expected OpenSSH host public key."""

    hostKey: str



class HostIdentityHostAuthority(TypedDict):
    """OpenSSH public key of the authority trusted to sign host certificates."""

    hostAuthority: str


type HostIdentity = HostIdentityHostKey | HostIdentityHostAuthority
"""OpenSSH host verification by pinned key or certificate authority."""



class HostFile(TypedDict):
    """Contents and mode of a host file. Keep secrets in secret sources."""

    content: str
    mode: str
    """Permissions. Defaults to `0644`. (default: \"0644\")"""


type HostFactsUptimeSeconds = UnavailableReading | float


type HostFactsPressureMemory = Pressure | UnavailableReading


type HostFactsPressureIo = Pressure | UnavailableReading


type HostFactsPressureCpu = Pressure | UnavailableReading



class HostFactsPressure(TypedDict):
    cpu: NotRequired[HostFactsPressureCpu]
    io: NotRequired[HostFactsPressureIo]
    memory: NotRequired[HostFactsPressureMemory]


type HostFactsMemory = Memory | UnavailableReading


type HostFactsLoad = UnavailableReading | list[float]


type HostFactsInterfaces = UnavailableReading | dict[str, InterfaceActivity]


type HostFactsFilesystems = UnavailableReading | list[Filesystem]


type HostFactsDistribution = Distribution | UnavailableReading


type HostFactsDisks = UnavailableReading | dict[str, DiskActivity]


type HostFactsCpus = UnavailableReading | int


type HostFactsCpuSeconds = UnavailableReading | dict[str, float]


type HostFactsConnectivity = UnavailableReading | list[Interface]


type HostFactsBootId = UnavailableReading | str



class HostFacts(TypedDict):
    architecture: str
    operatingSystem: str
    kernel: str
    distribution: HostFactsDistribution
    bootId: HostFactsBootId
    cpus: HostFactsCpus
    memory: HostFactsMemory
    load: HostFactsLoad
    pressure: HostFactsPressure
    uptimeSeconds: HostFactsUptimeSeconds
    cpuSeconds: HostFactsCpuSeconds
    disks: HostFactsDisks
    interfaces: HostFactsInterfaces
    filesystems: HostFactsFilesystems
    docker: HostRuntime
    connectivity: HostFactsConnectivity



class HoldingsZones(TypedDict):
    provider: Provider
    location: Location
    zones: ZoneSurvey
    account: NotRequired[str | None]



class HoldingsNetworksFields(TypedDict):
    networks: NetworkSurvey
    subnets: SubnetSurvey



class HoldingsNetworks(TypedDict):
    provider: Provider
    location: Location
    networks: HoldingsNetworksFields
    account: NotRequired[str | None]



class HoldingsDatabases(TypedDict):
    provider: Provider
    location: Location
    databases: ServerSurvey
    account: NotRequired[str | None]



class HoldingsCompute(TypedDict):
    provider: Provider
    location: Location
    compute: Inventory
    account: NotRequired[str | None]


type Holdings = HoldingsCompute | HoldingsNetworks | HoldingsDatabases | HoldingsZones



class HoldUntil(TypedDict):
    until: str


type Hold = HoldUntil | Literal["indefinite"]



class Histogram(TypedDict):
    count: int
    sum: float | None
    spacing: Spacing
    totals: list[list[float | int]]



class Heartbeat(TypedDict):
    endpoint: str
    """External endpoint that accepts an HTTP POST and reports missed pings."""
    every: str
    """Minimum time between successful pings."""



class GuestDevice(TypedDict):
    links: list[str]
    serials: list[str]


type Guarantee = Literal["spread", "sole", "drain", "reload", "liveness", "loopback"] | str



class GroupStatistics(TypedDict):
    stream: str
    name: str
    position: int
    oldest_unfinished: int | None
    blocked: bool
    lag: int
    dropped: int
    leased: int
    paused: bool
    dead: int


type GroupChange = Literal["applied", "absent", "busy", "held_dead_letters"] | str



class GraphChange(TypedDict):
    address: str
    action: Action
    reason: ChangeReason
    work: JsonValue
    dependencies: dict[str, list[str]]
    after: list[str]
    references: list[str]
    partOf: str | None
    inputs: list[str]
    basis: str | None
    observed: JsonValue
    scope: str | None
    protected: bool
    recorded: bool
    supersedes: bool
    within: str | None
    interruption: PlanInterruption
    data: DataEffect
    cost: list[ChangeCharge] | None


type Graph = list[GraphChange]



class GrantRevokeInput(TypedDict, closed=True):
    environment: str
    object: str
    consumer: str
    apply: NotRequired[bool]
    """(default: false)"""
    withdraw: NotRequired[bool]
    """(default: false)"""



class GrantListInput(TypedDict, closed=True):
    environment: str



class GrantList(TypedDict):
    environment: str
    lent: list[LentObject]
    borrowed: list[BorrowedObject]
    unread: dict[str, Failure[None]]


type GrantAccess = Literal["read", "write"] | str


_Grant = TypedDict("_Grant", {
    "from": str,
})


class Grant(_Grant):
    """Object of this environment that environments of other backends can use. Each gets a login of its own."""

    to: list[str]
    """Environments that can use it, as `<backend>/<environment>`."""
    access: GrantAccess
    """What they can do with the data. Defaults to `read`. (default: \"read\")"""
    fields: list[Property]
    """Fields they can read. Omit to grant the whole connection, which a request of another backend needs. A process or container gives its `publicUrl`, a machine its `host`. (default: [])"""



class GoogleZone(TypedDict):
    id: str
    project: str
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""



class GoogleLocationZone(TypedDict):
    """Keep the files in one zone, such as `europe-west3-a`."""

    zone: str



class GoogleLocationRegion(TypedDict):
    """Keep the files in several zones of a region, such as `europe-west3`."""

    region: str


type GoogleLocation = GoogleLocationRegion | GoogleLocationZone
"""Region or zone that keeps the files of a Filestore instance."""



class GoogleLaunch(TypedDict):
    """Image and network of a Compute Engine instance to create."""

    image: str
    """The source image resource path for the boot disk."""
    externalIp: bool
    """Assign a public IPv4 address. (default: false)"""
    network: NotRequired[str | None]
    """An existing network resource path. Omit when a subnetwork identifies its network."""
    subnetwork: NotRequired[str | None]
    """An existing subnetwork resource path. Leave it out when a declared subnet lists this machine."""



class GoogleFilestore(TypedDict):
    """Filestore instance in a Google Cloud project."""

    project: str
    """The Google Cloud project ID."""
    location: GoogleLocation
    """Region or zone that keeps the files."""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    credential: NotRequired[str | None]
    """Credential variable prefix for Google Cloud."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    iops: NotRequired[int | None]
    """Provisioned IOPS, for a tier and size that take them. Omit to let the size decide."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    network: NotRequired[str | None]
    """An existing network resource path to mount the instance from. Leave it out when a declared network holds the machines that mount it."""
    reservedRange: NotRequired[str | None]
    """Name of an allocated address range for private services access. Omit to peer the instance with the network directly."""
    size: NotRequired[str | None]
    """Capacity. Required for a new instance. A larger size grows it."""
    tier: NotRequired[str | None]
    """Service tier as Google names it, such as `ENTERPRISE`. Omit for the regional tier in a region and the zonal one in a zone."""



class GoogleCompute(TypedDict):
    """A Compute Engine instance in a Google Cloud project and zone. Without `launch`, the plan prices the offering and creates nothing."""

    project: str
    """The Google Cloud project ID."""
    zone: str
    """The Compute Engine zone."""
    machineType: str
    """The Compute Engine machine type name."""
    credential: NotRequired[str | None]
    """Credential variable prefix for Google Cloud."""
    launch: NotRequired[GoogleLaunch | None]
    """Image and network of the instance to create."""



class GoogleCloudSql(TypedDict):
    """Cloud SQL for PostgreSQL in a Google Cloud project and region. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files."""

    project: str
    """The Google Cloud project ID."""
    region: str
    """The Google Cloud region."""
    tier: str
    """The Cloud SQL instance tier."""
    admits: NotRequired[list[Admission]]
    """Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone."""
    credential: NotRequired[str | None]


type Goal = Literal["domains", "machines", "running", "callers"] | str



class GithubPreviewPolicy(TypedDict):
    environment: str
    """Named environment to use as the preview template."""
    lifetime: str
    """Maximum lifetime from pull request creation."""
    schedules: bool
    """Run the schedules of processes and queues in previews that start from `data`. Defaults to `false`, so no preview repeats what the original does by the clock. (default: false)"""
    applicationSecrets: NotRequired[SecretSource | None]
    """Application secret source for previews. Keys are scoped to each preview's environment name."""
    data: NotRequired[str | None]
    """Environment whose newest sanitized archive a new preview starts from. Omit to start with the schema and seeds."""



class GithubEngineRelease(TypedDict):
    repository: str
    """GitHub repository that publishes the engine release."""
    version: str
    """Exact engine version, without the release tag's `v` prefix."""
    run: NotRequired[int | None]
    """GitHub Actions run ID with the private installation artifact. Omit to download the tagged release assets."""



class GithubDelivery(TypedDict):
    """GitHub delivery settings. By default, use the Git repository's origin and default branch."""

    production: str
    """Environment deployed when a revision reaches the production branch."""
    branch: NotRequired[str | None]
    """Production branch, using the repository's default when omitted."""
    drift: NotRequired[str | None]
    """Cron schedule for GitHub Actions to inspect drift and expire previews."""
    engine: NotRequired[GithubEngineRelease | None]
    """Engine release to install. By default, install the release of the engine that generated the workflow."""
    preview: NotRequired[GithubPreviewPolicy | None]
    """Preview deployments for open pull requests and their expiration policy."""
    repository: NotRequired[str | None]
    """Repository owned by the named GitHub user or organization."""
    runner: NotRequired[str | None]
    """GitHub Actions runner label for the workflow."""


GenerateInput = TypedDict("GenerateInput", {}, closed=True)



class Gateway(TypedDict):
    """Gateway of a Kubernetes cluster that answers public routes, as the Gateway API declares it. Your team runs it with its addresses, certificates and trusted proxies. DNS records lead to the addresses it reports."""

    cluster: str
    name: str
    """Name of the `Gateway` object."""
    listener: str
    """Listener of the gateway that takes the routes."""
    namespace: NotRequired[str | None]
    """Namespace of the gateway. Defaults to the one with the objects of this environment."""


type GapSignal = Literal["errors", "latency", "restarts"] | str



class FormerStore(TypedDict):
    policy: EnvironmentBackups
    left: str



class FormerDatabase(TypedDict):
    data: Data
    location: str



class FormerContents(TypedDict):
    id: str
    backend: str
    environment: str
    keepUntil: str
    retained: list[FormerDatabase]



class FormerArchives(TypedDict):
    store: Store
    prefix: str
    archives: list[Archive]
    isContinuous: bool
    failure: NotRequired[Failure[None] | None]
    unread: NotRequired[list[BackupsUnread]]



class FormerArchive(TypedDict):
    id: str
    keepUntil: str



class FirewallSourceTag(TypedDict):
    tag: str



class FirewallSourceSecurityGroup(TypedDict):
    securityGroup: str



class FirewallSourceOther(TypedDict):
    other: str



class FirewallSourceNetwork(TypedDict):
    network: str



class FirewallSourceMachine(TypedDict):
    machine: str


type FirewallSource = FirewallSourceNetwork | FirewallSourceMachine | FirewallSourceTag | FirewallSourceSecurityGroup | FirewallSourceOther



class FilesystemSourceNfsFields(TypedDict):
    disk: str
    """Disk that holds the files. It needs a `filesystem`."""



class FilesystemSourceNfsExportFields(TypedDict):
    location: str



class FilesystemSourceNfsExport(TypedDict):
    """Directory that an NFS server outside this environment exports."""

    nfsExport: FilesystemSourceNfsExportFields



class FilesystemSourceNfs(TypedDict):
    """Disk whose files the engine serves over NFS from the machine it is attached to."""

    nfs: FilesystemSourceNfsFields


FilesystemSourceGoogleFilestore = TypedDict("FilesystemSourceGoogleFilestore", {
    "google.filestore": GoogleFilestore,
})


FilesystemSourceAzureFiles = TypedDict("FilesystemSourceAzureFiles", {
    "azure.files": "AzureFiles",
})


FilesystemSourceAwsEfs = TypedDict("FilesystemSourceAwsEfs", {
    "aws.efs": "AwsEfs",
})


type FilesystemSource = FilesystemSourceNfs | FilesystemSourceNfsExport | FilesystemSourceAwsEfs | FilesystemSourceAzureFiles | FilesystemSourceGoogleFilestore
"""Where a shared filesystem keeps its files."""



class Filesystem(TypedDict):
    device: str
    kind: str
    mount: str
    readOnly: bool
    capacityBytes: int
    freeBytes: int
    availableBytes: int
    totalInodes: int
    freeInodes: int


_Files = TypedDict("_Files", {
    "from": NotRequired["Base | None"],
})


class Files(_Files):
    """Static files served from the repository or from a build output directory."""

    folder: str
    """Directory to serve, relative to the repository root or the project built by `from`."""



class FieldReadingValue(TypedDict):
    state: Literal["value"]
    value: JsonValue



class FieldReadingUnknown(TypedDict):
    state: Literal["unknown"]



class FieldReadingAbsent(TypedDict):
    state: Literal["absent"]


type FieldReading = FieldReadingValue | FieldReadingUnknown | FieldReadingAbsent



class Field(TypedDict):
    field: str
    declared: FieldReading
    recorded: FieldReading
    observed: FieldReading



class Fenced(TypedDict):
    evidence: Evidence
    at: str


type FailureClass = Literal["paused", "unavailable", "retry", "refused", "forbidden", "defect"] | str


_Failure = TypedDict("_Failure", {
    "class": FailureClass,
})


class Failure[T](_Failure):
    message: str
    next: SuggestedCall | None
    cancelled: bool
    diagnostics: list[Diagnostic]
    """(default: [])"""
    partial: NotRequired[T | None]
    run: NotRequired[RunHandle | None]



class ExternalEndpointFields(TypedDict):
    """Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`. State `authority` as one or more certificates in PEM. Each program that connects gets them in a file."""

    accessKeyId: NotRequired[Expression]
    app: NotRequired[Expression]
    audience: NotRequired[Expression]
    authority: NotRequired[Expression]
    bucket: NotRequired[Expression]
    callback: NotRequired[Expression]
    clientId: NotRequired[Expression]
    clientSecret: NotRequired[Expression]
    database: NotRequired[Expression]
    discoveryUrl: NotRequired[Expression]
    endpoint: NotRequired[Expression]
    forcePathStyle: NotRequired[Expression]
    host: NotRequired[Expression]
    issuer: NotRequired[Expression]
    jwksUrl: NotRequired[Expression]
    name: NotRequired[Expression]
    password: NotRequired[Expression]
    poolUrl: NotRequired[Expression]
    port: NotRequired[Expression]
    prefix: NotRequired[Expression]
    publicUrl: NotRequired[Expression]
    readUrl: NotRequired[Expression]
    region: NotRequired[Expression]
    requestChecksumCalculation: NotRequired[Expression]
    scopes: NotRequired[Expression]
    secretAccessKey: NotRequired[Expression]
    store: NotRequired[Expression]
    tls: NotRequired[Expression]
    url: NotRequired[Expression]
    user: NotRequired[Expression]
    value: NotRequired[Expression]



class ExternalEndpoint(TypedDict):
    """Endpoint of a database, cache, key-value store, bucket or program that runs elsewhere."""

    fields: ExternalEndpointFields
    """Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`. State `authority` as one or more certificates in PEM. Each program that connects gets them in a file."""
    owner: str
    """Who owns the data there."""
    schema: SchemaAuthority
    """What the engine may change in the database. The default `read` changes nothing there. `reconcile` brings the declared structure, extensions and settings to it with the login of this endpoint. (default: \"read\")"""
    account: NotRequired[str | None]
    """Supplier account the endpoint is expected in. `up` refuses a database server it finds in another one."""



class ExternalAccount(TypedDict):
    """Account at the authority to which it binds the ACME account (external account binding)."""

    id: str
    """Key ID that the authority issued."""
    key: str
    """Name of the supplier secret that holds the MAC key issued with the ID, in base64url as the authority shows it."""



class ExtensionVersion(TypedDict):
    name: str
    version: str



class ExtensionChange(TypedDict):
    name: str
    installed: str | None
    version: str
    is_dependency: bool


type Extension = ExtensionVersion | str
"""An extension name from the server catalog, optionally pinned to one of its versions."""



class ExpressionTomlFields(TypedDict):
    value: Tree
    """Object to write. TOML has no `null`."""



class ExpressionToml(TypedDict):
    """Structured data as a TOML document, each value with its type."""

    toml: ExpressionTomlFields



class ExpressionSecret(TypedDict):
    """Entry of the application secret source."""

    secret: Secret



class ExpressionOutput(TypedDict):
    """Field of a declared object, resolved for the program that reads it."""

    output: Output



class ExpressionLocalValue(TypedDict):
    """Value with another one of the same type on the development computer."""

    localValue: LocalValue



class ExpressionJsonFields(TypedDict):
    value: Tree
    """Data to write."""



class ExpressionJson(TypedDict):
    """Structured data as JSON text, each value with its type. Readers of YAML take it too."""

    json: ExpressionJsonFields



class ExpressionJoin(TypedDict):
    """Text of each part in order, with nothing between them."""

    join: Join



class ExpressionBase64Fields(TypedDict):
    value: Expression
    """Base64 text. It can have line breaks and leave out its padding."""



class ExpressionBase64(TypedDict):
    """Bytes that Base64 text stands for, such as a keystore from a secret store."""

    base64: ExpressionBase64Fields


type Expression = ExpressionOutput | ExpressionSecret | ExpressionLocalValue | ExpressionJoin | ExpressionJson | ExpressionToml | ExpressionBase64 | str | int | bool
"""Value a program, setting or build receives: a literal, a field of a declared object, a secret, a join of values, or structured data."""



class Exposure(TypedDict):
    public: list[str]
    private: list[str]



class Export(TypedDict):
    accepted: int
    pending: int
    warnings: list[str]
    refused: list[RefusedBatch]
    failures: dict[str, Failure[None]]


type ExpiryName = Literal["scheduled", "never"] | str



class ExpiryAt(TypedDict):
    at: str


type Expiry = ExpiryAt | ExpiryName



class ExitStatusSignalled(TypedDict):
    signalled: int



class ExitStatusExited(TypedDict):
    exited: int


type ExitStatus = ExitStatusExited | ExitStatusSignalled



class Exit(TypedDict):
    status: int
    cause: NotRequired[str | None]


type ExecutionInterruption = Literal["cancelled", "deadline", "signal"] | str



class Execution(TypedDict):
    exitCode: int | None
    signal: int | None
    stdout: CapturedStream
    stderr: CapturedStream
    interruption: ExecutionInterruption | None



class ExecInput(TypedDict, closed=True):
    program: str
    command: list[str]
    """The command and its arguments"""
    stdin: NotRequired[str | None]
    """Text sent to the command's standard input"""



class ExclusiveUseVolume(TypedDict):
    volume: str



class ExclusiveUsePort(TypedDict):
    port: int



class ExclusiveUseImageVolume(TypedDict):
    imageVolume: str


type ExclusiveUse = ExclusiveUsePort | ExclusiveUseVolume | ExclusiveUseImageVolume | Literal["gpu"]


type ExclusionReason = Literal["hosted-postgres", "object-storage", "retained-service", "retained-volume", "occupied", "endpoint", "unpublished", "awaited"] | str



class Exclusion(TypedDict):
    resource: str
    instance: str
    reason: ExclusionReason



class ExcludedExtension(TypedDict):
    name: str
    version: str
    tables: NotRequired[list[str]]



class EvidenceSuspended(TypedDict):
    kind: Literal["suspended"]
    server: str



class EvidenceOff(TypedDict):
    kind: Literal["off"]
    server: str



class EvidenceOfStatementFailed(TypedDict):
    failure: Failure[None]


type EvidenceOfStatement = Statement | EvidenceOfStatementFailed



class EvidenceOfListingFailed(TypedDict):
    failure: Failure[None]


type EvidenceOfListing = EvidenceOfListingFailed | QuoteListing



class EvidenceHalted(TypedDict):
    kind: Literal["halted"]



class EvidenceGone(TypedDict):
    kind: Literal["gone"]
    server: str



class EvidenceExcluded(TypedDict):
    kind: Literal["excluded"]
    filesystem: str



class EvidenceAttested(TypedDict):
    kind: Literal["attested"]
    holder: InspectionHolder


type Evidence = EvidenceOff | EvidenceSuspended | EvidenceGone | EvidenceAttested | EvidenceExcluded | EvidenceHalted



class ErrorGroup(TypedDict):
    namespace: str | None
    environment: str | None
    service: str | None
    kind: str | None
    function: str | None
    file: str | None
    frame: str | None
    message: str | None
    name: str | None
    severity: int | None
    first: str
    last: str
    span_events: int
    log_records: int
    baseline: int | None
    latest_trace: str | None
    latest_batch: int
    first_deployment: str | None
    resource: dict[str, JsonValue]
    checkout: NotRequired[str | None]
    container: NotRequired[str | None]
    deployment: NotRequired[str | None]
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    process: NotRequired[str | None]
    session: NotRequired[str | None]
    version: NotRequired[str | None]


EnvironmentZoneGoogleDns = TypedDict("EnvironmentZoneGoogleDns", {
    "google.dns": GoogleZone,
})
"""Cloud DNS public managed zone in its Google Cloud project. State its name or ID as `existing` or `adopt` when the project holds several zones of the domain."""



class EnvironmentZoneExternalZoneFields(TypedDict):
    id: str



class EnvironmentZoneExternalZone(TypedDict):
    """Domain managed outside the engine. DNS records are observed through DNS queries."""

    externalZone: EnvironmentZoneExternalZoneFields


EnvironmentZoneDigitaloceanZone = TypedDict("EnvironmentZoneDigitaloceanZone", {
    "digitalocean.zone": "DigitaloceanZone",
})
"""DigitalOcean DNS zone in the account selected by the credentials."""


EnvironmentZoneCloudflareZone = TypedDict("EnvironmentZoneCloudflareZone", {
    "cloudflare.zone": "CloudflareZone",
})
"""Cloudflare zone located by exact domain and optional account."""


EnvironmentZoneAzureDns = TypedDict("EnvironmentZoneAzureDns", {
    "azure.dns": "AzureZone",
})
"""A public Azure DNS zone in its subscription and resource group."""


EnvironmentZoneAwsRoute53 = TypedDict("EnvironmentZoneAwsRoute53", {
    "aws.route53": "AwsZone",
})
"""Amazon Route 53 public hosted zone. State its hosted zone ID as `existing` or `adopt` when the account holds several zones of the domain."""


type EnvironmentZone = EnvironmentZoneCloudflareZone | EnvironmentZoneDigitaloceanZone | EnvironmentZoneAwsRoute53 | EnvironmentZoneGoogleDns | EnvironmentZoneAzureDns | EnvironmentZoneExternalZone
"""DNS zone at its provider. Without `existing` or `adopt`, the engine reads the one public zone the account holds for this domain."""



class EnvironmentVolume(TypedDict):
    """Named storage that outlives the workloads mounting it."""

    id: str
    access: VolumeAccess
    """Machines that can mount the volume at one time. Defaults to `single-machine`. On machines, the other choices need a shared filesystem as `storage`. (default: \"single-machine\")"""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    mode: NotRequired[str | None]
    """Permissions of the volume's root directory. They are set when the directory is created and when you change them. What programs change stays."""
    owner: NotRequired[str | None]
    """Owner of the volume's root directory in numbers, as `user` or `user:group`. It is set when the directory is created and when you change it. What programs change stays."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    size: NotRequired[str | None]
    """Space for everything the volume holds: all versions it keeps, and a restore beside the present data. A cluster requests it for the volume's claim, and grows it when you raise it. Docker sets no limit on a machine. Leave it out beside `storage`."""
    storage: NotRequired[str | None]
    """Disk or shared filesystem that holds the volume. Omit to keep it where its programs run: in Docker on their machine, or in the default storage of their cluster."""


type EnvironmentRouteTarget = Literal["identity"] | str
"""Process, container, or identity endpoint that receives matching requests."""



class EnvironmentRoute(TypedDict):
    """Map a hostname and path to an app process, container, or identity endpoint."""

    target: EnvironmentRouteTarget
    """Process, container, or identity endpoint that receives matching requests."""
    visibility: RouteVisibility
    """Who the route answers. `public` publishes its hostname in the DNS zone. `private` answers over HTTPS at port 8443 of the addresses the entrances have in the environment's networks, and a DNS zone at its provider leads the hostname there. (default: \"public\")"""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    edge: NotRequired[Edge | None]
    """Edge network that publishes the route without opening a port of an entrance. Every public route of one hostname states the same edge."""
    path: NotRequired[str | None]
    """URL path prefix that matches the path and its descendants. Defaults to `/`."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    subdomain: NotRequired[str | None]
    """Subdomain within the DNS zone. `*` answers for every name one level below the zone that no other route names, and `*.eu` for those below `eu`. Defaults to the zone apex for workloads and `auth` for identity."""
    timeout: NotRequired[str | None]
    """Time the reverse proxy waits for an upstream response. Omit for no limit."""
    zone: NotRequired[EnvironmentZone | None]
    """DNS zone override for this route. Defaults to the environment's zone."""


type EnvironmentRecovery = AutomaticRecovery | Literal["manual"]
"""What controllers do when a machine is lost. By default they recover it as far as its supplier, its data and its price allow."""


type EnvironmentPostgresValue = str | int | bool


type EnvironmentPlaceWorkload = ResourceKind | str
"""App, process, container, daemon, volume, named instance, or resource category to place. The `on` of an app holds for each of its processes, tasks included, whose own rule states none. Its other fields count and size its only process. A volume without a rule goes where the rules of the programs that mount it agree."""


type EnvironmentPlaceOn = str | list[str]
"""Eligible machines and machine pools, or one cluster for a process or a volume. Omit to use every machine in the environment that is reserved for nothing else, and its machine pools for a continuous process that keeps no data on a machine. An instance with `hosted` takes no machine. One with `standbys` takes one more than their `count`."""



class EnvironmentPlace(TypedDict):
    """Placement rule for a workload or service instance, including where it can run, its replica count and process size."""

    workload: EnvironmentPlaceWorkload
    """App, process, container, daemon, volume, named instance, or resource category to place. The `on` of an app holds for each of its processes, tasks included, whose own rule states none. Its other fields count and size its only process. A volume without a rule goes where the rules of the programs that mount it agree."""
    replicas: PlaceReplicas
    """Copies of a continuous process, as a count or as a range that follows its use. Defaults to 1. Other workloads support one copy, and a PostgreSQL instance has `standbys`. Hosted services manage their own replicas. (default: 1)"""
    cpus: NotRequired[float | None]
    """CPUs requested and limited per replica of a process here. Omit to use what the process states for every environment."""
    gpus: NotRequired[int | None]
    """GPUs required per replica of a process here. Omit to use what the process states for every environment."""
    memory: NotRequired[str | None]
    """Memory requested and limited per replica of a process here. Omit to use what the process states for every environment."""
    on: NotRequired[EnvironmentPlaceOn | None]
    """Eligible machines and machine pools, or one cluster for a process or a volume. Omit to use every machine in the environment that is reserved for nothing else, and its machine pools for a continuous process that keeps no data on a machine. An instance with `hosted` takes no machine. One with `standbys` takes one more than their `count`."""
    service: NotRequired[str | None]
    """Existing Kubernetes service in the namespace that leads to this process from now on. The engine changes nothing of it but the pods it selects, and gives it back once the process or this field leaves."""



class EnvironmentMaintenance(TypedDict):
    """Repeating window in which one enrolled machine at a time receives security updates, Docker updates and any reboot they require."""

    opens: str
    """Five-field cron expression in UTC, or with an IANA zone appended in brackets, such as `0 2 * * SUN [Europe/Vienna]`."""
    within: str
    """How long the window stays open. Work already dispatched finishes before another host starts."""



class EnvironmentMachineImage(TypedDict):
    """Machine image captured from a boot disk."""

    id: str
    machine: str
    """Stopped machine whose boot disk becomes the image. For an image that already exists, any machine in its account and location."""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""



class EnvironmentMachine(TypedDict):
    """Machine available for deployment in an environment."""

    id: str
    capacity: MachinePoolCapacity
    """Server at a provider, or an existing machine reached over SSH."""
    connection: MachineConnection
    """SSH login, authentication, host verification, routing, and connection settings. (default: {\"algorithms\":{\"cipher\":[],\"compression\":[],\"hostKey\":[],\"keyExchange\":[],\"mac\":[]},\"keepalive\":\"15s\",\"timeout\":\"30s\",\"unanswered\":3})"""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    boot: NotRequired[BootDisk | None]
    """Boot disk for a new AWS, Azure, Google Cloud or Incus machine."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    site: NotRequired[str | None]
    """Place that fails as a whole, such as a building or a rack. Copies and standbys are spread over machines whose sites differ. Defaults to the zone or region that the supplier names. Over SSH it is unknown until you state it."""
    upkeep: NotRequired[Upkeep]


type EnvironmentInstanceSettingsValue = str | int | bool



class EnvironmentInstance(TypedDict):
    """Named service instance. Assign resources to it with `serves` and select its machine with a placement rule."""

    service: ResourceKind
    """Resource category this instance serves, such as `postgres` or `bucket`."""
    id: str
    settings: dict[str, EnvironmentInstanceSettingsValue]
    """Startup settings of the selected self-hosted engine. PostgreSQL settings replace environment values of the same name. (default: {})"""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    cpus: NotRequired[float | None]
    """CPUs requested and limited for the self-hosted server. Omit for no limit."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    hosted: NotRequired[HostedService | None]
    """Hosted service that runs this instance. Omit to use the hosted service of the environment or backend for the category, or a machine."""
    major: NotRequired[int | None]
    """Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    memory: NotRequired[str | None]
    """Memory requested and limited for the self-hosted server. Omit for its default allocation."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    serves: NotRequired[list[str] | None]
    """Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. A PostgreSQL instance takes a named queue whose receiving app has no database."""
    standbys: NotRequired[Standbys | None]
    """More PostgreSQL servers that repeat every change of this one. One of them can take its place when it is lost, and they answer the reads of apps that state `maxStaleness`. Each keeps its data on a machine of its own, so leave out `hosted` and `volume`. A development computer runs one server without them. Omit to run one server."""
    volume: NotRequired[str | None]
    """Named volume for the self-hosted server's data directory."""



class EnvironmentDisk(TypedDict):
    """Block storage that outlives its machine."""

    id: str
    on: str
    """Machine to attach the disk to. It also selects the provider account and location."""
    detached: bool
    """Keep the disk in the machine's location without attaching it. (default: false)"""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str | None]
    """Credential variable prefix for a detached disk. Omit to use the account selected by `on`, which an attached disk always does."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    filesystem: NotRequired[DiskFilesystem | None]
    """Filesystem to mount at boot and grow on the attached Linux machine. A blank new disk gets this filesystem. An existing filesystem keeps its data and must have this type."""
    kind: NotRequired[DiskDiskKind | None]
    """Type of a new disk. Omit for `gp3` at AWS, `Standard_LRS` at Azure and `pd-standard` at Google Cloud."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    placement: NotRequired[DiskPlacement | None]
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    size: NotRequired[str | None]
    """Capacity. Required for a new disk. A larger size grows the disk."""
    slot: NotRequired[DiskSlot | None]
    snapshot: NotRequired[str | None]
    """Snapshot whose contents a new disk starts with."""


type EnvironmentDaemonFilesValue = ProgramFile | Expression



class EnvironmentDaemon(TypedDict):
    """Native service managed by launchd on macOS or systemd on Linux."""

    id: str
    command: list[str]
    """Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there."""
    binary: Binary
    """Executable source. Defaults to a program already installed on the host. (default: \"present\")"""
    scope: DaemonInstanceScope | None
    """Service manager scope. Defaults to the user scope locally and system scope in named environments."""
    limits: Limits
    """Resource limits for the daemon. (default: {})"""
    keep: DaemonSupervision
    """Startup, restart, readiness, liveness and shutdown settings. (default: {\"attempts\":\"unlimited\",\"restart\":null,\"start\":null,\"stop\":{\"within\":\"10s\"}})"""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    after: NotRequired[list[str]]
    """Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    cwd: NotRequired[str | None]
    """Working directory. Defaults to the engine directory for the service's scope."""
    env: NotRequired[dict[str, Expression]]
    """Process environment. The default `PATH` is used unless overridden here."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    files: NotRequired[dict[str, EnvironmentDaemonFilesValue]]
    """Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change."""
    logs: NotRequired[Logs | None]
    """File limits for launchd on macOS. Omit on Linux, where the journal controls retention."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    schedule: NotRequired[Schedule | None]
    """Run the command to completion on a calendar instead of running as a continuous service."""
    timeout: NotRequired[str | None]
    """Time a scheduled command may run before it is stopped."""
    user: NotRequired[str | None]
    """Username for a system service. Defaults to `root`."""


type EnvironmentContainerFilesValue = ProgramFile | Expression



class EnvironmentContainer(TypedDict):
    """Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request."""

    id: str
    image: str
    """Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time."""
    lifetime: Lifetime
    """Container removal policy. Defaults to `stable`. (default: \"stable\")"""
    run: Run
    """Run continuously or create a fresh container on request. (default: \"continuous\")"""
    keep: ProcessLifecycle
    """Readiness and shutdown settings."""
    logs: Logs
    """Rotation policy for Docker's `json-file` logging driver. (default: {\"maxFiles\":1,\"maxSize\":\"50000000\"})"""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    after: NotRequired[list[str]]
    """Processes, containers and daemons that must be ready before this one starts. An app stands for its only process."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    command: NotRequired[list[str] | None]
    """Command arguments replacing the image's default command. The image entry point still runs."""
    cpus: NotRequired[float | None]
    """CPUs requested and limited for this container. Omit for no limit."""
    env: NotRequired[dict[str, Expression]]
    """Environment variables passed to the container."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    files: NotRequired[dict[str, EnvironmentContainerFilesValue]]
    """Files for the container, by absolute path. State the contents alone, or beside an owner and a mode."""
    keepRunning: NotRequired[bool]
    """Refuse a routed replacement that would have to stop the running container before its successor is ready."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    memory: NotRequired[str | None]
    """Memory requested and limited for this container. Omit for no limit."""
    mounts: NotRequired[dict[str, str]]
    """Named volumes by absolute path in the container."""
    port: NotRequired[int | None]
    """Listening port used by routes and readiness."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    timeout: NotRequired[str | None]
    """Time an on-demand container may run before it is stopped."""



class EnvironmentCollection(TypedDict):
    """Continuous collection on the machines of an environment."""

    every: str
    """Time between samples on each machine. (default: \"1m\")"""
    stores: list[ObservationStore]
    """Receivers on machines of the environment that each hold the whole history. Commands and apps use the first one that answers. Omit when an external telemetry receiver stores the team's history. (default: [])"""
    keep: SignalRetention
    """How long each collecting machine and the team's stores keep observations, and how many bytes of them. (default: {\"logs\":{\"age\":\"168h\",\"backlog\":\"268435456\"},\"metrics\":{\"age\":\"168h\",\"backlog\":\"268435456\"},\"traces\":{\"age\":\"168h\",\"backlog\":\"268435456\"}})"""



class EnvironmentCluster(TypedDict):
    """Kubernetes cluster that can run apps of this environment, with their tasks and volumes. Select it with a placement rule."""

    id: str
    distribution: ClusterDistribution
    """Cluster your team runs, or K3s that the engine installs on machines of this environment."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    namespace: NotRequired[str | None]
    """Existing namespace for the objects of this environment. Omit to create one named after the backend and the environment."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""



class EnvironmentBackups(TypedDict):
    """Store and policy for recovery copies of durable data."""

    store: Store
    """Existing bucket, separate from the backend's state."""
    branches: NotRequired[HostedService | None]
    """Neon project of its own, stated as `neon.postgres`, in which previews and checkouts start within seconds. `backup create --sanitized` loads the sanitized archives of each PostgreSQL server into a branch there, and each preview or checkout is a branch of that one, which shares its storage. State another project than the one of an environment, as a key for Neon reaches a whole project. Omit to load archives into each preview and checkout."""
    continuous: NotRequired[ContinuousArchiving | None]
    """Archive every change of each PostgreSQL server on your machines, to return to any moment within `keep`. State `schedule` beside it, as sanitized archives and moves to another major version or supplier start from copies of single databases. Hosted servers have the recovery of their supplier. Omit to return to scheduled and requested copies alone."""
    deletion: NotRequired[ArchiveDeletion | None]
    """Distinct credential used to remove expired archives and unfinished uploads. Omit to keep them all."""
    lock: NotRequired[str | None]
    """Duration of the object lock placed on every completed archive, starting at upload. It leaves out the files of `continuous`, as pgBackRest locks none. A default retention of the bucket locks those too."""
    sanitized: NotRequired[BackupSchedule | None]
    """Sanitized archives to make while the engine keeps running, from which checkouts and previews start. They hold the resources that state `copies`. Machines make those of their own data, and a controller those of PostgreSQL at a supplier, on a temporary copy of the server there. Omit to make them on request."""
    schedule: NotRequired[BackupSchedule | None]
    """Copies to take while the engine keeps running, one of each database, key-value store, bucket and volume. Omit to take copies on request."""



class EnvironmentAlert(TypedDict):
    """Limit on a stored metric of this environment, which `telemetry alert` judges for each series of the metric."""

    rule: str
    """Rule as name=above:limit:held:fresh-for, name=below:limit:held:fresh-for or name=absent:held. The name tells its alerts from those of the other rules."""
    metric: str
    """Name of the metric whose series the rule judges."""
    rate: bool
    """Judge the growth of a counter per second in place of its value. (default: false)"""
    severity: Severity
    """Severity for receiver routing. Defaults to warning. (default: \"warning\")"""
    service: NotRequired[str | None]
    """Service whose series the rule judges. Defaults to every service of the environment."""



class Environment(TypedDict):
    """Deployment environment with its own machines, services, application settings, and routes."""

    id: str
    postgres: dict[str, EnvironmentPostgresValue]
    """Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default. (default: {})"""
    machines: list[EnvironmentMachine]
    """Machines available to this environment. Each machine belongs to one environment. (default: [])"""
    recovery: EnvironmentRecovery
    """What controllers do when a machine is lost. State `manual` to leave each act to a person. (default: {\"after\":\"2m\",\"replace\":true})"""
    disks: list[EnvironmentDisk]
    """Disks owned independently of any machine. (default: [])"""
    sharedFilesystems: list[SharedFilesystem]
    """Filesystems that several machines of this environment mount over NFS. (default: [])"""
    volumes: list[EnvironmentVolume]
    """Named storage mounted by processes, containers and service instances. (default: [])"""
    snapshots: list[DiskSnapshot]
    """Copies of disks. (default: [])"""
    addresses: list[ReservedAddress]
    """Public addresses owned independently of any machine. (default: [])"""
    images: list[EnvironmentMachineImage]
    """Images captured from machines. (default: [])"""
    retireMachines: list[RetireMachine]
    """Recorded machines to retire explicitly. Removing a machine from `machines` leaves it in place. (default: [])"""
    billingExports: dict[str, str]
    """BigQuery table that receives the Cloud Billing export of each Google Cloud project, by project ID. `cost` reads the charges of the project there. (default: {})"""
    networks: list[Vpc]
    """Private address spaces, subnet membership and static routes. Each network has its own routing table. (default: [])"""
    hosted: list[HostedService]
    """Hosted service overrides by resource category. Categories omitted here inherit the backend defaults. (default: [])"""
    secrets: SecretSources
    """Secret source overrides for this environment, inheriting other scopes from the backend. (default: {})"""
    selfHosted: list[SelfHostedService]
    """Overrides for default self-hosted service implementations. (default: [])"""
    builds: Builds
    """Builders and shared steps of this environment. What it leaves out comes from the backend's `builds`. (default: {})"""
    instances: list[EnvironmentInstance]
    """Named service instances that can serve requests from more than one app. (default: [])"""
    place: list[EnvironmentPlace]
    """Explicit workload and service placement rules. Omit a rule to let the engine choose placement. (default: [])"""
    routes: list[EnvironmentRoute]
    """Explicit hostname and path mappings for app processes, containers, and identity endpoints. (default: [])"""
    prometheus: list[Scrape]
    """Prometheus endpoints to scrape while observing the environment. (default: [])"""
    alerts: list[EnvironmentAlert]
    """Limits on stored metrics, which `telemetry alert` judges. (default: [])"""
    receivers: list[AlertReceiver]
    """Destinations for environment alerts, routed by severity. The last declaration of a receiver name takes effect. (default: [])"""
    objectives: list[Objective]
    """Shares of probes or requests that have to be answered well, and their burn rate rules. (default: [])"""
    overrides: list[Override]
    """Settings of one app that differ here, and the objects its requests are bound to. (default: [])"""
    grants: list[Grant]
    """Objects that environments of other backends can use. (default: [])"""
    containers: list[EnvironmentContainer]
    """Containers deployed in this environment. (default: [])"""
    daemons: list[EnvironmentDaemon]
    """Programs to run under the host service manager. (default: [])"""
    apps: NotRequired[list[str] | None]
    """Apps to run in this environment. Omit to run every app in the backend. An empty list runs none, beside the containers and daemons."""
    backup: NotRequired[EnvironmentBackups | None]
    """Destination and schedule of recovery copies of databases, key-value stores, buckets, and volumes."""
    clusters: NotRequired[list[EnvironmentCluster]]
    """Kubernetes clusters available to processes of this environment."""
    collection: NotRequired[EnvironmentCollection | None]
    """Collect metrics, container output and service journals on each machine continuously. Alerts, objectives over requests, limits of a rollout and ranges of copies by use collect them by themselves."""
    ingress: NotRequired[Ingress | None]
    """Entrances that receive the requests for all routes in this environment."""
    label: NotRequired[str | None]
    """Label added to route subdomains so environments can share a DNS zone."""
    machinePools: NotRequired[list[MachinePool]]
    """Machines that the engine orders while the others lack room, and retires once the work fits without them."""
    maintenance: NotRequired[EnvironmentMaintenance | None]
    """Recurring window for security and Docker updates and the reboots they require."""
    mesh: NotRequired[Mesh | None]
    """Encrypted network that the machines of this environment join. Defaults to the backend's `mesh`."""
    monitoring: NotRequired[Monitoring | None]
    """Placement, lifetime, and default rules of unattended monitoring."""
    operators: NotRequired[list[str]]
    """SSH source CIDRs for host and provider firewalls. A network with its own operators uses those instead."""
    registry: NotRequired[str | None]
    """Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`."""
    telemetry: NotRequired[Telemetry | None]
    """Override the telemetry collector for this environment."""
    zone: NotRequired[EnvironmentZone | None]
    """Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it."""



class EntryChangeVolume(TypedDict):
    kind: Literal["volume"]
    volume: str
    created: str | None



class EntryChangeRecovery(TypedDict):
    kind: Literal["recovery"]
    restoration: Restoration



class EntryChangePostgres(TypedDict):
    kind: Literal["postgres"]
    restoration: Restoration
    sourceSystem: int
    reader: ArchiveReader
    bytes: int
    requiredBytes: int
    objects: list[ObjectDifference]
    excluded: NotRequired[list[ExcludedExtension]]



class EntryChangeKeyValue(TypedDict):
    kind: Literal["keyValue"]
    engine: DatasetEngine
    volume: str
    created: str | None
    currentKeys: int
    archivedKeys: int
    capacity: ChangeCapacity



class EntryChangeClaim(TypedDict):
    kind: Literal["claim"]
    cluster: str
    claim: str
    uid: str



class EntryChangeBucket(TypedDict):
    kind: Literal["bucket"]
    restore: BucketRestore


type EntryChange = EntryChangePostgres | EntryChangeKeyValue | EntryChangeClaim | EntryChangeVolume | EntryChangeRecovery | EntryChangeBucket



class Entry(TypedDict):
    data: Data
    source: RestoreSource
    owners: list[str]
    change: EntryChange
    borrowers: NotRequired[list[str]]
    formerArchives: NotRequired[list[FormerArchive]]
    recovery: NotRequired[str | None]
    space: NotRequired[RequiredSpace | None]



class EntranceWithdrawal(TypedDict):
    cause: WithdrawalCause
    at: str
    backends: list[str]
    connectors: dict[str, ConnectorStage]
    cachedUntil: NotRequired[str | None]
    drain: NotRequired[str | None]



class EngineCluster(TypedDict):
    installation: ClusterInstallation
    system: NotRequired[int | None]


type Enforcement = Literal["supported", "requested", "recoverable", "unsupported"] | str



class Endpoint(TypedDict):
    host: str
    port: int
    role: ServerRole
    private: bool | None
    pooled: NotRequired[bool]


type Encryption = Literal["local", "mesh", "tls", "unverified", "none"] | str


type Encoding = Literal["text", "secret", "port", "flag", "integer"] | str



class EffectStorageFields(TypedDict):
    deleted: dict[str, Volumes]
    forgotten: Volumes
    data: list[str]
    identities: list[list[str]]



class EffectStorage(TypedDict):
    storage: EffectStorageFields



class EffectServer(TypedDict):
    server: ServerRemoval



class EffectRelease(TypedDict):
    release: str



class EffectRecords(TypedDict):
    records: list[RecordSetFields]



class EffectObject(TypedDict):
    object: str | None



class EffectHostFields(TypedDict):
    engine: Uninstall
    settings: list[HostSetting]



class EffectHost(TypedDict):
    host: EffectHostFields



class EffectForgotten(TypedDict):
    forgotten: RemovalsForgotten



class EffectClaimFields(TypedDict):
    cluster: str
    name: str
    uid: str



class EffectClaim(TypedDict):
    claim: EffectClaimFields


type Effect = EffectServer | EffectHost | EffectRecords | EffectObject | EffectRelease | EffectStorage | EffectClaim | EffectForgotten | Literal["units"]


Edge = TypedDict("Edge", {
    "cloudflare.tunnel": "CloudflareTunnel",
})



class DriftReport(TypedDict):
    backend: str
    environment: str
    observedAt: str
    differences: list[Difference]
    unread: list[ReportUnread]
    release: NotRequired[str | None]



class DriftInput(TypedDict, closed=True):
    environment: str



class DockerfileDevelopment(TypedDict):
    """Dockerfile stage for development and the source `up` copies into its containers."""

    sync: dict[str, str]
    """Absolute path in the container by folder or file of the build context, relative to the repository root. The image is built without them, so an edit there leaves it alone. Manifests and lockfiles stay in the build, and an edit of one builds it again, as every other edit in the context does."""
    target: NotRequired[str | None]
    """Stage with the dependencies and tools of development. Defaults to `target` of the Dockerfile."""



class Dockerfile(TypedDict):
    """A Dockerfile and its context, build arguments and secrets."""

    path: str
    """Path of the Dockerfile relative to the repository root."""
    contexts: dict[str, BuildContext]
    """Further inputs by the name that `FROM` and `COPY --from` read. A name the Dockerfile uses for an image or a stage takes its place. (default: {})"""
    env: dict[str, Expression]
    """Build arguments read by `ARG` instructions. They take what is known before anything starts, such as settings and public URLs. Everyone who can read the image can read them, so mount a private value in `secrets`. (default: {})"""
    secrets: dict[str, Expression]
    """Private values by the ID that `RUN --mount=type=secret` reads. The image keeps none of them. A `secret` without a name reads the entry with the name of the ID. (default: {})"""
    context: NotRequired[str | None]
    """Build context relative to the repository root. Defaults to the Dockerfile's folder."""
    develop: NotRequired[DockerfileDevelopment | None]
    """What `up` builds and which source it keeps outside the image. By default each edit builds the image."""
    target: NotRequired[str | None]
    """Dockerfile stage to export. Defaults to the final stage."""


type DockerStart = Literal["login"]
"""Automatic Docker startup policy for the development computer."""



class DockerRemoval(TypedDict):
    machine: str
    name: str
    id: str
    stage: Stage
    before: list[str]
    """Containers that end first, as they use this container or network"""
    owner: str | None
    status: str | None
    volumes: list[str]



class DockerContainer(TypedDict):
    id: str
    process: str | None
    running: bool
    release: str | None



class DockerCleanupNeeded(TypedDict):
    needed: list[str]


type DockerCleanupName = Literal["absent", "foreign", "removed"] | str


type DockerCleanup = DockerCleanupNeeded | DockerCleanupName



class DivergedMessagesUnsent(TypedDict):
    kind: Literal["unsent"]
    database: Database
    queue: str
    positions: list[list[int]]



class DivergedMessagesUnread(TypedDict):
    kind: Literal["unread"]
    reason: str
    database: NotRequired[Database | None]



class DivergedMessagesLost(TypedDict):
    kind: Literal["lost"]
    database: Database
    queue: str
    sender: Database



class DivergedMessagesAccepted(TypedDict):
    kind: Literal["accepted"]
    database: Database
    queue: str
    receiver: Database
    positions: list[list[int]]


type DivergedMessages = DivergedMessagesAccepted | DivergedMessagesUnsent | DivergedMessagesLost | DivergedMessagesUnread



class DivergedMember(TypedDict):
    machine: str
    at: str
    fork: str | None
    end: str
    commits: list[DivergedCommit]
    messages: NotRequired[list[DivergedMessages]]



class DivergedCommit(TypedDict):
    transaction: int
    position: str
    at: str
    tables: list[ChangedTable]
    unnamedFiles: int



class Distribution(TypedDict):
    id: str
    like: list[str]
    version: str | None
    codename: str | None
    name: str



class DiskSurvey(TypedDict):
    managed: list[str]
    resources: list[SurveyedDisk]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]



class DiskSpace(TypedDict):
    capacityBytes: int
    availableBytes: int



class DiskSnapshot(TypedDict):
    """Point-in-time copy of a disk."""

    id: str
    source: str
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str | None]
    """Credential variable prefix for a snapshot that a machine locates. Omit to use the account selected by `source`. A snapshot of a disk is in the account of the disk."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""



class DiskSlotLun(TypedDict):
    lun: int



class DiskSlotDevice(TypedDict):
    device: str


type DiskSlot = DiskSlotDevice | DiskSlotLun
"""Position at which the provider attaches the disk."""


type DiskRetention = Literal["retain", "delete"] | str



class DiskPlacementStoragePool(TypedDict):
    storagePool: str



class DiskPlacementResourceGroup(TypedDict):
    resourceGroup: str


type DiskPlacement = DiskPlacementResourceGroup | DiskPlacementStoragePool
"""Azure resource group or Incus storage pool that holds the disk."""


type DiskFilesystem = Literal["ext4", "xfs"] | str



class DiskDiskKind(TypedDict):
    """Type and speed of a disk at AWS, Azure or Google Cloud."""

    name: str
    """Name of the type at the provider, such as `io2`, `Premium_LRS` or `pd-ssd`."""
    iops: NotRequired[int | None]
    """Provisioned IOPS, for a type that takes them."""
    throughput: NotRequired[int | None]
    """Provisioned throughput in MiB per second, or MB per second at Azure, for a type that takes it."""



class DiskAttachment(TypedDict):
    machine: str
    device: NotRequired[GuestDevice | None]
    interface: NotRequired[str | None]
    location: NotRequired[Location | None]



class DiskActivity(TypedDict):
    reads: int | None
    readBytes: int
    writes: int | None
    writtenBytes: int
    number: NotRequired[str | None]



class DirectSender(TypedDict):
    role: str
    replicas: int



class DigitaloceanZone(TypedDict):
    id: str
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""



class DigitaloceanPostgres(TypedDict):
    """DigitalOcean Managed PostgreSQL. Clusters take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files."""

    region: str
    """The DigitalOcean region slug."""
    size: str
    """The database plan size slug."""
    admits: NotRequired[list[Admission]]
    """Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone."""
    credential: NotRequired[str | None]



class DigitaloceanLaunch(TypedDict):
    """Image and network of a Droplet to create."""

    image: str
    """An image slug or numeric ID in the region."""
    ipv6: bool
    """(default: false)"""
    subnet: NotRequired[str | None]
    """UUID of an existing subnet of `vpc`. Leave it out when a declared subnet lists this machine."""
    vpc: NotRequired[str | None]
    """VPC UUID. Omit to use the regional default VPC."""



class DigitaloceanDroplet(TypedDict):
    """A Droplet size and region. Without `launch`, the plan prices the offering and creates nothing."""

    size: str
    """The size slug of the Droplet."""
    credential: NotRequired[str | None]
    """Credential variable prefix for DigitalOcean."""
    launch: NotRequired[DigitaloceanLaunch | None]
    """Image and network of the Droplet to create."""
    region: NotRequired[str | None]
    """A region slug. Omit it to discover the size in every offered region. Required with `launch`."""



class Difference(TypedDict):
    address: str
    fields: list[Field]
    subject: NotRequired[str | None]



class Diagnostic(TypedDict):
    message: str
    position: Position | None
    related: list[Position]



class DestroyInput(TypedDict, closed=True):
    environment: str
    delete: NotRequired[list[str]]
    """(default: [])"""
    out: NotRequired[str | None]
    workloads: NotRequired[bool]
    """(default: false)"""



class DesiredCopies(TypedDict):
    """Number of copies that should serve, since when and why."""

    copies: int
    since: str
    cause: ScalingCause



class Deployments(TypedDict):
    completed: list[Completion]
    """(default: [])"""
    pending: NotRequired[Begun | None]



class DeploymentServer(TypedDict, closed=True):
    host: str
    domain: NotRequired[str | None]
    environment: NotRequired[str | None]
    sshPort: NotRequired[int | None]
    user: NotRequired[str | None]



class DeploymentIdentity(TypedDict):
    revision: OriginRevision
    fingerprint: str
    publication: NotRequired[str | None]
    restores: NotRequired[str | None]
    reviewed: NotRequired[ReviewedRelease | None]
    source: NotRequired[str | None]



class Deployment(TypedDict):
    revision: OriginRevision
    ended: str | None
    signals: list[StoredSignal]



class Demand(TypedDict):
    replicas: int
    containers: int
    services: int
    daemons: int
    cpus: float
    memoryBytes: int
    gpus: int
    unspecifiedCpu: int
    unspecifiedMemory: int


type DeliveryState = Literal["pending", "sending", "refused", "suppressed", "accepted"] | str



class DeliveryReportWorkflow(TypedDict):
    kind: Literal["workflow"]
    value: dict[str, JsonValue]



class DeliveryReportRemoved(TypedDict):
    kind: Literal["removed"]
    value: Applied



class DeliveryReportPreview(TypedDict):
    kind: Literal["preview"]
    value: ReportSummary



class DeliveryReportPlan(TypedDict):
    kind: Literal["plan"]
    value: Plan



class DeliveryReportPartialPlan(TypedDict):
    kind: Literal["partialPlan"]
    value: Plan



class DeliveryReportDrift(TypedDict):
    kind: Literal["drift"]
    value: DriftReport



class DeliveryReportApplied(TypedDict):
    kind: Literal["applied"]
    value: ApplyApplied


type DeliveryReport = DeliveryReportWorkflow | DeliveryReportPlan | DeliveryReportPreview | DeliveryReportDrift | DeliveryReportApplied | DeliveryReportPartialPlan | DeliveryReportRemoved


_DeliveryInput = TypedDict("_DeliveryInput", {
    "from": NotRequired[str | None],
})


class DeliveryInput(_DeliveryInput, closed=True):
    action: NotRequired[ActionInput | None]
    branch: NotRequired[str | None]
    environment: NotRequired[str | None]
    preview: NotRequired[str | None]
    previewFor: NotRequired[str | None]
    repository: NotRequired[str | None]


type DefinitionSubjectName = Literal["backend", "local"] | str



class DefinitionSubjectDeclared(TypedDict):
    declared: str


type DefinitionSubject = DefinitionSubjectDeclared | DefinitionSubjectName


type DefinitionSiteFieldItem = int | str



class DefinitionSite(TypedDict):
    subject: DefinitionSubject
    field: list[DefinitionSiteFieldItem]



class DefinitionRefusal(TypedDict):
    at: DefinitionSite
    reason: str
    related: list[DefinitionSite]


type DefaultAlert = Literal["route-unreachable", "backup-late", "recovery-point-late", "certificate-expiring", "machine-silent", "collection-late", "disk-full", "dead-job", "relay-stuck", "restart-loop", "database-unreachable", "rehearsal-late", "drift", "duty-failing", "controller-silent", "demand-unmet"] | str


type DeadLetterCause = Literal["cancelled", "failed", "attempts", "expired", "diverged", "invalid"] | str



class DeadLetter(TypedDict):
    id: str
    attempt: int
    cause: DeadLetterCause
    enqueued: str
    finished: str
    headers: dict[str, str]
    payload: JsonValue
    failure: NotRequired[str | None]
    key: NotRequired[str | None]
    pending_effects: NotRequired[list[PendingEffect]]
    released_at: NotRequired[str | None]
    stream: NotRequired[StreamOrigin | None]


type DatasetEngine = Literal["valkey", "redis"] | str



class Dataset(TypedDict):
    engine: DatasetEngine
    captured: str
    image: str



class DatabaseSwitchover(TypedDict):
    environment: str
    instance: str
    members: list[DatabaseServer]
    planned: bool
    maxLag: int
    applied: bool
    divergences: NotRequired[list[DivergedMember]]
    failover: NotRequired[OpenFailover | None]
    replication: NotRequired[Replication | None]
    successor: NotRequired[str | None]



class DatabaseStatusInput(TypedDict, closed=True):
    environment: str
    instance: str



class DatabaseSizes(TypedDict):
    time: str
    databases: dict[str, int]



class DatabaseServers(TypedDict):
    environment: str
    instance: str
    members: list[DatabaseServer]
    divergences: NotRequired[list[DivergedMember]]
    failover: NotRequired[OpenFailover | None]
    replication: NotRequired[Replication | None]



class DatabaseServer(TypedDict):
    machine: str
    writes: bool
    lagBytes: NotRequired[int | None]
    paused: NotRequired[bool]
    position: NotRequired[str | None]
    silent: NotRequired[str | None]


type DatabaseRole = Literal["writer", "standby", "joining"] | str



class DatabaseReport[T](TypedDict):
    database: Database
    result: T



class DatabasePromoteInput(TypedDict, closed=True):
    environment: str
    instance: str
    apply: NotRequired[bool]
    """(default: false)"""
    maxLag: NotRequired[str | None]
    to: NotRequired[str | None]



class DatabaseMember(TypedDict):
    machine: str
    role: DatabaseRole
    failureDomain: NotRequired[str | None]



class DatabaseActivity(TypedDict):
    commits: int
    rollbacks: int
    blocks_read: int
    blocks_hit: int
    deadlocks: int
    temp_bytes: int
    reset: str | None
    transaction_age: int
    multixact_age: int
    nears_wraparound: bool



class Database(TypedDict):
    instance: str
    name: str



class DataVolume(TypedDict):
    volume: str



class DataKeysFields(TypedDict):
    instance: str
    namespace: str



class DataKeys(TypedDict):
    keys: DataKeysFields



class DataKeyValue(TypedDict):
    keyValue: str


type DataEffect = Literal["none", "retained", "copied", "rewritten", "deleted", "unknown"] | str



class DataDatabase(TypedDict):
    database: Database



class DataCopyPublished(TypedDict):
    published: PublishedCopy



class DataCopyAwaitedFields(TypedDict):
    resources: list[str]
    former: NotRequired[PublishedCopy | None]



class DataCopyAwaited(TypedDict):
    awaited: DataCopyAwaitedFields


type DataCopy = DataCopyAwaited | DataCopyPublished



class DataBucketFields(TypedDict):
    owner: str
    instance: str
    name: str
    writable: bool



class DataBucket(TypedDict):
    bucket: DataBucketFields


type Data = DataDatabase | DataKeyValue | DataKeys | DataBucket | DataVolume



class Dashboard(TypedDict):
    url: str



class DaemonSupervision(TypedDict):
    """Startup, restart, readiness, liveness and shutdown settings for a daemon."""

    start: Start | None
    """Start automatically at login for user daemons and at boot for system daemons."""
    restart: Restart | None
    """Restart policy after exit. Daemons restart after failure by default."""
    attempts: Attempts
    """Maximum number of start attempts. Unlimited by default. (default: \"unlimited\")"""
    stop: LifecycleStop
    """Shutdown signal and grace period. (default: {\"within\":\"10s\"})"""
    live: NotRequired[SupervisionLiveness | None]
    """How its machine tells that the daemon hangs, and restarts it: a probe that has passed before, or the time after which systemd misses its notification. Ask the program alone, as a probe that asks a database restarts the daemon when the database is down. Local runs do not probe."""
    ready: NotRequired[SupervisionReadiness | None]
    """Readiness probe. A daemon is ready at startup by default."""
    reload: NotRequired[ServiceReload | None]
    """How the daemon takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. `notify` needs `ready` to be `notify` as well."""



class DaemonStatusInput(TypedDict, closed=True):
    name: str
    environment: NotRequired[str]
    machine: NotRequired[str | None]



class DaemonRestartInput(TypedDict, closed=True):
    name: str
    environment: NotRequired[str]
    machine: NotRequired[str | None]



class DaemonReport(TypedDict):
    daemon: str
    environment: str
    machine: str | None
    instances: list[DaemonInstance]


type DaemonInstanceScope = Literal["user", "system"] | str
"""User or system service manager scope."""



class DaemonInstance(TypedDict):
    machine: str | None
    scope: DaemonInstanceScope
    supervisor: Manager
    unit: str
    status: NotRequired[ServiceStatus | None]



class Cutoff(TypedDict):
    earliest: str
    latest: str



class CurrentServing(TypedDict):
    state: Literal["serving"]
    source: str | None
    container: str | None
    ports: list[ServingPublished]
    restarts: int
    since: str



class CurrentExternal(TypedDict):
    state: Literal["external"]
    endpoint: str
    login: str | None
    owner: str
    account: CurrentAccount | None
    schema: SchemaAuthority | None
    changes: list[str]
    deniedPrefix: str | None
    refused: dict[str, str]



class CurrentExited(TypedDict):
    state: Literal["exited"]
    source: str | None
    status: int | None
    cause: str | None
    output: list[str]
    at: str



class CurrentCompleted(TypedDict):
    state: Literal["completed"]
    source: str | None



class CurrentAccount(TypedDict):
    name: str
    isConfirmed: bool



class CurrentAbsent(TypedDict):
    state: Literal["absent"]


type Current = CurrentExternal | CurrentServing | CurrentExited | CurrentCompleted | CurrentAbsent



class CreatedArchives(TypedDict):
    archives: list[Archive]
    branches: NotRequired[dict[str, str]]
    cleared: NotRequired[dict[str, list[Cleared]]]
    copies: NotRequired[list[RemovedCopy]]
    excluded: NotRequired[list[Exclusion]]
    failures: NotRequired[list[Failure[None]]]



class Crate(TypedDict):
    """Build settings for a Rust crate and its executable."""

    path: str
    """Path of the project relative to the repository root."""
    cache: list[str]
    """Cache directories relative to the repository root, preserved between builds. (default: [])"""
    env: dict[str, Expression]
    """Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`. (default: {})"""
    secrets: dict[str, Expression]
    """Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable. (default: {})"""
    bin: NotRequired[str | None]
    """Cargo binary to build, and to run in a process without an `entry`. Omit to build every binary of the crate."""
    build: NotRequired[list[str] | None]
    """Custom build command run after installing dependencies. Replaces the default build command."""
    images: NotRequired[BuildImages | None]
    """Builder and runtime base images pinned by digest. The builder provides the project's tools."""
    inputs: NotRequired[list[str] | None]
    """Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again."""
    packages: NotRequired[SystemPackages | None]
    """Debian packages installed in the builder or runtime image."""



class Coverage(TypedDict):
    archived: list[Selector]
    excluded: list[Exclusion]


type Course = Literal["forward", "withdraw", "forget"] | str



class CostReport(TypedDict):
    at: str
    backend: str
    environment: str
    quotes: list[Quote]
    total: list[Rate]
    """What the resources cost together however much they are used, one rate for each currency. Members of a machine pool count once they are ordered."""
    unrated: list[str]
    """Resources that cost by use, or at a rate nobody knows. The total has only what is due for them each hour."""
    unpriced: list[str]
    unrecorded: list[str]
    existing: list[str]
    billing: ReportBilling | None



class CostInput(TypedDict, closed=True):
    environment: str
    billed: NotRequired[BillingPeriod | None]



class Cores(TypedDict):
    since: str
    total: float
    user: float | None
    system: float | None



class CopyingBilling(TypedDict):
    includesCreation: bool
    minimumSeconds: int
    incrementSeconds: int



class Copying(TypedDict):
    method: CopyMethod
    billing: CopyingBilling
    lifetime: str | None
    recoverable: str | None
    nests: bool



class CopyUsageSample(TypedDict):
    at: str
    age: str
    value: float | None
    rate: float | None



class CopyUsage(TypedDict):
    namespace: str | None
    environment: str | None
    service: str | None
    unit: str
    reading: CopyUsageSample | None
    checkout: NotRequired[str | None]
    container: NotRequired[str | None]
    deployment: NotRequired[str | None]
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    process: NotRequired[str | None]
    session: NotRequired[str | None]
    version: NotRequired[str | None]



class CopyStatusStopped(TypedDict):
    address: str
    release: str
    wanted: int
    ready: int
    moved: bool
    state: Literal["stopped"]
    obstacle: NotRequired[str | None]
    pods: NotRequired[dict[str, PodStatus]]



class CopyStatusStarting(TypedDict):
    address: str
    release: str
    wanted: int
    ready: int
    moved: bool
    state: Literal["starting"]
    until: str
    obstacle: NotRequired[str | None]
    pods: NotRequired[dict[str, PodStatus]]



class CopyStatusServing(TypedDict):
    address: str
    release: str
    wanted: int
    ready: int
    moved: bool
    state: Literal["serving"]
    obstacle: NotRequired[str | None]
    pods: NotRequired[dict[str, PodStatus]]



class CopyStatusLeaving(TypedDict):
    address: str
    release: str
    wanted: int
    ready: int
    moved: bool
    state: Literal["leaving"]
    until: str
    obstacle: NotRequired[str | None]
    pods: NotRequired[dict[str, PodStatus]]


type CopyStatus = CopyStatusStarting | CopyStatusLeaving | CopyStatusServing | CopyStatusStopped



class CopySourceEnvironmentFields(TypedDict):
    name: str
    archive: str



class CopySourceEnvironment(TypedDict):
    environment: CopySourceEnvironmentFields



class CopySourceCheckout(TypedDict):
    checkout: str



class CopySourceBranchFields(TypedDict):
    name: str
    archive: str
    server: str



class CopySourceBranch(TypedDict):
    branch: CopySourceBranchFields


type CopySource = CopySourceCheckout | CopySourceEnvironment | CopySourceBranch



class CopyOrderNetwork(TypedDict):
    id: str
    dnsZone: NotRequired[str | None]
    public: NotRequired[bool]



class CopyOrderCapacity(TypedDict):
    size: str
    nodes: int | None
    storageBytes: int | None
    suspendTimeout: NotRequired[SuspendTimeout | None]



class CopyOrder(TypedDict):
    source: ObjectReference
    point: Point
    since: str
    copying: Copying
    capacity: CopyOrderCapacity
    network: CopyOrderNetwork | None
    sources: list[FirewallSource] | None
    parameters: dict[str, str]
    expiresAt: str | None


type CopyMethod = Literal["branch", "clone", "restore"] | str



class CopyInput(TypedDict, closed=True):
    source: str
    expire: NotRequired[str | None]
    """Time after which all data of this checkout is removed. Kept by default"""
    replace: NotRequired[bool]
    """(default: false)"""
    resource: NotRequired[list[str]]
    """Addresses of the databases, key-value stores, buckets and volumes to copy. Everything but volumes by default (default: [])"""
    schedules: NotRequired[bool]
    """(default: false)"""



class CopiedResource(TypedDict):
    source: CopySource
    captured: str
    cleared: NotRequired[ClearedCopy | None]



class Copied(TypedDict):
    copy: PublishedCopy
    empty: list[str]
    omitted: list[str]
    branches: NotRequired[dict[str, Branch]]
    original: NotRequired[Original | None]
    unbranched: NotRequired[list[str]]



class ControllerUpdateInput(TypedDict, closed=True):
    environment: str



class ControllerStatusUnread(TypedDict):
    requested: ControllerStatusRequest | None
    state: Literal["unread"]



class ControllerStatusRequestWithheld(TypedDict):
    state: Literal["withheld"]
    reason: str



class ControllerStatusRequestOpen(TypedDict):
    state: Literal["open"]
    version: str



class ControllerStatusRequestFulfilled(TypedDict):
    state: Literal["fulfilled"]


type ControllerStatusRequest = ControllerStatusRequestOpen | ControllerStatusRequestWithheld | ControllerStatusRequestFulfilled



class ControllerStatusReported(TypedDict):
    requested: ControllerStatusRequest | None
    state: Literal["reported"]
    active: bool
    version: str
    lastSeen: str
    refused: RefusedEngine | None
    failures: dict[str, ControllerStatusFailure]



class ControllerStatusMoved(TypedDict):
    requested: ControllerStatusRequest | None
    state: Literal["moved"]



class ControllerStatusInput(TypedDict, closed=True):
    environment: str



class ControllerStatusFailure(TypedDict):
    since: str
    reason: str



class ControllerStatusEnrolled(TypedDict):
    requested: ControllerStatusRequest | None
    state: Literal["enrolled"]


type ControllerStatus = ControllerStatusReported | ControllerStatusMoved | ControllerStatusEnrolled | ControllerStatusUnread



class ControllerRemoveInput(TypedDict, closed=True):
    environment: str
    machine: str



class ControllerInstallStatus(TypedDict):
    environment: str
    leader: str | None
    machines: dict[str, ControllerStatus]
    silent: dict[str, str]
    unmet: dict[str, UnmetDemand]
    waiting: dict[str, WaitingApp]
    unread: str | None



class ControllerInstallInput(TypedDict, closed=True):
    environment: str
    machine: str
    cpus: NotRequired[int | None]
    credentials: NotRequired[str | None]
    files: NotRequired[int | None]
    memory: NotRequired[str | None]
    workspace: NotRequired[str | None]



class ContinuousArchiving(TypedDict):
    """Base backups of whole PostgreSQL servers with the write-ahead log (WAL) of every change since, both written by pgBackRest. `lock` does not cover them, but a default retention of the bucket does. The alert `recovery-point-late` fires while changes older than `recoveryPointObjective` are in no archive."""

    keep: str
    """How far back you can return, in whole days such as `14d`. The store also holds the full base backup this time starts from, which is older."""
    recoveryPointObjective: str
    """Recovery point objective (RPO): the longest time whose changes may be lost with a server. Defaults to 5 minutes. A server with new changes uploads its log at least this often, so a shorter time stores more files. (default: \"5m\")"""
    baseBackups: BaseBackups
    """Copies of whole servers from which a recovery starts, to replay the log from there. (default: {\"every\":\"24h\",\"full\":\"168h\"})"""


type ContentionName = Literal["capacity", "surge"] | str


type Contention = ContentionName | ExclusiveUse


type ContainerUsageSample = Measurements | UnavailableReading


type ContainerUsageContainer = ContainerState | UnavailableReading



class ContainerUsage(TypedDict):
    container: ContainerUsageContainer
    sample: ContainerUsageSample | None



class ContainerState(TypedDict):
    time: str
    status: str
    started: str | None
    finished: str | None
    exit_code: int | None
    oom_killed: bool | None
    start_error: str | None
    restarts: int
    health: str | None
    failing_streak: int | None
    cpu_limit: float | None
    memory_limit_bytes: int | None
    task_limit: int | None
    network_mode: str | None



class ContactUnknown(TypedDict):
    kind: Literal["unknown"]
    reason: Unobserved



class ContactSilent(TypedDict):
    kind: Literal["silent"]
    since: str
    observers: int
    of: int



class ContactReachable(TypedDict):
    kind: Literal["reachable"]
    boot: str | None
    at: str
    missed_by: list[str]


type Contact = ContactReachable | ContactSilent | ContactUnknown



class ConsumerUnreadJobs(TypedDict):
    kind: Literal["unreadJobs"]



class ConsumerServing(TypedDict):
    kind: Literal["serving"]



class ConsumerRollout(TypedDict):
    kind: Literal["rollout"]



class ConsumerRollback(TypedDict):
    kind: Literal["rollback"]



class ConsumerRecovery(TypedDict):
    kind: Literal["recovery"]



class ConsumerPlan(TypedDict):
    kind: Literal["plan"]
    id: str



class ConsumerJobs(TypedDict):
    kind: Literal["jobs"]
    queue: str



class ConsumerImport(TypedDict):
    kind: Literal["import"]



class ConsumerDraining(TypedDict):
    kind: Literal["draining"]
    until: str



class ConsumerCurrent(TypedDict):
    kind: Literal["current"]


type Consumer = ConsumerDraining | ConsumerJobs | ConsumerPlan | ConsumerCurrent | ConsumerRollout | ConsumerServing | ConsumerRecovery | ConsumerUnreadJobs | ConsumerRollback | ConsumerImport


type ConnectorStage = Literal["renewing", "ended"] | str



class Connection(TypedDict):
    program: Program
    instance: str



class ConnectInput(TypedDict, closed=True):
    name: str
    command: NotRequired[list[str]]
    """The command and its arguments. Defaults to the target's shell or client (default: [])"""
    environment: NotRequired[str]
    stdin: NotRequired[str | None]
    """Text sent to the command's standard input"""



class ConflictingMessage(TypedDict):
    id: str
    queue: str
    signal: str | None
    key: str | None
    sent_at: str
    conflicted_at: str
    refusal: str | None
    payload: JsonValue


type ConflictResolution = Literal["requeue", "discard"]



class ConfirmationSupplier(TypedDict):
    by: Literal["supplier"]
    reason: str



class ConfirmationOperator(TypedDict):
    by: Literal["operator"]
    holder: InspectionHolder
    isOff: bool



class ConfirmationObservers(TypedDict):
    by: Literal["observers"]
    observers: int
    of: int


type Confirmation = ConfirmationObservers | ConfirmationOperator | ConfirmationSupplier


ConfigInput = TypedDict("ConfigInput", {}, closed=True)


type ComputeResource = Literal["cpu", "memory", "gpu", "disk"] | str



class Component(TypedDict):
    current: Current
    update: ProgressPhase | None
    activity: Activity | None
    exception: AppException | None
    since: str



class Completion(TypedDict):
    release: DeploymentIdentity
    at: str
    apps: dict[str, str]
    basis: NotRequired[dict[str, str]]
    replaces: NotRequired[list[str]]
    returned: NotRequired[dict[str, str]]



class Committed(TypedDict):
    release: DeploymentIdentity
    at: str
    covers: list[str]
    apps: dict[str, str]



class CollectionReading(TypedDict):
    namespace: str | None
    environment: str | None
    service: str | None
    observed: str
    source: ReadingSource
    attributes: NotRequired[list[JsonValue]]
    checkout: NotRequired[str | None]
    container: NotRequired[str | None]
    deployment: NotRequired[str | None]
    failure: NotRequired[Failure[None] | None]
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    process: NotRequired[str | None]
    sample: NotRequired[ReadingSample | None]
    session: NotRequired[str | None]
    version: NotRequired[str | None]



class ClusterStatusInput(TypedDict, closed=True):
    environment: str



class ClusterStatus(TypedDict):
    members: dict[str, MemberStatus]
    snapshots: list[TakenSnapshot]



class ClusterSnapshotInput(TypedDict, closed=True):
    environment: str
    cluster: str



class ClusterRotateInput(TypedDict, closed=True):
    environment: str
    cluster: str
    apply: NotRequired[bool]
    """(default: false)"""



class ClusterReport(TypedDict):
    environment: str
    clusters: dict[str, ClusterStatus]



class ClusterRecoverRecovery(TypedDict):
    cluster: str
    snapshot: str
    next: str
    applied: bool
    volumes: NotRequired[list[str]]



class ClusterRecoverInput(TypedDict, closed=True):
    environment: str
    cluster: str
    snapshot: str
    apply: NotRequired[bool]
    """(default: false)"""



class ClusterProgramVersionFields(TypedDict):
    copies: int



class ClusterProgramVersion(TypedDict):
    version: ClusterProgramVersionFields



class ClusterProgramTaskFields(TypedDict):
    uid: str
    progress: str



class ClusterProgramTask(TypedDict):
    task: ClusterProgramTaskFields


type ClusterProgram = ClusterProgramVersion | ClusterProgramTask



class ClusterInstallation(TypedDict):
    spatial: bool
    databases: NotRequired[dict[str, str]]
    libraries: NotRequired[list[str]]



class ClusterDistributionKubernetes(TypedDict):
    kubernetes: Kubernetes



class ClusterDistributionK3s(TypedDict):
    k3s: K3s


type ClusterDistribution = ClusterDistributionKubernetes | ClusterDistributionK3s
"""Cluster your team runs, or K3s that the engine installs."""



class CloudflareZone(TypedDict):
    id: str
    account: NotRequired[str | None]
    """The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain."""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""



class CloudflareTunnel(TypedDict):
    """Publish the route through a Cloudflare tunnel."""

    cache: bool
    """Enable Cloudflare caching where the origin's response permits it. (default: false)"""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str | None]
    """Credential prefix for the account managing this tunnel."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""



class ClosedEntrance(TypedDict):
    cause: WithdrawalCause
    since: str
    returns: str



class ClearedUnmatched(TypedDict):
    unmatched: str



class ClearedSubscription(TypedDict):
    subscription: str



class ClearedRows(TypedDict):
    rows: str



class ClearedQueue(TypedDict):
    queue: str


ClearedLargeObjects = TypedDict("ClearedLargeObjects", {
    "large-objects": int,
})


ClearedForeignServer = TypedDict("ClearedForeignServer", {
    "foreign-server": str,
})


ClearedCronJob = TypedDict("ClearedCronJob", {
    "cron-job": str,
})



class ClearedCopy(TypedDict):
    database: NotRequired[list[Cleared]]
    excluded: NotRequired[list[ExcludedExtension]]
    jobs: NotRequired[dict[str, dict[str, int]]]


type Cleared = ClearedRows | ClearedUnmatched | ClearedCronJob | ClearedQueue | ClearedSubscription | ClearedForeignServer | ClearedLargeObjects



class ClaimRemoval(TypedDict):
    environment: str
    addresses: list[str]
    removed: list[InspectionHolder]



class Choice(TypedDict):
    on: dict[str, int]
    passed: dict[str, Passed]



class Checksums(TypedDict):
    failures: int
    databases: list[str]
    last_failure: str | None



class Checkpoints(TypedDict):
    scheduled: int
    requested: int
    reset: str | None



class CheckoutDocker(TypedDict):
    daemon: str
    socket: str



class Checkout(TypedDict):
    folder: OsString
    containerPorts: NotRequired[dict[str, int]]
    databases: NotRequired[dict[str, BranchedDatabase]]
    disk: NotRequired[OsString | None]
    docker: NotRequired[CheckoutDocker | None]
    guest: NotRequired[LocalDocker | None]
    paused: NotRequired[Writers]
    ports: NotRequired[dict[str, int]]



class CheckFailure(TypedDict):
    kind: str
    message: str



class Check(TypedDict):
    probe: ProbeIdentity
    endpoint: str
    started: str
    elapsed: TelemetryRetentionDuration
    method: str | None
    status: int | None
    peer: str | None
    certificate: Validity | None
    failure: CheckFailure | None


type ChargeCategory = Literal["Usage", "Purchase", "Tax", "Credit", "Adjustment"] | str



class ChangedTable(TypedDict):
    database: str
    schema: str
    name: str



class ChangeReasonRequired(TypedDict):
    required: str


type ChangeReasonName = Literal["missing", "unrecorded", "undeclared", "unfinished", "stopped", "requested", "standing"] | str



class ChangeReasonDrifted(TypedDict):
    drifted: list[str]



class ChangeReasonDeclared(TypedDict):
    declared: list[str]



class ChangeReasonAdopted(TypedDict):
    adopted: str


type ChangeReason = ChangeReasonDeclared | ChangeReasonDrifted | ChangeReasonRequired | ChangeReasonAdopted | ChangeReasonName


type ChangePart = Literal["sources", "capacity", "endpoint"] | str



class ChangeFirewall(TypedDict):
    sources: list[FirewallSource]
    awaited: list[str]



class ChangeCharge(TypedDict):
    amount: str
    currency: str
    per: str | None
    by_use: NotRequired[bool]
    """Rate of what is stored, sent or read, which nobody knows beforehand. A total names it and never adds it up."""



class ChangeCapacitySufficient(TypedDict):
    kind: Literal["sufficient"]



class ChangeCapacityExhausted(TypedDict):
    kind: Literal["exhausted"]
    limit: int



class ChangeCapacityEvicting(TypedDict):
    kind: Literal["evicting"]
    limit: int


type ChangeCapacity = ChangeCapacityExhausted | ChangeCapacityEvicting | ChangeCapacitySufficient


type ChallengeName = Literal["http", "dns"] | str


type Challenge = ChallengeName | EnvironmentZone
"""Proof that a hostname is yours, as a certificate authority asks for it."""



class CertificateAuthority(TypedDict):
    """Certificate authority that issues over ACME, in place of Let's Encrypt."""

    directory: str
    """ACME directory URL over HTTPS."""
    externalAccount: NotRequired[ExternalAccount | None]
    """Account your team has at the authority. Google Trust Services and ZeroSSL issue to such accounts alone. Omit for an authority that asks for none."""



class CarrierPeering(TypedDict):
    type: Literal["peering"]
    network: str
    peer: str



class CarrierOwn(TypedDict):
    type: Literal["own"]



class CarrierNetwork(TypedDict):
    type: Literal["network"]
    network: str



class CarrierMesh(TypedDict):
    type: Literal["mesh"]
    network: str
    device: NotRequired[str | None]



class CarrierLoopback(TypedDict):
    type: Literal["loopback"]



class CarrierInternet(TypedDict):
    type: Literal["internet"]



class CarrierBridge(TypedDict):
    type: Literal["bridge"]


type Carrier = CarrierPeering | CarrierMesh | CarrierNetwork | CarrierBridge | CarrierLoopback | CarrierOwn | CarrierInternet



class CapturedTextEnds(TypedDict):
    first: str
    last: str


type CapturedText = CapturedTextEnds | str



class CapturedStream(TypedDict):
    value: CapturedText
    omittedBytes: int


_CallerPathRoute = TypedDict("_CallerPathRoute", {
    "from": list[str] | None,
})


class CallerPathRoute(_CallerPathRoute):
    through: str | None
    carrier: Carrier
    to: RouteAttachment | None



class BurnRateState(TypedDict):
    rule: BurnRateRule
    limit: float
    burn_rate: float
    long: ObjectiveReportAvailability
    short: ObjectiveReportAvailability
    state: AlertState



class BurnRateRuleBurnRate(TypedDict):
    budget: float
    short: TelemetryRetentionDuration
    long: TelemetryRetentionDuration



class BurnRateRule(TypedDict):
    name: str
    severity: Severity
    condition: BurnRateRuleBurnRate



class Builds(TypedDict):
    """Where images are built and which finished steps builders share. An environment takes what it leaves out from the backend."""

    builders: NotRequired[list[Builder] | None]
    """Builders in order of preference. Each platform of an image goes to the first one that runs it without emulation. Without builders, images are built on the machines that run the app, which an empty list asks for too."""
    cache: NotRequired[str | None]
    """Repository in which builders keep finished steps for each other, such as `ghcr.io/acme/shop-cache`. It holds source files too. An empty builder then runs only the steps that changed. Omit to keep steps on the builder that ran them."""



class BuildkitTls(TypedDict):
    """Certificates of a connection to a BuildKit server."""

    authority: NotRequired[str | None]
    """Authority that signed the certificate of the server, stated by the content of its PEM file. Omit to trust the authorities of the system."""
    credential: NotRequired[str | None]
    """Prefix of the supplier secrets `<prefix>_CERTIFICATE` and `<prefix>_KEY`, with which the engine proves its identity. Omit when the server asks for none."""



class Buildkit(TypedDict):
    """Address and TLS settings of a BuildKit server."""

    endpoint: str
    """Address of the server, such as `tcp://builder.internal:1234` or `unix:///run/buildkit/buildkitd.sock`."""
    tls: NotRequired[BuildkitTls | None]
    """TLS settings. Omit for a server that takes unencrypted connections."""



class BuilderMachine(TypedDict):
    """Docker of a machine in this environment, or of a server from one of its machine pools. A deployment that builds orders a member of the pool and gives it back afterwards. Neither runs a workload unless `place` names it."""

    machine: str



class BuilderBuildkit(TypedDict):
    """BuildKit server that the computer that deploys can reach."""

    buildkit: Buildkit


type Builder = BuilderMachine | BuilderBuildkit | Literal["local"]
"""Builder of container images, chosen independently of the machines that run them."""



class BuildSource(TypedDict):
    pin: str
    former: NotRequired[str | None]



class BuildImages(TypedDict):
    builder: str
    runtime: str



class BuildContextImage(TypedDict):
    """Existing container image pinned by digest."""

    image: str



class BuildContextFolder(TypedDict):
    """Folder relative to the repository root."""

    folder: str



class BuildContextApp(TypedDict):
    """Image that another app of this backend builds or names, for the same platform."""

    app: str


type BuildContext = BuildContextApp | BuildContextFolder | BuildContextImage
"""Input of a Dockerfile beside its context."""



class BucketRestoreOperationReplaceFields(TypedDict):
    version: str | None
    current: OperationRevision



class BucketRestoreOperationReplace(TypedDict):
    replace: BucketRestoreOperationReplaceFields



class BucketRestoreOperationRemove(TypedDict):
    remove: OperationRevision



class BucketRestoreOperationAddFields(TypedDict):
    version: str | None



class BucketRestoreOperationAdd(TypedDict):
    add: BucketRestoreOperationAddFields


type BucketRestoreOperation = BucketRestoreOperationAdd | BucketRestoreOperationReplace | BucketRestoreOperationRemove



class BucketRestore(TypedDict):
    bucket: str
    archive: list[int]
    conditions: RestoreConditions
    operations: dict[str, BucketRestoreOperation]



class BucketEvidence(TypedDict):
    offering: HostedService
    name: str
    standing: SyncStatus
    versioning: str | None
    public: bool | None
    expirationDays: list[int] | None
    origins: list[str] | None
    objectLock: ObjectLockSettings | None
    publicAccessBlock: list[PublicAccessBlock] | None
    encryption: list[str] | None
    unresolved: list[str]



class BucketCopies(TypedDict):
    """What a sanitized copy of an environment's data, from which a checkout or preview starts, leaves out."""

    omit: list[str]
    """Keys or object names that stay behind, such as `session:*`, as the app writes them. (default: [])"""



class Bucket(TypedDict):
    """Object storage bucket with optional sharing, public reads, expiration, and object locks."""

    public: bool
    """Allow object reads without credentials to everybody who reaches the store. On a machine that is its private addresses alone. Defaults to `false`. (default: false)"""
    lock: bool
    """Keep app credentials from deleting or replacing stored objects. Each stays held until `expire`, for 36,500 days at most, even after `lock` is turned off. Defaults to `false`. (default: false)"""
    origins: list[str]
    """Web origins, such as `https://shop.example.com`, whose pages can read and write objects with a signed URL. Omit to answer no page. (default: [])"""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    copies: NotRequired[BucketCopies | None]
    """What a sanitized copy of these objects leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty."""
    expire: NotRequired[str | None]
    """Expire objects after this many whole days. Omit to keep objects until deleted."""
    name: NotRequired[str | None]
    """Shared bucket name. Omit to create a bucket private to the app."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""



class BranchedDatabase(TypedDict):
    url: str
    environment: str
    expires: NotRequired[str | None]



class BranchedArchive(TypedDict):
    archive: str
    captured: str
    database: str



class Branch(TypedDict):
    age: str
    expires: str | None



class BorrowedObject(TypedDict):
    program: str
    contract: str
    missing: NotRequired[Absence | None]
    terms: NotRequired[Terms | None]
    usage: NotRequired[ProgramUse | None]



class BootDisk(TypedDict):
    """Capacity and optional provider disk type for the boot disk of a new machine."""

    size: str
    kind: NotRequired[DiskDiskKind | None]
    """Provider disk type. Incus uses the type of its storage pool. Azure boot disks take no provisioned IOPS or throughput."""



class BindingGranted(TypedDict):
    """Object another environment grants to this one, at the revision you reviewed: `<backend>/<environment>/<address>@<revision>`."""

    granted: str



class BindingExisting(TypedDict):
    """Database or bucket on that server to use. The engine gives the app a login and never changes or removes the object."""

    existing: str



class BindingEndpoint(TypedDict):
    """Endpoint of an object nobody manages here."""

    endpoint: ExternalEndpoint



class BindingAdopt(TypedDict):
    """Database or bucket on that server to take over. The engine then manages it as one it created."""

    adopt: str


type Binding = BindingExisting | BindingAdopt | BindingGranted | BindingEndpoint
"""Object that satisfies a request: `existing` or `adopt` names one on the server that serves the app, `granted` one another environment grants, `endpoint` one elsewhere."""



class BinaryFile(TypedDict):
    """Upload an executable from a path relative to the project. It gets the name the daemon's command starts with."""

    file: str


type Binary = BinaryFile | Literal["present"]
"""Source of the daemon executable."""



class BillingScopeHostinger(TypedDict):
    credential: str | None
    provider: Literal["hostinger"]



class BillingScopeGoogle(TypedDict):
    credential: str | None
    provider: Literal["google"]
    project: str
    export: str | None



class BillingScopeDigitalocean(TypedDict):
    credential: str | None
    provider: Literal["digitalocean"]



class BillingScopeAzure(TypedDict):
    credential: str | None
    provider: Literal["azure"]
    subscription: str



class BillingScopeAws(TypedDict):
    credential: str | None
    provider: Literal["aws"]
    region: str


type BillingScope = BillingScopeGoogle | BillingScopeAws | BillingScopeAzure | BillingScopeDigitalocean | BillingScopeHostinger


_BillingPeriod = TypedDict("_BillingPeriod", {
    "from": str,
})


class BillingPeriod(_BillingPeriod, closed=True):
    until: str



class BillingAccount(TypedDict):
    scope: BillingScope
    resources: list[str]
    evidence: EvidenceOfStatement



class Begun(TypedDict):
    release: DeploymentIdentity
    awaitsRollouts: NotRequired[bool]
    replaces: NotRequired[list[str]]



class BatchTraces(TypedDict):
    signal: Literal["traces"]
    data: JsonValue



class BatchMetrics(TypedDict):
    signal: Literal["metrics"]
    data: JsonValue



class BatchLogs(TypedDict):
    signal: Literal["logs"]
    data: JsonValue


type Batch = BatchMetrics | BatchLogs | BatchTraces


_BasisScope = TypedDict("_BasisScope", {
    "except": list[str],
})


class BasisScope(_BasisScope):
    write: list[str]
    read: list[str]



class Basis(TypedDict):
    scope: BasisScope
    parts: dict[str, str]
    moves: dict[str, str]



class BaseRust(TypedDict):
    """A crate folder of a Cargo workspace. A process without an `entry` runs `bin`, unless `build` replaces the build."""

    rust: Crate



class BasePython(TypedDict):
    """A Python project folder locked by uv, Poetry or pip. Each process states its `entry`."""

    python: Package



class BaseNode(TypedDict):
    """A package folder of a Node project locked by pnpm, npm, Yarn or Bun. A process without an `entry` runs `npm start`."""

    node: NodePackage



class BaseDotnet(TypedDict):
    """A .NET project file. A process without an `entry` runs the executable named after the file, unless `build` replaces the build."""

    dotnet: Package



class BaseBackups(TypedDict):
    """How often whole PostgreSQL servers are copied. Most copies hold only what changed since the one before."""

    every: str
    """Time between two base backups. Defaults to a day. A recovery replays the log since one of them, so a shorter time makes it faster. (default: \"24h\")"""
    full: str
    """Time between two full ones, and no less than `every`. Defaults to 7 days. A longer time uploads less, but a recovery reads more base backups, and the store holds expired ones for longer. (default: \"168h\")"""



class BaseBackup(TypedDict):
    label: str
    kind: BackupKind
    position: str
    first: str
    last: str
    started: str
    completed: str
    bytes: int
    storedBytes: int
    image: str | None
    settings: dict[str, str]
    isDamaged: bool


type Base = BaseNode | BasePython | BaseDotnet | BaseRust
"""Source project built with its language toolchain and package manager."""



class Balance(TypedDict):
    name: str
    amount: str
    billingCurrency: str
    reported: str



class Bake(TypedDict):
    """How long each step is watched, and what it is judged by."""

    time: str
    """Time both versions serve at least before the next step, such as `10m`."""
    limits: ReleaseLimits
    """How much worse the new version may run. Above a limit the former one returns. Without limits the time alone passes. (default: {\"confidence\":0.95,\"percentile\":0.95})"""
    within: NotRequired[str | None]
    """Time from the beginning of a step within which its limits have to be decided, such as `2h`. The step goes on as soon as they are, and waits for a person after it. Defaults to `time`. Few requests reach the new version in a small step, so it needs the longest."""



class BackupsUnreadUndescribed(TypedDict):
    subject: Subject
    id: str
    refusal: str
    version: NotRequired[str | None]



class BackupsUnreadMalformed(TypedDict):
    subject: Subject
    id: str
    bytes: int
    hold: Hold | None
    reason: str
    version: NotRequired[str | None]


type BackupsUnread = BackupsUnreadMalformed | BackupsUnreadUndescribed



class BackupTestInput(TypedDict, closed=True):
    archive: NotRequired[str | None]
    at: NotRequired[str | None]
    data: NotRequired[str | None]
    environment: NotRequired[str]
    live: NotRequired[str | None]
    machine: NotRequired[str | None]
    timeline: NotRequired[int | None]



class BackupSchedule(TypedDict):
    """An explicit schedule and retention policy for recovery copies in the selected bucket."""

    every: str
    """Time between scheduled backup attempts for one database or key-value store."""
    keep: str
    """Time to keep each copy the schedule made, such as `30d`. The newest one stays, and copies made on request stay until you remove them."""
    within: NotRequired[str | None]
    """Longest time one run may take before it is ended, so that it holds no later one back. Defaults to `every`, which it cannot exceed."""



class BackupRestoreInput(TypedDict, closed=True):
    environment: str
    archive: NotRequired[str | None]
    at: NotRequired[str | None]
    data: NotRequired[str | None]
    keepUntil: NotRequired[str | None]
    out: NotRequired[str | None]
    timeline: NotRequired[int | None]
    unsent: NotRequired[list[str]]
    """(default: [])"""
    withdraw: NotRequired[bool]
    """(default: false)"""



class BackupRemoveInput(TypedDict, closed=True):
    environment: str
    data: str
    archive: str
    out: NotRequired[str | None]
    sanitized: NotRequired[bool]
    """(default: false)"""



class BackupPruneInput(TypedDict, closed=True):
    environment: str
    apply: NotRequired[bool]
    """(default: false)"""



class BackupListInput(TypedDict, closed=True):
    environment: str
    data: NotRequired[str | None]
    sanitized: NotRequired[bool]
    """(default: false)"""
    versions: NotRequired[bool]
    """(default: false)"""



class BackupListBackups(TypedDict):
    archives: list[Archive]
    continuous: NotRequired[list[ServerArchive]]
    failures: NotRequired[list[Failure[None]]]
    former: NotRequired[list[FormerArchives]]
    unread: NotRequired[list[BackupsUnread]]


type BackupKind = Literal["full", "differential", "incremental"] | str



class BackupForgetInput(TypedDict, closed=True):
    environment: str
    id: str
    out: NotRequired[str | None]



class BackupCreateInput(TypedDict, closed=True):
    environment: str
    data: NotRequired[str | None]
    sanitized: NotRequired[bool]
    """(default: false)"""



class Backup(TypedDict):
    id: str
    createdAt: str | None
    bytes: int | None
    ready: bool


type BackendType = Literal["client backend"] | str



class BackendStatus(TypedDict):
    backend_type: BackendType
    state: SessionState
    wait_event_type: WaitEventType | None



class BackendImage(TypedDict):
    """Prebuilt container image."""

    reference: str
    """Container image reference pinned by digest."""


BackendDelivery = TypedDict("BackendDelivery", {
    "github.delivery": GithubDelivery,
})



class BackendCount(TypedDict):
    database: str
    role: str | None
    status: BackendStatus | None
    count: int



class Backend(TypedDict):
    """Backend definition containing apps, environments, and defaults shared across deployments."""

    schema: str
    """Version of the SDK that emitted the definition."""
    backend: str
    """Backend name used to identify its deployments and resources."""
    secrets: SecretSources
    """Default sources for application values, supplier credentials and state credentials. Each unspecified scope uses the process environment. (default: {})"""
    builds: Builds
    """Builders of images and the steps they share. An environment can state its own. By default, images are built on the machines that run them. (default: {})"""
    registries: dict[str, RegistryConnection]
    """Registries that need another connection than HTTPS with a publicly trusted certificate, by the host that images name. `apply` sets up the Docker of each machine for them, and `up` that of this computer. (default: {})"""
    hosted: list[HostedService]
    """Default hosted services by resource category. Named environments can override individual categories. (default: [])"""
    local: Local
    """Configuration for running the backend on the development computer. (default: {\"containers\":[],\"daemons\":[],\"docker\":{},\"instances\":[],\"overrides\":[],\"postgres\":{},\"selfHosted\":[],\"volumes\":[]})"""
    apps: list[App]
    """Apps defined in this backend. Named environments run every app by default. (default: [])"""
    environments: list[Environment]
    """Named deployment environments, such as staging and production. (default: [])"""
    delivery: NotRequired[BackendDelivery | None]
    """How a code host promotes revisions and manages previews for this backend."""
    exchange: NotRequired[Store | None]
    """Store through which environments of other backends read what this one grants. Defaults to `state`. State the same one in each backend that grants or uses."""
    mesh: NotRequired[Mesh | None]
    """Encrypted network that the machines of each environment join. An environment can state its own."""
    registry: NotRequired[str | None]
    """Repository that receives images built from this definition and the source of each, such as `ghcr.io/acme/shop`. An environment can name its own."""
    state: NotRequired[Store | None]
    """Existing dedicated store for remote state. A bucket must support conditional object writes and be separate from the backup bucket."""
    telemetry: NotRequired[Telemetry | None]
    """Default OpenTelemetry export destination for application processes."""
    timeout: NotRequired[str | None]
    """Maximum duration of an engine operation, measured from command start. Omit to use the caller's deadlines and cancellation."""



class AzureZone(TypedDict):
    id: str
    subscription: str
    resourceGroup: str
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""



class AzureVirtualMachine(TypedDict):
    """An Azure virtual machine in a subscription and location. Without `launch`, the plan prices the offering and creates nothing."""

    subscription: str
    """The Azure subscription ID."""
    region: str
    """The Azure location name."""
    size: str
    """The virtual machine SKU name."""
    credential: NotRequired[str | None]
    """Credential variable prefix for Azure."""
    launch: NotRequired[AzureLaunch | None]
    """Image and network of the virtual machine to create."""
    resourceGroup: NotRequired[str | None]
    """Resource group for the machine and the objects created with it. Required with `launch`."""
    zone: NotRequired[str | None]
    """A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings."""


type AzureSecurity = Literal["standard", "trusted-launch"] | str
"""`trusted-launch` starts with Secure Boot and a virtual TPM. `standard` has neither, for unsigned drivers and for machine images."""


type AzureRedundancy = Literal["zone", "local"] | str
"""Copies of an Azure share within its region."""



class AzureLaunch(TypedDict):
    """Image and network of a virtual machine to create."""

    image: AzureImage
    networkInterface: NotRequired[str | None]
    """The ARM resource ID of an existing network interface. Omit when a declared subnet assigns this machine."""
    security: NotRequired[AzureSecurity | None]
    """Security type. Omit to let Azure choose Trusted Launch where image and size allow it."""



class AzureImageMarketplaceFields(TypedDict):
    publisher: str
    offer: str
    sku: str
    version: str



class AzureImageMarketplace(TypedDict):
    marketplace: AzureImageMarketplaceFields



class AzureImageId(TypedDict):
    id: str


type AzureImage = AzureImageId | AzureImageMarketplace
"""An Azure image resource ID or a version of a platform image."""



class AzureFlexibleServer(TypedDict):
    """Azure Database for PostgreSQL Flexible Server. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files."""

    subscription: str
    """The Azure subscription ID."""
    region: str
    """The Azure location name."""
    resourceGroup: str
    """Resource group of the server."""
    tier: str
    """The Flexible Server SKU tier."""
    size: str
    """The Flexible Server SKU name."""
    admits: NotRequired[list[Admission]]
    """Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone."""
    credential: NotRequired[str | None]



class AzureFiles(TypedDict):
    """Azure Files share with NFS in a subscription and location."""

    subscription: str
    """The Azure subscription ID."""
    region: str
    """The Azure location name."""
    resourceGroup: str
    """Resource group of the share."""
    redundancy: AzureRedundancy
    """Where Azure keeps copies of the files. Defaults to `zone`. (default: \"zone\")"""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    credential: NotRequired[str | None]
    """Credential variable prefix for Azure."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    iops: NotRequired[int | None]
    """Provisioned IOPS. Omit to use what Azure recommends for the size."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    size: NotRequired[str | None]
    """Capacity. Required for a new share. A larger size grows it."""
    subnet: NotRequired[str | None]
    """The ARM resource ID of an existing subnet for the private endpoint of the share. Leave it out when a declared subnet lists the machines that mount it."""
    throughput: NotRequired[int | None]
    """Provisioned throughput in MiB per second. Omit to use what Azure recommends for the size."""



class AzureBlob(TypedDict):
    """Existing Azure Blob Storage container. A token stated in `AZURE_ACCESS_TOKEN` must be issued for `https://storage.azure.com`."""

    account: str
    """Storage account name."""
    container: str
    credential: NotRequired[str | None]
    """Credential variable prefix for Azure."""



class AwsZone(TypedDict):
    id: str
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    region: NotRequired[str | None]
    """The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint."""



class AwsThroughputProvisioned(TypedDict):
    """Hold a fixed throughput in MiB per second."""

    provisioned: int


type AwsThroughputName = Literal["elastic", "bursting"] | str


type AwsThroughput = AwsThroughputProvisioned | AwsThroughputName
"""Throughput mode of an EFS filesystem."""



class AwsS3(TypedDict):
    bucket: str
    credential: NotRequired[str | None]
    """Prefix for this bucket's AWS credentials."""
    region: NotRequired[str | None]
    """AWS region. When omitted the AWS SDK resolves the region."""


_AwsRds = TypedDict("_AwsRds", {
    "class": str,
})


class AwsRds(_AwsRds):
    """Amazon RDS for PostgreSQL in an AWS region. New servers take the extensions RDS lists for their version, queues and streams from PostgreSQL 19, and require databases without schema files."""

    region: str
    """The AWS region."""
    credential: NotRequired[str | None]
    securityGroups: NotRequired[list[str]]
    """IDs of existing security groups, whose rules decide who connects to the server. Include one that admits the computer that applies. Omit to use the default group of the VPC, which admits its own members alone."""



class AwsLaunch(TypedDict):
    """Image and network of an EC2 instance to create."""

    ami: str
    """The Amazon Machine Image to launch."""
    securityGroups: list[str]
    """IDs of existing security groups. Omit to use the default group of the network. (default: [])"""
    publicIp: NotRequired[bool | None]
    """Assign a public IPv4 address. Defaults to `true`. With `private: true` on the machine, the subnet decides."""
    sshKey: NotRequired[str | None]
    """Name of an existing EC2 key pair to admit beside the engine's own key."""
    subnet: NotRequired[str | None]
    """An existing subnet ID. Leave it out when a declared subnet lists this machine."""



class AwsEfs(TypedDict):
    """Amazon EFS filesystem in an AWS region. It grows and shrinks with its files."""

    region: str
    """The AWS region."""
    throughput: AwsThroughput
    """Throughput of the filesystem. Defaults to `elastic`. (default: \"elastic\")"""
    subnets: list[str]
    """IDs of existing subnets to mount the filesystem from, one per Availability Zone. Leave it out when declared subnets list the machines that mount it. (default: [])"""
    securityGroups: list[str]
    """IDs of existing security groups, whose rules decide who connects to the filesystem. Leave it out when declared subnets list the machines that mount it. (default: [])"""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    automaticBackups: NotRequired[bool | None]
    """Daily backups that AWS keeps and charges for. Omit to leave them to AWS, which makes them for a filesystem in a single `zone`. The `backup` of an environment is separate and writes archives of its own."""
    credential: NotRequired[str | None]
    """Credential variable prefix for the AWS account."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    zone: NotRequired[str | None]
    """An Availability Zone in that region that alone keeps the files. Omit to keep them in several zones."""



class AwsEc2(TypedDict):
    """An EC2 instance in an AWS region. Without `launch`, the plan prices the offering and creates nothing."""

    instanceType: str
    """The EC2 instance type, such as `c8g.large`."""
    region: str
    """The AWS region."""
    credential: NotRequired[str | None]
    """Credential variable prefix for the AWS account."""
    launch: NotRequired[AwsLaunch | None]
    """Image and network of the instance to create."""
    zone: NotRequired[str | None]
    """An Availability Zone in that region. Omit it to discover all zone offerings."""



class AwaitedSourceContinuousFields(TypedDict):
    recovery: ServerRecovery
    until: str



class AwaitedSourceContinuous(TypedDict):
    continuous: AwaitedSourceContinuousFields



class AwaitedSourceArchive(TypedDict):
    archive: Archive


type AwaitedSource = AwaitedSourceArchive | AwaitedSourceContinuous



class AwaitedArchive(TypedDict):
    reservation: str
    store: Store
    source: AwaitedSource
    owners: list[str]


type Awaited = Literal["time", "nextRun", "action"] | str



class AutoscaleScalingTargetRequests(TypedDict):
    """Requests per second that a copy gets."""

    requests: float



class AutoscaleScalingTargetQueueAge(TypedDict):
    """Age that the oldest job ready for the program may reach."""

    queueAge: str



class AutoscaleScalingTargetMemory(TypedDict):
    """Part of its memory limit that a copy uses, at most 0.9."""

    memory: float



class AutoscaleScalingTargetCpu(TypedDict):
    """Part of its CPU limit that a copy uses, at most 0.9."""

    cpu: float


type AutoscaleScalingTarget = AutoscaleScalingTargetCpu | AutoscaleScalingTargetMemory | AutoscaleScalingTargetRequests | AutoscaleScalingTargetQueueAge
"""Use of the copies of a program, and the value to keep it at."""



class Autoscale(TypedDict):
    """Range of copies whose count follows the use of a program."""

    min: int
    """Fewest copies. With `0`, the program has no copy until a job waits for it, which takes a `queueAge` target."""
    max: int
    """Most copies."""
    targets: list[AutoscaleScalingTarget]
    """Use that the copies should have on average. The target that takes the most copies decides their count."""
    stabilization: NotRequired[str | None]
    """Time for which fewer copies have to suffice before any stops. Defaults to 5 minutes. More copies start at once."""



class AutomaticRecovery(TypedDict):
    """How controllers recover a lost machine."""

    after: str
    """Time without contact to most controllers after which the machine counts as lost. Its supplier can confirm it earlier. Defaults to 2 minutes. (default: \"2m\")"""
    replace: bool
    """Order a new server when the lost one is gone or does not start again. Servers with a paid term are never ordered this way. Defaults to true. (default: true)"""



class AuthorityReport(TypedDict):
    certificates: str
    """Certificates of the environment's own authority in PEM. While another one takes over, both are here"""


type Attempts = Literal["unlimited"] | int
"""Maximum start attempts. Accepts a positive count or `unlimited`."""



class AssetDetailsSnapshot(TypedDict):
    snapshot: ObservedAssetDetailsSnapshot



class AssetDetailsImage(TypedDict):
    image: ObservedAssetDetailsImage



class AssetDetailsDisk(TypedDict):
    disk: ObservedAssetDetailsDisk



class AssetDetailsAddress(TypedDict):
    address: ObservedAssetDetailsAddress


type AssetDetails = AssetDetailsDisk | AssetDetailsSnapshot | AssetDetailsAddress | AssetDetailsImage



class ArchiverActivity(TypedDict):
    archived: int
    failed: int
    last_archive: str | None
    last_failure: str | None
    reset: str | None



class ArchivedSourceSanitized(TypedDict):
    sanitized: str


type ArchivedSource = ArchivedSourceSanitized | Selector



class ArchiveReaderPgRestoreDirectoryZstdStatistics(TypedDict):
    major: int


ArchiveReader = TypedDict("ArchiveReader", {
    "pg-restore-directory-zstd-statistics": ArchiveReaderPgRestoreDirectoryZstdStatistics,
})



class ArchiveDeletion(TypedDict):
    credential: str
    """Credential variable prefix for deletion. The writer uses a different credential."""
    on: NotRequired[str | None]
    """Machine that runs retention, for `continuous` too. It must not write archives. Omit to run retention through the operator."""



class Archive(TypedDict):
    subject: Subject
    id: str
    captured: str
    expiry: Expiry
    bytes: int
    sha256: str
    hold: Hold | None
    description: JsonValue
    version: NotRequired[str | None]



class ApplyReportRestored(TypedDict):
    kind: Literal["restored"]
    value: Restored



class ApplyReportRemoved(TypedDict):
    kind: Literal["removed"]
    value: Applied



class ApplyReportReceipt(TypedDict):
    kind: Literal["receipt"]
    value: RunHandle



class ApplyReportPartialPlan(TypedDict):
    kind: Literal["partialPlan"]
    value: Plan



class ApplyReportFormerDataRemoved(TypedDict):
    kind: Literal["formerDataRemoved"]
    value: ApplyReportForgotten



class ApplyReportForgotten(TypedDict):
    environment: str
    id: str
    removed: list[FormerDatabase]



class ApplyReportArchiveRemoved(TypedDict):
    kind: Literal["archiveRemoved"]
    value: ApplyRemoved



class ApplyReportApplied(TypedDict):
    kind: Literal["applied"]
    value: ApplyApplied


type ApplyReport = ApplyReportReceipt | ApplyReportApplied | ApplyReportPartialPlan | ApplyReportRemoved | ApplyReportArchiveRemoved | ApplyReportRestored | ApplyReportFormerDataRemoved



class ApplyRemoved(TypedDict):
    source: ArchivedSource
    archive: str
    wasAbsent: bool
    forgotten: NotRequired[Store | None]



class ApplyInput(TypedDict, closed=True):
    apps: NotRequired[list[str]]
    """(default: [])"""
    detach: NotRequired[bool]
    """(default: false)"""
    environment: NotRequired[str | None]
    handoff: NotRequired[bool]
    """(default: false)"""
    parallel: NotRequired[int | None]
    plan: NotRequired[str | None]



class ApplyApplied(TypedDict):
    plan: Plan
    release: DeploymentIdentity | None
    released: list[str]
    removed: list[str]
    machines: dict[str, MachineApplied]
    notes: list[Note]
    unfinished: dict[str, Unfinished]
    failures: list[Failure[None]]



class Applied(TypedDict):
    outcomes: list[RetirementOutcome]
    failures: list[Failure[None]]



class ApplicationResourceUnresolved(TypedDict):
    address: str
    category: ServiceKind
    role: str | None
    variables: list[str]
    unresolved: Failure[None]



class ApplicationResourceService(TypedDict):
    address: str
    category: ServiceKind
    role: str | None
    variables: list[str]
    instance: str
    owner: str



class ApplicationResourceProcess(TypedDict):
    address: str
    category: ServiceKind
    role: str | None
    variables: list[str]
    process: str



class ApplicationResourceGranted(TypedDict):
    address: str
    category: ServiceKind
    role: str | None
    variables: list[str]
    contract: str



class ApplicationResourceEndpoint(TypedDict):
    address: str
    category: ServiceKind
    role: str | None
    variables: list[str]
    owner: str
    account: str | None
    schema: SchemaAuthority


type ApplicationResource = ApplicationResourceEndpoint | ApplicationResourceService | ApplicationResourceProcess | ApplicationResourceGranted | ApplicationResourceUnresolved



class ApplicationProcessRunSeed(TypedDict):
    seed: str



class ApplicationProcessRunSchedule(TypedDict):
    schedule: Schedule


type ApplicationProcessRunName = Literal["continuous", "release", "manual"] | str


type ApplicationProcessRun = ApplicationProcessRunSeed | ApplicationProcessRunSchedule | ApplicationProcessRunName



class ApplicationProcessLifecycle(TypedDict):
    """Readiness, liveness and shutdown settings for an application process or container."""

    stop: LifecycleStop
    """Shutdown signal and grace period. (default: {\"within\":\"10s\"})"""
    drain: NotRequired[str | None]
    """Time that open connections, such as WebSockets, may go on after a copy gets no new requests and before it is told to stop. It ends early once none is left. Defaults to the grace period of `stop`."""
    live: NotRequired[Live | None]
    """Liveness probe. Its machine restarts the program after failures in a row, once its start is over. A probe that never passed restarts nothing. Ask the program alone. A probe that asks a database restarts the copies when the database is down, and belongs in `ready`. Local runs do not probe."""
    ready: NotRequired[Ready | None]
    """Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs."""
    reload: NotRequired[Reload | None]
    """How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`."""



class ApplicationProcess(TypedDict):
    process: str
    entry: list[str] | None
    port: int | None
    published: int | None
    memory: str | None
    cpus: float | None
    gpus: int | None
    run: ApplicationProcessRun
    on: dict[str, int]
    keep: ApplicationProcessLifecycle
    unavailable: Failure[None] | None
    callers: NotRequired[list[str]]
    mounts: NotRequired[dict[str, str]]
    timeout: NotRequired[str | None]



class Application(TypedDict):
    source: str
    access: str | None
    resources: dict[str, ApplicationResource]
    processes: dict[str, ApplicationProcess]



class AppStatusRolloutReturning(TypedDict):
    returning: RolloutCause



class AppStatusRolloutAdvancingFields(TypedDict):
    weight: float
    rollback: Rollback
    analysis: NotRequired[Analysis | None]



class AppStatusRolloutAdvancing(TypedDict):
    advancing: AppStatusRolloutAdvancingFields


type AppStatusRollout = AppStatusRolloutAdvancing | AppStatusRolloutReturning
"""How far a new version has taken over from the former one."""



class AppStatus(TypedDict):
    release: NotRequired[str | None]
    returned: NotRequired[Returned | None]
    rollout: NotRequired[OpenRollout | None]
    unmet: NotRequired[dict[str, UnmetDemand]]
    verdict: NotRequired[Verdict | None]



class AppSourceImage(TypedDict):
    """Existing container image pinned by digest."""

    image: BackendImage



class AppSourceFiles(TypedDict):
    """Static files served directly or produced by an app build."""

    files: Files



class AppSourceDockerfile(TypedDict):
    """Build an existing Dockerfile. A process without an `entry` runs the image command."""

    dockerfile: Dockerfile


type AppSource = AppSourceFiles | AppSourceDockerfile | AppSourceImage | Base
"""Application source to build, static files to serve, or an existing container image."""



class AppRequestStream(TypedDict):
    """Append-only event stream that keeps its entries for a declared time."""

    stream: Stream



class AppRequestReceive(TypedDict):
    """Receive and process jobs from a named queue. Exactly one app can receive from each named queue."""

    receive: Receive



class AppRequestQueue(TypedDict):
    """Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs."""

    queue: Queue



class AppRequestProcess(TypedDict):
    """Another app's process, reached through its address."""

    process: str



class AppRequestPostgres(TypedDict):
    """A PostgreSQL database."""

    postgres: Postgres



class AppRequestKv(TypedDict):
    """Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired."""

    kv: Kv



class AppRequestIdentity(TypedDict):
    """Request sign-in for an app. Identity provider deployment is unavailable."""

    identity: AppIdentity



class AppRequestCache(TypedDict):
    """Cache with isolated keys and pub/sub channels. The server can evict cached keys."""

    cache: ResourceOptions



class AppRequestBucket(TypedDict):
    """Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app."""

    bucket: Bucket


type AppRequest = AppRequestPostgres | AppRequestBucket | AppRequestCache | AppRequestKv | AppRequestStream | AppRequestQueue | AppRequestReceive | AppRequestIdentity | AppRequestProcess
"""Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend."""



class AppProcessRunSeed(TypedDict):
    seed: str



class AppProcessRunSchedule(TypedDict):
    schedule: Schedule


type AppProcessRunName = Literal["continuous", "release", "manual"] | str


type AppProcessRun = AppProcessRunSeed | AppProcessRunSchedule | AppProcessRunName
"""Run continuously, once per release, as a seed for a new database, on a schedule, or on request. (default: \"continuous\")"""


type AppProcessFilesValue = ProgramFile | Expression



class AppProcess(TypedDict):
    """Application process or one-time task. Continuous processes restart after exit."""

    run: AppProcessRun
    """Run continuously, once per release, as a seed for a new database, on a schedule, or on request. (default: \"continuous\")"""
    keep: ProcessLifecycle
    """Readiness, liveness and shutdown behavior. (default: {\"stop\":{\"within\":\"10s\"}})"""
    after: NotRequired[list[str]]
    """Processes, containers and daemons that must be ready before this one starts. An app stands for its only process."""
    api: NotRequired[Api | None]
    """What the process answers on its port. Apps that name the process among their `resources` get a client with typed calls. By default they get its address alone."""
    cpus: NotRequired[float | None]
    """CPUs requested and limited per replica, such as `2` or `0.5`. Omit for no limit."""
    develop: NotRequired[list[str] | None]
    """Development server to run in place of `entry` under `up`, such as `[\"pnpm\", \"dev\"]`. It gets edited files in place and reloads by itself. By default an edited version starts beside the running one and takes over once it is ready."""
    entry: NotRequired[list[str] | None]
    """Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command."""
    env: NotRequired[dict[str, Expression]]
    """Environment values for this process. These replace app environment values under the same variable names."""
    files: NotRequired[dict[str, AppProcessFilesValue]]
    """Files for this process, by absolute path in its container. These replace app files at the same path."""
    gpus: NotRequired[int | None]
    """Number of GPUs required per replica. Omit to request none."""
    inputs: NotRequired[list[str]]
    """Files and folders whose changes run a release task again during development, relative to the repository root. By default every source file of the app counts."""
    memory: NotRequired[str | None]
    """Memory requested and limited per replica. Omit for no limit."""
    mounts: NotRequired[dict[str, str]]
    """Named volumes by absolute path in the container."""
    port: NotRequired[int | None]
    """Listening port used by routes and readiness. Static file servers default to 8787. Tasks cannot listen on a port."""
    timeout: NotRequired[str | None]
    """Time one run of a task may take before it is stopped and counts as failed. Omit for no limit. Continuous processes take none."""



class AppImageTransferFields(TypedDict):
    images: dict[str, AppImageMachineImage]



class AppImageTransfer(TypedDict):
    transfer: AppImageTransferFields



class AppImageOpenFields(TypedDict):
    reason: str



class AppImageOpen(TypedDict):
    open: AppImageOpenFields


_AppImageMachineImage = TypedDict("_AppImageMachineImage", {
    "from": NotRequired[str | None],
})


class AppImageMachineImage(_AppImageMachineImage):
    image: str



class AppImageImageFields(TypedDict):
    image: str



class AppImageImage(TypedDict):
    image: AppImageImageFields


AppImageCopyFields = TypedDict("AppImageCopyFields", {
    "from": str,
})



class AppImageCopy(TypedDict):
    copy: AppImageCopyFields



class AppImageBuildFields(TypedDict):
    capture: str
    sources: dict[str, BuildSource]
    builders: NotRequired[dict[str, str]]



class AppImageBuild(TypedDict):
    build: AppImageBuildFields


type AppImage = AppImageBuild | AppImageCopy | AppImageImage | AppImageOpen | AppImageTransfer



class AppIdentity(TypedDict):
    """Identity provider registration for an app."""

    callback: NotRequired[str | None]
    """Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE."""


type AppFilesValue = ProgramFile | Expression



class AppException(TypedDict):
    kind: str | None
    message: str | None
    place: str | None
    at: str
    trace: str | None



class App(TypedDict):
    """Deployable application with a source, processes, resource requests, and settings."""

    id: str
    source: AppSource
    """Application build input, static files, or prebuilt image."""
    resources: dict[str, AppRequest]
    """Resource and process requests keyed by the names the app uses to access them. (default: {})"""
    settings: dict[str, Expression]
    """Values the app reads by key, each with the type of its value. An environment can override them. (default: {})"""
    processes: dict[str, AppProcess]
    """Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process. (default: {})"""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    env: NotRequired[dict[str, Expression]]
    """Environment variables for every process of this app."""
    files: NotRequired[dict[str, AppFilesValue]]
    """Files for every process of this app, by absolute path in its container. State the contents alone, or beside an owner and a mode."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""



class ApiOpenapiFields(TypedDict):
    document: str
    """Document as JSON or YAML, relative to the app's folder. Files it refers to stand in that folder too."""
    print: NotRequired[list[str] | None]
    """Command that prints the document as JSON. It runs on your computer in the app's folder with the settings of the process, and `generate` writes what it prints into `document`. By default the file stays as you wrote it."""



class ApiOpenapi(TypedDict):
    """HTTP operations of an OpenAPI document, version 3.0 to 3.2."""

    openapi: ApiOpenapiFields



class ApiGrpcFields(TypedDict):
    protos: str
    """Folder of the `.proto` files, relative to the app's folder. Their imports start there."""



class ApiGrpc(TypedDict):
    """gRPC services of `.proto` files. The proxy and the readiness probe speak HTTP/2 without TLS to the process then."""

    grpc: ApiGrpcFields


type Api = ApiOpenapi | ApiGrpc
"""Description of what a process answers."""



class AnonymousVolume(TypedDict):
    volume: str
    created: NotRequired[str | None]



class AnalysisProgressPaused(TypedDict):
    paused: Pause


type AnalysisProgressName = Literal["comparing", "promoted"] | str


type AnalysisProgress = AnalysisProgressPaused | AnalysisProgressName



class Analysis(TypedDict):
    """Both versions serve at the weight of a step and are compared."""

    since: str
    progress: AnalysisProgress



class Allocation(TypedDict):
    power: PowerState
    lifecycle: MachineLifecycle
    disks: list[MachineDisk]



class Alias(TypedDict):
    name: str
    target: str



class AlertTransportAlertWebhookFields(TypedDict):
    endpoint: str
    headers: NotRequired[dict[str, str] | None]
    """Request headers and the variable names that supply their values."""



class AlertTransportAlertWebhook(TypedDict):
    """POST a JSON notification to an HTTP or HTTPS receiver."""

    alertWebhook: AlertTransportAlertWebhookFields



class AlertTransportAlertSlackFields(TypedDict):
    url: str
    """Variable holding the complete Slack incoming webhook URL."""



class AlertTransportAlertSlack(TypedDict):
    """Post firing and recovery messages through a Slack incoming webhook."""

    alertSlack: AlertTransportAlertSlackFields



class AlertTransportAlertPagerDutyFields(TypedDict):
    routingKey: str
    """Variable holding the Events API v2 integration key."""
    endpoint: NotRequired[str | None]
    """Override the PagerDuty Events API v2 enqueue URL."""



class AlertTransportAlertPagerDuty(TypedDict):
    """Trigger and resolve through the PagerDuty Events API v2 integration."""

    alertPagerDuty: AlertTransportAlertPagerDutyFields


_AlertTransportAlertMailFields = TypedDict("_AlertTransportAlertMailFields", {
    "from": str,
})


class AlertTransportAlertMailFields(_AlertTransportAlertMailFields):
    relay: str
    """Variable holding the SMTP relay URL, including credentials when required."""
    to: str



class AlertTransportAlertMail(TypedDict):
    """Send a message through an SMTP relay for each firing alert and its recovery."""

    alertMail: AlertTransportAlertMailFields


type AlertTransport = AlertTransportAlertWebhook | AlertTransportAlertSlack | AlertTransportAlertPagerDuty | AlertTransportAlertMail
"""Transport used to send alert notifications."""


type AlertState = Literal["clear", "undetermined", "firing"] | str



class AlertSilenceReport(TypedDict):
    machines: dict[str, Silence]



class AlertSilenceInput(TypedDict, closed=True):
    environment: str
    duration: str
    machine: NotRequired[str | None]
    reason: NotRequired[str | None]
    rule: NotRequired[str | None]
    scope: NotRequired[str | None]
    subject: NotRequired[list[str]]



class AlertReceiver(TypedDict):
    """Named destination for firing alerts and their recoveries."""

    name: str
    transport: AlertTransport
    minimum: Severity
    """Lowest severity to send to this receiver. Defaults to info. (default: \"info\")"""
    timeout: NotRequired[str | None]
    """Time allowed for one delivery attempt. Defaults to the monitoring timeout."""



class AlertListReportHistory(TypedDict):
    alerts: list[Occurrence]
    silences: list[Silence]



class AlertListReport(TypedDict):
    machines: dict[str, AlertListReportHistory]



class AlertListInput(TypedDict, closed=True):
    environment: str
    active: NotRequired[bool]
    """(default: false)"""
    limit: NotRequired[int | None]
    machine: NotRequired[str | None]
    since: NotRequired[str | None]



class AlertIdentity(TypedDict):
    definition: str
    rule: str
    subject: dict[str, str]



class AlertAcknowledgeReport(TypedDict):
    machine: str
    alert: Occurrence



class AlertAcknowledgeInput(TypedDict, closed=True):
    environment: str
    occurrence: str
    machine: NotRequired[str | None]



class Adoption(TypedDict):
    environment: str
    machine: str
    sshHostKey: str
    allocation: str | None
    changed: bool


type Admission = Literal["runner"] | str
"""An IPv4 range, or `runner` for the public address of the computer that applies."""


type AdministratorSource = Literal["caller", "secretStore", "supplier"] | str



class AdministratorLogin(TypedDict):
    user: str
    database: str
    password: AdministratorSource



class Addressed(TypedDict):
    hostname: str
    zone: EnvironmentZone
    route: EnvironmentRoute



class AddressSurvey(TypedDict):
    managed: list[str]
    resources: list[SurveyedAddress]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]


type AddressScope = Literal["global", "site", "link", "host", "other"] | str


type AddressFamily = Literal["ipv4", "ipv6"] | str



class ActivityTransfer(TypedDict):
    doneBytes: int
    totalBytes: int | None



class Activity(TypedDict):
    step: str
    transfer: ActivityTransfer | None
    since: str


type ActiveState = Literal["active", "activating", "reloading", "deactivating", "inactive", "failed", "other"] | str



class ActionInputPreviewFields(TypedDict, closed=True):
    number: int



class ActionInputPreview(TypedDict, closed=True):
    preview: ActionInputPreviewFields



class ActionInputPipelineFields(TypedDict, closed=True):
    engineRepository: NotRequired[str | None]
    engineRun: NotRequired[int | None]
    engineVersion: NotRequired[str | None]
    language: NotRequired[Language | None]
    noDefinition: NotRequired[bool]
    """(default: false)"""
    runner: NotRequired[str | None]
    schedule: NotRequired[str | None]



class ActionInputPipeline(TypedDict, closed=True):
    pipeline: ActionInputPipelineFields


type ActionInputName = Literal["plan", "promote", "drift", "report"]


type ActionInput = ActionInputPreview | ActionInputPipeline | ActionInputName


type Action = Literal["keep", "check", "create", "read", "adopt", "update", "replace", "remove", "run"] | str



class Acme(TypedDict):
    """Account at a certificate authority that orders TLS certificates."""

    email: str
    """Contact address for the ACME account."""
    authority: NotRequired[CertificateAuthority | None]
    """Certificate authority to order from. Defaults to Let's Encrypt."""
    challenge: NotRequired[Challenge | None]
    """How the authority sees that a hostname is yours. Defaults to `dns` for wildcards and beside a second entrance, and to `http` otherwise. Beside a wildcard, every hostname in a zone at its provider takes `dns` too."""
    profile: NotRequired[str | None]
    """Certificate profile that the authority offers. At Let's Encrypt, `shortlived` stands for certificates that last six days. Omit for the authority's default."""



class AccountInventoryInventoryObject(TypedDict):
    kind: str
    provider: str
    account: str | None
    region: str | None
    zone: str | None
    parent: InventoryObjectIdentity | None
    id: str
    immutable: str
    name: str | None
    address: str | None
    holder: str | None
    observed: JsonValue
    related: NotRequired[str | None]



class AccountInventory(TypedDict):
    backend: str
    environment: str
    observedAt: str
    objects: list[AccountInventoryInventoryObject]
    unread: list[ReportUnread]



class AccountBucket(TypedDict):
    """Existing bucket located by name in the provider account."""

    bucket: str
    """Provider-assigned bucket name."""
    credential: NotRequired[str | None]
    """Credential variable prefix for the bucket's account."""



class AcceleratorsHolderWorkload(TypedDict):
    workload: str



class AcceleratorsHolderProcess(TypedDict):
    process: int



class AcceleratorsHolderContainer(TypedDict):
    container: str


type AcceleratorsHolder = AcceleratorsHolderWorkload | AcceleratorsHolderContainer | AcceleratorsHolderProcess



class Accelerators(TypedDict):
    assignable: int
    devices: dict[str, list[AcceleratorsHolder]]



class AbsenceWithheldFields(TypedDict):
    fields: list[Property]



class AbsenceWithheld(TypedDict):
    withheld: AbsenceWithheldFields



class AbsenceUnreadFields(TypedDict):
    reason: str



class AbsenceUnread(TypedDict):
    unread: AbsenceUnreadFields



class AbsenceUnpinnedFields(TypedDict):
    pin: str



class AbsenceUnpinned(TypedDict):
    unpinned: AbsenceUnpinnedFields



class AbsenceUnlocatedFields(TypedDict):
    target: str



class AbsenceUnlocated(TypedDict):
    unlocated: AbsenceUnlocatedFields



class AbsenceUnadmittedFields(TypedDict):
    target: str



class AbsenceUnadmitted(TypedDict):
    unadmitted: AbsenceUnadmittedFields


type AbsenceName = Literal["ungranted", "withdrawn", "revoked", "unissued", "unsealed"] | str



class AbsenceApartFields(TypedDict):
    target: str
    networks: str
    server: str



class AbsenceApart(TypedDict):
    apart: AbsenceApartFields


type Absence = AbsenceUnpinned | AbsenceWithheld | AbsenceUnlocated | AbsenceApart | AbsenceUnadmitted | AbsenceUnread | AbsenceName


_PROGRESS_PREFIX = "\x1e"
ALERT_ACKNOWLEDGE: Final[Operation[AlertAcknowledgeInput, AlertAcknowledgeReport]] = Operation("alert-acknowledge")
ALERT_LIST: Final[Operation[AlertListInput, AlertListReport]] = Operation("alert-list")
ALERT_SILENCE: Final[Operation[AlertSilenceInput, AlertSilenceReport]] = Operation("alert-silence")
APPLY: Final[Operation[ApplyInput, ApplyReport]] = Operation("apply")
BACKUP_CREATE: Final[Operation[BackupCreateInput, CreatedArchives]] = Operation("backup-create")
BACKUP_FORGET: Final[Operation[BackupForgetInput, FormerContents]] = Operation("backup-forget")
BACKUP_LIST: Final[Operation[BackupListInput, BackupListBackups]] = Operation("backup-list")
BACKUP_PRUNE: Final[Operation[BackupPruneInput, Pruned]] = Operation("backup-prune")
BACKUP_REMOVE: Final[Operation[BackupRemoveInput, Removal]] = Operation("backup-remove")
BACKUP_RESTORE: Final[Operation[BackupRestoreInput, RestoreReport]] = Operation("backup-restore")
BACKUP_TEST: Final[Operation[BackupTestInput, Rehearsal]] = Operation("backup-test")
CLUSTER_RECOVER: Final[Operation[ClusterRecoverInput, ClusterRecoverRecovery]] = Operation("cluster-recover")
CLUSTER_ROTATE: Final[Operation[ClusterRotateInput, Rotation]] = Operation("cluster-rotate")
CLUSTER_SNAPSHOT: Final[Operation[ClusterSnapshotInput, TakenSnapshot]] = Operation("cluster-snapshot")
CLUSTER_STATUS: Final[Operation[ClusterStatusInput, ClusterReport]] = Operation("cluster-status")
CONFIG: Final[Operation[ConfigInput, Backend]] = Operation("config")
CONNECT: Final[Operation[ConnectInput, Execution]] = Operation("connect")
CONTROLLER_INSTALL: Final[Operation[ControllerInstallInput, ControllerInstallStatus]] = Operation("controller-install")
CONTROLLER_REMOVE: Final[Operation[ControllerRemoveInput, ControllerInstallStatus]] = Operation("controller-remove")
CONTROLLER_STATUS: Final[Operation[ControllerStatusInput, ControllerInstallStatus]] = Operation("controller-status")
CONTROLLER_UPDATE: Final[Operation[ControllerUpdateInput, ControllerInstallStatus]] = Operation("controller-update")
COPY: Final[Operation[CopyInput, Copied]] = Operation("copy")
COST: Final[Operation[CostInput, CostReport]] = Operation("cost")
DAEMON_RESTART: Final[Operation[DaemonRestartInput, DaemonReport]] = Operation("daemon-restart")
DAEMON_STATUS: Final[Operation[DaemonStatusInput, DaemonReport]] = Operation("daemon-status")
DATABASE_PROMOTE: Final[Operation[DatabasePromoteInput, DatabaseSwitchover]] = Operation("database-promote")
DATABASE_STATUS: Final[Operation[DatabaseStatusInput, DatabaseServers]] = Operation("database-status")
DELIVERY: Final[Operation[DeliveryInput, list[DeliveryReport]]] = Operation("delivery")
DESTROY: Final[Operation[DestroyInput, Retirement]] = Operation("destroy")
DRIFT: Final[Operation[DriftInput, DriftReport]] = Operation("drift")
EXEC: Final[Operation[ExecInput, Execution]] = Operation("exec")
GENERATE: Final[Operation[GenerateInput, Written]] = Operation("generate")
GRANT_LIST: Final[Operation[GrantListInput, GrantList]] = Operation("grant-list")
GRANT_REVOKE: Final[Operation[GrantRevokeInput, RevocationReport]] = Operation("grant-revoke")
IMAGES: Final[Operation[ImagesInput, ImageReport]] = Operation("images")
INIT: Final[Operation[InitInput, InitInstallation]] = Operation("init")
INVENTORY: Final[Operation[InventoryInput, AccountInventory]] = Operation("inventory")
LOGS: Final[Operation[LogsInput, Execution]] = Operation("logs")
MACHINE_DRAIN: Final[Operation[MachineDrainInput, MachineReport]] = Operation("machine-drain")
MACHINE_FENCE: Final[Operation[MachineFenceInput, MachineReport]] = Operation("machine-fence")
MACHINE_REPLACE: Final[Operation[MachineReplaceInput, MachineReplaceReplacement]] = Operation("machine-replace")
MACHINE_RETURN: Final[Operation[MachineReturnInput, MachineReport]] = Operation("machine-return")
MACHINE_STATUS: Final[Operation[MachineStatusInput, MachineReport]] = Operation("machine-status")
MAINTAIN: Final[Operation[MaintainInput, MaintenanceReport]] = Operation("maintain")
METRICS: Final[Operation[MetricsInput, MetricsCollection]] = Operation("metrics")
PLAN: Final[Operation[PlanInput, Plan]] = Operation("plan")
PREVIEW_LIST: Final[Operation[PreviewListInput, Listed]] = Operation("preview-list")
PREVIEW_REMOVE: Final[Operation[PreviewRemoveInput, PreviewRemoveRemoved]] = Operation("preview-remove")
PROMOTE: Final[Operation[PromoteInput, VersionPlan]] = Operation("promote")
PRUNE: Final[Operation[PruneInput, PruneRemoved]] = Operation("prune")
QUEUE_CANCEL: Final[Operation[QueueCancelInput, QueueReport[bool]]] = Operation("queue-cancel")
QUEUE_CONFLICTS: Final[Operation[QueueConflictsInput, QueueReport[dict[str, ConflictingMessage]]]] = Operation("queue-conflicts")
QUEUE_DEAD: Final[Operation[QueueDeadInput, QueueReport[dict[str, DeadLetter]]]] = Operation("queue-dead")
QUEUE_DISCARD: Final[Operation[QueueDiscardInput, QueueReport[bool]]] = Operation("queue-discard")
QUEUE_FORGET: Final[Operation[QueueForgetInput, QueueReport[bool]]] = Operation("queue-forget")
QUEUE_JOB: Final[Operation[QueueJobInput, QueueReport[JobStatus | None]]] = Operation("queue-job")
QUEUE_PAUSE: Final[Operation[QueuePauseInput, QueueReport[bool]]] = Operation("queue-pause")
QUEUE_RELEASE: Final[Operation[QueueReleaseInput, QueueReport[bool]]] = Operation("queue-release")
QUEUE_REPLAY: Final[Operation[QueueReplayInput, QueueReport[Replay]]] = Operation("queue-replay")
QUEUE_RESOLVE: Final[Operation[QueueResolveInput, QueueReport[bool]]] = Operation("queue-resolve")
QUEUE_SEEK: Final[Operation[QueueSeekInput, QueueReport[GroupChange]]] = Operation("queue-seek")
QUEUE_STATUS: Final[Operation[QueueStatusInput, QueueReport[QueueActivity]]] = Operation("queue-status")
QUEUE_VERSION: Final[Operation[QueueVersionInput, QueueReport[int]]] = Operation("queue-version")
REBIND: Final[Operation[RebindInput, Rebound]] = Operation("rebind")
REINDEX: Final[Operation[ReindexInput, Rebuilt]] = Operation("reindex")
RELEASE_ABORT: Final[Operation[ReleaseAbortInput, ReleaseAbortStatus]] = Operation("release-abort")
RELEASE_CONTINUE: Final[Operation[ReleaseContinueInput, ReleaseAbortStatus]] = Operation("release-continue")
RELEASE_RESUME: Final[Operation[ReleaseResumeInput, Resumed]] = Operation("release-resume")
RELEASE_STATUS: Final[Operation[ReleaseStatusInput, ReleaseAbortStatus]] = Operation("release-status")
REPEAT: Final[Operation[RepeatInput, Repetition]] = Operation("repeat")
ROLLBACK: Final[Operation[RollbackInput, VersionPlan]] = Operation("rollback")
ROTATE: Final[Operation[RotateInput, RotateReport]] = Operation("rotate")
RUN_CANCEL: Final[Operation[RunCancelInput, RunReport]] = Operation("run-cancel")
RUN_FOLLOW: Final[Operation[RunFollowInput, RunReport]] = Operation("run-follow")
RUN_RESUME: Final[Operation[RunResumeInput, RunReport]] = Operation("run-resume")
STATE_ADOPT: Final[Operation[StateAdoptInput, Adoption]] = Operation("state-adopt")
STATE_AUTHORITY: Final[Operation[StateAuthorityInput, AuthorityReport]] = Operation("state-authority")
STATE_HISTORY: Final[Operation[StateHistoryInput, StateHistory]] = Operation("state-history")
STATE_INSPECT: Final[Operation[StateInspectInput, Inspection]] = Operation("state-inspect")
STATE_MOVE: Final[Operation[StateMoveInput, Rewritten]] = Operation("state-move")
STATE_REPAIR: Final[Operation[StateRepairInput, StateRepairRecovery]] = Operation("state-repair")
STATE_SETTLE: Final[Operation[StateSettleInput, StateRepairRecovery]] = Operation("state-settle")
STATE_SHARE: Final[Operation[StateShareInput, Rewritten]] = Operation("state-share")
STATE_UNLOCK: Final[Operation[StateUnlockInput, ClaimRemoval]] = Operation("state-unlock")
TELEMETRY_ALERT: Final[Operation[TelemetryAlertInput, list[TelemetryAlert]]] = Operation("telemetry-alert")
TELEMETRY_PROBE: Final[Operation[TelemetryProbeInput, Check]] = Operation("telemetry-probe")
TELEMETRY_QUERY: Final[Operation[TelemetryQueryInput, QueryReport]] = Operation("telemetry-query")
TELEMETRY_RELEASES: Final[Operation[TelemetryReleasesInput, Import]] = Operation("telemetry-releases")
TELEMETRY_RETENTION: Final[Operation[TelemetryRetentionInput, dict[str, TelemetryRetentionDuration]]] = Operation("telemetry-retention")
TELEMETRY_SERVE: Final[Operation[TelemetryServeInput, Dashboard]] = Operation("telemetry-serve")
TELEMETRY_SLO: Final[Operation[TelemetrySloInput, ObjectiveReport]] = Operation("telemetry-slo")
UP: Final[Operation[UpInput, UpSession]] = Operation("up")
VOLUME_MOVE: Final[Operation[VolumeMoveInput, VolumeMoveTransfer]] = Operation("volume-move")
VOLUME_PUBLISH: Final[Operation[VolumePublishInput, Publication]] = Operation("volume-publish")
VOLUME_SELECT: Final[Operation[VolumeSelectInput, Publication]] = Operation("volume-select")
VOLUME_VERSIONS: Final[Operation[VolumeVersionsInput, VolumeVersionsListing]] = Operation("volume-versions")
WORKLOAD_RUN: Final[Operation[WorkloadRunInput, WorkloadRun]] = Operation("workload-run")
WORKLOAD_RUNS: Final[Operation[WorkloadRunsInput, WorkloadHistory]] = Operation("workload-runs")


__all__ = [
    "ALERT_ACKNOWLEDGE",
    "ALERT_LIST",
    "ALERT_SILENCE",
    "APPLY",
    "Absence",
    "AbsenceApart",
    "AbsenceApartFields",
    "AbsenceName",
    "AbsenceUnadmitted",
    "AbsenceUnadmittedFields",
    "AbsenceUnlocated",
    "AbsenceUnlocatedFields",
    "AbsenceUnpinned",
    "AbsenceUnpinnedFields",
    "AbsenceUnread",
    "AbsenceUnreadFields",
    "AbsenceWithheld",
    "AbsenceWithheldFields",
    "Accelerators",
    "AcceleratorsHolder",
    "AcceleratorsHolderContainer",
    "AcceleratorsHolderProcess",
    "AcceleratorsHolderWorkload",
    "AccountBucket",
    "AccountInventory",
    "AccountInventoryInventoryObject",
    "Acme",
    "Action",
    "ActionInput",
    "ActionInputName",
    "ActionInputPipeline",
    "ActionInputPipelineFields",
    "ActionInputPreview",
    "ActionInputPreviewFields",
    "ActiveState",
    "Activity",
    "ActivityTransfer",
    "AddressFamily",
    "AddressScope",
    "AddressSurvey",
    "Addressed",
    "AdministratorLogin",
    "AdministratorSource",
    "Admission",
    "Adoption",
    "AlertAcknowledgeInput",
    "AlertAcknowledgeReport",
    "AlertIdentity",
    "AlertListInput",
    "AlertListReport",
    "AlertListReportHistory",
    "AlertReceiver",
    "AlertSilenceInput",
    "AlertSilenceReport",
    "AlertState",
    "AlertTransport",
    "AlertTransportAlertMail",
    "AlertTransportAlertMailFields",
    "AlertTransportAlertPagerDuty",
    "AlertTransportAlertPagerDutyFields",
    "AlertTransportAlertSlack",
    "AlertTransportAlertSlackFields",
    "AlertTransportAlertWebhook",
    "AlertTransportAlertWebhookFields",
    "Alias",
    "Allocation",
    "Analysis",
    "AnalysisProgress",
    "AnalysisProgressName",
    "AnalysisProgressPaused",
    "AnonymousVolume",
    "Api",
    "ApiGrpc",
    "ApiGrpcFields",
    "ApiOpenapi",
    "ApiOpenapiFields",
    "App",
    "AppException",
    "AppFilesValue",
    "AppIdentity",
    "AppImage",
    "AppImageBuild",
    "AppImageBuildFields",
    "AppImageCopy",
    "AppImageCopyFields",
    "AppImageImage",
    "AppImageImageFields",
    "AppImageMachineImage",
    "AppImageOpen",
    "AppImageOpenFields",
    "AppImageTransfer",
    "AppImageTransferFields",
    "AppProcess",
    "AppProcessFilesValue",
    "AppProcessRun",
    "AppProcessRunName",
    "AppProcessRunSchedule",
    "AppProcessRunSeed",
    "AppRequest",
    "AppRequestBucket",
    "AppRequestCache",
    "AppRequestIdentity",
    "AppRequestKv",
    "AppRequestPostgres",
    "AppRequestProcess",
    "AppRequestQueue",
    "AppRequestReceive",
    "AppRequestStream",
    "AppSource",
    "AppSourceDockerfile",
    "AppSourceFiles",
    "AppSourceImage",
    "AppStatus",
    "AppStatusRollout",
    "AppStatusRolloutAdvancing",
    "AppStatusRolloutAdvancingFields",
    "AppStatusRolloutReturning",
    "Application",
    "ApplicationProcess",
    "ApplicationProcessLifecycle",
    "ApplicationProcessRun",
    "ApplicationProcessRunName",
    "ApplicationProcessRunSchedule",
    "ApplicationProcessRunSeed",
    "ApplicationResource",
    "ApplicationResourceEndpoint",
    "ApplicationResourceGranted",
    "ApplicationResourceProcess",
    "ApplicationResourceService",
    "ApplicationResourceUnresolved",
    "Applied",
    "ApplyApplied",
    "ApplyInput",
    "ApplyRemoved",
    "ApplyReport",
    "ApplyReportApplied",
    "ApplyReportArchiveRemoved",
    "ApplyReportForgotten",
    "ApplyReportFormerDataRemoved",
    "ApplyReportPartialPlan",
    "ApplyReportReceipt",
    "ApplyReportRemoved",
    "ApplyReportRestored",
    "Archive",
    "ArchiveDeletion",
    "ArchiveReader",
    "ArchiveReaderPgRestoreDirectoryZstdStatistics",
    "ArchivedSource",
    "ArchivedSourceSanitized",
    "ArchiverActivity",
    "AssetDetails",
    "AssetDetailsAddress",
    "AssetDetailsDisk",
    "AssetDetailsImage",
    "AssetDetailsSnapshot",
    "Attempts",
    "AuthorityReport",
    "AutomaticRecovery",
    "Autoscale",
    "AutoscaleScalingTarget",
    "AutoscaleScalingTargetCpu",
    "AutoscaleScalingTargetMemory",
    "AutoscaleScalingTargetQueueAge",
    "AutoscaleScalingTargetRequests",
    "Awaited",
    "AwaitedArchive",
    "AwaitedSource",
    "AwaitedSourceArchive",
    "AwaitedSourceContinuous",
    "AwaitedSourceContinuousFields",
    "AwsEc2",
    "AwsEfs",
    "AwsLaunch",
    "AwsRds",
    "AwsS3",
    "AwsThroughput",
    "AwsThroughputName",
    "AwsThroughputProvisioned",
    "AwsZone",
    "AzureBlob",
    "AzureFiles",
    "AzureFlexibleServer",
    "AzureImage",
    "AzureImageId",
    "AzureImageMarketplace",
    "AzureImageMarketplaceFields",
    "AzureLaunch",
    "AzureRedundancy",
    "AzureSecurity",
    "AzureVirtualMachine",
    "AzureZone",
    "BACKUP_CREATE",
    "BACKUP_FORGET",
    "BACKUP_LIST",
    "BACKUP_PRUNE",
    "BACKUP_REMOVE",
    "BACKUP_RESTORE",
    "BACKUP_TEST",
    "Backend",
    "BackendCount",
    "BackendDelivery",
    "BackendImage",
    "BackendStatus",
    "BackendType",
    "Backup",
    "BackupCreateInput",
    "BackupForgetInput",
    "BackupKind",
    "BackupListBackups",
    "BackupListInput",
    "BackupPruneInput",
    "BackupRemoveInput",
    "BackupRestoreInput",
    "BackupSchedule",
    "BackupTestInput",
    "BackupsUnread",
    "BackupsUnreadMalformed",
    "BackupsUnreadUndescribed",
    "Bake",
    "Balance",
    "Base",
    "BaseBackup",
    "BaseBackups",
    "BaseDotnet",
    "BaseNode",
    "BasePython",
    "BaseRust",
    "Basis",
    "BasisScope",
    "Batch",
    "BatchLogs",
    "BatchMetrics",
    "BatchTraces",
    "Begun",
    "BillingAccount",
    "BillingPeriod",
    "BillingScope",
    "BillingScopeAws",
    "BillingScopeAzure",
    "BillingScopeDigitalocean",
    "BillingScopeGoogle",
    "BillingScopeHostinger",
    "Binary",
    "BinaryFile",
    "Binding",
    "BindingAdopt",
    "BindingEndpoint",
    "BindingExisting",
    "BindingGranted",
    "BootDisk",
    "BorrowedObject",
    "Branch",
    "BranchedArchive",
    "BranchedDatabase",
    "Bucket",
    "BucketCopies",
    "BucketEvidence",
    "BucketRestore",
    "BucketRestoreOperation",
    "BucketRestoreOperationAdd",
    "BucketRestoreOperationAddFields",
    "BucketRestoreOperationRemove",
    "BucketRestoreOperationReplace",
    "BucketRestoreOperationReplaceFields",
    "BuildContext",
    "BuildContextApp",
    "BuildContextFolder",
    "BuildContextImage",
    "BuildImages",
    "BuildSource",
    "Builder",
    "BuilderBuildkit",
    "BuilderMachine",
    "Buildkit",
    "BuildkitTls",
    "Builds",
    "BurnRateRule",
    "BurnRateRuleBurnRate",
    "BurnRateState",
    "CLUSTER_RECOVER",
    "CLUSTER_ROTATE",
    "CLUSTER_SNAPSHOT",
    "CLUSTER_STATUS",
    "CONFIG",
    "CONNECT",
    "CONTROLLER_INSTALL",
    "CONTROLLER_REMOVE",
    "CONTROLLER_STATUS",
    "CONTROLLER_UPDATE",
    "COPY",
    "COST",
    "CallerPathRoute",
    "CapturedStream",
    "CapturedText",
    "CapturedTextEnds",
    "Carrier",
    "CarrierBridge",
    "CarrierInternet",
    "CarrierLoopback",
    "CarrierMesh",
    "CarrierNetwork",
    "CarrierOwn",
    "CarrierPeering",
    "CertificateAuthority",
    "Challenge",
    "ChallengeName",
    "ChangeCapacity",
    "ChangeCapacityEvicting",
    "ChangeCapacityExhausted",
    "ChangeCapacitySufficient",
    "ChangeCharge",
    "ChangeFirewall",
    "ChangePart",
    "ChangeReason",
    "ChangeReasonAdopted",
    "ChangeReasonDeclared",
    "ChangeReasonDrifted",
    "ChangeReasonName",
    "ChangeReasonRequired",
    "ChangedTable",
    "ChargeCategory",
    "Check",
    "CheckFailure",
    "Checkout",
    "CheckoutDocker",
    "Checkpoints",
    "Checksums",
    "Choice",
    "ClaimRemoval",
    "Cleared",
    "ClearedCopy",
    "ClearedCronJob",
    "ClearedForeignServer",
    "ClearedLargeObjects",
    "ClearedQueue",
    "ClearedRows",
    "ClearedSubscription",
    "ClearedUnmatched",
    "ClosedEntrance",
    "CloudflareTunnel",
    "CloudflareZone",
    "ClusterDistribution",
    "ClusterDistributionK3s",
    "ClusterDistributionKubernetes",
    "ClusterInstallation",
    "ClusterProgram",
    "ClusterProgramTask",
    "ClusterProgramTaskFields",
    "ClusterProgramVersion",
    "ClusterProgramVersionFields",
    "ClusterRecoverInput",
    "ClusterRecoverRecovery",
    "ClusterReport",
    "ClusterRotateInput",
    "ClusterSnapshotInput",
    "ClusterStatus",
    "ClusterStatusInput",
    "CollectionReading",
    "Committed",
    "Completion",
    "Component",
    "ComputeResource",
    "ConfigInput",
    "Confirmation",
    "ConfirmationObservers",
    "ConfirmationOperator",
    "ConfirmationSupplier",
    "ConflictResolution",
    "ConflictingMessage",
    "ConnectInput",
    "Connection",
    "ConnectorStage",
    "Consumer",
    "ConsumerCurrent",
    "ConsumerDraining",
    "ConsumerImport",
    "ConsumerJobs",
    "ConsumerPlan",
    "ConsumerRecovery",
    "ConsumerRollback",
    "ConsumerRollout",
    "ConsumerServing",
    "ConsumerUnreadJobs",
    "Contact",
    "ContactReachable",
    "ContactSilent",
    "ContactUnknown",
    "ContainerState",
    "ContainerUsage",
    "ContainerUsageContainer",
    "ContainerUsageSample",
    "Contention",
    "ContentionName",
    "ContinuousArchiving",
    "ControllerInstallInput",
    "ControllerInstallStatus",
    "ControllerRemoveInput",
    "ControllerStatus",
    "ControllerStatusEnrolled",
    "ControllerStatusFailure",
    "ControllerStatusInput",
    "ControllerStatusMoved",
    "ControllerStatusReported",
    "ControllerStatusRequest",
    "ControllerStatusRequestFulfilled",
    "ControllerStatusRequestOpen",
    "ControllerStatusRequestWithheld",
    "ControllerStatusUnread",
    "ControllerUpdateInput",
    "Copied",
    "CopiedResource",
    "CopyInput",
    "CopyMethod",
    "CopyOrder",
    "CopyOrderCapacity",
    "CopyOrderNetwork",
    "CopySource",
    "CopySourceBranch",
    "CopySourceBranchFields",
    "CopySourceCheckout",
    "CopySourceEnvironment",
    "CopySourceEnvironmentFields",
    "CopyStatus",
    "CopyStatusLeaving",
    "CopyStatusServing",
    "CopyStatusStarting",
    "CopyStatusStopped",
    "CopyUsage",
    "CopyUsageSample",
    "Copying",
    "CopyingBilling",
    "Cores",
    "CostInput",
    "CostReport",
    "Course",
    "Coverage",
    "Crate",
    "CreatedArchives",
    "Current",
    "CurrentAbsent",
    "CurrentAccount",
    "CurrentCompleted",
    "CurrentExited",
    "CurrentExternal",
    "CurrentServing",
    "Cutoff",
    "DAEMON_RESTART",
    "DAEMON_STATUS",
    "DATABASE_PROMOTE",
    "DATABASE_STATUS",
    "DELIVERY",
    "DESTROY",
    "DRIFT",
    "DaemonInstance",
    "DaemonInstanceScope",
    "DaemonReport",
    "DaemonRestartInput",
    "DaemonStatusInput",
    "DaemonSupervision",
    "Dashboard",
    "Data",
    "DataBucket",
    "DataBucketFields",
    "DataCopy",
    "DataCopyAwaited",
    "DataCopyAwaitedFields",
    "DataCopyPublished",
    "DataDatabase",
    "DataEffect",
    "DataKeyValue",
    "DataKeys",
    "DataKeysFields",
    "DataVolume",
    "Database",
    "DatabaseActivity",
    "DatabaseMember",
    "DatabasePromoteInput",
    "DatabaseReport",
    "DatabaseRole",
    "DatabaseServer",
    "DatabaseServers",
    "DatabaseSizes",
    "DatabaseStatusInput",
    "DatabaseSwitchover",
    "Dataset",
    "DatasetEngine",
    "DeadLetter",
    "DeadLetterCause",
    "DefaultAlert",
    "DefinitionRefusal",
    "DefinitionSite",
    "DefinitionSiteFieldItem",
    "DefinitionSubject",
    "DefinitionSubjectDeclared",
    "DefinitionSubjectName",
    "DeliveryInput",
    "DeliveryReport",
    "DeliveryReportApplied",
    "DeliveryReportDrift",
    "DeliveryReportPartialPlan",
    "DeliveryReportPlan",
    "DeliveryReportPreview",
    "DeliveryReportRemoved",
    "DeliveryReportWorkflow",
    "DeliveryState",
    "Demand",
    "Deployment",
    "DeploymentIdentity",
    "DeploymentServer",
    "Deployments",
    "DesiredCopies",
    "DestroyInput",
    "Diagnostic",
    "Difference",
    "DigitaloceanDroplet",
    "DigitaloceanLaunch",
    "DigitaloceanPostgres",
    "DigitaloceanZone",
    "DirectSender",
    "DiskActivity",
    "DiskAttachment",
    "DiskDiskKind",
    "DiskFilesystem",
    "DiskPlacement",
    "DiskPlacementResourceGroup",
    "DiskPlacementStoragePool",
    "DiskRetention",
    "DiskSlot",
    "DiskSlotDevice",
    "DiskSlotLun",
    "DiskSnapshot",
    "DiskSpace",
    "DiskSurvey",
    "Distribution",
    "DivergedCommit",
    "DivergedMember",
    "DivergedMessages",
    "DivergedMessagesAccepted",
    "DivergedMessagesLost",
    "DivergedMessagesUnread",
    "DivergedMessagesUnsent",
    "DockerCleanup",
    "DockerCleanupName",
    "DockerCleanupNeeded",
    "DockerContainer",
    "DockerRemoval",
    "DockerStart",
    "Dockerfile",
    "DockerfileDevelopment",
    "DriftInput",
    "DriftReport",
    "EXEC",
    "Edge",
    "Effect",
    "EffectClaim",
    "EffectClaimFields",
    "EffectForgotten",
    "EffectHost",
    "EffectHostFields",
    "EffectObject",
    "EffectRecords",
    "EffectRelease",
    "EffectServer",
    "EffectStorage",
    "EffectStorageFields",
    "Encoding",
    "Encryption",
    "Endpoint",
    "Enforcement",
    "EngineCluster",
    "EntranceWithdrawal",
    "Entry",
    "EntryChange",
    "EntryChangeBucket",
    "EntryChangeClaim",
    "EntryChangeKeyValue",
    "EntryChangePostgres",
    "EntryChangeRecovery",
    "EntryChangeVolume",
    "Environment",
    "EnvironmentAlert",
    "EnvironmentBackups",
    "EnvironmentCluster",
    "EnvironmentCollection",
    "EnvironmentContainer",
    "EnvironmentContainerFilesValue",
    "EnvironmentDaemon",
    "EnvironmentDaemonFilesValue",
    "EnvironmentDisk",
    "EnvironmentInstance",
    "EnvironmentInstanceSettingsValue",
    "EnvironmentMachine",
    "EnvironmentMachineImage",
    "EnvironmentMaintenance",
    "EnvironmentPlace",
    "EnvironmentPlaceOn",
    "EnvironmentPlaceWorkload",
    "EnvironmentPostgresValue",
    "EnvironmentRecovery",
    "EnvironmentRoute",
    "EnvironmentRouteTarget",
    "EnvironmentVolume",
    "EnvironmentZone",
    "EnvironmentZoneAwsRoute53",
    "EnvironmentZoneAzureDns",
    "EnvironmentZoneCloudflareZone",
    "EnvironmentZoneDigitaloceanZone",
    "EnvironmentZoneExternalZone",
    "EnvironmentZoneExternalZoneFields",
    "EnvironmentZoneGoogleDns",
    "ErrorGroup",
    "Evidence",
    "EvidenceAttested",
    "EvidenceExcluded",
    "EvidenceGone",
    "EvidenceHalted",
    "EvidenceOfListing",
    "EvidenceOfListingFailed",
    "EvidenceOfStatement",
    "EvidenceOfStatementFailed",
    "EvidenceOff",
    "EvidenceSuspended",
    "ExcludedExtension",
    "Exclusion",
    "ExclusionReason",
    "ExclusiveUse",
    "ExclusiveUseImageVolume",
    "ExclusiveUsePort",
    "ExclusiveUseVolume",
    "ExecInput",
    "Execution",
    "ExecutionInterruption",
    "Exit",
    "ExitStatus",
    "ExitStatusExited",
    "ExitStatusSignalled",
    "Expiry",
    "ExpiryAt",
    "ExpiryName",
    "Export",
    "Exposure",
    "Expression",
    "ExpressionBase64",
    "ExpressionBase64Fields",
    "ExpressionJoin",
    "ExpressionJson",
    "ExpressionJsonFields",
    "ExpressionLocalValue",
    "ExpressionOutput",
    "ExpressionSecret",
    "ExpressionToml",
    "ExpressionTomlFields",
    "Extension",
    "ExtensionChange",
    "ExtensionVersion",
    "ExternalAccount",
    "ExternalEndpoint",
    "ExternalEndpointFields",
    "Failure",
    "FailureClass",
    "Fenced",
    "Field",
    "FieldReading",
    "FieldReadingAbsent",
    "FieldReadingUnknown",
    "FieldReadingValue",
    "Files",
    "Filesystem",
    "FilesystemSource",
    "FilesystemSourceAwsEfs",
    "FilesystemSourceAzureFiles",
    "FilesystemSourceGoogleFilestore",
    "FilesystemSourceNfs",
    "FilesystemSourceNfsExport",
    "FilesystemSourceNfsExportFields",
    "FilesystemSourceNfsFields",
    "FirewallSource",
    "FirewallSourceMachine",
    "FirewallSourceNetwork",
    "FirewallSourceOther",
    "FirewallSourceSecurityGroup",
    "FirewallSourceTag",
    "FormerArchive",
    "FormerArchives",
    "FormerContents",
    "FormerDatabase",
    "FormerStore",
    "GENERATE",
    "GRANT_LIST",
    "GRANT_REVOKE",
    "GapSignal",
    "Gateway",
    "GenerateInput",
    "GithubDelivery",
    "GithubEngineRelease",
    "GithubPreviewPolicy",
    "Goal",
    "GoogleCloudSql",
    "GoogleCompute",
    "GoogleFilestore",
    "GoogleLaunch",
    "GoogleLocation",
    "GoogleLocationRegion",
    "GoogleLocationZone",
    "GoogleZone",
    "Grant",
    "GrantAccess",
    "GrantList",
    "GrantListInput",
    "GrantRevokeInput",
    "Graph",
    "GraphChange",
    "GroupChange",
    "GroupStatistics",
    "Guarantee",
    "GuestDevice",
    "Heartbeat",
    "Histogram",
    "Hold",
    "HoldUntil",
    "Holdings",
    "HoldingsCompute",
    "HoldingsDatabases",
    "HoldingsNetworks",
    "HoldingsNetworksFields",
    "HoldingsZones",
    "HostFacts",
    "HostFactsBootId",
    "HostFactsConnectivity",
    "HostFactsCpuSeconds",
    "HostFactsCpus",
    "HostFactsDisks",
    "HostFactsDistribution",
    "HostFactsFilesystems",
    "HostFactsInterfaces",
    "HostFactsLoad",
    "HostFactsMemory",
    "HostFactsPressure",
    "HostFactsPressureCpu",
    "HostFactsPressureIo",
    "HostFactsPressureMemory",
    "HostFactsUptimeSeconds",
    "HostFile",
    "HostIdentity",
    "HostIdentityHostAuthority",
    "HostIdentityHostKey",
    "HostResources",
    "HostRuntime",
    "HostRuntimeAbsent",
    "HostRuntimeAnswering",
    "HostRuntimeAnsweringAccelerators",
    "HostRuntimeAnsweringContainers",
    "HostRuntimeAnsweringFilesystem",
    "HostRuntimeAnsweringMissingRegistries",
    "HostRuntimeAnsweringUsage",
    "HostRuntimeUnread",
    "HostRuntimeUnused",
    "HostSample",
    "HostSampleBootId",
    "HostSampleCpuSeconds",
    "HostSampleCpus",
    "HostSampleDisks",
    "HostSampleDistribution",
    "HostSampleFilesystems",
    "HostSampleInterfaces",
    "HostSampleLoad",
    "HostSampleMemory",
    "HostSamplePressure",
    "HostSamplePressureCpu",
    "HostSamplePressureIo",
    "HostSamplePressureMemory",
    "HostSampleUptimeSeconds",
    "HostSetting",
    "HostUpdate",
    "HostedServer",
    "HostedServerOrigin",
    "HostedService",
    "HostedServiceAwsObjectStorage",
    "HostedServiceAwsRds",
    "HostedServiceAzureFlexibleServer",
    "HostedServiceCloudflareObjectStorage",
    "HostedServiceCloudflareObjectStorageFields",
    "HostedServiceDigitaloceanPostgres",
    "HostedServiceDigitaloceanSpaces",
    "HostedServiceGoogleCloudSql",
    "HostedServiceNeonPostgres",
    "Hosting",
    "HostingMachines",
    "HostingMachinesFields",
    "HostingProvider",
    "HostingProviderFields",
    "HostingUnserved",
    "HostingerOrder",
    "HostingerVps",
    "HttpArguments",
    "IMAGES",
    "INIT",
    "INVENTORY",
    "ImageNeed",
    "ImageObstacle",
    "ImageObstacleClaimed",
    "ImageObstacleClaimedFields",
    "ImageObstacleUnread",
    "ImageObstacleUnreadFields",
    "ImageObstacleUnshared",
    "ImageObstacleUnsharedFields",
    "ImageReason",
    "ImageReasonArchive",
    "ImageReasonArchiveFields",
    "ImageReasonPlan",
    "ImageReasonPlanFields",
    "ImageReasonRelease",
    "ImageReport",
    "ImageSurvey",
    "ImagesInput",
    "Import",
    "ImportReport",
    "ImportReportCallerPath",
    "ImportReportCallerPathRoute",
    "IncusEndpoint",
    "IncusEndpointHttps",
    "IncusEndpointUnix",
    "IncusLaunch",
    "IncusMachine",
    "Indicator",
    "IndicatorProbe",
    "IndicatorProbeFields",
    "IndicatorRequests",
    "IndicatorRequestsFields",
    "Ingress",
    "IngressEntrance",
    "IngressEntrances",
    "IngressEntrancesItem",
    "IngressRule",
    "InitInput",
    "InitInstallation",
    "Input",
    "InputFailed",
    "InputKnown",
    "InputKnownValue",
    "InputNull",
    "InputPending",
    "InputPrivate",
    "InputSource",
    "InputSourceOutput",
    "InputSourceSecret",
    "InputVaries",
    "Inputs",
    "Inspection",
    "InspectionHolder",
    "InspectionRecord",
    "InstanceEngine",
    "InstanceMember",
    "Instrument",
    "Integrity",
    "Interface",
    "InterfaceActivity",
    "InterfaceAddress",
    "InterfaceLink",
    "InternetAccess",
    "InternetAccessFirewall",
    "Inventory",
    "InventoryDifference",
    "InventoryDifferenceInventoryObject",
    "InventoryDifferenceInventoryObjectContents",
    "InventoryDifferenceInventoryObjectExtension",
    "InventoryDifferenceInventoryObjectExtensionTable",
    "InventoryDifferenceInventoryObjectLargeObjects",
    "InventoryDifferenceInventoryObjectLocale",
    "InventoryDifferenceInventoryObjectMaterializedView",
    "InventoryDifferenceInventoryObjectSequence",
    "InventoryDifferenceInventoryObjectSubscription",
    "InventoryDifferenceInventoryObjectTable",
    "InventoryInput",
    "InventoryObjectIdentity",
    "IpForwarding",
    "JobStatus",
    "JobStatusCancelled",
    "JobStatusCancelledFields",
    "JobStatusCompleted",
    "JobStatusCompletedFields",
    "JobStatusFailed",
    "JobStatusFailedFields",
    "JobStatusPending",
    "JobStatusPendingFields",
    "Join",
    "JsonValue",
    "K3s",
    "K3sSetting",
    "K3sSettingItem",
    "Keyspace",
    "Kubernetes",
    "Kv",
    "LOGS",
    "Language",
    "Latency",
    "LatencyEstimate",
    "Launch",
    "LentObject",
    "LifecycleSignal",
    "LifecycleStop",
    "Lifetime",
    "LifetimeExpiring",
    "LifetimeExpiringFields",
    "Limit",
    "Limits",
    "LinkState",
    "Listed",
    "Live",
    "LiveExec",
    "LiveGrpc",
    "LiveHttp",
    "LiveTcp",
    "Local",
    "LocalDocker",
    "LocalPostgresValue",
    "LocalStorage",
    "LocalValue",
    "Location",
    "LockActivity",
    "LockWait",
    "LogSeverity",
    "LoginStage",
    "Logs",
    "LogsInput",
    "LostCommits",
    "LostCommitsAtLeast",
    "LostCommitsAtLeastFields",
    "LostCommitsExactly",
    "LostCommitsExactlyFields",
    "MACHINE_DRAIN",
    "MACHINE_FENCE",
    "MACHINE_REPLACE",
    "MACHINE_RETURN",
    "MACHINE_STATUS",
    "MAINTAIN",
    "METRICS",
    "Machine",
    "MachineApplied",
    "MachineConnection",
    "MachineDisk",
    "MachineDrainInput",
    "MachineFenceInput",
    "MachineLifecycle",
    "MachineLifecycleName",
    "MachineLifecyclePersistent",
    "MachineLifecyclePersistentFields",
    "MachinePool",
    "MachinePoolCapacity",
    "MachinePoolCapacityAwsEc2",
    "MachinePoolCapacityAzureVirtualMachine",
    "MachinePoolCapacityDigitaloceanDroplet",
    "MachinePoolCapacityGoogleCompute",
    "MachinePoolCapacityHostingerVps",
    "MachinePoolCapacityIncusMachine",
    "MachinePoolCapacitySsh",
    "MachineRecovery",
    "MachineRecoveryFormerHost",
    "MachineRecoveryGroup",
    "MachineReplaceInput",
    "MachineReplaceReplacement",
    "MachineReplaceReplacementAbsent",
    "MachineReplaceReplacementActive",
    "MachineReplaceReplacementCordoned",
    "MachineReplaceReplacementLost",
    "MachineReplaceReplacementOff",
    "MachineReplaceReplacementOrdered",
    "MachineReport",
    "MachineReturnInput",
    "MachineSample",
    "MachineService",
    "MachineStatus",
    "MachineStatusAbsent",
    "MachineStatusActive",
    "MachineStatusCordoned",
    "MachineStatusInput",
    "MachineStatusLost",
    "MachineStatusOff",
    "MachineStatusOrdered",
    "MachineSurvey",
    "MaintainInput",
    "MaintenanceReport",
    "Manager",
    "MeasureInterval",
    "Measurements",
    "MemberCopies",
    "MemberCopiesCounted",
    "MemberCopiesCountedFields",
    "MemberCopiesNumbered",
    "MemberDuty",
    "MemberLink",
    "MemberReason",
    "MemberReasonName",
    "MemberRole",
    "MemberService",
    "MemberServiceLeaving",
    "MemberServiceServing",
    "MemberServiceStarting",
    "MemberServiceStopped",
    "MemberStatus",
    "Memory",
    "Mesh",
    "MeshNetbirdNetwork",
    "MeshNetbirdNetworkFields",
    "MeshTailscaleTailnet",
    "MeshTailscaleTailnetFields",
    "MeshWireguardNetwork",
    "MeshWireguardNetworkFields",
    "Message",
    "MessageBinding",
    "MessageBindingForwarded",
    "MessageBindingQueue",
    "MessageBindingQueueFields",
    "MessageBindingStream",
    "MessageBindingStreamFields",
    "MetricsCollection",
    "MetricsInput",
    "MissedTimes",
    "MissingArchive",
    "Monitoring",
    "MountPoint",
    "MountStatus",
    "Move",
    "MoveStage",
    "NamedVolume",
    "Nat",
    "NatGateway",
    "NativeScope",
    "Need",
    "NeedHeld",
    "NeedName",
    "NeedReleased",
    "NeedReleasedFields",
    "NeedReserved",
    "NeedReservedFields",
    "NeedUntil",
    "NeonAutoscaling",
    "NeonPostgres",
    "NeonSuspendTimeout",
    "NetworkInterface",
    "NetworkProvider",
    "NetworkProviderAwsVpc",
    "NetworkProviderAwsVpcFields",
    "NetworkProviderAzureVirtualNetwork",
    "NetworkProviderAzureVirtualNetworkFields",
    "NetworkProviderDigitaloceanVpc",
    "NetworkProviderDigitaloceanVpcFields",
    "NetworkProviderGoogleVpc",
    "NetworkProviderGoogleVpcFields",
    "NetworkResource",
    "NetworkResourceFirewall",
    "NetworkResourceIpForwarding",
    "NetworkResourceNatGateway",
    "NetworkResourceNetwork",
    "NetworkResourcePeering",
    "NetworkResourceRouteTable",
    "NetworkResourceSubnet",
    "NetworkSurvey",
    "NextHop",
    "NextHopAddress",
    "NextHopInterface",
    "NextHopInternetGateway",
    "NextHopMachine",
    "NextHopNatGateway",
    "NextHopPeering",
    "NextServer",
    "NodePackage",
    "Note",
    "NoteAdmission",
    "NoteAttendedFailover",
    "NoteAwaitedVersion",
    "NoteCertificateRenewals",
    "NoteClosedPort",
    "NoteClosedSsh",
    "NoteClusterFindings",
    "NoteDatabaseMembers",
    "NoteDelegatedName",
    "NoteDueMove",
    "NoteEmptiedDisk",
    "NoteExcludedData",
    "NoteExternalPolicy",
    "NoteKeptSchema",
    "NoteLeftOutSeed",
    "NoteLeftStore",
    "NoteMeshPrerequisites",
    "NoteMissingBucket",
    "NoteOpenMountTarget",
    "NoteOrderedBuilder",
    "NoteOverlappingRange",
    "NotePartitionsByApply",
    "NoteReadOnlyTask",
    "NoteRelayedTraffic",
    "NoteRemainingBackups",
    "NoteResizedMachine",
    "NoteRestartedProgram",
    "NoteRevokedGrant",
    "NoteScheduled",
    "NoteSharedArchives",
    "NoteSharedPooler",
    "NoteSharedQuorum",
    "NoteSharedServer",
    "NoteSilentDocker",
    "NoteUnarchived",
    "NoteUndeliveredMessages",
    "NoteUnencryptedImport",
    "NoteUnencryptedMount",
    "NoteUnencryptedPath",
    "NoteUnfinishedPlacement",
    "NoteUnknownSites",
    "NoteUnlistedQuota",
    "NoteUnmanagedName",
    "NoteUnplacedCopies",
    "NoteUnreadEntrance",
    "NoteUnreadGrants",
    "NoteUnreadQuota",
    "NoteUnreadTraffic",
    "NoteUnroutedBucket",
    "NoteUnsavedImages",
    "NoteUnusedVolume",
    "NoteVaryingQuota",
    "NoteWidenedSchema",
    "NoteWiderRules",
    "NoteWithoutController",
    "NoteWithoutData",
    "NoteWithoutRetention",
    "NoteYieldingUse",
    "Notice",
    "ObjectDifference",
    "ObjectLockSettings",
    "ObjectProperty",
    "ObjectReference",
    "ObjectStorage",
    "Objective",
    "ObjectiveBurnRate",
    "ObjectiveReport",
    "ObjectiveReportAvailability",
    "ObservationStore",
    "ObservedAssetDetails",
    "ObservedAssetDetailsAddress",
    "ObservedAssetDetailsCondition",
    "ObservedAssetDetailsConditionFailed",
    "ObservedAssetDetailsConditionName",
    "ObservedAssetDetailsDisk",
    "ObservedAssetDetailsDiskDiskKind",
    "ObservedAssetDetailsImage",
    "ObservedAssetDetailsSnapshot",
    "ObservedContainer",
    "ObservedMachine",
    "ObservedResource",
    "ObservedResourceNetwork",
    "ObservedResourceSubnet",
    "ObservedResourceSubnetIpv6Access",
    "ObservedServer",
    "ObservedZone",
    "Occurrence",
    "Offer",
    "OfferEngine",
    "Offering",
    "OfferingGap",
    "OfferingGapOmitted",
    "OfferingGapUnread",
    "OfferingPlace",
    "Oldest",
    "OldestSession",
    "Omitted",
    "OmittedBefore",
    "OmittedRecords",
    "OnChange",
    "OpenConnections",
    "OpenFailover",
    "OpenMove",
    "OpenRollout",
    "OpenWork",
    "Operation",
    "OperationResult",
    "OperationResultCompleted",
    "OperationResultFailed",
    "OperationRevision",
    "OriginRevision",
    "Original",
    "OsString",
    "OsStringUnix",
    "OsStringWindows",
    "Otlp",
    "OtlpProtocol",
    "Outage",
    "OutboxStatistics",
    "OutdatedIndex",
    "OutdatedIndexes",
    "Output",
    "Outputs",
    "Overlap",
    "Override",
    "OverrideRollout",
    "Ownership",
    "OwnershipEngine",
    "OwnershipEngineKeyValue",
    "OwnershipEngineObjectStorage",
    "OwnershipEnginePostgres",
    "PLAN",
    "PREVIEW_LIST",
    "PREVIEW_REMOVE",
    "PROMOTE",
    "PRUNE",
    "Package",
    "PageOfCopyUsage",
    "PageOfErrorGroup",
    "PageOfQueueStatus",
    "PageOfReleaseStatistics",
    "PageOfRouteStatistics",
    "PageOfStoredBatch",
    "PageOfStoredSeries",
    "PageOfTrace",
    "Partition",
    "PartitionEnvironment",
    "PartitionPreview",
    "PartitionPreviewIndex",
    "Partitioning",
    "PartitioningCount",
    "PartitioningTime",
    "Passed",
    "PassedCosts",
    "PassedFewer",
    "PassedFewerFields",
    "PassedIncomparable",
    "PassedIncomparableFields",
    "PassedMember",
    "PassedName",
    "PassedRefused",
    "Pause",
    "PauseInconclusive",
    "PauseIrreversible",
    "PauseIrreversibleFields",
    "Peering",
    "PendingEffect",
    "PendingWork",
    "PendingWorkBackup",
    "PendingWorkCopies",
    "PendingWorkRun",
    "PendingWorkRunFields",
    "Permit",
    "PlaceAvailability",
    "PlaceReplicas",
    "PlaceReplicasAutoscale",
    "PlacedContainer",
    "PlacedContainerFilesValue",
    "PlacedDaemon",
    "PlacedDaemonFilesValue",
    "Placement",
    "PlacementConflict",
    "PlacementConflictApart",
    "PlacementConflictApartFields",
    "PlacementConflictCapacity",
    "PlacementConflictCapacityFields",
    "PlacementConflictConnections",
    "PlacementConflictConnectionsFields",
    "PlacementConflictCount",
    "PlacementConflictCountFields",
    "PlacementConflictInvalid",
    "PlacementConflictJoint",
    "PlacementConflictMembers",
    "PlacementConflictMembersFields",
    "PlacementConflictPort",
    "PlacementConflictPortFields",
    "PlacementConflictQuota",
    "PlacementConflictQuotaFields",
    "PlacementConflictSpend",
    "PlacementConflictSpendFields",
    "PlacementConflictStored",
    "PlacementConflictStoredFields",
    "PlacementConflictStranded",
    "PlacementConflictTaken",
    "PlacementConflictTakenFields",
    "PlacementConflictUnknown",
    "PlacementConflictUnpriced",
    "PlacementConflictUnpricedFields",
    "PlacementConflictUnreachable",
    "PlacementConflictUnreachableFields",
    "PlacementConflictUnsuitable",
    "PlacementConflictUnsuitableFields",
    "PlacementConflictUntried",
    "Plan",
    "PlanCallerPath",
    "PlanChange",
    "PlanDaemonSupervision",
    "PlanDaemonSupervisionLiveness",
    "PlanDaemonSupervisionLivenessNotify",
    "PlanDaemonSupervisionReadiness",
    "PlanInput",
    "PlanInterruption",
    "PlanMachine",
    "PlanMember",
    "PlanNetwork",
    "PlanPhase",
    "PlanRollout",
    "PlanRolloutFirst",
    "PlanRolloutReplacement",
    "PlanRolloutUnchanged",
    "PlanService",
    "PlanServiceSettingsValue",
    "PlanVolume",
    "PlanZone",
    "PlannedImage",
    "PodStatus",
    "PodStatusEnding",
    "PodStatusReady",
    "PodStatusUnready",
    "Point",
    "PointBackup",
    "PointTime",
    "Pool",
    "PoolAccess",
    "Pooler",
    "PoolerSample",
    "Position",
    "Postgres",
    "PostgresCopies",
    "PostgresLimits",
    "PostgresSettingsValue",
    "PostgresStore",
    "PostgresStructure",
    "PowerState",
    "PreparedTransaction",
    "Pressure",
    "PreviewListInput",
    "PreviewRemoveInput",
    "PreviewRemoveRemoved",
    "Price",
    "PriceMeasure",
    "PriceMetered",
    "PricePrepaid",
    "PriceUsage",
    "ProbeIdentity",
    "ProcessLifecycle",
    "ProcessState",
    "ProcessStateRunning",
    "ProcessStateRunningFields",
    "Program",
    "ProgramFile",
    "ProgramRemoval",
    "ProgramUse",
    "Progress",
    "ProgressActivity",
    "ProgressBucketRestore",
    "ProgressChange",
    "ProgressCurrent",
    "ProgressDashboard",
    "ProgressException",
    "ProgressFailed",
    "ProgressOutput",
    "ProgressPhase",
    "ProgressPhaseAdvanced",
    "ProgressPhaseCompleted",
    "ProgressPhaseFailed",
    "ProgressPhasePending",
    "ProgressPhasePreparing",
    "ProgressPhaseStarted",
    "ProgressPhaseSubmitted",
    "ProgressPhaseWaiting",
    "ProgressPhaseWithheld",
    "ProgressResend",
    "ProgressRevision",
    "ProgressRun",
    "ProgressRunEvent",
    "ProgressServerCopy",
    "ProgressSettled",
    "ProgressTakeover",
    "ProgressWritten",
    "ProjectBilling",
    "PromoteInput",
    "Property",
    "Protocol",
    "ProtocolName",
    "ProtocolTcp",
    "ProtocolUdp",
    "Provider",
    "Provision",
    "PruneInput",
    "PruneRemoved",
    "Pruned",
    "PrunedServer",
    "PrunedSubject",
    "PublicAccessBlock",
    "Publication",
    "PublishedCopy",
    "PublishedService",
    "Purpose",
    "PurposeRelease",
    "PurposeReleaseFields",
    "PurposeSeed",
    "QUEUE_CANCEL",
    "QUEUE_CONFLICTS",
    "QUEUE_DEAD",
    "QUEUE_DISCARD",
    "QUEUE_FORGET",
    "QUEUE_JOB",
    "QUEUE_PAUSE",
    "QUEUE_RELEASE",
    "QUEUE_REPLAY",
    "QUEUE_RESOLVE",
    "QUEUE_SEEK",
    "QUEUE_STATUS",
    "QUEUE_VERSION",
    "QueryKind",
    "QueryReport",
    "Queue",
    "QueueActivity",
    "QueueCancelInput",
    "QueueConflictsInput",
    "QueueDeadInput",
    "QueueDiscardInput",
    "QueueForgetInput",
    "QueueJobInput",
    "QueuePauseInput",
    "QueueReleaseInput",
    "QueueReplayInput",
    "QueueReport",
    "QueueResolveInput",
    "QueueSeekInput",
    "QueueStatistics",
    "QueueStatus",
    "QueueStatusInput",
    "QueueVersionInput",
    "Quorum",
    "Quota",
    "QuotaScope",
    "Quote",
    "QuoteListing",
    "QuoteListingAsset",
    "QuoteListingDatabase",
    "QuoteListingMachine",
    "REBIND",
    "REINDEX",
    "RELEASE_ABORT",
    "RELEASE_CONTINUE",
    "RELEASE_RESUME",
    "RELEASE_STATUS",
    "REPEAT",
    "ROLLBACK",
    "ROTATE",
    "RUN_CANCEL",
    "RUN_FOLLOW",
    "RUN_RESUME",
    "RangeOfString",
    "Rate",
    "RatePeriod",
    "Reached",
    "Reader",
    "Readers",
    "ReadingSample",
    "ReadingSampleContainer",
    "ReadingSampleDatabases",
    "ReadingSampleExposition",
    "ReadingSampleHost",
    "ReadingSampleKeyValue",
    "ReadingSampleListing",
    "ReadingSampleMetrics",
    "ReadingSamplePooler",
    "ReadingSamplePostgres",
    "ReadingSampleServerSample",
    "ReadingSampleServerSampleInfoValue",
    "ReadingSource",
    "Ready",
    "ReadyExec",
    "ReadyGrpc",
    "ReadyHttp",
    "ReadyTcp",
    "RebindInput",
    "Rebound",
    "Rebuilt",
    "Receive",
    "ReceivedQueue",
    "Recipient",
    "RecipientDelivery",
    "RecordInstance",
    "RecordInstanceStartupValue",
    "RecordRequest",
    "RecordSetFields",
    "RecoverableInterval",
    "RecoveredLogins",
    "RecoveryEnd",
    "RecoveryTarget",
    "RecoveryTargetInstant",
    "RecoveryTargetInstantFields",
    "RecoveryTargetPosition",
    "Refusal",
    "RefusalInvalid",
    "RefusalName",
    "RefusalState",
    "RefusalUnsupported",
    "RefusedBatch",
    "RefusedEngine",
    "RefusedStart",
    "RegistryConnection",
    "RegistryConnectionAuthority",
    "Rehearsal",
    "Rehearsals",
    "Rehearsed",
    "RehearsedBucket",
    "RehearsedKeyValue",
    "RehearsedPostgres",
    "RehearsedRecovered",
    "RehearsedSnapshot",
    "RehearsedVolume",
    "ReindexInput",
    "Relation",
    "ReleaseAbortInput",
    "ReleaseAbortStatus",
    "ReleaseContinueInput",
    "ReleaseLimits",
    "ReleaseResumeInput",
    "ReleaseStatistics",
    "ReleaseStatusInput",
    "Reload",
    "ReloadCommand",
    "ReloadSignal",
    "Remains",
    "RemainsData",
    "RemainsHosted",
    "RemainsServer",
    "Remedy",
    "RemedyAgreement",
    "RemedyAgreementFields",
    "RemedyMembership",
    "RemedyMembershipFields",
    "RemedyRelocation",
    "RemedyRelocationFields",
    "Removal",
    "Removals",
    "RemovalsForgotten",
    "RemovalsForgottenCluster",
    "RemovalsForgottenMachine",
    "RemovedCopy",
    "Renamed",
    "RenamedConverted",
    "Renames",
    "RenewalWindow",
    "RepeatInput",
    "Repetition",
    "ReplacementCause",
    "Replay",
    "Replica",
    "ReplicasMember",
    "Replication",
    "ReplicationFailover",
    "ReplicationSlot",
    "ReportBilling",
    "ReportSummary",
    "ReportUnread",
    "RepositoryReport",
    "RequestOutcome",
    "RequestOutcomes",
    "RequestPeriod",
    "RequestSettlement",
    "RequestSettlementClosed",
    "RequestSettlementClosedFields",
    "RequestSettlementOpen",
    "RequestSettlementOpenFields",
    "RequestSettlementSettled",
    "RequestSettlementSettledFields",
    "RequestSettlementWaiting",
    "RequestSettlementWaitingFields",
    "RequestSource",
    "RequestWithdrawal",
    "RequestWithdrawalRequested",
    "RequiredSpace",
    "Reservation",
    "ReservedAddress",
    "ResourceKey",
    "ResourceKeyPart",
    "ResourceKeyPartIpForwarding",
    "ResourceKeyPartName",
    "ResourceKeyPartNatGateway",
    "ResourceKeyPartPeering",
    "ResourceKeyPartRouteTable",
    "ResourceKeyPartSubnet",
    "ResourceKind",
    "ResourceOffer",
    "ResourceOfferEstimate",
    "ResourceOptions",
    "Restart",
    "Restorable",
    "Restoration",
    "Restore",
    "RestoreConditions",
    "RestoreData",
    "RestoreHosted",
    "RestoreOutcome",
    "RestoreReport",
    "RestoreReportHostedBackups",
    "RestoreReportPlan",
    "RestoreReportWithdrawal",
    "RestoreScope",
    "RestoreScopeName",
    "RestoreScopeSelected",
    "RestoreScopeServer",
    "RestoreServer",
    "RestoreSource",
    "RestoreSourceArchive",
    "RestoreSourceContinuous",
    "RestoreWithdrawal",
    "Restored",
    "RestoredData",
    "RestoredHosted",
    "RestoredServer",
    "RestoredServerOrder",
    "RestoredWithdrawn",
    "Restriction",
    "RestrictionOutdated",
    "RestrictionOutdatedFields",
    "RestrictionRestricted",
    "RestrictionRestrictedFields",
    "RestrictionUnlisted",
    "RestrictionUnlistedFields",
    "ResultOfOutputsOrString",
    "ResultOfOutputsOrStringErr",
    "ResultOfOutputsOrStringOk",
    "Resumed",
    "RetainedArchive",
    "Retention",
    "RetentionFormer",
    "RetentionName",
    "RetireMachine",
    "Retirement",
    "RetirementOutcome",
    "Retry",
    "Returned",
    "ReviewedRelease",
    "Revocation",
    "RevocationReport",
    "Rewritten",
    "RewrittenMoved",
    "RewrittenShared",
    "RewrittenWithheld",
    "Rollback",
    "RollbackBlocked",
    "RollbackInput",
    "RolloutCause",
    "RolloutCauseExceeded",
    "RolloutCauseFailed",
    "RolloutCauseRequested",
    "RotateInput",
    "RotatePlan",
    "RotateReport",
    "RotateReportPlan",
    "RotateReportRotated",
    "Rotated",
    "Rotation",
    "RouteAttachment",
    "RouteStatistics",
    "RouteTable",
    "RouteTableRoute",
    "RouteVisibility",
    "Run",
    "RunCancelInput",
    "RunEvent",
    "RunFollowInput",
    "RunHandle",
    "RunReport",
    "RunResumeInput",
    "RunState",
    "RunStateCancelled",
    "RunStateCancelling",
    "RunStateFailed",
    "RunStateQueued",
    "RunStateRunning",
    "RunStateSucceeded",
    "S3Compatible",
    "STATE_ADOPT",
    "STATE_AUTHORITY",
    "STATE_HISTORY",
    "STATE_INSPECT",
    "STATE_MOVE",
    "STATE_REPAIR",
    "STATE_SETTLE",
    "STATE_SHARE",
    "STATE_UNLOCK",
    "SampleServerSample",
    "SavedPlan",
    "ScalingCause",
    "ScalingCauseScalingTarget",
    "ScalingCauseScalingTargetCpu",
    "ScalingCauseScalingTargetMemory",
    "ScalingCauseScalingTargetQueueAge",
    "ScalingCauseScalingTargetRequests",
    "ScalingCauseTarget",
    "Schedule",
    "Schema",
    "SchemaAuthority",
    "SchemaConflict",
    "SchemaConflictIncompatible",
    "Scrape",
    "SealedFileIdentity",
    "SealedFileIdentityFile",
    "SearchInterruption",
    "Secret",
    "SecretSource",
    "SecretSourceAwsSecretsManager",
    "SecretSourceAwsSecretsManagerFields",
    "SecretSourceAzureKeyVault",
    "SecretSourceAzureKeyVaultFields",
    "SecretSourceDopplerProject",
    "SecretSourceDopplerProjectFields",
    "SecretSourceEnvironmentSecrets",
    "SecretSourceEnvironmentSecretsFields",
    "SecretSourceGoogleSecretManager",
    "SecretSourceGoogleSecretManagerFields",
    "SecretSourceOpenBao",
    "SecretSourceOpenBaoFields",
    "SecretSourceSealedFile",
    "SecretSourceSealedFileFields",
    "SecretSources",
    "SelectedArchive",
    "SelectedArchiveArchive",
    "SelectedArchiveContinuous",
    "Selection",
    "SelectionObsolete",
    "SelectionObsoleteFields",
    "Selector",
    "SelectorDatabase",
    "SelectorResource",
    "SelfHostedService",
    "Server",
    "ServerAdmission",
    "ServerAdmissionListed",
    "ServerAdmissionListedFields",
    "ServerAdmissionName",
    "ServerArchive",
    "ServerBranch",
    "ServerRecovery",
    "ServerRemoval",
    "ServerRole",
    "ServerSurvey",
    "ServiceEngine",
    "ServiceId",
    "ServiceKind",
    "ServiceKindName",
    "ServiceLevelObjective",
    "ServiceReload",
    "ServiceShare",
    "ServiceShareBucket",
    "ServiceShareDatabase",
    "ServiceShareDatabaseSettingsValue",
    "ServiceShareIdentity",
    "ServiceSharePrefix",
    "ServiceStatus",
    "ServingPublished",
    "SessionState",
    "SettingChanges",
    "Settlement",
    "SettlementKept",
    "SettlementName",
    "SettlementReason",
    "SettlementReasonArchived",
    "SettlementReasonArchivedFields",
    "SettlementReasonAttached",
    "SettlementReasonCrossed",
    "SettlementReasonData",
    "SettlementReasonGranted",
    "SettlementReasonGrantedFields",
    "SettlementReasonHolding",
    "SettlementReasonMoving",
    "SettlementReasonName",
    "SettlementReasonProtected",
    "SettlementReasonRestoring",
    "SettlementReasonShared",
    "SettlementReasonStated",
    "SettlementReasonStored",
    "SettlementReasonUnnamed",
    "SettlementReasonUnrecorded",
    "SettlementReasonUnretired",
    "SettlementUnavailable",
    "Severity",
    "ShareCredentials",
    "ShareCredentialsKey",
    "ShareCredentialsKeyFields",
    "ShareCredentialsLogin",
    "ShareCredentialsLoginFields",
    "SharedFilesystem",
    "Side",
    "SignalLimit",
    "SignalRetention",
    "Silence",
    "Skip",
    "SkipName",
    "SlotState",
    "SlotStateInvalid",
    "SlotStateName",
    "SnapshotCondition",
    "SnapshotEntrance",
    "SnapshotRecord",
    "SnapshotSurvey",
    "Software",
    "Spacing",
    "Ssh",
    "SshAlgorithms",
    "SshIdentity",
    "SshIdentitySshAgent",
    "SshIdentitySshAgentFields",
    "SshIdentitySshCertificate",
    "SshIdentitySshCertificateFields",
    "Stage",
    "Standby",
    "Standbys",
    "StandbysFailover",
    "StandbysFailoverMaxLag",
    "StandbysFailoverName",
    "Start",
    "StateAdoptInput",
    "StateAuthorityInput",
    "StateDestination",
    "StateHistory",
    "StateHistoryInput",
    "StateInspectInput",
    "StateMoveInput",
    "StateRecord",
    "StateRepairInput",
    "StateRepairRecovery",
    "StateSettleInput",
    "StateShareInput",
    "StateUnlockInput",
    "Statement",
    "StatementCharge",
    "StaticRoute",
    "Statistics",
    "StatusStop",
    "Stays",
    "StaysLent",
    "StaysLentFields",
    "StaysName",
    "StaysProtected",
    "Step",
    "StopWithdrawal",
    "Storage",
    "StorageAttachmentLimit",
    "StorageAttachmentLimitFields",
    "StorageDisposition",
    "StorageIncluded",
    "StorageLocal",
    "Store",
    "StoreAwsS3",
    "StoreAzureBlob",
    "StoreBackblazeB2",
    "StoreCloudflareR2",
    "StoreGoogleStorage",
    "StorePostgresStore",
    "StoreS3Compatible",
    "StoredBatch",
    "StoredSeries",
    "StoredSignal",
    "Stream",
    "StreamOrigin",
    "StreamStatistics",
    "Structure",
    "StructureAllow",
    "Subject",
    "SubnetIpv6Access",
    "SubnetSurvey",
    "Subscription",
    "SuggestedArguments",
    "SuggestedCall",
    "SuggestedCallBackupList",
    "SuggestedCallDestroy",
    "SuggestedCallPlan",
    "SuggestedCallReleaseStatus",
    "SuggestedCallRunCancel",
    "SuggestedCallRunResume",
    "SuggestedCallStateHistory",
    "SuggestedCallStateInspect",
    "SuggestedCallStateRepair",
    "SuggestedPlace",
    "SuggestedRemoval",
    "SuggestedRun",
    "SummaryPhase",
    "SupervisionLiveness",
    "SupervisionLivenessNotify",
    "SupervisionReadiness",
    "SurveyedAddress",
    "SurveyedDisk",
    "SurveyedImage",
    "SurveyedMachine",
    "SurveyedNetwork",
    "SurveyedNetworkHolder",
    "SurveyedNetworkHolderAnother",
    "SurveyedNetworkHolderName",
    "SurveyedNetworkHolderOther",
    "SurveyedServer",
    "SurveyedSnapshot",
    "SurveyedSubnet",
    "SurveyedZone",
    "SuspendTimeout",
    "SuspendTimeoutAfter",
    "Swap",
    "SyncState",
    "SyncStatus",
    "SyncStatusName",
    "SyncStatusRefused",
    "SystemPackages",
    "TELEMETRY_ALERT",
    "TELEMETRY_PROBE",
    "TELEMETRY_QUERY",
    "TELEMETRY_RELEASES",
    "TELEMETRY_RETENTION",
    "TELEMETRY_SERVE",
    "TELEMETRY_SLO",
    "TakenSnapshot",
    "Target",
    "TargetContainer",
    "TargetContainerFields",
    "TargetNetwork",
    "TargetNetworkFields",
    "TargetProgram",
    "TargetProgramFields",
    "TargetResource",
    "TargetVolume",
    "TargetVolumeFields",
    "TaskRun",
    "Telemetry",
    "TelemetryAlert",
    "TelemetryAlertInput",
    "TelemetryException",
    "TelemetryProbeInput",
    "TelemetryQueryInput",
    "TelemetryReleasesInput",
    "TelemetryRetentionDuration",
    "TelemetryRetentionInput",
    "TelemetryServeInput",
    "TelemetrySignal",
    "TelemetrySloInput",
    "Term",
    "Terms",
    "TermsFields",
    "Threshold",
    "ThresholdAbsent",
    "ThresholdAbsentFields",
    "ThresholdLimit",
    "ThresholdState",
    "TierRate",
    "TimeoutSeconds",
    "Trace",
    "TraceEvent",
    "TraceSpan",
    "Tree",
    "TreeValue",
    "TreeValueArray",
    "TreeValueObject",
    "UP",
    "Unattended",
    "UnavailableReading",
    "Undecided",
    "UndecidedUntil",
    "Unfinished",
    "UnfinishedFailed",
    "UnfinishedPending",
    "UnfinishedRolling",
    "UnfinishedWithheld",
    "Uninstall",
    "UnitResult",
    "UnmetCopies",
    "UnmetDemand",
    "Unobserved",
    "UnobservedBehind",
    "UnobservedName",
    "UpInput",
    "UpSession",
    "UpdateOutcome",
    "UpdateOutcomeCompleted",
    "UpdateOutcomeDeferred",
    "UpdateOutcomeRestartDue",
    "UpdateOutcomeRestarted",
    "UpdateOutcomeStopped",
    "Upkeep",
    "Upload",
    "Usage",
    "VOLUME_MOVE",
    "VOLUME_PUBLISH",
    "VOLUME_SELECT",
    "VOLUME_VERSIONS",
    "Validity",
    "Verdict",
    "VerdictExceeded",
    "VerdictGap",
    "VerdictGapCoarse",
    "VerdictGapUndecided",
    "VerdictGapUnread",
    "VerdictInconclusive",
    "VerdictMeasure",
    "VerdictMeasureErrors",
    "VerdictMeasureInterval",
    "VerdictMeasureLatency",
    "VerdictMeasureRestarts",
    "VerdictWithin",
    "VerifiedRestore",
    "Version",
    "VersionChange",
    "VersionCopies",
    "VersionPlan",
    "VersionPlanOrigin",
    "VersionPlanOriginEnvironment",
    "VersionPlanOriginHistory",
    "VolumeAccess",
    "VolumeAccessName",
    "VolumeAccessVersions",
    "VolumeLayout",
    "VolumeLayoutFiles",
    "VolumeLayoutFilesFields",
    "VolumeLayoutPublished",
    "VolumeLayoutVersions",
    "VolumeLayoutVersionsFields",
    "VolumeMoveInput",
    "VolumeMoveStage",
    "VolumeMoveStageMoved",
    "VolumeMoveStageMovedFields",
    "VolumeMoveStageName",
    "VolumeMoveTransfer",
    "VolumePlace",
    "VolumePlaceClaim",
    "VolumePlaceClaimFields",
    "VolumePlaceDirectory",
    "VolumePlaceDirectoryFields",
    "VolumePlaceDocker",
    "VolumePlaceDockerFields",
    "VolumePublishInput",
    "VolumeSelectInput",
    "VolumeSource",
    "VolumeVersions",
    "VolumeVersionsInput",
    "VolumeVersionsListing",
    "Volumes",
    "Vpc",
    "VpcSubnet",
    "WORKLOAD_RUN",
    "WORKLOAD_RUNS",
    "Wait",
    "WaitEventType",
    "WaitName",
    "WaitValues",
    "Waiting",
    "WaitingApp",
    "WalActivity",
    "WalReceiverStatus",
    "WalSender",
    "WalSenderState",
    "WalSenderStatus",
    "Window",
    "WithdrawalCause",
    "WithdrawalCauseLeaving",
    "WithdrawalCauseLost",
    "WithdrawalCauseRequested",
    "WithdrawalCauseUndeclared",
    "WithdrawalCauseUnreached",
    "WithdrawalCauseUnserving",
    "WithdrawnData",
    "WithheldMaintenance",
    "WithheldReplicas",
    "WithheldSnapshot",
    "WorkerDrain",
    "WorkerOrigin",
    "WorkerStatistics",
    "WorkloadHistory",
    "WorkloadRun",
    "WorkloadRunInput",
    "WorkloadRunStatus",
    "WorkloadRunStatusExited",
    "WorkloadRunStatusQueued",
    "WorkloadRunStatusRunning",
    "WorkloadRunStatusSkipped",
    "WorkloadRunStatusStarting",
    "WorkloadRunStatusStopping",
    "WorkloadRunStatusUnknown",
    "WorkloadRunsInput",
    "Writers",
    "Written",
    "ZoneSurvey",
    "ZoneVisibility",
]
