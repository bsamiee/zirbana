"""Inputs, results and progress of engine operations."""

from dataclasses import dataclass
from typing import Final, Generic, Literal, NotRequired, TypedDict, TypeVar

type JsonValue = bool | int | float | str | list[JsonValue] | dict[str, JsonValue] | None

_Input = TypeVar("_Input")
_Output_co = TypeVar("_Output_co", covariant=True)


@dataclass(frozen=True, slots=True)
class Operation(Generic[_Input, _Output_co]):
    name: str


class Accelerators(TypedDict):
    assignable: int
    devices: dict[str, list[AcceleratorsDevicesValueHolder]]


type AcceleratorsDevicesValueHolder = AcceleratorsDevicesValueHolderWorkload | AcceleratorsDevicesValueHolderContainer | AcceleratorsDevicesValueHolderProcess


class AcceleratorsDevicesValueHolderContainer(TypedDict):
    container: str


class AcceleratorsDevicesValueHolderProcess(TypedDict):
    process: int


class AcceleratorsDevicesValueHolderWorkload(TypedDict):
    workload: str


class Account(TypedDict):
    environment_machines: list[str]
    evidence: ReadingOfStatement
    scope: BillingScope


class AccountBucket(TypedDict):
    bucket: str
    credential: NotRequired[str | None]


class AccountInventory(TypedDict):
    backend: str
    environment: str
    objects: list[InventoryObject]
    observedAt: str
    unread: list[ReportUnread]


class Acme(TypedDict):
    directory: NotRequired[str | None]
    email: str


type Action = Literal["keep", "check", "create", "read", "adopt", "update", "replace", "remove", "run"]


type ActiveState = Literal["active", "activating", "reloading", "deactivating", "inactive", "failed", "other"]


class Activity(TypedDict):
    cpuSeconds: ReadingOfMapOfDouble
    disks: ReadingOfMapOfDiskActivity
    filesystems: ReadingOfArrayOfFilesystem
    interfaces: ReadingOfMapOfInterfaceActivity
    uptimeSeconds: ReadingOfDouble


class Address(TypedDict):
    assigned: list[Attachment]
    ip: str | None


type AddressFamily = Literal["ipv4", "ipv6"]


class Addressed(TypedDict):
    address: Hostname
    aliases: NotRequired[list[str]]
    edge: NotRequired[Edge | None]
    path: NotRequired[str | None]
    protect: NotRequired[bool]
    subdomain: NotRequired[str | None]
    target: AddressedTarget
    timeout: NotRequired[str | None]
    visibility: Visibility
    zone: NotRequired[HostnameZone | None]


type AddressedTarget = str


type AddressedTargetIdentity = Literal["identity"]


type Admission = str


type AdmissionRunner = Literal["runner"]


class Adoption(TypedDict):
    allocation: str | None
    changed: bool
    environment: str
    machine: str
    sshHostKey: str


class Alert(TypedDict):
    metric: str
    rate: bool
    rule: str
    service: NotRequired[str | None]
    severity: Severity


class AlertAcknowledgeInput(TypedDict):
    environment: str
    machine: str
    occurrence: str


class AlertAcknowledgeReport(TypedDict):
    alert: Occurrence
    machine: str


class AlertIdentity(TypedDict):
    definition: str
    rule: str
    subject: dict[str, str]


class AlertListInput(TypedDict):
    active: NotRequired[bool]
    environment: str
    limit: NotRequired[int | None]
    machine: NotRequired[str | None]
    since: NotRequired[str | None]


class AlertListReport(TypedDict):
    machines: list[list[str | History]]
    unread: list[Unread]


class AlertReceiver(TypedDict):
    minimum: Severity
    name: str
    timeout: NotRequired[str | None]
    transport: AlertTransport


class AlertSilenceInput(TypedDict):
    definition: NotRequired[str | None]
    duration: str
    environment: str
    machine: NotRequired[str | None]
    reason: NotRequired[str | None]
    rule: NotRequired[str | None]
    subject: NotRequired[list[str]]


class AlertSilenceReport(TypedDict):
    machines: list[list[str | Silence]]
    unread: list[Unread]


type AlertTransport = AlertTransportAlertWebhook | AlertTransportAlertSlack | AlertTransportAlertPagerDuty | AlertTransportAlertMail


class AlertTransportAlertMail(TypedDict):
    alertMail: AlertTransportAlertMailAlertMail


AlertTransportAlertMailAlertMail = TypedDict("AlertTransportAlertMailAlertMail", {
    "from": "str",
    "relay": "str",
    "to": "str",
})


class AlertTransportAlertPagerDuty(TypedDict):
    alertPagerDuty: AlertTransportAlertPagerDutyAlertPagerDuty


class AlertTransportAlertPagerDutyAlertPagerDuty(TypedDict):
    endpoint: NotRequired[str | None]
    routingKey: str


class AlertTransportAlertSlack(TypedDict):
    alertSlack: AlertTransportAlertSlackAlertSlack


class AlertTransportAlertSlackAlertSlack(TypedDict):
    url: str


class AlertTransportAlertWebhook(TypedDict):
    alertWebhook: AlertTransportAlertWebhookAlertWebhook


class AlertTransportAlertWebhookAlertWebhook(TypedDict):
    endpoint: str
    headers: NotRequired[dict[str, str] | None]


class Allocation(TypedDict):
    disks: list[MachineDisk]
    power: PowerState
    removal: Removal


class App(TypedDict):
    aliases: NotRequired[list[str]]
    env: NotRequired[dict[str, ProgramValue]]
    id: str
    processes: dict[str, AppProcessesProcess]
    protect: NotRequired[bool]
    resources: dict[str, Request]
    settings: dict[str, Setting]
    source: AppSource


class AppProcessesProcess(TypedDict):
    cpus: NotRequired[float | None]
    entry: NotRequired[list[str] | None]
    env: NotRequired[dict[str, ProgramValue]]
    gpus: NotRequired[int | None]
    keep: Lifecycle
    memory: NotRequired[str | None]
    mounts: NotRequired[dict[str, str]]
    port: NotRequired[int | None]
    run: AppProcessesProcessRun
    timeout: NotRequired[str | None]


type AppProcessesProcessRun = AppProcessesProcessRunName | AppProcessesProcessRunSeed | AppProcessesProcessRunSchedule


type AppProcessesProcessRunName = Literal["continuous", "release", "manual"]


class AppProcessesProcessRunSchedule(TypedDict):
    schedule: Schedule


class AppProcessesProcessRunSeed(TypedDict):
    seed: str


type AppSource = AppSourceFiles | AppSourceDockerfile | AppSourceImage | Base


class AppSourceDockerfile(TypedDict):
    dockerfile: Dockerfile


class AppSourceFiles(TypedDict):
    files: Files


class AppSourceImage(TypedDict):
    image: AppSourceImageImage


class AppSourceImageImage(TypedDict):
    reference: str


class Application(TypedDict):
    access: str | None
    capture: NotRequired[str | None]
    image: NotRequired[str | None]
    processes: dict[str, Process]
    resources: dict[str, Resource]
    settings: dict[str, SettingSource]
    source: str


class Applied(TypedDict):
    failures: list[str]
    machines: dict[str, MachineApplied]
    plan: Plan
    release: DeploymentIdentity | None
    released: list[str]
    removed: list[str]
    withheld: dict[str, list[str]]


class ApplyInput(TypedDict):
    apps: NotRequired[list[str]]
    detach: NotRequired[bool]
    environment: NotRequired[str | None]
    handoff: NotRequired[bool]
    parallel: NotRequired[int | None]
    plan: NotRequired[str | None]
    recover_machine: NotRequired[str | None]


type ApplyReport = ApplyReportReceipt | ApplyReportApplied | ApplyReportPartialPlan | ApplyReportRemoved | ApplyReportArchiveRemoved | ApplyReportRestored | ApplyReportServiceRestored | ApplyReportResourceRestored | ApplyReportFormerDataRemoved


class ApplyReportApplied(TypedDict):
    kind: Literal["applied"]
    value: Applied


class ApplyReportArchiveRemoved(TypedDict):
    kind: Literal["archiveRemoved"]
    value: Removed


class ApplyReportFormerDataRemoved(TypedDict):
    kind: Literal["formerDataRemoved"]
    value: Forgotten


class ApplyReportPartialPlan(TypedDict):
    kind: Literal["partialPlan"]
    value: Plan


class ApplyReportReceipt(TypedDict):
    kind: Literal["receipt"]
    value: RunHandle


class ApplyReportRemoved(TypedDict):
    kind: Literal["removed"]
    value: ApplyReportRemovedApplied


class ApplyReportRemovedApplied(TypedDict):
    failures: list[str]
    outcomes: list[ApplyReportRemovedAppliedOutcomesOutcome]


class ApplyReportRemovedAppliedOutcomesOutcome(TypedDict):
    settlement: Settlement
    target: Target


class ApplyReportResourceRestored(TypedDict):
    kind: Literal["resourceRestored"]
    value: DataRestored


class ApplyReportRestored(TypedDict):
    kind: Literal["restored"]
    value: Restored


class ApplyReportServiceRestored(TypedDict):
    kind: Literal["serviceRestored"]
    value: RestoredService


class Archive(TypedDict):
    bytes: int
    captured: str
    description: JsonValue
    hold: Hold | None
    id: str
    isScheduled: bool
    sha256: str
    subject: Subject
    version: NotRequired[str | None]


class ArchiveDeletion(TypedDict):
    credential: str
    on: NotRequired[str | None]


ArchiveReader = TypedDict("ArchiveReader", {
    "pg-restore-directory-zstd-statistics": "ArchiveReaderPgRestoreDirectoryZstdStatistics",
})


class ArchiveReaderPgRestoreDirectoryZstdStatistics(TypedDict):
    major: int


class ArchiverActivity(TypedDict):
    archived: int
    failed: int
    last_archive: str | None
    last_failure: str | None
    reset: str | None


type AssetDetails = AssetDetailsDisk | AssetDetailsSnapshot | AssetDetailsAddress | AssetDetailsImage


class AssetDetailsAddress(TypedDict):
    address: Address


class AssetDetailsDisk(TypedDict):
    disk: Disk


class AssetDetailsImage(TypedDict):
    image: Image


class AssetDetailsSnapshot(TypedDict):
    snapshot: Snapshot


class Attachment(TypedDict):
    interface: str | None
    machine: str


class Attempt(TypedDict):
    host: str
    id: str


type Attempts = int | Literal["unlimited"]


type Availability = Literal["offered", "unknown", "unavailable"]


class AwsEc2(TypedDict):
    credential: NotRequired[str | None]
    instanceType: str
    launch: NotRequired[AwsLaunch | None]
    region: str
    zone: NotRequired[str | None]


class AwsLaunch(TypedDict):
    ami: str
    publicIp: NotRequired[bool | None]
    securityGroups: list[str]
    sshKey: NotRequired[str | None]
    subnet: NotRequired[str | None]


AwsRds = TypedDict("AwsRds", {
    "class": "str",
    "credential": "NotRequired[str | None]",
    "region": "str",
    "securityGroups": "NotRequired[list[str]]",
})


class AwsS3(TypedDict):
    bucket: str
    credential: NotRequired[str | None]
    region: NotRequired[str | None]


class AwsZone(TypedDict):
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    id: str
    mark: NotRequired[str | None]
    protect: NotRequired[bool]
    region: NotRequired[str | None]


class AzureBlob(TypedDict):
    account: str
    container: str
    credential: NotRequired[str | None]


class AzureFlexibleServer(TypedDict):
    admits: NotRequired[list[Admission]]
    credential: NotRequired[str | None]
    region: str
    resourceGroup: str
    size: str
    subscription: str
    tier: str


type AzureImage = AzureImageId | AzureImageMarketplace


class AzureImageId(TypedDict):
    id: str


class AzureImageMarketplace(TypedDict):
    marketplace: AzureImageMarketplaceMarketplace


class AzureImageMarketplaceMarketplace(TypedDict):
    offer: str
    publisher: str
    sku: str
    version: str


class AzureLaunch(TypedDict):
    image: AzureImage
    networkInterface: NotRequired[str | None]
    security: NotRequired[AzureSecurity | None]


type AzureSecurity = Literal["standard", "trusted-launch"]


class AzureVirtualMachine(TypedDict):
    credential: NotRequired[str | None]
    launch: NotRequired[AzureLaunch | None]
    region: str
    resourceGroup: NotRequired[str | None]
    size: str
    subscription: str
    zone: NotRequired[str | None]


class AzureZone(TypedDict):
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    id: str
    mark: NotRequired[str | None]
    protect: NotRequired[bool]
    resourceGroup: str
    subscription: str


class Backend(TypedDict):
    apps: list[App]
    backend: str
    delivery: NotRequired[Delivery | None]
    environments: list[Environment]
    hosted: list[HostedService]
    local: Local
    network: NotRequired[Mesh | None]
    registries: dict[str, RegistryConnection]
    registry: NotRequired[str | None]
    schema: str
    secrets: SecretSources
    state: NotRequired[Store | None]
    telemetry: NotRequired[Telemetry | None]
    timeout: NotRequired[str | None]


class Backends(TypedDict):
    count: int
    database: str
    kind: str
    role: str | None
    state: str
    wait_event_type: str


class Backing(TypedDict):
    archive: str | None
    directory: str
    disk: str
    owner: str


class Backup(TypedDict):
    bytes: int | None
    createdAt: str | None
    id: str
    ready: bool


class BackupCreateBackups(TypedDict):
    archives: list[Archive]
    excluded: NotRequired[list[Exclusion]]
    failures: NotRequired[list[BackupCreateBackupsFailuresFailure]]
    unread: NotRequired[list[BackupCreateBackupsUnread]]


class BackupCreateBackupsFailuresFailure(TypedDict):
    reason: str
    subject: Subject


type BackupCreateBackupsUnread = BackupCreateBackupsUnreadField | BackupCreateBackupsUnreadUndescribed


class BackupCreateBackupsUnreadField(TypedDict):
    bytes: int
    field: str
    hold: Hold | None
    id: str
    subject: Subject
    version: NotRequired[str | None]


class BackupCreateBackupsUnreadUndescribed(TypedDict):
    id: str
    refusal: str
    subject: Subject
    version: NotRequired[str | None]


class BackupCreateInput(TypedDict):
    database: NotRequired[Database | None]
    environment: str
    resource: NotRequired[str | None]


class BackupForgetInput(TypedDict):
    environment: str
    id: str
    out: NotRequired[str | None]


class BackupListInput(TypedDict):
    database: NotRequired[Database | None]
    environment: str
    resource: NotRequired[str | None]
    versions: NotRequired[bool]


class BackupPruneInput(TypedDict):
    apply: NotRequired[bool]
    environment: str


class BackupRemoveInput(TypedDict):
    archive: NotRequired[str | None]
    database: NotRequired[str | None]
    environment: str
    instance: NotRequired[str | None]
    out: NotRequired[str | None]
    resource: NotRequired[str | None]


class BackupRestoreInput(TypedDict):
    archive: NotRequired[str | None]
    at: NotRequired[str | None]
    backup: NotRequired[str | None]
    database: NotRequired[str | None]
    environment: str
    instance: NotRequired[str | None]
    keep_until: NotRequired[str | None]
    out: NotRequired[str | None]
    resource: NotRequired[str | None]


class BackupSchedule(TypedDict):
    every: str
    keep: str
    within: NotRequired[str | None]


class BackupTestInput(TypedDict):
    archive: NotRequired[str | None]
    database: NotRequired[str | None]
    environment: NotRequired[str]
    instance: NotRequired[str | None]
    live: NotRequired[str | None]
    machine: NotRequired[str | None]
    resource: NotRequired[str | None]


class Backups(TypedDict):
    deletion: NotRequired[ArchiveDeletion | None]
    lock: NotRequired[str | None]
    schedule: NotRequired[BackupSchedule | None]
    store: Store


class Balance(TypedDict):
    amount: str
    billingCurrency: str
    name: str
    reported: str


type Base = BaseNode | BasePython | BaseDotnet | BaseRust


class BaseDotnet(TypedDict):
    dotnet: Package


class BaseNode(TypedDict):
    node: NodePackage


class BasePython(TypedDict):
    python: Package


class BaseRust(TypedDict):
    rust: Crate


type Batch = BatchMetrics | BatchLogs | BatchTraces


class BatchLogs(TypedDict):
    data: JsonValue
    signal: Literal["logs"]


class BatchMetrics(TypedDict):
    data: JsonValue
    signal: Literal["metrics"]


class BatchTraces(TypedDict):
    data: JsonValue
    signal: Literal["traces"]


class Billing(TypedDict):
    accounts: list[Account]
    dates: RangeOfString
    unread: list[str]


BillingPeriod = TypedDict("BillingPeriod", {
    "from": "str",
    "until": "str",
})


type BillingScope = BillingScopeAws | BillingScopeAzure | BillingScopeDigitalocean | BillingScopeGoogle | BillingScopeHostinger


class BillingScopeAws(TypedDict):
    credential: str | None
    provider: Literal["aws"]
    region: str


class BillingScopeAzure(TypedDict):
    credential: str | None
    provider: Literal["azure"]
    subscription: str


class BillingScopeDigitalocean(TypedDict):
    credential: str | None
    provider: Literal["digitalocean"]


class BillingScopeGoogle(TypedDict):
    credential: str | None
    export: str | None
    project: str
    provider: Literal["google"]


class BillingScopeHostinger(TypedDict):
    credential: str | None
    provider: Literal["hostinger"]


type Binary = BinaryFile | Literal["present"]


class BinaryFile(TypedDict):
    file: str


class BootDisk(TypedDict):
    kind: NotRequired[DiskKind | None]
    size: str


type Bound = BoundAbsent | BoundAbove | BoundBelow


class BoundAbove(TypedDict):
    above: BoundAboveAbove


class BoundAboveAbove(TypedDict):
    fresh_for: Duration
    limit: float


type BoundAbsent = Literal["absent"]


class BoundBelow(TypedDict):
    below: BoundBelowBelow


class BoundBelowBelow(TypedDict):
    fresh_for: Duration
    limit: float


class Bucket(TypedDict):
    aliases: NotRequired[list[str]]
    expire: NotRequired[str | None]
    lock: bool
    name: NotRequired[str | None]
    origins: list[str]
    protect: NotRequired[bool]
    public: bool


class BucketEvidence(TypedDict):
    encryption: list[str] | None
    expirationDays: list[int] | None
    name: str
    objectLock: Lock | None
    offering: HostedService
    origins: list[str] | None
    public: bool | None
    publicAccessBlock: PublicAccess | None
    standing: Standing
    unresolved: list[str]
    versioning: str | None


class BucketRestore(TypedDict):
    archive: list[int]
    bucket: str
    conditions: RestoreConditions
    operations: dict[str, BucketRestoreOperationsOperation]


type BucketRestoreOperationsOperation = BucketRestoreOperationsOperationAdd | BucketRestoreOperationsOperationReplace | BucketRestoreOperationsOperationRemove


class BucketRestoreOperationsOperationAdd(TypedDict):
    add: BucketRestoreOperationsOperationAddAdd


class BucketRestoreOperationsOperationAddAdd(TypedDict):
    version: str | None


class BucketRestoreOperationsOperationRemove(TypedDict):
    remove: BucketRestoreOperationsOperationReplaceReplaceCurrentRevision


class BucketRestoreOperationsOperationReplace(TypedDict):
    replace: BucketRestoreOperationsOperationReplaceReplace


class BucketRestoreOperationsOperationReplaceReplace(TypedDict):
    current: BucketRestoreOperationsOperationReplaceReplaceCurrentRevision
    version: str | None


class BucketRestoreOperationsOperationReplaceReplaceCurrentRevision(TypedDict):
    etag: str
    modified: list[int] | None
    properties: list[int]
    version: str | None


type BucketStore = Literal["aws", "backblaze", "cloudflare", "digitalocean", "rustfs", "seaweedfs", "s3Compatible"]


class BuildImages(TypedDict):
    builder: str
    runtime: str


class BurnRate(TypedDict):
    budget: float
    long: str
    name: str
    severity: Severity
    short: str


class BurnRateRule(TypedDict):
    budget: float
    long: Duration
    name: str
    short: Duration


class BurnRateState(TypedDict):
    burn_rate: float
    firing: bool | None
    limit: float
    long: BurnRateStateLongAvailability
    rule: BurnRateRule
    short: BurnRateStateLongAvailability


class BurnRateStateLongAvailability(TypedDict):
    available: int
    failed: int
    unobserved: int


class Capacity(TypedDict):
    nodes: int | None
    size: str
    storageBytes: int | None


class CapturedStream(TypedDict):
    omittedBytes: int
    value: CapturedText


type CapturedText = str | CapturedTextEnds


class CapturedTextEnds(TypedDict):
    first: str
    last: str


class Change(TypedDict):
    action: Action
    address: str
    after: list[str]
    basis: str | None
    cost: list[Charge] | None
    data: DataEffect
    dependencies: list[str]
    inputs: dict[str, Input]
    interruption: Interruption
    observed: JsonValue
    outputs: dict[str, Output]
    partOf: str | None
    protected: bool
    reason: Reason
    recorded: bool
    scope: str | None
    within: str | None
    work: JsonValue


class Charge(TypedDict):
    amount: str
    currency: str
    per: str | None


type ChargeCategory = Literal["Usage", "Purchase", "Tax", "Credit", "Adjustment"]


class Check(TypedDict):
    certificate_expires: str | None
    elapsed: Duration
    endpoint: str
    failure: CheckFailure | None
    method: str | None
    peer: str | None
    probe: ProbeIdentity
    started: str
    status: int | None


class CheckFailure(TypedDict):
    kind: str
    message: str


class Checkout(TypedDict):
    disk: OsString | None
    docker: CheckoutDocker | None
    folder: OsString
    guest: LocalDocker | None


class CheckoutDocker(TypedDict):
    daemon: str
    socket: str


class Checkpoints(TypedDict):
    requested: int
    reset: str | None
    scheduled: int


class Checksums(TypedDict):
    databases: list[str]
    failures: int
    last_failure: str | None


class Choice(TypedDict):
    on: dict[str, int]
    passed: dict[str, Passed]


class ClaimRemoval(TypedDict):
    addresses: list[str]
    environment: str
    removed: list[InspectionHoldersHolder]


class CloudflareTunnel(TypedDict):
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    cache: bool
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    mark: NotRequired[str | None]
    protect: NotRequired[bool]


class CloudflareZone(TypedDict):
    account: NotRequired[str | None]
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    id: str
    mark: NotRequired[str | None]
    protect: NotRequired[bool]


class Collection(TypedDict):
    every: str
    retention: SignalRetention
    store: NotRequired[ObservationStore | None]


class Committed(TypedDict):
    apps: dict[str, str]
    at: str
    basis: NotRequired[dict[str, str]]
    covers: list[str]
    release: DeploymentIdentity


class ConfigInput(TypedDict):
    pass


class Configuration(TypedDict):
    instance: str
    machines: list[str]
    major: int
    origin: Origin
    provider: HostedService
    resource: str


type ConflictResolution = Literal["requeue", "discard"]


class ConflictingMessage(TypedDict):
    conflicted_at: str
    id: str
    key: str | None
    payload: JsonValue
    queue: str
    refusal: str | None
    sent_at: str
    signal: str | None


class ConnectInput(TypedDict):
    command: NotRequired[list[str]]
    environment: NotRequired[str]
    name: str
    stdin: NotRequired[str | None]


class Container(TypedDict):
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    command: NotRequired[list[str] | None]
    cpus: NotRequired[float | None]
    env: dict[str, ProgramValue]
    existing: NotRequired[str | None]
    id: str
    image: str
    keep: Lifecycle
    keepRunning: NotRequired[bool]
    lifetime: Lifetime
    logs: Logs
    mark: NotRequired[str | None]
    memory: NotRequired[str | None]
    mounts: NotRequired[dict[str, str]]
    port: NotRequired[int | None]
    protect: NotRequired[bool]
    run: Run
    timeout: NotRequired[str | None]


type ContainerSample = ContainerSamplePostgres | ContainerSampleRedis | ContainerSampleBase


class ContainerSampleBase(TypedDict):
    application: NotRequired[str | None]
    container: ReadingOfContainerState
    instance: NotRequired[str | None]
    name: str | None
    observed: str
    pooler: NotRequired[PoolerSample | None]
    release: NotRequired[str | None]
    sample: ReadingOfNullableMeasurements
    sizes: NotRequired[DatabaseSizes | None]


class ContainerSamplePostgres(TypedDict):
    application: NotRequired[str | None]
    container: ReadingOfContainerState
    instance: NotRequired[str | None]
    name: str | None
    observed: str
    pooler: NotRequired[PoolerSample | None]
    postgres: ServerSample
    release: NotRequired[str | None]
    sample: ReadingOfNullableMeasurements
    sizes: NotRequired[DatabaseSizes | None]


class ContainerSampleRedis(TypedDict):
    application: NotRequired[str | None]
    container: ReadingOfContainerState
    instance: NotRequired[str | None]
    name: str | None
    observed: str
    pooler: NotRequired[PoolerSample | None]
    redis: ContainerSampleRedisRedisServerSample
    release: NotRequired[str | None]
    sample: ReadingOfNullableMeasurements
    sizes: NotRequired[DatabaseSizes | None]


