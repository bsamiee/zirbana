// Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types.

// --- [OPERATIONS] ----------------------------------------------------------------------

export const PROGRESS_PREFIX = "\u001E";

export type JsonValue = null | boolean | number | bigint | string | readonly JsonValue[] | { readonly [key: string]: JsonValue };

/** Word of a report. An engine newer than this SDK can send one that `Word` leaves out. */
export type LiteralUnion<Word extends string> = Word | (string & Record<never, never>);

export type Absence = LiteralUnion<AbsenceName> | AbsenceUnpinned | AbsenceSuperseded | AbsenceWithheld | AbsenceUnlocated | AbsenceApart | AbsenceUnadmitted | AbsenceUnread;

export interface AbsenceApart {
    readonly apart: AbsenceApartFields;
}

export interface AbsenceApartFields {
    readonly target: string;
    readonly networks: string;
    readonly server: string;
}

export type AbsenceName = "ungranted" | "withdrawn" | "revoked" | "unissued" | "unsealed";

export interface AbsenceSuperseded {
    readonly superseded: AbsenceSupersededFields;
}

export interface AbsenceSupersededFields {
    readonly pin: string;
}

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
    readonly fields: ReadonlyArray<LiteralUnion<Property>>;
}

export interface Accelerators {
    readonly assignable: number;
    readonly devices: { readonly [key: string]: ReadonlyArray<Holder> };
}

export type Access = "read" | "write";

export interface Account {
    readonly name: string;
    readonly isConfirmed: boolean;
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
    readonly objects: ReadonlyArray<AccountInventoryObjectsInventoryObject>;
    readonly unread: ReadonlyArray<ReportUnread>;
}

export interface AccountInventoryObjectsInventoryObject {
    readonly kind: string;
    readonly provider: string;
    readonly account: string | null;
    readonly region: string | null;
    readonly zone: string | null;
    readonly parent: Identity | null;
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

export type Action = "keep" | "check" | "create" | "read" | "adopt" | "update" | "replace" | "remove" | "run";

export type ActiveState = "active" | "activating" | "reloading" | "deactivating" | "inactive" | "failed" | "other";

export interface Activity {
    readonly step: string;
    readonly transfer: Transfer | null;
    readonly since: string;
}

export interface Address {
    readonly network: IpNet;
    readonly scope: LiteralUnion<AddressScope> | null;
    readonly dadFailed?: boolean;
    readonly deprecated?: boolean;
    readonly temporary?: boolean;
    readonly tentative?: boolean;
}

export type AddressFamily = "ipv4" | "ipv6";

export type AddressScope = "global" | "site" | "link" | "host" | "other";

export interface Addressed {
    readonly hostname: string;
    readonly zone: Zone;
    readonly route: AddressedRoute;
}

/** Map a hostname and path to an app process, container, or identity endpoint. */
export interface AddressedRoute {
    /** Process, container, or identity endpoint that receives matching requests. */
    readonly target: AddressedRouteTarget;
    /** Who the route answers. `public` publishes its hostname in the DNS zone. `private` answers over HTTPS at port 8443 of the addresses the entrances have in the environment's networks, and a DNS zone at its provider leads the hostname there. */
    readonly visibility: LiteralUnion<Visibility>;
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
    readonly zone?: Zone | null;
}

/** Process, container, or identity endpoint that receives matching requests. */
export type AddressedRouteTarget = LiteralUnion<AddressedRouteTargetIdentity> | (string & Record<never, never>);

export type AddressedRouteTargetIdentity = "identity";

export interface AdministratorLogin {
    readonly user: string;
    readonly database: string;
    readonly password: LiteralUnion<AdministratorSource>;
}

export type AdministratorSource = "caller" | "secretStore" | "supplier";

/** An IPv4 range, or `runner` for the public address of the computer that applies. */
export type Admission = LiteralUnion<AdmissionRunner> | (IpNet & Record<never, never>);

export type AdmissionRunner = "runner";

export interface Adoption {
    readonly environment: string;
    readonly machine: string;
    readonly sshHostKey: string;
    readonly allocation: string | null;
    readonly changed: boolean;
}

/** Limit on a stored metric of this environment, which `telemetry alert` judges for each series of the metric. */
export interface Alert {
    /** Rule as name=above:limit:held:fresh-for, name=below:limit:held:fresh-for or name=absent:held. The name tells its alerts from those of the other rules. */
    readonly rule: string;
    /** Name of the metric whose series the rule judges. */
    readonly metric: string;
    /** Judge the growth of a counter per second in place of its value. */
    readonly rate: boolean;
    /** Severity for receiver routing. Defaults to warning. */
    readonly severity: LiteralUnion<Severity>;
    /** Service whose series the rule judges. Defaults to every service of the environment. */
    readonly service?: string | null;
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
    readonly active?: boolean;
    readonly limit?: number | null;
    readonly machine?: string | null;
    readonly since?: string | null;
}

export interface AlertListReport {
    readonly machines: ReadonlyArray<readonly [string, History]>;
    readonly unread: ReadonlyArray<Unread>;
}

/** Named destination for firing alerts and their recoveries. */
export interface AlertReceiver {
    readonly name: string;
    readonly transport: AlertTransport;
    /** Lowest severity to send to this receiver. Defaults to info. */
    readonly minimum: LiteralUnion<Severity>;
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
    readonly machines: ReadonlyArray<readonly [string, Silence]>;
    readonly unread: ReadonlyArray<Unread>;
}

export type AlertState = "clear" | "undetermined" | "firing";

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
    readonly power: LiteralUnion<PowerState>;
    readonly lifecycle: ObservationObservedMachineLifecycle;
    readonly disks: ReadonlyArray<MachineDisk>;
}

/** Both versions serve at one weight and are compared. */
export interface Analysis {
    readonly weight: number;
    readonly since: string;
    readonly progress: AnalysisProgress;
    readonly rollback: Rollback;
}

export type AnalysisProgress = LiteralUnion<AnalysisProgressName> | AnalysisProgressPaused;

export type AnalysisProgressName = "comparing" | "promoted";

export interface AnalysisProgressPaused {
    readonly paused: Pause;
}

export interface AnonymousVolume {
    readonly volume: string;
    readonly created: string | null;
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
    /** Resource and process requests keyed by the names the app uses to access them. */
    readonly resources: { readonly [key: string]: Request };
    /** Values the app reads by key, each with the type of its value. An environment can override them. */
    readonly settings: { readonly [key: string]: Expression };
    /** Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process. */
    readonly processes: { readonly [key: string]: AppProcessesProcess };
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

export type AppFilesValue = Expression | ProgramFile;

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
    readonly images: { readonly [key: string]: MachineImage };
}

