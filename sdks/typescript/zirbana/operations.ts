// Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types.

// --- [OPERATIONS] ----------------------------------------------------------------------

export const PROGRESS_PREFIX = "\u001E";

export type JsonValue = null | boolean | number | bigint | string | readonly JsonValue[] | { readonly [key: string]: JsonValue };

export type Absence = AbsenceUnpinned | AbsenceWithheld | AbsenceUnlocated | AbsenceApart | AbsenceUnadmitted | AbsenceUnread | AbsenceName;

export interface AbsenceApart {
    readonly apart: AbsenceApartFields;
}

export interface AbsenceApartFields {
    readonly target: string;
    readonly networks: string;
    readonly server: string;
}

export type AbsenceName = "ungranted" | "withdrawn" | "revoked" | "unissued" | "unsealed" | (string & Record<never, never>);

export interface AbsenceUnadmitted {
    readonly unadmitted: AbsenceUnadmittedFields;
}

export interface AbsenceUnadmittedFields {
    readonly target: string;
}

export interface AbsenceUnlocated {
    readonly unlocated: AbsenceUnlocatedFields;
}

export interface AbsenceUnlocatedFields {
    readonly target: string;
}

export interface AbsenceUnpinned {
    readonly unpinned: AbsenceUnpinnedFields;
}

export interface AbsenceUnpinnedFields {
    readonly pin: string;
}

export interface AbsenceUnread {
    readonly unread: AbsenceUnreadFields;
}

export interface AbsenceUnreadFields {
    readonly reason: string;
}

export interface AbsenceWithheld {
    readonly withheld: AbsenceWithheldFields;
}

export interface AbsenceWithheldFields {
    readonly fields: ReadonlyArray<Property>;
}

export interface Accelerators {
    readonly assignable: number;
    readonly devices: { readonly [key: string]: ReadonlyArray<AcceleratorsHolder> };
}

export type AcceleratorsHolder = AcceleratorsHolderWorkload | AcceleratorsHolderContainer | AcceleratorsHolderProcess;

export interface AcceleratorsHolderContainer {
    readonly container: string;
}

export interface AcceleratorsHolderProcess {
    readonly process: number;
}

export interface AcceleratorsHolderWorkload {
    readonly workload: string;
}

/** Existing bucket located by name in the provider account. */
export interface AccountBucket {
    /** Provider-assigned bucket name. */
    readonly bucket: string;
    /** Credential variable prefix for the bucket's account. */
    readonly credential?: string | null;
}

export interface AccountInventory {
    readonly backend: string;
    readonly environment: string;
    readonly observedAt: string;
    readonly objects: ReadonlyArray<AccountInventoryInventoryObject>;
    readonly unread: ReadonlyArray<ReportUnread>;
}

export interface AccountInventoryInventoryObject {
    readonly kind: string;
    readonly provider: string;
    readonly account: string | null;
    readonly region: string | null;
    readonly zone: string | null;
    readonly parent: InventoryObjectIdentity | null;
    readonly id: string;
    readonly immutable: string;
    readonly name: string | null;
    readonly address: string | null;
    readonly holder: string | null;
    readonly observed: JsonValue;
    readonly related?: string | null;
}

/** Account at a certificate authority that orders TLS certificates. */
export interface Acme {
    /** Contact address for the ACME account. */
    readonly email: string;
    /** Certificate authority to order from. Defaults to Let's Encrypt. */
    readonly authority?: CertificateAuthority | null;
    /** How the authority sees that a hostname is yours. Defaults to `dns` for wildcards and beside a second entrance, and to `http` otherwise. Beside a wildcard, every hostname in a zone at its provider takes `dns` too. */
    readonly challenge?: Challenge | null;
    /** Certificate profile that the authority offers. At Let's Encrypt, `shortlived` stands for certificates that last six days. Omit for the authority's default. */
    readonly profile?: string | null;
}

export type Action = "keep" | "check" | "create" | "read" | "adopt" | "update" | "replace" | "remove" | "run" | (string & Record<never, never>);

export type ActionInput = ActionInputPreview | ActionInputPipeline | ActionInputName;

export type ActionInputName = "plan" | "promote" | "drift" | "report";

export interface ActionInputPipeline {
    readonly pipeline: ActionInputPipelineFields;
}

export interface ActionInputPipelineFields {
    readonly engineRepository?: string | null;
    readonly engineRun?: number | bigint | null;
    readonly engineVersion?: string | null;
    readonly language?: Language | null;
    /** (default: false) */
    readonly noDefinition?: boolean;
    readonly runner?: string | null;
    readonly schedule?: string | null;
}

export interface ActionInputPreview {
    readonly preview: ActionInputPreviewFields;
}

export interface ActionInputPreviewFields {
    readonly number: number | bigint;
}

export type ActiveState = "active" | "activating" | "reloading" | "deactivating" | "inactive" | "failed" | "other" | (string & Record<never, never>);

export interface Activity {
    readonly step: string;
    readonly transfer: ActivityTransfer | null;
    readonly since: string;
}

export interface ActivityTransfer {
    readonly doneBytes: number | bigint;
    readonly totalBytes: number | bigint | null;
}

export type AddressFamily = "ipv4" | "ipv6" | (string & Record<never, never>);

export type AddressScope = "global" | "site" | "link" | "host" | "other" | (string & Record<never, never>);

export interface AddressSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<SurveyedAddress>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export interface Addressed {
    readonly hostname: string;
    readonly zone: EnvironmentZone;
    readonly route: EnvironmentRoute;
}

export interface AdministratorLogin {
    readonly user: string;
    readonly database: string;
    readonly password: AdministratorSource;
}

export type AdministratorSource = "caller" | "secretStore" | "supplier" | (string & Record<never, never>);

/** An IPv4 range, or `runner` for the public address of the computer that applies. */
export type Admission = "runner" | (string & Record<never, never>);

export interface Adoption {
    readonly environment: string;
    readonly machine: string;
    readonly sshHostKey: string;
    readonly allocation: string | null;
    readonly changed: boolean;
}

export interface AlertAcknowledgeInput {
    readonly environment: string;
    readonly occurrence: string;
    readonly machine?: string | null;
}

export interface AlertAcknowledgeReport {
    readonly machine: string;
    readonly alert: Occurrence;
}

export interface AlertIdentity {
    readonly definition: string;
    readonly rule: string;
    readonly subject: { readonly [key: string]: string };
}

export interface AlertListInput {
    readonly environment: string;
    /** (default: false) */
    readonly active?: boolean;
    readonly limit?: number | null;
    readonly machine?: string | null;
    readonly since?: string | null;
}

export interface AlertListReport {
    readonly machines: { readonly [key: string]: AlertListReportHistory };
}

export interface AlertListReportHistory {
    readonly alerts: ReadonlyArray<Occurrence>;
    readonly silences: ReadonlyArray<Silence>;
}

/** Named destination for firing alerts and their recoveries. */
export interface AlertReceiver {
    readonly name: string;
    readonly transport: AlertTransport;
    /** Lowest severity to send to this receiver. Defaults to info. (default: "info") */
    readonly minimum: Severity;
    /** Time allowed for one delivery attempt. Defaults to the monitoring timeout. */
    readonly timeout?: string | null;
}

export interface AlertSilenceInput {
    readonly environment: string;
    readonly duration: string;
    readonly machine?: string | null;
    readonly reason?: string | null;
    readonly rule?: string | null;
    readonly scope?: string | null;
    readonly subject?: ReadonlyArray<string>;
}

export interface AlertSilenceReport {
    readonly machines: { readonly [key: string]: Silence };
}

export type AlertState = "clear" | "undetermined" | "firing" | (string & Record<never, never>);

/** Transport used to send alert notifications. */
export type AlertTransport = AlertTransportAlertWebhook | AlertTransportAlertSlack | AlertTransportAlertPagerDuty | AlertTransportAlertMail;

/** Send a message through an SMTP relay for each firing alert and its recovery. */
export interface AlertTransportAlertMail {
    readonly alertMail: AlertTransportAlertMailFields;
}

export interface AlertTransportAlertMailFields {
    /** Variable holding the SMTP relay URL, including credentials when required. */
    readonly relay: string;
    readonly from: string;
    readonly to: string;
}

/** Trigger and resolve through the PagerDuty Events API v2 integration. */
export interface AlertTransportAlertPagerDuty {
    readonly alertPagerDuty: AlertTransportAlertPagerDutyFields;
}

export interface AlertTransportAlertPagerDutyFields {
    /** Variable holding the Events API v2 integration key. */
    readonly routingKey: string;
    /** Override the PagerDuty Events API v2 enqueue URL. */
    readonly endpoint?: string | null;
}

/** Post firing and recovery messages through a Slack incoming webhook. */
export interface AlertTransportAlertSlack {
    readonly alertSlack: AlertTransportAlertSlackFields;
}

export interface AlertTransportAlertSlackFields {
    /** Variable holding the complete Slack incoming webhook URL. */
    readonly url: string;
}

/** POST a JSON notification to an HTTP or HTTPS receiver. */
export interface AlertTransportAlertWebhook {
    readonly alertWebhook: AlertTransportAlertWebhookFields;
}

export interface AlertTransportAlertWebhookFields {
    readonly endpoint: string;
    /** Request headers and the variable names that supply their values. */
    readonly headers?: { readonly [key: string]: string } | null;
}

export interface Alias {
    readonly name: string;
    readonly target: string;
}

export interface Allocation {
    readonly power: PowerState;
    readonly lifecycle: MachineLifecycle;
    readonly disks: ReadonlyArray<MachineDisk>;
}

/** Both versions serve at the weight of a step and are compared. */
export interface Analysis {
    readonly since: string;
    readonly progress: AnalysisProgress;
}

export type AnalysisProgress = AnalysisProgressPaused | AnalysisProgressName;

export type AnalysisProgressName = "comparing" | "promoted" | (string & Record<never, never>);

export interface AnalysisProgressPaused {
    readonly paused: Pause;
}

export interface AnonymousVolume {
    readonly volume: string;
    readonly created?: string | null;
}

/** Description of what a process answers. */
export type Api = ApiOpenapi | ApiGrpc;

/** gRPC services of `.proto` files. The proxy and the readiness probe speak HTTP/2 without TLS to the process then. */
export interface ApiGrpc {
    readonly grpc: ApiGrpcFields;
}

export interface ApiGrpcFields {
    /** Folder of the `.proto` files, relative to the app's folder. Their imports start there. */
    readonly protos: string;
}

/** HTTP operations of an OpenAPI document, version 3.0 to 3.2. */
export interface ApiOpenapi {
    readonly openapi: ApiOpenapiFields;
}

export interface ApiOpenapiFields {
    /** Document as JSON or YAML, relative to the app's folder. Files it refers to stand in that folder too. */
    readonly document: string;
    /** Command that prints the document as JSON. It runs on your computer in the app's folder with the settings of the process, and `generate` writes what it prints into `document`. By default the file stays as you wrote it. */
    readonly print?: readonly [string, ...ReadonlyArray<string>] | null;
}

/** Deployable application with a source, processes, resource requests, and settings. */
export interface App {
    readonly id: string;
    /** Application build input, static files, or prebuilt image. */
    readonly source: AppSource;
    /** Resource and process requests keyed by the names the app uses to access them. (default: {}) */
    readonly resources: { readonly [key: string]: AppRequest };
    /** Values the app reads by key, each with the type of its value. An environment can override them. (default: {}) */
    readonly settings: { readonly [key: string]: Expression };
    /** Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process. (default: {}) */
    readonly processes: { readonly [key: string]: AppProcess };
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Environment variables for every process of this app. */
    readonly env?: { readonly [key: string]: Expression };
    /** Files for every process of this app, by absolute path in its container. State the contents alone, or beside an owner and a mode. */
    readonly files?: { readonly [key: string]: AppFilesValue };
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

export interface AppException {
    readonly kind: string | null;
    readonly message: string | null;
    readonly place: string | null;
    readonly at: string;
    readonly trace: string | null;
}

export type AppFilesValue = ProgramFile | Expression;

/** Identity provider registration for an app. */
export interface AppIdentity {
    /** Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE. */
    readonly callback?: string | null;
}

export type AppImage = AppImageBuild | AppImageCopy | AppImageImage | AppImageOpen | AppImageTransfer;

export interface AppImageBuild {
    readonly build: AppImageBuildFields;
}

export interface AppImageBuildFields {
    readonly capture: string;
    readonly sources: { readonly [key: string]: BuildSource };
    readonly builders?: { readonly [key: string]: string };
}

export interface AppImageCopy {
    readonly copy: AppImageCopyFields;
}

export interface AppImageCopyFields {
    readonly from: string;
}

export interface AppImageImage {
    readonly image: AppImageImageFields;
}

export interface AppImageImageFields {
    readonly image: string;
}

export interface AppImageMachineImage {
    readonly image: string;
    readonly from?: string | null;
}

export interface AppImageOpen {
    readonly open: AppImageOpenFields;
}

export interface AppImageOpenFields {
    readonly reason: string;
}

export interface AppImageTransfer {
    readonly transfer: AppImageTransferFields;
}

export interface AppImageTransferFields {
    readonly images: { readonly [key: string]: AppImageMachineImage };
}

/** Application process or one-time task. Continuous processes restart after exit. */
export interface AppProcess {
    /** Run continuously, once per release, as a seed for a new database, on a schedule, or on request. (default: "continuous") */
    readonly run: AppProcessRun;
    /** Readiness, liveness and shutdown behavior. (default: {"stop":{"within":"10s"}}) */
    readonly keep: ProcessLifecycle;
    /** Processes, containers and daemons that must be ready before this one starts. An app stands for its only process. */
    readonly after?: ReadonlyArray<string>;
    /** What the process answers on its port. Apps that name the process among their `resources` get a client with typed calls. By default they get its address alone. */
    readonly api?: Api | null;
    /** CPUs requested and limited per replica, such as `2` or `0.5`. Omit for no limit. */
    readonly cpus?: number | null;
    /** Development server to run in place of `entry` under `up`, such as `["pnpm", "dev"]`. It gets edited files in place and reloads by itself. By default an edited version starts beside the running one and takes over once it is ready. */
    readonly develop?: readonly [string, ...ReadonlyArray<string>] | null;
    /** Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command. */
    readonly entry?: readonly [string, ...ReadonlyArray<string>] | null;
    /** Environment values for this process. These replace app environment values under the same variable names. */
    readonly env?: { readonly [key: string]: Expression };
    /** Files for this process, by absolute path in its container. These replace app files at the same path. */
    readonly files?: { readonly [key: string]: AppProcessFilesValue };
    /** Number of GPUs required per replica. Omit to request none. */
    readonly gpus?: number | null;
    /** Files and folders whose changes run a release task again during development, relative to the repository root. By default every source file of the app counts. */
    readonly inputs?: ReadonlyArray<string>;
    /** Memory requested and limited per replica. Omit for no limit. */
    readonly memory?: string | null;
    /** Named volumes by absolute path in the container. */
    readonly mounts?: { readonly [key: string]: string };
    /** Listening port used by routes and readiness. Static file servers default to 8787. Tasks cannot listen on a port. */
    readonly port?: number | null;
    /** Time one run of a task may take before it is stopped and counts as failed. Omit for no limit. Continuous processes take none. */
    readonly timeout?: string | null;
}

export type AppProcessFilesValue = ProgramFile | Expression;

/** Run continuously, once per release, as a seed for a new database, on a schedule, or on request. (default: "continuous") */
export type AppProcessRun = AppProcessRunSeed | AppProcessRunSchedule | AppProcessRunName;

export type AppProcessRunName = "continuous" | "release" | "manual" | (string & Record<never, never>);

export interface AppProcessRunSchedule {
    readonly schedule: Schedule;
}

export interface AppProcessRunSeed {
    readonly seed: string;
}

/** Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend. */
export type AppRequest = AppRequestPostgres | AppRequestBucket | AppRequestCache | AppRequestKv | AppRequestStream | AppRequestQueue | AppRequestReceive | AppRequestIdentity | AppRequestProcess;

/** Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app. */
export interface AppRequestBucket {
    readonly bucket: Bucket;
}

/** Cache with isolated keys and pub/sub channels. The server can evict cached keys. */
export interface AppRequestCache {
    readonly cache: ResourceOptions;
}

/** Request sign-in for an app. Identity provider deployment is unavailable. */
export interface AppRequestIdentity {
    readonly identity: AppIdentity;
}

/** Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired. */
export interface AppRequestKv {
    readonly kv: Kv;
}

/** A PostgreSQL database. */
export interface AppRequestPostgres {
    readonly postgres: Postgres;
}

/** Another app's process, reached through its address. */
export interface AppRequestProcess {
    readonly process: string;
}

/** Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs. */
export interface AppRequestQueue {
    readonly queue: Queue;
}

/** Receive and process jobs from a named queue. Exactly one app can receive from each named queue. */
export interface AppRequestReceive {
    readonly receive: Receive;
}

/** Append-only event stream that keeps its entries for a declared time. */
export interface AppRequestStream {
    readonly stream: Stream;
}

/** Application source to build, static files to serve, or an existing container image. */
export type AppSource = AppSourceFiles | AppSourceDockerfile | AppSourceImage | Base;

/** Build an existing Dockerfile. A process without an `entry` runs the image command. */
export interface AppSourceDockerfile {
    readonly dockerfile: Dockerfile;
}

/** Static files served directly or produced by an app build. */
export interface AppSourceFiles {
    readonly files: Files;
}

/** Existing container image pinned by digest. */
export interface AppSourceImage {
    readonly image: BackendImage;
}

export interface AppStatus {
    readonly release?: string | null;
    readonly returned?: Returned | null;
    readonly rollout?: OpenRollout | null;
    readonly unmet?: { readonly [key: string]: UnmetDemand };
    readonly verdict?: Verdict | null;
}

/** How far a new version has taken over from the former one. */
export type AppStatusRollout = AppStatusRolloutAdvancing | AppStatusRolloutReturning;

export interface AppStatusRolloutAdvancing {
    readonly advancing: AppStatusRolloutAdvancingFields;
}

export interface AppStatusRolloutAdvancingFields {
    readonly weight: number;
    readonly rollback: Rollback;
    readonly analysis?: Analysis | null;
}

export interface AppStatusRolloutReturning {
    readonly returning: RolloutCause;
}

export interface Application {
    readonly source: string;
    readonly access: string | null;
    readonly resources: { readonly [key: string]: ApplicationResource };
    readonly processes: { readonly [key: string]: ApplicationProcess };
}

export interface ApplicationProcess {
    readonly process: string;
    readonly entry: ReadonlyArray<string> | null;
    readonly port: number | null;
    readonly published: number | null;
    readonly memory: string | null;
    readonly cpus: number | null;
    readonly gpus: number | null;
    readonly run: ApplicationProcessRun;
    readonly on: { readonly [key: string]: number | bigint };
    readonly keep: ApplicationProcessLifecycle;
    readonly unavailable: Failure<null> | null;
    readonly callers?: ReadonlyArray<string>;
    readonly mounts?: { readonly [key: string]: string };
    readonly timeout?: string | null;
}

/** Readiness, liveness and shutdown settings for an application process or container. */
export interface ApplicationProcessLifecycle {
    /** Shutdown signal and grace period. (default: {"within":"10s"}) */
    readonly stop: LifecycleStop;
    /** Time that open connections, such as WebSockets, may go on after a copy gets no new requests and before it is told to stop. It ends early once none is left. Defaults to the grace period of `stop`. */
    readonly drain?: string | null;
    /** Liveness probe. Its machine restarts the program after failures in a row, once its start is over. A probe that never passed restarts nothing. Ask the program alone. A probe that asks a database restarts the copies when the database is down, and belongs in `ready`. Local runs do not probe. */
    readonly live?: Live | null;
    /** Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs. */
    readonly ready?: Ready | null;
    /** How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. */
    readonly reload?: Reload | null;
}

export type ApplicationProcessRun = ApplicationProcessRunSeed | ApplicationProcessRunSchedule | ApplicationProcessRunName;

export type ApplicationProcessRunName = "continuous" | "release" | "manual" | (string & Record<never, never>);

export interface ApplicationProcessRunSchedule {
    readonly schedule: Schedule;
}

export interface ApplicationProcessRunSeed {
    readonly seed: string;
}

export type ApplicationResource = ApplicationResourceEndpoint | ApplicationResourceService | ApplicationResourceProcess | ApplicationResourceGranted | ApplicationResourceUnresolved;

export interface ApplicationResourceEndpoint {
    readonly address: string;
    readonly category: ServiceKind;
    readonly role: string | null;
    readonly variables: ReadonlyArray<string>;
    readonly owner: string;
    readonly account: string | null;
    readonly schema: SchemaAuthority;
}

export interface ApplicationResourceGranted {
    readonly address: string;
    readonly category: ServiceKind;
    readonly role: string | null;
    readonly variables: ReadonlyArray<string>;
    readonly contract: string;
}

export interface ApplicationResourceProcess {
    readonly address: string;
    readonly category: ServiceKind;
    readonly role: string | null;
    readonly variables: ReadonlyArray<string>;
    readonly process: string;
}

export interface ApplicationResourceService {
    readonly address: string;
    readonly category: ServiceKind;
    readonly role: string | null;
    readonly variables: ReadonlyArray<string>;
    readonly instance: string;
    readonly owner: string;
}

export interface ApplicationResourceUnresolved {
    readonly address: string;
    readonly category: ServiceKind;
    readonly role: string | null;
    readonly variables: ReadonlyArray<string>;
    readonly unresolved: Failure<null>;
}

export interface Applied {
    readonly outcomes: ReadonlyArray<RetirementOutcome>;
    readonly failures: ReadonlyArray<Failure<null>>;
}

export interface ApplyApplied {
    readonly plan: Plan;
    readonly release: DeploymentIdentity | null;
    readonly released: ReadonlyArray<string>;
    readonly removed: ReadonlyArray<string>;
    readonly machines: { readonly [key: string]: MachineApplied };
    readonly notes: ReadonlyArray<Note>;
    readonly unfinished: { readonly [key: string]: Unfinished };
    readonly failures: ReadonlyArray<Failure<null>>;
}

export interface ApplyInput {
    /** (default: []) */
    readonly apps?: ReadonlyArray<string>;
    /** (default: false) */
    readonly detach?: boolean;
    readonly environment?: string | null;
    /** (default: false) */
    readonly handoff?: boolean;
    readonly parallel?: number | bigint | null;
    readonly plan?: string | null;
}

export interface ApplyRemoved {
    readonly source: ArchivedSource;
    readonly archive: string;
    readonly wasAbsent: boolean;
    readonly forgotten?: Store | null;
}

export type ApplyReport = ApplyReportReceipt | ApplyReportApplied | ApplyReportPartialPlan | ApplyReportRemoved | ApplyReportArchiveRemoved | ApplyReportRestored | ApplyReportFormerDataRemoved;

export interface ApplyReportApplied {
    readonly kind: "applied";
    readonly value: ApplyApplied;
}

export interface ApplyReportArchiveRemoved {
    readonly kind: "archiveRemoved";
    readonly value: ApplyRemoved;
}

export interface ApplyReportForgotten {
    readonly environment: string;
    readonly id: string;
    readonly removed: ReadonlyArray<FormerDatabase>;
}

export interface ApplyReportFormerDataRemoved {
    readonly kind: "formerDataRemoved";
    readonly value: ApplyReportForgotten;
}

export interface ApplyReportPartialPlan {
    readonly kind: "partialPlan";
    readonly value: Plan;
}

export interface ApplyReportReceipt {
    readonly kind: "receipt";
    readonly value: RunHandle;
}

export interface ApplyReportRemoved {
    readonly kind: "removed";
    readonly value: Applied;
}

export interface ApplyReportRestored {
    readonly kind: "restored";
    readonly value: Restored;
}

export interface Archive {
    readonly subject: Subject;
    readonly id: string;
    readonly captured: string;
    readonly expiry: Expiry;
    readonly bytes: number | bigint;
    readonly sha256: string;
    readonly hold: Hold | null;
    readonly description: JsonValue;
    readonly version?: string | null;
}

export interface ArchiveDeletion {
    /** Credential variable prefix for deletion. The writer uses a different credential. */
    readonly credential: string;
    /** Machine that runs retention, for `continuous` too. It must not write archives. Omit to run retention through the operator. */
    readonly on?: string | null;
}

export interface ArchiveReader {
    readonly "pg-restore-directory-zstd-statistics": ArchiveReaderPgRestoreDirectoryZstdStatistics;
}

export interface ArchiveReaderPgRestoreDirectoryZstdStatistics {
    readonly major: number;
}

export type ArchivedSource = ArchivedSourceSanitized | Selector;

export interface ArchivedSourceSanitized {
    readonly sanitized: string;
}

export interface ArchiverActivity {
    readonly archived: number | bigint;
    readonly failed: number | bigint;
    readonly last_archive: string | null;
    readonly last_failure: string | null;
    readonly reset: string | null;
}

export type AssetDetails = AssetDetailsDisk | AssetDetailsSnapshot | AssetDetailsAddress | AssetDetailsImage;

export interface AssetDetailsAddress {
    readonly address: ObservedAssetDetailsAddress;
}

export interface AssetDetailsDisk {
    readonly disk: ObservedAssetDetailsDisk;
}

export interface AssetDetailsImage {
    readonly image: ObservedAssetDetailsImage;
}

export interface AssetDetailsSnapshot {
    readonly snapshot: ObservedAssetDetailsSnapshot;
}

/** Maximum start attempts. Accepts a positive count or `unlimited`. */
export type Attempts = "unlimited" | number;

export interface AuthorityReport {
    /** Certificates of the environment's own authority in PEM. While another one takes over, both are here */
    readonly certificates: string;
}

/** How controllers recover a lost machine. */
export interface AutomaticRecovery {
    /** Time without contact to most controllers after which the machine counts as lost. Its supplier can confirm it earlier. Defaults to 2 minutes. (default: "2m") */
    readonly after: string;
    /** Order a new server when the lost one is gone or does not start again. Servers with a paid term are never ordered this way. Defaults to true. (default: true) */
    readonly replace: boolean;
}

/** Range of copies whose count follows the use of a program. */
export interface Autoscale {
    /** Fewest copies. With `0`, the program has no copy until a job waits for it, which takes a `queueAge` target. */
    readonly min: number;
    /** Most copies. */
    readonly max: number;
    /** Use that the copies should have on average. The target that takes the most copies decides their count. */
    readonly targets: readonly [AutoscaleScalingTarget, ...ReadonlyArray<AutoscaleScalingTarget>];
    /** Time for which fewer copies have to suffice before any stops. Defaults to 5 minutes. More copies start at once. */
    readonly stabilization?: string | null;
}

/** Use of the copies of a program, and the value to keep it at. */
export type AutoscaleScalingTarget = AutoscaleScalingTargetCpu | AutoscaleScalingTargetMemory | AutoscaleScalingTargetRequests | AutoscaleScalingTargetQueueAge;

/** Part of its CPU limit that a copy uses, at most 0.9. */
export interface AutoscaleScalingTargetCpu {
    readonly cpu: number;
}

/** Part of its memory limit that a copy uses, at most 0.9. */
export interface AutoscaleScalingTargetMemory {
    readonly memory: number;
}

/** Age that the oldest job ready for the program may reach. */
export interface AutoscaleScalingTargetQueueAge {
    readonly queueAge: string;
}

/** Requests per second that a copy gets. */
export interface AutoscaleScalingTargetRequests {
    readonly requests: number;
}

export type Awaited = "time" | "nextRun" | "action" | (string & Record<never, never>);

export interface AwaitedArchive {
    readonly reservation: string;
    readonly store: Store;
    readonly source: AwaitedSource;
    readonly owners: ReadonlyArray<string>;
}

export type AwaitedSource = AwaitedSourceArchive | AwaitedSourceContinuous;

export interface AwaitedSourceArchive {
    readonly archive: Archive;
}

export interface AwaitedSourceContinuous {
    readonly continuous: AwaitedSourceContinuousFields;
}

export interface AwaitedSourceContinuousFields {
    readonly recovery: ServerRecovery;
    readonly until: string;
}

/** An EC2 instance in an AWS region. Without `launch`, the plan prices the offering and creates nothing. */
export interface AwsEc2 {
    /** The EC2 instance type, such as `c8g.large`. */
    readonly instanceType: string;
    /** The AWS region. */
    readonly region: string;
    /** Credential variable prefix for the AWS account. */
    readonly credential?: string | null;
    /** Image and network of the instance to create. */
    readonly launch?: AwsLaunch | null;
    /** An Availability Zone in that region. Omit it to discover all zone offerings. */
    readonly zone?: string | null;
}

/** Amazon EFS filesystem in an AWS region. It grows and shrinks with its files. */
export interface AwsEfs {
    /** The AWS region. */
    readonly region: string;
    /** Throughput of the filesystem. Defaults to `elastic`. (default: "elastic") */
    readonly throughput: AwsThroughput;
    /** IDs of existing subnets to mount the filesystem from, one per Availability Zone. Leave it out when declared subnets list the machines that mount it. (default: []) */
    readonly subnets: ReadonlyArray<string>;
    /** IDs of existing security groups, whose rules decide who connects to the filesystem. Leave it out when declared subnets list the machines that mount it. (default: []) */
    readonly securityGroups: ReadonlyArray<string>;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Daily backups that AWS keeps and charges for. Omit to leave them to AWS, which makes them for a filesystem in a single `zone`. The `backup` of an environment is separate and writes archives of its own. */
    readonly automaticBackups?: boolean | null;
    /** Credential variable prefix for the AWS account. */
    readonly credential?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** An Availability Zone in that region that alone keeps the files. Omit to keep them in several zones. */
    readonly zone?: string | null;
}

/** Image and network of an EC2 instance to create. */
export interface AwsLaunch {
    /** The Amazon Machine Image to launch. */
    readonly ami: string;
    /** IDs of existing security groups. Omit to use the default group of the network. (default: []) */
    readonly securityGroups: ReadonlyArray<string>;
    /** Assign a public IPv4 address. Defaults to `true`. With `private: true` on the machine, the subnet decides. */
    readonly publicIp?: boolean | null;
    /** Name of an existing EC2 key pair to admit beside the engine's own key. */
    readonly sshKey?: string | null;
    /** An existing subnet ID. Leave it out when a declared subnet lists this machine. */
    readonly subnet?: string | null;
}

/** Amazon RDS for PostgreSQL in an AWS region. New servers take the extensions RDS lists for their version, queues and streams from PostgreSQL 19, and require databases without schema files. */
export interface AwsRds {
    /** The AWS region. */
    readonly region: string;
    /** The RDS database instance class. */
    readonly class: string;
    readonly credential?: string | null;
    /** IDs of existing security groups, whose rules decide who connects to the server. Include one that admits the computer that applies. Omit to use the default group of the VPC, which admits its own members alone. */
    readonly securityGroups?: ReadonlyArray<string>;
}

export interface AwsS3 {
    readonly bucket: string;
    /** Prefix for this bucket's AWS credentials. */
    readonly credential?: string | null;
    /** AWS region. When omitted the AWS SDK resolves the region. */
    readonly region?: string | null;
}

/** Throughput mode of an EFS filesystem. */
export type AwsThroughput = AwsThroughputProvisioned | AwsThroughputName;

export type AwsThroughputName = "elastic" | "bursting" | (string & Record<never, never>);

/** Hold a fixed throughput in MiB per second. */
export interface AwsThroughputProvisioned {
    readonly provisioned: number;
}

export interface AwsZone {
    readonly id: string;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    readonly credential?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint. */
    readonly region?: string | null;
}

/** Existing Azure Blob Storage container. A token stated in `AZURE_ACCESS_TOKEN` must be issued for `https://storage.azure.com`. */
export interface AzureBlob {
    /** Storage account name. */
    readonly account: string;
    readonly container: string;
    /** Credential variable prefix for Azure. */
    readonly credential?: string | null;
}

/** Azure Files share with NFS in a subscription and location. */
export interface AzureFiles {
    /** The Azure subscription ID. */
    readonly subscription: string;
    /** The Azure location name. */
    readonly region: string;
    /** Resource group of the share. */
    readonly resourceGroup: string;
    /** Where Azure keeps copies of the files. Defaults to `zone`. (default: "zone") */
    readonly redundancy: AzureRedundancy;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Credential variable prefix for Azure. */
    readonly credential?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** Provisioned IOPS. Omit to use what Azure recommends for the size. */
    readonly iops?: number | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Capacity. Required for a new share. A larger size grows it. */
    readonly size?: string | null;
    /** The ARM resource ID of an existing subnet for the private endpoint of the share. Leave it out when a declared subnet lists the machines that mount it. */
    readonly subnet?: string | null;
    /** Provisioned throughput in MiB per second. Omit to use what Azure recommends for the size. */
    readonly throughput?: number | null;
}

/** Azure Database for PostgreSQL Flexible Server. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files. */
export interface AzureFlexibleServer {
    /** The Azure subscription ID. */
    readonly subscription: string;
    /** The Azure location name. */
    readonly region: string;
    /** Resource group of the server. */
    readonly resourceGroup: string;
    /** The Flexible Server SKU tier. */
    readonly tier: string;
    /** The Flexible Server SKU name. */
    readonly size: string;
    /** Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone. */
    readonly admits?: ReadonlyArray<Admission>;
    readonly credential?: string | null;
}

/** An Azure image resource ID or a version of a platform image. */
export type AzureImage = AzureImageId | AzureImageMarketplace;

export interface AzureImageId {
    readonly id: string;
}

export interface AzureImageMarketplace {
    readonly marketplace: AzureImageMarketplaceFields;
}

export interface AzureImageMarketplaceFields {
    readonly publisher: string;
    readonly offer: string;
    readonly sku: string;
    readonly version: string;
}

/** Image and network of a virtual machine to create. */
export interface AzureLaunch {
    readonly image: AzureImage;
    /** The ARM resource ID of an existing network interface. Omit when a declared subnet assigns this machine. */
    readonly networkInterface?: string | null;
    /** Security type. Omit to let Azure choose Trusted Launch where image and size allow it. */
    readonly security?: AzureSecurity | null;
}

/** Copies of an Azure share within its region. */
export type AzureRedundancy = "zone" | "local" | (string & Record<never, never>);

/** `trusted-launch` starts with Secure Boot and a virtual TPM. `standard` has neither, for unsigned drivers and for machine images. */
export type AzureSecurity = "standard" | "trusted-launch" | (string & Record<never, never>);

/** An Azure virtual machine in a subscription and location. Without `launch`, the plan prices the offering and creates nothing. */
export interface AzureVirtualMachine {
    /** The Azure subscription ID. */
    readonly subscription: string;
    /** The Azure location name. */
    readonly region: string;
    /** The virtual machine SKU name. */
    readonly size: string;
    /** Credential variable prefix for Azure. */
    readonly credential?: string | null;
    /** Image and network of the virtual machine to create. */
    readonly launch?: AzureLaunch | null;
    /** Resource group for the machine and the objects created with it. Required with `launch`. */
    readonly resourceGroup?: string | null;
    /** A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings. */
    readonly zone?: string | null;
}

export interface AzureZone {
    readonly id: string;
    readonly subscription: string;
    readonly resourceGroup: string;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    readonly credential?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

/** Backend definition containing apps, environments, and defaults shared across deployments. */
export interface Backend {
    /** Version of the SDK that emitted the definition. */
    readonly schema: string;
    /** Backend name used to identify its deployments and resources. */
    readonly backend: string;
    /** Default sources for application values, supplier credentials and state credentials. Each unspecified scope uses the process environment. (default: {}) */
    readonly secrets: SecretSources;
    /** Builders of images and the steps they share. An environment can state its own. By default, images are built on the machines that run them. (default: {}) */
    readonly builds: Builds;
    /** Registries that need another connection than HTTPS with a publicly trusted certificate, by the host that images name. `apply` sets up the Docker of each machine for them, and `up` that of this computer. (default: {}) */
    readonly registries: { readonly [key: string]: RegistryConnection };
    /** Default hosted services by resource category. Named environments can override individual categories. (default: []) */
    readonly hosted: ReadonlyArray<HostedService>;
    /** Configuration for running the backend on the development computer. (default: {"containers":[],"daemons":[],"docker":{},"instances":[],"overrides":[],"postgres":{},"selfHosted":[],"volumes":[]}) */
    readonly local: Local;
    /** Apps defined in this backend. Named environments run every app by default. (default: []) */
    readonly apps: ReadonlyArray<App>;
    /** Named deployment environments, such as staging and production. (default: []) */
    readonly environments: ReadonlyArray<Environment>;
    /** How a code host promotes revisions and manages previews for this backend. */
    readonly delivery?: BackendDelivery | null;
    /** Store through which environments of other backends read what this one grants. Defaults to `state`. State the same one in each backend that grants or uses. */
    readonly exchange?: Store | null;
    /** Encrypted network that the machines of each environment join. An environment can state its own. */
    readonly mesh?: Mesh | null;
    /** Repository that receives images built from this definition and the source of each, such as `ghcr.io/acme/shop`. An environment can name its own. */
    readonly registry?: string | null;
    /** Existing dedicated store for remote state. A bucket must support conditional object writes and be separate from the backup bucket. */
    readonly state?: Store | null;
    /** Default OpenTelemetry export destination for application processes. */
    readonly telemetry?: Telemetry | null;
    /** Maximum duration of an engine operation, measured from command start. Omit to use the caller's deadlines and cancellation. */
    readonly timeout?: string | null;
}

export interface BackendCount {
    readonly database: string;
    readonly role: string | null;
    readonly status: BackendStatus | null;
    readonly count: number | bigint;
}

export interface BackendDelivery {
    readonly "github.delivery": GithubDelivery;
}

/** Prebuilt container image. */
export interface BackendImage {
    /** Container image reference pinned by digest. */
    readonly reference: string;
}

export interface BackendStatus {
    readonly backend_type: BackendType;
    readonly state: SessionState;
    readonly wait_event_type: WaitEventType | null;
}

export type BackendType = "client backend" | (string & Record<never, never>);

export interface Backup {
    readonly id: string;
    readonly createdAt: string | null;
    readonly bytes: number | bigint | null;
    readonly ready: boolean;
}

export interface BackupCreateInput {
    readonly environment: string;
    readonly data?: string | null;
    /** (default: false) */
    readonly sanitized?: boolean;
}

export interface BackupForgetInput {
    readonly environment: string;
    readonly id: string;
    readonly out?: string | null;
}

export type BackupKind = "full" | "differential" | "incremental" | (string & Record<never, never>);

export interface BackupListBackups {
    readonly archives: ReadonlyArray<Archive>;
    readonly continuous?: ReadonlyArray<ServerArchive>;
    readonly failures?: ReadonlyArray<Failure<null>>;
    readonly former?: ReadonlyArray<FormerArchives>;
    readonly unread?: ReadonlyArray<BackupsUnread>;
}

export interface BackupListInput {
    readonly environment: string;
    readonly data?: string | null;
    /** (default: false) */
    readonly sanitized?: boolean;
    /** (default: false) */
    readonly versions?: boolean;
}

export interface BackupPruneInput {
    readonly environment: string;
    /** (default: false) */
    readonly apply?: boolean;
}

export interface BackupRemoveInput {
    readonly environment: string;
    readonly data: string;
    readonly archive: string;
    readonly out?: string | null;
    /** (default: false) */
    readonly sanitized?: boolean;
}

export interface BackupRestoreInput {
    readonly environment: string;
    readonly archive?: string | null;
    readonly at?: string | null;
    readonly data?: string | null;
    readonly keepUntil?: string | null;
    readonly out?: string | null;
    readonly timeline?: number | null;
    /** (default: []) */
    readonly unsent?: ReadonlyArray<string>;
    /** (default: false) */
    readonly withdraw?: boolean;
}

/** An explicit schedule and retention policy for recovery copies in the selected bucket. */
export interface BackupSchedule {
    /** Time between scheduled backup attempts for one database or key-value store. */
    readonly every: string;
    /** Time to keep each copy the schedule made, such as `30d`. The newest one stays, and copies made on request stay until you remove them. */
    readonly keep: string;
    /** Longest time one run may take before it is ended, so that it holds no later one back. Defaults to `every`, which it cannot exceed. */
    readonly within?: string | null;
}

export interface BackupTestInput {
    readonly archive?: string | null;
    readonly at?: string | null;
    readonly data?: string | null;
    readonly environment?: string;
    readonly live?: string | null;
    readonly machine?: string | null;
    readonly timeline?: number | null;
}

export type BackupsUnread = BackupsUnreadMalformed | BackupsUnreadUndescribed;

export interface BackupsUnreadMalformed {
    readonly subject: Subject;
    readonly id: string;
    readonly bytes: number | bigint;
    readonly hold: Hold | null;
    readonly reason: string;
    readonly version?: string | null;
}

export interface BackupsUnreadUndescribed {
    readonly subject: Subject;
    readonly id: string;
    readonly refusal: string;
    readonly version?: string | null;
}

/** How long each step is watched, and what it is judged by. */
export interface Bake {
    /** Time both versions serve at least before the next step, such as `10m`. */
    readonly time: string;
    /** How much worse the new version may run. Above a limit the former one returns. Without limits the time alone passes. (default: {"confidence":0.95,"percentile":0.95}) */
    readonly limits: ReleaseLimits;
    /** Time from the beginning of a step within which its limits have to be decided, such as `2h`. The step goes on as soon as they are, and waits for a person after it. Defaults to `time`. Few requests reach the new version in a small step, so it needs the longest. */
    readonly within?: string | null;
}

export interface Balance {
    readonly name: string;
    readonly amount: string;
    readonly billingCurrency: string;
    readonly reported: string;
}

/** Source project built with its language toolchain and package manager. */
export type Base = BaseNode | BasePython | BaseDotnet | BaseRust;

export interface BaseBackup {
    readonly label: string;
    readonly kind: BackupKind;
    readonly position: string;
    readonly first: string;
    readonly last: string;
    readonly started: string;
    readonly completed: string;
    readonly bytes: number | bigint;
    readonly storedBytes: number | bigint;
    readonly image: string | null;
    readonly settings: { readonly [key: string]: string };
    readonly isDamaged: boolean;
}

/** How often whole PostgreSQL servers are copied. Most copies hold only what changed since the one before. */
export interface BaseBackups {
    /** Time between two base backups. Defaults to a day. A recovery replays the log since one of them, so a shorter time makes it faster. (default: "24h") */
    readonly every: string;
    /** Time between two full ones, and no less than `every`. Defaults to 7 days. A longer time uploads less, but a recovery reads more base backups, and the store holds expired ones for longer. (default: "168h") */
    readonly full: string;
}

/** A .NET project file. A process without an `entry` runs the executable named after the file, unless `build` replaces the build. */
export interface BaseDotnet {
    readonly dotnet: Package;
}

/** A package folder of a Node project locked by pnpm, npm, Yarn or Bun. A process without an `entry` runs `npm start`. */
export interface BaseNode {
    readonly node: NodePackage;
}

/** A Python project folder locked by uv, Poetry or pip. Each process states its `entry`. */
export interface BasePython {
    readonly python: Package;
}

/** A crate folder of a Cargo workspace. A process without an `entry` runs `bin`, unless `build` replaces the build. */
export interface BaseRust {
    readonly rust: Crate;
}

export interface Basis {
    readonly scope: BasisScope;
    readonly parts: { readonly [key: string]: string };
    readonly moves: { readonly [key: string]: string };
}

export interface BasisScope {
    readonly write: ReadonlyArray<string>;
    readonly read: ReadonlyArray<string>;
    readonly except: ReadonlyArray<string>;
}

export type Batch = BatchMetrics | BatchLogs | BatchTraces;

export interface BatchLogs {
    readonly signal: "logs";
    readonly data: JsonValue;
}

export interface BatchMetrics {
    readonly signal: "metrics";
    readonly data: JsonValue;
}

export interface BatchTraces {
    readonly signal: "traces";
    readonly data: JsonValue;
}

export interface Begun {
    readonly release: DeploymentIdentity;
    readonly awaitsRollouts?: boolean;
    readonly replaces?: ReadonlyArray<string>;
}

export interface BillingAccount {
    readonly scope: BillingScope;
    readonly resources: ReadonlyArray<string>;
    readonly evidence: EvidenceOfStatement;
}

export interface BillingPeriod {
    readonly from: string;
    readonly until: string;
}

export type BillingScope = BillingScopeGoogle | BillingScopeAws | BillingScopeAzure | BillingScopeDigitalocean | BillingScopeHostinger;

export interface BillingScopeAws {
    readonly credential: string | null;
    readonly provider: "aws";
    readonly region: string;
}

export interface BillingScopeAzure {
    readonly credential: string | null;
    readonly provider: "azure";
    readonly subscription: string;
}

export interface BillingScopeDigitalocean {
    readonly credential: string | null;
    readonly provider: "digitalocean";
}

export interface BillingScopeGoogle {
    readonly credential: string | null;
    readonly provider: "google";
    readonly project: string;
    readonly export: string | null;
}

export interface BillingScopeHostinger {
    readonly credential: string | null;
    readonly provider: "hostinger";
}

/** Source of the daemon executable. */
export type Binary = BinaryFile | "present";

/** Upload an executable from a path relative to the project. It gets the name the daemon's command starts with. */
export interface BinaryFile {
    readonly file: string;
}

/** Object that satisfies a request: `existing` or `adopt` names one on the server that serves the app, `granted` one another environment grants, `endpoint` one elsewhere. */
export type Binding = BindingExisting | BindingAdopt | BindingGranted | BindingEndpoint;

/** Database or bucket on that server to take over. The engine then manages it as one it created. */
export interface BindingAdopt {
    readonly adopt: string;
}

/** Endpoint of an object nobody manages here. */
export interface BindingEndpoint {
    readonly endpoint: ExternalEndpoint;
}

/** Database or bucket on that server to use. The engine gives the app a login and never changes or removes the object. */
export interface BindingExisting {
    readonly existing: string;
}

/** Object another environment grants to this one, at the revision you reviewed: `<backend>/<environment>/<address>@<revision>`. */
export interface BindingGranted {
    readonly granted: string;
}

/** Capacity and optional provider disk type for the boot disk of a new machine. */
export interface BootDisk {
    readonly size: string;
    /** Provider disk type. Incus uses the type of its storage pool. Azure boot disks take no provisioned IOPS or throughput. */
    readonly kind?: DiskDiskKind | null;
}

export interface BorrowedObject {
    readonly program: string;
    readonly contract: string;
    readonly missing?: Absence | null;
    readonly terms?: Terms | null;
    readonly usage?: ProgramUse | null;
}

export interface Branch {
    readonly age: string;
    readonly expires: string | null;
}

export interface BranchedArchive {
    readonly archive: string;
    readonly captured: string;
    readonly database: string;
}

export interface BranchedDatabase {
    readonly url: string;
    readonly environment: string;
    readonly expires?: string | null;
}

/** Object storage bucket with optional sharing, public reads, expiration, and object locks. */
export interface Bucket {
    /** Allow object reads without credentials to everybody who reaches the store. On a machine that is its private addresses alone. Defaults to `false`. (default: false) */
    readonly public: boolean;
    /** Keep app credentials from deleting or replacing stored objects. Each stays held until `expire`, for 36,500 days at most, even after `lock` is turned off. Defaults to `false`. (default: false) */
    readonly lock: boolean;
    /** Web origins, such as `https://shop.example.com`, whose pages can read and write objects with a signed URL. Omit to answer no page. (default: []) */
    readonly origins: ReadonlyArray<string>;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** What a sanitized copy of these objects leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty. */
    readonly copies?: BucketCopies | null;
    /** Expire objects after this many whole days. Omit to keep objects until deleted. */
    readonly expire?: string | null;
    /** Shared bucket name. Omit to create a bucket private to the app. */
    readonly name?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

/** What a sanitized copy of an environment's data, from which a checkout or preview starts, leaves out. */
export interface BucketCopies {
    /** Keys or object names that stay behind, such as `session:*`, as the app writes them. (default: []) */
    readonly omit: ReadonlyArray<string>;
}

export interface BucketEvidence {
    readonly offering: HostedService;
    readonly name: string;
    readonly standing: SyncStatus;
    readonly versioning: string | null;
    readonly public: boolean | null;
    readonly expirationDays: ReadonlyArray<number> | null;
    readonly origins: ReadonlyArray<string> | null;
    readonly objectLock: ObjectLockSettings | null;
    readonly publicAccessBlock: ReadonlyArray<PublicAccessBlock> | null;
    readonly encryption: ReadonlyArray<string> | null;
    readonly unresolved: ReadonlyArray<string>;
}

export interface BucketRestore {
    readonly bucket: string;
    readonly archive: readonly [number, ...ReadonlyArray<number>];
    readonly conditions: RestoreConditions;
    readonly operations: { readonly [key: string]: BucketRestoreOperation };
}

export type BucketRestoreOperation = BucketRestoreOperationAdd | BucketRestoreOperationReplace | BucketRestoreOperationRemove;

export interface BucketRestoreOperationAdd {
    readonly add: BucketRestoreOperationAddFields;
}

export interface BucketRestoreOperationAddFields {
    readonly version: string | null;
}

export interface BucketRestoreOperationRemove {
    readonly remove: OperationRevision;
}

export interface BucketRestoreOperationReplace {
    readonly replace: BucketRestoreOperationReplaceFields;
}

export interface BucketRestoreOperationReplaceFields {
    readonly version: string | null;
    readonly current: OperationRevision;
}

/** Input of a Dockerfile beside its context. */
export type BuildContext = BuildContextApp | BuildContextFolder | BuildContextImage;

/** Image that another app of this backend builds or names, for the same platform. */
export interface BuildContextApp {
    readonly app: string;
}

/** Folder relative to the repository root. */
export interface BuildContextFolder {
    readonly folder: string;
}

/** Existing container image pinned by digest. */
export interface BuildContextImage {
    readonly image: string;
}

export interface BuildImages {
    readonly builder: string;
    readonly runtime: string;
}

export interface BuildSource {
    readonly pin: string;
    readonly former?: string | null;
}

/** Builder of container images, chosen independently of the machines that run them. */
export type Builder = BuilderMachine | BuilderBuildkit | "local";

/** BuildKit server that the computer that deploys can reach. */
export interface BuilderBuildkit {
    readonly buildkit: Buildkit;
}

/** Docker of a machine in this environment, or of a server from one of its machine pools. A deployment that builds orders a member of the pool and gives it back afterwards. Neither runs a workload unless `place` names it. */
export interface BuilderMachine {
    readonly machine: string;
}

/** Address and TLS settings of a BuildKit server. */
export interface Buildkit {
    /** Address of the server, such as `tcp://builder.internal:1234` or `unix:///run/buildkit/buildkitd.sock`. */
    readonly endpoint: string;
    /** TLS settings. Omit for a server that takes unencrypted connections. */
    readonly tls?: BuildkitTls | null;
}

/** Certificates of a connection to a BuildKit server. */
export interface BuildkitTls {
    /** Authority that signed the certificate of the server, stated by the content of its PEM file. Omit to trust the authorities of the system. */
    readonly authority?: string | null;
    /** Prefix of the supplier secrets `<prefix>_CERTIFICATE` and `<prefix>_KEY`, with which the engine proves its identity. Omit when the server asks for none. */
    readonly credential?: string | null;
}

/** Where images are built and which finished steps builders share. An environment takes what it leaves out from the backend. */
export interface Builds {
    /** Builders in order of preference. Each platform of an image goes to the first one that runs it without emulation. Without builders, images are built on the machines that run the app, which an empty list asks for too. */
    readonly builders?: ReadonlyArray<Builder> | null;
    /** Repository in which builders keep finished steps for each other, such as `ghcr.io/acme/shop-cache`. It holds source files too. An empty builder then runs only the steps that changed. Omit to keep steps on the builder that ran them. */
    readonly cache?: string | null;
}

export interface BurnRateRule {
    readonly name: string;
    readonly severity: Severity;
    readonly condition: BurnRateRuleBurnRate;
}

export interface BurnRateRuleBurnRate {
    readonly budget: number;
    readonly short: TelemetryRetentionDuration;
    readonly long: TelemetryRetentionDuration;
}

export interface BurnRateState {
    readonly rule: BurnRateRule;
    readonly limit: number;
    readonly burn_rate: number;
    readonly long: ObjectiveReportAvailability;
    readonly short: ObjectiveReportAvailability;
    readonly state: AlertState;
}

export interface CallerPathRoute {
    readonly through: string | null;
    readonly carrier: Carrier;
    readonly to: RouteAttachment | null;
    readonly from: ReadonlyArray<string> | null;
}

export interface CapturedStream {
    readonly value: CapturedText;
    readonly omittedBytes: number | bigint;
}

export type CapturedText = CapturedTextEnds | string;

export interface CapturedTextEnds {
    readonly first: string;
    readonly last: string;
}

export type Carrier = CarrierPeering | CarrierMesh | CarrierNetwork | CarrierBridge | CarrierLoopback | CarrierOwn | CarrierInternet;

export interface CarrierBridge {
    readonly type: "bridge";
}

export interface CarrierInternet {
    readonly type: "internet";
}

export interface CarrierLoopback {
    readonly type: "loopback";
}

export interface CarrierMesh {
    readonly type: "mesh";
    readonly network: string;
    readonly device?: string | null;
}

export interface CarrierNetwork {
    readonly type: "network";
    readonly network: string;
}

export interface CarrierOwn {
    readonly type: "own";
}

export interface CarrierPeering {
    readonly type: "peering";
    readonly network: string;
    readonly peer: string;
}

/** Certificate authority that issues over ACME, in place of Let's Encrypt. */
export interface CertificateAuthority {
    /** ACME directory URL over HTTPS. */
    readonly directory: string;
    /** Account your team has at the authority. Google Trust Services and ZeroSSL issue to such accounts alone. Omit for an authority that asks for none. */
    readonly externalAccount?: ExternalAccount | null;
}

/** Proof that a hostname is yours, as a certificate authority asks for it. */
export type Challenge = ChallengeName | EnvironmentZone;

export type ChallengeName = "http" | "dns" | (string & Record<never, never>);

export type ChangeCapacity = ChangeCapacityExhausted | ChangeCapacityEvicting | ChangeCapacitySufficient;

export interface ChangeCapacityEvicting {
    readonly kind: "evicting";
    readonly limit: number | bigint;
}

export interface ChangeCapacityExhausted {
    readonly kind: "exhausted";
    readonly limit: number | bigint;
}

export interface ChangeCapacitySufficient {
    readonly kind: "sufficient";
}

export interface ChangeCharge {
    readonly amount: string;
    readonly currency: string;
    readonly per: string | null;
    /** Rate of what is stored, sent or read, which nobody knows beforehand. A total names it and never adds it up. */
    readonly by_use?: boolean;
}

export interface ChangeFirewall {
    readonly sources: ReadonlyArray<FirewallSource>;
    readonly awaited: ReadonlyArray<string>;
}

export type ChangePart = "sources" | "capacity" | "endpoint" | (string & Record<never, never>);

export type ChangeReason = ChangeReasonDeclared | ChangeReasonDrifted | ChangeReasonRequired | ChangeReasonAdopted | ChangeReasonName;

export interface ChangeReasonAdopted {
    readonly adopted: string;
}

export interface ChangeReasonDeclared {
    readonly declared: ReadonlyArray<string>;
}

export interface ChangeReasonDrifted {
    readonly drifted: ReadonlyArray<string>;
}

export type ChangeReasonName = "missing" | "unrecorded" | "undeclared" | "unfinished" | "stopped" | "requested" | "standing" | (string & Record<never, never>);

export interface ChangeReasonRequired {
    readonly required: string;
}

export interface ChangedTable {
    readonly database: string;
    readonly schema: string;
    readonly name: string;
}

export type ChargeCategory = "Usage" | "Purchase" | "Tax" | "Credit" | "Adjustment" | (string & Record<never, never>);

export interface Check {
    readonly probe: ProbeIdentity;
    readonly endpoint: string;
    readonly started: string;
    readonly elapsed: TelemetryRetentionDuration;
    readonly method: string | null;
    readonly status: number | null;
    readonly peer: string | null;
    readonly certificate: Validity | null;
    readonly failure: CheckFailure | null;
}

export interface CheckFailure {
    readonly kind: string;
    readonly message: string;
}

export interface Checkout {
    readonly folder: OsString;
    readonly containerPorts?: { readonly [key: string]: number };
    readonly databases?: { readonly [key: string]: BranchedDatabase };
    readonly disk?: OsString | null;
    readonly docker?: CheckoutDocker | null;
    readonly guest?: LocalDocker | null;
    readonly paused?: Writers;
    readonly ports?: { readonly [key: string]: number };
}

export interface CheckoutDocker {
    readonly daemon: string;
    readonly socket: string;
}

export interface Checkpoints {
    readonly scheduled: number | bigint;
    readonly requested: number | bigint;
    readonly reset: string | null;
}

export interface Checksums {
    readonly failures: number | bigint;
    readonly databases: ReadonlyArray<string>;
    readonly last_failure: string | null;
}

export interface Choice {
    readonly on: { readonly [key: string]: number | bigint };
    readonly passed: { readonly [key: string]: Passed };
}

export interface ClaimRemoval {
    readonly environment: string;
    readonly addresses: ReadonlyArray<string>;
    readonly removed: ReadonlyArray<InspectionHolder>;
}

export type Cleared = ClearedRows | ClearedUnmatched | ClearedCronJob | ClearedQueue | ClearedSubscription | ClearedForeignServer | ClearedLargeObjects;

export interface ClearedCopy {
    readonly database?: ReadonlyArray<Cleared>;
    readonly excluded?: ReadonlyArray<ExcludedExtension>;
    readonly jobs?: { readonly [key: string]: { readonly [key: string]: number | bigint } };
}

export interface ClearedCronJob {
    readonly "cron-job": string;
}

export interface ClearedForeignServer {
    readonly "foreign-server": string;
}

export interface ClearedLargeObjects {
    readonly "large-objects": number | bigint;
}

export interface ClearedQueue {
    readonly queue: string;
}

export interface ClearedRows {
    readonly rows: string;
}

export interface ClearedSubscription {
    readonly subscription: string;
}

export interface ClearedUnmatched {
    readonly unmatched: string;
}

export interface ClosedEntrance {
    readonly cause: WithdrawalCause;
    readonly since: string;
    readonly returns: string;
}

/** Publish the route through a Cloudflare tunnel. */
export interface CloudflareTunnel {
    /** Enable Cloudflare caching where the origin's response permits it. (default: false) */
    readonly cache: boolean;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Credential prefix for the account managing this tunnel. */
    readonly credential?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

export interface CloudflareZone {
    readonly id: string;
    /** The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain. */
    readonly account?: string | null;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    readonly credential?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

/** Cluster your team runs, or K3s that the engine installs. */
export type ClusterDistribution = ClusterDistributionKubernetes | ClusterDistributionK3s;

export interface ClusterDistributionK3s {
    readonly k3s: K3s;
}

export interface ClusterDistributionKubernetes {
    readonly kubernetes: Kubernetes;
}

export interface ClusterInstallation {
    readonly spatial: boolean;
    readonly databases?: { readonly [key: string]: string };
    readonly libraries?: ReadonlyArray<string>;
}

export type ClusterProgram = ClusterProgramVersion | ClusterProgramTask;

export interface ClusterProgramTask {
    readonly task: ClusterProgramTaskFields;
}

export interface ClusterProgramTaskFields {
    readonly uid: string;
    readonly progress: string;
}

export interface ClusterProgramVersion {
    readonly version: ClusterProgramVersionFields;
}

export interface ClusterProgramVersionFields {
    readonly copies: number;
}

export interface ClusterRecoverInput {
    readonly environment: string;
    readonly cluster: string;
    readonly snapshot: string;
    /** (default: false) */
    readonly apply?: boolean;
}

export interface ClusterRecoverRecovery {
    readonly cluster: string;
    readonly snapshot: string;
    readonly next: string;
    readonly applied: boolean;
    readonly volumes?: ReadonlyArray<string>;
}

export interface ClusterReport {
    readonly environment: string;
    readonly clusters: { readonly [key: string]: ClusterStatus };
}

export interface ClusterRotateInput {
    readonly environment: string;
    readonly cluster: string;
    /** (default: false) */
    readonly apply?: boolean;
}

export interface ClusterSnapshotInput {
    readonly environment: string;
    readonly cluster: string;
}

export interface ClusterStatus {
    readonly members: { readonly [key: string]: MemberStatus };
    readonly snapshots: ReadonlyArray<TakenSnapshot>;
}

export interface ClusterStatusInput {
    readonly environment: string;
}

export interface CollectionReading {
    readonly namespace: string | null;
    readonly environment: string | null;
    readonly service: string | null;
    readonly observed: string;
    readonly source: ReadingSource;
    readonly attributes?: ReadonlyArray<JsonValue>;
    readonly checkout?: string | null;
    readonly container?: string | null;
    readonly deployment?: string | null;
    readonly failure?: Failure<null> | null;
    readonly host?: string | null;
    readonly instance?: string | null;
    readonly process?: string | null;
    readonly sample?: ReadingSample | null;
    readonly session?: string | null;
    readonly version?: string | null;
}

export interface Committed {
    readonly release: DeploymentIdentity;
    readonly at: string;
    readonly covers: ReadonlyArray<string>;
    readonly apps: { readonly [key: string]: string };
}

export interface Completion {
    readonly release: DeploymentIdentity;
    readonly at: string;
    readonly apps: { readonly [key: string]: string };
    readonly basis?: { readonly [key: string]: string };
    readonly replaces?: ReadonlyArray<string>;
    readonly returned?: { readonly [key: string]: string };
}

export interface Component {
    readonly current: Current;
    readonly update: ProgressPhase | null;
    readonly activity: Activity | null;
    readonly exception: AppException | null;
    readonly since: string;
}

export type ComputeResource = "cpu" | "memory" | "gpu" | "disk" | (string & Record<never, never>);

export interface ConfigInput {
    readonly [key: string]: never;
}

export type Confirmation = ConfirmationObservers | ConfirmationOperator | ConfirmationSupplier;

export interface ConfirmationObservers {
    readonly by: "observers";
    readonly observers: number | bigint;
    readonly of: number | bigint;
}

export interface ConfirmationOperator {
    readonly by: "operator";
    readonly holder: InspectionHolder;
    readonly isOff: boolean;
}

export interface ConfirmationSupplier {
    readonly by: "supplier";
    readonly reason: string;
}

export type ConflictResolution = "requeue" | "discard";

export interface ConflictingMessage {
    readonly id: string;
    readonly queue: string;
    readonly signal: string | null;
    readonly key: string | null;
    readonly sent_at: string;
    readonly conflicted_at: string;
    readonly refusal: string | null;
    readonly payload: JsonValue;
}

export interface ConnectInput {
    readonly name: string;
    /** The command and its arguments. Defaults to the target's shell or client (default: []) */
    readonly command?: ReadonlyArray<string>;
    readonly environment?: string;
    /** Text sent to the command's standard input */
    readonly stdin?: string | null;
}

export interface Connection {
    readonly program: Program;
    readonly instance: string;
}

export type ConnectorStage = "renewing" | "ended" | (string & Record<never, never>);

export type Consumer = ConsumerDraining | ConsumerJobs | ConsumerPlan | ConsumerCurrent | ConsumerRollout | ConsumerServing | ConsumerRecovery | ConsumerUnreadJobs | ConsumerRollback | ConsumerImport;

export interface ConsumerCurrent {
    readonly kind: "current";
}

export interface ConsumerDraining {
    readonly kind: "draining";
    readonly until: string;
}

export interface ConsumerImport {
    readonly kind: "import";
}

export interface ConsumerJobs {
    readonly kind: "jobs";
    readonly queue: string;
}

export interface ConsumerPlan {
    readonly kind: "plan";
    readonly id: string;
}

export interface ConsumerRecovery {
    readonly kind: "recovery";
}

export interface ConsumerRollback {
    readonly kind: "rollback";
}

export interface ConsumerRollout {
    readonly kind: "rollout";
}

export interface ConsumerServing {
    readonly kind: "serving";
}

export interface ConsumerUnreadJobs {
    readonly kind: "unreadJobs";
}

export type Contact = ContactReachable | ContactSilent | ContactUnknown;

export interface ContactReachable {
    readonly kind: "reachable";
    readonly boot: string | null;
    readonly at: string;
    readonly missed_by: ReadonlyArray<string>;
}

export interface ContactSilent {
    readonly kind: "silent";
    readonly since: string;
    readonly observers: number | bigint;
    readonly of: number | bigint;
}

export interface ContactUnknown {
    readonly kind: "unknown";
    readonly reason: Unobserved;
}

export interface ContainerState {
    readonly time: string;
    readonly status: string;
    readonly started: string | null;
    readonly finished: string | null;
    readonly exit_code: number | bigint | null;
    readonly oom_killed: boolean | null;
    readonly start_error: string | null;
    readonly restarts: number | bigint;
    readonly health: string | null;
    readonly failing_streak: number | bigint | null;
    readonly cpu_limit: number | null;
    readonly memory_limit_bytes: number | bigint | null;
    readonly task_limit: number | bigint | null;
    readonly network_mode: string | null;
}

export interface ContainerUsage {
    readonly container: ContainerUsageContainer;
    readonly sample: ContainerUsageSample | null;
}

export type ContainerUsageContainer = ContainerState | UnavailableReading;

export type ContainerUsageSample = Measurements | UnavailableReading;

export type Contention = ContentionName | ExclusiveUse;

export type ContentionName = "capacity" | "surge" | (string & Record<never, never>);

/** Base backups of whole PostgreSQL servers with the write-ahead log (WAL) of every change since, both written by pgBackRest. `lock` does not cover them, but a default retention of the bucket does. The alert `recovery-point-late` fires while changes older than `recoveryPointObjective` are in no archive. */
export interface ContinuousArchiving {
    /** How far back you can return, in whole days such as `14d`. The store also holds the full base backup this time starts from, which is older. */
    readonly keep: string;
    /** Recovery point objective (RPO): the longest time whose changes may be lost with a server. Defaults to 5 minutes. A server with new changes uploads its log at least this often, so a shorter time stores more files. (default: "5m") */
    readonly recoveryPointObjective: string;
    /** Copies of whole servers from which a recovery starts, to replay the log from there. (default: {"every":"24h","full":"168h"}) */
    readonly baseBackups: BaseBackups;
}

export interface ControllerInstallInput {
    readonly environment: string;
    readonly machine: string;
    readonly cpus?: number | null;
    readonly credentials?: string | null;
    readonly files?: number | null;
    readonly memory?: string | null;
    readonly workspace?: string | null;
}

export interface ControllerInstallStatus {
    readonly environment: string;
    readonly leader: string | null;
    readonly machines: { readonly [key: string]: ControllerStatus };
    readonly silent: { readonly [key: string]: string };
    readonly unmet: { readonly [key: string]: UnmetDemand };
    readonly waiting: { readonly [key: string]: WaitingApp };
    readonly unread: string | null;
}

export interface ControllerRemoveInput {
    readonly environment: string;
    readonly machine: string;
}

export type ControllerStatus = ControllerStatusReported | ControllerStatusMoved | ControllerStatusEnrolled | ControllerStatusUnread;

export interface ControllerStatusEnrolled {
    readonly requested: ControllerStatusRequest | null;
    readonly state: "enrolled";
}

export interface ControllerStatusFailure {
    readonly since: string;
    readonly reason: string;
}

export interface ControllerStatusInput {
    readonly environment: string;
}

export interface ControllerStatusMoved {
    readonly requested: ControllerStatusRequest | null;
    readonly state: "moved";
}

export interface ControllerStatusReported {
    readonly requested: ControllerStatusRequest | null;
    readonly state: "reported";
    readonly active: boolean;
    readonly version: string;
    readonly lastSeen: string;
    readonly refused: RefusedEngine | null;
    readonly failures: { readonly [key: string]: ControllerStatusFailure };
}

export type ControllerStatusRequest = ControllerStatusRequestOpen | ControllerStatusRequestWithheld | ControllerStatusRequestFulfilled;

export interface ControllerStatusRequestFulfilled {
    readonly state: "fulfilled";
}

export interface ControllerStatusRequestOpen {
    readonly state: "open";
    readonly version: string;
}

export interface ControllerStatusRequestWithheld {
    readonly state: "withheld";
    readonly reason: string;
}

export interface ControllerStatusUnread {
    readonly requested: ControllerStatusRequest | null;
    readonly state: "unread";
}

export interface ControllerUpdateInput {
    readonly environment: string;
}

export interface Copied {
    readonly copy: PublishedCopy;
    readonly empty: ReadonlyArray<string>;
    readonly omitted: ReadonlyArray<string>;
    readonly branches?: { readonly [key: string]: Branch };
    readonly original?: Original | null;
    readonly unbranched?: ReadonlyArray<string>;
}

export interface CopiedResource {
    readonly source: CopySource;
    readonly captured: string;
    readonly cleared?: ClearedCopy | null;
}

export interface CopyInput {
    readonly source: string;
    /** Time after which all data of this checkout is removed. Kept by default */
    readonly expire?: string | null;
    /** (default: false) */
    readonly replace?: boolean;
    /** Addresses of the databases, key-value stores, buckets and volumes to copy. Everything but volumes by default (default: []) */
    readonly resource?: ReadonlyArray<string>;
    /** (default: false) */
    readonly schedules?: boolean;
}

export type CopyMethod = "branch" | "clone" | "restore" | (string & Record<never, never>);

export interface CopyOrder {
    readonly source: ObjectReference;
    readonly point: Point;
    readonly since: string;
    readonly copying: Copying;
    readonly capacity: CopyOrderCapacity;
    readonly network: CopyOrderNetwork | null;
    readonly sources: ReadonlyArray<FirewallSource> | null;
    readonly parameters: { readonly [key: string]: string };
    readonly expiresAt: string | null;
}

export interface CopyOrderCapacity {
    readonly size: string;
    readonly nodes: number | null;
    readonly storageBytes: number | bigint | null;
    readonly suspendTimeout?: SuspendTimeout | null;
}

export interface CopyOrderNetwork {
    readonly id: string;
    readonly dnsZone?: string | null;
    readonly public?: boolean;
}

export type CopySource = CopySourceCheckout | CopySourceEnvironment | CopySourceBranch;

export interface CopySourceBranch {
    readonly branch: CopySourceBranchFields;
}

export interface CopySourceBranchFields {
    readonly name: string;
    readonly archive: string;
    readonly server: string;
}

export interface CopySourceCheckout {
    readonly checkout: string;
}

export interface CopySourceEnvironment {
    readonly environment: CopySourceEnvironmentFields;
}

export interface CopySourceEnvironmentFields {
    readonly name: string;
    readonly archive: string;
}

export type CopyStatus = CopyStatusStarting | CopyStatusLeaving | CopyStatusServing | CopyStatusStopped;

export interface CopyStatusLeaving {
    readonly address: string;
    readonly release: string;
    readonly wanted: number | bigint;
    readonly ready: number | bigint;
    readonly moved: boolean;
    readonly state: "leaving";
    readonly until: string;
    readonly obstacle?: string | null;
    readonly pods?: { readonly [key: string]: PodStatus };
}

export interface CopyStatusServing {
    readonly address: string;
    readonly release: string;
    readonly wanted: number | bigint;
    readonly ready: number | bigint;
    readonly moved: boolean;
    readonly state: "serving";
    readonly obstacle?: string | null;
    readonly pods?: { readonly [key: string]: PodStatus };
}

export interface CopyStatusStarting {
    readonly address: string;
    readonly release: string;
    readonly wanted: number | bigint;
    readonly ready: number | bigint;
    readonly moved: boolean;
    readonly state: "starting";
    readonly until: string;
    readonly obstacle?: string | null;
    readonly pods?: { readonly [key: string]: PodStatus };
}

export interface CopyStatusStopped {
    readonly address: string;
    readonly release: string;
    readonly wanted: number | bigint;
    readonly ready: number | bigint;
    readonly moved: boolean;
    readonly state: "stopped";
    readonly obstacle?: string | null;
    readonly pods?: { readonly [key: string]: PodStatus };
}

export interface CopyUsage {
    readonly namespace: string | null;
    readonly environment: string | null;
    readonly service: string | null;
    readonly unit: string;
    readonly reading: CopyUsageSample | null;
    readonly checkout?: string | null;
    readonly container?: string | null;
    readonly deployment?: string | null;
    readonly host?: string | null;
    readonly instance?: string | null;
    readonly process?: string | null;
    readonly session?: string | null;
    readonly version?: string | null;
}

export interface CopyUsageSample {
    readonly at: string;
    readonly age: string;
    readonly value: number | null;
    readonly rate: number | null;
}

export interface Copying {
    readonly method: CopyMethod;
    readonly billing: CopyingBilling;
    readonly lifetime: string | null;
    readonly recoverable: string | null;
    readonly nests: boolean;
}

export interface CopyingBilling {
    readonly includesCreation: boolean;
    readonly minimumSeconds: number | bigint;
    readonly incrementSeconds: number | bigint;
}

export interface Cores {
    readonly since: string;
    readonly total: number;
    readonly user: number | null;
    readonly system: number | null;
}

export interface CostInput {
    readonly environment: string;
    readonly billed?: BillingPeriod | null;
}

export interface CostReport {
    readonly at: string;
    readonly backend: string;
    readonly environment: string;
    readonly quotes: ReadonlyArray<Quote>;
    /** What the resources cost together however much they are used, one rate for each currency. Members of a machine pool count once they are ordered. */
    readonly total: ReadonlyArray<Rate>;
    /** Resources that cost by use, or at a rate nobody knows. The total has only what is due for them each hour. */
    readonly unrated: ReadonlyArray<string>;
    readonly unpriced: ReadonlyArray<string>;
    readonly unrecorded: ReadonlyArray<string>;
    readonly existing: ReadonlyArray<string>;
    readonly billing: ReportBilling | null;
}

export type Course = "forward" | "withdraw" | "forget" | (string & Record<never, never>);

export interface Coverage {
    readonly archived: ReadonlyArray<Selector>;
    readonly excluded: ReadonlyArray<Exclusion>;
}

/** Build settings for a Rust crate and its executable. */
export interface Crate {
    /** Path of the project relative to the repository root. */
    readonly path: string;
    /** Cache directories relative to the repository root, preserved between builds. (default: []) */
    readonly cache: ReadonlyArray<string>;
    /** Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`. (default: {}) */
    readonly env: { readonly [key: string]: Expression };
    /** Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable. (default: {}) */
    readonly secrets: { readonly [key: string]: Expression };
    /** Cargo binary to build, and to run in a process without an `entry`. Omit to build every binary of the crate. */
    readonly bin?: string | null;
    /** Custom build command run after installing dependencies. Replaces the default build command. */
    readonly build?: readonly [string, ...ReadonlyArray<string>] | null;
    /** Builder and runtime base images pinned by digest. The builder provides the project's tools. */
    readonly images?: BuildImages | null;
    /** Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again. */
    readonly inputs?: ReadonlyArray<string> | null;
    /** Debian packages installed in the builder or runtime image. */
    readonly packages?: SystemPackages | null;
}

export interface CreatedArchives {
    readonly archives: ReadonlyArray<Archive>;
    readonly branches?: { readonly [key: string]: string };
    readonly cleared?: { readonly [key: string]: ReadonlyArray<Cleared> };
    readonly copies?: ReadonlyArray<RemovedCopy>;
    readonly excluded?: ReadonlyArray<Exclusion>;
    readonly failures?: ReadonlyArray<Failure<null>>;
}

export type Current = CurrentExternal | CurrentServing | CurrentExited | CurrentCompleted | CurrentAbsent;

export interface CurrentAbsent {
    readonly state: "absent";
}

export interface CurrentAccount {
    readonly name: string;
    readonly isConfirmed: boolean;
}

export interface CurrentCompleted {
    readonly state: "completed";
    readonly source: string | null;
}

export interface CurrentExited {
    readonly state: "exited";
    readonly source: string | null;
    readonly status: number | null;
    readonly cause: string | null;
    readonly output: ReadonlyArray<string>;
    readonly at: string;
}

export interface CurrentExternal {
    readonly state: "external";
    readonly endpoint: string;
    readonly login: string | null;
    readonly owner: string;
    readonly account: CurrentAccount | null;
    readonly schema: SchemaAuthority | null;
    readonly changes: ReadonlyArray<string>;
    readonly deniedPrefix: string | null;
    readonly refused: { readonly [key: string]: string };
}

export interface CurrentServing {
    readonly state: "serving";
    readonly source: string | null;
    readonly container: string | null;
    readonly ports: ReadonlyArray<ServingPublished>;
    readonly restarts: number;
    readonly since: string;
}

export interface Cutoff {
    readonly earliest: string;
    readonly latest: string;
}

export interface DaemonInstance {
    readonly machine: string | null;
    readonly scope: DaemonInstanceScope;
    readonly supervisor: Manager;
    readonly unit: string;
    readonly status?: ServiceStatus | null;
}

/** User or system service manager scope. */
export type DaemonInstanceScope = "user" | "system" | (string & Record<never, never>);

export interface DaemonReport {
    readonly daemon: string;
    readonly environment: string;
    readonly machine: string | null;
    readonly instances: ReadonlyArray<DaemonInstance>;
}

export interface DaemonRestartInput {
    readonly name: string;
    readonly environment?: string;
    readonly machine?: string | null;
}

export interface DaemonStatusInput {
    readonly name: string;
    readonly environment?: string;
    readonly machine?: string | null;
}

/** Startup, restart, readiness, liveness and shutdown settings for a daemon. */
export interface DaemonSupervision {
    /** Start automatically at login for user daemons and at boot for system daemons. */
    readonly start: Start | null;
    /** Restart policy after exit. Daemons restart after failure by default. */
    readonly restart: Restart | null;
    /** Maximum number of start attempts. Unlimited by default. (default: "unlimited") */
    readonly attempts: Attempts;
    /** Shutdown signal and grace period. (default: {"within":"10s"}) */
    readonly stop: LifecycleStop;
    /** How its machine tells that the daemon hangs, and restarts it: a probe that has passed before, or the time after which systemd misses its notification. Ask the program alone, as a probe that asks a database restarts the daemon when the database is down. Local runs do not probe. */
    readonly live?: SupervisionLiveness | null;
    /** Readiness probe. A daemon is ready at startup by default. */
    readonly ready?: SupervisionReadiness | null;
    /** How the daemon takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. `notify` needs `ready` to be `notify` as well. */
    readonly reload?: ServiceReload | null;
}

export interface Dashboard {
    readonly url: string;
}

export type Data = DataDatabase | DataKeyValue | DataKeys | DataBucket | DataVolume;

export interface DataBucket {
    readonly bucket: DataBucketFields;
}

export interface DataBucketFields {
    readonly owner: string;
    readonly instance: string;
    readonly name: string;
    readonly writable: boolean;
}

export type DataCopy = DataCopyAwaited | DataCopyPublished;

export interface DataCopyAwaited {
    readonly awaited: DataCopyAwaitedFields;
}

export interface DataCopyAwaitedFields {
    readonly resources: ReadonlyArray<string>;
    readonly former?: PublishedCopy | null;
}

export interface DataCopyPublished {
    readonly published: PublishedCopy;
}

export interface DataDatabase {
    readonly database: Database;
}

export type DataEffect = "none" | "retained" | "copied" | "rewritten" | "deleted" | "unknown" | (string & Record<never, never>);

export interface DataKeyValue {
    readonly keyValue: string;
}

export interface DataKeys {
    readonly keys: DataKeysFields;
}

export interface DataKeysFields {
    readonly instance: string;
    readonly namespace: string;
}

export interface DataVolume {
    readonly volume: string;
}

export interface Database {
    readonly instance: string;
    readonly name: string;
}

export interface DatabaseActivity {
    readonly commits: number | bigint;
    readonly rollbacks: number | bigint;
    readonly blocks_read: number | bigint;
    readonly blocks_hit: number | bigint;
    readonly deadlocks: number | bigint;
    readonly temp_bytes: number | bigint;
    readonly reset: string | null;
    readonly transaction_age: number | bigint;
    readonly multixact_age: number | bigint;
    readonly nears_wraparound: boolean;
}

export interface DatabaseMember {
    readonly machine: string;
    readonly role: DatabaseRole;
    readonly failureDomain?: string | null;
}

export interface DatabasePromoteInput {
    readonly environment: string;
    readonly instance: string;
    /** (default: false) */
    readonly apply?: boolean;
    readonly maxLag?: string | null;
    readonly to?: string | null;
}

export interface DatabaseReport<T> {
    readonly database: Database;
    readonly result: T;
}

export type DatabaseRole = "writer" | "standby" | "joining" | (string & Record<never, never>);

export interface DatabaseServer {
    readonly machine: string;
    readonly writes: boolean;
    readonly lagBytes?: number | bigint | null;
    readonly paused?: boolean;
    readonly position?: string | null;
    readonly silent?: string | null;
}

export interface DatabaseServers {
    readonly environment: string;
    readonly instance: string;
    readonly members: ReadonlyArray<DatabaseServer>;
    readonly divergences?: ReadonlyArray<DivergedMember>;
    readonly failover?: OpenFailover | null;
    readonly replication?: Replication | null;
}

export interface DatabaseSizes {
    readonly time: string;
    readonly databases: { readonly [key: string]: number | bigint };
}

export interface DatabaseStatusInput {
    readonly environment: string;
    readonly instance: string;
}

export interface DatabaseSwitchover {
    readonly environment: string;
    readonly instance: string;
    readonly members: ReadonlyArray<DatabaseServer>;
    readonly planned: boolean;
    readonly maxLag: number | bigint;
    readonly applied: boolean;
    readonly divergences?: ReadonlyArray<DivergedMember>;
    readonly failover?: OpenFailover | null;
    readonly replication?: Replication | null;
    readonly successor?: string | null;
}

export interface Dataset {
    readonly engine: DatasetEngine;
    readonly captured: string;
    readonly image: string;
}

export type DatasetEngine = "valkey" | "redis" | (string & Record<never, never>);

export interface DeadLetter {
    readonly id: string;
    readonly attempt: number;
    readonly cause: DeadLetterCause;
    readonly enqueued: string;
    readonly finished: string;
    readonly headers: { readonly [key: string]: string };
    readonly payload: JsonValue;
    readonly failure?: string | null;
    readonly key?: string | null;
    readonly pending_effects?: ReadonlyArray<PendingEffect>;
    readonly released_at?: string | null;
    readonly stream?: StreamOrigin | null;
}

export type DeadLetterCause = "cancelled" | "failed" | "attempts" | "expired" | "diverged" | "invalid" | (string & Record<never, never>);

export type DefaultAlert = "route-unreachable" | "backup-late" | "recovery-point-late" | "certificate-expiring" | "machine-silent" | "collection-late" | "disk-full" | "dead-job" | "relay-stuck" | "restart-loop" | "database-unreachable" | "rehearsal-late" | "drift" | "duty-failing" | "controller-silent" | "demand-unmet" | (string & Record<never, never>);

export interface DefinitionRefusal {
    readonly at: DefinitionSite;
    readonly reason: string;
    readonly related: ReadonlyArray<DefinitionSite>;
}

export interface DefinitionSite {
    readonly subject: DefinitionSubject;
    readonly field: ReadonlyArray<DefinitionSiteFieldItem>;
}

export type DefinitionSiteFieldItem = number | bigint | string;

export type DefinitionSubject = DefinitionSubjectDeclared | DefinitionSubjectName;

export interface DefinitionSubjectDeclared {
    readonly declared: string;
}

export type DefinitionSubjectName = "backend" | "local" | (string & Record<never, never>);

export interface DeliveryInput {
    readonly action?: ActionInput | null;
    readonly branch?: string | null;
    readonly environment?: string | null;
    readonly from?: string | null;
    readonly preview?: string | null;
    readonly previewFor?: string | null;
    readonly repository?: string | null;
}

export type DeliveryReport = DeliveryReportWorkflow | DeliveryReportPlan | DeliveryReportPreview | DeliveryReportDrift | DeliveryReportApplied | DeliveryReportPartialPlan | DeliveryReportRemoved;

export interface DeliveryReportApplied {
    readonly kind: "applied";
    readonly value: ApplyApplied;
}

export interface DeliveryReportDrift {
    readonly kind: "drift";
    readonly value: DriftReport;
}

export interface DeliveryReportPartialPlan {
    readonly kind: "partialPlan";
    readonly value: Plan;
}

export interface DeliveryReportPlan {
    readonly kind: "plan";
    readonly value: Plan;
}

export interface DeliveryReportPreview {
    readonly kind: "preview";
    readonly value: ReportSummary;
}

export interface DeliveryReportRemoved {
    readonly kind: "removed";
    readonly value: Applied;
}

export interface DeliveryReportWorkflow {
    readonly kind: "workflow";
    readonly value: { readonly [key: string]: JsonValue };
}

export type DeliveryState = "pending" | "sending" | "refused" | "suppressed" | "accepted" | (string & Record<never, never>);

export interface Demand {
    readonly replicas: number | bigint;
    readonly containers: number | bigint;
    readonly services: number | bigint;
    readonly daemons: number | bigint;
    readonly cpus: number;
    readonly memoryBytes: number | bigint;
    readonly gpus: number | bigint;
    readonly unspecifiedCpu: number | bigint;
    readonly unspecifiedMemory: number | bigint;
}

export interface Deployment {
    readonly revision: OriginRevision;
    readonly ended: string | null;
    readonly signals: ReadonlyArray<StoredSignal>;
}

export interface DeploymentIdentity {
    readonly revision: OriginRevision;
    readonly fingerprint: string;
    readonly publication?: string | null;
    readonly restores?: string | null;
    readonly reviewed?: ReviewedRelease | null;
    readonly source?: string | null;
}

export interface DeploymentServer {
    readonly host: string;
    readonly domain?: string | null;
    readonly environment?: string | null;
    readonly sshPort?: number | null;
    readonly user?: string | null;
}

export interface Deployments {
    /** (default: []) */
    readonly completed: ReadonlyArray<Completion>;
    readonly pending?: Begun | null;
}

/** Number of copies that should serve, since when and why. */
export interface DesiredCopies {
    readonly copies: number | bigint;
    readonly since: string;
    readonly cause: ScalingCause;
}

export interface DestroyInput {
    readonly environment: string;
    /** (default: []) */
    readonly delete?: ReadonlyArray<string>;
    readonly out?: string | null;
    /** (default: false) */
    readonly workloads?: boolean;
}

export interface Diagnostic {
    readonly message: string;
    readonly position: Position | null;
    readonly related: ReadonlyArray<Position>;
}

export interface Difference {
    readonly address: string;
    readonly fields: ReadonlyArray<Field>;
    readonly subject?: string | null;
}

/** A Droplet size and region. Without `launch`, the plan prices the offering and creates nothing. */
export interface DigitaloceanDroplet {
    /** The size slug of the Droplet. */
    readonly size: string;
    /** Credential variable prefix for DigitalOcean. */
    readonly credential?: string | null;
    /** Image and network of the Droplet to create. */
    readonly launch?: DigitaloceanLaunch | null;
    /** A region slug. Omit it to discover the size in every offered region. Required with `launch`. */
    readonly region?: string | null;
}

/** Image and network of a Droplet to create. */
export interface DigitaloceanLaunch {
    /** An image slug or numeric ID in the region. */
    readonly image: string;
    /** (default: false) */
    readonly ipv6: boolean;
    /** UUID of an existing subnet of `vpc`. Leave it out when a declared subnet lists this machine. */
    readonly subnet?: string | null;
    /** VPC UUID. Omit to use the regional default VPC. */
    readonly vpc?: string | null;
}

/** DigitalOcean Managed PostgreSQL. Clusters take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files. */
export interface DigitaloceanPostgres {
    /** The DigitalOcean region slug. */
    readonly region: string;
    /** The database plan size slug. */
    readonly size: string;
    /** Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone. */
    readonly admits?: ReadonlyArray<Admission>;
    readonly credential?: string | null;
}

export interface DigitaloceanZone {
    readonly id: string;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    readonly credential?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

export interface DirectSender {
    readonly role: string;
    readonly replicas: number | bigint;
}

export interface DiskActivity {
    readonly reads: number | bigint | null;
    readonly readBytes: number | bigint;
    readonly writes: number | bigint | null;
    readonly writtenBytes: number | bigint;
    readonly number?: string | null;
}

export interface DiskAttachment {
    readonly machine: string;
    readonly device?: GuestDevice | null;
    readonly interface?: string | null;
    readonly location?: Location | null;
}

/** Type and speed of a disk at AWS, Azure or Google Cloud. */
export interface DiskDiskKind {
    /** Name of the type at the provider, such as `io2`, `Premium_LRS` or `pd-ssd`. */
    readonly name: string;
    /** Provisioned IOPS, for a type that takes them. */
    readonly iops?: number | null;
    /** Provisioned throughput in MiB per second, or MB per second at Azure, for a type that takes it. */
    readonly throughput?: number | null;
}

export type DiskFilesystem = "ext4" | "xfs" | (string & Record<never, never>);

/** Azure resource group or Incus storage pool that holds the disk. */
export type DiskPlacement = DiskPlacementResourceGroup | DiskPlacementStoragePool;

export interface DiskPlacementResourceGroup {
    readonly resourceGroup: string;
}

export interface DiskPlacementStoragePool {
    readonly storagePool: string;
}

export type DiskRetention = "retain" | "delete" | (string & Record<never, never>);

/** Position at which the provider attaches the disk. */
export type DiskSlot = DiskSlotDevice | DiskSlotLun;

export interface DiskSlotDevice {
    readonly device: string;
}

export interface DiskSlotLun {
    readonly lun: number;
}

/** Point-in-time copy of a disk. */
export interface DiskSnapshot {
    readonly id: string;
    readonly source: string;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Credential variable prefix for a snapshot that a machine locates. Omit to use the account selected by `source`. A snapshot of a disk is in the account of the disk. */
    readonly credential?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

export interface DiskSpace {
    readonly capacityBytes: number | bigint;
    readonly availableBytes: number | bigint;
}

export interface DiskSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<SurveyedDisk>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export interface Distribution {
    readonly id: string;
    readonly like: ReadonlyArray<string>;
    readonly version: string | null;
    readonly codename: string | null;
    readonly name: string;
}

export interface DivergedCommit {
    readonly transaction: number;
    readonly position: string;
    readonly at: string;
    readonly tables: ReadonlyArray<ChangedTable>;
    readonly unnamedFiles: number | bigint;
}

export interface DivergedMember {
    readonly machine: string;
    readonly at: string;
    readonly fork: string | null;
    readonly end: string;
    readonly commits: ReadonlyArray<DivergedCommit>;
    readonly messages?: ReadonlyArray<DivergedMessages>;
}

export type DivergedMessages = DivergedMessagesAccepted | DivergedMessagesUnsent | DivergedMessagesLost | DivergedMessagesUnread;

export interface DivergedMessagesAccepted {
    readonly kind: "accepted";
    readonly database: Database;
    readonly queue: string;
    readonly receiver: Database;
    readonly positions: ReadonlyArray<readonly [number | bigint, ...ReadonlyArray<number | bigint>]>;
}

export interface DivergedMessagesLost {
    readonly kind: "lost";
    readonly database: Database;
    readonly queue: string;
    readonly sender: Database;
}

export interface DivergedMessagesUnread {
    readonly kind: "unread";
    readonly reason: string;
    readonly database?: Database | null;
}

export interface DivergedMessagesUnsent {
    readonly kind: "unsent";
    readonly database: Database;
    readonly queue: string;
    readonly positions: ReadonlyArray<readonly [number | bigint, ...ReadonlyArray<number | bigint>]>;
}

export type DockerCleanup = DockerCleanupNeeded | DockerCleanupName;

export type DockerCleanupName = "absent" | "foreign" | "removed" | (string & Record<never, never>);

export interface DockerCleanupNeeded {
    readonly needed: ReadonlyArray<string>;
}

export interface DockerContainer {
    readonly id: string;
    readonly process: string | null;
    readonly running: boolean;
    readonly release: string | null;
}

export interface DockerRemoval {
    readonly machine: string;
    readonly name: string;
    readonly id: string;
    readonly stage: Stage;
    /** Containers that end first, as they use this container or network */
    readonly before: ReadonlyArray<string>;
    readonly owner: string | null;
    readonly status: string | null;
    readonly volumes: ReadonlyArray<string>;
}

/** Automatic Docker startup policy for the development computer. */
export type DockerStart = "login";

/** A Dockerfile and its context, build arguments and secrets. */
export interface Dockerfile {
    /** Path of the Dockerfile relative to the repository root. */
    readonly path: string;
    /** Further inputs by the name that `FROM` and `COPY --from` read. A name the Dockerfile uses for an image or a stage takes its place. (default: {}) */
    readonly contexts: { readonly [key: string]: BuildContext };
    /** Build arguments read by `ARG` instructions. They take what is known before anything starts, such as settings and public URLs. Everyone who can read the image can read them, so mount a private value in `secrets`. (default: {}) */
    readonly env: { readonly [key: string]: Expression };
    /** Private values by the ID that `RUN --mount=type=secret` reads. The image keeps none of them. A `secret` without a name reads the entry with the name of the ID. (default: {}) */
    readonly secrets: { readonly [key: string]: Expression };
    /** Build context relative to the repository root. Defaults to the Dockerfile's folder. */
    readonly context?: string | null;
    /** What `up` builds and which source it keeps outside the image. By default each edit builds the image. */
    readonly develop?: DockerfileDevelopment | null;
    /** Dockerfile stage to export. Defaults to the final stage. */
    readonly target?: string | null;
}

/** Dockerfile stage for development and the source `up` copies into its containers. */
export interface DockerfileDevelopment {
    /** Absolute path in the container by folder or file of the build context, relative to the repository root. The image is built without them, so an edit there leaves it alone. Manifests and lockfiles stay in the build, and an edit of one builds it again, as every other edit in the context does. */
    readonly sync: { readonly [key: string]: string };
    /** Stage with the dependencies and tools of development. Defaults to `target` of the Dockerfile. */
    readonly target?: string | null;
}

export interface DriftInput {
    readonly environment: string;
}

export interface DriftReport {
    readonly backend: string;
    readonly environment: string;
    readonly observedAt: string;
    readonly differences: ReadonlyArray<Difference>;
    readonly unread: ReadonlyArray<ReportUnread>;
    readonly release?: string | null;
}

export interface Edge {
    readonly "cloudflare.tunnel": CloudflareTunnel;
}

export type Effect = EffectServer | EffectHost | EffectRecords | EffectObject | EffectRelease | EffectStorage | EffectClaim | EffectForgotten | "units";

export interface EffectClaim {
    readonly claim: EffectClaimFields;
}

export interface EffectClaimFields {
    readonly cluster: string;
    readonly name: string;
    readonly uid: string;
}

export interface EffectForgotten {
    readonly forgotten: RemovalsForgotten;
}

export interface EffectHost {
    readonly host: EffectHostFields;
}

export interface EffectHostFields {
    readonly engine: Uninstall;
    readonly settings: ReadonlyArray<HostSetting>;
}

export interface EffectObject {
    readonly object: string | null;
}

export interface EffectRecords {
    readonly records: ReadonlyArray<RecordSetFields>;
}

export interface EffectRelease {
    readonly release: string;
}

export interface EffectServer {
    readonly server: ServerRemoval;
}

export interface EffectStorage {
    readonly storage: EffectStorageFields;
}

export interface EffectStorageFields {
    readonly deleted: { readonly [key: string]: Volumes };
    readonly forgotten: Volumes;
    readonly data: ReadonlyArray<string>;
    readonly identities: ReadonlyArray<readonly [string, string]>;
}

export type Encoding = "text" | "secret" | "port" | "flag" | "integer" | (string & Record<never, never>);

export type Encryption = "local" | "mesh" | "tls" | "unverified" | "none" | (string & Record<never, never>);

export interface Endpoint {
    readonly host: string;
    readonly port: number;
    readonly role: ServerRole;
    readonly private: boolean | null;
    readonly pooled?: boolean;
}

export type Enforcement = "supported" | "requested" | "recoverable" | "unsupported" | (string & Record<never, never>);

export interface EngineCluster {
    readonly installation: ClusterInstallation;
    readonly system?: number | bigint | null;
}

export interface EntranceWithdrawal {
    readonly cause: WithdrawalCause;
    readonly at: string;
    readonly backends: ReadonlyArray<string>;
    readonly connectors: { readonly [key: string]: ConnectorStage };
    readonly cachedUntil?: string | null;
    readonly drain?: string | null;
}

export interface Entry {
    readonly data: Data;
    readonly source: RestoreSource;
    readonly owners: ReadonlyArray<string>;
    readonly change: EntryChange;
    readonly borrowers?: ReadonlyArray<string>;
    readonly formerArchives?: ReadonlyArray<FormerArchive>;
    readonly recovery?: string | null;
    readonly space?: RequiredSpace | null;
}

export type EntryChange = EntryChangePostgres | EntryChangeKeyValue | EntryChangeClaim | EntryChangeVolume | EntryChangeRecovery | EntryChangeBucket;

export interface EntryChangeBucket {
    readonly kind: "bucket";
    readonly restore: BucketRestore;
}

export interface EntryChangeClaim {
    readonly kind: "claim";
    readonly cluster: string;
    readonly claim: string;
    readonly uid: string;
}

export interface EntryChangeKeyValue {
    readonly kind: "keyValue";
    readonly engine: DatasetEngine;
    readonly volume: string;
    readonly created: string | null;
    readonly currentKeys: number | bigint;
    readonly archivedKeys: number | bigint;
    readonly capacity: ChangeCapacity;
}

export interface EntryChangePostgres {
    readonly kind: "postgres";
    readonly restoration: Restoration;
    readonly sourceSystem: number | bigint;
    readonly reader: ArchiveReader;
    readonly bytes: number | bigint;
    readonly requiredBytes: number | bigint;
    readonly objects: ReadonlyArray<ObjectDifference>;
    readonly excluded?: ReadonlyArray<ExcludedExtension>;
}

export interface EntryChangeRecovery {
    readonly kind: "recovery";
    readonly restoration: Restoration;
}

export interface EntryChangeVolume {
    readonly kind: "volume";
    readonly volume: string;
    readonly created: string | null;
}

/** Deployment environment with its own machines, services, application settings, and routes. */
export interface Environment {
    readonly id: string;
    /** Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default. (default: {}) */
    readonly postgres: { readonly [key: string]: EnvironmentPostgresValue };
    /** Machines available to this environment. Each machine belongs to one environment. (default: []) */
    readonly machines: ReadonlyArray<EnvironmentMachine>;
    /** What controllers do when a machine is lost. State `manual` to leave each act to a person. (default: {"after":"2m","replace":true}) */
    readonly recovery: EnvironmentRecovery;
    /** Disks owned independently of any machine. (default: []) */
    readonly disks: ReadonlyArray<EnvironmentDisk>;
    /** Filesystems that several machines of this environment mount over NFS. (default: []) */
    readonly sharedFilesystems: ReadonlyArray<SharedFilesystem>;
    /** Named storage mounted by processes, containers and service instances. (default: []) */
    readonly volumes: ReadonlyArray<EnvironmentVolume>;
    /** Copies of disks. (default: []) */
    readonly snapshots: ReadonlyArray<DiskSnapshot>;
    /** Public addresses owned independently of any machine. (default: []) */
    readonly addresses: ReadonlyArray<ReservedAddress>;
    /** Images captured from machines. (default: []) */
    readonly images: ReadonlyArray<EnvironmentMachineImage>;
    /** Recorded machines to retire explicitly. Removing a machine from `machines` leaves it in place. (default: []) */
    readonly retireMachines: ReadonlyArray<RetireMachine>;
    /** BigQuery table that receives the Cloud Billing export of each Google Cloud project, by project ID. `cost` reads the charges of the project there. (default: {}) */
    readonly billingExports: { readonly [key: string]: string };
    /** Private address spaces, subnet membership and static routes. Each network has its own routing table. (default: []) */
    readonly networks: ReadonlyArray<Vpc>;
    /** Hosted service overrides by resource category. Categories omitted here inherit the backend defaults. (default: []) */
    readonly hosted: ReadonlyArray<HostedService>;
    /** Secret source overrides for this environment, inheriting other scopes from the backend. (default: {}) */
    readonly secrets: SecretSources;
    /** Overrides for default self-hosted service implementations. (default: []) */
    readonly selfHosted: ReadonlyArray<SelfHostedService>;
    /** Builders and shared steps of this environment. What it leaves out comes from the backend's `builds`. (default: {}) */
    readonly builds: Builds;
    /** Named service instances that can serve requests from more than one app. (default: []) */
    readonly instances: ReadonlyArray<EnvironmentInstance>;
    /** Explicit workload and service placement rules. Omit a rule to let the engine choose placement. (default: []) */
    readonly place: ReadonlyArray<EnvironmentPlace>;
    /** Explicit hostname and path mappings for app processes, containers, and identity endpoints. (default: []) */
    readonly routes: ReadonlyArray<EnvironmentRoute>;
    /** Prometheus endpoints to scrape while observing the environment. (default: []) */
    readonly prometheus: ReadonlyArray<Scrape>;
    /** Limits on stored metrics, which `telemetry alert` judges. (default: []) */
    readonly alerts: ReadonlyArray<EnvironmentAlert>;
    /** Destinations for environment alerts, routed by severity. The last declaration of a receiver name takes effect. (default: []) */
    readonly receivers: ReadonlyArray<AlertReceiver>;
    /** Shares of probes or requests that have to be answered well, and their burn rate rules. (default: []) */
    readonly objectives: ReadonlyArray<Objective>;
    /** Settings of one app that differ here, and the objects its requests are bound to. (default: []) */
    readonly overrides: ReadonlyArray<Override>;
    /** Objects that environments of other backends can use. (default: []) */
    readonly grants: ReadonlyArray<Grant>;
    /** Containers deployed in this environment. (default: []) */
    readonly containers: ReadonlyArray<EnvironmentContainer>;
    /** Programs to run under the host service manager. (default: []) */
    readonly daemons: ReadonlyArray<EnvironmentDaemon>;
    /** Apps to run in this environment. Omit to run every app in the backend. An empty list runs none, beside the containers and daemons. */
    readonly apps?: ReadonlyArray<string> | null;
    /** Destination and schedule of recovery copies of databases, key-value stores, buckets, and volumes. */
    readonly backup?: EnvironmentBackups | null;
    /** Kubernetes clusters available to processes of this environment. */
    readonly clusters?: ReadonlyArray<EnvironmentCluster>;
    /** Collect metrics, container output and service journals on each machine continuously. Alerts, objectives over requests, limits of a rollout and ranges of copies by use collect them by themselves. */
    readonly collection?: EnvironmentCollection | null;
    /** Entrances that receive the requests for all routes in this environment. */
    readonly ingress?: Ingress | null;
    /** Label added to route subdomains so environments can share a DNS zone. */
    readonly label?: string | null;
    /** Machines that the engine orders while the others lack room, and retires once the work fits without them. */
    readonly machinePools?: ReadonlyArray<MachinePool>;
    /** Recurring window for security and Docker updates and the reboots they require. */
    readonly maintenance?: EnvironmentMaintenance | null;
    /** Encrypted network that the machines of this environment join. Defaults to the backend's `mesh`. */
    readonly mesh?: Mesh | null;
    /** Placement, lifetime, and default rules of unattended monitoring. */
    readonly monitoring?: Monitoring | null;
    /** SSH source CIDRs for host and provider firewalls. A network with its own operators uses those instead. */
    readonly operators?: ReadonlyArray<string>;
    /** Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`. */
    readonly registry?: string | null;
    /** Override the telemetry collector for this environment. */
    readonly telemetry?: Telemetry | null;
    /** Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it. */
    readonly zone?: EnvironmentZone | null;
}

/** Limit on a stored metric of this environment, which `telemetry alert` judges for each series of the metric. */
export interface EnvironmentAlert {
    /** Rule as name=above:limit:held:fresh-for, name=below:limit:held:fresh-for or name=absent:held. The name tells its alerts from those of the other rules. */
    readonly rule: string;
    /** Name of the metric whose series the rule judges. */
    readonly metric: string;
    /** Judge the growth of a counter per second in place of its value. (default: false) */
    readonly rate: boolean;
    /** Severity for receiver routing. Defaults to warning. (default: "warning") */
    readonly severity: Severity;
    /** Service whose series the rule judges. Defaults to every service of the environment. */
    readonly service?: string | null;
}

/** Store and policy for recovery copies of durable data. */
export interface EnvironmentBackups {
    /** Existing bucket, separate from the backend's state. */
    readonly store: Store;
    /** Neon project of its own, stated as `neon.postgres`, in which previews and checkouts start within seconds. `backup create --sanitized` loads the sanitized archives of each PostgreSQL server into a branch there, and each preview or checkout is a branch of that one, which shares its storage. State another project than the one of an environment, as a key for Neon reaches a whole project. Omit to load archives into each preview and checkout. */
    readonly branches?: HostedService | null;
    /** Archive every change of each PostgreSQL server on your machines, to return to any moment within `keep`. State `schedule` beside it, as sanitized archives and moves to another major version or supplier start from copies of single databases. Hosted servers have the recovery of their supplier. Omit to return to scheduled and requested copies alone. */
    readonly continuous?: ContinuousArchiving | null;
    /** Distinct credential used to remove expired archives and unfinished uploads. Omit to keep them all. */
    readonly deletion?: ArchiveDeletion | null;
    /** Duration of the object lock placed on every completed archive, starting at upload. It leaves out the files of `continuous`, as pgBackRest locks none. A default retention of the bucket locks those too. */
    readonly lock?: string | null;
    /** Sanitized archives to make while the engine keeps running, from which checkouts and previews start. They hold the resources that state `copies`. Machines make those of their own data, and a controller those of PostgreSQL at a supplier, on a temporary copy of the server there. Omit to make them on request. */
    readonly sanitized?: BackupSchedule | null;
    /** Copies to take while the engine keeps running, one of each database, key-value store, bucket and volume. Omit to take copies on request. */
    readonly schedule?: BackupSchedule | null;
}

/** Kubernetes cluster that can run apps of this environment, with their tasks and volumes. Select it with a placement rule. */
export interface EnvironmentCluster {
    readonly id: string;
    /** Cluster your team runs, or K3s that the engine installs on machines of this environment. */
    readonly distribution: ClusterDistribution;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Existing namespace for the objects of this environment. Omit to create one named after the backend and the environment. */
    readonly namespace?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

/** Continuous collection on the machines of an environment. */
export interface EnvironmentCollection {
    /** Time between samples on each machine. (default: "1m") */
    readonly every: string;
    /** Receivers on machines of the environment that each hold the whole history. Commands and apps use the first one that answers. Omit when an external telemetry receiver stores the team's history. (default: []) */
    readonly stores: ReadonlyArray<ObservationStore>;
    /** How long each collecting machine and the team's stores keep observations, and how many bytes of them. (default: {"logs":{"age":"168h","backlog":"268435456"},"metrics":{"age":"168h","backlog":"268435456"},"traces":{"age":"168h","backlog":"268435456"}}) */
    readonly keep: SignalRetention;
}

/** Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request. */
export interface EnvironmentContainer {
    readonly id: string;
    /** Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time. */
    readonly image: string;
    /** Container removal policy. Defaults to `stable`. (default: "stable") */
    readonly lifetime: Lifetime;
    /** Run continuously or create a fresh container on request. (default: "continuous") */
    readonly run: Run;
    /** Readiness and shutdown settings. */
    readonly keep: ProcessLifecycle;
    /** Rotation policy for Docker's `json-file` logging driver. (default: {"maxFiles":1,"maxSize":"50000000"}) */
    readonly logs: Logs;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Processes, containers and daemons that must be ready before this one starts. An app stands for its only process. */
    readonly after?: ReadonlyArray<string>;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Command arguments replacing the image's default command. The image entry point still runs. */
    readonly command?: readonly [string, ...ReadonlyArray<string>] | null;
    /** CPUs requested and limited for this container. Omit for no limit. */
    readonly cpus?: number | null;
    /** Environment variables passed to the container. */
    readonly env?: { readonly [key: string]: Expression };
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** Files for the container, by absolute path. State the contents alone, or beside an owner and a mode. */
    readonly files?: { readonly [key: string]: EnvironmentContainerFilesValue };
    /** Refuse a routed replacement that would have to stop the running container before its successor is ready. */
    readonly keepRunning?: boolean;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Memory requested and limited for this container. Omit for no limit. */
    readonly memory?: string | null;
    /** Named volumes by absolute path in the container. */
    readonly mounts?: { readonly [key: string]: string };
    /** Listening port used by routes and readiness. */
    readonly port?: number | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Time an on-demand container may run before it is stopped. */
    readonly timeout?: string | null;
}

export type EnvironmentContainerFilesValue = ProgramFile | Expression;

/** Native service managed by launchd on macOS or systemd on Linux. */
export interface EnvironmentDaemon {
    readonly id: string;
    /** Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there. */
    readonly command: readonly [string, ...ReadonlyArray<string>];
    /** Executable source. Defaults to a program already installed on the host. (default: "present") */
    readonly binary: Binary;
    /** Service manager scope. Defaults to the user scope locally and system scope in named environments. */
    readonly scope: DaemonInstanceScope | null;
    /** Resource limits for the daemon. (default: {}) */
    readonly limits: Limits;
    /** Startup, restart, readiness, liveness and shutdown settings. (default: {"attempts":"unlimited","restart":null,"start":null,"stop":{"within":"10s"}}) */
    readonly keep: DaemonSupervision;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest. */
    readonly after?: ReadonlyArray<string>;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Working directory. Defaults to the engine directory for the service's scope. */
    readonly cwd?: string | null;
    /** Process environment. The default `PATH` is used unless overridden here. */
    readonly env?: { readonly [key: string]: Expression };
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change. */
    readonly files?: { readonly [key: string]: EnvironmentDaemonFilesValue };
    /** File limits for launchd on macOS. Omit on Linux, where the journal controls retention. */
    readonly logs?: Logs | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Run the command to completion on a calendar instead of running as a continuous service. */
    readonly schedule?: Schedule | null;
    /** Time a scheduled command may run before it is stopped. */
    readonly timeout?: string | null;
    /** Username for a system service. Defaults to `root`. */
    readonly user?: string | null;
}

export type EnvironmentDaemonFilesValue = ProgramFile | Expression;

/** Block storage that outlives its machine. */
export interface EnvironmentDisk {
    readonly id: string;
    /** Machine to attach the disk to. It also selects the provider account and location. */
    readonly on: string;
    /** Keep the disk in the machine's location without attaching it. (default: false) */
    readonly detached: boolean;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Credential variable prefix for a detached disk. Omit to use the account selected by `on`, which an attached disk always does. */
    readonly credential?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** Filesystem to mount at boot and grow on the attached Linux machine. A blank new disk gets this filesystem. An existing filesystem keeps its data and must have this type. */
    readonly filesystem?: DiskFilesystem | null;
    /** Type of a new disk. Omit for `gp3` at AWS, `Standard_LRS` at Azure and `pd-standard` at Google Cloud. */
    readonly kind?: DiskDiskKind | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    readonly placement?: DiskPlacement | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Capacity. Required for a new disk. A larger size grows the disk. */
    readonly size?: string | null;
    readonly slot?: DiskSlot | null;
    /** Snapshot whose contents a new disk starts with. */
    readonly snapshot?: string | null;
}

/** Named service instance. Assign resources to it with `serves` and select its machine with a placement rule. */
export interface EnvironmentInstance {
    /** Resource category this instance serves, such as `postgres` or `bucket`. */
    readonly service: ResourceKind;
    readonly id: string;
    /** Startup settings of the selected self-hosted engine. PostgreSQL settings replace environment values of the same name. (default: {}) */
    readonly settings: { readonly [key: string]: EnvironmentInstanceSettingsValue };
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** CPUs requested and limited for the self-hosted server. Omit for no limit. */
    readonly cpus?: number | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** Hosted service that runs this instance. Omit to use the hosted service of the environment or backend for the category, or a machine. */
    readonly hosted?: HostedService | null;
    /** Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider. */
    readonly major?: number | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Memory requested and limited for the self-hosted server. Omit for its default allocation. */
    readonly memory?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. A PostgreSQL instance takes a named queue whose receiving app has no database. */
    readonly serves?: readonly [string, ...ReadonlyArray<string>] | null;
    /** More PostgreSQL servers that repeat every change of this one. One of them can take its place when it is lost, and they answer the reads of apps that state `maxStaleness`. Each keeps its data on a machine of its own, so leave out `hosted` and `volume`. A development computer runs one server without them. Omit to run one server. */
    readonly standbys?: Standbys | null;
    /** Named volume for the self-hosted server's data directory. */
    readonly volume?: string | null;
}

export type EnvironmentInstanceSettingsValue = string | number | bigint | boolean;

/** Machine available for deployment in an environment. */
export interface EnvironmentMachine {
    readonly id: string;
    /** Server at a provider, or an existing machine reached over SSH. */
    readonly capacity: MachinePoolCapacity;
    /** SSH login, authentication, host verification, routing, and connection settings. (default: {"algorithms":{"cipher":[],"compression":[],"hostKey":[],"keyExchange":[],"mac":[]},"keepalive":"15s","timeout":"30s","unanswered":3}) */
    readonly connection: MachineConnection;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Boot disk for a new AWS, Azure, Google Cloud or Incus machine. */
    readonly boot?: BootDisk | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Place that fails as a whole, such as a building or a rack. Copies and standbys are spread over machines whose sites differ. Defaults to the zone or region that the supplier names. Over SSH it is unknown until you state it. */
    readonly site?: string | null;
    readonly upkeep?: Upkeep;
}

/** Machine image captured from a boot disk. */
export interface EnvironmentMachineImage {
    readonly id: string;
    /** Stopped machine whose boot disk becomes the image. For an image that already exists, any machine in its account and location. */
    readonly machine: string;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

/** Repeating window in which one enrolled machine at a time receives security updates, Docker updates and any reboot they require. */
export interface EnvironmentMaintenance {
    /** Five-field cron expression in UTC, or with an IANA zone appended in brackets, such as `0 2 * * SUN [Europe/Vienna]`. */
    readonly opens: string;
    /** How long the window stays open. Work already dispatched finishes before another host starts. */
    readonly within: string;
}

/** Placement rule for a workload or service instance, including where it can run, its replica count and process size. */
export interface EnvironmentPlace {
    /** App, process, container, daemon, volume, named instance, or resource category to place. The `on` of an app holds for each of its processes, tasks included, whose own rule states none. Its other fields count and size its only process. A volume without a rule goes where the rules of the programs that mount it agree. */
    readonly workload: EnvironmentPlaceWorkload;
    /** Copies of a continuous process, as a count or as a range that follows its use. Defaults to 1. Other workloads support one copy, and a PostgreSQL instance has `standbys`. Hosted services manage their own replicas. (default: 1) */
    readonly replicas: PlaceReplicas;
    /** CPUs requested and limited per replica of a process here. Omit to use what the process states for every environment. */
    readonly cpus?: number | null;
    /** GPUs required per replica of a process here. Omit to use what the process states for every environment. */
    readonly gpus?: number | null;
    /** Memory requested and limited per replica of a process here. Omit to use what the process states for every environment. */
    readonly memory?: string | null;
    /** Eligible machines and machine pools, or one cluster for a process or a volume. Omit to use every machine in the environment that is reserved for nothing else, and its machine pools for a continuous process that keeps no data on a machine. An instance with `hosted` takes no machine. One with `standbys` takes one more than their `count`. */
    readonly on?: EnvironmentPlaceOn | null;
    /** Existing Kubernetes service in the namespace that leads to this process from now on. The engine changes nothing of it but the pods it selects, and gives it back once the process or this field leaves. */
    readonly service?: string | null;
}

/** Eligible machines and machine pools, or one cluster for a process or a volume. Omit to use every machine in the environment that is reserved for nothing else, and its machine pools for a continuous process that keeps no data on a machine. An instance with `hosted` takes no machine. One with `standbys` takes one more than their `count`. */
export type EnvironmentPlaceOn = string | ReadonlyArray<string>;

/** App, process, container, daemon, volume, named instance, or resource category to place. The `on` of an app holds for each of its processes, tasks included, whose own rule states none. Its other fields count and size its only process. A volume without a rule goes where the rules of the programs that mount it agree. */
export type EnvironmentPlaceWorkload = ResourceKind | (string & Record<never, never>);

export type EnvironmentPostgresValue = string | number | bigint | boolean;

/** What controllers do when a machine is lost. By default they recover it as far as its supplier, its data and its price allow. */
export type EnvironmentRecovery = AutomaticRecovery | "manual";

/** Map a hostname and path to an app process, container, or identity endpoint. */
export interface EnvironmentRoute {
    /** Process, container, or identity endpoint that receives matching requests. */
    readonly target: EnvironmentRouteTarget;
    /** Who the route answers. `public` publishes its hostname in the DNS zone. `private` answers over HTTPS at port 8443 of the addresses the entrances have in the environment's networks, and a DNS zone at its provider leads the hostname there. (default: "public") */
    readonly visibility: RouteVisibility;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Edge network that publishes the route without opening a port of an entrance. Every public route of one hostname states the same edge. */
    readonly edge?: Edge | null;
    /** URL path prefix that matches the path and its descendants. Defaults to `/`. */
    readonly path?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Subdomain within the DNS zone. `*` answers for every name one level below the zone that no other route names, and `*.eu` for those below `eu`. Defaults to the zone apex for workloads and `auth` for identity. */
    readonly subdomain?: string | null;
    /** Time the reverse proxy waits for an upstream response. Omit for no limit. */
    readonly timeout?: string | null;
    /** DNS zone override for this route. Defaults to the environment's zone. */
    readonly zone?: EnvironmentZone | null;
}

/** Process, container, or identity endpoint that receives matching requests. */
export type EnvironmentRouteTarget = "identity" | (string & Record<never, never>);

/** Named storage that outlives the workloads mounting it. */
export interface EnvironmentVolume {
    readonly id: string;
    /** Machines that can mount the volume at one time. Defaults to `single-machine`. On machines, the other choices need a shared filesystem as `storage`. (default: "single-machine") */
    readonly access: VolumeAccess;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Permissions of the volume's root directory. They are set when the directory is created and when you change them. What programs change stays. */
    readonly mode?: string | null;
    /** Owner of the volume's root directory in numbers, as `user` or `user:group`. It is set when the directory is created and when you change it. What programs change stays. */
    readonly owner?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Space for everything the volume holds: all versions it keeps, and a restore beside the present data. A cluster requests it for the volume's claim, and grows it when you raise it. Docker sets no limit on a machine. Leave it out beside `storage`. */
    readonly size?: string | null;
    /** Disk or shared filesystem that holds the volume. Omit to keep it where its programs run: in Docker on their machine, or in the default storage of their cluster. */
    readonly storage?: string | null;
}

/** DNS zone at its provider. Without `existing` or `adopt`, the engine reads the one public zone the account holds for this domain. */
export type EnvironmentZone = EnvironmentZoneCloudflareZone | EnvironmentZoneDigitaloceanZone | EnvironmentZoneAwsRoute53 | EnvironmentZoneGoogleDns | EnvironmentZoneAzureDns | EnvironmentZoneExternalZone;

/** Amazon Route 53 public hosted zone. State its hosted zone ID as `existing` or `adopt` when the account holds several zones of the domain. */
export interface EnvironmentZoneAwsRoute53 {
    readonly "aws.route53": AwsZone;
}

/** A public Azure DNS zone in its subscription and resource group. */
export interface EnvironmentZoneAzureDns {
    readonly "azure.dns": AzureZone;
}

/** Cloudflare zone located by exact domain and optional account. */
export interface EnvironmentZoneCloudflareZone {
    readonly "cloudflare.zone": CloudflareZone;
}

/** DigitalOcean DNS zone in the account selected by the credentials. */
export interface EnvironmentZoneDigitaloceanZone {
    readonly "digitalocean.zone": DigitaloceanZone;
}

/** Domain managed outside the engine. DNS records are observed through DNS queries. */
export interface EnvironmentZoneExternalZone {
    readonly externalZone: EnvironmentZoneExternalZoneFields;
}

export interface EnvironmentZoneExternalZoneFields {
    readonly id: string;
}

/** Cloud DNS public managed zone in its Google Cloud project. State its name or ID as `existing` or `adopt` when the project holds several zones of the domain. */
export interface EnvironmentZoneGoogleDns {
    readonly "google.dns": GoogleZone;
}

export interface ErrorGroup {
    readonly namespace: string | null;
    readonly environment: string | null;
    readonly service: string | null;
    readonly kind: string | null;
    readonly function: string | null;
    readonly file: string | null;
    readonly frame: string | null;
    readonly message: string | null;
    readonly name: string | null;
    readonly severity: number | null;
    readonly first: string;
    readonly last: string;
    readonly span_events: number | bigint;
    readonly log_records: number | bigint;
    readonly baseline: number | bigint | null;
    readonly latest_trace: string | null;
    readonly latest_batch: number | bigint;
    readonly first_deployment: string | null;
    readonly resource: { readonly [key: string]: JsonValue };
    readonly checkout?: string | null;
    readonly container?: string | null;
    readonly deployment?: string | null;
    readonly host?: string | null;
    readonly instance?: string | null;
    readonly process?: string | null;
    readonly session?: string | null;
    readonly version?: string | null;
}

export type Evidence = EvidenceOff | EvidenceSuspended | EvidenceGone | EvidenceAttested | EvidenceExcluded | EvidenceHalted;

export interface EvidenceAttested {
    readonly kind: "attested";
    readonly holder: InspectionHolder;
}

export interface EvidenceExcluded {
    readonly kind: "excluded";
    readonly filesystem: string;
}

export interface EvidenceGone {
    readonly kind: "gone";
    readonly server: string;
}

export interface EvidenceHalted {
    readonly kind: "halted";
}

export type EvidenceOfListing = EvidenceOfListingFailed | QuoteListing;

export interface EvidenceOfListingFailed {
    readonly failure: Failure<null>;
}

export type EvidenceOfStatement = Statement | EvidenceOfStatementFailed;

export interface EvidenceOfStatementFailed {
    readonly failure: Failure<null>;
}

export interface EvidenceOff {
    readonly kind: "off";
    readonly server: string;
}

export interface EvidenceSuspended {
    readonly kind: "suspended";
    readonly server: string;
}

export interface ExcludedExtension {
    readonly name: string;
    readonly version: string;
    readonly tables?: ReadonlyArray<string>;
}

export interface Exclusion {
    readonly resource: string;
    readonly instance: string;
    readonly reason: ExclusionReason;
}

export type ExclusionReason = "hosted-postgres" | "object-storage" | "retained-service" | "retained-volume" | "occupied" | "endpoint" | "unpublished" | "awaited" | (string & Record<never, never>);

export type ExclusiveUse = ExclusiveUsePort | ExclusiveUseVolume | ExclusiveUseImageVolume | "gpu";

export interface ExclusiveUseImageVolume {
    readonly imageVolume: string;
}

export interface ExclusiveUsePort {
    readonly port: number;
}

export interface ExclusiveUseVolume {
    readonly volume: string;
}

export interface ExecInput {
    readonly program: string;
    /** The command and its arguments */
    readonly command: readonly [string, ...ReadonlyArray<string>];
    /** Text sent to the command's standard input */
    readonly stdin?: string | null;
}

export interface Execution {
    readonly exitCode: number | null;
    readonly signal: number | null;
    readonly stdout: CapturedStream;
    readonly stderr: CapturedStream;
    readonly interruption: ExecutionInterruption | null;
}

export type ExecutionInterruption = "cancelled" | "deadline" | "signal" | (string & Record<never, never>);

export interface Exit {
    readonly status: number;
    readonly cause?: string | null;
}

export type ExitStatus = ExitStatusExited | ExitStatusSignalled;

export interface ExitStatusExited {
    readonly exited: number;
}

export interface ExitStatusSignalled {
    readonly signalled: number;
}

export type Expiry = ExpiryAt | ExpiryName;

export interface ExpiryAt {
    readonly at: string;
}

export type ExpiryName = "scheduled" | "never" | (string & Record<never, never>);

export interface Export {
    readonly accepted: number | bigint;
    readonly pending: number | bigint;
    readonly warnings: ReadonlyArray<string>;
    readonly refused: ReadonlyArray<RefusedBatch>;
    readonly failures: { readonly [key: string]: Failure<null> };
}

export interface Exposure {
    readonly public: ReadonlyArray<string>;
    readonly private: ReadonlyArray<string>;
}

/** Value a program, setting or build receives: a literal, a field of a declared object, a secret, a join of values, or structured data. */
export type Expression = ExpressionOutput | ExpressionSecret | ExpressionLocalValue | ExpressionJoin | ExpressionJson | ExpressionToml | ExpressionBase64 | string | number | bigint | boolean;

/** Bytes that Base64 text stands for, such as a keystore from a secret store. */
export interface ExpressionBase64 {
    readonly base64: ExpressionBase64Fields;
}

export interface ExpressionBase64Fields {
    /** Base64 text. It can have line breaks and leave out its padding. */
    readonly value: Expression;
}

/** Text of each part in order, with nothing between them. */
export interface ExpressionJoin {
    readonly join: Join;
}

/** Structured data as JSON text, each value with its type. Readers of YAML take it too. */
export interface ExpressionJson {
    readonly json: ExpressionJsonFields;
}

export interface ExpressionJsonFields {
    /** Data to write. */
    readonly value: Tree;
}

/** Value with another one of the same type on the development computer. */
export interface ExpressionLocalValue {
    readonly localValue: LocalValue;
}

/** Field of a declared object, resolved for the program that reads it. */
export interface ExpressionOutput {
    readonly output: Output;
}

/** Entry of the application secret source. */
export interface ExpressionSecret {
    readonly secret: Secret;
}

/** Structured data as a TOML document, each value with its type. */
export interface ExpressionToml {
    readonly toml: ExpressionTomlFields;
}

export interface ExpressionTomlFields {
    /** Object to write. TOML has no `null`. */
    readonly value: Tree;
}

/** An extension name from the server catalog, optionally pinned to one of its versions. */
export type Extension = ExtensionVersion | string;

export interface ExtensionChange {
    readonly name: string;
    readonly installed: string | null;
    readonly version: string;
    readonly is_dependency: boolean;
}

export interface ExtensionVersion {
    readonly name: string;
    readonly version: string;
}

/** Account at the authority to which it binds the ACME account (external account binding). */
export interface ExternalAccount {
    /** Key ID that the authority issued. */
    readonly id: string;
    /** Name of the supplier secret that holds the MAC key issued with the ID, in base64url as the authority shows it. */
    readonly key: string;
}

/** Endpoint of a database, cache, key-value store, bucket or program that runs elsewhere. */
export interface ExternalEndpoint {
    /** Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`. State `authority` as one or more certificates in PEM. Each program that connects gets them in a file. */
    readonly fields: ExternalEndpointFields;
    /** Who owns the data there. */
    readonly owner: string;
    /** What the engine may change in the database. The default `read` changes nothing there. `reconcile` brings the declared structure, extensions and settings to it with the login of this endpoint. (default: "read") */
    readonly schema: SchemaAuthority;
    /** Supplier account the endpoint is expected in. `up` refuses a database server it finds in another one. */
    readonly account?: string | null;
}

/** Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`. State `authority` as one or more certificates in PEM. Each program that connects gets them in a file. */
export interface ExternalEndpointFields {
    readonly accessKeyId?: Expression;
    readonly app?: Expression;
    readonly audience?: Expression;
    readonly authority?: Expression;
    readonly bucket?: Expression;
    readonly callback?: Expression;
    readonly clientId?: Expression;
    readonly clientSecret?: Expression;
    readonly database?: Expression;
    readonly discoveryUrl?: Expression;
    readonly endpoint?: Expression;
    readonly forcePathStyle?: Expression;
    readonly host?: Expression;
    readonly issuer?: Expression;
    readonly jwksUrl?: Expression;
    readonly name?: Expression;
    readonly password?: Expression;
    readonly poolUrl?: Expression;
    readonly port?: Expression;
    readonly prefix?: Expression;
    readonly publicUrl?: Expression;
    readonly readUrl?: Expression;
    readonly region?: Expression;
    readonly requestChecksumCalculation?: Expression;
    readonly scopes?: Expression;
    readonly secretAccessKey?: Expression;
    readonly store?: Expression;
    readonly tls?: Expression;
    readonly url?: Expression;
    readonly user?: Expression;
    readonly value?: Expression;
}

export interface Failure<T> {
    readonly message: string;
    readonly class: FailureClass;
    readonly next: SuggestedCall | null;
    readonly cancelled: boolean;
    /** (default: []) */
    readonly diagnostics: ReadonlyArray<Diagnostic>;
    readonly partial?: T | null;
    readonly run?: RunHandle | null;
}

export type FailureClass = "paused" | "unavailable" | "retry" | "refused" | "forbidden" | "defect" | (string & Record<never, never>);

export interface Fenced {
    readonly evidence: Evidence;
    readonly at: string;
}

export interface Field {
    readonly field: string;
    readonly declared: FieldReading;
    readonly recorded: FieldReading;
    readonly observed: FieldReading;
}

export type FieldReading = FieldReadingValue | FieldReadingUnknown | FieldReadingAbsent;

export interface FieldReadingAbsent {
    readonly state: "absent";
}

export interface FieldReadingUnknown {
    readonly state: "unknown";
}

export interface FieldReadingValue {
    readonly state: "value";
    readonly value: JsonValue;
}

/** Static files served from the repository or from a build output directory. */
export interface Files {
    /** Directory to serve, relative to the repository root or the project built by `from`. */
    readonly folder: string;
    /** Source project that builds the files to serve. */
    readonly from?: Base | null;
}

export interface Filesystem {
    readonly device: string;
    readonly kind: string;
    readonly mount: string;
    readonly readOnly: boolean;
    readonly capacityBytes: number | bigint;
    readonly freeBytes: number | bigint;
    readonly availableBytes: number | bigint;
    readonly totalInodes: number | bigint;
    readonly freeInodes: number | bigint;
}

/** Where a shared filesystem keeps its files. */
export type FilesystemSource = FilesystemSourceNfs | FilesystemSourceNfsExport | FilesystemSourceAwsEfs | FilesystemSourceAzureFiles | FilesystemSourceGoogleFilestore;

export interface FilesystemSourceAwsEfs {
    readonly "aws.efs": AwsEfs;
}

export interface FilesystemSourceAzureFiles {
    readonly "azure.files": AzureFiles;
}

export interface FilesystemSourceGoogleFilestore {
    readonly "google.filestore": GoogleFilestore;
}

/** Disk whose files the engine serves over NFS from the machine it is attached to. */
export interface FilesystemSourceNfs {
    readonly nfs: FilesystemSourceNfsFields;
}

/** Directory that an NFS server outside this environment exports. */
export interface FilesystemSourceNfsExport {
    readonly nfsExport: FilesystemSourceNfsExportFields;
}

export interface FilesystemSourceNfsExportFields {
    readonly location: string;
}

export interface FilesystemSourceNfsFields {
    /** Disk that holds the files. It needs a `filesystem`. */
    readonly disk: string;
}

export type FirewallSource = FirewallSourceNetwork | FirewallSourceMachine | FirewallSourceTag | FirewallSourceSecurityGroup | FirewallSourceOther;

export interface FirewallSourceMachine {
    readonly machine: string;
}

export interface FirewallSourceNetwork {
    readonly network: string;
}

export interface FirewallSourceOther {
    readonly other: string;
}

export interface FirewallSourceSecurityGroup {
    readonly securityGroup: string;
}

export interface FirewallSourceTag {
    readonly tag: string;
}

export interface FormerArchive {
    readonly id: string;
    readonly keepUntil: string;
}

export interface FormerArchives {
    readonly store: Store;
    readonly prefix: string;
    readonly archives: ReadonlyArray<Archive>;
    readonly isContinuous: boolean;
    readonly failure?: Failure<null> | null;
    readonly unread?: ReadonlyArray<BackupsUnread>;
}

export interface FormerContents {
    readonly id: string;
    readonly backend: string;
    readonly environment: string;
    readonly keepUntil: string;
    readonly retained: ReadonlyArray<FormerDatabase>;
}

export interface FormerDatabase {
    readonly data: Data;
    readonly location: string;
}

export interface FormerStore {
    readonly policy: EnvironmentBackups;
    readonly left: string;
}

export type GapSignal = "errors" | "latency" | "restarts" | (string & Record<never, never>);

/** Gateway of a Kubernetes cluster that answers public routes, as the Gateway API declares it. Your team runs it with its addresses, certificates and trusted proxies. DNS records lead to the addresses it reports. */
export interface Gateway {
    readonly cluster: string;
    /** Name of the `Gateway` object. */
    readonly name: string;
    /** Listener of the gateway that takes the routes. */
    readonly listener: string;
    /** Namespace of the gateway. Defaults to the one with the objects of this environment. */
    readonly namespace?: string | null;
}

export interface GenerateInput {
    readonly [key: string]: never;
}

/** GitHub delivery settings. By default, use the Git repository's origin and default branch. */
export interface GithubDelivery {
    /** Environment deployed when a revision reaches the production branch. */
    readonly production: string;
    /** Production branch, using the repository's default when omitted. */
    readonly branch?: string | null;
    /** Cron schedule for GitHub Actions to inspect drift and expire previews. */
    readonly drift?: string | null;
    /** Engine release to install. By default, install the release of the engine that generated the workflow. */
    readonly engine?: GithubEngineRelease | null;
    /** Preview deployments for open pull requests and their expiration policy. */
    readonly preview?: GithubPreviewPolicy | null;
    /** Repository owned by the named GitHub user or organization. */
    readonly repository?: string | null;
    /** GitHub Actions runner label for the workflow. */
    readonly runner?: string | null;
}

export interface GithubEngineRelease {
    /** GitHub repository that publishes the engine release. */
    readonly repository: string;
    /** Exact engine version, without the release tag's `v` prefix. */
    readonly version: string;
    /** GitHub Actions run ID with the private installation artifact. Omit to download the tagged release assets. */
    readonly run?: number | bigint | null;
}

export interface GithubPreviewPolicy {
    /** Named environment to use as the preview template. */
    readonly environment: string;
    /** Maximum lifetime from pull request creation. */
    readonly lifetime: string;
    /** Run the schedules of processes and queues in previews that start from `data`. Defaults to `false`, so no preview repeats what the original does by the clock. (default: false) */
    readonly schedules: boolean;
    /** Application secret source for previews. Keys are scoped to each preview's environment name. */
    readonly applicationSecrets?: SecretSource | null;
    /** Environment whose newest sanitized archive a new preview starts from. Omit to start with the schema and seeds. */
    readonly data?: string | null;
}

export type Goal = "domains" | "machines" | "running" | "callers" | (string & Record<never, never>);

/** Cloud SQL for PostgreSQL in a Google Cloud project and region. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files. */
export interface GoogleCloudSql {
    /** The Google Cloud project ID. */
    readonly project: string;
    /** The Google Cloud region. */
    readonly region: string;
    /** The Cloud SQL instance tier. */
    readonly tier: string;
    /** Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone. */
    readonly admits?: ReadonlyArray<Admission>;
    readonly credential?: string | null;
}

/** A Compute Engine instance in a Google Cloud project and zone. Without `launch`, the plan prices the offering and creates nothing. */
export interface GoogleCompute {
    /** The Google Cloud project ID. */
    readonly project: string;
    /** The Compute Engine zone. */
    readonly zone: string;
    /** The Compute Engine machine type name. */
    readonly machineType: string;
    /** Credential variable prefix for Google Cloud. */
    readonly credential?: string | null;
    /** Image and network of the instance to create. */
    readonly launch?: GoogleLaunch | null;
}

/** Filestore instance in a Google Cloud project. */
export interface GoogleFilestore {
    /** The Google Cloud project ID. */
    readonly project: string;
    /** Region or zone that keeps the files. */
    readonly location: GoogleLocation;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Credential variable prefix for Google Cloud. */
    readonly credential?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** Provisioned IOPS, for a tier and size that take them. Omit to let the size decide. */
    readonly iops?: number | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** An existing network resource path to mount the instance from. Leave it out when a declared network holds the machines that mount it. */
    readonly network?: string | null;
    /** Name of an allocated address range for private services access. Omit to peer the instance with the network directly. */
    readonly reservedRange?: string | null;
    /** Capacity. Required for a new instance. A larger size grows it. */
    readonly size?: string | null;
    /** Service tier as Google names it, such as `ENTERPRISE`. Omit for the regional tier in a region and the zonal one in a zone. */
    readonly tier?: string | null;
}

/** Image and network of a Compute Engine instance to create. */
export interface GoogleLaunch {
    /** The source image resource path for the boot disk. */
    readonly image: string;
    /** Assign a public IPv4 address. (default: false) */
    readonly externalIp: boolean;
    /** An existing network resource path. Omit when a subnetwork identifies its network. */
    readonly network?: string | null;
    /** An existing subnetwork resource path. Leave it out when a declared subnet lists this machine. */
    readonly subnetwork?: string | null;
}

/** Region or zone that keeps the files of a Filestore instance. */
export type GoogleLocation = GoogleLocationRegion | GoogleLocationZone;

/** Keep the files in several zones of a region, such as `europe-west3`. */
export interface GoogleLocationRegion {
    readonly region: string;
}

/** Keep the files in one zone, such as `europe-west3-a`. */
export interface GoogleLocationZone {
    readonly zone: string;
}

export interface GoogleZone {
    readonly id: string;
    readonly project: string;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    readonly credential?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

/** Object of this environment that environments of other backends can use. Each gets a login of its own. */
export interface Grant {
    /** Database, cache, key-value store or bucket of an app, a shared bucket, or a process, container or machine. */
    readonly from: string;
    /** Environments that can use it, as `<backend>/<environment>`. */
    readonly to: readonly [string, ...ReadonlyArray<string>];
    /** What they can do with the data. Defaults to `read`. (default: "read") */
    readonly access: GrantAccess;
    /** Fields they can read. Omit to grant the whole connection, which a request of another backend needs. A process or container gives its `publicUrl`, a machine its `host`. (default: []) */
    readonly fields: ReadonlyArray<Property>;
}

export type GrantAccess = "read" | "write" | (string & Record<never, never>);

export interface GrantList {
    readonly environment: string;
    readonly lent: ReadonlyArray<LentObject>;
    readonly borrowed: ReadonlyArray<BorrowedObject>;
    readonly unread: { readonly [key: string]: Failure<null> };
}

export interface GrantListInput {
    readonly environment: string;
}

export interface GrantRevokeInput {
    readonly environment: string;
    readonly object: string;
    readonly consumer: string;
    /** (default: false) */
    readonly apply?: boolean;
    /** (default: false) */
    readonly withdraw?: boolean;
}

export type Graph = ReadonlyArray<GraphChange>;

export interface GraphChange {
    readonly address: string;
    readonly action: Action;
    readonly reason: ChangeReason;
    readonly work: JsonValue;
    readonly dependencies: { readonly [key: string]: ReadonlyArray<string> };
    readonly after: ReadonlyArray<string>;
    readonly references: ReadonlyArray<string>;
    readonly partOf: string | null;
    readonly inputs: ReadonlyArray<string>;
    readonly basis: string | null;
    readonly observed: JsonValue;
    readonly scope: string | null;
    readonly protected: boolean;
    readonly recorded: boolean;
    readonly supersedes: boolean;
    readonly within: string | null;
    readonly interruption: PlanInterruption;
    readonly data: DataEffect;
    readonly cost: ReadonlyArray<ChangeCharge> | null;
}

export type GroupChange = "applied" | "absent" | "busy" | "held_dead_letters" | (string & Record<never, never>);

export interface GroupStatistics {
    readonly stream: string;
    readonly name: string;
    readonly position: number | bigint;
    readonly oldest_unfinished: number | bigint | null;
    readonly blocked: boolean;
    readonly lag: number | bigint;
    readonly dropped: number | bigint;
    readonly leased: number | bigint;
    readonly paused: boolean;
    readonly dead: number | bigint;
}

export type Guarantee = "spread" | "sole" | "drain" | "reload" | "liveness" | "loopback" | (string & Record<never, never>);

export interface GuestDevice {
    readonly links: ReadonlyArray<string>;
    readonly serials: ReadonlyArray<string>;
}

export interface Heartbeat {
    /** External endpoint that accepts an HTTP POST and reports missed pings. */
    readonly endpoint: string;
    /** Minimum time between successful pings. */
    readonly every: string;
}

export interface Histogram {
    readonly count: number | bigint;
    readonly sum: number | null;
    readonly spacing: Spacing;
    readonly totals: ReadonlyArray<readonly [number, number | bigint]>;
}

export type Hold = HoldUntil | "indefinite";

export interface HoldUntil {
    readonly until: string;
}

export type Holdings = HoldingsCompute | HoldingsNetworks | HoldingsDatabases | HoldingsZones;

export interface HoldingsCompute {
    readonly provider: Provider;
    readonly location: Location;
    readonly compute: Inventory;
    readonly account?: string | null;
}

export interface HoldingsDatabases {
    readonly provider: Provider;
    readonly location: Location;
    readonly databases: ServerSurvey;
    readonly account?: string | null;
}

export interface HoldingsNetworks {
    readonly provider: Provider;
    readonly location: Location;
    readonly networks: HoldingsNetworksFields;
    readonly account?: string | null;
}

export interface HoldingsNetworksFields {
    readonly networks: NetworkSurvey;
    readonly subnets: SubnetSurvey;
}

export interface HoldingsZones {
    readonly provider: Provider;
    readonly location: Location;
    readonly zones: ZoneSurvey;
    readonly account?: string | null;
}

export interface HostFacts {
    readonly architecture: string;
    readonly operatingSystem: string;
    readonly kernel: string;
    readonly distribution: HostFactsDistribution;
    readonly bootId: HostFactsBootId;
    readonly cpus: HostFactsCpus;
    readonly memory: HostFactsMemory;
    readonly load: HostFactsLoad;
    readonly pressure: HostFactsPressure;
    readonly uptimeSeconds: HostFactsUptimeSeconds;
    readonly cpuSeconds: HostFactsCpuSeconds;
    readonly disks: HostFactsDisks;
    readonly interfaces: HostFactsInterfaces;
    readonly filesystems: HostFactsFilesystems;
    readonly docker: HostRuntime;
    readonly connectivity: HostFactsConnectivity;
}

export type HostFactsBootId = UnavailableReading | string;

export type HostFactsConnectivity = UnavailableReading | ReadonlyArray<Interface>;

export type HostFactsCpuSeconds = UnavailableReading | { readonly [key: string]: number };

export type HostFactsCpus = UnavailableReading | number;

export type HostFactsDisks = UnavailableReading | { readonly [key: string]: DiskActivity };

export type HostFactsDistribution = Distribution | UnavailableReading;

export type HostFactsFilesystems = UnavailableReading | ReadonlyArray<Filesystem>;

export type HostFactsInterfaces = UnavailableReading | { readonly [key: string]: InterfaceActivity };

export type HostFactsLoad = UnavailableReading | readonly [number, ...ReadonlyArray<number>];

export type HostFactsMemory = Memory | UnavailableReading;

export interface HostFactsPressure {
    readonly cpu?: HostFactsPressureCpu;
    readonly io?: HostFactsPressureIo;
    readonly memory?: HostFactsPressureMemory;
}

export type HostFactsPressureCpu = Pressure | UnavailableReading;

export type HostFactsPressureIo = Pressure | UnavailableReading;

export type HostFactsPressureMemory = Pressure | UnavailableReading;

export type HostFactsUptimeSeconds = UnavailableReading | number;

/** Contents and mode of a host file. Keep secrets in secret sources. */
export interface HostFile {
    readonly content: string;
    /** Permissions. Defaults to `0644`. (default: "0644") */
    readonly mode: string;
}

/** OpenSSH host verification by pinned key or certificate authority. */
export type HostIdentity = HostIdentityHostKey | HostIdentityHostAuthority;

/** OpenSSH public key of the authority trusted to sign host certificates. */
export interface HostIdentityHostAuthority {
    readonly hostAuthority: string;
}

/** Expected OpenSSH host public key. */
export interface HostIdentityHostKey {
    readonly hostKey: string;
}

export interface HostResources {
    readonly architecture: string;
    readonly cpuThreads: number | bigint;
    readonly gpus: number | null;
    readonly memoryBytes: number | bigint;
    readonly usedMemoryBytes: number | bigint;
    readonly observed: string;
}

export type HostRuntime = HostRuntimeAnswering | HostRuntimeAbsent | HostRuntimeUnread | HostRuntimeUnused;

export interface HostRuntimeAbsent {
    readonly state: "absent";
    readonly reason: string;
}

export interface HostRuntimeAnswering {
    readonly state: "answering";
    readonly id: string | null;
    readonly name: string | null;
    readonly version: string | null;
    readonly architecture: string;
    readonly cpus: number | null;
    readonly memoryBytes: number | bigint | null;
    readonly filesystem: HostRuntimeAnsweringFilesystem;
    readonly missingRegistries: HostRuntimeAnsweringMissingRegistries;
    readonly containers: HostRuntimeAnsweringContainers;
    readonly accelerators?: HostRuntimeAnsweringAccelerators | null;
    readonly usage?: HostRuntimeAnsweringUsage | null;
    readonly warnings?: ReadonlyArray<string>;
}

export type HostRuntimeAnsweringAccelerators = Accelerators | UnavailableReading;

export type HostRuntimeAnsweringContainers = UnavailableReading | { readonly [key: string]: DockerContainer };

export type HostRuntimeAnsweringFilesystem = Filesystem | UnavailableReading;

export type HostRuntimeAnsweringMissingRegistries = UnavailableReading | ReadonlyArray<string>;

export type HostRuntimeAnsweringUsage = Usage | UnavailableReading;

export interface HostRuntimeUnread {
    readonly state: "unread";
    readonly reason: string;
}

export interface HostRuntimeUnused {
    readonly state: "unused";
}

export interface HostSample {
    readonly observed: string;
    readonly architecture: string;
    readonly operatingSystem: string;
    readonly kernel: string;
    readonly distribution: HostSampleDistribution;
    readonly bootId: HostSampleBootId;
    readonly cpus: HostSampleCpus;
    readonly memory: HostSampleMemory;
    readonly load: HostSampleLoad;
    readonly pressure: HostSamplePressure;
    readonly uptimeSeconds: HostSampleUptimeSeconds;
    readonly cpuSeconds: HostSampleCpuSeconds;
    readonly disks: HostSampleDisks;
    readonly interfaces: HostSampleInterfaces;
    readonly filesystems: HostSampleFilesystems;
}

export type HostSampleBootId = UnavailableReading | string;

export type HostSampleCpuSeconds = UnavailableReading | { readonly [key: string]: number };

export type HostSampleCpus = UnavailableReading | number;

export type HostSampleDisks = UnavailableReading | { readonly [key: string]: DiskActivity };

export type HostSampleDistribution = Distribution | UnavailableReading;

export type HostSampleFilesystems = UnavailableReading | ReadonlyArray<Filesystem>;

export type HostSampleInterfaces = UnavailableReading | { readonly [key: string]: InterfaceActivity };

export type HostSampleLoad = UnavailableReading | readonly [number, ...ReadonlyArray<number>];

export type HostSampleMemory = Memory | UnavailableReading;

export interface HostSamplePressure {
    readonly cpu?: HostSamplePressureCpu;
    readonly io?: HostSamplePressureIo;
    readonly memory?: HostSamplePressureMemory;
}

export type HostSamplePressureCpu = Pressure | UnavailableReading;

export type HostSamplePressureIo = Pressure | UnavailableReading;

export type HostSamplePressureMemory = Pressure | UnavailableReading;

export type HostSampleUptimeSeconds = UnavailableReading | number;

export type HostSetting = "mounts" | "exports" | "firewall" | "sysctls" | (string & Record<never, never>);

export interface HostUpdate {
    readonly hostKey: string;
    readonly at: string;
    readonly outcome: UpdateOutcome;
}

export interface HostedServer {
    readonly instance: string;
    readonly resource: string;
    readonly provider: HostedService;
    readonly major: number;
    readonly consumers: ReadonlyArray<string>;
    readonly origin: HostedServerOrigin;
    readonly branch?: ServerBranch | null;
}

export interface HostedServerOrigin {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
}

/** Hosted service for a resource category. Regional offerings specify their own provider and region. */
export type HostedService = HostedServiceAwsRds | HostedServiceAzureFlexibleServer | HostedServiceGoogleCloudSql | HostedServiceDigitaloceanPostgres | HostedServiceNeonPostgres | HostedServiceAwsObjectStorage | HostedServiceDigitaloceanSpaces | HostedServiceCloudflareObjectStorage;

/** Amazon S3 for app object storage. Provisioning is unavailable. */
export interface HostedServiceAwsObjectStorage {
    readonly "aws.objectStorage": ObjectStorage;
}

export interface HostedServiceAwsRds {
    readonly "aws.rds": AwsRds;
}

export interface HostedServiceAzureFlexibleServer {
    readonly "azure.flexibleServer": AzureFlexibleServer;
}

/** Cloudflare R2 for app object storage. Provisioning is unavailable. */
export interface HostedServiceCloudflareObjectStorage {
    readonly "cloudflare.objectStorage": HostedServiceCloudflareObjectStorageFields;
}

export interface HostedServiceCloudflareObjectStorageFields {
    readonly [key: string]: unknown;
}

export interface HostedServiceDigitaloceanPostgres {
    readonly "digitalocean.postgres": DigitaloceanPostgres;
}

/** DigitalOcean Spaces for app object storage. Provisioning is unavailable. */
export interface HostedServiceDigitaloceanSpaces {
    readonly "digitalocean.spaces": ObjectStorage;
}

export interface HostedServiceGoogleCloudSql {
    readonly "google.cloudSql": GoogleCloudSql;
}

export interface HostedServiceNeonPostgres {
    readonly "neon.postgres": NeonPostgres;
}

export type Hosting = HostingMachines | HostingProvider | HostingUnserved;

export interface HostingMachines {
    readonly machines: HostingMachinesFields;
}

export interface HostingMachinesFields {
    readonly engine: ServiceEngine;
    readonly on: ReadonlyArray<string>;
}

export interface HostingProvider {
    readonly provider: HostingProviderFields;
}

export interface HostingProviderFields {
    readonly offering: HostedService;
    readonly major: number | null;
}

export interface HostingUnserved {
    readonly unserved: ServiceEngine;
}

/** Purchase and set up a prepaid VPS in the selected data center. */
export interface HostingerOrder {
    /** The catalog price item ID including the selected currency and prepaid term. */
    readonly price: string;
    readonly template: number | bigint;
    readonly paymentMethod?: number | bigint | null;
    readonly postInstallScript?: number | bigint | null;
}

/** A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing. */
export interface HostingerVps {
    /** The billing catalog item ID of the VPS plan. */
    readonly plan: string;
    /** Credential variable prefix for Hostinger. */
    readonly credential?: string | null;
    /** The VPS data center ID. Omit it to discover every VPS data center the account can see. Required with `order`. */
    readonly dataCenter?: number | bigint | null;
    readonly order?: HostingerOrder | null;
}

export interface HttpArguments {
    readonly expectFrom?: string | null;
    readonly expectTo?: string | null;
    readonly headers?: ReadonlyArray<string>;
    readonly method?: string | null;
}

export interface ImageNeed {
    readonly environment: Partition | null;
    readonly owner: string;
    readonly reason: ImageReason;
}

export type ImageObstacle = ImageObstacleUnread | ImageObstacleClaimed | ImageObstacleUnshared;

export interface ImageObstacleClaimed {
    readonly claimed: ImageObstacleClaimedFields;
}

export interface ImageObstacleClaimedFields {
    readonly subject: string;
    readonly holder: InspectionHolder;
}

export interface ImageObstacleUnread {
    readonly unread: ImageObstacleUnreadFields;
}

export interface ImageObstacleUnreadFields {
    readonly subject: string;
    readonly failure: Failure<null>;
}

export interface ImageObstacleUnshared {
    readonly unshared: ImageObstacleUnsharedFields;
}

export interface ImageObstacleUnsharedFields {
    readonly backend: string;
}

export type ImageReason = ImageReasonArchive | ImageReasonRelease | ImageReasonPlan | "definition";

export interface ImageReasonArchive {
    readonly archive: ImageReasonArchiveFields;
}

export interface ImageReasonArchiveFields {
    readonly subject: string;
    readonly until: string;
}

export interface ImageReasonPlan {
    readonly plan: ImageReasonPlanFields;
}

export interface ImageReasonPlanFields {
    readonly id: string;
    readonly saved: InspectionHolder;
}

export interface ImageReasonRelease {
    readonly release: ReadonlyArray<Consumer>;
}

export interface ImageReport {
    readonly backend: string;
    readonly applied: boolean;
    readonly repositories: ReadonlyArray<RepositoryReport>;
    readonly obstacles: ReadonlyArray<ImageObstacle>;
}

export interface ImageSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<SurveyedImage>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export interface ImagesInput {
    /** (default: false) */
    readonly apply?: boolean;
}

export interface Import {
    readonly environment: string;
    readonly releases: ReadonlyArray<Deployment>;
    readonly exported: { readonly [key: string]: Export };
}

export interface ImportReport {
    readonly missing?: Absence | null;
    readonly object?: string | null;
    readonly paths?: ReadonlyArray<ImportReportCallerPath>;
    readonly terms?: Terms | null;
}

export interface ImportReportCallerPath {
    readonly caller: string;
    readonly server: string;
    readonly from: string;
    readonly route: ImportReportCallerPathRoute;
    readonly encryption: Encryption;
    readonly to?: string | null;
}

export interface ImportReportCallerPathRoute {
    readonly through: string | null;
    readonly carrier: Carrier;
    readonly to: RouteAttachment | null;
    readonly from: ReadonlyArray<string> | null;
}

export type IncusEndpoint = IncusEndpointUnix | IncusEndpointHttps;

export interface IncusEndpointHttps {
    readonly https: string;
}

export interface IncusEndpointUnix {
    readonly unix: string;
}

/** Image and network of an Incus VM to create. */
export interface IncusLaunch {
    /** The image fingerprint or alias. */
    readonly image: string;
    /** Incus profiles. Omit to use those of the image, or `default`. (default: []) */
    readonly profiles: ReadonlyArray<string>;
    /** An existing Incus network. Omit to use the network of the profiles. */
    readonly network?: string | null;
    /** Simple streams server that holds the image. Omit to use an image of the Incus server. */
    readonly remote?: string | null;
}

/** Virtual machine in an Incus project. Without `launch`, the plan reads its capacity and creates nothing. */
export interface IncusMachine {
    readonly endpoint: IncusEndpoint;
    readonly project: string;
    readonly cpus?: number | null;
    readonly credential?: string | null;
    /** Image and network of the VM to create. */
    readonly launch?: IncusLaunch | null;
    /** Memory limit of the VM. */
    readonly memory?: string | null;
    /** Storage pool of the machine's independent disks. */
    readonly pool?: string | null;
}

/** Answers that an objective counts. */
export type Indicator = IndicatorProbe | IndicatorRequests;

/** Checks of an endpoint, one in each interval. Any failure in an interval counts once. */
export interface IndicatorProbe {
    readonly probe: IndicatorProbeFields;
}

export interface IndicatorProbeFields {
    /** An HTTP, HTTPS, TCP, or TLS endpoint. TCP endpoints include the port. */
    readonly endpoint: string;
    readonly every: string;
    /** Machine that runs this probe. Defaults to the machine that probes routes. */
    readonly on?: string | null;
    /** Maximum time to wait for an answer. Defaults to the check interval. */
    readonly timeout?: string | null;
}

/** Requests that visitors send to a process or container over its routes, counted by the proxy. An answer with status 500 or above is bad. */
export interface IndicatorRequests {
    readonly requests: IndicatorRequestsFields;
}

export interface IndicatorRequestsFields {
    readonly to: string;
    /** Time within which an answer is good, such as `300ms`. Omit to count failures alone. */
    readonly within?: string | null;
}

/** Entrances that receive the requests for every route, and what holds for all of them. */
export interface Ingress {
    /** Machines that answer the requests, each with all routes and certificates, and gateways of Kubernetes clusters. DNS records lead to every one of them. Several keep the routes up when one is lost. State a machine with `addresses` where others than its own lead to it. */
    readonly entrances: IngressEntrances;
    /** Account that orders the certificates of public routes, and of private routes in a zone at its provider. Omit to answer public routes over HTTP. The environment's own authority issues to all other private routes. */
    readonly certificates?: Acme | null;
    /** Address ranges of proxies and load balancers in front of the entrances. Apps get the address and scheme of a visitor from what these forward. The same headers from anybody else are dropped. Omit when visitors connect directly. */
    readonly trustedProxies?: ReadonlyArray<string>;
    /** Time to live for managed DNS records, in seconds. Amazon Route 53, Cloud DNS, Azure DNS and DigitalOcean need one. */
    readonly ttl?: number | null;
}

/** Machine that receives requests at addresses other than its own, as behind address translation or a load balancer. */
export interface IngressEntrance {
    readonly machine: string;
    /** Stable IPv4 and IPv6 addresses that DNS records lead to, in place of the public addresses of the machine. */
    readonly addresses: readonly [string, ...ReadonlyArray<string>];
}

/** Machines that answer the requests, each with all routes and certificates, and gateways of Kubernetes clusters. DNS records lead to every one of them. Several keep the routes up when one is lost. State a machine with `addresses` where others than its own lead to it. */
export type IngressEntrances = Gateway | IngressEntrance | string | ReadonlyArray<IngressEntrancesItem>;

export type IngressEntrancesItem = Gateway | IngressEntrance | string;

export interface IngressRule {
    readonly protocol: Protocol;
    readonly source: string;
}

export interface InitInput {
    readonly app?: string | null;
    readonly language?: Language | null;
    readonly name?: string | null;
    readonly port?: number | null;
    /** The machine to deploy to */
    readonly remote?: DeploymentServer | null;
}

export interface InitInstallation {
    readonly file: string;
    readonly excluded: ReadonlyArray<string>;
    readonly backend: string;
    readonly apps: { readonly [key: string]: string };
    readonly skipped: { readonly [key: string]: string };
    readonly environment: string | null;
    readonly domain: string | null;
}

export type Input = InputPending | InputFailed | InputKnown | InputPrivate | InputNull | InputVaries;

export interface InputFailed {
    readonly type: Encoding;
    readonly declared: string;
    readonly state: "failed";
    readonly reason: string;
    readonly content?: string | null;
    readonly sources?: ReadonlyArray<InputSource>;
}

export interface InputKnown {
    readonly type: Encoding;
    readonly declared: string;
    readonly state: "known";
    readonly content?: string | null;
    readonly sources?: ReadonlyArray<InputSource>;
    readonly value?: InputKnownValue | null;
}

export type InputKnownValue = string | number | bigint | boolean;

export interface InputNull {
    readonly type: Encoding;
    readonly declared: string;
    readonly state: "null";
    readonly content?: string | null;
    readonly sources?: ReadonlyArray<InputSource>;
}

export interface InputPending {
    readonly type: Encoding;
    readonly declared: string;
    readonly state: "pending";
    readonly needs: { readonly [key: string]: ReadonlyArray<string> };
    readonly content?: string | null;
    readonly sources?: ReadonlyArray<InputSource>;
}

export interface InputPrivate {
    readonly type: Encoding;
    readonly declared: string;
    readonly state: "private";
    readonly content?: string | null;
    readonly sources?: ReadonlyArray<InputSource>;
}

export type InputSource = InputSourceOutput | InputSourceSecret;

export interface InputSourceOutput {
    readonly output: Output;
}

export interface InputSourceSecret {
    readonly secret: string;
}

export interface InputVaries {
    readonly type: Encoding;
    readonly declared: string;
    readonly state: "varies";
    readonly content?: string | null;
    readonly sources?: ReadonlyArray<InputSource>;
}

export interface Inputs {
    readonly files?: { readonly [key: string]: Input };
    readonly variables?: { readonly [key: string]: Input };
}

export interface Inspection {
    readonly backend: string;
    readonly environment: string;
    readonly holders: ReadonlyArray<InspectionHolder>;
    readonly state: StateRecord | null;
    readonly readers?: string | null;
}

export interface InspectionHolder {
    readonly user: string;
    readonly host: string;
    readonly program: string;
    readonly command: string;
    readonly started: string;
}

export interface InspectionRecord {
    readonly current: RecordRequest | null;
    readonly abandoned: ReadonlyArray<RecordRequest>;
    readonly latest: RecordRequest | null;
}

export type InstanceEngine = "seaweedfs" | "rustfs" | (string & Record<never, never>);

export interface InstanceMember {
    readonly directory?: string | null;
    readonly duty?: MemberDuty | null;
    readonly fronts?: { readonly [key: string]: number };
    readonly hasCertificate?: boolean;
    readonly ports?: { readonly [key: string]: number };
    readonly slot?: string | null;
    readonly volume?: VolumeSource | null;
}

export type Instrument = "counter" | "up_down_counter" | "gauge" | "delta" | "up_down_delta" | (string & Record<never, never>);

export type Integrity = "intact" | "stale" | "ended" | (string & Record<never, never>);

export interface Interface {
    readonly index: number;
    readonly name: string;
    readonly mtu: number | null;
    /** (default: "UNKNOWN") */
    readonly state: LinkState;
    /** (default: []) */
    readonly addresses: ReadonlyArray<InterfaceAddress>;
    readonly link?: InterfaceLink | null;
}

export interface InterfaceActivity {
    readonly receivedBytes: number | bigint;
    readonly receiveErrors: number | bigint;
    readonly sentBytes: number | bigint;
    readonly sendErrors: number | bigint;
}

export interface InterfaceAddress {
    readonly ip: string;
    readonly prefix: number;
    readonly scope: AddressScope | null;
    readonly dadFailed?: boolean;
    readonly deprecated?: boolean;
    readonly temporary?: boolean;
    readonly tentative?: boolean;
}

export interface InterfaceLink {
    readonly kind?: string | null;
}

export interface InternetAccess {
    readonly operators: ReadonlyArray<IngressRule>;
    readonly desired: ReadonlyArray<IngressRule>;
    readonly ready: boolean;
    readonly observed: InternetAccessFirewall;
}

export interface InternetAccessFirewall {
    readonly subnets: ReadonlyArray<string> | null;
    readonly ingress: ReadonlyArray<IngressRule>;
    readonly blocked: ReadonlyArray<readonly [IngressRule, string]>;
    readonly unmanaged: ReadonlyArray<IngressRule>;
    readonly undecoded: ReadonlyArray<string>;
    readonly exposes_machines?: boolean;
    readonly guards?: { readonly [key: string]: string };
    readonly internet_gateway?: string | null;
}

export interface Inventory {
    readonly machines: MachineSurvey;
    readonly disks: DiskSurvey | null;
    readonly snapshots: SnapshotSurvey | null;
    readonly images: ImageSurvey | null;
    readonly addresses: AddressSurvey | null;
}

export interface InventoryDifference {
    readonly object: InventoryDifferenceInventoryObject;
    readonly expected: JsonValue;
    readonly actual: JsonValue;
}

export type InventoryDifferenceInventoryObject = InventoryDifferenceInventoryObjectLocale | InventoryDifferenceInventoryObjectSequence | InventoryDifferenceInventoryObjectTable | InventoryDifferenceInventoryObjectContents | InventoryDifferenceInventoryObjectExtensionTable | InventoryDifferenceInventoryObjectExtension | InventoryDifferenceInventoryObjectMaterializedView | InventoryDifferenceInventoryObjectSubscription | InventoryDifferenceInventoryObjectLargeObjects;

export interface InventoryDifferenceInventoryObjectContents {
    readonly kind: "contents";
    readonly name: string;
}

export interface InventoryDifferenceInventoryObjectExtension {
    readonly kind: "extension";
    readonly name: string;
}

export interface InventoryDifferenceInventoryObjectExtensionTable {
    readonly kind: "extension-table";
    readonly name: string;
}

export interface InventoryDifferenceInventoryObjectLargeObjects {
    readonly kind: "large-objects";
}

export interface InventoryDifferenceInventoryObjectLocale {
    readonly kind: "locale";
    readonly name: string;
}

export interface InventoryDifferenceInventoryObjectMaterializedView {
    readonly kind: "materialized-view";
    readonly name: string;
}

export interface InventoryDifferenceInventoryObjectSequence {
    readonly kind: "sequence";
    readonly name: string;
}

export interface InventoryDifferenceInventoryObjectSubscription {
    readonly kind: "subscription";
    readonly name: string;
}

export interface InventoryDifferenceInventoryObjectTable {
    readonly kind: "table";
    readonly name: string;
}

export interface InventoryInput {
    readonly environment: string;
    /** (default: false) */
    readonly undeclared?: boolean;
}

export interface InventoryObjectIdentity {
    readonly id: string;
    readonly immutable: string;
}

export interface IpForwarding {
    readonly network: string;
    readonly enabled: boolean;
    readonly marked: boolean;
    readonly nextHops: ReadonlyArray<NextHop>;
}

export type JobStatus = JobStatusPending | JobStatusCompleted | JobStatusFailed | JobStatusCancelled;

export interface JobStatusCancelled {
    readonly cancelled: JobStatusCancelledFields;
}

export interface JobStatusCancelledFields {
    readonly at: string;
}

export interface JobStatusCompleted {
    readonly completed: JobStatusCompletedFields;
}

export interface JobStatusCompletedFields {
    readonly at: string;
}

export interface JobStatusFailed {
    readonly failed: JobStatusFailedFields;
}

export interface JobStatusFailedFields {
    readonly at: string;
    readonly cause: DeadLetterCause;
    readonly failure?: string | null;
}

export interface JobStatusPending {
    readonly pending: JobStatusPendingFields;
}

export interface JobStatusPendingFields {
    readonly leased: boolean;
}

export interface Join {
    readonly parts: ReadonlyArray<Expression>;
}

/** K3s on machines of this environment. The engine installs its members, upgrades and replaces them one at a time and keeps the quorum of its control plane. */
export interface K3s {
    /** Release to run, such as `v1.37.4+k3s1`. Change it to upgrade, by one minor version at a time. */
    readonly version: string;
    /** Machines of the control plane, each with a copy of the cluster's state. Three keep it available after losing one, five after losing two. */
    readonly servers: readonly [string, ...ReadonlyArray<string>];
    /** Machines that run workloads alone. (default: []) */
    readonly agents: ReadonlyArray<string>;
    /** IPv4 range of the pods, of which each member takes a `/24`. It overlaps no network that the members reach. A cluster keeps the range it started with. (default: "10.42.0.0/16") */
    readonly pods: string;
    /** IPv4 range of the services. It overlaps no network that the members reach. A cluster keeps the range it started with. (default: "10.43.0.0/16") */
    readonly services: string;
    /** Further options of K3s for every member, by their names in its configuration file, such as `kube-apiserver-arg`. K3s checks their values when a member starts, and only logs a warning for a name it does not know. The engine refuses the options it sets itself. By default, `disable` leaves out Traefik and the load balancer of K3s. (default: {}) */
    readonly settings: { readonly [key: string]: K3sSetting };
}

/** Value of a K3s option, or a list for an option that repeats. */
export type K3sSetting = string | number | bigint | boolean | ReadonlyArray<K3sSettingItem>;

export type K3sSettingItem = string | number | bigint | boolean;

export interface Keyspace {
    readonly keys: number | bigint;
    readonly expires: number | bigint;
    readonly avg_ttl: number | bigint;
    readonly hashes_with_expiring_fields: number | bigint;
}

/** Cluster your team runs. The engine changes its own objects there and leaves nodes, add-ons and other workloads alone. Supply its kubeconfig as `ZIRBANA_CLUSTER_<NAME>_KUBECONFIG`. */
export interface Kubernetes {
    /** Source ranges of connections that leave the cluster. Databases and firewalls outside it admit these ranges. With a range of a declared network, its programs reach the machines there at private addresses. (default: []) */
    readonly egress: ReadonlyArray<string>;
    /** Context of the kubeconfig. Omit to use its current context. */
    readonly context?: string | null;
}

/** Durable key-value storage with isolated keys and pub/sub channels. */
export interface Kv {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** What a sanitized copy of these keys leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty. */
    readonly copies?: BucketCopies | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

export type Language = "typescript" | "python" | "csharp" | "rust";

export interface Latency {
    readonly succeeded: number | bigint;
    readonly failed: number | bigint;
    readonly unknown: number | bigint;
    readonly p50: LatencyEstimate | null;
    readonly p95: LatencyEstimate | null;
    readonly p99: LatencyEstimate | null;
}

export interface LatencyEstimate {
    readonly value: number;
    readonly low: number | null;
    readonly high: number | null;
}

export interface Launch {
    readonly reference: string;
    readonly target: string | null;
    readonly replica: number | bigint | null;
    readonly copies: number | bigint;
    readonly id: string;
    readonly release: string | null;
    readonly port: number | null;
    readonly image: string;
    readonly endpoint: string | null;
}

export interface LentObject {
    readonly object: string;
    readonly consumer: string;
    readonly terms: Terms;
    readonly permit: Permit;
    readonly logins: ReadonlyArray<LoginStage>;
    readonly programs: { readonly [key: string]: ProgramUse };
    readonly unusedSince?: string | null;
}

/** Shutdown signal name without the `SIG` prefix. */
export type LifecycleSignal = "HUP" | "INT" | "QUIT" | "KILL" | "USR1" | "USR2" | "TERM" | "WINCH" | (string & Record<never, never>);

/** Shutdown signal and time before forced termination. */
export interface LifecycleStop {
    /** Grace period before forced termination. Defaults to 10 seconds. (default: "10s") */
    readonly within: string;
    /** Initial shutdown signal. Defaults to `TERM` or the container image's stop signal. */
    readonly signal?: LifecycleSignal | null;
}

/** When the engine removes a container. */
export type Lifetime = LifetimeExpiring | "stable";

/** Remove once the time has passed. */
export interface LifetimeExpiring {
    readonly expiring: LifetimeExpiringFields;
}

export interface LifetimeExpiringFields {
    /** Lifetime before automatic removal. */
    readonly time: string;
    /** Start the time again at each new connection from outside the container's network. By default the time runs out regardless of use. */
    readonly renew?: boolean;
}

export interface Limit {
    readonly side: Side;
    readonly value: number;
    readonly held: TelemetryRetentionDuration;
    readonly fresh_for: TelemetryRetentionDuration;
}

/** Resource limits for a native service. */
export interface Limits {
    /** Maximum CPU allocation. */
    readonly cpus?: number | null;
    /** Maximum open file descriptors. */
    readonly files?: number | null;
    /** Maximum memory usage. */
    readonly memory?: string | null;
}

export type LinkState = "UP" | "DOWN" | "LOWERLAYERDOWN" | "DORMANT" | "TESTING" | "NOTPRESENT" | "UNKNOWN" | (string & Record<never, never>);

export interface Listed {
    readonly environment: string;
    readonly previews: ReadonlyArray<ReportSummary>;
}

/** The workload is restarted once the probe has failed this many times in a row. */
export type Live = LiveHttp | LiveGrpc | LiveTcp | LiveExec;

/** Passes once a command exits with success. */
export interface LiveExec {
    readonly exec: readonly [string, ...ReadonlyArray<string>];
    /** Time between two probes. Defaults to `10s`. */
    readonly every?: string;
    /** Failures in a row before the restart. Defaults to 3. */
    readonly failures?: number;
    /** Time one probe has to pass. Defaults to `2s`. */
    readonly within?: string;
}

/** Passes once the gRPC health service of the server answers `SERVING`. */
export interface LiveGrpc {
    readonly grpc: string;
    /** Time between two probes. Defaults to `10s`. */
    readonly every?: string;
    /** Failures in a row before the restart. Defaults to 3. */
    readonly failures?: number;
    /** Time one probe has to pass. Defaults to `2s`. */
    readonly within?: string;
}

/** Passes once an HTTP request answers. */
export interface LiveHttp {
    readonly http: string;
    /** Time between two probes. Defaults to `10s`. */
    readonly every?: string;
    /** Failures in a row before the restart. Defaults to 3. */
    readonly failures?: number;
    /** Time one probe has to pass. Defaults to `2s`. */
    readonly within?: string;
}

/** Passes once a port accepts a connection. */
export interface LiveTcp {
    readonly tcp: number;
    /** Time between two probes. Defaults to `10s`. */
    readonly every?: string;
    /** Failures in a row before the restart. Defaults to 3. */
    readonly failures?: number;
    /** Time one probe has to pass. Defaults to `2s`. */
    readonly within?: string;
}

/** Development configuration for the computer running the engine. */
export interface Local {
    /** Overrides for default self-hosted service implementations on the development computer. (default: []) */
    readonly selfHosted: ReadonlyArray<SelfHostedService>;
    /** Named local service instances. Individual requests without an assignment get their own instance. (default: []) */
    readonly instances: ReadonlyArray<EnvironmentInstance>;
    /** Named volumes held by the development computer's Docker engine. (default: []) */
    readonly volumes: ReadonlyArray<EnvironmentVolume>;
    /** Docker startup and macOS Linux guest settings. (default: {}) */
    readonly docker: LocalDocker;
    /** Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default. (default: {}) */
    readonly postgres: { readonly [key: string]: LocalPostgresValue };
    /** Settings of one app that differ here, and the objects its requests are bound to. (default: []) */
    readonly overrides: ReadonlyArray<Override>;
    /** Containers to run on the development computer. (default: []) */
    readonly containers: ReadonlyArray<EnvironmentContainer>;
    /** Programs to run under the development computer's service manager. (default: []) */
    readonly daemons: ReadonlyArray<EnvironmentDaemon>;
    /** Source of application values on this computer. Omit to inherit the backend's application source. */
    readonly secrets?: SecretSource | null;
}

/** Configuration for Docker on the development computer. */
export interface LocalDocker {
    /** Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default. */
    readonly cpus?: number | null;
    /** Memory for the Linux guest on macOS. Omit to use Lima's default. */
    readonly memory?: string | null;
    /** Automatic Docker startup policy. Omit to start Docker on first use. */
    readonly start?: DockerStart | null;
}

export type LocalPostgresValue = string | number | bigint | boolean;

export type LocalStorage = "none" | "temporary" | "data" | (string & Record<never, never>);

export interface LocalValue {
    /** Value in named environments. */
    readonly value: Expression;
    /** Value on the development computer. */
    readonly local: Expression;
}

export interface Location {
    readonly region?: string | null;
    readonly zone?: string | null;
}

export interface LockActivity {
    readonly waits: number | bigint;
    readonly wait_duration: number;
    readonly fastpath_exceeded: number | bigint;
    readonly reset: string | null;
}

export interface LockWait {
    readonly duration: number;
    readonly blockers: number | bigint;
    readonly has_prepared_blocker: boolean;
    readonly blocker: OldestSession | null;
}

export type LogSeverity = "trace" | "debug" | "info" | "warn" | "error" | "fatal";

export type LoginStage = "waiting" | "issued" | "ending" | (string & Record<never, never>);

/** Log file limits for a Docker container or a launchd job. */
export interface Logs {
    /** Log size before rotation. Defaults to 50 MB. (default: "50000000") */
    readonly maxSize: string;
    /** Maximum number of files including the active log. By default only the active log remains. (default: 1) */
    readonly maxFiles: number;
}

export interface LogsInput {
    readonly name: string;
    readonly environment?: string;
    readonly since?: string | null;
    /** Show only the last lines of each container, or every line with null (default: 100) */
    readonly tail?: number | bigint | null;
    /** (default: false) */
    readonly timestamps?: boolean;
    readonly until?: string | null;
}

export type LostCommits = LostCommitsExactly | LostCommitsAtLeast | "nothing";

export interface LostCommitsAtLeast {
    readonly atLeast: LostCommitsAtLeastFields;
}

export interface LostCommitsAtLeastFields {
    readonly bytes: number | bigint;
    readonly until: string;
    readonly at: string;
}

export interface LostCommitsExactly {
    readonly exactly: LostCommitsExactlyFields;
}

export interface LostCommitsExactlyFields {
    readonly bytes: number | bigint;
    readonly until: string;
}

export interface Machine {
    readonly state: string;
    readonly power: PowerState;
    readonly lifecycle: MachineLifecycle;
    readonly disks: ReadonlyArray<MachineDisk>;
    readonly interfaces: ReadonlyArray<NetworkInterface>;
    readonly public: ReadonlyArray<string>;
    readonly private: ReadonlyArray<string>;
    readonly architectures?: ReadonlyArray<string>;
    readonly gpus?: number | null;
    readonly hardwareWarning?: string | null;
    readonly memoryBytes?: number | bigint | null;
    readonly recovery?: MachineRecovery | null;
    readonly size?: string | null;
    readonly vcpus?: number | null;
}

export interface MachineApplied {
    readonly host: string;
    readonly services: ReadonlyArray<PublishedService>;
    readonly processes: ReadonlyArray<Launch>;
}

/** SSH authentication, host verification, and connection settings. */
export interface MachineConnection {
    /** Timeout for connecting and authenticating. Defaults to 30 seconds. (default: "30s") */
    readonly timeout: string;
    /** Interval of inactivity before sending an SSH keepalive. Defaults to 15 seconds. (default: "15s") */
    readonly keepalive: string;
    /** Consecutive unanswered keepalives before disconnecting. Defaults to 3. (default: 3) */
    readonly unanswered: number;
    /** SSH algorithm preferences, ordered from most preferred to least preferred. (default: {"cipher":[],"compression":[],"hostKey":[],"keyExchange":[],"mac":[]}) */
    readonly algorithms: SshAlgorithms;
    /** Expected SSH host key or certificate authority. Omit to record the host key on the first apply and require it on later connections. */
    readonly host?: HostIdentity | null;
    /** SSH login identity. Defaults to the private key stored under the machine name. */
    readonly identity?: SshIdentity | null;
    /** Machine in this environment to use as an SSH jump host. */
    readonly jump?: string | null;
    /** SSH port on a provider's server. Defaults to 22. New servers listen on it from their first boot, on Hostinger only by a post-install script. */
    readonly port?: number | null;
    /** Use a private address reachable from the engine. Defaults to the kind a new server launches with. On a server that exists, a public address comes before a private one. */
    readonly private?: boolean | null;
    /** Maximum concurrent commands on the connection. Defaults to 10, the limit of an OpenSSH server that states none. */
    readonly sessions?: number | null;
    /** Login on a provider's server. Defaults to `root`. AWS needs it stated. Azure, DigitalOcean and Google need one other than `root`, which Hostinger creates only by a post-install script. */
    readonly user?: string | null;
}

export interface MachineDisk {
    readonly id: string | null;
    readonly interface: string | null;
    readonly retention: DiskRetention;
    readonly boot: boolean;
}

export interface MachineDrainInput {
    readonly environment: string;
    readonly machine: string;
    /** (default: false) */
    readonly off?: boolean;
}

export interface MachineFenceInput {
    readonly environment: string;
    readonly machine: string;
    /** (default: false) */
    readonly off?: boolean;
}

export type MachineLifecycle = MachineLifecyclePersistent | MachineLifecycleName;

export type MachineLifecycleName = "ephemeral" | "prepaid" | (string & Record<never, never>);

export interface MachineLifecyclePersistent {
    readonly persistent: MachineLifecyclePersistentFields;
}

export interface MachineLifecyclePersistentFields {
    readonly local: LocalStorage;
}

/** Machines that the engine orders while the others lack room, and retires once the work fits without them. Members are named after the pool, such as `machine:burst-1`. */
export interface MachinePool {
    readonly id: string;
    /** Server that each member is, with its `launch` or `order`. */
    readonly capacity: MachinePoolCapacity;
    /** Most members at one time. */
    readonly max: number;
    /** Members to keep while the work fits without them. Defaults to none. (default: 0) */
    readonly min: number;
    /** Time for which the work has to fit without a member before it leaves. Defaults to 10 minutes. (default: "10m") */
    readonly stabilization: string;
    /** SSH login, authentication, host verification, routing, and connection settings of each member. (default: {"algorithms":{"cipher":[],"compression":[],"hostKey":[],"keyExchange":[],"mac":[]},"keepalive":"15s","timeout":"30s","unanswered":3}) */
    readonly connection: MachineConnection;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Boot disk of each member at AWS, Azure, Google Cloud or Incus. */
    readonly boot?: BootDisk | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Place that fails as a whole and holds every member, such as a building. Defaults to the zone or region that the supplier names for each. */
    readonly site?: string | null;
    /** Most that all members may cost together. The engine then orders no member without a known price in this currency. Omit to limit their number alone. */
    readonly spend?: Rate | null;
    readonly upkeep?: Upkeep;
}

/** Server at a provider, or an existing machine reached over SSH. */
export type MachinePoolCapacity = MachinePoolCapacitySsh | MachinePoolCapacityDigitaloceanDroplet | MachinePoolCapacityAwsEc2 | MachinePoolCapacityAzureVirtualMachine | MachinePoolCapacityGoogleCompute | MachinePoolCapacityHostingerVps | MachinePoolCapacityIncusMachine;

export interface MachinePoolCapacityAwsEc2 {
    readonly "aws.ec2": AwsEc2;
}

export interface MachinePoolCapacityAzureVirtualMachine {
    readonly "azure.virtualMachine": AzureVirtualMachine;
}

export interface MachinePoolCapacityDigitaloceanDroplet {
    readonly "digitalocean.droplet": DigitaloceanDroplet;
}

export interface MachinePoolCapacityGoogleCompute {
    readonly "google.compute": GoogleCompute;
}

export interface MachinePoolCapacityHostingerVps {
    readonly "hostinger.vps": HostingerVps;
}

export interface MachinePoolCapacityIncusMachine {
    readonly "incus.machine": IncusMachine;
}

/** Existing machine reached over SSH. */
export interface MachinePoolCapacitySsh {
    readonly ssh: Ssh;
}

export type MachineRecovery = MachineRecoveryFormerHost | MachineRecoveryGroup | "capacity";

export interface MachineRecoveryFormerHost {
    readonly "former-host": string;
}

export interface MachineRecoveryGroup {
    readonly group: string;
}

export interface MachineReplaceInput {
    readonly environment: string;
    readonly machine: string;
    /** (default: []) */
    readonly abandon?: ReadonlyArray<string>;
    /** (default: false) */
    readonly apply?: boolean;
}

export type MachineReplaceReplacement = MachineReplaceReplacementCordoned | MachineReplaceReplacementLost | MachineReplaceReplacementOrdered | MachineReplaceReplacementOff | MachineReplaceReplacementAbsent | MachineReplaceReplacementActive;

export interface MachineReplaceReplacementAbsent {
    readonly environment: string;
    readonly machine: string;
    readonly requiresAction: boolean;
    readonly missesController: boolean;
    readonly isOnlyEntrance: boolean;
    readonly isPlanned: boolean;
    readonly applied: boolean;
    readonly state: "absent";
    readonly abandoned?: ReadonlyArray<string>;
    readonly archives?: ReadonlyArray<SelectedArchive>;
    readonly awaiting?: ReadonlyArray<Data>;
    readonly contact?: Contact | null;
    readonly entrance?: ClosedEntrance | null;
    readonly fences?: { readonly [key: string]: Fenced };
    readonly mounts?: ReadonlyArray<MountStatus>;
    readonly stage?: string | null;
    readonly successor?: NextServer | null;
    readonly updated?: HostUpdate | null;
    readonly waiting?: Waiting | null;
}

export interface MachineReplaceReplacementActive {
    readonly environment: string;
    readonly machine: string;
    readonly requiresAction: boolean;
    readonly missesController: boolean;
    readonly isOnlyEntrance: boolean;
    readonly isPlanned: boolean;
    readonly applied: boolean;
    readonly state: "active";
    readonly abandoned?: ReadonlyArray<string>;
    readonly archives?: ReadonlyArray<SelectedArchive>;
    readonly awaiting?: ReadonlyArray<Data>;
    readonly contact?: Contact | null;
    readonly entrance?: ClosedEntrance | null;
    readonly fences?: { readonly [key: string]: Fenced };
    readonly mounts?: ReadonlyArray<MountStatus>;
    readonly stage?: string | null;
    readonly successor?: NextServer | null;
    readonly updated?: HostUpdate | null;
    readonly waiting?: Waiting | null;
}

export interface MachineReplaceReplacementCordoned {
    readonly environment: string;
    readonly machine: string;
    readonly requiresAction: boolean;
    readonly missesController: boolean;
    readonly isOnlyEntrance: boolean;
    readonly isPlanned: boolean;
    readonly applied: boolean;
    readonly state: "cordoned";
    readonly cause: ReplacementCause;
    readonly since: string;
    readonly abandoned?: ReadonlyArray<string>;
    readonly archives?: ReadonlyArray<SelectedArchive>;
    readonly awaiting?: ReadonlyArray<Data>;
    readonly contact?: Contact | null;
    readonly entrance?: ClosedEntrance | null;
    readonly fences?: { readonly [key: string]: Fenced };
    readonly mounts?: ReadonlyArray<MountStatus>;
    readonly stage?: string | null;
    readonly successor?: NextServer | null;
    readonly updated?: HostUpdate | null;
    readonly waiting?: Waiting | null;
}

export interface MachineReplaceReplacementLost {
    readonly environment: string;
    readonly machine: string;
    readonly requiresAction: boolean;
    readonly missesController: boolean;
    readonly isOnlyEntrance: boolean;
    readonly isPlanned: boolean;
    readonly applied: boolean;
    readonly state: "lost";
    readonly since: string;
    readonly confirmation: Confirmation;
    readonly abandoned?: ReadonlyArray<string>;
    readonly archives?: ReadonlyArray<SelectedArchive>;
    readonly awaiting?: ReadonlyArray<Data>;
    readonly contact?: Contact | null;
    readonly entrance?: ClosedEntrance | null;
    readonly fences?: { readonly [key: string]: Fenced };
    readonly mounts?: ReadonlyArray<MountStatus>;
    readonly stage?: string | null;
    readonly successor?: NextServer | null;
    readonly updated?: HostUpdate | null;
    readonly waiting?: Waiting | null;
}

export interface MachineReplaceReplacementOff {
    readonly environment: string;
    readonly machine: string;
    readonly requiresAction: boolean;
    readonly missesController: boolean;
    readonly isOnlyEntrance: boolean;
    readonly isPlanned: boolean;
    readonly applied: boolean;
    readonly state: "off";
    readonly since: string;
    readonly abandoned?: ReadonlyArray<string>;
    readonly archives?: ReadonlyArray<SelectedArchive>;
    readonly awaiting?: ReadonlyArray<Data>;
    readonly contact?: Contact | null;
    readonly entrance?: ClosedEntrance | null;
    readonly fences?: { readonly [key: string]: Fenced };
    readonly mounts?: ReadonlyArray<MountStatus>;
    readonly stage?: string | null;
    readonly successor?: NextServer | null;
    readonly updated?: HostUpdate | null;
    readonly waiting?: Waiting | null;
}

export interface MachineReplaceReplacementOrdered {
    readonly environment: string;
    readonly machine: string;
    readonly requiresAction: boolean;
    readonly missesController: boolean;
    readonly isOnlyEntrance: boolean;
    readonly isPlanned: boolean;
    readonly applied: boolean;
    readonly state: "ordered";
    readonly since: string;
    readonly abandoned?: ReadonlyArray<string>;
    readonly archives?: ReadonlyArray<SelectedArchive>;
    readonly awaiting?: ReadonlyArray<Data>;
    readonly contact?: Contact | null;
    readonly entrance?: ClosedEntrance | null;
    readonly fences?: { readonly [key: string]: Fenced };
    readonly mounts?: ReadonlyArray<MountStatus>;
    readonly stage?: string | null;
    readonly successor?: NextServer | null;
    readonly updated?: HostUpdate | null;
    readonly waiting?: Waiting | null;
}

export interface MachineReport {
    readonly environment: string;
    readonly machines: { readonly [key: string]: MachineStatus };
}

export interface MachineReturnInput {
    readonly environment: string;
    readonly machine: string;
}

export interface MachineSample {
    readonly host: CollectionReading;
    readonly readings: ReadonlyArray<CollectionReading>;
}

export interface MachineService {
    readonly image: string;
    readonly created?: string | null;
    readonly disk?: DiskSpace | null;
    readonly extensions?: { readonly [key: string]: ReadonlyArray<ExtensionChange> } | null;
    readonly outdatedCollations?: { readonly [key: string]: string };
    readonly outdatedIndexes?: { readonly [key: string]: OutdatedIndexes };
    readonly parameters?: SettingChanges | null;
    readonly pull?: boolean | null;
    readonly runningImage?: string | null;
    readonly unresolvedMaintenance?: { readonly [key: string]: ReadonlyArray<string> };
    readonly volume?: string | null;
}

export type MachineStatus = MachineStatusCordoned | MachineStatusLost | MachineStatusOrdered | MachineStatusOff | MachineStatusAbsent | MachineStatusActive;

export interface MachineStatusAbsent {
    readonly requiresAction: boolean;
    readonly missesController: boolean;
    readonly state: "absent";
    readonly awaiting?: ReadonlyArray<Data>;
    readonly contact?: Contact | null;
    readonly entrance?: ClosedEntrance | null;
    readonly fences?: { readonly [key: string]: Fenced };
    readonly mounts?: ReadonlyArray<MountStatus>;
    readonly stage?: string | null;
    readonly successor?: NextServer | null;
    readonly updated?: HostUpdate | null;
    readonly waiting?: Waiting | null;
}

export interface MachineStatusActive {
    readonly requiresAction: boolean;
    readonly missesController: boolean;
    readonly state: "active";
    readonly awaiting?: ReadonlyArray<Data>;
    readonly contact?: Contact | null;
    readonly entrance?: ClosedEntrance | null;
    readonly fences?: { readonly [key: string]: Fenced };
    readonly mounts?: ReadonlyArray<MountStatus>;
    readonly stage?: string | null;
    readonly successor?: NextServer | null;
    readonly updated?: HostUpdate | null;
    readonly waiting?: Waiting | null;
}

export interface MachineStatusCordoned {
    readonly requiresAction: boolean;
    readonly missesController: boolean;
    readonly state: "cordoned";
    readonly cause: ReplacementCause;
    readonly since: string;
    readonly awaiting?: ReadonlyArray<Data>;
    readonly contact?: Contact | null;
    readonly entrance?: ClosedEntrance | null;
    readonly fences?: { readonly [key: string]: Fenced };
    readonly mounts?: ReadonlyArray<MountStatus>;
    readonly stage?: string | null;
    readonly successor?: NextServer | null;
    readonly updated?: HostUpdate | null;
    readonly waiting?: Waiting | null;
}

export interface MachineStatusInput {
    readonly environment: string;
}

export interface MachineStatusLost {
    readonly requiresAction: boolean;
    readonly missesController: boolean;
    readonly state: "lost";
    readonly since: string;
    readonly confirmation: Confirmation;
    readonly awaiting?: ReadonlyArray<Data>;
    readonly contact?: Contact | null;
    readonly entrance?: ClosedEntrance | null;
    readonly fences?: { readonly [key: string]: Fenced };
    readonly mounts?: ReadonlyArray<MountStatus>;
    readonly stage?: string | null;
    readonly successor?: NextServer | null;
    readonly updated?: HostUpdate | null;
    readonly waiting?: Waiting | null;
}

export interface MachineStatusOff {
    readonly requiresAction: boolean;
    readonly missesController: boolean;
    readonly state: "off";
    readonly since: string;
    readonly awaiting?: ReadonlyArray<Data>;
    readonly contact?: Contact | null;
    readonly entrance?: ClosedEntrance | null;
    readonly fences?: { readonly [key: string]: Fenced };
    readonly mounts?: ReadonlyArray<MountStatus>;
    readonly stage?: string | null;
    readonly successor?: NextServer | null;
    readonly updated?: HostUpdate | null;
    readonly waiting?: Waiting | null;
}

export interface MachineStatusOrdered {
    readonly requiresAction: boolean;
    readonly missesController: boolean;
    readonly state: "ordered";
    readonly since: string;
    readonly awaiting?: ReadonlyArray<Data>;
    readonly contact?: Contact | null;
    readonly entrance?: ClosedEntrance | null;
    readonly fences?: { readonly [key: string]: Fenced };
    readonly mounts?: ReadonlyArray<MountStatus>;
    readonly stage?: string | null;
    readonly successor?: NextServer | null;
    readonly updated?: HostUpdate | null;
    readonly waiting?: Waiting | null;
}

export interface MachineSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<SurveyedMachine>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export interface MaintainInput {
    readonly environment: string;
}

export interface MaintenanceReport {
    readonly environment: string;
    readonly window: Window | null;
    readonly hosts: { readonly [key: string]: HostUpdate };
    readonly pending: string | null;
    readonly deferred: { readonly [key: string]: string };
}

export type Manager = "launchd" | "systemd" | (string & Record<never, never>);

export interface MeasureInterval {
    readonly low: number;
    readonly high: number;
}

export interface Measurements {
    readonly time: string;
    readonly cpu: { readonly [key: string]: JsonValue };
    readonly cores: Cores | null;
    readonly online_cpus: number | null;
    readonly throttling: { readonly [key: string]: number | bigint | null } | null;
    readonly memory_bytes: number | bigint | null;
    readonly working_set_bytes: number | bigint | null;
    readonly rss_bytes: number | bigint | null;
    readonly memory_limit_hits: number | bigint | null;
    readonly minor_faults: number | bigint | null;
    readonly major_faults: number | bigint | null;
    readonly tasks: number | bigint | null;
    readonly networks: { readonly [key: string]: { readonly [key: string]: number | bigint | null } } | null;
    readonly disk_bytes: ReadonlyArray<{ readonly [key: string]: JsonValue }> | null;
}

export type MemberCopies = MemberCopiesNumbered | MemberCopiesCounted;

export interface MemberCopiesCounted {
    readonly counted: MemberCopiesCountedFields;
}

export interface MemberCopiesCountedFields {
    readonly wanted: number | bigint;
    readonly ready: number | bigint;
    readonly until: string | null;
}

export interface MemberCopiesNumbered {
    readonly numbered: number | bigint;
}

export interface MemberDuty {
    readonly settings: string;
    readonly engine: string;
}

export interface MemberLink {
    readonly from: string;
    readonly relation: Relation;
    readonly to: string;
}

export type MemberReason = MemberLink | MemberReasonName;

export type MemberReasonName = "chosen" | "absent" | "retained" | (string & Record<never, never>);

export type MemberRole = "included" | "required" | "affected" | (string & Record<never, never>);

export type MemberService = MemberServiceStarting | MemberServiceLeaving | MemberServiceServing | MemberServiceStopped;

export interface MemberServiceLeaving {
    readonly state: "leaving";
    readonly until: string;
}

export interface MemberServiceServing {
    readonly state: "serving";
}

export interface MemberServiceStarting {
    readonly state: "starting";
    readonly until: string;
}

export interface MemberServiceStopped {
    readonly state: "stopped";
}

export interface MemberStatus {
    readonly votes: boolean;
    readonly release?: string | null;
}

export interface Memory {
    readonly totalBytes: number | bigint;
    readonly availableBytes: number | bigint | null;
    readonly swap?: Swap | null;
}

/** Encrypted network that connects the machines of an environment across suppliers. */
export type Mesh = MeshTailscaleTailnet | MeshNetbirdNetwork | MeshWireguardNetwork;

/** NetBird network, hosted or on your own server. */
export interface MeshNetbirdNetwork {
    readonly "netbird.network": MeshNetbirdNetworkFields;
}

export interface MeshNetbirdNetworkFields {
    /** Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract. */
    readonly endpoint: string;
    readonly credential?: string | null;
    /** Names of the groups that machines join. Policies of the network admit these groups. */
    readonly groups?: ReadonlyArray<string>;
}

/** Tailscale network, reached with the account that owns it. */
export interface MeshTailscaleTailnet {
    readonly "tailscale.tailnet": MeshTailscaleTailnetFields;
}

export interface MeshTailscaleTailnetFields {
    readonly tailnet: string;
    readonly credential?: string | null;
    /** Tags with which machines join. The policy file of the tailnet has to name an owner for each. Without a tag, a machine belongs to the user of the credential, and its login expires. */
    readonly tags?: ReadonlyArray<string>;
}

/** WireGuard network between the machines themselves, without an account. Each machine makes its private key and keeps it. */
export interface MeshWireguardNetwork {
    readonly "wireguard.network": MeshWireguardNetworkFields;
}

export interface MeshWireguardNetworkFields {
    /** UDP port at which machines reach each other. `apply` opens it in the networks it creates, and on machines with `upkeep.firewall` for the others alone. (default: 51820) */
    readonly port: number;
    /** Largest packet inside the network in bytes. The default passes every usual path. State `1420` where all machines reach each other with packets of 1500 bytes, and up to `8921` in a network with jumbo frames. (default: 1280) */
    readonly mtu: number;
    /** Private IPv4 range that numbers the machines, such as `10.77.0.0/24`. By default, the engine picks one that no machine and no declared network uses, and keeps it. */
    readonly range?: string | null;
    /** Machine that forwards between two others when neither has an address that the other reaches. It can read what it forwards. */
    readonly relay?: string | null;
}

/** JSON Schema of a message, as `schemars`, Pydantic, Zod or `JsonSchemaExporter` writes it. Draft 2020-12, with every `$ref` inside the schema itself. */
export type Message = boolean | { readonly [key: string]: JsonValue };

export type MessageBinding = MessageBindingQueue | MessageBindingStream | MessageBindingForwarded;

export interface MessageBindingForwarded {
    readonly name: string;
    readonly native: string;
    readonly forwarded: string;
}

export interface MessageBindingQueue {
    readonly name: string;
    readonly native: string;
    readonly queue: MessageBindingQueueFields;
}

export interface MessageBindingQueueFields {
    readonly retention: string;
    readonly senders: { readonly [key: string]: DirectSender };
}

export interface MessageBindingStream {
    readonly name: string;
    readonly native: string;
    readonly stream: MessageBindingStreamFields;
}

export interface MessageBindingStreamFields {
    readonly retention: string;
    readonly partition: number | null;
    readonly size: string | null;
}

export interface MetricsCollection {
    readonly namespace: string;
    readonly environment: string;
    readonly machines: { readonly [key: string]: MachineSample };
    readonly prometheus: ReadonlyArray<CollectionReading>;
}

export interface MetricsInput {
    readonly environment?: string;
    readonly history?: string | null;
    /** (default: false) */
    readonly otlp?: boolean;
    /** (default: false) */
    readonly retain?: boolean;
}

export type MissedTimes = "newest" | "all" | "skip" | (string & Record<never, never>);

export type MissingArchive = "destination" | "schedule" | (string & Record<never, never>);

/** Unattended alert policy and placement. */
export interface Monitoring {
    /** Default rules to disable. A metric alert can also replace a default rule by name. (default: []) */
    readonly disabled: ReadonlyArray<DefaultAlert>;
    /** Ping an external uptime receiver after a successful evaluation. */
    readonly heartbeat?: Heartbeat | null;
    /** Time to keep recovered alerts and their evidence. Omit for 90 days. */
    readonly keep?: string | null;
    /** Machine that probes routes and objectives from outside their entrances. Omit to use the first shared store that is no entrance and answers, or the first other machine in name order. */
    readonly probeFrom?: string | null;
    /** Restore scheduled copies into disposable instances, and with `continuous` replay each PostgreSQL server to its newest instant beside it. Reports stale rehearsals. */
    readonly rehearsals?: Rehearsals | null;
}

export interface MountPoint {
    readonly replica: Replica;
    readonly path: string;
}

export interface MountStatus {
    readonly filesystem: string;
    readonly server: string;
    readonly encryption: string;
    readonly isMounted: boolean;
    readonly address?: string | null;
}

export interface Move {
    readonly to: string;
    readonly since: string;
    readonly beside: NamedVolume;
    readonly stage: VolumeMoveStage;
}

export type MoveStage = "reserved" | "closing" | "frozen" | "copied" | (string & Record<never, never>);

export interface NamedVolume {
    readonly volume: string;
    readonly place: VolumePlace;
    readonly archive?: string | null;
    readonly on?: ReadonlyArray<string>;
}

/** Gateway through which machines without a public address reach the internet. */
export interface Nat {
    /** Allocated, unassigned public IPv4 addresses of the provider account. DigitalOcean takes one, Azure up to 16. Omit to let the provider choose. (default: []) */
    readonly addresses: ReadonlyArray<string>;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Size of a DigitalOcean gateway, required for a new one. The other providers sell no sizes. */
    readonly size?: number | bigint | null;
    /** Range of another subnet that holds the AWS gateway and has its own way to the internet. State it for a subnet in a constrained Availability Zone, where AWS supports no gateway. */
    readonly uplink?: string | null;
}

export interface NatGateway {
    /** (default: "intact") */
    readonly integrity: Integrity;
    readonly size: number | bigint | null;
    readonly placements: ReadonlyArray<Placement>;
    readonly uplink: string | null;
    readonly addresses: ReadonlyArray<string>;
    readonly timeouts: TimeoutSeconds;
}

export interface NativeScope {
    readonly provider: string;
    readonly location: Location;
}

export type Need = NeedUntil | NeedHeld | NeedReserved | NeedReleased | NeedName;

export interface NeedHeld {
    readonly held: Hold;
}

export type NeedName = "recent" | "requested" | "proven" | (string & Record<never, never>);

export interface NeedReleased {
    readonly released: NeedReleasedFields;
}

export interface NeedReleasedFields {
    readonly request: string;
}

export interface NeedReserved {
    readonly reserved: NeedReservedFields;
}

export interface NeedReservedFields {
    readonly request: string;
}

export interface NeedUntil {
    readonly until: string;
}

/** Smallest and largest compute of a Neon server. */
export interface NeonAutoscaling {
    readonly min: number;
    readonly max: number;
}

/** PostgreSQL in a Neon project of its own. Its compute follows the load and suspends while nobody uses it. New servers run PostgreSQL 18 unless the instance states `major`, take queues and streams from PostgreSQL 19, and require databases without schema files. A database with queues or streams keeps its compute running. */
export interface NeonPostgres {
    /** The Neon region ID, such as `aws-eu-central-1`. */
    readonly region: string;
    /** Range of compute units that the server scales within. Equal limits keep one size. */
    readonly size: NeonAutoscaling;
    /** Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. An empty list admits those machines alone. Requires a Neon plan with IP Allow. Omit to accept every address, with the password and TLS as protection. */
    readonly admits?: ReadonlyArray<Admission> | null;
    /** Credential variable prefix for Neon. */
    readonly credential?: string | null;
    /** Neon organization ID. Omit it when the API key reaches exactly one organization. */
    readonly organization?: string | null;
    /** Time without use after which compute suspends, or `never`. The next connection starts it again. Omit to leave the setting of the server as it is, which for a new one is the default of your Neon plan. */
    readonly suspendTimeout?: NeonSuspendTimeout | null;
}

/** Time such as `5m`, or `never` for compute that always runs. */
export type NeonSuspendTimeout = "never" | (string & Record<never, never>);

export interface NetworkInterface {
    readonly id: string;
    readonly primary: boolean;
}

/** Cloud provider, account, and location of the private network. */
export type NetworkProvider = NetworkProviderAwsVpc | NetworkProviderAzureVirtualNetwork | NetworkProviderDigitaloceanVpc | NetworkProviderGoogleVpc;

/** Amazon VPC in one region. */
export interface NetworkProviderAwsVpc {
    readonly "aws.vpc": NetworkProviderAwsVpcFields;
}

export interface NetworkProviderAwsVpcFields {
    readonly region: string;
    readonly credential?: string | null;
}

/** Azure virtual network in one region of a resource group. */
export interface NetworkProviderAzureVirtualNetwork {
    readonly "azure.virtualNetwork": NetworkProviderAzureVirtualNetworkFields;
}

export interface NetworkProviderAzureVirtualNetworkFields {
    readonly subscription: string;
    readonly resourceGroup: string;
    readonly region: string;
    readonly credential?: string | null;
}

/** DigitalOcean VPC network in one region. */
export interface NetworkProviderDigitaloceanVpc {
    readonly "digitalocean.vpc": NetworkProviderDigitaloceanVpcFields;
}

export interface NetworkProviderDigitaloceanVpcFields {
    readonly region: string;
    readonly credential?: string | null;
}

/** Google Cloud VPC network of a project. Each of its subnets states a region. */
export interface NetworkProviderGoogleVpc {
    readonly "google.vpc": NetworkProviderGoogleVpcFields;
}

export interface NetworkProviderGoogleVpcFields {
    readonly project: string;
    readonly credential?: string | null;
}

export type NetworkResource = NetworkResourceNetwork | NetworkResourceSubnet | NetworkResourceFirewall | NetworkResourceNatGateway | NetworkResourcePeering | NetworkResourceIpForwarding | NetworkResourceRouteTable;

export interface NetworkResourceFirewall {
    readonly firewall: InternetAccessFirewall;
}

export interface NetworkResourceIpForwarding {
    readonly ipForwarding: IpForwarding;
}

export interface NetworkResourceNatGateway {
    readonly natGateway: NatGateway;
}

export interface NetworkResourceNetwork {
    readonly network: ObservedResourceNetwork;
}

export interface NetworkResourcePeering {
    readonly peering: Peering;
}

export interface NetworkResourceRouteTable {
    readonly routeTable: RouteTable;
}

export interface NetworkResourceSubnet {
    readonly subnet: ObservedResourceSubnet;
}

export interface NetworkSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<SurveyedNetwork>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export type NextHop = NextHopAddress | NextHopInterface | NextHopInternetGateway | NextHopMachine | NextHopNatGateway | NextHopPeering;

export interface NextHopAddress {
    readonly address: string;
}

export interface NextHopInterface {
    readonly interface: string;
}

export interface NextHopInternetGateway {
    readonly internetGateway: string;
}

export interface NextHopMachine {
    readonly machine: string;
}

export interface NextHopNatGateway {
    readonly natGateway: string;
}

export interface NextHopPeering {
    readonly peering: string;
}

export interface NextServer {
    readonly id?: string | null;
}

/** Build settings for a Node package. */
export interface NodePackage {
    /** Path of the project relative to the repository root. */
    readonly path: string;
    /** Cache directories relative to the repository root, preserved between builds. (default: []) */
    readonly cache: ReadonlyArray<string>;
    /** Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`. (default: {}) */
    readonly env: { readonly [key: string]: Expression };
    /** Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable. (default: {}) */
    readonly secrets: { readonly [key: string]: Expression };
    /** Install the dependencies of a pnpm workspace's root too, for a build that runs tools declared there. npm, Yarn and Bun always install them. (default: false) */
    readonly includeWorkspaceRoot: boolean;
    /** Custom build command run after installing dependencies. Replaces the default build command. */
    readonly build?: readonly [string, ...ReadonlyArray<string>] | null;
    /** Builder and runtime base images pinned by digest. The builder provides the project's tools. */
    readonly images?: BuildImages | null;
    /** Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again. */
    readonly inputs?: ReadonlyArray<string> | null;
    /** Debian packages installed in the builder or runtime image. */
    readonly packages?: SystemPackages | null;
}

export type Note = NoteUnplacedCopies | NoteSharedQuorum | NoteClosedPort | NoteUnencryptedPath | NoteResizedMachine | NoteVaryingQuota | NoteDueMove | NoteDatabaseMembers | NoteScheduled | NoteClusterFindings | NoteExternalPolicy | NoteOverlappingRange | NoteUnencryptedImport | NoteWidenedSchema | NoteUndeliveredMessages | NoteSharedArchives | NoteRestartedProgram | NoteOrderedBuilder | NoteUnreadQuota | NoteAwaitedVersion | NoteUnknownSites | NoteAttendedFailover | NoteUnsavedImages | NoteMeshPrerequisites | NoteRelayedTraffic | NoteWiderRules | NoteUnencryptedMount | NoteOpenMountTarget | NoteDelegatedName | NoteUnmanagedName | NoteCertificateRenewals | NoteUnreadTraffic | NoteUnroutedBucket | NoteMissingBucket | NoteUnusedVolume | NoteKeptSchema | NoteWithoutData | NoteAdmission | NoteUnarchived | NoteLeftStore | NoteRevokedGrant | NoteSharedPooler | NoteSharedServer | NoteYieldingUse | NoteReadOnlyTask | NoteLeftOutSeed | NotePartitionsByApply | NoteEmptiedDisk | NoteUnlistedQuota | NoteRemainingBackups | NoteWithoutController | NoteUnreadEntrance | NoteExcludedData | NoteUnreadGrants | NoteClosedSsh | NoteSilentDocker | NoteUnfinishedPlacement | NoteWithoutRetention;

export interface NoteAdmission {
    readonly kind: "admission";
    readonly server: string;
    readonly admission: ServerAdmission;
}

export interface NoteAttendedFailover {
    readonly kind: "attendedFailover";
    readonly server: string;
    readonly machines: ReadonlyArray<string>;
}

export interface NoteAwaitedVersion {
    readonly kind: "awaitedVersion";
    readonly volume: string;
    readonly programs: ReadonlyArray<string>;
}

export interface NoteCertificateRenewals {
    readonly kind: "certificateRenewals";
    readonly certificates: { readonly [key: string]: RenewalWindow };
    readonly isAttended: boolean;
}

export interface NoteClosedPort {
    readonly kind: "closedPort";
    readonly machine: string;
    readonly port: number;
    readonly callers: ReadonlyArray<string>;
    readonly manager: string | null;
}

export interface NoteClosedSsh {
    readonly kind: "closedSsh";
}

export interface NoteClusterFindings {
    readonly kind: "clusterFindings";
    readonly subject: string;
    readonly cluster: string;
    readonly findings: ReadonlyArray<string>;
}

export interface NoteDatabaseMembers {
    readonly kind: "databaseMembers";
    readonly server: string;
    readonly members: ReadonlyArray<DatabaseMember>;
    readonly synchronous: number;
}

export interface NoteDelegatedName {
    readonly kind: "delegatedName";
    readonly hostname: string;
    readonly records: ReadonlyArray<Alias>;
}

export interface NoteDueMove {
    readonly kind: "dueMove";
    readonly volume: string;
    readonly from: string;
    readonly to: string;
}

export interface NoteEmptiedDisk {
    readonly kind: "emptiedDisk";
    readonly machine: string;
}

export interface NoteExcludedData {
    readonly kind: "excludedData";
    readonly data: Exclusion;
}

export interface NoteExternalPolicy {
    readonly kind: "externalPolicy";
    readonly mesh: string;
    readonly link: string | null;
    readonly additions: string;
}

export interface NoteKeptSchema {
    readonly kind: "keptSchema";
    readonly database: string;
    readonly fields: ReadonlyArray<string>;
}

export interface NoteLeftOutSeed {
    readonly kind: "leftOutSeed";
    readonly task: string;
    readonly endpoint: string;
}

export interface NoteLeftStore {
    readonly kind: "leftStore";
    readonly store: string;
    readonly prefix: string;
}

export interface NoteMeshPrerequisites {
    readonly kind: "meshPrerequisites";
    readonly mesh: string;
    readonly needs: ReadonlyArray<string>;
}

export interface NoteMissingBucket {
    readonly kind: "missingBucket";
    readonly bucket: string;
    readonly name: string;
}

export interface NoteOpenMountTarget {
    readonly kind: "openMountTarget";
    readonly target: string;
    readonly network: string;
}

export interface NoteOrderedBuilder {
    readonly kind: "orderedBuilder";
    readonly pool: string;
    readonly apps: ReadonlyArray<string>;
}

export interface NoteOverlappingRange {
    readonly kind: "overlappingRange";
    readonly mesh: string;
    readonly cluster: string;
    readonly range: string;
}

export interface NotePartitionsByApply {
    readonly kind: "partitionsByApply";
    readonly endpoint: string;
    readonly tables: ReadonlyArray<string>;
}

export interface NoteReadOnlyTask {
    readonly kind: "readOnlyTask";
    readonly task: string;
    readonly endpoint: string;
}

export interface NoteRelayedTraffic {
    readonly kind: "relayedTraffic";
    readonly relay: string;
    readonly pairs: ReadonlyArray<readonly [string, ...ReadonlyArray<string>]>;
}

export interface NoteRemainingBackups {
    readonly kind: "remainingBackups";
    readonly filesystem: string;
}

export interface NoteResizedMachine {
    readonly kind: "resizedMachine";
    readonly machine: string;
    readonly follows: string | null;
    readonly alone: ReadonlyArray<string>;
}

export interface NoteRestartedProgram {
    readonly kind: "restartedProgram";
    readonly machine: string;
    readonly restart: string;
}

export interface NoteRevokedGrant {
    readonly kind: "revokedGrant";
    readonly object: string;
    readonly consumers: ReadonlyArray<string>;
}

export interface NoteScheduled {
    readonly kind: "scheduled";
    readonly process: string;
    readonly cluster: string;
    readonly guarantees: ReadonlyArray<Guarantee>;
}

export interface NoteSharedArchives {
    readonly kind: "sharedArchives";
    readonly machine: string;
    readonly domain: string;
    readonly data: ReadonlyArray<string>;
}

export interface NoteSharedPooler {
    readonly kind: "sharedPooler";
    readonly database: string;
    readonly consumers: ReadonlyArray<string>;
}

export interface NoteSharedQuorum {
    readonly kind: "sharedQuorum";
    readonly cluster: string;
    readonly domain: string;
    readonly servers: number | bigint;
    readonly of: number | bigint;
}

export interface NoteSharedServer {
    readonly kind: "sharedServer";
    readonly server: string;
    readonly environments: ReadonlyArray<string>;
}

export interface NoteSilentDocker {
    readonly kind: "silentDocker";
}

export interface NoteUnarchived {
    readonly kind: "unarchived";
    readonly data: Selector;
    readonly archive: MissingArchive;
}

export interface NoteUndeliveredMessages {
    readonly kind: "undeliveredMessages";
    readonly sender: Database;
    readonly receiver: Database;
    readonly reason: string;
}

export interface NoteUnencryptedImport {
    readonly kind: "unencryptedImport";
    readonly from: string;
    readonly contract: string;
    readonly remedy: Remedy;
}

export interface NoteUnencryptedMount {
    readonly kind: "unencryptedMount";
    readonly filesystem: string;
    readonly machines: ReadonlyArray<string>;
}

export interface NoteUnencryptedPath {
    readonly kind: "unencryptedPath";
    readonly from: string;
    readonly to: string;
    readonly servers: ReadonlyArray<string>;
    readonly remedy: Remedy;
}

export interface NoteUnfinishedPlacement {
    readonly kind: "unfinishedPlacement";
}

export interface NoteUnknownSites {
    readonly kind: "unknownSites";
    readonly machines: ReadonlyArray<string>;
    readonly workloads: ReadonlyArray<string>;
}

export interface NoteUnlistedQuota {
    readonly kind: "unlistedQuota";
    readonly order: string;
}

export interface NoteUnmanagedName {
    readonly kind: "unmanagedName";
    readonly hostname: string;
    readonly addresses: ReadonlyArray<string>;
}

export interface NoteUnplacedCopies {
    readonly kind: "unplacedCopies";
    readonly process: string;
    readonly placed: number | bigint;
    readonly desired: number | bigint;
    readonly limits: ReadonlyArray<string>;
}

export interface NoteUnreadEntrance {
    readonly kind: "unreadEntrance";
    readonly entrance: string;
}

export interface NoteUnreadGrants {
    readonly kind: "unreadGrants";
    readonly reason: string;
}

export interface NoteUnreadQuota {
    readonly kind: "unreadQuota";
    readonly order: string;
    readonly reason: string;
}

export interface NoteUnreadTraffic {
    readonly kind: "unreadTraffic";
    readonly app: string;
    readonly reason: string;
}

export interface NoteUnroutedBucket {
    readonly kind: "unroutedBucket";
    readonly bucket: string;
    readonly machine: string;
}

export interface NoteUnsavedImages {
    readonly kind: "unsavedImages";
    readonly machine: string;
    readonly apps: ReadonlyArray<string>;
}

export interface NoteUnusedVolume {
    readonly kind: "unusedVolume";
    readonly name: string;
    readonly content: string;
}

export interface NoteVaryingQuota {
    readonly kind: "varyingQuota";
    readonly scope: string;
    readonly name: string;
    readonly remaining: number | bigint;
}

export interface NoteWidenedSchema {
    readonly kind: "widenedSchema";
    readonly app: string;
    readonly database: string;
    readonly objects: ReadonlyArray<string>;
}

export interface NoteWiderRules {
    readonly kind: "widerRules";
    readonly mesh: string;
    readonly rules: ReadonlyArray<string>;
}

export interface NoteWithoutController {
    readonly kind: "withoutController";
    readonly work: ReadonlyArray<Unattended>;
}

export interface NoteWithoutData {
    readonly kind: "withoutData";
    readonly owner: string;
    readonly environment: string;
}

export interface NoteWithoutRetention {
    readonly kind: "withoutRetention";
}

export interface NoteYieldingUse {
    readonly kind: "yieldingUse";
    readonly object: string;
    readonly users: ReadonlyArray<string>;
}

export interface Notice {
    readonly severity: Severity;
    readonly evidence: JsonValue;
}

export interface ObjectDifference {
    readonly object: string;
    readonly archive: JsonValue;
    readonly current: JsonValue;
}

export interface ObjectLockSettings {
    readonly enabled: boolean;
    readonly mode: string | null;
    readonly days: number | null;
    readonly years: number | null;
    readonly eventHoldDays: number | null;
    readonly eventHoldYears: number | null;
}

export type ObjectProperty = "contentType" | "contentEncoding" | "contentDisposition" | "contentLanguage" | "cacheControl" | "expires" | "websiteRedirect" | "userMetadata" | "tags" | "versionId" | "lastModified" | "retention" | "legalHold" | "eventHold" | (string & Record<never, never>);

export interface ObjectReference {
    readonly kind: string;
    readonly identity: InventoryObjectIdentity;
    readonly account?: string | null;
    readonly owner?: string | null;
    readonly scope?: NativeScope | null;
}

/** Regional hosted object storage configuration for app buckets. */
export interface ObjectStorage {
    /** Provider region for the bucket. */
    readonly region: string;
    /** Credential variable prefix for the provider account. */
    readonly credential?: string | null;
}

/** Share of answers that has to be good, with error budget thresholds. */
export interface Objective {
    readonly name: string;
    /** Answers it counts: those of a probe, or those to the requests of visitors. */
    readonly of: Indicator;
    /** Expected fraction of good answers over the window, such as 0.999. */
    readonly target: number;
    readonly window: string;
    /** (default: []) */
    readonly alerts: ReadonlyArray<ObjectiveBurnRate>;
}

export interface ObjectiveBurnRate {
    readonly name: string;
    /** Fraction of the objective's error budget that can be used in both windows. */
    readonly budget: number;
    readonly short: string;
    readonly long: string;
    /** (default: "warning") */
    readonly severity: Severity;
}

export interface ObjectiveReport {
    readonly probe: ProbeIdentity;
    readonly objective: ServiceLevelObjective;
    readonly through: string;
    readonly measured: ObjectiveReportAvailability;
    readonly availability: number | null;
    readonly state: AlertState;
    readonly budget_consumed: number;
    readonly outages: ReadonlyArray<Outage>;
    readonly alerts: ReadonlyArray<BurnRateState>;
}

export interface ObjectiveReportAvailability {
    readonly available: number | bigint;
    readonly failed: number | bigint;
    readonly unobserved: number | bigint;
}

/** An OTLP receiver and observation history that the team can query. */
export interface ObservationStore {
    /** Machine that serves the shared observation history. */
    readonly on: string;
    /** IP address and port the receiver listens on, such as `10.20.0.4:4318` or `[::]:4318`. */
    readonly listen: string;
    /** Receiver base URL reachable from the collecting machines, app containers and team clients. */
    readonly endpoint: string;
}

export interface ObservedAssetDetails {
    readonly identity: InventoryObjectIdentity;
    /** (default: {}) */
    readonly location: Location;
    readonly condition: ObservedAssetDetailsCondition;
    readonly observed: AssetDetails;
    readonly name?: string | null;
    readonly owner?: string | null;
    readonly revision?: string | null;
}

export interface ObservedAssetDetailsAddress {
    readonly ip: string | null;
    readonly attached: ReadonlyArray<DiskAttachment>;
    readonly replaces?: string | null;
}

export type ObservedAssetDetailsCondition = ObservedAssetDetailsConditionFailed | ObservedAssetDetailsConditionName;

export interface ObservedAssetDetailsConditionFailed {
    readonly failed: string;
}

export type ObservedAssetDetailsConditionName = "ready" | "pending" | "leaving" | (string & Record<never, never>);

export interface ObservedAssetDetailsDisk {
    readonly bytes: number | bigint | null;
    readonly attached: ReadonlyArray<DiskAttachment>;
    readonly default_interface?: string | null;
    readonly kind?: ObservedAssetDetailsDiskDiskKind | null;
}

export interface ObservedAssetDetailsDiskDiskKind {
    readonly name: string;
    readonly iops?: number | null;
    readonly throughput?: number | null;
}

export interface ObservedAssetDetailsImage {
    readonly architecture: string | null;
    readonly minimum_disk_bytes: number | bigint | null;
    readonly created_at: string | null;
}

export interface ObservedAssetDetailsSnapshot {
    readonly bytes: number | bigint | null;
    readonly source: string | null;
    readonly created_at: string | null;
    readonly kind?: string | null;
}

export interface ObservedContainer {
    readonly status: string | null;
    readonly health: string | null;
    readonly exitCode: number | bigint | null;
    readonly ports: { readonly [key: string]: ReadonlyArray<string> };
}

export interface ObservedMachine {
    readonly identity: InventoryObjectIdentity;
    /** (default: {}) */
    readonly location: Location;
    readonly condition: ObservedAssetDetailsCondition;
    readonly observed: Machine;
    readonly name?: string | null;
    readonly owner?: string | null;
    readonly revision?: string | null;
}

export interface ObservedResource {
    readonly identity: InventoryObjectIdentity;
    /** (default: {}) */
    readonly location: Location;
    readonly condition: ObservedAssetDetailsCondition;
    readonly observed: NetworkResource;
    readonly name?: string | null;
    readonly owner?: string | null;
    readonly revision?: string | null;
}

export interface ObservedResourceNetwork {
    readonly prefixes: ReadonlyArray<string>;
    readonly account: string | null;
    readonly region: string | null;
    /** (default: false) */
    readonly default: boolean;
}

export interface ObservedResourceSubnet {
    readonly network: string;
    readonly prefixes: ReadonlyArray<string>;
    readonly ipv6: ObservedResourceSubnetIpv6Access | null;
    readonly location: string | null;
    readonly default: boolean;
}

export type ObservedResourceSubnetIpv6Access = "internal" | "external" | (string & Record<never, never>);

export interface ObservedServer {
    readonly identity: InventoryObjectIdentity;
    /** (default: {}) */
    readonly location: Location;
    readonly condition: ObservedAssetDetailsCondition;
    readonly observed: Server;
    readonly name?: string | null;
    readonly owner?: string | null;
    readonly revision?: string | null;
}

export interface ObservedZone {
    readonly identity: InventoryObjectIdentity;
    /** (default: {}) */
    readonly location: Location;
    readonly condition: ObservedAssetDetailsCondition;
    readonly observed: PlanZone;
    readonly name?: string | null;
    readonly owner?: string | null;
    readonly revision?: string | null;
}

export interface Occurrence {
    readonly occurrence: string;
    readonly alert: AlertIdentity;
    readonly severity: Severity;
    readonly state: AlertState;
    readonly opened: string;
    readonly through: string;
    readonly acknowledged: string | null;
    readonly evidence: JsonValue;
    readonly recipients: { readonly [key: string]: Recipient };
}

export interface Offer {
    readonly engine: OfferEngine;
    readonly versions: ReadonlyArray<string> | null;
    readonly zones: ReadonlyArray<string>;
    readonly storage: ReadonlyArray<string>;
    readonly highAvailability: boolean | null;
    readonly replicas: boolean | null;
    readonly memoryBytes: number | bigint | null;
    readonly vcpus: number | null;
    /** Prices of the parts, which add up. */
    readonly prices: ReadonlyArray<Price>;
    readonly defaultMajor?: number | null;
    readonly extensions?: ReadonlyArray<string> | null;
    readonly notes?: ReadonlyArray<string>;
    /** Parts without a price: those no list states, and those of a list that could not be read. */
    readonly priceGaps?: ReadonlyArray<OfferingGap>;
    readonly restrictions?: ReadonlyArray<Restriction>;
}

export type OfferEngine = "postgres" | "valkey" | (string & Record<never, never>);

export interface Offering {
    readonly provider: Provider;
    readonly name: string;
    readonly storage: Storage | null;
    readonly locations: ReadonlyArray<OfferingPlace>;
    /** Prices of the parts, which add up. */
    readonly prices: ReadonlyArray<Price>;
    readonly architectures?: ReadonlyArray<string>;
    readonly freeTierEligible?: boolean | null;
    readonly gpus?: number | null;
    readonly hardwareWarning?: string | null;
    readonly hostResources?: HostResources | null;
    /** Limits that the provider does not publish, and quotas and reservations that could not be read. */
    readonly limitGaps?: ReadonlyArray<OfferingGap>;
    readonly memoryBytes?: number | bigint | null;
    readonly notes?: ReadonlyArray<string>;
    /** Parts without a price: those no list states, and those of a list that could not be read. */
    readonly priceGaps?: ReadonlyArray<OfferingGap>;
    readonly quotas?: ReadonlyArray<Quota>;
    readonly reservations?: ReadonlyArray<Reservation>;
    readonly vcpus?: number | null;
}

export type OfferingGap = OfferingGapOmitted | OfferingGapUnread;

/** What nobody states, so asking again changes nothing. */
export interface OfferingGapOmitted {
    readonly omitted: string;
}

/** What could not be read this time. */
export interface OfferingGapUnread {
    readonly unread: string;
}

export interface OfferingPlace {
    readonly availability: PlaceAvailability;
    /** Country of a data center. */
    readonly country?: string | null;
    readonly region?: string | null;
    readonly zone?: string | null;
}

export interface Oldest {
    readonly transaction: OldestSession | null;
    readonly statement: OldestSession | null;
}

export interface OldestSession {
    readonly pid: number;
    readonly database: string | null;
    readonly role: string | null;
    readonly application: string | null;
    readonly status: BackendStatus | null;
    readonly transaction_duration: number | null;
    readonly statement_duration: number | null;
}

export type Omitted = OmittedRecords | OmittedBefore;

export interface OmittedBefore {
    readonly kind: "before";
    readonly value: number | bigint;
}

export interface OmittedRecords {
    readonly kind: "records";
    readonly value: number | bigint;
}

/** What a program needs when this file alone changes. */
export type OnChange = "restart" | "reload" | "none" | (string & Record<never, never>);

export interface OpenConnections {
    readonly count: number | bigint;
    readonly at: string;
}

export interface OpenFailover {
    readonly stage: string;
    readonly waiting?: Waiting | null;
}

export interface OpenMove {
    readonly from: Database | null;
    readonly to: Database | null;
    readonly stage: MoveStage;
}

export interface OpenRollout {
    readonly release: string;
    readonly stage?: AppStatusRollout | null;
    readonly waiting?: Waiting | null;
}

export interface OpenWork {
    readonly queue: string;
    readonly group: string | null;
    readonly version: string | null;
    readonly leased: number | bigint;
    readonly suspended: number | bigint;
    readonly waiting: number | bigint;
    readonly next_visible: string | null;
    readonly origins: ReadonlyArray<WorkerOrigin>;
}

export type OperationResult<T> = OperationResultCompleted<T> | OperationResultFailed<T>;

export interface OperationResultCompleted<T> {
    readonly status: "completed";
    readonly result: T;
}

export interface OperationResultFailed<T> {
    readonly status: "failed";
    readonly failure: Failure<T>;
}

export interface OperationRevision {
    readonly etag: string;
    readonly version: string | null;
    readonly modified: readonly [number | bigint, number] | null;
    readonly properties: readonly [number, ...ReadonlyArray<number>];
}

export interface OriginRevision {
    readonly at: string;
    readonly id: string;
}

export interface Original {
    readonly first: string;
    readonly last: string;
    readonly waited: string;
    readonly connected: ReadonlyArray<Connection>;
}

export type OsString = OsStringUnix | OsStringWindows;

export interface OsStringUnix {
    readonly Unix: ReadonlyArray<number>;
}

export interface OsStringWindows {
    readonly Windows: ReadonlyArray<number>;
}

/** OTLP endpoint that receives one signal in place of the collector. */
export interface Otlp {
    /** Exact endpoint for this signal, including its complete path for OTLP over HTTP. */
    readonly endpoint: string;
    /** Transport for this signal. Inherits the collector protocol when omitted. */
    readonly protocol?: OtlpProtocol | null;
}

export type OtlpProtocol = "grpc" | "http/protobuf" | "http/json" | (string & Record<never, never>);

export interface Outage {
    readonly began: string;
    readonly recovered: string | null;
    readonly measured: ObjectiveReportAvailability;
    readonly causes: ReadonlyArray<string>;
}

export interface OutboxStatistics {
    readonly queue: string;
    readonly destination: string | null;
    readonly is_relayed: boolean;
    readonly pending: number | bigint;
    readonly conflicts: number | bigint;
    readonly oldest_pending: string | null;
}

export interface OutdatedIndex {
    readonly name: string;
    readonly extensions: ReadonlyArray<string>;
    readonly bytes: number | bigint;
}

export interface OutdatedIndexes {
    readonly indexes: ReadonlyArray<OutdatedIndex>;
    readonly uncovered: ReadonlyArray<string>;
}

export interface Output {
    /** Object that supplies the value, such as `app:shop/database:db`, `app:shop/process:web` or `machine:web`. */
    readonly from: string;
    /** Field of that object, such as `poolUrl`. */
    readonly field: Property;
}

export interface Outputs {
    readonly values: JsonValue;
}

export type Overlap = "skip" | "queue" | "allow" | (string & Record<never, never>);

/** What differs for one app where it runs. */
export interface Override {
    /** App receiving the overrides. */
    readonly app: string;
    /** Values that replace those of the app's settings under the same keys, each of the same type. (default: {}) */
    readonly settings: { readonly [key: string]: Expression };
    /** Objects this backend does not create, by the app's resource key: one on the server that serves the app, one another environment grants, or an endpoint elsewhere. (default: {}) */
    readonly resources: { readonly [key: string]: Binding };
    /** How a new release takes over from the one that runs. By default all its copies start, get every visitor once they are ready, and the former ones stop. */
    readonly rollout?: OverrideRollout | null;
}

/** How a new version takes over from the one that runs. */
export interface OverrideRollout {
    /** Watch every step, the last one included, before the release goes on. */
    readonly bake?: Bake | null;
    /** Growing parts of the copies, and of the visitors of a routed process, that the new version gets before it gets all, such as `[0.1, 0.5]`. */
    readonly steps?: ReadonlyArray<number>;
    /** Copies that may run beyond the declared number meanwhile, as a share of it. By default every former copy stays until the last step has passed. At 0, one former copy stops before each new one starts. */
    readonly surge?: number | null;
}

export interface Ownership {
    readonly category: ServiceKind;
    readonly engine: OwnershipEngine;
    readonly declared: string | null;
    readonly shares: { readonly [key: string]: string };
    readonly former?: { readonly [key: string]: string };
    readonly readers?: { readonly [key: string]: Reader };
}

export type OwnershipEngine = OwnershipEnginePostgres | OwnershipEngineKeyValue | OwnershipEngineObjectStorage | "reverse-proxy";

export interface OwnershipEngineKeyValue {
    readonly "key-value": DatasetEngine;
}

export interface OwnershipEngineObjectStorage {
    readonly "object-storage": InstanceEngine;
}

export interface OwnershipEnginePostgres {
    readonly postgres: EngineCluster | null;
}

/** Build settings for a project of the repository. */
export interface Package {
    /** Path of the project relative to the repository root. */
    readonly path: string;
    /** Cache directories relative to the repository root, preserved between builds. (default: []) */
    readonly cache: ReadonlyArray<string>;
    /** Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`. (default: {}) */
    readonly env: { readonly [key: string]: Expression };
    /** Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable. (default: {}) */
    readonly secrets: { readonly [key: string]: Expression };
    /** Custom build command run after installing dependencies. Replaces the default build command. */
    readonly build?: readonly [string, ...ReadonlyArray<string>] | null;
    /** Builder and runtime base images pinned by digest. The builder provides the project's tools. */
    readonly images?: BuildImages | null;
    /** Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again. */
    readonly inputs?: ReadonlyArray<string> | null;
    /** Debian packages installed in the builder or runtime image. */
    readonly packages?: SystemPackages | null;
}

export interface PageOfCopyUsage {
    readonly since: string;
    readonly until: string;
    readonly after: number | bigint;
    readonly records: ReadonlyArray<CopyUsage>;
    readonly omitted?: Omitted | null;
}

export interface PageOfErrorGroup {
    readonly since: string;
    readonly until: string;
    readonly after: number | bigint;
    readonly records: ReadonlyArray<ErrorGroup>;
    readonly omitted?: Omitted | null;
}

export interface PageOfQueueStatus {
    readonly since: string;
    readonly until: string;
    readonly after: number | bigint;
    readonly records: ReadonlyArray<QueueStatus>;
    readonly omitted?: Omitted | null;
}

export interface PageOfReleaseStatistics {
    readonly since: string;
    readonly until: string;
    readonly after: number | bigint;
    readonly records: ReadonlyArray<ReleaseStatistics>;
    readonly omitted?: Omitted | null;
}

export interface PageOfRouteStatistics {
    readonly since: string;
    readonly until: string;
    readonly after: number | bigint;
    readonly records: ReadonlyArray<RouteStatistics>;
    readonly omitted?: Omitted | null;
}

export interface PageOfStoredBatch {
    readonly since: string;
    readonly until: string;
    readonly after: number | bigint;
    readonly records: ReadonlyArray<StoredBatch>;
    readonly omitted?: Omitted | null;
}

export interface PageOfStoredSeries {
    readonly since: string;
    readonly until: string;
    readonly after: number | bigint;
    readonly records: ReadonlyArray<StoredSeries>;
    readonly omitted?: Omitted | null;
}

export interface PageOfTrace {
    readonly since: string;
    readonly until: string;
    readonly after: number | bigint;
    readonly records: ReadonlyArray<Trace>;
    readonly omitted?: Omitted | null;
}

export type Partition = PartitionEnvironment | PartitionPreview | PartitionPreviewIndex;

export interface PartitionEnvironment {
    readonly kind: "environment";
    readonly name: string;
}

export interface PartitionPreview {
    readonly kind: "preview";
    readonly name: string;
}

export interface PartitionPreviewIndex {
    readonly kind: "previewIndex";
}

export type Partitioning = PartitioningTime | PartitioningCount;

/** Partitions by a growing number. */
export interface PartitioningCount {
    /** How many numbers one partition covers. */
    readonly every: number | bigint;
    /** How many numbers partitions cover in advance. Defaults to four partitions. */
    readonly ahead?: number | bigint | null;
    /** How far behind the newest rows a partition is dropped with its rows. Omit to keep all of them. */
    readonly keep?: number | bigint | null;
}

/** Partitions by a time, with their bounds in UTC. */
export interface PartitioningTime {
    /** Time that one partition covers, such as `1 day` or `1 month`. */
    readonly every: string;
    /** Time for which partitions exist in advance. Defaults to four partitions, and to two days at least. */
    readonly ahead?: string | null;
    /** Age at which a partition is dropped with its rows. Omit to keep all of them. */
    readonly keep?: string | null;
}

export type Passed = PassedRefused | PassedMember | PassedFewer | PassedCosts | PassedIncomparable | PassedName;

export interface PassedCosts {
    readonly costs: Rate;
}

export interface PassedFewer {
    readonly fewer: PassedFewerFields;
}

export interface PassedFewerFields {
    readonly goal: Goal;
    readonly held: number | bigint;
    readonly kept: number | bigint;
}

export interface PassedIncomparable {
    readonly incomparable: PassedIncomparableFields;
}

export interface PassedIncomparableFields {
    readonly machine: string;
    readonly rate: Rate | null;
}

export interface PassedMember {
    readonly member: string;
}

export type PassedName = "cordoned" | "equal" | "better" | (string & Record<never, never>);

export interface PassedRefused {
    readonly refused: PlacementConflict;
}

/** Why a step waits for a person. */
export type Pause = PauseInconclusive | PauseIrreversible;

export interface PauseInconclusive {
    readonly inconclusive: ReadonlyArray<VerdictGap>;
}

export interface PauseIrreversible {
    readonly irreversible: PauseIrreversibleFields;
}

export interface PauseIrreversibleFields {
    readonly measures: ReadonlyArray<VerdictMeasure>;
    readonly obstacles: ReadonlyArray<string>;
}

export interface Peering {
    readonly network: string;
    readonly remote: string;
    /** (default: "intact") */
    readonly integrity: Integrity;
}

export interface PendingEffect {
    readonly key: string;
    readonly name: string;
    readonly parent: string | null;
    readonly receipt: string | null;
}

export type PendingWork = PendingWorkRun | PendingWorkBackup | PendingWorkCopies;

export interface PendingWorkBackup {
    readonly backup: string;
}

export interface PendingWorkCopies {
    readonly copies: string;
}

export interface PendingWorkRun {
    readonly run: PendingWorkRunFields;
}

export interface PendingWorkRunFields {
    readonly workload: string;
    readonly id: string;
}

export type Permit = "offered" | "withdrawn" | "revoked" | (string & Record<never, never>);

export type PlaceAvailability = "offered" | "unknown" | "unavailable" | (string & Record<never, never>);

/** Number of copies, `each` for one on every eligible machine, or a range that follows the use of the process. */
export type PlaceReplicas = PlaceReplicasAutoscale | "each" | number;

export interface PlaceReplicasAutoscale {
    readonly autoscale: Autoscale;
}

export interface PlacedContainer {
    readonly on: string | null;
    readonly id: string;
    /** Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time. */
    readonly image: string;
    /** Container removal policy. Defaults to `stable`. (default: "stable") */
    readonly lifetime: Lifetime;
    /** Run continuously or create a fresh container on request. (default: "continuous") */
    readonly run: Run;
    /** Readiness and shutdown settings. */
    readonly keep: ApplicationProcessLifecycle;
    /** Rotation policy for Docker's `json-file` logging driver. (default: {"maxFiles":1,"maxSize":"50000000"}) */
    readonly logs: Logs;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Processes, containers and daemons that must be ready before this one starts. An app stands for its only process. */
    readonly after?: ReadonlyArray<string>;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Command arguments replacing the image's default command. The image entry point still runs. */
    readonly command?: readonly [string, ...ReadonlyArray<string>] | null;
    /** CPUs requested and limited for this container. Omit for no limit. */
    readonly cpus?: number | null;
    /** Environment variables passed to the container. */
    readonly env?: { readonly [key: string]: Expression };
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** Files for the container, by absolute path. State the contents alone, or beside an owner and a mode. */
    readonly files?: { readonly [key: string]: PlacedContainerFilesValue };
    /** Refuse a routed replacement that would have to stop the running container before its successor is ready. */
    readonly keepRunning?: boolean;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Memory requested and limited for this container. Omit for no limit. */
    readonly memory?: string | null;
    /** Named volumes by absolute path in the container. */
    readonly mounts?: { readonly [key: string]: string };
    /** Listening port used by routes and readiness. */
    readonly port?: number | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Time an on-demand container may run before it is stopped. */
    readonly timeout?: string | null;
}

export type PlacedContainerFilesValue = ProgramFile | Expression;

export interface PlacedDaemon {
    readonly on: string | null;
    readonly id: string;
    /** Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there. */
    readonly command: readonly [string, ...ReadonlyArray<string>];
    /** Executable source. Defaults to a program already installed on the host. (default: "present") */
    readonly binary: Binary;
    /** Service manager scope. Defaults to the user scope locally and system scope in named environments. */
    readonly scope: DaemonInstanceScope;
    /** Resource limits for the daemon. (default: {}) */
    readonly limits: Limits;
    /** Startup, restart, readiness, liveness and shutdown settings. (default: {"attempts":"unlimited","restart":null,"start":null,"stop":{"within":"10s"}}) */
    readonly keep: PlanDaemonSupervision;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest. */
    readonly after?: ReadonlyArray<string>;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Working directory. Defaults to the engine directory for the service's scope. */
    readonly cwd?: string | null;
    /** Process environment. The default `PATH` is used unless overridden here. */
    readonly env?: { readonly [key: string]: Expression };
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change. */
    readonly files?: { readonly [key: string]: PlacedDaemonFilesValue };
    /** File limits for launchd on macOS. Omit on Linux, where the journal controls retention. */
    readonly logs?: Logs | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Run the command to completion on a calendar instead of running as a continuous service. */
    readonly schedule?: Schedule | null;
    /** Time a scheduled command may run before it is stopped. */
    readonly timeout?: string | null;
    /** Username for a system service. Defaults to `root`. */
    readonly user?: string | null;
}

export type PlacedDaemonFilesValue = ProgramFile | Expression;

export interface Placement {
    readonly network: string;
    readonly subnet: string | null;
    /** (default: false) */
    readonly defaultGateway: boolean;
}

export type PlacementConflict = PlacementConflictUnknown | PlacementConflictStranded | PlacementConflictInvalid | PlacementConflictCount | PlacementConflictUnsuitable | PlacementConflictStored | PlacementConflictApart | PlacementConflictUnreachable | PlacementConflictCapacity | PlacementConflictPort | PlacementConflictTaken | PlacementConflictQuota | PlacementConflictMembers | PlacementConflictSpend | PlacementConflictUnpriced | PlacementConflictConnections | PlacementConflictJoint | PlacementConflictUntried;

export interface PlacementConflictApart {
    readonly apart: PlacementConflictApartFields;
}

export interface PlacementConflictApartFields {
    readonly workload: string;
    readonly cluster: string | null;
    readonly volume: string;
    readonly held: string | null;
}

export interface PlacementConflictCapacity {
    readonly capacity: PlacementConflictCapacityFields;
}

export interface PlacementConflictCapacityFields {
    readonly machine: string;
    readonly resource: ComputeResource;
    readonly needed: { readonly [key: string]: number | bigint };
    readonly held: { readonly [key: string]: number | bigint };
    readonly observed: number | bigint | null;
    readonly others: number | bigint | null;
}

export interface PlacementConflictConnections {
    readonly connections: PlacementConflictConnectionsFields;
}

export interface PlacementConflictConnectionsFields {
    readonly database: string;
    readonly copies: number | bigint;
    readonly most: number | bigint;
}

export interface PlacementConflictCount {
    readonly count: PlacementConflictCountFields;
}

export interface PlacementConflictCountFields {
    readonly workload: string;
    readonly copies: number | bigint;
    readonly assigned: number | bigint;
}

export interface PlacementConflictInvalid {
    readonly invalid: DefinitionRefusal;
}

export interface PlacementConflictJoint {
    readonly joint: readonly [string, ...ReadonlyArray<string>];
}

export interface PlacementConflictMembers {
    readonly members: PlacementConflictMembersFields;
}

export interface PlacementConflictMembersFields {
    readonly pool: string;
    readonly members: number | bigint;
}

export interface PlacementConflictPort {
    readonly port: PlacementConflictPortFields;
}

export interface PlacementConflictPortFields {
    readonly machine: string;
    readonly port: number;
    readonly claims: ReadonlyArray<DefinitionSite>;
}

export interface PlacementConflictQuota {
    readonly quota: PlacementConflictQuotaFields;
}

export interface PlacementConflictQuotaFields {
    readonly scope: string;
    readonly name: string;
    readonly required: number | bigint;
    readonly remaining: number | bigint;
}

export interface PlacementConflictSpend {
    readonly spend: PlacementConflictSpendFields;
}

export interface PlacementConflictSpendFields {
    readonly pool: string;
    readonly members: number | bigint;
}

export interface PlacementConflictStored {
    readonly stored: PlacementConflictStoredFields;
}

export interface PlacementConflictStoredFields {
    readonly workload: string;
    readonly at: string;
    readonly to: string;
}

export interface PlacementConflictStranded {
    readonly stranded: MemberLink;
}

export interface PlacementConflictTaken {
    readonly taken: PlacementConflictTakenFields;
}

export interface PlacementConflictTakenFields {
    readonly machine: string;
    readonly port: number;
    readonly claim: DefinitionSite;
}

export interface PlacementConflictUnknown {
    readonly unknown: string;
}

export interface PlacementConflictUnpriced {
    readonly unpriced: PlacementConflictUnpricedFields;
}

export interface PlacementConflictUnpricedFields {
    readonly pool: string;
    readonly machine: string;
    readonly currency: string;
}

export interface PlacementConflictUnreachable {
    readonly unreachable: PlacementConflictUnreachableFields;
}

export interface PlacementConflictUnreachableFields {
    readonly workload: string;
    readonly machine: string;
    readonly destination: string;
}

export interface PlacementConflictUnsuitable {
    readonly unsuitable: PlacementConflictUnsuitableFields;
}

export interface PlacementConflictUnsuitableFields {
    readonly workload: string;
    readonly machine: string;
    readonly reason: string;
}

export interface PlacementConflictUntried {
    readonly untried: SearchInterruption;
}

export interface Plan {
    readonly backend: string;
    readonly environment: string;
    readonly changes: Graph | null;
    readonly applications: { readonly [key: string]: Application };
    readonly instances: { readonly [key: string]: PlanService };
    readonly containers: ReadonlyArray<PlacedContainer>;
    readonly daemons: ReadonlyArray<PlacedDaemon>;
    readonly basis: string | null;
    readonly ingress: Ingress | null;
    readonly machines: { readonly [key: string]: PlanMachine };
    readonly buckets: ReadonlyArray<BucketEvidence>;
    readonly missing: ReadonlyArray<string>;
    readonly declaredNetworks: ReadonlyArray<Vpc>;
    readonly platforms: { readonly [key: string]: ReadonlyArray<string> };
    readonly zones: ReadonlyArray<ObservedZone>;
    readonly overlay: string | null;
    readonly failures: ReadonlyArray<string>;
    readonly artifacts?: { readonly [key: string]: AppImage };
    readonly assets?: { readonly [key: string]: ObservedAssetDetails | null };
    readonly awaitingRestore?: { readonly [key: string]: { readonly [key: string]: Wait } };
    readonly backup?: EnvironmentBackups;
    readonly backupCoverage?: Coverage;
    readonly choices?: { readonly [key: string]: Choice };
    readonly connectivity?: { readonly [key: string]: PlanNetwork };
    readonly copies?: { readonly [key: string]: CopiedResource };
    readonly drift?: DriftReport | null;
    readonly exec?: { readonly [key: string]: ReadonlyArray<string> };
    readonly exposures?: { readonly [key: string]: Exposure };
    readonly holdings?: ReadonlyArray<Holdings>;
    readonly images?: ReadonlyArray<string>;
    readonly imports?: { readonly [key: string]: ImportReport };
    readonly inputs?: { readonly [key: string]: Inputs };
    readonly managed?: { readonly [key: string]: PlanChange };
    readonly notes?: ReadonlyArray<Note>;
    readonly observed?: { readonly [key: string]: ObservedContainer };
    readonly offers?: { readonly [key: string]: ResourceOffer };
    readonly paths?: ReadonlyArray<PlanCallerPath>;
    readonly renamed?: { readonly [key: string]: string };
    readonly rollouts?: { readonly [key: string]: PlanRollout };
    readonly routes?: ReadonlyArray<Addressed>;
    readonly schemas?: ReadonlyArray<Schema>;
    readonly selection?: { readonly [key: string]: PlanMember };
    readonly undeclared?: { readonly [key: string]: Stays };
    readonly unscheduled?: string | null;
    readonly volumes?: ReadonlyArray<PlanVolume>;
}

export interface PlanCallerPath {
    readonly caller: string;
    readonly server: string;
    readonly from: string;
    readonly route: CallerPathRoute;
    readonly encryption: Encryption;
    readonly to?: string | null;
}

export interface PlanChange {
    readonly configuration: HostedServer;
    readonly object: ObjectReference | null;
    readonly server: ObservedServer | null;
    readonly firewall: ChangeFirewall | null;
    readonly differs: ReadonlyArray<ChangePart>;
    readonly refusal: Refusal | null;
    readonly isUnfinished: boolean;
}

/** Startup, restart, readiness, liveness and shutdown settings for a daemon. */
export interface PlanDaemonSupervision {
    /** Start automatically at login for user daemons and at boot for system daemons. */
    readonly start: Start;
    /** Restart policy after exit. Daemons restart after failure by default. */
    readonly restart: Restart;
    /** Maximum number of start attempts. Unlimited by default. (default: "unlimited") */
    readonly attempts: Attempts;
    /** Shutdown signal and grace period. (default: {"within":"10s"}) */
    readonly stop: LifecycleStop;
    /** How its machine tells that the daemon hangs, and restarts it: a probe that has passed before, or the time after which systemd misses its notification. Ask the program alone, as a probe that asks a database restarts the daemon when the database is down. Local runs do not probe. */
    readonly live?: PlanDaemonSupervisionLiveness | null;
    /** Readiness probe. A daemon is ready at startup by default. */
    readonly ready?: PlanDaemonSupervisionReadiness | null;
    /** How the daemon takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. `notify` needs `ready` to be `notify` as well. */
    readonly reload?: ServiceReload | null;
}

export type PlanDaemonSupervisionLiveness = PlanDaemonSupervisionLivenessNotify | Live;

/** Longest time between two `WATCHDOG=1` messages of the daemon to systemd, which restarts it after a longer silence. */
export interface PlanDaemonSupervisionLivenessNotify {
    readonly notify: string;
}

export type PlanDaemonSupervisionReadiness = "notify" | Ready;

export interface PlanInput {
    /** (default: []) */
    readonly apps?: ReadonlyArray<string>;
    readonly environment?: string;
    readonly out?: string | null;
}

export type PlanInterruption = "none" | "queries" | "connections" | "service" | "unknown" | (string & Record<never, never>);

export interface PlanMachine {
    readonly capacity: string;
    readonly observed: Offering | null;
    readonly host?: HostFacts | null;
    readonly provision?: Provision | null;
    readonly requested?: Demand | null;
    readonly server?: ObservedMachine | null;
    readonly services?: { readonly [key: string]: MachineService };
}

export interface PlanMember {
    readonly role: MemberRole;
    readonly because: ReadonlyArray<MemberReason>;
}

export interface PlanNetwork {
    readonly observed: ReadonlyArray<readonly [ResourceKey, ObservedResource]>;
    readonly changes: ReadonlyArray<readonly [ResourceKey, Action]>;
    readonly guarded?: { readonly [key: string]: ReadonlyArray<string> };
    readonly internetAccess?: InternetAccess | null;
}

export type PlanPhase = "issuing" | "moving" | "retiring" | "complete" | "returning" | "withdrawing" | "withdrawn" | (string & Record<never, never>);

export type PlanRollout = PlanRolloutFirst | PlanRolloutReplacement | PlanRolloutUnchanged;

export interface PlanRolloutFirst {
    readonly kind: "first";
    readonly copies: { readonly [key: string]: number | bigint };
}

export interface PlanRolloutReplacement {
    readonly kind: "replacement";
    readonly steps: ReadonlyArray<Step>;
    readonly bake?: Bake | null;
    readonly conflicts?: { readonly [key: string]: SchemaConflict };
    readonly interrupted?: { readonly [key: string]: ReadonlyArray<Contention> };
}

export interface PlanRolloutUnchanged {
    readonly kind: "unchanged";
}

export interface PlanService {
    readonly name: string;
    readonly category: ServiceKind;
    readonly shares: ReadonlyArray<ServiceShare>;
    readonly hosting: Hosting;
    readonly major: number | null;
    readonly bridge: { readonly [key: string]: string };
    readonly proxy: string | null;
    readonly ready: { readonly [key: string]: Ready };
    readonly roles: { readonly [key: string]: { readonly [key: string]: ReadonlyArray<string> } };
    readonly cpus?: number | null;
    readonly declared?: string | null;
    readonly memory?: string | null;
    readonly settings?: { readonly [key: string]: PlanServiceSettingsValue };
    readonly volume?: string | null;
}

export type PlanServiceSettingsValue = string | number | bigint | boolean;

export interface PlanVolume {
    readonly id: string;
    readonly on?: ReadonlyArray<string>;
    readonly storage?: string | null;
}

export interface PlanZone {
    readonly domain: string;
    readonly provider: Provider | null;
    readonly account: string | null;
    readonly status: string | null;
    readonly visibility: ZoneVisibility | null;
    readonly nameServers: ReadonlyArray<string>;
}

export interface PlannedImage {
    readonly repository: string;
    readonly capture: string;
    readonly image?: string | null;
}

export type PodStatus = PodStatusUnready | PodStatusReady | PodStatusEnding;

export interface PodStatusEnding {
    readonly state: "ending";
    readonly node?: string | null;
}

export interface PodStatusReady {
    readonly state: "ready";
    readonly node?: string | null;
}

export interface PodStatusUnready {
    readonly state: "unready";
    readonly obstacle: string;
    readonly node?: string | null;
}

export type Point = PointBackup | PointTime | "latest";

export interface PointBackup {
    readonly backup: string;
}

export interface PointTime {
    readonly time: string;
}

export interface Pool {
    readonly database: string;
    readonly access: PoolAccess;
    readonly user: string;
    readonly limit: number | bigint | null;
    readonly active_clients: number | bigint;
    readonly waiting_clients: number | bigint;
    readonly active_servers: number | bigint;
    readonly idle_servers: number | bigint;
    readonly starting_servers: number | bigint;
    readonly oldest_wait: TelemetryRetentionDuration;
}

export type PoolAccess = "session" | "transaction" | "reading" | (string & Record<never, never>);

export interface Pooler {
    readonly port: number;
    readonly isReady?: boolean;
}

export interface PoolerSample {
    readonly time: string;
    readonly pools: ReadonlyArray<Pool>;
    readonly paused: ReadonlyArray<string>;
}

export interface Position {
    readonly file: string;
    readonly line: number;
}

/** PostgreSQL database with its own connection settings, schema, and limits. */
export interface Postgres {
    /** PostgreSQL extensions to install. List each extension once, by its name or with one version. (default: []) */
    readonly extensions: ReadonlyArray<Extension>;
    /** Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration. (default: {}) */
    readonly settings: { readonly [key: string]: PostgresSettingsValue };
    /** Limits for this database's use of its PostgreSQL server. (default: {"reservedConnections":1,"unusedSpace":0.5}) */
    readonly limits: PostgresLimits;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** How to make a sanitized copy of this database. State `{}` to copy it unchanged. Omit to keep its rows where they are, so a copy starts with the schema and seeds. */
    readonly copies?: PostgresCopies | null;
    /** How old the data may be that `readUrl` returns, such as `10s`. Standbys at most this far behind the writer then answer, and the writer where there is none. A read can miss a commit from just before it. Omit to read from the writer. */
    readonly maxStaleness?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Folder of named SQL statements relative to the app. Generation describes them in an isolated PostgreSQL database and writes a typed function for each. */
    readonly queries?: string | null;
    /** Desired schema, specified by a SQL folder path or a schema configuration with renames, allowed changes and partitions. */
    readonly structure?: PostgresStructure | null;
}

/** What a sanitized copy of a database, from which a checkout or preview starts, leaves out and changes. */
export interface PostgresCopies {
    /** Tables whose rows stay behind, such as `audit.*`. The copy has them empty. (default: []) */
    readonly omit: ReadonlyArray<string>;
    /** Folder of SQL files relative to the application source. They run in name order in an isolated server before `omit` empties its tables, as an administrator from whom row-level security hides nothing. */
    readonly sanitize?: string | null;
}

/** Limits for the connections and the disk space of one PostgreSQL database. */
export interface PostgresLimits {
    /** Extra direct connections reserved beyond one per app replica. Defaults to one. (default: 1) */
    readonly reservedConnections: number;
    /** Part of a table that may be unused space before maintenance rewrites it, beside its readers and writers. Defaults to 0.5. (default: 0.5) */
    readonly unusedSpace: number;
    /** Part of the free disk for temporary files of queries, divided among the sessions. By default, all databases share half of it. */
    readonly tempFiles?: number | null;
}

export type PostgresSettingsValue = string | number | bigint | boolean;

export interface PostgresStore {
    readonly url: string;
    /** Credential variable prefix for the login's password. */
    readonly credential?: string | null;
}

/** Desired schema, specified by a SQL folder path or a schema configuration with renames, allowed changes and partitions. */
export type PostgresStructure = Structure | string;

export type PowerState = "starting" | "running" | "paused" | "stopping" | "shut-down" | "stopped" | "suspended" | "deleting" | "deleted" | "unknown" | (string & Record<never, never>);

export interface PreparedTransaction {
    readonly name: string;
    readonly database: string;
    readonly duration: number;
}

export interface Pressure {
    readonly some: { readonly [key: string]: number };
    readonly full?: { readonly [key: string]: number } | null;
}

export interface PreviewListInput {
    readonly environment: string;
}

export interface PreviewRemoveInput {
    readonly environment: string;
    readonly preview: string;
}

export interface PreviewRemoveRemoved {
    readonly environment: string;
    readonly preview: string;
    readonly found: boolean;
    readonly pending: boolean;
    readonly outcomes: ReadonlyArray<RetirementOutcome>;
}

export type Price = PriceUsage | PriceMetered | PricePrepaid;

export type PriceMeasure = "gibibyte" | "gigabyte" | (string & Record<never, never>);

/** Charged for what is read, written or sent, whenever that happens. */
export interface PriceMetered {
    readonly product: string;
    readonly charge: "metered";
    readonly currency: string;
    readonly amount: number;
    readonly measure: PriceMeasure;
    /** Other amounts for what goes beyond a quantity. */
    readonly tiers?: ReadonlyArray<TierRate>;
}

export interface PricePrepaid {
    readonly product: string;
    readonly charge: "prepaid";
    readonly currency: string;
    readonly terms: ReadonlyArray<Term>;
}

/** What something costs over time. */
export interface PriceUsage {
    readonly product: string;
    readonly charge: "usage";
    /** Amount in `currency`. */
    readonly amount: number;
    /** Currency in which the supplier states its prices, such as `USD`. */
    readonly currency: string;
    readonly per: RatePeriod;
    /** Size that the rate pays for. Without one, it pays for one piece. */
    readonly measure?: PriceMeasure | null;
    /** Amount for a whole month, where a cap makes it less than the hours add up to. */
    readonly monthly?: number | null;
}

export interface ProbeIdentity {
    readonly namespace: string;
    readonly environment: string;
    readonly name: string;
    readonly location: string;
}

/** Readiness, liveness and shutdown settings for an application process or container. */
export interface ProcessLifecycle {
    /** Shutdown signal and grace period. (default: {"within":"10s"}) */
    readonly stop: LifecycleStop;
    /** Time that open connections, such as WebSockets, may go on after a copy gets no new requests and before it is told to stop. It ends early once none is left. Defaults to the grace period of `stop`. */
    readonly drain?: string | null;
    /** Liveness probe. Its machine restarts the program after failures in a row, once its start is over. A probe that never passed restarts nothing. Ask the program alone. A probe that asks a database restarts the copies when the database is down, and belongs in `ready`. Local runs do not probe. */
    readonly live?: Live | null;
    /** Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs. */
    readonly ready?: Ready | null;
    /** How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. */
    readonly reload?: Reload | null;
}

export type ProcessState = ProcessStateRunning | ExitStatus | "not-loaded";

export interface ProcessStateRunning {
    readonly running: ProcessStateRunningFields;
}

export interface ProcessStateRunningFields {
    readonly pid: number;
}

export interface Program {
    readonly pid: number;
    readonly name: string;
}

/** File a program reads, with its owner, its mode and what the program needs when it changes. */
export interface ProgramFile {
    /** Contents of the file. One private part makes all of it private. */
    readonly content: Expression;
    /** What the program needs when the contents change while it runs. Another path, owner or mode restarts it. (default: "restart") */
    readonly change: OnChange;
    /** Permissions. Defaults to `0600` for private contents and `0644` for public ones. */
    readonly mode?: string | null;
    /** Owner as `user` or `user:group`, each by name or number. Defaults to the user the program runs as. */
    readonly owner?: string | null;
}

export interface ProgramRemoval {
    readonly cluster: string;
    readonly name: string;
    readonly owner: string | null;
    readonly program: ClusterProgram;
}

export interface ProgramUse {
    readonly on: ReadonlyArray<string>;
    readonly copies: number | bigint;
    readonly isWaiting: boolean;
    readonly yields: boolean;
}

export type Progress = ProgressRunEvent | ProgressResend | ProgressServerCopy | ProgressRun | ProgressTakeover | ProgressChange | ProgressCurrent | ProgressActivity | ProgressOutput | ProgressException | ProgressWritten | ProgressBucketRestore | ProgressRevision | ProgressDashboard | ProgressFailed | ProgressSettled;

export interface ProgressActivity {
    readonly kind: "activity";
    readonly address: string;
    readonly activity: Activity | null;
}

export interface ProgressBucketRestore {
    readonly kind: "bucketRestore";
    readonly address: string;
    readonly conditions: RestoreConditions;
}

export interface ProgressChange {
    readonly kind: "change";
    readonly address: string;
    readonly phase: ProgressPhase;
}

export interface ProgressCurrent {
    readonly kind: "current";
    readonly address: string;
    readonly current: Current;
}

export interface ProgressDashboard {
    readonly kind: "dashboard";
    readonly url: string;
}

export interface ProgressException {
    readonly kind: "exception";
    readonly address: string;
    readonly exception: AppException;
}

export interface ProgressFailed {
    readonly kind: "failed";
    readonly failure: Failure<null>;
}

export interface ProgressOutput {
    readonly kind: "output";
    readonly address: string;
    readonly text: string;
}

export type ProgressPhase = ProgressPhaseWaiting | ProgressPhaseStarted | ProgressPhaseSubmitted | ProgressPhaseAdvanced | ProgressPhasePending | ProgressPhaseFailed | ProgressPhaseWithheld | ProgressPhasePreparing | ProgressPhaseCompleted;

export interface ProgressPhaseAdvanced {
    readonly status: "advanced";
    readonly activity: Activity;
}

export interface ProgressPhaseCompleted {
    readonly status: "completed";
}

export interface ProgressPhaseFailed {
    readonly status: "failed";
    readonly failure: Failure<null>;
}

export interface ProgressPhasePending {
    readonly status: "pending";
    readonly reason: string;
}

export interface ProgressPhasePreparing {
    readonly status: "preparing";
}

export interface ProgressPhaseStarted {
    readonly status: "started";
    readonly request: string;
    readonly resumed: boolean;
}

export interface ProgressPhaseSubmitted {
    readonly status: "submitted";
    readonly object: string | null;
}

export interface ProgressPhaseWaiting {
    readonly status: "waiting";
    readonly needs: { readonly [key: string]: Wait };
    readonly reason: string | null;
    readonly retryIn: TelemetryRetentionDuration | null;
}

export interface ProgressPhaseWithheld {
    readonly status: "withheld";
    readonly needs: { readonly [key: string]: Wait };
}

export interface ProgressResend {
    readonly kind: "resend";
    readonly receiver: string;
    readonly delivery: string;
    readonly occurrence: string;
    readonly part: number;
}

export interface ProgressRevision {
    readonly kind: "revision";
    readonly revision: string | null;
}

export interface ProgressRun {
    readonly kind: "run";
    readonly environment: string;
    readonly id: string;
}

export interface ProgressRunEvent {
    readonly kind: "runEvent";
    readonly environment: string;
    readonly id: string;
    readonly attempt: number | bigint;
    readonly sequence: number | bigint;
    readonly at: string;
    readonly address: string;
    readonly phase: ProgressPhase;
}

export interface ProgressServerCopy {
    readonly kind: "serverCopy";
    readonly address: string;
    readonly source: string;
    readonly copying: Copying;
    readonly price: string;
}

export interface ProgressSettled {
    readonly kind: "settled";
}

export interface ProgressTakeover {
    readonly kind: "takeover";
    readonly environment: string;
    readonly id: string;
}

export interface ProgressWritten {
    readonly kind: "written";
    readonly address: string;
    readonly path: string;
}

export interface ProjectBilling {
    readonly projectId: string;
    readonly billingEnabled: boolean;
}

export interface PromoteInput {
    readonly from: string;
    readonly to: string;
    /** (default: []) */
    readonly apps?: ReadonlyArray<string>;
    readonly out?: string | null;
}

export type Property = "host" | "port" | "user" | "password" | "database" | "url" | "poolUrl" | "endpoint" | "region" | "bucket" | "accessKeyId" | "secretAccessKey" | "forcePathStyle" | "requestChecksumCalculation" | "prefix" | "store" | "name" | "app" | "readUrl" | "tls" | "authority" | "issuer" | "discoveryUrl" | "jwksUrl" | "audience" | "clientId" | "clientSecret" | "callback" | "scopes" | "publicUrl" | "value" | (string & Record<never, never>);

export type Protocol = ProtocolTcp | ProtocolUdp | ProtocolName;

export type ProtocolName = "icmp" | "any" | (string & Record<never, never>);

export interface ProtocolTcp {
    readonly tcp: string;
}

export interface ProtocolUdp {
    readonly udp: string;
}

export type Provider = "aws" | "azure" | "backblaze" | "cloudflare" | "digitalocean" | "doppler" | "github" | "google" | "hostinger" | "incus" | "neon" | "netbird" | "open-bao" | "rustfs" | "s3-compatible" | "seaweedfs" | "tailscale" | (string & Record<never, never>);

export type Provision = "allocate" | "initialize" | "adopt" | "resize" | "start" | (string & Record<never, never>);

export interface PruneInput {
    /** (default: false) */
    readonly system?: boolean;
}

export interface PruneRemoved {
    readonly engines: ReadonlyArray<string>;
    readonly checkouts: ReadonlyArray<string>;
    readonly readings: number | bigint;
}

export interface Pruned {
    readonly applied: boolean;
    readonly subjects: ReadonlyArray<PrunedSubject>;
    readonly failures: ReadonlyArray<Failure<null>>;
    readonly forgotten?: ReadonlyArray<Store>;
    readonly servers?: ReadonlyArray<PrunedServer>;
}

export interface PrunedServer {
    readonly store: Store;
    readonly instance: string;
    readonly isRemoved: boolean;
    readonly expired: ReadonlyArray<string>;
    readonly remaining: ReadonlyArray<string>;
    readonly recoverableSince?: string | null;
}

export interface PrunedSubject {
    readonly store: Store;
    readonly folder: string;
    readonly subject: Subject;
    readonly expired: ReadonlyArray<Archive>;
    readonly remaining: ReadonlyArray<RetainedArchive>;
    readonly restorableSince: string | null;
    readonly findings: ReadonlyArray<Failure<null>>;
}

export type PublicAccessBlock = "blockPublicAcls" | "blockPublicPolicy" | "ignorePublicAcls" | "restrictPublicBuckets" | (string & Record<never, never>);

export interface Publication {
    readonly volume: string;
    readonly version: string;
    readonly readers: Readers;
    readonly interrupted: ReadonlyArray<string>;
    readonly deleted: ReadonlyArray<string>;
    readonly applied: boolean;
    readonly former?: string | null;
    readonly upload?: Upload | null;
}

export interface PublishedCopy {
    readonly resources: { readonly [key: string]: CopiedResource };
    readonly expires?: string | null;
    readonly schedules?: string | null;
}

export interface PublishedService {
    readonly instance: string;
    readonly port: number;
    readonly endpoint: string;
}

export type Purpose = PurposeRelease | PurposeSeed;

export interface PurposeRelease {
    readonly release: PurposeReleaseFields;
}

export interface PurposeReleaseFields {
    readonly contents: string;
    readonly data: string;
}

export interface PurposeSeed {
    readonly seed: string;
}

export type QueryKind = "batches" | "copies" | "errors" | "exports" | "releases" | "routes" | "series" | "services" | "traces";

export type QueryReport = PageOfStoredBatch | PageOfCopyUsage | PageOfErrorGroup | PageOfQueueStatus | PageOfReleaseStatistics | PageOfRouteStatistics | PageOfStoredSeries | PageOfTrace;

/** Job queue. A name lets another app receive its jobs. A queue without a name belongs to its app. */
export interface Queue {
    /** Time to keep a job after it completes or fails. Defaults to 7 days. Dead letters also wait for alert delivery or manual release. (default: "168h") */
    readonly keep: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one. */
    readonly database?: string | null;
    /** Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value. */
    readonly message?: Message | null;
    /** Name shared by sending and receiving apps. */
    readonly name?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

export interface QueueActivity {
    readonly statistics: Statistics;
    readonly open_work: ReadonlyArray<OpenWork>;
    readonly moving: OpenMove | null;
}

export interface QueueCancelInput {
    readonly address: string;
    readonly job: string;
    readonly database?: Database | null;
    readonly environment?: string;
}

export interface QueueConflictsInput {
    readonly address: string;
    readonly after?: string | null;
    readonly database?: Database | null;
    readonly environment?: string;
    readonly limit?: number | null;
}

export interface QueueDeadInput {
    readonly address: string;
    readonly after?: string | null;
    readonly cause?: DeadLetterCause | null;
    readonly database?: Database | null;
    readonly environment?: string;
    readonly group?: string | null;
    readonly key?: string | null;
    readonly limit?: number | null;
}

export interface QueueDiscardInput {
    readonly address: string;
    readonly letter: string;
    readonly database?: Database | null;
    readonly environment?: string;
}

export interface QueueForgetInput {
    readonly address: string;
    readonly database?: Database | null;
    readonly environment?: string;
}

export interface QueueJobInput {
    readonly address: string;
    readonly job: string;
    readonly database?: Database | null;
    readonly environment?: string;
}

export interface QueuePauseInput {
    readonly address: string;
    readonly database?: Database | null;
    readonly environment?: string;
    /** (default: false) */
    readonly resume?: boolean;
}

export interface QueueReleaseInput {
    readonly address: string;
    readonly letter: string;
    readonly database?: Database | null;
    readonly environment?: string;
}

export interface QueueReplayInput {
    readonly address: string;
    readonly letter: string;
    readonly database?: Database | null;
    readonly environment?: string;
}

export interface QueueReport<T> {
    readonly address: string;
    readonly databases: ReadonlyArray<DatabaseReport<T>>;
}

export interface QueueResolveInput {
    readonly address: string;
    readonly message: string;
    readonly resolution: ConflictResolution;
    readonly database?: Database | null;
    readonly environment?: string;
}

export interface QueueSeekInput {
    readonly address: string;
    readonly group: string;
    /** Start, end or an unsigned stream position */
    readonly position: string;
    readonly database?: Database | null;
    readonly environment?: string;
}

export interface QueueStatistics {
    readonly name: string;
    readonly ready: number | bigint;
    readonly delayed: number | bigint;
    readonly leased: number | bigint;
    readonly suspended: number | bigint;
    readonly paused: boolean;
    readonly retired: boolean;
    readonly dead: number | bigint;
    readonly oldest_ready: string | null;
}

export interface QueueStatus {
    readonly destination: string;
    readonly signal: TelemetrySignal;
    readonly pending: number | bigint;
    readonly history: number | bigint;
    readonly bytes: number | bigint;
    readonly dropped: number | bigint;
    readonly refused: number | bigint;
    readonly oldest: string | null;
    readonly attempted: string | null;
    readonly available: string | null;
    readonly failure: string | null;
}

export interface QueueStatusInput {
    readonly address: string;
    readonly database?: Database | null;
    readonly environment?: string;
}

export interface QueueVersionInput {
    readonly address: string;
    readonly version: string;
    readonly database?: Database | null;
    readonly environment?: string;
    readonly group?: string | null;
}

export interface Quorum {
    readonly timeline: number;
    readonly voters: ReadonlyArray<string>;
    readonly synchronous: number | bigint;
}

export interface Quota {
    readonly scope: QuotaScope;
    readonly name: string;
    readonly used: number | bigint;
    readonly limit: number | bigint;
    readonly required: number | bigint;
    readonly observed: string;
    /** (default: false) */
    readonly countsReservations: boolean;
}

export interface QuotaScope {
    readonly provider: Provider;
    readonly account: string;
    readonly region: string | null;
}

export interface Quote {
    readonly resources: ReadonlyArray<string>;
    readonly product: string;
    readonly account: string | null;
    readonly evidence: EvidenceOfListing;
}

export type QuoteListing = QuoteListingMachine | QuoteListingAsset | QuoteListingDatabase;

export interface QuoteListingAsset {
    readonly asset: ResourceOfferEstimate;
}

export interface QuoteListingDatabase {
    readonly database: Offer;
}

export interface QuoteListingMachine {
    readonly machine: Offering;
}

export interface RangeOfString {
    readonly start: string;
    readonly end: string;
}

/** What something costs over time. */
export interface Rate {
    /** Amount in `currency`. */
    readonly amount: number;
    /** Currency in which the supplier states its prices, such as `USD`. */
    readonly currency: string;
    readonly per: RatePeriod;
    /** Amount for a whole month, where a cap makes it less than the hours add up to. */
    readonly monthly?: number | null;
}

/** Period of an amount. A month has 730 hours, and a year has twelve months. */
export type RatePeriod = "second" | "hour" | "day" | "week" | "month" | "year" | (string & Record<never, never>);

export type Reached = "target" | "endOfWal" | (string & Record<never, never>);

export interface Reader {
    readonly owner: string;
    readonly object: string;
}

export interface Readers {
    readonly processes: ReadonlyArray<string>;
    readonly containers: ReadonlyArray<string>;
}

export type ReadingSample = ReadingSampleHost | ReadingSampleListing | ReadingSampleContainer | ReadingSamplePostgres | ReadingSampleDatabases | ReadingSamplePooler | ReadingSampleKeyValue | ReadingSampleExposition | ReadingSampleMetrics;

export interface ReadingSampleContainer {
    readonly container: ContainerUsage;
}

export interface ReadingSampleDatabases {
    readonly databases: DatabaseSizes;
}

export interface ReadingSampleExposition {
    readonly exposition: Batch;
}

export interface ReadingSampleHost {
    readonly host: HostSample;
}

export interface ReadingSampleKeyValue {
    readonly keyValue: ReadingSampleServerSample;
}

export interface ReadingSampleListing {
    readonly listing: number | bigint;
}

export interface ReadingSampleMetrics {
    readonly metrics: ReadonlyArray<JsonValue>;
}

export interface ReadingSamplePooler {
    readonly pooler: PoolerSample;
}

export interface ReadingSamplePostgres {
    readonly postgres: SampleServerSample;
}

export interface ReadingSampleServerSample {
    readonly time: string;
    readonly info: { readonly [key: string]: ReadingSampleServerSampleInfoValue };
    readonly databases: { readonly [key: string]: Keyspace };
}

export type ReadingSampleServerSampleInfoValue = number | bigint | boolean | string;

export type ReadingSource = "certificate" | "container" | "containers" | "daemon" | "docker" | "hosted-postgres" | "host" | "key-value" | "liveness" | "pgbouncer" | "placements" | "postgres" | "postgres-archive" | "postgres-sizes" | "postgres-state" | "prometheus" | "queue" | "route" | "route-traffic" | "services" | (string & Record<never, never>);

/** The workload is ready once the probe answers. */
export type Ready = ReadyHttp | ReadyGrpc | ReadyTcp | ReadyExec;

/** Passes once a command exits with success. */
export interface ReadyExec {
    readonly exec: readonly [string, ...ReadonlyArray<string>];
    /** Time to become ready after a start. Defaults to `1m`. */
    readonly within?: string;
}

/** Passes once the gRPC health service of the server answers `SERVING`. */
export interface ReadyGrpc {
    readonly grpc: string;
    /** Time to become ready after a start. Defaults to `1m`. */
    readonly within?: string;
}

/** Passes once an HTTP request answers. */
export interface ReadyHttp {
    readonly http: string;
    /** Time to become ready after a start. Defaults to `1m`. */
    readonly within?: string;
}

/** Passes once a port accepts a connection. */
export interface ReadyTcp {
    readonly tcp: number;
    /** Time to become ready after a start. Defaults to `1m`. */
    readonly within?: string;
}

export interface RebindInput {
    readonly engine: string;
    readonly folder?: string | null;
}

export interface Rebound {
    readonly folder: string;
    readonly former: string;
    readonly docker: CheckoutDocker;
}

export interface Rebuilt {
    readonly databases: { readonly [key: string]: OutdatedIndexes };
}

/** Receiver for a named queue. Jobs run in the app's chosen PostgreSQL database. */
export interface Receive {
    /** Named queue this app receives from. */
    readonly queue: ReceivedQueue;
    /** The app's PostgreSQL request for processing jobs. State it when the app has more than one. */
    readonly database?: string | null;
}

/** Named queue as its receiver states it. Name, message, `keep` and options match those of the apps that send to it. */
export interface ReceivedQueue {
    /** Name shared by sending and receiving apps. */
    readonly name: string;
    /** Time to keep a job after it completes or fails. Defaults to 7 days. Dead letters also wait for alert delivery or manual release. (default: "168h") */
    readonly keep: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value. */
    readonly message?: Message | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

export interface Recipient {
    readonly receiver: string;
    readonly firing: RecipientDelivery;
    readonly recovery: RecipientDelivery | null;
}

export interface RecipientDelivery {
    readonly delivery: string;
    readonly queued: string;
    readonly state: DeliveryState;
    readonly at: string;
    readonly outcome: string | null;
    readonly notice: Notice | null;
    readonly attempts: number;
    readonly completedParts: number;
    readonly inDoubt: boolean;
}

export interface RecordInstance {
    readonly secrets: { readonly [key: string]: string };
    readonly shares: { readonly [key: string]: ShareCredentials };
    readonly copies?: { readonly [key: string]: number | bigint };
    readonly cpus?: number | null;
    readonly members?: { readonly [key: string]: InstanceMember };
    readonly memory?: string | null;
    readonly ownership?: Ownership | null;
    readonly poolers?: { readonly [key: string]: Pooler };
    readonly startup?: { readonly [key: string]: RecordInstanceStartupValue };
}

export type RecordInstanceStartupValue = string | number | bigint | boolean;

export interface RecordRequest {
    readonly id: string;
    readonly at: string;
    readonly release: string | null;
    readonly action: Action;
    readonly work: JsonValue;
    readonly inputs: { readonly [key: string]: ObjectReference };
    readonly dependencies: ReadonlyArray<string>;
    readonly references: ReadonlyArray<string>;
    readonly scope: string | null;
    readonly protected: boolean;
    readonly basis: string | null;
    readonly receipt: string | null;
    readonly outcome: RequestOutcome | null;
    readonly has_ordered?: boolean;
    readonly orders?: ReadonlyArray<JsonValue>;
    readonly waiting?: Waiting | null;
    readonly withdrawal?: RequestWithdrawal | null;
}

export interface RecordSetFields {
    readonly name: string;
    readonly type: string;
    readonly values: ReadonlyArray<string>;
    readonly proxied?: boolean;
    readonly ttl?: number | null;
}

export interface RecoverableInterval {
    readonly timeline: number;
    readonly from: string;
    readonly until: string;
    readonly isCurrent: boolean;
    readonly baseBackups: ReadonlyArray<string>;
    readonly images?: ReadonlyArray<string>;
}

export interface RecoveredLogins {
    readonly ended: ReadonlyArray<string>;
    readonly passwordless: ReadonlyArray<string>;
    readonly withheld: ReadonlyArray<string>;
}

export interface RecoveryEnd {
    readonly timeline: number;
    readonly position: string;
    readonly committed: string | null;
    readonly reached: Reached;
}

export type RecoveryTarget = RecoveryTargetInstant | RecoveryTargetPosition | "newest";

export interface RecoveryTargetInstant {
    readonly instant: RecoveryTargetInstantFields;
}

export interface RecoveryTargetInstantFields {
    readonly at: string;
    readonly timeline: number | null;
}

export interface RecoveryTargetPosition {
    readonly position: string;
}

export type Refusal = RefusalState | RefusalUnsupported | RefusalInvalid | RefusalName;

export interface RefusalInvalid {
    readonly invalid: string;
}

export type RefusalName = "absent" | "replaced" | "foreign" | "unproven" | (string & Record<never, never>);

export interface RefusalState {
    readonly state: string;
}

export interface RefusalUnsupported {
    readonly unsupported: string;
}

export interface RefusedBatch {
    readonly sequence: number | bigint;
    readonly signal: TelemetrySignal;
    readonly records: number | bigint;
    readonly reason: string;
}

export interface RefusedEngine {
    readonly version: string;
    readonly since: string;
    readonly reason: string;
}

export interface RefusedStart {
    readonly at: string;
    readonly reasons: { readonly [key: string]: string };
}

/** How the engine, its builders and the Docker of each machine connect to an image registry. */
export type RegistryConnection = RegistryConnectionAuthority | "http";

/** HTTPS with a certificate of the authority in this PEM file, stated by its content. */
export interface RegistryConnectionAuthority {
    readonly authority: string;
}

export interface Rehearsal {
    readonly data: Data;
    readonly subject: Subject;
    readonly name: string;
    readonly instant: string;
    readonly took: string;
    readonly checked: Rehearsed;
    readonly machine?: string | null;
}

export interface Rehearsals {
    /** Time between rehearsal attempts for each archive subject. */
    readonly every: string;
    /** Time since the last successful rehearsal before the alert fires. */
    readonly freshFor: string;
    /** Machine that runs disposable restorations. Defaults to the first shared store, or the first reachable machine in name order. Continuous archives are replayed on the disk of their own server. */
    readonly on?: string | null;
    /** Maximum time for one rehearsal. Defaults to the interval between attempts. */
    readonly within?: string | null;
}

export type Rehearsed = RehearsedVolume | RehearsedPostgres | RehearsedKeyValue | RehearsedBucket | RehearsedRecovered;

export interface RehearsedBucket {
    readonly kind: "bucket";
    readonly objects: number | bigint;
    readonly bytes: number | bigint;
}

export interface RehearsedKeyValue {
    readonly kind: "keyValue";
    readonly source: Dataset;
    readonly keys: number | bigint;
}

export interface RehearsedPostgres {
    readonly kind: "postgres";
    readonly source: RehearsedSnapshot;
    readonly restored: VerifiedRestore;
}

export interface RehearsedRecovered {
    readonly kind: "recovered";
    readonly end: RecoveryEnd;
}

export interface RehearsedSnapshot {
    readonly database: string;
    readonly captured: string;
    readonly system: number | bigint;
    readonly image: string;
    readonly settings: { readonly [key: string]: string };
    readonly excluded?: ReadonlyArray<ExcludedExtension>;
}

export interface RehearsedVolume {
    readonly kind: "volume";
    readonly id: string;
    readonly files: number | bigint;
    readonly bytes: number | bigint;
    readonly uncovered: number | bigint;
}

export interface ReindexInput {
    readonly database?: Database | null;
    readonly environment?: string;
}

export type Relation = "runs" | "needs" | "configures" | "serves" | "uses" | "calls" | "references" | "follows" | "runs-on" | (string & Record<never, never>);

export interface ReleaseAbortInput {
    readonly environment: string;
    readonly app: string;
    readonly reason?: string | null;
}

export interface ReleaseAbortStatus {
    readonly environment: string;
    readonly apps: { readonly [key: string]: AppStatus };
    readonly places: { readonly [key: string]: ReadonlyArray<CopyStatus> };
    readonly unread?: { readonly [key: string]: Failure<null> };
}

export interface ReleaseContinueInput {
    readonly environment: string;
    readonly app: string;
}

/** How much worse than its predecessor a release may run. */
export interface ReleaseLimits {
    /** Percentile that `latency` limits. Defaults to 0.95. (default: 0.95) */
    readonly percentile: number;
    /** Probability with which a release that keeps the limits is never called worse. Defaults to 0.95. (default: 0.95) */
    readonly confidence: number;
    /** Share of failed requests above that of the predecessor, such as 0.01. */
    readonly errors?: number | null;
    /** Rise of the latency percentile over that of the predecessor, such as 0.2 for a fifth. No limit below the width of the buckets that count latencies can be kept. */
    readonly latency?: number | null;
    /** Restarts of copies that were ready before. */
    readonly restarts?: number | null;
}

export interface ReleaseResumeInput {
    readonly environment: string;
}

export interface ReleaseStatistics {
    readonly deployment: string | null;
    readonly latest: string | null;
    readonly latest_batch: number | bigint;
    readonly source: RequestSource | null;
    readonly periods: { readonly [key: string]: RequestPeriod };
    readonly restarts: { readonly [key: string]: number | bigint };
}

export interface ReleaseStatusInput {
    readonly environment: string;
    /** (default: []) */
    readonly apps?: ReadonlyArray<string>;
}

/** How a program takes up a changed file while it runs. */
export type Reload = ReloadSignal | ReloadCommand;

/** Command that reloads it and fails when it cannot. */
export interface ReloadCommand {
    readonly command: readonly [string, ...ReadonlyArray<string>];
}

/** Signal for its main process. Nothing reports when the program has handled it, so a readiness check right after it can still see the old state. */
export interface ReloadSignal {
    readonly signal: LifecycleSignal;
}

export type Remains = RemainsHosted | RemainsServer | RemainsData;

export interface RemainsData {
    readonly kind: "data";
    readonly outcomes: ReadonlyArray<WithdrawnData>;
}

export interface RemainsHosted {
    readonly kind: "hosted";
    readonly instance: string;
    readonly point: Point;
    readonly source: string;
    readonly replacements: ReadonlyArray<string>;
}

export interface RemainsServer {
    readonly kind: "server";
    readonly instance: string;
    readonly machine: string;
    readonly keepsRecovered: boolean;
}

export type Remedy = RemedyMembership | RemedyAgreement | RemedyRelocation | "declaration";

export interface RemedyAgreement {
    readonly agreement: RemedyAgreementFields;
}

export interface RemedyAgreementFields {
    readonly producer: string;
}

export interface RemedyMembership {
    readonly membership: RemedyMembershipFields;
}

export interface RemedyMembershipFields {
    readonly mesh: string;
}

export interface RemedyRelocation {
    readonly relocation: RemedyRelocationFields;
}

export interface RemedyRelocationFields {
    readonly cluster: string;
}

export interface Removal {
    readonly backend: string;
    readonly environment: string;
    readonly store: Store;
    readonly source: ArchivedSource;
    readonly subject: Subject;
    readonly archive: string;
    readonly bytes: number | bigint | null;
    readonly digest: string | null;
    readonly captured: string | null;
}

export interface Removals {
    readonly docker: ReadonlyArray<DockerRemoval>;
    readonly programs: ReadonlyArray<ProgramRemoval>;
    readonly resources: { readonly [key: string]: Effect };
}

export type RemovalsForgotten = RemovalsForgottenMachine | RemovalsForgottenCluster | "namespace";

export interface RemovalsForgottenCluster {
    readonly cluster: ReadonlyArray<string>;
}

export interface RemovalsForgottenMachine {
    readonly machine: string;
}

export interface RemovedCopy {
    readonly server: string;
    readonly source: string;
    readonly copy: string;
    readonly copying: Copying;
    readonly data: Cutoff;
}

export type Renamed = RenamedConverted | string;

export interface RenamedConverted {
    readonly to: string;
    readonly up: string;
    readonly down: string;
}

export type Renames = { readonly [key: string]: Renamed };

export interface RenewalWindow {
    readonly from: string;
    readonly until: string;
}

export interface RepeatInput {
    readonly task: string;
    readonly environment: string;
    readonly out?: string | null;
}

export interface Repetition {
    readonly backend: string;
    readonly environment: string;
    readonly task: string;
    readonly request: string;
    readonly moves: { readonly [key: string]: string };
    readonly last: TaskRun;
    readonly output?: string | null;
}

export type ReplacementCause = "drain" | "replacement" | "resize" | "retirement" | "return" | "update" | (string & Record<never, never>);

export type Replay = "queued" | "unavailable" | "key_in_use" | (string & Record<never, never>);

export interface Replica {
    readonly owner: string;
    readonly number?: number | bigint | null;
    readonly target?: string | null;
}

export interface ReplicasMember {
    readonly release: string;
    readonly settings: string;
    readonly on: string;
    readonly since: string;
    readonly copies: MemberCopies;
    readonly drain: string;
    readonly service: MemberService;
    readonly addresses?: ReadonlyArray<string> | null;
    readonly fits?: ReadonlyArray<string>;
    readonly id?: string | null;
    readonly ports?: { readonly [key: string]: number };
    readonly retry?: Retry | null;
    readonly volumes?: { readonly [key: string]: VolumeSource };
}

export interface Replication {
    readonly writer: string;
    readonly system: number | bigint;
    readonly timeline: number;
    readonly failovers?: ReadonlyArray<ReplicationFailover>;
    readonly quorum?: Quorum | null;
}

export interface ReplicationFailover {
    readonly former: string;
    readonly divergence: string;
    readonly loss: LostCommits;
    readonly evidence: Evidence;
    readonly at: string;
}

export interface ReplicationSlot {
    readonly name: string;
    readonly state: SlotState;
    readonly inactive_duration: number | null;
    readonly retained_wal_bytes: number | bigint | null;
    readonly safe_wal_bytes: number | bigint | null;
}

export interface ReportBilling {
    readonly dates: RangeOfString;
    readonly accounts: ReadonlyArray<BillingAccount>;
    readonly unread: ReadonlyArray<string>;
}

export interface ReportSummary {
    readonly environment: string;
    readonly production: string;
    readonly template: string;
    readonly pull: number | bigint;
    readonly repository: number | bigint;
    readonly revision: string;
    readonly expires: string;
    readonly phase: SummaryPhase;
    readonly urls: ReadonlyArray<string>;
}

export interface ReportUnread {
    readonly reason: string;
    readonly address?: string | null;
}

export interface RepositoryReport {
    readonly repository: string;
    readonly needed: { readonly [key: string]: ReadonlyArray<ImageNeed> };
    /** Needed images that the registry does not have */
    readonly absent: ReadonlyArray<string>;
    /** Images that nothing needs, with their tags */
    readonly unneeded: { readonly [key: string]: ReadonlyArray<string> };
    readonly removed: ReadonlyArray<string>;
    /** How many images stay as the backend did not make them */
    readonly foreign: number | bigint;
    readonly listsUntagged: boolean;
    readonly failure: Failure<null> | null;
}

export interface RequestOutcome {
    readonly at: string;
    readonly result: ResultOfOutputsOrString;
}

export interface RequestOutcomes {
    readonly succeeded: number | bigint;
    readonly failed: number | bigint;
    readonly unknown: number | bigint;
}

export interface RequestPeriod {
    readonly through: string;
    readonly counted_after: string;
    readonly outcomes: RequestOutcomes;
    readonly latencies: Histogram;
}

export type RequestSettlement = RequestSettlementSettled | RequestSettlementClosed | RequestSettlementWaiting | RequestSettlementOpen;

export interface RequestSettlementClosed {
    readonly closed: RequestSettlementClosedFields;
}

export interface RequestSettlementClosedFields {
    readonly reason: string;
    readonly left: string | null;
    readonly risk: string | null;
}

export interface RequestSettlementOpen {
    readonly open: RequestSettlementOpenFields;
}

export interface RequestSettlementOpenFields {
    readonly reason: string;
}

export interface RequestSettlementSettled {
    readonly settled: RequestSettlementSettledFields;
}

export interface RequestSettlementSettledFields {
    readonly object: string | null;
}

export interface RequestSettlementWaiting {
    readonly waiting: RequestSettlementWaitingFields;
}

export interface RequestSettlementWaitingFields {
    readonly since: string;
    readonly reason: string;
}

export type RequestSource = "proxy" | "app" | "spans" | (string & Record<never, never>);

export type RequestWithdrawal = RequestWithdrawalRequested | "superseded";

export interface RequestWithdrawalRequested {
    readonly requested: string;
}

export interface RequiredSpace {
    readonly bytes: number | bigint;
    readonly available?: number | bigint | null;
}

export interface Reservation {
    readonly id: string;
    readonly account: string;
    readonly zone: string;
    readonly available: number;
    readonly observed: string;
}

/** Public address that outlives its machine. */
export interface ReservedAddress {
    readonly id: string;
    /** Machine to assign the address to. It also selects the provider account and location. */
    readonly on: string;
    /** Address family of a new address. Defaults to IPv4. (default: "ipv4") */
    readonly family: AddressFamily;
    /** Reserve the address in the machine's location without assigning it. (default: false) */
    readonly detached: boolean;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Credential variable prefix for a detached address. Omit to use the account selected by `on`, which an attached address always does. */
    readonly credential?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** Provider network interface ID. Specify it when the machine has no unique primary interface. */
    readonly interface?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Azure resource group for the public address. Omit elsewhere. */
    readonly resourceGroup?: string | null;
}

export interface ResourceKey {
    readonly part: ResourceKeyPart;
    readonly network: string;
}

export type ResourceKeyPart = ResourceKeyPartSubnet | ResourceKeyPartNatGateway | ResourceKeyPartPeering | ResourceKeyPartIpForwarding | ResourceKeyPartRouteTable | ResourceKeyPartName;

export interface ResourceKeyPartIpForwarding {
    readonly ipForwarding: string;
}

export type ResourceKeyPartName = "network" | "firewall" | "ingress" | (string & Record<never, never>);

export interface ResourceKeyPartNatGateway {
    readonly natGateway: string;
}

export interface ResourceKeyPartPeering {
    readonly peering: string;
}

export interface ResourceKeyPartRouteTable {
    readonly routeTable: string;
}

export interface ResourceKeyPartSubnet {
    readonly subnet: string;
}

/** Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category. */
export type ResourceKind = "postgres" | "bucket" | "cache" | "kv" | "stream" | "identity" | (string & Record<never, never>);

export interface ResourceOffer {
    readonly database?: Offer | null;
    readonly price?: ResourceOfferEstimate | null;
    readonly quotas?: ReadonlyArray<Quota> | null;
    readonly unread?: string | null;
}

export interface ResourceOfferEstimate {
    /** Prices of the parts, which add up. */
    readonly prices: ReadonlyArray<Price>;
    /** Parts without a price: those no list states, and those of a list that could not be read. */
    readonly priceGaps?: ReadonlyArray<OfferingGap>;
}

export interface ResourceOptions {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

/** Restart policy after a daemon exits. */
export type Restart = "never" | "on-failure" | "always" | (string & Record<never, never>);

export interface Restorable {
    readonly instance: string;
    readonly provider: Provider;
    readonly server: string;
    readonly backups: ReadonlyArray<Backup>;
}

export interface Restoration {
    readonly id: string;
    readonly system: number | bigint;
    readonly database: string;
    readonly former: number;
    readonly limit: number;
    readonly stage: null;
}

export type Restore = RestoreServer | RestoreData | RestoreHosted;

export interface RestoreConditions {
    readonly provider: Provider;
    readonly add: Enforcement | null;
    readonly replace: Enforcement | null;
    readonly remove: Enforcement | null;
    readonly etagOmissions: ReadonlyArray<ObjectProperty>;
}

export interface RestoreData {
    readonly kind: "data";
    readonly id: string;
    readonly backend: string;
    readonly environment: string;
    readonly store: Store;
    readonly scope: RestoreScope;
    readonly keepUntil: string;
    readonly entries: ReadonlyArray<Entry>;
    readonly unsent?: ReadonlyArray<string>;
}

export interface RestoreHosted {
    readonly kind: "hosted";
    readonly backend: string;
    readonly environment: string;
    readonly instance: string;
    readonly address: string;
    readonly provider: Provider;
    readonly order: RestoredServerOrder;
    readonly databases: ReadonlyArray<string>;
    readonly borrowers?: ReadonlyArray<string>;
}

export type RestoreOutcome = "restored" | "undone" | "lost" | "undecided" | "unreached" | (string & Record<never, never>);

export type RestoreReport = RestoreReportPlan | RestoreReportWithdrawal | RestoreReportHostedBackups;

export interface RestoreReportHostedBackups {
    readonly kind: "hostedBackups";
    readonly value: Restorable;
}

export interface RestoreReportPlan {
    readonly kind: "plan";
    readonly value: Restore;
}

export interface RestoreReportWithdrawal {
    readonly kind: "withdrawal";
    readonly value: RestoreWithdrawal;
}

export type RestoreScope = RestoreScopeSelected | RestoreScopeServer | RestoreScopeName;

export type RestoreScopeName = "databases" | "machineRecovery" | (string & Record<never, never>);

export interface RestoreScopeSelected {
    readonly selected: Selector;
}

export interface RestoreScopeServer {
    readonly server: string;
}

export interface RestoreServer {
    readonly kind: "server";
    readonly id: string;
    readonly backend: string;
    readonly environment: string;
    readonly instance: string;
    readonly machine: string;
    readonly owners: ReadonlyArray<string>;
    readonly successor: JsonValue;
    readonly keepUntil: string;
    readonly unsent?: ReadonlyArray<string>;
}

export type RestoreSource = RestoreSourceArchive | RestoreSourceContinuous;

export interface RestoreSourceArchive {
    readonly kind: "archive";
    readonly archive: Archive;
    readonly on: string;
}

export interface RestoreSourceContinuous {
    readonly kind: "continuous";
    readonly recovery: ServerRecovery;
    readonly machine: string;
}

export interface RestoreWithdrawal {
    readonly id: string;
    readonly backend: string;
    readonly environment: string;
    readonly remains: Remains;
}

export type Restored = RestoredServer | RestoredData | RestoredHosted | RestoredWithdrawn;

export interface RestoredData {
    readonly kind: "data";
    readonly id: string;
    readonly backend: string;
    readonly environment: string;
    readonly store: Store;
    readonly scope: RestoreScope;
    readonly keepUntil: string;
    readonly entries: ReadonlyArray<Entry>;
    readonly outcomes: ReadonlyArray<WithdrawnData>;
    readonly retained: ReadonlyArray<FormerDatabase>;
    readonly applied?: ApplyApplied | null;
    readonly reached?: { readonly [key: string]: RecoveryEnd };
    readonly unrelayed?: ReadonlyArray<Database>;
    readonly unsent?: ReadonlyArray<string>;
    readonly unstarted?: ReadonlyArray<Failure<null>>;
    readonly verified?: { readonly [key: string]: VerifiedRestore };
    readonly withdrawn?: string | null;
}

export interface RestoredHosted {
    readonly kind: "hosted";
    readonly instance: string;
    readonly server: ObjectReference;
    readonly former: ObjectReference;
    readonly applied?: ApplyApplied | null;
    readonly returnedDatabases?: ReadonlyArray<string>;
    readonly unstarted?: ReadonlyArray<Failure<null>>;
}

export interface RestoredServer {
    readonly kind: "server";
    readonly id: string;
    readonly backend: string;
    readonly environment: string;
    readonly instance: string;
    readonly machine: string;
    readonly owners: ReadonlyArray<string>;
    readonly successor: JsonValue;
    readonly keepUntil: string;
    readonly end: RecoveryEnd;
    readonly isServing: boolean;
    readonly formerDirectory: string;
    readonly logins: RecoveredLogins;
    readonly applied?: ApplyApplied | null;
    readonly unsent?: ReadonlyArray<string>;
    readonly unstarted?: ReadonlyArray<Failure<null>>;
}

export interface RestoredServerOrder {
    readonly offering: HostedService;
    readonly copy: CopyOrder;
    readonly region?: string | null;
    readonly unsent?: ReadonlyArray<string>;
}

export interface RestoredWithdrawn {
    readonly kind: "withdrawn";
    readonly instance: string;
    readonly server: string;
    readonly applied?: ApplyApplied | null;
    readonly unstarted?: ReadonlyArray<Failure<null>>;
}

export type Restriction = RestrictionUnlisted | RestrictionOutdated | RestrictionRestricted | "unversioned";

export interface RestrictionOutdated {
    readonly outdated: RestrictionOutdatedFields;
}

export interface RestrictionOutdatedFields {
    readonly major: number;
    readonly oldest: number;
}

export interface RestrictionRestricted {
    readonly restricted: RestrictionRestrictedFields;
}

export interface RestrictionRestrictedFields {
    readonly reason: string;
}

export interface RestrictionUnlisted {
    readonly unlisted: RestrictionUnlistedFields;
}

export interface RestrictionUnlistedFields {
    readonly major: number;
}

export type ResultOfOutputsOrString = ResultOfOutputsOrStringOk | ResultOfOutputsOrStringErr;

export interface ResultOfOutputsOrStringErr {
    readonly Err: string;
}

export interface ResultOfOutputsOrStringOk {
    readonly Ok: Outputs;
}

export interface Resumed {
    readonly environment: string;
    readonly rollback: string | null;
}

export interface RetainedArchive {
    readonly subject: Subject;
    readonly id: string;
    readonly captured: string;
    readonly expiry: Expiry;
    readonly bytes: number | bigint;
    readonly sha256: string;
    readonly hold: Hold | null;
    readonly description: JsonValue;
    readonly need: Need;
    readonly version?: string | null;
}

export type Retention = RetentionFormer | RetentionName;

export interface RetentionFormer {
    readonly former: string;
}

export type RetentionName = "source" | "restoring" | "lost" | (string & Record<never, never>);

/** Server to remove from its provider account, declared where its machine was. */
export interface RetireMachine {
    readonly machine: string;
    /** Account and location of the server to retire. At Hostinger, its renewal ends and it runs until its paid term is over. */
    readonly capacity: MachinePoolCapacity;
    /** Provider-assigned ID of the server to retire. The environment must already manage it. */
    readonly providerId: string;
    /** What becomes of its disks. DigitalOcean, Hostinger and Incus delete the root disk with the server, so state `delete` there. (default: "retain") */
    readonly storage: StorageDisposition;
}

export interface Retirement {
    readonly backend: string;
    readonly environment: string;
    readonly selection: Selection;
    readonly basis: Basis;
    readonly engines: { readonly [key: string]: string };
    readonly changes: Graph;
    readonly withdrawals: { readonly [key: string]: ReadonlyArray<string> };
    readonly yielding: { readonly [key: string]: ReadonlyArray<string> };
    readonly removals: Removals;
    readonly outcomes: ReadonlyArray<RetirementOutcome>;
}

export interface RetirementOutcome {
    readonly target: Target;
    readonly settlement: Settlement;
}

export interface Retry {
    readonly tries: number;
    readonly after: string;
}

export interface Returned {
    readonly release: string;
    readonly at: string;
    readonly reason: string;
}

export interface ReviewedRelease {
    readonly fingerprint: string;
    readonly scope: BasisScope;
}

export type Revocation = "planned" | "ended" | "ending" | "withdrawing" | "withdrawn" | (string & Record<never, never>);

export interface RevocationReport {
    readonly environment: string;
    readonly object: string;
    readonly consumer: string;
    readonly outcome: Revocation;
    readonly programs: { readonly [key: string]: ProgramUse };
    readonly isOffered: boolean;
    readonly isStopped: boolean;
}

export type Rewritten = RewrittenMoved | RewrittenShared;

export interface RewrittenMoved {
    readonly backend: string;
    readonly completed: ReadonlyArray<Partition>;
    readonly remaining: ReadonlyArray<Partition>;
    readonly from: RewrittenWithheld;
    readonly to: RewrittenWithheld;
}

export interface RewrittenShared {
    readonly backend: string;
    readonly completed: ReadonlyArray<Partition>;
    readonly remaining: ReadonlyArray<Partition>;
    readonly readers: string;
}

export type RewrittenWithheld = Store | null;

/** Whether the former version can serve again, and what prevents it. */
export type Rollback = RollbackBlocked | "possible";

export interface RollbackBlocked {
    readonly blocked: ReadonlyArray<string>;
}

export interface RollbackInput {
    readonly environment: string;
    readonly out?: string | null;
    readonly to?: string | null;
}

/** Why the former version returns. */
export type RolloutCause = RolloutCauseExceeded | RolloutCauseFailed | RolloutCauseRequested;

export interface RolloutCauseExceeded {
    readonly exceeded: ReadonlyArray<VerdictMeasure>;
}

export interface RolloutCauseFailed {
    readonly failed: string;
}

export interface RolloutCauseRequested {
    readonly requested: string;
}

export interface RotateInput {
    readonly environment: string;
    /** (default: []) */
    readonly addresses?: ReadonlyArray<string>;
    /** (default: false) */
    readonly apply?: boolean;
    readonly id?: string | null;
    /** (default: false) */
    readonly interrupt?: boolean;
    /** (default: false) */
    readonly withdraw?: boolean;
}

export interface RotatePlan {
    readonly environment: string;
    readonly id: string | null;
    readonly phase: PlanPhase;
    readonly addresses: ReadonlyArray<string>;
    readonly programs: { readonly [key: string]: PlanInterruption };
    readonly machines: ReadonlyArray<string>;
    readonly pending: ReadonlyArray<PendingWork>;
    readonly unsupported: { readonly [key: string]: string };
    readonly retained: ReadonlyArray<string>;
    readonly refusals: { readonly [key: string]: string };
}

export type RotateReport = RotateReportPlan | RotateReportRotated;

export interface RotateReportPlan {
    readonly kind: "plan";
    readonly value: RotatePlan;
}

export interface RotateReportRotated {
    readonly kind: "rotated";
    readonly value: Rotated;
}

export interface Rotated {
    readonly environment: string;
    readonly id: string;
    readonly phase: PlanPhase;
    readonly addresses: ReadonlyArray<string>;
    readonly apps: ReadonlyArray<string>;
    readonly workloads: ReadonlyArray<string>;
    readonly consumers: { readonly [key: string]: ReadonlyArray<string> };
    readonly unrenewed: ReadonlyArray<string>;
    readonly unsupported: { readonly [key: string]: string };
}

export interface Rotation {
    readonly cluster: string;
    readonly applied: boolean;
}

export interface RouteAttachment {
    readonly range: string;
    readonly address?: string | null;
}

export interface RouteStatistics {
    readonly namespace: string | null;
    readonly environment: string | null;
    readonly service: string | null;
    readonly kind: string;
    readonly route: string | null;
    readonly method: string | null;
    readonly latency: Latency | null;
    readonly baseline: Latency | null;
    readonly checkout?: string | null;
    readonly container?: string | null;
    readonly deployment?: string | null;
    readonly host?: string | null;
    readonly instance?: string | null;
    readonly process?: string | null;
    readonly session?: string | null;
    readonly version?: string | null;
}

export interface RouteTable {
    readonly network: string;
    readonly subnets: ReadonlyArray<string>;
    readonly routes: ReadonlyArray<RouteTableRoute>;
    readonly inherited: ReadonlyArray<RouteTableRoute>;
}

export interface RouteTableRoute {
    readonly destination: string;
    readonly id: string;
    readonly nextHop: NextHop | null;
    readonly owned: boolean;
    readonly ready: boolean;
}

export type RouteVisibility = "public" | "private" | (string & Record<never, never>);

export type Run = "continuous" | "manual" | (string & Record<never, never>);

export interface RunCancelInput {
    readonly id: string;
    readonly after?: number | bigint | null;
    readonly environment?: string;
}

export interface RunEvent {
    readonly attempt: number | bigint;
    readonly sequence: number | bigint;
    readonly at: string;
    readonly address: string;
    readonly phase: ProgressPhase;
}

export interface RunFollowInput {
    readonly id: string;
    readonly after?: number | bigint | null;
    readonly environment?: string;
}

export interface RunHandle {
    readonly environment: string;
    readonly id: string;
}

export interface RunReport {
    readonly environment: string;
    readonly id: string;
    readonly status: RunState;
    readonly updatedAt: string;
    readonly supersedes: string | null;
    readonly cursor: number | bigint;
    readonly end: number | bigint | null;
    readonly events: ReadonlyArray<RunEvent>;
}

export interface RunResumeInput {
    readonly id: string;
    readonly after?: number | bigint | null;
    readonly environment?: string;
}

export type RunState = RunStateRunning | RunStateSucceeded | RunStateFailed | RunStateCancelled | RunStateQueued | RunStateCancelling;

export interface RunStateCancelled {
    readonly state: "cancelled";
    readonly failure: Failure<ApplyReport> | null;
}

export interface RunStateCancelling {
    readonly state: "cancelling";
}

export interface RunStateFailed {
    readonly state: "failed";
    readonly failure: Failure<ApplyReport>;
}

export interface RunStateQueued {
    readonly state: "queued";
}

export interface RunStateRunning {
    readonly state: "running";
    readonly worker: string;
    readonly attempt: number | bigint;
}

export interface RunStateSucceeded {
    readonly state: "succeeded";
    readonly result: ApplyReport;
}

export interface S3Compatible {
    readonly bucket: string;
    /** URL of the S3 API without the bucket, such as `https://fra1.digitaloceanspaces.com`. */
    readonly endpoint: string;
    /** Region that signs the requests, as the store documents it. */
    readonly region: string;
    /** Credential variable prefix for the S3-compatible store. */
    readonly credential?: string | null;
}

export interface SampleServerSample {
    readonly time: string;
    readonly version: number;
    readonly max_connections: number | bigint;
    readonly reserved_connections: number | bigint;
    readonly backends: ReadonlyArray<BackendCount>;
    readonly exhausted_roles: { readonly [key: string]: number | bigint };
    readonly oldest: Oldest | null;
    readonly oldest_lock_wait: LockWait | null;
    readonly prepared_transactions: ReadonlyArray<PreparedTransaction>;
    readonly wal_senders: ReadonlyArray<WalSender>;
    readonly standby: Standby | null;
    readonly replication_slots: ReadonlyArray<ReplicationSlot>;
    readonly maintenance: ReadonlyArray<string>;
    readonly pending_restart: ReadonlyArray<string>;
    readonly databases: { readonly [key: string]: DatabaseActivity };
    readonly checksums: Checksums | null;
    readonly locks: { readonly [key: string]: LockActivity };
    readonly checkpoints: Checkpoints;
    readonly wal: WalActivity;
    readonly archiver: ArchiverActivity | null;
}

export interface SavedPlan {
    readonly saved: InspectionHolder;
    readonly revision: OriginRevision;
    readonly fingerprint: string;
    readonly basis: Basis;
    readonly images?: { readonly [key: string]: PlannedImage };
    readonly releases?: ReadonlyArray<string>;
}

export type ScalingCause = ScalingCauseTarget | "declared";

/** Use of the copies of a program, and the value to keep it at. */
export type ScalingCauseScalingTarget = ScalingCauseScalingTargetCpu | ScalingCauseScalingTargetMemory | ScalingCauseScalingTargetRequests | ScalingCauseScalingTargetQueueAge;

/** Part of its CPU limit that a copy uses, at most 0.9. */
export interface ScalingCauseScalingTargetCpu {
    readonly cpu: number;
}

/** Part of its memory limit that a copy uses, at most 0.9. */
export interface ScalingCauseScalingTargetMemory {
    readonly memory: number;
}

/** Age that the oldest job ready for the program may reach. */
export interface ScalingCauseScalingTargetQueueAge {
    readonly queueAge: TelemetryRetentionDuration;
}

/** Requests per second that a copy gets. */
export interface ScalingCauseScalingTargetRequests {
    readonly requests: number;
}

export interface ScalingCauseTarget {
    readonly target: ScalingCauseScalingTarget;
}

/** A calendar command, with rules for runs missed during downtime and runs due while another is still active. */
export interface Schedule {
    /** Five-field cron expression with an optional time zone, such as `0 2 * * * [Europe/Vienna]`. The default zone is UTC. */
    readonly cron: string;
    /** Run the newest missed time, all missed times, or skip missed times. (default: "newest") */
    readonly missed: MissedTimes;
    /** Skip a run when another is active, wait for the earlier one, or allow both to run. (default: "skip") */
    readonly overlap: Overlap;
}

export interface Schema {
    readonly owner: string;
    readonly digest: string;
    readonly instance?: string | null;
}

export type SchemaAuthority = "read" | "reconcile" | (string & Record<never, never>);

export type SchemaConflict = SchemaConflictIncompatible | "unrecorded";

export interface SchemaConflictIncompatible {
    readonly incompatible: ReadonlyArray<string>;
}

/** An application or service endpoint that publishes Prometheus metrics in this environment. */
export interface Scrape {
    /** Exact HTTP or HTTPS metrics endpoint, including its path. */
    readonly endpoint: string;
    /** Service name in the captured metrics, and any name for a service outside this environment. Use an app's own name to read its metrics beside its containers. */
    readonly service: string;
    /** Stable name for this endpoint within the service. Defaults to its host, port and path. */
    readonly instance?: string | null;
    /** Maximum response size to ingest from this endpoint. Defaults to 16 MiB. */
    readonly maximum?: string | null;
    /** Time allowed for one scrape before recording the endpoint as unavailable. Defaults to the backend's `timeout`, then to one minute. */
    readonly timeout?: string | null;
}

/** Location of the age post-quantum identity that opens the sealed file. */
export type SealedFileIdentity = SealedFileIdentityFile | string;

export interface SealedFileIdentityFile {
    /** Identity file relative to the engine user's home directory. */
    readonly file: string;
}

export type SearchInterruption = "time" | "nodes" | (string & Record<never, never>);

export interface Secret {
    /** Name of the entry. Omit it in an app setting to read the variable scoped to the app and its key, or in a build secret to read the entry with the name of that secret. */
    readonly name?: string | null;
}

/** Existing source of named secret values. The definition holds locations and credential variable names. */
export type SecretSource = SecretSourceEnvironmentSecrets | SecretSourceSealedFile | SecretSourceDopplerProject | SecretSourceAwsSecretsManager | SecretSourceGoogleSecretManager | SecretSourceAzureKeyVault | SecretSourceOpenBao;

/** An AWS Secrets Manager secret holding a JSON object of string values. */
export interface SecretSourceAwsSecretsManager {
    readonly "aws.secretsManager": SecretSourceAwsSecretsManagerFields;
}

export interface SecretSourceAwsSecretsManagerFields {
    /** Secret name or ARN. */
    readonly secret: string;
    /** Credential variable prefix. Omit to allow the machine's AWS identity. */
    readonly credential?: string | null;
    /** AWS region. Omit to use the region of the active AWS configuration. */
    readonly region?: string | null;
    /** Version stage. Omit to read AWSCURRENT. */
    readonly stage?: string | null;
}

/** An Azure Key Vault secret holding a JSON object of string values. */
export interface SecretSourceAzureKeyVault {
    readonly "azure.keyVault": SecretSourceAzureKeyVaultFields;
}

export interface SecretSourceAzureKeyVaultFields {
    readonly vault: string;
    readonly secret: string;
    /** Credential variable prefix. Omit to allow the machine's Azure identity. */
    readonly credential?: string | null;
    /** Version identifier. Omit to read the current version. */
    readonly version?: string | null;
}

/** Secret values of an existing Doppler project and config. */
export interface SecretSourceDopplerProject {
    readonly "doppler.project": SecretSourceDopplerProjectFields;
}

export interface SecretSourceDopplerProjectFields {
    readonly project: string;
    readonly config: string;
    /** Variable holding the Doppler token. Omit to read `DOPPLER_TOKEN`. */
    readonly token?: string | null;
}

/** Read from the engine's process environment. Supplier and state clients can also use the machine's cloud identity. */
export interface SecretSourceEnvironmentSecrets {
    readonly environmentSecrets: SecretSourceEnvironmentSecretsFields;
}

export interface SecretSourceEnvironmentSecretsFields {
    readonly [key: string]: unknown;
}

/** A Google Secret Manager version holding a JSON object of string values. */
export interface SecretSourceGoogleSecretManager {
    readonly "google.secretManager": SecretSourceGoogleSecretManagerFields;
}

export interface SecretSourceGoogleSecretManagerFields {
    /** Full secret resource name, such as projects/my-project/secrets/application. */
    readonly secret: string;
    /** Credential variable prefix. Omit to allow Google Application Default Credentials. */
    readonly credential?: string | null;
    /** API endpoint for a regional secret. Omit to use the global endpoint. */
    readonly endpoint?: string | null;
    /** Version number or alias. Omit to read latest. */
    readonly version?: string | null;
}

/** An OpenBao KV v2 entry holding string values. */
export interface SecretSourceOpenBao {
    readonly openBao: SecretSourceOpenBaoFields;
}

export interface SecretSourceOpenBaoFields {
    readonly endpoint: string;
    readonly mount: string;
    readonly path: string;
    /** Namespace containing the mount. */
    readonly namespace?: string | null;
    /** Variable holding the OpenBao token. Omit to read `BAO_TOKEN`. */
    readonly token?: string | null;
    /** Version number. Omit to read the current entry. */
    readonly version?: number | bigint | null;
}

/** An age file relative to the project folder, holding a JSON object of string values. */
export interface SecretSourceSealedFile {
    readonly sealedFile: SecretSourceSealedFileFields;
}

export interface SecretSourceSealedFileFields {
    readonly file: string;
    readonly identity: SealedFileIdentity;
}

/** Independent sources for application values and for the credentials of suppliers, state and exchange. Omitted environment fields inherit the backend's choice. */
export interface SecretSources {
    /** Program settings, build inputs, telemetry headers and alert destinations. */
    readonly application?: SecretSource | null;
    /** Credentials of the store in `exchange`. Omit to use those of `state`. */
    readonly exchange?: SecretSource | null;
    /** State store credentials and the `ZIRBANA_ROOT_KEY` identity. */
    readonly state?: SecretSource | null;
    /** Machine keys, cloud and registry logins, archive and deletion credentials. */
    readonly suppliers?: SecretSource | null;
}

export type SelectedArchive = SelectedArchiveContinuous | SelectedArchiveArchive;

export interface SelectedArchiveArchive {
    readonly data: Data;
    readonly kind: "archive";
    readonly archive: string;
    readonly taken: string;
}

export interface SelectedArchiveContinuous {
    readonly data: Data;
    readonly kind: "continuous";
    readonly until: string;
    readonly timeline: number;
    readonly baseBackup: string;
}

export type Selection = SelectionObsolete | "workloads";

export interface SelectionObsolete {
    readonly obsolete: SelectionObsoleteFields;
}

export interface SelectionObsoleteFields {
    readonly data: ReadonlyArray<string>;
}

export type Selector = SelectorDatabase | SelectorResource;

export interface SelectorDatabase {
    readonly database: Database;
}

export interface SelectorResource {
    readonly resource: string;
}

/** Self-hosted service implementation that replaces the default for its category. */
export type SelfHostedService = "redis" | "rustfs" | (string & Record<never, never>);

export interface Server {
    readonly engine: Software;
    readonly version: string | null;
    readonly capacity: CopyOrderCapacity | null;
    readonly state: string | null;
    readonly role: ServerRole;
    readonly network: CopyOrderNetwork | null;
    readonly sources: ReadonlyArray<FirewallSource> | null;
    readonly endpoints: ReadonlyArray<Endpoint>;
    readonly administrator?: AdministratorLogin | null;
    readonly createdAt?: string | null;
    readonly expiresAt?: string | null;
    readonly parent?: string | null;
    readonly retention?: string | null;
    readonly zone?: string | null;
}

export type ServerAdmission = ServerAdmissionListed | ServerAdmissionName;

export interface ServerAdmissionListed {
    readonly listed: ServerAdmissionListedFields;
}

export interface ServerAdmissionListedFields {
    readonly sources: ReadonlyArray<FirewallSource>;
    readonly awaited: ReadonlyArray<string>;
    readonly removed: ReadonlyArray<FirewallSource>;
    readonly adopts: boolean;
}

export type ServerAdmissionName = "everyone" | "defaultSecurityGroup" | (string & Record<never, never>);

export interface ServerArchive {
    readonly instance: string;
    readonly intervals: ReadonlyArray<RecoverableInterval>;
    readonly problems?: ReadonlyArray<string>;
}

export interface ServerBranch {
    readonly environment: string;
    readonly offering: HostedService;
    readonly major: number;
    readonly archive: ObjectReference;
    readonly archives: { readonly [key: string]: BranchedArchive };
    readonly expires: string;
    readonly longest?: string | null;
}

export interface ServerRecovery {
    readonly target: RecoveryTarget;
    readonly timeline: number;
    readonly reaches: string;
    readonly backup: BaseBackup;
}

export interface ServerRemoval {
    readonly provider: Provider;
    readonly id: string;
    readonly immutable_id: string;
    readonly storage: StorageDisposition;
    readonly volumes: ReadonlyArray<string>;
    readonly allocation: Allocation | null;
}

export type ServerRole = "primary" | "replica" | "unknown" | (string & Record<never, never>);

export interface ServerSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<SurveyedServer>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export type ServiceEngine = "postgres" | "valkey" | "redis" | "seaweedfs" | "rustfs" | "traefik" | "zitadel" | "cloudflared" | (string & Record<never, never>);

export interface ServiceId {
    readonly name: string;
    readonly scope: DaemonInstanceScope;
}

export type ServiceKind = ServiceKindName | ResourceKind;

export type ServiceKindName = "queue" | "process" | "reverse-proxy" | (string & Record<never, never>);

export interface ServiceLevelObjective {
    readonly name: string;
    readonly target: number;
    readonly window: TelemetryRetentionDuration;
    readonly interval: TelemetryRetentionDuration;
}

/** How a daemon takes up a changed file while it runs. */
export type ServiceReload = "notify" | Reload;

export type ServiceShare = ServiceShareDatabase | ServiceShareBucket | ServiceSharePrefix | ServiceShareIdentity;

export interface ServiceShareBucket {
    readonly owner: string;
    readonly name: string;
    readonly replicas: number | bigint;
    readonly kind: "bucket";
    readonly public: boolean;
    readonly expire: string | null;
    readonly lock: boolean;
    readonly origins: ReadonlyArray<string>;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
}

export interface ServiceShareDatabase {
    readonly owner: string;
    readonly name: string;
    readonly replicas: number | bigint;
    readonly kind: "database";
    readonly extensions: ReadonlyArray<Extension>;
    readonly settings: { readonly [key: string]: ServiceShareDatabaseSettingsValue };
    readonly structure: Structure | null;
    readonly limits: PostgresLimits;
    readonly messages: ReadonlyArray<MessageBinding>;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
}

export type ServiceShareDatabaseSettingsValue = string | number | bigint | boolean;

/** Identity provider registration for an app. */
export interface ServiceShareIdentity {
    readonly owner: string;
    readonly name: string;
    readonly replicas: number | bigint;
    readonly kind: "identity";
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE. */
    readonly callback?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
}

export interface ServiceSharePrefix {
    readonly owner: string;
    readonly name: string;
    readonly replicas: number | bigint;
    readonly kind: "prefix";
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
}

export interface ServiceStatus {
    readonly process: ProcessState;
    readonly active: ActiveState | null;
    readonly enabled: boolean | null;
    readonly restarts: number | null;
    readonly finished: boolean;
    readonly needs_reload: boolean;
    readonly masked: boolean;
    readonly fragment: string | null;
    readonly drop_ins: ReadonlyArray<string>;
    readonly exited_at?: string | null;
    readonly last?: string | null;
    readonly memory_bytes?: number | bigint | null;
    readonly next?: string | null;
    readonly result?: UnitResult | null;
    readonly since?: string | null;
}

export interface ServingPublished {
    readonly port: number;
    readonly host: string;
    readonly url: string | null;
}

export type SessionState = "starting" | "active" | "idle" | "idle in transaction" | "idle in transaction (aborted)" | "fastpath function call" | "disabled" | "unknown" | (string & Record<never, never>);

export interface SettingChanges {
    readonly reload: ReadonlyArray<string>;
    readonly restart: ReadonlyArray<string>;
    readonly reconnect: ReadonlyArray<string>;
    /** (default: false) */
    readonly loaded: boolean;
    readonly afterReplay?: ReadonlyArray<string>;
}

export type Settlement = SettlementKept | SettlementUnavailable | SettlementName;

export interface SettlementKept {
    readonly kept: SettlementReason;
}

export type SettlementName = "removed" | "absent" | "forgotten" | "released" | "emptied" | (string & Record<never, never>);

export type SettlementReason = SettlementReasonData | SettlementReasonStored | SettlementReasonUnrecorded | SettlementReasonAttached | SettlementReasonShared | SettlementReasonArchived | SettlementReasonProtected | SettlementReasonGranted | SettlementReasonRestoring | SettlementReasonHolding | SettlementReasonCrossed | SettlementReasonMoving | SettlementReasonUnretired | SettlementReasonUnnamed | SettlementReasonStated | SettlementReasonName;

export interface SettlementReasonArchived {
    readonly archived: SettlementReasonArchivedFields;
}

export interface SettlementReasonArchivedFields {
    readonly store: string;
    readonly prefix: string;
}

export interface SettlementReasonAttached {
    readonly attached: ReadonlyArray<string>;
}

export interface SettlementReasonCrossed {
    readonly crossed: ReadonlyArray<string>;
}

export interface SettlementReasonData {
    readonly data: ReadonlyArray<string>;
}

export interface SettlementReasonGranted {
    readonly granted: SettlementReasonGrantedFields;
}

export interface SettlementReasonGrantedFields {
    readonly object: string;
    readonly users: ReadonlyArray<string>;
}

export interface SettlementReasonHolding {
    readonly holding: ReadonlyArray<string>;
}

export interface SettlementReasonMoving {
    readonly moving: ReadonlyArray<string>;
}

export type SettlementReasonName = "declared" | "session" | "ingress" | "ingress-owner" | "recovery" | "transition" | "unidentified" | "auto-remove" | "vanished" | "undeclared" | "ordered" | (string & Record<never, never>);

export interface SettlementReasonProtected {
    readonly protected: string;
}

export interface SettlementReasonRestoring {
    readonly restoring: readonly [string, Retention];
}

export interface SettlementReasonShared {
    readonly shared: string;
}

export interface SettlementReasonStated {
    readonly stated: string;
}

export interface SettlementReasonStored {
    readonly stored: string;
}

export interface SettlementReasonUnnamed {
    readonly unnamed: string;
}

export interface SettlementReasonUnrecorded {
    readonly unrecorded: string | null;
}

export interface SettlementReasonUnretired {
    readonly unretired: string;
}

export interface SettlementUnavailable {
    readonly unavailable: string;
}

export type Severity = "info" | "warning" | "error" | "critical" | (string & Record<never, never>);

export type ShareCredentials = ShareCredentialsLogin | ShareCredentialsKey;

export interface ShareCredentialsKey {
    readonly key: ShareCredentialsKeyFields;
}

export interface ShareCredentialsKeyFields {
    readonly id: string;
    readonly secret: string;
}

export interface ShareCredentialsLogin {
    readonly login: ShareCredentialsLoginFields;
}

export interface ShareCredentialsLoginFields {
    readonly password: string;
}

/** Filesystem that several machines mount over NFS. State it as `storage` of a volume. */
export interface SharedFilesystem {
    readonly id: string;
    /** Disk of this environment, directory of an NFS server outside it, or filesystem of a supplier. */
    readonly source: FilesystemSource;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

export type Side = "above" | "below" | (string & Record<never, never>);

export interface SignalLimit {
    /** Maximum age from receipt. (default: "168h") */
    readonly age: string;
    /** Maximum compressed bytes awaiting export per destination. Oldest deliveries drop first. (default: "268435456") */
    readonly backlog: string;
    /** Maximum total compressed payload bytes. Omit to limit by age alone. */
    readonly size?: string | null;
}

export interface SignalRetention {
    /** (default: {"age":"168h","backlog":"268435456"}) */
    readonly metrics: SignalLimit;
    /** (default: {"age":"168h","backlog":"268435456"}) */
    readonly logs: SignalLimit;
    /** (default: {"age":"168h","backlog":"268435456"}) */
    readonly traces: SignalLimit;
}

export interface Silence {
    readonly definition: string;
    readonly rule: string | null;
    readonly subject: { readonly [key: string]: string };
    readonly until: string;
    readonly created: string;
    readonly reason: string | null;
}

export type Skip = SkipName | StopWithdrawal;

export type SkipName = "missed" | "overlap" | (string & Record<never, never>);

export type SlotState = SlotStateInvalid | SlotStateName;

export interface SlotStateInvalid {
    readonly invalid: string;
}

export type SlotStateName = "active" | "synced" | "inactive" | (string & Record<never, never>);

export interface SnapshotCondition {
    readonly awaiting?: ReadonlyArray<readonly [Data, AwaitedArchive]>;
    readonly fences?: { readonly [key: string]: Fenced };
    readonly idleSince?: string | null;
    readonly updated?: HostUpdate | null;
}

export interface SnapshotEntrance {
    readonly exposure: Exposure;
    readonly hostnames: ReadonlyArray<string>;
    readonly connections?: OpenConnections | null;
    readonly unconnected?: ReadonlyArray<string>;
    readonly withdrawal?: EntranceWithdrawal | null;
}

export interface SnapshotRecord {
    readonly instances: { readonly [key: string]: RecordInstance };
}

export interface SnapshotSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<SurveyedSnapshot>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export type Software = OfferEngine | (string & Record<never, never>);

export type Spacing = "linear" | "logarithmic" | (string & Record<never, never>);

/** Existing machine reached over SSH. The login user must have passwordless sudo. By default, use the private key stored under the machine name. */
export interface Ssh {
    /** Hostname or IP address of the SSH server. */
    readonly host: string;
    /** SSH port. Defaults to 22. */
    readonly port?: number | null;
    /** SSH username. Defaults to `root`. */
    readonly user?: string | null;
}

/** SSH algorithm preferences by category. Empty lists use the engine defaults. */
export interface SshAlgorithms {
    /** (default: []) */
    readonly keyExchange: ReadonlyArray<string>;
    /** (default: []) */
    readonly hostKey: ReadonlyArray<string>;
    /** (default: []) */
    readonly cipher: ReadonlyArray<string>;
    /** (default: []) */
    readonly mac: ReadonlyArray<string>;
    /** (default: []) */
    readonly compression: ReadonlyArray<string>;
}

/** Alternative SSH credentials for signing in to the machine. */
export type SshIdentity = SshIdentitySshAgent | SshIdentitySshCertificate;

/** Authenticate through a local SSH agent. */
export interface SshIdentitySshAgent {
    readonly sshAgent: SshIdentitySshAgentFields;
}

export interface SshIdentitySshAgentFields {
    /** OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent. */
    readonly key?: string | null;
    /** SSH agent socket path. Defaults to `SSH_AUTH_SOCK`. */
    readonly socket?: string | null;
}

/** OpenSSH user certificate for the private key stored under the machine name. */
export interface SshIdentitySshCertificate {
    readonly sshCertificate: SshIdentitySshCertificateFields;
}

export interface SshIdentitySshCertificateFields {
    /** Contents of the OpenSSH user certificate file, usually named `-cert.pub`. */
    readonly certificate: string;
}

export type Stage = "workload" | "service-frontend" | "service" | "network" | (string & Record<never, never>);

export interface Standby {
    readonly receiver: WalReceiverStatus | null;
    readonly is_disconnected: boolean;
    readonly is_paused: boolean;
    readonly replay_backlog_bytes: number | bigint | null;
    readonly replay_delay: number | null;
}

/** PostgreSQL servers that repeat every change of the writer, the one server that apps write to. Each holds all of its data, on a machine of its own. */
export interface Standbys {
    /** Number of standbys. The instance takes one machine more, for the writer. */
    readonly count: number;
    /** Standbys that must have a commit on disk before the app hears that it succeeded, up to `count`. Defaults to 0, where no commit waits and the last ones can be lost with the writer. From 1 on, losing the writer loses no such commit, but writes wait while fewer standbys answer. State fewer than `count`, so that one can fail without stopping them. (default: 0) */
    readonly synchronous: number;
    /** How a standby takes the place of a lost writer. Defaults to `lossless` with `synchronous`, and to `manual` without it. */
    readonly failover?: StandbysFailover | null;
}

/** How a standby takes the place of a lost writer. None does before the former writer is certain to write no more. */
export type StandbysFailover = StandbysFailoverMaxLag | StandbysFailoverName;

/** Let the controller promote the standby that has the most, unless it lacks more of the write-ahead log (WAL) than this, such as `16 MB`. The commits it lacks are lost. What the writer wrote after its last known position is lost too, and this size does not count it. */
export interface StandbysFailoverMaxLag {
    readonly maxLag: string;
}

export type StandbysFailoverName = "manual" | "lossless" | (string & Record<never, never>);

/** When a daemon starts. */
export type Start = "boot" | "login" | "manual" | (string & Record<never, never>);

export interface StateAdoptInput {
    readonly environment: string;
    readonly machine: string;
}

export interface StateAuthorityInput {
    readonly environment: string;
}

export type StateDestination = "local" | Store;

export interface StateHistory {
    readonly environment: string;
    readonly revisions: ReadonlyArray<Committed>;
}

export interface StateHistoryInput {
    readonly environment: string;
    readonly limit?: number | bigint | null;
}

export interface StateInspectInput {
    readonly environment: string;
}

export interface StateMoveInput {
    readonly to: StateDestination;
}

export interface StateRecord {
    readonly basis: string;
    readonly revisions: ReadonlyArray<Committed>;
    readonly pending: DeploymentIdentity | null;
    readonly applied: DeploymentIdentity | null;
    readonly objects: { readonly [key: string]: string };
    readonly records: { readonly [key: string]: InspectionRecord };
    readonly contents: WithheldSnapshot;
    readonly rotation?: Rotated | null;
}

export interface StateRepairInput {
    readonly environment: string;
    readonly machine?: string | null;
}

export interface StateRepairRecovery {
    readonly environment: string;
    readonly machine: string | null;
    readonly pending: DeploymentIdentity | null;
    readonly unrecorded: ReadonlyArray<string>;
    readonly resources: { readonly [key: string]: RequestSettlement };
}

export interface StateSettleInput {
    readonly environment: string;
    readonly request: string;
    /** (default: false) */
    readonly absent?: boolean;
    readonly id?: string | null;
}

export interface StateShareInput {
    readonly readers: string;
}

export interface StateUnlockInput {
    readonly environment: string;
    /** (default: []) */
    readonly addresses?: ReadonlyArray<string>;
}

export interface Statement {
    readonly charges: ReadonlyArray<StatementCharge>;
    /** Charges that nobody reports, and reads that failed. */
    readonly gaps: ReadonlyArray<OfferingGap>;
    readonly balances?: ReadonlyArray<Balance>;
    /** Accounts that pay the charges. A Google Cloud project has several after it moved between them. */
    readonly billingAccountIds?: ReadonlyArray<string>;
    readonly projectBilling?: ProjectBilling | null;
    readonly subscriptions?: ReadonlyArray<Subscription>;
}

export interface StatementCharge {
    readonly chargePeriodStart: string;
    readonly chargeCategory: ChargeCategory;
    readonly billedCost: string;
    readonly billingCurrency: string;
    readonly consumedQuantity: string | null;
    readonly consumedUnit: string | null;
    readonly serviceName: string | null;
    readonly regionId: string | null;
    readonly skuId: string | null;
    readonly resourceId: string | null;
    readonly owner: string | null;
    readonly resourceGroup: string | null;
    readonly subAccountId: string | null;
    readonly chargeDescription: string | null;
    /** (default: false) */
    readonly estimated: boolean;
}

/** Range of addresses that a subnet reaches through a machine of its network. */
export interface StaticRoute {
    readonly to: string;
    /** The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet. */
    readonly via: string;
}

export interface Statistics {
    readonly at: string;
    readonly runs_schedules: boolean;
    readonly queues: ReadonlyArray<QueueStatistics>;
    readonly streams: ReadonlyArray<StreamStatistics>;
    readonly consumer_groups: ReadonlyArray<GroupStatistics>;
    readonly outboxes: ReadonlyArray<OutboxStatistics>;
    readonly workers: ReadonlyArray<WorkerStatistics>;
}

export type StatusStop = "timeout" | StopWithdrawal;

export type Stays = StaysProtected | StaysLent | StaysName;

export interface StaysLent {
    readonly lent: StaysLentFields;
}

export interface StaysLentFields {
    readonly object: string;
    readonly users: ReadonlyArray<string>;
}

export type StaysName = "undeclared" | "data" | "awaited" | "read" | "former" | (string & Record<never, never>);

export interface StaysProtected {
    readonly protected: string;
}

export interface Step {
    readonly weight: number;
    readonly copies: { readonly [key: string]: VersionCopies };
    readonly undecided?: Undecided | null;
}

export type StopWithdrawal = "removed" | "recovery" | (string & Record<never, never>);

export type Storage = StorageIncluded | StorageLocal | StorageAttachmentLimit;

export interface StorageAttachmentLimit {
    readonly "attachment-limit": StorageAttachmentLimitFields;
}

export interface StorageAttachmentLimitFields {
    readonly total_bytes: number | bigint;
    readonly devices: number | null;
}

export type StorageDisposition = "retain" | "delete" | (string & Record<never, never>);

export interface StorageIncluded {
    readonly included: number | bigint;
}

export interface StorageLocal {
    readonly local: number | bigint;
}

/** Existing store for remote state or backups. */
export type Store = StoreAwsS3 | StoreCloudflareR2 | StoreBackblazeB2 | StoreGoogleStorage | StoreAzureBlob | StoreS3Compatible | StorePostgresStore;

/** An existing Amazon S3 bucket. */
export interface StoreAwsS3 {
    readonly "aws.s3": AwsS3;
}

/** Existing Azure Blob Storage container. */
export interface StoreAzureBlob {
    readonly "azure.blob": AzureBlob;
}

/** Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials. */
export interface StoreBackblazeB2 {
    readonly "backblaze.b2": AccountBucket;
}

/** Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials. */
export interface StoreCloudflareR2 {
    readonly "cloudflare.r2": AccountBucket;
}

/** Existing Google Cloud Storage bucket. */
export interface StoreGoogleStorage {
    readonly "google.storage": AccountBucket;
}

/** Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`. */
export interface StorePostgresStore {
    readonly postgresStore: PostgresStore;
}

/** Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`. */
export interface StoreS3Compatible {
    readonly s3Compatible: S3Compatible;
}

export interface StoredBatch {
    readonly sequence: number | bigint;
    readonly received: string;
    readonly batch: Batch;
    readonly traces: ReadonlyArray<string>;
}

export interface StoredSeries {
    readonly name: string;
    readonly unit: string;
    readonly instrument: Instrument;
    readonly resource: { readonly [key: string]: JsonValue };
    readonly attributes: { readonly [key: string]: JsonValue };
    readonly samples: ReadonlyArray<CopyUsageSample>;
}

export interface StoredSignal {
    readonly signal: TelemetrySignal;
    readonly sequence: number | bigint | null;
}

/** A stream with separate retained history and an optional transactional publishing database. */
export interface Stream {
    /** Time to keep an entry, read or not. Defaults to 7 days. (default: "168h") */
    readonly keep: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** The app's PostgreSQL request it publishes from. Omit to use the app's only PostgreSQL request. */
    readonly database?: string | null;
    /** Entries stored together in one partition. `keep` and `size` remove whole partitions. Defaults to 200,000. */
    readonly entriesPerPartition?: number | null;
    /** Type of each record's payload, which the generated connection of each app carries. Without one, a payload is any JSON value. */
    readonly message?: Message | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit. */
    readonly size?: string | null;
}

export interface StreamOrigin {
    readonly group: string;
    readonly position: number | bigint;
}

export interface StreamStatistics {
    readonly name: string;
    readonly paused: boolean;
    readonly retired: boolean;
    readonly next_position: number | bigint;
    readonly partition_size: number | bigint;
    readonly pending: number | bigint;
}

/** SQL schema directory and reconciliation options. */
export interface Structure {
    /** SQL directory relative to the application source. */
    readonly folder: string;
    /** Longest time the app waits for a change of the schema. A change that finds no moment for its lock in that time tries again. Defaults to 3 seconds. (default: "3s") */
    readonly lockTimeout: string;
    /** New names by the former identity of an object as a plan prints it, such as `public.orders.note` or `public.total(integer)`. While a release that knows the former name can still run, both names work. Several former names can lead to one, for environments at different releases. Entries can stay after the rename. (default: {}) */
    readonly renames: Renames;
    /** Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused. (default: {}) */
    readonly allow: StructureAllow;
    /** Tables partitioned by range whose partitions are created ahead of time and dropped by age. The SQL directory declares the table without partitions. (default: {}) */
    readonly partitions: { readonly [key: string]: Partitioning };
}

/** Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused. (default: {}) */
export interface StructureAllow {
    readonly "alter-column-type"?: ReadonlyArray<string>;
    readonly "drop-column"?: ReadonlyArray<string>;
    readonly "drop-schema"?: ReadonlyArray<string>;
    readonly "drop-sequence"?: ReadonlyArray<string>;
    readonly "drop-table"?: ReadonlyArray<string>;
    readonly "drop-type"?: ReadonlyArray<string>;
    readonly "expose-rows"?: ReadonlyArray<string>;
    readonly "restart-sequence"?: ReadonlyArray<string>;
}

export interface Subject {
    readonly service: string;
    readonly name: string;
}

/** Who can reach the IPv6 addresses of a subnet, where the firewall admits them. */
export type SubnetIpv6Access = "internal" | "external" | (string & Record<never, never>);

export interface SubnetSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<SurveyedSubnet>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export interface Subscription {
    readonly id: string;
    readonly name: string | null;
    readonly status: string | null;
    readonly billingCurrency: string | null;
    readonly totalPrice: string | null;
    readonly renewalPrice: string | null;
    /** Time between two charges, such as `1 month`. */
    readonly billingPeriod: string | null;
    readonly isAutoRenewed: boolean | null;
    readonly createdAt: string | null;
    readonly nextBillingAt: string | null;
    readonly expiresAt: string | null;
}

export interface SuggestedArguments {
    readonly environment: string;
    readonly in?: SuggestedPlace | null;
}

export type SuggestedCall = SuggestedCallPlan | SuggestedCallDestroy | SuggestedCallStateInspect | SuggestedCallStateHistory | SuggestedCallStateRepair | SuggestedCallBackupList | SuggestedCallReleaseStatus | SuggestedCallRunResume | SuggestedCallRunCancel;

export interface SuggestedCallBackupList {
    readonly name: "backup-list";
    readonly arguments: SuggestedArguments;
}

export interface SuggestedCallDestroy {
    readonly name: "destroy";
    readonly arguments: SuggestedRemoval;
}

export interface SuggestedCallPlan {
    readonly name: "plan";
    readonly arguments: SuggestedArguments;
}

export interface SuggestedCallReleaseStatus {
    readonly name: "release-status";
    readonly arguments: SuggestedArguments;
}

export interface SuggestedCallRunCancel {
    readonly name: "run-cancel";
    readonly arguments: SuggestedRun;
}

export interface SuggestedCallRunResume {
    readonly name: "run-resume";
    readonly arguments: SuggestedRun;
}

export interface SuggestedCallStateHistory {
    readonly name: "state-history";
    readonly arguments: SuggestedArguments;
}

export interface SuggestedCallStateInspect {
    readonly name: "state-inspect";
    readonly arguments: SuggestedArguments;
}

export interface SuggestedCallStateRepair {
    readonly name: "state-repair";
    readonly arguments: SuggestedArguments;
}

export interface SuggestedPlace {
    readonly directory: string;
}

export interface SuggestedRemoval {
    readonly environment: string;
    readonly delete?: ReadonlyArray<string>;
    readonly in?: SuggestedPlace | null;
    readonly workloads?: boolean;
}

export interface SuggestedRun {
    readonly id: string;
    readonly environment: string;
    readonly in?: SuggestedPlace | null;
}

/** Auto-generated discriminant enum variants */
export type SummaryPhase = "preparing" | "ready" | "removing" | (string & Record<never, never>);

export type SupervisionLiveness = SupervisionLivenessNotify | Live;

/** Longest time between two `WATCHDOG=1` messages of the daemon to systemd, which restarts it after a longer silence. */
export interface SupervisionLivenessNotify {
    readonly notify: string;
}

export type SupervisionReadiness = "notify" | Ready;

export interface SurveyedAddress {
    readonly identity: InventoryObjectIdentity;
    /** (default: {}) */
    readonly location: Location;
    readonly condition: ObservedAssetDetailsCondition;
    readonly observed: ObservedAssetDetailsAddress;
    readonly holder: SurveyedNetworkHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly name?: string | null;
    readonly owner?: string | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export interface SurveyedDisk {
    readonly identity: InventoryObjectIdentity;
    /** (default: {}) */
    readonly location: Location;
    readonly condition: ObservedAssetDetailsCondition;
    readonly observed: ObservedAssetDetailsDisk;
    readonly holder: SurveyedNetworkHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly name?: string | null;
    readonly owner?: string | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export interface SurveyedImage {
    readonly identity: InventoryObjectIdentity;
    /** (default: {}) */
    readonly location: Location;
    readonly condition: ObservedAssetDetailsCondition;
    readonly observed: ObservedAssetDetailsImage;
    readonly holder: SurveyedNetworkHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly name?: string | null;
    readonly owner?: string | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export interface SurveyedMachine {
    readonly identity: InventoryObjectIdentity;
    /** (default: {}) */
    readonly location: Location;
    readonly condition: ObservedAssetDetailsCondition;
    readonly observed: Machine;
    readonly holder: SurveyedNetworkHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly name?: string | null;
    readonly owner?: string | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export interface SurveyedNetwork {
    readonly identity: InventoryObjectIdentity;
    /** (default: {}) */
    readonly location: Location;
    readonly condition: ObservedAssetDetailsCondition;
    readonly observed: ObservedResourceNetwork;
    readonly holder: SurveyedNetworkHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly name?: string | null;
    readonly owner?: string | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export type SurveyedNetworkHolder = SurveyedNetworkHolderAnother | SurveyedNetworkHolderOther | SurveyedNetworkHolderName;

export interface SurveyedNetworkHolderAnother {
    readonly another: string;
}

export type SurveyedNetworkHolderName = "project" | "nobody" | "unrecorded" | (string & Record<never, never>);

export interface SurveyedNetworkHolderOther {
    readonly other: string;
}

export interface SurveyedServer {
    readonly identity: InventoryObjectIdentity;
    /** (default: {}) */
    readonly location: Location;
    readonly condition: ObservedAssetDetailsCondition;
    readonly observed: Server;
    readonly holder: SurveyedNetworkHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly name?: string | null;
    readonly owner?: string | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export interface SurveyedSnapshot {
    readonly identity: InventoryObjectIdentity;
    /** (default: {}) */
    readonly location: Location;
    readonly condition: ObservedAssetDetailsCondition;
    readonly observed: ObservedAssetDetailsSnapshot;
    readonly holder: SurveyedNetworkHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly name?: string | null;
    readonly owner?: string | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export interface SurveyedSubnet {
    readonly identity: InventoryObjectIdentity;
    /** (default: {}) */
    readonly location: Location;
    readonly condition: ObservedAssetDetailsCondition;
    readonly observed: ObservedResourceSubnet;
    readonly holder: SurveyedNetworkHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly name?: string | null;
    readonly owner?: string | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export interface SurveyedZone {
    readonly identity: InventoryObjectIdentity;
    /** (default: {}) */
    readonly location: Location;
    readonly condition: ObservedAssetDetailsCondition;
    readonly observed: PlanZone;
    readonly holder: SurveyedNetworkHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly name?: string | null;
    readonly owner?: string | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export type SuspendTimeout = SuspendTimeoutAfter | "never";

export interface SuspendTimeoutAfter {
    readonly after: string;
}

export interface Swap {
    readonly totalBytes: number | bigint;
    readonly freeBytes: number | bigint;
}

export type SyncState = "async" | "potential" | "sync" | "quorum" | "unknown" | (string & Record<never, never>);

export type SyncStatus = SyncStatusRefused | SyncStatusName;

export type SyncStatusName = "synced" | "progressing" | "out-of-sync" | (string & Record<never, never>);

export interface SyncStatusRefused {
    readonly refused: Refusal;
}

export interface SystemPackages {
    /** (default: []) */
    readonly builder: ReadonlyArray<string>;
    /** (default: []) */
    readonly runtime: ReadonlyArray<string>;
}

export interface TakenSnapshot {
    readonly name: string;
    readonly taken: string;
    readonly isComplete: boolean;
}

export type Target = TargetResource | TargetContainer | TargetNetwork | TargetVolume | TargetProgram;

export interface TargetContainer {
    readonly container: TargetContainerFields;
}

export interface TargetContainerFields {
    readonly machine: string;
    readonly name: string;
    readonly id: string;
}

export interface TargetNetwork {
    readonly network: TargetNetworkFields;
}

export interface TargetNetworkFields {
    readonly machine: string;
    readonly name: string;
    readonly id: string;
}

export interface TargetProgram {
    readonly program: TargetProgramFields;
}

export interface TargetProgramFields {
    readonly cluster: string;
    readonly name: string;
}

export interface TargetResource {
    readonly resource: string;
}

export interface TargetVolume {
    readonly volume: TargetVolumeFields;
}

export interface TargetVolumeFields {
    readonly machine: string;
    readonly name: string;
}

export interface TaskRun {
    readonly purpose: Purpose;
    readonly id: string;
    readonly at: string;
    readonly exit?: Exit | null;
    readonly target?: string | null;
    readonly timeout?: string | null;
}

/** OpenTelemetry collector that receives the metrics, logs and traces of every app. */
export interface Telemetry {
    /** Collector base URL. HTTP exporters append the path for each signal. */
    readonly endpoint: string;
    /** Request headers the collector asks for, such as an API key, each with the name of the secret that holds its value. No plan, state or log shows the value. (default: {}) */
    readonly headers: { readonly [key: string]: string };
    /** Destination of logs. Defaults to the collector. */
    readonly logs?: Otlp | null;
    /** Destination of metrics. Defaults to the collector. */
    readonly metrics?: Otlp | null;
    /** Export transport. Defaults to OTLP over HTTP with binary protobuf. */
    readonly protocol?: OtlpProtocol | null;
    /** Maximum export request size. Defaults to 64 MiB. */
    readonly request?: string | null;
    /** Maximum collector response size. Defaults to 4 MiB. */
    readonly response?: string | null;
    /** Destination of traces. Defaults to the collector. */
    readonly traces?: Otlp | null;
}

export interface TelemetryAlert {
    readonly rule: string;
    readonly subject: { readonly [key: string]: string };
    readonly state: AlertState;
    readonly severity: Severity;
    readonly since: string | null;
    readonly evidence: ThresholdState;
}

export interface TelemetryAlertInput {
    readonly environment: string;
    readonly end?: ReadonlyArray<string>;
    readonly history?: string | null;
    readonly until?: string | null;
    readonly webhook?: string | null;
    /** (default: "10s") */
    readonly webhookTimeout?: string;
}

export interface TelemetryException {
    readonly kind: string | null;
    readonly function: string | null;
    readonly file: string | null;
    readonly frame: string | null;
    readonly message: string | null;
}

export interface TelemetryProbeInput {
    readonly name: string;
    readonly location: string;
    readonly namespace: string;
    readonly environment: string;
    readonly endpoint: string;
    /** (default: "1m") */
    readonly every?: string;
    readonly history?: string | null;
    /** What is asked of an HTTP or HTTPS address, and which statuses are accepted */
    readonly http?: HttpArguments | null;
    readonly timeout?: string | null;
}

export interface TelemetryQueryInput {
    readonly after?: number | bigint | null;
    readonly attributes?: ReadonlyArray<string>;
    readonly baseline?: string | null;
    readonly before?: number | bigint | null;
    readonly checkout?: string | null;
    readonly container?: string | null;
    readonly contains?: string | null;
    readonly deployment?: string | null;
    readonly environment?: string | null;
    readonly event?: string | null;
    readonly history?: string | null;
    readonly host?: string | null;
    readonly instance?: string | null;
    readonly kind?: QueryKind | null;
    readonly limit?: number | null;
    readonly metric?: string | null;
    readonly namespace?: string | null;
    readonly process?: string | null;
    readonly route?: string | null;
    readonly service?: string | null;
    readonly session?: string | null;
    readonly severity?: LogSeverity | null;
    readonly shared?: string | null;
    readonly signal?: TelemetrySignal | null;
    readonly since?: string | null;
    readonly step?: string | null;
    readonly target?: string | null;
    readonly trace?: string | null;
    readonly until?: string | null;
}

export interface TelemetryReleasesInput {
    readonly environment: string;
    readonly history?: string | null;
    /** (default: false) */
    readonly otlp?: boolean;
}

export interface TelemetryRetentionDuration {
    readonly secs: number | bigint;
    readonly nanos: number;
}

export interface TelemetryRetentionInput {
    readonly abandon?: string | null;
    readonly history?: string | null;
    readonly keep?: ReadonlyArray<string>;
}

export interface TelemetryServeInput {
    /** (default: "127.0.0.1:4318") */
    readonly bind?: string;
    readonly history?: string | null;
    readonly inFlight?: number | null;
    readonly otlp?: string | null;
    readonly requestBytes?: string | null;
    readonly requestTimeout?: string | null;
}

export type TelemetrySignal = "metrics" | "logs" | "traces" | (string & Record<never, never>);

export interface TelemetrySloInput {
    readonly objective: string;
    readonly name: string;
    readonly location: string;
    readonly namespace: string;
    readonly environment: string;
    readonly target: number;
    /** (default: []) */
    readonly alerts?: ReadonlyArray<string>;
    /** (default: "1m") */
    readonly every?: string;
    readonly history?: string | null;
    readonly until?: string | null;
    readonly webhook?: string | null;
    /** (default: "10s") */
    readonly webhookTimeout?: string;
    /** (default: "168h") */
    readonly window?: string;
}

export interface Term {
    /** Name of the term in an order. */
    readonly id: string;
    /** Amount of each renewal. */
    readonly amount: number;
    readonly count: number;
    readonly period: RatePeriod;
    /** Amount of the first term, when it differs. */
    readonly firstAmount?: number | null;
}

export interface Terms {
    readonly access: GrantAccess;
    readonly fields: TermsFields;
}

export interface TermsFields {
    readonly accessKeyId?: Encoding;
    readonly app?: Encoding;
    readonly audience?: Encoding;
    readonly authority?: Encoding;
    readonly bucket?: Encoding;
    readonly callback?: Encoding;
    readonly clientId?: Encoding;
    readonly clientSecret?: Encoding;
    readonly database?: Encoding;
    readonly discoveryUrl?: Encoding;
    readonly endpoint?: Encoding;
    readonly forcePathStyle?: Encoding;
    readonly host?: Encoding;
    readonly issuer?: Encoding;
    readonly jwksUrl?: Encoding;
    readonly name?: Encoding;
    readonly password?: Encoding;
    readonly poolUrl?: Encoding;
    readonly port?: Encoding;
    readonly prefix?: Encoding;
    readonly publicUrl?: Encoding;
    readonly readUrl?: Encoding;
    readonly region?: Encoding;
    readonly requestChecksumCalculation?: Encoding;
    readonly scopes?: Encoding;
    readonly secretAccessKey?: Encoding;
    readonly store?: Encoding;
    readonly tls?: Encoding;
    readonly url?: Encoding;
    readonly user?: Encoding;
    readonly value?: Encoding;
}

export type Threshold = ThresholdLimit | ThresholdAbsent;

export interface ThresholdAbsent {
    readonly absent: ThresholdAbsentFields;
}

export interface ThresholdAbsentFields {
    readonly held: TelemetryRetentionDuration;
}

export interface ThresholdLimit {
    readonly limit: Limit;
}

export interface ThresholdState {
    readonly threshold: Threshold;
    readonly latest: readonly [string, number] | null;
}

export interface TierRate {
    /** Quantity from which the amount counts, in the measure of the charge. */
    readonly from: number;
    readonly amount: number;
}

export interface TimeoutSeconds {
    readonly tcp: number | null;
    readonly udp: number | null;
    readonly icmp: number | null;
}

export interface Trace {
    readonly id: string;
    readonly start: string;
    readonly duration_ns: number | bigint;
    readonly spans: ReadonlyArray<TraceSpan>;
    readonly events: ReadonlyArray<TraceEvent>;
}

export interface TraceEvent {
    readonly at: string;
    readonly namespace: string | null;
    readonly environment: string | null;
    readonly service: string | null;
    readonly name: string | null;
    readonly severity: number | null;
    readonly level: string | null;
    readonly span: string | null;
    readonly body: JsonValue;
    readonly exception: TelemetryException | null;
    readonly attributes: { readonly [key: string]: JsonValue };
    readonly checkout?: string | null;
    readonly container?: string | null;
    readonly deployment?: string | null;
    readonly host?: string | null;
    readonly instance?: string | null;
    readonly process?: string | null;
    readonly session?: string | null;
    readonly version?: string | null;
}

export interface TraceSpan {
    readonly id: string;
    readonly parent: string | null;
    readonly depth: number;
    readonly name: string;
    readonly kind: string;
    readonly namespace: string | null;
    readonly environment: string | null;
    readonly service: string | null;
    readonly start: string;
    readonly duration_ns: number | bigint;
    readonly failed: boolean;
    readonly message: string | null;
    readonly attributes: { readonly [key: string]: JsonValue };
    readonly events: ReadonlyArray<TraceEvent>;
    readonly checkout?: string | null;
    readonly container?: string | null;
    readonly deployment?: string | null;
    readonly host?: string | null;
    readonly instance?: string | null;
    readonly process?: string | null;
    readonly session?: string | null;
    readonly version?: string | null;
}

/** Structured data: an object, a list, a number, `null`, or a value that keeps its type. */
export type Tree = TreeValue | null;

/** Structured data: an object, a list, a number, `null`, or a value that keeps its type. */
export type TreeValue = TreeValueObject | TreeValueArray | number | Expression;

/** Data in order. */
export interface TreeValueArray {
    readonly array: ReadonlyArray<Tree>;
}

/** Data by key. */
export interface TreeValueObject {
    readonly object: { readonly [key: string]: Tree };
}

export type Unattended = "workloads" | "rollouts" | "autoscaling" | "pools" | "recovery" | "failover" | "alerts" | (string & Record<never, never>);

export interface UnavailableReading {
    readonly error: string;
}

export type Undecided = UndecidedUntil | "forever";

export interface UndecidedUntil {
    readonly until: string;
}

export type Unfinished = UnfinishedPending | UnfinishedFailed | UnfinishedWithheld | UnfinishedRolling;

export interface UnfinishedFailed {
    readonly failed: Failure<null>;
}

export interface UnfinishedPending {
    readonly pending: Failure<null>;
}

export interface UnfinishedRolling {
    readonly rolling: OpenRollout;
}

export interface UnfinishedWithheld {
    readonly withheld: { readonly [key: string]: Wait };
}

export interface Uninstall {
    readonly units: ReadonlyArray<string>;
    readonly paths: ReadonlyArray<string>;
    readonly docker: DockerCleanup;
}

export type UnitResult = "success" | "resources" | "protocol" | "timeout" | "exit-code" | "signal" | "core-dump" | "watchdog" | "exec-condition" | "oom-kill" | "start-limit-hit" | (string & Record<never, never>);

export interface UnmetCopies {
    readonly desired: number | bigint;
    readonly placed: number | bigint;
    readonly limits: ReadonlyArray<PlacementConflict>;
}

export interface UnmetDemand {
    readonly since: string;
    readonly copies: UnmetCopies;
}

export type Unobserved = UnobservedBehind | UnobservedName;

export interface UnobservedBehind {
    readonly behind: string;
}

export type UnobservedName = "unwatched" | "isolated" | (string & Record<never, never>);

export interface UpInput {
    /** Addresses of the apps, processes, containers, daemons and resources to start, with everything they need. Everything by default (default: []) */
    readonly names?: ReadonlyArray<string>;
    /** Let scheduled processes, daemons and queues run in a checkout that holds a copy, from their next time on (default: false) */
    readonly schedules?: boolean;
}

export interface UpSession {
    readonly revision: string | null;
    readonly settled: boolean;
    readonly components: { readonly [key: string]: Component };
    readonly files: ReadonlyArray<string>;
    readonly telemetry: string | null;
    readonly failure: Failure<null> | null;
}

export type UpdateOutcome = UpdateOutcomeStopped | UpdateOutcomeDeferred | UpdateOutcomeCompleted | UpdateOutcomeRestarted | UpdateOutcomeRestartDue;

export interface UpdateOutcomeCompleted {
    readonly kind: "completed";
}

export interface UpdateOutcomeDeferred {
    readonly kind: "deferred";
    readonly reason: string;
}

export interface UpdateOutcomeRestartDue {
    readonly kind: "restartDue";
}

export interface UpdateOutcomeRestarted {
    readonly kind: "restarted";
}

export interface UpdateOutcomeStopped {
    readonly kind: "stopped";
    readonly reason: string;
    readonly repeats: boolean;
}

/** Packages, files, kernel settings and inbound traffic the engine maintains on this Linux host. */
export interface Upkeep {
    /** Native package names to keep installed. Removing a name leaves its package installed. (default: []) */
    readonly packages: ReadonlyArray<string>;
    /** Plain text files, keyed by absolute host path. Removing a path leaves its file in place. (default: {}) */
    readonly files: { readonly [key: string]: HostFile };
    /** Kernel settings written to the running kernel and kept at boot. Removing a setting clears its boot declaration. (default: {}) */
    readonly sysctls: { readonly [key: string]: string };
    /** Use a host firewall with the same SSH operators and public routes as the provider. Requires nftables and systemd. (default: false) */
    readonly firewall: boolean;
}

export interface Upload {
    readonly on: string;
    readonly versions: number | bigint;
    readonly files: number | bigint;
    readonly bytes: number | bigint;
    readonly missingBytes: number | bigint;
    readonly availableBytes: number | bigint;
}

export interface Usage {
    readonly ownBytes: number | bigint;
    readonly promisedBytes: number | bigint;
}

export interface Validity {
    readonly from: string;
    readonly until: string;
}

export type Verdict = VerdictWithin | VerdictExceeded | VerdictInconclusive;

export interface VerdictExceeded {
    readonly exceeded: ReadonlyArray<VerdictMeasure>;
}

export type VerdictGap = VerdictGapUnread | VerdictGapUndecided | VerdictGapCoarse;

export interface VerdictGapCoarse {
    readonly coarse: VerdictMeasure;
}

export interface VerdictGapUndecided {
    readonly undecided: VerdictMeasure;
}

export interface VerdictGapUnread {
    readonly unread: GapSignal;
}

export interface VerdictInconclusive {
    readonly inconclusive: ReadonlyArray<VerdictGap>;
}

export type VerdictMeasure = VerdictMeasureLatency | VerdictMeasureErrors | VerdictMeasureRestarts;

export interface VerdictMeasureErrors {
    readonly signal: "errors";
    readonly candidate: MeasureInterval;
    readonly stable: MeasureInterval;
    readonly limit: number;
}

export interface VerdictMeasureInterval {
    readonly low: TelemetryRetentionDuration;
    readonly high: TelemetryRetentionDuration;
}

export interface VerdictMeasureLatency {
    readonly signal: "latency";
    readonly percentile: number;
    readonly candidate: VerdictMeasureInterval;
    readonly stable: VerdictMeasureInterval;
    readonly limit: number;
}

export interface VerdictMeasureRestarts {
    readonly signal: "restarts";
    readonly candidate: number | bigint;
    readonly limit: number;
}

export interface VerdictWithin {
    readonly within: ReadonlyArray<VerdictMeasure>;
}

export interface VerifiedRestore {
    readonly relations: number | bigint;
    readonly rows: number | bigint;
    readonly large_objects: number | bigint;
    readonly changed: ReadonlyArray<InventoryDifference>;
    readonly excluded?: ReadonlyArray<ExcludedExtension>;
}

export interface Version {
    readonly files: number | bigint;
    readonly bytes: number | bigint;
    readonly published: string;
    readonly selected: boolean;
    readonly readers: ReadonlyArray<string>;
    readonly keptUntil?: string | null;
}

export interface VersionChange {
    readonly from: string | null;
    readonly to: string | null;
}

export interface VersionCopies {
    readonly candidate: number | bigint;
    readonly stable: number | bigint;
}

export interface VersionPlan {
    readonly backend: string;
    readonly environment: string;
    readonly origin: VersionPlanOrigin;
    readonly basis: string;
    readonly moves: { readonly [key: string]: string };
    readonly apps: { readonly [key: string]: VersionChange };
    readonly selected: ReadonlyArray<string>;
}

export type VersionPlanOrigin = VersionPlanOriginHistory | VersionPlanOriginEnvironment;

export interface VersionPlanOriginEnvironment {
    readonly kind: "environment";
    readonly name: string;
    readonly staying: ReadonlyArray<string>;
}

export interface VersionPlanOriginHistory {
    readonly kind: "history";
    readonly release: OriginRevision | null;
    readonly restores: string;
    readonly source: string | null;
}

/** Machines that can mount a volume at one time. */
export type VolumeAccess = VolumeAccessVersions | VolumeAccessName;

export type VolumeAccessName = "single-machine" | "shared" | (string & Record<never, never>);

/** Let programs on several machines read one published version. Programs change to another version one copy after the other. */
export interface VolumeAccessVersions {
    readonly versions: VolumeVersions;
}

export type VolumeLayout = VolumeLayoutFiles | VolumeLayoutVersions;

export interface VolumeLayoutFiles {
    readonly files: VolumeLayoutFilesFields;
}

export interface VolumeLayoutFilesFields {
    readonly folder: string;
    readonly several: boolean;
}

export interface VolumeLayoutPublished {
    readonly version: string;
    readonly folder: string;
}

export interface VolumeLayoutVersions {
    readonly versions: VolumeLayoutVersionsFields;
}

export interface VolumeLayoutVersionsFields {
    readonly published: VolumeLayoutPublished | null;
}

export interface VolumeMoveInput {
    readonly environment: string;
    readonly volume: string;
    /** (default: false) */
    readonly apply?: boolean;
    /** (default: false) */
    readonly forget?: boolean;
    /** (default: false) */
    readonly withdraw?: boolean;
}

export type VolumeMoveStage = VolumeMoveStageMoved | VolumeMoveStageName;

export interface VolumeMoveStageMoved {
    readonly moved: VolumeMoveStageMovedFields;
}

export interface VolumeMoveStageMovedFields {
    readonly at: string;
}

export type VolumeMoveStageName = "copying" | "following" | (string & Record<never, never>);

export interface VolumeMoveTransfer {
    readonly volume: string;
    readonly from: string;
    readonly to: string;
    readonly course: Course;
    readonly applied: boolean;
    readonly readers: Readers;
    readonly copy?: Upload | null;
}

export type VolumePlace = VolumePlaceDocker | VolumePlaceClaim | VolumePlaceDirectory;

export interface VolumePlaceClaim {
    readonly claim: VolumePlaceClaimFields;
}

export interface VolumePlaceClaimFields {
    readonly uid: string;
}

export interface VolumePlaceDirectory {
    readonly directory: VolumePlaceDirectoryFields;
}

export interface VolumePlaceDirectoryFields {
    readonly storage: string;
    readonly id: string;
    readonly layout: VolumeLayout;
}

export interface VolumePlaceDocker {
    readonly docker: VolumePlaceDockerFields;
}

export interface VolumePlaceDockerFields {
    readonly created: string;
}

export interface VolumePublishInput {
    readonly environment: string;
    readonly volume: string;
    readonly source: string;
    /** (default: false) */
    readonly apply?: boolean;
}

export interface VolumeSelectInput {
    readonly environment: string;
    readonly volume: string;
    readonly version: string;
    /** (default: false) */
    readonly apply?: boolean;
}

export interface VolumeSource {
    readonly volume: string;
    readonly readOnly?: boolean;
    readonly subpath?: string | null;
}

/** Published versions of a volume. Programs read them, and none writes to them. */
export interface VolumeVersions {
    /** Time to keep a version after its last use, such as `30d`. */
    readonly keep: string;
}

export interface VolumeVersionsInput {
    readonly environment: string;
    readonly volume: string;
}

export interface VolumeVersionsListing {
    readonly volume: string;
    readonly versions: { readonly [key: string]: Version };
}

export interface Volumes {
    readonly anonymous?: ReadonlyArray<readonly [MountPoint, AnonymousVolume]>;
    readonly moves?: { readonly [key: string]: Move };
    readonly named?: { readonly [key: string]: NamedVolume };
}

/** Private address space with its subnets and routes. */
export interface Vpc {
    readonly id: string;
    /** Nonoverlapping IPv4 or IPv6 CIDR blocks for the network. A new AWS VPC takes IPv4 blocks from `/16` to `/28`. */
    readonly blocks: readonly [string, ...ReadonlyArray<string>];
    /** Have AWS or Google Cloud pick an IPv6 range for the network, beside its `blocks`. Azure takes one you state in `blocks`. (default: false) */
    readonly ipv6: boolean;
    /** (default: []) */
    readonly subnets: ReadonlyArray<VpcSubnet>;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** SSH source CIDRs for this network, in place of the environment's operators. Required for public SSH on a new provider network when the environment has none. */
    readonly operators?: ReadonlyArray<string>;
    /** Other networks in this environment to peer with. Declare each peering once. */
    readonly peers?: ReadonlyArray<string>;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Provider, account and location of the network. Omit it for a private network that already connects the machines. */
    readonly provider?: NetworkProvider | null;
}

/** Address range of a network, with the machines and routes in it. */
export interface VpcSubnet {
    /** Range of the subnet inside a block of its network. New subnets take `/16` to `/28` at AWS and DigitalOcean, and up to `/29` at Azure and Google Cloud. */
    readonly cidr: string;
    /** Machines with an address in the subnet, and pools whose members get one. A provider's machine joins one subnet. (default: []) */
    readonly machines: ReadonlyArray<string>;
    /** (default: []) */
    readonly routes: ReadonlyArray<StaticRoute>;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** Give the subnet an IPv6 range beside its `cidr`, at AWS or Google Cloud. Google Cloud never takes it back. */
    readonly ipv6?: SubnetIpv6Access | null;
    /** AWS Availability Zone or Google Cloud region of the subnet, required for a new one. Omit it at other providers. */
    readonly location?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** NAT gateway for outbound traffic from this IPv4 subnet. */
    readonly nat?: Nat | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

export type Wait = WaitValues | WaitName;

export type WaitEventType = "Activity" | "Buffer" | "Client" | "Extension" | "IO" | "IPC" | "Lock" | "LWLock" | "Timeout" | "unknown" | (string & Record<never, never>);

export type WaitName = "end" | "success" | "release" | "restore" | (string & Record<never, never>);

export interface WaitValues {
    readonly values: ReadonlyArray<string>;
}

export interface Waiting {
    readonly since: string;
    readonly reason: string;
    readonly awaited: Awaited;
}

export interface WaitingApp {
    readonly since: string;
    readonly missing: { readonly [key: string]: Absence };
    readonly refused: RefusedStart | null;
    readonly failedTasks: ReadonlyArray<string>;
}

export interface WalActivity {
    readonly records: number | bigint;
    readonly bytes: number | bigint;
    readonly full_page_images: number | bigint;
    readonly buffers_full: number | bigint;
    readonly reset: string | null;
}

export type WalReceiverStatus = "starting" | "connecting" | "streaming" | "waiting" | "restarting" | "stopping" | "stopped" | "unknown" | (string & Record<never, never>);

export interface WalSender {
    readonly pid: number;
    readonly application: string | null;
    readonly status: WalSenderStatus | null;
}

export type WalSenderState = "startup" | "backup" | "catchup" | "streaming" | "stopping" | "unknown" | (string & Record<never, never>);

export interface WalSenderStatus {
    readonly client: string;
    readonly state: WalSenderState;
    readonly sync_state: SyncState;
    readonly write_lag: number | null;
    readonly flush_lag: number | null;
    readonly replay_lag: number | null;
    readonly replay_lag_bytes: number | bigint | null;
}

export interface Window {
    readonly opens: string;
    readonly closes: string;
}

export type WithdrawalCause = WithdrawalCauseUnserving | WithdrawalCauseUnreached | WithdrawalCauseRequested | WithdrawalCauseLost | WithdrawalCauseLeaving | WithdrawalCauseUndeclared;

export interface WithdrawalCauseLeaving {
    readonly kind: "leaving";
}

export interface WithdrawalCauseLost {
    readonly kind: "lost";
}

export interface WithdrawalCauseRequested {
    readonly kind: "requested";
    readonly holder: InspectionHolder;
}

export interface WithdrawalCauseUndeclared {
    readonly kind: "undeclared";
}

export interface WithdrawalCauseUnreached {
    readonly kind: "unreached";
    readonly evidence: string;
}

export interface WithdrawalCauseUnserving {
    readonly kind: "unserving";
    readonly evidence: string;
}

export interface WithdrawnData {
    readonly data: Data;
    readonly machines: ReadonlyArray<string>;
    readonly owners: ReadonlyArray<string>;
    readonly outcome: RestoreOutcome;
}

export interface WithheldMaintenance {
    readonly at: string;
    readonly due: string;
    readonly unresolved?: ReadonlyArray<string>;
}

export interface WithheldReplicas {
    readonly desired: DesiredCopies;
    readonly drained?: ReadonlyArray<string>;
    readonly members?: { readonly [key: string]: ReplicasMember };
    readonly places?: { readonly [key: string]: number | bigint };
}

export interface WithheldSnapshot {
    readonly archive_owners?: { readonly [key: string]: string };
    readonly changed_by?: { readonly [key: string]: string };
    readonly checkout?: Checkout | null;
    readonly conditions?: { readonly [key: string]: SnapshotCondition };
    readonly copy?: DataCopy | null;
    readonly declared?: Environment | null;
    readonly draining?: { readonly [key: string]: string };
    readonly entrances?: { readonly [key: string]: SnapshotEntrance };
    readonly former_stores?: { readonly [key: string]: FormerStore };
    readonly hosts?: { readonly [key: string]: string };
    readonly last_runs?: { readonly [key: string]: TaskRun };
    readonly maintenance?: { readonly [key: string]: WithheldMaintenance };
    readonly plans?: { readonly [key: string]: SavedPlan };
    readonly releases?: { readonly [key: string]: Deployments };
    readonly replicas?: { readonly [key: string]: WithheldReplicas };
    readonly rollback_hold?: string | null;
    readonly services?: SnapshotRecord;
    readonly stopped?: string | null;
    readonly volumes?: Volumes;
    readonly writers?: { readonly [key: string]: Replication };
}

export interface WorkerDrain {
    readonly handling_remaining: string;
    readonly remaining: string;
}

export interface WorkerOrigin {
    readonly process: string;
    readonly release: string;
}

export interface WorkerStatistics {
    readonly id: string;
    readonly queue: string;
    readonly group: string | null;
    readonly origin: WorkerOrigin | null;
    readonly replica: string | null;
    readonly version: string | null;
    readonly slots: number;
    readonly settled: number | bigint;
    readonly handled: string;
    readonly handling: ReadonlyArray<string>;
    readonly settling: ReadonlyArray<string>;
    readonly is_leasing: boolean;
    readonly is_leaving: boolean;
    readonly drain: WorkerDrain | null;
}

export interface WorkloadHistory {
    readonly environment: string;
    readonly workload: string;
    readonly runs: ReadonlyArray<WorkloadRun>;
}

export interface WorkloadRun {
    readonly id: string;
    readonly workload: string;
    readonly target: string | null;
    readonly requested: string;
    readonly due: string | null;
    readonly status: WorkloadRunStatus;
}

export interface WorkloadRunInput {
    readonly workload: string;
    readonly environment?: string;
    readonly id?: string | null;
}

export type WorkloadRunStatus = WorkloadRunStatusExited | WorkloadRunStatusStopping | WorkloadRunStatusUnknown | WorkloadRunStatusStarting | WorkloadRunStatusRunning | WorkloadRunStatusSkipped | WorkloadRunStatusQueued;

export interface WorkloadRunStatusExited {
    readonly state: "exited";
    readonly ended: string;
    readonly code: number | null;
    readonly signal: number | null;
    readonly timedOut: boolean;
    readonly output: string | null;
    readonly reason: string | null;
}

export interface WorkloadRunStatusQueued {
    readonly state: "queued";
}

export interface WorkloadRunStatusRunning {
    readonly state: "running";
    readonly began: string;
}

export interface WorkloadRunStatusSkipped {
    readonly state: "skipped";
    readonly reason: Skip;
}

export interface WorkloadRunStatusStarting {
    readonly state: "starting";
    readonly sent: string;
}

export interface WorkloadRunStatusStopping {
    readonly state: "stopping";
    readonly began: string | null;
    readonly reason: StatusStop;
}

export interface WorkloadRunStatusUnknown {
    readonly state: "unknown";
    readonly reason: string;
    readonly output: string | null;
}

export interface WorkloadRunsInput {
    readonly workload: string;
    readonly environment?: string;
    /** (default: 10) */
    readonly limit?: number | bigint;
}

export interface Writers {
    readonly containers: ReadonlyArray<string>;
    readonly daemons: ReadonlyArray<ServiceId>;
}

export interface Written {
    readonly files: ReadonlyArray<string>;
    readonly removed: ReadonlyArray<string>;
    readonly kept: ReadonlyArray<string>;
    readonly refreshed: ReadonlyArray<string>;
}

export interface ZoneSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<SurveyedZone>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export type ZoneVisibility = "public" | "private" | (string & Record<never, never>);

export interface Operations {
    readonly "alert-acknowledge": { readonly input: AlertAcknowledgeInput; readonly output: AlertAcknowledgeReport };
    readonly "alert-list": { readonly input: AlertListInput; readonly output: AlertListReport };
    readonly "alert-silence": { readonly input: AlertSilenceInput; readonly output: AlertSilenceReport };
    readonly apply: { readonly input: ApplyInput; readonly output: ApplyReport };
    readonly "backup-create": { readonly input: BackupCreateInput; readonly output: CreatedArchives };
    readonly "backup-forget": { readonly input: BackupForgetInput; readonly output: FormerContents };
    readonly "backup-list": { readonly input: BackupListInput; readonly output: BackupListBackups };
    readonly "backup-prune": { readonly input: BackupPruneInput; readonly output: Pruned };
    readonly "backup-remove": { readonly input: BackupRemoveInput; readonly output: Removal };
    readonly "backup-restore": { readonly input: BackupRestoreInput; readonly output: RestoreReport };
    readonly "backup-test": { readonly input: BackupTestInput; readonly output: Rehearsal };
    readonly "cluster-recover": { readonly input: ClusterRecoverInput; readonly output: ClusterRecoverRecovery };
    readonly "cluster-rotate": { readonly input: ClusterRotateInput; readonly output: Rotation };
    readonly "cluster-snapshot": { readonly input: ClusterSnapshotInput; readonly output: TakenSnapshot };
    readonly "cluster-status": { readonly input: ClusterStatusInput; readonly output: ClusterReport };
    readonly config: { readonly input: ConfigInput; readonly output: Backend };
    readonly connect: { readonly input: ConnectInput; readonly output: Execution };
    readonly "controller-install": { readonly input: ControllerInstallInput; readonly output: ControllerInstallStatus };
    readonly "controller-remove": { readonly input: ControllerRemoveInput; readonly output: ControllerInstallStatus };
    readonly "controller-status": { readonly input: ControllerStatusInput; readonly output: ControllerInstallStatus };
    readonly "controller-update": { readonly input: ControllerUpdateInput; readonly output: ControllerInstallStatus };
    readonly copy: { readonly input: CopyInput; readonly output: Copied };
    readonly cost: { readonly input: CostInput; readonly output: CostReport };
    readonly "daemon-restart": { readonly input: DaemonRestartInput; readonly output: DaemonReport };
    readonly "daemon-status": { readonly input: DaemonStatusInput; readonly output: DaemonReport };
    readonly "database-promote": { readonly input: DatabasePromoteInput; readonly output: DatabaseSwitchover };
    readonly "database-status": { readonly input: DatabaseStatusInput; readonly output: DatabaseServers };
    readonly delivery: { readonly input: DeliveryInput; readonly output: ReadonlyArray<DeliveryReport> };
    readonly destroy: { readonly input: DestroyInput; readonly output: Retirement };
    readonly drift: { readonly input: DriftInput; readonly output: DriftReport };
    readonly exec: { readonly input: ExecInput; readonly output: Execution };
    readonly generate: { readonly input: GenerateInput; readonly output: Written };
    readonly "grant-list": { readonly input: GrantListInput; readonly output: GrantList };
    readonly "grant-revoke": { readonly input: GrantRevokeInput; readonly output: RevocationReport };
    readonly images: { readonly input: ImagesInput; readonly output: ImageReport };
    readonly init: { readonly input: InitInput; readonly output: InitInstallation };
    readonly inventory: { readonly input: InventoryInput; readonly output: AccountInventory };
    readonly logs: { readonly input: LogsInput; readonly output: Execution };
    readonly "machine-drain": { readonly input: MachineDrainInput; readonly output: MachineReport };
    readonly "machine-fence": { readonly input: MachineFenceInput; readonly output: MachineReport };
    readonly "machine-replace": { readonly input: MachineReplaceInput; readonly output: MachineReplaceReplacement };
    readonly "machine-return": { readonly input: MachineReturnInput; readonly output: MachineReport };
    readonly "machine-status": { readonly input: MachineStatusInput; readonly output: MachineReport };
    readonly maintain: { readonly input: MaintainInput; readonly output: MaintenanceReport };
    readonly metrics: { readonly input: MetricsInput; readonly output: MetricsCollection };
    readonly plan: { readonly input: PlanInput; readonly output: Plan };
    readonly "preview-list": { readonly input: PreviewListInput; readonly output: Listed };
    readonly "preview-remove": { readonly input: PreviewRemoveInput; readonly output: PreviewRemoveRemoved };
    readonly promote: { readonly input: PromoteInput; readonly output: VersionPlan };
    readonly prune: { readonly input: PruneInput; readonly output: PruneRemoved };
    readonly "queue-cancel": { readonly input: QueueCancelInput; readonly output: QueueReport<boolean> };
    readonly "queue-conflicts": { readonly input: QueueConflictsInput; readonly output: QueueReport<{ readonly [key: string]: ConflictingMessage }> };
    readonly "queue-dead": { readonly input: QueueDeadInput; readonly output: QueueReport<{ readonly [key: string]: DeadLetter }> };
    readonly "queue-discard": { readonly input: QueueDiscardInput; readonly output: QueueReport<boolean> };
    readonly "queue-forget": { readonly input: QueueForgetInput; readonly output: QueueReport<boolean> };
    readonly "queue-job": { readonly input: QueueJobInput; readonly output: QueueReport<JobStatus | null> };
    readonly "queue-pause": { readonly input: QueuePauseInput; readonly output: QueueReport<boolean> };
    readonly "queue-release": { readonly input: QueueReleaseInput; readonly output: QueueReport<boolean> };
    readonly "queue-replay": { readonly input: QueueReplayInput; readonly output: QueueReport<Replay> };
    readonly "queue-resolve": { readonly input: QueueResolveInput; readonly output: QueueReport<boolean> };
    readonly "queue-seek": { readonly input: QueueSeekInput; readonly output: QueueReport<GroupChange> };
    readonly "queue-status": { readonly input: QueueStatusInput; readonly output: QueueReport<QueueActivity> };
    readonly "queue-version": { readonly input: QueueVersionInput; readonly output: QueueReport<number | bigint> };
    readonly rebind: { readonly input: RebindInput; readonly output: Rebound };
    readonly reindex: { readonly input: ReindexInput; readonly output: Rebuilt };
    readonly "release-abort": { readonly input: ReleaseAbortInput; readonly output: ReleaseAbortStatus };
    readonly "release-continue": { readonly input: ReleaseContinueInput; readonly output: ReleaseAbortStatus };
    readonly "release-resume": { readonly input: ReleaseResumeInput; readonly output: Resumed };
    readonly "release-status": { readonly input: ReleaseStatusInput; readonly output: ReleaseAbortStatus };
    readonly repeat: { readonly input: RepeatInput; readonly output: Repetition };
    readonly rollback: { readonly input: RollbackInput; readonly output: VersionPlan };
    readonly rotate: { readonly input: RotateInput; readonly output: RotateReport };
    readonly "run-cancel": { readonly input: RunCancelInput; readonly output: RunReport };
    readonly "run-follow": { readonly input: RunFollowInput; readonly output: RunReport };
    readonly "run-resume": { readonly input: RunResumeInput; readonly output: RunReport };
    readonly "state-adopt": { readonly input: StateAdoptInput; readonly output: Adoption };
    readonly "state-authority": { readonly input: StateAuthorityInput; readonly output: AuthorityReport };
    readonly "state-history": { readonly input: StateHistoryInput; readonly output: StateHistory };
    readonly "state-inspect": { readonly input: StateInspectInput; readonly output: Inspection };
    readonly "state-move": { readonly input: StateMoveInput; readonly output: Rewritten };
    readonly "state-repair": { readonly input: StateRepairInput; readonly output: StateRepairRecovery };
    readonly "state-settle": { readonly input: StateSettleInput; readonly output: StateRepairRecovery };
    readonly "state-share": { readonly input: StateShareInput; readonly output: Rewritten };
    readonly "state-unlock": { readonly input: StateUnlockInput; readonly output: ClaimRemoval };
    readonly "telemetry-alert": { readonly input: TelemetryAlertInput; readonly output: ReadonlyArray<TelemetryAlert> };
    readonly "telemetry-probe": { readonly input: TelemetryProbeInput; readonly output: Check };
    readonly "telemetry-query": { readonly input: TelemetryQueryInput; readonly output: QueryReport };
    readonly "telemetry-releases": { readonly input: TelemetryReleasesInput; readonly output: Import };
    readonly "telemetry-retention": { readonly input: TelemetryRetentionInput; readonly output: { readonly [key: string]: TelemetryRetentionDuration } };
    readonly "telemetry-serve": { readonly input: TelemetryServeInput; readonly output: Dashboard };
    readonly "telemetry-slo": { readonly input: TelemetrySloInput; readonly output: ObjectiveReport };
    readonly up: { readonly input: UpInput; readonly output: UpSession };
    readonly "volume-move": { readonly input: VolumeMoveInput; readonly output: VolumeMoveTransfer };
    readonly "volume-publish": { readonly input: VolumePublishInput; readonly output: Publication };
    readonly "volume-select": { readonly input: VolumeSelectInput; readonly output: Publication };
    readonly "volume-versions": { readonly input: VolumeVersionsInput; readonly output: VolumeVersionsListing };
    readonly "workload-run": { readonly input: WorkloadRunInput; readonly output: WorkloadRun };
    readonly "workload-runs": { readonly input: WorkloadRunsInput; readonly output: WorkloadHistory };
}
