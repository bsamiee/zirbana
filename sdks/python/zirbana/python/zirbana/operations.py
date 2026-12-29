"""Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types."""

from dataclasses import dataclass
from typing import Final, Generic, Literal, NotRequired, TypedDict, TypeVar

type JsonValue = bool | int | float | str | list[JsonValue] | dict[str, JsonValue] | None

_Input = TypeVar("_Input")
_Output_co = TypeVar("_Output_co", covariant=True)


@dataclass(frozen=True, slots=True)
class Operation(Generic[_Input, _Output_co]):
    name: str


type Absence = AbsenceName | AbsenceUnpinned | AbsenceSuperseded | AbsenceWithheld | AbsenceUnreachable | AbsenceUnread


type AbsenceName = Literal["ungranted", "withdrawn", "unready", "unissued"]


class AbsenceSuperseded(TypedDict):
    superseded: AbsenceSupersededSuperseded


class AbsenceSupersededSuperseded(TypedDict):
    pin: str


class AbsenceUnpinned(TypedDict):
    unpinned: AbsenceUnpinnedUnpinned


class AbsenceUnpinnedUnpinned(TypedDict):
    pin: str


class AbsenceUnreachable(TypedDict):
    unreachable: AbsenceUnreachableUnreachable


class AbsenceUnreachableUnreachable(TypedDict):
    reason: str


class AbsenceUnread(TypedDict):
    unread: AbsenceUnreadUnread


class AbsenceUnreadUnread(TypedDict):
    reason: str


class AbsenceWithheld(TypedDict):
    withheld: AbsenceWithheldWithheld


class AbsenceWithheldWithheld(TypedDict):
    fields: list[Property]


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


type Access = Literal["read", "write"]


class Account(TypedDict):
    isConfirmed: bool
    name: str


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
    since: str
    step: str
    transfer: Transfer | None


class Address(TypedDict):
    assigned: list[Attachment]
    ip: str | None
    replaces: NotRequired[str | None]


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


type AlertState = Literal["clear", "undetermined", "firing"]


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
    env: NotRequired[dict[str, Expression]]
    files: NotRequired[dict[str, AppFilesValue]]
    id: str
    processes: dict[str, AppProcessesProcess]
    protect: NotRequired[bool]
    resources: dict[str, Request]
    settings: dict[str, Expression]
    source: AppSource


class AppException(TypedDict):
    at: str
    kind: str | None
    message: str | None
    place: str | None
    trace: str | None


type AppFilesValue = Expression | ProgramFile


class AppProcessesProcess(TypedDict):
    after: NotRequired[list[str]]
    cpus: NotRequired[float | None]
    develop: NotRequired[list[str] | None]
    entry: NotRequired[list[str] | None]
    env: NotRequired[dict[str, Expression]]
    files: NotRequired[dict[str, AppProcessesProcessFilesValue]]
    gpus: NotRequired[int | None]
    inputs: NotRequired[list[str]]
    keep: Lifecycle
    memory: NotRequired[str | None]
    mounts: NotRequired[dict[str, str]]
    port: NotRequired[int | None]
    run: AppProcessesProcessRun
    timeout: NotRequired[str | None]


type AppProcessesProcessFilesValue = Expression | ProgramFile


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
    source: str


class Applied(TypedDict):
    failures: list[str]
    machines: dict[str, MachineApplied]
    plan: Plan
    release: DeploymentIdentity | None
    released: list[str]
    removed: list[str]
    withheld: dict[str, dict[str, Wait]]


class ApplyInput(TypedDict):
    apps: NotRequired[list[str]]
    detach: NotRequired[bool]
    environment: NotRequired[str | None]
    handoff: NotRequired[bool]
    parallel: NotRequired[int | None]
    plan: NotRequired[str | None]
    recover_machine: NotRequired[str | None]


type ApplyReport = ApplyReportReceipt | ApplyReportApplied | ApplyReportPartialPlan | ApplyReportRemoved | ApplyReportArchiveRemoved | ApplyReportRestored | ApplyReportDataRestored | ApplyReportFormerDataRemoved


class ApplyReportApplied(TypedDict):
    kind: Literal["applied"]
    value: Applied


class ApplyReportArchiveRemoved(TypedDict):
    kind: Literal["archiveRemoved"]
    value: Removed


class ApplyReportDataRestored(TypedDict):
    kind: Literal["dataRestored"]
    value: RestoredData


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
    outcomes: list[Outcome]


class ApplyReportRestored(TypedDict):
    kind: Literal["restored"]
    value: Restored


class Archive(TypedDict):
    bytes: int
    captured: str
    description: JsonValue
    expiry: Expiry
    hold: Hold | None
    id: str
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


type ArchivedSource = ArchivedSourceSanitized | Selector


class ArchivedSourceSanitized(TypedDict):
    sanitized: str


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
    device: NotRequired[GuestDevice | None]
    interface: str | None
    machine: str


class Attempt(TypedDict):
    host: str
    id: str


type Attempts = int | Literal["unlimited"]


type Availability = Literal["offered", "unknown", "unavailable"]


class AwaitedRun(TypedDict):
    id: str
    workload: str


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
    exchange: NotRequired[Store | None]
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


class Backup(TypedDict):
    bytes: int | None
    createdAt: str | None
    id: str
    ready: bool


class BackupCreateBackups(TypedDict):
    archives: list[Archive]
    cleared: NotRequired[dict[str, list[Cleared]]]
    excluded: NotRequired[list[Exclusion]]
    failures: NotRequired[list[BackupCreateBackupsFailuresFailure]]
    unread: NotRequired[list[BackupCreateBackupsUnread]]


class BackupCreateBackupsFailuresFailure(TypedDict):
    reason: str
    subject: Subject


type BackupCreateBackupsUnread = BackupCreateBackupsUnreadMalformed | BackupCreateBackupsUnreadUndescribed


class BackupCreateBackupsUnreadMalformed(TypedDict):
    bytes: int
    hold: Hold | None
    id: str
    reason: str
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
    sanitized: NotRequired[bool]


class BackupForgetInput(TypedDict):
    environment: str
    id: str
    out: NotRequired[str | None]


class BackupListInput(TypedDict):
    database: NotRequired[Database | None]
    environment: str
    resource: NotRequired[str | None]
    sanitized: NotRequired[bool]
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
    sanitized: NotRequired[bool]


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
    sanitized: NotRequired[BackupSchedule | None]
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


class Basis(TypedDict):
    moves: dict[str, str]
    parts: dict[str, str]
    scope: ReviewedReleaseScope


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
    accounts: list[BillingAccountsAccount]
    dates: RangeOfString
    unread: list[str]


class BillingAccountsAccount(TypedDict):
    environment_machines: list[str]
    evidence: ReadingOfStatement
    scope: BillingScope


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


type Binding = BindingExisting | BindingAdopt | BindingGranted | BindingEndpoint


class BindingAdopt(TypedDict):
    adopt: str


class BindingEndpoint(TypedDict):
    endpoint: ExternalEndpoint


class BindingExisting(TypedDict):
    existing: str


class BindingGranted(TypedDict):
    granted: str


class BootDisk(TypedDict):
    kind: NotRequired[DiskKind | None]
    size: str


class Bucket(TypedDict):
    aliases: NotRequired[list[str]]
    copies: NotRequired[Copies | None]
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
    standing: SyncStatus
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
    condition: BurnRateRuleConditionBurnRate
    name: str
    severity: Severity


class BurnRateRuleConditionBurnRate(TypedDict):
    budget: float
    long: Duration
    short: Duration


class BurnRateState(TypedDict):
    burn_rate: float
    limit: float
    long: BurnRateStateLongAvailability
    rule: BurnRateRule
    short: BurnRateStateLongAvailability
    state: AlertState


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
    dependencies: dict[str, list[str]]
    inputs: dict[str, Input]
    interruption: Interruption
    observed: JsonValue
    outputs: dict[str, Output]
    partOf: str | None
    protected: bool
    reason: Reason
    recorded: bool
    references: list[str]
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
    container_ports: NotRequired[dict[str, int]]
    disk: OsString | None
    docker: CheckoutDocker | None
    folder: OsString
    guest: LocalDocker | None
    paused: NotRequired[Writers]
    ports: NotRequired[dict[str, int]]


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


type Cleared = ClearedRows | ClearedUnmatched | ClearedCronJob | ClearedQueue | ClearedSubscription | ClearedForeignServer | ClearedLargeObjects


class ClearedCopy(TypedDict):
    database: NotRequired[list[Cleared]]
    jobs: NotRequired[dict[str, dict[str, int]]]


ClearedCronJob = TypedDict("ClearedCronJob", {
    "cron-job": "str",
})


ClearedForeignServer = TypedDict("ClearedForeignServer", {
    "foreign-server": "str",
})


ClearedLargeObjects = TypedDict("ClearedLargeObjects", {
    "large-objects": "int",
})


class ClearedQueue(TypedDict):
    queue: str


class ClearedRows(TypedDict):
    rows: str


class ClearedSubscription(TypedDict):
    subscription: str


class ClearedUnmatched(TypedDict):
    unmatched: str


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


class Component(TypedDict):
    activity: Activity | None
    current: Current
    exception: AppException | None
    since: str
    update: Phase | None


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


class Connection(TypedDict):
    instance: str
    program: Program


class Container(TypedDict):
    adopt: NotRequired[str | None]
    after: NotRequired[list[str]]
    aliases: NotRequired[list[str]]
    command: NotRequired[list[str] | None]
    cpus: NotRequired[float | None]
    env: dict[str, Expression]
    existing: NotRequired[str | None]
    files: NotRequired[dict[str, ContainerFilesValue]]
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


type ContainerFilesValue = Expression | ProgramFile


