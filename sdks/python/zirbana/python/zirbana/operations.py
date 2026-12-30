"""Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types."""

from dataclasses import dataclass
from typing import Final, Generic, Literal, NotRequired, TypedDict, TypeVar

type JsonValue = bool | int | float | str | list[JsonValue] | dict[str, JsonValue] | None

_Input = TypeVar("_Input")
_Output_co = TypeVar("_Output_co", covariant=True)


@dataclass(frozen=True, slots=True)
class Operation(Generic[_Input, _Output_co]):
    name: str


type Absence = AbsenceName | str | AbsenceUnpinned | AbsenceSuperseded | AbsenceWithheld | AbsenceUnlocated | AbsenceApart | AbsenceUnadmitted | AbsenceUnread


class AbsenceApart(TypedDict):
    apart: AbsenceApartFields


class AbsenceApartFields(TypedDict):
    target: str
    networks: str
    server: str


type AbsenceName = Literal["ungranted", "withdrawn", "revoked", "unissued", "unsealed"]


class AbsenceSuperseded(TypedDict):
    superseded: AbsenceSupersededFields


class AbsenceSupersededFields(TypedDict):
    pin: str


class AbsenceUnadmitted(TypedDict):
    unadmitted: AbsenceUnadmittedFields


class AbsenceUnadmittedFields(TypedDict):
    target: str


class AbsenceUnlocated(TypedDict):
    unlocated: AbsenceUnlocatedFields


class AbsenceUnlocatedFields(TypedDict):
    target: str


class AbsenceUnpinned(TypedDict):
    unpinned: AbsenceUnpinnedFields


class AbsenceUnpinnedFields(TypedDict):
    pin: str


class AbsenceUnread(TypedDict):
    unread: AbsenceUnreadFields


class AbsenceUnreadFields(TypedDict):
    reason: str


class AbsenceWithheld(TypedDict):
    withheld: AbsenceWithheldFields


class AbsenceWithheldFields(TypedDict):
    fields: list[Property | str]


class Accelerators(TypedDict):
    assignable: int
    devices: dict[str, list[Holder]]


type Access = Literal["read", "write"]


class Account(TypedDict):
    name: str
    isConfirmed: bool


class AccountBucket(TypedDict):
    """Existing bucket located by name in the provider account."""

    bucket: str
    """Provider-assigned bucket name."""
    credential: NotRequired[str | None]
    """Credential variable prefix for the bucket's account."""


class AccountInventory(TypedDict):
    backend: str
    environment: str
    observedAt: str
    objects: list[AccountInventoryObjectsInventoryObject]
    unread: list[ReportUnread]


class AccountInventoryObjectsInventoryObject(TypedDict):
    kind: str
    provider: str
    account: str | None
    region: str | None
    zone: str | None
    parent: Identity | None
    id: str
    immutable: str
    name: str | None
    address: str | None
    holder: str | None
    observed: JsonValue
    related: NotRequired[str | None]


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


type Action = Literal["keep", "check", "create", "read", "adopt", "update", "replace", "remove", "run"]


type ActiveState = Literal["active", "activating", "reloading", "deactivating", "inactive", "failed", "other"]


class Activity(TypedDict):
    step: str
    transfer: Transfer | None
    since: str


class Address(TypedDict):
    network: IpNet
    scope: AddressScope | str | None
    dadFailed: NotRequired[bool]
    deprecated: NotRequired[bool]
    temporary: NotRequired[bool]
    tentative: NotRequired[bool]


type AddressFamily = Literal["ipv4", "ipv6"]


type AddressScope = Literal["global", "site", "link", "host", "other"]


class Addressed(TypedDict):
    hostname: str
    zone: Zone
    route: AddressedRoute


class AddressedRoute(TypedDict):
    """Map a hostname and path to an app process, container, or identity endpoint."""

    target: AddressedRouteTarget
    """Process, container, or identity endpoint that receives matching requests."""
    visibility: Visibility | str
    """Who the route answers. `public` publishes its hostname in the DNS zone. `private` answers over HTTPS at port 8443 of the addresses the entrances have in the environment's networks, and a DNS zone at its provider leads the hostname there."""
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
    zone: NotRequired[Zone | None]
    """DNS zone override for this route. Defaults to the environment's zone."""


type AddressedRouteTarget = AddressedRouteTargetIdentity | str | str
"""Process, container, or identity endpoint that receives matching requests."""


type AddressedRouteTargetIdentity = Literal["identity"]


class AdministratorLogin(TypedDict):
    user: str
    database: str
    password: AdministratorSource | str


type AdministratorSource = Literal["caller", "secretStore", "supplier"]


type Admission = AdmissionRunner | str | IpNet
"""An IPv4 range, or `runner` for the public address of the computer that applies."""


type AdmissionRunner = Literal["runner"]


class Adoption(TypedDict):
    environment: str
    machine: str
    sshHostKey: str
    allocation: str | None
    changed: bool


class Alert(TypedDict):
    """Limit on a stored metric of this environment, which `telemetry alert` judges for each series of the metric."""

    rule: str
    """Rule as name=above:limit:held:fresh-for, name=below:limit:held:fresh-for or name=absent:held. The name tells its alerts from those of the other rules."""
    metric: str
    """Name of the metric whose series the rule judges."""
    rate: bool
    """Judge the growth of a counter per second in place of its value."""
    severity: Severity | str
    """Severity for receiver routing. Defaults to warning."""
    service: NotRequired[str | None]
    """Service whose series the rule judges. Defaults to every service of the environment."""


class AlertAcknowledgeInput(TypedDict, closed=True):
    environment: str
    occurrence: str
    machine: NotRequired[str | None]


class AlertAcknowledgeReport(TypedDict):
    machine: str
    alert: Occurrence


class AlertIdentity(TypedDict):
    definition: str
    rule: str
    subject: dict[str, str]


class AlertListInput(TypedDict, closed=True):
    environment: str
    active: NotRequired[bool]
    limit: NotRequired[int | None]
    machine: NotRequired[str | None]
    since: NotRequired[str | None]


class AlertListReport(TypedDict):
    machines: list[list[str | History]]
    unread: list[Unread]


class AlertReceiver(TypedDict):
    """Named destination for firing alerts and their recoveries."""

    name: str
    transport: AlertTransport
    minimum: Severity | str
    """Lowest severity to send to this receiver. Defaults to info."""
    timeout: NotRequired[str | None]
    """Time allowed for one delivery attempt. Defaults to the monitoring timeout."""


class AlertSilenceInput(TypedDict, closed=True):
    environment: str
    duration: str
    machine: NotRequired[str | None]
    reason: NotRequired[str | None]
    rule: NotRequired[str | None]
    scope: NotRequired[str | None]
    subject: NotRequired[list[str]]


class AlertSilenceReport(TypedDict):
    machines: list[list[str | Silence]]
    unread: list[Unread]


type AlertState = Literal["clear", "undetermined", "firing"]


type AlertTransport = AlertTransportAlertWebhook | AlertTransportAlertSlack | AlertTransportAlertPagerDuty | AlertTransportAlertMail
"""Transport used to send alert notifications."""


class AlertTransportAlertMail(TypedDict):
    """Send a message through an SMTP relay for each firing alert and its recovery."""

    alertMail: AlertTransportAlertMailFields


_AlertTransportAlertMailFields = TypedDict("_AlertTransportAlertMailFields", {
    "from": "str",
})


class AlertTransportAlertMailFields(_AlertTransportAlertMailFields):
    relay: str
    """Variable holding the SMTP relay URL, including credentials when required."""
    to: str


class AlertTransportAlertPagerDuty(TypedDict):
    """Trigger and resolve through the PagerDuty Events API v2 integration."""

    alertPagerDuty: AlertTransportAlertPagerDutyFields


class AlertTransportAlertPagerDutyFields(TypedDict):
    routingKey: str
    """Variable holding the Events API v2 integration key."""
    endpoint: NotRequired[str | None]
    """Override the PagerDuty Events API v2 enqueue URL."""


class AlertTransportAlertSlack(TypedDict):
    """Post firing and recovery messages through a Slack incoming webhook."""

    alertSlack: AlertTransportAlertSlackFields


class AlertTransportAlertSlackFields(TypedDict):
    url: str
    """Variable holding the complete Slack incoming webhook URL."""


class AlertTransportAlertWebhook(TypedDict):
    """POST a JSON notification to an HTTP or HTTPS receiver."""

    alertWebhook: AlertTransportAlertWebhookFields


class AlertTransportAlertWebhookFields(TypedDict):
    endpoint: str
    headers: NotRequired[dict[str, str] | None]
    """Request headers and the variable names that supply their values."""


class Alias(TypedDict):
    name: str
    target: str


class Allocation(TypedDict):
    power: PowerState | str
    lifecycle: ObservationObservedMachineLifecycle
    disks: list[MachineDisk]


class Analysis(TypedDict):
    """Both versions serve at one weight and are compared."""

    weight: float
    since: str
    progress: AnalysisProgress
    rollback: Rollback


type AnalysisProgress = AnalysisProgressName | str | AnalysisProgressPaused


type AnalysisProgressName = Literal["comparing", "promoted"]


class AnalysisProgressPaused(TypedDict):
    paused: Pause


class AnonymousVolume(TypedDict):
    volume: str
    created: str | None


type Api = ApiOpenapi | ApiGrpc
"""Description of what a process answers."""


class ApiGrpc(TypedDict):
    """gRPC services of `.proto` files. The proxy and the readiness probe speak HTTP/2 without TLS to the process then."""

    grpc: ApiGrpcFields


class ApiGrpcFields(TypedDict):
    protos: str
    """Folder of the `.proto` files, relative to the app's folder. Their imports start there."""


class ApiOpenapi(TypedDict):
    """HTTP operations of an OpenAPI document, version 3.0 to 3.2."""

    openapi: ApiOpenapiFields


class ApiOpenapiFields(TypedDict):
    document: str
    """Document as JSON or YAML, relative to the app's folder. Files it refers to stand in that folder too."""
    print: NotRequired[list[str] | None]
    """Command that prints the document as JSON. It runs on your computer in the app's folder with the settings of the process, and `generate` writes what it prints into `document`. By default the file stays as you wrote it."""


class App(TypedDict):
    """Deployable application with a source, processes, resource requests, and settings."""

    id: str
    source: AppSource
    """Application build input, static files, or prebuilt image."""
    resources: dict[str, Request]
    """Resource and process requests keyed by the names the app uses to access them."""
    settings: dict[str, Expression]
    """Values the app reads by key, each with the type of its value. An environment can override them."""
    processes: dict[str, AppProcessesProcess]
    """Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    env: NotRequired[dict[str, Expression]]
    """Environment variables for every process of this app."""
    files: NotRequired[dict[str, AppFilesValue]]
    """Files for every process of this app, by absolute path in its container. State the contents alone, or beside an owner and a mode."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""


class AppException(TypedDict):
    kind: str | None
    message: str | None
    place: str | None
    at: str
    trace: str | None


type AppFilesValue = Expression | ProgramFile


type AppImage = AppImageBuild | AppImageCopy | AppImageImage | AppImageOpen | AppImageTransfer


class AppImageBuild(TypedDict):
    build: AppImageBuildFields


class AppImageBuildFields(TypedDict):
    capture: str
    sources: dict[str, BuildSource]
    builders: NotRequired[dict[str, str]]


class AppImageCopy(TypedDict):
    copy: AppImageCopyFields


AppImageCopyFields = TypedDict("AppImageCopyFields", {
    "from": "str",
})


class AppImageImage(TypedDict):
    image: AppImageImageFields


class AppImageImageFields(TypedDict):
    image: str


class AppImageOpen(TypedDict):
    open: AppImageOpenFields


class AppImageOpenFields(TypedDict):
    reason: str


class AppImageTransfer(TypedDict):
    transfer: AppImageTransferFields


class AppImageTransferFields(TypedDict):
    images: dict[str, MachineImage]


class AppProcessesProcess(TypedDict):
    """Application process or one-time task. Continuous processes restart after exit."""

    run: AppProcessesProcessRun
    """Run continuously, once per release, as a seed for a new database, on a schedule, or on request."""
    keep: Lifecycle
    """Readiness, liveness and shutdown behavior."""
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
    files: NotRequired[dict[str, AppProcessesProcessFilesValue]]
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


type AppProcessesProcessFilesValue = Expression | ProgramFile


type AppProcessesProcessRun = AppProcessesProcessRunName | str | AppProcessesProcessRunSeed | AppProcessesProcessRunSchedule
"""Run continuously, once per release, as a seed for a new database, on a schedule, or on request."""


type AppProcessesProcessRunName = Literal["continuous", "release", "manual"]


class AppProcessesProcessRunSchedule(TypedDict):
    schedule: Schedule


class AppProcessesProcessRunSeed(TypedDict):
    seed: str


type AppSource = AppSourceFiles | AppSourceDockerfile | AppSourceImage | Base
"""Application source to build, static files to serve, or an existing container image."""


class AppSourceDockerfile(TypedDict):
    """Build an existing Dockerfile. A process without an `entry` runs the image command."""

    dockerfile: Dockerfile


class AppSourceFiles(TypedDict):
    """Static files served directly or produced by an app build."""

    files: Files


class AppSourceImage(TypedDict):
    """Existing container image pinned by digest."""

    image: AppSourceImageImage


class AppSourceImageImage(TypedDict):
    """Prebuilt container image."""

    reference: str
    """Container image reference pinned by digest."""


class AppStatus(TypedDict):
    release: NotRequired[str | None]
    returned: NotRequired[Returned | None]
    rollout: NotRequired[OpenRollout | None]
    unmet: NotRequired[dict[str, UnmetDemand]]
    verdict: NotRequired[Verdict | None]


class Application(TypedDict):
    source: str
    access: str | None
    resources: dict[str, Resource]
    processes: dict[str, Process]


class Applied(TypedDict):
    plan: Plan
    release: DeploymentIdentity | None
    released: list[str]
    removed: list[str]
    machines: dict[str, MachineApplied]
    notes: list[Note]
    unfinished: dict[str, Unfinished]
    failures: list[str]


class ApplyInput(TypedDict, closed=True):
    apps: NotRequired[list[str]]
    detach: NotRequired[bool]
    environment: NotRequired[str | None]
    handoff: NotRequired[bool]
    parallel: NotRequired[int | None]
    plan: NotRequired[str | None]


type ApplyReport = ApplyReportReceipt | ApplyReportApplied | ApplyReportPartialPlan | ApplyReportRemoved | ApplyReportArchiveRemoved | ApplyReportRestored | ApplyReportWithdrawn | ApplyReportDataRestored | ApplyReportServerReturned | ApplyReportFormerDataRemoved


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
    outcomes: list[Outcome]
    failures: list[str]


class ApplyReportRestored(TypedDict):
    kind: Literal["restored"]
    value: Restored


class ApplyReportServerReturned(TypedDict):
    kind: Literal["serverReturned"]
    value: ReturnedServer


class ApplyReportWithdrawn(TypedDict):
    kind: Literal["withdrawn"]
    value: Withdrawn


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


class ArchiveDeletion(TypedDict):
    credential: str
    """Credential variable prefix for deletion. The writer uses a different credential."""
    on: NotRequired[str | None]
    """Machine that runs retention, for `continuous` too. It must not write archives. Omit to run retention through the operator."""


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
    address: AssetDetailsAddressAddress


class AssetDetailsAddressAddress(TypedDict):
    ip: str | None
    assigned: list[DiskAttachedAttachment]
    replaces: NotRequired[str | None]


class AssetDetailsDisk(TypedDict):
    disk: Disk


class AssetDetailsImage(TypedDict):
    image: Image


class AssetDetailsSnapshot(TypedDict):
    snapshot: Snapshot


class Attachment(TypedDict):
    range: str
    address: NotRequired[str | None]


type Attempts = Literal["unlimited"] | int
"""Maximum start attempts. Accepts a positive count or `unlimited`."""


class AuthorityReport(TypedDict):
    environment: str
    certificates: str
    """Certificates of the environment's own authority in PEM. While another one takes over, both are here"""


class AutomaticRecovery(TypedDict):
    """How controllers recover a lost machine."""

    after: str
    """Time without contact to most controllers after which the machine counts as lost. Its supplier can confirm it earlier. Defaults to 2 minutes."""
    replace: bool
    """Order a new server when the lost one is gone or does not start again. Servers with a paid term are never ordered this way. Defaults to true."""


class Autoscale(TypedDict):
    """Range of copies whose count follows the use of a program."""

    min: int
    """Fewest copies. With `0`, the program has no copy until a job waits for it, which takes a `queueAge` target."""
    max: int
    """Most copies."""
    targets: list[ScalingTarget]
    """Use that the copies should have on average. The target that takes the most copies decides their count."""
    stabilization: NotRequired[str | None]
    """Time for which fewer copies have to suffice before any stops. Defaults to 5 minutes. More copies start at once."""


type Availability = Literal["offered", "unknown", "unavailable"]


type Awaited = Literal["time", "nextRun", "action"]


class AwaitedArchive(TypedDict):
    reservation: str
    store: Store
    source: AwaitedSource
    owners: list[str]


class AwaitedRun(TypedDict):
    workload: str
    id: str


type AwaitedSource = AwaitedSourceArchive | AwaitedSourceContinuous


class AwaitedSourceArchive(TypedDict):
    archive: Archive


class AwaitedSourceContinuous(TypedDict):
    continuous: AwaitedSourceContinuousFields


class AwaitedSourceContinuousFields(TypedDict):
    recovery: ServerRecovery
    until: str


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


class AwsEfs(TypedDict):
    """Amazon EFS filesystem in an AWS region. It grows and shrinks with its files."""

    region: str
    """The AWS region."""
    throughput: AwsThroughput
    """Throughput of the filesystem. Defaults to `elastic`."""
    subnets: list[str]
    """IDs of existing subnets to mount the filesystem from, one per Availability Zone. Leave it out when declared subnets list the machines that mount it."""
    securityGroups: list[str]
    """IDs of existing security groups, whose rules decide who connects to the filesystem. Leave it out when declared subnets list the machines that mount it."""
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


class AwsLaunch(TypedDict):
    """Image and network of an EC2 instance to create."""

    ami: str
    """The Amazon Machine Image to launch."""
    securityGroups: list[str]
    """IDs of existing security groups. Omit to use the default group of the network."""
    publicIp: NotRequired[bool | None]
    """Assign a public IPv4 address. Defaults to `true`. With `private: true` on the machine, the subnet decides."""
    sshKey: NotRequired[str | None]
    """Name of an existing EC2 key pair to admit beside the engine's own key."""
    subnet: NotRequired[str | None]
    """An existing subnet ID. Leave it out when a declared subnet lists this machine."""


_AwsRds = TypedDict("_AwsRds", {
    "class": "str",
})


class AwsRds(_AwsRds):
    """Amazon RDS for PostgreSQL in an AWS region. New servers take the extensions RDS lists for their version, queues and streams from PostgreSQL 19, and require databases without schema files."""

    region: str
    """The AWS region."""
    credential: NotRequired[str | None]
    securityGroups: NotRequired[list[str]]
    """IDs of existing security groups, whose rules decide who connects to the server. Include one that admits the computer that applies. Omit to use the default group of the VPC, which admits its own members alone."""


class AwsS3(TypedDict):
    bucket: str
    credential: NotRequired[str | None]
    """Prefix for this bucket's AWS credentials."""
    region: NotRequired[str | None]
    """AWS region. When omitted the AWS SDK resolves the region."""


type AwsThroughput = Literal["elastic", "bursting"] | AwsThroughputProvisioned
"""Throughput mode of an EFS filesystem."""


class AwsThroughputProvisioned(TypedDict):
    """Hold a fixed throughput in MiB per second."""

    provisioned: int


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


class AzureBlob(TypedDict):
    """Existing Azure Blob Storage container. A token stated in `AZURE_ACCESS_TOKEN` must be issued for `https://storage.azure.com`."""

    account: str
    """Storage account name."""
    container: str
    credential: NotRequired[str | None]
    """Credential variable prefix for Azure."""


class AzureFiles(TypedDict):
    """Azure Files share with NFS in a subscription and location."""

    subscription: str
    """The Azure subscription ID."""
    region: str
    """The Azure location name."""
    resourceGroup: str
    """Resource group of the share."""
    redundancy: AzureRedundancy | str
    """Where Azure keeps copies of the files. Defaults to `zone`."""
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


type AzureImage = AzureImageId | AzureImageMarketplace
"""An Azure image resource ID or a version of a platform image."""


class AzureImageId(TypedDict):
    id: str


class AzureImageMarketplace(TypedDict):
    marketplace: AzureImageMarketplaceFields


class AzureImageMarketplaceFields(TypedDict):
    publisher: str
    offer: str
    sku: str
    version: str


class AzureLaunch(TypedDict):
    """Image and network of a virtual machine to create."""

    image: AzureImage
    networkInterface: NotRequired[str | None]
    """The ARM resource ID of an existing network interface. Omit when a declared subnet assigns this machine."""
    security: NotRequired[AzureSecurity | str | None]
    """Security type. Omit to let Azure choose Trusted Launch where image and size allow it."""


type AzureRedundancy = Literal["zone", "local"]
"""Copies of an Azure share within its region."""


type AzureSecurity = Literal["standard", "trusted-launch"]
"""`trusted-launch` starts with Secure Boot and a virtual TPM. `standard` has neither, for unsigned drivers and for machine images."""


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


class Backend(TypedDict):
    """Backend definition containing apps, environments, and defaults shared across deployments."""

    schema: str
    """Version of the SDK that emitted the definition."""
    backend: str
    """Backend name used to identify its deployments and resources."""
    secrets: SecretSources
    """Default sources for application values, supplier credentials and state credentials. Each unspecified scope uses the process environment."""
    builds: Builds
    """Builders of images and the steps they share. An environment can state its own. By default, images are built on the machines that run them."""
    registries: dict[str, RegistryConnection]
    """Registries that need another connection than HTTPS with a publicly trusted certificate, by the host that images name. `apply` sets up the Docker of each machine for them, and `up` that of this computer."""
    hosted: list[HostedService]
    """Default hosted services by resource category. Named environments can override individual categories."""
    local: Local
    """Configuration for running the backend on the development computer."""
    apps: list[App]
    """Apps defined in this backend. Named environments run every app by default."""
    environments: list[Environment]
    """Named deployment environments, such as staging and production."""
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


class BackendCount(TypedDict):
    database: str
    role: str | None
    status: BackendStatus | None
    count: int


type BackendDelivery = BackendDeliveryGithubDelivery


BackendDeliveryGithubDelivery = TypedDict("BackendDeliveryGithubDelivery", {
    "github.delivery": "GithubDelivery",
})


class BackendStatus(TypedDict):
    backend_type: BackendType
    state: SessionState | str
    wait_event_type: WaitEventType | str | None


type BackendType = BackendTypeClientBackend | str | str


type BackendTypeClientBackend = Literal["client backend"]


class Backup(TypedDict):
    id: str
    createdAt: str | None
    bytes: int | None
    ready: bool


class BackupCreateBackups(TypedDict):
    archives: list[Archive]
    branches: NotRequired[dict[str, str]]
    cleared: NotRequired[dict[str, list[Cleared]]]
    continuous: NotRequired[list[ServerArchive]]
    copies: NotRequired[list[RemovedCopy]]
    excluded: NotRequired[list[Exclusion]]
    failures: NotRequired[list[BackupCreateBackupsFailuresFailure]]
    former: NotRequired[list[FormerArchives]]
    unread: NotRequired[list[FormerArchivesUnread]]


class BackupCreateBackupsFailuresFailure(TypedDict):
    subject: Subject
    reason: str


class BackupCreateInput(TypedDict, closed=True):
    environment: str
    database: NotRequired[Database | None]
    resource: NotRequired[str | None]
    sanitized: NotRequired[bool]


class BackupForgetInput(TypedDict, closed=True):
    environment: str
    id: str
    out: NotRequired[str | None]


type BackupKind = Literal["full", "differential", "incremental"]


class BackupListInput(TypedDict, closed=True):
    environment: str
    database: NotRequired[Database | None]
    resource: NotRequired[str | None]
    sanitized: NotRequired[bool]
    versions: NotRequired[bool]


class BackupPruneInput(TypedDict, closed=True):
    environment: str
    apply: NotRequired[bool]


class BackupRemoveInput(TypedDict, closed=True):
    environment: str
    archive: NotRequired[str | None]
    database: NotRequired[str | None]
    instance: NotRequired[str | None]
    out: NotRequired[str | None]
    resource: NotRequired[str | None]
    sanitized: NotRequired[bool]


class BackupRestoreInput(TypedDict, closed=True):
    environment: str
    archive: NotRequired[str | None]
    at: NotRequired[str | None]
    backup: NotRequired[str | None]
    database: NotRequired[str | None]
    instance: NotRequired[str | None]
    keep_until: NotRequired[str | None]
    out: NotRequired[str | None]
    resource: NotRequired[str | None]
    timeline: NotRequired[int | None]
    unsent: NotRequired[list[str]]
    withdraw: NotRequired[bool]


class BackupSchedule(TypedDict):
    """An explicit schedule and retention policy for recovery copies in the selected bucket."""

    every: str
    """Time between scheduled backup attempts for one database or key-value store."""
    keep: str
    """Time to keep each copy the schedule made, such as `30d`. The newest one stays, and copies made on request stay until you remove them."""
    within: NotRequired[str | None]
    """Longest time one run may take before it is ended, so that it holds no later one back. Defaults to `every`, which it cannot exceed."""


class BackupTestInput(TypedDict, closed=True):
    archive: NotRequired[str | None]
    at: NotRequired[str | None]
    database: NotRequired[str | None]
    environment: NotRequired[str]
    instance: NotRequired[str | None]
    live: NotRequired[str | None]
    machine: NotRequired[str | None]
    resource: NotRequired[str | None]
    timeline: NotRequired[int | None]


class Backups(TypedDict):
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


class Bake(TypedDict):
    """How long each step is watched, and what it is judged by."""

    time: str
    """Time both versions serve at least before the next step, such as `10m`."""
    limits: ReleaseLimits
    """How much worse the new version may run. Above a limit the former one returns. Without limits the time alone passes."""
    within: NotRequired[str | None]
    """Time from the beginning of a step within which its limits have to be decided, such as `2h`. The step goes on as soon as they are, and waits for a person after it. Defaults to `time`. Few requests reach the new version in a small step, so it needs the longest."""


class Balance(TypedDict):
    name: str
    amount: str
    billingCurrency: str
    reported: str


type Base = BaseNode | BasePython | BaseDotnet | BaseRust
"""Source project built with its language toolchain and package manager."""


class BaseBackup(TypedDict):
    label: str
    kind: BackupKind | str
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


class BaseBackups(TypedDict):
    """How often whole PostgreSQL servers are copied. Most copies hold only what changed since the one before."""

    every: str
    """Time between two base backups. Defaults to a day. A recovery replays the log since one of them, so a shorter time makes it faster."""
    full: str
    """Time between two full ones, and no less than `every`. Defaults to 7 days. A longer time uploads less, but a recovery reads more base backups, and the store holds expired ones for longer."""


class BaseDotnet(TypedDict):
    """A .NET project file. A process without an `entry` runs the executable named after the file, unless `build` replaces the build."""

    dotnet: Package


class BaseNode(TypedDict):
    """A package folder of a Node project locked by pnpm, npm, Yarn or Bun. A process without an `entry` runs `npm start`."""

    node: NodePackage


class BasePython(TypedDict):
    """A Python project folder locked by uv, Poetry or pip. Each process states its `entry`."""

    python: Package


class BaseRust(TypedDict):
    """A crate folder of a Cargo workspace. A process without an `entry` runs `bin`, unless `build` replaces the build."""

    rust: Crate


class Basis(TypedDict):
    scope: ReviewedReleaseScope
    parts: dict[str, str]
    moves: dict[str, str]


type Batch = BatchMetrics | BatchLogs | BatchTraces


class BatchLogs(TypedDict):
    signal: Literal["logs"]
    data: JsonValue


class BatchMetrics(TypedDict):
    signal: Literal["metrics"]
    data: JsonValue


class BatchTraces(TypedDict):
    signal: Literal["traces"]
    data: JsonValue


class Begun(TypedDict):
    release: DeploymentIdentity
    awaits_rollouts: NotRequired[bool]
    replaces: NotRequired[list[str]]


class Billing(TypedDict):
    includesCreation: bool
    minimumSeconds: int
    incrementSeconds: int


_BillingPeriod = TypedDict("_BillingPeriod", {
    "from": "str",
})


class BillingPeriod(_BillingPeriod, closed=True):
    until: str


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
    provider: Literal["google"]
    project: str
    export: str | None


class BillingScopeHostinger(TypedDict):
    credential: str | None
    provider: Literal["hostinger"]


type Binary = Literal["present"] | BinaryFile
"""Source of the daemon executable."""


class BinaryFile(TypedDict):
    """Upload an executable from a path relative to the project. It gets the name the daemon's command starts with."""

    file: str


type Binding = BindingExisting | BindingAdopt | BindingGranted | BindingEndpoint
"""Object that satisfies a request: `existing` or `adopt` names one on the server that serves the app, `granted` one another environment grants, `endpoint` one elsewhere."""


class BindingAdopt(TypedDict):
    """Database or bucket on that server to take over. The engine then manages it as one it created."""

    adopt: str


class BindingEndpoint(TypedDict):
    """Endpoint of an object nobody manages here."""

    endpoint: ExternalEndpoint


class BindingExisting(TypedDict):
    """Database or bucket on that server to use. The engine gives the app a login and never changes or removes the object."""

    existing: str


class BindingGranted(TypedDict):
    """Object another environment grants to this one, at the revision you reviewed: `<backend>/<environment>/<address>@<revision>`."""

    granted: str


class BootDisk(TypedDict):
    """Capacity and optional provider disk type for the boot disk of a new machine."""

    size: str
    kind: NotRequired[BootDiskKind | None]
    """Provider disk type. Incus uses the type of its storage pool. Azure boot disks take no provisioned IOPS or throughput."""


class BootDiskKind(TypedDict):
    """Type and speed of a disk at AWS, Azure or Google Cloud."""

    name: str
    """Name of the type at the provider, such as `io2`, `Premium_LRS` or `pd-ssd`."""
    iops: NotRequired[int | None]
    """Provisioned IOPS, for a type that takes them."""
    throughput: NotRequired[int | None]
    """Provisioned throughput in MiB per second, or MB per second at Azure, for a type that takes it."""


class BorrowedObject(TypedDict):
    program: str
    contract: str
    fields: list[Property | str]
    access: NotRequired[Access | str | None]
    missing: NotRequired[MissingImport | None]
    usage: NotRequired[ProgramUse | None]


class Branch(TypedDict):
    age: str
    expires: str | None


class BranchedArchive(TypedDict):
    archive: str
    captured: str
    database: str


class BranchedDatabase(TypedDict):
    url: str
    environment: str
    expires: str | None


class Bucket(TypedDict):
    """Object storage bucket with optional sharing, public reads, expiration, and object locks."""

    public: bool
    """Allow object reads without credentials to everybody who reaches the store. On a machine that is its private addresses alone. Defaults to `false`."""
    lock: bool
    """Keep app credentials from deleting or replacing stored objects. Each stays held until `expire`, for 36,500 days at most, even after `lock` is turned off. Defaults to `false`."""
    origins: list[str]
    """Web origins, such as `https://shop.example.com`, whose pages can read and write objects with a signed URL. Omit to answer no page."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    copies: NotRequired[Copies | None]
    """What a sanitized copy of these objects leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty."""
    expire: NotRequired[str | None]
    """Expire objects after this many whole days. Omit to keep objects until deleted."""
    name: NotRequired[str | None]
    """Shared bucket name. Omit to create a bucket private to the app."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""


class BucketEvidence(TypedDict):
    offering: HostedService
    name: str
    standing: SyncStatus
    versioning: str | None
    public: bool | None
    expirationDays: list[int] | None
    origins: list[str] | None
    objectLock: ObjectLockSettings | None
    publicAccessBlock: PublicAccessBlock | None
    encryption: list[str] | None
    unresolved: list[str]


class BucketRestore(TypedDict):
    bucket: str
    archive: list[int]
    conditions: RestoreConditions
    operations: dict[str, BucketRestoreOperationsOperation]


type BucketRestoreOperationsOperation = BucketRestoreOperationsOperationAdd | BucketRestoreOperationsOperationReplace | BucketRestoreOperationsOperationRemove


class BucketRestoreOperationsOperationAdd(TypedDict):
    add: BucketRestoreOperationsOperationAddFields


class BucketRestoreOperationsOperationAddFields(TypedDict):
    version: str | None


class BucketRestoreOperationsOperationRemove(TypedDict):
    remove: BucketRestoreOperationsOperationReplaceFieldsCurrentRevision


class BucketRestoreOperationsOperationReplace(TypedDict):
    replace: BucketRestoreOperationsOperationReplaceFields


class BucketRestoreOperationsOperationReplaceFields(TypedDict):
    version: str | None
    current: BucketRestoreOperationsOperationReplaceFieldsCurrentRevision


class BucketRestoreOperationsOperationReplaceFieldsCurrentRevision(TypedDict):
    etag: str
    version: str | None
    modified: list[int] | None
    properties: list[int]


type BuildContext = BuildContextApp | BuildContextFolder | BuildContextImage
"""Input of a Dockerfile beside its context."""


class BuildContextApp(TypedDict):
    """Image that another app of this backend builds or names, for the same platform."""

    app: str


class BuildContextFolder(TypedDict):
    """Folder relative to the repository root."""

    folder: str


class BuildContextImage(TypedDict):
    """Existing container image pinned by digest."""

    image: str


class BuildImages(TypedDict):
    builder: str
    runtime: str


class BuildSource(TypedDict):
    pin: str
    former: NotRequired[str | None]


type Builder = Literal["local"] | BuilderMachine | BuilderBuildkit
"""Builder of container images, chosen independently of the machines that run them."""


class BuilderBuildkit(TypedDict):
    """BuildKit server that the computer that deploys can reach."""

    buildkit: Buildkit


class BuilderMachine(TypedDict):
    """Docker of a machine in this environment, or of a server from one of its machine pools. A deployment that builds orders a member of the pool and gives it back afterwards. Neither runs a workload unless `place` names it."""

    machine: str


class Buildkit(TypedDict):
    """Address and TLS settings of a BuildKit server."""

    endpoint: str
    """Address of the server, such as `tcp://builder.internal:1234` or `unix:///run/buildkit/buildkitd.sock`."""
    tls: NotRequired[BuildkitTls | None]
    """TLS settings. Omit for a server that takes unencrypted connections."""


class BuildkitTls(TypedDict):
    """Certificates of a connection to a BuildKit server."""

    authority: NotRequired[str | None]
    """Authority that signed the certificate of the server, stated by the content of its PEM file. Omit to trust the authorities of the system."""
    credential: NotRequired[str | None]
    """Prefix of the supplier secrets `<prefix>_CERTIFICATE` and `<prefix>_KEY`, with which the engine proves its identity. Omit when the server asks for none."""


class Builds(TypedDict):
    """Where images are built and which finished steps builders share. An environment takes what it leaves out from the backend."""

    builders: NotRequired[list[Builder] | None]
    """Builders in order of preference. Each platform of an image goes to the first one that runs it without emulation. Without builders, images are built on the machines that run the app, which an empty list asks for too."""
    cache: NotRequired[str | None]
    """Repository in which builders keep finished steps for each other, such as `ghcr.io/acme/shop-cache`. It holds source files too. An empty builder then runs only the steps that changed. Omit to keep steps on the builder that ran them."""


class BurnRate(TypedDict):
    name: str
    budget: float
    """Fraction of the objective's error budget that can be used in both windows."""
    short: str
    long: str
    severity: Severity | str


class BurnRateRule(TypedDict):
    name: str
    severity: Severity | str
    condition: BurnRateRuleConditionBurnRate


class BurnRateRuleConditionBurnRate(TypedDict):
    budget: float
    short: Duration
    long: Duration


class BurnRateState(TypedDict):
    rule: BurnRateRule
    limit: float
    burn_rate: float
    long: ObjectiveReportMeasuredAvailability
    short: ObjectiveReportMeasuredAvailability
    state: AlertState | str


_CallerPath = TypedDict("_CallerPath", {
    "from": "str",
})


class CallerPath(_CallerPath):
    caller: str
    server: str
    route: Route
    encryption: Encryption | str
    to: NotRequired[str | None]


class Capacity(TypedDict):
    size: str
    nodes: int | None
    storageBytes: int | None
    suspendTimeout: NotRequired[SuspendTimeout | None]


class CapturedStream(TypedDict):
    value: CapturedText
    omittedBytes: int


type CapturedText = str | CapturedTextEnds


class CapturedTextEnds(TypedDict):
    first: str
    last: str


type Carrier = CarrierMesh | CarrierNetwork | CarrierPeering | CarrierGateway


class CarrierGateway(TypedDict):
    type: Literal["gateway"]
    network: str
    host: str


class CarrierMesh(TypedDict):
    type: Literal["mesh"]
    network: str
    device: NotRequired[str | None]


class CarrierNetwork(TypedDict):
    type: Literal["network"]
    network: str


class CarrierPeering(TypedDict):
    type: Literal["peering"]
    network: str
    peer: str


type Cause = CauseExceeded | CauseFailed | CauseRequested
"""Why the former version returns."""


class CauseExceeded(TypedDict):
    exceeded: list[CauseExceededExceededMeasure]


type CauseExceededExceededMeasure = CauseExceededExceededMeasureErrors | CauseExceededExceededMeasureLatency | CauseExceededExceededMeasureRestarts


class CauseExceededExceededMeasureErrors(TypedDict):
    signal: Literal["errors"]
    candidate: Interval
    stable: Interval
    limit: float


class CauseExceededExceededMeasureLatency(TypedDict):
    signal: Literal["latency"]
    percentile: float
    candidate: CauseExceededExceededMeasureLatencyCandidateInterval
    stable: CauseExceededExceededMeasureLatencyCandidateInterval
    limit: float


class CauseExceededExceededMeasureLatencyCandidateInterval(TypedDict):
    low: Duration
    high: Duration


class CauseExceededExceededMeasureRestarts(TypedDict):
    signal: Literal["restarts"]
    candidate: int
    limit: int


class CauseFailed(TypedDict):
    failed: str


class CauseRequested(TypedDict):
    requested: str


class CertificateAuthority(TypedDict):
    """Certificate authority that issues over ACME, in place of Let's Encrypt."""

    directory: str
    """ACME directory URL over HTTPS."""
    externalAccount: NotRequired[ExternalAccount | None]
    """Account your team has at the authority. Google Trust Services and ZeroSSL issue to such accounts alone. Omit for an authority that asks for none."""


type Challenge = Literal["http", "dns"] | Zone
"""Proof that a hostname is yours, as a certificate authority asks for it."""


class Change(TypedDict):
    address: str
    action: Action | str
    reason: Reason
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
    interruption: Interruption | str
    data: DataEffect | str
    cost: list[Charge] | None


class ChangedTable(TypedDict):
    database: str
    schema: str
    name: str


class Charge(TypedDict):
    amount: str
    currency: str
    per: str | None
    by_use: NotRequired[bool]
    """Rate of what is stored, sent or read, which nobody knows beforehand. A total names it and never adds it up."""


type ChargeCategory = Literal["Usage", "Purchase", "Tax", "Credit", "Adjustment"]


class Check(TypedDict):
    probe: ProbeIdentity
    endpoint: str
    started: str
    elapsed: Duration
    method: str | None
    status: int | None
    peer: str | None
    certificate: Validity | None
    failure: CheckFailure | None


class CheckFailure(TypedDict):
    kind: str
    message: str


class Checkout(TypedDict):
    folder: OsString
    disk: OsString | None
    docker: CheckoutDocker | None
    guest: Docker | None
    container_ports: NotRequired[dict[str, int]]
    databases: NotRequired[dict[str, BranchedDatabase]]
    paused: NotRequired[Writers]
    ports: NotRequired[dict[str, int]]


class CheckoutDocker(TypedDict):
    daemon: str
    socket: str


class Checkpoints(TypedDict):
    scheduled: int
    requested: int
    reset: str | None


class Checksums(TypedDict):
    failures: int
    databases: list[str]
    last_failure: str | None


class Choice(TypedDict):
    on: dict[str, int]
    passed: dict[str, Passed]


class ClaimRemoval(TypedDict):
    environment: str
    addresses: list[str]
    removed: list[EvidenceAttestedHolder]


type Cleared = ClearedRows | ClearedUnmatched | ClearedCronJob | ClearedQueue | ClearedSubscription | ClearedForeignServer | ClearedLargeObjects


class ClearedCopy(TypedDict):
    database: NotRequired[list[Cleared]]
    excluded: NotRequired[list[ExcludedExtension]]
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


class ClosedEntrance(TypedDict):
    cause: WithdrawalCause
    since: str
    returns: str


class CloudflareTunnel(TypedDict):
    """Publish the route through a Cloudflare tunnel."""

    cache: bool
    """Enable Cloudflare caching where the origin's response permits it."""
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


class Cluster(TypedDict):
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


type ClusterDistribution = ClusterDistributionKubernetes | ClusterDistributionK3s
"""Cluster your team runs, or K3s that the engine installs."""


class ClusterDistributionK3s(TypedDict):
    k3s: K3s


class ClusterDistributionKubernetes(TypedDict):
    kubernetes: Kubernetes


class ClusterRecoverInput(TypedDict, closed=True):
    environment: str
    cluster: str
    snapshot: str
    apply: NotRequired[bool]


class ClusterRecoverRecovery(TypedDict):
    cluster: str
    snapshot: str
    next: str
    applied: bool
    volumes: NotRequired[list[str]]


type ClusterRemoval = ClusterRemovalNamed | str | ClusterRemovalNamespace | ClusterRemovalInstallation | ClusterRemovalLost


class ClusterRemovalInstallation(TypedDict):
    installation: list[str]


class ClusterRemovalLost(TypedDict):
    lost: list[str]


type ClusterRemovalNamed = Literal["named"]


class ClusterRemovalNamespace(TypedDict):
    namespace: str


class ClusterReport(TypedDict):
    environment: str
    clusters: dict[str, ClusterStatus]


class ClusterRotateInput(TypedDict, closed=True):
    environment: str
    cluster: str
    apply: NotRequired[bool]


class ClusterSnapshotInput(TypedDict, closed=True):
    environment: str
    cluster: str


class ClusterStatus(TypedDict):
    members: dict[str, MemberStatus]
    snapshots: list[TakenSnapshot]


class ClusterStatusInput(TypedDict, closed=True):
    environment: str


class Collection(TypedDict):
    """Continuous collection on the machines of an environment."""

    every: str
    """Time between samples on each machine."""
    stores: list[ObservationStore]
    """Receivers on machines of the environment that each hold the whole history. Commands and apps use the first one that answers. Omit when an external telemetry receiver stores the team's history."""
    keep: SignalRetention
    """How long each collecting machine and the team's stores keep observations, and how many bytes of them."""


class Committed(TypedDict):
    release: DeploymentIdentity
    at: str
    covers: list[str]
    apps: dict[str, str]


class Completion(TypedDict):
    release: DeploymentIdentity
    at: str
    apps: dict[str, str]
    basis: NotRequired[dict[str, str]]
    replaces: NotRequired[list[str]]
    returned: NotRequired[dict[str, str]]


class Component(TypedDict):
    current: Current
    update: Phase | None
    activity: Activity | None
    exception: AppException | None
    since: str


type ComputeResource = Literal["cpu", "memory", "gpu", "disk"]


class Condition(TypedDict):
    awaiting: NotRequired[list[list[Data | AwaitedArchive]]]
    fences: NotRequired[dict[str, Fenced]]
    idleSince: NotRequired[str | None]
    updated: NotRequired[HostUpdate | None]


class ConfigInput(TypedDict, closed=True):
    pass


type Confirmation = ConfirmationSupplier | ConfirmationObservers | ConfirmationOperator


class ConfirmationObservers(TypedDict):
    by: Literal["observers"]
    observers: int
    of: int


class ConfirmationOperator(TypedDict):
    by: Literal["operator"]
    holder: EvidenceAttestedHolder
    isOff: bool


class ConfirmationSupplier(TypedDict):
    by: Literal["supplier"]
    reason: str


type ConflictResolution = Literal["requeue", "discard"]


class ConflictingMessage(TypedDict):
    id: str
    queue: str
    signal: str | None
    key: str | None
    sent_at: str
    conflicted_at: str
    refusal: str | None
    payload: JsonValue


class ConnectInput(TypedDict, closed=True):
    name: str
    command: NotRequired[list[str]]
    """The command and its arguments. Defaults to the target's shell or client"""
    environment: NotRequired[str]
    stdin: NotRequired[str | None]
    """Text sent to the command's standard input"""


class Connection(TypedDict):
    program: Program
    instance: str


type ConnectorStage = Literal["renewing", "ended"]


type Consumer = ConsumerCurrent | ConsumerRollout | ConsumerServing | ConsumerDraining | ConsumerRecovery | ConsumerJobs | ConsumerUnreadJobs | ConsumerRollback | ConsumerPlan | ConsumerImport


class ConsumerCurrent(TypedDict):
    kind: Literal["current"]


class ConsumerDraining(TypedDict):
    kind: Literal["draining"]
    until: str


class ConsumerImport(TypedDict):
    kind: Literal["import"]


class ConsumerJobs(TypedDict):
    kind: Literal["jobs"]
    queue: str


class ConsumerPlan(TypedDict):
    kind: Literal["plan"]
    id: str


class ConsumerRecovery(TypedDict):
    kind: Literal["recovery"]


class ConsumerRollback(TypedDict):
    kind: Literal["rollback"]


class ConsumerRollout(TypedDict):
    kind: Literal["rollout"]


class ConsumerServing(TypedDict):
    kind: Literal["serving"]


class ConsumerUnreadJobs(TypedDict):
    kind: Literal["unreadJobs"]


type Contact = ContactReachable | ContactSilent | ContactUnknown


class ContactReachable(TypedDict):
    kind: Literal["reachable"]
    boot: str | None
    at: str
    missed_by: list[str]


class ContactSilent(TypedDict):
    kind: Literal["silent"]
    since: str
    observers: int
    of: int


class ContactUnknown(TypedDict):
    kind: Literal["unknown"]
    reason: Unobserved


class Container(TypedDict):
    """Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request."""

    id: str
    image: str
    """Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time."""
    env: dict[str, Expression]
    """Environment variables passed to the container."""
    lifetime: Lifetime
    """Container removal policy. Defaults to `stable`."""
    run: Run | str
    """Run continuously or create a fresh container on request."""
    keep: Lifecycle
    """Readiness and shutdown settings."""
    logs: Logs
    """Rotation policy for Docker's `json-file` logging driver."""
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
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    files: NotRequired[dict[str, ContainerFilesValue]]
    """Files for the container, by absolute path. State the contents alone, or beside an owner and a mode."""
    keepRunning: NotRequired[bool]
    """Refuse a routed replacement that would have to stop the running container before its successor is ready."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    memory: NotRequired[str | None]
    """Memory requested and limited for this container. Omit for no limit."""
    mounts: NotRequired[dict[str, str]]
    """Named volumes by absolute path in the container."""
    on: NotRequired[str | None]
    """Assigned machine, populated by the placement plan."""
    port: NotRequired[int | None]
    """Listening port used by routes and readiness."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    timeout: NotRequired[str | None]
    """Time an on-demand container may run before it is stopped."""


type ContainerFilesValue = Expression | ProgramFile


class ContainerRemoval(TypedDict):
    owner: str | None
    stage: Stage | str
    status: str | None
    before: list[str]
    volumes: list[str]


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


class ContainerUsage(TypedDict):
    container: ReadingOfContainerState
    sample: ReadingOfNullableMeasurements | None


type Contention = ContentionName | str | ContentionPort | ContentionVolume | ContentionImageVolume


class ContentionImageVolume(TypedDict):
    imageVolume: str


type ContentionName = Literal["gpu", "capacity", "surge"]


class ContentionPort(TypedDict):
    port: int


class ContentionVolume(TypedDict):
    volume: str


class ContinuousArchiving(TypedDict):
    """Base backups of whole PostgreSQL servers with the write-ahead log (WAL) of every change since, both written by pgBackRest. `lock` does not cover them, but a default retention of the bucket does. The alert `recovery-point-late` fires while changes older than `recoveryPointObjective` are in no archive."""

    keep: str
    """How far back you can return, in whole days such as `14d`. The store also holds the full base backup this time starts from, which is older."""
    recoveryPointObjective: str
    """Recovery point objective (RPO): the longest time whose changes may be lost with a server. Defaults to 5 minutes. A server with new changes uploads its log at least this often, so a shorter time stores more files."""
    baseBackups: BaseBackups
    """Copies of whole servers from which a recovery starts, to replay the log from there."""


class ControllerInstallInput(TypedDict, closed=True):
    environment: str
    machine: str
    cpus: NotRequired[int | None]
    credentials: NotRequired[str | None]
    files: NotRequired[int | None]
    memory: NotRequired[str | None]
    workspace: NotRequired[str | None]


class ControllerInstallStatus(TypedDict):
    environment: str
    leader: str | None
    machines: dict[str, MachineStatus]
    silent: dict[str, str]
    unmet: dict[str, UnmetDemand]
    waiting: dict[str, WaitingApp]
    unread: str | None


class ControllerRemoveInput(TypedDict, closed=True):
    environment: str
    machine: str


class ControllerStatusInput(TypedDict, closed=True):
    environment: str


class ControllerUpdateInput(TypedDict, closed=True):
    environment: str


class Copied(TypedDict):
    copy: PublishedCopy
    empty: list[str]
    omitted: list[str]
    branches: NotRequired[dict[str, Branch]]
    original: NotRequired[Original | None]
    unbranched: NotRequired[list[str]]


class CopiedResource(TypedDict):
    source: CopySource
    captured: str
    cleared: NotRequired[ClearedCopy | None]


class Copies(TypedDict):
    """What a sanitized copy of an environment's data, from which a checkout or preview starts, leaves out."""

    omit: list[str]
    """Keys or object names that stay behind, such as `session:*`, as the app writes them."""


class CopyInput(TypedDict, closed=True):
    source: str
    expire: NotRequired[str | None]
    """Time after which all data of this checkout is removed. Kept by default"""
    replace: NotRequired[bool]
    resource: NotRequired[list[str]]
    """Addresses of the databases, key-value stores, buckets and volumes to copy. Everything but volumes by default"""
    schedules: NotRequired[bool]


type CopyMethod = Literal["branch", "clone", "restore"]


class CopyOrder(TypedDict):
    source: ObjectReference
    point: Point
    since: str
    copying: Copying
    capacity: Capacity
    network: ServerNetwork | None
    sources: list[Source] | None
    parameters: dict[str, str]
    expiresAt: str | None


type CopySource = CopySourceCheckout | CopySourceEnvironment | CopySourceBranch


class CopySourceBranch(TypedDict):
    branch: CopySourceBranchFields


class CopySourceBranchFields(TypedDict):
    name: str
    archive: str
    server: str


class CopySourceCheckout(TypedDict):
    checkout: str


class CopySourceEnvironment(TypedDict):
    environment: CopySourceEnvironmentFields


class CopySourceEnvironmentFields(TypedDict):
    name: str
    archive: str


type CopyStatus = CopyStatusReady | CopyStatusUnready | CopyStatusEnding


class CopyStatusEnding(TypedDict):
    state: Literal["ending"]
    node: NotRequired[str | None]


class CopyStatusReady(TypedDict):
    state: Literal["ready"]
    node: NotRequired[str | None]


class CopyStatusUnready(TypedDict):
    state: Literal["unready"]
    obstacle: str
    node: NotRequired[str | None]


class CopyUsage(TypedDict):
    namespace: str | None
    environment: str | None
    service: str | None
    unit: str
    reading: CopyUsageReadingSample | None
    checkout: NotRequired[str | None]
    container: NotRequired[str | None]
    deployment: NotRequired[str | None]
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    process: NotRequired[str | None]
    session: NotRequired[str | None]
    version: NotRequired[str | None]


class CopyUsageReadingSample(TypedDict):
    at: str
    age: str
    value: float | None
    rate: float | None


class Copying(TypedDict):
    method: CopyMethod | str
    billing: Billing
    lifetime: str | None
    recoverable: str | None
    nests: bool


class Cores(TypedDict):
    since: str
    total: float
    user: float | None
    system: float | None


class CostInput(TypedDict, closed=True):
    environment: str
    billed: NotRequired[BillingPeriod | None]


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
    billing: CostReportBilling | None


class CostReportBilling(TypedDict):
    dates: RangeOfString
    accounts: list[CostReportBillingAccountsAccount]
    unread: list[str]


class CostReportBillingAccountsAccount(TypedDict):
    scope: BillingScope
    resources: list[str]
    evidence: ReadingOfStatement


class Coverage(TypedDict):
    databases: list[Database]
    resources: list[str]
    excluded: list[Exclusion]


class Crate(TypedDict):
    """Build settings for a Rust crate and its executable."""

    path: str
    """Path of the project relative to the repository root."""
    cache: list[str]
    """Cache directories relative to the repository root, preserved between builds."""
    env: dict[str, Expression]
    """Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`."""
    secrets: dict[str, Expression]
    """Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable."""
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


type Current = CurrentAbsent | CurrentServing | CurrentExternal | CurrentExited | CurrentCompleted


class CurrentAbsent(TypedDict):
    state: Literal["absent"]


class CurrentCompleted(TypedDict):
    state: Literal["completed"]
    source: str | None


class CurrentExited(TypedDict):
    state: Literal["exited"]
    source: str | None
    status: int | None
    cause: str | None
    output: list[str]
    at: str


class CurrentExternal(TypedDict):
    endpoint: str
    login: str | None
    owner: str
    account: Account | None
    schema: SchemaAuthority | str | None
    changes: list[str]
    deniedPrefix: str | None
    refused: dict[str, str]
    state: Literal["external"]


class CurrentServing(TypedDict):
    source: str | None
    container: str | None
    ports: list[Published]
    restarts: int
    since: str
    state: Literal["serving"]


class Cutoff(TypedDict):
    earliest: str
    latest: str


class Daemon(TypedDict):
    """Native service managed by launchd on macOS or systemd on Linux."""

    id: str
    command: list[str]
    """Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there."""
    binary: Binary
    """Executable source. Defaults to a program already installed on the host."""
    scope: Scope | str
    """Service manager scope. Defaults to the user scope locally and system scope in named environments."""
    env: dict[str, Expression]
    """Process environment. The default `PATH` is used unless overridden here."""
    limits: Limits
    """Resource limits for the daemon."""
    keep: Supervision
    """Startup, restart, readiness, liveness and shutdown settings."""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    after: NotRequired[list[str]]
    """Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    cwd: NotRequired[str | None]
    """Working directory. Defaults to the engine directory for the service's scope."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    files: NotRequired[dict[str, DaemonFilesValue]]
    """Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change."""
    logs: NotRequired[Logs | None]
    """File limits for launchd on macOS. Omit on Linux, where the journal controls retention."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    on: NotRequired[str | None]
    """Assigned machine, populated by the placement plan."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    schedule: NotRequired[Schedule | None]
    """Run the command to completion on a calendar instead of running as a continuous service."""
    timeout: NotRequired[str | None]
    """Time a scheduled command may run before it is stopped."""
    user: NotRequired[str | None]
    """Username for a system service. Defaults to `root`."""


type DaemonAction = Literal["status", "restart"]


type DaemonFilesValue = Expression | ProgramFile


class DaemonRestartInput(TypedDict, closed=True):
    name: str
    environment: NotRequired[str]
    machine: NotRequired[str | None]


class DaemonRestartReport(TypedDict):
    action: DaemonAction | str
    name: str
    environment: str
    machine: str | None
    instances: list[Installation]


class DaemonStatusInput(TypedDict, closed=True):
    name: str
    environment: NotRequired[str]
    machine: NotRequired[str | None]


class Dashboard(TypedDict):
    url: str


type Data = DataDatabase | DataKeyValue | DataKeys | DataBucket | DataVolume


class DataBucket(TypedDict):
    bucket: DataBucketFields


class DataBucketFields(TypedDict):
    owner: str
    instance: str
    name: str
    writable: bool


type DataCopy = DataCopyAwaited | DataCopyPublished


class DataCopyAwaited(TypedDict):
    awaited: DataCopyAwaitedFields


class DataCopyAwaitedFields(TypedDict):
    resources: list[str]
    former: NotRequired[PublishedCopy | None]


class DataCopyPublished(TypedDict):
    published: PublishedCopy


class DataDatabase(TypedDict):
    database: Database


type DataEffect = Literal["none", "retained", "copied", "rewritten", "deleted", "unknown"]


class DataKeyValue(TypedDict):
    keyValue: str


class DataKeys(TypedDict):
    keys: DataKeysFields


class DataKeysFields(TypedDict):
    instance: str
    namespace: str


class DataVolume(TypedDict):
    volume: str


class Database(TypedDict):
    instance: str
    name: str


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


class DatabaseMember(TypedDict):
    machine: str
    role: DatabaseRole | str
    failureDomain: NotRequired[str | None]


class DatabasePromoteInput(TypedDict, closed=True):
    environment: str
    instance: str
    apply: NotRequired[bool]
    max_lag: NotRequired[str | None]
    to: NotRequired[str | None]


class DatabaseReport[T](TypedDict):
    database: Database
    result: T


type DatabaseRole = Literal["writer", "standby", "joining"]


class DatabaseServer(TypedDict):
    writes: bool
    lagBytes: NotRequired[int | None]
    machine: NotRequired[str | None]
    paused: NotRequired[bool]
    position: NotRequired[str | None]
    silent: NotRequired[str | None]


class DatabaseServers(TypedDict):
    environment: str
    instance: str
    members: list[DatabaseServer]
    divergences: NotRequired[list[DivergedMember]]
    failover: NotRequired[OpenFailover | None]
    replication: NotRequired[Replication | None]


class DatabaseSizes(TypedDict):
    time: str
    databases: dict[str, int]


class DatabaseStatusInput(TypedDict, closed=True):
    environment: str
    instance: str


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


class Dataset(TypedDict):
    engine: EntryChangeKeyValueEngine | str
    captured: str
    image: str


class DeadLetter(TypedDict):
    id: str
    attempt: int
    cause: DeadLetterCause | str
    enqueued: str
    finished: str
    headers: dict[str, str]
    payload: JsonValue
    failure: NotRequired[str | None]
    key: NotRequired[str | None]
    pending_effects: NotRequired[list[PendingEffect]]
    released_at: NotRequired[str | None]
    stream: NotRequired[StreamOrigin | None]


type DeadLetterCause = Literal["cancelled", "failed", "attempts", "expired", "diverged", "invalid"]


class Decision(TypedDict):
    environment: str
    address: str
    request: str
    settlement: RequestSettlement
    risk: str | None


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


type DefinitionPointerSegment = int | str


class DefinitionRefusal(TypedDict):
    at: DefinitionSite
    reason: str
    related: list[DefinitionSite]


class DefinitionSite(TypedDict):
    subject: DefinitionSubject
    field: list[DefinitionPointerSegment]


type DefinitionSubject = DefinitionSubjectName | str | DefinitionSubjectDeclared


class DefinitionSubjectDeclared(TypedDict):
    declared: str


type DefinitionSubjectName = Literal["backend", "local"]


class Delivery(TypedDict):
    delivery: str
    queued: str
    attempts: int
    completedParts: int
    inDoubt: bool
    state: DeliveryState


_DeliveryInput = TypedDict("_DeliveryInput", {
    "from": "NotRequired[str | None]",
})


class DeliveryInput(_DeliveryInput, closed=True):
    action: NotRequired[DeliveryInputAction | None]
    branch: NotRequired[str | None]
    environment: NotRequired[str | None]
    preview: NotRequired[str | None]
    previewFor: NotRequired[str | None]
    repository: NotRequired[str | None]


type DeliveryInputAction = DeliveryInputActionName | DeliveryInputActionPreview | DeliveryInputActionPipeline


type DeliveryInputActionName = Literal["plan", "promote", "drift", "report"]


class DeliveryInputActionPipeline(TypedDict, closed=True):
    pipeline: DeliveryInputActionPipelineFields


class DeliveryInputActionPipelineFields(TypedDict, closed=True):
    engineRepository: NotRequired[str | None]
    engineRun: NotRequired[int | None]
    engineVersion: NotRequired[str | None]
    language: NotRequired[Language | None]
    noDefinition: NotRequired[bool]
    runner: NotRequired[str | None]
    schedule: NotRequired[str | None]


class DeliveryInputActionPreview(TypedDict, closed=True):
    preview: DeliveryInputActionPreviewFields


class DeliveryInputActionPreviewFields(TypedDict, closed=True):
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


type DeliveryState = DeliveryStatePending | DeliveryStateSending | DeliveryStateRefused | DeliveryStateSuppressed | DeliveryStateAccepted


class DeliveryStateAccepted(TypedDict):
    kind: Literal["accepted"]
    at: str
    receipt: str


class DeliveryStatePending(TypedDict):
    kind: Literal["pending"]
    retryAt: str
    failure: str | None
    notice: Notice


class DeliveryStateRefused(TypedDict):
    kind: Literal["refused"]
    retryAt: str
    failure: str
    notice: Notice


class DeliveryStateSending(TypedDict):
    kind: Literal["sending"]
    until: str
    notice: Notice


class DeliveryStateSuppressed(TypedDict):
    kind: Literal["suppressed"]
    at: str
    failure: str | None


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


class Deployment(TypedDict):
    revision: Revision
    ended: str | None
    signals: list[StoredSignal]


class DeploymentIdentity(TypedDict):
    revision: Revision
    fingerprint: str
    publication: NotRequired[str | None]
    restores: NotRequired[str | None]
    reviewed: NotRequired[ReviewedRelease | None]
    source: NotRequired[str | None]


class Deployments(TypedDict):
    completed: list[Completion]
    pending: NotRequired[Begun | None]


class DesiredCopies(TypedDict):
    """Number of copies that should serve, since when and why."""

    copies: int
    since: str
    cause: ScalingCause


class DestroyInput(TypedDict, closed=True):
    environment: str
    delete: NotRequired[list[str]]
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
    """A Droplet size and region. Without `launch`, the plan prices the offering and creates nothing."""

    size: str
    """The size slug of the Droplet."""
    credential: NotRequired[str | None]
    """Credential variable prefix for DigitalOcean."""
    launch: NotRequired[DigitaloceanLaunch | None]
    """Image and network of the Droplet to create."""
    region: NotRequired[str | None]
    """A region slug. Omit it to discover the size in every offered region. Required with `launch`."""


class DigitaloceanLaunch(TypedDict):
    """Image and network of a Droplet to create."""

    image: str
    """An image slug or numeric ID in the region."""
    ipv6: bool
    subnet: NotRequired[str | None]
    """UUID of an existing subnet of `vpc`. Leave it out when a declared subnet lists this machine."""
    vpc: NotRequired[str | None]
    """VPC UUID. Omit to use the regional default VPC."""


class DigitaloceanPostgres(TypedDict):
    """DigitalOcean Managed PostgreSQL. Clusters take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files."""

    region: str
    """The DigitalOcean region slug."""
    size: str
    """The database plan size slug."""
    admits: NotRequired[list[Admission]]
    """Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone."""
    credential: NotRequired[str | None]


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


class DirectSender(TypedDict):
    role: str
    replicas: int


type Direction = DirectionAdvancing | DirectionReturning


class DirectionAdvancing(TypedDict):
    advancing: DirectionAdvancingFields


class DirectionAdvancingFields(TypedDict):
    weight: float
    rollback: Rollback


class DirectionReturning(TypedDict):
    returning: Cause


class Disk(TypedDict):
    bytes: int | None
    attached: list[DiskAttachedAttachment]
    default_interface: NotRequired[str | None]
    kind: NotRequired[DiskKind | None]


class DiskActivity(TypedDict):
    reads: int | None
    readBytes: int
    writes: int | None
    writtenBytes: int
    number: NotRequired[str | None]


class DiskAttachedAttachment(TypedDict):
    machine: str
    interface: str | None
    device: NotRequired[GuestDevice | None]
    location: NotRequired[ObservationLocation | None]


type DiskFilesystem = Literal["ext4", "xfs"]


class DiskKind(TypedDict):
    name: str
    iops: NotRequired[int | None]
    throughput: NotRequired[int | None]


type DiskPlacement = DiskPlacementResourceGroup | DiskPlacementStoragePool
"""Azure resource group or Incus storage pool that holds the disk."""


class DiskPlacementResourceGroup(TypedDict):
    resourceGroup: str


class DiskPlacementStoragePool(TypedDict):
    storagePool: str


type DiskRetention = Literal["retain", "delete"]


type DiskSlot = DiskSlotDevice | DiskSlotLun
"""Position at which the provider attaches the disk."""


class DiskSlotDevice(TypedDict):
    device: str


class DiskSlotLun(TypedDict):
    lun: int


class DiskSnapshot(TypedDict):
    """Point-in-time copy of a disk."""

    id: str
    source: SnapshotSource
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


class DiskSpace(TypedDict):
    capacityBytes: int
    availableBytes: int


class Distribution(TypedDict):
    id: str
    like: list[str]
    version: str | None
    codename: str | None
    name: str


class DivergedCommit(TypedDict):
    transaction: int
    position: str
    at: str
    tables: list[ChangedTable]
    unnamedFiles: int


class DivergedMember(TypedDict):
    machine: str
    at: str
    fork: str | None
    end: str
    commits: list[DivergedCommit]
    messages: NotRequired[list[DivergedMessages]]


type DivergedMessages = DivergedMessagesAccepted | DivergedMessagesUnsent | DivergedMessagesLost | DivergedMessagesUnread


class DivergedMessagesAccepted(TypedDict):
    kind: Literal["accepted"]
    database: Database
    queue: str
    receiver: Database
    positions: list[list[int]]


class DivergedMessagesLost(TypedDict):
    kind: Literal["lost"]
    database: Database
    queue: str
    sender: Database


class DivergedMessagesUnread(TypedDict):
    kind: Literal["unread"]
    reason: str
    database: NotRequired[Database | None]


class DivergedMessagesUnsent(TypedDict):
    kind: Literal["unsent"]
    database: Database
    queue: str
    positions: list[list[int]]


class Docker(TypedDict):
    """Configuration for Docker on the development computer."""

    cpus: NotRequired[int | None]
    """Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default."""
    memory: NotRequired[str | None]
    """Memory for the Linux guest on macOS. Omit to use Lima's default."""
    start: NotRequired[Literal["login"] | None]
    """Automatic Docker startup policy. Omit to start Docker on first use."""


type DockerCleanup = DockerCleanupName | str | DockerCleanupNeeded


type DockerCleanupName = Literal["absent", "foreign", "removed"]


class DockerCleanupNeeded(TypedDict):
    needed: list[str]


class Dockerfile(TypedDict):
    """A Dockerfile and its context, build arguments and secrets."""

    path: str
    """Path of the Dockerfile relative to the repository root."""
    contexts: dict[str, BuildContext]
    """Further inputs by the name that `FROM` and `COPY --from` read. A name the Dockerfile uses for an image or a stage takes its place."""
    env: dict[str, Expression]
    """Build arguments read by `ARG` instructions. They take what is known before anything starts, such as settings and public URLs. Everyone who can read the image can read them, so mount a private value in `secrets`."""
    secrets: dict[str, Expression]
    """Private values by the ID that `RUN --mount=type=secret` reads. The image keeps none of them. A `secret` without a name reads the entry with the name of the ID."""
    context: NotRequired[str | None]
    """Build context relative to the repository root. Defaults to the Dockerfile's folder."""
    develop: NotRequired[DockerfileDevelopment | None]
    """What `up` builds and which source it keeps outside the image. By default each edit builds the image."""
    target: NotRequired[str | None]
    """Dockerfile stage to export. Defaults to the final stage."""


class DockerfileDevelopment(TypedDict):
    """Dockerfile stage for development and the source `up` copies into its containers."""

    sync: dict[str, str]
    """Absolute path in the container by folder or file of the build context, relative to the repository root. The image is built without them, so an edit there leaves it alone. Manifests and lockfiles stay in the build, and an edit of one builds it again, as every other edit in the context does."""
    target: NotRequired[str | None]
    """Stage with the dependencies and tools of development. Defaults to `target` of the Dockerfile."""


type Drain = Literal["requested", "acknowledged"]


class DriftInput(TypedDict, closed=True):
    environment: str


class Duration(TypedDict):
    secs: int
    nanos: int


type Duty = Literal[
    "runs",
    "restores",
    "rollouts",
    "machines",
    "clusters",
    "failovers",
    "entrances",
    "addresses",
    "grants",
    "controllers",
    "drift",
    "repair",
    "scaling",
    "commands",
    "queues",
    "backups",
    "sanitized-archives",
    "rehearsals",
    "partitions",
    "databases",
]


type Edge = EdgeCloudflareTunnel


EdgeCloudflareTunnel = TypedDict("EdgeCloudflareTunnel", {
    "cloudflare.tunnel": "CloudflareTunnel",
})


type Effect = EffectUnits | str | EffectContainer | EffectNetwork | EffectMachine | EffectHost | EffectRecords | EffectObject | EffectOrder | EffectStorage | EffectProgram | EffectClaim | EffectCluster | EffectAbandoned


class EffectAbandoned(TypedDict):
    abandoned: str


class EffectClaim(TypedDict):
    claim: VolumeClaimRemoval


class EffectCluster(TypedDict):
    cluster: ClusterRemoval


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
    order: EffectOrderFields


class EffectOrderFields(TypedDict):
    object: ObjectReference
    is_adopted: bool
    found: str | None
    machine: ProviderImpact | None


class EffectProgram(TypedDict):
    program: ProgramRemoval


class EffectRecords(TypedDict):
    records: list[RecordSetFields]


class EffectStorage(TypedDict):
    storage: EffectStorageFields


class EffectStorageFields(TypedDict):
    deleted: dict[str, Volumes]
    forgotten: Volumes
    data: list[str]
    identities: list[list[str]]


type EffectUnits = Literal["units"]


type Encoding = Literal["text", "secret", "port", "flag", "integer"]


type Encryption = Literal["local", "mesh", "tls", "unverified", "none"]


class Endpoint(TypedDict):
    host: str
    port: int
    role: Role | str
    private: bool | None
    pooled: NotRequired[bool]


type Enforcement = Literal["supported", "requested", "recoverable", "unsupported"]


class Entrance(TypedDict):
    """Machine that receives requests at addresses other than its own, as behind address translation or a load balancer."""

    machine: str
    addresses: list[str]
    """Stable IPv4 and IPv6 addresses that DNS records lead to, in place of the public addresses of the machine."""


class Entry(TypedDict):
    data: Data
    source: RestoreSource
    owners: list[str]
    change: EntryChange
    borrowers: NotRequired[list[str]]
    formerArchives: NotRequired[list[FormerArchive]]
    recovery: NotRequired[str | None]
    space: NotRequired[RequiredSpace | None]


type EntryChange = EntryChangePostgres | EntryChangeRecovery | EntryChangeKeyValue | EntryChangeBucket | EntryChangeVolume | EntryChangeClaim


class EntryChangeBucket(TypedDict):
    kind: Literal["bucket"]
    restore: BucketRestore


class EntryChangeClaim(TypedDict):
    kind: Literal["claim"]
    cluster: str
    claim: str
    uid: str


class EntryChangeKeyValue(TypedDict):
    kind: Literal["keyValue"]
    engine: EntryChangeKeyValueEngine | str
    volume: str
    created: str | None
    currentKeys: int
    archivedKeys: int
    capacity: EntryChangeKeyValueCapacity


type EntryChangeKeyValueCapacity = EntryChangeKeyValueCapacitySufficient | EntryChangeKeyValueCapacityExhausted | EntryChangeKeyValueCapacityEvicting


class EntryChangeKeyValueCapacityEvicting(TypedDict):
    kind: Literal["evicting"]
    limit: int


class EntryChangeKeyValueCapacityExhausted(TypedDict):
    kind: Literal["exhausted"]
    limit: int


class EntryChangeKeyValueCapacitySufficient(TypedDict):
    kind: Literal["sufficient"]


type EntryChangeKeyValueEngine = Literal["valkey", "redis"]


class EntryChangePostgres(TypedDict):
    kind: Literal["postgres"]
    restoration: Restoration
    sourceSystem: int
    reader: ArchiveReader
    bytes: int
    requiredBytes: int
    objects: list[ObjectDifference]
    excluded: NotRequired[list[ExcludedExtension]]


class EntryChangeRecovery(TypedDict):
    kind: Literal["recovery"]
    restoration: Restoration


class EntryChangeVolume(TypedDict):
    kind: Literal["volume"]
    volume: str
    created: str | None


class Environment(TypedDict):
    """Deployment environment with its own machines, services, application settings, and routes."""

    id: str
    postgres: dict[str, SettingValue]
    """Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default."""
    machines: list[EnvironmentMachinesMachine]
    """Machines available to this environment. Each machine belongs to one environment."""
    recovery: EnvironmentRecovery
    """What controllers do when a machine is lost. State `manual` to leave each act to a person."""
    disks: list[EnvironmentDisksDisk]
    """Disks owned independently of any machine."""
    sharedFilesystems: list[SharedFilesystem]
    """Filesystems that several machines of this environment mount over NFS."""
    volumes: list[LocalVolumesVolume]
    """Named storage mounted by processes, containers and service instances."""
    snapshots: list[DiskSnapshot]
    """Copies of disks."""
    addresses: list[ReservedAddress]
    """Public addresses owned independently of any machine."""
    images: list[EnvironmentImagesMachineImage]
    """Images captured from machines."""
    retireMachines: list[RetireMachine]
    """Recorded machines to retire explicitly. Removing a machine from `machines` leaves it in place."""
    billingExports: dict[str, str]
    """BigQuery table that receives the Cloud Billing export of each Google Cloud project, by project ID. `cost` reads the charges of the project there."""
    networks: list[Vpc]
    """Private address spaces, subnet membership and static routes. Each network has its own routing table."""
    hosted: list[HostedService]
    """Hosted service overrides by resource category. Categories omitted here inherit the backend defaults."""
    secrets: SecretSources
    """Secret source overrides for this environment, inheriting other scopes from the backend."""
    selfHosted: list[SelfHostedService | str]
    """Overrides for default self-hosted service implementations."""
    builds: Builds
    """Builders and shared steps of this environment. What it leaves out comes from the backend's `builds`."""
    instances: list[Instance]
    """Named service instances that can serve requests from more than one app."""
    place: list[Place]
    """Explicit workload and service placement rules. Omit a rule to let the engine choose placement."""
    routes: list[AddressedRoute]
    """Explicit hostname and path mappings for app processes, containers, and identity endpoints."""
    prometheus: list[Scrape]
    """Prometheus endpoints to scrape while observing the environment."""
    alerts: list[Alert]
    """Limits on stored metrics, which `telemetry alert` judges."""
    receivers: list[AlertReceiver]
    """Destinations for environment alerts, routed by severity. The last declaration of a receiver name takes effect."""
    objectives: list[Objective]
    """Shares of probes or requests that have to be answered well, and their burn rate rules."""
    overrides: list[Override]
    """Settings of one app that differ here, and the objects its requests are bound to."""
    grants: list[Grant]
    """Objects that environments of other backends can use."""
    containers: list[LocalContainersContainer]
    """Containers deployed in this environment."""
    daemons: list[LocalDaemonsDaemon]
    """Programs to run under the host service manager."""
    apps: NotRequired[list[str] | None]
    """Apps to run in this environment. Omit to run every app in the backend. An empty list runs none, beside the containers and daemons."""
    backup: NotRequired[Backups | None]
    """Destination and schedule of recovery copies of databases, key-value stores, buckets, and volumes."""
    clusters: NotRequired[list[Cluster]]
    """Kubernetes clusters available to processes of this environment."""
    collection: NotRequired[Collection | None]
    """Collect metrics, container output and service journals on each machine continuously. Alerts, objectives over requests, limits of a rollout and ranges of copies by use collect them by themselves."""
    ingress: NotRequired[Ingress | None]
    """Entrances that receive the requests for all routes in this environment."""
    label: NotRequired[str | None]
    """Label added to route subdomains so environments can share a DNS zone."""
    machinePools: NotRequired[list[MachinePool]]
    """Machines that the engine orders while the others lack room, and retires once the work fits without them."""
    maintenance: NotRequired[Maintenance | None]
    """Recurring window for security and Docker updates and the reboots they require."""
    mesh: NotRequired[Mesh | None]
    """Encrypted network that the machines of this environment join. Defaults to the backend's `mesh`."""
    monitoring: NotRequired[Monitoring | None]
    """Placement, lifetime, and default rules of unattended monitoring."""
    operators: NotRequired[list[IpNet]]
    """SSH source CIDRs for host and provider firewalls. A network with its own operators uses those instead."""
    registry: NotRequired[str | None]
    """Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`."""
    telemetry: NotRequired[Telemetry | None]
    """Override the telemetry collector for this environment."""
    zone: NotRequired[Zone | None]
    """Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it."""


class EnvironmentDisksDisk(TypedDict):
    """Block storage that outlives its machine."""

    id: str
    on: str
    """Machine to attach the disk to. It also selects the provider account and location."""
    detached: bool
    """Keep the disk in the machine's location without attaching it."""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str | None]
    """Credential variable prefix for a detached disk. Omit to use the account selected by `on`, which an attached disk always does."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    filesystem: NotRequired[DiskFilesystem | str | None]
    """Filesystem to mount at boot and grow on the attached Linux machine. A blank new disk gets this filesystem. An existing filesystem keeps its data and must have this type."""
    kind: NotRequired[BootDiskKind | None]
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


class EnvironmentImagesMachineImage(TypedDict):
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


class EnvironmentMachinesMachine(TypedDict):
    """Machine available for deployment in an environment."""

    id: str
    capacity: EnvironmentMachinesMachineCapacity
    """Server at a provider, or an existing machine reached over SSH."""
    connection: MachineConnection
    """SSH login, authentication, host verification, routing, and connection settings."""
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


type EnvironmentMachinesMachineCapacity = EnvironmentMachinesMachineCapacitySsh | EnvironmentMachinesMachineCapacityDigitaloceanDroplet | EnvironmentMachinesMachineCapacityAwsEc2 | EnvironmentMachinesMachineCapacityAzureVirtualMachine | EnvironmentMachinesMachineCapacityGoogleCompute | EnvironmentMachinesMachineCapacityHostingerVps | EnvironmentMachinesMachineCapacityIncusMachine
"""Server at a provider, or an existing machine reached over SSH."""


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
    """Existing machine reached over SSH."""

    ssh: Ssh


type EnvironmentRecovery = Literal["manual"] | AutomaticRecovery
"""What controllers do when a machine is lost. By default they recover it as far as its supplier, its data and its price allow."""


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


class Estimate(TypedDict):
    prices: list[Price]
    """Prices of the parts, which add up."""
    priceFailures: NotRequired[list[str]]
    """Lists that could not be read, each with its reason."""
    priceOmissions: NotRequired[list[str]]
    """What the prices leave out, as no list states it."""


type Evidence = EvidenceHalted | EvidenceOff | EvidenceSuspended | EvidenceGone | EvidenceAttested | EvidenceExcluded


class EvidenceAttested(TypedDict):
    kind: Literal["attested"]
    holder: EvidenceAttestedHolder


class EvidenceAttestedHolder(TypedDict):
    user: str
    host: str
    program: str
    command: str
    started: str


class EvidenceExcluded(TypedDict):
    kind: Literal["excluded"]
    filesystem: str


class EvidenceGone(TypedDict):
    kind: Literal["gone"]
    server: str


class EvidenceHalted(TypedDict):
    kind: Literal["halted"]


class EvidenceOff(TypedDict):
    kind: Literal["off"]
    server: str


class EvidenceSuspended(TypedDict):
    kind: Literal["suspended"]
    server: str


class ExcludedExtension(TypedDict):
    name: str
    version: str
    tables: NotRequired[list[str]]


class Exclusion(TypedDict):
    resource: str
    instance: str
    reason: ExclusionReason | str


type ExclusionReason = Literal[
    "hosted-postgres",
    "object-storage",
    "retained-service",
    "retained-volume",
    "occupied",
    "endpoint",
    "unpublished",
]


class ExecInput(TypedDict, closed=True):
    program: str
    command: list[str]
    """The command and its arguments"""
    stdin: NotRequired[str | None]
    """Text sent to the command's standard input"""


class Execution(TypedDict):
    exitCode: int | None
    signal: int | None
    stdout: CapturedStream
    stderr: CapturedStream
    interruption: ExecutionInterruption | str | None


type ExecutionInterruption = Literal["cancelled", "deadline", "signal"]


class Exit(TypedDict):
    status: int
    cause: str | None


type ExitStatus = ExitStatusExited | ExitStatusSignalled


class ExitStatusExited(TypedDict):
    exited: int


class ExitStatusSignalled(TypedDict):
    signalled: int


type Expiry = ExpiryName | str | ExpiryAt


class ExpiryAt(TypedDict):
    at: str


type ExpiryName = Literal["scheduled", "never"]


class Export(TypedDict):
    accepted: int
    pending: int
    warnings: list[str]
    refused: list[RefusedBatch]
    failures: list[ExportFailure]


class ExportFailure(TypedDict):
    signal: TelemetrySignal | str
    error: str


class Exposure(TypedDict):
    public: list[str]
    private: list[str]


type Expression = ExpressionOutput | ExpressionSecret | ExpressionLocalValue | ExpressionJoin | ExpressionJson | ExpressionToml | ExpressionBase64 | SettingValue
"""Value a program, setting or build receives: a literal, a field of a declared object, a secret, a join of values, or structured data."""


class ExpressionBase64(TypedDict):
    """Bytes that Base64 text stands for, such as a keystore from a secret store."""

    base64: ExpressionBase64Fields


class ExpressionBase64Fields(TypedDict):
    value: Expression
    """Base64 text. It can have line breaks and leave out its padding."""


class ExpressionJoin(TypedDict):
    """Text of each part in order, with nothing between them."""

    join: Join


class ExpressionJson(TypedDict):
    """Structured data as JSON text, each value with its type. Readers of YAML take it too."""

    json: ExpressionJsonFields


class ExpressionJsonFields(TypedDict):
    value: Tree | None
    """Data to write."""


class ExpressionLocalValue(TypedDict):
    """Value with another one of the same type on the development computer."""

    localValue: LocalValue


class ExpressionOutput(TypedDict):
    """Field of a declared object, resolved for the program that reads it."""

    output: Output


class ExpressionSecret(TypedDict):
    """Entry of the application secret source."""

    secret: Secret


class ExpressionToml(TypedDict):
    """Structured data as a TOML document, each value with its type."""

    toml: ExpressionTomlFields


class ExpressionTomlFields(TypedDict):
    value: Tree | None
    """Object to write. TOML has no `null`."""


type Extension = str | ExtensionVersion
"""An extension name from the server catalog, optionally pinned to one of its versions."""


class ExtensionChange(TypedDict):
    name: str
    installed: str | None
    version: str
    is_dependency: bool


class ExtensionVersion(TypedDict):
    name: str
    version: str


class ExternalAccount(TypedDict):
    """Account at the authority to which it binds the ACME account (external account binding)."""

    id: str
    """Key ID that the authority issued."""
    key: str
    """Name of the supplier secret that holds the MAC key issued with the ID, in base64url as the authority shows it."""


class ExternalEndpoint(TypedDict):
    """Endpoint of a database, cache, key-value store, bucket or program that runs elsewhere."""

    fields: ExternalEndpointFields
    """Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`. State `authority` as one or more certificates in PEM. Each program that connects gets them in a file."""
    owner: str
    """Who owns the data there."""
    schema: SchemaAuthority | str
    """What the engine may change in the database. The default `read` changes nothing there. `reconcile` brings the declared structure, extensions and settings to it with the login of this endpoint."""
    account: NotRequired[str | None]
    """Supplier account the endpoint is expected in. `up` refuses a database server it finds in another one."""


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


class FailingDuty(TypedDict):
    duty: Duty | str
    since: str
    reason: str


type Failover = Literal["manual", "lossless"] | FailoverMaxLag
"""How a standby takes the place of a lost writer. None does before the former writer is certain to write no more."""


class FailoverMaxLag(TypedDict):
    """Let the controller promote the standby that has the most, unless it lacks more of the write-ahead log (WAL) than this, such as `16 MB`. The commits it lacks are lost. What the writer wrote after its last known position is lost too, and this size does not count it."""

    maxLag: str


_Failure = TypedDict("_Failure", {
    "class": "FailureClass | str",
})


class Failure[T](_Failure):
    message: str
    next: SuggestedCall | None
    cancelled: bool
    diagnostics: list[Diagnostic]
    partial: NotRequired[T | None]
    run: NotRequired[RunHandle | None]


type FailureClass = Literal["paused", "unavailable", "retry", "refused", "forbidden", "defect"]


class Fenced(TypedDict):
    evidence: Evidence
    at: str


class Field(TypedDict):
    field: str
    declared: Reading
    recorded: Reading
    observed: Reading


_Files = TypedDict("_Files", {
    "from": "NotRequired[Base | None]",
})


class Files(_Files):
    """Static files served from the repository or from a build output directory."""

    folder: str
    """Directory to serve, relative to the repository root or the project built by `from`."""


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


type FilesystemSource = FilesystemSourceNfs | FilesystemSourceNfsExport | FilesystemSourceAwsEfs | FilesystemSourceAzureFiles | FilesystemSourceGoogleFilestore
"""Where a shared filesystem keeps its files."""


FilesystemSourceAwsEfs = TypedDict("FilesystemSourceAwsEfs", {
    "aws.efs": "AwsEfs",
})


FilesystemSourceAzureFiles = TypedDict("FilesystemSourceAzureFiles", {
    "azure.files": "AzureFiles",
})


FilesystemSourceGoogleFilestore = TypedDict("FilesystemSourceGoogleFilestore", {
    "google.filestore": "GoogleFilestore",
})


class FilesystemSourceNfs(TypedDict):
    """Disk whose files the engine serves over NFS from the machine it is attached to."""

    nfs: FilesystemSourceNfsFields


class FilesystemSourceNfsExport(TypedDict):
    """Directory that an NFS server outside this environment exports."""

    nfsExport: FilesystemSourceNfsExportFields


class FilesystemSourceNfsExportFields(TypedDict):
    location: str


class FilesystemSourceNfsFields(TypedDict):
    disk: str
    """Disk that holds the files. It needs a `filesystem`."""


class Firewall(TypedDict):
    subnets: list[IpNet] | None
    ingress: list[IngressRule]
    blocked: list[list[IngressRule | str]]
    unmanaged: list[IngressRule]
    undecoded: list[str]
    exposes_machines: NotRequired[bool]
    internet_gateway: NotRequired[str | None]


type ForgetReport = ForgetReportReceipt | ForgetReportPlan | ForgetReportServerPlan | ForgetReportFormerDataRemoved


class ForgetReportFormerDataRemoved(TypedDict):
    kind: Literal["formerDataRemoved"]
    value: Forgotten


class ForgetReportPlan(TypedDict):
    kind: Literal["plan"]
    value: FormerData


class ForgetReportReceipt(TypedDict):
    kind: Literal["receipt"]
    value: RunHandle


class ForgetReportServerPlan(TypedDict):
    kind: Literal["serverPlan"]
    value: FormerServer


class Forgotten(TypedDict):
    environment: str
    id: str
    removed: list[FormerDatabase]


class FormerArchive(TypedDict):
    id: str
    keepUntil: str


class FormerArchives(TypedDict):
    store: Store
    prefix: str
    archives: list[Archive]
    isContinuous: bool
    failure: NotRequired[str | None]
    unread: NotRequired[list[FormerArchivesUnread]]


type FormerArchivesUnread = FormerArchivesUnreadMalformed | FormerArchivesUnreadUndescribed


class FormerArchivesUnreadMalformed(TypedDict):
    subject: Subject
    id: str
    bytes: int
    hold: Hold | None
    reason: str
    version: NotRequired[str | None]


class FormerArchivesUnreadUndescribed(TypedDict):
    subject: Subject
    id: str
    refusal: str
    version: NotRequired[str | None]


class FormerData(TypedDict):
    id: str
    backend: str
    environment: str
    store: Store
    scope: RestoreScope | str
    keepUntil: str
    entries: list[Entry]
    retained: list[FormerDatabase]
    unsent: NotRequired[list[str]]


class FormerDatabase(TypedDict):
    data: Data
    location: str


class FormerServer(TypedDict):
    recovery: ServerReturn
    directory: str


class FormerStore(TypedDict):
    policy: Backups
    left: str


type Gap = GapUnread | GapUndecided | GapCoarse


class GapCoarse(TypedDict):
    coarse: CauseExceededExceededMeasure


class GapUndecided(TypedDict):
    undecided: CauseExceededExceededMeasure


class GapUnread(TypedDict):
    unread: GapUnreadUnreadSignal | str


type GapUnreadUnreadSignal = Literal["errors", "latency", "restarts"]


class Gateway(TypedDict):
    """Gateway of a Kubernetes cluster that answers public routes, as the Gateway API declares it. Your team runs it with its addresses, certificates and trusted proxies. DNS records lead to the addresses it reports."""

    cluster: str
    name: str
    """Name of the `Gateway` object."""
    listener: str
    """Listener of the gateway that takes the routes."""
    namespace: NotRequired[str | None]
    """Namespace of the gateway. Defaults to the one with the objects of this environment."""


class GenerateInput(TypedDict, closed=True):
    pass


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


class GithubEngineRelease(TypedDict):
    repository: str
    """GitHub repository that publishes the engine release."""
    version: str
    """Exact engine version, without the release tag's `v` prefix."""
    run: NotRequired[int | None]
    """GitHub Actions run ID with the private installation artifact. Omit to download the tagged release assets."""


class GithubPreviewPolicy(TypedDict):
    environment: str
    """Named environment to use as the preview template."""
    lifetime: str
    """Maximum lifetime from pull request creation."""
    schedules: bool
    """Run the schedules of processes and queues in previews that start from `data`. Defaults to `false`, so no preview repeats what the original does by the clock."""
    applicationSecrets: NotRequired[SecretSource | None]
    """Application secret source for previews. Keys are scoped to each preview's environment name."""
    data: NotRequired[str | None]
    """Environment whose newest sanitized archive a new preview starts from. Omit to start with the schema and seeds."""


type Goal = Literal["domains", "machines", "running", "callers"]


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


class GoogleLaunch(TypedDict):
    """Image and network of a Compute Engine instance to create."""

    image: str
    """The source image resource path for the boot disk."""
    externalIp: bool
    """Assign a public IPv4 address."""
    network: NotRequired[str | None]
    """An existing network resource path. Omit when a subnetwork identifies its network."""
    subnetwork: NotRequired[str | None]
    """An existing subnetwork resource path. Leave it out when a declared subnet lists this machine."""


type GoogleLocation = GoogleLocationRegion | GoogleLocationZone
"""Region or zone that keeps the files of a Filestore instance."""


class GoogleLocationRegion(TypedDict):
    """Keep the files in several zones of a region, such as `europe-west3`."""

    region: str


class GoogleLocationZone(TypedDict):
    """Keep the files in one zone, such as `europe-west3-a`."""

    zone: str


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


_Grant = TypedDict("_Grant", {
    "from": "str",
})


class Grant(_Grant):
    """Object of this environment that environments of other backends can use. Each gets a login of its own."""

    to: list[str]
    """Environments that can use it, as `<backend>/<environment>`."""
    access: Access | str
    """What they can do with the data. Defaults to `read`."""
    fields: list[Property | str]
    """Fields they can read. Omit to grant the whole connection, which a request of another backend needs. A process or container gives its `publicUrl`, a machine its `host`."""


class GrantList(TypedDict):
    environment: str
    lent: list[LentObject]
    borrowed: list[BorrowedObject]
    unread: dict[str, str]


class GrantListInput(TypedDict, closed=True):
    environment: str


class GrantRevokeInput(TypedDict, closed=True):
    environment: str
    object: str
    consumer: str
    apply: NotRequired[bool]
    withdraw: NotRequired[bool]


type GroupChange = Literal["applied", "absent", "busy", "held_dead_letters"]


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


type Guarantee = Literal["spread", "sole", "drain", "reload", "liveness", "loopback"]


class GuestDevice(TypedDict):
    links: list[str]
    serials: list[str]


class Heartbeat(TypedDict):
    endpoint: str
    """External endpoint that accepts an HTTP POST and reports missed pings."""
    every: str
    """Minimum time between successful pings."""


class Histogram(TypedDict):
    count: int
    sum: float | None
    spacing: Spacing | str
    totals: list[list[float | int]]


class History(TypedDict):
    alerts: list[Occurrence]
    silences: list[Silence]


type Hold = HoldIndefinite | str | HoldUntil


type HoldIndefinite = Literal["indefinite"]


class HoldUntil(TypedDict):
    until: str


type Holder = HolderWorkload | HolderContainer | HolderProcess


class HolderContainer(TypedDict):
    container: str


class HolderProcess(TypedDict):
    process: int


class HolderWorkload(TypedDict):
    workload: str


type Holdings = HoldingsCompute | HoldingsNetworks | HoldingsDatabases | HoldingsZones


class HoldingsCompute(TypedDict):
    provider: Provider
    location: ObservationLocation
    compute: Inventory
    account: NotRequired[str | None]


class HoldingsDatabases(TypedDict):
    provider: Provider
    location: ObservationLocation
    databases: HoldingsDatabasesDatabasesSurvey
    account: NotRequired[str | None]


class HoldingsDatabasesDatabasesSurvey(TypedDict):
    managed: list[str]
    resources: list[HoldingsDatabasesDatabasesSurveyResourcesSurveyed]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]


class HoldingsDatabasesDatabasesSurveyResourcesSurveyed(TypedDict):
    identity: Identity
    location: ObservationLocation
    ready: bool
    observed: Server
    holder: SurveyedHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    failure: NotRequired[str | None]
    name: NotRequired[str | None]
    owner: NotRequired[Owner | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class HoldingsNetworks(TypedDict):
    provider: Provider
    location: ObservationLocation
    networks: HoldingsNetworksFields
    account: NotRequired[str | None]


class HoldingsNetworksFields(TypedDict):
    networks: HoldingsNetworksFieldsNetworksSurvey
    subnets: HoldingsNetworksFieldsSubnetsSurvey


class HoldingsNetworksFieldsNetworksSurvey(TypedDict):
    managed: list[str]
    resources: list[HoldingsNetworksFieldsNetworksSurveyResourcesSurveyed]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]


class HoldingsNetworksFieldsNetworksSurveyResourcesSurveyed(TypedDict):
    identity: Identity
    location: ObservationLocation
    ready: bool
    observed: NetworkObservedItem2ObservationObservedResourceNetworkNetwork
    holder: SurveyedHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    failure: NotRequired[str | None]
    name: NotRequired[str | None]
    owner: NotRequired[Owner | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class HoldingsNetworksFieldsSubnetsSurvey(TypedDict):
    managed: list[str]
    resources: list[HoldingsNetworksFieldsSubnetsSurveyResourcesSurveyed]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]


class HoldingsNetworksFieldsSubnetsSurveyResourcesSurveyed(TypedDict):
    identity: Identity
    location: ObservationLocation
    ready: bool
    observed: NetworkObservedItem2ObservationObservedResourceSubnetSubnet
    holder: SurveyedHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    failure: NotRequired[str | None]
    name: NotRequired[str | None]
    owner: NotRequired[Owner | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class HoldingsZones(TypedDict):
    provider: Provider
    location: ObservationLocation
    zones: HoldingsZonesZonesSurvey
    account: NotRequired[str | None]


class HoldingsZonesZonesSurvey(TypedDict):
    managed: list[str]
    resources: list[HoldingsZonesZonesSurveyResourcesSurveyed]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]


class HoldingsZonesZonesSurveyResourcesSurveyed(TypedDict):
    identity: Identity
    location: ObservationLocation
    ready: bool
    observed: PlanNamedZonesObservationObservedZone
    holder: SurveyedHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    failure: NotRequired[str | None]
    name: NotRequired[str | None]
    owner: NotRequired[Owner | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class HostCleanup(TypedDict):
    engine: Uninstall
    settings: list[HostSetting | str]


class HostFacts(TypedDict):
    architecture: str
    operatingSystem: str
    kernel: str
    distribution: ReadingOfDistribution
    bootId: ReadingOfUuid
    cpus: ReadingOfNonZeroU32
    memory: ReadingOfMemory
    load: ReadingOfArraySize3OfFloat
    pressure: HostFactsPressure
    activity: HostFactsActivity
    docker: HostRuntime
    connectivity: ReadingOfArrayOfInterface


class HostFactsActivity(TypedDict):
    uptimeSeconds: ReadingOfDouble
    cpuSeconds: ReadingOfMapOfDouble
    disks: ReadingOfMapOfDiskActivity
    interfaces: ReadingOfMapOfInterfaceActivity
    filesystems: ReadingOfArrayOfFilesystem


class HostFactsPressure(TypedDict):
    cpu: NotRequired[ReadingOfPressure]
    io: NotRequired[ReadingOfPressure]
    memory: NotRequired[ReadingOfPressure]


class HostFile(TypedDict):
    """Contents and mode of a host file. Keep secrets in secret sources."""

    content: str
    mode: str
    """Permissions. Defaults to `0644`."""


type HostIdentity = HostIdentityHostKey | HostIdentityHostAuthority
"""OpenSSH host verification by pinned key or certificate authority."""


class HostIdentityHostAuthority(TypedDict):
    """OpenSSH public key of the authority trusted to sign host certificates."""

    hostAuthority: str


class HostIdentityHostKey(TypedDict):
    """Expected OpenSSH host public key."""

    hostKey: str


class HostResources(TypedDict):
    architecture: str
    cpuThreads: int
    gpus: int | None
    memoryBytes: int
    usedMemoryBytes: int
    observed: str


type HostRuntime = HostRuntimeAnswering | HostRuntimeAbsent | HostRuntimeUnread | HostRuntimeUnused


class HostRuntimeAbsent(TypedDict):
    state: Literal["absent"]
    reason: str


class HostRuntimeAnswering(TypedDict):
    id: str | None
    name: str | None
    version: str | None
    architecture: str
    cpus: int | None
    memoryBytes: int | None
    filesystem: ReadingOfFilesystem
    missingRegistries: ReadingOfSetOfString
    containers: ReadingOfMapOfContainer
    state: Literal["answering"]
    accelerators: NotRequired[ReadingOfAccelerators | None]
    usage: NotRequired[ReadingOfUsage | None]
    warnings: NotRequired[list[str]]


class HostRuntimeUnread(TypedDict):
    state: Literal["unread"]
    reason: str


class HostRuntimeUnused(TypedDict):
    state: Literal["unused"]


class HostSample(TypedDict):
    observed: str
    architecture: str
    operatingSystem: str
    kernel: str
    distribution: ReadingOfDistribution
    bootId: ReadingOfUuid
    cpus: ReadingOfNonZeroU32
    memory: ReadingOfMemory
    load: ReadingOfArraySize3OfFloat
    pressure: HostSamplePressure
    activity: HostFactsActivity


class HostSamplePressure(TypedDict):
    cpu: NotRequired[ReadingOfPressure]
    io: NotRequired[ReadingOfPressure]
    memory: NotRequired[ReadingOfPressure]


type HostSetting = Literal["mounts", "exports", "firewall", "sysctls"]


class HostUpdate(TypedDict):
    hostKey: str
    at: str
    outcome: UpdateOutcome


class HostedServer(TypedDict):
    instance: str
    resource: str
    provider: HostedService
    major: int
    consumers: list[str]
    origin: Origin
    branch: NotRequired[ServerBranch | None]


type HostedService = HostedServiceAwsRds | HostedServiceAzureFlexibleServer | HostedServiceGoogleCloudSql | HostedServiceDigitaloceanPostgres | HostedServiceNeonPostgres | HostedServiceAwsObjectStorage | HostedServiceDigitaloceanSpaces | HostedServiceCloudflareObjectStorage
"""Hosted service for a resource category. Regional offerings specify their own provider and region."""


HostedServiceAwsObjectStorage = TypedDict("HostedServiceAwsObjectStorage", {
    "aws.objectStorage": "ObjectStorage",
})
"""Amazon S3 for app object storage. Provisioning is unavailable."""


HostedServiceAwsRds = TypedDict("HostedServiceAwsRds", {
    "aws.rds": "AwsRds",
})


HostedServiceAzureFlexibleServer = TypedDict("HostedServiceAzureFlexibleServer", {
    "azure.flexibleServer": "AzureFlexibleServer",
})


HostedServiceCloudflareObjectStorage = TypedDict("HostedServiceCloudflareObjectStorage", {
    "cloudflare.objectStorage": "HostedServiceCloudflareObjectStorageFields",
})
"""Cloudflare R2 for app object storage. Provisioning is unavailable."""


class HostedServiceCloudflareObjectStorageFields(TypedDict):
    pass


HostedServiceDigitaloceanPostgres = TypedDict("HostedServiceDigitaloceanPostgres", {
    "digitalocean.postgres": "DigitaloceanPostgres",
})


HostedServiceDigitaloceanSpaces = TypedDict("HostedServiceDigitaloceanSpaces", {
    "digitalocean.spaces": "ObjectStorage",
})
"""DigitalOcean Spaces for app object storage. Provisioning is unavailable."""


HostedServiceGoogleCloudSql = TypedDict("HostedServiceGoogleCloudSql", {
    "google.cloudSql": "GoogleCloudSql",
})


HostedServiceNeonPostgres = TypedDict("HostedServiceNeonPostgres", {
    "neon.postgres": "NeonPostgres",
})


type Hosting = HostingMachines | HostingProvider | HostingUnserved


class HostingMachines(TypedDict):
    machines: HostingMachinesFields


class HostingMachinesFields(TypedDict):
    engine: ServiceEngine | str
    on: list[str]


class HostingProvider(TypedDict):
    provider: HostingProviderFields


class HostingProviderFields(TypedDict):
    offering: HostedService
    major: int | None


class HostingUnserved(TypedDict):
    unserved: ServiceEngine | str


class HostingerOrder(TypedDict):
    """Purchase and set up a prepaid VPS in the selected data center."""

    price: str
    """The catalog price item ID including the selected currency and prepaid term."""
    template: int
    paymentMethod: NotRequired[int | None]
    postInstallScript: NotRequired[int | None]


class HostingerVps(TypedDict):
    """A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing."""

    plan: str
    """The billing catalog item ID of the VPS plan."""
    credential: NotRequired[str | None]
    """Credential variable prefix for Hostinger."""
    dataCenter: NotRequired[int | None]
    """The VPS data center ID. Omit it to discover every VPS data center the account can see. Required with `order`."""
    order: NotRequired[HostingerOrder | None]


class Identity(TypedDict):
    id: str
    immutable: str


class Image(TypedDict):
    architecture: str | None
    minimum_disk_bytes: int | None
    created_at: str | None


class ImageNeed(TypedDict):
    environment: Partition | None
    owner: str
    reason: ImageReason


class ImageObstacle(TypedDict):
    subject: str
    reason: ObstacleReason


type ImageReason = ImageReasonDefinition | str | ImageReasonArchive | ImageReasonRelease | ImageReasonPlan


class ImageReasonArchive(TypedDict):
    archive: ImageReasonArchiveFields


class ImageReasonArchiveFields(TypedDict):
    subject: str
    until: str


type ImageReasonDefinition = Literal["definition"]


class ImageReasonPlan(TypedDict):
    plan: ImageReasonPlanFields


class ImageReasonPlanFields(TypedDict):
    id: str
    saved: EvidenceAttestedHolder


class ImageReasonRelease(TypedDict):
    release: list[Consumer]


class ImageReport(TypedDict):
    backend: str
    applied: bool
    repositories: list[RepositoryReport]
    obstacles: list[ImageObstacle]


class ImagesInput(TypedDict, closed=True):
    apply: NotRequired[bool]


class Import(TypedDict):
    environment: str
    releases: list[Deployment]
    exported: dict[str, Export]


class ImportReport(TypedDict):
    fields: list[Property | str]
    access: NotRequired[Access | str | None]
    missing: NotRequired[MissingImport | None]
    object: NotRequired[str | None]
    paths: NotRequired[list[CallerPath]]


type IncusEndpoint = IncusEndpointUnix | IncusEndpointHttps


class IncusEndpointHttps(TypedDict):
    https: str


class IncusEndpointUnix(TypedDict):
    unix: str


class IncusLaunch(TypedDict):
    """Image and network of an Incus VM to create."""

    image: str
    """The image fingerprint or alias."""
    profiles: list[str]
    """Incus profiles. Omit to use those of the image, or `default`."""
    network: NotRequired[str | None]
    """An existing Incus network. Omit to use the network of the profiles."""
    remote: NotRequired[str | None]
    """Simple streams server that holds the image. Omit to use an image of the Incus server."""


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


type Indicator = IndicatorProbe | IndicatorRequests
"""Answers that an objective counts."""


class IndicatorProbe(TypedDict):
    """Checks of an endpoint, one in each interval. Any failure in an interval counts once."""

    probe: IndicatorProbeFields


class IndicatorProbeFields(TypedDict):
    endpoint: str
    """An HTTP, HTTPS, TCP, or TLS endpoint. TCP endpoints include the port."""
    every: str
    on: NotRequired[str | None]
    """Machine that runs this probe. Defaults to the machine that probes routes."""
    timeout: NotRequired[str | None]
    """Maximum time to wait for an answer. Defaults to the check interval."""


class IndicatorRequests(TypedDict):
    """Requests that visitors send to a process or container over its routes, counted by the proxy. An answer with status 500 or above is bad."""

    requests: IndicatorRequestsFields


class IndicatorRequestsFields(TypedDict):
    to: str
    within: NotRequired[str | None]
    """Time within which an answer is good, such as `300ms`. Omit to count failures alone."""


class Ingress(TypedDict):
    """Entrances that receive the requests for every route, and what holds for all of them."""

    entrances: IngressEntrances
    """Machines that answer the requests, each with all routes and certificates, and gateways of Kubernetes clusters. DNS records lead to every one of them. Several keep the routes up when one is lost. State a machine with `addresses` where others than its own lead to it."""
    certificates: NotRequired[Acme | None]
    """Account that orders the certificates of public routes, and of private routes in a zone at its provider. Omit to answer public routes over HTTP. The environment's own authority issues to all other private routes."""
    trustedProxies: NotRequired[list[IpNet]]
    """Address ranges of proxies and load balancers in front of the entrances. Apps get the address and scheme of a visitor from what these forward. The same headers from anybody else are dropped. Omit when visitors connect directly."""
    ttl: NotRequired[int | None]
    """Time to live for managed DNS records, in seconds. Amazon Route 53, Cloud DNS, Azure DNS and DigitalOcean need one."""


type IngressEntrances = IngressEntrancesShort | list[IngressEntrancesFullItem]
"""Machines that answer the requests, each with all routes and certificates, and gateways of Kubernetes clusters. DNS records lead to every one of them. Several keep the routes up when one is lost. State a machine with `addresses` where others than its own lead to it."""


type IngressEntrancesFullItem = str | Entrance | Gateway


type IngressEntrancesShort = str | Entrance | Gateway


class IngressRule(TypedDict):
    protocol: Protocol
    source: IpNet


class InitInput(TypedDict, closed=True):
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
    file: str
    excluded: list[str]
    backend: str
    apps: dict[str, str]
    skipped: dict[str, str]
    environment: str | None
    domain: str | None


type Input = InputKnown | InputPrivate | InputPending | InputNull | InputFailed | InputVaries


class InputFailed(TypedDict):
    type: Encoding | str
    declared: str
    state: Literal["failed"]
    reason: str
    content: NotRequired[str | None]
    sources: NotRequired[list[InputSource]]


class InputKnown(TypedDict):
    type: Encoding | str
    declared: str
    state: Literal["known"]
    content: NotRequired[str | None]
    sources: NotRequired[list[InputSource]]
    value: NotRequired[SettingValue | None]


class InputNull(TypedDict):
    type: Encoding | str
    declared: str
    state: Literal["null"]
    content: NotRequired[str | None]
    sources: NotRequired[list[InputSource]]


class InputPending(TypedDict):
    type: Encoding | str
    declared: str
    state: Literal["pending"]
    needs: dict[str, list[str]]
    content: NotRequired[str | None]
    sources: NotRequired[list[InputSource]]


class InputPrivate(TypedDict):
    type: Encoding | str
    declared: str
    state: Literal["private"]
    content: NotRequired[str | None]
    sources: NotRequired[list[InputSource]]


type InputSource = InputSourceOutput | InputSourceSecret


class InputSourceOutput(TypedDict):
    output: Output


class InputSourceSecret(TypedDict):
    secret: str


class InputVaries(TypedDict):
    type: Encoding | str
    declared: str
    state: Literal["varies"]
    content: NotRequired[str | None]
    sources: NotRequired[list[InputSource]]


class Inputs(TypedDict):
    files: NotRequired[dict[str, Input]]
    variables: NotRequired[dict[str, Input]]


class Inspection(TypedDict):
    backend: str
    environment: str
    holders: list[EvidenceAttestedHolder]
    state: StateRecord | None
    readers: NotRequired[str | None]


class Installation(TypedDict):
    machine: str | None
    scope: Scope | str
    supervisor: Manager | str
    unit: str
    status: NotRequired[ServiceStatus | None]


class Instance(TypedDict):
    """Named service instance. Assign resources to it with `serves` and select its machine with a placement rule."""

    service: ResourceKind | str
    """Resource category this instance serves, such as `postgres` or `bucket`."""
    id: str
    settings: dict[str, SettingValue]
    """Startup settings of the selected self-hosted engine. PostgreSQL settings replace environment values of the same name."""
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


type Instrument = Literal["counter", "up_down_counter", "gauge", "delta", "up_down_delta"]


class Interface(TypedDict):
    index: int
    name: str
    mtu: int | None
    state: LinkState | str
    addresses: list[Address]
    link: NotRequired[InterfaceLink | None]


class InterfaceActivity(TypedDict):
    receivedBytes: int
    receiveErrors: int
    sentBytes: int
    sendErrors: int


class InterfaceLink(TypedDict):
    kind: NotRequired[str | None]


class InternetAccess(TypedDict):
    operators: list[IngressRule]
    desired: list[IngressRule]
    ready: bool
    observed: Firewall


type Interruption = Literal["none", "queries", "connections", "service", "unknown"]


class Interval(TypedDict):
    low: float
    high: float


class Inventory(TypedDict):
    machines: Survey
    disks: InventoryDisksSurvey | None
    snapshots: InventorySnapshotsSurvey | None
    images: InventoryImagesSurvey | None
    addresses: InventoryAddressesSurvey | None


class InventoryAddressesSurvey(TypedDict):
    managed: list[str]
    resources: list[InventoryAddressesSurveyResourcesSurveyed]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]


class InventoryAddressesSurveyResourcesSurveyed(TypedDict):
    identity: Identity
    location: ObservationLocation
    ready: bool
    observed: AssetDetailsAddressAddress
    holder: SurveyedHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    failure: NotRequired[str | None]
    name: NotRequired[str | None]
    owner: NotRequired[Owner | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class InventoryDifference(TypedDict):
    object: InventoryObject
    expected: JsonValue
    actual: JsonValue


class InventoryDisksSurvey(TypedDict):
    managed: list[str]
    resources: list[InventoryDisksSurveyResourcesSurveyed]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]


class InventoryDisksSurveyResourcesSurveyed(TypedDict):
    identity: Identity
    location: ObservationLocation
    ready: bool
    observed: Disk
    holder: SurveyedHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    failure: NotRequired[str | None]
    name: NotRequired[str | None]
    owner: NotRequired[Owner | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class InventoryImagesSurvey(TypedDict):
    managed: list[str]
    resources: list[InventoryImagesSurveyResourcesSurveyed]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]


class InventoryImagesSurveyResourcesSurveyed(TypedDict):
    identity: Identity
    location: ObservationLocation
    ready: bool
    observed: Image
    holder: SurveyedHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    failure: NotRequired[str | None]
    name: NotRequired[str | None]
    owner: NotRequired[Owner | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class InventoryInput(TypedDict, closed=True):
    environment: str
    undeclared: NotRequired[bool]


type InventoryObject = InventoryObjectLargeObjects | InventoryObjectLocale | InventoryObjectSequence | InventoryObjectTable | InventoryObjectContents | InventoryObjectExtensionTable | InventoryObjectExtension | InventoryObjectMaterializedView | InventoryObjectSubscription


class InventoryObjectContents(TypedDict):
    kind: Literal["contents"]
    name: str


class InventoryObjectExtension(TypedDict):
    kind: Literal["extension"]
    name: str


class InventoryObjectExtensionTable(TypedDict):
    kind: Literal["extension-table"]
    name: str


class InventoryObjectLargeObjects(TypedDict):
    kind: Literal["large-objects"]


class InventoryObjectLocale(TypedDict):
    kind: Literal["locale"]
    name: str


class InventoryObjectMaterializedView(TypedDict):
    kind: Literal["materialized-view"]
    name: str


class InventoryObjectSequence(TypedDict):
    kind: Literal["sequence"]
    name: str


class InventoryObjectSubscription(TypedDict):
    kind: Literal["subscription"]
    name: str


class InventoryObjectTable(TypedDict):
    kind: Literal["table"]
    name: str


class InventorySnapshotsSurvey(TypedDict):
    managed: list[str]
    resources: list[InventorySnapshotsSurveyResourcesSurveyed]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]


class InventorySnapshotsSurveyResourcesSurveyed(TypedDict):
    identity: Identity
    location: ObservationLocation
    ready: bool
    observed: Snapshot
    holder: SurveyedHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    failure: NotRequired[str | None]
    name: NotRequired[str | None]
    owner: NotRequired[Owner | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


class IpForwarding(TypedDict):
    network: str
    enabled: bool
    marked: bool
    nextHops: list[NextHop]


type IpNet = str
"""An IPv4 or IPv6 address with prefix length"""


type Ipv6Access = Literal["internal", "external"]
"""Who can reach the IPv6 addresses of a subnet, where the firewall admits them."""


type JobStatus = JobStatusPending | JobStatusCompleted | JobStatusFailed | JobStatusCancelled


class JobStatusCancelled(TypedDict):
    cancelled: JobStatusCancelledFields


class JobStatusCancelledFields(TypedDict):
    at: str


class JobStatusCompleted(TypedDict):
    completed: JobStatusCompletedFields


class JobStatusCompletedFields(TypedDict):
    at: str


class JobStatusFailed(TypedDict):
    failed: JobStatusFailedFields


class JobStatusFailedFields(TypedDict):
    at: str
    cause: DeadLetterCause | str
    failure: NotRequired[str | None]


class JobStatusPending(TypedDict):
    pending: JobStatusPendingFields


class JobStatusPendingFields(TypedDict):
    leased: bool


class Join(TypedDict):
    parts: list[Expression]


class K3s(TypedDict):
    """K3s on machines of this environment. The engine installs its members, upgrades and replaces them one at a time and keeps the quorum of its control plane."""

    version: str
    """Release to run, such as `v1.37.4+k3s1`. Change it to upgrade, by one minor version at a time."""
    servers: list[str]
    """Machines of the control plane, each with a copy of the cluster's state. Three keep it available after losing one, five after losing two."""
    agents: list[str]
    """Machines that run workloads alone."""
    pods: str
    """IPv4 range of the pods, of which each member takes a `/24`. It overlaps no network that the members reach. A cluster keeps the range it started with."""
    services: str
    """IPv4 range of the services. It overlaps no network that the members reach. A cluster keeps the range it started with."""
    settings: dict[str, K3sSetting]
    """Further options of K3s for every member, by their names in its configuration file, such as `kube-apiserver-arg`. K3s checks their values when a member starts, and only logs a warning for a name it does not know. The engine refuses the options it sets itself. By default, `disable` leaves out Traefik and the load balancer of K3s."""


type K3sSetting = SettingValue | list[SettingValue]
"""Value of a K3s option, or a list for an option that repeats."""


class Keyspace(TypedDict):
    keys: int
    expires: int
    avg_ttl: int
    hashes_with_expiring_fields: int


class Kubernetes(TypedDict):
    """Cluster your team runs. The engine changes its own objects there and leaves nodes, add-ons and other workloads alone. Supply its kubeconfig as `ZIRBANA_CLUSTER_<NAME>_KUBECONFIG`."""

    egress: list[IpNet]
    """Source ranges of connections that leave the cluster. Databases and firewalls outside it admit these ranges. With a range of a declared network, its programs reach the machines there at private addresses."""
    context: NotRequired[str | None]
    """Context of the kubeconfig. Omit to use its current context."""


class Kv(TypedDict):
    """Durable key-value storage with isolated keys and pub/sub channels."""

    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    copies: NotRequired[Copies | None]
    """What a sanitized copy of these keys leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""


type Language = Literal["typescript", "python", "csharp", "rust"]


class Latency(TypedDict):
    requests: int
    failed: int
    unknown: int
    p50: LatencyP50Estimate | None
    p95: LatencyP50Estimate | None
    p99: LatencyP50Estimate | None


class LatencyP50Estimate(TypedDict):
    value: float
    low: float | None
    high: float | None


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


class LentObject(TypedDict):
    object: str
    consumer: str
    access: Access | str
    fields: list[Property | str]
    permit: Permit | str
    logins: list[LoginStage | str]
    programs: dict[str, ProgramUse]
    unusedSince: NotRequired[str | None]


class Lifecycle(TypedDict):
    """Readiness, liveness and shutdown settings for an application process or container."""

    stop: Stop
    """Shutdown signal and grace period."""
    drain: NotRequired[str | None]
    """Time that open connections, such as WebSockets, may go on after a copy gets no new requests and before it is told to stop. It ends early once none is left. Defaults to the grace period of `stop`."""
    live: NotRequired[Live | None]
    """Liveness probe. Its machine restarts the program after failures in a row, once its start is over. A probe that never passed restarts nothing. Ask the program alone. A probe that asks a database restarts the copies when the database is down, and belongs in `ready`. Local runs do not probe."""
    ready: NotRequired[Ready | None]
    """Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs."""
    reload: NotRequired[Reload | None]
    """How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`."""


type Lifetime = Literal["stable"] | LifetimeExpiring
"""When the engine removes a container."""


class LifetimeExpiring(TypedDict):
    """Remove once the time has passed."""

    expiring: LifetimeExpiringFields


class LifetimeExpiringFields(TypedDict):
    time: str
    """Lifetime before automatic removal."""
    renew: NotRequired[bool]
    """Start the time again at each new connection from outside the container's network. By default the time runs out regardless of use."""


class Limit(TypedDict):
    side: Side | str
    value: float
    held: Duration
    fresh_for: Duration


class Limits(TypedDict):
    """Resource limits for a native service."""

    cpus: NotRequired[int | None]
    """Maximum CPU allocation."""
    files: NotRequired[int | None]
    """Maximum open file descriptors."""
    memory: NotRequired[str | None]
    """Maximum memory usage."""


_Link = TypedDict("_Link", {
    "from": "Attachment",
})


class Link(_Link):
    carrier: Carrier
    to: Attachment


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


type Live = LiveHttp | LiveGrpc | LiveTcp | LiveExec
"""The workload is restarted once the probe has failed this many times in a row."""


class LiveExec(TypedDict):
    """Passes once a command exits with success."""

    exec: list[str]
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


class LiveHttp(TypedDict):
    """Passes once an HTTP request answers."""

    http: str
    every: NotRequired[str]
    """Time between two probes. Defaults to `10s`."""
    failures: NotRequired[int]
    """Failures in a row before the restart. Defaults to 3."""
    within: NotRequired[str]
    """Time one probe has to pass. Defaults to `2s`."""


class LiveTcp(TypedDict):
    """Passes once a port accepts a connection."""

    tcp: int
    every: NotRequired[str]
    """Time between two probes. Defaults to `10s`."""
    failures: NotRequired[int]
    """Failures in a row before the restart. Defaults to 3."""
    within: NotRequired[str]
    """Time one probe has to pass. Defaults to `2s`."""


type Liveness = LivenessNotify | Live


class LivenessNotify(TypedDict):
    """Longest time between two `WATCHDOG=1` messages of the daemon to systemd, which restarts it after a longer silence."""

    notify: str


class Local(TypedDict):
    """Development configuration for the computer running the engine."""

    selfHosted: list[SelfHostedService | str]
    """Overrides for default self-hosted service implementations on the development computer."""
    instances: list[Instance]
    """Named local service instances. Individual requests without an assignment get their own instance."""
    volumes: list[LocalVolumesVolume]
    """Named volumes held by the development computer's Docker engine."""
    docker: Docker
    """Docker startup and macOS Linux guest settings."""
    postgres: dict[str, SettingValue]
    """Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default."""
    overrides: list[Override]
    """Settings of one app that differ here, and the objects its requests are bound to."""
    containers: list[LocalContainersContainer]
    """Containers to run on the development computer."""
    daemons: list[LocalDaemonsDaemon]
    """Programs to run under the development computer's service manager."""
    secrets: NotRequired[SecretSource | None]
    """Source of application values on this computer. Omit to inherit the backend's application source."""


class LocalContainersContainer(TypedDict):
    """Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request."""

    id: str
    image: str
    """Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time."""
    env: dict[str, Expression]
    """Environment variables passed to the container."""
    lifetime: Lifetime
    """Container removal policy. Defaults to `stable`."""
    run: Run | str
    """Run continuously or create a fresh container on request."""
    keep: Lifecycle
    """Readiness and shutdown settings."""
    logs: Logs
    """Rotation policy for Docker's `json-file` logging driver."""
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
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    files: NotRequired[dict[str, LocalContainersContainerFilesValue]]
    """Files for the container, by absolute path. State the contents alone, or beside an owner and a mode."""
    keepRunning: NotRequired[bool]
    """Refuse a routed replacement that would have to stop the running container before its successor is ready."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    memory: NotRequired[str | None]
    """Memory requested and limited for this container. Omit for no limit."""
    mounts: NotRequired[dict[str, str]]
    """Named volumes by absolute path in the container."""
    on: NotRequired[None]
    """Assigned machine, populated by the placement plan."""
    port: NotRequired[int | None]
    """Listening port used by routes and readiness."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    timeout: NotRequired[str | None]
    """Time an on-demand container may run before it is stopped."""


type LocalContainersContainerFilesValue = Expression | ProgramFile


class LocalDaemonsDaemon(TypedDict):
    """Native service managed by launchd on macOS or systemd on Linux."""

    id: str
    command: list[str]
    """Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there."""
    binary: Binary
    """Executable source. Defaults to a program already installed on the host."""
    scope: Scope | str | None
    """Service manager scope. Defaults to the user scope locally and system scope in named environments."""
    env: dict[str, Expression]
    """Process environment. The default `PATH` is used unless overridden here."""
    limits: Limits
    """Resource limits for the daemon."""
    keep: LocalDaemonsDaemonKeepSupervision
    """Startup, restart, readiness, liveness and shutdown settings."""
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    after: NotRequired[list[str]]
    """Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    cwd: NotRequired[str | None]
    """Working directory. Defaults to the engine directory for the service's scope."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    files: NotRequired[dict[str, LocalDaemonsDaemonFilesValue]]
    """Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change."""
    logs: NotRequired[Logs | None]
    """File limits for launchd on macOS. Omit on Linux, where the journal controls retention."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    on: NotRequired[None]
    """Assigned machine, populated by the placement plan."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    schedule: NotRequired[Schedule | None]
    """Run the command to completion on a calendar instead of running as a continuous service."""
    timeout: NotRequired[str | None]
    """Time a scheduled command may run before it is stopped."""
    user: NotRequired[str | None]
    """Username for a system service. Defaults to `root`."""


type LocalDaemonsDaemonFilesValue = Expression | ProgramFile


class LocalDaemonsDaemonKeepSupervision(TypedDict):
    """Startup, restart, readiness, liveness and shutdown settings for a daemon."""

    start: Start | str | None
    """Start automatically at login for user daemons and at boot for system daemons."""
    restart: Restart | str | None
    """Restart policy after exit. Daemons restart after failure by default."""
    attempts: Attempts
    """Maximum number of start attempts. Unlimited by default."""
    stop: Stop
    """Shutdown signal and grace period."""
    live: NotRequired[Liveness | None]
    """How its machine tells that the daemon hangs, and restarts it: a probe that has passed before, or the time after which systemd misses its notification. Ask the program alone, as a probe that asks a database restarts the daemon when the database is down. Local runs do not probe."""
    ready: NotRequired[Readiness | None]
    """Readiness probe. A daemon is ready at startup by default."""
    reload: NotRequired[ServiceReload | None]
    """How the daemon takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. `notify` needs `ready` to be `notify` as well."""


type LocalStorage = Literal["none", "temporary", "data"]


class LocalValue(TypedDict):
    value: Expression
    """Value in named environments."""
    local: Expression
    """Value on the development computer."""


class LocalVolumesVolume(TypedDict):
    """Named storage that outlives the workloads mounting it."""

    id: str
    access: VolumeAccess
    """Machines that can mount the volume at one time. Defaults to `single-machine`. On machines, the other choices need a shared filesystem as `storage`."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    mode: NotRequired[str | None]
    """Permissions of the volume's root directory. They are set when the directory is created and when you change them. What programs change stays."""
    on: NotRequired[None]
    owner: NotRequired[str | None]
    """Owner of the volume's root directory in numbers, as `user` or `user:group`. It is set when the directory is created and when you change it. What programs change stays."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    size: NotRequired[str | None]
    """Space for everything the volume holds: all versions it keeps, and a restore beside the present data. A cluster requests it for the volume's claim, and grows it when you raise it. Docker sets no limit on a machine. Leave it out beside `storage`."""
    storage: NotRequired[VolumeStorage | None]
    """Disk or shared filesystem that holds the volume. Omit to keep it where its programs run: in Docker on their machine, or in the default storage of their cluster."""


type Location = LocationRegion | LocationZone | LocationDataCenter | LocationProject


class LocationDataCenter(TypedDict):
    id: str
    availability: Availability | str
    kind: Literal["data-center"]
    country: str | None


class LocationProject(TypedDict):
    id: str
    availability: Availability | str
    kind: Literal["project"]


class LocationRegion(TypedDict):
    id: str
    availability: Availability | str
    kind: Literal["region"]


class LocationZone(TypedDict):
    id: str
    availability: Availability | str
    kind: Literal["zone"]
    region: str | None


class LockActivity(TypedDict):
    waits: int
    wait_duration: float
    fastpath_exceeded: int
    reset: str | None


class LockWait(TypedDict):
    duration: float
    blockers: int
    has_prepared_blocker: bool
    blocker: Session | None


type LogSeverity = Literal["trace", "debug", "info", "warn", "error", "fatal"]


type LoginStage = Literal["waiting", "issued", "ending"]


class Logs(TypedDict):
    """Log file limits for a Docker container or a launchd job."""

    maxSize: str
    """Log size before rotation. Defaults to 50 MB."""
    maxFiles: int
    """Maximum number of files including the active log. By default only the active log remains."""


class LogsInput(TypedDict, closed=True):
    name: str
    environment: NotRequired[str]
    since: NotRequired[str | None]
    tail: NotRequired[int | None]
    """Show only the last lines of each container, or every line with null"""
    timestamps: NotRequired[bool]
    until: NotRequired[str | None]


type LostCommits = LostCommitsNothing | str | LostCommitsExactly | LostCommitsAtLeast


class LostCommitsAtLeast(TypedDict):
    atLeast: LostCommitsAtLeastFields


class LostCommitsAtLeastFields(TypedDict):
    bytes: int
    until: str
    at: str


class LostCommitsExactly(TypedDict):
    exactly: LostCommitsExactlyFields


class LostCommitsExactlyFields(TypedDict):
    bytes: int
    until: str


type LostCommitsNothing = Literal["nothing"]


class Machine(TypedDict):
    capacity: str
    requested: Demand
    observed: Offering | None
    catalog_error: NotRequired[str | None]
    host: NotRequired[HostFacts | None]
    provision: NotRequired[Provision | str | None]
    server: NotRequired[Observation | None]
    services: NotRequired[dict[str, MachineServicesService]]


class MachineApplied(TypedDict):
    host: str
    services: list[PublishedService]
    processes: list[Launch]


class MachineConnection(TypedDict):
    """SSH authentication, host verification, and connection settings."""

    timeout: str
    """Timeout for connecting and authenticating. Defaults to 30 seconds."""
    keepalive: str
    """Interval of inactivity before sending an SSH keepalive. Defaults to 15 seconds."""
    unanswered: int
    """Consecutive unanswered keepalives before disconnecting. Defaults to 3."""
    algorithms: SshAlgorithms
    """SSH algorithm preferences, ordered from most preferred to least preferred."""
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


class MachineDisk(TypedDict):
    id: str | None
    interface: str | None
    retention: DiskRetention | str
    boot: bool


class MachineDrainInput(TypedDict, closed=True):
    environment: str
    machine: str
    off: NotRequired[bool]


class MachineFenceInput(TypedDict, closed=True):
    environment: str
    machine: str
    off: NotRequired[bool]


_MachineImage = TypedDict("_MachineImage", {
    "from": "NotRequired[str | None]",
})


class MachineImage(_MachineImage):
    image: str


class MachinePool(TypedDict):
    """Machines that the engine orders while the others lack room, and retires once the work fits without them. Members are named after the pool, such as `machine:burst-1`."""

    id: str
    capacity: EnvironmentMachinesMachineCapacity
    """Server that each member is, with its `launch` or `order`."""
    max: int
    """Most members at one time."""
    min: int
    """Members to keep while the work fits without them. Defaults to none."""
    stabilization: str
    """Time for which the work has to fit without a member before it leaves. Defaults to 10 minutes."""
    connection: MachineConnection
    """SSH login, authentication, host verification, routing, and connection settings of each member."""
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


class MachineReplaceInput(TypedDict, closed=True):
    environment: str
    machine: str
    abandon: NotRequired[list[str]]
    apply: NotRequired[bool]


class MachineReport(TypedDict):
    environment: str
    machines: dict[str, MachineReportMachinesMachineStatus]


type MachineReportMachinesMachineStatus = MachineReportMachinesMachineStatusAbsent | MachineReportMachinesMachineStatusOrdered | MachineReportMachinesMachineStatusActive | MachineReportMachinesMachineStatusCordoned | MachineReportMachinesMachineStatusOff | MachineReportMachinesMachineStatusLost


class MachineReportMachinesMachineStatusAbsent(TypedDict):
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


class MachineReportMachinesMachineStatusActive(TypedDict):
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


class MachineReportMachinesMachineStatusCordoned(TypedDict):
    requiresAction: bool
    missesController: bool
    state: Literal["cordoned"]
    cause: MachineReportMachinesMachineStatusCordonedCause | str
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


type MachineReportMachinesMachineStatusCordonedCause = Literal[
    "drain",
    "replacement",
    "resize",
    "retirement",
    "return",
    "update",
]


class MachineReportMachinesMachineStatusLost(TypedDict):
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


class MachineReportMachinesMachineStatusOff(TypedDict):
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


class MachineReportMachinesMachineStatusOrdered(TypedDict):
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


class MachineReturnInput(TypedDict, closed=True):
    environment: str
    machine: str


class MachineSample(TypedDict):
    host: MachineSampleHostReading
    readings: list[MachineSampleHostReading]


class MachineSampleHostReading(TypedDict):
    namespace: str | None
    environment: str | None
    service: str | None
    observed: str
    source: str
    attributes: NotRequired[list[JsonValue]]
    checkout: NotRequired[str | None]
    container: NotRequired[str | None]
    deployment: NotRequired[str | None]
    failure: NotRequired[str | None]
    host: NotRequired[str | None]
    instance: NotRequired[str | None]
    process: NotRequired[str | None]
    sample: NotRequired[Sample | None]
    session: NotRequired[str | None]
    version: NotRequired[str | None]


class MachineServicesService(TypedDict):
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


type MachineStatus = MachineStatusMoved | MachineStatusEnrolled | MachineStatusUnread | MachineStatusReported


class MachineStatusEnrolled(TypedDict):
    state: Literal["enrolled"]
    requested: MachineStatusEnrolledRequestedRequest | None


type MachineStatusEnrolledRequestedRequest = MachineStatusEnrolledRequestedRequestFulfilled | MachineStatusEnrolledRequestedRequestOpen | MachineStatusEnrolledRequestedRequestWithheld


class MachineStatusEnrolledRequestedRequestFulfilled(TypedDict):
    state: Literal["fulfilled"]


class MachineStatusEnrolledRequestedRequestOpen(TypedDict):
    state: Literal["open"]
    version: str


class MachineStatusEnrolledRequestedRequestWithheld(TypedDict):
    state: Literal["withheld"]
    reason: str


class MachineStatusInput(TypedDict, closed=True):
    environment: str


class MachineStatusMoved(TypedDict):
    state: Literal["moved"]


class MachineStatusReported(TypedDict):
    state: Literal["reported"]
    active: bool
    version: str
    requested: MachineStatusEnrolledRequestedRequest | None
    lastSeen: str
    refused: RefusedEngine | None
    failures: list[FailingDuty]


class MachineStatusUnread(TypedDict):
    state: Literal["unread"]
    requested: MachineStatusEnrolledRequestedRequest | None


class MaintainInput(TypedDict, closed=True):
    environment: str


class Maintenance(TypedDict):
    """Repeating window in which one enrolled machine at a time receives security updates, Docker updates and any reboot they require."""

    opens: str
    """Five-field cron expression in UTC, or with an IANA zone appended in brackets, such as `0 2 * * SUN [Europe/Vienna]`."""
    within: str
    """How long the window stays open. Work already dispatched finishes before another host starts."""


class MaintenanceReport(TypedDict):
    environment: str
    window: Window | None
    hosts: dict[str, HostUpdate]
    pending: str | None
    deferred: dict[str, str]


type Manager = Literal["launchd", "systemd"]


type Measure = Literal["item", "gibibyte", "gigabyte"]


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


class Member(TypedDict):
    role: MemberRole | str
    because: list[MemberBecauseReason]


type MemberBecauseReason = MemberBecauseReasonName | str | PlacementConflictStrandedStrandedLink


type MemberBecauseReasonName = Literal["chosen", "absent", "retained"]


class MemberDuty(TypedDict):
    settings: str
    engine: str


type MemberRole = Literal["included", "required", "affected"]


class MemberStatus(TypedDict):
    votes: bool
    release: NotRequired[str | None]


class Memory(TypedDict):
    totalBytes: int
    availableBytes: int | None
    swap: NotRequired[Swap | None]


type Mesh = MeshTailscaleTailnet | MeshNetbirdNetwork | MeshWireguardNetwork
"""Encrypted network that connects the machines of an environment across suppliers."""


MeshNetbirdNetwork = TypedDict("MeshNetbirdNetwork", {
    "netbird.network": "MeshNetbirdNetworkFields",
})
"""NetBird network, hosted or on your own server."""


class MeshNetbirdNetworkFields(TypedDict):
    endpoint: str
    """Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract."""
    credential: NotRequired[str | None]
    groups: NotRequired[list[str]]
    """Names of the groups that machines join. Policies of the network admit these groups."""


MeshTailscaleTailnet = TypedDict("MeshTailscaleTailnet", {
    "tailscale.tailnet": "MeshTailscaleTailnetFields",
})
"""Tailscale network, reached with the account that owns it."""


class MeshTailscaleTailnetFields(TypedDict):
    tailnet: str
    credential: NotRequired[str | None]
    tags: NotRequired[list[str]]
    """Tags with which machines join. The policy file of the tailnet has to name an owner for each. Without a tag, a machine belongs to the user of the credential, and its login expires."""


MeshWireguardNetwork = TypedDict("MeshWireguardNetwork", {
    "wireguard.network": "MeshWireguardNetworkFields",
})
"""WireGuard network between the machines themselves, without an account. Each machine makes its private key and keeps it."""


class MeshWireguardNetworkFields(TypedDict):
    port: int
    """UDP port at which machines reach each other. `apply` opens it in the networks it creates, and on machines with `upkeep.firewall` for the others alone."""
    mtu: int
    """Largest packet inside the network in bytes. The default passes every usual path. State `1420` where all machines reach each other with packets of 1500 bytes, and up to `8921` in a network with jumbo frames."""
    range: NotRequired[str | None]
    """Private IPv4 range that numbers the machines, such as `10.77.0.0/24`. By default, the engine picks one that no machine and no declared network uses, and keeps it."""
    relay: NotRequired[str | None]
    """Machine that forwards between two others when neither has an address that the other reaches. It can read what it forwards."""


type MessageBinding = MessageBindingQueue | MessageBindingStream | MessageBindingForwarded


class MessageBindingForwarded(TypedDict):
    name: str
    native: str
    forwarded: str


class MessageBindingQueue(TypedDict):
    name: str
    native: str
    queue: MessageBindingQueueFields


class MessageBindingQueueFields(TypedDict):
    retention: str
    senders: dict[str, DirectSender]


class MessageBindingStream(TypedDict):
    name: str
    native: str
    stream: MessageBindingStreamFields


class MessageBindingStreamFields(TypedDict):
    retention: str
    partition: int | None
    size: str | None


class MetricsCollection(TypedDict):
    namespace: str
    environment: str
    machines: dict[str, MachineSample]
    prometheus: list[MachineSampleHostReading]


class MetricsInput(TypedDict, closed=True):
    environment: NotRequired[str]
    history: NotRequired[str | None]
    otlp: NotRequired[bool]
    retain: NotRequired[bool]


type MissedTimes = Literal["newest", "all", "skip"]


type MissingArchive = Literal["destination", "schedule"]


class MissingImport(TypedDict):
    contract: str
    reason: Absence


class Monitoring(TypedDict):
    """Unattended alert policy and placement."""

    disabled: list[DefaultAlert | str]
    """Default rules to disable. A metric alert can also replace a default rule by name."""
    heartbeat: NotRequired[Heartbeat | None]
    """Ping an external uptime receiver after a successful evaluation."""
    keep: NotRequired[str | None]
    """Time to keep recovered alerts and their evidence. Omit for 90 days."""
    probeFrom: NotRequired[str | None]
    """Machine that probes routes and objectives from outside their entrances. Omit to use the first shared store that is no entrance and answers, or the first other machine in name order."""
    rehearsals: NotRequired[Rehearsals | None]
    """Restore scheduled copies into disposable instances, and with `continuous` replay each PostgreSQL server to its newest instant beside it. Reports stale rehearsals."""


class MountPoint(TypedDict):
    replica: Replica
    path: str


class MountStatus(TypedDict):
    filesystem: str
    server: str
    encryption: str
    isMounted: bool
    address: NotRequired[str | None]


type Mounts = MountsSingle | MountsSeveral | MountsVersions


class MountsSeveral(TypedDict):
    several: MountsSeveralFields


class MountsSeveralFields(TypedDict):
    folder: str
    targets: list[str]


class MountsSingle(TypedDict):
    single: MountsSingleFields


class MountsSingleFields(TypedDict):
    folder: str
    target: str | None


class MountsVersions(TypedDict):
    versions: MountsVersionsFields


class MountsVersionsFields(TypedDict):
    targets: list[str]
    published: MountsVersionsFieldsPublished | None


class MountsVersionsFieldsPublished(TypedDict):
    version: str
    folder: str


class Move(TypedDict):
    id: str
    to: str
    since: str
    former: NamedVolume | None
    ended: str | None


type MoveStage = Literal["reserved", "closing", "frozen", "copied"]


type NamedStorage = NamedStorageMachine | NamedStorageCluster | NamedStorageDisk | NamedStorageShared


class NamedStorageCluster(TypedDict):
    cluster: NamedStorageClusterFields


class NamedStorageClusterFields(TypedDict):
    cluster: str
    uid: str


class NamedStorageDisk(TypedDict):
    disk: NamedStorageDiskFields


class NamedStorageDiskFields(TypedDict):
    disk: str
    directory: str
    folder: str
    machine: str


class NamedStorageMachine(TypedDict):
    machine: NamedStorageMachineFields


class NamedStorageMachineFields(TypedDict):
    machine: str | None
    created: str


class NamedStorageShared(TypedDict):
    shared: NamedStorageSharedFields


class NamedStorageSharedFields(TypedDict):
    filesystem: str
    directory: str
    mounts: Mounts


class NamedVolume(TypedDict):
    volume: str
    archive: str | None
    storage: NamedStorage


class Nat(TypedDict):
    """Gateway through which machines without a public address reach the internet."""

    addresses: list[str]
    """Allocated, unassigned public IPv4 addresses of the provider account. DigitalOcean takes one, Azure up to 16. Omit to let the provider choose."""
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
    uplink: NotRequired[IpNet | None]
    """Range of another subnet that holds the AWS gateway and has its own way to the internet. State it for a subnet in a constrained Availability Zone, where AWS supports no gateway."""


class NatGateway(TypedDict):
    state: State | str
    size: int | None
    placements: list[Placement]
    uplink: str | None
    addresses: list[str]
    timeouts: TimeoutSeconds


class NativeScope(TypedDict):
    provider: str
    location: ObservationLocation


type Need = NeedName | str | NeedUntil | NeedHeld | NeedReserved | NeedReleased


class NeedHeld(TypedDict):
    held: Hold


type NeedName = Literal["recent", "requested", "proven"]


class NeedReleased(TypedDict):
    released: NeedReleasedFields


class NeedReleasedFields(TypedDict):
    request: str


class NeedReserved(TypedDict):
    reserved: NeedReservedFields


class NeedReservedFields(TypedDict):
    request: str


class NeedUntil(TypedDict):
    until: str


class NeededImage(TypedDict):
    image: str
    isAbsent: bool
    needs: list[ImageNeed]


class NeonAutoscaling(TypedDict):
    """Smallest and largest compute of a Neon server."""

    min: float
    max: float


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


type NeonSuspendTimeout = NeonSuspendTimeoutNever | str | str
"""Time such as `5m`, or `never` for compute that always runs."""


type NeonSuspendTimeoutNever = Literal["never"]


class Network(TypedDict):
    observed: list[list[ResourceKey | NetworkObservedItem2Observation]]
    changes: list[list[ResourceKey | Action | str]]
    guarded: NotRequired[dict[str, list[str]]]
    internetAccess: NotRequired[InternetAccess | None]


class NetworkInterface(TypedDict):
    id: str
    primary: bool


class NetworkObservedItem2Observation(TypedDict):
    identity: Identity
    location: ObservationLocation
    ready: bool
    observed: NetworkObservedItem2ObservationObservedResource
    failure: NotRequired[str | None]
    name: NotRequired[str | None]
    owner: NotRequired[Owner | None]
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
    prefixes: list[IpNet]
    account: str | None
    region: str | None
    default: bool


class NetworkObservedItem2ObservationObservedResourcePeering(TypedDict):
    peering: Peering


class NetworkObservedItem2ObservationObservedResourceRouteTable(TypedDict):
    routeTable: RouteTable


class NetworkObservedItem2ObservationObservedResourceSubnet(TypedDict):
    subnet: NetworkObservedItem2ObservationObservedResourceSubnetSubnet


class NetworkObservedItem2ObservationObservedResourceSubnetSubnet(TypedDict):
    network: str
    prefixes: list[IpNet]
    ipv6: NetworkObservedItem2ObservationObservedResourceSubnetSubnetIpv6Ipv6Access | str | None
    location: str | None
    default: bool


type NetworkObservedItem2ObservationObservedResourceSubnetSubnetIpv6Ipv6Access = Literal["internal", "external"]


type NetworkProvider = NetworkProviderAwsVpc | NetworkProviderAzureVirtualNetwork | NetworkProviderDigitaloceanVpc | NetworkProviderGoogleVpc
"""Cloud provider, account, and location of the private network."""


NetworkProviderAwsVpc = TypedDict("NetworkProviderAwsVpc", {
    "aws.vpc": "NetworkProviderAwsVpcFields",
})
"""Amazon VPC in one region."""


class NetworkProviderAwsVpcFields(TypedDict):
    region: str
    credential: NotRequired[str | None]


NetworkProviderAzureVirtualNetwork = TypedDict("NetworkProviderAzureVirtualNetwork", {
    "azure.virtualNetwork": "NetworkProviderAzureVirtualNetworkFields",
})
"""Azure virtual network in one region of a resource group."""


class NetworkProviderAzureVirtualNetworkFields(TypedDict):
    subscription: str
    resourceGroup: str
    region: str
    credential: NotRequired[str | None]


NetworkProviderDigitaloceanVpc = TypedDict("NetworkProviderDigitaloceanVpc", {
    "digitalocean.vpc": "NetworkProviderDigitaloceanVpcFields",
})
"""DigitalOcean VPC network in one region."""


class NetworkProviderDigitaloceanVpcFields(TypedDict):
    region: str
    credential: NotRequired[str | None]


NetworkProviderGoogleVpc = TypedDict("NetworkProviderGoogleVpc", {
    "google.vpc": "NetworkProviderGoogleVpcFields",
})
"""Google Cloud VPC network of a project. Each of its subnets states a region."""


class NetworkProviderGoogleVpcFields(TypedDict):
    project: str
    credential: NotRequired[str | None]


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


class NextServer(TypedDict):
    id: NotRequired[str | None]


class NodePackage(TypedDict):
    """Build settings for a Node package."""

    path: str
    """Path of the project relative to the repository root."""
    cache: list[str]
    """Cache directories relative to the repository root, preserved between builds."""
    env: dict[str, Expression]
    """Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`."""
    secrets: dict[str, Expression]
    """Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable."""
    includeWorkspaceRoot: bool
    """Install the dependencies of a pnpm workspace's root too, for a build that runs tools declared there. npm, Yarn and Bun always install them."""
    build: NotRequired[list[str] | None]
    """Custom build command run after installing dependencies. Replaces the default build command."""
    images: NotRequired[BuildImages | None]
    """Builder and runtime base images pinned by digest. The builder provides the project's tools."""
    inputs: NotRequired[list[str] | None]
    """Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again."""
    packages: NotRequired[SystemPackages | None]
    """Debian packages installed in the builder or runtime image."""


type Note = NoteClosedSsh | NoteEmptiedDisk | NoteRestartedProgram | NoteResizedMachine | NoteOrderedBuilder | NoteUnreadPrice | NoteUnreadQuota | NoteUnlistedQuota | NoteVaryingQuota | NoteRemainingBackups | NoteAwaitedVersion | NoteDueMove | NoteUnfinishedPlacement | NoteUnplacedCopies | NoteUnknownSites | NoteSharedQuorum | NoteDatabaseMembers | NoteAttendedFailover | NoteWithoutController | NoteUnsavedImages | NoteScheduled | NoteClusterFindings | NoteMeshPrerequisites | NoteClosedPort | NoteRelayedTraffic | NoteWiderRules | NoteExternalPolicy | NoteOverlappingRange | NoteUnencryptedPath | NoteUnencryptedMount | NoteOpenMountTarget | NoteUnencryptedImport | NoteUnreadEntrance | NoteDelegatedName | NoteUnmanagedName | NoteCertificateRenewals | NoteUnreadTraffic | NoteUnroutedBucket | NoteMissingBucket | NoteUnusedVolume | NoteKeptSchema | NoteWidenedSchema | NoteWithoutData | NoteUndeliveredMessages | NoteAdmission | NoteUnarchived | NoteExcludedData | NoteWithoutRetention | NoteLeftStore | NoteSharedArchives | NoteUnreadGrants | NoteRevokedGrant | NoteSharedPooler | NoteSharedServer | NoteYieldingUse | NoteReadOnlyTask | NoteLeftOutSeed | NotePartitionsByApply


class NoteAdmission(TypedDict):
    kind: Literal["admission"]
    server: str
    admission: ServerAdmission


class NoteAttendedFailover(TypedDict):
    kind: Literal["attendedFailover"]
    server: str
    machines: list[str]


class NoteAwaitedVersion(TypedDict):
    kind: Literal["awaitedVersion"]
    volume: str
    programs: list[str]


class NoteCertificateRenewals(TypedDict):
    kind: Literal["certificateRenewals"]
    certificates: dict[str, RenewalWindow]
    isAttended: bool


class NoteClosedPort(TypedDict):
    kind: Literal["closedPort"]
    machine: str
    port: int
    callers: list[str]
    manager: str | None


class NoteClosedSsh(TypedDict):
    kind: Literal["closedSsh"]


class NoteClusterFindings(TypedDict):
    kind: Literal["clusterFindings"]
    subject: str
    cluster: str
    findings: list[str]


class NoteDatabaseMembers(TypedDict):
    kind: Literal["databaseMembers"]
    server: str
    members: list[DatabaseMember]
    synchronous: int


class NoteDelegatedName(TypedDict):
    kind: Literal["delegatedName"]
    hostname: str
    records: list[Alias]


_NoteDueMove = TypedDict("_NoteDueMove", {
    "from": "str",
})


class NoteDueMove(_NoteDueMove):
    kind: Literal["dueMove"]
    volume: str
    to: str


class NoteEmptiedDisk(TypedDict):
    kind: Literal["emptiedDisk"]
    machine: str


class NoteExcludedData(TypedDict):
    kind: Literal["excludedData"]
    data: Exclusion


class NoteExternalPolicy(TypedDict):
    kind: Literal["externalPolicy"]
    mesh: str
    link: str | None
    additions: str


class NoteKeptSchema(TypedDict):
    kind: Literal["keptSchema"]
    database: str
    fields: list[str]


class NoteLeftOutSeed(TypedDict):
    kind: Literal["leftOutSeed"]
    task: str
    endpoint: str


class NoteLeftStore(TypedDict):
    kind: Literal["leftStore"]
    store: str
    prefix: str


class NoteMeshPrerequisites(TypedDict):
    kind: Literal["meshPrerequisites"]
    mesh: str
    needs: list[str]


class NoteMissingBucket(TypedDict):
    kind: Literal["missingBucket"]
    bucket: str
    name: str


class NoteOpenMountTarget(TypedDict):
    kind: Literal["openMountTarget"]
    target: str
    network: str


class NoteOrderedBuilder(TypedDict):
    kind: Literal["orderedBuilder"]
    pool: str
    apps: list[str]


class NoteOverlappingRange(TypedDict):
    kind: Literal["overlappingRange"]
    mesh: str
    cluster: str
    range: str


class NotePartitionsByApply(TypedDict):
    kind: Literal["partitionsByApply"]
    endpoint: str
    tables: list[str]


class NoteReadOnlyTask(TypedDict):
    kind: Literal["readOnlyTask"]
    task: str
    endpoint: str


class NoteRelayedTraffic(TypedDict):
    kind: Literal["relayedTraffic"]
    relay: str
    pairs: list[list[str]]


class NoteRemainingBackups(TypedDict):
    kind: Literal["remainingBackups"]
    filesystem: str


class NoteResizedMachine(TypedDict):
    kind: Literal["resizedMachine"]
    machine: str
    follows: str | None
    alone: list[str]


class NoteRestartedProgram(TypedDict):
    kind: Literal["restartedProgram"]
    machine: str
    restart: str


class NoteRevokedGrant(TypedDict):
    kind: Literal["revokedGrant"]
    object: str
    consumers: list[str]


class NoteScheduled(TypedDict):
    kind: Literal["scheduled"]
    process: str
    cluster: str
    guarantees: list[Guarantee | str]


class NoteSharedArchives(TypedDict):
    kind: Literal["sharedArchives"]
    machine: str
    domain: str
    data: list[str]


class NoteSharedPooler(TypedDict):
    kind: Literal["sharedPooler"]
    database: str
    consumers: list[str]


class NoteSharedQuorum(TypedDict):
    kind: Literal["sharedQuorum"]
    cluster: str
    domain: str
    servers: int
    of: int


class NoteSharedServer(TypedDict):
    kind: Literal["sharedServer"]
    server: str
    environments: list[str]


class NoteUnarchived(TypedDict):
    kind: Literal["unarchived"]
    data: Selector
    archive: MissingArchive | str


class NoteUndeliveredMessages(TypedDict):
    kind: Literal["undeliveredMessages"]
    sender: Database
    receiver: Database
    reason: str


_NoteUnencryptedImport = TypedDict("_NoteUnencryptedImport", {
    "from": "str",
})


class NoteUnencryptedImport(_NoteUnencryptedImport):
    kind: Literal["unencryptedImport"]
    contract: str
    remedy: Remedy


class NoteUnencryptedMount(TypedDict):
    kind: Literal["unencryptedMount"]
    filesystem: str
    machines: list[str]


_NoteUnencryptedPath = TypedDict("_NoteUnencryptedPath", {
    "from": "str",
})


class NoteUnencryptedPath(_NoteUnencryptedPath):
    kind: Literal["unencryptedPath"]
    to: str
    servers: list[str]
    remedy: Remedy


class NoteUnfinishedPlacement(TypedDict):
    kind: Literal["unfinishedPlacement"]


class NoteUnknownSites(TypedDict):
    kind: Literal["unknownSites"]
    machines: list[str]
    workloads: list[str]


class NoteUnlistedQuota(TypedDict):
    kind: Literal["unlistedQuota"]
    order: str


class NoteUnmanagedName(TypedDict):
    kind: Literal["unmanagedName"]
    hostname: str
    addresses: list[str]


class NoteUnplacedCopies(TypedDict):
    kind: Literal["unplacedCopies"]
    process: str
    placed: int
    desired: int
    limits: list[str]


class NoteUnreadEntrance(TypedDict):
    kind: Literal["unreadEntrance"]
    entrance: str


class NoteUnreadGrants(TypedDict):
    kind: Literal["unreadGrants"]
    reason: str


class NoteUnreadPrice(TypedDict):
    kind: Literal["unreadPrice"]
    disk: str
    reason: str


class NoteUnreadQuota(TypedDict):
    kind: Literal["unreadQuota"]
    order: str
    reason: str


class NoteUnreadTraffic(TypedDict):
    kind: Literal["unreadTraffic"]
    app: str
    reason: str


class NoteUnroutedBucket(TypedDict):
    kind: Literal["unroutedBucket"]
    bucket: str
    machine: str


class NoteUnsavedImages(TypedDict):
    kind: Literal["unsavedImages"]
    machine: str
    apps: list[str]


class NoteUnusedVolume(TypedDict):
    kind: Literal["unusedVolume"]
    name: str
    content: str


class NoteVaryingQuota(TypedDict):
    kind: Literal["varyingQuota"]
    scope: str
    name: str
    remaining: int


class NoteWidenedSchema(TypedDict):
    kind: Literal["widenedSchema"]
    app: str
    database: str
    objects: list[str]


class NoteWiderRules(TypedDict):
    kind: Literal["widerRules"]
    mesh: str
    rules: list[str]


class NoteWithoutController(TypedDict):
    kind: Literal["withoutController"]
    work: list[Unattended | str]


class NoteWithoutData(TypedDict):
    kind: Literal["withoutData"]
    owner: str
    environment: str


class NoteWithoutRetention(TypedDict):
    kind: Literal["withoutRetention"]


class NoteYieldingUse(TypedDict):
    kind: Literal["yieldingUse"]
    object: str
    users: list[str]


class Notice(TypedDict):
    severity: Severity | str
    through: str
    evidence: JsonValue


class ObjectDifference(TypedDict):
    object: str
    archive: JsonValue
    current: JsonValue


class ObjectLockSettings(TypedDict):
    enabled: bool
    mode: str | None
    days: int | None
    years: int | None
    eventHoldDays: int | None
    eventHoldYears: int | None


type ObjectProperty = Literal[
    "contentType",
    "contentEncoding",
    "contentDisposition",
    "contentLanguage",
    "cacheControl",
    "expires",
    "websiteRedirect",
    "userMetadata",
    "tags",
    "versionId",
    "lastModified",
    "retention",
    "legalHold",
    "eventHold",
]


class ObjectReference(TypedDict):
    kind: str
    identity: Identity
    account: NotRequired[str | None]
    owner: NotRequired[str | None]
    scope: NotRequired[NativeScope | None]


class ObjectStorage(TypedDict):
    """Regional hosted object storage configuration for app buckets."""

    region: str
    """Provider region for the bucket."""
    credential: NotRequired[str | None]
    """Credential variable prefix for the provider account."""


class Objective(TypedDict):
    """Share of answers that has to be good, with error budget thresholds."""

    name: str
    of: Indicator
    """Answers it counts: those of a probe, or those to the requests of visitors."""
    target: float
    """Expected fraction of good answers over the window, such as 0.999."""
    window: str
    alerts: list[BurnRate]


class ObjectiveReport(TypedDict):
    probe: ProbeIdentity
    objective: ServiceLevelObjective
    through: str
    measured: ObjectiveReportMeasuredAvailability
    availability: float | None
    state: AlertState | str
    budget_consumed: float
    outages: list[Outage]
    alerts: list[BurnRateState]


class ObjectiveReportMeasuredAvailability(TypedDict):
    available: int
    failed: int
    unobserved: int


class Observation(TypedDict):
    identity: Identity
    location: ObservationLocation
    ready: bool
    observed: ObservationObservedMachine
    failure: NotRequired[str | None]
    name: NotRequired[str | None]
    owner: NotRequired[Owner | None]
    revision: NotRequired[str | None]


class ObservationLocation(TypedDict):
    region: NotRequired[str | None]
    zone: NotRequired[str | None]


class ObservationObservedMachine(TypedDict):
    state: str
    power: PowerState | str
    lifecycle: ObservationObservedMachineLifecycle
    disks: list[MachineDisk]
    interfaces: list[NetworkInterface]
    public: list[str]
    private: list[str]
    architectures: NotRequired[list[str]]
    gpus: NotRequired[int | None]
    hardwareWarning: NotRequired[str | None]
    memoryBytes: NotRequired[int | None]
    recovery: NotRequired[Recovery | None]
    size: NotRequired[str | None]
    vcpus: NotRequired[int | None]


type ObservationObservedMachineLifecycle = ObservationObservedMachineLifecycleName | str | ObservationObservedMachineLifecyclePersistent


type ObservationObservedMachineLifecycleName = Literal["ephemeral", "prepaid"]


class ObservationObservedMachineLifecyclePersistent(TypedDict):
    persistent: ObservationObservedMachineLifecyclePersistentFields


class ObservationObservedMachineLifecyclePersistentFields(TypedDict):
    local: LocalStorage | str


class ObservationStore(TypedDict):
    """An OTLP receiver and observation history that the team can query."""

    on: str
    """Machine that serves the shared observation history."""
    listen: str
    """IP address and port the receiver listens on, such as `10.20.0.4:4318` or `[::]:4318`."""
    endpoint: str
    """Receiver base URL reachable from the collecting machines, app containers and team clients."""


class ObservedContainer(TypedDict):
    status: str | None
    health: str | None
    exitCode: int | None
    ports: dict[str, list[str]]


type ObstacleReason = ObstacleReasonUnshared | str | ObstacleReasonUnread | ObstacleReasonClaimed


class ObstacleReasonClaimed(TypedDict):
    claimed: EvidenceAttestedHolder


class ObstacleReasonUnread(TypedDict):
    unread: str


type ObstacleReasonUnshared = Literal["unshared"]


class Occurrence(TypedDict):
    occurrence: str
    alert: AlertIdentity
    severity: Severity | str
    state: AlertState | str
    opened: str
    through: str
    acknowledged: str | None
    evidence: JsonValue
    recipients: list[Recipient]


class Offer(TypedDict):
    engine: OfferEngine | str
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
    priceFailures: NotRequired[list[str]]
    """Lists that could not be read, each with its reason."""
    priceOmissions: NotRequired[list[str]]
    """What the prices leave out, as no list states it."""
    restrictions: NotRequired[list[Restriction]]


type OfferEngine = Literal["postgres", "valkey"]


class Offering(TypedDict):
    provider: Provider
    name: str
    storage: Storage | None
    locations: list[Location]
    prices: list[Price]
    """Prices of the parts, which add up."""
    architectures: NotRequired[list[str]]
    components: NotRequired[OfferingComponents]
    freeTierEligible: NotRequired[bool | None]
    gpus: NotRequired[int | None]
    hardwareWarning: NotRequired[str | None]
    hostResources: NotRequired[HostResources | None]
    memoryBytes: NotRequired[int | None]
    notes: NotRequired[list[str]]
    priceFailures: NotRequired[list[str]]
    """Lists that could not be read, each with its reason."""
    priceOmissions: NotRequired[list[str]]
    """What the prices leave out, as no list states it."""
    quotas: NotRequired[list[Quota]]
    reservations: NotRequired[list[Reservation]]
    unpublished: NotRequired[list[str]]
    """Limits that the provider does not publish."""
    unread: NotRequired[list[str]]
    """Quotas and reservations that could not be read, each with its reason."""
    vcpus: NotRequired[int | None]


class OfferingComponents(TypedDict):
    bootDisk: NotRequired[Estimate]
    publicAddress: NotRequired[Estimate]


class Oldest(TypedDict):
    transaction: Session | None
    statement: Session | None


type Omitted = OmittedRecords | OmittedBefore


class OmittedBefore(TypedDict):
    kind: Literal["before"]
    value: int


class OmittedRecords(TypedDict):
    kind: Literal["records"]
    value: int


type OnChange = Literal["restart", "reload", "none"]
"""What a program needs when this file alone changes."""


class OpenConnections(TypedDict):
    count: int
    at: str


class OpenFailover(TypedDict):
    stage: str
    waiting: NotRequired[Waiting | None]


_OpenMove = TypedDict("_OpenMove", {
    "from": "Database | None",
})


class OpenMove(_OpenMove):
    to: Database | None
    stage: MoveStage | str


class OpenRollout(TypedDict):
    release: str
    stage: NotRequired[OpenRolloutStageRollout | None]
    waiting: NotRequired[Waiting | None]


type OpenRolloutStageRollout = OpenRolloutStageRolloutShift | OpenRolloutStageRolloutAnalysis
"""How far a new version has taken over from the former one."""


class OpenRolloutStageRolloutAnalysis(TypedDict):
    analysis: Analysis


class OpenRolloutStageRolloutShift(TypedDict):
    shift: Direction


class OpenWork(TypedDict):
    queue: str
    group: str | None
    version: str | None
    leased: int
    suspended: int
    waiting: int
    next_visible: str | None
    origins: list[WorkerOrigin]


type OperationResult[T] = OperationResultCompleted[T] | OperationResultFailed[T]


class OperationResultCompleted[T](TypedDict):
    status: Literal["completed"]
    result: T


class OperationResultFailed[T](TypedDict):
    status: Literal["failed"]
    failure: Failure[T]


class Origin(TypedDict):
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""


class Original(TypedDict):
    first: str
    last: str
    waited: str
    connected: list[Connection]


type OsString = OsStringUnix | OsStringWindows


class OsStringUnix(TypedDict):
    Unix: list[int]


class OsStringWindows(TypedDict):
    Windows: list[int]


class Otlp(TypedDict):
    """OTLP endpoint that receives one signal in place of the collector."""

    endpoint: str
    """Exact endpoint for this signal, including its complete path for OTLP over HTTP."""
    protocol: NotRequired[OtlpProtocol | str | None]
    """Transport for this signal. Inherits the collector protocol when omitted."""


type OtlpProtocol = Literal["grpc", "http/protobuf", "http/json"]


class Outage(TypedDict):
    began: str
    recovered: str | None
    measured: ObjectiveReportMeasuredAvailability
    causes: list[str]


class OutboxStatistics(TypedDict):
    queue: str
    destination: str | None
    is_relayed: bool
    pending: int
    conflicts: int
    oldest_pending: str | None


class Outcome(TypedDict):
    target: Target
    settlement: Settlement


class OutdatedIndex(TypedDict):
    name: str
    extensions: list[str]
    bytes: int


class OutdatedIndexes(TypedDict):
    indexes: list[OutdatedIndex]
    uncovered: list[str]


_Output = TypedDict("_Output", {
    "from": "str",
})


class Output(_Output):
    field: Property | str
    """Field of that object, such as `poolUrl`."""


class Outputs(TypedDict):
    values: JsonValue


type Overlap = Literal["skip", "queue", "allow"]


class Override(TypedDict):
    """What differs for one app where it runs."""

    app: str
    """App receiving the overrides."""
    settings: dict[str, Expression]
    """Values that replace those of the app's settings under the same keys, each of the same type."""
    resources: dict[str, Binding]
    """Objects this backend does not create, by the app's resource key: one on the server that serves the app, one another environment grants, or an endpoint elsewhere."""
    rollout: NotRequired[OverrideRollout | None]
    """How a new release takes over from the one that runs. By default all its copies start, get every visitor once they are ready, and the former ones stop."""


class OverrideRollout(TypedDict):
    """How a new version takes over from the one that runs."""

    bake: NotRequired[Bake | None]
    """Watch every step, the last one included, before the release goes on."""
    steps: NotRequired[list[float]]
    """Growing parts of the copies, and of the visitors of a routed process, that the new version gets before it gets all, such as `[0.1, 0.5]`."""
    surge: NotRequired[float | None]
    """Copies that may run beyond the declared number meanwhile, as a share of it. By default every former copy stays until the last step has passed. At 0, one former copy stops before each new one starts."""


type Owner = str


class Ownership(TypedDict):
    category: ServiceKind
    engine: OwnershipEngine
    declared: str | None
    shares: dict[str, str]
    former: NotRequired[dict[str, str]]
    readers: NotRequired[dict[str, Reader]]


type OwnershipEngine = OwnershipEngineReverseProxy | str | OwnershipEnginePostgres | OwnershipEngineKeyValue | OwnershipEngineObjectStorage


OwnershipEngineKeyValue = TypedDict("OwnershipEngineKeyValue", {
    "key-value": "EntryChangeKeyValueEngine | str",
})


OwnershipEngineObjectStorage = TypedDict("OwnershipEngineObjectStorage", {
    "object-storage": "OwnershipEngineObjectStorageObjectStorageEngine | str",
})


type OwnershipEngineObjectStorageObjectStorageEngine = Literal["seaweedfs", "rustfs"]


class OwnershipEnginePostgres(TypedDict):
    postgres: OwnershipEnginePostgresPostgresCluster | None


class OwnershipEnginePostgresPostgresCluster(TypedDict):
    installation: OwnershipEnginePostgresPostgresClusterInstallation
    system: NotRequired[int | None]


class OwnershipEnginePostgresPostgresClusterInstallation(TypedDict):
    spatial: bool
    databases: NotRequired[dict[str, str]]
    libraries: NotRequired[list[str]]


type OwnershipEngineReverseProxy = Literal["reverse-proxy"]


class Package(TypedDict):
    """Build settings for a project of the repository."""

    path: str
    """Path of the project relative to the repository root."""
    cache: list[str]
    """Cache directories relative to the repository root, preserved between builds."""
    env: dict[str, Expression]
    """Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`."""
    secrets: dict[str, Expression]
    """Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable."""
    build: NotRequired[list[str] | None]
    """Custom build command run after installing dependencies. Replaces the default build command."""
    images: NotRequired[BuildImages | None]
    """Builder and runtime base images pinned by digest. The builder provides the project's tools."""
    inputs: NotRequired[list[str] | None]
    """Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again."""
    packages: NotRequired[SystemPackages | None]
    """Debian packages installed in the builder or runtime image."""


class PageOfCopyUsage(TypedDict):
    since: str
    until: str
    after: int
    records: list[CopyUsage]
    omitted: NotRequired[Omitted | None]


class PageOfErrorGroup(TypedDict):
    since: str
    until: str
    after: int
    records: list[ErrorGroup]
    omitted: NotRequired[Omitted | None]


class PageOfReleaseStatistics(TypedDict):
    since: str
    until: str
    after: int
    records: list[ReleaseStatistics]
    omitted: NotRequired[Omitted | None]


class PageOfRouteStatistics(TypedDict):
    since: str
    until: str
    after: int
    records: list[RouteStatistics]
    omitted: NotRequired[Omitted | None]


class PageOfStoredBatch(TypedDict):
    since: str
    until: str
    after: int
    records: list[StoredBatch]
    omitted: NotRequired[Omitted | None]


class PageOfStoredSeries(TypedDict):
    since: str
    until: str
    after: int
    records: list[StoredSeries]
    omitted: NotRequired[Omitted | None]


class PageOfTrace(TypedDict):
    since: str
    until: str
    after: int
    records: list[Trace]
    omitted: NotRequired[Omitted | None]


type Part = PartName | str | PartSubnet | PartNatGateway | PartPeering | PartIpForwarding | PartRouteTable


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


type Partitioning = PartitioningTime | PartitioningCount


class PartitioningCount(TypedDict):
    """Partitions by a growing number."""

    every: int
    """How many numbers one partition covers."""
    ahead: NotRequired[int | None]
    """How many numbers partitions cover in advance. Defaults to four partitions."""
    keep: NotRequired[int | None]
    """How far behind the newest rows a partition is dropped with its rows. Omit to keep all of them."""


class PartitioningTime(TypedDict):
    """Partitions by a time, with their bounds in UTC."""

    every: str
    """Time that one partition covers, such as `1 day` or `1 month`."""
    ahead: NotRequired[str | None]
    """Time for which partitions exist in advance. Defaults to four partitions, and to two days at least."""
    keep: NotRequired[str | None]
    """Age at which a partition is dropped with its rows. Omit to keep all of them."""


type Passed = PassedName | str | PassedRefused | PassedMember | PassedFewer | PassedCosts | PassedIncomparable


class PassedCosts(TypedDict):
    costs: Rate


class PassedFewer(TypedDict):
    fewer: PassedFewerFields


class PassedFewerFields(TypedDict):
    goal: Goal | str
    held: int
    kept: int


class PassedIncomparable(TypedDict):
    incomparable: PassedIncomparableFields


class PassedIncomparableFields(TypedDict):
    machine: str
    rate: Rate | None


class PassedMember(TypedDict):
    member: str


type PassedName = Literal["cordoned", "equal", "better"]


class PassedRefused(TypedDict):
    refused: PlacementConflict


type Pause = PauseInconclusive | PauseIrreversible
"""Why a step waits for a person."""


class PauseInconclusive(TypedDict):
    inconclusive: list[Gap]


class PauseIrreversible(TypedDict):
    irreversible: PauseIrreversibleFields


class PauseIrreversibleFields(TypedDict):
    measures: list[CauseExceededExceededMeasure]
    obstacles: list[str]


class Peering(TypedDict):
    network: str
    remote: str
    state: State | str


class PendingEffect(TypedDict):
    key: str
    name: str
    parent: str | None
    receipt: str | None


type Permit = Literal["offered", "withdrawn", "revoked"]


type Phase = PhasePreparing | PhaseStarted | PhaseWaiting | PhaseSubmitted | PhaseAdvanced | PhaseCompleted | PhasePending | PhaseFailed | PhaseWithheld


class PhaseAdvanced(TypedDict):
    status: Literal["advanced"]
    activity: Activity


class PhaseCompleted(TypedDict):
    status: Literal["completed"]


class PhaseFailed(TypedDict):
    status: Literal["failed"]
    failure: Failure[None]


class PhasePending(TypedDict):
    status: Literal["pending"]
    reason: str


class PhasePreparing(TypedDict):
    status: Literal["preparing"]


class PhaseStarted(TypedDict):
    status: Literal["started"]
    request: str
    resumed: bool


class PhaseSubmitted(TypedDict):
    status: Literal["submitted"]
    object: str | None


class PhaseWaiting(TypedDict):
    status: Literal["waiting"]
    needs: dict[str, Wait]
    reason: str | None
    retryIn: Duration | None


class PhaseWithheld(TypedDict):
    status: Literal["withheld"]
    needs: dict[str, Wait]


class Place(TypedDict):
    """Placement rule for a workload or service instance, including where it can run, its replica count and process size."""

    workload: PlaceWorkload
    """App, process, container, daemon, volume, named instance, or resource category to place. The `on` of an app holds for each of its processes, tasks included, whose own rule states none. Its other fields count and size its only process. A volume without a rule goes where the rules of the programs that mount it agree."""
    replicas: Replicas
    """Copies of a continuous process, as a count or as a range that follows its use. Defaults to 1. Other workloads support one copy, and a PostgreSQL instance has `standbys`. Hosted services manage their own replicas."""
    cpus: NotRequired[float | None]
    """CPUs requested and limited per replica of a process here. Omit to use what the process states for every environment."""
    gpus: NotRequired[int | None]
    """GPUs required per replica of a process here. Omit to use what the process states for every environment."""
    memory: NotRequired[str | None]
    """Memory requested and limited per replica of a process here. Omit to use what the process states for every environment."""
    on: NotRequired[PlaceOn | None]
    """Eligible machines and machine pools, or one cluster for a process or a volume. Omit to use every machine in the environment that is reserved for nothing else, and its machine pools for a continuous process that keeps no data on a machine. An instance with `hosted` takes no machine. One with `standbys` takes one more than their `count`."""
    service: NotRequired[str | None]
    """Existing Kubernetes service in the namespace that leads to this process from now on. The engine changes nothing of it but the pods it selects, and gives it back once the process or this field leaves."""


type PlaceOn = str | list[str]
"""Eligible machines and machine pools, or one cluster for a process or a volume. Omit to use every machine in the environment that is reserved for nothing else, and its machine pools for a continuous process that keeps no data on a machine. An instance with `hosted` takes no machine. One with `standbys` takes one more than their `count`."""


type PlaceWorkload = ResourceKind | str | str
"""App, process, container, daemon, volume, named instance, or resource category to place. The `on` of an app holds for each of its processes, tasks included, whose own rule states none. Its other fields count and size its only process. A volume without a rule goes where the rules of the programs that mount it agree."""


class Placement(TypedDict):
    network: str
    subnet: str | None
    defaultGateway: bool


type PlacementConflict = PlacementConflictUnknown | PlacementConflictStranded | PlacementConflictInvalid | PlacementConflictCount | PlacementConflictUnsuitable | PlacementConflictStored | PlacementConflictApart | PlacementConflictUnreachable | PlacementConflictCapacity | PlacementConflictPort | PlacementConflictTaken | PlacementConflictQuota | PlacementConflictMembers | PlacementConflictSpend | PlacementConflictUnpriced | PlacementConflictConnections | PlacementConflictJoint | PlacementConflictUntried


class PlacementConflictApart(TypedDict):
    apart: PlacementConflictApartFields


class PlacementConflictApartFields(TypedDict):
    workload: str
    cluster: str | None
    volume: str
    held: str | None


class PlacementConflictCapacity(TypedDict):
    capacity: PlacementConflictCapacityFields


class PlacementConflictCapacityFields(TypedDict):
    machine: str
    resource: ComputeResource | str
    needed: dict[str, int]
    held: dict[str, int]
    observed: int | None
    others: int | None


class PlacementConflictConnections(TypedDict):
    connections: PlacementConflictConnectionsFields


class PlacementConflictConnectionsFields(TypedDict):
    database: str
    copies: int
    most: int


class PlacementConflictCount(TypedDict):
    count: PlacementConflictCountFields


class PlacementConflictCountFields(TypedDict):
    workload: str
    copies: int
    assigned: int


class PlacementConflictInvalid(TypedDict):
    invalid: DefinitionRefusal


class PlacementConflictJoint(TypedDict):
    joint: list[str]


class PlacementConflictMembers(TypedDict):
    members: PlacementConflictMembersFields


class PlacementConflictMembersFields(TypedDict):
    pool: str
    members: int


class PlacementConflictPort(TypedDict):
    port: PlacementConflictPortFields


class PlacementConflictPortFields(TypedDict):
    machine: str
    port: int
    claims: list[DefinitionSite]


class PlacementConflictQuota(TypedDict):
    quota: PlacementConflictQuotaFields


class PlacementConflictQuotaFields(TypedDict):
    scope: str
    name: str
    required: int
    remaining: int


class PlacementConflictSpend(TypedDict):
    spend: PlacementConflictSpendFields


class PlacementConflictSpendFields(TypedDict):
    pool: str
    members: int


class PlacementConflictStored(TypedDict):
    stored: PlacementConflictStoredFields


class PlacementConflictStoredFields(TypedDict):
    workload: str
    at: str
    to: str


class PlacementConflictStranded(TypedDict):
    stranded: PlacementConflictStrandedStrandedLink


_PlacementConflictStrandedStrandedLink = TypedDict("_PlacementConflictStrandedStrandedLink", {
    "from": "str",
})


class PlacementConflictStrandedStrandedLink(_PlacementConflictStrandedStrandedLink):
    relation: Relation | str
    to: str


class PlacementConflictTaken(TypedDict):
    taken: PlacementConflictTakenFields


class PlacementConflictTakenFields(TypedDict):
    machine: str
    port: int
    claim: DefinitionSite


class PlacementConflictUnknown(TypedDict):
    unknown: str


class PlacementConflictUnpriced(TypedDict):
    unpriced: PlacementConflictUnpricedFields


class PlacementConflictUnpricedFields(TypedDict):
    pool: str
    machine: str
    currency: str


class PlacementConflictUnreachable(TypedDict):
    unreachable: PlacementConflictUnreachableFields


class PlacementConflictUnreachableFields(TypedDict):
    workload: str
    machine: str
    destination: str


class PlacementConflictUnsuitable(TypedDict):
    unsuitable: PlacementConflictUnsuitableFields


class PlacementConflictUnsuitableFields(TypedDict):
    workload: str
    machine: str
    reason: str


class PlacementConflictUntried(TypedDict):
    untried: SearchInterruption | str


type Plan = PlanLocal | PlanNamed


class PlanInput(TypedDict, closed=True):
    apps: NotRequired[list[str]]
    environment: NotRequired[str]
    out: NotRequired[str | None]


class PlanLocal(TypedDict):
    backend: str
    environment: str
    changes: list[Change] | None
    applications: dict[str, Application]
    instances: dict[str, Service]
    containers: list[Container]
    daemons: list[Daemon]
    scope: Literal["local"]
    exec: dict[str, list[str]]
    observed: dict[str, ObservedContainer] | None
    artifacts: NotRequired[dict[str, AppImage]]
    awaitingRestore: NotRequired[dict[str, dict[str, Wait]]]
    drift: NotRequired[Report | None]
    failures: NotRequired[list[str]]
    imports: NotRequired[dict[str, ImportReport]]
    inputs: NotRequired[dict[str, Inputs]]
    rollouts: NotRequired[dict[str, Rollout]]
    volumes: NotRequired[list[Volume]]


class PlanNamed(TypedDict):
    backend: str
    environment: str
    changes: list[Change] | None
    applications: dict[str, Application]
    instances: dict[str, Service]
    containers: list[Container]
    daemons: list[Daemon]
    scope: Literal["named"]
    basis: str | None
    ingress: Ingress | None
    routes: list[Addressed]
    images: list[str]
    machines: dict[str, Machine]
    databases: dict[str, Offer]
    buckets: list[BucketEvidence]
    missing: list[str]
    declaredNetworks: list[Vpc]
    platforms: dict[str, list[str]]
    zones: list[PlanNamedZonesObservation]
    overlay: str | None
    failures: list[str]
    artifacts: NotRequired[dict[str, AppImage]]
    assets: NotRequired[list[list[str | PlanNamedAssetsItem2Observation | None]]]
    awaitingRestore: NotRequired[dict[str, dict[str, Wait]]]
    backup: NotRequired[Backups]
    backupCoverage: NotRequired[Coverage]
    choices: NotRequired[dict[str, Choice]]
    connectivity: NotRequired[dict[str, Network]]
    copies: NotRequired[dict[str, CopiedResource]]
    disks: NotRequired[dict[str, Estimate]]
    drift: NotRequired[Report | None]
    exposures: NotRequired[dict[str, Exposure]]
    filesystems: NotRequired[dict[str, Estimate]]
    holdings: NotRequired[list[Holdings]]
    imports: NotRequired[dict[str, ImportReport]]
    inputs: NotRequired[dict[str, Inputs]]
    managed: NotRequired[dict[str, PlanNamedManagedChange]]
    notes: NotRequired[list[Note]]
    paths: NotRequired[list[PlanNamedPathsCallerPath]]
    quotas: NotRequired[dict[str, list[Quota]]]
    renamed: NotRequired[dict[str, str]]
    rollouts: NotRequired[dict[str, Rollout]]
    schemas: NotRequired[list[Schema]]
    selection: NotRequired[dict[str, Member]]
    undeclared: NotRequired[dict[str, Stays]]
    unoffered: NotRequired[dict[str, str]]
    unscheduled: NotRequired[str | None]
    volumes: NotRequired[list[Volume]]


class PlanNamedAssetsItem2Observation(TypedDict):
    identity: Identity
    location: ObservationLocation
    ready: bool
    observed: AssetDetails
    failure: NotRequired[str | None]
    name: NotRequired[str | None]
    owner: NotRequired[Owner | None]
    revision: NotRequired[str | None]


class PlanNamedManagedChange(TypedDict):
    configuration: HostedServer
    status: Status
    firewall: PlanNamedManagedChangeFirewall | None
    differs: list[PlanNamedManagedChangeDiffersPart | str]
    refusal: Refusal | None
    isUnfinished: bool


type PlanNamedManagedChangeDiffersPart = Literal["sources", "capacity", "endpoint"]


class PlanNamedManagedChangeFirewall(TypedDict):
    sources: list[Source]
    awaited: list[str]


_PlanNamedPathsCallerPath = TypedDict("_PlanNamedPathsCallerPath", {
    "from": "str",
})


class PlanNamedPathsCallerPath(_PlanNamedPathsCallerPath):
    caller: str
    server: str
    route: PlanNamedPathsCallerPathRoute
    encryption: Encryption | str
    to: NotRequired[str | None]


type PlanNamedPathsCallerPathRoute = RouteName | str | PlanNamedPathsCallerPathRouteOwn | PlanNamedPathsCallerPathRouteLink | PlanNamedPathsCallerPathRouteInternet


class PlanNamedPathsCallerPathRouteInternet(TypedDict):
    internet: PlanNamedPathsCallerPathRouteInternetFields


PlanNamedPathsCallerPathRouteInternetFields = TypedDict("PlanNamedPathsCallerPathRouteInternetFields", {
    "from": "list[str] | None",
})


class PlanNamedPathsCallerPathRouteLink(TypedDict):
    link: PlanNamedPathsCallerPathRouteLinkLink


_PlanNamedPathsCallerPathRouteLinkLink = TypedDict("_PlanNamedPathsCallerPathRouteLinkLink", {
    "from": "Attachment",
})


class PlanNamedPathsCallerPathRouteLinkLink(_PlanNamedPathsCallerPathRouteLinkLink):
    carrier: PlanNamedPathsCallerPathRouteLinkLinkCarrier
    to: Attachment


type PlanNamedPathsCallerPathRouteLinkLinkCarrier = PlanNamedPathsCallerPathRouteLinkLinkCarrierMesh | PlanNamedPathsCallerPathRouteLinkLinkCarrierNetwork | PlanNamedPathsCallerPathRouteLinkLinkCarrierPeering | PlanNamedPathsCallerPathRouteLinkLinkCarrierGateway


class PlanNamedPathsCallerPathRouteLinkLinkCarrierGateway(TypedDict):
    type: Literal["gateway"]
    network: str
    host: str


class PlanNamedPathsCallerPathRouteLinkLinkCarrierMesh(TypedDict):
    type: Literal["mesh"]
    network: str
    device: NotRequired[str | None]


class PlanNamedPathsCallerPathRouteLinkLinkCarrierNetwork(TypedDict):
    type: Literal["network"]
    network: str


class PlanNamedPathsCallerPathRouteLinkLinkCarrierPeering(TypedDict):
    type: Literal["peering"]
    network: str
    peer: str


class PlanNamedPathsCallerPathRouteOwn(TypedDict):
    own: PlanNamedPathsCallerPathRouteOwnFields


_PlanNamedPathsCallerPathRouteOwnFields = TypedDict("_PlanNamedPathsCallerPathRouteOwnFields", {
    "from": "str | None",
})


class PlanNamedPathsCallerPathRouteOwnFields(_PlanNamedPathsCallerPathRouteOwnFields):
    to: Attachment


class PlanNamedZonesObservation(TypedDict):
    identity: Identity
    location: ObservationLocation
    ready: bool
    observed: PlanNamedZonesObservationObservedZone
    failure: NotRequired[str | None]
    name: NotRequired[str | None]
    owner: NotRequired[Owner | None]
    revision: NotRequired[str | None]


class PlanNamedZonesObservationObservedZone(TypedDict):
    domain: str
    provider: Provider | None
    account: str | None
    status: str | None
    visibility: Visibility | str | None
    nameServers: list[str]


class PlannedImage(TypedDict):
    repository: str
    capture: str
    image: NotRequired[str | None]


type Point = PointLatest | str | PointBackup | PointTime


class PointBackup(TypedDict):
    backup: str


type PointLatest = Literal["latest"]


class PointTime(TypedDict):
    time: str


class Pool(TypedDict):
    database: str
    access: PoolAccess | str
    user: str
    limit: int | None
    active_clients: int
    waiting_clients: int
    active_servers: int
    idle_servers: int
    starting_servers: int
    oldest_wait: Duration


type PoolAccess = Literal["session", "transaction", "reading"]


class Pooler(TypedDict):
    port: int
    is_ready: NotRequired[bool]


class PoolerSample(TypedDict):
    time: str
    pools: list[Pool]
    paused: list[str]


class Ports(TypedDict):
    first: int
    last: int


class Position(TypedDict):
    file: str
    line: int


class Postgres(TypedDict):
    """PostgreSQL database with its own connection settings, schema, and limits."""

    extensions: list[Extension]
    """PostgreSQL extensions to install. List each extension once, by its name or with one version."""
    settings: dict[str, SettingValue]
    """Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration."""
    limits: PostgresLimits
    """Limits for this database's use of its PostgreSQL server."""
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


class PostgresCopies(TypedDict):
    """What a sanitized copy of a database, from which a checkout or preview starts, leaves out and changes."""

    omit: list[str]
    """Tables whose rows stay behind, such as `audit.*`. The copy has them empty."""
    sanitize: NotRequired[str | None]
    """Folder of SQL files relative to the application source. They run in name order in an isolated server before `omit` empties its tables, as an administrator from whom row-level security hides nothing."""


class PostgresLimits(TypedDict):
    """Limits for the connections and the disk space of one PostgreSQL database."""

    reservedConnections: int
    """Extra direct connections reserved beyond one per app replica. Defaults to one."""
    unusedSpace: float
    """Part of a table that may be unused space before maintenance rewrites it, beside its readers and writers. Defaults to 0.5."""
    tempFiles: NotRequired[float | None]
    """Part of the free disk for temporary files of queries, divided among the sessions. By default, all databases share half of it."""


class PostgresStore(TypedDict):
    url: str
    credential: NotRequired[str | None]
    """Credential variable prefix for the login's password."""


type PostgresStructure = str | Structure
"""Desired schema, specified by a SQL folder path or a schema configuration with renames, allowed changes and partitions."""


type PowerState = Literal[
    "starting",
    "running",
    "paused",
    "stopping",
    "shut-down",
    "stopped",
    "suspended",
    "deleting",
    "deleted",
    "unknown",
]


class PreparedTransaction(TypedDict):
    name: str
    database: str
    duration: float


class Pressure(TypedDict):
    some: dict[str, float]
    full: NotRequired[dict[str, float] | None]


class PreviewListInput(TypedDict, closed=True):
    environment: str


class PreviewRemoveInput(TypedDict, closed=True):
    environment: str
    preview: str


class PreviewRemoveRemoved(TypedDict):
    environment: str
    preview: str
    found: bool
    pending: bool
    outcomes: list[Outcome]


type Price = PriceUsage | PricePrepaid | PriceMetered


class PriceMetered(TypedDict):
    product: str
    currency: str
    amount: str
    measure: Measure | str
    charge: Literal["metered"]
    tiers: NotRequired[list[TierRate]]
    """Other amounts for what goes beyond a quantity."""


class PricePrepaid(TypedDict):
    product: str
    currency: str
    charge: Literal["prepaid"]
    terms: list[Term]


class PriceUsage(TypedDict):
    product: str
    currency: str
    amount: str
    measure: Measure | str
    period: RatePeriod | str
    charge: Literal["usage"]
    monthlyCap: NotRequired[str | None]
    """Most that a calendar month costs, however long it is used."""


class ProbeIdentity(TypedDict):
    namespace: str
    environment: str
    name: str
    location: str


class Process(TypedDict):
    process: str
    entry: list[str] | None
    port: int | None
    published: int | None
    memory: str | None
    cpus: float | None
    gpus: int | None
    run: ProcessRun
    on: dict[str, int]
    keep: Lifecycle
    unavailable: str | None
    callers: NotRequired[list[str]]
    mounts: NotRequired[dict[str, str]]
    timeout: NotRequired[str | None]


type ProcessRun = ProcessRunName | str | ProcessRunSeed | ProcessRunSchedule


type ProcessRunName = Literal["continuous", "release", "manual"]


class ProcessRunSchedule(TypedDict):
    schedule: Schedule


class ProcessRunSeed(TypedDict):
    seed: str


type ProcessState = ProcessStateNotLoaded | str | ProcessStateRunning | ExitStatus


type ProcessStateNotLoaded = Literal["not-loaded"]


class ProcessStateRunning(TypedDict):
    running: ProcessStateRunningFields


class ProcessStateRunningFields(TypedDict):
    pid: int


class Program(TypedDict):
    pid: int
    name: str


class ProgramFile(TypedDict):
    """File a program reads, with its owner, its mode and what the program needs when it changes."""

    content: Expression
    """Contents of the file. One private part makes all of it private."""
    change: OnChange | str
    """What the program needs when the contents change while it runs. Another path, owner or mode restarts it."""
    mode: NotRequired[str | None]
    """Permissions. Defaults to `0600` for private contents and `0644` for public ones."""
    owner: NotRequired[str | None]
    """Owner as `user` or `user:group`, each by name or number. Defaults to the user the program runs as."""


class ProgramRemoval(TypedDict):
    owner: str | None
    program: Running


class ProgramUse(TypedDict):
    on: list[str]
    copies: int
    isWaiting: bool
    yields: bool


type Progress = ProgressRun | ProgressRunEvent | ProgressTakeover | ProgressRevision | ProgressChange | ProgressCurrent | ProgressActivity | ProgressOutput | ProgressException | ProgressWritten | ProgressDashboard | ProgressFailed | ProgressSettled | ProgressResend | ProgressBucketRestore | ProgressServerCopy


class ProgressActivity(TypedDict):
    kind: Literal["activity"]
    address: str
    activity: Activity | None


class ProgressBucketRestore(TypedDict):
    kind: Literal["bucketRestore"]
    address: str
    conditions: RestoreConditions


class ProgressChange(TypedDict):
    kind: Literal["change"]
    address: str
    phase: Phase


class ProgressCurrent(TypedDict):
    kind: Literal["current"]
    address: str
    current: Current


class ProgressDashboard(TypedDict):
    kind: Literal["dashboard"]
    url: str


class ProgressException(TypedDict):
    kind: Literal["exception"]
    address: str
    exception: AppException


class ProgressFailed(TypedDict):
    kind: Literal["failed"]
    failure: Failure[None]


class ProgressOutput(TypedDict):
    kind: Literal["output"]
    address: str
    text: str


class ProgressResend(TypedDict):
    receiver: str
    delivery: str
    occurrence: str
    part: int
    kind: Literal["resend"]


class ProgressRevision(TypedDict):
    kind: Literal["revision"]
    revision: str | None


class ProgressRun(TypedDict):
    kind: Literal["run"]
    environment: str
    id: str


class ProgressRunEvent(TypedDict):
    kind: Literal["runEvent"]
    environment: str
    id: str
    attempt: int
    sequence: int
    at: str
    address: str
    phase: Phase


class ProgressServerCopy(TypedDict):
    kind: Literal["serverCopy"]
    address: str
    source: str
    copying: Copying
    price: str


class ProgressSettled(TypedDict):
    kind: Literal["settled"]


class ProgressTakeover(TypedDict):
    kind: Literal["takeover"]
    environment: str
    id: str


class ProgressWritten(TypedDict):
    kind: Literal["written"]
    address: str
    path: str


class ProjectBilling(TypedDict):
    projectId: str
    billingEnabled: bool


_PromoteInput = TypedDict("_PromoteInput", {
    "from": "str",
})


class PromoteInput(_PromoteInput, closed=True):
    to: str
    apps: NotRequired[list[str]]
    out: NotRequired[str | None]


class Promoted(TypedDict):
    release: str
    replaces: str | None


_Promotion = TypedDict("_Promotion", {
    "from": "str",
})


class Promotion(_Promotion):
    backend: str
    environment: str
    apps: dict[str, Promoted]
    staying: list[str]


type PromotionReport = PromotionReportReceipt | PromotionReportPlan | PromotionReportApplied | PromotionReportPartialPlan


class PromotionReportApplied(TypedDict):
    kind: Literal["applied"]
    value: Applied


class PromotionReportPartialPlan(TypedDict):
    kind: Literal["partialPlan"]
    value: Plan


class PromotionReportPlan(TypedDict):
    kind: Literal["plan"]
    value: Promotion


class PromotionReportReceipt(TypedDict):
    kind: Literal["receipt"]
    value: RunHandle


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


type Protocol = ProtocolName | str | ProtocolTcp | ProtocolUdp


type ProtocolName = Literal["icmp", "any"]


class ProtocolTcp(TypedDict):
    tcp: Ports


class ProtocolUdp(TypedDict):
    udp: Ports


type Provider = ProviderName | str | str


class ProviderImpact(TypedDict):
    provider: Provider
    id: str
    immutable_id: str
    storage: StorageDisposition | str
    volumes: list[str]
    allocation: Allocation | None


type ProviderName = Literal[
    "aws",
    "azure",
    "backblaze",
    "cloudflare",
    "digitalocean",
    "doppler",
    "github",
    "google",
    "hostinger",
    "incus",
    "neon",
    "netbird",
    "open-bao",
    "rustfs",
    "s3-compatible",
    "seaweedfs",
    "tailscale",
]


type Provision = Literal["allocate", "initialize", "adopt", "resize", "start"]


class PruneInput(TypedDict, closed=True):
    system: NotRequired[bool]


class PruneRemoved(TypedDict):
    engines: list[str]
    checkouts: list[str]
    readings: int


class Pruned(TypedDict):
    applied: bool
    subjects: list[PrunedSubject]
    unreached: list[UnreachedSubject]
    failures: list[str]
    forgotten: NotRequired[list[Store]]
    servers: NotRequired[list[PrunedServer]]


class PrunedServer(TypedDict):
    instance: str
    isRemoved: bool
    expired: list[str]
    remaining: list[str]
    formerStore: NotRequired[Store | None]
    recoverableSince: NotRequired[str | None]


class PrunedSubject(TypedDict):
    folder: str
    subject: Subject
    expired: list[RestorePoint]
    remaining: list[RemainingPoint]
    restorableSince: str | None
    findings: list[str]
    formerStore: NotRequired[Store | None]


class PublicAccessBlock(TypedDict):
    blockPublicAcls: bool
    ignorePublicAcls: bool
    blockPublicPolicy: bool
    restrictPublicBuckets: bool


class Publication(TypedDict):
    volume: str
    version: str
    readers: list[str]
    interrupted: list[str]
    nextApply: list[str]
    deleted: list[str]
    applied: bool
    former: NotRequired[str | None]
    upload: NotRequired[Upload | None]


class Published(TypedDict):
    port: int
    host: str
    url: str | None


class PublishedCopy(TypedDict):
    resources: dict[str, CopiedResource]
    schedules: str | None
    expires: str | None


class PublishedService(TypedDict):
    instance: str
    port: int
    endpoint: str


type Purpose = PurposeRelease | PurposeSeed


class PurposeRelease(TypedDict):
    release: PurposeReleaseFields


class PurposeReleaseFields(TypedDict):
    contents: str
    data: str


class PurposeSeed(TypedDict):
    seed: str


type QueryKind = Literal[
    "batches",
    "copies",
    "errors",
    "exports",
    "releases",
    "routes",
    "series",
    "services",
    "traces",
]


type QueryReport = QueryReportBatches | QueryReportCopies | QueryReportErrors | QueryReportExports | QueryReportReleases | QueryReportRoutes | QueryReportSeries | QueryReportServices | QueryReportTraces


class QueryReportBatches(TypedDict):
    kind: Literal["batches"]
    value: PageOfStoredBatch


class QueryReportCopies(TypedDict):
    kind: Literal["copies"]
    value: PageOfCopyUsage


class QueryReportErrors(TypedDict):
    kind: Literal["errors"]
    value: PageOfErrorGroup


class QueryReportExports(TypedDict):
    kind: Literal["exports"]
    value: list[QueueStatus]


class QueryReportReleases(TypedDict):
    kind: Literal["releases"]
    value: PageOfReleaseStatistics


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
    """Job queue. A name lets another app receive its jobs. A queue without a name belongs to its app."""

    keep: str
    """Time to keep a job after it completes or fails. Defaults to 7 days. Dead letters also wait for alert delivery or manual release."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    database: NotRequired[str | None]
    """The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one."""
    message: NotRequired[JsonValue | None]
    """Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value."""
    name: NotRequired[str | None]
    """Name shared by sending and receiving apps."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""


class QueueActivity(TypedDict):
    statistics: Statistics
    open_work: list[OpenWork]
    moving: OpenMove | None


class QueueCancelInput(TypedDict, closed=True):
    address: str
    job: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]


class QueueConflictsInput(TypedDict, closed=True):
    address: str
    after: NotRequired[str | None]
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    limit: NotRequired[int | None]


class QueueDeadInput(TypedDict, closed=True):
    address: str
    after: NotRequired[str | None]
    cause: NotRequired[DeadLetterCause | None]
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    group: NotRequired[str | None]
    key: NotRequired[str | None]
    limit: NotRequired[int | None]


class QueueDiscardInput(TypedDict, closed=True):
    address: str
    letter: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]


class QueueForgetInput(TypedDict, closed=True):
    address: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]


class QueuePauseInput(TypedDict, closed=True):
    address: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    resume: NotRequired[bool]


class QueueReleaseInput(TypedDict, closed=True):
    address: str
    letter: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]


class QueueReplayInput(TypedDict, closed=True):
    address: str
    letter: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]


class QueueReport[T](TypedDict):
    address: str
    databases: list[DatabaseReport[T]]


class QueueResolveInput(TypedDict, closed=True):
    address: str
    message: str
    resolution: ConflictResolution
    database: NotRequired[Database | None]
    environment: NotRequired[str]


class QueueSeekInput(TypedDict, closed=True):
    address: str
    group: str
    position: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]


type QueueState = QueueStateActivity | QueueStateJob


class QueueStateActivity(TypedDict):
    kind: Literal["activity"]
    value: QueueActivity


class QueueStateJob(TypedDict):
    kind: Literal["job"]
    value: JobStatus | None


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


class QueueStatus(TypedDict):
    destination: str
    signal: TelemetrySignal | str
    pending: int
    history: int
    bytes: int
    dropped: int
    refused: int
    oldest: str | None
    attempted: str | None
    available: str | None
    failure: str | None


class QueueStatusInput(TypedDict, closed=True):
    address: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    job: NotRequired[str | None]


class QueueVersionInput(TypedDict, closed=True):
    address: str
    version: str
    database: NotRequired[Database | None]
    environment: NotRequired[str]
    group: NotRequired[str | None]


class Quorum(TypedDict):
    timeline: int
    voters: list[str]
    synchronous: int


class Quota(TypedDict):
    scope: QuotaScope
    name: str
    used: int
    limit: int
    required: int
    observed: str
    countsReservations: bool


class QuotaScope(TypedDict):
    provider: Provider
    account: str
    region: str | None


class Quote(TypedDict):
    resources: list[str]
    product: str
    account: str | None
    evidence: ReadingOfListing


class RangeOfString(TypedDict):
    start: str
    end: str


class Rate(TypedDict):
    """What something costs over time."""

    amount: float
    """Amount in `currency`."""
    currency: str
    """Currency in which the supplier states its prices, such as `USD`."""
    per: RatePeriod | str
    monthly: NotRequired[float | None]
    """Amount for a whole month, where a cap makes it less than the hours add up to."""


type RatePeriod = Literal["second", "hour", "day", "week", "month", "year"]
"""Period of an amount. A month has 730 hours, and a year has twelve months."""


type Reached = Literal["target", "endOfWal"]


class Reader(TypedDict):
    owner: str
    object: str


type Readiness = Literal["notify"] | Ready


type Reading = ReadingUnknown | ReadingAbsent | ReadingValue


class ReadingAbsent(TypedDict):
    state: Literal["absent"]


type ReadingOfAccelerators = Accelerators | UnavailableReading


type ReadingOfArrayOfFilesystem = list[Filesystem] | UnavailableReading


type ReadingOfArrayOfInterface = list[Interface] | UnavailableReading


type ReadingOfArraySize3OfFloat = list[float] | UnavailableReading


type ReadingOfContainerState = ContainerState | UnavailableReading


type ReadingOfDistribution = Distribution | UnavailableReading


type ReadingOfDouble = float | UnavailableReading


type ReadingOfFilesystem = Filesystem | UnavailableReading


type ReadingOfListing = Listing | UnavailableReading


type ReadingOfMapOfContainer = dict[str, ReadingOfMapOfContainerMeasuredContainer] | UnavailableReading


class ReadingOfMapOfContainerMeasuredContainer(TypedDict):
    id: str
    process: str | None
    running: bool
    release: str | None


type ReadingOfMapOfDiskActivity = dict[str, DiskActivity] | UnavailableReading


type ReadingOfMapOfDouble = dict[str, float] | UnavailableReading


type ReadingOfMapOfInterfaceActivity = dict[str, InterfaceActivity] | UnavailableReading


type ReadingOfMemory = Memory | UnavailableReading


type ReadingOfNonZeroU32 = int | UnavailableReading


type ReadingOfNullableMeasurements = Measurements | UnavailableReading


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


type Ready = ReadyHttp | ReadyGrpc | ReadyTcp | ReadyExec
"""The workload is ready once the probe answers."""


class ReadyExec(TypedDict):
    """Passes once a command exits with success."""

    exec: list[str]
    within: NotRequired[str]
    """Time to become ready after a start. Defaults to `1m`."""


class ReadyGrpc(TypedDict):
    """Passes once the gRPC health service of the server answers `SERVING`."""

    grpc: str
    within: NotRequired[str]
    """Time to become ready after a start. Defaults to `1m`."""


class ReadyHttp(TypedDict):
    """Passes once an HTTP request answers."""

    http: str
    within: NotRequired[str]
    """Time to become ready after a start. Defaults to `1m`."""


class ReadyTcp(TypedDict):
    """Passes once a port accepts a connection."""

    tcp: int
    within: NotRequired[str]
    """Time to become ready after a start. Defaults to `1m`."""


type Reason = ReasonName | str | ReasonDeclared | ReasonDrifted | ReasonRequired | ReasonAdopted


class ReasonAdopted(TypedDict):
    adopted: str


class ReasonDeclared(TypedDict):
    declared: list[str]


class ReasonDrifted(TypedDict):
    drifted: list[str]


type ReasonName = Literal["missing", "unrecorded", "undeclared", "unfinished", "stopped", "requested", "standing"]


class ReasonRequired(TypedDict):
    required: str


class RebindInput(TypedDict, closed=True):
    engine: str
    folder: NotRequired[str | None]


class Rebound(TypedDict):
    folder: str
    former: str
    docker: CheckoutDocker


class Rebuilt(TypedDict):
    databases: dict[str, OutdatedIndexes]


class Receive(TypedDict):
    """Receiver for a named queue. Jobs run in the app's chosen PostgreSQL database."""

    queue: ReceivedQueue
    """Named queue this app receives from."""
    database: NotRequired[str | None]
    """The app's PostgreSQL request for processing jobs. State it when the app has more than one."""


class ReceivedQueue(TypedDict):
    """Named queue as its receiver states it. Name, message, `keep` and options match those of the apps that send to it."""

    name: str
    """Name shared by sending and receiving apps."""
    keep: str
    """Time to keep a job after it completes or fails. Defaults to 7 days. Dead letters also wait for alert delivery or manual release."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    message: NotRequired[JsonValue | None]
    """Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""


class Recipient(TypedDict):
    receiver: str
    endpointId: str
    firing: Delivery
    recovery: Delivery | None


class RecordSetFields(TypedDict):
    name: str
    type: str
    values: list[str]
    proxied: NotRequired[bool]
    ttl: NotRequired[int | None]


_RecoverableInterval = TypedDict("_RecoverableInterval", {
    "from": "str",
})


class RecoverableInterval(_RecoverableInterval):
    timeline: int
    until: str
    isCurrent: bool
    baseBackups: list[str]
    images: NotRequired[list[str]]


type Recovery = RecoveryCapacity | str | RecoveryFormerHost | RecoveryGroup


type RecoveryCapacity = Literal["capacity"]


class RecoveryEnd(TypedDict):
    timeline: int
    position: str
    committed: str | None
    reached: Reached | str


RecoveryFormerHost = TypedDict("RecoveryFormerHost", {
    "former-host": "str",
})


class RecoveryGroup(TypedDict):
    group: str


type RecoveryTarget = RecoveryTargetNewest | str | RecoveryTargetInstant | RecoveryTargetPosition


class RecoveryTargetInstant(TypedDict):
    instant: RecoveryTargetInstantFields


class RecoveryTargetInstantFields(TypedDict):
    at: str
    timeline: int | None


type RecoveryTargetNewest = Literal["newest"]


class RecoveryTargetPosition(TypedDict):
    position: str


type Refusal = RefusalName | str | RefusalState | RefusalUnsupported | RefusalInvalid


class RefusalInvalid(TypedDict):
    invalid: str


type RefusalName = Literal["absent", "replaced", "foreign"]


class RefusalState(TypedDict):
    state: str


class RefusalUnsupported(TypedDict):
    unsupported: str


class RefusedBatch(TypedDict):
    sequence: int
    signal: TelemetrySignal | str
    records: int
    reason: str


class RefusedEngine(TypedDict):
    version: str
    since: str
    reason: str


class RefusedStart(TypedDict):
    at: str
    reasons: dict[str, str]


type RegistryConnection = Literal["http"] | RegistryConnectionAuthority
"""How the engine, its builders and the Docker of each machine connect to an image registry."""


class RegistryConnectionAuthority(TypedDict):
    """HTTPS with a certificate of the authority in this PEM file, stated by its content."""

    authority: str


class Rehearsal(TypedDict):
    data: Data
    subject: Subject
    name: str
    instant: str
    took: str
    checked: Rehearsed
    machine: NotRequired[str | None]


class Rehearsals(TypedDict):
    every: str
    """Time between rehearsal attempts for each archive subject."""
    freshFor: str
    """Time since the last successful rehearsal before the alert fires."""
    on: NotRequired[str | None]
    """Machine that runs disposable restorations. Defaults to the first shared store, or the first reachable machine in name order. Continuous archives are replayed on the disk of their own server."""
    within: NotRequired[str | None]
    """Maximum time for one rehearsal. Defaults to the interval between attempts."""


type Rehearsed = RehearsedPostgres | RehearsedRecovered | RehearsedKeyValue | RehearsedBucket | RehearsedVolume


class RehearsedBucket(TypedDict):
    objects: int
    bytes: int
    kind: Literal["bucket"]


class RehearsedKeyValue(TypedDict):
    kind: Literal["keyValue"]
    source: Dataset
    keys: int


class RehearsedPostgres(TypedDict):
    kind: Literal["postgres"]
    source: RehearsedPostgresSourceSnapshot
    restored: VerifiedRestore


class RehearsedPostgresSourceSnapshot(TypedDict):
    database: str
    captured: str
    system: int
    image: str
    settings: dict[str, str]
    excluded: NotRequired[list[ExcludedExtension]]


class RehearsedRecovered(TypedDict):
    kind: Literal["recovered"]
    end: RecoveryEnd


class RehearsedVolume(TypedDict):
    id: str
    files: int
    bytes: int
    uncovered: int
    kind: Literal["volume"]


class ReindexInput(TypedDict, closed=True):
    database: NotRequired[Database | None]
    environment: NotRequired[str]


type Relation = Literal["runs", "needs", "configures", "serves", "uses", "calls", "references", "follows", "runs-on"]


class ReleaseAbortInput(TypedDict, closed=True):
    environment: str
    app: str
    reason: NotRequired[str | None]


class ReleaseAbortStatus(TypedDict):
    environment: str
    apps: dict[str, AppStatus]
    hosts: dict[str, dict[str, list[str]]]
    clusters: NotRequired[dict[str, ReleaseAbortStatusClustersClusterStatus]]
    left: NotRequired[dict[str, list[str]]]


type ReleaseAbortStatusClustersClusterStatus = ReleaseAbortStatusClustersClusterStatusRead | ReleaseAbortStatusClustersClusterStatusUnread


class ReleaseAbortStatusClustersClusterStatusRead(TypedDict):
    state: Literal["read"]
    versions: list[VersionStatus]


class ReleaseAbortStatusClustersClusterStatusUnread(TypedDict):
    state: Literal["unread"]
    reason: str


class ReleaseContinueInput(TypedDict, closed=True):
    environment: str
    app: str


class ReleaseLimits(TypedDict):
    """How much worse than its predecessor a release may run."""

    percentile: float
    """Percentile that `latency` limits. Defaults to 0.95."""
    confidence: float
    """Probability with which a release that keeps the limits is never called worse. Defaults to 0.95."""
    errors: NotRequired[float | None]
    """Share of failed requests above that of the predecessor, such as 0.01."""
    latency: NotRequired[float | None]
    """Rise of the latency percentile over that of the predecessor, such as 0.2 for a fifth. No limit below the width of the buckets that count latencies can be kept."""
    restarts: NotRequired[int | None]
    """Restarts of copies that were ready before."""


class ReleaseResumeInput(TypedDict, closed=True):
    environment: str


class ReleaseStatistics(TypedDict):
    deployment: str | None
    latest: str | None
    source: RequestSource | str | None
    periods: list[RequestPeriod]
    restarts: dict[str, int]


class ReleaseStatusInput(TypedDict, closed=True):
    environment: str
    apps: NotRequired[list[str]]


type Reload = ReloadSignal | ReloadCommand
"""How a program takes up a changed file while it runs."""


class ReloadCommand(TypedDict):
    """Command that reloads it and fails when it cannot."""

    command: list[str]


class ReloadSignal(TypedDict):
    """Signal for its main process. Nothing reports when the program has handled it, so a readiness check right after it can still see the old state."""

    signal: Signal | str


class RemainingPoint(TypedDict):
    name: str
    instant: str
    need: Need
    bytes: NotRequired[int | None]


type Remedy = RemedyDeclaration | str | RemedyMembership | RemedyAgreement | RemedyRelocation


class RemedyAgreement(TypedDict):
    agreement: RemedyAgreementFields


class RemedyAgreementFields(TypedDict):
    producer: str


type RemedyDeclaration = Literal["declaration"]


class RemedyMembership(TypedDict):
    membership: RemedyMembershipFields


class RemedyMembershipFields(TypedDict):
    mesh: str


class RemedyRelocation(TypedDict):
    relocation: RemedyRelocationFields


class RemedyRelocationFields(TypedDict):
    cluster: str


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


type RemoveReport = RemoveReportReceipt | RemoveReportPlan | RemoveReportArchiveRemoved


class RemoveReportArchiveRemoved(TypedDict):
    kind: Literal["archiveRemoved"]
    value: Removed


class RemoveReportPlan(TypedDict):
    kind: Literal["plan"]
    value: Removal


class RemoveReportReceipt(TypedDict):
    kind: Literal["receipt"]
    value: RunHandle


class Removed(TypedDict):
    source: ArchivedSource
    archive: str
    wasAbsent: bool
    forgotten: NotRequired[Store | None]


class RemovedCopy(TypedDict):
    server: str
    source: str
    copy: str
    copying: Copying
    data: Cutoff


type Renamed = str | RenamedConverted


class RenamedConverted(TypedDict):
    to: str
    up: str
    down: str


_RenewalWindow = TypedDict("_RenewalWindow", {
    "from": "str",
})


class RenewalWindow(_RenewalWindow):
    until: str


class RepairReport(TypedDict):
    environment: str
    machine: str | None
    pending: DeploymentIdentity | None
    unrecorded: list[str]
    resources: dict[str, RequestSettlement]


class RepeatInput(TypedDict, closed=True):
    task: str
    environment: str
    out: NotRequired[str | None]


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
    task: str
    request: str
    moves: dict[str, str]
    last: TaskRun
    output: NotRequired[str | None]


type Replacement = ReplacementAbsent | ReplacementOrdered | ReplacementActive | ReplacementCordoned | ReplacementOff | ReplacementLost


class ReplacementAbsent(TypedDict):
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


class ReplacementActive(TypedDict):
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


class ReplacementCordoned(TypedDict):
    environment: str
    machine: str
    requiresAction: bool
    missesController: bool
    isOnlyEntrance: bool
    isPlanned: bool
    applied: bool
    state: Literal["cordoned"]
    cause: MachineReportMachinesMachineStatusCordonedCause | str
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


class ReplacementLost(TypedDict):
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


class ReplacementOff(TypedDict):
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


class ReplacementOrdered(TypedDict):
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


type Replay = Literal["queued", "unavailable", "key_in_use"]


class Replica(TypedDict):
    owner: str
    target: str | None
    number: int | None


type Replicas = ReplicasEach | str | ReplicasAutoscale | int
"""Number of copies, `each` for one on every eligible machine, or a range that follows the use of the process."""


class ReplicasAutoscale(TypedDict):
    autoscale: Autoscale


type ReplicasEach = Literal["each"]


class Replication(TypedDict):
    writer: str
    system: int
    timeline: int
    failovers: NotRequired[list[ReplicationFailoversFailover]]
    quorum: NotRequired[Quorum | None]


class ReplicationFailoversFailover(TypedDict):
    former: str
    divergence: str
    loss: LostCommits
    evidence: Evidence
    at: str


class ReplicationSlot(TypedDict):
    name: str
    state: SlotState
    inactive_duration: float | None
    retained_wal_bytes: int | None
    safe_wal_bytes: int | None


class Report(TypedDict):
    backend: str
    environment: str
    observedAt: str
    differences: list[Difference]
    unread: list[ReportUnread]
    release: NotRequired[str | None]


class ReportUnread(TypedDict):
    reason: str
    address: NotRequired[str | None]


class RepositoryReport(TypedDict):
    repository: str
    needed: list[NeededImage]
    foreign: int
    unneeded: dict[str, list[str]]
    removed: list[str]
    listsUntagged: bool
    failure: str | None


type Request = RequestPostgres | RequestBucket | RequestCache | RequestKv | RequestStream | RequestQueue | RequestReceive | RequestIdentity | RequestProcess
"""Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend."""


class RequestBucket(TypedDict):
    """Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app."""

    bucket: Bucket


class RequestCache(TypedDict):
    """Cache with isolated keys and pub/sub channels. The server can evict cached keys."""

    cache: ResourceOptions


class RequestIdentity(TypedDict):
    """Request sign-in for an app. Identity provider deployment is unavailable."""

    identity: RequestIdentityIdentity


class RequestIdentityIdentity(TypedDict):
    """Identity provider registration for an app."""

    callback: NotRequired[str | None]
    """Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE."""


class RequestKv(TypedDict):
    """Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired."""

    kv: Kv


class RequestOutcomes(TypedDict):
    succeeded: int
    failed: int


class RequestPeriod(TypedDict):
    since: str
    through: str
    counted_after: str
    outcomes: RequestOutcomes | None
    latencies: Histogram


class RequestPostgres(TypedDict):
    """A PostgreSQL database."""

    postgres: Postgres


class RequestProcess(TypedDict):
    """Another app's process, reached through its address."""

    process: str


class RequestQueue(TypedDict):
    """Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs."""

    queue: Queue


class RequestReceive(TypedDict):
    """Receive and process jobs from a named queue. Exactly one app can receive from each named queue."""

    receive: Receive


type RequestSettlement = RequestSettlementSettled | RequestSettlementClosed | RequestSettlementWaiting | RequestSettlementOpen


class RequestSettlementClosed(TypedDict):
    closed: RequestSettlementClosedFields


class RequestSettlementClosedFields(TypedDict):
    reason: str
    left: str | None


class RequestSettlementOpen(TypedDict):
    open: RequestSettlementOpenFields


class RequestSettlementOpenFields(TypedDict):
    reason: str


class RequestSettlementSettled(TypedDict):
    settled: RequestSettlementSettledFields


class RequestSettlementSettledFields(TypedDict):
    object: str | None


class RequestSettlementWaiting(TypedDict):
    waiting: RequestSettlementWaitingFields


class RequestSettlementWaitingFields(TypedDict):
    since: str
    reason: str


type RequestSource = Literal["proxy", "app", "spans"]


class RequestStream(TypedDict):
    """Append-only event stream that keeps its entries for a declared time."""

    stream: Stream


class RequiredSpace(TypedDict):
    bytes: int
    available: NotRequired[int | None]


class Reservation(TypedDict):
    id: str
    account: str
    zone: str
    available: int
    observed: str


class ReservedAddress(TypedDict):
    """Public address that outlives its machine."""

    id: str
    on: str
    """Machine to assign the address to. It also selects the provider account and location."""
    family: AddressFamily | str
    """Address family of a new address. Defaults to IPv4."""
    detached: bool
    """Reserve the address in the machine's location without assigning it."""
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


type Resource = ResourceService | ResourceProcess | ResourceEndpoint | ResourceGranted | ResourceUnresolved


class ResourceEndpoint(TypedDict):
    address: str
    category: ServiceKind
    role: str | None
    variables: list[str]
    owner: str
    account: str | None
    schema: SchemaAuthority | str


class ResourceGranted(TypedDict):
    address: str
    category: ServiceKind
    role: str | None
    variables: list[str]
    contract: str


class ResourceKey(TypedDict):
    part: Part
    network: str


type ResourceKind = Literal["postgres", "bucket", "cache", "kv", "stream", "identity"]
"""Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category."""


class ResourceOptions(TypedDict):
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""


class ResourceProcess(TypedDict):
    address: str
    category: ServiceKind
    role: str | None
    variables: list[str]
    process: str


class ResourceService(TypedDict):
    address: str
    category: ServiceKind
    role: str | None
    variables: list[str]
    instance: str
    owner: str


class ResourceUnresolved(TypedDict):
    address: str
    category: ServiceKind
    role: str | None
    variables: list[str]
    unresolved: str


type Restart = Literal["never", "on-failure", "always"]
"""Restart policy after a daemon exits."""


class Restorable(TypedDict):
    instance: str
    provider: Provider
    server: str
    backups: list[Backup]


class Restoration(TypedDict):
    id: str
    system: int
    database: str
    former: int
    limit: int
    stage: None


class RestoreConditions(TypedDict):
    provider: Provider
    add: Enforcement | str | None
    replace: Enforcement | str | None
    remove: Enforcement | str | None
    etagOmissions: list[ObjectProperty | str]


type RestoreOutcome = Literal["restored", "undone", "lost", "undecided", "unreached"]


class RestorePoint(TypedDict):
    name: str
    instant: str
    bytes: NotRequired[int | None]


type RestoreReport = RestoreReportReceipt | RestoreReportPlan | RestoreReportDataRestored | RestoreReportWithdrawal | RestoreReportServerPlan | RestoreReportServerReturned | RestoreReportServerWithdrawal | RestoreReportHostedPlan | RestoreReportHostedWithdrawal | RestoreReportWithdrawn | RestoreReportRestored | RestoreReportHostedBackups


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
    backend: str
    environment: str
    instance: str
    address: str
    provider: Provider
    order: RestoredServer
    databases: list[str]
    borrowers: NotRequired[list[str]]


class RestoreReportHostedWithdrawal(TypedDict):
    kind: Literal["hostedWithdrawal"]
    value: Withdrawal


class RestoreReportPlan(TypedDict):
    kind: Literal["plan"]
    value: RestoreReportPlanRestoration


class RestoreReportPlanRestoration(TypedDict):
    id: str
    backend: str
    environment: str
    store: Store
    scope: RestoreScope | str
    keepUntil: str
    entries: list[Entry]
    unsent: NotRequired[list[str]]


class RestoreReportReceipt(TypedDict):
    kind: Literal["receipt"]
    value: RunHandle


class RestoreReportRestored(TypedDict):
    kind: Literal["restored"]
    value: Restored


class RestoreReportServerPlan(TypedDict):
    kind: Literal["serverPlan"]
    value: ServerReturn


class RestoreReportServerReturned(TypedDict):
    kind: Literal["serverReturned"]
    value: ReturnedServer


class RestoreReportServerWithdrawal(TypedDict):
    kind: Literal["serverWithdrawal"]
    value: ServerRecoveryWithdrawal


class RestoreReportWithdrawal(TypedDict):
    kind: Literal["withdrawal"]
    value: RestoreWithdrawal


class RestoreReportWithdrawn(TypedDict):
    kind: Literal["withdrawn"]
    value: Withdrawn


type RestoreScope = Literal["selected", "server", "databases", "machineRecovery"]


type RestoreSource = RestoreSourceArchive | RestoreSourceContinuous


class RestoreSourceArchive(TypedDict):
    kind: Literal["archive"]
    archive: Archive
    on: str


class RestoreSourceContinuous(TypedDict):
    kind: Literal["continuous"]
    recovery: ServerRecovery
    machine: str


class RestoreWithdrawal(TypedDict):
    id: str
    backend: str
    environment: str
    outcomes: list[WithdrawnData]


class Restored(TypedDict):
    instance: str
    server: ObjectReference
    former: ObjectReference
    plan: Plan
    release: DeploymentIdentity | None
    released: list[str]
    removed: list[str]
    machines: dict[str, MachineApplied]
    notes: list[Note]
    unfinished: dict[str, Unfinished]
    failures: list[str]
    returnedDatabases: NotRequired[list[str]]


class RestoredData(TypedDict):
    id: str
    backend: str
    environment: str
    store: Store
    scope: RestoreScope | str
    keepUntil: str
    entries: list[Entry]
    outcomes: list[WithdrawnData]
    retained: list[FormerDatabase]
    applied: NotRequired[Applied | None]
    reached: NotRequired[dict[str, RecoveryEnd]]
    unrelayed: NotRequired[list[Database]]
    unsent: NotRequired[list[str]]
    unstarted: NotRequired[list[str]]
    verified: NotRequired[dict[str, VerifiedRestore]]
    withdrawn: NotRequired[str | None]


class RestoredServer(TypedDict):
    offering: HostedService
    region: str | None
    copy: CopyOrder
    unsent: NotRequired[list[str]]


type Restriction = RestrictionUnversioned | str | RestrictionUnlisted | RestrictionOutdated | RestrictionRestricted


class RestrictionOutdated(TypedDict):
    outdated: RestrictionOutdatedFields


class RestrictionOutdatedFields(TypedDict):
    major: int
    oldest: int


class RestrictionRestricted(TypedDict):
    restricted: RestrictionRestrictedFields


class RestrictionRestrictedFields(TypedDict):
    reason: str


class RestrictionUnlisted(TypedDict):
    unlisted: RestrictionUnlistedFields


class RestrictionUnlistedFields(TypedDict):
    major: int


type RestrictionUnversioned = Literal["unversioned"]


type ResultOfOutputsOrString = ResultOfOutputsOrStringOk | ResultOfOutputsOrStringErr


class ResultOfOutputsOrStringErr(TypedDict):
    Err: str


class ResultOfOutputsOrStringOk(TypedDict):
    Ok: Outputs


class Resumed(TypedDict):
    environment: str
    rollback: str | None


type Retention = RetentionName | str | RetentionFormer


class RetentionFormer(TypedDict):
    former: str


type RetentionName = Literal["source", "restoring", "lost"]


class RetireMachine(TypedDict):
    """Server to remove from its provider account, declared where its machine was."""

    machine: str
    capacity: EnvironmentMachinesMachineCapacity
    """Account and location of the server to retire. At Hostinger, its renewal ends and it runs until its paid term is over."""
    providerId: str
    """Provider-assigned ID of the server to retire. The environment must already manage it."""
    storage: StorageDisposition | str
    """What becomes of its disks. DigitalOcean, Hostinger and Incus delete the root disk with the server, so state `delete` there."""


class Retirement(TypedDict):
    backend: str
    environment: str
    selection: Selection
    basis: Basis
    engines: dict[str, str]
    changes: list[Change] | None
    withdrawals: dict[str, list[str]]
    yielding: dict[str, list[str]]
    actions: list[list[Target | Effect]]
    outcomes: list[Outcome]


class Retry(TypedDict):
    tries: int
    after: str


class Returned(TypedDict):
    release: str
    at: str
    reason: str


class ReturnedServer(TypedDict):
    id: str
    backend: str
    environment: str
    instance: str
    machine: str
    owners: list[str]
    successor: JsonValue
    keepUntil: str
    end: RecoveryEnd | None
    isServing: bool
    formerDirectory: str
    endedLogins: NotRequired[list[str]]
    passwordlessLogins: NotRequired[list[str]]
    unsent: NotRequired[list[str]]
    unstarted: NotRequired[list[str]]
    withheldLogins: NotRequired[list[str]]


class ReviewedRelease(TypedDict):
    fingerprint: str
    scope: ReviewedReleaseScope


_ReviewedReleaseScope = TypedDict("_ReviewedReleaseScope", {
    "except": "list[str]",
})


class ReviewedReleaseScope(_ReviewedReleaseScope):
    write: list[str]
    read: list[str]


class Revision(TypedDict):
    at: str
    id: str


type Revocation = Literal["planned", "ended", "ending", "withdrawing", "withdrawn"]


class RevocationReport(TypedDict):
    environment: str
    object: str
    consumer: str
    outcome: Revocation | str
    programs: dict[str, ProgramUse]
    isOffered: bool
    isStopped: bool


type Rewritten = RewrittenMoved | RewrittenShared


_RewrittenMoved = TypedDict("_RewrittenMoved", {
    "from": "Store | None",
})


class RewrittenMoved(_RewrittenMoved):
    backend: str
    completed: list[Partition]
    remaining: list[Partition]
    to: Store | None


class RewrittenShared(TypedDict):
    backend: str
    completed: list[Partition]
    remaining: list[Partition]
    readers: str


type Role = Literal["primary", "replica", "unknown"]


type Rollback = RollbackPossible | str | RollbackBlocked
"""Whether the former version can serve again, and what prevents it."""


class RollbackBlocked(TypedDict):
    blocked: list[str]


class RollbackInput(TypedDict, closed=True):
    environment: str
    out: NotRequired[str | None]
    to: NotRequired[str | None]


type RollbackPossible = Literal["possible"]


type RollbackReport = RollbackReportReceipt | RollbackReportPlan | RollbackReportApplied | RollbackReportPartialPlan


class RollbackReportApplied(TypedDict):
    kind: Literal["applied"]
    value: Applied


class RollbackReportPartialPlan(TypedDict):
    kind: Literal["partialPlan"]
    value: Plan


class RollbackReportPlan(TypedDict):
    kind: Literal["plan"]
    value: RollbackReportPlanRollback


class RollbackReportPlanRollback(TypedDict):
    backend: str
    environment: str
    release: Revision | None
    basis: str
    moves: dict[str, str]
    apps: dict[str, RollbackReportPlanRollbackAppsRestored]
    selected: list[str]


_RollbackReportPlanRollbackAppsRestored = TypedDict("_RollbackReportPlanRollbackAppsRestored", {
    "from": "str | None",
})


class RollbackReportPlanRollbackAppsRestored(_RollbackReportPlanRollbackAppsRestored):
    to: str | None


class RollbackReportReceipt(TypedDict):
    kind: Literal["receipt"]
    value: RunHandle


type Rollout = RolloutUnchanged | RolloutFirst | RolloutReplacement


class RolloutFirst(TypedDict):
    kind: Literal["first"]
    copies: dict[str, int]


class RolloutReplacement(TypedDict):
    steps: list[Step]
    kind: Literal["replacement"]
    bake: NotRequired[Bake | None]
    conflicts: NotRequired[dict[str, SchemaConflict]]
    interrupted: NotRequired[dict[str, list[Contention]]]


class RolloutUnchanged(TypedDict):
    kind: Literal["unchanged"]


class RotateInput(TypedDict, closed=True):
    environment: str
    addresses: NotRequired[list[str]]
    apply: NotRequired[bool]
    id: NotRequired[str | None]
    interrupt: NotRequired[bool]
    withdraw: NotRequired[bool]


type RotateReport = RotateReportPlan | RotateReportRotated


class RotateReportPlan(TypedDict):
    kind: Literal["plan"]
    value: RotateReportPlan2


class RotateReportPlan2(TypedDict):
    environment: str
    id: str | None
    phase: RotateReportPlan2Phase | str
    addresses: list[str]
    programs: dict[str, Interruption | str]
    machines: list[str]
    runs: list[AwaitedRun]
    backups: list[str]
    unsupported: dict[str, str]
    retained: list[str]
    refusals: dict[str, str]


type RotateReportPlan2Phase = Literal[
    "issuing",
    "moving",
    "retiring",
    "complete",
    "returning",
    "withdrawing",
    "withdrawn",
]


class RotateReportRotated(TypedDict):
    kind: Literal["rotated"]
    value: Rotated


class Rotated(TypedDict):
    environment: str
    id: str
    phase: RotateReportPlan2Phase | str
    addresses: list[str]
    apps: list[str]
    workloads: list[str]
    consumers: dict[str, list[str]]
    unrenewed: list[str]
    unsupported: dict[str, str]


class Rotation(TypedDict):
    cluster: str
    applied: bool


type Route = RouteName | str | RouteOwn | RouteLink | RouteInternet


class RouteInternet(TypedDict):
    internet: RouteInternetFields


RouteInternetFields = TypedDict("RouteInternetFields", {
    "from": "list[str] | None",
})


class RouteLink(TypedDict):
    link: Link


type RouteName = Literal["bridge", "loopback"]


class RouteOwn(TypedDict):
    own: RouteOwnFields


_RouteOwnFields = TypedDict("_RouteOwnFields", {
    "from": "str | None",
})


class RouteOwnFields(_RouteOwnFields):
    to: Attachment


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


class RouteTable(TypedDict):
    network: str
    subnets: list[str]
    routes: list[RouteTableRoutesRoute]
    inherited: list[RouteTableRoutesRoute]


class RouteTableRoutesRoute(TypedDict):
    destination: IpNet
    id: str
    nextHop: NextHop | None
    owned: bool
    ready: bool


type Run = Literal["continuous", "manual"]


class RunCancelInput(TypedDict, closed=True):
    id: str
    after: NotRequired[int | None]
    environment: NotRequired[str]


class RunEvent(TypedDict):
    attempt: int
    sequence: int
    at: str
    address: str
    phase: Phase


class RunFollowInput(TypedDict, closed=True):
    id: str
    after: NotRequired[int | None]
    environment: NotRequired[str]


class RunHandle(TypedDict):
    environment: str
    id: str


class RunReport(TypedDict):
    environment: str
    id: str
    status: RunState
    updatedAt: str
    supersedes: str | None
    cursor: int
    end: int | None
    events: list[RunEvent]


class RunResumeInput(TypedDict, closed=True):
    id: str
    after: NotRequired[int | None]
    environment: NotRequired[str]


type RunState = RunStateQueued | RunStateRunning | RunStateCancelling | RunStateSucceeded | RunStateFailed | RunStateCancelled


class RunStateCancelled(TypedDict):
    state: Literal["cancelled"]
    failure: Failure[ApplyReport] | None


class RunStateCancelling(TypedDict):
    state: Literal["cancelling"]


class RunStateFailed(TypedDict):
    state: Literal["failed"]
    failure: Failure[ApplyReport]


class RunStateQueued(TypedDict):
    state: Literal["queued"]


class RunStateRunning(TypedDict):
    state: Literal["running"]
    worker: str
    attempt: int


class RunStateSucceeded(TypedDict):
    state: Literal["succeeded"]
    result: ApplyReport


type Running = RunningVersion | RunningTask


class RunningTask(TypedDict):
    task: RunningTaskFields


class RunningTaskFields(TypedDict):
    uid: str
    progress: str


class RunningVersion(TypedDict):
    version: RunningVersionFields


class RunningVersionFields(TypedDict):
    copies: int


class S3Compatible(TypedDict):
    bucket: str
    endpoint: str
    """URL of the S3 API without the bucket, such as `https://fra1.digitaloceanspaces.com`."""
    region: str
    """Region that signs the requests, as the store documents it."""
    credential: NotRequired[str | None]
    """Credential variable prefix for the S3-compatible store."""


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
    time: str
    info: dict[str, SampleKeyValueKeyServerSampleInfoReading]
    databases: dict[str, Keyspace]


type SampleKeyValueKeyServerSampleInfoReading = int | bool | str


class SampleListing(TypedDict):
    listing: int


class SampleMetrics(TypedDict):
    metrics: list[JsonValue]


class SamplePooler(TypedDict):
    pooler: PoolerSample


class SamplePostgres(TypedDict):
    postgres: ServerSample


class SavedPlan(TypedDict):
    saved: EvidenceAttestedHolder
    revision: Revision
    fingerprint: str
    basis: Basis
    images: NotRequired[dict[str, PlannedImage]]
    releases: NotRequired[list[str]]


type ScalingCause = ScalingCauseDeclared | str | ScalingCauseTarget


type ScalingCauseDeclared = Literal["declared"]


class ScalingCauseTarget(TypedDict):
    target: ScalingCauseTargetTargetScalingTarget


type ScalingCauseTargetTargetScalingTarget = ScalingTargetCpu | ScalingTargetMemory | ScalingTargetRequests | ScalingCauseTargetTargetScalingTargetQueueAge
"""Use of the copies of a program, and the value to keep it at."""


class ScalingCauseTargetTargetScalingTargetQueueAge(TypedDict):
    """Age that the oldest job ready for the program may reach."""

    queueAge: Duration


type ScalingTarget = ScalingTargetCpu | ScalingTargetMemory | ScalingTargetRequests | ScalingTargetQueueAge
"""Use of the copies of a program, and the value to keep it at."""


class ScalingTargetCpu(TypedDict):
    """Part of its CPU limit that a copy uses, at most 0.9."""

    cpu: float


class ScalingTargetMemory(TypedDict):
    """Part of its memory limit that a copy uses, at most 0.9."""

    memory: float


class ScalingTargetQueueAge(TypedDict):
    """Age that the oldest job ready for the program may reach."""

    queueAge: str


class ScalingTargetRequests(TypedDict):
    """Requests per second that a copy gets."""

    requests: float


class Schedule(TypedDict):
    """A calendar command, with rules for runs missed during downtime and runs due while another is still active."""

    cron: str
    """Five-field cron expression with an optional time zone, such as `0 2 * * * [Europe/Vienna]`. The default zone is UTC."""
    missed: MissedTimes | str
    """Run the newest missed time, all missed times, or skip missed times."""
    overlap: Overlap | str
    """Skip a run when another is active, wait for the earlier one, or allow both to run."""


class Schema(TypedDict):
    owner: str
    digest: str
    instance: NotRequired[str | None]


type SchemaAuthority = Literal["read", "reconcile"]


type SchemaConflict = SchemaConflictUnrecorded | str | SchemaConflictIncompatible


class SchemaConflictIncompatible(TypedDict):
    incompatible: list[str]


type SchemaConflictUnrecorded = Literal["unrecorded"]


type Scope = Literal["user", "system"]
"""User or system service manager scope."""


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


type SealedFileIdentity = str | SealedFileIdentityFile
"""Location of the age post-quantum identity that opens the sealed file."""


class SealedFileIdentityFile(TypedDict):
    file: str
    """Identity file relative to the engine user's home directory."""


type SearchInterruption = Literal["time", "nodes"]


class Secret(TypedDict):
    name: NotRequired[str | None]
    """Name of the entry. Omit it in an app setting to read the variable scoped to the app and its key, or in a build secret to read the entry with the name of that secret."""


type SecretSource = SecretSourceEnvironmentSecrets | SecretSourceSealedFile | SecretSourceDopplerProject | SecretSourceAwsSecretsManager | SecretSourceGoogleSecretManager | SecretSourceAzureKeyVault | SecretSourceOpenBao
"""Existing source of named secret values. The definition holds locations and credential variable names."""


SecretSourceAwsSecretsManager = TypedDict("SecretSourceAwsSecretsManager", {
    "aws.secretsManager": "SecretSourceAwsSecretsManagerFields",
})
"""An AWS Secrets Manager secret holding a JSON object of string values."""


class SecretSourceAwsSecretsManagerFields(TypedDict):
    secret: str
    """Secret name or ARN."""
    credential: NotRequired[str | None]
    """Credential variable prefix. Omit to allow the machine's AWS identity."""
    region: NotRequired[str | None]
    """AWS region. Omit to use the region of the active AWS configuration."""
    stage: NotRequired[str | None]
    """Version stage. Omit to read AWSCURRENT."""


SecretSourceAzureKeyVault = TypedDict("SecretSourceAzureKeyVault", {
    "azure.keyVault": "SecretSourceAzureKeyVaultFields",
})
"""An Azure Key Vault secret holding a JSON object of string values."""


class SecretSourceAzureKeyVaultFields(TypedDict):
    vault: str
    secret: str
    credential: NotRequired[str | None]
    """Credential variable prefix. Omit to allow the machine's Azure identity."""
    version: NotRequired[str | None]
    """Version identifier. Omit to read the current version."""


SecretSourceDopplerProject = TypedDict("SecretSourceDopplerProject", {
    "doppler.project": "SecretSourceDopplerProjectFields",
})
"""Secret values of an existing Doppler project and config."""


class SecretSourceDopplerProjectFields(TypedDict):
    project: str
    config: str
    token: NotRequired[str | None]
    """Variable holding the Doppler token. Omit to read `DOPPLER_TOKEN`."""


class SecretSourceEnvironmentSecrets(TypedDict):
    """Read from the engine's process environment. Supplier and state clients can also use the machine's cloud identity."""

    environmentSecrets: SecretSourceEnvironmentSecretsFields


class SecretSourceEnvironmentSecretsFields(TypedDict):
    pass


SecretSourceGoogleSecretManager = TypedDict("SecretSourceGoogleSecretManager", {
    "google.secretManager": "SecretSourceGoogleSecretManagerFields",
})
"""A Google Secret Manager version holding a JSON object of string values."""


class SecretSourceGoogleSecretManagerFields(TypedDict):
    secret: str
    """Full secret resource name, such as projects/my-project/secrets/application."""
    credential: NotRequired[str | None]
    """Credential variable prefix. Omit to allow Google Application Default Credentials."""
    endpoint: NotRequired[str | None]
    """API endpoint for a regional secret. Omit to use the global endpoint."""
    version: NotRequired[str | None]
    """Version number or alias. Omit to read latest."""


class SecretSourceOpenBao(TypedDict):
    """An OpenBao KV v2 entry holding string values."""

    openBao: SecretSourceOpenBaoFields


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


class SecretSourceSealedFile(TypedDict):
    """An age file relative to the project folder, holding a JSON object of string values."""

    sealedFile: SecretSourceSealedFileFields


class SecretSourceSealedFileFields(TypedDict):
    file: str
    identity: SealedFileIdentity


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


type SelectedArchive = SelectedArchiveArchive | SelectedArchiveContinuous


class SelectedArchiveArchive(TypedDict):
    data: Data
    kind: Literal["archive"]
    archive: str
    taken: str


class SelectedArchiveContinuous(TypedDict):
    data: Data
    kind: Literal["continuous"]
    until: str
    timeline: int
    baseBackup: str


type Selection = SelectionWorkloads | str | SelectionObsolete


class SelectionObsolete(TypedDict):
    obsolete: SelectionObsoleteFields


class SelectionObsoleteFields(TypedDict):
    data: list[str]


type SelectionWorkloads = Literal["workloads"]


type Selector = SelectorDatabase | SelectorResource


class SelectorDatabase(TypedDict):
    database: Database


class SelectorResource(TypedDict):
    resource: str


type SelfHostedService = Literal["redis", "rustfs"]
"""Self-hosted service implementation that replaces the default for its category."""


class Server(TypedDict):
    engine: Software
    version: str | None
    capacity: Capacity | None
    state: ServerState | None
    role: Role | str
    network: ServerNetwork | None
    sources: list[Source] | None
    endpoints: list[Endpoint]
    administrator: NotRequired[AdministratorLogin | None]
    createdAt: NotRequired[str | None]
    expiresAt: NotRequired[str | None]
    parent: NotRequired[str | None]
    zone: NotRequired[str | None]


type ServerAdmission = ServerAdmissionName | str | ServerAdmissionListed


class ServerAdmissionListed(TypedDict):
    listed: ServerAdmissionListedFields


class ServerAdmissionListedFields(TypedDict):
    sources: list[Source]
    awaited: list[str]
    removed: list[Source]
    adopts: bool


type ServerAdmissionName = Literal["everyone", "defaultSecurityGroup"]


class ServerArchive(TypedDict):
    instance: str
    intervals: list[RecoverableInterval]
    problems: NotRequired[list[str]]


class ServerBranch(TypedDict):
    environment: str
    offering: HostedService
    major: int
    archive: ObjectReference
    archives: dict[str, BranchedArchive]
    expires: str
    longest: str | None


class ServerNetwork(TypedDict):
    id: str
    dnsZone: NotRequired[str | None]
    public: NotRequired[bool]


class ServerRecovery(TypedDict):
    target: RecoveryTarget
    timeline: int
    reaches: str
    backup: BaseBackup


class ServerRecoveryWithdrawal(TypedDict):
    id: str
    backend: str
    environment: str
    instance: str
    machine: str
    keepsRecovered: bool


class ServerReturn(TypedDict):
    id: str
    backend: str
    environment: str
    instance: str
    machine: str
    owners: list[str]
    successor: JsonValue
    keepUntil: str
    unsent: NotRequired[list[str]]


class ServerSample(TypedDict):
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


type ServerState = ServerStateDeleting | str | str


type ServerStateDeleting = Literal["deleting"]


class Service(TypedDict):
    name: str
    category: ServiceKind
    shares: list[Share]
    hosting: Hosting
    major: int | None
    bridge: dict[str, str]
    proxy: str | None
    ready: dict[str, Ready]
    roles: dict[str, dict[str, list[str]]]
    cpus: NotRequired[float | None]
    declared: NotRequired[str | None]
    memory: NotRequired[str | None]
    settings: NotRequired[dict[str, SettingValue]]
    volume: NotRequired[str | None]


type ServiceEngine = Literal["postgres", "valkey", "redis", "seaweedfs", "rustfs", "traefik", "zitadel", "cloudflared"]


class ServiceId(TypedDict):
    name: str
    scope: Scope | str


type ServiceKind = ServiceKindName | str | ResourceKind | str


type ServiceKindName = Literal["queue", "process", "reverse-proxy"]


class ServiceLevelObjective(TypedDict):
    name: str
    target: float
    window: Duration
    interval: Duration


type ServiceReload = Literal["notify"] | Reload
"""How a daemon takes up a changed file while it runs."""


class ServiceStatus(TypedDict):
    process: ProcessState
    active: ActiveState | str | None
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


class Session(TypedDict):
    pid: int
    database: str | None
    role: str | None
    application: str | None
    status: BackendStatus | None
    transaction_duration: float | None
    statement_duration: float | None


type SessionState = Literal[
    "starting",
    "active",
    "idle",
    "idle in transaction",
    "idle in transaction (aborted)",
    "fastpath function call",
    "disabled",
    "unknown",
]


class SettingChanges(TypedDict):
    reload: list[str]
    restart: list[str]
    reconnect: list[str]
    loaded: bool


type SettingValue = str | int | bool
"""Text, a whole number or a boolean."""


type Settlement = SettlementName | str | SettlementKept | SettlementUnavailable


class SettlementKept(TypedDict):
    kept: SettlementKeptKeptReason


type SettlementKeptKeptReason = SettlementKeptKeptReasonName | str | SettlementKeptKeptReasonData | SettlementKeptKeptReasonStored | SettlementKeptKeptReasonUnrecorded | SettlementKeptKeptReasonAttached | SettlementKeptKeptReasonShared | SettlementKeptKeptReasonArchived | SettlementKeptKeptReasonProtected | SettlementKeptKeptReasonGranted | SettlementKeptKeptReasonRestoring | SettlementKeptKeptReasonHolding | SettlementKeptKeptReasonCrossed | SettlementKeptKeptReasonMoving | SettlementKeptKeptReasonUnretired | SettlementKeptKeptReasonUnnamed | SettlementKeptKeptReasonStated


class SettlementKeptKeptReasonArchived(TypedDict):
    archived: SettlementKeptKeptReasonArchivedFields


class SettlementKeptKeptReasonArchivedFields(TypedDict):
    store: str
    prefix: str


class SettlementKeptKeptReasonAttached(TypedDict):
    attached: list[str]


class SettlementKeptKeptReasonCrossed(TypedDict):
    crossed: list[str]


class SettlementKeptKeptReasonData(TypedDict):
    data: list[str]


class SettlementKeptKeptReasonGranted(TypedDict):
    granted: SettlementKeptKeptReasonGrantedFields


class SettlementKeptKeptReasonGrantedFields(TypedDict):
    object: str
    users: list[str]


class SettlementKeptKeptReasonHolding(TypedDict):
    holding: list[str]


class SettlementKeptKeptReasonMoving(TypedDict):
    moving: list[str]


type SettlementKeptKeptReasonName = Literal[
    "declared",
    "session",
    "ingress",
    "ingress-owner",
    "recovery",
    "transition",
    "unidentified",
    "auto-remove",
    "vanished",
    "undeclared",
    "ordered",
]


class SettlementKeptKeptReasonProtected(TypedDict):
    protected: str


class SettlementKeptKeptReasonRestoring(TypedDict):
    restoring: list[str | Retention]


class SettlementKeptKeptReasonShared(TypedDict):
    shared: str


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


type SettlementName = Literal["removed", "absent", "forgotten", "released", "emptied"]


class SettlementUnavailable(TypedDict):
    unavailable: str


type Severity = Literal["info", "warning", "error", "critical"]


type Share = ShareDatabase | ShareBucket | SharePrefix | ShareIdentity


class ShareBucket(TypedDict):
    owner: str
    name: str
    replicas: int
    public: bool
    expire: str | None
    lock: bool
    origins: list[str]
    kind: Literal["bucket"]
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""


type ShareCredentials = ShareCredentialsLogin | ShareCredentialsKey


class ShareCredentialsKey(TypedDict):
    key: ShareCredentialsKeyFields


class ShareCredentialsKeyFields(TypedDict):
    id: str
    secret: str


class ShareCredentialsLogin(TypedDict):
    login: ShareCredentialsLoginFields


class ShareCredentialsLoginFields(TypedDict):
    password: str


class ShareDatabase(TypedDict):
    owner: str
    name: str
    replicas: int
    kind: Literal["database"]
    extensions: list[Extension]
    settings: dict[str, SettingValue]
    structure: Structure | None
    limits: PostgresLimits
    messages: list[MessageBinding]
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""


class ShareIdentity(TypedDict):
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


class SharePrefix(TypedDict):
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


class SharedFilesystem(TypedDict):
    """Filesystem that several machines mount over NFS. State it as `storage` of a volume."""

    id: str
    source: FilesystemSource
    """Disk of this environment, directory of an NFS server outside it, or filesystem of a supplier."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""


type Side = Literal["above", "below"]


type Signal = Literal["HUP", "INT", "QUIT", "KILL", "USR1", "USR2", "TERM", "WINCH"]
"""Shutdown signal name without the `SIG` prefix."""


class SignalLimit(TypedDict):
    age: str
    """Maximum age from receipt."""
    backlog: str
    """Maximum compressed bytes awaiting export per destination. Oldest deliveries drop first."""
    size: NotRequired[str | None]
    """Maximum total compressed payload bytes. Omit to limit by age alone."""


class SignalRetention(TypedDict):
    metrics: SignalLimit
    logs: SignalLimit
    traces: SignalLimit


class Silence(TypedDict):
    definition: str
    rule: str | None
    subject: dict[str, str]
    until: str
    created: str
    reason: str | None


type Skip = Literal["missed", "overlap", "removed", "recovery"]


type SlotState = SlotStateName | str | SlotStateInvalid


class SlotStateInvalid(TypedDict):
    invalid: str


type SlotStateName = Literal["active", "synced", "inactive"]


class Snapshot(TypedDict):
    bytes: int | None
    source: str | None
    created_at: str | None
    kind: NotRequired[str | None]


type SnapshotSource = str
"""Disk to capture. For a snapshot that already exists, a machine in its account and location also locates it."""


type Software = OfferEngine | str | str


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


type Spacing = Literal["linear", "logarithmic"]


class Ssh(TypedDict):
    """Existing machine reached over SSH. The login user must have passwordless sudo. By default, use the private key stored under the machine name."""

    host: str
    """Hostname or IP address of the SSH server."""
    port: NotRequired[int | None]
    """SSH port. Defaults to 22."""
    user: NotRequired[str | None]
    """SSH username. Defaults to `root`."""


class SshAlgorithms(TypedDict):
    """SSH algorithm preferences by category. Empty lists use the engine defaults."""

    keyExchange: list[str]
    hostKey: list[str]
    cipher: list[str]
    mac: list[str]
    compression: list[str]


type SshIdentity = SshIdentitySshAgent | SshIdentitySshCertificate
"""Alternative SSH credentials for signing in to the machine."""


class SshIdentitySshAgent(TypedDict):
    """Authenticate through a local SSH agent."""

    sshAgent: SshIdentitySshAgentFields


class SshIdentitySshAgentFields(TypedDict):
    key: NotRequired[str | None]
    """OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent."""
    socket: NotRequired[str | None]
    """SSH agent socket path. Defaults to `SSH_AUTH_SOCK`."""


class SshIdentitySshCertificate(TypedDict):
    """OpenSSH user certificate for the private key stored under the machine name."""

    sshCertificate: SshIdentitySshCertificateFields


class SshIdentitySshCertificateFields(TypedDict):
    certificate: str
    """Contents of the OpenSSH user certificate file, usually named `-cert.pub`."""


type Stage = Literal["workload", "service-frontend", "service"]


class Standby(TypedDict):
    receiver: WalReceiverStatus | str | None
    is_disconnected: bool
    is_paused: bool
    replay_backlog_bytes: int | None
    replay_delay: float | None


class Standbys(TypedDict):
    """PostgreSQL servers that repeat every change of the writer, the one server that apps write to. Each holds all of its data, on a machine of its own."""

    count: int
    """Number of standbys. The instance takes one machine more, for the writer."""
    synchronous: int
    """Standbys that must have a commit on disk before the app hears that it succeeded, up to `count`. Defaults to 0, where no commit waits and the last ones can be lost with the writer. From 1 on, losing the writer loses no such commit, but writes wait while fewer standbys answer. State fewer than `count`, so that one can fail without stopping them."""
    failover: NotRequired[Failover | None]
    """How a standby takes the place of a lost writer. Defaults to `lossless` with `synchronous`, and to `manual` without it."""


type Start = Literal["boot", "login", "manual"]
"""When a daemon starts."""


type State = Literal["pending", "active", "stale", "deleting"]


class StateAdoptInput(TypedDict, closed=True):
    environment: str
    machine: str


class StateAuthorityInput(TypedDict, closed=True):
    environment: str


type StateDestination = StateDestinationLocal | Store


type StateDestinationLocal = Literal["local"]


class StateHistory(TypedDict):
    environment: str
    revisions: list[Committed]


class StateHistoryInput(TypedDict, closed=True):
    environment: str
    limit: NotRequired[int | None]


class StateInspectInput(TypedDict, closed=True):
    environment: str


class StateMoveInput(TypedDict, closed=True):
    to: StateDestination


class StateRecord(TypedDict):
    basis: str
    revisions: list[Committed]
    pending: DeploymentIdentity | None
    applied: DeploymentIdentity | None
    objects: dict[str, str]
    records: dict[str, StateRecordRecordsRecord]
    contents: WithheldSnapshot
    rotation: NotRequired[Rotated | None]


class StateRecordRecordsRecord(TypedDict):
    current: StateRecordRecordsRecordCurrentRequest | None
    abandoned: list[StateRecordRecordsRecordCurrentRequest]
    latest: StateRecordRecordsRecordCurrentRequest | None


class StateRecordRecordsRecordCurrentRequest(TypedDict):
    id: str
    at: str
    release: str | None
    action: Action | str
    work: JsonValue
    inputs: dict[str, ObjectReference]
    dependencies: list[str]
    references: list[str]
    scope: str | None
    protected: bool
    basis: str | None
    receipt: str | None
    outcome: StateRecordRecordsRecordCurrentRequestOutcome | None
    has_ordered: NotRequired[bool]
    orders: NotRequired[list[JsonValue]]
    waiting: NotRequired[Waiting | None]
    withdrawal: NotRequired[StateRecordRecordsRecordCurrentRequestWithdrawal | None]


class StateRecordRecordsRecordCurrentRequestOutcome(TypedDict):
    at: str
    result: ResultOfOutputsOrString


type StateRecordRecordsRecordCurrentRequestWithdrawal = StateRecordRecordsRecordCurrentRequestWithdrawalSuperseded | str | StateRecordRecordsRecordCurrentRequestWithdrawalRequested


class StateRecordRecordsRecordCurrentRequestWithdrawalRequested(TypedDict):
    requested: str


type StateRecordRecordsRecordCurrentRequestWithdrawalSuperseded = Literal["superseded"]


class StateRepairInput(TypedDict, closed=True):
    environment: str
    machine: NotRequired[str | None]


class StateSettleInput(TypedDict, closed=True):
    environment: str
    request: str
    absent: NotRequired[bool]
    id: NotRequired[str | None]


class StateShareInput(TypedDict, closed=True):
    readers: str


class StateUnlockInput(TypedDict, closed=True):
    environment: str
    addresses: NotRequired[list[str]]


class Statement(TypedDict):
    provider: Provider
    billingPeriod: RangeOfString
    charges: list[StatementChargesCharge]
    omissions: list[str]
    """What the statement leaves out although it read every amount it can."""
    failures: list[str]
    """Reads that failed, whose charges can be missing."""
    balances: NotRequired[list[Balance]]
    billingAccountIds: NotRequired[list[str]]
    """Accounts that pay the charges. A Google Cloud project has several after it moved between them."""
    projectBilling: NotRequired[ProjectBilling | None]
    subscriptions: NotRequired[list[Subscription]]


class StatementChargesCharge(TypedDict):
    chargePeriodStart: str
    chargeCategory: ChargeCategory | str
    billedCost: str
    billingCurrency: str
    consumedQuantity: str | None
    consumedUnit: str | None
    serviceName: str | None
    regionId: str | None
    skuId: str | None
    resourceId: str | None
    owner: Owner | None
    resourceGroup: str | None
    subAccountId: str | None
    chargeDescription: str | None
    estimated: bool


class StaticRoute(TypedDict):
    """Range of addresses that a subnet reaches through a machine of its network."""

    to: IpNet
    via: str
    """The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet."""


class Statistics(TypedDict):
    at: str
    runs_schedules: bool
    queues: list[QueueStatistics]
    streams: list[StreamStatistics]
    consumer_groups: list[GroupStatistics]
    outboxes: list[OutboxStatistics]
    workers: list[WorkerStatistics]


type Status = StatusName | str | StatusUnrecorded | StatusRecorded | StatusLost


class StatusLost(TypedDict):
    lost: ObjectReference


type StatusName = Literal["unordered", "unconfirmed"]


class StatusRecorded(TypedDict):
    recorded: StatusRecordedFields


class StatusRecordedFields(TypedDict):
    object: ObjectReference
    server: StatusUnrecordedUnrecordedObservation


class StatusUnrecorded(TypedDict):
    unrecorded: StatusUnrecordedUnrecordedObservation


class StatusUnrecordedUnrecordedObservation(TypedDict):
    identity: Identity
    location: ObservationLocation
    ready: bool
    observed: Server
    failure: NotRequired[str | None]
    name: NotRequired[str | None]
    owner: NotRequired[Owner | None]
    revision: NotRequired[str | None]


type Stays = StaysName | str | StaysProtected | StaysLent


class StaysLent(TypedDict):
    lent: StaysLentFields


class StaysLentFields(TypedDict):
    object: str
    users: list[str]


type StaysName = Literal["undeclared", "data", "awaited", "read", "former"]


class StaysProtected(TypedDict):
    protected: str


class Step(TypedDict):
    weight: float
    copies: dict[str, VersionCopies]
    undecided: NotRequired[Undecided | None]


class Stop(TypedDict):
    """Shutdown signal and time before forced termination."""

    within: str
    """Grace period before forced termination. Defaults to 10 seconds."""
    signal: NotRequired[Signal | str | None]
    """Initial shutdown signal. Defaults to `TERM` or the container image's stop signal."""


type Storage = StorageIncluded | StorageLocal | StorageAttachmentLimit


StorageAttachmentLimit = TypedDict("StorageAttachmentLimit", {
    "attachment-limit": "StorageAttachmentLimitFields",
})


class StorageAttachmentLimitFields(TypedDict):
    total_bytes: int
    devices: int | None


type StorageDisposition = Literal["retain", "delete"]


class StorageIncluded(TypedDict):
    included: int


class StorageLocal(TypedDict):
    local: int


type Store = StoreAwsS3 | StoreCloudflareR2 | StoreBackblazeB2 | StoreGoogleStorage | StoreAzureBlob | StoreS3Compatible | StorePostgresStore
"""Existing store for remote state or backups."""


StoreAwsS3 = TypedDict("StoreAwsS3", {
    "aws.s3": "AwsS3",
})
"""An existing Amazon S3 bucket."""


StoreAzureBlob = TypedDict("StoreAzureBlob", {
    "azure.blob": "AzureBlob",
})
"""Existing Azure Blob Storage container."""


StoreBackblazeB2 = TypedDict("StoreBackblazeB2", {
    "backblaze.b2": "AccountBucket",
})
"""Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials."""


StoreCloudflareR2 = TypedDict("StoreCloudflareR2", {
    "cloudflare.r2": "AccountBucket",
})
"""Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials."""


StoreGoogleStorage = TypedDict("StoreGoogleStorage", {
    "google.storage": "AccountBucket",
})
"""Existing Google Cloud Storage bucket."""


class StorePostgresStore(TypedDict):
    """Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`."""

    postgresStore: PostgresStore


class StoreS3Compatible(TypedDict):
    """Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`."""

    s3Compatible: S3Compatible


class StoredBatch(TypedDict):
    sequence: int
    received: str
    batch: Batch
    traces: list[str]


class StoredSeries(TypedDict):
    name: str
    unit: str
    instrument: Instrument | str
    resource: dict[str, JsonValue]
    attributes: dict[str, JsonValue]
    samples: list[CopyUsageReadingSample]


class StoredSignal(TypedDict):
    signal: TelemetrySignal | str
    sequence: int | None


class Stream(TypedDict):
    """A stream with separate retained history and an optional transactional publishing database."""

    keep: str
    """Time to keep an entry, read or not. Defaults to 7 days."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    database: NotRequired[str | None]
    """The app's PostgreSQL request it publishes from. Omit to use the app's only PostgreSQL request."""
    entriesPerPartition: NotRequired[int | None]
    """Entries stored together in one partition. `keep` and `size` remove whole partitions. Defaults to 200,000."""
    message: NotRequired[JsonValue | None]
    """Type of each record's payload, which the generated connection of each app carries. Without one, a payload is any JSON value."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    size: NotRequired[str | None]
    """Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit."""


class StreamOrigin(TypedDict):
    group: str
    position: int


class StreamStatistics(TypedDict):
    name: str
    paused: bool
    retired: bool
    next_position: int
    partition_size: int
    pending: int


class Structure(TypedDict):
    """SQL schema directory and reconciliation options."""

    folder: str
    """SQL directory relative to the application source."""
    lockTimeout: str
    """Longest time the app waits for a change of the schema. A change that finds no moment for its lock in that time tries again. Defaults to 3 seconds."""
    renames: dict[str, Renamed]
    """New names by the former identity of an object as a plan prints it, such as `public.orders.note` or `public.total(integer)`. While a release that knows the former name can still run, both names work. Several former names can lead to one, for environments at different releases. Entries can stay after the rename."""
    allow: StructureAllow
    """Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused."""
    partitions: dict[str, Partitioning]
    """Tables partitioned by range whose partitions are created ahead of time and dropped by age. The SQL directory declares the table without partitions."""


StructureAllow = TypedDict("StructureAllow", {
    "alter-column-type": "NotRequired[list[str]]",
    "drop-column": "NotRequired[list[str]]",
    "drop-schema": "NotRequired[list[str]]",
    "drop-sequence": "NotRequired[list[str]]",
    "drop-table": "NotRequired[list[str]]",
    "drop-type": "NotRequired[list[str]]",
    "expose-rows": "NotRequired[list[str]]",
    "restart-sequence": "NotRequired[list[str]]",
})
"""Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused."""


class Subject(TypedDict):
    service: str
    name: str


class Subnet(TypedDict):
    """Address range of a network, with the machines and routes in it."""

    cidr: IpNet
    """Range of the subnet inside a block of its network. New subnets take `/16` to `/28` at AWS and DigitalOcean, and up to `/29` at Azure and Google Cloud."""
    machines: list[str]
    """Machines with an address in the subnet, and pools whose members get one. A provider's machine joins one subnet."""
    routes: list[StaticRoute]
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    ipv6: NotRequired[Ipv6Access | str | None]
    """Give the subnet an IPv6 range beside its `cidr`, at AWS or Google Cloud. Google Cloud never takes it back."""
    location: NotRequired[str | None]
    """AWS Availability Zone or Google Cloud region of the subnet, required for a new one. Omit it at other providers."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    nat: NotRequired[Nat | None]
    """NAT gateway for outbound traffic from this IPv4 subnet."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""


class Subscription(TypedDict):
    id: str
    name: str | None
    status: str | None
    billingPeriod: int | None
    billingPeriodUnit: str | None
    currencyCode: str | None
    totalPrice: str | None
    renewalPrice: str | None
    isAutoRenewed: bool | None
    createdAt: str | None
    expiresAt: str | None
    nextBillingAt: str | None
    upgradePrices: list[UpgradePrice] | None


_SuggestedArguments = TypedDict("_SuggestedArguments", {
    "in": "NotRequired[SuggestedPlace | None]",
})


class SuggestedArguments(_SuggestedArguments):
    environment: str


type SuggestedCall = SuggestedCallPlan | SuggestedCallDestroy | SuggestedCallStateInspect | SuggestedCallStateHistory | SuggestedCallStateRepair | SuggestedCallBackupList | SuggestedCallReleaseStatus | SuggestedCallRunResume | SuggestedCallRunCancel


class SuggestedCallBackupList(TypedDict):
    name: Literal["backup-list"]
    arguments: SuggestedArguments


class SuggestedCallDestroy(TypedDict):
    name: Literal["destroy"]
    arguments: SuggestedRemoval


class SuggestedCallPlan(TypedDict):
    name: Literal["plan"]
    arguments: SuggestedArguments


class SuggestedCallReleaseStatus(TypedDict):
    name: Literal["release-status"]
    arguments: SuggestedArguments


class SuggestedCallRunCancel(TypedDict):
    name: Literal["run-cancel"]
    arguments: SuggestedRun


class SuggestedCallRunResume(TypedDict):
    name: Literal["run-resume"]
    arguments: SuggestedRun


class SuggestedCallStateHistory(TypedDict):
    name: Literal["state-history"]
    arguments: SuggestedArguments


class SuggestedCallStateInspect(TypedDict):
    name: Literal["state-inspect"]
    arguments: SuggestedArguments


class SuggestedCallStateRepair(TypedDict):
    name: Literal["state-repair"]
    arguments: SuggestedArguments


class SuggestedPlace(TypedDict):
    directory: str


_SuggestedRemoval = TypedDict("_SuggestedRemoval", {
    "in": "NotRequired[SuggestedPlace | None]",
})


class SuggestedRemoval(_SuggestedRemoval):
    environment: str
    delete: NotRequired[list[str]]
    workloads: NotRequired[bool]


_SuggestedRun = TypedDict("_SuggestedRun", {
    "in": "NotRequired[SuggestedPlace | None]",
})


class SuggestedRun(_SuggestedRun):
    id: str
    environment: str


class Summary(TypedDict):
    environment: str
    production: str
    template: str
    pull: int
    repository: int
    revision: str
    expires: str
    phase: SummaryPhase | str
    urls: list[str]


type SummaryPhase = Literal["preparing", "ready", "removing"]
"""Auto-generated discriminant enum variants"""


class Supervision(TypedDict):
    """Startup, restart, readiness, liveness and shutdown settings for a daemon."""

    start: Start | str
    """Start automatically at login for user daemons and at boot for system daemons."""
    restart: Restart | str
    """Restart policy after exit. Daemons restart after failure by default."""
    attempts: Attempts
    """Maximum number of start attempts. Unlimited by default."""
    stop: Stop
    """Shutdown signal and grace period."""
    live: NotRequired[Liveness | None]
    """How its machine tells that the daemon hangs, and restarts it: a probe that has passed before, or the time after which systemd misses its notification. Ask the program alone, as a probe that asks a database restarts the daemon when the database is down. Local runs do not probe."""
    ready: NotRequired[Readiness | None]
    """Readiness probe. A daemon is ready at startup by default."""
    reload: NotRequired[ServiceReload | None]
    """How the daemon takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. `notify` needs `ready` to be `notify` as well."""


class Survey(TypedDict):
    managed: list[str]
    resources: list[Surveyed]
    absent: NotRequired[list[str]]
    failures: NotRequired[list[str]]


class Surveyed(TypedDict):
    identity: Identity
    location: ObservationLocation
    ready: bool
    observed: ObservationObservedMachine
    holder: SurveyedHolder
    declared: NotRequired[list[list[str | SyncStatus]]]
    failure: NotRequired[str | None]
    name: NotRequired[str | None]
    owner: NotRequired[Owner | None]
    requested: NotRequired[str | None]
    revision: NotRequired[str | None]


type SurveyedHolder = SurveyedHolderName | str | SurveyedHolderAnother | SurveyedHolderOther


class SurveyedHolderAnother(TypedDict):
    another: str


type SurveyedHolderName = Literal["project", "nobody", "unrecorded"]


class SurveyedHolderOther(TypedDict):
    other: str


type SuspendTimeout = SuspendTimeoutNever | str | SuspendTimeoutAfter


class SuspendTimeoutAfter(TypedDict):
    after: str


type SuspendTimeoutNever = Literal["never"]


class Swap(TypedDict):
    totalBytes: int
    freeBytes: int


type SyncState = Literal["async", "potential", "sync", "quorum", "unknown"]


type SyncStatus = SyncStatusName | str | SyncStatusRefused


type SyncStatusName = Literal["synced", "progressing", "out-of-sync"]


class SyncStatusRefused(TypedDict):
    refused: Refusal


class SystemPackages(TypedDict):
    builder: list[str]
    runtime: list[str]


class TakenSnapshot(TypedDict):
    name: str
    taken: str
    isComplete: bool


type Target = TargetResource | TargetContainer | TargetNetwork | TargetVolume | TargetProgram


class TargetContainer(TypedDict):
    container: TargetContainerFields


class TargetContainerFields(TypedDict):
    machine: str
    name: str
    id: str


class TargetNetwork(TypedDict):
    network: TargetNetworkFields


class TargetNetworkFields(TypedDict):
    machine: str
    name: str
    id: str


class TargetProgram(TypedDict):
    program: TargetProgramFields


class TargetProgramFields(TypedDict):
    cluster: str
    name: str


class TargetResource(TypedDict):
    resource: str


class TargetVolume(TypedDict):
    volume: TargetVolumeFields


class TargetVolumeFields(TypedDict):
    machine: str
    name: str


class TaskRun(TypedDict):
    purpose: Purpose
    target: str | None
    id: str
    at: str
    timeout: str | None
    exit: Exit | None


class Telemetry(TypedDict):
    """OpenTelemetry collector that receives the metrics, logs and traces of every app."""

    endpoint: str
    """Collector base URL. HTTP exporters append the path for each signal."""
    headers: dict[str, str]
    """Request headers the collector asks for, such as an API key, each with the name of the secret that holds its value. No plan, state or log shows the value."""
    logs: NotRequired[Otlp | None]
    """Destination of logs. Defaults to the collector."""
    metrics: NotRequired[Otlp | None]
    """Destination of metrics. Defaults to the collector."""
    protocol: NotRequired[OtlpProtocol | str | None]
    """Export transport. Defaults to OTLP over HTTP with binary protobuf."""
    request: NotRequired[str | None]
    """Maximum export request size. Defaults to 64 MiB."""
    response: NotRequired[str | None]
    """Maximum collector response size. Defaults to 4 MiB."""
    traces: NotRequired[Otlp | None]
    """Destination of traces. Defaults to the collector."""


class TelemetryAlert(TypedDict):
    rule: str
    subject: dict[str, str]
    state: AlertState | str
    severity: Severity | str
    since: str | None
    evidence: ThresholdState


class TelemetryAlertInput(TypedDict, closed=True):
    environment: str
    end: NotRequired[list[str]]
    history: NotRequired[str | None]
    until: NotRequired[str | None]
    webhook: NotRequired[str | None]
    webhookTimeout: NotRequired[str]


class TelemetryException(TypedDict):
    kind: str | None
    function: str | None
    file: str | None
    frame: str | None
    message: str | None


class TelemetryProbeInput(TypedDict, closed=True):
    name: str
    location: str
    namespace: str
    environment: str
    endpoint: str
    every: NotRequired[str]
    expectFrom: NotRequired[str | None]
    expectTo: NotRequired[str | None]
    headers: NotRequired[list[str]]
    history: NotRequired[str | None]
    method: NotRequired[str | None]
    timeout: NotRequired[str | None]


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


class TelemetryReleasesInput(TypedDict, closed=True):
    environment: str
    history: NotRequired[str | None]
    otlp: NotRequired[bool]


class TelemetryRetentionInput(TypedDict, closed=True):
    abandon: NotRequired[str | None]
    age: NotRequired[str | None]
    checks: NotRequired[str | None]
    history: NotRequired[str | None]
    signal: NotRequired[TelemetrySignal | None]


class TelemetryServeInput(TypedDict, closed=True):
    bind: NotRequired[str]
    history: NotRequired[str | None]
    inFlight: NotRequired[int | None]
    otlp: NotRequired[str | None]
    requestBytes: NotRequired[str | None]
    requestTimeout: NotRequired[str | None]


type TelemetrySignal = Literal["metrics", "logs", "traces"]


class TelemetrySloInput(TypedDict, closed=True):
    objective: str
    name: str
    location: str
    namespace: str
    environment: str
    target: float
    alerts: NotRequired[list[str]]
    every: NotRequired[str]
    history: NotRequired[str | None]
    until: NotRequired[str | None]
    webhook: NotRequired[str | None]
    webhookTimeout: NotRequired[str]
    window: NotRequired[str]


class Term(TypedDict):
    id: str
    """Name of the term in an order."""
    amount: str
    """Amount of each renewal."""
    count: int
    period: RatePeriod | str
    firstAmount: NotRequired[str | None]
    """Amount of the first term, when it differs."""


type Threshold = ThresholdLimit | ThresholdAbsent


class ThresholdAbsent(TypedDict):
    absent: ThresholdAbsentFields


class ThresholdAbsentFields(TypedDict):
    held: Duration


class ThresholdLimit(TypedDict):
    limit: Limit


class ThresholdState(TypedDict):
    threshold: Threshold
    latest: list[str | float] | None


_TierRate = TypedDict("_TierRate", {
    "from": "str",
})


class TierRate(_TierRate):
    amount: str


class TimeoutSeconds(TypedDict):
    tcp: int | None
    udp: int | None
    icmp: int | None


class Trace(TypedDict):
    id: str
    start: str
    duration_ns: int
    spans: list[TraceSpan]
    events: list[TraceEvent]


class TraceEvent(TypedDict):
    at: str
    namespace: str | None
    environment: str | None
    service: str | None
    name: str | None
    severity: int | None
    body: str | None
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


class Transfer(TypedDict):
    doneBytes: int
    totalBytes: int | None


type Tree = TreeObject | TreeArray | float | Expression
"""Structured data: an object, a list, a number, `null`, or a value that keeps its type."""


class TreeArray(TypedDict):
    """Data in order."""

    array: list[Tree | None]


class TreeObject(TypedDict):
    """Data by key."""

    object: dict[str, Tree | None]


type Unattended = Literal["workloads", "rollouts", "autoscaling", "pools", "recovery", "failover", "alerts"]


class UnavailableReading(TypedDict):
    error: str


type Undecided = UndecidedForever | str | UndecidedUntil


type UndecidedForever = Literal["forever"]


class UndecidedUntil(TypedDict):
    until: str


type Unfinished = UnfinishedPending | UnfinishedFailed | UnfinishedWithheld | UnfinishedRolling


class UnfinishedFailed(TypedDict):
    failed: str


class UnfinishedPending(TypedDict):
    pending: str


class UnfinishedRolling(TypedDict):
    rolling: OpenRollout


class UnfinishedWithheld(TypedDict):
    withheld: dict[str, Wait]


class Uninstall(TypedDict):
    units: list[str]
    paths: list[str]
    docker: DockerCleanup


type UnitResult = UnitResultName | str | str


type UnitResultName = Literal[
    "success",
    "resources",
    "protocol",
    "timeout",
    "exit-code",
    "signal",
    "core-dump",
    "watchdog",
    "exec-condition",
    "oom-kill",
    "start-limit-hit",
]


class UnmetCopies(TypedDict):
    desired: int
    placed: int
    limits: list[PlacementConflict]


class UnmetDemand(TypedDict):
    since: str
    copies: UnmetCopies


type Unobserved = UnobservedName | str | UnobservedBehind


class UnobservedBehind(TypedDict):
    behind: str


type UnobservedName = Literal["unwatched", "isolated"]


class UnreachedSubject(TypedDict):
    folder: str
    subject: Subject
    formerStore: NotRequired[Store | None]


class Unread(TypedDict):
    machine: str
    reason: str


class UpInput(TypedDict, closed=True):
    names: NotRequired[list[str]]
    """Addresses of the apps, processes, containers, daemons and resources to start, with everything they need. Everything by default"""
    schedules: NotRequired[bool]
    """Let scheduled processes, daemons and queues run in a checkout that holds a copy, from their next time on"""


class UpSession(TypedDict):
    revision: str | None
    settled: bool
    components: dict[str, Component]
    files: list[str]
    telemetry: str | None
    failure: Failure[None] | None


type UpdateOutcome = UpdateOutcomeCompleted | UpdateOutcomeRestarted | UpdateOutcomeRestartDue | UpdateOutcomeDeferred | UpdateOutcomeStopped


class UpdateOutcomeCompleted(TypedDict):
    kind: Literal["completed"]


class UpdateOutcomeDeferred(TypedDict):
    kind: Literal["deferred"]
    reason: str


class UpdateOutcomeRestartDue(TypedDict):
    kind: Literal["restartDue"]


class UpdateOutcomeRestarted(TypedDict):
    kind: Literal["restarted"]


class UpdateOutcomeStopped(TypedDict):
    kind: Literal["stopped"]
    reason: str
    repeats: bool


class UpgradePrice(TypedDict):
    itemPriceId: str | None
    price: str | None


class Upkeep(TypedDict):
    """Packages, files, kernel settings and inbound traffic the engine maintains on this Linux host."""

    packages: list[str]
    """Native package names to keep installed. Removing a name leaves its package installed."""
    files: dict[str, HostFile]
    """Plain text files, keyed by absolute host path. Removing a path leaves its file in place."""
    sysctls: dict[str, str]
    """Kernel settings written to the running kernel and kept at boot. Removing a setting clears its boot declaration."""
    firewall: bool
    """Use a host firewall with the same SSH operators and public routes as the provider. Requires nftables and systemd."""


class Upload(TypedDict):
    files: int
    bytes: int
    missingBytes: int
    availableBytes: int


class Usage(TypedDict):
    ownBytes: int
    promisedBytes: int


_Validity = TypedDict("_Validity", {
    "from": "str",
})


class Validity(_Validity):
    until: str


type Verdict = VerdictWithin | VerdictExceeded | VerdictInconclusive


class VerdictExceeded(TypedDict):
    exceeded: list[CauseExceededExceededMeasure]


class VerdictInconclusive(TypedDict):
    inconclusive: list[Gap]


class VerdictWithin(TypedDict):
    within: list[CauseExceededExceededMeasure]


class VerifiedRestore(TypedDict):
    relations: int
    rows: int
    large_objects: int
    changed: list[InventoryDifference]
    excluded: NotRequired[list[ExcludedExtension]]


class Version(TypedDict):
    files: int
    bytes: int
    published: str
    selected: bool
    readers: list[str]
    keptUntil: NotRequired[str | None]


class VersionCopies(TypedDict):
    candidate: int
    stable: int


class VersionStatus(TypedDict):
    process: str
    release: str
    wanted: int
    ready: int
    copies: dict[str, CopyStatus]
    obstacle: NotRequired[str | None]


type Visibility = Literal["public", "private"]


class Volume(TypedDict):
    id: str
    on: NotRequired[list[str]]
    storage: NotRequired[VolumeStorage | None]


type VolumeAccess = Literal["single-machine", "shared"] | VolumeAccessVersions
"""Machines that can mount a volume at one time."""


class VolumeAccessVersions(TypedDict):
    """Let programs on several machines read one published version. Programs change to another version one copy after the other."""

    versions: VolumeVersions


class VolumeClaimRemoval(TypedDict):
    cluster: str
    name: str
    uid: str


class VolumeMoveInput(TypedDict, closed=True):
    environment: str
    volume: str
    apply: NotRequired[bool]
    forget: NotRequired[bool]
    withdraw: NotRequired[bool]


_VolumeMoveTransfer = TypedDict("_VolumeMoveTransfer", {
    "from": "str",
})


class VolumeMoveTransfer(_VolumeMoveTransfer):
    volume: str
    to: str
    readers: list[str]
    nextApply: list[str]
    outcome: VolumeMoveTransferOutcome | str
    copy: NotRequired[VolumeMoveTransferCopyCopying | None]


class VolumeMoveTransferCopyCopying(TypedDict):
    on: str
    versions: int
    bytes: int
    missingBytes: int
    availableBytes: int


type VolumeMoveTransferOutcome = Literal["planned", "moved", "withdrawn", "forgotten"]


class VolumePublishInput(TypedDict, closed=True):
    environment: str
    volume: str
    source: str
    apply: NotRequired[bool]


class VolumeSelectInput(TypedDict, closed=True):
    environment: str
    volume: str
    version: str
    apply: NotRequired[bool]


class VolumeSource(TypedDict):
    volume: str
    readOnly: NotRequired[bool]
    subpath: NotRequired[str | None]


type VolumeStorage = str
"""Disk or shared filesystem that holds a volume."""


class VolumeVersions(TypedDict):
    """Published versions of a volume. Programs read them, and none writes to them."""

    keep: str
    """Time to keep a version after its last use, such as `30d`."""


class VolumeVersionsInput(TypedDict, closed=True):
    environment: str
    volume: str


class VolumeVersionsListing(TypedDict):
    volume: str
    versions: dict[str, Version]


class Volumes(TypedDict):
    anonymous: NotRequired[list[list[MountPoint | AnonymousVolume]]]
    moves: NotRequired[dict[str, Move]]
    named: NotRequired[dict[str, NamedVolume]]


class Vpc(TypedDict):
    """Private address space with its subnets and routes."""

    id: str
    blocks: list[IpNet]
    """Nonoverlapping IPv4 or IPv6 CIDR blocks for the network. A new AWS VPC takes IPv4 blocks from `/16` to `/28`."""
    ipv6: bool
    """Have AWS or Google Cloud pick an IPv6 range for the network, beside its `blocks`. Azure takes one you state in `blocks`."""
    subnets: list[Subnet]
    adopt: NotRequired[str | None]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[list[str]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    existing: NotRequired[str | None]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    mark: NotRequired[str | None]
    """UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused."""
    operators: NotRequired[list[IpNet]]
    """SSH source CIDRs for this network, in place of the environment's operators. Required for public SSH on a new provider network when the environment has none."""
    peers: NotRequired[list[str]]
    """Other networks in this environment to peer with. Declare each peering once."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    provider: NotRequired[NetworkProvider | None]
    """Provider, account and location of the network. Omit it for a private network that already connects the machines."""


type Wait = WaitName | str | WaitValues


type WaitEventType = Literal[
    "Activity",
    "Buffer",
    "Client",
    "Extension",
    "IO",
    "IPC",
    "Lock",
    "LWLock",
    "Timeout",
    "unknown",
]


type WaitName = Literal["end", "success", "release", "restore"]


class WaitValues(TypedDict):
    values: list[str]


class Waiting(TypedDict):
    since: str
    reason: str
    awaited: Awaited | str


class WaitingApp(TypedDict):
    since: str
    missing: list[MissingImport]
    refused: RefusedStart | None
    failedTasks: list[str]


class WalActivity(TypedDict):
    records: int
    bytes: int
    full_page_images: int
    buffers_full: int
    reset: str | None


type WalReceiverStatus = Literal[
    "starting",
    "connecting",
    "streaming",
    "waiting",
    "restarting",
    "stopping",
    "stopped",
    "unknown",
]


class WalSender(TypedDict):
    pid: int
    application: str | None
    status: WalSenderStatus | None


type WalSenderState = Literal["startup", "backup", "catchup", "streaming", "stopping", "unknown"]


class WalSenderStatus(TypedDict):
    client: str
    state: WalSenderState | str
    sync_state: SyncState | str
    write_lag: float | None
    flush_lag: float | None
    replay_lag: float | None
    replay_lag_bytes: int | None


class Window(TypedDict):
    opens: str
    closes: str


class Withdrawal(TypedDict):
    backend: str
    environment: str
    instance: str
    request: str
    point: Point
    source: str
    replacements: list[str]


type WithdrawalCause = WithdrawalCauseLost | WithdrawalCauseUnserving | WithdrawalCauseUnreached | WithdrawalCauseLeaving | WithdrawalCauseUndeclared | WithdrawalCauseRequested


class WithdrawalCauseLeaving(TypedDict):
    kind: Literal["leaving"]


class WithdrawalCauseLost(TypedDict):
    kind: Literal["lost"]


class WithdrawalCauseRequested(TypedDict):
    kind: Literal["requested"]
    holder: EvidenceAttestedHolder


class WithdrawalCauseUndeclared(TypedDict):
    kind: Literal["undeclared"]


class WithdrawalCauseUnreached(TypedDict):
    kind: Literal["unreached"]
    evidence: str


class WithdrawalCauseUnserving(TypedDict):
    kind: Literal["unserving"]
    evidence: str


class Withdrawn(TypedDict):
    instance: str
    server: str


class WithdrawnData(TypedDict):
    data: Data
    machines: list[str]
    owners: list[str]
    outcome: RestoreOutcome | str


class WithheldSnapshot(TypedDict):
    archive_owners: NotRequired[dict[str, str]]
    changed_by: NotRequired[dict[str, str]]
    checkout: NotRequired[Checkout | None]
    conditions: NotRequired[dict[str, Condition]]
    copy: NotRequired[DataCopy | None]
    declared: NotRequired[Environment | None]
    draining: NotRequired[dict[str, str]]
    entrances: NotRequired[dict[str, WithheldSnapshotEntrancesEntrance]]
    former_stores: NotRequired[dict[str, FormerStore]]
    hosts: NotRequired[dict[str, str]]
    last_runs: NotRequired[dict[str, TaskRun]]
    maintenance: NotRequired[dict[str, WithheldSnapshotMaintenance]]
    plans: NotRequired[dict[str, SavedPlan]]
    releases: NotRequired[dict[str, Deployments]]
    replicas: NotRequired[dict[str, WithheldSnapshotReplicas]]
    rollback_hold: NotRequired[str | None]
    services: NotRequired[WithheldSnapshotServicesRecord]
    stopped: NotRequired[str | None]
    volumes: NotRequired[Volumes]
    writers: NotRequired[dict[str, Replication]]


class WithheldSnapshotEntrancesEntrance(TypedDict):
    exposure: Exposure
    hostnames: list[str]
    connections: OpenConnections | None
    withdrawal: WithheldSnapshotEntrancesEntranceWithdrawal | None
    unconnected: NotRequired[list[str]]


class WithheldSnapshotEntrancesEntranceWithdrawal(TypedDict):
    cause: WithdrawalCause
    at: str
    cachedUntil: str | None
    backends: list[str]
    drain: str | None
    connectors: dict[str, ConnectorStage | str]


class WithheldSnapshotMaintenance(TypedDict):
    at: str
    due: str
    unresolved: NotRequired[list[str]]


class WithheldSnapshotReplicas(TypedDict):
    desired: DesiredCopies
    places: dict[str, int]
    members: dict[str, WithheldSnapshotReplicasMembersMember]
    drained: NotRequired[dict[str, Drain | str]]


class WithheldSnapshotReplicasMembersMember(TypedDict):
    release: str
    settings: str
    fits: list[str]
    on: str
    since: str
    copies: WithheldSnapshotReplicasMembersMemberCopies
    drain: str
    id: str | None
    ports: dict[str, int]
    service: WithheldSnapshotReplicasMembersMemberService
    addresses: NotRequired[list[str] | None]
    retry: NotRequired[Retry | None]
    volumes: NotRequired[dict[str, VolumeSource]]


type WithheldSnapshotReplicasMembersMemberCopies = WithheldSnapshotReplicasMembersMemberCopiesNumbered | WithheldSnapshotReplicasMembersMemberCopiesCounted


class WithheldSnapshotReplicasMembersMemberCopiesCounted(TypedDict):
    counted: WithheldSnapshotReplicasMembersMemberCopiesCountedFields


class WithheldSnapshotReplicasMembersMemberCopiesCountedFields(TypedDict):
    wanted: int
    ready: int
    until: str | None


class WithheldSnapshotReplicasMembersMemberCopiesNumbered(TypedDict):
    numbered: int


type WithheldSnapshotReplicasMembersMemberService = WithheldSnapshotReplicasMembersMemberServiceStarting | WithheldSnapshotReplicasMembersMemberServiceServing | WithheldSnapshotReplicasMembersMemberServiceLeaving | WithheldSnapshotReplicasMembersMemberServiceStopped


class WithheldSnapshotReplicasMembersMemberServiceLeaving(TypedDict):
    state: Literal["leaving"]
    until: str


class WithheldSnapshotReplicasMembersMemberServiceServing(TypedDict):
    state: Literal["serving"]


class WithheldSnapshotReplicasMembersMemberServiceStarting(TypedDict):
    state: Literal["starting"]
    until: str


class WithheldSnapshotReplicasMembersMemberServiceStopped(TypedDict):
    state: Literal["stopped"]


class WithheldSnapshotServicesRecord(TypedDict):
    instances: dict[str, WithheldSnapshotServicesRecordInstancesInstance]


class WithheldSnapshotServicesRecordInstancesInstance(TypedDict):
    secrets: dict[str, str]
    shares: dict[str, ShareCredentials]
    copies: NotRequired[dict[str, int]]
    cpus: NotRequired[float | None]
    members: NotRequired[dict[str, WithheldSnapshotServicesRecordInstancesInstanceMembersMember]]
    memory: NotRequired[str | None]
    ownership: NotRequired[Ownership | None]
    poolers: NotRequired[dict[str, Pooler]]
    startup: NotRequired[dict[str, SettingValue]]


class WithheldSnapshotServicesRecordInstancesInstanceMembersMember(TypedDict):
    ports: dict[str, int]
    directory: NotRequired[str | None]
    duty: NotRequired[MemberDuty | None]
    fronts: NotRequired[dict[str, int]]
    has_certificate: NotRequired[bool]
    slot: NotRequired[str | None]
    volume: NotRequired[VolumeSource | None]


class WorkerDrain(TypedDict):
    handling_remaining: str
    remaining: str


class WorkerOrigin(TypedDict):
    process: str
    release: str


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


class WorkloadHistory(TypedDict):
    environment: str
    workload: str
    runs: list[WorkloadRun]


class WorkloadReceipt(TypedDict):
    environment: str
    run: WorkloadRun


class WorkloadRun(TypedDict):
    id: str
    workload: str
    target: str | None
    requested: str
    due: str | None
    status: WorkloadRunStatus


class WorkloadRunInput(TypedDict, closed=True):
    workload: str
    environment: NotRequired[str]
    id: NotRequired[str | None]


type WorkloadRunStatus = WorkloadRunStatusQueued | WorkloadRunStatusStarting | WorkloadRunStatusRunning | WorkloadRunStatusStopping | WorkloadRunStatusExited | WorkloadRunStatusSkipped | WorkloadRunStatusUnknown


class WorkloadRunStatusExited(TypedDict):
    state: Literal["exited"]
    ended: str
    code: int | None
    signal: int | None
    timedOut: bool
    output: str | None
    reason: str | None


class WorkloadRunStatusQueued(TypedDict):
    state: Literal["queued"]


class WorkloadRunStatusRunning(TypedDict):
    state: Literal["running"]
    began: str


class WorkloadRunStatusSkipped(TypedDict):
    state: Literal["skipped"]
    reason: Skip | str


class WorkloadRunStatusStarting(TypedDict):
    state: Literal["starting"]
    sent: str


class WorkloadRunStatusStopping(TypedDict):
    state: Literal["stopping"]
    began: str | None
    reason: WorkloadRunStatusStoppingReasonStop | str


type WorkloadRunStatusStoppingReasonStop = Literal["timeout", "removed", "recovery"]


class WorkloadRunStatusUnknown(TypedDict):
    state: Literal["unknown"]
    reason: str
    output: str | None


class WorkloadRunsInput(TypedDict, closed=True):
    workload: str
    environment: NotRequired[str]
    limit: NotRequired[int]


class Writers(TypedDict):
    containers: list[str]
    daemons: list[ServiceId]


class Written(TypedDict):
    files: list[str]
    removed: list[str]
    kept: list[str]
    refreshed: list[str]


type Zone = ZoneCloudflareZone | ZoneDigitaloceanZone | ZoneAwsRoute53 | ZoneGoogleDns | ZoneAzureDns | ZoneExternalZone
"""DNS zone at its provider. Without `existing` or `adopt`, the engine reads the one public zone the account holds for this domain."""


ZoneAwsRoute53 = TypedDict("ZoneAwsRoute53", {
    "aws.route53": "AwsZone",
})
"""Amazon Route 53 public hosted zone. State its hosted zone ID as `existing` or `adopt` when the account holds several zones of the domain."""


ZoneAzureDns = TypedDict("ZoneAzureDns", {
    "azure.dns": "AzureZone",
})
"""A public Azure DNS zone in its subscription and resource group."""


ZoneCloudflareZone = TypedDict("ZoneCloudflareZone", {
    "cloudflare.zone": "CloudflareZone",
})
"""Cloudflare zone located by exact domain and optional account."""


ZoneDigitaloceanZone = TypedDict("ZoneDigitaloceanZone", {
    "digitalocean.zone": "DigitaloceanZone",
})
"""DigitalOcean DNS zone in the account selected by the credentials."""


class ZoneExternalZone(TypedDict):
    """Domain managed outside the engine. DNS records are observed through DNS queries."""

    externalZone: ZoneExternalZoneFields


class ZoneExternalZoneFields(TypedDict):
    id: str


ZoneGoogleDns = TypedDict("ZoneGoogleDns", {
    "google.dns": "GoogleZone",
})
"""Cloud DNS public managed zone in its Google Cloud project. State its name or ID as `existing` or `adopt` when the project holds several zones of the domain."""


_PROGRESS_PREFIX = "\u001e"
ALERT_ACKNOWLEDGE: Final[Operation[AlertAcknowledgeInput, AlertAcknowledgeReport]] = Operation("alert-acknowledge")
ALERT_LIST: Final[Operation[AlertListInput, AlertListReport]] = Operation("alert-list")
ALERT_SILENCE: Final[Operation[AlertSilenceInput, AlertSilenceReport]] = Operation("alert-silence")
APPLY: Final[Operation[ApplyInput, ApplyReport]] = Operation("apply")
BACKUP_CREATE: Final[Operation[BackupCreateInput, BackupCreateBackups]] = Operation("backup-create")
BACKUP_FORGET: Final[Operation[BackupForgetInput, ForgetReport]] = Operation("backup-forget")
BACKUP_LIST: Final[Operation[BackupListInput, BackupCreateBackups]] = Operation("backup-list")
BACKUP_PRUNE: Final[Operation[BackupPruneInput, Pruned]] = Operation("backup-prune")
BACKUP_REMOVE: Final[Operation[BackupRemoveInput, RemoveReport]] = Operation("backup-remove")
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
DAEMON_RESTART: Final[Operation[DaemonRestartInput, DaemonRestartReport]] = Operation("daemon-restart")
DAEMON_STATUS: Final[Operation[DaemonStatusInput, DaemonRestartReport]] = Operation("daemon-status")
DATABASE_PROMOTE: Final[Operation[DatabasePromoteInput, DatabaseSwitchover]] = Operation("database-promote")
DATABASE_STATUS: Final[Operation[DatabaseStatusInput, DatabaseServers]] = Operation("database-status")
DELIVERY: Final[Operation[DeliveryInput, list[DeliveryReport]]] = Operation("delivery")
DESTROY: Final[Operation[DestroyInput, DestroyReport]] = Operation("destroy")
DRIFT: Final[Operation[DriftInput, Report]] = Operation("drift")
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
MACHINE_REPLACE: Final[Operation[MachineReplaceInput, Replacement]] = Operation("machine-replace")
MACHINE_RETURN: Final[Operation[MachineReturnInput, MachineReport]] = Operation("machine-return")
MACHINE_STATUS: Final[Operation[MachineStatusInput, MachineReport]] = Operation("machine-status")
MAINTAIN: Final[Operation[MaintainInput, MaintenanceReport]] = Operation("maintain")
METRICS: Final[Operation[MetricsInput, MetricsCollection]] = Operation("metrics")
PLAN: Final[Operation[PlanInput, Plan]] = Operation("plan")
PREVIEW_LIST: Final[Operation[PreviewListInput, Listed]] = Operation("preview-list")
PREVIEW_REMOVE: Final[Operation[PreviewRemoveInput, PreviewRemoveRemoved]] = Operation("preview-remove")
PROMOTE: Final[Operation[PromoteInput, PromotionReport]] = Operation("promote")
PRUNE: Final[Operation[PruneInput, PruneRemoved]] = Operation("prune")
QUEUE_CANCEL: Final[Operation[QueueCancelInput, QueueReport[bool]]] = Operation("queue-cancel")
QUEUE_CONFLICTS: Final[Operation[QueueConflictsInput, QueueReport[dict[str, ConflictingMessage]]]] = Operation("queue-conflicts")
QUEUE_DEAD: Final[Operation[QueueDeadInput, QueueReport[dict[str, DeadLetter]]]] = Operation("queue-dead")
QUEUE_DISCARD: Final[Operation[QueueDiscardInput, QueueReport[bool]]] = Operation("queue-discard")
QUEUE_FORGET: Final[Operation[QueueForgetInput, QueueReport[bool]]] = Operation("queue-forget")
QUEUE_PAUSE: Final[Operation[QueuePauseInput, QueueReport[bool]]] = Operation("queue-pause")
QUEUE_RELEASE: Final[Operation[QueueReleaseInput, QueueReport[bool]]] = Operation("queue-release")
QUEUE_REPLAY: Final[Operation[QueueReplayInput, QueueReport[Replay | str]]] = Operation("queue-replay")
QUEUE_RESOLVE: Final[Operation[QueueResolveInput, QueueReport[bool]]] = Operation("queue-resolve")
QUEUE_SEEK: Final[Operation[QueueSeekInput, QueueReport[GroupChange | str]]] = Operation("queue-seek")
QUEUE_STATUS: Final[Operation[QueueStatusInput, QueueReport[QueueState]]] = Operation("queue-status")
QUEUE_VERSION: Final[Operation[QueueVersionInput, QueueReport[int]]] = Operation("queue-version")
REBIND: Final[Operation[RebindInput, Rebound]] = Operation("rebind")
REINDEX: Final[Operation[ReindexInput, Rebuilt]] = Operation("reindex")
RELEASE_ABORT: Final[Operation[ReleaseAbortInput, ReleaseAbortStatus]] = Operation("release-abort")
RELEASE_CONTINUE: Final[Operation[ReleaseContinueInput, ReleaseAbortStatus]] = Operation("release-continue")
RELEASE_RESUME: Final[Operation[ReleaseResumeInput, Resumed]] = Operation("release-resume")
RELEASE_STATUS: Final[Operation[ReleaseStatusInput, ReleaseAbortStatus]] = Operation("release-status")
REPEAT: Final[Operation[RepeatInput, RepeatReport]] = Operation("repeat")
ROLLBACK: Final[Operation[RollbackInput, RollbackReport]] = Operation("rollback")
ROTATE: Final[Operation[RotateInput, RotateReport]] = Operation("rotate")
RUN_CANCEL: Final[Operation[RunCancelInput, RunReport]] = Operation("run-cancel")
RUN_FOLLOW: Final[Operation[RunFollowInput, RunReport]] = Operation("run-follow")
RUN_RESUME: Final[Operation[RunResumeInput, RunReport]] = Operation("run-resume")
STATE_ADOPT: Final[Operation[StateAdoptInput, Adoption]] = Operation("state-adopt")
STATE_AUTHORITY: Final[Operation[StateAuthorityInput, AuthorityReport]] = Operation("state-authority")
STATE_HISTORY: Final[Operation[StateHistoryInput, StateHistory]] = Operation("state-history")
STATE_INSPECT: Final[Operation[StateInspectInput, Inspection]] = Operation("state-inspect")
STATE_MOVE: Final[Operation[StateMoveInput, Rewritten]] = Operation("state-move")
STATE_REPAIR: Final[Operation[StateRepairInput, RepairReport]] = Operation("state-repair")
STATE_SETTLE: Final[Operation[StateSettleInput, Decision]] = Operation("state-settle")
STATE_SHARE: Final[Operation[StateShareInput, Rewritten]] = Operation("state-share")
STATE_UNLOCK: Final[Operation[StateUnlockInput, ClaimRemoval]] = Operation("state-unlock")
TELEMETRY_ALERT: Final[Operation[TelemetryAlertInput, list[TelemetryAlert]]] = Operation("telemetry-alert")
TELEMETRY_PROBE: Final[Operation[TelemetryProbeInput, Check]] = Operation("telemetry-probe")
TELEMETRY_QUERY: Final[Operation[TelemetryQueryInput, QueryReport]] = Operation("telemetry-query")
TELEMETRY_RELEASES: Final[Operation[TelemetryReleasesInput, Import]] = Operation("telemetry-releases")
TELEMETRY_RETENTION: Final[Operation[TelemetryRetentionInput, dict[str, Duration]]] = Operation("telemetry-retention")
TELEMETRY_SERVE: Final[Operation[TelemetryServeInput, Dashboard]] = Operation("telemetry-serve")
TELEMETRY_SLO: Final[Operation[TelemetrySloInput, ObjectiveReport]] = Operation("telemetry-slo")
UP: Final[Operation[UpInput, UpSession]] = Operation("up")
VOLUME_MOVE: Final[Operation[VolumeMoveInput, VolumeMoveTransfer]] = Operation("volume-move")
VOLUME_PUBLISH: Final[Operation[VolumePublishInput, Publication]] = Operation("volume-publish")
VOLUME_SELECT: Final[Operation[VolumeSelectInput, Publication]] = Operation("volume-select")
VOLUME_VERSIONS: Final[Operation[VolumeVersionsInput, VolumeVersionsListing]] = Operation("volume-versions")
WORKLOAD_RUN: Final[Operation[WorkloadRunInput, WorkloadReceipt]] = Operation("workload-run")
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
    "AbsenceSuperseded",
    "AbsenceSupersededFields",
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
    "Access",
    "Account",
    "AccountBucket",
    "AccountInventory",
    "AccountInventoryObjectsInventoryObject",
    "Acme",
    "Action",
    "ActiveState",
    "Activity",
    "Address",
    "AddressFamily",
    "AddressScope",
    "Addressed",
    "AddressedRoute",
    "AddressedRouteTarget",
    "AddressedRouteTargetIdentity",
    "AdministratorLogin",
    "AdministratorSource",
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
    "AppImage",
    "AppImageBuild",
    "AppImageBuildFields",
    "AppImageCopy",
    "AppImageCopyFields",
    "AppImageImage",
    "AppImageImageFields",
    "AppImageOpen",
    "AppImageOpenFields",
    "AppImageTransfer",
    "AppImageTransferFields",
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
    "AppStatus",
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
    "ApplyReportServerReturned",
    "ApplyReportWithdrawn",
    "Archive",
    "ArchiveDeletion",
    "ArchiveReader",
    "ArchiveReaderPgRestoreDirectoryZstdStatistics",
    "ArchivedSource",
    "ArchivedSourceSanitized",
    "ArchiverActivity",
    "AssetDetails",
    "AssetDetailsAddress",
    "AssetDetailsAddressAddress",
    "AssetDetailsDisk",
    "AssetDetailsImage",
    "AssetDetailsSnapshot",
    "Attachment",
    "Attempts",
    "AuthorityReport",
    "AutomaticRecovery",
    "Autoscale",
    "Availability",
    "Awaited",
    "AwaitedArchive",
    "AwaitedRun",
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
    "BackendDeliveryGithubDelivery",
    "BackendStatus",
    "BackendType",
    "BackendTypeClientBackend",
    "Backup",
    "BackupCreateBackups",
    "BackupCreateBackupsFailuresFailure",
    "BackupCreateInput",
    "BackupForgetInput",
    "BackupKind",
    "BackupListInput",
    "BackupPruneInput",
    "BackupRemoveInput",
    "BackupRestoreInput",
    "BackupSchedule",
    "BackupTestInput",
    "Backups",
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
    "Batch",
    "BatchLogs",
    "BatchMetrics",
    "BatchTraces",
    "Begun",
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
    "Binding",
    "BindingAdopt",
    "BindingEndpoint",
    "BindingExisting",
    "BindingGranted",
    "BootDisk",
    "BootDiskKind",
    "BorrowedObject",
    "Branch",
    "BranchedArchive",
    "BranchedDatabase",
    "Bucket",
    "BucketEvidence",
    "BucketRestore",
    "BucketRestoreOperationsOperation",
    "BucketRestoreOperationsOperationAdd",
    "BucketRestoreOperationsOperationAddFields",
    "BucketRestoreOperationsOperationRemove",
    "BucketRestoreOperationsOperationReplace",
    "BucketRestoreOperationsOperationReplaceFields",
    "BucketRestoreOperationsOperationReplaceFieldsCurrentRevision",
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
    "BurnRate",
    "BurnRateRule",
    "BurnRateRuleConditionBurnRate",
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
    "CallerPath",
    "Capacity",
    "CapturedStream",
    "CapturedText",
    "CapturedTextEnds",
    "Carrier",
    "CarrierGateway",
    "CarrierMesh",
    "CarrierNetwork",
    "CarrierPeering",
    "Cause",
    "CauseExceeded",
    "CauseExceededExceededMeasure",
    "CauseExceededExceededMeasureErrors",
    "CauseExceededExceededMeasureLatency",
    "CauseExceededExceededMeasureLatencyCandidateInterval",
    "CauseExceededExceededMeasureRestarts",
    "CauseFailed",
    "CauseRequested",
    "CertificateAuthority",
    "Challenge",
    "Change",
    "ChangedTable",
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
    "ClosedEntrance",
    "CloudflareTunnel",
    "CloudflareZone",
    "Cluster",
    "ClusterDistribution",
    "ClusterDistributionK3s",
    "ClusterDistributionKubernetes",
    "ClusterRecoverInput",
    "ClusterRecoverRecovery",
    "ClusterRemoval",
    "ClusterRemovalInstallation",
    "ClusterRemovalLost",
    "ClusterRemovalNamed",
    "ClusterRemovalNamespace",
    "ClusterReport",
    "ClusterRotateInput",
    "ClusterSnapshotInput",
    "ClusterStatus",
    "ClusterStatusInput",
    "Collection",
    "Committed",
    "Completion",
    "Component",
    "ComputeResource",
    "Condition",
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
    "Container",
    "ContainerFilesValue",
    "ContainerRemoval",
    "ContainerState",
    "ContainerUsage",
    "Contention",
    "ContentionImageVolume",
    "ContentionName",
    "ContentionPort",
    "ContentionVolume",
    "ContinuousArchiving",
    "ControllerInstallInput",
    "ControllerInstallStatus",
    "ControllerRemoveInput",
    "ControllerStatusInput",
    "ControllerUpdateInput",
    "Copied",
    "CopiedResource",
    "Copies",
    "CopyInput",
    "CopyMethod",
    "CopyOrder",
    "CopySource",
    "CopySourceBranch",
    "CopySourceBranchFields",
    "CopySourceCheckout",
    "CopySourceEnvironment",
    "CopySourceEnvironmentFields",
    "CopyStatus",
    "CopyStatusEnding",
    "CopyStatusReady",
    "CopyStatusUnready",
    "CopyUsage",
    "CopyUsageReadingSample",
    "Copying",
    "Cores",
    "CostInput",
    "CostReport",
    "CostReportBilling",
    "CostReportBillingAccountsAccount",
    "Coverage",
    "Crate",
    "Current",
    "CurrentAbsent",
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
    "Daemon",
    "DaemonAction",
    "DaemonFilesValue",
    "DaemonRestartInput",
    "DaemonRestartReport",
    "DaemonStatusInput",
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
    "DeadLetter",
    "DeadLetterCause",
    "Decision",
    "DefaultAlert",
    "DefinitionPointerSegment",
    "DefinitionRefusal",
    "DefinitionSite",
    "DefinitionSubject",
    "DefinitionSubjectDeclared",
    "DefinitionSubjectName",
    "Delivery",
    "DeliveryInput",
    "DeliveryInputAction",
    "DeliveryInputActionName",
    "DeliveryInputActionPipeline",
    "DeliveryInputActionPipelineFields",
    "DeliveryInputActionPreview",
    "DeliveryInputActionPreviewFields",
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
    "DeliveryStateSending",
    "DeliveryStateSuppressed",
    "Demand",
    "Deployment",
    "DeploymentIdentity",
    "Deployments",
    "DesiredCopies",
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
    "Direction",
    "DirectionAdvancing",
    "DirectionAdvancingFields",
    "DirectionReturning",
    "Disk",
    "DiskActivity",
    "DiskAttachedAttachment",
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
    "DiskSpace",
    "Distribution",
    "DivergedCommit",
    "DivergedMember",
    "DivergedMessages",
    "DivergedMessagesAccepted",
    "DivergedMessagesLost",
    "DivergedMessagesUnread",
    "DivergedMessagesUnsent",
    "Docker",
    "DockerCleanup",
    "DockerCleanupName",
    "DockerCleanupNeeded",
    "Dockerfile",
    "DockerfileDevelopment",
    "Drain",
    "DriftInput",
    "Duration",
    "Duty",
    "EXEC",
    "Edge",
    "EdgeCloudflareTunnel",
    "Effect",
    "EffectAbandoned",
    "EffectClaim",
    "EffectCluster",
    "EffectContainer",
    "EffectHost",
    "EffectMachine",
    "EffectNetwork",
    "EffectObject",
    "EffectOrder",
    "EffectOrderFields",
    "EffectProgram",
    "EffectRecords",
    "EffectStorage",
    "EffectStorageFields",
    "EffectUnits",
    "Encoding",
    "Encryption",
    "Endpoint",
    "Enforcement",
    "Entrance",
    "Entry",
    "EntryChange",
    "EntryChangeBucket",
    "EntryChangeClaim",
    "EntryChangeKeyValue",
    "EntryChangeKeyValueCapacity",
    "EntryChangeKeyValueCapacityEvicting",
    "EntryChangeKeyValueCapacityExhausted",
    "EntryChangeKeyValueCapacitySufficient",
    "EntryChangeKeyValueEngine",
    "EntryChangePostgres",
    "EntryChangeRecovery",
    "EntryChangeVolume",
    "Environment",
    "EnvironmentDisksDisk",
    "EnvironmentImagesMachineImage",
    "EnvironmentMachinesMachine",
    "EnvironmentMachinesMachineCapacity",
    "EnvironmentMachinesMachineCapacityAwsEc2",
    "EnvironmentMachinesMachineCapacityAzureVirtualMachine",
    "EnvironmentMachinesMachineCapacityDigitaloceanDroplet",
    "EnvironmentMachinesMachineCapacityGoogleCompute",
    "EnvironmentMachinesMachineCapacityHostingerVps",
    "EnvironmentMachinesMachineCapacityIncusMachine",
    "EnvironmentMachinesMachineCapacitySsh",
    "EnvironmentRecovery",
    "ErrorGroup",
    "Estimate",
    "Evidence",
    "EvidenceAttested",
    "EvidenceAttestedHolder",
    "EvidenceExcluded",
    "EvidenceGone",
    "EvidenceHalted",
    "EvidenceOff",
    "EvidenceSuspended",
    "ExcludedExtension",
    "Exclusion",
    "ExclusionReason",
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
    "ExportFailure",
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
    "FailingDuty",
    "Failover",
    "FailoverMaxLag",
    "Failure",
    "FailureClass",
    "Fenced",
    "Field",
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
    "Firewall",
    "ForgetReport",
    "ForgetReportFormerDataRemoved",
    "ForgetReportPlan",
    "ForgetReportReceipt",
    "ForgetReportServerPlan",
    "Forgotten",
    "FormerArchive",
    "FormerArchives",
    "FormerArchivesUnread",
    "FormerArchivesUnreadMalformed",
    "FormerArchivesUnreadUndescribed",
    "FormerData",
    "FormerDatabase",
    "FormerServer",
    "FormerStore",
    "GENERATE",
    "GRANT_LIST",
    "GRANT_REVOKE",
    "Gap",
    "GapCoarse",
    "GapUndecided",
    "GapUnread",
    "GapUnreadUnreadSignal",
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
    "GrantList",
    "GrantListInput",
    "GrantRevokeInput",
    "GroupChange",
    "GroupStatistics",
    "Guarantee",
    "GuestDevice",
    "Heartbeat",
    "Histogram",
    "History",
    "Hold",
    "HoldIndefinite",
    "HoldUntil",
    "Holder",
    "HolderContainer",
    "HolderProcess",
    "HolderWorkload",
    "Holdings",
    "HoldingsCompute",
    "HoldingsDatabases",
    "HoldingsDatabasesDatabasesSurvey",
    "HoldingsDatabasesDatabasesSurveyResourcesSurveyed",
    "HoldingsNetworks",
    "HoldingsNetworksFields",
    "HoldingsNetworksFieldsNetworksSurvey",
    "HoldingsNetworksFieldsNetworksSurveyResourcesSurveyed",
    "HoldingsNetworksFieldsSubnetsSurvey",
    "HoldingsNetworksFieldsSubnetsSurveyResourcesSurveyed",
    "HoldingsZones",
    "HoldingsZonesZonesSurvey",
    "HoldingsZonesZonesSurveyResourcesSurveyed",
    "HostCleanup",
    "HostFacts",
    "HostFactsActivity",
    "HostFactsPressure",
    "HostFile",
    "HostIdentity",
    "HostIdentityHostAuthority",
    "HostIdentityHostKey",
    "HostResources",
    "HostRuntime",
    "HostRuntimeAbsent",
    "HostRuntimeAnswering",
    "HostRuntimeUnread",
    "HostRuntimeUnused",
    "HostSample",
    "HostSamplePressure",
    "HostSetting",
    "HostUpdate",
    "HostedServer",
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
    "IMAGES",
    "INIT",
    "INVENTORY",
    "Identity",
    "Image",
    "ImageNeed",
    "ImageObstacle",
    "ImageReason",
    "ImageReasonArchive",
    "ImageReasonArchiveFields",
    "ImageReasonDefinition",
    "ImageReasonPlan",
    "ImageReasonPlanFields",
    "ImageReasonRelease",
    "ImageReport",
    "ImagesInput",
    "Import",
    "ImportReport",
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
    "IngressEntrances",
    "IngressEntrancesFullItem",
    "IngressEntrancesShort",
    "IngressRule",
    "InitInput",
    "InitInstallation",
    "Input",
    "InputFailed",
    "InputKnown",
    "InputNull",
    "InputPending",
    "InputPrivate",
    "InputSource",
    "InputSourceOutput",
    "InputSourceSecret",
    "InputVaries",
    "Inputs",
    "Inspection",
    "Installation",
    "Instance",
    "Instrument",
    "Interface",
    "InterfaceActivity",
    "InterfaceLink",
    "InternetAccess",
    "Interruption",
    "Interval",
    "Inventory",
    "InventoryAddressesSurvey",
    "InventoryAddressesSurveyResourcesSurveyed",
    "InventoryDifference",
    "InventoryDisksSurvey",
    "InventoryDisksSurveyResourcesSurveyed",
    "InventoryImagesSurvey",
    "InventoryImagesSurveyResourcesSurveyed",
    "InventoryInput",
    "InventoryObject",
    "InventoryObjectContents",
    "InventoryObjectExtension",
    "InventoryObjectExtensionTable",
    "InventoryObjectLargeObjects",
    "InventoryObjectLocale",
    "InventoryObjectMaterializedView",
    "InventoryObjectSequence",
    "InventoryObjectSubscription",
    "InventoryObjectTable",
    "InventorySnapshotsSurvey",
    "InventorySnapshotsSurveyResourcesSurveyed",
    "IpForwarding",
    "IpNet",
    "Ipv6Access",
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
    "Keyspace",
    "Kubernetes",
    "Kv",
    "LOGS",
    "Language",
    "Latency",
    "LatencyP50Estimate",
    "Launch",
    "LentObject",
    "Lifecycle",
    "Lifetime",
    "LifetimeExpiring",
    "LifetimeExpiringFields",
    "Limit",
    "Limits",
    "Link",
    "LinkState",
    "Listed",
    "Listing",
    "ListingAsset",
    "ListingDatabase",
    "ListingMachine",
    "Live",
    "LiveExec",
    "LiveGrpc",
    "LiveHttp",
    "LiveTcp",
    "Liveness",
    "LivenessNotify",
    "Local",
    "LocalContainersContainer",
    "LocalContainersContainerFilesValue",
    "LocalDaemonsDaemon",
    "LocalDaemonsDaemonFilesValue",
    "LocalDaemonsDaemonKeepSupervision",
    "LocalStorage",
    "LocalValue",
    "LocalVolumesVolume",
    "Location",
    "LocationDataCenter",
    "LocationProject",
    "LocationRegion",
    "LocationZone",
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
    "LostCommitsNothing",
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
    "MachineImage",
    "MachinePool",
    "MachineReplaceInput",
    "MachineReport",
    "MachineReportMachinesMachineStatus",
    "MachineReportMachinesMachineStatusAbsent",
    "MachineReportMachinesMachineStatusActive",
    "MachineReportMachinesMachineStatusCordoned",
    "MachineReportMachinesMachineStatusCordonedCause",
    "MachineReportMachinesMachineStatusLost",
    "MachineReportMachinesMachineStatusOff",
    "MachineReportMachinesMachineStatusOrdered",
    "MachineReturnInput",
    "MachineSample",
    "MachineSampleHostReading",
    "MachineServicesService",
    "MachineStatus",
    "MachineStatusEnrolled",
    "MachineStatusEnrolledRequestedRequest",
    "MachineStatusEnrolledRequestedRequestFulfilled",
    "MachineStatusEnrolledRequestedRequestOpen",
    "MachineStatusEnrolledRequestedRequestWithheld",
    "MachineStatusInput",
    "MachineStatusMoved",
    "MachineStatusReported",
    "MachineStatusUnread",
    "MaintainInput",
    "Maintenance",
    "MaintenanceReport",
    "Manager",
    "Measure",
    "Measurements",
    "Member",
    "MemberBecauseReason",
    "MemberBecauseReasonName",
    "MemberDuty",
    "MemberRole",
    "MemberStatus",
    "Memory",
    "Mesh",
    "MeshNetbirdNetwork",
    "MeshNetbirdNetworkFields",
    "MeshTailscaleTailnet",
    "MeshTailscaleTailnetFields",
    "MeshWireguardNetwork",
    "MeshWireguardNetworkFields",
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
    "MissingImport",
    "Monitoring",
    "MountPoint",
    "MountStatus",
    "Mounts",
    "MountsSeveral",
    "MountsSeveralFields",
    "MountsSingle",
    "MountsSingleFields",
    "MountsVersions",
    "MountsVersionsFields",
    "MountsVersionsFieldsPublished",
    "Move",
    "MoveStage",
    "NamedStorage",
    "NamedStorageCluster",
    "NamedStorageClusterFields",
    "NamedStorageDisk",
    "NamedStorageDiskFields",
    "NamedStorageMachine",
    "NamedStorageMachineFields",
    "NamedStorageShared",
    "NamedStorageSharedFields",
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
    "NeededImage",
    "NeonAutoscaling",
    "NeonPostgres",
    "NeonSuspendTimeout",
    "NeonSuspendTimeoutNever",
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
    "NetworkObservedItem2ObservationObservedResourceSubnetSubnet",
    "NetworkObservedItem2ObservationObservedResourceSubnetSubnetIpv6Ipv6Access",
    "NetworkProvider",
    "NetworkProviderAwsVpc",
    "NetworkProviderAwsVpcFields",
    "NetworkProviderAzureVirtualNetwork",
    "NetworkProviderAzureVirtualNetworkFields",
    "NetworkProviderDigitaloceanVpc",
    "NetworkProviderDigitaloceanVpcFields",
    "NetworkProviderGoogleVpc",
    "NetworkProviderGoogleVpcFields",
    "NetworkRemoval",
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
    "NoteUnreadPrice",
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
    "ObjectiveReport",
    "ObjectiveReportMeasuredAvailability",
    "Observation",
    "ObservationLocation",
    "ObservationObservedMachine",
    "ObservationObservedMachineLifecycle",
    "ObservationObservedMachineLifecycleName",
    "ObservationObservedMachineLifecyclePersistent",
    "ObservationObservedMachineLifecyclePersistentFields",
    "ObservationStore",
    "ObservedContainer",
    "ObstacleReason",
    "ObstacleReasonClaimed",
    "ObstacleReasonUnread",
    "ObstacleReasonUnshared",
    "Occurrence",
    "Offer",
    "OfferEngine",
    "Offering",
    "OfferingComponents",
    "Oldest",
    "Omitted",
    "OmittedBefore",
    "OmittedRecords",
    "OnChange",
    "OpenConnections",
    "OpenFailover",
    "OpenMove",
    "OpenRollout",
    "OpenRolloutStageRollout",
    "OpenRolloutStageRolloutAnalysis",
    "OpenRolloutStageRolloutShift",
    "OpenWork",
    "Operation",
    "OperationResult",
    "OperationResultCompleted",
    "OperationResultFailed",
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
    "OutdatedIndex",
    "OutdatedIndexes",
    "Output",
    "Outputs",
    "Overlap",
    "Override",
    "OverrideRollout",
    "Owner",
    "Ownership",
    "OwnershipEngine",
    "OwnershipEngineKeyValue",
    "OwnershipEngineObjectStorage",
    "OwnershipEngineObjectStorageObjectStorageEngine",
    "OwnershipEnginePostgres",
    "OwnershipEnginePostgresPostgresCluster",
    "OwnershipEnginePostgresPostgresClusterInstallation",
    "OwnershipEngineReverseProxy",
    "PLAN",
    "PREVIEW_LIST",
    "PREVIEW_REMOVE",
    "PROMOTE",
    "PRUNE",
    "Package",
    "PageOfCopyUsage",
    "PageOfErrorGroup",
    "PageOfReleaseStatistics",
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
    "Permit",
    "Phase",
    "PhaseAdvanced",
    "PhaseCompleted",
    "PhaseFailed",
    "PhasePending",
    "PhasePreparing",
    "PhaseStarted",
    "PhaseSubmitted",
    "PhaseWaiting",
    "PhaseWithheld",
    "Place",
    "PlaceOn",
    "PlaceWorkload",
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
    "PlacementConflictStrandedStrandedLink",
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
    "PlanInput",
    "PlanLocal",
    "PlanNamed",
    "PlanNamedAssetsItem2Observation",
    "PlanNamedManagedChange",
    "PlanNamedManagedChangeDiffersPart",
    "PlanNamedManagedChangeFirewall",
    "PlanNamedPathsCallerPath",
    "PlanNamedPathsCallerPathRoute",
    "PlanNamedPathsCallerPathRouteInternet",
    "PlanNamedPathsCallerPathRouteInternetFields",
    "PlanNamedPathsCallerPathRouteLink",
    "PlanNamedPathsCallerPathRouteLinkLink",
    "PlanNamedPathsCallerPathRouteLinkLinkCarrier",
    "PlanNamedPathsCallerPathRouteLinkLinkCarrierGateway",
    "PlanNamedPathsCallerPathRouteLinkLinkCarrierMesh",
    "PlanNamedPathsCallerPathRouteLinkLinkCarrierNetwork",
    "PlanNamedPathsCallerPathRouteLinkLinkCarrierPeering",
    "PlanNamedPathsCallerPathRouteOwn",
    "PlanNamedPathsCallerPathRouteOwnFields",
    "PlanNamedZonesObservation",
    "PlanNamedZonesObservationObservedZone",
    "PlannedImage",
    "Point",
    "PointBackup",
    "PointLatest",
    "PointTime",
    "Pool",
    "PoolAccess",
    "Pooler",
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
    "PriceMetered",
    "PricePrepaid",
    "PriceUsage",
    "ProbeIdentity",
    "Process",
    "ProcessRun",
    "ProcessRunName",
    "ProcessRunSchedule",
    "ProcessRunSeed",
    "ProcessState",
    "ProcessStateNotLoaded",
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
    "Promoted",
    "Promotion",
    "PromotionReport",
    "PromotionReportApplied",
    "PromotionReportPartialPlan",
    "PromotionReportPlan",
    "PromotionReportReceipt",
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
    "PrunedServer",
    "PrunedSubject",
    "PublicAccessBlock",
    "Publication",
    "Published",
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
    "QueryReportCopies",
    "QueryReportErrors",
    "QueryReportExports",
    "QueryReportReleases",
    "QueryReportRoutes",
    "QueryReportSeries",
    "QueryReportServices",
    "QueryReportTraces",
    "Queue",
    "QueueActivity",
    "QueueCancelInput",
    "QueueConflictsInput",
    "QueueDeadInput",
    "QueueDiscardInput",
    "QueueForgetInput",
    "QueuePauseInput",
    "QueueReleaseInput",
    "QueueReplayInput",
    "QueueReport",
    "QueueResolveInput",
    "QueueSeekInput",
    "QueueState",
    "QueueStateActivity",
    "QueueStateJob",
    "QueueStatistics",
    "QueueStatus",
    "QueueStatusInput",
    "QueueVersionInput",
    "Quorum",
    "Quota",
    "QuotaScope",
    "Quote",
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
    "Readiness",
    "Reading",
    "ReadingAbsent",
    "ReadingOfAccelerators",
    "ReadingOfArrayOfFilesystem",
    "ReadingOfArrayOfInterface",
    "ReadingOfArraySize3OfFloat",
    "ReadingOfContainerState",
    "ReadingOfDistribution",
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
    "ReadyGrpc",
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
    "Recipient",
    "RecordSetFields",
    "RecoverableInterval",
    "Recovery",
    "RecoveryCapacity",
    "RecoveryEnd",
    "RecoveryFormerHost",
    "RecoveryGroup",
    "RecoveryTarget",
    "RecoveryTargetInstant",
    "RecoveryTargetInstantFields",
    "RecoveryTargetNewest",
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
    "RehearsedPostgresSourceSnapshot",
    "RehearsedRecovered",
    "RehearsedVolume",
    "ReindexInput",
    "Relation",
    "ReleaseAbortInput",
    "ReleaseAbortStatus",
    "ReleaseAbortStatusClustersClusterStatus",
    "ReleaseAbortStatusClustersClusterStatusRead",
    "ReleaseAbortStatusClustersClusterStatusUnread",
    "ReleaseContinueInput",
    "ReleaseLimits",
    "ReleaseResumeInput",
    "ReleaseStatistics",
    "ReleaseStatusInput",
    "Reload",
    "ReloadCommand",
    "ReloadSignal",
    "RemainingPoint",
    "Remedy",
    "RemedyAgreement",
    "RemedyAgreementFields",
    "RemedyDeclaration",
    "RemedyMembership",
    "RemedyMembershipFields",
    "RemedyRelocation",
    "RemedyRelocationFields",
    "Removal",
    "RemoveReport",
    "RemoveReportArchiveRemoved",
    "RemoveReportPlan",
    "RemoveReportReceipt",
    "Removed",
    "RemovedCopy",
    "Renamed",
    "RenamedConverted",
    "RenewalWindow",
    "RepairReport",
    "RepeatInput",
    "RepeatReport",
    "RepeatReportApplied",
    "RepeatReportPartialPlan",
    "RepeatReportPlan",
    "RepeatReportReceipt",
    "Repetition",
    "Replacement",
    "ReplacementAbsent",
    "ReplacementActive",
    "ReplacementCordoned",
    "ReplacementLost",
    "ReplacementOff",
    "ReplacementOrdered",
    "Replay",
    "Replica",
    "Replicas",
    "ReplicasAutoscale",
    "ReplicasEach",
    "Replication",
    "ReplicationFailoversFailover",
    "ReplicationSlot",
    "Report",
    "ReportUnread",
    "RepositoryReport",
    "Request",
    "RequestBucket",
    "RequestCache",
    "RequestIdentity",
    "RequestIdentityIdentity",
    "RequestKv",
    "RequestOutcomes",
    "RequestPeriod",
    "RequestPostgres",
    "RequestProcess",
    "RequestQueue",
    "RequestReceive",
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
    "RequestStream",
    "RequiredSpace",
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
    "RestoreOutcome",
    "RestorePoint",
    "RestoreReport",
    "RestoreReportDataRestored",
    "RestoreReportHostedBackups",
    "RestoreReportHostedPlan",
    "RestoreReportHostedPlanRestoration",
    "RestoreReportHostedWithdrawal",
    "RestoreReportPlan",
    "RestoreReportPlanRestoration",
    "RestoreReportReceipt",
    "RestoreReportRestored",
    "RestoreReportServerPlan",
    "RestoreReportServerReturned",
    "RestoreReportServerWithdrawal",
    "RestoreReportWithdrawal",
    "RestoreReportWithdrawn",
    "RestoreScope",
    "RestoreSource",
    "RestoreSourceArchive",
    "RestoreSourceContinuous",
    "RestoreWithdrawal",
    "Restored",
    "RestoredData",
    "RestoredServer",
    "Restriction",
    "RestrictionOutdated",
    "RestrictionOutdatedFields",
    "RestrictionRestricted",
    "RestrictionRestrictedFields",
    "RestrictionUnlisted",
    "RestrictionUnlistedFields",
    "RestrictionUnversioned",
    "ResultOfOutputsOrString",
    "ResultOfOutputsOrStringErr",
    "ResultOfOutputsOrStringOk",
    "Resumed",
    "Retention",
    "RetentionFormer",
    "RetentionName",
    "RetireMachine",
    "Retirement",
    "Retry",
    "Returned",
    "ReturnedServer",
    "ReviewedRelease",
    "ReviewedReleaseScope",
    "Revision",
    "Revocation",
    "RevocationReport",
    "Rewritten",
    "RewrittenMoved",
    "RewrittenShared",
    "Role",
    "Rollback",
    "RollbackBlocked",
    "RollbackInput",
    "RollbackPossible",
    "RollbackReport",
    "RollbackReportApplied",
    "RollbackReportPartialPlan",
    "RollbackReportPlan",
    "RollbackReportPlanRollback",
    "RollbackReportPlanRollbackAppsRestored",
    "RollbackReportReceipt",
    "Rollout",
    "RolloutFirst",
    "RolloutReplacement",
    "RolloutUnchanged",
    "RotateInput",
    "RotateReport",
    "RotateReportPlan",
    "RotateReportPlan2",
    "RotateReportPlan2Phase",
    "RotateReportRotated",
    "Rotated",
    "Rotation",
    "Route",
    "RouteInternet",
    "RouteInternetFields",
    "RouteLink",
    "RouteName",
    "RouteOwn",
    "RouteOwnFields",
    "RouteStatistics",
    "RouteTable",
    "RouteTableRoutesRoute",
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
    "Running",
    "RunningTask",
    "RunningTaskFields",
    "RunningVersion",
    "RunningVersionFields",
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
    "Sample",
    "SampleContainer",
    "SampleDatabases",
    "SampleExposition",
    "SampleHost",
    "SampleKeyValue",
    "SampleKeyValueKeyServerSample",
    "SampleKeyValueKeyServerSampleInfoReading",
    "SampleListing",
    "SampleMetrics",
    "SamplePooler",
    "SamplePostgres",
    "SavedPlan",
    "ScalingCause",
    "ScalingCauseDeclared",
    "ScalingCauseTarget",
    "ScalingCauseTargetTargetScalingTarget",
    "ScalingCauseTargetTargetScalingTargetQueueAge",
    "ScalingTarget",
    "ScalingTargetCpu",
    "ScalingTargetMemory",
    "ScalingTargetQueueAge",
    "ScalingTargetRequests",
    "Schedule",
    "Schema",
    "SchemaAuthority",
    "SchemaConflict",
    "SchemaConflictIncompatible",
    "SchemaConflictUnrecorded",
    "Scope",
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
    "SelectionWorkloads",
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
    "ServerNetwork",
    "ServerRecovery",
    "ServerRecoveryWithdrawal",
    "ServerReturn",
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
    "SessionState",
    "SettingChanges",
    "SettingValue",
    "Settlement",
    "SettlementKept",
    "SettlementKeptKeptReason",
    "SettlementKeptKeptReasonArchived",
    "SettlementKeptKeptReasonArchivedFields",
    "SettlementKeptKeptReasonAttached",
    "SettlementKeptKeptReasonCrossed",
    "SettlementKeptKeptReasonData",
    "SettlementKeptKeptReasonGranted",
    "SettlementKeptKeptReasonGrantedFields",
    "SettlementKeptKeptReasonHolding",
    "SettlementKeptKeptReasonMoving",
    "SettlementKeptKeptReasonName",
    "SettlementKeptKeptReasonProtected",
    "SettlementKeptKeptReasonRestoring",
    "SettlementKeptKeptReasonShared",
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
    "ShareCredentialsKeyFields",
    "ShareCredentialsLogin",
    "ShareCredentialsLoginFields",
    "ShareDatabase",
    "ShareIdentity",
    "SharePrefix",
    "SharedFilesystem",
    "Side",
    "Signal",
    "SignalLimit",
    "SignalRetention",
    "Silence",
    "Skip",
    "SlotState",
    "SlotStateInvalid",
    "SlotStateName",
    "Snapshot",
    "SnapshotSource",
    "Software",
    "Source",
    "SourceMachine",
    "SourceNetwork",
    "SourceOther",
    "SourceSecurityGroup",
    "SourceTag",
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
    "Start",
    "State",
    "StateAdoptInput",
    "StateAuthorityInput",
    "StateDestination",
    "StateDestinationLocal",
    "StateHistory",
    "StateHistoryInput",
    "StateInspectInput",
    "StateMoveInput",
    "StateRecord",
    "StateRecordRecordsRecord",
    "StateRecordRecordsRecordCurrentRequest",
    "StateRecordRecordsRecordCurrentRequestOutcome",
    "StateRecordRecordsRecordCurrentRequestWithdrawal",
    "StateRecordRecordsRecordCurrentRequestWithdrawalRequested",
    "StateRecordRecordsRecordCurrentRequestWithdrawalSuperseded",
    "StateRepairInput",
    "StateSettleInput",
    "StateShareInput",
    "StateUnlockInput",
    "Statement",
    "StatementChargesCharge",
    "StaticRoute",
    "Statistics",
    "Status",
    "StatusLost",
    "StatusName",
    "StatusRecorded",
    "StatusRecordedFields",
    "StatusUnrecorded",
    "StatusUnrecordedUnrecordedObservation",
    "Stays",
    "StaysLent",
    "StaysLentFields",
    "StaysName",
    "StaysProtected",
    "Step",
    "Stop",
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
    "Subnet",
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
    "Summary",
    "SummaryPhase",
    "Supervision",
    "Survey",
    "Surveyed",
    "SurveyedHolder",
    "SurveyedHolderAnother",
    "SurveyedHolderName",
    "SurveyedHolderOther",
    "SuspendTimeout",
    "SuspendTimeoutAfter",
    "SuspendTimeoutNever",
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
    "TelemetryRetentionInput",
    "TelemetryServeInput",
    "TelemetrySignal",
    "TelemetrySloInput",
    "Term",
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
    "Transfer",
    "Tree",
    "TreeArray",
    "TreeObject",
    "UP",
    "Unattended",
    "UnavailableReading",
    "Undecided",
    "UndecidedForever",
    "UndecidedUntil",
    "Unfinished",
    "UnfinishedFailed",
    "UnfinishedPending",
    "UnfinishedRolling",
    "UnfinishedWithheld",
    "Uninstall",
    "UnitResult",
    "UnitResultName",
    "UnmetCopies",
    "UnmetDemand",
    "Unobserved",
    "UnobservedBehind",
    "UnobservedName",
    "UnreachedSubject",
    "Unread",
    "UpInput",
    "UpSession",
    "UpdateOutcome",
    "UpdateOutcomeCompleted",
    "UpdateOutcomeDeferred",
    "UpdateOutcomeRestartDue",
    "UpdateOutcomeRestarted",
    "UpdateOutcomeStopped",
    "UpgradePrice",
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
    "VerdictInconclusive",
    "VerdictWithin",
    "VerifiedRestore",
    "Version",
    "VersionCopies",
    "VersionStatus",
    "Visibility",
    "Volume",
    "VolumeAccess",
    "VolumeAccessVersions",
    "VolumeClaimRemoval",
    "VolumeMoveInput",
    "VolumeMoveTransfer",
    "VolumeMoveTransferCopyCopying",
    "VolumeMoveTransferOutcome",
    "VolumePublishInput",
    "VolumeSelectInput",
    "VolumeSource",
    "VolumeStorage",
    "VolumeVersions",
    "VolumeVersionsInput",
    "VolumeVersionsListing",
    "Volumes",
    "Vpc",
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
    "Withdrawal",
    "WithdrawalCause",
    "WithdrawalCauseLeaving",
    "WithdrawalCauseLost",
    "WithdrawalCauseRequested",
    "WithdrawalCauseUndeclared",
    "WithdrawalCauseUnreached",
    "WithdrawalCauseUnserving",
    "Withdrawn",
    "WithdrawnData",
    "WithheldSnapshot",
    "WithheldSnapshotEntrancesEntrance",
    "WithheldSnapshotEntrancesEntranceWithdrawal",
    "WithheldSnapshotMaintenance",
    "WithheldSnapshotReplicas",
    "WithheldSnapshotReplicasMembersMember",
    "WithheldSnapshotReplicasMembersMemberCopies",
    "WithheldSnapshotReplicasMembersMemberCopiesCounted",
    "WithheldSnapshotReplicasMembersMemberCopiesCountedFields",
    "WithheldSnapshotReplicasMembersMemberCopiesNumbered",
    "WithheldSnapshotReplicasMembersMemberService",
    "WithheldSnapshotReplicasMembersMemberServiceLeaving",
    "WithheldSnapshotReplicasMembersMemberServiceServing",
    "WithheldSnapshotReplicasMembersMemberServiceStarting",
    "WithheldSnapshotReplicasMembersMemberServiceStopped",
    "WithheldSnapshotServicesRecord",
    "WithheldSnapshotServicesRecordInstancesInstance",
    "WithheldSnapshotServicesRecordInstancesInstanceMembersMember",
    "WorkerDrain",
    "WorkerOrigin",
    "WorkerStatistics",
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
    "WorkloadRunStatusStopping",
    "WorkloadRunStatusStoppingReasonStop",
    "WorkloadRunStatusUnknown",
    "WorkloadRunsInput",
    "Writers",
    "Written",
    "Zone",
    "ZoneAwsRoute53",
    "ZoneAzureDns",
    "ZoneCloudflareZone",
    "ZoneDigitaloceanZone",
    "ZoneExternalZone",
    "ZoneExternalZoneFields",
    "ZoneGoogleDns",
]