class ContainerSampleRedisRedisServerSample(TypedDict):
    databases: dict[str, dict[str, int]]
    info: dict[str, str]
    time: str


class ContainerSamples(TypedDict):
    containers: dict[str, ContainerSample]
    failures: list[SampleFailure]
    observed: str
    project: str
    unstarted: list[str]


class ContainerState(TypedDict):
    cpu_limit: float | None
    exit_code: int | None
    failing_streak: int | None
    finished: str | None
    health: str | None
    memory_limit_bytes: int | None
    network_mode: str | None
    oom_killed: bool | None
    restarts: int | None
    start_error: str | None
    started: str | None
    status: str
    task_limit: int | None
    time: str


class ControllerInstallInput(TypedDict):
    cpus: NotRequired[int | None]
    credentials: NotRequired[str | None]
    environment: str
    files: NotRequired[int | None]
    machine: str
    memory: NotRequired[str | None]
    workspace: NotRequired[str | None]


class ControllerRemoveInput(TypedDict):
    environment: str
    machine: str


class ControllerStatusInput(TypedDict):
    environment: str


class ControllerUpdateInput(TypedDict):
    environment: str


class Cores(TypedDict):
    since: str
    system: float | None
    total: float
    user: float | None


class CostInput(TypedDict):
    billed: NotRequired[BillingPeriod | None]
    environment: str


class CostReport(TypedDict):
    at: str
    backend: str
    billing: Billing | None
    databases: list[Quote]
    disks: list[CostReportDisksQuote]
    environment: str
    existing: list[str]
    machines: list[CostReportMachinesQuote]
    unpriced: list[str]
    unrecorded: list[str]


class CostReportDisksQuote(TypedDict):
    account: str | None
    evidence: ReadingOfPrice
    product: str
    resources: list[str]


class CostReportMachinesQuote(TypedDict):
    account: str | None
    evidence: ReadingOfOffering
    product: str
    resources: list[str]


class Coverage(TypedDict):
    databases: list[Database]
    excluded: list[Exclusion]
    resources: list[str]


class Crate(TypedDict):
    bin: NotRequired[str | None]
    build: NotRequired[list[str] | None]
    cache: list[str]
    env: dict[str, str]
    images: NotRequired[BuildImages | None]
    packages: NotRequired[SystemPackages | None]
    path: str
    secrets: list[str]


class Daemon(TypedDict):
    adopt: NotRequired[str | None]
    after: list[str]
    aliases: NotRequired[list[str]]
    binary: Binary
    command: list[str]
    cwd: NotRequired[str | None]
    env: dict[str, ProgramValue]
    existing: NotRequired[str | None]
    id: str
    keep: Supervision
    limits: Limits
    logs: NotRequired[Logs | None]
    mark: NotRequired[str | None]
    protect: NotRequired[bool]
    schedule: NotRequired[Schedule | None]
    scope: DaemonScope
    timeout: NotRequired[str | None]
    user: NotRequired[str | None]


type DaemonAction = Literal["status", "restart"]


class DaemonRestartInput(TypedDict):
    environment: NotRequired[str]
    machine: NotRequired[str | None]
    name: str


class DaemonRestartReport(TypedDict):
    action: DaemonAction
    environment: str
    instances: list[Installation]
    machine: str | None
    name: str


type DaemonScope = Literal["user", "system"]


class DaemonStatusInput(TypedDict):
    environment: NotRequired[str]
    machine: NotRequired[str | None]
    name: str


type Data = DataVolume | DataBucket


class DataBucket(TypedDict):
    bucket: DataBucketBucket


class DataBucketBucket(TypedDict):
    instance: str
    name: str
    owner: str
    writable: bool


type DataEffect = Literal["none", "retained", "copied", "rewritten", "deleted", "unknown"]


class DataRestoration(TypedDict):
    archive: Archive
    backend: str
    bucket: BucketRestore | None
    environment: str
    id: str
    interveningArchives: NotRequired[list[Preservation]]
    keepUntil: str
    machine: str
    recovery: NotRequired[str | None]
    store: Store
    target: Data
    volume: Retained | None


class DataRestored(TypedDict):
    archive: Archive
    backend: str
    bucket: BucketRestore | None
    environment: str
    formerArchive: str
    id: str
    interveningArchives: NotRequired[list[Preservation]]
    keepUntil: str
    machine: str
    recovery: NotRequired[str | None]
    store: Store
    target: Data
    volume: Retained | None


class DataVolume(TypedDict):
    volume: str


class Database(TypedDict):
    instance: str
    name: str


class DatabaseActivity(TypedDict):
    blocks_hit: int
    blocks_read: int
    commits: int
    deadlocks: int
    multixact_age: int
    nears_wraparound: bool
    reset: str | None
    rollbacks: int
    temp_bytes: int
    transaction_age: int


class DatabaseReport[T](TypedDict):
    database: Database
    result: T


class DatabaseSizes(TypedDict):
    databases: dict[str, int]
    time: str


class DeadLetter(TypedDict):
    attempt: int
    cause: DeadLetterCause
    enqueued: str
    failure: NotRequired[str | None]
    finished: str
    headers: dict[str, str]
    id: str
    key: NotRequired[str | None]
    payload: JsonValue
    pending_effects: NotRequired[list[PendingEffect]]
    released_at: NotRequired[str | None]
    stream: NotRequired[StreamOrigin | None]


type DeadLetterCause = Literal["cancelled", "failed", "attempts", "diverged"]


class Decision(TypedDict):
    address: str
    environment: str
    object: str | None
    pending: str | None
    request: str


type DefaultAlert = Literal["route-unreachable", "backup-late", "certificate-expiring", "disk-full", "dead-job", "relay-stuck", "restart-loop", "database-unreachable", "rehearsal-late", "drift"]


Delivery = TypedDict("Delivery", {
    "github.delivery": "GithubDelivery",
})


class DeliveryInput(TypedDict):
    action: NotRequired[DeliveryInputAction | None]
    settings: NotRequired[Settings]


type DeliveryInputAction = DeliveryInputActionName | DeliveryInputActionPreview | DeliveryInputActionPipeline


type DeliveryInputActionName = Literal["plan", "promote", "drift", "report"]


class DeliveryInputActionPipeline(TypedDict):
    pipeline: DeliveryInputActionPipelinePipeline


class DeliveryInputActionPipelinePipeline(TypedDict):
    engineRepository: NotRequired[str | None]
    engineRun: NotRequired[int | None]
    engineVersion: NotRequired[str | None]
    noDefinition: NotRequired[bool]
    runner: NotRequired[str | None]
    schedule: NotRequired[str | None]


class DeliveryInputActionPreview(TypedDict):
    preview: DeliveryInputActionPreviewPreview


class DeliveryInputActionPreviewPreview(TypedDict):
    number: int


type DeliveryReport = DeliveryReportWorkflow | DeliveryReportPlan | DeliveryReportPreview | DeliveryReportDrift | DeliveryReportApplied | DeliveryReportPartialPlan | DeliveryReportRemoved


class DeliveryReportApplied(TypedDict):
    kind: Literal["applied"]
    value: Applied


class DeliveryReportDrift(TypedDict):
    kind: Literal["drift"]
    value: Report


class DeliveryReportPartialPlan(TypedDict):
    kind: Literal["partialPlan"]
    value: Plan


class DeliveryReportPlan(TypedDict):
    kind: Literal["plan"]
    value: Plan


class DeliveryReportPreview(TypedDict):
    kind: Literal["preview"]
    value: Summary


class DeliveryReportRemoved(TypedDict):
    kind: Literal["removed"]
    value: ApplyReportRemovedApplied


class DeliveryReportWorkflow(TypedDict):
    kind: Literal["workflow"]
    value: Pipeline


class DeliveryStatus(TypedDict):
    accepted: str | None
    attempts: int
    completedParts: int
    delivery: str
    endpointId: str
    failure: str | None
    firing: bool
    occurrence: str
    provider: str | None
    receiver: str
    refused: str | None
    retryAt: str | None
    suppressed: str | None
    uncertain: bool
    uncertainPart: int | None


class Demand(TypedDict):
    containers: int
    cpus: float
    daemons: int
    gpus: int
    memoryBytes: int
    replicas: int
    services: int
    unspecifiedCpu: int
    unspecifiedMemory: int


class Deployment(TypedDict):
    ended: str | None
    revision: Revision
    signals: list[StoredSignal]


class DeploymentIdentity(TypedDict):
    fingerprint: str
    publication: NotRequired[str | None]
    restores: NotRequired[str | None]
    reviewed: NotRequired[ReviewedRelease | None]
    revision: Revision
    source: NotRequired[str | None]


class DestroyInput(TypedDict):
    delete: NotRequired[list[str]]
    environment: str
    out: NotRequired[str | None]
    workloads: NotRequired[bool]


type DestroyReport = DestroyReportReceipt | DestroyReportPlan | DestroyReportRemoved


class DestroyReportPlan(TypedDict):
    kind: Literal["plan"]
    value: Retirement


class DestroyReportReceipt(TypedDict):
    kind: Literal["receipt"]
    value: RunHandle


class DestroyReportRemoved(TypedDict):
    kind: Literal["removed"]
    value: ApplyReportRemovedApplied


class Diagnostic(TypedDict):
    message: str
    position: Position | None
    related: list[Position]


class Difference(TypedDict):
    address: str
    fields: list[Field]
    subject: NotRequired[str | None]


class DigitaloceanDroplet(TypedDict):
    credential: NotRequired[str | None]
    launch: NotRequired[DigitaloceanLaunch | None]
    region: NotRequired[str | None]
    size: str


class DigitaloceanLaunch(TypedDict):
    image: str
    ipv6: bool
    subnet: NotRequired[str | None]
    vpc: NotRequired[str | None]


class DigitaloceanPostgres(TypedDict):
    admits: NotRequired[list[Admission]]
    credential: NotRequired[str | None]
    region: str
    size: str


class DigitaloceanZone(TypedDict):
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    id: str
    mark: NotRequired[str | None]
    protect: NotRequired[bool]


class DirectSender(TypedDict):
    replicas: int
    role: str


class Disk(TypedDict):
    attached: list[Attachment]
    bytes: int | None
    kind: NotRequired[DiskKind | None]


class DiskActivity(TypedDict):
    number: NotRequired[str | None]
    readBytes: int
    reads: int | None
    writes: int | None
    writtenBytes: int


type DiskFilesystem = Literal["ext4", "xfs"]


class DiskKind(TypedDict):
    iops: NotRequired[int | None]
    name: str
    throughput: NotRequired[int | None]


type DiskPlacement = DiskPlacementResourceGroup | DiskPlacementStoragePool


class DiskPlacementResourceGroup(TypedDict):
    resourceGroup: str


class DiskPlacementStoragePool(TypedDict):
    storagePool: str


type DiskRetention = Literal["retain", "delete"]


type DiskSlot = DiskSlotDevice | DiskSlotLun


class DiskSlotDevice(TypedDict):
    device: str


class DiskSlotLun(TypedDict):
    lun: int


class DiskSnapshot(TypedDict):
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    id: str
    mark: NotRequired[str | None]
    protect: NotRequired[bool]
    source: SnapshotSource


class Distribution(TypedDict):
    id: str | None
    name: str | None
    version: str | None


class Docker(TypedDict):
    architecture: str
    containers: ReadingOfMapOfContainer
    cpus: int | None
    filesystem: ReadingOfFilesystem
    id: str | None
    memoryBytes: int | None
    missingRegistries: ReadingOfSetOfString
    name: str | None
    usage: NotRequired[ReadingOfUsage | None]
    version: str | None
    warnings: NotRequired[list[str]]


type DockerStanding = DockerStandingName | DockerStandingHolding


class DockerStandingHolding(TypedDict):
    holding: list[str]


type DockerStandingName = Literal["absent", "found", "removed"]


class Dockerfile(TypedDict):
    context: NotRequired[str | None]
    env: dict[str, str]
    path: str
    secrets: list[str]
    target: NotRequired[str | None]


class DrainingWorker(TypedDict):
    cancellations: int
    group: str | None
    handling: list[str]
    handling_remaining: str
    id: str
    leasing: bool
    process: int
    queue: str
    settling: list[str]
    shutdown_remaining: str
    version: str | None


class DriftInput(TypedDict):
    environment: str


class Duration(TypedDict):
    nanos: int
    secs: int


Edge = TypedDict("Edge", {
    "cloudflare.tunnel": "CloudflareTunnel",
})


type Effect = EffectUnits | EffectContainer | EffectNetwork | EffectMachine | EffectHost | EffectRecords | EffectObject | EffectOrder | EffectStorage | EffectAbandoned


class EffectAbandoned(TypedDict):
    abandoned: str


class EffectContainer(TypedDict):
    container: EffectContainerContainer


class EffectContainerContainer(TypedDict):
    before: list[str]
    owner: str | None
    stage: Stage
    status: str | None
    volumes: list[str]


class EffectHost(TypedDict):
    host: EffectHostHost


class EffectHostHost(TypedDict):
    emptying: Emptying
    firewall: bool
    sysctls: bool


class EffectMachine(TypedDict):
    machine: ProviderImpact


class EffectNetwork(TypedDict):
    network: EffectNetworkNetwork


class EffectNetworkNetwork(TypedDict):
    before: list[str]


class EffectObject(TypedDict):
    object: str | None


class EffectOrder(TypedDict):
    order: EffectOrderOrder


class EffectOrderOrder(TypedDict):
    found: str | None
    machine: ProviderImpact | None
    object: Recorded


class EffectRecords(TypedDict):
    records: list[RecordSetFields]


class EffectStorage(TypedDict):
    storage: EffectStorageStorage


class EffectStorageStorage(TypedDict):
    data: list[str]
    volumes: list[list[MountPoint | Retained]]


type EffectUnits = Literal["units"]


class Emptying(TypedDict):
    docker: DockerStanding
    paths: list[str]
    units: list[str]


class Endpoint(TypedDict):
    host: str
    port: int
    private: bool | None
    role: Role
    tls: bool | None


class EndpointSample(TypedDict):
    endpoint: str
    identity: ServiceIdentity
    observed: str
    outcome: ReadingOfBatch
    refused: NotRequired[list[str]]
    target: str


type Enforcement = Literal["supported", "requested", "unsupported"]


class Environment(TypedDict):
    addresses: list[ReservedAddress]
    alerts: list[Alert]
    apps: NotRequired[list[str] | None]
    backup: NotRequired[Backups | None]
    billingExports: dict[str, str]
    collection: NotRequired[Collection | None]
    containers: list[Container]
    daemons: list[EnvironmentDaemonsDaemon]
    disks: list[EnvironmentDisksDisk]
    hosted: list[HostedService]
    id: str
    images: list[MachineImage]
    ingress: NotRequired[Ingress | None]
    instances: list[Instance]
    label: NotRequired[str | None]
    machines: list[EnvironmentMachinesMachine]
    maintenance: NotRequired[Maintenance | None]
    monitoring: NotRequired[Monitoring | None]
    networks: list[Vpc]
    objectives: list[Objective]
    operators: NotRequired[list[IpNet]]
    overrides: list[Override]
    place: list[Place]
    postgres: dict[str, SettingValue]
    prometheus: list[Scrape]
    receivers: list[AlertReceiver]
    registry: NotRequired[str | None]
    retireMachines: list[RetireMachine]
    routes: list[EnvironmentRoutesRoute]
    secrets: SecretSources
    selfHosted: list[SelfHostedService]
    snapshots: list[DiskSnapshot]
    telemetry: NotRequired[Telemetry | None]
    volumes: list[EnvironmentVolumesVolume]
    zone: NotRequired[HostnameZone | None]


class EnvironmentDaemonsDaemon(TypedDict):
    adopt: NotRequired[str | None]
    after: list[str]
    aliases: NotRequired[list[str]]
    binary: Binary
    command: list[str]
    cwd: NotRequired[str | None]
    env: dict[str, ProgramValue]
    existing: NotRequired[str | None]
    id: str
    keep: EnvironmentDaemonsDaemonKeepSupervision
    limits: Limits
    logs: NotRequired[Logs | None]
    mark: NotRequired[str | None]
    protect: NotRequired[bool]
    schedule: NotRequired[Schedule | None]
    scope: DaemonScope | None
    timeout: NotRequired[str | None]
    user: NotRequired[str | None]


class EnvironmentDaemonsDaemonKeepSupervision(TypedDict):
    attempts: Attempts
    ready: NotRequired[Readiness | None]
    restart: Restart | None
    start: Start | None
    stop: Stop


class EnvironmentDisksDisk(TypedDict):
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    credential: NotRequired[str | None]
    detached: bool
    existing: NotRequired[str | None]
    filesystem: NotRequired[DiskFilesystem | None]
    id: str
    kind: NotRequired[DiskKind | None]
    mark: NotRequired[str | None]
    on: str
    placement: NotRequired[DiskPlacement | None]
    protect: NotRequired[bool]
    size: NotRequired[str | None]
    slot: NotRequired[DiskSlot | None]
    snapshot: NotRequired[str | None]


class EnvironmentMachinesMachine(TypedDict):
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    boot: NotRequired[BootDisk | None]
    capacity: EnvironmentMachinesMachineCapacity
    connection: MachineConnection
    existing: NotRequired[str | None]
    id: str
    mark: NotRequired[str | None]
    protect: NotRequired[bool]
    upkeep: NotRequired[Upkeep]


type EnvironmentMachinesMachineCapacity = EnvironmentMachinesMachineCapacitySsh | EnvironmentMachinesMachineCapacityDigitaloceanDroplet | EnvironmentMachinesMachineCapacityAwsEc2 | EnvironmentMachinesMachineCapacityAzureVirtualMachine | EnvironmentMachinesMachineCapacityGoogleCompute | EnvironmentMachinesMachineCapacityHostingerVps | EnvironmentMachinesMachineCapacityIncusMachine


EnvironmentMachinesMachineCapacityAwsEc2 = TypedDict("EnvironmentMachinesMachineCapacityAwsEc2", {
    "aws.ec2": "AwsEc2",
})


EnvironmentMachinesMachineCapacityAzureVirtualMachine = TypedDict("EnvironmentMachinesMachineCapacityAzureVirtualMachine", {
    "azure.virtualMachine": "AzureVirtualMachine",
})


EnvironmentMachinesMachineCapacityDigitaloceanDroplet = TypedDict("EnvironmentMachinesMachineCapacityDigitaloceanDroplet", {
    "digitalocean.droplet": "DigitaloceanDroplet",
})


EnvironmentMachinesMachineCapacityGoogleCompute = TypedDict("EnvironmentMachinesMachineCapacityGoogleCompute", {
    "google.compute": "GoogleCompute",
})


EnvironmentMachinesMachineCapacityHostingerVps = TypedDict("EnvironmentMachinesMachineCapacityHostingerVps", {
    "hostinger.vps": "HostingerVps",
})


EnvironmentMachinesMachineCapacityIncusMachine = TypedDict("EnvironmentMachinesMachineCapacityIncusMachine", {
    "incus.machine": "IncusMachine",
})


class EnvironmentMachinesMachineCapacitySsh(TypedDict):
    ssh: Ssh


class EnvironmentRoutesRoute(TypedDict):
    aliases: NotRequired[list[str]]
    edge: NotRequired[Edge | None]
    path: NotRequired[str | None]
    protect: NotRequired[bool]
    subdomain: NotRequired[str | None]
    target: EnvironmentRoutesRouteTarget
    timeout: NotRequired[str | None]
    visibility: Visibility
    zone: NotRequired[HostnameZone | None]


type EnvironmentRoutesRouteTarget = str


type EnvironmentRoutesRouteTargetIdentity = Literal["identity"]


class EnvironmentVolumesVolume(TypedDict):
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    disk: NotRequired[str | None]
    existing: NotRequired[str | None]
    id: str
    mark: NotRequired[str | None]
    protect: NotRequired[bool]


class ErrorGroup(TypedDict):
    deployment: NotRequired[str | None]
    environment: str | None
    file: str | None
    first: str
    first_deployment: str | None
    frame: str | None
    function: str | None
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    kind: str | None
    last: str
    latest_batch: int
    latest_trace: str | None
    log_records: int
    message: str | None
    name: str | None
    namespace: str | None
    resource: dict[str, JsonValue]
    service: str | None
    severity: int | None
    span_events: int
    version: NotRequired[str | None]


class Exclusion(TypedDict):
    instance: str
    reason: ExclusionReason
    resource: str


type ExclusionReason = Literal["hosted-postgres", "object-storage", "retained-service", "retained-volume", "occupied"]


class ExecInput(TypedDict):
    app: str
    command: list[str]
    stdin: NotRequired[str | None]


class Execution(TypedDict):
    exitCode: int | None
    interruption: ExecutionInterruption | None
    signal: int | None
    stderr: CapturedStream
    stdout: CapturedStream


type ExecutionInterruption = Literal["cancelled", "deadline", "signal"]


type ExitStatus = ExitStatusExited | ExitStatusSignalled


class ExitStatusExited(TypedDict):
    exited: int


class ExitStatusSignalled(TypedDict):
    signalled: int


class Expired(TypedDict):
    id: str
    name: str
    service: str
    version: NotRequired[str | None]


class Export(TypedDict):
    accepted: int
    failures: list[ExportFailure]
    pending: int
    refused: list[RefusedBatch]
    warnings: list[str]


class ExportFailure(TypedDict):
    error: str
    signal: TelemetrySignal


class Exposure(TypedDict):
    machine: str
    private: list[str]
    public: list[str]


type Extension = str | ExtensionVersion


class ExtensionChange(TypedDict):
    dependency: bool
    installed: str | None
    name: str
    version: str


class ExtensionIndex(TypedDict):
    bytes: int
    extensions: list[str]
    is_outdated: bool
    name: str


class ExtensionVersion(TypedDict):
    name: str
    version: str


_Failure = TypedDict("_Failure", {
    "class": "FailureClass",
})


class Failure[T](_Failure):
    cancelled: bool
    diagnostics: list[Diagnostic]
    message: str
    next: SuggestedCall | None
    partial: NotRequired[T | None]
    run: NotRequired[RunHandle | None]


type FailureClass = Literal["unavailable", "retry", "refused", "forbidden", "defect"]


class Field(TypedDict):
    declared: Reading
    field: str
    observed: Reading
    recorded: Reading


Files = TypedDict("Files", {
    "folder": "str",
    "from": "NotRequired[Base | None]",
})


class Filesystem(TypedDict):
    availableBytes: int
    capacityBytes: int
    device: str
    freeBytes: int
    freeInodes: int
    kind: str
    mount: str
    readOnly: bool
    totalInodes: int


class Firewall(TypedDict):
    blocked: list[list[IngressRule | str]]
    ingress: list[IngressRule]
    subnets: list[IpNet] | None
    undecoded: list[str]
    unmanaged: list[IngressRule]


type ForgetReport = ForgetReportReceipt | ForgetReportPlan | ForgetReportFormerDataRemoved


class ForgetReportFormerDataRemoved(TypedDict):
    kind: Literal["formerDataRemoved"]
    value: Forgotten


class ForgetReportPlan(TypedDict):
    kind: Literal["plan"]
    value: FormerData


class ForgetReportReceipt(TypedDict):
    kind: Literal["receipt"]
    value: RunHandle


class Forgotten(TypedDict):
    environment: str
    id: str
    removed: list[RetainedDatabase]


class FormerData(TypedDict):
    backend: str
    environment: str
    id: str
    keepUntil: str
    resources: NotRequired[list[DataRestoration]]
    restores: list[Restoring]
    retained: list[RetainedDatabase]
    scope: RestoreScope
    store: Store


class GenerateInput(TypedDict):
    pass


class GithubDelivery(TypedDict):
    branch: NotRequired[str | None]
    drift: NotRequired[str | None]
    engine: NotRequired[GithubEngineRelease | None]
    preview: NotRequired[GithubPreviewPolicy | None]
    production: str
    repository: NotRequired[str | None]
    runner: NotRequired[str | None]


class GithubEngineRelease(TypedDict):
    repository: str
    run: NotRequired[int | None]
    version: str


class GithubPreviewPolicy(TypedDict):
    applicationSecrets: NotRequired[SecretSource | None]
    environment: str
    lifetime: str


type Goal = Literal["running", "domains", "machines"]


class GoogleCloudSql(TypedDict):
    admits: NotRequired[list[Admission]]
    credential: NotRequired[str | None]
    project: str
    region: str
    tier: str


class GoogleCompute(TypedDict):
    credential: NotRequired[str | None]
    launch: NotRequired[GoogleLaunch | None]
    machineType: str
    project: str
    zone: str


class GoogleLaunch(TypedDict):
    externalIp: bool
    image: str
    network: NotRequired[str | None]
    subnetwork: NotRequired[str | None]


class GoogleZone(TypedDict):
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    credential: NotRequired[str | None]
    existing: NotRequired[str | None]
    id: str
    mark: NotRequired[str | None]
    project: str
    protect: NotRequired[bool]


type GroupChange = Literal["applied", "absent", "busy", "held_dead_letters"]


class GroupStatistics(TypedDict):
    blocked: bool
    dead: int
    dropped: int
    lag: int
    leased: int
    name: str
    oldest_unfinished: int | None
    paused: bool
    position: int
    stream: str


class Heartbeat(TypedDict):
    endpoint: str
    every: str


class History(TypedDict):
    alerts: list[Occurrence]
    deliveries: list[DeliveryStatus]
    silences: list[Silence]