/** Application process or one-time task. Continuous processes restart after exit. */
export interface AppProcessesProcess {
    /** Run continuously, once per release, as a seed for a new database, on a schedule, or on request. */
    readonly run: AppProcessesProcessRun;
    /** Readiness, liveness and shutdown behavior. */
    readonly keep: Lifecycle;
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
    readonly files?: { readonly [key: string]: AppProcessesProcessFilesValue };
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

export type AppProcessesProcessFilesValue = Expression | ProgramFile;

/** Run continuously, once per release, as a seed for a new database, on a schedule, or on request. */
export type AppProcessesProcessRun = LiteralUnion<AppProcessesProcessRunName> | AppProcessesProcessRunSeed | AppProcessesProcessRunSchedule;

export type AppProcessesProcessRunName = "continuous" | "release" | "manual";

export interface AppProcessesProcessRunSchedule {
    readonly schedule: Schedule;
}

export interface AppProcessesProcessRunSeed {
    readonly seed: string;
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
    readonly image: AppSourceImageImage;
}

/** Prebuilt container image. */
export interface AppSourceImageImage {
    /** Container image reference pinned by digest. */
    readonly reference: string;
}

export interface AppStatus {
    readonly release?: string | null;
    readonly returned?: Returned | null;
    readonly rollout?: OpenRollout | null;
    readonly unmet?: { readonly [key: string]: UnmetDemand };
    readonly verdict?: Verdict | null;
}

export interface Application {
    readonly source: string;
    readonly access: string | null;
    readonly resources: { readonly [key: string]: Resource };
    readonly processes: { readonly [key: string]: Process };
}

export interface Applied {
    readonly plan: Plan;
    readonly release: DeploymentIdentity | null;
    readonly released: ReadonlyArray<string>;
    readonly removed: ReadonlyArray<string>;
    readonly machines: { readonly [key: string]: MachineApplied };
    readonly notes: ReadonlyArray<Note>;
    readonly unfinished: { readonly [key: string]: Unfinished };
    readonly failures: ReadonlyArray<string>;
}

export interface ApplyInput {
    readonly apps?: ReadonlyArray<string>;
    readonly detach?: boolean;
    readonly environment?: string | null;
    readonly handoff?: boolean;
    readonly parallel?: number | bigint | null;
    readonly plan?: string | null;
}

export type ApplyReport = ApplyReportReceipt | ApplyReportApplied | ApplyReportPartialPlan | ApplyReportRemoved | ApplyReportArchiveRemoved | ApplyReportRestored | ApplyReportWithdrawn | ApplyReportDataRestored | ApplyReportServerReturned | ApplyReportFormerDataRemoved;

export interface ApplyReportApplied {
    readonly kind: "applied";
    readonly value: Applied;
}

export interface ApplyReportArchiveRemoved {
    readonly kind: "archiveRemoved";
    readonly value: Removed;
}

export interface ApplyReportDataRestored {
    readonly kind: "dataRestored";
    readonly value: RestoredData;
}

export interface ApplyReportFormerDataRemoved {
    readonly kind: "formerDataRemoved";
    readonly value: Forgotten;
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
    readonly value: ApplyReportRemovedApplied;
}

export interface ApplyReportRemovedApplied {
    readonly outcomes: ReadonlyArray<Outcome>;
    readonly failures: ReadonlyArray<string>;
}

export interface ApplyReportRestored {
    readonly kind: "restored";
    readonly value: Restored;
}

export interface ApplyReportServerReturned {
    readonly kind: "serverReturned";
    readonly value: ReturnedServer;
}

export interface ApplyReportWithdrawn {
    readonly kind: "withdrawn";
    readonly value: Withdrawn;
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
    readonly address: AssetDetailsAddressAddress;
}

export interface AssetDetailsAddressAddress {
    readonly ip: string | null;
    readonly assigned: ReadonlyArray<DiskAttachedAttachment>;
    readonly replaces?: string | null;
}

export interface AssetDetailsDisk {
    readonly disk: Disk;
}

export interface AssetDetailsImage {
    readonly image: Image;
}

export interface AssetDetailsSnapshot {
    readonly snapshot: Snapshot;
}

export interface Attachment {
    readonly range: string;
    readonly address?: string | null;
}

/** Maximum start attempts. Accepts a positive count or `unlimited`. */
export type Attempts = "unlimited" | number;

export interface AuthorityReport {
    readonly environment: string;
    /** Certificates of the environment's own authority in PEM. While another one takes over, both are here */
    readonly certificates: string;
}

/** How controllers recover a lost machine. */
export interface AutomaticRecovery {
    /** Time without contact to most controllers after which the machine counts as lost. Its supplier can confirm it earlier. Defaults to 2 minutes. */
    readonly after: string;
    /** Order a new server when the lost one is gone or does not start again. Servers with a paid term are never ordered this way. Defaults to true. */
    readonly replace: boolean;
}

/** Range of copies whose count follows the use of a program. */
export interface Autoscale {
    /** Fewest copies. With `0`, the program has no copy until a job waits for it, which takes a `queueAge` target. */
    readonly min: number;
    /** Most copies. */
    readonly max: number;
    /** Use that the copies should have on average. The target that takes the most copies decides their count. */
    readonly targets: readonly [ScalingTarget, ...ReadonlyArray<ScalingTarget>];
    /** Time for which fewer copies have to suffice before any stops. Defaults to 5 minutes. More copies start at once. */
    readonly stabilization?: string | null;
}

export type Availability = "offered" | "unknown" | "unavailable";

export type Awaited = "time" | "nextRun" | "action";

export interface AwaitedArchive {
    readonly reservation: string;
    readonly store: Store;
    readonly source: AwaitedSource;
    readonly owners: ReadonlyArray<string>;
}

export interface AwaitedRun {
    readonly workload: string;
    readonly id: string;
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
    /** Throughput of the filesystem. Defaults to `elastic`. */
    readonly throughput: AwsThroughput;
    /** IDs of existing subnets to mount the filesystem from, one per Availability Zone. Leave it out when declared subnets list the machines that mount it. */
    readonly subnets: ReadonlyArray<string>;
    /** IDs of existing security groups, whose rules decide who connects to the filesystem. Leave it out when declared subnets list the machines that mount it. */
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
    /** IDs of existing security groups. Omit to use the default group of the network. */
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
export type AwsThroughput = "elastic" | "bursting" | AwsThroughputProvisioned;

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
    /** Where Azure keeps copies of the files. Defaults to `zone`. */
    readonly redundancy: LiteralUnion<AzureRedundancy>;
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
    readonly security?: LiteralUnion<AzureSecurity> | null;
}

/** Copies of an Azure share within its region. */
export type AzureRedundancy = "zone" | "local";

/** `trusted-launch` starts with Secure Boot and a virtual TPM. `standard` has neither, for unsigned drivers and for machine images. */
export type AzureSecurity = "standard" | "trusted-launch";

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
    /** Default sources for application values, supplier credentials and state credentials. Each unspecified scope uses the process environment. */
    readonly secrets: SecretSources;
    /** Builders of images and the steps they share. An environment can state its own. By default, images are built on the machines that run them. */
    readonly builds: Builds;
    /** Registries that need another connection than HTTPS with a publicly trusted certificate, by the host that images name. `apply` sets up the Docker of each machine for them, and `up` that of this computer. */
    readonly registries: { readonly [key: string]: RegistryConnection };
    /** Default hosted services by resource category. Named environments can override individual categories. */
    readonly hosted: ReadonlyArray<HostedService>;
    /** Configuration for running the backend on the development computer. */
    readonly local: Local;
    /** Apps defined in this backend. Named environments run every app by default. */
    readonly apps: ReadonlyArray<App>;
    /** Named deployment environments, such as staging and production. */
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

export type BackendDelivery = BackendDeliveryGithubDelivery;

export interface BackendDeliveryGithubDelivery {
    readonly "github.delivery": GithubDelivery;
}

export interface BackendStatus {
    readonly backend_type: BackendType;
    readonly state: LiteralUnion<SessionState>;
    readonly wait_event_type: LiteralUnion<WaitEventType> | null;
}

export type BackendType = LiteralUnion<BackendTypeClientBackend> | (string & Record<never, never>);

export type BackendTypeClientBackend = "client backend";

export interface Backup {
    readonly id: string;
    readonly createdAt: string | null;
    readonly bytes: number | bigint | null;
    readonly ready: boolean;
}

export interface BackupCreateBackups {
    readonly archives: ReadonlyArray<Archive>;
    readonly branches?: { readonly [key: string]: string };
    readonly cleared?: { readonly [key: string]: ReadonlyArray<Cleared> };
    readonly continuous?: ReadonlyArray<ServerArchive>;
    readonly copies?: ReadonlyArray<RemovedCopy>;
    readonly excluded?: ReadonlyArray<Exclusion>;
    readonly failures?: ReadonlyArray<BackupCreateBackupsFailuresFailure>;
    readonly former?: ReadonlyArray<FormerArchives>;
    readonly unread?: ReadonlyArray<FormerArchivesUnread>;
}

export interface BackupCreateBackupsFailuresFailure {
    readonly subject: Subject;
    readonly reason: string;
}

export interface BackupCreateInput {
    readonly environment: string;
    readonly database?: Database | null;
    readonly resource?: string | null;
    readonly sanitized?: boolean;
}

export interface BackupForgetInput {
    readonly environment: string;
    readonly id: string;
    readonly out?: string | null;
}

export type BackupKind = "full" | "differential" | "incremental";

export interface BackupListInput {
    readonly environment: string;
    readonly database?: Database | null;
    readonly resource?: string | null;
    readonly sanitized?: boolean;
    readonly versions?: boolean;
}

export interface BackupPruneInput {
    readonly environment: string;
    readonly apply?: boolean;
}

export interface BackupRemoveInput {
    readonly environment: string;
    readonly archive?: string | null;
    readonly database?: string | null;
    readonly instance?: string | null;
    readonly out?: string | null;
    readonly resource?: string | null;
    readonly sanitized?: boolean;
}

export interface BackupRestoreInput {
    readonly environment: string;
    readonly archive?: string | null;
    readonly at?: string | null;
    readonly backup?: string | null;
    readonly database?: string | null;
    readonly instance?: string | null;
    readonly keep_until?: string | null;
    readonly out?: string | null;
    readonly resource?: string | null;
    readonly timeline?: number | null;
    readonly unsent?: ReadonlyArray<string>;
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
    readonly database?: string | null;
    readonly environment?: string;
    readonly instance?: string | null;
    readonly live?: string | null;
    readonly machine?: string | null;
    readonly resource?: string | null;
    readonly timeline?: number | null;
}

/** Store and policy for recovery copies of durable data. */
export interface Backups {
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

/** How long each step is watched, and what it is judged by. */
export interface Bake {
    /** Time both versions serve at least before the next step, such as `10m`. */
    readonly time: string;
    /** How much worse the new version may run. Above a limit the former one returns. Without limits the time alone passes. */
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
    readonly kind: LiteralUnion<BackupKind>;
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
    /** Time between two base backups. Defaults to a day. A recovery replays the log since one of them, so a shorter time makes it faster. */
    readonly every: string;
    /** Time between two full ones, and no less than `every`. Defaults to 7 days. A longer time uploads less, but a recovery reads more base backups, and the store holds expired ones for longer. */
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
    readonly scope: ReviewedReleaseScope;
    readonly parts: { readonly [key: string]: string };
    readonly moves: { readonly [key: string]: string };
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
    readonly awaits_rollouts?: boolean;
    readonly replaces?: ReadonlyArray<string>;
}

export interface Billing {
    readonly includesCreation: boolean;
    readonly minimumSeconds: number | bigint;
    readonly incrementSeconds: number | bigint;
}

export interface BillingPeriod {
    readonly from: string;
    readonly until: string;
}

export type BillingScope = BillingScopeAws | BillingScopeAzure | BillingScopeDigitalocean | BillingScopeGoogle | BillingScopeHostinger;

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
export type Binary = "present" | BinaryFile;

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
    readonly kind?: BootDiskKind | null;
}

/** Type and speed of a disk at AWS, Azure or Google Cloud. */
export interface BootDiskKind {
    /** Name of the type at the provider, such as `io2`, `Premium_LRS` or `pd-ssd`. */
    readonly name: string;
    /** Provisioned IOPS, for a type that takes them. */
    readonly iops?: number | null;
    /** Provisioned throughput in MiB per second, or MB per second at Azure, for a type that takes it. */
    readonly throughput?: number | null;
}

export interface BorrowedObject {
    readonly program: string;
    readonly contract: string;
    readonly fields: ReadonlyArray<LiteralUnion<Property>>;
    readonly access?: LiteralUnion<Access> | null;
    readonly missing?: MissingImport | null;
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
    readonly expires: string | null;
}

/** Object storage bucket with optional sharing, public reads, expiration, and object locks. */
export interface Bucket {
    /** Allow object reads without credentials to everybody who reaches the store. On a machine that is its private addresses alone. Defaults to `false`. */
    readonly public: boolean;
    /** Keep app credentials from deleting or replacing stored objects. Each stays held until `expire`, for 36,500 days at most, even after `lock` is turned off. Defaults to `false`. */
    readonly lock: boolean;
    /** Web origins, such as `https://shop.example.com`, whose pages can read and write objects with a signed URL. Omit to answer no page. */
    readonly origins: ReadonlyArray<string>;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** What a sanitized copy of these objects leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty. */
    readonly copies?: Copies | null;
    /** Expire objects after this many whole days. Omit to keep objects until deleted. */
    readonly expire?: string | null;
    /** Shared bucket name. Omit to create a bucket private to the app. */
    readonly name?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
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
    readonly publicAccessBlock: PublicAccessBlock | null;
    readonly encryption: ReadonlyArray<string> | null;
    readonly unresolved: ReadonlyArray<string>;
}

export interface BucketRestore {
    readonly bucket: string;
    readonly archive: readonly [number, ...ReadonlyArray<number>];
    readonly conditions: RestoreConditions;
    readonly operations: { readonly [key: string]: BucketRestoreOperationsOperation };
}

export type BucketRestoreOperationsOperation = BucketRestoreOperationsOperationAdd | BucketRestoreOperationsOperationReplace | BucketRestoreOperationsOperationRemove;

export interface BucketRestoreOperationsOperationAdd {
    readonly add: BucketRestoreOperationsOperationAddFields;
}

export interface BucketRestoreOperationsOperationAddFields {
    readonly version: string | null;
}

export interface BucketRestoreOperationsOperationRemove {
    readonly remove: BucketRestoreOperationsOperationReplaceFieldsCurrentRevision;
}

export interface BucketRestoreOperationsOperationReplace {
    readonly replace: BucketRestoreOperationsOperationReplaceFields;
}

export interface BucketRestoreOperationsOperationReplaceFields {
    readonly version: string | null;
    readonly current: BucketRestoreOperationsOperationReplaceFieldsCurrentRevision;
}

export interface BucketRestoreOperationsOperationReplaceFieldsCurrentRevision {
    readonly etag: string;
    readonly version: string | null;
    readonly modified: readonly [number | bigint, number] | null;
    readonly properties: readonly [number, ...ReadonlyArray<number>];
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
export type Builder = "local" | BuilderMachine | BuilderBuildkit;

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

export interface BurnRate {
    readonly name: string;
    /** Fraction of the objective's error budget that can be used in both windows. */
    readonly budget: number;
    readonly short: string;
    readonly long: string;
    readonly severity: LiteralUnion<Severity>;
}

export interface BurnRateRule {
    readonly name: string;
    readonly severity: LiteralUnion<Severity>;
    readonly condition: BurnRateRuleConditionBurnRate;
}

export interface BurnRateRuleConditionBurnRate {
    readonly budget: number;
    readonly short: Duration;
    readonly long: Duration;
}

export interface BurnRateState {
    readonly rule: BurnRateRule;
    readonly limit: number;
    readonly burn_rate: number;
    readonly long: ObjectiveReportMeasuredAvailability;
    readonly short: ObjectiveReportMeasuredAvailability;
    readonly state: LiteralUnion<AlertState>;
}

export interface CallerPath {
    readonly caller: string;
    readonly server: string;
    readonly from: string;
    readonly route: Route;
    readonly encryption: LiteralUnion<Encryption>;
    readonly to?: string | null;
}

export interface Capacity {
    readonly size: string;
    readonly nodes: number | null;
    readonly storageBytes: number | bigint | null;
    readonly suspendTimeout?: SuspendTimeout | null;
}

export interface CapturedStream {
    readonly value: CapturedText;
    readonly omittedBytes: number | bigint;
}

export type CapturedText = string | CapturedTextEnds;

export interface CapturedTextEnds {
    readonly first: string;
    readonly last: string;
}

export type Carrier = CarrierMesh | CarrierNetwork | CarrierPeering | CarrierGateway;

export interface CarrierGateway {
    readonly type: "gateway";
    readonly network: string;
    readonly host: string;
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

export interface CarrierPeering {
    readonly type: "peering";
    readonly network: string;
    readonly peer: string;
}

/** Why the former version returns. */
export type Cause = CauseExceeded | CauseFailed | CauseRequested;

export interface CauseExceeded {
    readonly exceeded: ReadonlyArray<CauseExceededExceededMeasure>;
}

export type CauseExceededExceededMeasure = CauseExceededExceededMeasureErrors | CauseExceededExceededMeasureLatency | CauseExceededExceededMeasureRestarts;

export interface CauseExceededExceededMeasureErrors {
    readonly signal: "errors";
    readonly candidate: Interval;
    readonly stable: Interval;
    readonly limit: number;
}

export interface CauseExceededExceededMeasureLatency {
    readonly signal: "latency";
    readonly percentile: number;
    readonly candidate: CauseExceededExceededMeasureLatencyCandidateInterval;
    readonly stable: CauseExceededExceededMeasureLatencyCandidateInterval;
    readonly limit: number;
}

export interface CauseExceededExceededMeasureLatencyCandidateInterval {
    readonly low: Duration;
    readonly high: Duration;
}

export interface CauseExceededExceededMeasureRestarts {
    readonly signal: "restarts";
    readonly candidate: number | bigint;
    readonly limit: number;
}

export interface CauseFailed {
    readonly failed: string;
}

export interface CauseRequested {
    readonly requested: string;
}

/** Certificate authority that issues over ACME, in place of Let's Encrypt. */
export interface CertificateAuthority {
    /** ACME directory URL over HTTPS. */
    readonly directory: string;
    /** Account your team has at the authority. Google Trust Services and ZeroSSL issue to such accounts alone. Omit for an authority that asks for none. */
    readonly externalAccount?: ExternalAccount | null;
}

/** Proof that a hostname is yours, as a certificate authority asks for it. */
export type Challenge = "http" | "dns" | Zone;

export interface Change {
    readonly address: string;
    readonly action: LiteralUnion<Action>;
    readonly reason: Reason;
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
    readonly interruption: LiteralUnion<Interruption>;
    readonly data: LiteralUnion<DataEffect>;
    readonly cost: ReadonlyArray<Charge> | null;
}

export interface ChangedTable {
    readonly database: string;
    readonly schema: string;
    readonly name: string;
}

export interface Charge {
    readonly amount: string;
    readonly currency: string;
    readonly per: string | null;
    /** Rate of what is stored, sent or read, which nobody knows beforehand. A total names it and never adds it up. */
    readonly by_use?: boolean;
}

export type ChargeCategory = "Usage" | "Purchase" | "Tax" | "Credit" | "Adjustment";

export interface Check {
    readonly probe: ProbeIdentity;
    readonly endpoint: string;
    readonly started: string;
    readonly elapsed: Duration;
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
    readonly disk: OsString | null;
    readonly docker: CheckoutDocker | null;
    readonly guest: Docker | null;
    readonly container_ports?: { readonly [key: string]: number };
    readonly databases?: { readonly [key: string]: BranchedDatabase };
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
    readonly removed: ReadonlyArray<EvidenceAttestedHolder>;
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
    /** Enable Cloudflare caching where the origin's response permits it. */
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

/** Kubernetes cluster that can run apps of this environment, with their tasks and volumes. Select it with a placement rule. */
export interface Cluster {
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

/** Cluster your team runs, or K3s that the engine installs. */
export type ClusterDistribution = ClusterDistributionKubernetes | ClusterDistributionK3s;

export interface ClusterDistributionK3s {
    readonly k3s: K3s;
}

export interface ClusterDistributionKubernetes {
    readonly kubernetes: Kubernetes;
}

export interface ClusterRecoverInput {
    readonly environment: string;
    readonly cluster: string;
    readonly snapshot: string;
    readonly apply?: boolean;
}

export interface ClusterRecoverRecovery {
    readonly cluster: string;
    readonly snapshot: string;
    readonly next: string;
    readonly applied: boolean;
    readonly volumes?: ReadonlyArray<string>;
}

export type ClusterRemoval = LiteralUnion<ClusterRemovalNamed> | ClusterRemovalNamespace | ClusterRemovalInstallation | ClusterRemovalLost;

export interface ClusterRemovalInstallation {
    readonly installation: ReadonlyArray<string>;
}

export interface ClusterRemovalLost {
    readonly lost: ReadonlyArray<string>;
}

export type ClusterRemovalNamed = "named";

export interface ClusterRemovalNamespace {
    readonly namespace: string;
}

export interface ClusterReport {
    readonly environment: string;
    readonly clusters: { readonly [key: string]: ClusterStatus };
}

export interface ClusterRotateInput {
    readonly environment: string;
    readonly cluster: string;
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

/** Continuous collection on the machines of an environment. */
export interface Collection {
    /** Time between samples on each machine. */
    readonly every: string;
    /** Receivers on machines of the environment that each hold the whole history. Commands and apps use the first one that answers. Omit when an external telemetry receiver stores the team's history. */
    readonly stores: ReadonlyArray<ObservationStore>;
    /** How long each collecting machine and the team's stores keep observations, and how many bytes of them. */
    readonly keep: SignalRetention;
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
    readonly update: Phase | null;
    readonly activity: Activity | null;
    readonly exception: AppException | null;
    readonly since: string;
}

export type ComputeResource = "cpu" | "memory" | "gpu" | "disk";

export interface Condition {
    readonly awaiting?: ReadonlyArray<readonly [Data, AwaitedArchive]>;
    readonly fences?: { readonly [key: string]: Fenced };
    readonly idleSince?: string | null;
    readonly updated?: HostUpdate | null;
}

export type ConfigInput = Record<string, never>;

export type Confirmation = ConfirmationSupplier | ConfirmationObservers | ConfirmationOperator;

export interface ConfirmationObservers {
    readonly by: "observers";
    readonly observers: number | bigint;
    readonly of: number | bigint;
}

export interface ConfirmationOperator {
    readonly by: "operator";
    readonly holder: EvidenceAttestedHolder;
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
    /** The command and its arguments. Defaults to the target's shell or client */
    readonly command?: ReadonlyArray<string>;
    readonly environment?: string;
    /** Text sent to the command's standard input */
    readonly stdin?: string | null;
}

export interface Connection {
    readonly program: Program;
    readonly instance: string;
}

export type ConnectorStage = "renewing" | "ended";

export type Consumer = ConsumerCurrent | ConsumerRollout | ConsumerServing | ConsumerDraining | ConsumerRecovery | ConsumerJobs | ConsumerUnreadJobs | ConsumerRollback | ConsumerPlan | ConsumerImport;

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

/** Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request. */
export interface Container {
    readonly id: string;
    /** Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time. */
    readonly image: string;
    /** Environment variables passed to the container. */
    readonly env: { readonly [key: string]: Expression };
    /** Container removal policy. Defaults to `stable`. */
    readonly lifetime: Lifetime;
    /** Run continuously or create a fresh container on request. */
    readonly run: LiteralUnion<Run>;
    /** Readiness and shutdown settings. */
    readonly keep: Lifecycle;
    /** Rotation policy for Docker's `json-file` logging driver. */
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
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** Files for the container, by absolute path. State the contents alone, or beside an owner and a mode. */
    readonly files?: { readonly [key: string]: ContainerFilesValue };
    /** Refuse a routed replacement that would have to stop the running container before its successor is ready. */
    readonly keepRunning?: boolean;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Memory requested and limited for this container. Omit for no limit. */
    readonly memory?: string | null;
    /** Named volumes by absolute path in the container. */
    readonly mounts?: { readonly [key: string]: string };
    /** Assigned machine, populated by the placement plan. */
    readonly on?: string | null;
    /** Listening port used by routes and readiness. */
    readonly port?: number | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Time an on-demand container may run before it is stopped. */
    readonly timeout?: string | null;
}

export type ContainerFilesValue = Expression | ProgramFile;

export interface ContainerRemoval {
    readonly owner: string | null;
    readonly stage: LiteralUnion<Stage>;
    readonly status: string | null;
    readonly before: ReadonlyArray<string>;
    readonly volumes: ReadonlyArray<string>;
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
    readonly container: ReadingOfContainerState;
    readonly sample: ReadingOfNullableMeasurements | null;
}

export type Contention = LiteralUnion<ContentionName> | ContentionPort | ContentionVolume | ContentionImageVolume;

export interface ContentionImageVolume {
    readonly imageVolume: string;
}

export type ContentionName = "gpu" | "capacity" | "surge";

export interface ContentionPort {
    readonly port: number;
}

export interface ContentionVolume {
    readonly volume: string;
}

/** Base backups of whole PostgreSQL servers with the write-ahead log (WAL) of every change since, both written by pgBackRest. `lock` does not cover them, but a default retention of the bucket does. The alert `recovery-point-late` fires while changes older than `recoveryPointObjective` are in no archive. */
export interface ContinuousArchiving {
    /** How far back you can return, in whole days such as `14d`. The store also holds the full base backup this time starts from, which is older. */
    readonly keep: string;
    /** Recovery point objective (RPO): the longest time whose changes may be lost with a server. Defaults to 5 minutes. A server with new changes uploads its log at least this often, so a shorter time stores more files. */
    readonly recoveryPointObjective: string;
    /** Copies of whole servers from which a recovery starts, to replay the log from there. */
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
    readonly machines: { readonly [key: string]: MachineStatus };
    readonly silent: { readonly [key: string]: string };
    readonly unmet: { readonly [key: string]: UnmetDemand };
    readonly waiting: { readonly [key: string]: WaitingApp };
    readonly unread: string | null;
}

export interface ControllerRemoveInput {
    readonly environment: string;
    readonly machine: string;
}

export interface ControllerStatusInput {
    readonly environment: string;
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

/** What a sanitized copy of an environment's data, from which a checkout or preview starts, leaves out. */
export interface Copies {
    /** Keys or object names that stay behind, such as `session:*`, as the app writes them. */
    readonly omit: ReadonlyArray<string>;
}

export interface CopyInput {
    readonly source: string;
    /** Time after which all data of this checkout is removed. Kept by default */
    readonly expire?: string | null;
    readonly replace?: boolean;
    /** Addresses of the databases, key-value stores, buckets and volumes to copy. Everything but volumes by default */
    readonly resource?: ReadonlyArray<string>;
    readonly schedules?: boolean;
}

export type CopyMethod = "branch" | "clone" | "restore";

export interface CopyOrder {
    readonly source: ObjectReference;
    readonly point: Point;
    readonly since: string;
    readonly copying: Copying;
    readonly capacity: Capacity;
    readonly network: ServerNetwork | null;
    readonly sources: ReadonlyArray<Source> | null;
    readonly parameters: { readonly [key: string]: string };
    readonly expiresAt: string | null;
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

export type CopyStatus = CopyStatusReady | CopyStatusUnready | CopyStatusEnding;

export interface CopyStatusEnding {
    readonly state: "ending";
    readonly node?: string | null;
}

export interface CopyStatusReady {
    readonly state: "ready";
    readonly node?: string | null;
}

export interface CopyStatusUnready {
    readonly state: "unready";
    readonly obstacle: string;
    readonly node?: string | null;
}

export interface CopyUsage {
    readonly namespace: string | null;
    readonly environment: string | null;
    readonly service: string | null;
    readonly unit: string;
    readonly reading: CopyUsageReadingSample | null;
    readonly checkout?: string | null;
    readonly container?: string | null;
    readonly deployment?: string | null;
    readonly host?: string | null;
    readonly instance?: string | null;
    readonly process?: string | null;
    readonly session?: string | null;
    readonly version?: string | null;
}

export interface CopyUsageReadingSample {
    readonly at: string;
    readonly age: string;
    readonly value: number | null;
    readonly rate: number | null;
}

export interface Copying {
    readonly method: LiteralUnion<CopyMethod>;
    readonly billing: Billing;
    readonly lifetime: string | null;
    readonly recoverable: string | null;
    readonly nests: boolean;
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
    readonly billing: CostReportBilling | null;
}

export interface CostReportBilling {
    readonly dates: RangeOfString;
    readonly accounts: ReadonlyArray<CostReportBillingAccountsAccount>;
    readonly unread: ReadonlyArray<string>;
}

export interface CostReportBillingAccountsAccount {
    readonly scope: BillingScope;
    readonly resources: ReadonlyArray<string>;
    readonly evidence: ReadingOfStatement;
}

export interface Coverage {
    readonly databases: ReadonlyArray<Database>;
    readonly resources: ReadonlyArray<string>;
    readonly excluded: ReadonlyArray<Exclusion>;
}

/** Build settings for a Rust crate and its executable. */
export interface Crate {
    /** Path of the project relative to the repository root. */
    readonly path: string;
    /** Cache directories relative to the repository root, preserved between builds. */
    readonly cache: ReadonlyArray<string>;
    /** Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`. */
    readonly env: { readonly [key: string]: Expression };
    /** Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable. */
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

export type Current = CurrentAbsent | CurrentServing | CurrentExternal | CurrentExited | CurrentCompleted;

export interface CurrentAbsent {
    readonly state: "absent";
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
    readonly endpoint: string;
    readonly login: string | null;
    readonly owner: string;
    readonly account: Account | null;
    readonly schema: LiteralUnion<SchemaAuthority> | null;
    readonly changes: ReadonlyArray<string>;
    readonly deniedPrefix: string | null;
    readonly refused: { readonly [key: string]: string };
    readonly state: "external";
}

export interface CurrentServing {
    readonly source: string | null;
    readonly container: string | null;
    readonly ports: ReadonlyArray<Published>;
    readonly restarts: number;
    readonly since: string;
    readonly state: "serving";
}

export interface Cutoff {
    readonly earliest: string;
    readonly latest: string;
}

/** Native service managed by launchd on macOS or systemd on Linux. */
export interface Daemon {
    readonly id: string;
    /** Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there. */
    readonly command: readonly [string, ...ReadonlyArray<string>];
    /** Executable source. Defaults to a program already installed on the host. */
    readonly binary: Binary;
    /** Service manager scope. Defaults to the user scope locally and system scope in named environments. */
    readonly scope: LiteralUnion<Scope>;
    /** Process environment. The default `PATH` is used unless overridden here. */
    readonly env: { readonly [key: string]: Expression };
    /** Resource limits for the daemon. */
    readonly limits: Limits;
    /** Startup, restart, readiness, liveness and shutdown settings. */
    readonly keep: Supervision;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest. */
    readonly after?: ReadonlyArray<string>;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Working directory. Defaults to the engine directory for the service's scope. */
    readonly cwd?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change. */
    readonly files?: { readonly [key: string]: DaemonFilesValue };
    /** File limits for launchd on macOS. Omit on Linux, where the journal controls retention. */
    readonly logs?: Logs | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Assigned machine, populated by the placement plan. */
    readonly on?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Run the command to completion on a calendar instead of running as a continuous service. */
    readonly schedule?: Schedule | null;
    /** Time a scheduled command may run before it is stopped. */
    readonly timeout?: string | null;
    /** Username for a system service. Defaults to `root`. */
    readonly user?: string | null;
}

export type DaemonAction = "status" | "restart";

export type DaemonFilesValue = Expression | ProgramFile;

export interface DaemonRestartInput {
    readonly name: string;
    readonly environment?: string;
    readonly machine?: string | null;
}

export interface DaemonRestartReport {
    readonly action: LiteralUnion<DaemonAction>;
    readonly name: string;
    readonly environment: string;
    readonly machine: string | null;
    readonly instances: ReadonlyArray<Installation>;
}

export interface DaemonStatusInput {
    readonly name: string;
    readonly environment?: string;
    readonly machine?: string | null;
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

export type DataEffect = "none" | "retained" | "copied" | "rewritten" | "deleted" | "unknown";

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
    readonly role: LiteralUnion<DatabaseRole>;
    readonly failureDomain?: string | null;
}

export interface DatabasePromoteInput {
    readonly environment: string;
    readonly instance: string;
    readonly apply?: boolean;
    readonly max_lag?: string | null;
    readonly to?: string | null;
}

export interface DatabaseReport<T> {
    readonly database: Database;
    readonly result: T;
}

export type DatabaseRole = "writer" | "standby" | "joining";

export interface DatabaseServer {
    readonly writes: boolean;
    readonly lagBytes?: number | bigint | null;
    readonly machine?: string | null;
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
    readonly engine: LiteralUnion<EntryChangeKeyValueEngine>;
    readonly captured: string;
    readonly image: string;
}

export interface DeadLetter {
    readonly id: string;
    readonly attempt: number;
    readonly cause: LiteralUnion<DeadLetterCause>;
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

export type DeadLetterCause = "cancelled" | "failed" | "attempts" | "expired" | "diverged" | "invalid";

export interface Decision {
    readonly environment: string;
    readonly address: string;
    readonly request: string;
    readonly settlement: RequestSettlement;
    readonly risk: string | null;
}

export type DefaultAlert = "route-unreachable" | "backup-late" | "recovery-point-late" | "certificate-expiring" | "machine-silent" | "collection-late" | "disk-full" | "dead-job" | "relay-stuck" | "restart-loop" | "database-unreachable" | "rehearsal-late" | "drift" | "duty-failing" | "controller-silent" | "demand-unmet";

export type DefinitionPointerSegment = number | bigint | string;

export interface DefinitionRefusal {
    readonly at: DefinitionSite;
    readonly reason: string;
    readonly related: ReadonlyArray<DefinitionSite>;
}

export interface DefinitionSite {
    readonly subject: DefinitionSubject;
    readonly field: ReadonlyArray<DefinitionPointerSegment>;
}

export type DefinitionSubject = LiteralUnion<DefinitionSubjectName> | DefinitionSubjectDeclared;

export interface DefinitionSubjectDeclared {
    readonly declared: string;
}

export type DefinitionSubjectName = "backend" | "local";

export interface Delivery {
    readonly delivery: string;
    readonly queued: string;
    readonly attempts: number;
    readonly completedParts: number;
    readonly inDoubt: boolean;
    readonly state: DeliveryState;
}

export interface DeliveryInput {
    readonly action?: DeliveryInputAction | null;
    readonly branch?: string | null;
    readonly environment?: string | null;
    readonly from?: string | null;
    readonly preview?: string | null;
    readonly previewFor?: string | null;
    readonly repository?: string | null;
}

export type DeliveryInputAction = DeliveryInputActionName | DeliveryInputActionPreview | DeliveryInputActionPipeline;

export type DeliveryInputActionName = "plan" | "promote" | "drift" | "report";

export interface DeliveryInputActionPipeline {
    readonly pipeline: DeliveryInputActionPipelineFields;
}

export interface DeliveryInputActionPipelineFields {
    readonly engineRepository?: string | null;
    readonly engineRun?: number | bigint | null;
    readonly engineVersion?: string | null;
    readonly language?: Language | null;
    readonly noDefinition?: boolean;
    readonly runner?: string | null;
    readonly schedule?: string | null;
}

export interface DeliveryInputActionPreview {
    readonly preview: DeliveryInputActionPreviewFields;
}

export interface DeliveryInputActionPreviewFields {
    readonly number: number | bigint;
}

export type DeliveryReport = DeliveryReportWorkflow | DeliveryReportPlan | DeliveryReportPreview | DeliveryReportDrift | DeliveryReportApplied | DeliveryReportPartialPlan | DeliveryReportRemoved;

export interface DeliveryReportApplied {
    readonly kind: "applied";
    readonly value: Applied;
}

export interface DeliveryReportDrift {
    readonly kind: "drift";
    readonly value: Report;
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
    readonly value: Summary;
}

export interface DeliveryReportRemoved {
    readonly kind: "removed";
    readonly value: ApplyReportRemovedApplied;
}

export interface DeliveryReportWorkflow {
    readonly kind: "workflow";
    readonly value: { readonly [key: string]: JsonValue };
}

export type DeliveryState = DeliveryStatePending | DeliveryStateSending | DeliveryStateRefused | DeliveryStateSuppressed | DeliveryStateAccepted;

export interface DeliveryStateAccepted {
    readonly kind: "accepted";
    readonly at: string;
    readonly receipt: string;
}

export interface DeliveryStatePending {
    readonly kind: "pending";
    readonly retryAt: string;
    readonly failure: string | null;
    readonly notice: Notice;
}

export interface DeliveryStateRefused {
    readonly kind: "refused";
    readonly retryAt: string;
    readonly failure: string;
    readonly notice: Notice;
}

export interface DeliveryStateSending {
    readonly kind: "sending";
    readonly until: string;
    readonly notice: Notice;
}

export interface DeliveryStateSuppressed {
    readonly kind: "suppressed";
    readonly at: string;
    readonly failure: string | null;
}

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
    readonly revision: Revision;
    readonly ended: string | null;
    readonly signals: ReadonlyArray<StoredSignal>;
}

export interface DeploymentIdentity {
    readonly revision: Revision;
    readonly fingerprint: string;
    readonly publication?: string | null;
    readonly restores?: string | null;
    readonly reviewed?: ReviewedRelease | null;
    readonly source?: string | null;
}

export interface Deployments {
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
    readonly delete?: ReadonlyArray<string>;
    readonly out?: string | null;
    readonly workloads?: boolean;
}

export type DestroyReport = DestroyReportReceipt | DestroyReportPlan | DestroyReportRemoved;

export interface DestroyReportPlan {
    readonly kind: "plan";
    readonly value: Retirement;
}

export interface DestroyReportReceipt {
    readonly kind: "receipt";
    readonly value: RunHandle;
}

export interface DestroyReportRemoved {
    readonly kind: "removed";
    readonly value: ApplyReportRemovedApplied;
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

export type Direction = DirectionAdvancing | DirectionReturning;

export interface DirectionAdvancing {
    readonly advancing: DirectionAdvancingFields;
}

export interface DirectionAdvancingFields {
    readonly weight: number;
    readonly rollback: Rollback;
}

export interface DirectionReturning {
    readonly returning: Cause;
}

export interface Disk {
    readonly bytes: number | bigint | null;
    readonly attached: ReadonlyArray<DiskAttachedAttachment>;
    readonly default_interface?: string | null;
    readonly kind?: DiskKind | null;
}

export interface DiskActivity {
    readonly reads: number | bigint | null;
    readonly readBytes: number | bigint;
    readonly writes: number | bigint | null;
    readonly writtenBytes: number | bigint;
    readonly number?: string | null;
}

export interface DiskAttachedAttachment {
    readonly machine: string;
    readonly interface: string | null;
    readonly device?: GuestDevice | null;
    readonly location?: ObservationLocation | null;
}

export type DiskFilesystem = "ext4" | "xfs";

export interface DiskKind {
    readonly name: string;
    readonly iops?: number | null;
    readonly throughput?: number | null;
}

/** Azure resource group or Incus storage pool that holds the disk. */
export type DiskPlacement = DiskPlacementResourceGroup | DiskPlacementStoragePool;

export interface DiskPlacementResourceGroup {
    readonly resourceGroup: string;
}

export interface DiskPlacementStoragePool {
    readonly storagePool: string;
}

export type DiskRetention = "retain" | "delete";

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
    readonly source: SnapshotSource;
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

/** Configuration for Docker on the development computer. */
export interface Docker {
    /** Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default. */
    readonly cpus?: number | null;
    /** Memory for the Linux guest on macOS. Omit to use Lima's default. */
    readonly memory?: string | null;
    /** Automatic Docker startup policy. Omit to start Docker on first use. */
    readonly start?: "login" | null;
}

export type DockerCleanup = LiteralUnion<DockerCleanupName> | DockerCleanupNeeded;

export type DockerCleanupName = "absent" | "foreign" | "removed";

export interface DockerCleanupNeeded {
    readonly needed: ReadonlyArray<string>;
}

/** A Dockerfile and its context, build arguments and secrets. */
export interface Dockerfile {
    /** Path of the Dockerfile relative to the repository root. */
    readonly path: string;
    /** Further inputs by the name that `FROM` and `COPY --from` read. A name the Dockerfile uses for an image or a stage takes its place. */
    readonly contexts: { readonly [key: string]: BuildContext };
    /** Build arguments read by `ARG` instructions. They take what is known before anything starts, such as settings and public URLs. Everyone who can read the image can read them, so mount a private value in `secrets`. */
    readonly env: { readonly [key: string]: Expression };
    /** Private values by the ID that `RUN --mount=type=secret` reads. The image keeps none of them. A `secret` without a name reads the entry with the name of the ID. */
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

export type Drain = "requested" | "acknowledged";

export interface DriftInput {
    readonly environment: string;
}

export interface Duration {
    readonly secs: number | bigint;
    readonly nanos: number;
}

export type Duty = "runs" | "restores" | "rollouts" | "machines" | "clusters" | "failovers" | "entrances" | "addresses" | "grants" | "controllers" | "drift" | "repair" | "scaling" | "commands" | "queues" | "backups" | "sanitized-archives" | "rehearsals" | "partitions" | "databases";

export type Edge = EdgeCloudflareTunnel;

export interface EdgeCloudflareTunnel {
    readonly "cloudflare.tunnel": CloudflareTunnel;
}

export type Effect = LiteralUnion<EffectUnits> | EffectContainer | EffectNetwork | EffectMachine | EffectHost | EffectRecords | EffectObject | EffectOrder | EffectStorage | EffectProgram | EffectClaim | EffectCluster | EffectAbandoned;

export interface EffectAbandoned {
    readonly abandoned: string;
}

export interface EffectClaim {
    readonly claim: VolumeClaimRemoval;
}

export interface EffectCluster {
    readonly cluster: ClusterRemoval;
}

export interface EffectContainer {
    readonly container: ContainerRemoval;
}

export interface EffectHost {
    readonly host: HostCleanup;
}

export interface EffectMachine {
    readonly machine: ProviderImpact;
}

export interface EffectNetwork {
    readonly network: NetworkRemoval;
}

export interface EffectObject {
    readonly object: string | null;
}

export interface EffectOrder {
    readonly order: EffectOrderFields;
}

export interface EffectOrderFields {
    readonly object: ObjectReference;
    readonly is_adopted: boolean;
    readonly found: string | null;
    readonly machine: ProviderImpact | null;
}

export interface EffectProgram {
    readonly program: ProgramRemoval;
}

export interface EffectRecords {
    readonly records: ReadonlyArray<RecordSetFields>;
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

export type EffectUnits = "units";

export type Encoding = "text" | "secret" | "port" | "flag" | "integer";

export type Encryption = "local" | "mesh" | "tls" | "unverified" | "none";

export interface Endpoint {
    readonly host: string;
    readonly port: number;
    readonly role: LiteralUnion<Role>;
    readonly private: boolean | null;
    readonly pooled?: boolean;
}

export type Enforcement = "supported" | "requested" | "recoverable" | "unsupported";

/** Machine that receives requests at addresses other than its own, as behind address translation or a load balancer. */
export interface Entrance {
    readonly machine: string;
    /** Stable IPv4 and IPv6 addresses that DNS records lead to, in place of the public addresses of the machine. */
    readonly addresses: readonly [string, ...ReadonlyArray<string>];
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

export type EntryChange = EntryChangePostgres | EntryChangeRecovery | EntryChangeKeyValue | EntryChangeBucket | EntryChangeVolume | EntryChangeClaim;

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
    readonly engine: LiteralUnion<EntryChangeKeyValueEngine>;
    readonly volume: string;
    readonly created: string | null;
    readonly currentKeys: number | bigint;
    readonly archivedKeys: number | bigint;
    readonly capacity: EntryChangeKeyValueCapacity;
}

export type EntryChangeKeyValueCapacity = EntryChangeKeyValueCapacitySufficient | EntryChangeKeyValueCapacityExhausted | EntryChangeKeyValueCapacityEvicting;

export interface EntryChangeKeyValueCapacityEvicting {
    readonly kind: "evicting";
    readonly limit: number | bigint;
}

export interface EntryChangeKeyValueCapacityExhausted {
    readonly kind: "exhausted";
    readonly limit: number | bigint;
}

export interface EntryChangeKeyValueCapacitySufficient {
    readonly kind: "sufficient";
}

export type EntryChangeKeyValueEngine = "valkey" | "redis";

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
    /** Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default. */
    readonly postgres: { readonly [key: string]: SettingValue };
    /** Machines available to this environment. Each machine belongs to one environment. */
    readonly machines: ReadonlyArray<EnvironmentMachinesMachine>;
    /** What controllers do when a machine is lost. State `manual` to leave each act to a person. */
    readonly recovery: EnvironmentRecovery;
    /** Disks owned independently of any machine. */
    readonly disks: ReadonlyArray<EnvironmentDisksDisk>;
    /** Filesystems that several machines of this environment mount over NFS. */
    readonly sharedFilesystems: ReadonlyArray<SharedFilesystem>;
    /** Named storage mounted by processes, containers and service instances. */
    readonly volumes: ReadonlyArray<LocalVolumesVolume>;
    /** Copies of disks. */
    readonly snapshots: ReadonlyArray<DiskSnapshot>;
    /** Public addresses owned independently of any machine. */
    readonly addresses: ReadonlyArray<ReservedAddress>;
    /** Images captured from machines. */
    readonly images: ReadonlyArray<EnvironmentImagesMachineImage>;
    /** Recorded machines to retire explicitly. Removing a machine from `machines` leaves it in place. */
    readonly retireMachines: ReadonlyArray<RetireMachine>;
    /** BigQuery table that receives the Cloud Billing export of each Google Cloud project, by project ID. `cost` reads the charges of the project there. */
    readonly billingExports: { readonly [key: string]: string };
    /** Private address spaces, subnet membership and static routes. Each network has its own routing table. */
    readonly networks: ReadonlyArray<Vpc>;
    /** Hosted service overrides by resource category. Categories omitted here inherit the backend defaults. */
    readonly hosted: ReadonlyArray<HostedService>;
    /** Secret source overrides for this environment, inheriting other scopes from the backend. */
    readonly secrets: SecretSources;
    /** Overrides for default self-hosted service implementations. */
    readonly selfHosted: ReadonlyArray<LiteralUnion<SelfHostedService>>;
    /** Builders and shared steps of this environment. What it leaves out comes from the backend's `builds`. */
    readonly builds: Builds;
    /** Named service instances that can serve requests from more than one app. */
    readonly instances: ReadonlyArray<Instance>;
    /** Explicit workload and service placement rules. Omit a rule to let the engine choose placement. */
    readonly place: ReadonlyArray<Place>;
    /** Explicit hostname and path mappings for app processes, containers, and identity endpoints. */
    readonly routes: ReadonlyArray<AddressedRoute>;
    /** Prometheus endpoints to scrape while observing the environment. */
    readonly prometheus: ReadonlyArray<Scrape>;
    /** Limits on stored metrics, which `telemetry alert` judges. */
    readonly alerts: ReadonlyArray<Alert>;
    /** Destinations for environment alerts, routed by severity. The last declaration of a receiver name takes effect. */
    readonly receivers: ReadonlyArray<AlertReceiver>;
    /** Shares of probes or requests that have to be answered well, and their burn rate rules. */
    readonly objectives: ReadonlyArray<Objective>;
    /** Settings of one app that differ here, and the objects its requests are bound to. */
    readonly overrides: ReadonlyArray<Override>;
    /** Objects that environments of other backends can use. */
    readonly grants: ReadonlyArray<Grant>;
    /** Containers deployed in this environment. */
    readonly containers: ReadonlyArray<LocalContainersContainer>;
    /** Programs to run under the host service manager. */
    readonly daemons: ReadonlyArray<LocalDaemonsDaemon>;
    /** Apps to run in this environment. Omit to run every app in the backend. An empty list runs none, beside the containers and daemons. */
    readonly apps?: ReadonlyArray<string> | null;
    /** Destination and schedule of recovery copies of databases, key-value stores, buckets, and volumes. */
    readonly backup?: Backups | null;
    /** Kubernetes clusters available to processes of this environment. */
    readonly clusters?: ReadonlyArray<Cluster>;
    /** Collect metrics, container output and service journals on each machine continuously. Alerts, objectives over requests, limits of a rollout and ranges of copies by use collect them by themselves. */
    readonly collection?: Collection | null;
    /** Entrances that receive the requests for all routes in this environment. */
    readonly ingress?: Ingress | null;
    /** Label added to route subdomains so environments can share a DNS zone. */
    readonly label?: string | null;
    /** Machines that the engine orders while the others lack room, and retires once the work fits without them. */
    readonly machinePools?: ReadonlyArray<MachinePool>;
    /** Recurring window for security and Docker updates and the reboots they require. */
    readonly maintenance?: Maintenance | null;
    /** Encrypted network that the machines of this environment join. Defaults to the backend's `mesh`. */
    readonly mesh?: Mesh | null;
    /** Placement, lifetime, and default rules of unattended monitoring. */
    readonly monitoring?: Monitoring | null;
    /** SSH source CIDRs for host and provider firewalls. A network with its own operators uses those instead. */
    readonly operators?: ReadonlyArray<IpNet>;
    /** Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`. */
    readonly registry?: string | null;
    /** Override the telemetry collector for this environment. */
    readonly telemetry?: Telemetry | null;
    /** Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it. */
    readonly zone?: Zone | null;
}

/** Block storage that outlives its machine. */
export interface EnvironmentDisksDisk {
    readonly id: string;
    /** Machine to attach the disk to. It also selects the provider account and location. */
    readonly on: string;
    /** Keep the disk in the machine's location without attaching it. */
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
    readonly filesystem?: LiteralUnion<DiskFilesystem> | null;
    /** Type of a new disk. Omit for `gp3` at AWS, `Standard_LRS` at Azure and `pd-standard` at Google Cloud. */
    readonly kind?: BootDiskKind | null;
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

/** Machine image captured from a boot disk. */
export interface EnvironmentImagesMachineImage {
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

/** Machine available for deployment in an environment. */
export interface EnvironmentMachinesMachine {
    readonly id: string;
    /** Server at a provider, or an existing machine reached over SSH. */
    readonly capacity: EnvironmentMachinesMachineCapacity;
    /** SSH login, authentication, host verification, routing, and connection settings. */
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

/** Server at a provider, or an existing machine reached over SSH. */
export type EnvironmentMachinesMachineCapacity = EnvironmentMachinesMachineCapacitySsh | EnvironmentMachinesMachineCapacityDigitaloceanDroplet | EnvironmentMachinesMachineCapacityAwsEc2 | EnvironmentMachinesMachineCapacityAzureVirtualMachine | EnvironmentMachinesMachineCapacityGoogleCompute | EnvironmentMachinesMachineCapacityHostingerVps | EnvironmentMachinesMachineCapacityIncusMachine;

export interface EnvironmentMachinesMachineCapacityAwsEc2 {
    readonly "aws.ec2": AwsEc2;
}

export interface EnvironmentMachinesMachineCapacityAzureVirtualMachine {
    readonly "azure.virtualMachine": AzureVirtualMachine;
}

export interface EnvironmentMachinesMachineCapacityDigitaloceanDroplet {
    readonly "digitalocean.droplet": DigitaloceanDroplet;
}

export interface EnvironmentMachinesMachineCapacityGoogleCompute {
    readonly "google.compute": GoogleCompute;
}

export interface EnvironmentMachinesMachineCapacityHostingerVps {
    readonly "hostinger.vps": HostingerVps;
}

export interface EnvironmentMachinesMachineCapacityIncusMachine {
    readonly "incus.machine": IncusMachine;
}

/** Existing machine reached over SSH. */
export interface EnvironmentMachinesMachineCapacitySsh {
    readonly ssh: Ssh;
}

/** What controllers do when a machine is lost. By default they recover it as far as its supplier, its data and its price allow. */
export type EnvironmentRecovery = "manual" | AutomaticRecovery;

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

export interface Estimate {
    /** Prices of the parts, which add up. */
    readonly prices: ReadonlyArray<Price>;
    /** Lists that could not be read, each with its reason. */
    readonly priceFailures?: ReadonlyArray<string>;
    /** What the prices leave out, as no list states it. */
    readonly priceOmissions?: ReadonlyArray<string>;
}

export type Evidence = EvidenceHalted | EvidenceOff | EvidenceSuspended | EvidenceGone | EvidenceAttested | EvidenceExcluded;

export interface EvidenceAttested {
    readonly kind: "attested";
    readonly holder: EvidenceAttestedHolder;
}

export interface EvidenceAttestedHolder {
    readonly user: string;
    readonly host: string;
    readonly program: string;
    readonly command: string;
    readonly started: string;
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
    readonly reason: LiteralUnion<ExclusionReason>;
}

export type ExclusionReason = "hosted-postgres" | "object-storage" | "retained-service" | "retained-volume" | "occupied" | "endpoint" | "unpublished";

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
    readonly interruption: LiteralUnion<ExecutionInterruption> | null;
}

export type ExecutionInterruption = "cancelled" | "deadline" | "signal";

export interface Exit {
    readonly status: number;
    readonly cause: string | null;
}

export type ExitStatus = ExitStatusExited | ExitStatusSignalled;

export interface ExitStatusExited {
    readonly exited: number;
}

export interface ExitStatusSignalled {
    readonly signalled: number;
}

export type Expiry = LiteralUnion<ExpiryName> | ExpiryAt;

export interface ExpiryAt {
    readonly at: string;
}

export type ExpiryName = "scheduled" | "never";

export interface Export {
    readonly accepted: number | bigint;
    readonly pending: number | bigint;
    readonly warnings: ReadonlyArray<string>;
    readonly refused: ReadonlyArray<RefusedBatch>;
    readonly failures: ReadonlyArray<ExportFailure>;
}

export interface ExportFailure {
    readonly signal: LiteralUnion<TelemetrySignal>;
    readonly error: string;
}

export interface Exposure {
    readonly public: ReadonlyArray<string>;
    readonly private: ReadonlyArray<string>;
}

/** Value a program, setting or build receives: a literal, a field of a declared object, a secret, a join of values, or structured data. */
export type Expression = ExpressionOutput | ExpressionSecret | ExpressionLocalValue | ExpressionJoin | ExpressionJson | ExpressionToml | ExpressionBase64 | SettingValue;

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
    readonly value: Tree | null;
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
    readonly value: Tree | null;
}

/** An extension name from the server catalog, optionally pinned to one of its versions. */
export type Extension = string | ExtensionVersion;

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
    /** What the engine may change in the database. The default `read` changes nothing there. `reconcile` brings the declared structure, extensions and settings to it with the login of this endpoint. */
    readonly schema: LiteralUnion<SchemaAuthority>;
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

export interface FailingDuty {
    readonly duty: LiteralUnion<Duty>;
    readonly since: string;
    readonly reason: string;
}

/** How a standby takes the place of a lost writer. None does before the former writer is certain to write no more. */
export type Failover = "manual" | "lossless" | FailoverMaxLag;

/** Let the controller promote the standby that has the most, unless it lacks more of the write-ahead log (WAL) than this, such as `16 MB`. The commits it lacks are lost. What the writer wrote after its last known position is lost too, and this size does not count it. */
export interface FailoverMaxLag {
    readonly maxLag: string;
}

export interface Failure<T> {
    readonly message: string;
    readonly class: LiteralUnion<FailureClass>;
    readonly next: SuggestedCall | null;
    readonly cancelled: boolean;
    readonly diagnostics: ReadonlyArray<Diagnostic>;
    readonly partial?: T | null;
    readonly run?: RunHandle | null;
}

export type FailureClass = "paused" | "unavailable" | "retry" | "refused" | "forbidden" | "defect";

export interface Fenced {
    readonly evidence: Evidence;
    readonly at: string;
}

export interface Field {
    readonly field: string;
    readonly declared: Reading;
    readonly recorded: Reading;
    readonly observed: Reading;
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

export interface Firewall {
    readonly subnets: ReadonlyArray<IpNet> | null;
    readonly ingress: ReadonlyArray<IngressRule>;
    readonly blocked: ReadonlyArray<readonly [IngressRule, string]>;
    readonly unmanaged: ReadonlyArray<IngressRule>;
    readonly undecoded: ReadonlyArray<string>;
    readonly exposes_machines?: boolean;
    readonly internet_gateway?: string | null;
}

export type ForgetReport = ForgetReportReceipt | ForgetReportPlan | ForgetReportServerPlan | ForgetReportFormerDataRemoved;

export interface ForgetReportFormerDataRemoved {
    readonly kind: "formerDataRemoved";
    readonly value: Forgotten;
}

export interface ForgetReportPlan {
    readonly kind: "plan";
    readonly value: FormerData;
}

export interface ForgetReportReceipt {
    readonly kind: "receipt";
    readonly value: RunHandle;
}

export interface ForgetReportServerPlan {
    readonly kind: "serverPlan";
    readonly value: FormerServer;
}

export interface Forgotten {
    readonly environment: string;
    readonly id: string;
    readonly removed: ReadonlyArray<FormerDatabase>;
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
    readonly failure?: string | null;
    readonly unread?: ReadonlyArray<FormerArchivesUnread>;
}

export type FormerArchivesUnread = FormerArchivesUnreadMalformed | FormerArchivesUnreadUndescribed;

export interface FormerArchivesUnreadMalformed {
    readonly subject: Subject;
    readonly id: string;
    readonly bytes: number | bigint;
    readonly hold: Hold | null;
    readonly reason: string;
    readonly version?: string | null;
}

export interface FormerArchivesUnreadUndescribed {
    readonly subject: Subject;
    readonly id: string;
    readonly refusal: string;
    readonly version?: string | null;
}

export interface FormerData {
    readonly id: string;
    readonly backend: string;
    readonly environment: string;
    readonly store: Store;
    readonly scope: LiteralUnion<RestoreScope>;
    readonly keepUntil: string;
    readonly entries: ReadonlyArray<Entry>;
    readonly retained: ReadonlyArray<FormerDatabase>;
    readonly unsent?: ReadonlyArray<string>;
}

export interface FormerDatabase {
    readonly data: Data;
    readonly location: string;
}

export interface FormerServer {
    readonly recovery: ServerReturn;
    readonly directory: string;
}

export interface FormerStore {
    readonly policy: Backups;
    readonly left: string;
}

export type Gap = GapUnread | GapUndecided | GapCoarse;

export interface GapCoarse {
    readonly coarse: CauseExceededExceededMeasure;
}

export interface GapUndecided {
    readonly undecided: CauseExceededExceededMeasure;
}

export interface GapUnread {
    readonly unread: LiteralUnion<GapUnreadUnreadSignal>;
}

export type GapUnreadUnreadSignal = "errors" | "latency" | "restarts";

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

export type GenerateInput = Record<string, never>;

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
    /** Run the schedules of processes and queues in previews that start from `data`. Defaults to `false`, so no preview repeats what the original does by the clock. */
    readonly schedules: boolean;
    /** Application secret source for previews. Keys are scoped to each preview's environment name. */
    readonly applicationSecrets?: SecretSource | null;
    /** Environment whose newest sanitized archive a new preview starts from. Omit to start with the schema and seeds. */
    readonly data?: string | null;
}

export type Goal = "domains" | "machines" | "running" | "callers";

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
    /** Assign a public IPv4 address. */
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
    /** What they can do with the data. Defaults to `read`. */
    readonly access: LiteralUnion<Access>;
    /** Fields they can read. Omit to grant the whole connection, which a request of another backend needs. A process or container gives its `publicUrl`, a machine its `host`. */
    readonly fields: ReadonlyArray<LiteralUnion<Property>>;
}

export interface GrantList {
    readonly environment: string;
    readonly lent: ReadonlyArray<LentObject>;
    readonly borrowed: ReadonlyArray<BorrowedObject>;
    readonly unread: { readonly [key: string]: string };
}

export interface GrantListInput {
    readonly environment: string;
}

export interface GrantRevokeInput {
    readonly environment: string;
    readonly object: string;
    readonly consumer: string;
    readonly apply?: boolean;
    readonly withdraw?: boolean;
}

export type GroupChange = "applied" | "absent" | "busy" | "held_dead_letters";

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

export type Guarantee = "spread" | "sole" | "drain" | "reload" | "liveness" | "loopback";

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
    readonly spacing: LiteralUnion<Spacing>;
    readonly totals: ReadonlyArray<readonly [number, number | bigint]>;
}

export interface History {
    readonly alerts: ReadonlyArray<Occurrence>;
    readonly silences: ReadonlyArray<Silence>;
}

export type Hold = LiteralUnion<HoldIndefinite> | HoldUntil;

export type HoldIndefinite = "indefinite";

export interface HoldUntil {
    readonly until: string;
}

export type Holder = HolderWorkload | HolderContainer | HolderProcess;

export interface HolderContainer {
    readonly container: string;
}

export interface HolderProcess {
    readonly process: number;
}

export interface HolderWorkload {
    readonly workload: string;
}

export type Holdings = HoldingsCompute | HoldingsNetworks | HoldingsDatabases | HoldingsZones;

export interface HoldingsCompute {
    readonly provider: Provider;
    readonly location: ObservationLocation;
    readonly compute: Inventory;
    readonly account?: string | null;
}

export interface HoldingsDatabases {
    readonly provider: Provider;
    readonly location: ObservationLocation;
    readonly databases: HoldingsDatabasesDatabasesSurvey;
    readonly account?: string | null;
}

export interface HoldingsDatabasesDatabasesSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<HoldingsDatabasesDatabasesSurveyResourcesSurveyed>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export interface HoldingsDatabasesDatabasesSurveyResourcesSurveyed {
    readonly identity: Identity;
    readonly location: ObservationLocation;
    readonly ready: boolean;
    readonly observed: Server;
    readonly holder: SurveyedHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly failure?: string | null;
    readonly name?: string | null;
    readonly owner?: Owner | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export interface HoldingsNetworks {
    readonly provider: Provider;
    readonly location: ObservationLocation;
    readonly networks: HoldingsNetworksFields;
    readonly account?: string | null;
}

export interface HoldingsNetworksFields {
    readonly networks: HoldingsNetworksFieldsNetworksSurvey;
    readonly subnets: HoldingsNetworksFieldsSubnetsSurvey;
}

export interface HoldingsNetworksFieldsNetworksSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<HoldingsNetworksFieldsNetworksSurveyResourcesSurveyed>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export interface HoldingsNetworksFieldsNetworksSurveyResourcesSurveyed {
    readonly identity: Identity;
    readonly location: ObservationLocation;
    readonly ready: boolean;
    readonly observed: NetworkObservedItem2ObservationObservedResourceNetworkNetwork;
    readonly holder: SurveyedHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly failure?: string | null;
    readonly name?: string | null;
    readonly owner?: Owner | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export interface HoldingsNetworksFieldsSubnetsSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<HoldingsNetworksFieldsSubnetsSurveyResourcesSurveyed>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export interface HoldingsNetworksFieldsSubnetsSurveyResourcesSurveyed {
    readonly identity: Identity;
    readonly location: ObservationLocation;
    readonly ready: boolean;
    readonly observed: NetworkObservedItem2ObservationObservedResourceSubnetSubnet;
    readonly holder: SurveyedHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly failure?: string | null;
    readonly name?: string | null;
    readonly owner?: Owner | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export interface HoldingsZones {
    readonly provider: Provider;
    readonly location: ObservationLocation;
    readonly zones: HoldingsZonesZonesSurvey;
    readonly account?: string | null;
}

export interface HoldingsZonesZonesSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<HoldingsZonesZonesSurveyResourcesSurveyed>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export interface HoldingsZonesZonesSurveyResourcesSurveyed {
    readonly identity: Identity;
    readonly location: ObservationLocation;
    readonly ready: boolean;
    readonly observed: PlanNamedZonesObservationObservedZone;
    readonly holder: SurveyedHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly failure?: string | null;
    readonly name?: string | null;
    readonly owner?: Owner | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export interface HostCleanup {
    readonly engine: Uninstall;
    readonly settings: ReadonlyArray<LiteralUnion<HostSetting>>;
}

export interface HostFacts {
    readonly architecture: string;
    readonly operatingSystem: string;
    readonly kernel: string;
    readonly distribution: ReadingOfDistribution;
    readonly bootId: ReadingOfUuid;
    readonly cpus: ReadingOfNonZeroU32;
    readonly memory: ReadingOfMemory;
    readonly load: ReadingOfArraySize3OfFloat;
    readonly pressure: HostFactsPressure;
    readonly activity: HostFactsActivity;
    readonly docker: HostRuntime;
    readonly connectivity: ReadingOfArrayOfInterface;
}

export interface HostFactsActivity {
    readonly uptimeSeconds: ReadingOfDouble;
    readonly cpuSeconds: ReadingOfMapOfDouble;
    readonly disks: ReadingOfMapOfDiskActivity;
    readonly interfaces: ReadingOfMapOfInterfaceActivity;
    readonly filesystems: ReadingOfArrayOfFilesystem;
}

export interface HostFactsPressure {
    readonly cpu?: ReadingOfPressure;
    readonly io?: ReadingOfPressure;
    readonly memory?: ReadingOfPressure;
}

/** Contents and mode of a host file. Keep secrets in secret sources. */
export interface HostFile {
    readonly content: string;
    /** Permissions. Defaults to `0644`. */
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
    readonly id: string | null;
    readonly name: string | null;
    readonly version: string | null;
    readonly architecture: string;
    readonly cpus: number | null;
    readonly memoryBytes: number | bigint | null;
    readonly filesystem: ReadingOfFilesystem;
    readonly missingRegistries: ReadingOfSetOfString;
    readonly containers: ReadingOfMapOfContainer;
    readonly state: "answering";
    readonly accelerators?: ReadingOfAccelerators | null;
    readonly usage?: ReadingOfUsage | null;
    readonly warnings?: ReadonlyArray<string>;
}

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
    readonly distribution: ReadingOfDistribution;
    readonly bootId: ReadingOfUuid;
    readonly cpus: ReadingOfNonZeroU32;
    readonly memory: ReadingOfMemory;
    readonly load: ReadingOfArraySize3OfFloat;
    readonly pressure: HostSamplePressure;
    readonly activity: HostFactsActivity;
}

export interface HostSamplePressure {
    readonly cpu?: ReadingOfPressure;
    readonly io?: ReadingOfPressure;
    readonly memory?: ReadingOfPressure;
}

export type HostSetting = "mounts" | "exports" | "firewall" | "sysctls";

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
    readonly origin: Origin;
    readonly branch?: ServerBranch | null;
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

export type HostedServiceCloudflareObjectStorageFields = Record<string, never>;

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
    readonly engine: LiteralUnion<ServiceEngine>;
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
    readonly unserved: LiteralUnion<ServiceEngine>;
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

export interface Identity {
    readonly id: string;
    readonly immutable: string;
}

export interface Image {
    readonly architecture: string | null;
    readonly minimum_disk_bytes: number | bigint | null;
    readonly created_at: string | null;
}

export interface ImageNeed {
    readonly environment: Partition | null;
    readonly owner: string;
    readonly reason: ImageReason;
}

export interface ImageObstacle {
    readonly subject: string;
    readonly reason: ObstacleReason;
}

export type ImageReason = LiteralUnion<ImageReasonDefinition> | ImageReasonArchive | ImageReasonRelease | ImageReasonPlan;

export interface ImageReasonArchive {
    readonly archive: ImageReasonArchiveFields;
}

export interface ImageReasonArchiveFields {
    readonly subject: string;
    readonly until: string;
}

export type ImageReasonDefinition = "definition";

export interface ImageReasonPlan {
    readonly plan: ImageReasonPlanFields;
}

export interface ImageReasonPlanFields {
    readonly id: string;
    readonly saved: EvidenceAttestedHolder;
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

export interface ImagesInput {
    readonly apply?: boolean;
}

export interface Import {
    readonly environment: string;
    readonly releases: ReadonlyArray<Deployment>;
    readonly exported: { readonly [key: string]: Export };
}

export interface ImportReport {
    readonly fields: ReadonlyArray<LiteralUnion<Property>>;
    readonly access?: LiteralUnion<Access> | null;
    readonly missing?: MissingImport | null;
    readonly object?: string | null;
    readonly paths?: ReadonlyArray<CallerPath>;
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
    /** Incus profiles. Omit to use those of the image, or `default`. */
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
    readonly trustedProxies?: ReadonlyArray<IpNet>;
    /** Time to live for managed DNS records, in seconds. Amazon Route 53, Cloud DNS, Azure DNS and DigitalOcean need one. */
    readonly ttl?: number | null;
}

/** Machines that answer the requests, each with all routes and certificates, and gateways of Kubernetes clusters. DNS records lead to every one of them. Several keep the routes up when one is lost. State a machine with `addresses` where others than its own lead to it. */
export type IngressEntrances = IngressEntrancesShort | ReadonlyArray<IngressEntrancesFullItem>;

export type IngressEntrancesFullItem = string | Entrance | Gateway;

export type IngressEntrancesShort = string | Entrance | Gateway;

export interface IngressRule {
    readonly protocol: Protocol;
    readonly source: IpNet;
}

export interface InitInput {
    readonly app?: string | null;
    readonly domain?: string | null;
    readonly environment?: string | null;
    readonly host?: string | null;
    readonly language?: Language | null;
    readonly name?: string | null;
    readonly port?: number | null;
    readonly sshPort?: number | null;
    readonly user?: string | null;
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

export type Input = InputKnown | InputPrivate | InputPending | InputNull | InputFailed | InputVaries;

export interface InputFailed {
    readonly type: LiteralUnion<Encoding>;
    readonly declared: string;
    readonly state: "failed";
    readonly reason: string;
    readonly content?: string | null;
    readonly sources?: ReadonlyArray<InputSource>;
}

export interface InputKnown {
    readonly type: LiteralUnion<Encoding>;
    readonly declared: string;
    readonly state: "known";
    readonly content?: string | null;
    readonly sources?: ReadonlyArray<InputSource>;
    readonly value?: SettingValue | null;
}

export interface InputNull {
    readonly type: LiteralUnion<Encoding>;
    readonly declared: string;
    readonly state: "null";
    readonly content?: string | null;
    readonly sources?: ReadonlyArray<InputSource>;
}

export interface InputPending {
    readonly type: LiteralUnion<Encoding>;
    readonly declared: string;
    readonly state: "pending";
    readonly needs: { readonly [key: string]: ReadonlyArray<string> };
    readonly content?: string | null;
    readonly sources?: ReadonlyArray<InputSource>;
}

export interface InputPrivate {
    readonly type: LiteralUnion<Encoding>;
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
    readonly type: LiteralUnion<Encoding>;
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
    readonly holders: ReadonlyArray<EvidenceAttestedHolder>;
    readonly state: StateRecord | null;
    readonly readers?: string | null;
}

export interface Installation {
    readonly machine: string | null;
    readonly scope: LiteralUnion<Scope>;
    readonly supervisor: LiteralUnion<Manager>;
    readonly unit: string;
    readonly status?: ServiceStatus | null;
}

/** Named service instance. Assign resources to it with `serves` and select its machine with a placement rule. */
export interface Instance {
    /** Resource category this instance serves, such as `postgres` or `bucket`. */
    readonly service: LiteralUnion<ResourceKind>;
    readonly id: string;
    /** Startup settings of the selected self-hosted engine. PostgreSQL settings replace environment values of the same name. */
    readonly settings: { readonly [key: string]: SettingValue };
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

export type Instrument = "counter" | "up_down_counter" | "gauge" | "delta" | "up_down_delta";

export interface Interface {
    readonly index: number;
    readonly name: string;
    readonly mtu: number | null;
    readonly state: LiteralUnion<LinkState>;
    readonly addresses: ReadonlyArray<Address>;
    readonly link?: InterfaceLink | null;
}

export interface InterfaceActivity {
    readonly receivedBytes: number | bigint;
    readonly receiveErrors: number | bigint;
    readonly sentBytes: number | bigint;
    readonly sendErrors: number | bigint;
}

export interface InterfaceLink {
    readonly kind?: string | null;
}

export interface InternetAccess {
    readonly operators: ReadonlyArray<IngressRule>;
    readonly desired: ReadonlyArray<IngressRule>;
    readonly ready: boolean;
    readonly observed: Firewall;
}

export type Interruption = "none" | "queries" | "connections" | "service" | "unknown";

export interface Interval {
    readonly low: number;
    readonly high: number;
}

export interface Inventory {
    readonly machines: Survey;
    readonly disks: InventoryDisksSurvey | null;
    readonly snapshots: InventorySnapshotsSurvey | null;
    readonly images: InventoryImagesSurvey | null;
    readonly addresses: InventoryAddressesSurvey | null;
}

export interface InventoryAddressesSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<InventoryAddressesSurveyResourcesSurveyed>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export interface InventoryAddressesSurveyResourcesSurveyed {
    readonly identity: Identity;
    readonly location: ObservationLocation;
    readonly ready: boolean;
    readonly observed: AssetDetailsAddressAddress;
    readonly holder: SurveyedHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly failure?: string | null;
    readonly name?: string | null;
    readonly owner?: Owner | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export interface InventoryDifference {
    readonly object: InventoryObject;
    readonly expected: JsonValue;
    readonly actual: JsonValue;
}

export interface InventoryDisksSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<InventoryDisksSurveyResourcesSurveyed>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export interface InventoryDisksSurveyResourcesSurveyed {
    readonly identity: Identity;
    readonly location: ObservationLocation;
    readonly ready: boolean;
    readonly observed: Disk;
    readonly holder: SurveyedHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly failure?: string | null;
    readonly name?: string | null;
    readonly owner?: Owner | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export interface InventoryImagesSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<InventoryImagesSurveyResourcesSurveyed>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export interface InventoryImagesSurveyResourcesSurveyed {
    readonly identity: Identity;
    readonly location: ObservationLocation;
    readonly ready: boolean;
    readonly observed: Image;
    readonly holder: SurveyedHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly failure?: string | null;
    readonly name?: string | null;
    readonly owner?: Owner | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export interface InventoryInput {
    readonly environment: string;
    readonly undeclared?: boolean;
}

export type InventoryObject = InventoryObjectLargeObjects | InventoryObjectLocale | InventoryObjectSequence | InventoryObjectTable | InventoryObjectContents | InventoryObjectExtensionTable | InventoryObjectExtension | InventoryObjectMaterializedView | InventoryObjectSubscription;

export interface InventoryObjectContents {
    readonly kind: "contents";
    readonly name: string;
}

export interface InventoryObjectExtension {
    readonly kind: "extension";
    readonly name: string;
}

export interface InventoryObjectExtensionTable {
    readonly kind: "extension-table";
    readonly name: string;
}

export interface InventoryObjectLargeObjects {
    readonly kind: "large-objects";
}

export interface InventoryObjectLocale {
    readonly kind: "locale";
    readonly name: string;
}

export interface InventoryObjectMaterializedView {
    readonly kind: "materialized-view";
    readonly name: string;
}

export interface InventoryObjectSequence {
    readonly kind: "sequence";
    readonly name: string;
}

export interface InventoryObjectSubscription {
    readonly kind: "subscription";
    readonly name: string;
}

export interface InventoryObjectTable {
    readonly kind: "table";
    readonly name: string;
}

export interface InventorySnapshotsSurvey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<InventorySnapshotsSurveyResourcesSurveyed>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export interface InventorySnapshotsSurveyResourcesSurveyed {
    readonly identity: Identity;
    readonly location: ObservationLocation;
    readonly ready: boolean;
    readonly observed: Snapshot;
    readonly holder: SurveyedHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly failure?: string | null;
    readonly name?: string | null;
    readonly owner?: Owner | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export interface IpForwarding {
    readonly network: string;
    readonly enabled: boolean;
    readonly marked: boolean;
    readonly nextHops: ReadonlyArray<NextHop>;
}

/** An IPv4 or IPv6 address with prefix length */
export type IpNet = string;

/** Who can reach the IPv6 addresses of a subnet, where the firewall admits them. */
export type Ipv6Access = "internal" | "external";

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
    readonly cause: LiteralUnion<DeadLetterCause>;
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
    /** Machines that run workloads alone. */
    readonly agents: ReadonlyArray<string>;
    /** IPv4 range of the pods, of which each member takes a `/24`. It overlaps no network that the members reach. A cluster keeps the range it started with. */
    readonly pods: string;
    /** IPv4 range of the services. It overlaps no network that the members reach. A cluster keeps the range it started with. */
    readonly services: string;
    /** Further options of K3s for every member, by their names in its configuration file, such as `kube-apiserver-arg`. K3s checks their values when a member starts, and only logs a warning for a name it does not know. The engine refuses the options it sets itself. By default, `disable` leaves out Traefik and the load balancer of K3s. */
    readonly settings: { readonly [key: string]: K3sSetting };
}

/** Value of a K3s option, or a list for an option that repeats. */
export type K3sSetting = SettingValue | ReadonlyArray<SettingValue>;

export interface Keyspace {
    readonly keys: number | bigint;
    readonly expires: number | bigint;
    readonly avg_ttl: number | bigint;
    readonly hashes_with_expiring_fields: number | bigint;
}

/** Cluster your team runs. The engine changes its own objects there and leaves nodes, add-ons and other workloads alone. Supply its kubeconfig as `ZIRBANA_CLUSTER_<NAME>_KUBECONFIG`. */
export interface Kubernetes {
    /** Source ranges of connections that leave the cluster. Databases and firewalls outside it admit these ranges. With a range of a declared network, its programs reach the machines there at private addresses. */
    readonly egress: ReadonlyArray<IpNet>;
    /** Context of the kubeconfig. Omit to use its current context. */
    readonly context?: string | null;
}

/** Durable key-value storage with isolated keys and pub/sub channels. */
export interface Kv {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** What a sanitized copy of these keys leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty. */
    readonly copies?: Copies | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

export type Language = "typescript" | "python" | "csharp" | "rust";

export interface Latency {
    readonly requests: number | bigint;
    readonly failed: number | bigint;
    readonly unknown: number | bigint;
    readonly p50: LatencyP50Estimate | null;
    readonly p95: LatencyP50Estimate | null;
    readonly p99: LatencyP50Estimate | null;
}

export interface LatencyP50Estimate {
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
    readonly access: LiteralUnion<Access>;
    readonly fields: ReadonlyArray<LiteralUnion<Property>>;
    readonly permit: LiteralUnion<Permit>;
    readonly logins: ReadonlyArray<LiteralUnion<LoginStage>>;
    readonly programs: { readonly [key: string]: ProgramUse };
    readonly unusedSince?: string | null;
}

/** Readiness, liveness and shutdown settings for an application process or container. */
export interface Lifecycle {
    /** Shutdown signal and grace period. */
    readonly stop: Stop;
    /** Time that open connections, such as WebSockets, may go on after a copy gets no new requests and before it is told to stop. It ends early once none is left. Defaults to the grace period of `stop`. */
    readonly drain?: string | null;
    /** Liveness probe. Its machine restarts the program after failures in a row, once its start is over. A probe that never passed restarts nothing. Ask the program alone. A probe that asks a database restarts the copies when the database is down, and belongs in `ready`. Local runs do not probe. */
    readonly live?: Live | null;
    /** Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs. */
    readonly ready?: Ready | null;
    /** How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. */
    readonly reload?: Reload | null;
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
    readonly side: LiteralUnion<Side>;
    readonly value: number;
    readonly held: Duration;
    readonly fresh_for: Duration;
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

export interface Link {
    readonly carrier: Carrier;
    readonly to: Attachment;
    readonly from: Attachment;
}

export type LinkState = "UP" | "DOWN" | "LOWERLAYERDOWN" | "DORMANT" | "TESTING" | "NOTPRESENT" | "UNKNOWN";

export interface Listed {
    readonly environment: string;
    readonly previews: ReadonlyArray<Summary>;
}

export type Listing = ListingMachine | ListingAsset | ListingDatabase;

export interface ListingAsset {
    readonly asset: Estimate;
}

export interface ListingDatabase {
    readonly database: Offer;
}

export interface ListingMachine {
    readonly machine: Offering;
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

export type Liveness = LivenessNotify | Live;

/** Longest time between two `WATCHDOG=1` messages of the daemon to systemd, which restarts it after a longer silence. */
export interface LivenessNotify {
    readonly notify: string;
}

/** Development configuration for the computer running the engine. */
export interface Local {
    /** Overrides for default self-hosted service implementations on the development computer. */
    readonly selfHosted: ReadonlyArray<LiteralUnion<SelfHostedService>>;
    /** Named local service instances. Individual requests without an assignment get their own instance. */
    readonly instances: ReadonlyArray<Instance>;
    /** Named volumes held by the development computer's Docker engine. */
    readonly volumes: ReadonlyArray<LocalVolumesVolume>;
    /** Docker startup and macOS Linux guest settings. */
    readonly docker: Docker;
    /** Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default. */
    readonly postgres: { readonly [key: string]: SettingValue };
    /** Settings of one app that differ here, and the objects its requests are bound to. */
    readonly overrides: ReadonlyArray<Override>;
    /** Containers to run on the development computer. */
    readonly containers: ReadonlyArray<LocalContainersContainer>;
    /** Programs to run under the development computer's service manager. */
    readonly daemons: ReadonlyArray<LocalDaemonsDaemon>;
    /** Source of application values on this computer. Omit to inherit the backend's application source. */
    readonly secrets?: SecretSource | null;
}

/** Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request. */
export interface LocalContainersContainer {
    readonly id: string;
    /** Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time. */
    readonly image: string;
    /** Environment variables passed to the container. */
    readonly env: { readonly [key: string]: Expression };
    /** Container removal policy. Defaults to `stable`. */
    readonly lifetime: Lifetime;
    /** Run continuously or create a fresh container on request. */
    readonly run: LiteralUnion<Run>;
    /** Readiness and shutdown settings. */
    readonly keep: Lifecycle;
    /** Rotation policy for Docker's `json-file` logging driver. */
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
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** Files for the container, by absolute path. State the contents alone, or beside an owner and a mode. */
    readonly files?: { readonly [key: string]: LocalContainersContainerFilesValue };
    /** Refuse a routed replacement that would have to stop the running container before its successor is ready. */
    readonly keepRunning?: boolean;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Memory requested and limited for this container. Omit for no limit. */
    readonly memory?: string | null;
    /** Named volumes by absolute path in the container. */
    readonly mounts?: { readonly [key: string]: string };
    /** Assigned machine, populated by the placement plan. */
    readonly on?: null;
    /** Listening port used by routes and readiness. */
    readonly port?: number | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Time an on-demand container may run before it is stopped. */
    readonly timeout?: string | null;
}

export type LocalContainersContainerFilesValue = Expression | ProgramFile;

/** Native service managed by launchd on macOS or systemd on Linux. */
export interface LocalDaemonsDaemon {
    readonly id: string;
    /** Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there. */
    readonly command: readonly [string, ...ReadonlyArray<string>];
    /** Executable source. Defaults to a program already installed on the host. */
    readonly binary: Binary;
    /** Service manager scope. Defaults to the user scope locally and system scope in named environments. */
    readonly scope: LiteralUnion<Scope> | null;
    /** Process environment. The default `PATH` is used unless overridden here. */
    readonly env: { readonly [key: string]: Expression };
    /** Resource limits for the daemon. */
    readonly limits: Limits;
    /** Startup, restart, readiness, liveness and shutdown settings. */
    readonly keep: LocalDaemonsDaemonKeepSupervision;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest. */
    readonly after?: ReadonlyArray<string>;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Working directory. Defaults to the engine directory for the service's scope. */
    readonly cwd?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change. */
    readonly files?: { readonly [key: string]: LocalDaemonsDaemonFilesValue };
    /** File limits for launchd on macOS. Omit on Linux, where the journal controls retention. */
    readonly logs?: Logs | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** Assigned machine, populated by the placement plan. */
    readonly on?: null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Run the command to completion on a calendar instead of running as a continuous service. */
    readonly schedule?: Schedule | null;
    /** Time a scheduled command may run before it is stopped. */
    readonly timeout?: string | null;
    /** Username for a system service. Defaults to `root`. */
    readonly user?: string | null;
}

export type LocalDaemonsDaemonFilesValue = Expression | ProgramFile;

/** Startup, restart, readiness, liveness and shutdown settings for a daemon. */
export interface LocalDaemonsDaemonKeepSupervision {
    /** Start automatically at login for user daemons and at boot for system daemons. */
    readonly start: LiteralUnion<Start> | null;
    /** Restart policy after exit. Daemons restart after failure by default. */
    readonly restart: LiteralUnion<Restart> | null;
    /** Maximum number of start attempts. Unlimited by default. */
    readonly attempts: Attempts;
    /** Shutdown signal and grace period. */
    readonly stop: Stop;
    /** How its machine tells that the daemon hangs, and restarts it: a probe that has passed before, or the time after which systemd misses its notification. Ask the program alone, as a probe that asks a database restarts the daemon when the database is down. Local runs do not probe. */
    readonly live?: Liveness | null;
    /** Readiness probe. A daemon is ready at startup by default. */
    readonly ready?: Readiness | null;
    /** How the daemon takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. `notify` needs `ready` to be `notify` as well. */
    readonly reload?: ServiceReload | null;
}

export type LocalStorage = "none" | "temporary" | "data";

export interface LocalValue {
    /** Value in named environments. */
    readonly value: Expression;
    /** Value on the development computer. */
    readonly local: Expression;
}

/** Named storage that outlives the workloads mounting it. */
export interface LocalVolumesVolume {
    readonly id: string;
    /** Machines that can mount the volume at one time. Defaults to `single-machine`. On machines, the other choices need a shared filesystem as `storage`. */
    readonly access: VolumeAccess;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Permissions of the volume's root directory. They are set when the directory is created and when you change them. What programs change stays. */
    readonly mode?: string | null;
    readonly on?: null;
    /** Owner of the volume's root directory in numbers, as `user` or `user:group`. It is set when the directory is created and when you change it. What programs change stays. */
    readonly owner?: string | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Space for everything the volume holds: all versions it keeps, and a restore beside the present data. A cluster requests it for the volume's claim, and grows it when you raise it. Docker sets no limit on a machine. Leave it out beside `storage`. */
    readonly size?: string | null;
    /** Disk or shared filesystem that holds the volume. Omit to keep it where its programs run: in Docker on their machine, or in the default storage of their cluster. */
    readonly storage?: VolumeStorage | null;
}

export type Location = LocationRegion | LocationZone | LocationDataCenter | LocationProject;

export interface LocationDataCenter {
    readonly id: string;
    readonly availability: LiteralUnion<Availability>;
    readonly kind: "data-center";
    readonly country: string | null;
}

export interface LocationProject {
    readonly id: string;
    readonly availability: LiteralUnion<Availability>;
    readonly kind: "project";
}

export interface LocationRegion {
    readonly id: string;
    readonly availability: LiteralUnion<Availability>;
    readonly kind: "region";
}

export interface LocationZone {
    readonly id: string;
    readonly availability: LiteralUnion<Availability>;
    readonly kind: "zone";
    readonly region: string | null;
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
    readonly blocker: Session | null;
}

export type LogSeverity = "trace" | "debug" | "info" | "warn" | "error" | "fatal";

export type LoginStage = "waiting" | "issued" | "ending";

/** Log file limits for a Docker container or a launchd job. */
export interface Logs {
    /** Log size before rotation. Defaults to 50 MB. */
    readonly maxSize: string;
    /** Maximum number of files including the active log. By default only the active log remains. */
    readonly maxFiles: number;
}

export interface LogsInput {
    readonly name: string;
    readonly environment?: string;
    readonly since?: string | null;
    /** Show only the last lines of each container, or every line with null */
    readonly tail?: number | bigint | null;
    readonly timestamps?: boolean;
    readonly until?: string | null;
}

export type LostCommits = LiteralUnion<LostCommitsNothing> | LostCommitsExactly | LostCommitsAtLeast;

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

export type LostCommitsNothing = "nothing";

export interface Machine {
    readonly capacity: string;
    readonly requested: Demand;
    readonly observed: Offering | null;
    readonly catalog_error?: string | null;
    readonly host?: HostFacts | null;
    readonly provision?: LiteralUnion<Provision> | null;
    readonly server?: Observation | null;
    readonly services?: { readonly [key: string]: MachineServicesService };
}

export interface MachineApplied {
    readonly host: string;
    readonly services: ReadonlyArray<PublishedService>;
    readonly processes: ReadonlyArray<Launch>;
}

/** SSH authentication, host verification, and connection settings. */
export interface MachineConnection {
    /** Timeout for connecting and authenticating. Defaults to 30 seconds. */
    readonly timeout: string;
    /** Interval of inactivity before sending an SSH keepalive. Defaults to 15 seconds. */
    readonly keepalive: string;
    /** Consecutive unanswered keepalives before disconnecting. Defaults to 3. */
    readonly unanswered: number;
    /** SSH algorithm preferences, ordered from most preferred to least preferred. */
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
    readonly retention: LiteralUnion<DiskRetention>;
    readonly boot: boolean;
}

export interface MachineDrainInput {
    readonly environment: string;
    readonly machine: string;
    readonly off?: boolean;
}

export interface MachineFenceInput {
    readonly environment: string;
    readonly machine: string;
    readonly off?: boolean;
}

export interface MachineImage {
    readonly image: string;
    readonly from?: string | null;
}

/** Machines that the engine orders while the others lack room, and retires once the work fits without them. Members are named after the pool, such as `machine:burst-1`. */
export interface MachinePool {
    readonly id: string;
    /** Server that each member is, with its `launch` or `order`. */
    readonly capacity: EnvironmentMachinesMachineCapacity;
    /** Most members at one time. */
    readonly max: number;
    /** Members to keep while the work fits without them. Defaults to none. */
    readonly min: number;
    /** Time for which the work has to fit without a member before it leaves. Defaults to 10 minutes. */
    readonly stabilization: string;
    /** SSH login, authentication, host verification, routing, and connection settings of each member. */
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

export interface MachineReplaceInput {
    readonly environment: string;
    readonly machine: string;
    readonly abandon?: ReadonlyArray<string>;
    readonly apply?: boolean;
}

export interface MachineReport {
    readonly environment: string;
    readonly machines: { readonly [key: string]: MachineReportMachinesMachineStatus };
}

export type MachineReportMachinesMachineStatus = MachineReportMachinesMachineStatusAbsent | MachineReportMachinesMachineStatusOrdered | MachineReportMachinesMachineStatusActive | MachineReportMachinesMachineStatusCordoned | MachineReportMachinesMachineStatusOff | MachineReportMachinesMachineStatusLost;

export interface MachineReportMachinesMachineStatusAbsent {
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

export interface MachineReportMachinesMachineStatusActive {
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

export interface MachineReportMachinesMachineStatusCordoned {
    readonly requiresAction: boolean;
    readonly missesController: boolean;
    readonly state: "cordoned";
    readonly cause: LiteralUnion<MachineReportMachinesMachineStatusCordonedCause>;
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

export type MachineReportMachinesMachineStatusCordonedCause = "drain" | "replacement" | "resize" | "retirement" | "return" | "update";

export interface MachineReportMachinesMachineStatusLost {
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

export interface MachineReportMachinesMachineStatusOff {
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

export interface MachineReportMachinesMachineStatusOrdered {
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

export interface MachineReturnInput {
    readonly environment: string;
    readonly machine: string;
}

export interface MachineSample {
    readonly host: MachineSampleHostReading;
    readonly readings: ReadonlyArray<MachineSampleHostReading>;
}

export interface MachineSampleHostReading {
    readonly namespace: string | null;
    readonly environment: string | null;
    readonly service: string | null;
    readonly observed: string;
    readonly source: string;
    readonly attributes?: ReadonlyArray<JsonValue>;
    readonly checkout?: string | null;
    readonly container?: string | null;
    readonly deployment?: string | null;
    readonly failure?: string | null;
    readonly host?: string | null;
    readonly instance?: string | null;
    readonly process?: string | null;
    readonly sample?: Sample | null;
    readonly session?: string | null;
    readonly version?: string | null;
}

export interface MachineServicesService {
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

export type MachineStatus = MachineStatusMoved | MachineStatusEnrolled | MachineStatusUnread | MachineStatusReported;

export interface MachineStatusEnrolled {
    readonly state: "enrolled";
    readonly requested: MachineStatusEnrolledRequestedRequest | null;
}

export type MachineStatusEnrolledRequestedRequest = MachineStatusEnrolledRequestedRequestFulfilled | MachineStatusEnrolledRequestedRequestOpen | MachineStatusEnrolledRequestedRequestWithheld;

export interface MachineStatusEnrolledRequestedRequestFulfilled {
    readonly state: "fulfilled";
}

export interface MachineStatusEnrolledRequestedRequestOpen {
    readonly state: "open";
    readonly version: string;
}

export interface MachineStatusEnrolledRequestedRequestWithheld {
    readonly state: "withheld";
    readonly reason: string;
}

export interface MachineStatusInput {
    readonly environment: string;
}

export interface MachineStatusMoved {
    readonly state: "moved";
}

export interface MachineStatusReported {
    readonly state: "reported";
    readonly active: boolean;
    readonly version: string;
    readonly requested: MachineStatusEnrolledRequestedRequest | null;
    readonly lastSeen: string;
    readonly refused: RefusedEngine | null;
    readonly failures: ReadonlyArray<FailingDuty>;
}

export interface MachineStatusUnread {
    readonly state: "unread";
    readonly requested: MachineStatusEnrolledRequestedRequest | null;
}

export interface MaintainInput {
    readonly environment: string;
}

/** Repeating window in which one enrolled machine at a time receives security updates, Docker updates and any reboot they require. */
export interface Maintenance {
    /** Five-field cron expression in UTC, or with an IANA zone appended in brackets, such as `0 2 * * SUN [Europe/Vienna]`. */
    readonly opens: string;
    /** How long the window stays open. Work already dispatched finishes before another host starts. */
    readonly within: string;
}

export interface MaintenanceReport {
    readonly environment: string;
    readonly window: Window | null;
    readonly hosts: { readonly [key: string]: HostUpdate };
    readonly pending: string | null;
    readonly deferred: { readonly [key: string]: string };
}

export type Manager = "launchd" | "systemd";

export type Measure = "item" | "gibibyte" | "gigabyte";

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

export interface Member {
    readonly role: LiteralUnion<MemberRole>;
    readonly because: ReadonlyArray<MemberBecauseReason>;
}

export type MemberBecauseReason = LiteralUnion<MemberBecauseReasonName> | PlacementConflictStrandedStrandedLink;

export type MemberBecauseReasonName = "chosen" | "absent" | "retained";

export interface MemberDuty {
    readonly settings: string;
    readonly engine: string;
}

export type MemberRole = "included" | "required" | "affected";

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
    /** UDP port at which machines reach each other. `apply` opens it in the networks it creates, and on machines with `upkeep.firewall` for the others alone. */
    readonly port: number;
    /** Largest packet inside the network in bytes. The default passes every usual path. State `1420` where all machines reach each other with packets of 1500 bytes, and up to `8921` in a network with jumbo frames. */
    readonly mtu: number;
    /** Private IPv4 range that numbers the machines, such as `10.77.0.0/24`. By default, the engine picks one that no machine and no declared network uses, and keeps it. */
    readonly range?: string | null;
    /** Machine that forwards between two others when neither has an address that the other reaches. It can read what it forwards. */
    readonly relay?: string | null;
}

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
    readonly prometheus: ReadonlyArray<MachineSampleHostReading>;
}

export interface MetricsInput {
    readonly environment?: string;
    readonly history?: string | null;
    readonly otlp?: boolean;
    readonly retain?: boolean;
}

export type MissedTimes = "newest" | "all" | "skip";

export type MissingArchive = "destination" | "schedule";

export interface MissingImport {
    readonly contract: string;
    readonly reason: Absence;
}

/** Unattended alert policy and placement. */
export interface Monitoring {
    /** Default rules to disable. A metric alert can also replace a default rule by name. */
    readonly disabled: ReadonlyArray<LiteralUnion<DefaultAlert>>;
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

export type Mounts = MountsSingle | MountsSeveral | MountsVersions;

export interface MountsSeveral {
    readonly several: MountsSeveralFields;
}

export interface MountsSeveralFields {
    readonly folder: string;
    readonly targets: ReadonlyArray<string>;
}

export interface MountsSingle {
    readonly single: MountsSingleFields;
}

export interface MountsSingleFields {
    readonly folder: string;
    readonly target: string | null;
}

export interface MountsVersions {
    readonly versions: MountsVersionsFields;
}

export interface MountsVersionsFields {
    readonly targets: ReadonlyArray<string>;
    readonly published: MountsVersionsFieldsPublished | null;
}

export interface MountsVersionsFieldsPublished {
    readonly version: string;
    readonly folder: string;
}

export interface Move {
    readonly id: string;
    readonly to: string;
    readonly since: string;
    readonly former: NamedVolume | null;
    readonly ended: string | null;
}

export type MoveStage = "reserved" | "closing" | "frozen" | "copied";

export type NamedStorage = NamedStorageMachine | NamedStorageCluster | NamedStorageDisk | NamedStorageShared;

export interface NamedStorageCluster {
    readonly cluster: NamedStorageClusterFields;
}

export interface NamedStorageClusterFields {
    readonly cluster: string;
    readonly uid: string;
}

export interface NamedStorageDisk {
    readonly disk: NamedStorageDiskFields;
}

export interface NamedStorageDiskFields {
    readonly disk: string;
    readonly directory: string;
    readonly folder: string;
    readonly machine: string;
}

export interface NamedStorageMachine {
    readonly machine: NamedStorageMachineFields;
}

export interface NamedStorageMachineFields {
    readonly machine: string | null;
    readonly created: string;
}

export interface NamedStorageShared {
    readonly shared: NamedStorageSharedFields;
}

export interface NamedStorageSharedFields {
    readonly filesystem: string;
    readonly directory: string;
    readonly mounts: Mounts;
}

export interface NamedVolume {
    readonly volume: string;
    readonly archive: string | null;
    readonly storage: NamedStorage;
}

/** Gateway through which machines without a public address reach the internet. */
export interface Nat {
    /** Allocated, unassigned public IPv4 addresses of the provider account. DigitalOcean takes one, Azure up to 16. Omit to let the provider choose. */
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
    readonly uplink?: IpNet | null;
}

export interface NatGateway {
    readonly state: LiteralUnion<State>;
    readonly size: number | bigint | null;
    readonly placements: ReadonlyArray<Placement>;
    readonly uplink: string | null;
    readonly addresses: ReadonlyArray<string>;
    readonly timeouts: TimeoutSeconds;
}

export interface NativeScope {
    readonly provider: string;
    readonly location: ObservationLocation;
}

export type Need = LiteralUnion<NeedName> | NeedUntil | NeedHeld | NeedReserved | NeedReleased;

export interface NeedHeld {
    readonly held: Hold;
}

export type NeedName = "recent" | "requested" | "proven";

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

export interface NeededImage {
    readonly image: string;
    readonly isAbsent: boolean;
    readonly needs: ReadonlyArray<ImageNeed>;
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
export type NeonSuspendTimeout = LiteralUnion<NeonSuspendTimeoutNever> | (string & Record<never, never>);

export type NeonSuspendTimeoutNever = "never";

export interface Network {
    readonly observed: ReadonlyArray<readonly [ResourceKey, NetworkObservedItem2Observation]>;
    readonly changes: ReadonlyArray<readonly [ResourceKey, LiteralUnion<Action>]>;
    readonly guarded?: { readonly [key: string]: ReadonlyArray<string> };
    readonly internetAccess?: InternetAccess | null;
}

export interface NetworkInterface {
    readonly id: string;
    readonly primary: boolean;
}

export interface NetworkObservedItem2Observation {
    readonly identity: Identity;
    readonly location: ObservationLocation;
    readonly ready: boolean;
    readonly observed: NetworkObservedItem2ObservationObservedResource;
    readonly failure?: string | null;
    readonly name?: string | null;
    readonly owner?: Owner | null;
    readonly revision?: string | null;
}

export type NetworkObservedItem2ObservationObservedResource = NetworkObservedItem2ObservationObservedResourceNetwork | NetworkObservedItem2ObservationObservedResourceSubnet | NetworkObservedItem2ObservationObservedResourceFirewall | NetworkObservedItem2ObservationObservedResourceNatGateway | NetworkObservedItem2ObservationObservedResourcePeering | NetworkObservedItem2ObservationObservedResourceIpForwarding | NetworkObservedItem2ObservationObservedResourceRouteTable;

export interface NetworkObservedItem2ObservationObservedResourceFirewall {
    readonly firewall: Firewall;
}

export interface NetworkObservedItem2ObservationObservedResourceIpForwarding {
    readonly ipForwarding: IpForwarding;
}

export interface NetworkObservedItem2ObservationObservedResourceNatGateway {
    readonly natGateway: NatGateway;
}

export interface NetworkObservedItem2ObservationObservedResourceNetwork {
    readonly network: NetworkObservedItem2ObservationObservedResourceNetworkNetwork;
}

export interface NetworkObservedItem2ObservationObservedResourceNetworkNetwork {
    readonly prefixes: ReadonlyArray<IpNet>;
    readonly account: string | null;
    readonly region: string | null;
    readonly default: boolean;
}

export interface NetworkObservedItem2ObservationObservedResourcePeering {
    readonly peering: Peering;
}

export interface NetworkObservedItem2ObservationObservedResourceRouteTable {
    readonly routeTable: RouteTable;
}

export interface NetworkObservedItem2ObservationObservedResourceSubnet {
    readonly subnet: NetworkObservedItem2ObservationObservedResourceSubnetSubnet;
}

export interface NetworkObservedItem2ObservationObservedResourceSubnetSubnet {
    readonly network: string;
    readonly prefixes: ReadonlyArray<IpNet>;
    readonly ipv6: LiteralUnion<NetworkObservedItem2ObservationObservedResourceSubnetSubnetIpv6Ipv6Access> | null;
    readonly location: string | null;
    readonly default: boolean;
}

export type NetworkObservedItem2ObservationObservedResourceSubnetSubnetIpv6Ipv6Access = "internal" | "external";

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

export interface NetworkRemoval {
    readonly before: ReadonlyArray<string>;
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
    /** Cache directories relative to the repository root, preserved between builds. */
    readonly cache: ReadonlyArray<string>;
    /** Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`. */
    readonly env: { readonly [key: string]: Expression };
    /** Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable. */
    readonly secrets: { readonly [key: string]: Expression };
    /** Install the dependencies of a pnpm workspace's root too, for a build that runs tools declared there. npm, Yarn and Bun always install them. */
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

export type Note = NoteClosedSsh | NoteEmptiedDisk | NoteRestartedProgram | NoteResizedMachine | NoteOrderedBuilder | NoteUnreadPrice | NoteUnreadQuota | NoteUnlistedQuota | NoteVaryingQuota | NoteRemainingBackups | NoteAwaitedVersion | NoteDueMove | NoteUnfinishedPlacement | NoteUnplacedCopies | NoteUnknownSites | NoteSharedQuorum | NoteDatabaseMembers | NoteAttendedFailover | NoteWithoutController | NoteUnsavedImages | NoteScheduled | NoteClusterFindings | NoteMeshPrerequisites | NoteClosedPort | NoteRelayedTraffic | NoteWiderRules | NoteExternalPolicy | NoteOverlappingRange | NoteUnencryptedPath | NoteUnencryptedMount | NoteOpenMountTarget | NoteUnencryptedImport | NoteUnreadEntrance | NoteDelegatedName | NoteUnmanagedName | NoteCertificateRenewals | NoteUnreadTraffic | NoteUnroutedBucket | NoteMissingBucket | NoteUnusedVolume | NoteKeptSchema | NoteWidenedSchema | NoteWithoutData | NoteUndeliveredMessages | NoteAdmission | NoteUnarchived | NoteExcludedData | NoteWithoutRetention | NoteLeftStore | NoteSharedArchives | NoteUnreadGrants | NoteRevokedGrant | NoteSharedPooler | NoteSharedServer | NoteYieldingUse | NoteReadOnlyTask | NoteLeftOutSeed | NotePartitionsByApply;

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
    readonly guarantees: ReadonlyArray<LiteralUnion<Guarantee>>;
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

export interface NoteUnarchived {
    readonly kind: "unarchived";
    readonly data: Selector;
    readonly archive: LiteralUnion<MissingArchive>;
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

export interface NoteUnreadPrice {
    readonly kind: "unreadPrice";
    readonly disk: string;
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
    readonly work: ReadonlyArray<LiteralUnion<Unattended>>;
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
    readonly severity: LiteralUnion<Severity>;
    readonly through: string;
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

export type ObjectProperty = "contentType" | "contentEncoding" | "contentDisposition" | "contentLanguage" | "cacheControl" | "expires" | "websiteRedirect" | "userMetadata" | "tags" | "versionId" | "lastModified" | "retention" | "legalHold" | "eventHold";

export interface ObjectReference {
    readonly kind: string;
    readonly identity: Identity;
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
    readonly alerts: ReadonlyArray<BurnRate>;
}

export interface ObjectiveReport {
    readonly probe: ProbeIdentity;
    readonly objective: ServiceLevelObjective;
    readonly through: string;
    readonly measured: ObjectiveReportMeasuredAvailability;
    readonly availability: number | null;
    readonly state: LiteralUnion<AlertState>;
    readonly budget_consumed: number;
    readonly outages: ReadonlyArray<Outage>;
    readonly alerts: ReadonlyArray<BurnRateState>;
}

export interface ObjectiveReportMeasuredAvailability {
    readonly available: number | bigint;
    readonly failed: number | bigint;
    readonly unobserved: number | bigint;
}

export interface Observation {
    readonly identity: Identity;
    readonly location: ObservationLocation;
    readonly ready: boolean;
    readonly observed: ObservationObservedMachine;
    readonly failure?: string | null;
    readonly name?: string | null;
    readonly owner?: Owner | null;
    readonly revision?: string | null;
}

export interface ObservationLocation {
    readonly region?: string | null;
    readonly zone?: string | null;
}

export interface ObservationObservedMachine {
    readonly state: string;
    readonly power: LiteralUnion<PowerState>;
    readonly lifecycle: ObservationObservedMachineLifecycle;
    readonly disks: ReadonlyArray<MachineDisk>;
    readonly interfaces: ReadonlyArray<NetworkInterface>;
    readonly public: ReadonlyArray<string>;
    readonly private: ReadonlyArray<string>;
    readonly architectures?: ReadonlyArray<string>;
    readonly gpus?: number | null;
    readonly hardwareWarning?: string | null;
    readonly memoryBytes?: number | bigint | null;
    readonly recovery?: Recovery | null;
    readonly size?: string | null;
    readonly vcpus?: number | null;
}

export type ObservationObservedMachineLifecycle = LiteralUnion<ObservationObservedMachineLifecycleName> | ObservationObservedMachineLifecyclePersistent;

export type ObservationObservedMachineLifecycleName = "ephemeral" | "prepaid";

export interface ObservationObservedMachineLifecyclePersistent {
    readonly persistent: ObservationObservedMachineLifecyclePersistentFields;
}

export interface ObservationObservedMachineLifecyclePersistentFields {
    readonly local: LiteralUnion<LocalStorage>;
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

export interface ObservedContainer {
    readonly status: string | null;
    readonly health: string | null;
    readonly exitCode: number | bigint | null;
    readonly ports: { readonly [key: string]: ReadonlyArray<string> };
}

export type ObstacleReason = LiteralUnion<ObstacleReasonUnshared> | ObstacleReasonUnread | ObstacleReasonClaimed;

export interface ObstacleReasonClaimed {
    readonly claimed: EvidenceAttestedHolder;
}

export interface ObstacleReasonUnread {
    readonly unread: string;
}

export type ObstacleReasonUnshared = "unshared";

export interface Occurrence {
    readonly occurrence: string;
    readonly alert: AlertIdentity;
    readonly severity: LiteralUnion<Severity>;
    readonly state: LiteralUnion<AlertState>;
    readonly opened: string;
    readonly through: string;
    readonly acknowledged: string | null;
    readonly evidence: JsonValue;
    readonly recipients: ReadonlyArray<Recipient>;
}

export interface Offer {
    readonly engine: LiteralUnion<OfferEngine>;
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
    /** Lists that could not be read, each with its reason. */
    readonly priceFailures?: ReadonlyArray<string>;
    /** What the prices leave out, as no list states it. */
    readonly priceOmissions?: ReadonlyArray<string>;
    readonly restrictions?: ReadonlyArray<Restriction>;
}

export type OfferEngine = "postgres" | "valkey";

export interface Offering {
    readonly provider: Provider;
    readonly name: string;
    readonly storage: Storage | null;
    readonly locations: ReadonlyArray<Location>;
    /** Prices of the parts, which add up. */
    readonly prices: ReadonlyArray<Price>;
    readonly architectures?: ReadonlyArray<string>;
    readonly components?: OfferingComponents;
    readonly freeTierEligible?: boolean | null;
    readonly gpus?: number | null;
    readonly hardwareWarning?: string | null;
    readonly hostResources?: HostResources | null;
    readonly memoryBytes?: number | bigint | null;
    readonly notes?: ReadonlyArray<string>;
    /** Lists that could not be read, each with its reason. */
    readonly priceFailures?: ReadonlyArray<string>;
    /** What the prices leave out, as no list states it. */
    readonly priceOmissions?: ReadonlyArray<string>;
    readonly quotas?: ReadonlyArray<Quota>;
    readonly reservations?: ReadonlyArray<Reservation>;
    /** Limits that the provider does not publish. */
    readonly unpublished?: ReadonlyArray<string>;
    /** Quotas and reservations that could not be read, each with its reason. */
    readonly unread?: ReadonlyArray<string>;
    readonly vcpus?: number | null;
}

export interface OfferingComponents {
    readonly bootDisk?: Estimate;
    readonly publicAddress?: Estimate;
}

export interface Oldest {
    readonly transaction: Session | null;
    readonly statement: Session | null;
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
export type OnChange = "restart" | "reload" | "none";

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
    readonly stage: LiteralUnion<MoveStage>;
}

export interface OpenRollout {
    readonly release: string;
    readonly stage?: OpenRolloutStageRollout | null;
    readonly waiting?: Waiting | null;
}

/** How far a new version has taken over from the former one. */
export type OpenRolloutStageRollout = OpenRolloutStageRolloutShift | OpenRolloutStageRolloutAnalysis;

export interface OpenRolloutStageRolloutAnalysis {
    readonly analysis: Analysis;
}

export interface OpenRolloutStageRolloutShift {
    readonly shift: Direction;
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

export interface Origin {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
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
    readonly protocol?: LiteralUnion<OtlpProtocol> | null;
}

export type OtlpProtocol = "grpc" | "http/protobuf" | "http/json";

export interface Outage {
    readonly began: string;
    readonly recovered: string | null;
    readonly measured: ObjectiveReportMeasuredAvailability;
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

export interface Outcome {
    readonly target: Target;
    readonly settlement: Settlement;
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
    readonly field: LiteralUnion<Property>;
}

export interface Outputs {
    readonly values: JsonValue;
}

export type Overlap = "skip" | "queue" | "allow";

/** What differs for one app where it runs. */
export interface Override {
    /** App receiving the overrides. */
    readonly app: string;
    /** Values that replace those of the app's settings under the same keys, each of the same type. */
    readonly settings: { readonly [key: string]: Expression };
    /** Objects this backend does not create, by the app's resource key: one on the server that serves the app, one another environment grants, or an endpoint elsewhere. */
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

export type Owner = string;

export interface Ownership {
    readonly category: ServiceKind;
    readonly engine: OwnershipEngine;
    readonly declared: string | null;
    readonly shares: { readonly [key: string]: string };
    readonly former?: { readonly [key: string]: string };
    readonly readers?: { readonly [key: string]: Reader };
}

export type OwnershipEngine = LiteralUnion<OwnershipEngineReverseProxy> | OwnershipEnginePostgres | OwnershipEngineKeyValue | OwnershipEngineObjectStorage;

export interface OwnershipEngineKeyValue {
    readonly "key-value": LiteralUnion<EntryChangeKeyValueEngine>;
}

export interface OwnershipEngineObjectStorage {
    readonly "object-storage": LiteralUnion<OwnershipEngineObjectStorageObjectStorageEngine>;
}

export type OwnershipEngineObjectStorageObjectStorageEngine = "seaweedfs" | "rustfs";

export interface OwnershipEnginePostgres {
    readonly postgres: OwnershipEnginePostgresPostgresCluster | null;
}

export interface OwnershipEnginePostgresPostgresCluster {
    readonly installation: OwnershipEnginePostgresPostgresClusterInstallation;
    readonly system?: number | bigint | null;
}

export interface OwnershipEnginePostgresPostgresClusterInstallation {
    readonly spatial: boolean;
    readonly databases?: { readonly [key: string]: string };
    readonly libraries?: ReadonlyArray<string>;
}

export type OwnershipEngineReverseProxy = "reverse-proxy";

/** Build settings for a project of the repository. */
export interface Package {
    /** Path of the project relative to the repository root. */
    readonly path: string;
    /** Cache directories relative to the repository root, preserved between builds. */
    readonly cache: ReadonlyArray<string>;
    /** Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`. */
    readonly env: { readonly [key: string]: Expression };
    /** Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable. */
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

export type Part = LiteralUnion<PartName> | PartSubnet | PartNatGateway | PartPeering | PartIpForwarding | PartRouteTable;

export interface PartIpForwarding {
    readonly ipForwarding: string;
}

export type PartName = "network" | "firewall" | "ingress";

export interface PartNatGateway {
    readonly natGateway: IpNet;
}

export interface PartPeering {
    readonly peering: string;
}

export interface PartRouteTable {
    readonly routeTable: IpNet;
}

export interface PartSubnet {
    readonly subnet: IpNet;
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

export type Passed = LiteralUnion<PassedName> | PassedRefused | PassedMember | PassedFewer | PassedCosts | PassedIncomparable;

export interface PassedCosts {
    readonly costs: Rate;
}

export interface PassedFewer {
    readonly fewer: PassedFewerFields;
}

export interface PassedFewerFields {
    readonly goal: LiteralUnion<Goal>;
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

export type PassedName = "cordoned" | "equal" | "better";

export interface PassedRefused {
    readonly refused: PlacementConflict;
}

/** Why a step waits for a person. */
export type Pause = PauseInconclusive | PauseIrreversible;

export interface PauseInconclusive {
    readonly inconclusive: ReadonlyArray<Gap>;
}

export interface PauseIrreversible {
    readonly irreversible: PauseIrreversibleFields;
}

export interface PauseIrreversibleFields {
    readonly measures: ReadonlyArray<CauseExceededExceededMeasure>;
    readonly obstacles: ReadonlyArray<string>;
}

export interface Peering {
    readonly network: string;
    readonly remote: string;
    readonly state: LiteralUnion<State>;
}

export interface PendingEffect {
    readonly key: string;
    readonly name: string;
    readonly parent: string | null;
    readonly receipt: string | null;
}

export type Permit = "offered" | "withdrawn" | "revoked";

export type Phase = PhasePreparing | PhaseStarted | PhaseWaiting | PhaseSubmitted | PhaseAdvanced | PhaseCompleted | PhasePending | PhaseFailed | PhaseWithheld;

export interface PhaseAdvanced {
    readonly status: "advanced";
    readonly activity: Activity;
}

export interface PhaseCompleted {
    readonly status: "completed";
}

export interface PhaseFailed {
    readonly status: "failed";
    readonly failure: Failure<null>;
}

export interface PhasePending {
    readonly status: "pending";
    readonly reason: string;
}

export interface PhasePreparing {
    readonly status: "preparing";
}

export interface PhaseStarted {
    readonly status: "started";
    readonly request: string;
    readonly resumed: boolean;
}

export interface PhaseSubmitted {
    readonly status: "submitted";
    readonly object: string | null;
}

export interface PhaseWaiting {
    readonly status: "waiting";
    readonly needs: { readonly [key: string]: Wait };
    readonly reason: string | null;
    readonly retryIn: Duration | null;
}

export interface PhaseWithheld {
    readonly status: "withheld";
    readonly needs: { readonly [key: string]: Wait };
}

/** Placement rule for a workload or service instance, including where it can run, its replica count and process size. */
export interface Place {
    /** App, process, container, daemon, volume, named instance, or resource category to place. The `on` of an app holds for each of its processes, tasks included, whose own rule states none. Its other fields count and size its only process. A volume without a rule goes where the rules of the programs that mount it agree. */
    readonly workload: PlaceWorkload;
    /** Copies of a continuous process, as a count or as a range that follows its use. Defaults to 1. Other workloads support one copy, and a PostgreSQL instance has `standbys`. Hosted services manage their own replicas. */
    readonly replicas: Replicas;
    /** CPUs requested and limited per replica of a process here. Omit to use what the process states for every environment. */
    readonly cpus?: number | null;
    /** GPUs required per replica of a process here. Omit to use what the process states for every environment. */
    readonly gpus?: number | null;
    /** Memory requested and limited per replica of a process here. Omit to use what the process states for every environment. */
    readonly memory?: string | null;
    /** Eligible machines and machine pools, or one cluster for a process or a volume. Omit to use every machine in the environment that is reserved for nothing else, and its machine pools for a continuous process that keeps no data on a machine. An instance with `hosted` takes no machine. One with `standbys` takes one more than their `count`. */
    readonly on?: PlaceOn | null;
    /** Existing Kubernetes service in the namespace that leads to this process from now on. The engine changes nothing of it but the pods it selects, and gives it back once the process or this field leaves. */
    readonly service?: string | null;
}

/** Eligible machines and machine pools, or one cluster for a process or a volume. Omit to use every machine in the environment that is reserved for nothing else, and its machine pools for a continuous process that keeps no data on a machine. An instance with `hosted` takes no machine. One with `standbys` takes one more than their `count`. */
export type PlaceOn = string | ReadonlyArray<string>;

/** App, process, container, daemon, volume, named instance, or resource category to place. The `on` of an app holds for each of its processes, tasks included, whose own rule states none. Its other fields count and size its only process. A volume without a rule goes where the rules of the programs that mount it agree. */
export type PlaceWorkload = LiteralUnion<ResourceKind> | (string & Record<never, never>);

export interface Placement {
    readonly network: string;
    readonly subnet: string | null;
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
    readonly resource: LiteralUnion<ComputeResource>;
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
    readonly stranded: PlacementConflictStrandedStrandedLink;
}

export interface PlacementConflictStrandedStrandedLink {
    readonly from: string;
    readonly relation: LiteralUnion<Relation>;
    readonly to: string;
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
    readonly untried: LiteralUnion<SearchInterruption>;
}

export type Plan = PlanLocal | PlanNamed;

export interface PlanInput {
    readonly apps?: ReadonlyArray<string>;
    readonly environment?: string;
    readonly out?: string | null;
}

export interface PlanLocal {
    readonly backend: string;
    readonly environment: string;
    readonly changes: ReadonlyArray<Change> | null;
    readonly applications: { readonly [key: string]: Application };
    readonly instances: { readonly [key: string]: Service };
    readonly containers: ReadonlyArray<Container>;
    readonly daemons: ReadonlyArray<Daemon>;
    readonly scope: "local";
    readonly exec: { readonly [key: string]: ReadonlyArray<string> };
    readonly observed: { readonly [key: string]: ObservedContainer } | null;
    readonly artifacts?: { readonly [key: string]: AppImage };
    readonly awaitingRestore?: { readonly [key: string]: { readonly [key: string]: Wait } };
    readonly drift?: Report | null;
    readonly failures?: ReadonlyArray<string>;
    readonly imports?: { readonly [key: string]: ImportReport };
    readonly inputs?: { readonly [key: string]: Inputs };
    readonly rollouts?: { readonly [key: string]: Rollout };
    readonly volumes?: ReadonlyArray<Volume>;
}

export interface PlanNamed {
    readonly backend: string;
    readonly environment: string;
    readonly changes: ReadonlyArray<Change> | null;
    readonly applications: { readonly [key: string]: Application };
    readonly instances: { readonly [key: string]: Service };
    readonly containers: ReadonlyArray<Container>;
    readonly daemons: ReadonlyArray<Daemon>;
    readonly scope: "named";
    readonly basis: string | null;
    readonly ingress: Ingress | null;
    readonly routes: ReadonlyArray<Addressed>;
    readonly images: ReadonlyArray<string>;
    readonly machines: { readonly [key: string]: Machine };
    readonly databases: { readonly [key: string]: Offer };
    readonly buckets: ReadonlyArray<BucketEvidence>;
    readonly missing: ReadonlyArray<string>;
    readonly declaredNetworks: ReadonlyArray<Vpc>;
    readonly platforms: { readonly [key: string]: ReadonlyArray<string> };
    readonly zones: ReadonlyArray<PlanNamedZonesObservation>;
    readonly overlay: string | null;
    readonly failures: ReadonlyArray<string>;
    readonly artifacts?: { readonly [key: string]: AppImage };
    readonly assets?: ReadonlyArray<readonly [string, PlanNamedAssetsItem2Observation | null]>;
    readonly awaitingRestore?: { readonly [key: string]: { readonly [key: string]: Wait } };
    readonly backup?: Backups;
    readonly backupCoverage?: Coverage;
    readonly choices?: { readonly [key: string]: Choice };
    readonly connectivity?: { readonly [key: string]: Network };
    readonly copies?: { readonly [key: string]: CopiedResource };
    readonly disks?: { readonly [key: string]: Estimate };
    readonly drift?: Report | null;
    readonly exposures?: { readonly [key: string]: Exposure };
    readonly filesystems?: { readonly [key: string]: Estimate };
    readonly holdings?: ReadonlyArray<Holdings>;
    readonly imports?: { readonly [key: string]: ImportReport };
    readonly inputs?: { readonly [key: string]: Inputs };
    readonly managed?: { readonly [key: string]: PlanNamedManagedChange };
    readonly notes?: ReadonlyArray<Note>;
    readonly paths?: ReadonlyArray<PlanNamedPathsCallerPath>;
    readonly quotas?: { readonly [key: string]: ReadonlyArray<Quota> };
    readonly renamed?: { readonly [key: string]: string };
    readonly rollouts?: { readonly [key: string]: Rollout };
    readonly schemas?: ReadonlyArray<Schema>;
    readonly selection?: { readonly [key: string]: Member };
    readonly undeclared?: { readonly [key: string]: Stays };
    readonly unoffered?: { readonly [key: string]: string };
    readonly unscheduled?: string | null;
    readonly volumes?: ReadonlyArray<Volume>;
}

export interface PlanNamedAssetsItem2Observation {
    readonly identity: Identity;
    readonly location: ObservationLocation;
    readonly ready: boolean;
    readonly observed: AssetDetails;
    readonly failure?: string | null;
    readonly name?: string | null;
    readonly owner?: Owner | null;
    readonly revision?: string | null;
}

export interface PlanNamedManagedChange {
    readonly configuration: HostedServer;
    readonly status: Status;
    readonly firewall: PlanNamedManagedChangeFirewall | null;
    readonly differs: ReadonlyArray<LiteralUnion<PlanNamedManagedChangeDiffersPart>>;
    readonly refusal: Refusal | null;
    readonly isUnfinished: boolean;
}

export type PlanNamedManagedChangeDiffersPart = "sources" | "capacity" | "endpoint";

export interface PlanNamedManagedChangeFirewall {
    readonly sources: ReadonlyArray<Source>;
    readonly awaited: ReadonlyArray<string>;
}

export interface PlanNamedPathsCallerPath {
    readonly caller: string;
    readonly server: string;
    readonly from: string;
    readonly route: PlanNamedPathsCallerPathRoute;
    readonly encryption: LiteralUnion<Encryption>;
    readonly to?: string | null;
}

export type PlanNamedPathsCallerPathRoute = LiteralUnion<RouteName> | PlanNamedPathsCallerPathRouteOwn | PlanNamedPathsCallerPathRouteLink | PlanNamedPathsCallerPathRouteInternet;

export interface PlanNamedPathsCallerPathRouteInternet {
    readonly internet: PlanNamedPathsCallerPathRouteInternetFields;
}

export interface PlanNamedPathsCallerPathRouteInternetFields {
    readonly from: ReadonlyArray<string> | null;
}

export interface PlanNamedPathsCallerPathRouteLink {
    readonly link: PlanNamedPathsCallerPathRouteLinkLink;
}

export interface PlanNamedPathsCallerPathRouteLinkLink {
    readonly carrier: PlanNamedPathsCallerPathRouteLinkLinkCarrier;
    readonly to: Attachment;
    readonly from: Attachment;
}

export type PlanNamedPathsCallerPathRouteLinkLinkCarrier = PlanNamedPathsCallerPathRouteLinkLinkCarrierMesh | PlanNamedPathsCallerPathRouteLinkLinkCarrierNetwork | PlanNamedPathsCallerPathRouteLinkLinkCarrierPeering | PlanNamedPathsCallerPathRouteLinkLinkCarrierGateway;

export interface PlanNamedPathsCallerPathRouteLinkLinkCarrierGateway {
    readonly type: "gateway";
    readonly network: string;
    readonly host: string;
}

export interface PlanNamedPathsCallerPathRouteLinkLinkCarrierMesh {
    readonly type: "mesh";
    readonly network: string;
    readonly device?: string | null;
}

export interface PlanNamedPathsCallerPathRouteLinkLinkCarrierNetwork {
    readonly type: "network";
    readonly network: string;
}

export interface PlanNamedPathsCallerPathRouteLinkLinkCarrierPeering {
    readonly type: "peering";
    readonly network: string;
    readonly peer: string;
}

export interface PlanNamedPathsCallerPathRouteOwn {
    readonly own: PlanNamedPathsCallerPathRouteOwnFields;
}

export interface PlanNamedPathsCallerPathRouteOwnFields {
    readonly to: Attachment;
    readonly from: string | null;
}

export interface PlanNamedZonesObservation {
    readonly identity: Identity;
    readonly location: ObservationLocation;
    readonly ready: boolean;
    readonly observed: PlanNamedZonesObservationObservedZone;
    readonly failure?: string | null;
    readonly name?: string | null;
    readonly owner?: Owner | null;
    readonly revision?: string | null;
}

export interface PlanNamedZonesObservationObservedZone {
    readonly domain: string;
    readonly provider: Provider | null;
    readonly account: string | null;
    readonly status: string | null;
    readonly visibility: LiteralUnion<Visibility> | null;
    readonly nameServers: ReadonlyArray<string>;
}

export interface PlannedImage {
    readonly repository: string;
    readonly capture: string;
    readonly image?: string | null;
}

export type Point = LiteralUnion<PointLatest> | PointBackup | PointTime;

export interface PointBackup {
    readonly backup: string;
}

export type PointLatest = "latest";

export interface PointTime {
    readonly time: string;
}

export interface Pool {
    readonly database: string;
    readonly access: LiteralUnion<PoolAccess>;
    readonly user: string;
    readonly limit: number | bigint | null;
    readonly active_clients: number | bigint;
    readonly waiting_clients: number | bigint;
    readonly active_servers: number | bigint;
    readonly idle_servers: number | bigint;
    readonly starting_servers: number | bigint;
    readonly oldest_wait: Duration;
}

export type PoolAccess = "session" | "transaction" | "reading";

export interface Pooler {
    readonly port: number;
    readonly is_ready?: boolean;
}

export interface PoolerSample {
    readonly time: string;
    readonly pools: ReadonlyArray<Pool>;
    readonly paused: ReadonlyArray<string>;
}

export interface Ports {
    readonly first: number;
    readonly last: number;
}

export interface Position {
    readonly file: string;
    readonly line: number;
}

/** PostgreSQL database with its own connection settings, schema, and limits. */
export interface Postgres {
    /** PostgreSQL extensions to install. List each extension once, by its name or with one version. */
    readonly extensions: ReadonlyArray<Extension>;
    /** Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration. */
    readonly settings: { readonly [key: string]: SettingValue };
    /** Limits for this database's use of its PostgreSQL server. */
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
    /** Tables whose rows stay behind, such as `audit.*`. The copy has them empty. */
    readonly omit: ReadonlyArray<string>;
    /** Folder of SQL files relative to the application source. They run in name order in an isolated server before `omit` empties its tables, as an administrator from whom row-level security hides nothing. */
    readonly sanitize?: string | null;
}

/** Limits for the connections and the disk space of one PostgreSQL database. */
export interface PostgresLimits {
    /** Extra direct connections reserved beyond one per app replica. Defaults to one. */
    readonly reservedConnections: number;
    /** Part of a table that may be unused space before maintenance rewrites it, beside its readers and writers. Defaults to 0.5. */
    readonly unusedSpace: number;
    /** Part of the free disk for temporary files of queries, divided among the sessions. By default, all databases share half of it. */
    readonly tempFiles?: number | null;
}

export interface PostgresStore {
    readonly url: string;
    /** Credential variable prefix for the login's password. */
    readonly credential?: string | null;
}

/** Desired schema, specified by a SQL folder path or a schema configuration with renames, allowed changes and partitions. */
export type PostgresStructure = string | Structure;

export type PowerState = "starting" | "running" | "paused" | "stopping" | "shut-down" | "stopped" | "suspended" | "deleting" | "deleted" | "unknown";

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
    readonly outcomes: ReadonlyArray<Outcome>;
}

export type Price = PriceUsage | PricePrepaid | PriceMetered;

export interface PriceMetered {
    readonly product: string;
    readonly currency: string;
    readonly amount: string;
    readonly measure: LiteralUnion<Measure>;
    readonly charge: "metered";
    /** Other amounts for what goes beyond a quantity. */
    readonly tiers?: ReadonlyArray<TierRate>;
}

export interface PricePrepaid {
    readonly product: string;
    readonly currency: string;
    readonly charge: "prepaid";
    readonly terms: ReadonlyArray<Term>;
}

export interface PriceUsage {
    readonly product: string;
    readonly currency: string;
    readonly amount: string;
    readonly measure: LiteralUnion<Measure>;
    readonly period: LiteralUnion<RatePeriod>;
    readonly charge: "usage";
    /** Most that a calendar month costs, however long it is used. */
    readonly monthlyCap?: string | null;
}

export interface ProbeIdentity {
    readonly namespace: string;
    readonly environment: string;
    readonly name: string;
    readonly location: string;
}

export interface Process {
    readonly process: string;
    readonly entry: ReadonlyArray<string> | null;
    readonly port: number | null;
    readonly published: number | null;
    readonly memory: string | null;
    readonly cpus: number | null;
    readonly gpus: number | null;
    readonly run: ProcessRun;
    readonly on: { readonly [key: string]: number | bigint };
    readonly keep: Lifecycle;
    readonly unavailable: string | null;
    readonly callers?: ReadonlyArray<string>;
    readonly mounts?: { readonly [key: string]: string };
    readonly timeout?: string | null;
}

export type ProcessRun = LiteralUnion<ProcessRunName> | ProcessRunSeed | ProcessRunSchedule;

export type ProcessRunName = "continuous" | "release" | "manual";

export interface ProcessRunSchedule {
    readonly schedule: Schedule;
}

export interface ProcessRunSeed {
    readonly seed: string;
}

export type ProcessState = LiteralUnion<ProcessStateNotLoaded> | ProcessStateRunning | ExitStatus;

export type ProcessStateNotLoaded = "not-loaded";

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
    /** What the program needs when the contents change while it runs. Another path, owner or mode restarts it. */
    readonly change: LiteralUnion<OnChange>;
    /** Permissions. Defaults to `0600` for private contents and `0644` for public ones. */
    readonly mode?: string | null;
    /** Owner as `user` or `user:group`, each by name or number. Defaults to the user the program runs as. */
    readonly owner?: string | null;
}

export interface ProgramRemoval {
    readonly owner: string | null;
    readonly program: Running;
}

export interface ProgramUse {
    readonly on: ReadonlyArray<string>;
    readonly copies: number | bigint;
    readonly isWaiting: boolean;
    readonly yields: boolean;
}

export type Progress = ProgressRun | ProgressRunEvent | ProgressTakeover | ProgressRevision | ProgressChange | ProgressCurrent | ProgressActivity | ProgressOutput | ProgressException | ProgressWritten | ProgressDashboard | ProgressFailed | ProgressSettled | ProgressResend | ProgressBucketRestore | ProgressServerCopy;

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
    readonly phase: Phase;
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

export interface ProgressResend {
    readonly receiver: string;
    readonly delivery: string;
    readonly occurrence: string;
    readonly part: number;
    readonly kind: "resend";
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
    readonly phase: Phase;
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
    readonly apps?: ReadonlyArray<string>;
    readonly out?: string | null;
}

export interface Promoted {
    readonly release: string;
    readonly replaces: string | null;
}

export interface Promotion {
    readonly backend: string;
    readonly from: string;
    readonly environment: string;
    readonly apps: { readonly [key: string]: Promoted };
    readonly staying: ReadonlyArray<string>;
}

export type PromotionReport = PromotionReportReceipt | PromotionReportPlan | PromotionReportApplied | PromotionReportPartialPlan;

export interface PromotionReportApplied {
    readonly kind: "applied";
    readonly value: Applied;
}

export interface PromotionReportPartialPlan {
    readonly kind: "partialPlan";
    readonly value: Plan;
}

export interface PromotionReportPlan {
    readonly kind: "plan";
    readonly value: Promotion;
}

export interface PromotionReportReceipt {
    readonly kind: "receipt";
    readonly value: RunHandle;
}

export type Property = "host" | "port" | "user" | "password" | "database" | "url" | "poolUrl" | "endpoint" | "region" | "bucket" | "accessKeyId" | "secretAccessKey" | "forcePathStyle" | "requestChecksumCalculation" | "prefix" | "store" | "name" | "app" | "readUrl" | "tls" | "authority" | "issuer" | "discoveryUrl" | "jwksUrl" | "audience" | "clientId" | "clientSecret" | "callback" | "scopes" | "publicUrl" | "value";

export type Protocol = LiteralUnion<ProtocolName> | ProtocolTcp | ProtocolUdp;

export type ProtocolName = "icmp" | "any";

export interface ProtocolTcp {
    readonly tcp: Ports;
}

export interface ProtocolUdp {
    readonly udp: Ports;
}

export type Provider = LiteralUnion<ProviderName> | (string & Record<never, never>);

export interface ProviderImpact {
    readonly provider: Provider;
    readonly id: string;
    readonly immutable_id: string;
    readonly storage: LiteralUnion<StorageDisposition>;
    readonly volumes: ReadonlyArray<string>;
    readonly allocation: Allocation | null;
}

export type ProviderName = "aws" | "azure" | "backblaze" | "cloudflare" | "digitalocean" | "doppler" | "github" | "google" | "hostinger" | "incus" | "neon" | "netbird" | "open-bao" | "rustfs" | "s3-compatible" | "seaweedfs" | "tailscale";

export type Provision = "allocate" | "initialize" | "adopt" | "resize" | "start";

export interface PruneInput {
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
    readonly unreached: ReadonlyArray<UnreachedSubject>;
    readonly failures: ReadonlyArray<string>;
    readonly forgotten?: ReadonlyArray<Store>;
    readonly servers?: ReadonlyArray<PrunedServer>;
}

export interface PrunedServer {
    readonly instance: string;
    readonly isRemoved: boolean;
    readonly expired: ReadonlyArray<string>;
    readonly remaining: ReadonlyArray<string>;
    readonly formerStore?: Store | null;
    readonly recoverableSince?: string | null;
}

export interface PrunedSubject {
    readonly folder: string;
    readonly subject: Subject;
    readonly expired: ReadonlyArray<RestorePoint>;
    readonly remaining: ReadonlyArray<RemainingPoint>;
    readonly restorableSince: string | null;
    readonly findings: ReadonlyArray<string>;
    readonly formerStore?: Store | null;
}

export interface PublicAccessBlock {
    readonly blockPublicAcls: boolean;
    readonly ignorePublicAcls: boolean;
    readonly blockPublicPolicy: boolean;
    readonly restrictPublicBuckets: boolean;
}

export interface Publication {
    readonly volume: string;
    readonly version: string;
    readonly readers: ReadonlyArray<string>;
    readonly interrupted: ReadonlyArray<string>;
    readonly nextApply: ReadonlyArray<string>;
    readonly deleted: ReadonlyArray<string>;
    readonly applied: boolean;
    readonly former?: string | null;
    readonly upload?: Upload | null;
}

export interface Published {
    readonly port: number;
    readonly host: string;
    readonly url: string | null;
}

export interface PublishedCopy {
    readonly resources: { readonly [key: string]: CopiedResource };
    readonly schedules: string | null;
    readonly expires: string | null;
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

export type QueryReport = QueryReportBatches | QueryReportCopies | QueryReportErrors | QueryReportExports | QueryReportReleases | QueryReportRoutes | QueryReportSeries | QueryReportServices | QueryReportTraces;

export interface QueryReportBatches {
    readonly kind: "batches";
    readonly value: PageOfStoredBatch;
}

export interface QueryReportCopies {
    readonly kind: "copies";
    readonly value: PageOfCopyUsage;
}

export interface QueryReportErrors {
    readonly kind: "errors";
    readonly value: PageOfErrorGroup;
}

export interface QueryReportExports {
    readonly kind: "exports";
    readonly value: ReadonlyArray<QueueStatus>;
}

export interface QueryReportReleases {
    readonly kind: "releases";
    readonly value: PageOfReleaseStatistics;
}

export interface QueryReportRoutes {
    readonly kind: "routes";
    readonly value: PageOfRouteStatistics;
}

export interface QueryReportSeries {
    readonly kind: "series";
    readonly value: PageOfStoredSeries;
}

export interface QueryReportServices {
    readonly kind: "services";
    readonly value: PageOfRouteStatistics;
}

export interface QueryReportTraces {
    readonly kind: "traces";
    readonly value: PageOfTrace;
}

/** Job queue. A name lets another app receive its jobs. A queue without a name belongs to its app. */
export interface Queue {
    /** Time to keep a job after it completes or fails. Defaults to 7 days. Dead letters also wait for alert delivery or manual release. */
    readonly keep: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one. */
    readonly database?: string | null;
    /** Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value. */
    readonly message?: JsonValue | null;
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

export interface QueuePauseInput {
    readonly address: string;
    readonly database?: Database | null;
    readonly environment?: string;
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
    readonly position: string;
    readonly database?: Database | null;
    readonly environment?: string;
}

export type QueueState = QueueStateActivity | QueueStateJob;

export interface QueueStateActivity {
    readonly kind: "activity";
    readonly value: QueueActivity;
}

export interface QueueStateJob {
    readonly kind: "job";
    readonly value: JobStatus | null;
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
    readonly signal: LiteralUnion<TelemetrySignal>;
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
    readonly job?: string | null;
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
    readonly evidence: ReadingOfListing;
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
    readonly per: LiteralUnion<RatePeriod>;
    /** Amount for a whole month, where a cap makes it less than the hours add up to. */
    readonly monthly?: number | null;
}

/** Period of an amount. A month has 730 hours, and a year has twelve months. */
export type RatePeriod = "second" | "hour" | "day" | "week" | "month" | "year";

export type Reached = "target" | "endOfWal";

export interface Reader {
    readonly owner: string;
    readonly object: string;
}

export type Readiness = "notify" | Ready;

export type Reading = ReadingUnknown | ReadingAbsent | ReadingValue;

export interface ReadingAbsent {
    readonly state: "absent";
}

export type ReadingOfAccelerators = Accelerators | UnavailableReading;

export type ReadingOfArrayOfFilesystem = ReadonlyArray<Filesystem> | UnavailableReading;

export type ReadingOfArrayOfInterface = ReadonlyArray<Interface> | UnavailableReading;

export type ReadingOfArraySize3OfFloat = readonly [number, ...ReadonlyArray<number>] | UnavailableReading;

export type ReadingOfContainerState = ContainerState | UnavailableReading;

export type ReadingOfDistribution = Distribution | UnavailableReading;

export type ReadingOfDouble = number | UnavailableReading;

export type ReadingOfFilesystem = Filesystem | UnavailableReading;

export type ReadingOfListing = Listing | UnavailableReading;

export type ReadingOfMapOfContainer = { readonly [key: string]: ReadingOfMapOfContainerMeasuredContainer } | UnavailableReading;

export interface ReadingOfMapOfContainerMeasuredContainer {
    readonly id: string;
    readonly process: string | null;
    readonly running: boolean;
    readonly release: string | null;
}

export type ReadingOfMapOfDiskActivity = { readonly [key: string]: DiskActivity } | UnavailableReading;

export type ReadingOfMapOfDouble = { readonly [key: string]: number } | UnavailableReading;

export type ReadingOfMapOfInterfaceActivity = { readonly [key: string]: InterfaceActivity } | UnavailableReading;

export type ReadingOfMemory = Memory | UnavailableReading;

export type ReadingOfNonZeroU32 = number | UnavailableReading;

export type ReadingOfNullableMeasurements = Measurements | UnavailableReading;

export type ReadingOfPressure = Pressure | UnavailableReading;

export type ReadingOfSetOfString = ReadonlyArray<string> | UnavailableReading;

export type ReadingOfStatement = Statement | UnavailableReading;

export type ReadingOfUsage = Usage | UnavailableReading;

export type ReadingOfUuid = string | UnavailableReading;

export interface ReadingUnknown {
    readonly state: "unknown";
}

export interface ReadingValue {
    readonly state: "value";
    readonly value: JsonValue;
}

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

export type Reason = LiteralUnion<ReasonName> | ReasonDeclared | ReasonDrifted | ReasonRequired | ReasonAdopted;

export interface ReasonAdopted {
    readonly adopted: string;
}

export interface ReasonDeclared {
    readonly declared: ReadonlyArray<string>;
}

export interface ReasonDrifted {
    readonly drifted: ReadonlyArray<string>;
}

export type ReasonName = "missing" | "unrecorded" | "undeclared" | "unfinished" | "stopped" | "requested" | "standing";

export interface ReasonRequired {
    readonly required: string;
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
    /** Time to keep a job after it completes or fails. Defaults to 7 days. Dead letters also wait for alert delivery or manual release. */
    readonly keep: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value. */
    readonly message?: JsonValue | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

export interface Recipient {
    readonly receiver: string;
    readonly endpointId: string;
    readonly firing: Delivery;
    readonly recovery: Delivery | null;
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

export type Recovery = LiteralUnion<RecoveryCapacity> | RecoveryFormerHost | RecoveryGroup;

export type RecoveryCapacity = "capacity";

export interface RecoveryEnd {
    readonly timeline: number;
    readonly position: string;
    readonly committed: string | null;
    readonly reached: LiteralUnion<Reached>;
}

export interface RecoveryFormerHost {
    readonly "former-host": string;
}

export interface RecoveryGroup {
    readonly group: string;
}

export type RecoveryTarget = LiteralUnion<RecoveryTargetNewest> | RecoveryTargetInstant | RecoveryTargetPosition;

export interface RecoveryTargetInstant {
    readonly instant: RecoveryTargetInstantFields;
}

export interface RecoveryTargetInstantFields {
    readonly at: string;
    readonly timeline: number | null;
}

export type RecoveryTargetNewest = "newest";

export interface RecoveryTargetPosition {
    readonly position: string;
}

export type Refusal = LiteralUnion<RefusalName> | RefusalState | RefusalUnsupported | RefusalInvalid;

export interface RefusalInvalid {
    readonly invalid: string;
}

export type RefusalName = "absent" | "replaced" | "foreign";

export interface RefusalState {
    readonly state: string;
}

export interface RefusalUnsupported {
    readonly unsupported: string;
}

export interface RefusedBatch {
    readonly sequence: number | bigint;
    readonly signal: LiteralUnion<TelemetrySignal>;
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
export type RegistryConnection = "http" | RegistryConnectionAuthority;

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

export type Rehearsed = RehearsedPostgres | RehearsedRecovered | RehearsedKeyValue | RehearsedBucket | RehearsedVolume;

export interface RehearsedBucket {
    readonly objects: number | bigint;
    readonly bytes: number | bigint;
    readonly kind: "bucket";
}

export interface RehearsedKeyValue {
    readonly kind: "keyValue";
    readonly source: Dataset;
    readonly keys: number | bigint;
}

export interface RehearsedPostgres {
    readonly kind: "postgres";
    readonly source: RehearsedPostgresSourceSnapshot;
    readonly restored: VerifiedRestore;
}

export interface RehearsedPostgresSourceSnapshot {
    readonly database: string;
    readonly captured: string;
    readonly system: number | bigint;
    readonly image: string;
    readonly settings: { readonly [key: string]: string };
    readonly excluded?: ReadonlyArray<ExcludedExtension>;
}

export interface RehearsedRecovered {
    readonly kind: "recovered";
    readonly end: RecoveryEnd;
}

export interface RehearsedVolume {
    readonly id: string;
    readonly files: number | bigint;
    readonly bytes: number | bigint;
    readonly uncovered: number | bigint;
    readonly kind: "volume";
}

export interface ReindexInput {
    readonly database?: Database | null;
    readonly environment?: string;
}

export type Relation = "runs" | "needs" | "configures" | "serves" | "uses" | "calls" | "references" | "follows" | "runs-on";

export interface ReleaseAbortInput {
    readonly environment: string;
    readonly app: string;
    readonly reason?: string | null;
}

export interface ReleaseAbortStatus {
    readonly environment: string;
    readonly apps: { readonly [key: string]: AppStatus };
    readonly hosts: { readonly [key: string]: { readonly [key: string]: ReadonlyArray<string> } };
    readonly clusters?: { readonly [key: string]: ReleaseAbortStatusClustersClusterStatus };
    readonly left?: { readonly [key: string]: ReadonlyArray<string> };
}

export type ReleaseAbortStatusClustersClusterStatus = ReleaseAbortStatusClustersClusterStatusRead | ReleaseAbortStatusClustersClusterStatusUnread;

export interface ReleaseAbortStatusClustersClusterStatusRead {
    readonly state: "read";
    readonly versions: ReadonlyArray<VersionStatus>;
}

export interface ReleaseAbortStatusClustersClusterStatusUnread {
    readonly state: "unread";
    readonly reason: string;
}

export interface ReleaseContinueInput {
    readonly environment: string;
    readonly app: string;
}

/** How much worse than its predecessor a release may run. */
export interface ReleaseLimits {
    /** Percentile that `latency` limits. Defaults to 0.95. */
    readonly percentile: number;
    /** Probability with which a release that keeps the limits is never called worse. Defaults to 0.95. */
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
    readonly source: LiteralUnion<RequestSource> | null;
    readonly periods: ReadonlyArray<RequestPeriod>;
    readonly restarts: { readonly [key: string]: number | bigint };
}

export interface ReleaseStatusInput {
    readonly environment: string;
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
    readonly signal: LiteralUnion<Signal>;
}

export interface RemainingPoint {
    readonly name: string;
    readonly instant: string;
    readonly need: Need;
    readonly bytes?: number | bigint | null;
}

export type Remedy = LiteralUnion<RemedyDeclaration> | RemedyMembership | RemedyAgreement | RemedyRelocation;

export interface RemedyAgreement {
    readonly agreement: RemedyAgreementFields;
}

export interface RemedyAgreementFields {
    readonly producer: string;
}

export type RemedyDeclaration = "declaration";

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

export type RemoveReport = RemoveReportReceipt | RemoveReportPlan | RemoveReportArchiveRemoved;

export interface RemoveReportArchiveRemoved {
    readonly kind: "archiveRemoved";
    readonly value: Removed;
}

export interface RemoveReportPlan {
    readonly kind: "plan";
    readonly value: Removal;
}

export interface RemoveReportReceipt {
    readonly kind: "receipt";
    readonly value: RunHandle;
}

export interface Removed {
    readonly source: ArchivedSource;
    readonly archive: string;
    readonly wasAbsent: boolean;
    readonly forgotten?: Store | null;
}

export interface RemovedCopy {
    readonly server: string;
    readonly source: string;
    readonly copy: string;
    readonly copying: Copying;
    readonly data: Cutoff;
}

export type Renamed = string | RenamedConverted;

export interface RenamedConverted {
    readonly to: string;
    readonly up: string;
    readonly down: string;
}

export interface RenewalWindow {
    readonly from: string;
    readonly until: string;
}

export interface RepairReport {
    readonly environment: string;
    readonly machine: string | null;
    readonly pending: DeploymentIdentity | null;
    readonly unrecorded: ReadonlyArray<string>;
    readonly resources: { readonly [key: string]: RequestSettlement };
}

export interface RepeatInput {
    readonly task: string;
    readonly environment: string;
    readonly out?: string | null;
}

export type RepeatReport = RepeatReportReceipt | RepeatReportPlan | RepeatReportApplied | RepeatReportPartialPlan;

export interface RepeatReportApplied {
    readonly kind: "applied";
    readonly value: Applied;
}

export interface RepeatReportPartialPlan {
    readonly kind: "partialPlan";
    readonly value: Plan;
}

export interface RepeatReportPlan {
    readonly kind: "plan";
    readonly value: Repetition;
}

export interface RepeatReportReceipt {
    readonly kind: "receipt";
    readonly value: RunHandle;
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

export type Replacement = ReplacementAbsent | ReplacementOrdered | ReplacementActive | ReplacementCordoned | ReplacementOff | ReplacementLost;

export interface ReplacementAbsent {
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

export interface ReplacementActive {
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

export interface ReplacementCordoned {
    readonly environment: string;
    readonly machine: string;
    readonly requiresAction: boolean;
    readonly missesController: boolean;
    readonly isOnlyEntrance: boolean;
    readonly isPlanned: boolean;
    readonly applied: boolean;
    readonly state: "cordoned";
    readonly cause: LiteralUnion<MachineReportMachinesMachineStatusCordonedCause>;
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

export interface ReplacementLost {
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

export interface ReplacementOff {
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

export interface ReplacementOrdered {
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

export type Replay = "queued" | "unavailable" | "key_in_use";

export interface Replica {
    readonly owner: string;
    readonly target: string | null;
    readonly number: number | bigint | null;
}

/** Number of copies, `each` for one on every eligible machine, or a range that follows the use of the process. */
export type Replicas = LiteralUnion<ReplicasEach> | ReplicasAutoscale | number;

export interface ReplicasAutoscale {
    readonly autoscale: Autoscale;
}

export type ReplicasEach = "each";

export interface Replication {
    readonly writer: string;
    readonly system: number | bigint;
    readonly timeline: number;
    readonly failovers?: ReadonlyArray<ReplicationFailoversFailover>;
    readonly quorum?: Quorum | null;
}

export interface ReplicationFailoversFailover {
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

export interface Report {
    readonly backend: string;
    readonly environment: string;
    readonly observedAt: string;
    readonly differences: ReadonlyArray<Difference>;
    readonly unread: ReadonlyArray<ReportUnread>;
    readonly release?: string | null;
}

export interface ReportUnread {
    readonly reason: string;
    readonly address?: string | null;
}

export interface RepositoryReport {
    readonly repository: string;
    readonly needed: ReadonlyArray<NeededImage>;
    readonly foreign: number | bigint;
    readonly unneeded: { readonly [key: string]: ReadonlyArray<string> };
    readonly removed: ReadonlyArray<string>;
    readonly listsUntagged: boolean;
    readonly failure: string | null;
}

/** Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend. */
export type Request = RequestPostgres | RequestBucket | RequestCache | RequestKv | RequestStream | RequestQueue | RequestReceive | RequestIdentity | RequestProcess;

/** Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app. */
export interface RequestBucket {
    readonly bucket: Bucket;
}

/** Cache with isolated keys and pub/sub channels. The server can evict cached keys. */
export interface RequestCache {
    readonly cache: ResourceOptions;
}

/** Request sign-in for an app. Identity provider deployment is unavailable. */
export interface RequestIdentity {
    readonly identity: RequestIdentityIdentity;
}

/** Identity provider registration for an app. */
export interface RequestIdentityIdentity {
    /** Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE. */
    readonly callback?: string | null;
}

/** Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired. */
export interface RequestKv {
    readonly kv: Kv;
}

export interface RequestOutcomes {
    readonly succeeded: number | bigint;
    readonly failed: number | bigint;
}

export interface RequestPeriod {
    readonly since: string;
    readonly through: string;
    readonly counted_after: string;
    readonly outcomes: RequestOutcomes | null;
    readonly latencies: Histogram;
}

/** A PostgreSQL database. */
export interface RequestPostgres {
    readonly postgres: Postgres;
}

/** Another app's process, reached through its address. */
export interface RequestProcess {
    readonly process: string;
}

/** Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs. */
export interface RequestQueue {
    readonly queue: Queue;
}

/** Receive and process jobs from a named queue. Exactly one app can receive from each named queue. */
export interface RequestReceive {
    readonly receive: Receive;
}

export type RequestSettlement = RequestSettlementSettled | RequestSettlementClosed | RequestSettlementWaiting | RequestSettlementOpen;

export interface RequestSettlementClosed {
    readonly closed: RequestSettlementClosedFields;
}

export interface RequestSettlementClosedFields {
    readonly reason: string;
    readonly left: string | null;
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

export type RequestSource = "proxy" | "app" | "spans";

/** Append-only event stream that keeps its entries for a declared time. */
export interface RequestStream {
    readonly stream: Stream;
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
    /** Address family of a new address. Defaults to IPv4. */
    readonly family: LiteralUnion<AddressFamily>;
    /** Reserve the address in the machine's location without assigning it. */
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

export type Resource = ResourceService | ResourceProcess | ResourceEndpoint | ResourceGranted | ResourceUnresolved;

export interface ResourceEndpoint {
    readonly address: string;
    readonly category: ServiceKind;
    readonly role: string | null;
    readonly variables: ReadonlyArray<string>;
    readonly owner: string;
    readonly account: string | null;
    readonly schema: LiteralUnion<SchemaAuthority>;
}

export interface ResourceGranted {
    readonly address: string;
    readonly category: ServiceKind;
    readonly role: string | null;
    readonly variables: ReadonlyArray<string>;
    readonly contract: string;
}

export interface ResourceKey {
    readonly part: Part;
    readonly network: string;
}

/** Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category. */
export type ResourceKind = "postgres" | "bucket" | "cache" | "kv" | "stream" | "identity";

export interface ResourceOptions {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

export interface ResourceProcess {
    readonly address: string;
    readonly category: ServiceKind;
    readonly role: string | null;
    readonly variables: ReadonlyArray<string>;
    readonly process: string;
}

export interface ResourceService {
    readonly address: string;
    readonly category: ServiceKind;
    readonly role: string | null;
    readonly variables: ReadonlyArray<string>;
    readonly instance: string;
    readonly owner: string;
}

export interface ResourceUnresolved {
    readonly address: string;
    readonly category: ServiceKind;
    readonly role: string | null;
    readonly variables: ReadonlyArray<string>;
    readonly unresolved: string;
}

/** Restart policy after a daemon exits. */
export type Restart = "never" | "on-failure" | "always";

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

export interface RestoreConditions {
    readonly provider: Provider;
    readonly add: LiteralUnion<Enforcement> | null;
    readonly replace: LiteralUnion<Enforcement> | null;
    readonly remove: LiteralUnion<Enforcement> | null;
    readonly etagOmissions: ReadonlyArray<LiteralUnion<ObjectProperty>>;
}

export type RestoreOutcome = "restored" | "undone" | "lost" | "undecided" | "unreached";

export interface RestorePoint {
    readonly name: string;
    readonly instant: string;
    readonly bytes?: number | bigint | null;
}

export type RestoreReport = RestoreReportReceipt | RestoreReportPlan | RestoreReportDataRestored | RestoreReportWithdrawal | RestoreReportServerPlan | RestoreReportServerReturned | RestoreReportServerWithdrawal | RestoreReportHostedPlan | RestoreReportHostedWithdrawal | RestoreReportWithdrawn | RestoreReportRestored | RestoreReportHostedBackups;

export interface RestoreReportDataRestored {
    readonly kind: "dataRestored";
    readonly value: RestoredData;
}

export interface RestoreReportHostedBackups {
    readonly kind: "hostedBackups";
    readonly value: Restorable;
}

export interface RestoreReportHostedPlan {
    readonly kind: "hostedPlan";
    readonly value: RestoreReportHostedPlanRestoration;
}

export interface RestoreReportHostedPlanRestoration {
    readonly backend: string;
    readonly environment: string;
    readonly instance: string;
    readonly address: string;
    readonly provider: Provider;
    readonly order: RestoredServer;
    readonly databases: ReadonlyArray<string>;
    readonly borrowers?: ReadonlyArray<string>;
}

export interface RestoreReportHostedWithdrawal {
    readonly kind: "hostedWithdrawal";
    readonly value: Withdrawal;
}

export interface RestoreReportPlan {
    readonly kind: "plan";
    readonly value: RestoreReportPlanRestoration;
}

export interface RestoreReportPlanRestoration {
    readonly id: string;
    readonly backend: string;
    readonly environment: string;
    readonly store: Store;
    readonly scope: LiteralUnion<RestoreScope>;
    readonly keepUntil: string;
    readonly entries: ReadonlyArray<Entry>;
    readonly unsent?: ReadonlyArray<string>;
}

export interface RestoreReportReceipt {
    readonly kind: "receipt";
    readonly value: RunHandle;
}

export interface RestoreReportRestored {
    readonly kind: "restored";
    readonly value: Restored;
}

export interface RestoreReportServerPlan {
    readonly kind: "serverPlan";
    readonly value: ServerReturn;
}

export interface RestoreReportServerReturned {
    readonly kind: "serverReturned";
    readonly value: ReturnedServer;
}

export interface RestoreReportServerWithdrawal {
    readonly kind: "serverWithdrawal";
    readonly value: ServerRecoveryWithdrawal;
}

export interface RestoreReportWithdrawal {
    readonly kind: "withdrawal";
    readonly value: RestoreWithdrawal;
}

export interface RestoreReportWithdrawn {
    readonly kind: "withdrawn";
    readonly value: Withdrawn;
}

export type RestoreScope = "selected" | "server" | "databases" | "machineRecovery";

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
    readonly outcomes: ReadonlyArray<WithdrawnData>;
}

export interface Restored {
    readonly instance: string;
    readonly server: ObjectReference;
    readonly former: ObjectReference;
    readonly plan: Plan;
    readonly release: DeploymentIdentity | null;
    readonly released: ReadonlyArray<string>;
    readonly removed: ReadonlyArray<string>;
    readonly machines: { readonly [key: string]: MachineApplied };
    readonly notes: ReadonlyArray<Note>;
    readonly unfinished: { readonly [key: string]: Unfinished };
    readonly failures: ReadonlyArray<string>;
    readonly returnedDatabases?: ReadonlyArray<string>;
}

export interface RestoredData {
    readonly id: string;
    readonly backend: string;
    readonly environment: string;
    readonly store: Store;
    readonly scope: LiteralUnion<RestoreScope>;
    readonly keepUntil: string;
    readonly entries: ReadonlyArray<Entry>;
    readonly outcomes: ReadonlyArray<WithdrawnData>;
    readonly retained: ReadonlyArray<FormerDatabase>;
    readonly applied?: Applied | null;
    readonly reached?: { readonly [key: string]: RecoveryEnd };
    readonly unrelayed?: ReadonlyArray<Database>;
    readonly unsent?: ReadonlyArray<string>;
    readonly unstarted?: ReadonlyArray<string>;
    readonly verified?: { readonly [key: string]: VerifiedRestore };
    readonly withdrawn?: string | null;
}

export interface RestoredServer {
    readonly offering: HostedService;
    readonly region: string | null;
    readonly copy: CopyOrder;
    readonly unsent?: ReadonlyArray<string>;
}

export type Restriction = LiteralUnion<RestrictionUnversioned> | RestrictionUnlisted | RestrictionOutdated | RestrictionRestricted;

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

export type RestrictionUnversioned = "unversioned";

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

export type Retention = LiteralUnion<RetentionName> | RetentionFormer;

export interface RetentionFormer {
    readonly former: string;
}

export type RetentionName = "source" | "restoring" | "lost";

/** Server to remove from its provider account, declared where its machine was. */
export interface RetireMachine {
    readonly machine: string;
    /** Account and location of the server to retire. At Hostinger, its renewal ends and it runs until its paid term is over. */
    readonly capacity: EnvironmentMachinesMachineCapacity;
    /** Provider-assigned ID of the server to retire. The environment must already manage it. */
    readonly providerId: string;
    /** What becomes of its disks. DigitalOcean, Hostinger and Incus delete the root disk with the server, so state `delete` there. */
    readonly storage: LiteralUnion<StorageDisposition>;
}

export interface Retirement {
    readonly backend: string;
    readonly environment: string;
    readonly selection: Selection;
    readonly basis: Basis;
    readonly engines: { readonly [key: string]: string };
    readonly changes: ReadonlyArray<Change> | null;
    readonly withdrawals: { readonly [key: string]: ReadonlyArray<string> };
    readonly yielding: { readonly [key: string]: ReadonlyArray<string> };
    readonly actions: ReadonlyArray<readonly [Target, Effect]>;
    readonly outcomes: ReadonlyArray<Outcome>;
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

export interface ReturnedServer {
    readonly id: string;
    readonly backend: string;
    readonly environment: string;
    readonly instance: string;
    readonly machine: string;
    readonly owners: ReadonlyArray<string>;
    readonly successor: JsonValue;
    readonly keepUntil: string;
    readonly end: RecoveryEnd | null;
    readonly isServing: boolean;
    readonly formerDirectory: string;
    readonly endedLogins?: ReadonlyArray<string>;
    readonly passwordlessLogins?: ReadonlyArray<string>;
    readonly unsent?: ReadonlyArray<string>;
    readonly unstarted?: ReadonlyArray<string>;
    readonly withheldLogins?: ReadonlyArray<string>;
}

export interface ReviewedRelease {
    readonly fingerprint: string;
    readonly scope: ReviewedReleaseScope;
}

export interface ReviewedReleaseScope {
    readonly write: ReadonlyArray<string>;
    readonly read: ReadonlyArray<string>;
    readonly except: ReadonlyArray<string>;
}

export interface Revision {
    readonly at: string;
    readonly id: string;
}

export type Revocation = "planned" | "ended" | "ending" | "withdrawing" | "withdrawn";

export interface RevocationReport {
    readonly environment: string;
    readonly object: string;
    readonly consumer: string;
    readonly outcome: LiteralUnion<Revocation>;
    readonly programs: { readonly [key: string]: ProgramUse };
    readonly isOffered: boolean;
    readonly isStopped: boolean;
}

export type Rewritten = RewrittenMoved | RewrittenShared;

export interface RewrittenMoved {
    readonly backend: string;
    readonly completed: ReadonlyArray<Partition>;
    readonly remaining: ReadonlyArray<Partition>;
    readonly from: Store | null;
    readonly to: Store | null;
}

export interface RewrittenShared {
    readonly backend: string;
    readonly completed: ReadonlyArray<Partition>;
    readonly remaining: ReadonlyArray<Partition>;
    readonly readers: string;
}

export type Role = "primary" | "replica" | "unknown";

/** Whether the former version can serve again, and what prevents it. */
export type Rollback = LiteralUnion<RollbackPossible> | RollbackBlocked;

export interface RollbackBlocked {
    readonly blocked: ReadonlyArray<string>;
}

export interface RollbackInput {
    readonly environment: string;
    readonly out?: string | null;
    readonly to?: string | null;
}

export type RollbackPossible = "possible";

export type RollbackReport = RollbackReportReceipt | RollbackReportPlan | RollbackReportApplied | RollbackReportPartialPlan;

export interface RollbackReportApplied {
    readonly kind: "applied";
    readonly value: Applied;
}

export interface RollbackReportPartialPlan {
    readonly kind: "partialPlan";
    readonly value: Plan;
}

export interface RollbackReportPlan {
    readonly kind: "plan";
    readonly value: RollbackReportPlanRollback;
}

export interface RollbackReportPlanRollback {
    readonly backend: string;
    readonly environment: string;
    readonly release: Revision | null;
    readonly basis: string;
    readonly moves: { readonly [key: string]: string };
    readonly apps: { readonly [key: string]: RollbackReportPlanRollbackAppsRestored };
    readonly selected: ReadonlyArray<string>;
}

export interface RollbackReportPlanRollbackAppsRestored {
    readonly from: string | null;
    readonly to: string | null;
}

export interface RollbackReportReceipt {
    readonly kind: "receipt";
    readonly value: RunHandle;
}

export type Rollout = RolloutUnchanged | RolloutFirst | RolloutReplacement;

export interface RolloutFirst {
    readonly kind: "first";
    readonly copies: { readonly [key: string]: number | bigint };
}

export interface RolloutReplacement {
    readonly steps: ReadonlyArray<Step>;
    readonly kind: "replacement";
    readonly bake?: Bake | null;
    readonly conflicts?: { readonly [key: string]: SchemaConflict };
    readonly interrupted?: { readonly [key: string]: ReadonlyArray<Contention> };
}

export interface RolloutUnchanged {
    readonly kind: "unchanged";
}

export interface RotateInput {
    readonly environment: string;
    readonly addresses?: ReadonlyArray<string>;
    readonly apply?: boolean;
    readonly id?: string | null;
    readonly interrupt?: boolean;
    readonly withdraw?: boolean;
}

export type RotateReport = RotateReportPlan | RotateReportRotated;

export interface RotateReportPlan {
    readonly kind: "plan";
    readonly value: RotateReportPlan2;
}

export interface RotateReportPlan2 {
    readonly environment: string;
    readonly id: string | null;
    readonly phase: LiteralUnion<RotateReportPlan2Phase>;
    readonly addresses: ReadonlyArray<string>;
    readonly programs: { readonly [key: string]: LiteralUnion<Interruption> };
    readonly machines: ReadonlyArray<string>;
    readonly runs: ReadonlyArray<AwaitedRun>;
    readonly backups: ReadonlyArray<string>;
    readonly unsupported: { readonly [key: string]: string };
    readonly retained: ReadonlyArray<string>;
    readonly refusals: { readonly [key: string]: string };
}

export type RotateReportPlan2Phase = "issuing" | "moving" | "retiring" | "complete" | "returning" | "withdrawing" | "withdrawn";

export interface RotateReportRotated {
    readonly kind: "rotated";
    readonly value: Rotated;
}

export interface Rotated {
    readonly environment: string;
    readonly id: string;
    readonly phase: LiteralUnion<RotateReportPlan2Phase>;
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

export type Route = LiteralUnion<RouteName> | RouteOwn | RouteLink | RouteInternet;

export interface RouteInternet {
    readonly internet: RouteInternetFields;
}

export interface RouteInternetFields {
    readonly from: ReadonlyArray<string> | null;
}

export interface RouteLink {
    readonly link: Link;
}

export type RouteName = "bridge" | "loopback";

export interface RouteOwn {
    readonly own: RouteOwnFields;
}

export interface RouteOwnFields {
    readonly to: Attachment;
    readonly from: string | null;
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
    readonly routes: ReadonlyArray<RouteTableRoutesRoute>;
    readonly inherited: ReadonlyArray<RouteTableRoutesRoute>;
}

export interface RouteTableRoutesRoute {
    readonly destination: IpNet;
    readonly id: string;
    readonly nextHop: NextHop | null;
    readonly owned: boolean;
    readonly ready: boolean;
}

export type Run = "continuous" | "manual";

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
    readonly phase: Phase;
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

export type RunState = RunStateQueued | RunStateRunning | RunStateCancelling | RunStateSucceeded | RunStateFailed | RunStateCancelled;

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

export type Running = RunningVersion | RunningTask;

export interface RunningTask {
    readonly task: RunningTaskFields;
}

export interface RunningTaskFields {
    readonly uid: string;
    readonly progress: string;
}

export interface RunningVersion {
    readonly version: RunningVersionFields;
}

export interface RunningVersionFields {
    readonly copies: number;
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

export type Sample = SampleHost | SampleListing | SampleContainer | SamplePostgres | SampleDatabases | SamplePooler | SampleKeyValue | SampleExposition | SampleMetrics;

export interface SampleContainer {
    readonly container: ContainerUsage;
}

export interface SampleDatabases {
    readonly databases: DatabaseSizes;
}

export interface SampleExposition {
    readonly exposition: Batch;
}

export interface SampleHost {
    readonly host: HostSample;
}

export interface SampleKeyValue {
    readonly keyValue: SampleKeyValueKeyServerSample;
}

export interface SampleKeyValueKeyServerSample {
    readonly time: string;
    readonly info: { readonly [key: string]: SampleKeyValueKeyServerSampleInfoReading };
    readonly databases: { readonly [key: string]: Keyspace };
}

export type SampleKeyValueKeyServerSampleInfoReading = number | bigint | boolean | string;

export interface SampleListing {
    readonly listing: number | bigint;
}

export interface SampleMetrics {
    readonly metrics: ReadonlyArray<JsonValue>;
}

export interface SamplePooler {
    readonly pooler: PoolerSample;
}

export interface SamplePostgres {
    readonly postgres: ServerSample;
}

export interface SavedPlan {
    readonly saved: EvidenceAttestedHolder;
    readonly revision: Revision;
    readonly fingerprint: string;
    readonly basis: Basis;
    readonly images?: { readonly [key: string]: PlannedImage };
    readonly releases?: ReadonlyArray<string>;
}

export type ScalingCause = LiteralUnion<ScalingCauseDeclared> | ScalingCauseTarget;

export type ScalingCauseDeclared = "declared";

export interface ScalingCauseTarget {
    readonly target: ScalingCauseTargetTargetScalingTarget;
}

/** Use of the copies of a program, and the value to keep it at. */
export type ScalingCauseTargetTargetScalingTarget = ScalingTargetCpu | ScalingTargetMemory | ScalingTargetRequests | ScalingCauseTargetTargetScalingTargetQueueAge;

/** Age that the oldest job ready for the program may reach. */
export interface ScalingCauseTargetTargetScalingTargetQueueAge {
    readonly queueAge: Duration;
}

/** Use of the copies of a program, and the value to keep it at. */
export type ScalingTarget = ScalingTargetCpu | ScalingTargetMemory | ScalingTargetRequests | ScalingTargetQueueAge;

/** Part of its CPU limit that a copy uses, at most 0.9. */
export interface ScalingTargetCpu {
    readonly cpu: number;
}

/** Part of its memory limit that a copy uses, at most 0.9. */
export interface ScalingTargetMemory {
    readonly memory: number;
}

/** Age that the oldest job ready for the program may reach. */
export interface ScalingTargetQueueAge {
    readonly queueAge: string;
}

/** Requests per second that a copy gets. */
export interface ScalingTargetRequests {
    readonly requests: number;
}

/** A calendar command, with rules for runs missed during downtime and runs due while another is still active. */
export interface Schedule {
    /** Five-field cron expression with an optional time zone, such as `0 2 * * * [Europe/Vienna]`. The default zone is UTC. */
    readonly cron: string;
    /** Run the newest missed time, all missed times, or skip missed times. */
    readonly missed: LiteralUnion<MissedTimes>;
    /** Skip a run when another is active, wait for the earlier one, or allow both to run. */
    readonly overlap: LiteralUnion<Overlap>;
}

export interface Schema {
    readonly owner: string;
    readonly digest: string;
    readonly instance?: string | null;
}

export type SchemaAuthority = "read" | "reconcile";

export type SchemaConflict = LiteralUnion<SchemaConflictUnrecorded> | SchemaConflictIncompatible;

export interface SchemaConflictIncompatible {
    readonly incompatible: ReadonlyArray<string>;
}

export type SchemaConflictUnrecorded = "unrecorded";

/** User or system service manager scope. */
export type Scope = "user" | "system";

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
export type SealedFileIdentity = string | SealedFileIdentityFile;

export interface SealedFileIdentityFile {
    /** Identity file relative to the engine user's home directory. */
    readonly file: string;
}

export type SearchInterruption = "time" | "nodes";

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

export type SecretSourceEnvironmentSecretsFields = Record<string, never>;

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

export type SelectedArchive = SelectedArchiveArchive | SelectedArchiveContinuous;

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

export type Selection = LiteralUnion<SelectionWorkloads> | SelectionObsolete;

export interface SelectionObsolete {
    readonly obsolete: SelectionObsoleteFields;
}

export interface SelectionObsoleteFields {
    readonly data: ReadonlyArray<string>;
}

export type SelectionWorkloads = "workloads";

export type Selector = SelectorDatabase | SelectorResource;

export interface SelectorDatabase {
    readonly database: Database;
}

export interface SelectorResource {
    readonly resource: string;
}

/** Self-hosted service implementation that replaces the default for its category. */
export type SelfHostedService = "redis" | "rustfs";

export interface Server {
    readonly engine: Software;
    readonly version: string | null;
    readonly capacity: Capacity | null;
    readonly state: ServerState | null;
    readonly role: LiteralUnion<Role>;
    readonly network: ServerNetwork | null;
    readonly sources: ReadonlyArray<Source> | null;
    readonly endpoints: ReadonlyArray<Endpoint>;
    readonly administrator?: AdministratorLogin | null;
    readonly createdAt?: string | null;
    readonly expiresAt?: string | null;
    readonly parent?: string | null;
    readonly zone?: string | null;
}

export type ServerAdmission = LiteralUnion<ServerAdmissionName> | ServerAdmissionListed;

export interface ServerAdmissionListed {
    readonly listed: ServerAdmissionListedFields;
}

export interface ServerAdmissionListedFields {
    readonly sources: ReadonlyArray<Source>;
    readonly awaited: ReadonlyArray<string>;
    readonly removed: ReadonlyArray<Source>;
    readonly adopts: boolean;
}

export type ServerAdmissionName = "everyone" | "defaultSecurityGroup";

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
    readonly longest: string | null;
}

export interface ServerNetwork {
    readonly id: string;
    readonly dnsZone?: string | null;
    readonly public?: boolean;
}

export interface ServerRecovery {
    readonly target: RecoveryTarget;
    readonly timeline: number;
    readonly reaches: string;
    readonly backup: BaseBackup;
}

export interface ServerRecoveryWithdrawal {
    readonly id: string;
    readonly backend: string;
    readonly environment: string;
    readonly instance: string;
    readonly machine: string;
    readonly keepsRecovered: boolean;
}

export interface ServerReturn {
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

export interface ServerSample {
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

export type ServerState = LiteralUnion<ServerStateDeleting> | (string & Record<never, never>);

export type ServerStateDeleting = "deleting";

export interface Service {
    readonly name: string;
    readonly category: ServiceKind;
    readonly shares: ReadonlyArray<Share>;
    readonly hosting: Hosting;
    readonly major: number | null;
    readonly bridge: { readonly [key: string]: string };
    readonly proxy: string | null;
    readonly ready: { readonly [key: string]: Ready };
    readonly roles: { readonly [key: string]: { readonly [key: string]: ReadonlyArray<string> } };
    readonly cpus?: number | null;
    readonly declared?: string | null;
    readonly memory?: string | null;
    readonly settings?: { readonly [key: string]: SettingValue };
    readonly volume?: string | null;
}

export type ServiceEngine = "postgres" | "valkey" | "redis" | "seaweedfs" | "rustfs" | "traefik" | "zitadel" | "cloudflared";

export interface ServiceId {
    readonly name: string;
    readonly scope: LiteralUnion<Scope>;
}

export type ServiceKind = LiteralUnion<ServiceKindName> | LiteralUnion<ResourceKind>;

export type ServiceKindName = "queue" | "process" | "reverse-proxy";

export interface ServiceLevelObjective {
    readonly name: string;
    readonly target: number;
    readonly window: Duration;
    readonly interval: Duration;
}

/** How a daemon takes up a changed file while it runs. */
export type ServiceReload = "notify" | Reload;

export interface ServiceStatus {
    readonly process: ProcessState;
    readonly active: LiteralUnion<ActiveState> | null;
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

export interface Session {
    readonly pid: number;
    readonly database: string | null;
    readonly role: string | null;
    readonly application: string | null;
    readonly status: BackendStatus | null;
    readonly transaction_duration: number | null;
    readonly statement_duration: number | null;
}

export type SessionState = "starting" | "active" | "idle" | "idle in transaction" | "idle in transaction (aborted)" | "fastpath function call" | "disabled" | "unknown";

export interface SettingChanges {
    readonly reload: ReadonlyArray<string>;
    readonly restart: ReadonlyArray<string>;
    readonly reconnect: ReadonlyArray<string>;
    readonly loaded: boolean;
}

/** Text, a whole number or a boolean. */
export type SettingValue = string | number | bigint | boolean;

export type Settlement = LiteralUnion<SettlementName> | SettlementKept | SettlementUnavailable;

export interface SettlementKept {
    readonly kept: SettlementKeptKeptReason;
}

export type SettlementKeptKeptReason = LiteralUnion<SettlementKeptKeptReasonName> | SettlementKeptKeptReasonData | SettlementKeptKeptReasonStored | SettlementKeptKeptReasonUnrecorded | SettlementKeptKeptReasonAttached | SettlementKeptKeptReasonShared | SettlementKeptKeptReasonArchived | SettlementKeptKeptReasonProtected | SettlementKeptKeptReasonGranted | SettlementKeptKeptReasonRestoring | SettlementKeptKeptReasonHolding | SettlementKeptKeptReasonCrossed | SettlementKeptKeptReasonMoving | SettlementKeptKeptReasonUnretired | SettlementKeptKeptReasonUnnamed | SettlementKeptKeptReasonStated;

export interface SettlementKeptKeptReasonArchived {
    readonly archived: SettlementKeptKeptReasonArchivedFields;
}

export interface SettlementKeptKeptReasonArchivedFields {
    readonly store: string;
    readonly prefix: string;
}

export interface SettlementKeptKeptReasonAttached {
    readonly attached: ReadonlyArray<string>;
}

export interface SettlementKeptKeptReasonCrossed {
    readonly crossed: ReadonlyArray<string>;
}

export interface SettlementKeptKeptReasonData {
    readonly data: ReadonlyArray<string>;
}

export interface SettlementKeptKeptReasonGranted {
    readonly granted: SettlementKeptKeptReasonGrantedFields;
}

export interface SettlementKeptKeptReasonGrantedFields {
    readonly object: string;
    readonly users: ReadonlyArray<string>;
}

export interface SettlementKeptKeptReasonHolding {
    readonly holding: ReadonlyArray<string>;
}

export interface SettlementKeptKeptReasonMoving {
    readonly moving: ReadonlyArray<string>;
}

export type SettlementKeptKeptReasonName = "declared" | "session" | "ingress" | "ingress-owner" | "recovery" | "transition" | "unidentified" | "auto-remove" | "vanished" | "undeclared" | "ordered";

export interface SettlementKeptKeptReasonProtected {
    readonly protected: string;
}

export interface SettlementKeptKeptReasonRestoring {
    readonly restoring: readonly [string, Retention];
}

export interface SettlementKeptKeptReasonShared {
    readonly shared: string;
}

export interface SettlementKeptKeptReasonStated {
    readonly stated: string;
}

export interface SettlementKeptKeptReasonStored {
    readonly stored: string;
}

export interface SettlementKeptKeptReasonUnnamed {
    readonly unnamed: string;
}

export interface SettlementKeptKeptReasonUnrecorded {
    readonly unrecorded: string | null;
}

export interface SettlementKeptKeptReasonUnretired {
    readonly unretired: string;
}

export type SettlementName = "removed" | "absent" | "forgotten" | "released" | "emptied";

export interface SettlementUnavailable {
    readonly unavailable: string;
}

export type Severity = "info" | "warning" | "error" | "critical";

export type Share = ShareDatabase | ShareBucket | SharePrefix | ShareIdentity;

export interface ShareBucket {
    readonly owner: string;
    readonly name: string;
    readonly replicas: number | bigint;
    readonly public: boolean;
    readonly expire: string | null;
    readonly lock: boolean;
    readonly origins: ReadonlyArray<string>;
    readonly kind: "bucket";
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
}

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

export interface ShareDatabase {
    readonly owner: string;
    readonly name: string;
    readonly replicas: number | bigint;
    readonly kind: "database";
    readonly extensions: ReadonlyArray<Extension>;
    readonly settings: { readonly [key: string]: SettingValue };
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

/** Identity provider registration for an app. */
export interface ShareIdentity {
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

export interface SharePrefix {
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

export type Side = "above" | "below";

/** Shutdown signal name without the `SIG` prefix. */
export type Signal = "HUP" | "INT" | "QUIT" | "KILL" | "USR1" | "USR2" | "TERM" | "WINCH";

export interface SignalLimit {
    /** Maximum age from receipt. */
    readonly age: string;
    /** Maximum compressed bytes awaiting export per destination. Oldest deliveries drop first. */
    readonly backlog: string;
    /** Maximum total compressed payload bytes. Omit to limit by age alone. */
    readonly size?: string | null;
}

export interface SignalRetention {
    readonly metrics: SignalLimit;
    readonly logs: SignalLimit;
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

export type Skip = "missed" | "overlap" | "removed" | "recovery";

export type SlotState = LiteralUnion<SlotStateName> | SlotStateInvalid;

export interface SlotStateInvalid {
    readonly invalid: string;
}

export type SlotStateName = "active" | "synced" | "inactive";

export interface Snapshot {
    readonly bytes: number | bigint | null;
    readonly source: string | null;
    readonly created_at: string | null;
    readonly kind?: string | null;
}

/** Disk to capture. For a snapshot that already exists, a machine in its account and location also locates it. */
export type SnapshotSource = string;

export type Software = LiteralUnion<OfferEngine> | (string & Record<never, never>);

export type Source = SourceNetwork | SourceMachine | SourceTag | SourceSecurityGroup | SourceOther;

export interface SourceMachine {
    readonly machine: string;
}

export interface SourceNetwork {
    readonly network: IpNet;
}

export interface SourceOther {
    readonly other: string;
}

export interface SourceSecurityGroup {
    readonly securityGroup: string;
}

export interface SourceTag {
    readonly tag: string;
}

export type Spacing = "linear" | "logarithmic";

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
    readonly keyExchange: ReadonlyArray<string>;
    readonly hostKey: ReadonlyArray<string>;
    readonly cipher: ReadonlyArray<string>;
    readonly mac: ReadonlyArray<string>;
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

export type Stage = "workload" | "service-frontend" | "service";

export interface Standby {
    readonly receiver: LiteralUnion<WalReceiverStatus> | null;
    readonly is_disconnected: boolean;
    readonly is_paused: boolean;
    readonly replay_backlog_bytes: number | bigint | null;
    readonly replay_delay: number | null;
}

/** PostgreSQL servers that repeat every change of the writer, the one server that apps write to. Each holds all of its data, on a machine of its own. */
export interface Standbys {
    /** Number of standbys. The instance takes one machine more, for the writer. */
    readonly count: number;
    /** Standbys that must have a commit on disk before the app hears that it succeeded, up to `count`. Defaults to 0, where no commit waits and the last ones can be lost with the writer. From 1 on, losing the writer loses no such commit, but writes wait while fewer standbys answer. State fewer than `count`, so that one can fail without stopping them. */
    readonly synchronous: number;
    /** How a standby takes the place of a lost writer. Defaults to `lossless` with `synchronous`, and to `manual` without it. */
    readonly failover?: Failover | null;
}

/** When a daemon starts. */
export type Start = "boot" | "login" | "manual";

export type State = "pending" | "active" | "stale" | "deleting";

export interface StateAdoptInput {
    readonly environment: string;
    readonly machine: string;
}

export interface StateAuthorityInput {
    readonly environment: string;
}

export type StateDestination = StateDestinationLocal | Store;

export type StateDestinationLocal = "local";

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
    readonly records: { readonly [key: string]: StateRecordRecordsRecord };
    readonly contents: WithheldSnapshot;
    readonly rotation?: Rotated | null;
}

export interface StateRecordRecordsRecord {
    readonly current: StateRecordRecordsRecordCurrentRequest | null;
    readonly abandoned: ReadonlyArray<StateRecordRecordsRecordCurrentRequest>;
    readonly latest: StateRecordRecordsRecordCurrentRequest | null;
}

export interface StateRecordRecordsRecordCurrentRequest {
    readonly id: string;
    readonly at: string;
    readonly release: string | null;
    readonly action: LiteralUnion<Action>;
    readonly work: JsonValue;
    readonly inputs: { readonly [key: string]: ObjectReference };
    readonly dependencies: ReadonlyArray<string>;
    readonly references: ReadonlyArray<string>;
    readonly scope: string | null;
    readonly protected: boolean;
    readonly basis: string | null;
    readonly receipt: string | null;
    readonly outcome: StateRecordRecordsRecordCurrentRequestOutcome | null;
    readonly has_ordered?: boolean;
    readonly orders?: ReadonlyArray<JsonValue>;
    readonly waiting?: Waiting | null;
    readonly withdrawal?: StateRecordRecordsRecordCurrentRequestWithdrawal | null;
}

export interface StateRecordRecordsRecordCurrentRequestOutcome {
    readonly at: string;
    readonly result: ResultOfOutputsOrString;
}

export type StateRecordRecordsRecordCurrentRequestWithdrawal = LiteralUnion<StateRecordRecordsRecordCurrentRequestWithdrawalSuperseded> | StateRecordRecordsRecordCurrentRequestWithdrawalRequested;

export interface StateRecordRecordsRecordCurrentRequestWithdrawalRequested {
    readonly requested: string;
}

export type StateRecordRecordsRecordCurrentRequestWithdrawalSuperseded = "superseded";

export interface StateRepairInput {
    readonly environment: string;
    readonly machine?: string | null;
}

export interface StateSettleInput {
    readonly environment: string;
    readonly request: string;
    readonly absent?: boolean;
    readonly id?: string | null;
}

export interface StateShareInput {
    readonly readers: string;
}

export interface StateUnlockInput {
    readonly environment: string;
    readonly addresses?: ReadonlyArray<string>;
}

export interface Statement {
    readonly provider: Provider;
    readonly billingPeriod: RangeOfString;
    readonly charges: ReadonlyArray<StatementChargesCharge>;
    /** What the statement leaves out although it read every amount it can. */
    readonly omissions: ReadonlyArray<string>;
    /** Reads that failed, whose charges can be missing. */
    readonly failures: ReadonlyArray<string>;
    readonly balances?: ReadonlyArray<Balance>;
    /** Accounts that pay the charges. A Google Cloud project has several after it moved between them. */
    readonly billingAccountIds?: ReadonlyArray<string>;
    readonly projectBilling?: ProjectBilling | null;
    readonly subscriptions?: ReadonlyArray<Subscription>;
}

export interface StatementChargesCharge {
    readonly chargePeriodStart: string;
    readonly chargeCategory: LiteralUnion<ChargeCategory>;
    readonly billedCost: string;
    readonly billingCurrency: string;
    readonly consumedQuantity: string | null;
    readonly consumedUnit: string | null;
    readonly serviceName: string | null;
    readonly regionId: string | null;
    readonly skuId: string | null;
    readonly resourceId: string | null;
    readonly owner: Owner | null;
    readonly resourceGroup: string | null;
    readonly subAccountId: string | null;
    readonly chargeDescription: string | null;
    readonly estimated: boolean;
}

/** Range of addresses that a subnet reaches through a machine of its network. */
export interface StaticRoute {
    readonly to: IpNet;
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

export type Status = LiteralUnion<StatusName> | StatusUnrecorded | StatusRecorded | StatusLost;

export interface StatusLost {
    readonly lost: ObjectReference;
}

export type StatusName = "unordered" | "unconfirmed";

export interface StatusRecorded {
    readonly recorded: StatusRecordedFields;
}

export interface StatusRecordedFields {
    readonly object: ObjectReference;
    readonly server: StatusUnrecordedUnrecordedObservation;
}

export interface StatusUnrecorded {
    readonly unrecorded: StatusUnrecordedUnrecordedObservation;
}

export interface StatusUnrecordedUnrecordedObservation {
    readonly identity: Identity;
    readonly location: ObservationLocation;
    readonly ready: boolean;
    readonly observed: Server;
    readonly failure?: string | null;
    readonly name?: string | null;
    readonly owner?: Owner | null;
    readonly revision?: string | null;
}

export type Stays = LiteralUnion<StaysName> | StaysProtected | StaysLent;

export interface StaysLent {
    readonly lent: StaysLentFields;
}

export interface StaysLentFields {
    readonly object: string;
    readonly users: ReadonlyArray<string>;
}

export type StaysName = "undeclared" | "data" | "awaited" | "read" | "former";

export interface StaysProtected {
    readonly protected: string;
}

export interface Step {
    readonly weight: number;
    readonly copies: { readonly [key: string]: VersionCopies };
    readonly undecided?: Undecided | null;
}

/** Shutdown signal and time before forced termination. */
export interface Stop {
    /** Grace period before forced termination. Defaults to 10 seconds. */
    readonly within: string;
    /** Initial shutdown signal. Defaults to `TERM` or the container image's stop signal. */
    readonly signal?: LiteralUnion<Signal> | null;
}

export type Storage = StorageIncluded | StorageLocal | StorageAttachmentLimit;

export interface StorageAttachmentLimit {
    readonly "attachment-limit": StorageAttachmentLimitFields;
}

export interface StorageAttachmentLimitFields {
    readonly total_bytes: number | bigint;
    readonly devices: number | null;
}

export type StorageDisposition = "retain" | "delete";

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
    readonly instrument: LiteralUnion<Instrument>;
    readonly resource: { readonly [key: string]: JsonValue };
    readonly attributes: { readonly [key: string]: JsonValue };
    readonly samples: ReadonlyArray<CopyUsageReadingSample>;
}

export interface StoredSignal {
    readonly signal: LiteralUnion<TelemetrySignal>;
    readonly sequence: number | bigint | null;
}

/** A stream with separate retained history and an optional transactional publishing database. */
export interface Stream {
    /** Time to keep an entry, read or not. Defaults to 7 days. */
    readonly keep: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** The app's PostgreSQL request it publishes from. Omit to use the app's only PostgreSQL request. */
    readonly database?: string | null;
    /** Entries stored together in one partition. `keep` and `size` remove whole partitions. Defaults to 200,000. */
    readonly entriesPerPartition?: number | null;
    /** Type of each record's payload, which the generated connection of each app carries. Without one, a payload is any JSON value. */
    readonly message?: JsonValue | null;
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
    /** Longest time the app waits for a change of the schema. A change that finds no moment for its lock in that time tries again. Defaults to 3 seconds. */
    readonly lockTimeout: string;
    /** New names by the former identity of an object as a plan prints it, such as `public.orders.note` or `public.total(integer)`. While a release that knows the former name can still run, both names work. Several former names can lead to one, for environments at different releases. Entries can stay after the rename. */
    readonly renames: { readonly [key: string]: Renamed };
    /** Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused. */
    readonly allow: StructureAllow;
    /** Tables partitioned by range whose partitions are created ahead of time and dropped by age. The SQL directory declares the table without partitions. */
    readonly partitions: { readonly [key: string]: Partitioning };
}

/** Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused. */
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

/** Address range of a network, with the machines and routes in it. */
export interface Subnet {
    /** Range of the subnet inside a block of its network. New subnets take `/16` to `/28` at AWS and DigitalOcean, and up to `/29` at Azure and Google Cloud. */
    readonly cidr: IpNet;
    /** Machines with an address in the subnet, and pools whose members get one. A provider's machine joins one subnet. */
    readonly machines: ReadonlyArray<string>;
    readonly routes: ReadonlyArray<StaticRoute>;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** Give the subnet an IPv6 range beside its `cidr`, at AWS or Google Cloud. Google Cloud never takes it back. */
    readonly ipv6?: LiteralUnion<Ipv6Access> | null;
    /** AWS Availability Zone or Google Cloud region of the subnet, required for a new one. Omit it at other providers. */
    readonly location?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** NAT gateway for outbound traffic from this IPv4 subnet. */
    readonly nat?: Nat | null;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

export interface Subscription {
    readonly id: string;
    readonly name: string | null;
    readonly status: string | null;
    readonly billingPeriod: number | null;
    readonly billingPeriodUnit: string | null;
    readonly currencyCode: string | null;
    readonly totalPrice: string | null;
    readonly renewalPrice: string | null;
    readonly isAutoRenewed: boolean | null;
    readonly createdAt: string | null;
    readonly expiresAt: string | null;
    readonly nextBillingAt: string | null;
    readonly upgradePrices: ReadonlyArray<UpgradePrice> | null;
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

export interface Summary {
    readonly environment: string;
    readonly production: string;
    readonly template: string;
    readonly pull: number | bigint;
    readonly repository: number | bigint;
    readonly revision: string;
    readonly expires: string;
    readonly phase: LiteralUnion<SummaryPhase>;
    readonly urls: ReadonlyArray<string>;
}

/** Auto-generated discriminant enum variants */
export type SummaryPhase = "preparing" | "ready" | "removing";

/** Startup, restart, readiness, liveness and shutdown settings for a daemon. */
export interface Supervision {
    /** Start automatically at login for user daemons and at boot for system daemons. */
    readonly start: LiteralUnion<Start>;
    /** Restart policy after exit. Daemons restart after failure by default. */
    readonly restart: LiteralUnion<Restart>;
    /** Maximum number of start attempts. Unlimited by default. */
    readonly attempts: Attempts;
    /** Shutdown signal and grace period. */
    readonly stop: Stop;
    /** How its machine tells that the daemon hangs, and restarts it: a probe that has passed before, or the time after which systemd misses its notification. Ask the program alone, as a probe that asks a database restarts the daemon when the database is down. Local runs do not probe. */
    readonly live?: Liveness | null;
    /** Readiness probe. A daemon is ready at startup by default. */
    readonly ready?: Readiness | null;
    /** How the daemon takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. `notify` needs `ready` to be `notify` as well. */
    readonly reload?: ServiceReload | null;
}

export interface Survey {
    readonly managed: ReadonlyArray<string>;
    readonly resources: ReadonlyArray<Surveyed>;
    readonly absent?: ReadonlyArray<string>;
    readonly failures?: ReadonlyArray<string>;
}

export interface Surveyed {
    readonly identity: Identity;
    readonly location: ObservationLocation;
    readonly ready: boolean;
    readonly observed: ObservationObservedMachine;
    readonly holder: SurveyedHolder;
    readonly declared?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly failure?: string | null;
    readonly name?: string | null;
    readonly owner?: Owner | null;
    readonly requested?: string | null;
    readonly revision?: string | null;
}

export type SurveyedHolder = LiteralUnion<SurveyedHolderName> | SurveyedHolderAnother | SurveyedHolderOther;

export interface SurveyedHolderAnother {
    readonly another: string;
}

export type SurveyedHolderName = "project" | "nobody" | "unrecorded";

export interface SurveyedHolderOther {
    readonly other: string;
}

export type SuspendTimeout = LiteralUnion<SuspendTimeoutNever> | SuspendTimeoutAfter;

export interface SuspendTimeoutAfter {
    readonly after: string;
}

export type SuspendTimeoutNever = "never";

export interface Swap {
    readonly totalBytes: number | bigint;
    readonly freeBytes: number | bigint;
}

export type SyncState = "async" | "potential" | "sync" | "quorum" | "unknown";

export type SyncStatus = LiteralUnion<SyncStatusName> | SyncStatusRefused;

export type SyncStatusName = "synced" | "progressing" | "out-of-sync";

export interface SyncStatusRefused {
    readonly refused: Refusal;
}

export interface SystemPackages {
    readonly builder: ReadonlyArray<string>;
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
    readonly target: string | null;
    readonly id: string;
    readonly at: string;
    readonly timeout: string | null;
    readonly exit: Exit | null;
}

/** OpenTelemetry collector that receives the metrics, logs and traces of every app. */
export interface Telemetry {
    /** Collector base URL. HTTP exporters append the path for each signal. */
    readonly endpoint: string;
    /** Request headers the collector asks for, such as an API key, each with the name of the secret that holds its value. No plan, state or log shows the value. */
    readonly headers: { readonly [key: string]: string };
    /** Destination of logs. Defaults to the collector. */
    readonly logs?: Otlp | null;
    /** Destination of metrics. Defaults to the collector. */
    readonly metrics?: Otlp | null;
    /** Export transport. Defaults to OTLP over HTTP with binary protobuf. */
    readonly protocol?: LiteralUnion<OtlpProtocol> | null;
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
    readonly state: LiteralUnion<AlertState>;
    readonly severity: LiteralUnion<Severity>;
    readonly since: string | null;
    readonly evidence: ThresholdState;
}

export interface TelemetryAlertInput {
    readonly environment: string;
    readonly end?: ReadonlyArray<string>;
    readonly history?: string | null;
    readonly until?: string | null;
    readonly webhook?: string | null;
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
    readonly every?: string;
    readonly expectFrom?: string | null;
    readonly expectTo?: string | null;
    readonly headers?: ReadonlyArray<string>;
    readonly history?: string | null;
    readonly method?: string | null;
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
    readonly otlp?: boolean;
}

export interface TelemetryRetentionInput {
    readonly abandon?: string | null;
    readonly age?: string | null;
    readonly checks?: string | null;
    readonly history?: string | null;
    readonly signal?: TelemetrySignal | null;
}

export interface TelemetryServeInput {
    readonly bind?: string;
    readonly history?: string | null;
    readonly inFlight?: number | null;
    readonly otlp?: string | null;
    readonly requestBytes?: string | null;
    readonly requestTimeout?: string | null;
}

export type TelemetrySignal = "metrics" | "logs" | "traces";

export interface TelemetrySloInput {
    readonly objective: string;
    readonly name: string;
    readonly location: string;
    readonly namespace: string;
    readonly environment: string;
    readonly target: number;
    readonly alerts?: ReadonlyArray<string>;
    readonly every?: string;
    readonly history?: string | null;
    readonly until?: string | null;
    readonly webhook?: string | null;
    readonly webhookTimeout?: string;
    readonly window?: string;
}

export interface Term {
    /** Name of the term in an order. */
    readonly id: string;
    /** Amount of each renewal. */
    readonly amount: string;
    readonly count: number;
    readonly period: LiteralUnion<RatePeriod>;
    /** Amount of the first term, when it differs. */
    readonly firstAmount?: string | null;
}

export type Threshold = ThresholdLimit | ThresholdAbsent;

export interface ThresholdAbsent {
    readonly absent: ThresholdAbsentFields;
}

export interface ThresholdAbsentFields {
    readonly held: Duration;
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
    readonly from: string;
    readonly amount: string;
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
    readonly body: string | null;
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

export interface Transfer {
    readonly doneBytes: number | bigint;
    readonly totalBytes: number | bigint | null;
}

/** Structured data: an object, a list, a number, `null`, or a value that keeps its type. */
export type Tree = TreeObject | TreeArray | number | Expression;

/** Data in order. */
export interface TreeArray {
    readonly array: ReadonlyArray<Tree | null>;
}

/** Data by key. */
export interface TreeObject {
    readonly object: { readonly [key: string]: Tree | null };
}

export type Unattended = "workloads" | "rollouts" | "autoscaling" | "pools" | "recovery" | "failover" | "alerts";

export interface UnavailableReading {
    readonly error: string;
}

export type Undecided = LiteralUnion<UndecidedForever> | UndecidedUntil;

export type UndecidedForever = "forever";

export interface UndecidedUntil {
    readonly until: string;
}

export type Unfinished = UnfinishedPending | UnfinishedFailed | UnfinishedWithheld | UnfinishedRolling;

export interface UnfinishedFailed {
    readonly failed: string;
}

export interface UnfinishedPending {
    readonly pending: string;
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

export type UnitResult = LiteralUnion<UnitResultName> | (string & Record<never, never>);

export type UnitResultName = "success" | "resources" | "protocol" | "timeout" | "exit-code" | "signal" | "core-dump" | "watchdog" | "exec-condition" | "oom-kill" | "start-limit-hit";

export interface UnmetCopies {
    readonly desired: number | bigint;
    readonly placed: number | bigint;
    readonly limits: ReadonlyArray<PlacementConflict>;
}

export interface UnmetDemand {
    readonly since: string;
    readonly copies: UnmetCopies;
}

export type Unobserved = LiteralUnion<UnobservedName> | UnobservedBehind;

export interface UnobservedBehind {
    readonly behind: string;
}

export type UnobservedName = "unwatched" | "isolated";

export interface UnreachedSubject {
    readonly folder: string;
    readonly subject: Subject;
    readonly formerStore?: Store | null;
}

export interface Unread {
    readonly machine: string;
    readonly reason: string;
}

export interface UpInput {
    /** Addresses of the apps, processes, containers, daemons and resources to start, with everything they need. Everything by default */
    readonly names?: ReadonlyArray<string>;
    /** Let scheduled processes, daemons and queues run in a checkout that holds a copy, from their next time on */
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

export type UpdateOutcome = UpdateOutcomeCompleted | UpdateOutcomeRestarted | UpdateOutcomeRestartDue | UpdateOutcomeDeferred | UpdateOutcomeStopped;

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

export interface UpgradePrice {
    readonly itemPriceId: string | null;
    readonly price: string | null;
}

/** Packages, files, kernel settings and inbound traffic the engine maintains on this Linux host. */
export interface Upkeep {
    /** Native package names to keep installed. Removing a name leaves its package installed. */
    readonly packages: ReadonlyArray<string>;
    /** Plain text files, keyed by absolute host path. Removing a path leaves its file in place. */
    readonly files: { readonly [key: string]: HostFile };
    /** Kernel settings written to the running kernel and kept at boot. Removing a setting clears its boot declaration. */
    readonly sysctls: { readonly [key: string]: string };
    /** Use a host firewall with the same SSH operators and public routes as the provider. Requires nftables and systemd. */
    readonly firewall: boolean;
}

export interface Upload {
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
    readonly exceeded: ReadonlyArray<CauseExceededExceededMeasure>;
}

export interface VerdictInconclusive {
    readonly inconclusive: ReadonlyArray<Gap>;
}

export interface VerdictWithin {
    readonly within: ReadonlyArray<CauseExceededExceededMeasure>;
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

export interface VersionCopies {
    readonly candidate: number | bigint;
    readonly stable: number | bigint;
}

export interface VersionStatus {
    readonly process: string;
    readonly release: string;
    readonly wanted: number | bigint;
    readonly ready: number;
    readonly copies: { readonly [key: string]: CopyStatus };
    readonly obstacle?: string | null;
}

export type Visibility = "public" | "private";

export interface Volume {
    readonly id: string;
    readonly on?: ReadonlyArray<string>;
    readonly storage?: VolumeStorage | null;
}

/** Machines that can mount a volume at one time. */
export type VolumeAccess = "single-machine" | "shared" | VolumeAccessVersions;

/** Let programs on several machines read one published version. Programs change to another version one copy after the other. */
export interface VolumeAccessVersions {
    readonly versions: VolumeVersions;
}

export interface VolumeClaimRemoval {
    readonly cluster: string;
    readonly name: string;
    readonly uid: string;
}

export interface VolumeMoveInput {
    readonly environment: string;
    readonly volume: string;
    readonly apply?: boolean;
    readonly forget?: boolean;
    readonly withdraw?: boolean;
}

export interface VolumeMoveTransfer {
    readonly volume: string;
    readonly from: string;
    readonly to: string;
    readonly readers: ReadonlyArray<string>;
    readonly nextApply: ReadonlyArray<string>;
    readonly outcome: LiteralUnion<VolumeMoveTransferOutcome>;
    readonly copy?: VolumeMoveTransferCopyCopying | null;
}

export interface VolumeMoveTransferCopyCopying {
    readonly on: string;
    readonly versions: number | bigint;
    readonly bytes: number | bigint;
    readonly missingBytes: number | bigint;
    readonly availableBytes: number | bigint;
}

export type VolumeMoveTransferOutcome = "planned" | "moved" | "withdrawn" | "forgotten";

export interface VolumePublishInput {
    readonly environment: string;
    readonly volume: string;
    readonly source: string;
    readonly apply?: boolean;
}

export interface VolumeSelectInput {
    readonly environment: string;
    readonly volume: string;
    readonly version: string;
    readonly apply?: boolean;
}

export interface VolumeSource {
    readonly volume: string;
    readonly readOnly?: boolean;
    readonly subpath?: string | null;
}

/** Disk or shared filesystem that holds a volume. */
export type VolumeStorage = string;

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
    readonly blocks: readonly [IpNet, ...ReadonlyArray<IpNet>];
    /** Have AWS or Google Cloud pick an IPv6 range for the network, beside its `blocks`. Azure takes one you state in `blocks`. */
    readonly ipv6: boolean;
    readonly subnets: ReadonlyArray<Subnet>;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string | null;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<string>;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string | null;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string | null;
    /** SSH source CIDRs for this network, in place of the environment's operators. Required for public SSH on a new provider network when the environment has none. */
    readonly operators?: ReadonlyArray<IpNet>;
    /** Other networks in this environment to peer with. Declare each peering once. */
    readonly peers?: ReadonlyArray<string>;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Provider, account and location of the network. Omit it for a private network that already connects the machines. */
    readonly provider?: NetworkProvider | null;
}

export type Wait = LiteralUnion<WaitName> | WaitValues;

export type WaitEventType = "Activity" | "Buffer" | "Client" | "Extension" | "IO" | "IPC" | "Lock" | "LWLock" | "Timeout" | "unknown";

export type WaitName = "end" | "success" | "release" | "restore";

export interface WaitValues {
    readonly values: ReadonlyArray<string>;
}

export interface Waiting {
    readonly since: string;
    readonly reason: string;
    readonly awaited: LiteralUnion<Awaited>;
}

export interface WaitingApp {
    readonly since: string;
    readonly missing: ReadonlyArray<MissingImport>;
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

export type WalReceiverStatus = "starting" | "connecting" | "streaming" | "waiting" | "restarting" | "stopping" | "stopped" | "unknown";

export interface WalSender {
    readonly pid: number;
    readonly application: string | null;
    readonly status: WalSenderStatus | null;
}

export type WalSenderState = "startup" | "backup" | "catchup" | "streaming" | "stopping" | "unknown";

export interface WalSenderStatus {
    readonly client: string;
    readonly state: LiteralUnion<WalSenderState>;
    readonly sync_state: LiteralUnion<SyncState>;
    readonly write_lag: number | null;
    readonly flush_lag: number | null;
    readonly replay_lag: number | null;
    readonly replay_lag_bytes: number | bigint | null;
}

export interface Window {
    readonly opens: string;
    readonly closes: string;
}

export interface Withdrawal {
    readonly backend: string;
    readonly environment: string;
    readonly instance: string;
    readonly request: string;
    readonly point: Point;
    readonly source: string;
    readonly replacements: ReadonlyArray<string>;
}

export type WithdrawalCause = WithdrawalCauseLost | WithdrawalCauseUnserving | WithdrawalCauseUnreached | WithdrawalCauseLeaving | WithdrawalCauseUndeclared | WithdrawalCauseRequested;

export interface WithdrawalCauseLeaving {
    readonly kind: "leaving";
}

export interface WithdrawalCauseLost {
    readonly kind: "lost";
}

export interface WithdrawalCauseRequested {
    readonly kind: "requested";
    readonly holder: EvidenceAttestedHolder;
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

export interface Withdrawn {
    readonly instance: string;
    readonly server: string;
}

export interface WithdrawnData {
    readonly data: Data;
    readonly machines: ReadonlyArray<string>;
    readonly owners: ReadonlyArray<string>;
    readonly outcome: LiteralUnion<RestoreOutcome>;
}

export interface WithheldSnapshot {
    readonly archive_owners?: { readonly [key: string]: string };
    readonly changed_by?: { readonly [key: string]: string };
    readonly checkout?: Checkout | null;
    readonly conditions?: { readonly [key: string]: Condition };
    readonly copy?: DataCopy | null;
    readonly declared?: Environment | null;
    readonly draining?: { readonly [key: string]: string };
    readonly entrances?: { readonly [key: string]: WithheldSnapshotEntrancesEntrance };
    readonly former_stores?: { readonly [key: string]: FormerStore };
    readonly hosts?: { readonly [key: string]: string };
    readonly last_runs?: { readonly [key: string]: TaskRun };
    readonly maintenance?: { readonly [key: string]: WithheldSnapshotMaintenance };
    readonly plans?: { readonly [key: string]: SavedPlan };
    readonly releases?: { readonly [key: string]: Deployments };
    readonly replicas?: { readonly [key: string]: WithheldSnapshotReplicas };
    readonly rollback_hold?: string | null;
    readonly services?: WithheldSnapshotServicesRecord;
    readonly stopped?: string | null;
    readonly volumes?: Volumes;
    readonly writers?: { readonly [key: string]: Replication };
}

export interface WithheldSnapshotEntrancesEntrance {
    readonly exposure: Exposure;
    readonly hostnames: ReadonlyArray<string>;
    readonly connections: OpenConnections | null;
    readonly withdrawal: WithheldSnapshotEntrancesEntranceWithdrawal | null;
    readonly unconnected?: ReadonlyArray<string>;
}

export interface WithheldSnapshotEntrancesEntranceWithdrawal {
    readonly cause: WithdrawalCause;
    readonly at: string;
    readonly cachedUntil: string | null;
    readonly backends: ReadonlyArray<string>;
    readonly drain: string | null;
    readonly connectors: { readonly [key: string]: LiteralUnion<ConnectorStage> };
}

export interface WithheldSnapshotMaintenance {
    readonly at: string;
    readonly due: string;
    readonly unresolved?: ReadonlyArray<string>;
}

export interface WithheldSnapshotReplicas {
    readonly desired: DesiredCopies;
    readonly places: { readonly [key: string]: number | bigint };
    readonly members: { readonly [key: string]: WithheldSnapshotReplicasMembersMember };
    readonly drained?: { readonly [key: string]: LiteralUnion<Drain> };
}

export interface WithheldSnapshotReplicasMembersMember {
    readonly release: string;
    readonly settings: string;
    readonly fits: ReadonlyArray<string>;
    readonly on: string;
    readonly since: string;
    readonly copies: WithheldSnapshotReplicasMembersMemberCopies;
    readonly drain: string;
    readonly id: string | null;
    readonly ports: { readonly [key: string]: number };
    readonly service: WithheldSnapshotReplicasMembersMemberService;
    readonly addresses?: ReadonlyArray<string> | null;
    readonly retry?: Retry | null;
    readonly volumes?: { readonly [key: string]: VolumeSource };
}

export type WithheldSnapshotReplicasMembersMemberCopies = WithheldSnapshotReplicasMembersMemberCopiesNumbered | WithheldSnapshotReplicasMembersMemberCopiesCounted;

export interface WithheldSnapshotReplicasMembersMemberCopiesCounted {
    readonly counted: WithheldSnapshotReplicasMembersMemberCopiesCountedFields;
}

export interface WithheldSnapshotReplicasMembersMemberCopiesCountedFields {
    readonly wanted: number | bigint;
    readonly ready: number | bigint;
    readonly until: string | null;
}

export interface WithheldSnapshotReplicasMembersMemberCopiesNumbered {
    readonly numbered: number | bigint;
}

export type WithheldSnapshotReplicasMembersMemberService = WithheldSnapshotReplicasMembersMemberServiceStarting | WithheldSnapshotReplicasMembersMemberServiceServing | WithheldSnapshotReplicasMembersMemberServiceLeaving | WithheldSnapshotReplicasMembersMemberServiceStopped;

export interface WithheldSnapshotReplicasMembersMemberServiceLeaving {
    readonly state: "leaving";
    readonly until: string;
}

export interface WithheldSnapshotReplicasMembersMemberServiceServing {
    readonly state: "serving";
}

export interface WithheldSnapshotReplicasMembersMemberServiceStarting {
    readonly state: "starting";
    readonly until: string;
}

export interface WithheldSnapshotReplicasMembersMemberServiceStopped {
    readonly state: "stopped";
}

export interface WithheldSnapshotServicesRecord {
    readonly instances: { readonly [key: string]: WithheldSnapshotServicesRecordInstancesInstance };
}

export interface WithheldSnapshotServicesRecordInstancesInstance {
    readonly secrets: { readonly [key: string]: string };
    readonly shares: { readonly [key: string]: ShareCredentials };
    readonly copies?: { readonly [key: string]: number | bigint };
    readonly cpus?: number | null;
    readonly members?: { readonly [key: string]: WithheldSnapshotServicesRecordInstancesInstanceMembersMember };
    readonly memory?: string | null;
    readonly ownership?: Ownership | null;
    readonly poolers?: { readonly [key: string]: Pooler };
    readonly startup?: { readonly [key: string]: SettingValue };
}

export interface WithheldSnapshotServicesRecordInstancesInstanceMembersMember {
    readonly ports: { readonly [key: string]: number };
    readonly directory?: string | null;
    readonly duty?: MemberDuty | null;
    readonly fronts?: { readonly [key: string]: number };
    readonly has_certificate?: boolean;
    readonly slot?: string | null;
    readonly volume?: VolumeSource | null;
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

export interface WorkloadReceipt {
    readonly environment: string;
    readonly run: WorkloadRun;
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

export type WorkloadRunStatus = WorkloadRunStatusQueued | WorkloadRunStatusStarting | WorkloadRunStatusRunning | WorkloadRunStatusStopping | WorkloadRunStatusExited | WorkloadRunStatusSkipped | WorkloadRunStatusUnknown;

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
    readonly reason: LiteralUnion<Skip>;
}

export interface WorkloadRunStatusStarting {
    readonly state: "starting";
    readonly sent: string;
}

export interface WorkloadRunStatusStopping {
    readonly state: "stopping";
    readonly began: string | null;
    readonly reason: LiteralUnion<WorkloadRunStatusStoppingReasonStop>;
}

export type WorkloadRunStatusStoppingReasonStop = "timeout" | "removed" | "recovery";

export interface WorkloadRunStatusUnknown {
    readonly state: "unknown";
    readonly reason: string;
    readonly output: string | null;
}

export interface WorkloadRunsInput {
    readonly workload: string;
    readonly environment?: string;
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

/** DNS zone at its provider. Without `existing` or `adopt`, the engine reads the one public zone the account holds for this domain. */
export type Zone = ZoneCloudflareZone | ZoneDigitaloceanZone | ZoneAwsRoute53 | ZoneGoogleDns | ZoneAzureDns | ZoneExternalZone;

/** Amazon Route 53 public hosted zone. State its hosted zone ID as `existing` or `adopt` when the account holds several zones of the domain. */
export interface ZoneAwsRoute53 {
    readonly "aws.route53": AwsZone;
}

/** A public Azure DNS zone in its subscription and resource group. */
export interface ZoneAzureDns {
    readonly "azure.dns": AzureZone;
}

/** Cloudflare zone located by exact domain and optional account. */
export interface ZoneCloudflareZone {
    readonly "cloudflare.zone": CloudflareZone;
}

/** DigitalOcean DNS zone in the account selected by the credentials. */
export interface ZoneDigitaloceanZone {
    readonly "digitalocean.zone": DigitaloceanZone;
}

/** Domain managed outside the engine. DNS records are observed through DNS queries. */
export interface ZoneExternalZone {
    readonly externalZone: ZoneExternalZoneFields;
}

export interface ZoneExternalZoneFields {
    readonly id: string;
}

/** Cloud DNS public managed zone in its Google Cloud project. State its name or ID as `existing` or `adopt` when the project holds several zones of the domain. */
export interface ZoneGoogleDns {
    readonly "google.dns": GoogleZone;
}

export interface Operations {
    readonly "alert-acknowledge": { readonly input: AlertAcknowledgeInput; readonly output: AlertAcknowledgeReport };
    readonly "alert-list": { readonly input: AlertListInput; readonly output: AlertListReport };
    readonly "alert-silence": { readonly input: AlertSilenceInput; readonly output: AlertSilenceReport };
    readonly apply: { readonly input: ApplyInput; readonly output: ApplyReport };
    readonly "backup-create": { readonly input: BackupCreateInput; readonly output: BackupCreateBackups };
    readonly "backup-forget": { readonly input: BackupForgetInput; readonly output: ForgetReport };
    readonly "backup-list": { readonly input: BackupListInput; readonly output: BackupCreateBackups };
    readonly "backup-prune": { readonly input: BackupPruneInput; readonly output: Pruned };
    readonly "backup-remove": { readonly input: BackupRemoveInput; readonly output: RemoveReport };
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
    readonly "daemon-restart": { readonly input: DaemonRestartInput; readonly output: DaemonRestartReport };
    readonly "daemon-status": { readonly input: DaemonStatusInput; readonly output: DaemonRestartReport };
    readonly "database-promote": { readonly input: DatabasePromoteInput; readonly output: DatabaseSwitchover };
    readonly "database-status": { readonly input: DatabaseStatusInput; readonly output: DatabaseServers };
    readonly delivery: { readonly input: DeliveryInput; readonly output: ReadonlyArray<DeliveryReport> };
    readonly destroy: { readonly input: DestroyInput; readonly output: DestroyReport };
    readonly drift: { readonly input: DriftInput; readonly output: Report };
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
    readonly "machine-replace": { readonly input: MachineReplaceInput; readonly output: Replacement };
    readonly "machine-return": { readonly input: MachineReturnInput; readonly output: MachineReport };
    readonly "machine-status": { readonly input: MachineStatusInput; readonly output: MachineReport };
    readonly maintain: { readonly input: MaintainInput; readonly output: MaintenanceReport };
    readonly metrics: { readonly input: MetricsInput; readonly output: MetricsCollection };
    readonly plan: { readonly input: PlanInput; readonly output: Plan };
    readonly "preview-list": { readonly input: PreviewListInput; readonly output: Listed };
    readonly "preview-remove": { readonly input: PreviewRemoveInput; readonly output: PreviewRemoveRemoved };
    readonly promote: { readonly input: PromoteInput; readonly output: PromotionReport };
    readonly prune: { readonly input: PruneInput; readonly output: PruneRemoved };
    readonly "queue-cancel": { readonly input: QueueCancelInput; readonly output: QueueReport<boolean> };
    readonly "queue-conflicts": { readonly input: QueueConflictsInput; readonly output: QueueReport<{ readonly [key: string]: ConflictingMessage }> };
    readonly "queue-dead": { readonly input: QueueDeadInput; readonly output: QueueReport<{ readonly [key: string]: DeadLetter }> };
    readonly "queue-discard": { readonly input: QueueDiscardInput; readonly output: QueueReport<boolean> };
    readonly "queue-forget": { readonly input: QueueForgetInput; readonly output: QueueReport<boolean> };
    readonly "queue-pause": { readonly input: QueuePauseInput; readonly output: QueueReport<boolean> };
    readonly "queue-release": { readonly input: QueueReleaseInput; readonly output: QueueReport<boolean> };
    readonly "queue-replay": { readonly input: QueueReplayInput; readonly output: QueueReport<LiteralUnion<Replay>> };
    readonly "queue-resolve": { readonly input: QueueResolveInput; readonly output: QueueReport<boolean> };
    readonly "queue-seek": { readonly input: QueueSeekInput; readonly output: QueueReport<LiteralUnion<GroupChange>> };
    readonly "queue-status": { readonly input: QueueStatusInput; readonly output: QueueReport<QueueState> };
    readonly "queue-version": { readonly input: QueueVersionInput; readonly output: QueueReport<number | bigint> };
    readonly rebind: { readonly input: RebindInput; readonly output: Rebound };
    readonly reindex: { readonly input: ReindexInput; readonly output: Rebuilt };
    readonly "release-abort": { readonly input: ReleaseAbortInput; readonly output: ReleaseAbortStatus };
    readonly "release-continue": { readonly input: ReleaseContinueInput; readonly output: ReleaseAbortStatus };
    readonly "release-resume": { readonly input: ReleaseResumeInput; readonly output: Resumed };
    readonly "release-status": { readonly input: ReleaseStatusInput; readonly output: ReleaseAbortStatus };
    readonly repeat: { readonly input: RepeatInput; readonly output: RepeatReport };
    readonly rollback: { readonly input: RollbackInput; readonly output: RollbackReport };
    readonly rotate: { readonly input: RotateInput; readonly output: RotateReport };
    readonly "run-cancel": { readonly input: RunCancelInput; readonly output: RunReport };
    readonly "run-follow": { readonly input: RunFollowInput; readonly output: RunReport };
    readonly "run-resume": { readonly input: RunResumeInput; readonly output: RunReport };
    readonly "state-adopt": { readonly input: StateAdoptInput; readonly output: Adoption };
    readonly "state-authority": { readonly input: StateAuthorityInput; readonly output: AuthorityReport };
    readonly "state-history": { readonly input: StateHistoryInput; readonly output: StateHistory };
    readonly "state-inspect": { readonly input: StateInspectInput; readonly output: Inspection };
    readonly "state-move": { readonly input: StateMoveInput; readonly output: Rewritten };
    readonly "state-repair": { readonly input: StateRepairInput; readonly output: RepairReport };
    readonly "state-settle": { readonly input: StateSettleInput; readonly output: Decision };
    readonly "state-share": { readonly input: StateShareInput; readonly output: Rewritten };
    readonly "state-unlock": { readonly input: StateUnlockInput; readonly output: ClaimRemoval };
    readonly "telemetry-alert": { readonly input: TelemetryAlertInput; readonly output: ReadonlyArray<TelemetryAlert> };
    readonly "telemetry-probe": { readonly input: TelemetryProbeInput; readonly output: Check };
    readonly "telemetry-query": { readonly input: TelemetryQueryInput; readonly output: QueryReport };
    readonly "telemetry-releases": { readonly input: TelemetryReleasesInput; readonly output: Import };
    readonly "telemetry-retention": { readonly input: TelemetryRetentionInput; readonly output: { readonly [key: string]: Duration } };
    readonly "telemetry-serve": { readonly input: TelemetryServeInput; readonly output: Dashboard };
    readonly "telemetry-slo": { readonly input: TelemetrySloInput; readonly output: ObjectiveReport };
    readonly up: { readonly input: UpInput; readonly output: UpSession };
    readonly "volume-move": { readonly input: VolumeMoveInput; readonly output: VolumeMoveTransfer };
    readonly "volume-publish": { readonly input: VolumePublishInput; readonly output: Publication };
    readonly "volume-select": { readonly input: VolumeSelectInput; readonly output: Publication };
    readonly "volume-versions": { readonly input: VolumeVersionsInput; readonly output: VolumeVersionsListing };
    readonly "workload-run": { readonly input: WorkloadRunInput; readonly output: WorkloadReceipt };
    readonly "workload-runs": { readonly input: WorkloadRunsInput; readonly output: WorkloadHistory };
}