class ContainerRemoval(TypedDict):
    before: list[str]
    owner: str | None
    stage: Stage
    status: str | None
    volumes: list[str]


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


class ContainerUsage(TypedDict):
    container: ReadingOfContainerState
    sample: ReadingOfNullableMeasurements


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


class Copied(TypedDict):
    copy: PublishedCopy
    empty: list[str]
    omitted: list[str]
    original: NotRequired[Original | None]


class CopiedResource(TypedDict):
    captured: str
    cleared: NotRequired[ClearedCopy | None]
    source: CopySource


class Copies(TypedDict):
    omit: list[str]


class CopyInput(TypedDict):
    expire: NotRequired[str | None]
    replace: NotRequired[bool]
    resource: NotRequired[list[str]]
    schedules: NotRequired[bool]
    source: str


type CopySource = CopySourceCheckout | CopySourceEnvironment


class CopySourceCheckout(TypedDict):
    checkout: str


class CopySourceEnvironment(TypedDict):
    environment: CopySourceEnvironmentEnvironment


class CopySourceEnvironmentEnvironment(TypedDict):
    archive: str
    name: str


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
    environment: str
    existing: list[str]
    quotes: list[Quote]
    unpriced: list[str]
    unrecorded: list[str]


class Coverage(TypedDict):
    databases: list[Database]
    excluded: list[Exclusion]
    resources: list[str]


class Crate(TypedDict):
    bin: NotRequired[str | None]
    build: NotRequired[list[str] | None]
    cache: list[str]
    env: dict[str, Expression]
    images: NotRequired[BuildImages | None]
    packages: NotRequired[SystemPackages | None]
    path: str
    secrets: dict[str, Expression]


type Current = CurrentAbsent | CurrentServing | CurrentExternal | CurrentExited | CurrentCompleted


class CurrentAbsent(TypedDict):
    state: Literal["absent"]


class CurrentCompleted(TypedDict):
    source: str | None
    state: Literal["completed"]


class CurrentExited(TypedDict):
    at: str
    cause: str | None
    output: list[str]
    source: str | None
    state: Literal["exited"]
    status: int | None


class CurrentExternal(TypedDict):
    account: Account | None
    changes: list[str]
    endpoint: str
    login: str | None
    owner: str
    refused: dict[str, str]
    schema: SchemaAuthority | None
    state: Literal["external"]


class CurrentServing(TypedDict):
    container: str | None
    ports: list[Published]
    restarts: int
    since: str
    source: str | None
    state: Literal["serving"]


class Daemon(TypedDict):
    adopt: NotRequired[str | None]
    after: NotRequired[list[str]]
    aliases: NotRequired[list[str]]
    binary: Binary
    command: list[str]
    cwd: NotRequired[str | None]
    env: dict[str, Expression]
    existing: NotRequired[str | None]
    files: NotRequired[dict[str, DaemonFilesValue]]
    id: str
    keep: Supervision
    limits: Limits
    logs: NotRequired[Logs | None]
    mark: NotRequired[str | None]
    protect: NotRequired[bool]
    schedule: NotRequired[Schedule | None]
    scope: Scope
    timeout: NotRequired[str | None]
    user: NotRequired[str | None]


type DaemonAction = Literal["status", "restart"]


type DaemonFilesValue = Expression | ProgramFile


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


class DaemonStatusInput(TypedDict):
    environment: NotRequired[str]
    machine: NotRequired[str | None]
    name: str


type Data = DataDatabase | DataKeys | DataBucket | DataVolume


class DataBucket(TypedDict):
    bucket: DataBucketBucket


class DataBucketBucket(TypedDict):
    instance: str
    name: str
    owner: str
    writable: bool


type DataCopy = DataCopyAwaited | DataCopyPublished


class DataCopyAwaited(TypedDict):
    awaited: DataCopyAwaitedAwaited


class DataCopyAwaitedAwaited(TypedDict):
    former: NotRequired[PublishedCopy | None]
    resources: list[str]


class DataCopyPublished(TypedDict):
    published: PublishedCopy


class DataDatabase(TypedDict):
    database: Database


type DataEffect = Literal["none", "retained", "copied", "rewritten", "deleted", "unknown"]


class DataKeys(TypedDict):
    keys: DataKeysKeys


class DataKeysKeys(TypedDict):
    instance: str
    namespace: str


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


class Dataset(TypedDict):
    captured: str
    engine: EntryChangeKeyValueEngine
    image: str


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


type DeadLetterCause = Literal["cancelled", "failed", "attempts", "diverged", "invalid"]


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
    language: NotRequired[Language | None]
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
    value: dict[str, JsonValue]


type DeliveryState = DeliveryStatePending | DeliveryStateAccepted | DeliveryStateRefused | DeliveryStateSuppressed


class DeliveryStateAccepted(TypedDict):
    at: str
    kind: Literal["accepted"]
    receipt: str


class DeliveryStatePending(TypedDict):
    kind: Literal["pending"]
    retryAt: str


class DeliveryStateRefused(TypedDict):
    at: str
    kind: Literal["refused"]


class DeliveryStateSuppressed(TypedDict):
    at: str
    kind: Literal["suppressed"]


class DeliveryStatus(TypedDict):
    attempts: int
    completedParts: int
    delivery: str
    endpointId: str
    failure: str | None
    firing: bool
    occurrence: str
    receiver: str
    state: DeliveryState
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
    default_interface: NotRequired[str | None]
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


type DockerCleanup = DockerCleanupName | DockerCleanupNeeded


type DockerCleanupName = Literal["absent", "foreign", "removed"]


class DockerCleanupNeeded(TypedDict):
    needed: list[str]


class Dockerfile(TypedDict):
    context: NotRequired[str | None]
    develop: NotRequired[DockerfileDevelopment | None]
    env: dict[str, Expression]
    path: str
    secrets: dict[str, Expression]
    target: NotRequired[str | None]


class DockerfileDevelopment(TypedDict):
    sync: dict[str, str]
    target: NotRequired[str | None]


class DrainingWorker(TypedDict):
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
    container: ContainerRemoval


class EffectHost(TypedDict):
    host: HostCleanup


class EffectMachine(TypedDict):
    machine: ProviderImpact


class EffectNetwork(TypedDict):
    network: NetworkRemoval


class EffectObject(TypedDict):
    object: str | None


class EffectOrder(TypedDict):
    order: EffectOrderOrder


class EffectOrderOrder(TypedDict):
    found: str | None
    machine: ProviderImpact | None
    object: ObjectReference


class EffectRecords(TypedDict):
    records: list[RecordSetFields]


class EffectStorage(TypedDict):
    storage: EffectStorageStorage


class EffectStorageStorage(TypedDict):
    data: list[str]
    identities: list[list[str]]
    volumes: list[list[MountPoint | Retained]]


type EffectUnits = Literal["units"]


type Encoding = Literal["text", "secret", "port", "flag", "integer"]


class Endpoint(TypedDict):
    database: NotRequired[str | None]
    host: str
    port: int
    private: bool | None
    role: Role
    tls: bool | None


type Enforcement = Literal["supported", "requested", "unsupported"]


class Entry(TypedDict):
    archive: Archive
    change: EntryChange
    data: Data
    formerArchives: NotRequired[list[FormerArchive]]
    machine: str
    owners: list[str]
    recovery: NotRequired[str | None]


type EntryChange = EntryChangePostgres | EntryChangeKeyValue | EntryChangeBucket | EntryChangeVolume


class EntryChangeBucket(TypedDict):
    kind: Literal["bucket"]
    restore: BucketRestore


class EntryChangeKeyValue(TypedDict):
    archivedKeys: int
    currentKeys: int
    engine: EntryChangeKeyValueEngine
    kind: Literal["keyValue"]
    volume: Retained


type EntryChangeKeyValueEngine = Literal["valkey", "redis"]


class EntryChangePostgres(TypedDict):
    bytes: int
    kind: Literal["postgres"]
    limit: int
    objects: list[ObjectDifference]
    oid: int
    reader: ArchiveReader
    requiredBytes: int
    sourceSystem: int
    system: int


class EntryChangeVolume(TypedDict):
    kind: Literal["volume"]
    volume: Retained


class Environment(TypedDict):
    addresses: list[ReservedAddress]
    alerts: list[Alert]
    apps: NotRequired[list[str] | None]
    backup: NotRequired[Backups | None]
    billingExports: dict[str, str]
    collection: NotRequired[Collection | None]
    containers: list[EnvironmentContainersContainer]
    daemons: list[EnvironmentDaemonsDaemon]
    disks: list[EnvironmentDisksDisk]
    grants: list[Grant]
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


class EnvironmentContainersContainer(TypedDict):
    adopt: NotRequired[str | None]
    after: NotRequired[list[str]]
    aliases: NotRequired[list[str]]
    command: NotRequired[list[str] | None]
    cpus: NotRequired[float | None]
    env: dict[str, Expression]
    existing: NotRequired[str | None]
    files: NotRequired[dict[str, EnvironmentContainersContainerFilesValue]]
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


type EnvironmentContainersContainerFilesValue = Expression | ProgramFile


class EnvironmentDaemonsDaemon(TypedDict):
    adopt: NotRequired[str | None]
    after: NotRequired[list[str]]
    aliases: NotRequired[list[str]]
    binary: Binary
    command: list[str]
    cwd: NotRequired[str | None]
    env: dict[str, Expression]
    existing: NotRequired[str | None]
    files: NotRequired[dict[str, EnvironmentDaemonsDaemonFilesValue]]
    id: str
    keep: EnvironmentDaemonsDaemonKeepSupervision
    limits: Limits
    logs: NotRequired[Logs | None]
    mark: NotRequired[str | None]
    protect: NotRequired[bool]
    schedule: NotRequired[Schedule | None]
    scope: Scope | None
    timeout: NotRequired[str | None]
    user: NotRequired[str | None]