type Hold = HoldIndefinite | HoldUntil


type HoldIndefinite = Literal["indefinite"]


class HoldUntil(TypedDict):
    until: str


type Holder = HolderName | HolderAnother | HolderOther


class HolderAnother(TypedDict):
    another: str


type HolderName = Literal["project", "nobody", "unrecorded"]


class HolderOther(TypedDict):
    other: str


type Holdings = HoldingsCompute | HoldingsNetworks | HoldingsDatabases | HoldingsZones


class HoldingsCompute(TypedDict):
    account: NotRequired[str | None]
    compute: Inventory
    location: Location
    provider: Provider


class HoldingsDatabases(TypedDict):
    account: NotRequired[str | None]
    databases: HoldingsDatabasesDatabasesSurvey
    location: Location
    provider: Provider


class HoldingsDatabasesDatabasesSurvey(TypedDict):
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]
    managed: list[str]
    resources: list[HoldingsDatabasesDatabasesSurveyResourcesSurveyed]


class HoldingsDatabasesDatabasesSurveyResourcesSurveyed(TypedDict):
    declared: NotRequired[list[list[str | Standing]]]
    failure: NotRequired[str | None]
    holder: Holder
    identity: Identity
    location: Location
    name: NotRequired[str | None]
    observed: Server
    owner: NotRequired[Owner | None]
    ready: bool
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class HoldingsNetworks(TypedDict):
    account: NotRequired[str | None]
    location: Location
    networks: HoldingsNetworksNetworks
    provider: Provider


class HoldingsNetworksNetworks(TypedDict):
    networks: HoldingsNetworksNetworksNetworksSurvey
    subnets: HoldingsNetworksNetworksSubnetsSurvey


class HoldingsNetworksNetworksNetworksSurvey(TypedDict):
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]
    managed: list[str]
    resources: list[HoldingsNetworksNetworksNetworksSurveyResourcesSurveyed]


class HoldingsNetworksNetworksNetworksSurveyResourcesSurveyed(TypedDict):
    declared: NotRequired[list[list[str | Standing]]]
    failure: NotRequired[str | None]
    holder: Holder
    identity: Identity
    location: Location
    name: NotRequired[str | None]
    observed: NetworkObservedItem2ObservationObservedResourceNetworkNetwork
    owner: NotRequired[Owner | None]
    ready: bool
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class HoldingsNetworksNetworksSubnetsSurvey(TypedDict):
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]
    managed: list[str]
    resources: list[HoldingsNetworksNetworksSubnetsSurveyResourcesSurveyed]


class HoldingsNetworksNetworksSubnetsSurveyResourcesSurveyed(TypedDict):
    declared: NotRequired[list[list[str | Standing]]]
    failure: NotRequired[str | None]
    holder: Holder
    identity: Identity
    location: Location
    name: NotRequired[str | None]
    observed: Subnet
    owner: NotRequired[Owner | None]
    ready: bool
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class HoldingsZones(TypedDict):
    account: NotRequired[str | None]
    location: Location
    provider: Provider
    zones: HoldingsZonesZonesSurvey


class HoldingsZonesZonesSurvey(TypedDict):
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]
    managed: list[str]
    resources: list[HoldingsZonesZonesSurveyResourcesSurveyed]


class HoldingsZonesZonesSurveyResourcesSurveyed(TypedDict):
    declared: NotRequired[list[list[str | Standing]]]
    failure: NotRequired[str | None]
    holder: Holder
    identity: Identity
    location: Location
    name: NotRequired[str | None]
    observed: Zone
    owner: NotRequired[Owner | None]
    ready: bool
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class HostFile(TypedDict):
    content: str
    mode: int


type HostIdentity = HostIdentityHostKey | HostIdentityHostAuthority


class HostIdentityHostAuthority(TypedDict):
    hostAuthority: str


class HostIdentityHostKey(TypedDict):
    hostKey: str


class HostResources(TypedDict):
    architecture: str
    cpuThreads: int
    gpus: int | None
    memoryBytes: int
    observed: str
    usedMemoryBytes: int


class HostSample(TypedDict):
    activity: Activity
    architecture: str
    bootId: ReadingOfUuid
    cpus: ReadingOfNonZeroU32
    distribution: ReadingOfDistribution
    kernel: str
    load: ReadingOfArraySize3OfFloat
    memory: ReadingOfMemory
    observed: str
    operatingSystem: str
    pressure: HostSamplePressure


class HostSamplePressure(TypedDict):
    cpu: NotRequired[ReadingOfPressure]
    io: NotRequired[ReadingOfPressure]
    memory: NotRequired[ReadingOfPressure]


type HostedService = HostedServiceAwsRds | HostedServiceAzureFlexibleServer | HostedServiceGoogleCloudSql | HostedServiceDigitaloceanPostgres | HostedServiceAwsObjectStorage | HostedServiceDigitaloceanSpaces | HostedServiceCloudflareObjectStorage


HostedServiceAwsObjectStorage = TypedDict("HostedServiceAwsObjectStorage", {
    "aws.objectStorage": "ObjectStorage",
})


HostedServiceAwsRds = TypedDict("HostedServiceAwsRds", {
    "aws.rds": "AwsRds",
})


HostedServiceAzureFlexibleServer = TypedDict("HostedServiceAzureFlexibleServer", {
    "azure.flexibleServer": "AzureFlexibleServer",
})


HostedServiceCloudflareObjectStorage = TypedDict("HostedServiceCloudflareObjectStorage", {
    "cloudflare.objectStorage": "HostedServiceCloudflareObjectStorageCloudflareObjectStorage",
})


class HostedServiceCloudflareObjectStorageCloudflareObjectStorage(TypedDict):
    pass


HostedServiceDigitaloceanPostgres = TypedDict("HostedServiceDigitaloceanPostgres", {
    "digitalocean.postgres": "DigitaloceanPostgres",
})


HostedServiceDigitaloceanSpaces = TypedDict("HostedServiceDigitaloceanSpaces", {
    "digitalocean.spaces": "ObjectStorage",
})


HostedServiceGoogleCloudSql = TypedDict("HostedServiceGoogleCloudSql", {
    "google.cloudSql": "GoogleCloudSql",
})


class HostingerOrder(TypedDict):
    paymentMethod: NotRequired[int | None]
    postInstallScript: NotRequired[int | None]
    price: str
    template: int


class HostingerVps(TypedDict):
    credential: NotRequired[str | None]
    dataCenter: NotRequired[int | None]
    order: NotRequired[HostingerOrder | None]
    plan: str


class Hostname(TypedDict):
    fqdn: str
    zone: HostnameZone


type HostnameZone = HostnameZoneCloudflareZone | HostnameZoneDigitaloceanZone | HostnameZoneAwsRoute53 | HostnameZoneGoogleDns | HostnameZoneAzureDns | HostnameZoneExternalZone


HostnameZoneAwsRoute53 = TypedDict("HostnameZoneAwsRoute53", {
    "aws.route53": "AwsZone",
})


HostnameZoneAzureDns = TypedDict("HostnameZoneAzureDns", {
    "azure.dns": "AzureZone",
})


HostnameZoneCloudflareZone = TypedDict("HostnameZoneCloudflareZone", {
    "cloudflare.zone": "CloudflareZone",
})


HostnameZoneDigitaloceanZone = TypedDict("HostnameZoneDigitaloceanZone", {
    "digitalocean.zone": "DigitaloceanZone",
})


class HostnameZoneExternalZone(TypedDict):
    externalZone: HostnameZoneExternalZoneExternalZone


class HostnameZoneExternalZoneExternalZone(TypedDict):
    id: str


HostnameZoneGoogleDns = TypedDict("HostnameZoneGoogleDns", {
    "google.dns": "GoogleZone",
})


class Identity(TypedDict):
    id: str
    immutable: str


class Image(TypedDict):
    architecture: str | None
    created_at: str | None
    minimum_disk_bytes: int | None


class Import(TypedDict):
    environment: str
    exported: Export | None
    releases: list[Deployment]


type IncusEndpoint = IncusEndpointUnix | IncusEndpointHttps


class IncusEndpointHttps(TypedDict):
    https: str


class IncusEndpointUnix(TypedDict):
    unix: str


class IncusLaunch(TypedDict):
    image: str
    network: NotRequired[str | None]
    profiles: list[str]
    remote: NotRequired[str | None]


class IncusMachine(TypedDict):
    cpus: NotRequired[int | None]
    credential: NotRequired[str | None]
    endpoint: IncusEndpoint
    launch: NotRequired[IncusLaunch | None]
    memory: NotRequired[str | None]
    pool: NotRequired[str | None]
    project: str


class Ingress(TypedDict):
    addresses: list[str]
    certificates: NotRequired[Acme | None]
    machine: str
    ttl: NotRequired[int | None]


class IngressRule(TypedDict):
    protocol: Protocol
    source: IpNet


class InitInput(TypedDict):
    app: NotRequired[str | None]
    domain: NotRequired[str | None]
    environment: NotRequired[str | None]
    host: NotRequired[str | None]
    language: NotRequired[Language | None]
    name: NotRequired[str | None]
    port: NotRequired[int | None]
    sshPort: NotRequired[int | None]
    user: NotRequired[str | None]


class InitInstallation(TypedDict):
    apps: dict[str, str]
    backend: str
    domain: str | None
    environment: str | None
    file: str
    skipped: dict[str, str]


class Input(TypedDict):
    name: str
    output: Output
    producer: str


class Inspection(TypedDict):
    backend: str
    environment: str
    holders: list[InspectionHoldersHolder]
    readers: NotRequired[str | None]
    state: StateRecord | None


class InspectionHoldersHolder(TypedDict):
    command: str
    host: str
    program: str
    started: str
    user: str


class Installation(TypedDict):
    machine: str | None
    scope: DaemonScope
    status: NotRequired[ServiceStatus | None]
    supervisor: Manager
    unit: str


class Instance(TypedDict):
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    cpus: NotRequired[float | None]
    existing: NotRequired[str | None]
    hosted: NotRequired[HostedService | None]
    id: str
    major: NotRequired[int | None]
    mark: NotRequired[str | None]
    memory: NotRequired[str | None]
    protect: NotRequired[bool]
    serves: NotRequired[list[str] | None]
    service: ResourceKind
    settings: dict[str, SettingValue]
    volume: NotRequired[str | None]


type InstancePlacement = InstancePlacementMachine | InstancePlacementProvider | InstancePlacementUnserved


class InstancePlacementMachine(TypedDict):
    machine: InstancePlacementMachineMachine
    major: int | None


class InstancePlacementMachineMachine(TypedDict):
    engine: ServiceEngine
    on: str | None


class InstancePlacementProvider(TypedDict):
    major: int | None
    provider: HostedService


class InstancePlacementUnserved(TypedDict):
    major: int | None
    unserved: ServiceEngine


type Instrument = Literal["counter", "up_down_counter", "gauge", "delta", "up_down_delta"]


class Interface(TypedDict):
    addresses: list[InterfaceAddressesAddress]
    index: int
    link: NotRequired[Link | None]
    mtu: int | None
    name: str
    state: LinkState


class InterfaceActivity(TypedDict):
    receiveErrors: int
    receivedBytes: int
    sendErrors: int
    sentBytes: int


class InterfaceAddressesAddress(TypedDict):
    dadFailed: NotRequired[bool]
    deprecated: NotRequired[bool]
    network: IpNet
    scope: InterfaceAddressesAddressScope | None
    temporary: NotRequired[bool]
    tentative: NotRequired[bool]


type InterfaceAddressesAddressScope = Literal["global", "site", "link", "host", "other"]


class InternetAccess(TypedDict):
    desired: list[IngressRule]
    guarded: NotRequired[dict[str, list[str]]]
    observed: Firewall
    operators: list[IngressRule]
    ready: bool


type Interruption = Literal["none", "queries", "connections", "service", "unknown"]


class Inventory(TypedDict):
    addresses: Survey | None
    disks: InventoryDisksSurvey | None
    images: InventoryImagesSurvey | None
    machines: InventoryMachinesSurvey
    snapshots: InventorySnapshotsSurvey | None


class InventoryDifference(TypedDict):
    actual: JsonValue
    expected: JsonValue
    object: str


class InventoryDisksSurvey(TypedDict):
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]
    managed: list[str]
    resources: list[InventoryDisksSurveyResourcesSurveyed]


class InventoryDisksSurveyResourcesSurveyed(TypedDict):
    declared: NotRequired[list[list[str | Standing]]]
    failure: NotRequired[str | None]
    holder: Holder
    identity: Identity
    location: Location
    name: NotRequired[str | None]
    observed: Disk
    owner: NotRequired[Owner | None]
    ready: bool
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class InventoryImagesSurvey(TypedDict):
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]
    managed: list[str]
    resources: list[InventoryImagesSurveyResourcesSurveyed]


class InventoryImagesSurveyResourcesSurveyed(TypedDict):
    declared: NotRequired[list[list[str | Standing]]]
    failure: NotRequired[str | None]
    holder: Holder
    identity: Identity
    location: Location
    name: NotRequired[str | None]
    observed: Image
    owner: NotRequired[Owner | None]
    ready: bool
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class InventoryInput(TypedDict):
    environment: str
    undeclared: NotRequired[bool]


class InventoryMachinesSurvey(TypedDict):
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]
    managed: list[str]
    resources: list[InventoryMachinesSurveyResourcesSurveyed]


class InventoryMachinesSurveyResourcesSurveyed(TypedDict):
    declared: NotRequired[list[list[str | Standing]]]
    failure: NotRequired[str | None]
    holder: Holder
    identity: Identity
    location: Location
    name: NotRequired[str | None]
    observed: Machine
    owner: NotRequired[Owner | None]
    ready: bool
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class InventoryObject(TypedDict):
    account: str | None
    address: str | None
    holder: str | None
    id: str
    immutable: str
    kind: str
    name: str | None
    observed: JsonValue
    parent: Identity | None
    provider: str
    region: str | None
    related: NotRequired[str | None]
    zone: str | None


class InventorySnapshotsSurvey(TypedDict):
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]
    managed: list[str]
    resources: list[InventorySnapshotsSurveyResourcesSurveyed]


class InventorySnapshotsSurveyResourcesSurveyed(TypedDict):
    declared: NotRequired[list[list[str | Standing]]]
    failure: NotRequired[str | None]
    holder: Holder
    identity: Identity
    location: Location
    name: NotRequired[str | None]
    observed: Snapshot
    owner: NotRequired[Owner | None]
    ready: bool
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class IpForwarding(TypedDict):
    enabled: bool
    network: str
    nextHops: list[NextHop]


type IpNet = str


Job = TypedDict("Job", {
    "environment": "NotRequired[JobEnvironment | None]",
    "if": "str",
    "needs": "NotRequired[list[str]]",
    "outputs": "NotRequired[dict[str, str]]",
    "permissions": "dict[str, str]",
    "runs-on": "str",
    "steps": "list[JsonValue]",
})


class JobEnvironment(TypedDict):
    deployment: NotRequired[bool | None]
    name: str


type JobStatus = JobStatusPending | JobStatusCompleted | JobStatusFailed | JobStatusCancelled


class JobStatusCancelled(TypedDict):
    cancelled: JobStatusCancelledCancelled


class JobStatusCancelledCancelled(TypedDict):
    at: str


class JobStatusCompleted(TypedDict):
    completed: JobStatusCompletedCompleted


class JobStatusCompletedCompleted(TypedDict):
    at: str


class JobStatusFailed(TypedDict):
    failed: JobStatusFailedFailed


class JobStatusFailedFailed(TypedDict):
    at: str
    cause: DeadLetterCause
    failure: NotRequired[str | None]


class JobStatusPending(TypedDict):
    pending: JobStatusPendingPending


class JobStatusPendingPending(TypedDict):
    leased: bool


type JsonType = Literal["object", "array", "string", "number", "integer", "boolean", "null"]


type Language = Literal["typescript", "python"]


class Latency(TypedDict):
    failed: int
    p50_ns: int
    p95_ns: int
    p99_ns: int
    requests: int


class LatencyChange(TypedDict):
    error_rate: float
    p50_ns: int
    p95_ns: int
    p99_ns: int


class Launch(TypedDict):
    id: str | None
    image: str
    name: str
    outcome: Outcome
    port: int | None
    predecessor: str | None
    reference: str
    replica: int | None


class Lifecycle(TypedDict):
    ready: NotRequired[Ready | None]
    stop: Stop


type Lifetime = LifetimeExpiring | Literal["stable"]


class LifetimeExpiring(TypedDict):
    expiring: LifetimeExpiringExpiring


class LifetimeExpiringExpiring(TypedDict):
    renew: NotRequired[bool]
    time: str


class Limits(TypedDict):
    cpus: NotRequired[int | None]
    files: NotRequired[int | None]
    memory: NotRequired[str | None]


class Link(TypedDict):
    kind: NotRequired[str | None]


type LinkState = Literal["UP", "DOWN", "LOWERLAYERDOWN", "DORMANT", "TESTING", "NOTPRESENT", "UNKNOWN"]


class Listed(TypedDict):
    environment: str
    previews: list[Summary]


class Local(TypedDict):
    containers: list[Container]
    daemons: list[EnvironmentDaemonsDaemon]
    docker: LocalDocker
    instances: list[Instance]
    postgres: dict[str, SettingValue]
    secrets: NotRequired[SecretSource | None]
    selfHosted: list[SelfHostedService]
    volumes: list[EnvironmentVolumesVolume]


class LocalDocker(TypedDict):
    cpus: NotRequired[int | None]
    memory: NotRequired[str | None]
    start: NotRequired[Literal["login"] | None]


class LocalVolume(TypedDict):
    archive: str | None
    owner: str


class Location(TypedDict):
    region: NotRequired[str | None]
    zone: NotRequired[str | None]


class Lock(TypedDict):
    days: int | None
    enabled: bool
    mode: str | None
    years: int | None


class LockActivity(TypedDict):
    fastpath_exceeded: int
    reset: str | None
    wait_seconds: float
    waits: int


class LockWait(TypedDict):
    blocker: LockWaitBlockerSession | None
    blockers: int
    has_prepared_blocker: bool
    waited: float


class LockWaitBlockerSession(TypedDict):
    application: str | None
    database: str | None
    kind: str
    pid: int
    role: str | None
    state: str
    statement: float | None
    transaction: float | None
    wait_event_type: str


type LogSeverity = Literal["trace", "debug", "info", "warn", "error", "fatal"]


class Logs(TypedDict):
    maxFiles: int
    maxSize: str


class LogsInput(TypedDict):
    environment: NotRequired[str]
    name: str
    since: NotRequired[str | None]
    tail: NotRequired[int | None]
    timestamps: NotRequired[bool]
    until: NotRequired[str | None]


class Machine(TypedDict):
    architectures: NotRequired[list[str]]
    disks: list[MachineDisk]
    ephemeral_data: NotRequired[bool]
    gpus: NotRequired[int | None]
    hardwareWarning: NotRequired[str | None]
    interfaces: list[NetworkInterface]
    memoryBytes: NotRequired[int | None]
    power: PowerState
    private: list[str]
    public: list[str]
    removal: Removal
    size: str
    state: str
    vcpus: NotRequired[int | None]


class MachineApplied(TypedDict):
    host: str
    processes: list[Launch]
    services: list[PublishedService]


class MachineConnection(TypedDict):
    algorithms: SshAlgorithms
    host: NotRequired[HostIdentity | None]
    identity: NotRequired[SshIdentity | None]
    jump: NotRequired[str | None]
    keepalive: str
    port: NotRequired[int | None]
    private: NotRequired[bool | None]
    sessions: NotRequired[int | None]
    timeout: str
    unanswered: int
    user: NotRequired[str | None]


class MachineDisk(TypedDict):
    boot: bool
    id: str | None
    interface: str | None
    retention: DiskRetention


class MachineImage(TypedDict):
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    existing: NotRequired[str | None]
    id: str
    machine: str
    mark: NotRequired[str | None]
    protect: NotRequired[bool]


class MachineSample(TypedDict):
    attempted: str
    containers: ReadingOfContainerSamples
    host: NotRequired[ReadingOfHostSample | None]
    readings: NotRequired[list[MachineSampleReadingsReading]]


class MachineSampleReadingsReading(TypedDict):
    attributes: NotRequired[list[JsonValue]]
    deployment: NotRequired[str | None]
    environment: str | None
    failure: NotRequired[str | None]
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    metrics: NotRequired[list[JsonValue]]
    namespace: str | None
    observed: str
    service: str | None
    source: str
    version: NotRequired[str | None]


class MachineStatus(TypedDict):
    active: bool
    desiredVersion: str | None
    installed: bool
    lastSeen: str | None
    version: str | None


class MaintainInput(TypedDict):
    completed: NotRequired[str | None]
    environment: str
    retry: NotRequired[str | None]


class Maintained(TypedDict):
    completed: str
    machine: str
    rebooted: bool


class Maintenance(TypedDict):
    opens: str
    within: str


class MaintenanceReport(TypedDict):
    deferred: dict[str, str]
    environment: str
    hosts: list[Maintained]
    open: bool
    pending: str | None
    uncertain: Outstanding | None
    window: Window | None


type Manager = Literal["launchd", "systemd"]


type Measure = Literal["item", "gibibyte", "gigabyte"]


class Measurements(TypedDict):
    cores: Cores | None
    cpu: dict[str, JsonValue]
    disk_bytes: list[dict[str, JsonValue]] | None
    major_faults: int | None
    memory_bytes: int | None
    memory_limit_hits: int | None
    minor_faults: int | None
    networks: dict[str, dict[str, int | None]] | None
    online_cpus: int | None
    rss_bytes: int | None
    tasks: int | None
    throttling: dict[str, int | None] | None
    time: str
    working_set_bytes: int | None


class Member(TypedDict):
    because: list[MemberBecauseReason]
    role: MemberRole


type MemberBecauseReason = MemberBecauseReasonName | MemberBecauseReasonLink


MemberBecauseReasonLink = TypedDict("MemberBecauseReasonLink", {
    "from": "str",
    "relation": "Relation",
    "to": "str",
})


type MemberBecauseReasonName = Literal["chosen", "absent", "retained"]


type MemberRole = Literal["included", "required", "affected"]


class Memory(TypedDict):
    availableBytes: int | None
    swap: NotRequired[Swap | None]
    totalBytes: int


type Mesh = MeshTailscaleTailnet | MeshNetbirdNetwork


MeshNetbirdNetwork = TypedDict("MeshNetbirdNetwork", {
    "netbird.network": "MeshNetbirdNetworkNetbirdNetwork",
})


class MeshNetbirdNetworkNetbirdNetwork(TypedDict):
    credential: NotRequired[str | None]
    endpoint: str


MeshTailscaleTailnet = TypedDict("MeshTailscaleTailnet", {
    "tailscale.tailnet": "MeshTailscaleTailnetTailscaleTailnet",
})


class MeshTailscaleTailnetTailscaleTailnet(TypedDict):
    credential: NotRequired[str | None]
    tailnet: str


class Message(TypedDict):
    anyOf: NotRequired[list[Message] | None]
    const: NotRequired[SettingValue | None]
    description: NotRequired[str | None]
    enum: NotRequired[list[SettingValue] | None]
    items: NotRequired[Message | None]
    oneOf: NotRequired[list[Message] | None]
    properties: NotRequired[dict[str, Message] | None]
    required: list[str]
    type: NotRequired[JsonType | None]


type MessageBinding = MessageBindingStored | MessageBindingForwarded


class MessageBindingForwarded(TypedDict):
    forwarded: str
    name: str
    native: str


class MessageBindingStored(TypedDict):
    name: str
    native: str
    stored: MessageBindingStoredStored


class MessageBindingStoredStored(TypedDict):
    partition: int | None
    retention: str
    senders: dict[str, DirectSender]
    size: str | None


class MetricsCollection(TypedDict):
    environment: str
    machines: dict[str, MachineSample]
    namespace: str
    prometheus: list[EndpointSample]


class MetricsInput(TypedDict):
    environment: NotRequired[str]
    history: NotRequired[str | None]
    otlp: NotRequired[bool]
    retain: NotRequired[bool]


type MissedTimes = Literal["newest", "all", "skip"]


class Monitoring(TypedDict):
    disabled: list[DefaultAlert]
    heartbeat: NotRequired[Heartbeat | None]
    on: NotRequired[str | None]
    probeFrom: NotRequired[str | None]
    rehearsals: NotRequired[Rehearsals | None]
    retain: NotRequired[str | None]


class MountPoint(TypedDict):
    path: str
    replica: Replica


MovedPort = TypedDict("MovedPort", {
    "from": "int",
    "instance": "str",
    "port": "int",
})


class Nat(TypedDict):
    addresses: list[str]
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    existing: NotRequired[str | None]
    mark: NotRequired[str | None]
    protect: NotRequired[bool]
    size: NotRequired[int | None]
    uplink: NotRequired[IpNet | None]


class NatGateway(TypedDict):
    addresses: list[str]
    placements: list[Placement]
    size: int | None
    state: State
    timeouts: TimeoutSeconds


class NativeScope(TypedDict):
    location: Location
    provider: str


class Network(TypedDict):
    changes: list[list[ResourceKey | Action]]
    internetAccess: NotRequired[InternetAccess | None]
    observed: list[list[ResourceKey | NetworkObservedItem2Observation]]


class NetworkInterface(TypedDict):
    id: str
    primary: bool


class NetworkObservedItem2Observation(TypedDict):
    failure: NotRequired[str | None]
    identity: Identity
    location: Location
    name: NotRequired[str | None]
    observed: NetworkObservedItem2ObservationObservedResource
    owner: NotRequired[Owner | None]
    ready: bool
    revision: NotRequired[str | None]


type NetworkObservedItem2ObservationObservedResource = NetworkObservedItem2ObservationObservedResourceNetwork | NetworkObservedItem2ObservationObservedResourceSubnet | NetworkObservedItem2ObservationObservedResourceFirewall | NetworkObservedItem2ObservationObservedResourceNatGateway | NetworkObservedItem2ObservationObservedResourcePeering | NetworkObservedItem2ObservationObservedResourceIpForwarding | NetworkObservedItem2ObservationObservedResourceRouteTable


class NetworkObservedItem2ObservationObservedResourceFirewall(TypedDict):
    firewall: Firewall


class NetworkObservedItem2ObservationObservedResourceIpForwarding(TypedDict):
    ipForwarding: IpForwarding


class NetworkObservedItem2ObservationObservedResourceNatGateway(TypedDict):
    natGateway: NatGateway


class NetworkObservedItem2ObservationObservedResourceNetwork(TypedDict):
    network: NetworkObservedItem2ObservationObservedResourceNetworkNetwork


class NetworkObservedItem2ObservationObservedResourceNetworkNetwork(TypedDict):
    account: str | None
    default: bool
    prefixes: list[IpNet]
    region: str | None


class NetworkObservedItem2ObservationObservedResourcePeering(TypedDict):
    peering: Peering


class NetworkObservedItem2ObservationObservedResourceRouteTable(TypedDict):
    routeTable: RouteTable


class NetworkObservedItem2ObservationObservedResourceSubnet(TypedDict):
    subnet: Subnet


type NetworkProvider = NetworkProviderAwsVpc | NetworkProviderAzureVirtualNetwork | NetworkProviderDigitaloceanVpc | NetworkProviderGoogleVpc


NetworkProviderAwsVpc = TypedDict("NetworkProviderAwsVpc", {
    "aws.vpc": "NetworkProviderAwsVpcAwsVpc",
})


class NetworkProviderAwsVpcAwsVpc(TypedDict):
    credential: NotRequired[str | None]
    region: str


NetworkProviderAzureVirtualNetwork = TypedDict("NetworkProviderAzureVirtualNetwork", {
    "azure.virtualNetwork": "NetworkProviderAzureVirtualNetworkAzureVirtualNetwork",
})


class NetworkProviderAzureVirtualNetworkAzureVirtualNetwork(TypedDict):
    credential: NotRequired[str | None]
    region: str
    resourceGroup: str
    subscription: str


NetworkProviderDigitaloceanVpc = TypedDict("NetworkProviderDigitaloceanVpc", {
    "digitalocean.vpc": "NetworkProviderDigitaloceanVpcDigitaloceanVpc",
})


class NetworkProviderDigitaloceanVpcDigitaloceanVpc(TypedDict):
    credential: NotRequired[str | None]
    region: str


NetworkProviderGoogleVpc = TypedDict("NetworkProviderGoogleVpc", {
    "google.vpc": "NetworkProviderGoogleVpcGoogleVpc",
})


class NetworkProviderGoogleVpcGoogleVpc(TypedDict):
    credential: NotRequired[str | None]
    project: str


type NextHop = NextHopAddress | NextHopInterface | NextHopInternetGateway | NextHopMachine | NextHopNatGateway | NextHopPeering


class NextHopAddress(TypedDict):
    address: str


class NextHopInterface(TypedDict):
    interface: str


class NextHopInternetGateway(TypedDict):
    internetGateway: str


class NextHopMachine(TypedDict):
    machine: str


class NextHopNatGateway(TypedDict):
    natGateway: str


class NextHopPeering(TypedDict):
    peering: str


class NodePackage(TypedDict):
    build: NotRequired[list[str] | None]
    cache: list[str]
    env: dict[str, str]
    images: NotRequired[BuildImages | None]
    includeWorkspaceRoot: bool
    packages: NotRequired[SystemPackages | None]
    path: str
    secrets: list[str]


class ObjectDifference(TypedDict):
    archive: JsonValue
    current: JsonValue
    object: str


type ObjectProperty = Literal["contentType", "contentEncoding", "contentDisposition", "contentLanguage", "cacheControl", "expires", "websiteRedirect", "userMetadata", "tags", "versionId", "lastModified", "retention", "legalHold", "eventHold"]


class ObjectStorage(TypedDict):
    credential: NotRequired[str | None]
    region: str


class Objective(TypedDict):
    alerts: list[BurnRate]
    endpoint: str
    every: str
    name: str
    on: NotRequired[str | None]
    target: float
    timeout: NotRequired[str | None]
    window: str


class ObjectiveReport(TypedDict):
    alerts: list[BurnRateState]
    availability: float | None
    budget_consumed: float
    measured: BurnRateStateLongAvailability
    met: bool | None
    objective: ServiceLevelObjective
    outages: list[Outage]
    probe: ProbeIdentity
    through: str


class Observation(TypedDict):
    failure: NotRequired[str | None]
    identity: Identity
    location: Location
    name: NotRequired[str | None]
    observed: AssetDetails
    owner: NotRequired[Owner | None]
    ready: bool
    revision: NotRequired[str | None]


class ObservationStore(TypedDict):
    endpoint: str
    listen: str
    on: str


class ObservedContainer(TypedDict):
    exitCode: int | None
    health: str | None
    ports: dict[str, list[str]]
    status: str | None


class Occurrence(TypedDict):
    acknowledged: str | None
    alert: AlertIdentity
    evidence: JsonValue
    firing: bool | None
    occurrence: str
    opened: str
    recovered: str | None
    severity: Severity
    through: str


class Offer(TypedDict):
    engine: OfferEngine
    extensions: NotRequired[list[str] | None]
    highAvailability: bool | None
    memoryBytes: int | None
    notes: NotRequired[list[str]]
    priceWarnings: NotRequired[list[str]]
    prices: NotRequired[list[OfferPricesPrice]]
    replicas: bool | None
    restrictions: NotRequired[list[Restriction]]
    storage: list[str]
    vcpus: int | None
    versions: list[str] | None
    zones: list[str]


type OfferEngine = Literal["postgres", "valkey"]


class OfferPricesPrice(TypedDict):
    amount: str
    charge: OfferPricesPriceCharge
    count: int
    currency: str
    firstAmount: str | None
    measure: Measure
    period: Period
    product: str


type OfferPricesPriceCharge = Literal["usage", "cap", "prepaid"]


class Offering(TypedDict):
    architectures: NotRequired[list[str]]
    freeTierEligible: NotRequired[bool | None]
    gpus: NotRequired[int | None]
    hardwareWarning: NotRequired[str | None]
    hostResources: NotRequired[HostResources | None]
    locations: list[OfferingLocationsLocation]
    memoryBytes: NotRequired[int | None]
    name: str
    notes: NotRequired[list[str]]
    priceWarnings: NotRequired[list[str]]
    prices: list[OfferPricesPrice]
    provider: Provider
    quotas: NotRequired[list[Quota]]
    reservations: NotRequired[list[Reservation]]
    storage: Storage | None
    vcpus: NotRequired[int | None]


type OfferingLocationsLocation = OfferingLocationsLocationRegion | OfferingLocationsLocationZone | OfferingLocationsLocationDataCenter | OfferingLocationsLocationProject


class OfferingLocationsLocationDataCenter(TypedDict):
    availability: Availability
    country: str | None
    id: str
    kind: Literal["data-center"]


class OfferingLocationsLocationProject(TypedDict):
    availability: Availability
    id: str
    kind: Literal["project"]


class OfferingLocationsLocationRegion(TypedDict):
    availability: Availability
    id: str
    kind: Literal["region"]


class OfferingLocationsLocationZone(TypedDict):
    availability: Availability
    id: str
    kind: Literal["zone"]
    region: str | None


type OperationResult[T] = OperationResultCompleted[T] | OperationResultFailed[T]


class OperationResultCompleted[T](TypedDict):
    result: T
    status: Literal["completed"]


class OperationResultFailed[T](TypedDict):
    failure: Failure[T]
    status: Literal["failed"]


class Order(TypedDict):
    capacity: Capacity
    network: OrderNetwork | None
    offering: HostedService
    point: Point
    region: str | None
    source: Recorded
    sources: list[Source] | None


class OrderNetwork(TypedDict):
    dnsZone: NotRequired[str | None]
    id: str
    public: NotRequired[bool]


class Origin(TypedDict):
    adopt: NotRequired[str | None]
    existing: NotRequired[str | None]
    mark: NotRequired[str | None]


type OsString = OsStringUnix | OsStringWindows


class OsStringUnix(TypedDict):
    Unix: list[int]


class OsStringWindows(TypedDict):
    Windows: list[int]


class Otlp(TypedDict):
    endpoint: str
    protocol: NotRequired[OtlpProtocol | None]


type OtlpProtocol = Literal["grpc", "http/protobuf", "http/json"]


class Outage(TypedDict):
    began: str
    causes: list[str]
    measured: BurnRateStateLongAvailability
    recovered: str | None


class OutboxStatistics(TypedDict):
    conflicts: int
    oldest_pending: str | None
    pending: int
    queue: str


type Outcome = OutcomeCompleted | OutcomeReady


type OutcomeCompleted = Literal["completed"]


class OutcomeReady(TypedDict):
    ready: OutcomeReadyReady


class OutcomeReadyReady(TypedDict):
    endpoint: str | None


class OutdatedIndexes(TypedDict):
    indexes: list[ExtensionIndex]
    uncovered: list[str]


type Output = OutputPublic | OutputSecret


class OutputPublic(TypedDict):
    schema: str
    visibility: Literal["public"]


class OutputSecret(TypedDict):
    visibility: Literal["secret"]


class Outputs(TypedDict):
    secrets: dict[str, str]
    values: dict[str, JsonValue]


class Outstanding(TypedDict):
    attempt: Attempt
    command: PackageCommand
    invocation: str


type Overlap = Literal["skip", "queue", "allow"]


class Override(TypedDict):
    app: str
    resources: dict[str, Origin]
    settings: dict[str, SettingValue]


type Owner = str


class Ownership(TypedDict):
    category: ServiceKind
    declared: str | None
    engine: ServiceEngine
    shares: dict[str, str]


class Package(TypedDict):
    build: NotRequired[list[str] | None]
    cache: list[str]
    env: dict[str, str]
    images: NotRequired[BuildImages | None]
    packages: NotRequired[SystemPackages | None]
    path: str
    secrets: list[str]


type PackageCommand = Literal["refresh", "configure", "repair-security", "security", "repair-docker", "docker"]


class PageOfErrorGroup(TypedDict):
    before: int | None
    omitted: NotRequired[int | None]
    records: list[ErrorGroup]
    since: str
    until: str


class PageOfQueueStatus(TypedDict):
    before: int | None
    omitted: NotRequired[int | None]
    records: list[QueueStatus]
    since: str
    until: str


class PageOfRouteStatistics(TypedDict):
    before: int | None
    omitted: NotRequired[int | None]
    records: list[RouteStatistics]
    since: str
    until: str


class PageOfStoredBatch(TypedDict):
    before: int | None
    omitted: NotRequired[int | None]
    records: list[StoredBatch]
    since: str
    until: str


class PageOfStoredSeries(TypedDict):
    before: int | None
    omitted: NotRequired[int | None]
    records: list[StoredSeries]
    since: str
    until: str


type Part = PartName | PartSubnet | PartNatGateway | PartPeering | PartIpForwarding | PartRouteTable


class PartIpForwarding(TypedDict):
    ipForwarding: str


type PartName = Literal["network", "firewall", "ingress"]


class PartNatGateway(TypedDict):
    natGateway: IpNet


class PartPeering(TypedDict):
    peering: str


class PartRouteTable(TypedDict):
    routeTable: IpNet


class PartSubnet(TypedDict):
    subnet: IpNet


type Partition = PartitionEnvironment | PartitionPreview | PartitionPreviewIndex


class PartitionEnvironment(TypedDict):
    kind: Literal["environment"]
    name: str


class PartitionPreview(TypedDict):
    kind: Literal["preview"]
    name: str


class PartitionPreviewIndex(TypedDict):
    kind: Literal["previewIndex"]


type Passed = PassedName | PassedRefused | PassedFewer | PassedCosts | PassedIncomparable


class PassedCosts(TypedDict):
    costs: Price


class PassedFewer(TypedDict):
    fewer: PassedFewerFewer


class PassedFewerFewer(TypedDict):
    goal: Goal
    held: int
    kept: int


class PassedIncomparable(TypedDict):
    incomparable: PassedIncomparableIncomparable


class PassedIncomparableIncomparable(TypedDict):
    machine: str
    price: Price | None


type PassedName = Literal["equal", "better"]


class PassedRefused(TypedDict):
    refused: str


type PathKind = PathKindPeering | PathKindGateway | PathKindOverlay


class PathKindGateway(TypedDict):
    machine: str
    type: Literal["gateway"]


class PathKindOverlay(TypedDict):
    type: Literal["overlay"]


class PathKindPeering(TypedDict):
    destinationNetwork: str
    type: Literal["peering"]


class Peer(TypedDict):
    addresses: list[str]
    approved: bool
    connected: bool | None
    expires: str | None
    groups: list[str]
    routes: Routes | None


class Peering(TypedDict):
    network: str
    remote: str
    state: State


class PendingEffect(TypedDict):
    key: str
    name: str
    parent: str | None
    receipt: str | None


type Period = Literal["second", "hour", "day", "week", "month", "year", "none"]


type Phase = PhaseStarted | PhaseWaiting | PhaseSubmitted | PhaseCompleted | PhaseFailed | PhaseWithheld


class PhaseCompleted(TypedDict):
    status: Literal["completed"]


class PhaseFailed(TypedDict):
    failure: Failure[None]
    status: Literal["failed"]


class PhaseStarted(TypedDict):
    request: str
    resumed: bool
    status: Literal["started"]


class PhaseSubmitted(TypedDict):
    object: str | None
    status: Literal["submitted"]


class PhaseWaiting(TypedDict):
    needs: list[str]
    retryIn: Duration | None
    status: Literal["waiting"]


class PhaseWithheld(TypedDict):
    needs: list[str]
    status: Literal["withheld"]


class Pipeline(TypedDict):
    concurrency: dict[str, str]
    defaults: dict[str, dict[str, str]]
    env: dict[str, str]
    jobs: dict[str, Job]
    name: str
    on: dict[str, JsonValue]
    permissions: dict[str, str]


class Place(TypedDict):
    cpus: NotRequired[float | None]
    gpus: NotRequired[int | None]
    memory: NotRequired[str | None]
    on: NotRequired[PlaceOn | None]
    replicas: Replicas
    workload: PlaceWorkload


type PlaceOn = str | list[str]


type PlaceWorkload = str


class Placement(TypedDict):
    defaultGateway: bool
    network: str
    subnet: str | None


type Plan = PlanLocal | PlanNamed


class PlanInput(TypedDict):
    apps: NotRequired[list[str]]
    environment: NotRequired[str]
    out: NotRequired[str | None]


class PlanLocal(TypedDict):
    applications: dict[str, Application]
    awaitingRestore: NotRequired[dict[str, list[str]]]
    backend: str
    changes: list[Change] | None
    containers: list[Container]
    daemons: list[Daemon]
    drift: NotRequired[Report | None]
    environment: str
    exec: dict[str, list[str]]
    failures: NotRequired[list[str]]
    instances: dict[str, Service]
    observed: dict[str, ObservedContainer] | None
    scope: Literal["local"]
    volumes: NotRequired[list[Volume]]


class PlanNamed(TypedDict):
    applications: dict[str, Application]
    assets: NotRequired[list[list[str | Observation | None]]]
    awaitingRestore: NotRequired[dict[str, list[str]]]
    backend: str
    backup: NotRequired[Backups]
    backupCoverage: NotRequired[Coverage]
    basis: str | None
    buckets: list[BucketEvidence]
    changes: list[Change] | None
    choices: NotRequired[dict[str, Choice]]
    connectivity: NotRequired[dict[str, Network]]
    containers: list[Container]
    daemons: list[Daemon]
    databases: dict[str, Offer]
    declaredNetworks: list[Vpc]
    disks: NotRequired[dict[str, OfferPricesPrice]]
    drift: NotRequired[Report | None]
    environment: str
    exposure: NotRequired[Exposure | None]
    failures: list[str]
    holdings: NotRequired[list[Holdings]]
    images: list[str]
    ingress: Ingress | None
    instances: dict[str, Service]
    machines: dict[str, PlanNamedMachinesMachine]
    managed: NotRequired[dict[str, PlanNamedManagedChange]]
    missing: list[str]
    notes: NotRequired[list[str]]
    overlay: str | None
    peers: list[PlanNamedPeersObservation]
    platforms: dict[str, list[str]]
    privatePaths: dict[str, dict[str, list[PrivatePath]]]
    quotas: NotRequired[dict[str, list[Quota]]]
    renamed: NotRequired[dict[str, str]]
    routes: list[Addressed]
    schemas: NotRequired[list[Schema]]
    scope: Literal["named"]
    selection: NotRequired[dict[str, Member]]
    undeclared: NotRequired[dict[str, Stays]]
    unoffered: NotRequired[dict[str, str]]
    unscheduled: NotRequired[str | None]
    volumes: NotRequired[list[Volume]]
    zones: list[PlanNamedZonesObservation]


class PlanNamedMachinesMachine(TypedDict):
    boot_price: NotRequired[OfferPricesPrice | None]
    capacity: str
    catalog_error: NotRequired[str | None]
    host: NotRequired[PlanNamedMachinesMachineHostObservation | None]
    observed: Offering | None
    provision: NotRequired[Provision | None]
    requested: Demand
    server: NotRequired[PlanNamedMachinesMachineServerObservation | None]
    services: NotRequired[dict[str, PlanNamedMachinesMachineServicesService]]


class PlanNamedMachinesMachineHostObservation(TypedDict):
    accelerators: NotRequired[ReadingOfAccelerators | None]
    activity: Activity
    architecture: str
    bootId: ReadingOfUuid
    bootstrap: NotRequired[bool]
    connectivity: ReadingOfArrayOfInterface
    cpus: ReadingOfNonZeroU32
    distribution: ReadingOfDistribution
    docker: ReadingOfDocker
    kernel: str
    load: ReadingOfArraySize3OfFloat
    memory: ReadingOfMemory
    operatingSystem: str
    pressure: PlanNamedMachinesMachineHostObservationPressure


class PlanNamedMachinesMachineHostObservationPressure(TypedDict):
    cpu: NotRequired[ReadingOfPressure]
    io: NotRequired[ReadingOfPressure]
    memory: NotRequired[ReadingOfPressure]


class PlanNamedMachinesMachineServerObservation(TypedDict):
    failure: NotRequired[str | None]
    identity: Identity
    location: Location
    name: NotRequired[str | None]
    observed: Machine
    owner: NotRequired[Owner | None]
    ready: bool
    revision: NotRequired[str | None]


class PlanNamedMachinesMachineServicesService(TypedDict):
    created: NotRequired[str | None]
    extensions: NotRequired[dict[str, list[ExtensionChange]] | None]
    image: str
    outdatedCollations: NotRequired[dict[str, str]]
    outdatedIndexes: NotRequired[dict[str, OutdatedIndexes]]
    parameters: NotRequired[SettingChanges | None]
    pull: NotRequired[bool | None]
    runningImage: NotRequired[str | None]
    volume: NotRequired[str | None]


class PlanNamedManagedChange(TypedDict):
    action: Action
    admission: PlanNamedManagedChangeAdmission | None
    configuration: Configuration
    held: Recorded | None
    observed: PlanNamedManagedChangeObservedObservation | None


class PlanNamedManagedChangeAdmission(TypedDict):
    awaited: list[str]
    sources: list[Source]


class PlanNamedManagedChangeObservedObservation(TypedDict):
    failure: NotRequired[str | None]
    identity: Identity
    location: Location
    name: NotRequired[str | None]
    observed: Server
    owner: NotRequired[Owner | None]
    ready: bool
    revision: NotRequired[str | None]


class PlanNamedPeersObservation(TypedDict):
    failure: NotRequired[str | None]
    identity: Identity
    location: Location
    name: NotRequired[str | None]
    observed: Peer
    owner: NotRequired[Owner | None]
    ready: bool
    revision: NotRequired[str | None]


class PlanNamedZonesObservation(TypedDict):
    failure: NotRequired[str | None]
    identity: Identity
    location: Location
    name: NotRequired[str | None]
    observed: Zone
    owner: NotRequired[Owner | None]
    ready: bool
    revision: NotRequired[str | None]


type Point = PointBackup | PointTime


class PointBackup(TypedDict):
    backup: str


class PointTime(TypedDict):
    time: str


class Pool(TypedDict):
    active_clients: int
    active_servers: int
    database: str
    idle_servers: int
    mode: str | None
    oldest_wait: Duration
    starting_servers: int
    user: str
    waiting_clients: int


class PoolerSample(TypedDict):
    pools: list[Pool]
    time: str


class Ports(TypedDict):
    first: int
    last: int


class Position(TypedDict):
    file: str
    line: int


class Postgres(TypedDict):
    aliases: NotRequired[list[str]]
    extensions: list[Extension]
    limits: PostgresLimits
    protect: NotRequired[bool]
    queries: NotRequired[str | None]
    settings: dict[str, SettingValue]
    structure: NotRequired[PostgresStructure | None]


class PostgresLimits(TypedDict):
    reservedConnections: int
    tempFilePercent: NotRequired[int | None]


class PostgresStore(TypedDict):
    credential: NotRequired[str | None]
    url: str


type PostgresStructure = str | Structure


type PowerState = Literal["starting", "running", "stopping", "halted", "stopped", "suspended", "deleting", "deleted", "unknown"]


class PreparedTransaction(TypedDict):
    database: str
    name: str
    transaction: float


class Preservation(TypedDict):
    id: str
    keepUntil: str


class Pressure(TypedDict):
    full: NotRequired[dict[str, float] | None]
    some: dict[str, float]


class PreviewListInput(TypedDict):
    environment: str


class PreviewRemoveInput(TypedDict):
    environment: str
    preview: str


class PreviewRemoveRemoved(TypedDict):
    environment: str
    found: bool
    outcomes: list[ApplyReportRemovedAppliedOutcomesOutcome]
    pending: bool
    preview: str


class Price(TypedDict):
    currency: str
    perSecond: str


class PrivatePath(TypedDict):
    destination: str
    kind: NotRequired[PathKind | None]
    network: NotRequired[str | None]
    observed: NotRequired[str | None]
    source: str


class ProbeArguments(TypedDict):
    environment: str
    every: NotRequired[str]
    location: str
    name: str
    namespace: str


class ProbeIdentity(TypedDict):
    environment: str
    location: str
    name: str
    namespace: str


class Process(TypedDict):
    cpus: float | None
    entry: list[str] | None
    environment: NotRequired[dict[str, str]]
    gpus: int | None
    keep: Lifecycle
    memory: str | None
    mounts: NotRequired[dict[str, str]]
    on: dict[str, int]
    port: int | None
    process: str
    published: int | None
    run: ProcessRun
    timeout: NotRequired[str | None]
    unavailable: str | None


type ProcessRun = ProcessRunName | ProcessRunSeed | ProcessRunSchedule


type ProcessRunName = Literal["continuous", "release", "manual"]


class ProcessRunSchedule(TypedDict):
    schedule: Schedule


class ProcessRunSeed(TypedDict):
    seed: str


type ProcessState = ProcessStateNotLoaded | ProcessStateRunning | ExitStatus


type ProcessStateNotLoaded = Literal["not-loaded"]


class ProcessStateRunning(TypedDict):
    running: ProcessStateRunningRunning


class ProcessStateRunningRunning(TypedDict):
    pid: int


type ProgramValue = str | ProgramValueConnectionField | ProgramValueAppSetting | ProgramValueNamedSecret | ProgramValuePublicUrl | ProgramValueMachineAddress | ProgramValueJoin


class ProgramValueAppSetting(TypedDict):
    appSetting: ProgramValueAppSettingAppSetting


class ProgramValueAppSettingAppSetting(TypedDict):
    app: NotRequired[str | None]
    key: str


class ProgramValueConnectionField(TypedDict):
    connectionField: ProgramValueConnectionFieldConnectionField


class ProgramValueConnectionFieldConnectionField(TypedDict):
    app: NotRequired[str | None]
    field: Property
    key: str


class ProgramValueJoin(TypedDict):
    join: ProgramValueJoinJoin


class ProgramValueJoinJoin(TypedDict):
    parts: list[ProgramValue]


class ProgramValueMachineAddress(TypedDict):
    machineAddress: ProgramValueMachineAddressMachineAddress


class ProgramValueMachineAddressMachineAddress(TypedDict):
    local: NotRequired[str | None]
    machine: str


class ProgramValueNamedSecret(TypedDict):
    namedSecret: ProgramValueNamedSecretNamedSecret


class ProgramValueNamedSecretNamedSecret(TypedDict):
    name: str


class ProgramValuePublicUrl(TypedDict):
    publicUrl: ProgramValuePublicUrlPublicUrl