type EnvironmentDaemonsDaemonFilesValue = Expression | ProgramFile


class EnvironmentDaemonsDaemonKeepSupervision(TypedDict):
    attempts: Attempts
    ready: NotRequired[Readiness | None]
    reload: NotRequired[ServiceReload | None]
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
    baseline: int | None
    checkout: NotRequired[str | None]
    container: NotRequired[str | None]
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
    process: NotRequired[str | None]
    resource: dict[str, JsonValue]
    service: str | None
    session: NotRequired[str | None]
    severity: int | None
    span_events: int
    version: NotRequired[str | None]


class Estimate(TypedDict):
    priceWarnings: NotRequired[list[str]]
    prices: list[OfferPricesPrice]


class Exclusion(TypedDict):
    instance: str
    reason: ExclusionReason
    resource: str


type ExclusionReason = Literal["hosted-postgres", "object-storage", "retained-service", "retained-volume", "occupied", "endpoint"]


class ExecInput(TypedDict):
    command: list[str]
    program: str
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


type Expiry = ExpiryName | ExpiryAt


class ExpiryAt(TypedDict):
    at: str


type ExpiryName = Literal["scheduled", "never"]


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


type Expression = ExpressionOutput | ExpressionSecret | ExpressionLocalValue | ExpressionJoin | ExpressionJson | ExpressionToml | ExpressionBase64 | SettingValue


class ExpressionBase64(TypedDict):
    base64: ExpressionBase64Base64


class ExpressionBase64Base64(TypedDict):
    value: Expression


class ExpressionJoin(TypedDict):
    join: Join


class ExpressionJson(TypedDict):
    json: ExpressionJsonJson


class ExpressionJsonJson(TypedDict):
    value: Tree | None


class ExpressionLocalValue(TypedDict):
    localValue: LocalValue


class ExpressionOutput(TypedDict):
    output: ExpressionOutput2


ExpressionOutput2 = TypedDict("ExpressionOutput2", {
    "field": "Property",
    "from": "str",
})


class ExpressionSecret(TypedDict):
    secret: Secret


class ExpressionToml(TypedDict):
    toml: ExpressionTomlToml


class ExpressionTomlToml(TypedDict):
    value: Tree | None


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


class ExternalEndpoint(TypedDict):
    account: NotRequired[str | None]
    fields: ExternalEndpointFields
    owner: str
    schema: SchemaAuthority


class ExternalEndpointFields(TypedDict):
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
    exposes_machines: NotRequired[bool]
    ingress: list[IngressRule]
    internet_gateway: NotRequired[str | None]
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
    removed: list[FormerDatabase]


class FormerArchive(TypedDict):
    id: str
    keepUntil: str


class FormerData(TypedDict):
    backend: str
    entries: list[Entry]
    environment: str
    id: str
    keepUntil: str
    retained: list[FormerDatabase]
    scope: RestoreScope
    store: Store


class FormerDatabase(TypedDict):
    data: Data
    location: str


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
    data: NotRequired[str | None]
    environment: str
    lifetime: str
    schedules: bool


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


Grant = TypedDict("Grant", {
    "access": "Access",
    "fields": "list[Property]",
    "from": "str",
    "to": "list[str]",
})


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


class GuestDevice(TypedDict):
    links: list[str]
    serials: list[str]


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
    declared: NotRequired[list[list[str | SyncStatus]]]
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
    declared: NotRequired[list[list[str | SyncStatus]]]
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
    declared: NotRequired[list[list[str | SyncStatus]]]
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
    declared: NotRequired[list[list[str | SyncStatus]]]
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


class HostCleanup(TypedDict):
    engine: Uninstall
    settings: list[HostSetting]


class HostFile(TypedDict):
    content: str
    mode: str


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
    activity: PlanNamedMachinesMachineHostObservationActivity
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


type HostSetting = Literal["firewall", "sysctls"]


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


class ImportReport(TypedDict):
    access: NotRequired[Access | None]
    fields: list[Property]
    missing: NotRequired[MissingImport | None]
    object: NotRequired[str | None]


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
    excluded: list[str]
    file: str
    skipped: dict[str, str]


class Input(TypedDict):
    name: str
    output: Output
    producer: str


type InputSource = InputSourceOutput | InputSourceSecret


class InputSourceOutput(TypedDict):
    output: ExpressionOutput2


class InputSourceSecret(TypedDict):
    secret: str


class Inputs(TypedDict):
    files: NotRequired[dict[str, InputsFilesInput]]
    variables: NotRequired[dict[str, InputsFilesInput]]


type InputsFilesInput = InputsFilesInputKnown | InputsFilesInputPrivate | InputsFilesInputPending | InputsFilesInputNull | InputsFilesInputFailed | InputsFilesInputVaries


class InputsFilesInputFailed(TypedDict):
    content: NotRequired[str | None]
    declared: str
    reason: str
    sources: NotRequired[list[InputSource]]
    state: Literal["failed"]
    type: Encoding


class InputsFilesInputKnown(TypedDict):
    content: NotRequired[str | None]
    declared: str
    sources: NotRequired[list[InputSource]]
    state: Literal["known"]
    type: Encoding
    value: NotRequired[SettingValue | None]


class InputsFilesInputNull(TypedDict):
    content: NotRequired[str | None]
    declared: str
    sources: NotRequired[list[InputSource]]
    state: Literal["null"]
    type: Encoding


class InputsFilesInputPending(TypedDict):
    content: NotRequired[str | None]
    declared: str
    needs: dict[str, list[str]]
    sources: NotRequired[list[InputSource]]
    state: Literal["pending"]
    type: Encoding


class InputsFilesInputPrivate(TypedDict):
    content: NotRequired[str | None]
    declared: str
    sources: NotRequired[list[InputSource]]
    state: Literal["private"]
    type: Encoding


class InputsFilesInputVaries(TypedDict):
    content: NotRequired[str | None]
    declared: str
    sources: NotRequired[list[InputSource]]
    state: Literal["varies"]
    type: Encoding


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
    scope: Scope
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
    declared: NotRequired[list[list[str | SyncStatus]]]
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
    declared: NotRequired[list[list[str | SyncStatus]]]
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
    declared: NotRequired[list[list[str | SyncStatus]]]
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
    declared: NotRequired[list[list[str | SyncStatus]]]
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


class Join(TypedDict):
    parts: list[Expression]


type JsonType = Literal["object", "array", "string", "number", "integer", "boolean", "null"]


class Keyspace(TypedDict):
    avg_ttl: int
    expires: int
    hashes_with_expiring_fields: int
    keys: int


class Kv(TypedDict):
    aliases: NotRequired[list[str]]
    copies: NotRequired[Copies | None]
    protect: NotRequired[bool]


type Language = Literal["typescript", "python", "csharp", "rust"]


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
    endpoint: str | None
    id: str | None
    image: str
    name: str
    port: int | None
    predecessor: str | None
    reference: str
    replica: int | None


class Lifecycle(TypedDict):
    ready: NotRequired[Ready | None]
    reload: NotRequired[Reload | None]
    stop: Stop


type Lifetime = LifetimeExpiring | Literal["stable"]


class LifetimeExpiring(TypedDict):
    expiring: LifetimeExpiringExpiring


class LifetimeExpiringExpiring(TypedDict):
    renew: NotRequired[bool]
    time: str


class Limit(TypedDict):
    fresh_for: Duration
    held: Duration
    side: Side
    value: float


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


type Listing = ListingMachine | ListingAsset | ListingDatabase


class ListingAsset(TypedDict):
    asset: Estimate


class ListingDatabase(TypedDict):
    database: Offer


class ListingMachine(TypedDict):
    machine: Offering


class Local(TypedDict):
    containers: list[EnvironmentContainersContainer]
    daemons: list[EnvironmentDaemonsDaemon]
    docker: LocalDocker
    instances: list[Instance]
    overrides: list[Override]
    postgres: dict[str, SettingValue]
    secrets: NotRequired[SecretSource | None]
    selfHosted: list[SelfHostedService]
    volumes: list[EnvironmentVolumesVolume]


class LocalDocker(TypedDict):
    cpus: NotRequired[int | None]
    memory: NotRequired[str | None]
    start: NotRequired[Literal["login"] | None]


class LocalValue(TypedDict):
    local: Expression
    value: Expression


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
    blocker: Session | None
    blockers: int
    has_prepared_blocker: bool
    waited: float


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
    size: NotRequired[str | None]
    state: str
    temporary_disk: NotRequired[bool]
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
    host: MachineSampleHostReading
    readings: list[MachineSampleHostReading]


class MachineSampleHostReading(TypedDict):
    attributes: NotRequired[list[JsonValue]]
    checkout: NotRequired[str | None]
    container: NotRequired[str | None]
    deployment: NotRequired[str | None]
    environment: str | None
    failure: NotRequired[str | None]
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    namespace: str | None
    observed: str
    process: NotRequired[str | None]
    sample: NotRequired[Sample | None]
    service: str | None
    session: NotRequired[str | None]
    source: str
    version: NotRequired[str | None]


type MachineStatus = MachineStatusMoved | MachineStatusEnrolled | MachineStatusReported


class MachineStatusEnrolled(TypedDict):
    requested: str | None
    state: Literal["enrolled"]


class MachineStatusMoved(TypedDict):
    state: Literal["moved"]


class MachineStatusReported(TypedDict):
    active: bool
    lastSeen: str
    requested: str | None
    state: Literal["reported"]
    version: str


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