class ProgramValuePublicUrlPublicUrl(TypedDict):
    domain: str
    local: NotRequired[str | None]


type Progress = ProgressSession | ProgressRun | ProgressSlackRetry | ProgressBucketRestore | ProgressRunEvent | ProgressChange


class ProgressBucketRestore(TypedDict):
    address: str
    conditions: RestoreConditions
    kind: Literal["bucketRestore"]


class ProgressChange(TypedDict):
    address: str
    kind: Literal["change"]
    phase: Phase


class ProgressRun(TypedDict):
    environment: str
    id: str
    kind: Literal["run"]


class ProgressRunEvent(TypedDict):
    address: str
    at: str
    attempt: int
    environment: str
    id: str
    kind: Literal["runEvent"]
    phase: Phase
    sequence: int


class ProgressSession(TypedDict):
    kind: Literal["session"]
    value: Session


class ProgressSlackRetry(TypedDict):
    delivery: str
    kind: Literal["slackRetry"]
    occurrence: str
    part: int
    receiver: str


class ProjectBilling(TypedDict):
    billingEnabled: bool
    projectId: str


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
    "issuer",
    "discoveryUrl",
    "jwksUrl",
    "audience",
    "clientId",
    "clientSecret",
    "callback",
    "scopes",
]


type Protocol = ProtocolName | ProtocolTcp | ProtocolUdp


type ProtocolName = Literal["icmp", "any"]


class ProtocolTcp(TypedDict):
    tcp: Ports


class ProtocolUdp(TypedDict):
    udp: Ports


type Provider = str


class ProviderImpact(TypedDict):
    allocation: Allocation | None
    id: str
    immutable_id: str
    provider: Provider
    storage: StorageDisposition
    volumes: list[str]


type ProviderName = Literal["aws", "azure", "backblaze", "cloudflare", "digitalocean", "doppler", "github", "google", "hostinger", "incus", "netbird", "open-bao", "s3-compatible", "tailscale"]


type Provision = Literal["allocate", "initialize", "adopt", "resize", "start"]


class PruneInput(TypedDict):
    system: NotRequired[bool]


class PruneRemoved(TypedDict):
    checkouts: list[str]
    engines: list[str]
    readings: int


class Pruned(TypedDict):
    applied: bool
    archives: list[Expired]
    failures: list[str]
    unfinishedBefore: str | None
    unread: NotRequired[list[BackupCreateBackupsUnread]]


class PublicAccess(TypedDict):
    blockPublicAcls: bool
    blockPublicPolicy: bool
    ignorePublicAcls: bool
    restrictPublicBuckets: bool


class PublishedService(TypedDict):
    endpoint: str
    instance: str
    port: int


type Purpose = PurposeRelease | PurposeSeed


class PurposeRelease(TypedDict):
    release: PurposeReleaseRelease


class PurposeReleaseRelease(TypedDict):
    contents: str
    data: str


class PurposeSeed(TypedDict):
    seed: str


type QueryKind = Literal["batches", "errors", "exports", "routes", "series", "services"]


type QueryReport = QueryReportBatches | QueryReportErrors | QueryReportExports | QueryReportRoutes | QueryReportSeries | QueryReportServices


class QueryReportBatches(TypedDict):
    kind: Literal["batches"]
    value: PageOfStoredBatch


class QueryReportErrors(TypedDict):
    kind: Literal["errors"]
    value: PageOfErrorGroup


class QueryReportExports(TypedDict):
    kind: Literal["exports"]
    value: PageOfQueueStatus


class QueryReportRoutes(TypedDict):
    kind: Literal["routes"]
    value: PageOfRouteStatistics


class QueryReportSeries(TypedDict):
    kind: Literal["series"]
    value: PageOfStoredSeries


class QueryReportServices(TypedDict):
    kind: Literal["services"]
    value: PageOfRouteStatistics


class Queue(TypedDict):
    aliases: NotRequired[list[str]]
    database: NotRequired[str | None]
    message: NotRequired[Message | None]
    name: NotRequired[str | None]
    protect: NotRequired[bool]
    retention: str


class QueueCancelInput(TypedDict):
    address: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    job: str


class QueueConflictsInput(TypedDict):
    address: str
    after: NotRequired[str | None]
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    limit: NotRequired[int | None]


class QueueDeadInput(TypedDict):
    address: str
    after: NotRequired[str | None]
    cause: NotRequired[DeadLetterCause | None]
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    group: NotRequired[str | None]
    key: NotRequired[str | None]
    limit: NotRequired[int | None]


class QueueDiscardInput(TypedDict):
    address: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    finished: str
    job: str


class QueuePauseInput(TypedDict):
    address: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    resume: NotRequired[bool]


class QueueReleaseInput(TypedDict):
    address: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    finished: str
    job: str


class QueueReplayInput(TypedDict):
    address: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    finished: str
    job: str


class QueueReport[T](TypedDict):
    address: str
    databases: list[DatabaseReport[T]]


class QueueResolveInput(TypedDict):
    address: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    message: str
    resolution: ConflictResolution


class QueueSeekInput(TypedDict):
    address: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    group: str
    position: str


type QueueState = QueueStateStatistics | QueueStateJob


class QueueStateJob(TypedDict):
    kind: Literal["job"]
    value: JobStatus | None


class QueueStateStatistics(TypedDict):
    kind: Literal["statistics"]
    value: Statistics


class QueueStatistics(TypedDict):
    dead: int
    delayed: int
    leased: int
    name: str
    oldest_ready: str | None
    paused: bool
    ready: int
    retired: bool
    suspended: int


class QueueStatus(TypedDict):
    attempted: str | None
    available: str | None
    bytes: int
    destination: str
    dropped: int
    failure: str | None
    oldest: str | None
    pending: int
    refused: int
    signal: TelemetrySignal


class QueueStatusInput(TypedDict):
    address: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    job: NotRequired[str | None]


class QueueVersionInput(TypedDict):
    address: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    group: NotRequired[str | None]
    version: str


class Quota(TypedDict):
    countsReservations: bool
    limit: int
    name: str
    observed: NotRequired[str | None]
    required: int
    scope: QuotaScope
    used: int


class QuotaScope(TypedDict):
    account: str
    provider: Provider
    region: str | None


class Quote(TypedDict):
    account: str | None
    evidence: ReadingOfOffer
    product: str
    resources: list[str]


class RangeOfString(TypedDict):
    end: str
    start: str


type Readiness = Ready | Literal["notify"]


type Reading = ReadingUnknown | ReadingAbsent | ReadingValue


class ReadingAbsent(TypedDict):
    state: Literal["absent"]


type ReadingOfAccelerators = Accelerators | UnavailableReading


type ReadingOfArrayOfFilesystem = list[Filesystem] | UnavailableReading


type ReadingOfArrayOfInterface = list[Interface] | UnavailableReading


type ReadingOfArraySize3OfFloat = list[float] | UnavailableReading


type ReadingOfBatch = Batch | UnavailableReading


type ReadingOfContainerSamples = ContainerSamples | UnavailableReading


type ReadingOfContainerState = ContainerState | UnavailableReading


type ReadingOfDistribution = Distribution | UnavailableReading


type ReadingOfDocker = Docker | UnavailableReading


type ReadingOfDouble = float | UnavailableReading


type ReadingOfFilesystem = Filesystem | UnavailableReading


type ReadingOfHostSample = HostSample | UnavailableReading


type ReadingOfMapOfContainer = dict[str, ReadingOfMapOfContainerMeasuredContainer] | UnavailableReading


class ReadingOfMapOfContainerMeasuredContainer(TypedDict):
    id: str
    process: str | None
    release: str | None
    running: bool


type ReadingOfMapOfDiskActivity = dict[str, DiskActivity] | UnavailableReading


type ReadingOfMapOfDouble = dict[str, float] | UnavailableReading


type ReadingOfMapOfInterfaceActivity = dict[str, InterfaceActivity] | UnavailableReading


type ReadingOfMemory = Memory | UnavailableReading


type ReadingOfNonZeroU32 = int | UnavailableReading


type ReadingOfNullableMeasurements = Measurements | UnavailableReading | None


type ReadingOfOffer = Offer | UnavailableReading


type ReadingOfOffering = Offering | UnavailableReading


type ReadingOfPressure = Pressure | UnavailableReading


type ReadingOfPrice = OfferPricesPrice | UnavailableReading


type ReadingOfSetOfString = list[str] | UnavailableReading


type ReadingOfStatement = Statement | UnavailableReading


type ReadingOfUsage = Usage | UnavailableReading


type ReadingOfUuid = str | UnavailableReading


class ReadingUnknown(TypedDict):
    state: Literal["unknown"]


class ReadingValue(TypedDict):
    state: Literal["value"]
    value: JsonValue


type Ready = ReadyHttp | ReadyTcp | ReadyExec


class ReadyExec(TypedDict):
    exec: list[str]
    within: NotRequired[str]


class ReadyHttp(TypedDict):
    http: str
    within: NotRequired[str]


class ReadyTcp(TypedDict):
    tcp: int
    within: NotRequired[str]


type Reason = ReasonName | ReasonDeclared | ReasonDrifted | ReasonRequired | ReasonAdopted


class ReasonAdopted(TypedDict):
    adopted: str


class ReasonDeclared(TypedDict):
    declared: list[str]


class ReasonDrifted(TypedDict):
    drifted: list[str]


type ReasonName = Literal["missing", "unrecorded", "undeclared", "unfinished", "stopped", "requested", "standing"]


class ReasonRequired(TypedDict):
    required: str


class RebindInput(TypedDict):
    engine: str
    folder: NotRequired[str | None]


class Rebound(TypedDict):
    docker: CheckoutDocker
    folder: str
    former: str


class Rebuilt(TypedDict):
    databases: dict[str, OutdatedIndexes]


class Receive(TypedDict):
    database: NotRequired[str | None]
    queue: ReceivedQueue


class ReceivedQueue(TypedDict):
    aliases: NotRequired[list[str]]
    message: NotRequired[Message | None]
    name: str
    protect: NotRequired[bool]
    retention: str


class RecordSetFields(TypedDict):
    name: str
    proxied: NotRequired[bool]
    ttl: NotRequired[int | None]
    type: str
    values: list[str]


class Recorded(TypedDict):
    account: NotRequired[str | None]
    identity: Identity
    owner: NotRequired[str | None]
    scope: NotRequired[NativeScope | None]


type Refusal = RefusalName | RefusalState | RefusalUnsupported | RefusalInvalid


class RefusalInvalid(TypedDict):
    invalid: str


type RefusalName = Literal["absent", "replaced", "foreign"]


class RefusalState(TypedDict):
    state: str


class RefusalUnsupported(TypedDict):
    unsupported: str


class RefusedBatch(TypedDict):
    reason: str
    records: int
    sequence: int
    signal: TelemetrySignal


type RegistryConnection = RegistryConnectionAuthority | Literal["http"]


class RegistryConnectionAuthority(TypedDict):
    authority: str


class Rehearsals(TypedDict):
    every: str
    freshFor: str
    on: NotRequired[str | None]
    within: NotRequired[str | None]


class ReindexInput(TypedDict):
    database: NotRequired[Database | None]
    environment: NotRequired[str]


type Relation = Literal["runs", "needs", "configures", "uses", "runs-on"]


class ReleaseResumeInput(TypedDict):
    environment: str


type Removal = Literal["stopped", "running", "term-end"]


type RemovalTarget = Literal["archive", "markers"]


type RemoveReport = RemoveReportReceipt | RemoveReportPlan | RemoveReportArchiveRemoved


class RemoveReportArchiveRemoved(TypedDict):
    kind: Literal["archiveRemoved"]
    value: Removed


class RemoveReportPlan(TypedDict):
    kind: Literal["plan"]
    value: RemoveReportPlanRemoval


class RemoveReportPlanRemoval(TypedDict):
    archive: str
    backend: str
    bytes: int | None
    captured: str | None
    digest: str | None
    environment: str
    source: RemovedSource
    store: Store
    subject: Subject
    target: RemovalTarget
    version: str | None


class RemoveReportReceipt(TypedDict):
    kind: Literal["receipt"]
    value: RunHandle


class Removed(TypedDict):
    archive: str
    markerFailure: NotRequired[str | None]
    source: RemovedSource
    version: str | None
    wasAbsent: bool


type RemovedSource = RemovedSourceDatabase | RemovedSourceResource


class RemovedSourceDatabase(TypedDict):
    database: Database


class RemovedSourceResource(TypedDict):
    resource: str


class RepairReport(TypedDict):
    environment: str
    machine: str | None
    pending: DeploymentIdentity | None
    resources: dict[str, ResultOfNullOrString]
    unrecorded: list[str]


class RepeatInput(TypedDict):
    environment: str
    out: NotRequired[str | None]
    task: str


type RepeatReport = RepeatReportReceipt | RepeatReportPlan | RepeatReportApplied | RepeatReportPartialPlan


class RepeatReportApplied(TypedDict):
    kind: Literal["applied"]
    value: Applied


class RepeatReportPartialPlan(TypedDict):
    kind: Literal["partialPlan"]
    value: Plan


class RepeatReportPlan(TypedDict):
    kind: Literal["plan"]
    value: Repetition


class RepeatReportReceipt(TypedDict):
    kind: Literal["receipt"]
    value: RunHandle


class Repetition(TypedDict):
    backend: str
    environment: str
    last: TaskRun
    moves: dict[str, str]
    output: NotRequired[str | None]
    request: str
    task: str


type Replay = Literal["queued", "unavailable", "key_in_use"]


class Replica(TypedDict):
    machine: str | None
    number: int | None
    owner: str


type Replicas = ReplicasEach | int


type ReplicasEach = Literal["each"]


class Report(TypedDict):
    backend: str
    differences: list[Difference]
    environment: str
    observedAt: str
    release: NotRequired[str | None]
    unread: list[ReportUnread]


class ReportUnread(TypedDict):
    address: NotRequired[str | None]
    reason: str


type Request = RequestPostgres | RequestBucket | RequestCache | RequestKv | RequestStream | RequestQueue | RequestReceive | RequestIdentity | RequestProcess


class RequestBucket(TypedDict):
    bucket: Bucket


class RequestCache(TypedDict):
    cache: ResourceOptions


class RequestIdentity(TypedDict):
    identity: RequestIdentityIdentity


class RequestIdentityIdentity(TypedDict):
    callback: NotRequired[str | None]


class RequestKv(TypedDict):
    kv: ResourceOptions


class RequestPostgres(TypedDict):
    postgres: Postgres


class RequestProcess(TypedDict):
    process: str


class RequestQueue(TypedDict):
    queue: Queue


class RequestReceive(TypedDict):
    receive: Receive


class RequestStream(TypedDict):
    stream: Stream


class Reservation(TypedDict):
    account: str
    available: int
    id: str
    observed: str
    zone: str


class ReservedAddress(TypedDict):
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    credential: NotRequired[str | None]
    detached: bool
    existing: NotRequired[str | None]
    family: AddressFamily
    id: str
    interface: NotRequired[str | None]
    mark: NotRequired[str | None]
    on: str
    protect: NotRequired[bool]
    resourceGroup: NotRequired[str | None]


type Resource = ResourceService | ResourceProcess | ResourceUnresolved


class ResourceKey(TypedDict):
    network: str
    part: Part


type ResourceKind = Literal["postgres", "bucket", "cache", "kv", "stream", "identity"]


class ResourceOptions(TypedDict):
    aliases: NotRequired[list[str]]
    protect: NotRequired[bool]


class ResourceProcess(TypedDict):
    category: ServiceKind
    process: str
    role: str | None
    variables: list[str]


class ResourceService(TypedDict):
    category: ServiceKind
    instance: str
    owner: str
    role: str | None
    variables: list[str]


class ResourceUnresolved(TypedDict):
    category: ServiceKind
    role: str | None
    unresolved: str
    variables: list[str]


type Restart = Literal["never", "on-failure", "always"]


class Restorable(TypedDict):
    backups: list[Backup]
    instance: str
    provider: Provider
    server: str


class Restoration(TypedDict):
    backend: str
    environment: str
    id: str
    keepUntil: str
    resources: NotRequired[list[DataRestoration]]
    restores: list[Restoring]
    scope: RestoreScope
    store: Store


type RestoreCondition = RestoreConditionIfNoneMatchAny | RestoreConditionIfMatchEtag


class RestoreConditionIfMatchEtag(TypedDict):
    enforcement: Enforcement
    header: Literal["ifMatchEtag"]


class RestoreConditionIfNoneMatchAny(TypedDict):
    enforcement: Enforcement
    header: Literal["ifNoneMatchAny"]


class RestoreConditions(TypedDict):
    add: UploadConditions | None
    deleteObject: RestoreCondition | None
    etagOmissions: list[ObjectProperty]
    replace: UploadConditions | None
    store: BucketStore


type RestoreReport = RestoreReportReceipt | RestoreReportLocalPlan | RestoreReportServiceRestored | RestoreReportResourcePlan | RestoreReportResourceRestored | RestoreReportHostedPlan | RestoreReportRestored | RestoreReportHostedBackups


class RestoreReportHostedBackups(TypedDict):
    kind: Literal["hostedBackups"]
    value: Restorable


class RestoreReportHostedPlan(TypedDict):
    kind: Literal["hostedPlan"]
    value: RestoreReportHostedPlanRestoration


class RestoreReportHostedPlanRestoration(TypedDict):
    address: str
    backend: str
    databases: list[str]
    environment: str
    instance: str
    order: Order
    provider: Provider


class RestoreReportLocalPlan(TypedDict):
    kind: Literal["localPlan"]
    value: Restoration


class RestoreReportReceipt(TypedDict):
    kind: Literal["receipt"]
    value: RunHandle


class RestoreReportResourcePlan(TypedDict):
    kind: Literal["resourcePlan"]
    value: DataRestoration


class RestoreReportResourceRestored(TypedDict):
    kind: Literal["resourceRestored"]
    value: DataRestored


class RestoreReportRestored(TypedDict):
    kind: Literal["restored"]
    value: Restored


class RestoreReportServiceRestored(TypedDict):
    kind: Literal["serviceRestored"]
    value: RestoredService


type RestoreScope = Literal["database", "allDatabases", "machineRecovery"]


class Restored(TypedDict):
    failures: list[str]
    former: Recorded
    instance: str
    machines: dict[str, MachineApplied]
    plan: Plan
    release: DeploymentIdentity | None
    released: list[str]
    removed: list[str]
    server: Recorded
    withheld: dict[str, list[str]]


class RestoredService(TypedDict):
    applied: NotRequired[Applied | None]
    backend: str
    environment: str
    id: str
    keepUntil: str
    resources: NotRequired[list[DataRestoration]]
    restores: list[Restoring]
    retained: list[RetainedDatabase]
    scope: RestoreScope
    store: Store
    verified: NotRequired[dict[str, VerifiedRestore]]


class Restoring(TypedDict):
    archive: Archive
    database: Database
    difference: RestoringDifference
    machine: str
    recovery: NotRequired[str | None]
    resources: list[str]
    target: RestoringTarget


type RestoringDifference = RestoringDifferencePostgres | RestoringDifferenceKeyValue


class RestoringDifferenceKeyValue(TypedDict):
    archivedKeys: int
    currentKeys: int
    kind: Literal["keyValue"]


class RestoringDifferencePostgres(TypedDict):
    bytes: int
    kind: Literal["postgres"]
    objects: list[ObjectDifference]
    reader: ArchiveReader
    requiredBytes: int
    sourceSystem: int


type RestoringTarget = RestoringTargetPostgres | RestoringTargetKeyValue


class RestoringTargetKeyValue(TypedDict):
    container: str
    engine: RestoringTargetKeyValueEngine
    kind: Literal["keyValue"]
    volume: Retained


type RestoringTargetKeyValueEngine = Literal["valkey", "redis"]


class RestoringTargetPostgres(TypedDict):
    kind: Literal["postgres"]
    limit: int
    oid: int
    system: int


type Restriction = RestrictionUnversioned | RestrictionUnlisted | RestrictionRestricted


class RestrictionRestricted(TypedDict):
    restricted: RestrictionRestrictedRestricted


class RestrictionRestrictedRestricted(TypedDict):
    reason: str


class RestrictionUnlisted(TypedDict):
    unlisted: RestrictionUnlistedUnlisted


class RestrictionUnlistedUnlisted(TypedDict):
    major: int


type RestrictionUnversioned = Literal["unversioned"]


type ResultOfNullOrString = ResultOfNullOrStringOk | ResultOfNullOrStringErr


class ResultOfNullOrStringErr(TypedDict):
    Err: str


class ResultOfNullOrStringOk(TypedDict):
    Ok: None


type ResultOfOutputsOrString = ResultOfOutputsOrStringOk | ResultOfOutputsOrStringErr


class ResultOfOutputsOrStringErr(TypedDict):
    Err: str


class ResultOfOutputsOrStringOk(TypedDict):
    Ok: Outputs


class Resumed(TypedDict):
    environment: str
    rollback: str | None


class Retained(TypedDict):
    backing: NotRequired[Backing | None]
    created: str | None
    local: NotRequired[LocalVolume | None]
    volume: str


class RetainedDatabase(TypedDict):
    database: Database
    location: str


class RetireMachine(TypedDict):
    capacity: EnvironmentMachinesMachineCapacity
    machine: str
    providerId: str
    storage: StorageDisposition


class Retirement(TypedDict):
    actions: list[list[Target | Effect]]
    backend: str
    basis: dict[str, str]
    engines: dict[str, str]
    environment: str
    graph: list[Change]
    moves: dict[str, str]
    outcomes: list[ApplyReportRemovedAppliedOutcomesOutcome]
    selection: Selection


class ReviewedRelease(TypedDict):
    fingerprint: str
    scope: Scope


class Revision(TypedDict):
    at: str
    id: str


type Rewritten = RewrittenMoved | RewrittenShared


RewrittenMoved = TypedDict("RewrittenMoved", {
    "backend": "str",
    "completed": "list[Partition]",
    "from": "Store | None",
    "remaining": "list[Partition]",
    "to": "Store | None",
})


class RewrittenShared(TypedDict):
    backend: str
    completed: list[Partition]
    readers: str
    remaining: list[Partition]


type Role = Literal["primary", "replica", "unknown"]


class Rollback(TypedDict):
    apps: dict[str, RollbackAppsRestored]
    backend: str
    basis: str
    environment: str
    moves: dict[str, str]
    release: Revision | None
    selected: list[str]


RollbackAppsRestored = TypedDict("RollbackAppsRestored", {
    "from": "str | None",
    "to": "str | None",
})


class RollbackInput(TypedDict):
    environment: str
    out: NotRequired[str | None]
    to: NotRequired[str | None]


type RollbackReport = RollbackReportReceipt | RollbackReportPlan | RollbackReportApplied | RollbackReportPartialPlan


class RollbackReportApplied(TypedDict):
    kind: Literal["applied"]
    value: Applied


class RollbackReportPartialPlan(TypedDict):
    kind: Literal["partialPlan"]
    value: Plan


class RollbackReportPlan(TypedDict):
    kind: Literal["plan"]
    value: Rollback


class RollbackReportReceipt(TypedDict):
    kind: Literal["receipt"]
    value: RunHandle


class RotateInput(TypedDict):
    addresses: NotRequired[list[str]]
    environment: str
    id: NotRequired[str | None]


class Rotated(TypedDict):
    addresses: list[str]
    apps: list[str]
    environment: str
    id: str
    phase: RotatedPhase
    unsupported: dict[str, str]
    workloads: list[str]


type RotatedPhase = Literal["issuing", "moving", "retiring", "complete"]


class Route(TypedDict):
    destination: IpNet
    id: str
    nextHop: NextHop | None
    owned: bool
    ready: bool


class RouteStatistics(TypedDict):
    baseline: Latency | None
    change: LatencyChange | None
    deployment: NotRequired[str | None]
    environment: str | None
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    kind: str
    latency: Latency | None
    method: str | None
    namespace: str | None
    route: str | None
    service: str | None
    version: NotRequired[str | None]


class RouteTable(TypedDict):
    inherited: list[Route]
    network: str
    routes: list[Route]
    subnets: list[str]


class Routes(TypedDict):
    advertised: list[str]
    enabled: list[str]


type Run = Literal["continuous", "manual"]


class RunCancelInput(TypedDict):
    after: NotRequired[int | None]
    environment: NotRequired[str]
    id: str


class RunEvent(TypedDict):
    address: str
    at: str
    attempt: int
    phase: Phase
    sequence: int


class RunFollowInput(TypedDict):
    after: NotRequired[int | None]
    environment: NotRequired[str]
    id: str


class RunHandle(TypedDict):
    environment: str
    id: str


class RunReport(TypedDict):
    cursor: int
    end: int | None
    environment: str
    events: list[RunEvent]
    id: str
    status: RunState
    supersedes: str | None
    updatedAt: str


class RunResumeInput(TypedDict):
    after: NotRequired[int | None]
    environment: NotRequired[str]
    id: str


type RunState = RunStateQueued | RunStateRunning | RunStateCancelling | RunStateSucceeded | RunStateFailed | RunStateCancelled


class RunStateCancelled(TypedDict):
    failure: Failure[ApplyReport] | None
    state: Literal["cancelled"]


class RunStateCancelling(TypedDict):
    state: Literal["cancelling"]


class RunStateFailed(TypedDict):
    failure: Failure[ApplyReport]
    state: Literal["failed"]