Message = TypedDict("Message", {
    "$defs": "dict[str, Subschema]",
    "$ref": "NotRequired[str | None]",
    "additionalProperties": "NotRequired[MessageAdditionalProperties | None]",
    "anyOf": "NotRequired[list[Subschema] | None]",
    "const": "NotRequired[SettingValue | None]",
    "description": "NotRequired[str | None]",
    "enum": "NotRequired[list[SettingValue] | None]",
    "items": "NotRequired[Subschema | None]",
    "oneOf": "NotRequired[list[Subschema] | None]",
    "properties": "NotRequired[dict[str, Subschema] | None]",
    "required": "list[str]",
    "type": "NotRequired[JsonType | None]",
})


type MessageAdditionalProperties = bool | Subschema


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
    prometheus: list[MachineSampleHostReading]


class MetricsInput(TypedDict):
    environment: NotRequired[str]
    history: NotRequired[str | None]
    otlp: NotRequired[bool]
    retain: NotRequired[bool]


type MissedTimes = Literal["newest", "all", "skip"]


class MissingImport(TypedDict):
    contract: str
    reason: Absence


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


class NetworkRemoval(TypedDict):
    before: list[str]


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
    env: dict[str, Expression]
    images: NotRequired[BuildImages | None]
    includeWorkspaceRoot: bool
    packages: NotRequired[SystemPackages | None]
    path: str
    secrets: dict[str, Expression]


class ObjectDifference(TypedDict):
    archive: JsonValue
    current: JsonValue
    object: str


type ObjectProperty = Literal["contentType", "contentEncoding", "contentDisposition", "contentLanguage", "cacheControl", "expires", "websiteRedirect", "userMetadata", "tags", "versionId", "lastModified", "retention", "legalHold", "eventHold"]


class ObjectReference(TypedDict):
    account: NotRequired[str | None]
    identity: Identity
    owner: NotRequired[str | None]
    scope: NotRequired[NativeScope | None]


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
    objective: ServiceLevelObjective
    outages: list[Outage]
    probe: ProbeIdentity
    state: AlertState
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
    occurrence: str
    opened: str
    severity: Severity
    state: AlertState
    through: str


class Offer(TypedDict):
    engine: OfferEngine
    extensions: NotRequired[list[str] | None]
    highAvailability: bool | None
    memoryBytes: int | None
    notes: NotRequired[list[str]]
    priceWarnings: NotRequired[list[str]]
    prices: list[OfferPricesPrice]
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


type Omitted = OmittedRecords | OmittedBefore


class OmittedBefore(TypedDict):
    kind: Literal["before"]
    value: int


class OmittedRecords(TypedDict):
    kind: Literal["records"]
    value: int


type OnChange = Literal["restart", "reload", "none"]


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
    source: ObjectReference
    sources: list[Source] | None


class OrderNetwork(TypedDict):
    dnsZone: NotRequired[str | None]
    id: str
    public: NotRequired[bool]


class Origin(TypedDict):
    adopt: NotRequired[str | None]
    existing: NotRequired[str | None]
    mark: NotRequired[str | None]


class Original(TypedDict):
    connected: list[Connection]
    first: str
    last: str
    waited: str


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


class Outcome(TypedDict):
    settlement: Settlement
    target: Target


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
    resources: dict[str, Binding]
    settings: dict[str, Expression]


type Owner = str


class Ownership(TypedDict):
    category: ServiceKind
    declared: str | None
    engine: ServiceEngine
    shares: dict[str, str]


class Package(TypedDict):
    build: NotRequired[list[str] | None]
    cache: list[str]
    env: dict[str, Expression]
    images: NotRequired[BuildImages | None]
    packages: NotRequired[SystemPackages | None]
    path: str
    secrets: dict[str, Expression]


type PackageCommand = Literal["refresh", "security", "docker"]


class PageOfErrorGroup(TypedDict):
    after: int
    omitted: NotRequired[Omitted | None]
    records: list[ErrorGroup]
    since: str
    until: str


class PageOfRouteStatistics(TypedDict):
    after: int
    omitted: NotRequired[Omitted | None]
    records: list[RouteStatistics]
    since: str
    until: str


class PageOfStoredBatch(TypedDict):
    after: int
    omitted: NotRequired[Omitted | None]
    records: list[StoredBatch]
    since: str
    until: str


class PageOfStoredSeries(TypedDict):
    after: int
    omitted: NotRequired[Omitted | None]
    records: list[StoredSeries]
    since: str
    until: str


class PageOfTrace(TypedDict):
    after: int
    omitted: NotRequired[Omitted | None]
    records: list[Trace]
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


type Phase = PhasePreparing | PhaseStarted | PhaseWaiting | PhaseSubmitted | PhaseCompleted | PhaseFailed | PhaseWithheld


class PhaseCompleted(TypedDict):
    status: Literal["completed"]


class PhaseFailed(TypedDict):
    failure: Failure[None]
    status: Literal["failed"]


class PhasePreparing(TypedDict):
    status: Literal["preparing"]


class PhaseStarted(TypedDict):
    request: str
    resumed: bool
    status: Literal["started"]


class PhaseSubmitted(TypedDict):
    object: str | None
    status: Literal["submitted"]


class PhaseWaiting(TypedDict):
    needs: dict[str, Wait]
    retryIn: Duration | None
    status: Literal["waiting"]


class PhaseWithheld(TypedDict):
    needs: dict[str, Wait]
    status: Literal["withheld"]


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
    awaitingRestore: NotRequired[dict[str, dict[str, Wait]]]
    backend: str
    changes: list[Change] | None
    containers: list[Container]
    daemons: list[Daemon]
    drift: NotRequired[Report | None]
    environment: str
    exec: dict[str, list[str]]
    failures: NotRequired[list[str]]
    imports: NotRequired[dict[str, ImportReport]]
    inputs: NotRequired[dict[str, Inputs]]
    instances: dict[str, Service]
    observed: dict[str, ObservedContainer] | None
    scope: Literal["local"]
    volumes: NotRequired[list[Volume]]


class PlanNamed(TypedDict):
    applications: dict[str, Application]
    assets: NotRequired[list[list[str | Observation | None]]]
    awaitingRestore: NotRequired[dict[str, dict[str, Wait]]]
    backend: str
    backup: NotRequired[Backups]
    backupCoverage: NotRequired[Coverage]
    basis: str | None
    buckets: list[BucketEvidence]
    changes: list[Change] | None
    choices: NotRequired[dict[str, Choice]]
    connectivity: NotRequired[dict[str, Network]]
    containers: list[Container]
    copies: NotRequired[dict[str, CopiedResource]]
    daemons: list[Daemon]
    databases: dict[str, Offer]
    declaredNetworks: list[Vpc]
    disks: NotRequired[dict[str, Estimate]]
    drift: NotRequired[Report | None]
    environment: str
    exposure: NotRequired[Exposure | None]
    failures: list[str]
    holdings: NotRequired[list[Holdings]]
    images: list[str]
    imports: NotRequired[dict[str, ImportReport]]
    ingress: Ingress | None
    inputs: NotRequired[dict[str, Inputs]]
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
    boot_price: NotRequired[Estimate | None]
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
    activity: PlanNamedMachinesMachineHostObservationActivity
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


class PlanNamedMachinesMachineHostObservationActivity(TypedDict):
    cpuSeconds: ReadingOfMapOfDouble
    disks: ReadingOfMapOfDiskActivity
    filesystems: ReadingOfArrayOfFilesystem
    interfaces: ReadingOfMapOfInterfaceActivity
    uptimeSeconds: ReadingOfDouble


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
    held: ObjectReference | None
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


type Point = PointLatest | PointBackup | PointTime


class PointBackup(TypedDict):
    backup: str


type PointLatest = Literal["latest"]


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
    copies: NotRequired[PostgresCopies | None]
    extensions: list[Extension]
    limits: PostgresLimits
    protect: NotRequired[bool]
    queries: NotRequired[str | None]
    settings: dict[str, SettingValue]
    structure: NotRequired[PostgresStructure | None]


class PostgresCopies(TypedDict):
    omit: list[str]
    sanitize: NotRequired[str | None]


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
    outcomes: list[Outcome]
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


class Program(TypedDict):
    name: str
    pid: int


class ProgramFile(TypedDict):
    change: OnChange
    content: Expression
    mode: NotRequired[str | None]
    owner: NotRequired[str | None]


type Progress = ProgressRun | ProgressRunEvent | ProgressRevision | ProgressChange | ProgressCurrent | ProgressActivity | ProgressOutput | ProgressException | ProgressWritten | ProgressDashboard | ProgressFailed | ProgressSettled | ProgressResend | ProgressBucketRestore


class ProgressActivity(TypedDict):
    activity: Activity | None
    address: str
    kind: Literal["activity"]


class ProgressBucketRestore(TypedDict):
    address: str
    conditions: RestoreConditions
    kind: Literal["bucketRestore"]


class ProgressChange(TypedDict):
    address: str
    kind: Literal["change"]
    phase: Phase


class ProgressCurrent(TypedDict):
    address: str
    current: Current
    kind: Literal["current"]


class ProgressDashboard(TypedDict):
    kind: Literal["dashboard"]
    url: str


class ProgressException(TypedDict):
    address: str
    exception: AppException
    kind: Literal["exception"]


class ProgressFailed(TypedDict):
    failure: Failure[None]
    kind: Literal["failed"]


class ProgressOutput(TypedDict):
    address: str
    kind: Literal["output"]
    text: str


class ProgressResend(TypedDict):
    delivery: str
    kind: Literal["resend"]
    occurrence: str
    part: int
    receiver: str


class ProgressRevision(TypedDict):
    kind: Literal["revision"]
    revision: str | None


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


class ProgressSettled(TypedDict):
    kind: Literal["settled"]


class ProgressWritten(TypedDict):
    address: str
    kind: Literal["written"]
    path: str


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


type ProviderName = Literal["aws", "azure", "backblaze", "cloudflare", "digitalocean", "doppler", "github", "google", "hostinger", "incus", "netbird", "open-bao", "rustfs", "s3-compatible", "seaweedfs", "tailscale"]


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


class Published(TypedDict):
    host: str
    port: int
    url: str | None


class PublishedCopy(TypedDict):
    expires: str | None
    resources: dict[str, CopiedResource]
    schedules: str | None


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


type QueryKind = Literal["batches", "errors", "exports", "routes", "series", "services", "traces"]


type QueryReport = QueryReportBatches | QueryReportErrors | QueryReportExports | QueryReportRoutes | QueryReportSeries | QueryReportServices | QueryReportTraces


class QueryReportBatches(TypedDict):
    kind: Literal["batches"]
    value: PageOfStoredBatch


class QueryReportErrors(TypedDict):
    kind: Literal["errors"]
    value: PageOfErrorGroup


class QueryReportExports(TypedDict):
    kind: Literal["exports"]
    value: list[QueueStatus]


class QueryReportRoutes(TypedDict):
    kind: Literal["routes"]
    value: PageOfRouteStatistics


class QueryReportSeries(TypedDict):
    kind: Literal["series"]
    value: PageOfStoredSeries


class QueryReportServices(TypedDict):
    kind: Literal["services"]
    value: PageOfRouteStatistics


class QueryReportTraces(TypedDict):
    kind: Literal["traces"]
    value: PageOfTrace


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
    observed: str
    required: int
    scope: QuotaScope
    used: int


class QuotaScope(TypedDict):
    account: str
    provider: Provider
    region: str | None


class Quote(TypedDict):
    account: str | None
    evidence: ReadingOfListing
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


type ReadingOfContainerState = ContainerState | UnavailableReading


type ReadingOfDistribution = Distribution | UnavailableReading


type ReadingOfDocker = Docker | UnavailableReading


type ReadingOfDouble = float | UnavailableReading


type ReadingOfFilesystem = Filesystem | UnavailableReading


type ReadingOfListing = Listing | UnavailableReading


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


type ReadingOfPressure = Pressure | UnavailableReading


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


class Rehearsal(TypedDict):
    archive: NotRequired[str | None]
    data: Data
    machine: NotRequired[str | None]
    restored: Rehearsed
    version: NotRequired[str | None]


class Rehearsals(TypedDict):
    every: str
    freshFor: str
    on: NotRequired[str | None]
    within: NotRequired[str | None]


type Rehearsed = RehearsedPostgres | RehearsedKeyValue | RehearsedFiles


class RehearsedFiles(TypedDict):
    bytes: int
    kind: Literal["files"]


class RehearsedKeyValue(TypedDict):
    keys: int
    kind: Literal["keyValue"]
    source: Dataset


class RehearsedPostgres(TypedDict):
    kind: Literal["postgres"]
    restored: VerifiedRestore
    source: RehearsedPostgresSourceSnapshot


class RehearsedPostgresSourceSnapshot(TypedDict):
    captured: str
    database: str
    image: str
    settings: dict[str, str]
    system: int


class ReindexInput(TypedDict):
    database: NotRequired[Database | None]
    environment: NotRequired[str]


type Relation = Literal["runs", "needs", "configures", "serves", "uses", "calls", "references", "follows", "runs-on"]


class ReleaseResumeInput(TypedDict):
    environment: str


type Reload = ReloadSignal | ReloadCommand


class ReloadCommand(TypedDict):
    command: list[str]


class ReloadSignal(TypedDict):
    signal: Signal


type Removal = Literal["stopped", "running", "term-end"]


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
    source: ArchivedSource
    store: Store
    subject: Subject
    version: str | None


class RemoveReportReceipt(TypedDict):
    kind: Literal["receipt"]
    value: RunHandle


class Removed(TypedDict):
    archive: str
    source: ArchivedSource
    version: str | None
    wasAbsent: bool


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
    kv: Kv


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


type Resource = ResourceService | ResourceProcess | ResourceEndpoint | ResourceGranted | ResourceUnresolved


class ResourceEndpoint(TypedDict):
    account: str | None
    address: str
    category: ServiceKind
    owner: str
    role: str | None
    schema: SchemaAuthority
    variables: list[str]


class ResourceGranted(TypedDict):
    address: str
    category: ServiceKind
    contract: str
    role: str | None
    variables: list[str]


class ResourceKey(TypedDict):
    network: str
    part: Part


type ResourceKind = Literal["postgres", "bucket", "cache", "kv", "stream", "identity"]


class ResourceOptions(TypedDict):
    aliases: NotRequired[list[str]]
    protect: NotRequired[bool]


class ResourceProcess(TypedDict):
    address: str
    category: ServiceKind
    process: str
    role: str | None
    variables: list[str]


class ResourceService(TypedDict):
    address: str
    category: ServiceKind
    instance: str
    owner: str
    role: str | None
    variables: list[str]


class ResourceUnresolved(TypedDict):
    address: str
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
    entries: list[Entry]
    environment: str
    id: str
    keepUntil: str
    scope: RestoreScope
    store: Store


class RestoreConditions(TypedDict):
    add: Enforcement | None
    etagOmissions: list[ObjectProperty]
    provider: Provider
    remove: Enforcement | None
    replace: Enforcement | None


type RestoreReport = RestoreReportReceipt | RestoreReportPlan | RestoreReportDataRestored | RestoreReportHostedPlan | RestoreReportRestored | RestoreReportHostedBackups


class RestoreReportDataRestored(TypedDict):
    kind: Literal["dataRestored"]
    value: RestoredData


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


class RestoreReportPlan(TypedDict):
    kind: Literal["plan"]
    value: Restoration


class RestoreReportReceipt(TypedDict):
    kind: Literal["receipt"]
    value: RunHandle


class RestoreReportRestored(TypedDict):
    kind: Literal["restored"]
    value: Restored


type RestoreScope = Literal["selected", "databases", "machineRecovery"]


class Restored(TypedDict):
    failures: list[str]
    former: ObjectReference
    instance: str
    machines: dict[str, MachineApplied]
    plan: Plan
    release: DeploymentIdentity | None
    released: list[str]
    removed: list[str]
    server: ObjectReference
    withheld: dict[str, dict[str, Wait]]


class RestoredData(TypedDict):
    applied: NotRequired[Applied | None]
    backend: str
    entries: list[Entry]
    environment: str
    id: str
    keepUntil: str
    retained: list[FormerDatabase]
    scope: RestoreScope
    store: Store
    verified: NotRequired[dict[str, VerifiedRestore]]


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
    created: str | None
    storage: VolumeStorage
    volume: str


type Retention = RetentionName | RetentionFormer


class RetentionFormer(TypedDict):
    former: str


type RetentionName = Literal["source", "lost"]


class RetireMachine(TypedDict):
    capacity: EnvironmentMachinesMachineCapacity
    machine: str
    providerId: str
    storage: StorageDisposition


class Retirement(TypedDict):
    actions: list[list[Target | Effect]]
    backend: str
    basis: Basis
    engines: dict[str, str]
    environment: str
    graph: list[Change]
    outcomes: list[Outcome]
    selection: Selection
    withdrawals: dict[str, list[str]]


class ReviewedRelease(TypedDict):
    fingerprint: str
    scope: ReviewedReleaseScope


class ReviewedReleaseScope(TypedDict):
    read: list[str]
    write: list[str]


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
    apply: NotRequired[bool]
    environment: str
    id: NotRequired[str | None]
    interrupt: NotRequired[bool]
    withdraw: NotRequired[bool]


type RotateReport = RotateReportPlan | RotateReportRotated


class RotateReportPlan(TypedDict):
    kind: Literal["plan"]
    value: RotateReportPlan2


class RotateReportPlan2(TypedDict):
    addresses: list[str]
    backups: list[str]
    environment: str
    id: str | None
    machines: list[str]
    phase: RotateReportPlan2Phase
    programs: dict[str, Interruption]
    refusals: dict[str, str]
    runs: list[AwaitedRun]
    unsupported: dict[str, str]


type RotateReportPlan2Phase = Literal["issuing", "moving", "retiring", "complete", "returning", "withdrawing", "withdrawn"]


class RotateReportRotated(TypedDict):
    kind: Literal["rotated"]
    value: Rotated


class Rotated(TypedDict):
    addresses: list[str]
    apps: list[str]
    environment: str
    id: str
    phase: RotateReportPlan2Phase
    unsupported: dict[str, str]
    workloads: list[str]


class Route(TypedDict):
    destination: IpNet
    id: str
    nextHop: NextHop | None
    owned: bool
    ready: bool


class RouteStatistics(TypedDict):
    baseline: Latency | None
    change: LatencyChange | None
    checkout: NotRequired[str | None]
    container: NotRequired[str | None]
    deployment: NotRequired[str | None]
    environment: str | None
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    kind: str
    latency: Latency | None
    method: str | None
    namespace: str | None
    process: NotRequired[str | None]
    route: str | None
    service: str | None
    session: NotRequired[str | None]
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


type Sample = SampleHost | SampleListing | SampleContainer | SamplePostgres | SampleDatabases | SamplePooler | SampleKeyValue | SampleExposition | SampleMetrics


class SampleContainer(TypedDict):
    container: ContainerUsage


class SampleDatabases(TypedDict):
    databases: DatabaseSizes


class SampleExposition(TypedDict):
    exposition: Batch


class SampleHost(TypedDict):
    host: HostSample


class SampleKeyValue(TypedDict):
    keyValue: SampleKeyValueKeyServerSample


class SampleKeyValueKeyServerSample(TypedDict):
    databases: dict[str, Keyspace]
    info: dict[str, str]
    time: str