class RunStateQueued(TypedDict):
    state: Literal["queued"]


class RunStateRunning(TypedDict):
    attempt: int
    state: Literal["running"]
    worker: str


class RunStateSucceeded(TypedDict):
    result: ApplyReport
    state: Literal["succeeded"]


class S3Compatible(TypedDict):
    bucket: str
    credential: NotRequired[str | None]
    endpoint: str
    region: str


class Sample(TypedDict):
    age: str
    at: str
    rate: float | None
    value: float | None


class SampleFailure(TypedDict):
    error: str
    observed: str
    source: str
    subject: str


class Schedule(TypedDict):
    cron: str
    missed: MissedTimes
    overlap: Overlap


class Schema(TypedDict):
    digest: str
    instance: str
    owner: str


type SchemaRisk = Literal["drop-schema", "drop-table", "drop-column", "drop-sequence", "drop-type", "alter-column-type", "restart-sequence", "expose-rows"]


class Scope(TypedDict):
    read: list[str]
    write: list[str]


class Scrape(TypedDict):
    endpoint: str
    instance: NotRequired[str | None]
    maximum: NotRequired[str | None]
    service: str
    timeout: NotRequired[str | None]


type SealedFileIdentity = str | SealedFileIdentityFile


class SealedFileIdentityFile(TypedDict):
    file: str


type SecretSource = SecretSourceEnvironmentSecrets | SecretSourceSealedFile | SecretSourceDopplerProject | SecretSourceAwsSecretsManager | SecretSourceGoogleSecretManager | SecretSourceAzureKeyVault | SecretSourceOpenBao


SecretSourceAwsSecretsManager = TypedDict("SecretSourceAwsSecretsManager", {
    "aws.secretsManager": "SecretSourceAwsSecretsManagerAwsSecretsManager",
})


class SecretSourceAwsSecretsManagerAwsSecretsManager(TypedDict):
    credential: NotRequired[str | None]
    region: NotRequired[str | None]
    secret: str
    stage: NotRequired[str | None]


SecretSourceAzureKeyVault = TypedDict("SecretSourceAzureKeyVault", {
    "azure.keyVault": "SecretSourceAzureKeyVaultAzureKeyVault",
})


class SecretSourceAzureKeyVaultAzureKeyVault(TypedDict):
    credential: NotRequired[str | None]
    secret: str
    vault: str
    version: NotRequired[str | None]


SecretSourceDopplerProject = TypedDict("SecretSourceDopplerProject", {
    "doppler.project": "SecretSourceDopplerProjectDopplerProject",
})


class SecretSourceDopplerProjectDopplerProject(TypedDict):
    config: str
    project: str
    token: NotRequired[str | None]


class SecretSourceEnvironmentSecrets(TypedDict):
    environmentSecrets: SecretSourceEnvironmentSecretsEnvironmentSecrets


class SecretSourceEnvironmentSecretsEnvironmentSecrets(TypedDict):
    pass


SecretSourceGoogleSecretManager = TypedDict("SecretSourceGoogleSecretManager", {
    "google.secretManager": "SecretSourceGoogleSecretManagerGoogleSecretManager",
})


class SecretSourceGoogleSecretManagerGoogleSecretManager(TypedDict):
    credential: NotRequired[str | None]
    endpoint: NotRequired[str | None]
    secret: str
    version: NotRequired[str | None]


class SecretSourceOpenBao(TypedDict):
    openBao: SecretSourceOpenBaoOpenBao


class SecretSourceOpenBaoOpenBao(TypedDict):
    endpoint: str
    mount: str
    namespace: NotRequired[str | None]
    path: str
    token: NotRequired[str | None]
    version: NotRequired[int | None]


class SecretSourceSealedFile(TypedDict):
    sealedFile: SecretSourceSealedFileSealedFile


class SecretSourceSealedFileSealedFile(TypedDict):
    file: str
    identity: SealedFileIdentity


class SecretSources(TypedDict):
    application: NotRequired[SecretSource | None]
    state: NotRequired[SecretSource | None]
    suppliers: NotRequired[SecretSource | None]


type Selection = SelectionWorkloads | SelectionObsolete


class SelectionObsolete(TypedDict):
    obsolete: SelectionObsoleteObsolete


class SelectionObsoleteObsolete(TypedDict):
    data: list[str]


type SelectionWorkloads = Literal["workloads"]


type SelfHostedService = Literal["redis", "rustfs"]


class Server(TypedDict):
    capacity: Capacity | None
    connectionName: NotRequired[str | None]
    endpoints: list[Endpoint]
    engine: Software
    managedAdministrator: bool
    network: str | None
    role: Role
    sources: list[Source] | None
    state: ServerState | None
    version: str | None
    zone: NotRequired[str | None]


class ServerSample(TypedDict):
    archives: ArchiverActivity | None
    backends: list[Backends]
    checkpoints: Checkpoints
    checksums: Checksums | None
    databases: dict[str, DatabaseActivity]
    exhausted_roles: dict[str, int]
    has_monitor_privileges: bool
    lock_waits: dict[str, LockActivity]
    maintenance: list[str]
    max_connections: int
    oldest_lock_wait: LockWait | None
    oldest_statement: LockWaitBlockerSession | None
    oldest_transaction: LockWaitBlockerSession | None
    pending_restart: list[str]
    prepared: list[PreparedTransaction]
    reserved_connections: int
    senders: list[WalSender]
    slots: list[Slot]
    standby: Standby | None
    time: str
    version: int
    wal: WalActivity


type ServerState = str


type ServerStateDeleting = Literal["deleting"]


class Service(TypedDict):
    bridge: dict[str, str]
    category: ServiceKind
    cpus: NotRequired[float | None]
    declared: NotRequired[str | None]
    memory: NotRequired[str | None]
    name: str
    placed: InstancePlacement
    proxy: str | None
    ready: dict[str, Ready]
    roles: dict[str, dict[str, list[str]]]
    settings: NotRequired[dict[str, SettingValue]]
    shares: list[Share]
    volume: NotRequired[str | None]


type ServiceEngine = Literal["postgres", "valkey", "redis", "seaweedfs", "rustfs", "traefik", "zitadel", "cloudflared"]


class ServiceIdentity(TypedDict):
    deployment: NotRequired[str | None]
    environment: str | None
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    namespace: str | None
    service: str | None
    version: NotRequired[str | None]


type ServiceKind = ServiceKindName | ResourceKind


type ServiceKindName = Literal["queue", "process", "reverse-proxy"]


class ServiceLevelObjective(TypedDict):
    interval: Duration
    name: str
    target: float
    window: Duration


class ServiceStatus(TypedDict):
    active: ActiveState | None
    drop_ins: list[str]
    enabled: bool | None
    exited_at: NotRequired[str | None]
    finished: bool
    fragment: str | None
    last: NotRequired[str | None]
    masked: bool
    needs_reload: bool
    next: NotRequired[str | None]
    process: ProcessState
    restarts: int | None
    result: NotRequired[str | None]
    since: NotRequired[str | None]


class Session(TypedDict):
    earlier: list[Launch]
    failures: list[str]
    files: list[str]
    machines: dict[str, MachineApplied]
    moved: list[MovedPort]
    ports: dict[str, dict[str, int]]
    processes: list[Launch]
    release: DeploymentIdentity | None
    released: list[str]
    removed: list[str]
    withheld: dict[str, list[str]]


type Setting = SettingSecret | SettingLocalSetting | SettingValue


class SettingChanges(TypedDict):
    loaded: bool
    reconnect: list[str]
    reload: list[str]
    restart: list[str]


class SettingLocalSetting(TypedDict):
    localSetting: SettingLocalSettingLocalSetting


class SettingLocalSettingLocalSetting(TypedDict):
    local: SettingValue
    value: SettingValue


class SettingSecret(TypedDict):
    secret: SettingSecretSecret


class SettingSecretSecret(TypedDict):
    name: NotRequired[str | None]


type SettingSource = SettingSourceName | SettingSourceInput


class SettingSourceInput(TypedDict):
    input: str


type SettingSourceName = Literal["environment", "local", "declaration"]


type SettingValue = str | int | bool


class Settings(TypedDict):
    branch: NotRequired[str | None]
    environment: NotRequired[str | None]
    preview: NotRequired[str | None]
    previewFor: NotRequired[str | None]
    repository: NotRequired[str | None]


type Settlement = SettlementName | SettlementKept | SettlementUnavailable


class SettlementKept(TypedDict):
    kept: SettlementKeptKeptReason


type SettlementKeptKeptReason = SettlementKeptKeptReasonName | SettlementKeptKeptReasonData | SettlementKeptKeptReasonStored | SettlementKeptKeptReasonAttached | SettlementKeptKeptReasonProtected | SettlementKeptKeptReasonHolding | SettlementKeptKeptReasonMoving | SettlementKeptKeptReasonUnretired | SettlementKeptKeptReasonUnnamed | SettlementKeptKeptReasonStated


class SettlementKeptKeptReasonAttached(TypedDict):
    attached: list[str]


class SettlementKeptKeptReasonData(TypedDict):
    data: list[str]


class SettlementKeptKeptReasonHolding(TypedDict):
    holding: list[str]


class SettlementKeptKeptReasonMoving(TypedDict):
    moving: list[str]


type SettlementKeptKeptReasonName = Literal["declared", "session", "ingress", "ingress-owner", "recovery", "transition", "unidentified", "auto-remove", "vanished", "undeclared", "ordered"]


class SettlementKeptKeptReasonProtected(TypedDict):
    protected: str


class SettlementKeptKeptReasonStated(TypedDict):
    stated: str


class SettlementKeptKeptReasonStored(TypedDict):
    stored: str | None


class SettlementKeptKeptReasonUnnamed(TypedDict):
    unnamed: str


class SettlementKeptKeptReasonUnretired(TypedDict):
    unretired: str


type SettlementName = Literal["removed", "absent", "forgotten", "emptied"]


class SettlementUnavailable(TypedDict):
    unavailable: str


type Severity = Literal["info", "warning", "error", "critical"]


type Share = ShareDatabase | ShareBucket | SharePrefix | ShareIdentity


class ShareBucket(TypedDict):
    adopt: NotRequired[str | None]
    existing: NotRequired[str | None]
    expire: str | None
    kind: Literal["bucket"]
    lock: bool
    mark: NotRequired[str | None]
    name: str
    origins: list[str]
    owner: str
    public: bool
    replicas: int


type ShareCredentials = ShareCredentialsLogin | ShareCredentialsKey


class ShareCredentialsKey(TypedDict):
    key: ShareCredentialsKeyKey


class ShareCredentialsKeyKey(TypedDict):
    id: str
    secret: str


class ShareCredentialsLogin(TypedDict):
    login: ShareCredentialsLoginLogin


class ShareCredentialsLoginLogin(TypedDict):
    password: str


class ShareDatabase(TypedDict):
    adopt: NotRequired[str | None]
    existing: NotRequired[str | None]
    extensions: list[Extension]
    kind: Literal["database"]
    limits: PostgresLimits
    mark: NotRequired[str | None]
    name: str
    owner: str
    queues: list[MessageBinding]
    replicas: int
    settings: dict[str, SettingValue]
    streams: list[MessageBinding]
    structure: Structure | None


class ShareIdentity(TypedDict):
    adopt: NotRequired[str | None]
    callback: NotRequired[str | None]
    existing: NotRequired[str | None]
    kind: Literal["identity"]
    mark: NotRequired[str | None]
    name: str
    owner: str
    replicas: int


class SharePrefix(TypedDict):
    adopt: NotRequired[str | None]
    existing: NotRequired[str | None]
    kind: Literal["prefix"]
    mark: NotRequired[str | None]
    name: str
    owner: str
    replicas: int


type Signal = Literal["HUP", "INT", "QUIT", "KILL", "USR1", "USR2", "TERM", "WINCH"]


class SignalLimit(TypedDict):
    age: str
    backlog: str
    size: NotRequired[str | None]


class SignalRetention(TypedDict):
    logs: SignalLimit
    metrics: SignalLimit
    traces: SignalLimit


class Silence(TypedDict):
    created: str
    definition: str
    id: str
    reason: str | None
    rule: str | None
    subject: dict[str, str]
    until: str


type Skip = Literal["missed", "overlap", "removed", "recovery"]


class Slot(TypedDict):
    inactive: float | None
    invalidation_reason: str | None
    name: str
    retained_wal_bytes: int | None
    safe_wal_bytes: int | None
    state: SlotState


type SlotState = Literal["active", "synced", "inactive", "invalid"]


class Snapshot(TypedDict):
    bytes: int | None
    created_at: str | None
    source: str | None


type SnapshotSource = str


type Software = str


type Source = SourceNetwork | SourceMachine | SourceTag | SourceSecurityGroup | SourceOther


class SourceMachine(TypedDict):
    machine: str


class SourceNetwork(TypedDict):
    network: IpNet


class SourceOther(TypedDict):
    other: str


class SourceSecurityGroup(TypedDict):
    securityGroup: str


class SourceTag(TypedDict):
    tag: str


class Ssh(TypedDict):
    host: str
    port: NotRequired[int | None]
    user: NotRequired[str | None]


class SshAlgorithms(TypedDict):
    cipher: list[str]
    compression: list[str]
    hostKey: list[str]
    keyExchange: list[str]
    mac: list[str]


type SshIdentity = SshIdentitySshAgent | SshIdentitySshCertificate


class SshIdentitySshAgent(TypedDict):
    sshAgent: SshIdentitySshAgentSshAgent


class SshIdentitySshAgentSshAgent(TypedDict):
    key: NotRequired[str | None]
    socket: NotRequired[str | None]


class SshIdentitySshCertificate(TypedDict):
    sshCertificate: SshIdentitySshCertificateSshCertificate


class SshIdentitySshCertificateSshCertificate(TypedDict):
    certificate: str


type Stage = Literal["workload", "service-frontend", "service"]


class Standby(TypedDict):
    is_disconnected: bool
    receiver: str | None
    replay_backlog_bytes: int | None
    replay_delay: float | None


type Standing = StandingName | StandingRefused


type StandingName = Literal["settled", "underway", "differs"]


class StandingRefused(TypedDict):
    refused: Refusal


type Start = Literal["boot", "login", "manual"]


type State = Literal["pending", "active", "stale", "deleting"]


class StateAdoptInput(TypedDict):
    environment: str
    machine: str


type StateDestination = StateDestinationLocal | Store


type StateDestinationLocal = Literal["local"]


class StateHistory(TypedDict):
    environment: str
    revisions: list[Committed]


class StateHistoryInput(TypedDict):
    environment: str
    limit: NotRequired[int | None]


class StateInspectInput(TypedDict):
    environment: str


class StateMoveInput(TypedDict):
    to: StateDestination


class StateRecord(TypedDict):
    applied: DeploymentIdentity | None
    basis: str
    contents: WithheldSnapshot
    pending: DeploymentIdentity | None
    revisions: list[Committed]
    rotation: NotRequired[Rotated | None]


class StateRepairInput(TypedDict):
    environment: str
    machine: NotRequired[str | None]


class StateSettleInput(TypedDict):
    absent: NotRequired[bool]
    environment: str
    id: NotRequired[str | None]
    request: str


class StateShareInput(TypedDict):
    readers: str


class StateUnlockInput(TypedDict):
    addresses: NotRequired[list[str]]
    environment: str


class Statement(TypedDict):
    balances: NotRequired[list[Balance]]
    billingAccountId: str | None
    billingPeriod: RangeOfString
    charges: list[StatementChargesCharge]
    projectBilling: NotRequired[ProjectBilling | None]
    provider: Provider
    subscriptions: NotRequired[list[Subscription]]
    warnings: list[str]


class StatementChargesCharge(TypedDict):
    billedCost: str
    billingCurrency: str
    chargeCategory: ChargeCategory
    chargeDescription: str | None
    chargePeriodStart: str
    consumedQuantity: str | None
    consumedUnit: str | None
    estimated: bool
    owner: Owner | None
    regionId: str | None
    resourceGroup: str | None
    resourceId: str | None
    serviceName: str | None
    skuId: str | None
    subAccountId: str | None


class StaticRoute(TypedDict):
    to: IpNet
    via: str


class Statistics(TypedDict):
    at: str
    consumer_groups: list[GroupStatistics]
    draining_workers: list[DrainingWorker]
    outboxes: list[OutboxStatistics]
    queues: list[QueueStatistics]
    streams: list[StreamStatistics]


class Status(TypedDict):
    desiredVersion: str | None
    environment: str
    leader: str | None
    machines: dict[str, MachineStatus]


type Stays = StaysName | StaysProtected


type StaysName = Literal["undeclared", "data", "awaited", "read", "former"]


class StaysProtected(TypedDict):
    protected: str


class Stop(TypedDict):
    signal: NotRequired[Signal | None]
    within: str


type Storage = StorageIncluded | StorageLocal | StorageAttachmentLimit


StorageAttachmentLimit = TypedDict("StorageAttachmentLimit", {
    "attachment-limit": "StorageAttachmentLimitAttachmentLimit",
})


class StorageAttachmentLimitAttachmentLimit(TypedDict):
    devices: int | None
    total_bytes: int


type StorageDisposition = Literal["retain", "delete"]


class StorageIncluded(TypedDict):
    included: int


class StorageLocal(TypedDict):
    local: int


type Store = StoreAwsS3 | StoreCloudflareR2 | StoreBackblazeB2 | StoreGoogleStorage | StoreAzureBlob | StoreS3Compatible | StorePostgresStore


StoreAwsS3 = TypedDict("StoreAwsS3", {
    "aws.s3": "AwsS3",
})


StoreAzureBlob = TypedDict("StoreAzureBlob", {
    "azure.blob": "AzureBlob",
})


StoreBackblazeB2 = TypedDict("StoreBackblazeB2", {
    "backblaze.b2": "AccountBucket",
})


StoreCloudflareR2 = TypedDict("StoreCloudflareR2", {
    "cloudflare.r2": "AccountBucket",
})


StoreGoogleStorage = TypedDict("StoreGoogleStorage", {
    "google.storage": "AccountBucket",
})


class StorePostgresStore(TypedDict):
    postgresStore: PostgresStore


class StoreS3Compatible(TypedDict):
    s3Compatible: S3Compatible


class StoredBatch(TypedDict):
    batch: Batch
    received: str
    sequence: int
    traces: list[str]


class StoredSeries(TypedDict):
    attributes: dict[str, JsonValue]
    instrument: Instrument
    name: str
    resource: dict[str, JsonValue]
    samples: list[Sample]
    unit: str


class StoredSignal(TypedDict):
    sequence: int | None
    signal: TelemetrySignal


class Stream(TypedDict):
    aliases: NotRequired[list[str]]
    database: NotRequired[str | None]
    entriesPerPartition: NotRequired[int | None]
    message: NotRequired[Message | None]
    protect: NotRequired[bool]
    retention: str
    size: NotRequired[str | None]


class StreamOrigin(TypedDict):
    group: str
    position: int


class StreamStatistics(TypedDict):
    name: str
    next_position: int
    partition_size: int
    paused: bool
    pending: int
    retired: bool


class Structure(TypedDict):
    allow: list[SchemaRisk]
    folder: str
    lockTimeout: str


class Subject(TypedDict):
    name: str
    service: str


class Subnet(TypedDict):
    assigns_ipv6: bool
    default: bool
    location: str | None
    network: str
    prefixes: list[IpNet]


class Subscription(TypedDict):
    billingPeriod: int | None
    billingPeriodUnit: str | None
    createdAt: str | None
    currencyCode: str | None
    expiresAt: str | None
    id: str
    isAutoRenewed: bool | None
    name: str | None
    nextBillingAt: str | None
    renewalPrice: str | None
    status: str | None
    totalPrice: str | None
    upgradePrices: list[UpgradePrice] | None


class SuggestedArguments(TypedDict):
    environment: str


type SuggestedCall = SuggestedCallPlan | SuggestedCallDestroy | SuggestedCallStateInspect | SuggestedCallStateHistory | SuggestedCallStateRepair | SuggestedCallBackupList


class SuggestedCallBackupList(TypedDict):
    arguments: SuggestedArguments
    directory: NotRequired[str | None]
    name: Literal["backup list"]


class SuggestedCallDestroy(TypedDict):
    arguments: SuggestedRemoval
    directory: NotRequired[str | None]
    name: Literal["destroy"]


class SuggestedCallPlan(TypedDict):
    arguments: SuggestedArguments
    directory: NotRequired[str | None]
    name: Literal["plan"]


class SuggestedCallStateHistory(TypedDict):
    arguments: SuggestedArguments
    directory: NotRequired[str | None]
    name: Literal["state history"]


class SuggestedCallStateInspect(TypedDict):
    arguments: SuggestedArguments
    directory: NotRequired[str | None]
    name: Literal["state inspect"]


class SuggestedCallStateRepair(TypedDict):
    arguments: SuggestedArguments
    directory: NotRequired[str | None]
    name: Literal["state repair"]


type SuggestedRemoval = SuggestedRemovalObsolete | SuggestedRemovalWorkloads


class SuggestedRemovalObsolete(TypedDict):
    delete: list[str]
    environment: str


class SuggestedRemovalWorkloads(TypedDict):
    environment: str
    workloads: Literal[True]


class Summary(TypedDict):
    environment: str
    expires: str
    phase: SummaryPhase
    production: str
    pull: int
    repository: int
    revision: str
    template: str
    urls: list[str]


type SummaryPhase = Literal["preparing", "ready", "removing"]


class Supervision(TypedDict):
    attempts: Attempts
    ready: NotRequired[Readiness | None]
    restart: Restart
    start: Start
    stop: Stop


class Survey(TypedDict):
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]
    managed: list[str]
    resources: list[Surveyed]


class Surveyed(TypedDict):
    declared: NotRequired[list[list[str | Standing]]]
    failure: NotRequired[str | None]
    holder: Holder
    identity: Identity
    location: Location
    name: NotRequired[str | None]
    observed: Address
    owner: NotRequired[Owner | None]
    ready: bool
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class Swap(TypedDict):
    freeBytes: int
    totalBytes: int


class SystemPackages(TypedDict):
    builder: list[str]
    runtime: list[str]


type Target = TargetResource | TargetContainer | TargetNetwork | TargetVolume


class TargetContainer(TypedDict):
    container: TargetContainerContainer


class TargetContainerContainer(TypedDict):
    id: str
    machine: str
    name: str


class TargetNetwork(TypedDict):
    network: TargetNetworkNetwork


class TargetNetworkNetwork(TypedDict):
    id: str
    machine: str
    name: str


class TargetResource(TypedDict):
    resource: str


class TargetVolume(TypedDict):
    volume: TargetVolumeVolume


class TargetVolumeVolume(TypedDict):
    machine: str
    name: str


class TaskRun(TypedDict):
    at: str
    cause: str | None
    container: str
    exit: int | None
    machine: str | None
    purpose: Purpose
    timeout: str | None


class Telemetry(TypedDict):
    endpoint: str
    headers: dict[str, str]
    logs: NotRequired[Otlp | None]
    metrics: NotRequired[Otlp | None]
    protocol: NotRequired[OtlpProtocol | None]
    request: NotRequired[str | None]
    response: NotRequired[str | None]
    traces: NotRequired[Otlp | None]


class TelemetryAlert(TypedDict):
    evidence: ThresholdState
    firing: bool | None
    rule: str
    subject: dict[str, str]


class TelemetryAlertInput(TypedDict):
    end: NotRequired[list[str]]
    environment: str
    history: NotRequired[str | None]
    until: NotRequired[str | None]
    webhook: NotRequired[str | None]
    webhookTimeout: NotRequired[str]


class TelemetryProbeInput(TypedDict):
    endpoint: str
    expectFrom: NotRequired[str | None]
    expectTo: NotRequired[str | None]
    headers: NotRequired[list[str]]
    history: NotRequired[str | None]
    identity: ProbeArguments
    method: NotRequired[str | None]
    timeout: NotRequired[str | None]


class TelemetryQueryInput(TypedDict):
    baseline: NotRequired[str | None]
    before: NotRequired[int | None]
    contains: NotRequired[str | None]
    deployment: NotRequired[str | None]
    environment: NotRequired[str | None]
    history: NotRequired[str | None]
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    kind: NotRequired[QueryKind | None]
    limit: NotRequired[int | None]
    metric: NotRequired[str | None]
    namespace: NotRequired[str | None]
    route: NotRequired[str | None]
    service: NotRequired[str | None]
    severity: NotRequired[LogSeverity | None]
    shared: NotRequired[str | None]
    signal: NotRequired[TelemetrySignal | None]
    since: NotRequired[str | None]
    step: NotRequired[str | None]
    trace: NotRequired[str | None]
    until: NotRequired[str | None]


class TelemetryReleasesInput(TypedDict):
    environment: str
    history: NotRequired[str | None]
    otlp: NotRequired[bool]


class TelemetryRetentionInput(TypedDict):
    abandon: NotRequired[str | None]
    age: NotRequired[str | None]
    checks: NotRequired[str | None]
    history: NotRequired[str | None]
    signal: NotRequired[TelemetrySignal | None]


type TelemetrySignal = Literal["metrics", "logs", "traces"]


class TelemetrySloInput(TypedDict):
    alerts: NotRequired[list[str]]
    history: NotRequired[str | None]
    identity: ProbeArguments
    objective: str
    target: float
    until: NotRequired[str | None]
    webhook: NotRequired[str | None]
    webhookTimeout: NotRequired[str]
    window: NotRequired[str]