class SampleListing(TypedDict):
    listing: int


class SampleMetrics(TypedDict):
    metrics: list[JsonValue]


class SamplePooler(TypedDict):
    pooler: PoolerSample


class SamplePostgres(TypedDict):
    postgres: ServerSample


class Schedule(TypedDict):
    cron: str
    missed: MissedTimes
    overlap: Overlap


class Schema(TypedDict):
    digest: str
    instance: str
    owner: str


type SchemaAuthority = Literal["read", "reconcile"]


type SchemaRisk = Literal["drop-schema", "drop-table", "drop-column", "drop-sequence", "drop-type", "alter-column-type", "restart-sequence", "expose-rows"]


type Scope = Literal["user", "system"]


class Scrape(TypedDict):
    endpoint: str
    instance: NotRequired[str | None]
    maximum: NotRequired[str | None]
    service: str
    timeout: NotRequired[str | None]


type SealedFileIdentity = str | SealedFileIdentityFile


class SealedFileIdentityFile(TypedDict):
    file: str


class Secret(TypedDict):
    name: NotRequired[str | None]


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
    exchange: NotRequired[SecretSource | None]
    state: NotRequired[SecretSource | None]
    suppliers: NotRequired[SecretSource | None]


type Selection = SelectionWorkloads | SelectionObsolete


class SelectionObsolete(TypedDict):
    obsolete: SelectionObsoleteObsolete


class SelectionObsoleteObsolete(TypedDict):
    data: list[str]


type SelectionWorkloads = Literal["workloads"]


type Selector = SelectorDatabase | SelectorResource


class SelectorDatabase(TypedDict):
    database: Database


class SelectorResource(TypedDict):
    resource: str


type SelfHostedService = Literal["redis", "rustfs"]


class Server(TypedDict):
    administrator: NotRequired[str | None]
    capacity: Capacity | None
    connectionName: NotRequired[str | None]
    createdAt: NotRequired[str | None]
    endpoints: list[Endpoint]
    engine: Software
    expiresAt: NotRequired[str | None]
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
    oldest_statement: Session | None
    oldest_transaction: Session | None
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


class ServiceId(TypedDict):
    name: str
    scope: Scope


type ServiceKind = ServiceKindName | ResourceKind


type ServiceKindName = Literal["queue", "process", "reverse-proxy"]


class ServiceLevelObjective(TypedDict):
    interval: Duration
    name: str
    target: float
    window: Duration


type ServiceReload = Reload | Literal["notify"]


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
    application: str | None
    database: str | None
    kind: str
    pid: int
    role: str | None
    state: str
    statement: float | None
    transaction: float | None
    wait_event_type: str


class SettingChanges(TypedDict):
    loaded: bool
    reconnect: list[str]
    reload: list[str]
    restart: list[str]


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


type SettlementKeptKeptReason = SettlementKeptKeptReasonName | SettlementKeptKeptReasonData | SettlementKeptKeptReasonStored | SettlementKeptKeptReasonUnrecorded | SettlementKeptKeptReasonAttached | SettlementKeptKeptReasonProtected | SettlementKeptKeptReasonGranted | SettlementKeptKeptReasonRestoring | SettlementKeptKeptReasonHolding | SettlementKeptKeptReasonMoving | SettlementKeptKeptReasonUnretired | SettlementKeptKeptReasonUnnamed | SettlementKeptKeptReasonStated


class SettlementKeptKeptReasonAttached(TypedDict):
    attached: list[str]


class SettlementKeptKeptReasonData(TypedDict):
    data: list[str]


class SettlementKeptKeptReasonGranted(TypedDict):
    granted: SettlementKeptKeptReasonGrantedGranted


class SettlementKeptKeptReasonGrantedGranted(TypedDict):
    object: str
    users: list[str]


class SettlementKeptKeptReasonHolding(TypedDict):
    holding: list[str]


class SettlementKeptKeptReasonMoving(TypedDict):
    moving: list[str]


type SettlementKeptKeptReasonName = Literal["declared", "session", "ingress", "ingress-owner", "recovery", "transition", "unidentified", "auto-remove", "vanished", "undeclared", "ordered"]


class SettlementKeptKeptReasonProtected(TypedDict):
    protected: str


class SettlementKeptKeptReasonRestoring(TypedDict):
    restoring: list[str | Retention]


class SettlementKeptKeptReasonStated(TypedDict):
    stated: str


class SettlementKeptKeptReasonStored(TypedDict):
    stored: str


class SettlementKeptKeptReasonUnnamed(TypedDict):
    unnamed: str


class SettlementKeptKeptReasonUnrecorded(TypedDict):
    unrecorded: str | None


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


type Side = Literal["above", "below"]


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
    runs_schedules: bool
    streams: list[StreamStatistics]


class Status(TypedDict):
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
    samples: list[StoredSeriesSamplesSample]
    unit: str


class StoredSeriesSamplesSample(TypedDict):
    age: str
    at: str
    rate: float | None
    value: float | None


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


Subschema = TypedDict("Subschema", {
    "$ref": "NotRequired[str | None]",
    "additionalProperties": "NotRequired[SubschemaAdditionalProperties | None]",
    "anyOf": "NotRequired[list[Subschema] | None]",
    "const": "NotRequired[SettingValue | None]",
    "description": "NotRequired[str | None]",
    "enum": "NotRequired[list[SettingValue] | None]",
    "items": "NotRequired[Subschema | None]",
    "oneOf": "NotRequired[list[Subschema] | None]",
    "properties": "NotRequired[dict[str, Subschema] | None]",
    "required": "list[str]",
    "type": "NotRequired[JsonType | None]",
})


type SubschemaAdditionalProperties = bool | Subschema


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
    reload: NotRequired[ServiceReload | None]
    restart: Restart
    start: Start
    stop: Stop


class Survey(TypedDict):
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]
    managed: list[str]
    resources: list[Surveyed]


class Surveyed(TypedDict):
    declared: NotRequired[list[list[str | SyncStatus]]]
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


type SyncStatus = SyncStatusName | SyncStatusRefused


type SyncStatusName = Literal["synced", "progressing", "out-of-sync"]


class SyncStatusRefused(TypedDict):
    refused: Refusal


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
    rule: str
    severity: Severity
    state: AlertState
    subject: dict[str, str]


class TelemetryAlertInput(TypedDict):
    end: NotRequired[list[str]]
    environment: str
    history: NotRequired[str | None]
    until: NotRequired[str | None]
    webhook: NotRequired[str | None]
    webhookTimeout: NotRequired[str]


class TelemetryException(TypedDict):
    file: str | None
    frame: str | None
    function: str | None
    kind: str | None
    message: str | None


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
    after: NotRequired[int | None]
    baseline: NotRequired[str | None]
    before: NotRequired[int | None]
    checkout: NotRequired[str | None]
    container: NotRequired[str | None]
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
    process: NotRequired[str | None]
    route: NotRequired[str | None]
    service: NotRequired[str | None]
    session: NotRequired[str | None]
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


type Threshold = ThresholdLimit | ThresholdAbsent


class ThresholdAbsent(TypedDict):
    absent: ThresholdAbsentAbsent


class ThresholdAbsentAbsent(TypedDict):
    held: Duration


class ThresholdLimit(TypedDict):
    limit: Limit


class ThresholdState(TypedDict):
    latest: list[str | float] | None
    since: str | None
    threshold: Threshold


class TimeoutSeconds(TypedDict):
    icmp: int | None
    tcp: int | None
    udp: int | None


class Trace(TypedDict):
    duration_ns: int
    events: list[TraceEvent]
    id: str
    spans: list[TraceSpan]
    start: str


class TraceEvent(TypedDict):
    at: str
    attributes: dict[str, JsonValue]
    body: str | None
    checkout: NotRequired[str | None]
    container: NotRequired[str | None]
    deployment: NotRequired[str | None]
    environment: str | None
    exception: TelemetryException | None
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    name: str | None
    namespace: str | None
    process: NotRequired[str | None]
    service: str | None
    session: NotRequired[str | None]
    severity: int | None
    version: NotRequired[str | None]


class TraceSpan(TypedDict):
    attributes: dict[str, JsonValue]
    checkout: NotRequired[str | None]
    container: NotRequired[str | None]
    deployment: NotRequired[str | None]
    depth: int
    duration_ns: int
    environment: str | None
    events: list[TraceEvent]
    failed: bool
    host: NotRequired[str | None]
    id: str
    instance: NotRequired[str | None]
    kind: str
    message: str | None
    name: str
    namespace: str | None
    parent: str | None
    process: NotRequired[str | None]
    service: str | None
    session: NotRequired[str | None]
    start: str
    version: NotRequired[str | None]


class Transfer(TypedDict):
    doneBytes: int
    totalBytes: int | None


type Tree = TreeObject | TreeArray | float | Expression


class TreeArray(TypedDict):
    array: list[Tree | None]


class TreeObject(TypedDict):
    object: dict[str, Tree | None]


class UnavailableReading(TypedDict):
    error: str


class Uninstall(TypedDict):
    docker: DockerCleanup
    paths: list[str]
    units: list[str]


class Unread(TypedDict):
    machine: str
    reason: str


class UpInput(TypedDict):
    names: NotRequired[list[str]]
    schedules: NotRequired[bool]


class UpSession(TypedDict):
    components: dict[str, Component]
    failure: Failure[None] | None
    files: list[str]
    revision: str | None
    settled: bool
    telemetry: str | None


class UpgradePrice(TypedDict):
    itemPriceId: str | None
    price: str | None


class Upkeep(TypedDict):
    files: dict[str, HostFile]
    firewall: bool
    packages: list[str]
    sysctls: dict[str, str]