class ThresholdRule(TypedDict):
    bound: Bound
    held: Duration
    name: str


class ThresholdState(TypedDict):
    latest: list[str | float] | None
    rule: ThresholdRule
    since: str | None


class TimeoutSeconds(TypedDict):
    icmp: int | None
    tcp: int | None
    udp: int | None


class UnavailableReading(TypedDict):
    error: str


class Unread(TypedDict):
    machine: str
    reason: str


class UpInput(TypedDict):
    pass


class UpgradePrice(TypedDict):
    itemPriceId: str | None
    price: str | None


class Upkeep(TypedDict):
    files: dict[str, HostFile]
    firewall: bool
    packages: list[str]
    sysctls: dict[str, str]


class UploadConditions(TypedDict):
    completeMultipartUpload: RestoreCondition
    putObject: RestoreCondition


class Usage(TypedDict):
    ownBytes: int
    promisedBytes: int


type Verification = VerificationDatabase | VerificationResource


class VerificationDatabase(TypedDict):
    archive: NotRequired[str | None]
    database: Database
    kind: Literal["database"]
    machine: NotRequired[str | None]
    version: NotRequired[str | None]


class VerificationResource(TypedDict):
    archive: str
    bytes: int
    kind: Literal["resource"]
    machine: str | None
    resource: str
    version: str | None


class VerifiedRestore(TypedDict):
    changed: list[InventoryDifference]
    large_objects: int
    relations: int
    rows: int


type Visibility = Literal["public", "private"]


class Volume(TypedDict):
    disk: NotRequired[str | None]
    id: str
    on: NotRequired[str | None]


class Vpc(TypedDict):
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    blocks: list[IpNet]
    existing: NotRequired[str | None]
    id: str
    ipv6: bool
    mark: NotRequired[str | None]
    operators: NotRequired[list[IpNet]]
    peers: NotRequired[list[str]]
    protect: NotRequired[bool]
    provider: NotRequired[NetworkProvider | None]
    subnets: list[VpcSubnetsSubnet]


class VpcSubnetsSubnet(TypedDict):
    adopt: NotRequired[str | None]
    aliases: NotRequired[list[str]]
    cidr: IpNet
    existing: NotRequired[str | None]
    ipv6: bool
    location: NotRequired[str | None]
    machines: list[str]
    mark: NotRequired[str | None]
    nat: NotRequired[Nat | None]
    protect: NotRequired[bool]
    routes: list[StaticRoute]


class WalActivity(TypedDict):
    buffers_full: int
    bytes: int
    full_page_images: int
    records: int
    reset: str | None


class WalSender(TypedDict):
    application: str | None
    client: str
    flush_lag: float | None
    pid: int
    replay_lag: float | None
    replay_lag_bytes: int | None
    state: str | None
    sync_state: str | None
    write_lag: float | None


class Window(TypedDict):
    closes: str
    opens: str


class WithheldSnapshot(TypedDict):
    archive_owners: NotRequired[dict[str, str]]
    changed_by: NotRequired[dict[str, str]]
    checkout: NotRequired[Checkout | None]
    declared: NotRequired[Environment | None]
    hosts: NotRequired[dict[str, str]]
    last_runs: NotRequired[dict[str, TaskRun]]
    pending: NotRequired[dict[str, DeploymentIdentity]]
    records: NotRequired[dict[str, WithheldSnapshotRecordsRecord]]
    release_key: NotRequired[str | None]
    releases: NotRequired[dict[str, list[Committed]]]
    rollback_hold: NotRequired[str | None]
    services: NotRequired[WithheldSnapshotServicesRecord]
    stopped: NotRequired[bool]
    volumes: NotRequired[list[list[MountPoint | Retained]]]


class WithheldSnapshotRecordsRecord(TypedDict):
    latest: WithheldSnapshotRecordsRecordLatestRequest | None
    left: list[WithheldSnapshotRecordsRecordLatestRequest]
    standing: WithheldSnapshotRecordsRecordLatestRequest | None


class WithheldSnapshotRecordsRecordLatestRequest(TypedDict):
    action: Action
    at: str
    basis: str | None
    dependencies: list[str]
    ended: str | None
    id: str
    inputs: Outputs
    outcome: ResultOfOutputsOrString | None
    protected: bool
    receipt: JsonValue
    release: str | None
    scope: str | None
    work: JsonValue


class WithheldSnapshotServicesRecord(TypedDict):
    instances: dict[str, WithheldSnapshotServicesRecordInstancesInstance]


class WithheldSnapshotServicesRecordInstancesInstance(TypedDict):
    cpus: NotRequired[float | None]
    memory: NotRequired[str | None]
    ownership: NotRequired[Ownership | None]
    ports: dict[str, int]
    postgres: NotRequired[WithheldSnapshotServicesRecordInstancesInstancePostgresInstallation | None]
    secrets: dict[str, str]
    shares: dict[str, ShareCredentials]
    startup: NotRequired[dict[str, SettingValue]]
    system_identifier: NotRequired[int | None]
    volume: NotRequired[str | None]


class WithheldSnapshotServicesRecordInstancesInstancePostgresInstallation(TypedDict):
    databases: NotRequired[dict[str, str]]
    libraries: NotRequired[list[str]]
    spatial: bool


class WorkloadHistory(TypedDict):
    environment: str
    runs: list[WorkloadRun]
    workload: str


class WorkloadReceipt(TypedDict):
    environment: str
    run: WorkloadRun


class WorkloadRun(TypedDict):
    due: str | None
    id: str
    machine: str | None
    requested: str
    status: WorkloadRunStatus
    workload: str


class WorkloadRunInput(TypedDict):
    environment: NotRequired[str]
    id: NotRequired[str | None]
    workload: str


type WorkloadRunStatus = WorkloadRunStatusQueued | WorkloadRunStatusStarting | WorkloadRunStatusRunning | WorkloadRunStatusExited | WorkloadRunStatusSkipped | WorkloadRunStatusUnknown


class WorkloadRunStatusExited(TypedDict):
    code: int | None
    ended: str
    output: str | None
    reason: str | None
    signal: int | None
    state: Literal["exited"]
    timedOut: bool


class WorkloadRunStatusQueued(TypedDict):
    state: Literal["queued"]


class WorkloadRunStatusRunning(TypedDict):
    began: str
    state: Literal["running"]
    stopping: bool


class WorkloadRunStatusSkipped(TypedDict):
    reason: Skip
    state: Literal["skipped"]


class WorkloadRunStatusStarting(TypedDict):
    sent: str
    state: Literal["starting"]


class WorkloadRunStatusUnknown(TypedDict):
    output: str | None
    reason: str
    state: Literal["unknown"]


class WorkloadRunsInput(TypedDict):
    environment: NotRequired[str]
    limit: NotRequired[int]
    workload: str


class Written(TypedDict):
    files: list[str]
    kept: list[str]
    removed: list[str]


class Zone(TypedDict):
    account: str | None
    domain: str
    nameServers: list[str]
    provider: Provider | None
    status: str | None
    visibility: Visibility | None


_PROGRESS_PREFIX = "\u001e"
ALERT_ACKNOWLEDGE: Final[Operation[AlertAcknowledgeInput, AlertAcknowledgeReport]] = Operation("alert acknowledge")
ALERT_LIST: Final[Operation[AlertListInput, AlertListReport]] = Operation("alert list")
ALERT_SILENCE: Final[Operation[AlertSilenceInput, AlertSilenceReport]] = Operation("alert silence")
APPLY: Final[Operation[ApplyInput, ApplyReport]] = Operation("apply")
BACKUP_CREATE: Final[Operation[BackupCreateInput, BackupCreateBackups]] = Operation("backup create")
BACKUP_FORGET: Final[Operation[BackupForgetInput, ForgetReport]] = Operation("backup forget")
BACKUP_LIST: Final[Operation[BackupListInput, BackupCreateBackups]] = Operation("backup list")
BACKUP_PRUNE: Final[Operation[BackupPruneInput, Pruned]] = Operation("backup prune")
BACKUP_REMOVE: Final[Operation[BackupRemoveInput, RemoveReport]] = Operation("backup remove")
BACKUP_RESTORE: Final[Operation[BackupRestoreInput, RestoreReport]] = Operation("backup restore")
BACKUP_TEST: Final[Operation[BackupTestInput, Verification]] = Operation("backup test")
CONFIG: Final[Operation[ConfigInput, Backend]] = Operation("config")
CONNECT: Final[Operation[ConnectInput, Execution]] = Operation("connect")
CONTROLLER_INSTALL: Final[Operation[ControllerInstallInput, Status]] = Operation("controller install")
CONTROLLER_REMOVE: Final[Operation[ControllerRemoveInput, Status]] = Operation("controller remove")
CONTROLLER_STATUS: Final[Operation[ControllerStatusInput, Status]] = Operation("controller status")
CONTROLLER_UPDATE: Final[Operation[ControllerUpdateInput, Status]] = Operation("controller update")
COST: Final[Operation[CostInput, CostReport]] = Operation("cost")
DAEMON_RESTART: Final[Operation[DaemonRestartInput, DaemonRestartReport]] = Operation("daemon restart")
DAEMON_STATUS: Final[Operation[DaemonStatusInput, DaemonRestartReport]] = Operation("daemon status")
DELIVERY: Final[Operation[DeliveryInput, list[DeliveryReport]]] = Operation("delivery")
DESTROY: Final[Operation[DestroyInput, DestroyReport]] = Operation("destroy")
DRIFT: Final[Operation[DriftInput, Report]] = Operation("drift")
EXEC: Final[Operation[ExecInput, Execution]] = Operation("exec")
GENERATE: Final[Operation[GenerateInput, Written]] = Operation("generate")
INIT: Final[Operation[InitInput, InitInstallation]] = Operation("init")
INVENTORY: Final[Operation[InventoryInput, AccountInventory]] = Operation("inventory")
LOGS: Final[Operation[LogsInput, Execution]] = Operation("logs")
MAINTAIN: Final[Operation[MaintainInput, MaintenanceReport]] = Operation("maintain")
METRICS: Final[Operation[MetricsInput, MetricsCollection]] = Operation("metrics")
PLAN: Final[Operation[PlanInput, Plan]] = Operation("plan")
PREVIEW_LIST: Final[Operation[PreviewListInput, Listed]] = Operation("preview list")
PREVIEW_REMOVE: Final[Operation[PreviewRemoveInput, PreviewRemoveRemoved]] = Operation("preview remove")
PRUNE: Final[Operation[PruneInput, PruneRemoved]] = Operation("prune")
QUEUE_CANCEL: Final[Operation[QueueCancelInput, QueueReport[bool]]] = Operation("queue cancel")
QUEUE_CONFLICTS: Final[Operation[QueueConflictsInput, QueueReport[list[ConflictingMessage]]]] = Operation("queue conflicts")
QUEUE_DEAD: Final[Operation[QueueDeadInput, QueueReport[list[DeadLetter]]]] = Operation("queue dead")
QUEUE_DISCARD: Final[Operation[QueueDiscardInput, QueueReport[bool]]] = Operation("queue discard")
QUEUE_PAUSE: Final[Operation[QueuePauseInput, QueueReport[bool]]] = Operation("queue pause")
QUEUE_RELEASE: Final[Operation[QueueReleaseInput, QueueReport[bool]]] = Operation("queue release")
QUEUE_REPLAY: Final[Operation[QueueReplayInput, QueueReport[Replay]]] = Operation("queue replay")
QUEUE_RESOLVE: Final[Operation[QueueResolveInput, QueueReport[bool]]] = Operation("queue resolve")
QUEUE_SEEK: Final[Operation[QueueSeekInput, QueueReport[GroupChange]]] = Operation("queue seek")
QUEUE_STATUS: Final[Operation[QueueStatusInput, QueueReport[QueueState]]] = Operation("queue status")
QUEUE_VERSION: Final[Operation[QueueVersionInput, QueueReport[int]]] = Operation("queue version")
REBIND: Final[Operation[RebindInput, Rebound]] = Operation("rebind")
REINDEX: Final[Operation[ReindexInput, Rebuilt]] = Operation("reindex")
RELEASE_RESUME: Final[Operation[ReleaseResumeInput, Resumed]] = Operation("release resume")
REPEAT: Final[Operation[RepeatInput, RepeatReport]] = Operation("repeat")
ROLLBACK: Final[Operation[RollbackInput, RollbackReport]] = Operation("rollback")
ROTATE: Final[Operation[RotateInput, Rotated]] = Operation("rotate")
RUN_CANCEL: Final[Operation[RunCancelInput, RunReport]] = Operation("run cancel")
RUN_FOLLOW: Final[Operation[RunFollowInput, RunReport]] = Operation("run follow")
RUN_RESUME: Final[Operation[RunResumeInput, RunReport]] = Operation("run resume")
STATE_ADOPT: Final[Operation[StateAdoptInput, Adoption]] = Operation("state adopt")
STATE_HISTORY: Final[Operation[StateHistoryInput, StateHistory]] = Operation("state history")
STATE_INSPECT: Final[Operation[StateInspectInput, Inspection]] = Operation("state inspect")
STATE_MOVE: Final[Operation[StateMoveInput, Rewritten]] = Operation("state move")
STATE_REPAIR: Final[Operation[StateRepairInput, RepairReport]] = Operation("state repair")
STATE_SETTLE: Final[Operation[StateSettleInput, Decision]] = Operation("state settle")
STATE_SHARE: Final[Operation[StateShareInput, Rewritten]] = Operation("state share")
STATE_UNLOCK: Final[Operation[StateUnlockInput, ClaimRemoval]] = Operation("state unlock")
TELEMETRY_ALERT: Final[Operation[TelemetryAlertInput, list[TelemetryAlert]]] = Operation("telemetry alert")
TELEMETRY_PROBE: Final[Operation[TelemetryProbeInput, Check]] = Operation("telemetry probe")
TELEMETRY_QUERY: Final[Operation[TelemetryQueryInput, QueryReport]] = Operation("telemetry query")
TELEMETRY_RELEASES: Final[Operation[TelemetryReleasesInput, Import]] = Operation("telemetry releases")
TELEMETRY_RETENTION: Final[Operation[TelemetryRetentionInput, dict[str, Duration]]] = Operation("telemetry retention")
TELEMETRY_SLO: Final[Operation[TelemetrySloInput, ObjectiveReport]] = Operation("telemetry slo")
UP: Final[Operation[UpInput, Session]] = Operation("up")
WORKLOAD_RUN: Final[Operation[WorkloadRunInput, WorkloadReceipt]] = Operation("workload run")
WORKLOAD_RUNS: Final[Operation[WorkloadRunsInput, WorkloadHistory]] = Operation("workload runs")

__all__ = [
    "ALERT_ACKNOWLEDGE",
    "ALERT_LIST",
    "ALERT_SILENCE",
    "APPLY",
    "Accelerators",
    "AcceleratorsDevicesValueHolder",
    "AcceleratorsDevicesValueHolderContainer",
    "AcceleratorsDevicesValueHolderProcess",
    "AcceleratorsDevicesValueHolderWorkload",
    "Account",
    "AccountBucket",
    "AccountInventory",
    "Acme",
    "Action",
    "ActiveState",
    "Activity",
    "Address",
    "AddressFamily",
    "Addressed",
    "AddressedTarget",
    "AddressedTargetIdentity",
    "Admission",
    "AdmissionRunner",
    "Adoption",
    "Alert",
    "AlertAcknowledgeInput",
    "AlertAcknowledgeReport",
    "AlertIdentity",
    "AlertListInput",
    "AlertListReport",
    "AlertReceiver",
    "AlertSilenceInput",
    "AlertSilenceReport",
    "AlertTransport",
    "AlertTransportAlertMail",
    "AlertTransportAlertMailAlertMail",
    "AlertTransportAlertPagerDuty",
    "AlertTransportAlertPagerDutyAlertPagerDuty",
    "AlertTransportAlertSlack",
    "AlertTransportAlertSlackAlertSlack",
    "AlertTransportAlertWebhook",
    "AlertTransportAlertWebhookAlertWebhook",
    "Allocation",
    "App",
    "AppProcessesProcess",
    "AppProcessesProcessRun",
    "AppProcessesProcessRunName",
    "AppProcessesProcessRunSchedule",
    "AppProcessesProcessRunSeed",
    "AppSource",
    "AppSourceDockerfile",
    "AppSourceFiles",
    "AppSourceImage",
    "AppSourceImageImage",
    "Application",
    "Applied",
    "ApplyInput",
    "ApplyReport",
    "ApplyReportApplied",
    "ApplyReportArchiveRemoved",
    "ApplyReportFormerDataRemoved",
    "ApplyReportPartialPlan",
    "ApplyReportReceipt",
    "ApplyReportRemoved",
    "ApplyReportRemovedApplied",
    "ApplyReportRemovedAppliedOutcomesOutcome",
    "ApplyReportResourceRestored",
    "ApplyReportRestored",
    "ApplyReportServiceRestored",
    "Archive",
    "ArchiveDeletion",
    "ArchiveReader",
    "ArchiveReaderPgRestoreDirectoryZstdStatistics",
    "ArchiverActivity",
    "AssetDetails",
    "AssetDetailsAddress",
    "AssetDetailsDisk",
    "AssetDetailsImage",
    "AssetDetailsSnapshot",
    "Attachment",
    "Attempt",
    "Attempts",
    "Availability",
    "AwsEc2",
    "AwsLaunch",
    "AwsRds",
    "AwsS3",
    "AwsZone",
    "AzureBlob",
    "AzureFlexibleServer",
    "AzureImage",
    "AzureImageId",
    "AzureImageMarketplace",
    "AzureImageMarketplaceMarketplace",
    "AzureLaunch",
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
    "Backends",
    "Backing",
    "Backup",
    "BackupCreateBackups",
    "BackupCreateBackupsFailuresFailure",
    "BackupCreateBackupsUnread",
    "BackupCreateBackupsUnreadField",
    "BackupCreateBackupsUnreadUndescribed",
    "BackupCreateInput",
    "BackupForgetInput",
    "BackupListInput",
    "BackupPruneInput",
    "BackupRemoveInput",
    "BackupRestoreInput",
    "BackupSchedule",
    "BackupTestInput",
    "Backups",
    "Balance",
    "Base",
    "BaseDotnet",
    "BaseNode",
    "BasePython",
    "BaseRust",
    "Batch",
    "BatchLogs",
    "BatchMetrics",
    "BatchTraces",
    "Billing",
    "BillingPeriod",
    "BillingScope",
    "BillingScopeAws",
    "BillingScopeAzure",
    "BillingScopeDigitalocean",
    "BillingScopeGoogle",
    "BillingScopeHostinger",
    "Binary",
    "BinaryFile",
    "BootDisk",
    "Bound",
    "BoundAbove",
    "BoundAboveAbove",
    "BoundAbsent",
    "BoundBelow",
    "BoundBelowBelow",
    "Bucket",
    "BucketEvidence",
    "BucketRestore",
    "BucketRestoreOperationsOperation",
    "BucketRestoreOperationsOperationAdd",
    "BucketRestoreOperationsOperationAddAdd",
    "BucketRestoreOperationsOperationRemove",
    "BucketRestoreOperationsOperationReplace",
    "BucketRestoreOperationsOperationReplaceReplace",
    "BucketRestoreOperationsOperationReplaceReplaceCurrentRevision",
    "BucketStore",
    "BuildImages",
    "BurnRate",
    "BurnRateRule",
    "BurnRateState",
    "BurnRateStateLongAvailability",
    "CONFIG",
    "CONNECT",
    "CONTROLLER_INSTALL",
    "CONTROLLER_REMOVE",
    "CONTROLLER_STATUS",
    "CONTROLLER_UPDATE",
    "COST",
    "Capacity",
    "CapturedStream",
    "CapturedText",
    "CapturedTextEnds",
    "Change",
    "Charge",
    "ChargeCategory",
    "Check",
    "CheckFailure",
    "Checkout",
    "CheckoutDocker",
    "Checkpoints",
    "Checksums",
    "Choice",
    "ClaimRemoval",
    "CloudflareTunnel",
    "CloudflareZone",
    "Collection",
    "Committed",
    "ConfigInput",
    "Configuration",
    "ConflictResolution",
    "ConflictingMessage",
    "ConnectInput",
    "Container",
    "ContainerSample",
    "ContainerSampleBase",
    "ContainerSamplePostgres",
    "ContainerSampleRedis",
    "ContainerSampleRedisRedisServerSample",
    "ContainerSamples",
    "ContainerState",
    "ControllerInstallInput",
    "ControllerRemoveInput",
    "ControllerStatusInput",
    "ControllerUpdateInput",
    "Cores",
    "CostInput",
    "CostReport",
    "CostReportDisksQuote",
    "CostReportMachinesQuote",
    "Coverage",
    "Crate",
    "DAEMON_RESTART",
    "DAEMON_STATUS",
    "DELIVERY",
    "DESTROY",
    "DRIFT",
    "Daemon",
    "DaemonAction",
    "DaemonRestartInput",
    "DaemonRestartReport",
    "DaemonScope",
    "DaemonStatusInput",
    "Data",
    "DataBucket",
    "DataBucketBucket",
    "DataEffect",
    "DataRestoration",
    "DataRestored",
    "DataVolume",
    "Database",
    "DatabaseActivity",
    "DatabaseReport",
    "DatabaseSizes",
    "DeadLetter",
    "DeadLetterCause",
    "Decision",
    "DefaultAlert",
    "Delivery",
    "DeliveryInput",
    "DeliveryInputAction",
    "DeliveryInputActionName",
    "DeliveryInputActionPipeline",
    "DeliveryInputActionPipelinePipeline",
    "DeliveryInputActionPreview",
    "DeliveryInputActionPreviewPreview",
    "DeliveryReport",
    "DeliveryReportApplied",
    "DeliveryReportDrift",
    "DeliveryReportPartialPlan",
    "DeliveryReportPlan",
    "DeliveryReportPreview",
    "DeliveryReportRemoved",
    "DeliveryReportWorkflow",
    "DeliveryStatus",
    "Demand",
    "Deployment",
    "DeploymentIdentity",
    "DestroyInput",
    "DestroyReport",
    "DestroyReportPlan",
    "DestroyReportReceipt",
    "DestroyReportRemoved",
    "Diagnostic",
    "Difference",
    "DigitaloceanDroplet",
    "DigitaloceanLaunch",
    "DigitaloceanPostgres",
    "DigitaloceanZone",
    "DirectSender",
    "Disk",
    "DiskActivity",
    "DiskFilesystem",
    "DiskKind",
    "DiskPlacement",
    "DiskPlacementResourceGroup",
    "DiskPlacementStoragePool",
    "DiskRetention",
    "DiskSlot",
    "DiskSlotDevice",
    "DiskSlotLun",
    "DiskSnapshot",
    "Distribution",
    "Docker",
    "DockerStanding",
    "DockerStandingHolding",
    "DockerStandingName",
    "Dockerfile",
    "DrainingWorker",
    "DriftInput",
    "Duration",
    "EXEC",
    "Edge",
    "Effect",
    "EffectAbandoned",
    "EffectContainer",
    "EffectContainerContainer",
    "EffectHost",
    "EffectHostHost",
    "EffectMachine",
    "EffectNetwork",
    "EffectNetworkNetwork",
    "EffectObject",
    "EffectOrder",
    "EffectOrderOrder",
    "EffectRecords",
    "EffectStorage",
    "EffectStorageStorage",
    "EffectUnits",
    "Emptying",
    "Endpoint",
    "EndpointSample",
    "Enforcement",
    "Environment",
    "EnvironmentDaemonsDaemon",
    "EnvironmentDaemonsDaemonKeepSupervision",
    "EnvironmentDisksDisk",
    "EnvironmentMachinesMachine",
    "EnvironmentMachinesMachineCapacity",
    "EnvironmentMachinesMachineCapacityAwsEc2",
    "EnvironmentMachinesMachineCapacityAzureVirtualMachine",
    "EnvironmentMachinesMachineCapacityDigitaloceanDroplet",
    "EnvironmentMachinesMachineCapacityGoogleCompute",
    "EnvironmentMachinesMachineCapacityHostingerVps",
    "EnvironmentMachinesMachineCapacityIncusMachine",
    "EnvironmentMachinesMachineCapacitySsh",
    "EnvironmentRoutesRoute",
    "EnvironmentRoutesRouteTarget",
    "EnvironmentRoutesRouteTargetIdentity",
    "EnvironmentVolumesVolume",
    "ErrorGroup",
    "Exclusion",
    "ExclusionReason",
    "ExecInput",
    "Execution",
    "ExecutionInterruption",
    "ExitStatus",
    "ExitStatusExited",
    "ExitStatusSignalled",
    "Expired",
    "Export",
    "ExportFailure",
    "Exposure",
    "Extension",
    "ExtensionChange",
    "ExtensionIndex",
    "ExtensionVersion",
    "Failure",
    "FailureClass",
    "Field",
    "Files",
    "Filesystem",
    "Firewall",
    "ForgetReport",
    "ForgetReportFormerDataRemoved",
    "ForgetReportPlan",
    "ForgetReportReceipt",
    "Forgotten",
    "FormerData",
    "GENERATE",
    "GenerateInput",
    "GithubDelivery",
    "GithubEngineRelease",
    "GithubPreviewPolicy",
    "Goal",
    "GoogleCloudSql",
    "GoogleCompute",
    "GoogleLaunch",
    "GoogleZone",
    "GroupChange",
    "GroupStatistics",
    "Heartbeat",
    "History",
    "Hold",
    "HoldIndefinite",
    "HoldUntil",
    "Holder",
    "HolderAnother",
    "HolderName",
    "HolderOther",
    "Holdings",
    "HoldingsCompute",
    "HoldingsDatabases",
    "HoldingsDatabasesDatabasesSurvey",
    "HoldingsDatabasesDatabasesSurveyResourcesSurveyed",
    "HoldingsNetworks",
    "HoldingsNetworksNetworks",
    "HoldingsNetworksNetworksNetworksSurvey",
    "HoldingsNetworksNetworksNetworksSurveyResourcesSurveyed",
    "HoldingsNetworksNetworksSubnetsSurvey",
    "HoldingsNetworksNetworksSubnetsSurveyResourcesSurveyed",
    "HoldingsZones",
    "HoldingsZonesZonesSurvey",
    "HoldingsZonesZonesSurveyResourcesSurveyed",
    "HostFile",
    "HostIdentity",
    "HostIdentityHostAuthority",
    "HostIdentityHostKey",
    "HostResources",
    "HostSample",
    "HostSamplePressure",
    "HostedService",
    "HostedServiceAwsObjectStorage",
    "HostedServiceAwsRds",
    "HostedServiceAzureFlexibleServer",
    "HostedServiceCloudflareObjectStorage",
    "HostedServiceCloudflareObjectStorageCloudflareObjectStorage",
    "HostedServiceDigitaloceanPostgres",
    "HostedServiceDigitaloceanSpaces",
    "HostedServiceGoogleCloudSql",
    "HostingerOrder",
    "HostingerVps",
    "Hostname",
    "HostnameZone",
    "HostnameZoneAwsRoute53",
    "HostnameZoneAzureDns",
    "HostnameZoneCloudflareZone",
    "HostnameZoneDigitaloceanZone",
    "HostnameZoneExternalZone",
    "HostnameZoneExternalZoneExternalZone",
    "HostnameZoneGoogleDns",
    "INIT",
    "INVENTORY",
    "Identity",
    "Image",
    "Import",
    "IncusEndpoint",
    "IncusEndpointHttps",
    "IncusEndpointUnix",
    "IncusLaunch",
    "IncusMachine",
    "Ingress",
    "IngressRule",
    "InitInput",
    "InitInstallation",
    "Input",
    "Inspection",
    "InspectionHoldersHolder",
    "Installation",
    "Instance",
    "InstancePlacement",
    "InstancePlacementMachine",
    "InstancePlacementMachineMachine",
    "InstancePlacementProvider",
    "InstancePlacementUnserved",
    "Instrument",
    "Interface",
    "InterfaceActivity",
    "InterfaceAddressesAddress",
    "InterfaceAddressesAddressScope",
    "InternetAccess",
    "Interruption",
    "Inventory",
    "InventoryDifference",
    "InventoryDisksSurvey",
    "InventoryDisksSurveyResourcesSurveyed",
    "InventoryImagesSurvey",
    "InventoryImagesSurveyResourcesSurveyed",
    "InventoryInput",
    "InventoryMachinesSurvey",
    "InventoryMachinesSurveyResourcesSurveyed",
    "InventoryObject",
    "InventorySnapshotsSurvey",
    "InventorySnapshotsSurveyResourcesSurveyed",
    "IpForwarding",
    "IpNet",
    "Job",
    "JobEnvironment",
    "JobStatus",
    "JobStatusCancelled",
    "JobStatusCancelledCancelled",
    "JobStatusCompleted",
    "JobStatusCompletedCompleted",
    "JobStatusFailed",
    "JobStatusFailedFailed",
    "JobStatusPending",
    "JobStatusPendingPending",
    "JsonType",
    "JsonValue",
    "LOGS",
    "Language",
    "Latency",
    "LatencyChange",
    "Launch",
    "Lifecycle",
    "Lifetime",
    "LifetimeExpiring",
    "LifetimeExpiringExpiring",
    "Limits",
    "Link",
    "LinkState",
    "Listed",
    "Local",
    "LocalDocker",
    "LocalVolume",
    "Location",
    "Lock",
    "LockActivity",
    "LockWait",
    "LockWaitBlockerSession",
    "LogSeverity",
    "Logs",
    "LogsInput",
    "MAINTAIN",
    "METRICS",
    "Machine",
    "MachineApplied",
    "MachineConnection",
    "MachineDisk",
    "MachineImage",
    "MachineSample",
    "MachineSampleReadingsReading",
    "MachineStatus",
    "MaintainInput",
    "Maintained",
    "Maintenance",
    "MaintenanceReport",
    "Manager",
    "Measure",
    "Measurements",
    "Member",
    "MemberBecauseReason",
    "MemberBecauseReasonLink",
    "MemberBecauseReasonName",
    "MemberRole",
    "Memory",
    "Mesh",
    "MeshNetbirdNetwork",
    "MeshNetbirdNetworkNetbirdNetwork",
    "MeshTailscaleTailnet",
    "MeshTailscaleTailnetTailscaleTailnet",
    "Message",
    "MessageBinding",
    "MessageBindingForwarded",
    "MessageBindingStored",
    "MessageBindingStoredStored",
    "MetricsCollection",
    "MetricsInput",
    "MissedTimes",
    "Monitoring",
    "MountPoint",
    "MovedPort",
    "Nat",
    "NatGateway",
    "NativeScope",
    "Network",
    "NetworkInterface",
    "NetworkObservedItem2Observation",
    "NetworkObservedItem2ObservationObservedResource",
    "NetworkObservedItem2ObservationObservedResourceFirewall",
    "NetworkObservedItem2ObservationObservedResourceIpForwarding",
    "NetworkObservedItem2ObservationObservedResourceNatGateway",
    "NetworkObservedItem2ObservationObservedResourceNetwork",
    "NetworkObservedItem2ObservationObservedResourceNetworkNetwork",
    "NetworkObservedItem2ObservationObservedResourcePeering",
    "NetworkObservedItem2ObservationObservedResourceRouteTable",
    "NetworkObservedItem2ObservationObservedResourceSubnet",
    "NetworkProvider",
    "NetworkProviderAwsVpc",
    "NetworkProviderAwsVpcAwsVpc",
    "NetworkProviderAzureVirtualNetwork",
    "NetworkProviderAzureVirtualNetworkAzureVirtualNetwork",
    "NetworkProviderDigitaloceanVpc",
    "NetworkProviderDigitaloceanVpcDigitaloceanVpc",
    "NetworkProviderGoogleVpc",
    "NetworkProviderGoogleVpcGoogleVpc",
    "NextHop",
    "NextHopAddress",
    "NextHopInterface",
    "NextHopInternetGateway",
    "NextHopMachine",
    "NextHopNatGateway",
    "NextHopPeering",
    "NodePackage",
    "ObjectDifference",
    "ObjectProperty",
    "ObjectStorage",
    "Objective",
    "ObjectiveReport",
    "Observation",
    "ObservationStore",
    "ObservedContainer",
    "Occurrence",
    "Offer",
    "OfferEngine",
    "OfferPricesPrice",
    "OfferPricesPriceCharge",
    "Offering",
    "OfferingLocationsLocation",
    "OfferingLocationsLocationDataCenter",
    "OfferingLocationsLocationProject",
    "OfferingLocationsLocationRegion",
    "OfferingLocationsLocationZone",
    "Operation",
    "OperationResult",
    "OperationResultCompleted",
    "OperationResultFailed",
    "Order",
    "OrderNetwork",
    "Origin",
    "OsString",
    "OsStringUnix",
    "OsStringWindows",
    "Otlp",
    "OtlpProtocol",
    "Outage",
    "OutboxStatistics",
    "Outcome",
    "OutcomeCompleted",
    "OutcomeReady",
    "OutcomeReadyReady",
    "OutdatedIndexes",
    "Output",
    "OutputPublic",
    "OutputSecret",
    "Outputs",
    "Outstanding",
    "Overlap",
    "Override",
    "Owner",
    "Ownership",
    "PLAN",
    "PREVIEW_LIST",
    "PREVIEW_REMOVE",
    "PRUNE",
    "Package",
    "PackageCommand",
    "PageOfErrorGroup",
    "PageOfQueueStatus",
    "PageOfRouteStatistics",
    "PageOfStoredBatch",
    "PageOfStoredSeries",
    "Part",
    "PartIpForwarding",
    "PartName",
    "PartNatGateway",
    "PartPeering",
    "PartRouteTable",
    "PartSubnet",
    "Partition",
    "PartitionEnvironment",
    "PartitionPreview",
    "PartitionPreviewIndex",
    "Passed",
    "PassedCosts",
    "PassedFewer",
    "PassedFewerFewer",
    "PassedIncomparable",
    "PassedIncomparableIncomparable",
    "PassedName",
    "PassedRefused",
    "PathKind",
    "PathKindGateway",
    "PathKindOverlay",
    "PathKindPeering",
    "Peer",
    "Peering",
    "PendingEffect",
    "Period",
    "Phase",
    "PhaseCompleted",
    "PhaseFailed",
    "PhaseStarted",
    "PhaseSubmitted",
    "PhaseWaiting",
    "PhaseWithheld",
    "Pipeline",
    "Place",
    "PlaceOn",
    "PlaceWorkload",
    "Placement",
    "Plan",
    "PlanInput",
    "PlanLocal",
    "PlanNamed",
    "PlanNamedMachinesMachine",
    "PlanNamedMachinesMachineHostObservation",
    "PlanNamedMachinesMachineHostObservationPressure",
    "PlanNamedMachinesMachineServerObservation",
    "PlanNamedMachinesMachineServicesService",
    "PlanNamedManagedChange",
    "PlanNamedManagedChangeAdmission",
    "PlanNamedManagedChangeObservedObservation",
    "PlanNamedPeersObservation",
    "PlanNamedZonesObservation",
    "Point",
    "PointBackup",
    "PointTime",
    "Pool",
    "PoolerSample",
    "Ports",
    "Position",
    "Postgres",
    "PostgresLimits",
    "PostgresStore",
    "PostgresStructure",
    "PowerState",
    "PreparedTransaction",
    "Preservation",
    "Pressure",
    "PreviewListInput",
    "PreviewRemoveInput",
    "PreviewRemoveRemoved",
    "Price",
    "PrivatePath",
    "ProbeArguments",
    "ProbeIdentity",
    "Process",
    "ProcessRun",
    "ProcessRunName",
    "ProcessRunSchedule",
    "ProcessRunSeed",
    "ProcessState",
    "ProcessStateNotLoaded",
    "ProcessStateRunning",
    "ProcessStateRunningRunning",
    "ProgramValue",
    "ProgramValueAppSetting",
    "ProgramValueAppSettingAppSetting",
    "ProgramValueConnectionField",
    "ProgramValueConnectionFieldConnectionField",
    "ProgramValueJoin",
    "ProgramValueJoinJoin",
    "ProgramValueMachineAddress",
    "ProgramValueMachineAddressMachineAddress",
    "ProgramValueNamedSecret",
    "ProgramValueNamedSecretNamedSecret",
    "ProgramValuePublicUrl",
    "ProgramValuePublicUrlPublicUrl",
    "Progress",
    "ProgressBucketRestore",
    "ProgressChange",
    "ProgressRun",
    "ProgressRunEvent",
    "ProgressSession",
    "ProgressSlackRetry",
    "ProjectBilling",
    "Property",
    "Protocol",
    "ProtocolName",
    "ProtocolTcp",
    "ProtocolUdp",
    "Provider",
    "ProviderImpact",
    "ProviderName",
    "Provision",
    "PruneInput",
    "PruneRemoved",
    "Pruned",
    "PublicAccess",
    "PublishedService",
    "Purpose",
    "PurposeRelease",
    "PurposeReleaseRelease",
    "PurposeSeed",
    "QUEUE_CANCEL",
    "QUEUE_CONFLICTS",
    "QUEUE_DEAD",
    "QUEUE_DISCARD",
    "QUEUE_PAUSE",
    "QUEUE_RELEASE",
    "QUEUE_REPLAY",
    "QUEUE_RESOLVE",
    "QUEUE_SEEK",
    "QUEUE_STATUS",
    "QUEUE_VERSION",
    "QueryKind",
    "QueryReport",
    "QueryReportBatches",
    "QueryReportErrors",
    "QueryReportExports",
    "QueryReportRoutes",
    "QueryReportSeries",
    "QueryReportServices",
    "Queue",
    "QueueCancelInput",
    "QueueConflictsInput",
    "QueueDeadInput",
    "QueueDiscardInput",
    "QueuePauseInput",
    "QueueReleaseInput",
    "QueueReplayInput",
    "QueueReport",
    "QueueResolveInput",
    "QueueSeekInput",
    "QueueState",
    "QueueStateJob",
    "QueueStateStatistics",
    "QueueStatistics",
    "QueueStatus",
    "QueueStatusInput",
    "QueueVersionInput",
    "Quota",
    "QuotaScope",
    "Quote",
    "REBIND",
    "REINDEX",
    "RELEASE_RESUME",
    "REPEAT",
    "ROLLBACK",
    "ROTATE",
    "RUN_CANCEL",
    "RUN_FOLLOW",
    "RUN_RESUME",
    "RangeOfString",
    "Readiness",
    "Reading",
    "ReadingAbsent",
    "ReadingOfAccelerators",
    "ReadingOfArrayOfFilesystem",
    "ReadingOfArrayOfInterface",
    "ReadingOfArraySize3OfFloat",
    "ReadingOfBatch",
    "ReadingOfContainerSamples",
    "ReadingOfContainerState",
    "ReadingOfDistribution",
    "ReadingOfDocker",
    "ReadingOfDouble",
    "ReadingOfFilesystem",
    "ReadingOfHostSample",
    "ReadingOfMapOfContainer",
    "ReadingOfMapOfContainerMeasuredContainer",
    "ReadingOfMapOfDiskActivity",
    "ReadingOfMapOfDouble",
    "ReadingOfMapOfInterfaceActivity",
    "ReadingOfMemory",
    "ReadingOfNonZeroU32",
    "ReadingOfNullableMeasurements",
    "ReadingOfOffer",
    "ReadingOfOffering",
    "ReadingOfPressure",
    "ReadingOfPrice",
    "ReadingOfSetOfString",
    "ReadingOfStatement",
    "ReadingOfUsage",
    "ReadingOfUuid",
    "ReadingUnknown",
    "ReadingValue",
    "Ready",
    "ReadyExec",
    "ReadyHttp",
    "ReadyTcp",
    "Reason",
    "ReasonAdopted",
    "ReasonDeclared",
    "ReasonDrifted",
    "ReasonName",
    "ReasonRequired",
    "RebindInput",
    "Rebound",
    "Rebuilt",
    "Receive",
    "ReceivedQueue",
    "RecordSetFields",
    "Recorded",
    "Refusal",
    "RefusalInvalid",
    "RefusalName",
    "RefusalState",
    "RefusalUnsupported",
    "RefusedBatch",
    "RegistryConnection",
    "RegistryConnectionAuthority",
    "Rehearsals",
    "ReindexInput",
    "Relation",
    "ReleaseResumeInput",
    "Removal",
    "RemovalTarget",
    "RemoveReport",
    "RemoveReportArchiveRemoved",
    "RemoveReportPlan",
    "RemoveReportPlanRemoval",
    "RemoveReportReceipt",
    "Removed",
    "RemovedSource",
    "RemovedSourceDatabase",
    "RemovedSourceResource",
    "RepairReport",
    "RepeatInput",
    "RepeatReport",
    "RepeatReportApplied",
    "RepeatReportPartialPlan",
    "RepeatReportPlan",
    "RepeatReportReceipt",
    "Repetition",
    "Replay",
    "Replica",
    "Replicas",
    "ReplicasEach",
    "Report",
    "ReportUnread",
    "Request",
    "RequestBucket",
    "RequestCache",
    "RequestIdentity",
    "RequestIdentityIdentity",
    "RequestKv",
    "RequestPostgres",
    "RequestProcess",
    "RequestQueue",
    "RequestReceive",
    "RequestStream",
    "Reservation",
    "ReservedAddress",
    "Resource",
    "ResourceKey",
    "ResourceKind",
    "ResourceOptions",
    "ResourceProcess",
    "ResourceService",
    "ResourceUnresolved",
    "Restart",
    "Restorable",
    "Restoration",
    "RestoreCondition",
    "RestoreConditionIfMatchEtag",
    "RestoreConditionIfNoneMatchAny",
    "RestoreConditions",
    "RestoreReport",
    "RestoreReportHostedBackups",
    "RestoreReportHostedPlan",
    "RestoreReportHostedPlanRestoration",
    "RestoreReportLocalPlan",
    "RestoreReportReceipt",
    "RestoreReportResourcePlan",
    "RestoreReportResourceRestored",
    "RestoreReportRestored",
    "RestoreReportServiceRestored",
    "RestoreScope",
    "Restored",
    "RestoredService",
    "Restoring",
    "RestoringDifference",
    "RestoringDifferenceKeyValue",
    "RestoringDifferencePostgres",
    "RestoringTarget",
    "RestoringTargetKeyValue",
    "RestoringTargetKeyValueEngine",
    "RestoringTargetPostgres",
    "Restriction",
    "RestrictionRestricted",
    "RestrictionRestrictedRestricted",
    "RestrictionUnlisted",
    "RestrictionUnlistedUnlisted",
    "RestrictionUnversioned",
    "ResultOfNullOrString",
    "ResultOfNullOrStringErr",
    "ResultOfNullOrStringOk",
    "ResultOfOutputsOrString",
    "ResultOfOutputsOrStringErr",
    "ResultOfOutputsOrStringOk",
    "Resumed",
    "Retained",
    "RetainedDatabase",
    "RetireMachine",
    "Retirement",
    "ReviewedRelease",
    "Revision",
    "Rewritten",
    "RewrittenMoved",
    "RewrittenShared",
    "Role",
    "Rollback",
    "RollbackAppsRestored",
    "RollbackInput",
    "RollbackReport",
    "RollbackReportApplied",
    "RollbackReportPartialPlan",
    "RollbackReportPlan",
    "RollbackReportReceipt",
    "RotateInput",
    "Rotated",
    "RotatedPhase",
    "Route",
    "RouteStatistics",
    "RouteTable",
    "Routes",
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
    "STATE_HISTORY",
    "STATE_INSPECT",
    "STATE_MOVE",
    "STATE_REPAIR",
    "STATE_SETTLE",
    "STATE_SHARE",
    "STATE_UNLOCK",
    "Sample",
    "SampleFailure",
    "Schedule",
    "Schema",
    "SchemaRisk",
    "Scope",
    "Scrape",
    "SealedFileIdentity",
    "SealedFileIdentityFile",
    "SecretSource",
    "SecretSourceAwsSecretsManager",
    "SecretSourceAwsSecretsManagerAwsSecretsManager",
    "SecretSourceAzureKeyVault",
    "SecretSourceAzureKeyVaultAzureKeyVault",
    "SecretSourceDopplerProject",
    "SecretSourceDopplerProjectDopplerProject",
    "SecretSourceEnvironmentSecrets",
    "SecretSourceEnvironmentSecretsEnvironmentSecrets",
    "SecretSourceGoogleSecretManager",
    "SecretSourceGoogleSecretManagerGoogleSecretManager",
    "SecretSourceOpenBao",
    "SecretSourceOpenBaoOpenBao",
    "SecretSourceSealedFile",
    "SecretSourceSealedFileSealedFile",
    "SecretSources",
    "Selection",
    "SelectionObsolete",
    "SelectionObsoleteObsolete",
    "SelectionWorkloads",
    "SelfHostedService",
    "Server",
    "ServerSample",
    "ServerState",
    "ServerStateDeleting",
    "Service",
    "ServiceEngine",
    "ServiceIdentity",
    "ServiceKind",
    "ServiceKindName",
    "ServiceLevelObjective",
    "ServiceStatus",
    "Session",
    "Setting",
    "SettingChanges",
    "SettingLocalSetting",
    "SettingLocalSettingLocalSetting",
    "SettingSecret",
    "SettingSecretSecret",
    "SettingSource",
    "SettingSourceInput",
    "SettingSourceName",
    "SettingValue",
    "Settings",
    "Settlement",
    "SettlementKept",
    "SettlementKeptKeptReason",
    "SettlementKeptKeptReasonAttached",
    "SettlementKeptKeptReasonData",
    "SettlementKeptKeptReasonHolding",
    "SettlementKeptKeptReasonMoving",
    "SettlementKeptKeptReasonName",
    "SettlementKeptKeptReasonProtected",
    "SettlementKeptKeptReasonStated",
    "SettlementKeptKeptReasonStored",
    "SettlementKeptKeptReasonUnnamed",
    "SettlementKeptKeptReasonUnretired",
    "SettlementName",
    "SettlementUnavailable",
    "Severity",
    "Share",
    "ShareBucket",
    "ShareCredentials",
    "ShareCredentialsKey",
    "ShareCredentialsKeyKey",
    "ShareCredentialsLogin",
    "ShareCredentialsLoginLogin",
    "ShareDatabase",
    "ShareIdentity",
    "SharePrefix",
    "Signal",
    "SignalLimit",
    "SignalRetention",
    "Silence",
    "Skip",
    "Slot",
    "SlotState",
    "Snapshot",
    "SnapshotSource",
    "Software",
    "Source",
    "SourceMachine",
    "SourceNetwork",
    "SourceOther",
    "SourceSecurityGroup",
    "SourceTag",
    "Ssh",
    "SshAlgorithms",
    "SshIdentity",
    "SshIdentitySshAgent",
    "SshIdentitySshAgentSshAgent",
    "SshIdentitySshCertificate",
    "SshIdentitySshCertificateSshCertificate",
    "Stage",
    "Standby",
    "Standing",
    "StandingName",
    "StandingRefused",
    "Start",
    "State",
    "StateAdoptInput",
    "StateDestination",
    "StateDestinationLocal",
    "StateHistory",
    "StateHistoryInput",
    "StateInspectInput",
    "StateMoveInput",
    "StateRecord",
    "StateRepairInput",
    "StateSettleInput",
    "StateShareInput",
    "StateUnlockInput",
    "Statement",
    "StatementChargesCharge",
    "StaticRoute",
    "Statistics",
    "Status",
    "Stays",
    "StaysName",
    "StaysProtected",
    "Stop",
    "Storage",
    "StorageAttachmentLimit",
    "StorageAttachmentLimitAttachmentLimit",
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
    "Subject",
    "Subnet",
    "Subscription",
    "SuggestedArguments",
    "SuggestedCall",
    "SuggestedCallBackupList",
    "SuggestedCallDestroy",
    "SuggestedCallPlan",
    "SuggestedCallStateHistory",
    "SuggestedCallStateInspect",
    "SuggestedCallStateRepair",
    "SuggestedRemoval",
    "SuggestedRemovalObsolete",
    "SuggestedRemovalWorkloads",
    "Summary",
    "SummaryPhase",
    "Supervision",
    "Survey",
    "Surveyed",
    "Swap",
    "SystemPackages",
    "TELEMETRY_ALERT",
    "TELEMETRY_PROBE",
    "TELEMETRY_QUERY",
    "TELEMETRY_RELEASES",
    "TELEMETRY_RETENTION",
    "TELEMETRY_SLO",
    "Target",
    "TargetContainer",
    "TargetContainerContainer",
    "TargetNetwork",
    "TargetNetworkNetwork",
    "TargetResource",
    "TargetVolume",
    "TargetVolumeVolume",
    "TaskRun",
    "Telemetry",
    "TelemetryAlert",
    "TelemetryAlertInput",
    "TelemetryProbeInput",
    "TelemetryQueryInput",
    "TelemetryReleasesInput",
    "TelemetryRetentionInput",
    "TelemetrySignal",
    "TelemetrySloInput",
    "ThresholdRule",
    "ThresholdState",
    "TimeoutSeconds",
    "UP",
    "UnavailableReading",
    "Unread",
    "UpInput",
    "UpgradePrice",
    "Upkeep",
    "UploadConditions",
    "Usage",
    "Verification",
    "VerificationDatabase",
    "VerificationResource",
    "VerifiedRestore",
    "Visibility",
    "Volume",
    "Vpc",
    "VpcSubnetsSubnet",
    "WORKLOAD_RUN",
    "WORKLOAD_RUNS",
    "WalActivity",
    "WalSender",
    "Window",
    "WithheldSnapshot",
    "WithheldSnapshotRecordsRecord",
    "WithheldSnapshotRecordsRecordLatestRequest",
    "WithheldSnapshotServicesRecord",
    "WithheldSnapshotServicesRecordInstancesInstance",
    "WithheldSnapshotServicesRecordInstancesInstancePostgresInstallation",
    "WorkloadHistory",
    "WorkloadReceipt",
    "WorkloadRun",
    "WorkloadRunInput",
    "WorkloadRunStatus",
    "WorkloadRunStatusExited",
    "WorkloadRunStatusQueued",
    "WorkloadRunStatusRunning",
    "WorkloadRunStatusSkipped",
    "WorkloadRunStatusStarting",
    "WorkloadRunStatusUnknown",
    "WorkloadRunsInput",
    "Written",
    "Zone",
]