class Usage(TypedDict):
    ownBytes: int
    promisedBytes: int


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


class VolumeIdentity(TypedDict):
    archive: str | None
    owner: str


type VolumeStorage = VolumeStorageAnonymous | VolumeStorageMachine | VolumeStorageDisk


type VolumeStorageAnonymous = Literal["anonymous"]


class VolumeStorageDisk(TypedDict):
    disk: VolumeStorageDiskDisk


class VolumeStorageDiskDisk(TypedDict):
    directory: str
    disk: str
    identity: VolumeIdentity


class VolumeStorageMachine(TypedDict):
    machine: VolumeIdentity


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


type Wait = WaitName | WaitValues


type WaitName = Literal["end", "success", "release", "restore"]


class WaitValues(TypedDict):
    values: list[str]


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
    copy: NotRequired[DataCopy | None]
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
    abandoned: list[WithheldSnapshotRecordsRecordAbandonedRequest]
    current: WithheldSnapshotRecordsRecordAbandonedRequest | None
    latest: WithheldSnapshotRecordsRecordAbandonedRequest | None


class WithheldSnapshotRecordsRecordAbandonedRequest(TypedDict):
    action: Action
    at: str
    basis: str | None
    dependencies: list[str]
    id: str
    inputs: Outputs
    outcome: WithheldSnapshotRecordsRecordAbandonedRequestOutcome | None
    protected: bool
    receipt: JsonValue
    references: list[str]
    release: str | None
    scope: str | None
    work: JsonValue


class WithheldSnapshotRecordsRecordAbandonedRequestOutcome(TypedDict):
    at: str
    result: ResultOfOutputsOrString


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


class Writers(TypedDict):
    containers: list[str]
    daemons: list[ServiceId]


class Written(TypedDict):
    files: list[str]
    kept: list[str]
    removed: list[str]


class Zone(TypedDict):
    account: str | None
    domain: str
    nameServers: list[str]
    plan: str | None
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
BACKUP_TEST: Final[Operation[BackupTestInput, Rehearsal]] = Operation("backup test")
CONFIG: Final[Operation[ConfigInput, Backend]] = Operation("config")
CONNECT: Final[Operation[ConnectInput, Execution]] = Operation("connect")
CONTROLLER_INSTALL: Final[Operation[ControllerInstallInput, Status]] = Operation("controller install")
CONTROLLER_REMOVE: Final[Operation[ControllerRemoveInput, Status]] = Operation("controller remove")
CONTROLLER_STATUS: Final[Operation[ControllerStatusInput, Status]] = Operation("controller status")
CONTROLLER_UPDATE: Final[Operation[ControllerUpdateInput, Status]] = Operation("controller update")
COPY: Final[Operation[CopyInput, Copied]] = Operation("copy")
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
ROTATE: Final[Operation[RotateInput, RotateReport]] = Operation("rotate")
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
UP: Final[Operation[UpInput, UpSession]] = Operation("up")
WORKLOAD_RUN: Final[Operation[WorkloadRunInput, WorkloadReceipt]] = Operation("workload run")
WORKLOAD_RUNS: Final[Operation[WorkloadRunsInput, WorkloadHistory]] = Operation("workload runs")

__all__ = [
    "ALERT_ACKNOWLEDGE",
    "ALERT_LIST",
    "ALERT_SILENCE",
    "APPLY",
    "Absence",
    "AbsenceName",
    "AbsenceSuperseded",
    "AbsenceSupersededSuperseded",
    "AbsenceUnpinned",
    "AbsenceUnpinnedUnpinned",
    "AbsenceUnreachable",
    "AbsenceUnreachableUnreachable",
    "AbsenceUnread",
    "AbsenceUnreadUnread",
    "AbsenceWithheld",
    "AbsenceWithheldWithheld",
    "Accelerators",
    "AcceleratorsDevicesValueHolder",
    "AcceleratorsDevicesValueHolderContainer",
    "AcceleratorsDevicesValueHolderProcess",
    "AcceleratorsDevicesValueHolderWorkload",
    "Access",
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
    "AlertState",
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
    "AppException",
    "AppFilesValue",
    "AppProcessesProcess",
    "AppProcessesProcessFilesValue",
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
    "ApplyReportDataRestored",
    "ApplyReportFormerDataRemoved",
    "ApplyReportPartialPlan",
    "ApplyReportReceipt",
    "ApplyReportRemoved",
    "ApplyReportRemovedApplied",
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
    "Attachment",
    "Attempt",
    "Attempts",
    "Availability",
    "AwaitedRun",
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
    "Backup",
    "BackupCreateBackups",
    "BackupCreateBackupsFailuresFailure",
    "BackupCreateBackupsUnread",
    "BackupCreateBackupsUnreadMalformed",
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
    "Basis",
    "Batch",
    "BatchLogs",
    "BatchMetrics",
    "BatchTraces",
    "Billing",
    "BillingAccountsAccount",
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
    "BuildImages",
    "BurnRate",
    "BurnRateRule",
    "BurnRateRuleConditionBurnRate",
    "BurnRateState",
    "BurnRateStateLongAvailability",
    "CONFIG",
    "CONNECT",
    "CONTROLLER_INSTALL",
    "CONTROLLER_REMOVE",
    "CONTROLLER_STATUS",
    "CONTROLLER_UPDATE",
    "COPY",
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
    "Cleared",
    "ClearedCopy",
    "ClearedCronJob",
    "ClearedForeignServer",
    "ClearedLargeObjects",
    "ClearedQueue",
    "ClearedRows",
    "ClearedSubscription",
    "ClearedUnmatched",
    "CloudflareTunnel",
    "CloudflareZone",
    "Collection",
    "Committed",
    "Component",
    "ConfigInput",
    "Configuration",
    "ConflictResolution",
    "ConflictingMessage",
    "ConnectInput",
    "Connection",
    "Container",
    "ContainerFilesValue",
    "ContainerRemoval",
    "ContainerState",
    "ContainerUsage",
    "ControllerInstallInput",
    "ControllerRemoveInput",
    "ControllerStatusInput",
    "ControllerUpdateInput",
    "Copied",
    "CopiedResource",
    "Copies",
    "CopyInput",
    "CopySource",
    "CopySourceCheckout",
    "CopySourceEnvironment",
    "CopySourceEnvironmentEnvironment",
    "Cores",
    "CostInput",
    "CostReport",
    "Coverage",
    "Crate",
    "Current",
    "CurrentAbsent",
    "CurrentCompleted",
    "CurrentExited",
    "CurrentExternal",
    "CurrentServing",
    "DAEMON_RESTART",
    "DAEMON_STATUS",
    "DELIVERY",
    "DESTROY",
    "DRIFT",
    "Daemon",
    "DaemonAction",
    "DaemonFilesValue",
    "DaemonRestartInput",
    "DaemonRestartReport",
    "DaemonStatusInput",
    "Data",
    "DataBucket",
    "DataBucketBucket",
    "DataCopy",
    "DataCopyAwaited",
    "DataCopyAwaitedAwaited",
    "DataCopyPublished",
    "DataDatabase",
    "DataEffect",
    "DataKeys",
    "DataKeysKeys",
    "DataVolume",
    "Database",
    "DatabaseActivity",
    "DatabaseReport",
    "DatabaseSizes",
    "Dataset",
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
    "DeliveryState",
    "DeliveryStateAccepted",
    "DeliveryStatePending",
    "DeliveryStateRefused",
    "DeliveryStateSuppressed",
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
    "DockerCleanup",
    "DockerCleanupName",
    "DockerCleanupNeeded",
    "Dockerfile",
    "DockerfileDevelopment",
    "DrainingWorker",
    "DriftInput",
    "Duration",
    "EXEC",
    "Edge",
    "Effect",
    "EffectAbandoned",
    "EffectContainer",
    "EffectHost",
    "EffectMachine",
    "EffectNetwork",
    "EffectObject",
    "EffectOrder",
    "EffectOrderOrder",
    "EffectRecords",
    "EffectStorage",
    "EffectStorageStorage",
    "EffectUnits",
    "Encoding",
    "Endpoint",
    "Enforcement",
    "Entry",
    "EntryChange",
    "EntryChangeBucket",
    "EntryChangeKeyValue",
    "EntryChangeKeyValueEngine",
    "EntryChangePostgres",
    "EntryChangeVolume",
    "Environment",
    "EnvironmentContainersContainer",
    "EnvironmentContainersContainerFilesValue",
    "EnvironmentDaemonsDaemon",
    "EnvironmentDaemonsDaemonFilesValue",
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
    "Estimate",
    "Exclusion",
    "ExclusionReason",
    "ExecInput",
    "Execution",
    "ExecutionInterruption",
    "ExitStatus",
    "ExitStatusExited",
    "ExitStatusSignalled",
    "Expired",
    "Expiry",
    "ExpiryAt",
    "ExpiryName",
    "Export",
    "ExportFailure",
    "Exposure",
    "Expression",
    "ExpressionBase64",
    "ExpressionBase64Base64",
    "ExpressionJoin",
    "ExpressionJson",
    "ExpressionJsonJson",
    "ExpressionLocalValue",
    "ExpressionOutput",
    "ExpressionOutput2",
    "ExpressionSecret",
    "ExpressionToml",
    "ExpressionTomlToml",
    "Extension",
    "ExtensionChange",
    "ExtensionIndex",
    "ExtensionVersion",
    "ExternalEndpoint",
    "ExternalEndpointFields",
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
    "FormerArchive",
    "FormerData",
    "FormerDatabase",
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
    "Grant",
    "GroupChange",
    "GroupStatistics",
    "GuestDevice",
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
    "HostCleanup",
    "HostFile",
    "HostIdentity",
    "HostIdentityHostAuthority",
    "HostIdentityHostKey",
    "HostResources",
    "HostSample",
    "HostSamplePressure",
    "HostSetting",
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
    "ImportReport",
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
    "InputSource",
    "InputSourceOutput",
    "InputSourceSecret",
    "Inputs",
    "InputsFilesInput",
    "InputsFilesInputFailed",
    "InputsFilesInputKnown",
    "InputsFilesInputNull",
    "InputsFilesInputPending",
    "InputsFilesInputPrivate",
    "InputsFilesInputVaries",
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
    "JobStatus",
    "JobStatusCancelled",
    "JobStatusCancelledCancelled",
    "JobStatusCompleted",
    "JobStatusCompletedCompleted",
    "JobStatusFailed",
    "JobStatusFailedFailed",
    "JobStatusPending",
    "JobStatusPendingPending",
    "Join",
    "JsonType",
    "JsonValue",
    "Keyspace",
    "Kv",
    "LOGS",
    "Language",
    "Latency",
    "LatencyChange",
    "Launch",
    "Lifecycle",
    "Lifetime",
    "LifetimeExpiring",
    "LifetimeExpiringExpiring",
    "Limit",
    "Limits",
    "Link",
    "LinkState",
    "Listed",
    "Listing",
    "ListingAsset",
    "ListingDatabase",
    "ListingMachine",
    "Local",
    "LocalDocker",
    "LocalValue",
    "Location",
    "Lock",
    "LockActivity",
    "LockWait",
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
    "MachineSampleHostReading",
    "MachineStatus",
    "MachineStatusEnrolled",
    "MachineStatusMoved",
    "MachineStatusReported",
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
    "MessageAdditionalProperties",
    "MessageBinding",
    "MessageBindingForwarded",
    "MessageBindingStored",
    "MessageBindingStoredStored",
    "MetricsCollection",
    "MetricsInput",
    "MissedTimes",
    "MissingImport",
    "Monitoring",
    "MountPoint",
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
    "NetworkRemoval",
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
    "ObjectReference",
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
    "Omitted",
    "OmittedBefore",
    "OmittedRecords",
    "OnChange",
    "Operation",
    "OperationResult",
    "OperationResultCompleted",
    "OperationResultFailed",
    "Order",
    "OrderNetwork",
    "Origin",
    "Original",
    "OsString",
    "OsStringUnix",
    "OsStringWindows",
    "Otlp",
    "OtlpProtocol",
    "Outage",
    "OutboxStatistics",
    "Outcome",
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
    "PageOfRouteStatistics",
    "PageOfStoredBatch",
    "PageOfStoredSeries",
    "PageOfTrace",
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
    "PhasePreparing",
    "PhaseStarted",
    "PhaseSubmitted",
    "PhaseWaiting",
    "PhaseWithheld",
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
    "PlanNamedMachinesMachineHostObservationActivity",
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
    "PointLatest",
    "PointTime",
    "Pool",
    "PoolerSample",
    "Ports",
    "Position",
    "Postgres",
    "PostgresCopies",
    "PostgresLimits",
    "PostgresStore",
    "PostgresStructure",
    "PowerState",
    "PreparedTransaction",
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
    "Program",
    "ProgramFile",
    "Progress",
    "ProgressActivity",
    "ProgressBucketRestore",
    "ProgressChange",
    "ProgressCurrent",
    "ProgressDashboard",
    "ProgressException",
    "ProgressFailed",
    "ProgressOutput",
    "ProgressResend",
    "ProgressRevision",
    "ProgressRun",
    "ProgressRunEvent",
    "ProgressSettled",
    "ProgressWritten",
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
    "Published",
    "PublishedCopy",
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
    "QueryReportTraces",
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
    "ReadingOfContainerState",
    "ReadingOfDistribution",
    "ReadingOfDocker",
    "ReadingOfDouble",
    "ReadingOfFilesystem",
    "ReadingOfListing",
    "ReadingOfMapOfContainer",
    "ReadingOfMapOfContainerMeasuredContainer",
    "ReadingOfMapOfDiskActivity",
    "ReadingOfMapOfDouble",
    "ReadingOfMapOfInterfaceActivity",
    "ReadingOfMemory",
    "ReadingOfNonZeroU32",
    "ReadingOfNullableMeasurements",
    "ReadingOfPressure",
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
    "Refusal",
    "RefusalInvalid",
    "RefusalName",
    "RefusalState",
    "RefusalUnsupported",
    "RefusedBatch",
    "RegistryConnection",
    "RegistryConnectionAuthority",
    "Rehearsal",
    "Rehearsals",
    "Rehearsed",
    "RehearsedFiles",
    "RehearsedKeyValue",
    "RehearsedPostgres",
    "RehearsedPostgresSourceSnapshot",
    "ReindexInput",
    "Relation",
    "ReleaseResumeInput",
    "Reload",
    "ReloadCommand",
    "ReloadSignal",
    "Removal",
    "RemoveReport",
    "RemoveReportArchiveRemoved",
    "RemoveReportPlan",
    "RemoveReportPlanRemoval",
    "RemoveReportReceipt",
    "Removed",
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
    "ResourceEndpoint",
    "ResourceGranted",
    "ResourceKey",
    "ResourceKind",
    "ResourceOptions",
    "ResourceProcess",
    "ResourceService",
    "ResourceUnresolved",
    "Restart",
    "Restorable",
    "Restoration",
    "RestoreConditions",
    "RestoreReport",
    "RestoreReportDataRestored",
    "RestoreReportHostedBackups",
    "RestoreReportHostedPlan",
    "RestoreReportHostedPlanRestoration",
    "RestoreReportPlan",
    "RestoreReportReceipt",
    "RestoreReportRestored",
    "RestoreScope",
    "Restored",
    "RestoredData",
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
    "Retention",
    "RetentionFormer",
    "RetentionName",
    "RetireMachine",
    "Retirement",
    "ReviewedRelease",
    "ReviewedReleaseScope",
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
    "RotateReport",
    "RotateReportPlan",
    "RotateReportPlan2",
    "RotateReportPlan2Phase",
    "RotateReportRotated",
    "Rotated",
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
    "SampleContainer",
    "SampleDatabases",
    "SampleExposition",
    "SampleHost",
    "SampleKeyValue",
    "SampleKeyValueKeyServerSample",
    "SampleListing",
    "SampleMetrics",
    "SamplePooler",
    "SamplePostgres",
    "Schedule",
    "Schema",
    "SchemaAuthority",
    "SchemaRisk",
    "Scope",
    "Scrape",
    "SealedFileIdentity",
    "SealedFileIdentityFile",
    "Secret",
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
    "Selector",
    "SelectorDatabase",
    "SelectorResource",
    "SelfHostedService",
    "Server",
    "ServerSample",
    "ServerState",
    "ServerStateDeleting",
    "Service",
    "ServiceEngine",
    "ServiceId",
    "ServiceKind",
    "ServiceKindName",
    "ServiceLevelObjective",
    "ServiceReload",
    "ServiceStatus",
    "Session",
    "SettingChanges",
    "SettingValue",
    "Settings",
    "Settlement",
    "SettlementKept",
    "SettlementKeptKeptReason",
    "SettlementKeptKeptReasonAttached",
    "SettlementKeptKeptReasonData",
    "SettlementKeptKeptReasonGranted",
    "SettlementKeptKeptReasonGrantedGranted",
    "SettlementKeptKeptReasonHolding",
    "SettlementKeptKeptReasonMoving",
    "SettlementKeptKeptReasonName",
    "SettlementKeptKeptReasonProtected",
    "SettlementKeptKeptReasonRestoring",
    "SettlementKeptKeptReasonStated",
    "SettlementKeptKeptReasonStored",
    "SettlementKeptKeptReasonUnnamed",
    "SettlementKeptKeptReasonUnrecorded",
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
    "Side",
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
    "StoredSeriesSamplesSample",
    "StoredSignal",
    "Stream",
    "StreamOrigin",
    "StreamStatistics",
    "Structure",
    "Subject",
    "Subnet",
    "Subschema",
    "SubschemaAdditionalProperties",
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
    "SyncStatus",
    "SyncStatusName",
    "SyncStatusRefused",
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
    "TelemetryException",
    "TelemetryProbeInput",
    "TelemetryQueryInput",
    "TelemetryReleasesInput",
    "TelemetryRetentionInput",
    "TelemetrySignal",
    "TelemetrySloInput",
    "Threshold",
    "ThresholdAbsent",
    "ThresholdAbsentAbsent",
    "ThresholdLimit",
    "ThresholdState",
    "TimeoutSeconds",
    "Trace",
    "TraceEvent",
    "TraceSpan",
    "Transfer",
    "Tree",
    "TreeArray",
    "TreeObject",
    "UP",
    "UnavailableReading",
    "Uninstall",
    "Unread",
    "UpInput",
    "UpSession",
    "UpgradePrice",
    "Upkeep",
    "Usage",
    "VerifiedRestore",
    "Visibility",
    "Volume",
    "VolumeIdentity",
    "VolumeStorage",
    "VolumeStorageAnonymous",
    "VolumeStorageDisk",
    "VolumeStorageDiskDisk",
    "VolumeStorageMachine",
    "Vpc",
    "VpcSubnetsSubnet",
    "WORKLOAD_RUN",
    "WORKLOAD_RUNS",
    "Wait",
    "WaitName",
    "WaitValues",
    "WalActivity",
    "WalSender",
    "Window",
    "WithheldSnapshot",
    "WithheldSnapshotRecordsRecord",
    "WithheldSnapshotRecordsRecordAbandonedRequest",
    "WithheldSnapshotRecordsRecordAbandonedRequestOutcome",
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
    "Writers",
    "Written",
    "Zone",
]
