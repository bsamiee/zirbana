// Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types.

// --- [OPERATIONS] ----------------------------------------------------------------------

export const PROGRESS_PREFIX = "\u001E";

export type JsonValue = null | boolean | number | bigint | string | readonly JsonValue[] | { readonly [key: string]: JsonValue };

export type Absence = AbsenceName | AbsenceUnpinned | AbsenceSuperseded | AbsenceWithheld | AbsenceUnreachable | AbsenceUnread;

export type AbsenceName = "ungranted" | "withdrawn" | "unready" | "unissued";

export interface AbsenceSuperseded {
    readonly "superseded": AbsenceSupersededSuperseded;
}

export interface AbsenceSupersededSuperseded {
    readonly "pin": string;
}

export interface AbsenceUnpinned {
    readonly "unpinned": AbsenceUnpinnedUnpinned;
}

export interface AbsenceUnpinnedUnpinned {
    readonly "pin": string;
}

export interface AbsenceUnreachable {
    readonly "unreachable": AbsenceUnreachableUnreachable;
}

export interface AbsenceUnreachableUnreachable {
    readonly "reason": string;
}

export interface AbsenceUnread {
    readonly "unread": AbsenceUnreadUnread;
}

export interface AbsenceUnreadUnread {
    readonly "reason": string;
}

export interface AbsenceWithheld {
    readonly "withheld": AbsenceWithheldWithheld;
}

export interface AbsenceWithheldWithheld {
    readonly "fields": ReadonlyArray<Property>;
}

export interface Accelerators {
    readonly "assignable": number;
    readonly "devices": Readonly<Record<string, ReadonlyArray<AcceleratorsDevicesValueHolder>>>;
}

export type AcceleratorsDevicesValueHolder = AcceleratorsDevicesValueHolderWorkload | AcceleratorsDevicesValueHolderContainer | AcceleratorsDevicesValueHolderProcess;

export interface AcceleratorsDevicesValueHolderContainer {
    readonly "container": string;
}

export interface AcceleratorsDevicesValueHolderProcess {
    readonly "process": number;
}

export interface AcceleratorsDevicesValueHolderWorkload {
    readonly "workload": string;
}

export type Access = "read" | "write";

export interface Account {
    readonly "isConfirmed": boolean;
    readonly "name": string;
}

export interface AccountBucket {
    readonly "bucket": string;
    readonly "credential"?: string | null;
}

export interface AccountInventory {
    readonly "backend": string;
    readonly "environment": string;
    readonly "objects": ReadonlyArray<InventoryObject>;
    readonly "observedAt": string;
    readonly "unread": ReadonlyArray<ReportUnread>;
}

export interface Acme {
    readonly "directory"?: string | null;
    readonly "email": string;
}

export type Action = "keep" | "check" | "create" | "read" | "adopt" | "update" | "replace" | "remove" | "run";

export type ActiveState = "active" | "activating" | "reloading" | "deactivating" | "inactive" | "failed" | "other";

export interface Activity {
    readonly "since": string;
    readonly "step": string;
    readonly "transfer": Transfer | null;
}

export interface Address {
    readonly "assigned": ReadonlyArray<Attachment>;
    readonly "ip": string | null;
    readonly "replaces"?: string | null;
}

export type AddressFamily = "ipv4" | "ipv6";

export interface Addressed {
    readonly "address": Hostname;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "edge"?: Edge | null;
    readonly "path"?: string | null;
    readonly "protect"?: boolean;
    readonly "subdomain"?: string | null;
    readonly "target": AddressedTarget;
    readonly "timeout"?: string | null;
    readonly "visibility": Visibility;
    readonly "zone"?: HostnameZone | null;
}

export type AddressedTarget = string;

export type AddressedTargetIdentity = "identity";

export type Admission = string;

export type AdmissionRunner = "runner";

export interface Adoption {
    readonly "allocation": string | null;
    readonly "changed": boolean;
    readonly "environment": string;
    readonly "machine": string;
    readonly "sshHostKey": string;
}

export interface Alert {
    readonly "metric": string;
    readonly "rate": boolean;
    readonly "rule": string;
    readonly "service"?: string | null;
    readonly "severity": Severity;
}

export interface AlertAcknowledgeInput {
    readonly "environment": string;
    readonly "machine": string;
    readonly "occurrence": string;
}

export interface AlertAcknowledgeReport {
    readonly "alert": Occurrence;
    readonly "machine": string;
}

export interface AlertIdentity {
    readonly "definition": string;
    readonly "rule": string;
    readonly "subject": Readonly<Record<string, string>>;
}

export interface AlertListInput {
    readonly "active"?: boolean;
    readonly "environment": string;
    readonly "limit"?: number | null;
    readonly "machine"?: string | null;
    readonly "since"?: string | null;
}

export interface AlertListReport {
    readonly "machines": ReadonlyArray<readonly [string, History]>;
    readonly "unread": ReadonlyArray<Unread>;
}

export interface AlertReceiver {
    readonly "minimum": Severity;
    readonly "name": string;
    readonly "timeout"?: string | null;
    readonly "transport": AlertTransport;
}

export interface AlertSilenceInput {
    readonly "definition"?: string | null;
    readonly "duration": string;
    readonly "environment": string;
    readonly "machine"?: string | null;
    readonly "reason"?: string | null;
    readonly "rule"?: string | null;
    readonly "subject"?: ReadonlyArray<string>;
}

export interface AlertSilenceReport {
    readonly "machines": ReadonlyArray<readonly [string, Silence]>;
    readonly "unread": ReadonlyArray<Unread>;
}

export type AlertState = "clear" | "undetermined" | "firing";

export type AlertTransport = AlertTransportAlertWebhook | AlertTransportAlertSlack | AlertTransportAlertPagerDuty | AlertTransportAlertMail;

export interface AlertTransportAlertMail {
    readonly "alertMail": AlertTransportAlertMailAlertMail;
}

export interface AlertTransportAlertMailAlertMail {
    readonly "from": string;
    readonly "relay": string;
    readonly "to": string;
}

export interface AlertTransportAlertPagerDuty {
    readonly "alertPagerDuty": AlertTransportAlertPagerDutyAlertPagerDuty;
}

export interface AlertTransportAlertPagerDutyAlertPagerDuty {
    readonly "endpoint"?: string | null;
    readonly "routingKey": string;
}

export interface AlertTransportAlertSlack {
    readonly "alertSlack": AlertTransportAlertSlackAlertSlack;
}

export interface AlertTransportAlertSlackAlertSlack {
    readonly "url": string;
}

export interface AlertTransportAlertWebhook {
    readonly "alertWebhook": AlertTransportAlertWebhookAlertWebhook;
}

export interface AlertTransportAlertWebhookAlertWebhook {
    readonly "endpoint": string;
    readonly "headers"?: Readonly<Record<string, string>> | null;
}

export interface Allocation {
    readonly "disks": ReadonlyArray<MachineDisk>;
    readonly "power": PowerState;
    readonly "removal": Removal;
}

export interface App {
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "env"?: Readonly<Record<string, Expression>>;
    readonly "files"?: Readonly<Record<string, AppFilesValue>>;
    readonly "id": string;
    readonly "processes": Readonly<Record<string, AppProcessesProcess>>;
    readonly "protect"?: boolean;
    readonly "resources": Readonly<Record<string, Request>>;
    readonly "settings": Readonly<Record<string, Expression>>;
    readonly "source": AppSource;
}

export interface AppException {
    readonly "at": string;
    readonly "kind": string | null;
    readonly "message": string | null;
    readonly "place": string | null;
    readonly "trace": string | null;
}

export type AppFilesValue = Expression | ProgramFile;

export interface AppProcessesProcess {
    readonly "after"?: ReadonlyArray<string>;
    readonly "cpus"?: number | null;
    readonly "develop"?: ReadonlyArray<string> | null;
    readonly "entry"?: ReadonlyArray<string> | null;
    readonly "env"?: Readonly<Record<string, Expression>>;
    readonly "files"?: Readonly<Record<string, AppProcessesProcessFilesValue>>;
    readonly "gpus"?: number | null;
    readonly "inputs"?: ReadonlyArray<string>;
    readonly "keep": Lifecycle;
    readonly "memory"?: string | null;
    readonly "mounts"?: Readonly<Record<string, string>>;
    readonly "port"?: number | null;
    readonly "run": AppProcessesProcessRun;
    readonly "timeout"?: string | null;
}

export type AppProcessesProcessFilesValue = Expression | ProgramFile;

export type AppProcessesProcessRun = AppProcessesProcessRunName | AppProcessesProcessRunSeed | AppProcessesProcessRunSchedule;

export type AppProcessesProcessRunName = "continuous" | "release" | "manual";

export interface AppProcessesProcessRunSchedule {
    readonly "schedule": Schedule;
}

export interface AppProcessesProcessRunSeed {
    readonly "seed": string;
}

export type AppSource = AppSourceFiles | AppSourceDockerfile | AppSourceImage | Base;

export interface AppSourceDockerfile {
    readonly "dockerfile": Dockerfile;
}

export interface AppSourceFiles {
    readonly "files": Files;
}

export interface AppSourceImage {
    readonly "image": AppSourceImageImage;
}

export interface AppSourceImageImage {
    readonly "reference": string;
}

export interface Application {
    readonly "access": string | null;
    readonly "capture"?: string | null;
    readonly "image"?: string | null;
    readonly "processes": Readonly<Record<string, Process>>;
    readonly "resources": Readonly<Record<string, Resource>>;
    readonly "source": string;
}

export interface Applied {
    readonly "failures": ReadonlyArray<string>;
    readonly "machines": Readonly<Record<string, MachineApplied>>;
    readonly "plan": Plan;
    readonly "release": DeploymentIdentity | null;
    readonly "released": ReadonlyArray<string>;
    readonly "removed": ReadonlyArray<string>;
    readonly "withheld": Readonly<Record<string, Readonly<Record<string, Wait>>>>;
}

export interface ApplyInput {
    readonly "apps"?: ReadonlyArray<string>;
    readonly "detach"?: boolean;
    readonly "environment"?: string | null;
    readonly "handoff"?: boolean;
    readonly "parallel"?: number | bigint | null;
    readonly "plan"?: string | null;
    readonly "recover_machine"?: string | null;
}

export type ApplyReport = ApplyReportReceipt | ApplyReportApplied | ApplyReportPartialPlan | ApplyReportRemoved | ApplyReportArchiveRemoved | ApplyReportRestored | ApplyReportDataRestored | ApplyReportFormerDataRemoved;

export interface ApplyReportApplied {
    readonly "kind": "applied";
    readonly "value": Applied;
}

export interface ApplyReportArchiveRemoved {
    readonly "kind": "archiveRemoved";
    readonly "value": Removed;
}

export interface ApplyReportDataRestored {
    readonly "kind": "dataRestored";
    readonly "value": RestoredData;
}

export interface ApplyReportFormerDataRemoved {
    readonly "kind": "formerDataRemoved";
    readonly "value": Forgotten;
}

export interface ApplyReportPartialPlan {
    readonly "kind": "partialPlan";
    readonly "value": Plan;
}

export interface ApplyReportReceipt {
    readonly "kind": "receipt";
    readonly "value": RunHandle;
}

export interface ApplyReportRemoved {
    readonly "kind": "removed";
    readonly "value": ApplyReportRemovedApplied;
}

export interface ApplyReportRemovedApplied {
    readonly "failures": ReadonlyArray<string>;
    readonly "outcomes": ReadonlyArray<Outcome>;
}

export interface ApplyReportRestored {
    readonly "kind": "restored";
    readonly "value": Restored;
}

export interface Archive {
    readonly "bytes": number | bigint;
    readonly "captured": string;
    readonly "description": JsonValue;
    readonly "expiry": Expiry;
    readonly "hold": Hold | null;
    readonly "id": string;
    readonly "sha256": string;
    readonly "subject": Subject;
    readonly "version"?: string | null;
}

export interface ArchiveDeletion {
    readonly "credential": string;
    readonly "on"?: string | null;
}

export interface ArchiveReader {
    readonly "pg-restore-directory-zstd-statistics": ArchiveReaderPgRestoreDirectoryZstdStatistics;
}

export interface ArchiveReaderPgRestoreDirectoryZstdStatistics {
    readonly "major": number;
}

export type ArchivedSource = ArchivedSourceSanitized | Selector;

export interface ArchivedSourceSanitized {
    readonly "sanitized": string;
}

export interface ArchiverActivity {
    readonly "archived": number | bigint;
    readonly "failed": number | bigint;
    readonly "last_archive": string | null;
    readonly "last_failure": string | null;
    readonly "reset": string | null;
}

export type AssetDetails = AssetDetailsDisk | AssetDetailsSnapshot | AssetDetailsAddress | AssetDetailsImage;

export interface AssetDetailsAddress {
    readonly "address": Address;
}

export interface AssetDetailsDisk {
    readonly "disk": Disk;
}

export interface AssetDetailsImage {
    readonly "image": Image;
}

export interface AssetDetailsSnapshot {
    readonly "snapshot": Snapshot;
}

export interface Attachment {
    readonly "device"?: GuestDevice | null;
    readonly "interface": string | null;
    readonly "machine": string;
}

export interface Attempt {
    readonly "host": string;
    readonly "id": string;
}

export type Attempts = "unlimited" | number;

export type Availability = "offered" | "unknown" | "unavailable";

export interface AwaitedRun {
    readonly "id": string;
    readonly "workload": string;
}

export interface AwsEc2 {
    readonly "credential"?: string | null;
    readonly "instanceType": string;
    readonly "launch"?: AwsLaunch | null;
    readonly "region": string;
    readonly "zone"?: string | null;
}

export interface AwsLaunch {
    readonly "ami": string;
    readonly "publicIp"?: boolean | null;
    readonly "securityGroups": ReadonlyArray<string>;
    readonly "sshKey"?: string | null;
    readonly "subnet"?: string | null;
}

export interface AwsRds {
    readonly "class": string;
    readonly "credential"?: string | null;
    readonly "region": string;
    readonly "securityGroups"?: ReadonlyArray<string>;
}

export interface AwsS3 {
    readonly "bucket": string;
    readonly "credential"?: string | null;
    readonly "region"?: string | null;
}

export interface AwsZone {
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "credential"?: string | null;
    readonly "existing"?: string | null;
    readonly "id": string;
    readonly "mark"?: string | null;
    readonly "protect"?: boolean;
    readonly "region"?: string | null;
}

export interface AzureBlob {
    readonly "account": string;
    readonly "container": string;
    readonly "credential"?: string | null;
}

export interface AzureFlexibleServer {
    readonly "admits"?: ReadonlyArray<Admission>;
    readonly "credential"?: string | null;
    readonly "region": string;
    readonly "resourceGroup": string;
    readonly "size": string;
    readonly "subscription": string;
    readonly "tier": string;
}

export type AzureImage = AzureImageId | AzureImageMarketplace;

export interface AzureImageId {
    readonly "id": string;
}

export interface AzureImageMarketplace {
    readonly "marketplace": AzureImageMarketplaceMarketplace;
}

export interface AzureImageMarketplaceMarketplace {
    readonly "offer": string;
    readonly "publisher": string;
    readonly "sku": string;
    readonly "version": string;
}

export interface AzureLaunch {
    readonly "image": AzureImage;
    readonly "networkInterface"?: string | null;
    readonly "security"?: AzureSecurity | null;
}

export type AzureSecurity = "standard" | "trusted-launch";

export interface AzureVirtualMachine {
    readonly "credential"?: string | null;
    readonly "launch"?: AzureLaunch | null;
    readonly "region": string;
    readonly "resourceGroup"?: string | null;
    readonly "size": string;
    readonly "subscription": string;
    readonly "zone"?: string | null;
}

export interface AzureZone {
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "credential"?: string | null;
    readonly "existing"?: string | null;
    readonly "id": string;
    readonly "mark"?: string | null;
    readonly "protect"?: boolean;
    readonly "resourceGroup": string;
    readonly "subscription": string;
}

export interface Backend {
    readonly "apps": ReadonlyArray<App>;
    readonly "backend": string;
    readonly "delivery"?: Delivery | null;
    readonly "environments": ReadonlyArray<Environment>;
    readonly "exchange"?: Store | null;
    readonly "hosted": ReadonlyArray<HostedService>;
    readonly "local": Local;
    readonly "network"?: Mesh | null;
    readonly "registries": Readonly<Record<string, RegistryConnection>>;
    readonly "registry"?: string | null;
    readonly "schema": string;
    readonly "secrets": SecretSources;
    readonly "state"?: Store | null;
    readonly "telemetry"?: Telemetry | null;
    readonly "timeout"?: string | null;
}

export interface Backends {
    readonly "count": number | bigint;
    readonly "database": string;
    readonly "kind": string;
    readonly "role": string | null;
    readonly "state": string;
    readonly "wait_event_type": string;
}

export interface Backup {
    readonly "bytes": number | bigint | null;
    readonly "createdAt": string | null;
    readonly "id": string;
    readonly "ready": boolean;
}

export interface BackupCreateBackups {
    readonly "archives": ReadonlyArray<Archive>;
    readonly "cleared"?: Readonly<Record<string, ReadonlyArray<Cleared>>>;
    readonly "excluded"?: ReadonlyArray<Exclusion>;
    readonly "failures"?: ReadonlyArray<BackupCreateBackupsFailuresFailure>;
    readonly "unread"?: ReadonlyArray<BackupCreateBackupsUnread>;
}

export interface BackupCreateBackupsFailuresFailure {
    readonly "reason": string;
    readonly "subject": Subject;
}

export type BackupCreateBackupsUnread = BackupCreateBackupsUnreadMalformed | BackupCreateBackupsUnreadUndescribed;

export interface BackupCreateBackupsUnreadMalformed {
    readonly "bytes": number | bigint;
    readonly "hold": Hold | null;
    readonly "id": string;
    readonly "reason": string;
    readonly "subject": Subject;
    readonly "version"?: string | null;
}

export interface BackupCreateBackupsUnreadUndescribed {
    readonly "id": string;
    readonly "refusal": string;
    readonly "subject": Subject;
    readonly "version"?: string | null;
}

export interface BackupCreateInput {
    readonly "database"?: Database | null;
    readonly "environment": string;
    readonly "resource"?: string | null;
    readonly "sanitized"?: boolean;
}

export interface BackupForgetInput {
    readonly "environment": string;
    readonly "id": string;
    readonly "out"?: string | null;
}

export interface BackupListInput {
    readonly "database"?: Database | null;
    readonly "environment": string;
    readonly "resource"?: string | null;
    readonly "sanitized"?: boolean;
    readonly "versions"?: boolean;
}

export interface BackupPruneInput {
    readonly "apply"?: boolean;
    readonly "environment": string;
}

export interface BackupRemoveInput {
    readonly "archive"?: string | null;
    readonly "database"?: string | null;
    readonly "environment": string;
    readonly "instance"?: string | null;
    readonly "out"?: string | null;
    readonly "resource"?: string | null;
    readonly "sanitized"?: boolean;
}

export interface BackupRestoreInput {
    readonly "archive"?: string | null;
    readonly "at"?: string | null;
    readonly "backup"?: string | null;
    readonly "database"?: string | null;
    readonly "environment": string;
    readonly "instance"?: string | null;
    readonly "keep_until"?: string | null;
    readonly "out"?: string | null;
    readonly "resource"?: string | null;
}

export interface BackupSchedule {
    readonly "every": string;
    readonly "keep": string;
    readonly "within"?: string | null;
}

export interface BackupTestInput {
    readonly "archive"?: string | null;
    readonly "database"?: string | null;
    readonly "environment"?: string;
    readonly "instance"?: string | null;
    readonly "live"?: string | null;
    readonly "machine"?: string | null;
    readonly "resource"?: string | null;
}

export interface Backups {
    readonly "deletion"?: ArchiveDeletion | null;
    readonly "lock"?: string | null;
    readonly "sanitized"?: BackupSchedule | null;
    readonly "schedule"?: BackupSchedule | null;
    readonly "store": Store;
}

export interface Balance {
    readonly "amount": string;
    readonly "billingCurrency": string;
    readonly "name": string;
    readonly "reported": string;
}

export type Base = BaseNode | BasePython | BaseDotnet | BaseRust;

export interface BaseDotnet {
    readonly "dotnet": Package;
}

export interface BaseNode {
    readonly "node": NodePackage;
}

export interface BasePython {
    readonly "python": Package;
}

export interface BaseRust {
    readonly "rust": Crate;
}

export interface Basis {
    readonly "moves": Readonly<Record<string, string>>;
    readonly "parts": Readonly<Record<string, string>>;
    readonly "scope": ReviewedReleaseScope;
}

export type Batch = BatchMetrics | BatchLogs | BatchTraces;

export interface BatchLogs {
    readonly "data": JsonValue;
    readonly "signal": "logs";
}

export interface BatchMetrics {
    readonly "data": JsonValue;
    readonly "signal": "metrics";
}

export interface BatchTraces {
    readonly "data": JsonValue;
    readonly "signal": "traces";
}

export interface Billing {
    readonly "accounts": ReadonlyArray<BillingAccountsAccount>;
    readonly "dates": RangeOfString;
    readonly "unread": ReadonlyArray<string>;
}

export interface BillingAccountsAccount {
    readonly "environment_machines": ReadonlyArray<string>;
    readonly "evidence": ReadingOfStatement;
    readonly "scope": BillingScope;
}

export interface BillingPeriod {
    readonly "from": string;
    readonly "until": string;
}

export type BillingScope = BillingScopeAws | BillingScopeAzure | BillingScopeDigitalocean | BillingScopeGoogle | BillingScopeHostinger;

export interface BillingScopeAws {
    readonly "credential": string | null;
    readonly "provider": "aws";
    readonly "region": string;
}

export interface BillingScopeAzure {
    readonly "credential": string | null;
    readonly "provider": "azure";
    readonly "subscription": string;
}

export interface BillingScopeDigitalocean {
    readonly "credential": string | null;
    readonly "provider": "digitalocean";
}

export interface BillingScopeGoogle {
    readonly "credential": string | null;
    readonly "export": string | null;
    readonly "project": string;
    readonly "provider": "google";
}

export interface BillingScopeHostinger {
    readonly "credential": string | null;
    readonly "provider": "hostinger";
}

export type Binary = "present" | BinaryFile;

export interface BinaryFile {
    readonly "file": string;
}

export type Binding = BindingExisting | BindingAdopt | BindingGranted | BindingEndpoint;

export interface BindingAdopt {
    readonly "adopt": string;
}

export interface BindingEndpoint {
    readonly "endpoint": ExternalEndpoint;
}

export interface BindingExisting {
    readonly "existing": string;
}

export interface BindingGranted {
    readonly "granted": string;
}

export interface BootDisk {
    readonly "kind"?: DiskKind | null;
    readonly "size": string;
}

export interface Bucket {
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "copies"?: Copies | null;
    readonly "expire"?: string | null;
    readonly "lock": boolean;
    readonly "name"?: string | null;
    readonly "origins": ReadonlyArray<string>;
    readonly "protect"?: boolean;
    readonly "public": boolean;
}

export interface BucketEvidence {
    readonly "encryption": ReadonlyArray<string> | null;
    readonly "expirationDays": ReadonlyArray<number> | null;
    readonly "name": string;
    readonly "objectLock": Lock | null;
    readonly "offering": HostedService;
    readonly "origins": ReadonlyArray<string> | null;
    readonly "public": boolean | null;
    readonly "publicAccessBlock": PublicAccess | null;
    readonly "standing": SyncStatus;
    readonly "unresolved": ReadonlyArray<string>;
    readonly "versioning": string | null;
}

export interface BucketRestore {
    readonly "archive": ReadonlyArray<number>;
    readonly "bucket": string;
    readonly "conditions": RestoreConditions;
    readonly "operations": Readonly<Record<string, BucketRestoreOperationsOperation>>;
}

export type BucketRestoreOperationsOperation = BucketRestoreOperationsOperationAdd | BucketRestoreOperationsOperationReplace | BucketRestoreOperationsOperationRemove;

export interface BucketRestoreOperationsOperationAdd {
    readonly "add": BucketRestoreOperationsOperationAddAdd;
}

export interface BucketRestoreOperationsOperationAddAdd {
    readonly "version": string | null;
}

export interface BucketRestoreOperationsOperationRemove {
    readonly "remove": BucketRestoreOperationsOperationReplaceReplaceCurrentRevision;
}

export interface BucketRestoreOperationsOperationReplace {
    readonly "replace": BucketRestoreOperationsOperationReplaceReplace;
}

export interface BucketRestoreOperationsOperationReplaceReplace {
    readonly "current": BucketRestoreOperationsOperationReplaceReplaceCurrentRevision;
    readonly "version": string | null;
}

export interface BucketRestoreOperationsOperationReplaceReplaceCurrentRevision {
    readonly "etag": string;
    readonly "modified": readonly [number | bigint, number] | null;
    readonly "properties": ReadonlyArray<number>;
    readonly "version": string | null;
}

export interface BuildImages {
    readonly "builder": string;
    readonly "runtime": string;
}

export interface BurnRate {
    readonly "budget": number;
    readonly "long": string;
    readonly "name": string;
    readonly "severity": Severity;
    readonly "short": string;
}

export interface BurnRateRule {
    readonly "condition": BurnRateRuleConditionBurnRate;
    readonly "name": string;
    readonly "severity": Severity;
}

export interface BurnRateRuleConditionBurnRate {
    readonly "budget": number;
    readonly "long": Duration;
    readonly "short": Duration;
}

export interface BurnRateState {
    readonly "burn_rate": number;
    readonly "limit": number;
    readonly "long": BurnRateStateLongAvailability;
    readonly "rule": BurnRateRule;
    readonly "short": BurnRateStateLongAvailability;
    readonly "state": AlertState;
}

export interface BurnRateStateLongAvailability {
    readonly "available": number;
    readonly "failed": number;
    readonly "unobserved": number;
}

export interface Capacity {
    readonly "nodes": number | null;
    readonly "size": string;
    readonly "storageBytes": number | bigint | null;
}

export interface CapturedStream {
    readonly "omittedBytes": number | bigint;
    readonly "value": CapturedText;
}

export type CapturedText = string | CapturedTextEnds;

export interface CapturedTextEnds {
    readonly "first": string;
    readonly "last": string;
}

export interface Change {
    readonly "action": Action;
    readonly "address": string;
    readonly "after": ReadonlyArray<string>;
    readonly "basis": string | null;
    readonly "cost": ReadonlyArray<Charge> | null;
    readonly "data": DataEffect;
    readonly "dependencies": Readonly<Record<string, ReadonlyArray<string>>>;
    readonly "inputs": Readonly<Record<string, Input>>;
    readonly "interruption": Interruption;
    readonly "observed": JsonValue;
    readonly "outputs": Readonly<Record<string, Output>>;
    readonly "partOf": string | null;
    readonly "protected": boolean;
    readonly "reason": Reason;
    readonly "recorded": boolean;
    readonly "references": ReadonlyArray<string>;
    readonly "scope": string | null;
    readonly "within": string | null;
    readonly "work": JsonValue;
}

export interface Charge {
    readonly "amount": string;
    readonly "currency": string;
    readonly "per": string | null;
}

export type ChargeCategory = "Usage" | "Purchase" | "Tax" | "Credit" | "Adjustment";

export interface Check {
    readonly "certificate_expires": string | null;
    readonly "elapsed": Duration;
    readonly "endpoint": string;
    readonly "failure": CheckFailure | null;
    readonly "method": string | null;
    readonly "peer": string | null;
    readonly "probe": ProbeIdentity;
    readonly "started": string;
    readonly "status": number | null;
}

export interface CheckFailure {
    readonly "kind": string;
    readonly "message": string;
}

export interface Checkout {
    readonly "container_ports"?: Readonly<Record<string, number>>;
    readonly "disk": OsString | null;
    readonly "docker": CheckoutDocker | null;
    readonly "folder": OsString;
    readonly "guest": LocalDocker | null;
    readonly "paused"?: Writers;
    readonly "ports"?: Readonly<Record<string, number>>;
}

export interface CheckoutDocker {
    readonly "daemon": string;
    readonly "socket": string;
}

export interface Checkpoints {
    readonly "requested": number | bigint;
    readonly "reset": string | null;
    readonly "scheduled": number | bigint;
}

export interface Checksums {
    readonly "databases": ReadonlyArray<string>;
    readonly "failures": number | bigint;
    readonly "last_failure": string | null;
}

export interface Choice {
    readonly "on": Readonly<Record<string, number | bigint>>;
    readonly "passed": Readonly<Record<string, Passed>>;
}

export interface ClaimRemoval {
    readonly "addresses": ReadonlyArray<string>;
    readonly "environment": string;
    readonly "removed": ReadonlyArray<InspectionHoldersHolder>;
}

export type Cleared = ClearedRows | ClearedUnmatched | ClearedCronJob | ClearedQueue | ClearedSubscription | ClearedForeignServer | ClearedLargeObjects;

export interface ClearedCopy {
    readonly "database"?: ReadonlyArray<Cleared>;
    readonly "jobs"?: Readonly<Record<string, Readonly<Record<string, number | bigint>>>>;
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
    readonly "queue": string;
}

export interface ClearedRows {
    readonly "rows": string;
}

export interface ClearedSubscription {
    readonly "subscription": string;
}

export interface ClearedUnmatched {
    readonly "unmatched": string;
}

export interface CloudflareTunnel {
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "cache": boolean;
    readonly "credential"?: string | null;
    readonly "existing"?: string | null;
    readonly "mark"?: string | null;
    readonly "protect"?: boolean;
}

export interface CloudflareZone {
    readonly "account"?: string | null;
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "credential"?: string | null;
    readonly "existing"?: string | null;
    readonly "id": string;
    readonly "mark"?: string | null;
    readonly "protect"?: boolean;
}

export interface Collection {
    readonly "every": string;
    readonly "retention": SignalRetention;
    readonly "store"?: ObservationStore | null;
}

export interface Committed {
    readonly "apps": Readonly<Record<string, string>>;
    readonly "at": string;
    readonly "basis"?: Readonly<Record<string, string>>;
    readonly "covers": ReadonlyArray<string>;
    readonly "release": DeploymentIdentity;
}

export interface Component {
    readonly "activity": Activity | null;
    readonly "current": Current;
    readonly "exception": AppException | null;
    readonly "since": string;
    readonly "update": Phase | null;
}

export type ConfigInput = Record<string, never>;

export interface Configuration {
    readonly "instance": string;
    readonly "machines": ReadonlyArray<string>;
    readonly "major": number;
    readonly "origin": Origin;
    readonly "provider": HostedService;
    readonly "resource": string;
}

export type ConflictResolution = "requeue" | "discard";

export interface ConflictingMessage {
    readonly "conflicted_at": string;
    readonly "id": string;
    readonly "key": string | null;
    readonly "payload": JsonValue;
    readonly "queue": string;
    readonly "refusal": string | null;
    readonly "sent_at": string;
    readonly "signal": string | null;
}

export interface ConnectInput {
    readonly "command"?: ReadonlyArray<string>;
    readonly "environment"?: string;
    readonly "name": string;
    readonly "stdin"?: string | null;
}

export interface Connection {
    readonly "instance": string;
    readonly "program": Program;
}

export interface Container {
    readonly "adopt"?: string | null;
    readonly "after"?: ReadonlyArray<string>;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "command"?: ReadonlyArray<string> | null;
    readonly "cpus"?: number | null;
    readonly "env": Readonly<Record<string, Expression>>;
    readonly "existing"?: string | null;
    readonly "files"?: Readonly<Record<string, ContainerFilesValue>>;
    readonly "id": string;
    readonly "image": string;
    readonly "keep": Lifecycle;
    readonly "keepRunning"?: boolean;
    readonly "lifetime": Lifetime;
    readonly "logs": Logs;
    readonly "mark"?: string | null;
    readonly "memory"?: string | null;
    readonly "mounts"?: Readonly<Record<string, string>>;
    readonly "port"?: number | null;
    readonly "protect"?: boolean;
    readonly "run": Run;
    readonly "timeout"?: string | null;
}

export type ContainerFilesValue = Expression | ProgramFile;

export interface ContainerRemoval {
    readonly "before": ReadonlyArray<string>;
    readonly "owner": string | null;
    readonly "stage": Stage;
    readonly "status": string | null;
    readonly "volumes": ReadonlyArray<string>;
}

export interface ContainerState {
    readonly "cpu_limit": number | null;
    readonly "exit_code": number | bigint | null;
    readonly "failing_streak": number | bigint | null;
    readonly "finished": string | null;
    readonly "health": string | null;
    readonly "memory_limit_bytes": number | bigint | null;
    readonly "network_mode": string | null;
    readonly "oom_killed": boolean | null;
    readonly "restarts": number | bigint | null;
    readonly "start_error": string | null;
    readonly "started": string | null;
    readonly "status": string;
    readonly "task_limit": number | bigint | null;
    readonly "time": string;
}

export interface ContainerUsage {
    readonly "container": ReadingOfContainerState;
    readonly "sample": ReadingOfNullableMeasurements;
}

export interface ControllerInstallInput {
    readonly "cpus"?: number | null;
    readonly "credentials"?: string | null;
    readonly "environment": string;
    readonly "files"?: number | null;
    readonly "machine": string;
    readonly "memory"?: string | null;
    readonly "workspace"?: string | null;
}

export interface ControllerRemoveInput {
    readonly "environment": string;
    readonly "machine": string;
}

export interface ControllerStatusInput {
    readonly "environment": string;
}

export interface ControllerUpdateInput {
    readonly "environment": string;
}

export interface Copied {
    readonly "copy": PublishedCopy;
    readonly "empty": ReadonlyArray<string>;
    readonly "omitted": ReadonlyArray<string>;
    readonly "original"?: Original | null;
}

export interface CopiedResource {
    readonly "captured": string;
    readonly "cleared"?: ClearedCopy | null;
    readonly "source": CopySource;
}

export interface Copies {
    readonly "omit": ReadonlyArray<string>;
}

export interface CopyInput {
    readonly "expire"?: string | null;
    readonly "replace"?: boolean;
    readonly "resource"?: ReadonlyArray<string>;
    readonly "schedules"?: boolean;
    readonly "source": string;
}

export type CopySource = CopySourceCheckout | CopySourceEnvironment;

export interface CopySourceCheckout {
    readonly "checkout": string;
}

export interface CopySourceEnvironment {
    readonly "environment": CopySourceEnvironmentEnvironment;
}

export interface CopySourceEnvironmentEnvironment {
    readonly "archive": string;
    readonly "name": string;
}

export interface Cores {
    readonly "since": string;
    readonly "system": number | null;
    readonly "total": number;
    readonly "user": number | null;
}

export interface CostInput {
    readonly "billed"?: BillingPeriod | null;
    readonly "environment": string;
}

export interface CostReport {
    readonly "at": string;
    readonly "backend": string;
    readonly "billing": Billing | null;
    readonly "environment": string;
    readonly "existing": ReadonlyArray<string>;
    readonly "quotes": ReadonlyArray<Quote>;
    readonly "unpriced": ReadonlyArray<string>;
    readonly "unrecorded": ReadonlyArray<string>;
}

export interface Coverage {
    readonly "databases": ReadonlyArray<Database>;
    readonly "excluded": ReadonlyArray<Exclusion>;
    readonly "resources": ReadonlyArray<string>;
}

export interface Crate {
    readonly "bin"?: string | null;
    readonly "build"?: ReadonlyArray<string> | null;
    readonly "cache": ReadonlyArray<string>;
    readonly "env": Readonly<Record<string, Expression>>;
    readonly "images"?: BuildImages | null;
    readonly "packages"?: SystemPackages | null;
    readonly "path": string;
    readonly "secrets": Readonly<Record<string, Expression>>;
}

export type Current = CurrentAbsent | CurrentServing | CurrentExternal | CurrentExited | CurrentCompleted;

export interface CurrentAbsent {
    readonly "state": "absent";
}

export interface CurrentCompleted {
    readonly "source": string | null;
    readonly "state": "completed";
}

export interface CurrentExited {
    readonly "at": string;
    readonly "cause": string | null;
    readonly "output": ReadonlyArray<string>;
    readonly "source": string | null;
    readonly "state": "exited";
    readonly "status": number | null;
}

export interface CurrentExternal {
    readonly "account": Account | null;
    readonly "changes": ReadonlyArray<string>;
    readonly "endpoint": string;
    readonly "login": string | null;
    readonly "owner": string;
    readonly "refused": Readonly<Record<string, string>>;
    readonly "schema": SchemaAuthority | null;
    readonly "state": "external";
}

export interface CurrentServing {
    readonly "container": string | null;
    readonly "ports": ReadonlyArray<Published>;
    readonly "restarts": number;
    readonly "since": string;
    readonly "source": string | null;
    readonly "state": "serving";
}

export interface Daemon {
    readonly "adopt"?: string | null;
    readonly "after"?: ReadonlyArray<string>;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "binary": Binary;
    readonly "command": ReadonlyArray<string>;
    readonly "cwd"?: string | null;
    readonly "env": Readonly<Record<string, Expression>>;
    readonly "existing"?: string | null;
    readonly "files"?: Readonly<Record<string, DaemonFilesValue>>;
    readonly "id": string;
    readonly "keep": Supervision;
    readonly "limits": Limits;
    readonly "logs"?: Logs | null;
    readonly "mark"?: string | null;
    readonly "protect"?: boolean;
    readonly "schedule"?: Schedule | null;
    readonly "scope": Scope;
    readonly "timeout"?: string | null;
    readonly "user"?: string | null;
}

export type DaemonAction = "status" | "restart";

export type DaemonFilesValue = Expression | ProgramFile;

export interface DaemonRestartInput {
    readonly "environment"?: string;
    readonly "machine"?: string | null;
    readonly "name": string;
}

export interface DaemonRestartReport {
    readonly "action": DaemonAction;
    readonly "environment": string;
    readonly "instances": ReadonlyArray<Installation>;
    readonly "machine": string | null;
    readonly "name": string;
}

export interface DaemonStatusInput {
    readonly "environment"?: string;
    readonly "machine"?: string | null;
    readonly "name": string;
}

export type Data = DataDatabase | DataKeys | DataBucket | DataVolume;

export interface DataBucket {
    readonly "bucket": DataBucketBucket;
}

export interface DataBucketBucket {
    readonly "instance": string;
    readonly "name": string;
    readonly "owner": string;
    readonly "writable": boolean;
}

export type DataCopy = DataCopyAwaited | DataCopyPublished;

export interface DataCopyAwaited {
    readonly "awaited": DataCopyAwaitedAwaited;
}

export interface DataCopyAwaitedAwaited {
    readonly "former"?: PublishedCopy | null;
    readonly "resources": ReadonlyArray<string>;
}

export interface DataCopyPublished {
    readonly "published": PublishedCopy;
}

export interface DataDatabase {
    readonly "database": Database;
}

export type DataEffect = "none" | "retained" | "copied" | "rewritten" | "deleted" | "unknown";

export interface DataKeys {
    readonly "keys": DataKeysKeys;
}

export interface DataKeysKeys {
    readonly "instance": string;
    readonly "namespace": string;
}

export interface DataVolume {
    readonly "volume": string;
}

export interface Database {
    readonly "instance": string;
    readonly "name": string;
}

export interface DatabaseActivity {
    readonly "blocks_hit": number | bigint;
    readonly "blocks_read": number | bigint;
    readonly "commits": number | bigint;
    readonly "deadlocks": number | bigint;
    readonly "multixact_age": number | bigint;
    readonly "nears_wraparound": boolean;
    readonly "reset": string | null;
    readonly "rollbacks": number | bigint;
    readonly "temp_bytes": number | bigint;
    readonly "transaction_age": number | bigint;
}

export interface DatabaseReport<T> {
    readonly "database": Database;
    readonly "result": T;
}

export interface DatabaseSizes {
    readonly "databases": Readonly<Record<string, number | bigint>>;
    readonly "time": string;
}

export interface Dataset {
    readonly "captured": string;
    readonly "engine": EntryChangeKeyValueEngine;
    readonly "image": string;
}

export interface DeadLetter {
    readonly "attempt": number;
    readonly "cause": DeadLetterCause;
    readonly "enqueued": string;
    readonly "failure"?: string | null;
    readonly "finished": string;
    readonly "headers": Readonly<Record<string, string>>;
    readonly "id": string;
    readonly "key"?: string | null;
    readonly "payload": JsonValue;
    readonly "pending_effects"?: ReadonlyArray<PendingEffect>;
    readonly "released_at"?: string | null;
    readonly "stream"?: StreamOrigin | null;
}

export type DeadLetterCause = "cancelled" | "failed" | "attempts" | "diverged" | "invalid";

export interface Decision {
    readonly "address": string;
    readonly "environment": string;
    readonly "object": string | null;
    readonly "pending": string | null;
    readonly "request": string;
}

export type DefaultAlert = "route-unreachable" | "backup-late" | "certificate-expiring" | "disk-full" | "dead-job" | "relay-stuck" | "restart-loop" | "database-unreachable" | "rehearsal-late" | "drift";

export interface Delivery {
    readonly "github.delivery": GithubDelivery;
}

export interface DeliveryInput {
    readonly "action"?: DeliveryInputAction | null;
    readonly "settings"?: Settings;
}

export type DeliveryInputAction = DeliveryInputActionName | DeliveryInputActionPreview | DeliveryInputActionPipeline;

export type DeliveryInputActionName = "plan" | "promote" | "drift" | "report";

export interface DeliveryInputActionPipeline {
    readonly "pipeline": DeliveryInputActionPipelinePipeline;
}

export interface DeliveryInputActionPipelinePipeline {
    readonly "engineRepository"?: string | null;
    readonly "engineRun"?: number | bigint | null;
    readonly "engineVersion"?: string | null;
    readonly "language"?: Language | null;
    readonly "noDefinition"?: boolean;
    readonly "runner"?: string | null;
    readonly "schedule"?: string | null;
}

export interface DeliveryInputActionPreview {
    readonly "preview": DeliveryInputActionPreviewPreview;
}

export interface DeliveryInputActionPreviewPreview {
    readonly "number": number | bigint;
}

export type DeliveryReport = DeliveryReportWorkflow | DeliveryReportPlan | DeliveryReportPreview | DeliveryReportDrift | DeliveryReportApplied | DeliveryReportPartialPlan | DeliveryReportRemoved;

export interface DeliveryReportApplied {
    readonly "kind": "applied";
    readonly "value": Applied;
}

export interface DeliveryReportDrift {
    readonly "kind": "drift";
    readonly "value": Report;
}

export interface DeliveryReportPartialPlan {
    readonly "kind": "partialPlan";
    readonly "value": Plan;
}

export interface DeliveryReportPlan {
    readonly "kind": "plan";
    readonly "value": Plan;
}

export interface DeliveryReportPreview {
    readonly "kind": "preview";
    readonly "value": Summary;
}

export interface DeliveryReportRemoved {
    readonly "kind": "removed";
    readonly "value": ApplyReportRemovedApplied;
}

export interface DeliveryReportWorkflow {
    readonly "kind": "workflow";
    readonly "value": Readonly<Record<string, JsonValue>>;
}

export type DeliveryState = DeliveryStatePending | DeliveryStateAccepted | DeliveryStateRefused | DeliveryStateSuppressed;

export interface DeliveryStateAccepted {
    readonly "at": string;
    readonly "kind": "accepted";
    readonly "receipt": string;
}

export interface DeliveryStatePending {
    readonly "kind": "pending";
    readonly "retryAt": string;
}

export interface DeliveryStateRefused {
    readonly "at": string;
    readonly "kind": "refused";
}

export interface DeliveryStateSuppressed {
    readonly "at": string;
    readonly "kind": "suppressed";
}

export interface DeliveryStatus {
    readonly "attempts": number | bigint;
    readonly "completedParts": number;
    readonly "delivery": string;
    readonly "endpointId": string;
    readonly "failure": string | null;
    readonly "firing": boolean;
    readonly "occurrence": string;
    readonly "receiver": string;
    readonly "state": DeliveryState;
    readonly "uncertainPart": number | null;
}

export interface Demand {
    readonly "containers": number | bigint;
    readonly "cpus": number;
    readonly "daemons": number | bigint;
    readonly "gpus": number | bigint;
    readonly "memoryBytes": number | bigint;
    readonly "replicas": number | bigint;
    readonly "services": number | bigint;
    readonly "unspecifiedCpu": number | bigint;
    readonly "unspecifiedMemory": number | bigint;
}

export interface Deployment {
    readonly "ended": string | null;
    readonly "revision": Revision;
    readonly "signals": ReadonlyArray<StoredSignal>;
}

export interface DeploymentIdentity {
    readonly "fingerprint": string;
    readonly "publication"?: string | null;
    readonly "restores"?: string | null;
    readonly "reviewed"?: ReviewedRelease | null;
    readonly "revision": Revision;
    readonly "source"?: string | null;
}

export interface DestroyInput {
    readonly "delete"?: ReadonlyArray<string>;
    readonly "environment": string;
    readonly "out"?: string | null;
    readonly "workloads"?: boolean;
}

export type DestroyReport = DestroyReportReceipt | DestroyReportPlan | DestroyReportRemoved;

export interface DestroyReportPlan {
    readonly "kind": "plan";
    readonly "value": Retirement;
}

export interface DestroyReportReceipt {
    readonly "kind": "receipt";
    readonly "value": RunHandle;
}

export interface DestroyReportRemoved {
    readonly "kind": "removed";
    readonly "value": ApplyReportRemovedApplied;
}

export interface Diagnostic {
    readonly "message": string;
    readonly "position": Position | null;
    readonly "related": ReadonlyArray<Position>;
}

export interface Difference {
    readonly "address": string;
    readonly "fields": ReadonlyArray<Field>;
    readonly "subject"?: string | null;
}

export interface DigitaloceanDroplet {
    readonly "credential"?: string | null;
    readonly "launch"?: DigitaloceanLaunch | null;
    readonly "region"?: string | null;
    readonly "size": string;
}

export interface DigitaloceanLaunch {
    readonly "image": string;
    readonly "ipv6": boolean;
    readonly "subnet"?: string | null;
    readonly "vpc"?: string | null;
}

export interface DigitaloceanPostgres {
    readonly "admits"?: ReadonlyArray<Admission>;
    readonly "credential"?: string | null;
    readonly "region": string;
    readonly "size": string;
}

export interface DigitaloceanZone {
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "credential"?: string | null;
    readonly "existing"?: string | null;
    readonly "id": string;
    readonly "mark"?: string | null;
    readonly "protect"?: boolean;
}

export interface DirectSender {
    readonly "replicas": number | bigint;
    readonly "role": string;
}

export interface Disk {
    readonly "attached": ReadonlyArray<Attachment>;
    readonly "bytes": number | bigint | null;
    readonly "default_interface"?: string | null;
    readonly "kind"?: DiskKind | null;
}

export interface DiskActivity {
    readonly "number"?: string | null;
    readonly "readBytes": number | bigint;
    readonly "reads": number | bigint | null;
    readonly "writes": number | bigint | null;
    readonly "writtenBytes": number | bigint;
}

export type DiskFilesystem = "ext4" | "xfs";

export interface DiskKind {
    readonly "iops"?: number | null;
    readonly "name": string;
    readonly "throughput"?: number | null;
}

export type DiskPlacement = DiskPlacementResourceGroup | DiskPlacementStoragePool;

export interface DiskPlacementResourceGroup {
    readonly "resourceGroup": string;
}

export interface DiskPlacementStoragePool {
    readonly "storagePool": string;
}

export type DiskRetention = "retain" | "delete";

export type DiskSlot = DiskSlotDevice | DiskSlotLun;

export interface DiskSlotDevice {
    readonly "device": string;
}

export interface DiskSlotLun {
    readonly "lun": number;
}

export interface DiskSnapshot {
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "credential"?: string | null;
    readonly "existing"?: string | null;
    readonly "id": string;
    readonly "mark"?: string | null;
    readonly "protect"?: boolean;
    readonly "source": SnapshotSource;
}

export interface Distribution {
    readonly "id": string | null;
    readonly "name": string | null;
    readonly "version": string | null;
}

export interface Docker {
    readonly "architecture": string;
    readonly "containers": ReadingOfMapOfContainer;
    readonly "cpus": number | null;
    readonly "filesystem": ReadingOfFilesystem;
    readonly "id": string | null;
    readonly "memoryBytes": number | bigint | null;
    readonly "missingRegistries": ReadingOfSetOfString;
    readonly "name": string | null;
    readonly "usage"?: ReadingOfUsage | null;
    readonly "version": string | null;
    readonly "warnings"?: ReadonlyArray<string>;
}

export type DockerCleanup = DockerCleanupName | DockerCleanupNeeded;

export type DockerCleanupName = "absent" | "foreign" | "removed";

export interface DockerCleanupNeeded {
    readonly "needed": ReadonlyArray<string>;
}

export interface Dockerfile {
    readonly "context"?: string | null;
    readonly "develop"?: DockerfileDevelopment | null;
    readonly "env": Readonly<Record<string, Expression>>;
    readonly "path": string;
    readonly "secrets": Readonly<Record<string, Expression>>;
    readonly "target"?: string | null;
}

export interface DockerfileDevelopment {
    readonly "sync": Readonly<Record<string, string>>;
    readonly "target"?: string | null;
}

export interface DrainingWorker {
    readonly "group": string | null;
    readonly "handling": ReadonlyArray<string>;
    readonly "handling_remaining": string;
    readonly "id": string;
    readonly "leasing": boolean;
    readonly "process": number;
    readonly "queue": string;
    readonly "settling": ReadonlyArray<string>;
    readonly "shutdown_remaining": string;
    readonly "version": string | null;
}

export interface DriftInput {
    readonly "environment": string;
}

export interface Duration {
    readonly "nanos": number;
    readonly "secs": number | bigint;
}

export interface Edge {
    readonly "cloudflare.tunnel": CloudflareTunnel;
}

export type Effect = EffectUnits | EffectContainer | EffectNetwork | EffectMachine | EffectHost | EffectRecords | EffectObject | EffectOrder | EffectStorage | EffectAbandoned;

export interface EffectAbandoned {
    readonly "abandoned": string;
}

export interface EffectContainer {
    readonly "container": ContainerRemoval;
}

export interface EffectHost {
    readonly "host": HostCleanup;
}

export interface EffectMachine {
    readonly "machine": ProviderImpact;
}

export interface EffectNetwork {
    readonly "network": NetworkRemoval;
}

export interface EffectObject {
    readonly "object": string | null;
}

export interface EffectOrder {
    readonly "order": EffectOrderOrder;
}

export interface EffectOrderOrder {
    readonly "found": string | null;
    readonly "machine": ProviderImpact | null;
    readonly "object": ObjectReference;
}

export interface EffectRecords {
    readonly "records": ReadonlyArray<RecordSetFields>;
}

export interface EffectStorage {
    readonly "storage": EffectStorageStorage;
}

export interface EffectStorageStorage {
    readonly "data": ReadonlyArray<string>;
    readonly "identities": ReadonlyArray<readonly [string, string]>;
    readonly "volumes": ReadonlyArray<readonly [MountPoint, Retained]>;
}

export type EffectUnits = "units";

export type Encoding = "text" | "secret" | "port" | "flag" | "integer";

export interface Endpoint {
    readonly "database"?: string | null;
    readonly "host": string;
    readonly "port": number;
    readonly "private": boolean | null;
    readonly "role": Role;
    readonly "tls": boolean | null;
}

export type Enforcement = "supported" | "requested" | "unsupported";

export interface Entry {
    readonly "archive": Archive;
    readonly "change": EntryChange;
    readonly "data": Data;
    readonly "formerArchives"?: ReadonlyArray<FormerArchive>;
    readonly "machine": string;
    readonly "owners": ReadonlyArray<string>;
    readonly "recovery"?: string | null;
}

export type EntryChange = EntryChangePostgres | EntryChangeKeyValue | EntryChangeBucket | EntryChangeVolume;

export interface EntryChangeBucket {
    readonly "kind": "bucket";
    readonly "restore": BucketRestore;
}

export interface EntryChangeKeyValue {
    readonly "archivedKeys": number | bigint;
    readonly "currentKeys": number | bigint;
    readonly "engine": EntryChangeKeyValueEngine;
    readonly "kind": "keyValue";
    readonly "volume": Retained;
}

export type EntryChangeKeyValueEngine = "valkey" | "redis";

export interface EntryChangePostgres {
    readonly "bytes": number | bigint;
    readonly "kind": "postgres";
    readonly "limit": number;
    readonly "objects": ReadonlyArray<ObjectDifference>;
    readonly "oid": number;
    readonly "reader": ArchiveReader;
    readonly "requiredBytes": number | bigint;
    readonly "sourceSystem": number | bigint;
    readonly "system": number | bigint;
}

export interface EntryChangeVolume {
    readonly "kind": "volume";
    readonly "volume": Retained;
}

export interface Environment {
    readonly "addresses": ReadonlyArray<ReservedAddress>;
    readonly "alerts": ReadonlyArray<Alert>;
    readonly "apps"?: ReadonlyArray<string> | null;
    readonly "backup"?: Backups | null;
    readonly "billingExports": Readonly<Record<string, string>>;
    readonly "collection"?: Collection | null;
    readonly "containers": ReadonlyArray<EnvironmentContainersContainer>;
    readonly "daemons": ReadonlyArray<EnvironmentDaemonsDaemon>;
    readonly "disks": ReadonlyArray<EnvironmentDisksDisk>;
    readonly "grants": ReadonlyArray<Grant>;
    readonly "hosted": ReadonlyArray<HostedService>;
    readonly "id": string;
    readonly "images": ReadonlyArray<MachineImage>;
    readonly "ingress"?: Ingress | null;
    readonly "instances": ReadonlyArray<Instance>;
    readonly "label"?: string | null;
    readonly "machines": ReadonlyArray<EnvironmentMachinesMachine>;
    readonly "maintenance"?: Maintenance | null;
    readonly "monitoring"?: Monitoring | null;
    readonly "networks": ReadonlyArray<Vpc>;
    readonly "objectives": ReadonlyArray<Objective>;
    readonly "operators"?: ReadonlyArray<IpNet>;
    readonly "overrides": ReadonlyArray<Override>;
    readonly "place": ReadonlyArray<Place>;
    readonly "postgres": Readonly<Record<string, SettingValue>>;
    readonly "prometheus": ReadonlyArray<Scrape>;
    readonly "receivers": ReadonlyArray<AlertReceiver>;
    readonly "registry"?: string | null;
    readonly "retireMachines": ReadonlyArray<RetireMachine>;
    readonly "routes": ReadonlyArray<EnvironmentRoutesRoute>;
    readonly "secrets": SecretSources;
    readonly "selfHosted": ReadonlyArray<SelfHostedService>;
    readonly "snapshots": ReadonlyArray<DiskSnapshot>;
    readonly "telemetry"?: Telemetry | null;
    readonly "volumes": ReadonlyArray<EnvironmentVolumesVolume>;
    readonly "zone"?: HostnameZone | null;
}

export interface EnvironmentContainersContainer {
    readonly "adopt"?: string | null;
    readonly "after"?: ReadonlyArray<string>;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "command"?: ReadonlyArray<string> | null;
    readonly "cpus"?: number | null;
    readonly "env": Readonly<Record<string, Expression>>;
    readonly "existing"?: string | null;
    readonly "files"?: Readonly<Record<string, EnvironmentContainersContainerFilesValue>>;
    readonly "id": string;
    readonly "image": string;
    readonly "keep": Lifecycle;
    readonly "keepRunning"?: boolean;
    readonly "lifetime": Lifetime;
    readonly "logs": Logs;
    readonly "mark"?: string | null;
    readonly "memory"?: string | null;
    readonly "mounts"?: Readonly<Record<string, string>>;
    readonly "port"?: number | null;
    readonly "protect"?: boolean;
    readonly "run": Run;
    readonly "timeout"?: string | null;
}

export type EnvironmentContainersContainerFilesValue = Expression | ProgramFile;

export interface EnvironmentDaemonsDaemon {
    readonly "adopt"?: string | null;
    readonly "after"?: ReadonlyArray<string>;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "binary": Binary;
    readonly "command": ReadonlyArray<string>;
    readonly "cwd"?: string | null;
    readonly "env": Readonly<Record<string, Expression>>;
    readonly "existing"?: string | null;
    readonly "files"?: Readonly<Record<string, EnvironmentDaemonsDaemonFilesValue>>;
    readonly "id": string;
    readonly "keep": EnvironmentDaemonsDaemonKeepSupervision;
    readonly "limits": Limits;
    readonly "logs"?: Logs | null;
    readonly "mark"?: string | null;
    readonly "protect"?: boolean;
    readonly "schedule"?: Schedule | null;
    readonly "scope": Scope | null;
    readonly "timeout"?: string | null;
    readonly "user"?: string | null;
}

export type EnvironmentDaemonsDaemonFilesValue = Expression | ProgramFile;

export interface EnvironmentDaemonsDaemonKeepSupervision {
    readonly "attempts": Attempts;
    readonly "ready"?: Readiness | null;
    readonly "reload"?: ServiceReload | null;
    readonly "restart": Restart | null;
    readonly "start": Start | null;
    readonly "stop": Stop;
}

export interface EnvironmentDisksDisk {
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "credential"?: string | null;
    readonly "detached": boolean;
    readonly "existing"?: string | null;
    readonly "filesystem"?: DiskFilesystem | null;
    readonly "id": string;
    readonly "kind"?: DiskKind | null;
    readonly "mark"?: string | null;
    readonly "on": string;
    readonly "placement"?: DiskPlacement | null;
    readonly "protect"?: boolean;
    readonly "size"?: string | null;
    readonly "slot"?: DiskSlot | null;
    readonly "snapshot"?: string | null;
}

export interface EnvironmentMachinesMachine {
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "boot"?: BootDisk | null;
    readonly "capacity": EnvironmentMachinesMachineCapacity;
    readonly "connection": MachineConnection;
    readonly "existing"?: string | null;
    readonly "id": string;
    readonly "mark"?: string | null;
    readonly "protect"?: boolean;
    readonly "upkeep"?: Upkeep;
}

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

export interface EnvironmentMachinesMachineCapacitySsh {
    readonly "ssh": Ssh;
}

export interface EnvironmentRoutesRoute {
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "edge"?: Edge | null;
    readonly "path"?: string | null;
    readonly "protect"?: boolean;
    readonly "subdomain"?: string | null;
    readonly "target": EnvironmentRoutesRouteTarget;
    readonly "timeout"?: string | null;
    readonly "visibility": Visibility;
    readonly "zone"?: HostnameZone | null;
}

export type EnvironmentRoutesRouteTarget = string;

export type EnvironmentRoutesRouteTargetIdentity = "identity";

export interface EnvironmentVolumesVolume {
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "disk"?: string | null;
    readonly "existing"?: string | null;
    readonly "id": string;
    readonly "mark"?: string | null;
    readonly "protect"?: boolean;
}

export interface ErrorGroup {
    readonly "baseline": number | bigint | null;
    readonly "checkout"?: string | null;
    readonly "container"?: string | null;
    readonly "deployment"?: string | null;
    readonly "environment": string | null;
    readonly "file": string | null;
    readonly "first": string;
    readonly "first_deployment": string | null;
    readonly "frame": string | null;
    readonly "function": string | null;
    readonly "host"?: string | null;
    readonly "instance"?: string | null;
    readonly "kind": string | null;
    readonly "last": string;
    readonly "latest_batch": number | bigint;
    readonly "latest_trace": string | null;
    readonly "log_records": number | bigint;
    readonly "message": string | null;
    readonly "name": string | null;
    readonly "namespace": string | null;
    readonly "process"?: string | null;
    readonly "resource": Readonly<Record<string, JsonValue>>;
    readonly "service": string | null;
    readonly "session"?: string | null;
    readonly "severity": number | null;
    readonly "span_events": number | bigint;
    readonly "version"?: string | null;
}

export interface Estimate {
    readonly "priceWarnings"?: ReadonlyArray<string>;
    readonly "prices": ReadonlyArray<OfferPricesPrice>;
}

export interface Exclusion {
    readonly "instance": string;
    readonly "reason": ExclusionReason;
    readonly "resource": string;
}

export type ExclusionReason = "hosted-postgres" | "object-storage" | "retained-service" | "retained-volume" | "occupied" | "endpoint";

export interface ExecInput {
    readonly "command": ReadonlyArray<string>;
    readonly "program": string;
    readonly "stdin"?: string | null;
}

export interface Execution {
    readonly "exitCode": number | null;
    readonly "interruption": ExecutionInterruption | null;
    readonly "signal": number | null;
    readonly "stderr": CapturedStream;
    readonly "stdout": CapturedStream;
}

export type ExecutionInterruption = "cancelled" | "deadline" | "signal";

export type ExitStatus = ExitStatusExited | ExitStatusSignalled;

export interface ExitStatusExited {
    readonly "exited": number;
}

export interface ExitStatusSignalled {
    readonly "signalled": number;
}

export interface Expired {
    readonly "id": string;
    readonly "name": string;
    readonly "service": string;
    readonly "version"?: string | null;
}

export type Expiry = ExpiryName | ExpiryAt;

export interface ExpiryAt {
    readonly "at": string;
}

export type ExpiryName = "scheduled" | "never";

export interface Export {
    readonly "accepted": number | bigint;
    readonly "failures": ReadonlyArray<ExportFailure>;
    readonly "pending": number | bigint;
    readonly "refused": ReadonlyArray<RefusedBatch>;
    readonly "warnings": ReadonlyArray<string>;
}

export interface ExportFailure {
    readonly "error": string;
    readonly "signal": TelemetrySignal;
}

export interface Exposure {
    readonly "machine": string;
    readonly "private": ReadonlyArray<string>;
    readonly "public": ReadonlyArray<string>;
}

export type Expression = ExpressionOutput | ExpressionSecret | ExpressionLocalValue | ExpressionJoin | ExpressionJson | ExpressionToml | ExpressionBase64 | SettingValue;

export interface ExpressionBase64 {
    readonly "base64": ExpressionBase64Base64;
}

export interface ExpressionBase64Base64 {
    readonly "value": Expression;
}

export interface ExpressionJoin {
    readonly "join": Join;
}

export interface ExpressionJson {
    readonly "json": ExpressionJsonJson;
}

export interface ExpressionJsonJson {
    readonly "value": Tree | null;
}

export interface ExpressionLocalValue {
    readonly "localValue": LocalValue;
}

export interface ExpressionOutput {
    readonly "output": ExpressionOutput2;
}

export interface ExpressionOutput2 {
    readonly "field": Property;
    readonly "from": string;
}

export interface ExpressionSecret {
    readonly "secret": Secret;
}

export interface ExpressionToml {
    readonly "toml": ExpressionTomlToml;
}

export interface ExpressionTomlToml {
    readonly "value": Tree | null;
}

export type Extension = string | ExtensionVersion;

export interface ExtensionChange {
    readonly "dependency": boolean;
    readonly "installed": string | null;
    readonly "name": string;
    readonly "version": string;
}

export interface ExtensionIndex {
    readonly "bytes": number | bigint;
    readonly "extensions": ReadonlyArray<string>;
    readonly "is_outdated": boolean;
    readonly "name": string;
}

export interface ExtensionVersion {
    readonly "name": string;
    readonly "version": string;
}

export interface ExternalEndpoint {
    readonly "account"?: string | null;
    readonly "fields": ExternalEndpointFields;
    readonly "owner": string;
    readonly "schema": SchemaAuthority;
}

export interface ExternalEndpointFields {
    readonly "accessKeyId"?: Expression;
    readonly "app"?: Expression;
    readonly "audience"?: Expression;
    readonly "authority"?: Expression;
    readonly "bucket"?: Expression;
    readonly "callback"?: Expression;
    readonly "clientId"?: Expression;
    readonly "clientSecret"?: Expression;
    readonly "database"?: Expression;
    readonly "discoveryUrl"?: Expression;
    readonly "endpoint"?: Expression;
    readonly "forcePathStyle"?: Expression;
    readonly "host"?: Expression;
    readonly "issuer"?: Expression;
    readonly "jwksUrl"?: Expression;
    readonly "name"?: Expression;
    readonly "password"?: Expression;
    readonly "poolUrl"?: Expression;
    readonly "port"?: Expression;
    readonly "prefix"?: Expression;
    readonly "publicUrl"?: Expression;
    readonly "readUrl"?: Expression;
    readonly "region"?: Expression;
    readonly "requestChecksumCalculation"?: Expression;
    readonly "scopes"?: Expression;
    readonly "secretAccessKey"?: Expression;
    readonly "store"?: Expression;
    readonly "tls"?: Expression;
    readonly "url"?: Expression;
    readonly "user"?: Expression;
    readonly "value"?: Expression;
}

export interface Failure<T> {
    readonly "cancelled": boolean;
    readonly "class": FailureClass;
    readonly "diagnostics": ReadonlyArray<Diagnostic>;
    readonly "message": string;
    readonly "next": SuggestedCall | null;
    readonly "partial"?: T | null;
    readonly "run"?: RunHandle | null;
}

export type FailureClass = "unavailable" | "retry" | "refused" | "forbidden" | "defect";

export interface Field {
    readonly "declared": Reading;
    readonly "field": string;
    readonly "observed": Reading;
    readonly "recorded": Reading;
}

export interface Files {
    readonly "folder": string;
    readonly "from"?: Base | null;
}

export interface Filesystem {
    readonly "availableBytes": number | bigint;
    readonly "capacityBytes": number | bigint;
    readonly "device": string;
    readonly "freeBytes": number | bigint;
    readonly "freeInodes": number | bigint;
    readonly "kind": string;
    readonly "mount": string;
    readonly "readOnly": boolean;
    readonly "totalInodes": number | bigint;
}

export interface Firewall {
    readonly "blocked": ReadonlyArray<readonly [IngressRule, string]>;
    readonly "exposes_machines"?: boolean;
    readonly "ingress": ReadonlyArray<IngressRule>;
    readonly "internet_gateway"?: string | null;
    readonly "subnets": ReadonlyArray<IpNet> | null;
    readonly "undecoded": ReadonlyArray<string>;
    readonly "unmanaged": ReadonlyArray<IngressRule>;
}

export type ForgetReport = ForgetReportReceipt | ForgetReportPlan | ForgetReportFormerDataRemoved;

export interface ForgetReportFormerDataRemoved {
    readonly "kind": "formerDataRemoved";
    readonly "value": Forgotten;
}

export interface ForgetReportPlan {
    readonly "kind": "plan";
    readonly "value": FormerData;
}

export interface ForgetReportReceipt {
    readonly "kind": "receipt";
    readonly "value": RunHandle;
}

export interface Forgotten {
    readonly "environment": string;
    readonly "id": string;
    readonly "removed": ReadonlyArray<FormerDatabase>;
}

export interface FormerArchive {
    readonly "id": string;
    readonly "keepUntil": string;
}

export interface FormerData {
    readonly "backend": string;
    readonly "entries": ReadonlyArray<Entry>;
    readonly "environment": string;
    readonly "id": string;
    readonly "keepUntil": string;
    readonly "retained": ReadonlyArray<FormerDatabase>;
    readonly "scope": RestoreScope;
    readonly "store": Store;
}

export interface FormerDatabase {
    readonly "data": Data;
    readonly "location": string;
}

export type GenerateInput = Record<string, never>;

export interface GithubDelivery {
    readonly "branch"?: string | null;
    readonly "drift"?: string | null;
    readonly "engine"?: GithubEngineRelease | null;
    readonly "preview"?: GithubPreviewPolicy | null;
    readonly "production": string;
    readonly "repository"?: string | null;
    readonly "runner"?: string | null;
}

export interface GithubEngineRelease {
    readonly "repository": string;
    readonly "run"?: number | bigint | null;
    readonly "version": string;
}

export interface GithubPreviewPolicy {
    readonly "applicationSecrets"?: SecretSource | null;
    readonly "data"?: string | null;
    readonly "environment": string;
    readonly "lifetime": string;
    readonly "schedules": boolean;
}

export type Goal = "running" | "domains" | "machines";

export interface GoogleCloudSql {
    readonly "admits"?: ReadonlyArray<Admission>;
    readonly "credential"?: string | null;
    readonly "project": string;
    readonly "region": string;
    readonly "tier": string;
}

export interface GoogleCompute {
    readonly "credential"?: string | null;
    readonly "launch"?: GoogleLaunch | null;
    readonly "machineType": string;
    readonly "project": string;
    readonly "zone": string;
}

export interface GoogleLaunch {
    readonly "externalIp": boolean;
    readonly "image": string;
    readonly "network"?: string | null;
    readonly "subnetwork"?: string | null;
}

export interface GoogleZone {
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "credential"?: string | null;
    readonly "existing"?: string | null;
    readonly "id": string;
    readonly "mark"?: string | null;
    readonly "project": string;
    readonly "protect"?: boolean;
}

export interface Grant {
    readonly "access": Access;
    readonly "fields": ReadonlyArray<Property>;
    readonly "from": string;
    readonly "to": ReadonlyArray<string>;
}

export type GroupChange = "applied" | "absent" | "busy" | "held_dead_letters";

export interface GroupStatistics {
    readonly "blocked": boolean;
    readonly "dead": number | bigint;
    readonly "dropped": number | bigint;
    readonly "lag": number | bigint;
    readonly "leased": number | bigint;
    readonly "name": string;
    readonly "oldest_unfinished": number | bigint | null;
    readonly "paused": boolean;
    readonly "position": number | bigint;
    readonly "stream": string;
}

export interface GuestDevice {
    readonly "links": ReadonlyArray<string>;
    readonly "serials": ReadonlyArray<string>;
}

export interface Heartbeat {
    readonly "endpoint": string;
    readonly "every": string;
}

export interface History {
    readonly "alerts": ReadonlyArray<Occurrence>;
    readonly "deliveries": ReadonlyArray<DeliveryStatus>;
    readonly "silences": ReadonlyArray<Silence>;
}

export type Hold = HoldIndefinite | HoldUntil;

export type HoldIndefinite = "indefinite";

export interface HoldUntil {
    readonly "until": string;
}

export type Holder = HolderName | HolderAnother | HolderOther;

export interface HolderAnother {
    readonly "another": string;
}

export type HolderName = "project" | "nobody" | "unrecorded";

export interface HolderOther {
    readonly "other": string;
}

export type Holdings = HoldingsCompute | HoldingsNetworks | HoldingsDatabases | HoldingsZones;

export interface HoldingsCompute {
    readonly "account"?: string | null;
    readonly "compute": Inventory;
    readonly "location": Location;
    readonly "provider": Provider;
}

export interface HoldingsDatabases {
    readonly "account"?: string | null;
    readonly "databases": HoldingsDatabasesDatabasesSurvey;
    readonly "location": Location;
    readonly "provider": Provider;
}

export interface HoldingsDatabasesDatabasesSurvey {
    readonly "absent"?: ReadonlyArray<string>;
    readonly "failures"?: ReadonlyArray<string>;
    readonly "managed": ReadonlyArray<string>;
    readonly "resources": ReadonlyArray<HoldingsDatabasesDatabasesSurveyResourcesSurveyed>;
}

export interface HoldingsDatabasesDatabasesSurveyResourcesSurveyed {
    readonly "declared"?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly "failure"?: string | null;
    readonly "holder": Holder;
    readonly "identity": Identity;
    readonly "location": Location;
    readonly "name"?: string | null;
    readonly "observed": Server;
    readonly "owner"?: Owner | null;
    readonly "ready": boolean;
    readonly "requested"?: string | null;
    readonly "revision"?: string | null;
}

export interface HoldingsNetworks {
    readonly "account"?: string | null;
    readonly "location": Location;
    readonly "networks": HoldingsNetworksNetworks;
    readonly "provider": Provider;
}

export interface HoldingsNetworksNetworks {
    readonly "networks": HoldingsNetworksNetworksNetworksSurvey;
    readonly "subnets": HoldingsNetworksNetworksSubnetsSurvey;
}

export interface HoldingsNetworksNetworksNetworksSurvey {
    readonly "absent"?: ReadonlyArray<string>;
    readonly "failures"?: ReadonlyArray<string>;
    readonly "managed": ReadonlyArray<string>;
    readonly "resources": ReadonlyArray<HoldingsNetworksNetworksNetworksSurveyResourcesSurveyed>;
}

export interface HoldingsNetworksNetworksNetworksSurveyResourcesSurveyed {
    readonly "declared"?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly "failure"?: string | null;
    readonly "holder": Holder;
    readonly "identity": Identity;
    readonly "location": Location;
    readonly "name"?: string | null;
    readonly "observed": NetworkObservedItem2ObservationObservedResourceNetworkNetwork;
    readonly "owner"?: Owner | null;
    readonly "ready": boolean;
    readonly "requested"?: string | null;
    readonly "revision"?: string | null;
}

export interface HoldingsNetworksNetworksSubnetsSurvey {
    readonly "absent"?: ReadonlyArray<string>;
    readonly "failures"?: ReadonlyArray<string>;
    readonly "managed": ReadonlyArray<string>;
    readonly "resources": ReadonlyArray<HoldingsNetworksNetworksSubnetsSurveyResourcesSurveyed>;
}

export interface HoldingsNetworksNetworksSubnetsSurveyResourcesSurveyed {
    readonly "declared"?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly "failure"?: string | null;
    readonly "holder": Holder;
    readonly "identity": Identity;
    readonly "location": Location;
    readonly "name"?: string | null;
    readonly "observed": Subnet;
    readonly "owner"?: Owner | null;
    readonly "ready": boolean;
    readonly "requested"?: string | null;
    readonly "revision"?: string | null;
}

export interface HoldingsZones {
    readonly "account"?: string | null;
    readonly "location": Location;
    readonly "provider": Provider;
    readonly "zones": HoldingsZonesZonesSurvey;
}

export interface HoldingsZonesZonesSurvey {
    readonly "absent"?: ReadonlyArray<string>;
    readonly "failures"?: ReadonlyArray<string>;
    readonly "managed": ReadonlyArray<string>;
    readonly "resources": ReadonlyArray<HoldingsZonesZonesSurveyResourcesSurveyed>;
}

export interface HoldingsZonesZonesSurveyResourcesSurveyed {
    readonly "declared"?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly "failure"?: string | null;
    readonly "holder": Holder;
    readonly "identity": Identity;
    readonly "location": Location;
    readonly "name"?: string | null;
    readonly "observed": Zone;
    readonly "owner"?: Owner | null;
    readonly "ready": boolean;
    readonly "requested"?: string | null;
    readonly "revision"?: string | null;
}

export interface HostCleanup {
    readonly "engine": Uninstall;
    readonly "settings": ReadonlyArray<HostSetting>;
}

export interface HostFile {
    readonly "content": string;
    readonly "mode": string;
}

export type HostIdentity = HostIdentityHostKey | HostIdentityHostAuthority;

export interface HostIdentityHostAuthority {
    readonly "hostAuthority": string;
}

export interface HostIdentityHostKey {
    readonly "hostKey": string;
}

export interface HostResources {
    readonly "architecture": string;
    readonly "cpuThreads": number | bigint;
    readonly "gpus": number | null;
    readonly "memoryBytes": number | bigint;
    readonly "observed": string;
    readonly "usedMemoryBytes": number | bigint;
}

export interface HostSample {
    readonly "activity": PlanNamedMachinesMachineHostObservationActivity;
    readonly "architecture": string;
    readonly "bootId": ReadingOfUuid;
    readonly "cpus": ReadingOfNonZeroU32;
    readonly "distribution": ReadingOfDistribution;
    readonly "kernel": string;
    readonly "load": ReadingOfArraySize3OfFloat;
    readonly "memory": ReadingOfMemory;
    readonly "observed": string;
    readonly "operatingSystem": string;
    readonly "pressure": HostSamplePressure;
}

export interface HostSamplePressure {
    readonly "cpu"?: ReadingOfPressure;
    readonly "io"?: ReadingOfPressure;
    readonly "memory"?: ReadingOfPressure;
}

export type HostSetting = "firewall" | "sysctls";

export type HostedService = HostedServiceAwsRds | HostedServiceAzureFlexibleServer | HostedServiceGoogleCloudSql | HostedServiceDigitaloceanPostgres | HostedServiceAwsObjectStorage | HostedServiceDigitaloceanSpaces | HostedServiceCloudflareObjectStorage;

export interface HostedServiceAwsObjectStorage {
    readonly "aws.objectStorage": ObjectStorage;
}

export interface HostedServiceAwsRds {
    readonly "aws.rds": AwsRds;
}

export interface HostedServiceAzureFlexibleServer {
    readonly "azure.flexibleServer": AzureFlexibleServer;
}

export interface HostedServiceCloudflareObjectStorage {
    readonly "cloudflare.objectStorage": HostedServiceCloudflareObjectStorageCloudflareObjectStorage;
}

export type HostedServiceCloudflareObjectStorageCloudflareObjectStorage = Record<string, never>;

export interface HostedServiceDigitaloceanPostgres {
    readonly "digitalocean.postgres": DigitaloceanPostgres;
}

export interface HostedServiceDigitaloceanSpaces {
    readonly "digitalocean.spaces": ObjectStorage;
}

export interface HostedServiceGoogleCloudSql {
    readonly "google.cloudSql": GoogleCloudSql;
}

export interface HostingerOrder {
    readonly "paymentMethod"?: number | bigint | null;
    readonly "postInstallScript"?: number | bigint | null;
    readonly "price": string;
    readonly "template": number | bigint;
}

export interface HostingerVps {
    readonly "credential"?: string | null;
    readonly "dataCenter"?: number | bigint | null;
    readonly "order"?: HostingerOrder | null;
    readonly "plan": string;
}

export interface Hostname {
    readonly "fqdn": string;
    readonly "zone": HostnameZone;
}

export type HostnameZone = HostnameZoneCloudflareZone | HostnameZoneDigitaloceanZone | HostnameZoneAwsRoute53 | HostnameZoneGoogleDns | HostnameZoneAzureDns | HostnameZoneExternalZone;

export interface HostnameZoneAwsRoute53 {
    readonly "aws.route53": AwsZone;
}

export interface HostnameZoneAzureDns {
    readonly "azure.dns": AzureZone;
}

export interface HostnameZoneCloudflareZone {
    readonly "cloudflare.zone": CloudflareZone;
}

export interface HostnameZoneDigitaloceanZone {
    readonly "digitalocean.zone": DigitaloceanZone;
}

export interface HostnameZoneExternalZone {
    readonly "externalZone": HostnameZoneExternalZoneExternalZone;
}

export interface HostnameZoneExternalZoneExternalZone {
    readonly "id": string;
}

export interface HostnameZoneGoogleDns {
    readonly "google.dns": GoogleZone;
}

export interface Identity {
    readonly "id": string;
    readonly "immutable": string;
}

export interface Image {
    readonly "architecture": string | null;
    readonly "created_at": string | null;
    readonly "minimum_disk_bytes": number | bigint | null;
}

export interface Import {
    readonly "environment": string;
    readonly "exported": Export | null;
    readonly "releases": ReadonlyArray<Deployment>;
}

export interface ImportReport {
    readonly "access"?: Access | null;
    readonly "fields": ReadonlyArray<Property>;
    readonly "missing"?: MissingImport | null;
    readonly "object"?: string | null;
}

export type IncusEndpoint = IncusEndpointUnix | IncusEndpointHttps;

export interface IncusEndpointHttps {
    readonly "https": string;
}

export interface IncusEndpointUnix {
    readonly "unix": string;
}

export interface IncusLaunch {
    readonly "image": string;
    readonly "network"?: string | null;
    readonly "profiles": ReadonlyArray<string>;
    readonly "remote"?: string | null;
}

export interface IncusMachine {
    readonly "cpus"?: number | null;
    readonly "credential"?: string | null;
    readonly "endpoint": IncusEndpoint;
    readonly "launch"?: IncusLaunch | null;
    readonly "memory"?: string | null;
    readonly "pool"?: string | null;
    readonly "project": string;
}

export interface Ingress {
    readonly "addresses": ReadonlyArray<string>;
    readonly "certificates"?: Acme | null;
    readonly "machine": string;
    readonly "ttl"?: number | null;
}

export interface IngressRule {
    readonly "protocol": Protocol;
    readonly "source": IpNet;
}

export interface InitInput {
    readonly "app"?: string | null;
    readonly "domain"?: string | null;
    readonly "environment"?: string | null;
    readonly "host"?: string | null;
    readonly "language"?: Language | null;
    readonly "name"?: string | null;
    readonly "port"?: number | null;
    readonly "sshPort"?: number | null;
    readonly "user"?: string | null;
}

export interface InitInstallation {
    readonly "apps": Readonly<Record<string, string>>;
    readonly "backend": string;
    readonly "domain": string | null;
    readonly "environment": string | null;
    readonly "excluded": ReadonlyArray<string>;
    readonly "file": string;
    readonly "skipped": Readonly<Record<string, string>>;
}

export interface Input {
    readonly "name": string;
    readonly "output": Output;
    readonly "producer": string;
}

export type InputSource = InputSourceOutput | InputSourceSecret;

export interface InputSourceOutput {
    readonly "output": ExpressionOutput2;
}

export interface InputSourceSecret {
    readonly "secret": string;
}

export interface Inputs {
    readonly "files"?: Readonly<Record<string, InputsFilesInput>>;
    readonly "variables"?: Readonly<Record<string, InputsFilesInput>>;
}

export type InputsFilesInput = InputsFilesInputKnown | InputsFilesInputPrivate | InputsFilesInputPending | InputsFilesInputNull | InputsFilesInputFailed | InputsFilesInputVaries;

export interface InputsFilesInputFailed {
    readonly "content"?: string | null;
    readonly "declared": string;
    readonly "reason": string;
    readonly "sources"?: ReadonlyArray<InputSource>;
    readonly "state": "failed";
    readonly "type": Encoding;
}

export interface InputsFilesInputKnown {
    readonly "content"?: string | null;
    readonly "declared": string;
    readonly "sources"?: ReadonlyArray<InputSource>;
    readonly "state": "known";
    readonly "type": Encoding;
    readonly "value"?: SettingValue | null;
}

export interface InputsFilesInputNull {
    readonly "content"?: string | null;
    readonly "declared": string;
    readonly "sources"?: ReadonlyArray<InputSource>;
    readonly "state": "null";
    readonly "type": Encoding;
}

export interface InputsFilesInputPending {
    readonly "content"?: string | null;
    readonly "declared": string;
    readonly "needs": Readonly<Record<string, ReadonlyArray<string>>>;
    readonly "sources"?: ReadonlyArray<InputSource>;
    readonly "state": "pending";
    readonly "type": Encoding;
}

export interface InputsFilesInputPrivate {
    readonly "content"?: string | null;
    readonly "declared": string;
    readonly "sources"?: ReadonlyArray<InputSource>;
    readonly "state": "private";
    readonly "type": Encoding;
}

export interface InputsFilesInputVaries {
    readonly "content"?: string | null;
    readonly "declared": string;
    readonly "sources"?: ReadonlyArray<InputSource>;
    readonly "state": "varies";
    readonly "type": Encoding;
}

export interface Inspection {
    readonly "backend": string;
    readonly "environment": string;
    readonly "holders": ReadonlyArray<InspectionHoldersHolder>;
    readonly "readers"?: string | null;
    readonly "state": StateRecord | null;
}

export interface InspectionHoldersHolder {
    readonly "command": string;
    readonly "host": string;
    readonly "program": string;
    readonly "started": string;
    readonly "user": string;
}

export interface Installation {
    readonly "machine": string | null;
    readonly "scope": Scope;
    readonly "status"?: ServiceStatus | null;
    readonly "supervisor": Manager;
    readonly "unit": string;
}

export interface Instance {
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "cpus"?: number | null;
    readonly "existing"?: string | null;
    readonly "hosted"?: HostedService | null;
    readonly "id": string;
    readonly "major"?: number | null;
    readonly "mark"?: string | null;
    readonly "memory"?: string | null;
    readonly "protect"?: boolean;
    readonly "serves"?: ReadonlyArray<string> | null;
    readonly "service": ResourceKind;
    readonly "settings": Readonly<Record<string, SettingValue>>;
    readonly "volume"?: string | null;
}

export type InstancePlacement = InstancePlacementMachine | InstancePlacementProvider | InstancePlacementUnserved;

export interface InstancePlacementMachine {
    readonly "machine": InstancePlacementMachineMachine;
    readonly "major": number | null;
}

export interface InstancePlacementMachineMachine {
    readonly "engine": ServiceEngine;
    readonly "on": string | null;
}

export interface InstancePlacementProvider {
    readonly "major": number | null;
    readonly "provider": HostedService;
}

export interface InstancePlacementUnserved {
    readonly "major": number | null;
    readonly "unserved": ServiceEngine;
}

export type Instrument = "counter" | "up_down_counter" | "gauge" | "delta" | "up_down_delta";

export interface Interface {
    readonly "addresses": ReadonlyArray<InterfaceAddressesAddress>;
    readonly "index": number;
    readonly "link"?: Link | null;
    readonly "mtu": number | null;
    readonly "name": string;
    readonly "state": LinkState;
}

export interface InterfaceActivity {
    readonly "receiveErrors": number | bigint;
    readonly "receivedBytes": number | bigint;
    readonly "sendErrors": number | bigint;
    readonly "sentBytes": number | bigint;
}

export interface InterfaceAddressesAddress {
    readonly "dadFailed"?: boolean;
    readonly "deprecated"?: boolean;
    readonly "network": IpNet;
    readonly "scope": InterfaceAddressesAddressScope | null;
    readonly "temporary"?: boolean;
    readonly "tentative"?: boolean;
}

export type InterfaceAddressesAddressScope = "global" | "site" | "link" | "host" | "other";

export interface InternetAccess {
    readonly "desired": ReadonlyArray<IngressRule>;
    readonly "guarded"?: Readonly<Record<string, ReadonlyArray<string>>>;
    readonly "observed": Firewall;
    readonly "operators": ReadonlyArray<IngressRule>;
    readonly "ready": boolean;
}

export type Interruption = "none" | "queries" | "connections" | "service" | "unknown";

export interface Inventory {
    readonly "addresses": Survey | null;
    readonly "disks": InventoryDisksSurvey | null;
    readonly "images": InventoryImagesSurvey | null;
    readonly "machines": InventoryMachinesSurvey;
    readonly "snapshots": InventorySnapshotsSurvey | null;
}

export interface InventoryDifference {
    readonly "actual": JsonValue;
    readonly "expected": JsonValue;
    readonly "object": string;
}

export interface InventoryDisksSurvey {
    readonly "absent"?: ReadonlyArray<string>;
    readonly "failures"?: ReadonlyArray<string>;
    readonly "managed": ReadonlyArray<string>;
    readonly "resources": ReadonlyArray<InventoryDisksSurveyResourcesSurveyed>;
}

export interface InventoryDisksSurveyResourcesSurveyed {
    readonly "declared"?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly "failure"?: string | null;
    readonly "holder": Holder;
    readonly "identity": Identity;
    readonly "location": Location;
    readonly "name"?: string | null;
    readonly "observed": Disk;
    readonly "owner"?: Owner | null;
    readonly "ready": boolean;
    readonly "requested"?: string | null;
    readonly "revision"?: string | null;
}

export interface InventoryImagesSurvey {
    readonly "absent"?: ReadonlyArray<string>;
    readonly "failures"?: ReadonlyArray<string>;
    readonly "managed": ReadonlyArray<string>;
    readonly "resources": ReadonlyArray<InventoryImagesSurveyResourcesSurveyed>;
}

export interface InventoryImagesSurveyResourcesSurveyed {
    readonly "declared"?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly "failure"?: string | null;
    readonly "holder": Holder;
    readonly "identity": Identity;
    readonly "location": Location;
    readonly "name"?: string | null;
    readonly "observed": Image;
    readonly "owner"?: Owner | null;
    readonly "ready": boolean;
    readonly "requested"?: string | null;
    readonly "revision"?: string | null;
}

export interface InventoryInput {
    readonly "environment": string;
    readonly "undeclared"?: boolean;
}

export interface InventoryMachinesSurvey {
    readonly "absent"?: ReadonlyArray<string>;
    readonly "failures"?: ReadonlyArray<string>;
    readonly "managed": ReadonlyArray<string>;
    readonly "resources": ReadonlyArray<InventoryMachinesSurveyResourcesSurveyed>;
}

export interface InventoryMachinesSurveyResourcesSurveyed {
    readonly "declared"?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly "failure"?: string | null;
    readonly "holder": Holder;
    readonly "identity": Identity;
    readonly "location": Location;
    readonly "name"?: string | null;
    readonly "observed": Machine;
    readonly "owner"?: Owner | null;
    readonly "ready": boolean;
    readonly "requested"?: string | null;
    readonly "revision"?: string | null;
}

export interface InventoryObject {
    readonly "account": string | null;
    readonly "address": string | null;
    readonly "holder": string | null;
    readonly "id": string;
    readonly "immutable": string;
    readonly "kind": string;
    readonly "name": string | null;
    readonly "observed": JsonValue;
    readonly "parent": Identity | null;
    readonly "provider": string;
    readonly "region": string | null;
    readonly "related"?: string | null;
    readonly "zone": string | null;
}

export interface InventorySnapshotsSurvey {
    readonly "absent"?: ReadonlyArray<string>;
    readonly "failures"?: ReadonlyArray<string>;
    readonly "managed": ReadonlyArray<string>;
    readonly "resources": ReadonlyArray<InventorySnapshotsSurveyResourcesSurveyed>;
}

export interface InventorySnapshotsSurveyResourcesSurveyed {
    readonly "declared"?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly "failure"?: string | null;
    readonly "holder": Holder;
    readonly "identity": Identity;
    readonly "location": Location;
    readonly "name"?: string | null;
    readonly "observed": Snapshot;
    readonly "owner"?: Owner | null;
    readonly "ready": boolean;
    readonly "requested"?: string | null;
    readonly "revision"?: string | null;
}

export interface IpForwarding {
    readonly "enabled": boolean;
    readonly "network": string;
    readonly "nextHops": ReadonlyArray<NextHop>;
}

export type IpNet = string;

export type JobStatus = JobStatusPending | JobStatusCompleted | JobStatusFailed | JobStatusCancelled;

export interface JobStatusCancelled {
    readonly "cancelled": JobStatusCancelledCancelled;
}

export interface JobStatusCancelledCancelled {
    readonly "at": string;
}

export interface JobStatusCompleted {
    readonly "completed": JobStatusCompletedCompleted;
}

export interface JobStatusCompletedCompleted {
    readonly "at": string;
}

export interface JobStatusFailed {
    readonly "failed": JobStatusFailedFailed;
}

export interface JobStatusFailedFailed {
    readonly "at": string;
    readonly "cause": DeadLetterCause;
    readonly "failure"?: string | null;
}

export interface JobStatusPending {
    readonly "pending": JobStatusPendingPending;
}

export interface JobStatusPendingPending {
    readonly "leased": boolean;
}

export interface Join {
    readonly "parts": ReadonlyArray<Expression>;
}

export type JsonType = "object" | "array" | "string" | "number" | "integer" | "boolean" | "null";

export interface Keyspace {
    readonly "avg_ttl": number | bigint;
    readonly "expires": number | bigint;
    readonly "hashes_with_expiring_fields": number | bigint;
    readonly "keys": number | bigint;
}

export interface Kv {
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "copies"?: Copies | null;
    readonly "protect"?: boolean;
}

export type Language = "typescript" | "python" | "csharp" | "rust";

export interface Latency {
    readonly "failed": number | bigint;
    readonly "p50_ns": number | bigint;
    readonly "p95_ns": number | bigint;
    readonly "p99_ns": number | bigint;
    readonly "requests": number | bigint;
}

export interface LatencyChange {
    readonly "error_rate": number;
    readonly "p50_ns": number | bigint;
    readonly "p95_ns": number | bigint;
    readonly "p99_ns": number | bigint;
}

export interface Launch {
    readonly "endpoint": string | null;
    readonly "id": string | null;
    readonly "image": string;
    readonly "name": string;
    readonly "port": number | null;
    readonly "predecessor": string | null;
    readonly "reference": string;
    readonly "replica": number | bigint | null;
}

export interface Lifecycle {
    readonly "ready"?: Ready | null;
    readonly "reload"?: Reload | null;
    readonly "stop": Stop;
}

export type Lifetime = LifetimeExpiring | "stable";

export interface LifetimeExpiring {
    readonly "expiring": LifetimeExpiringExpiring;
}

export interface LifetimeExpiringExpiring {
    readonly "renew"?: boolean;
    readonly "time": string;
}

export interface Limit {
    readonly "fresh_for": Duration;
    readonly "held": Duration;
    readonly "side": Side;
    readonly "value": number;
}

export interface Limits {
    readonly "cpus"?: number | null;
    readonly "files"?: number | null;
    readonly "memory"?: string | null;
}

export interface Link {
    readonly "kind"?: string | null;
}

export type LinkState = "UP" | "DOWN" | "LOWERLAYERDOWN" | "DORMANT" | "TESTING" | "NOTPRESENT" | "UNKNOWN";

export interface Listed {
    readonly "environment": string;
    readonly "previews": ReadonlyArray<Summary>;
}

export type Listing = ListingMachine | ListingAsset | ListingDatabase;

export interface ListingAsset {
    readonly "asset": Estimate;
}

export interface ListingDatabase {
    readonly "database": Offer;
}

export interface ListingMachine {
    readonly "machine": Offering;
}

export interface Local {
    readonly "containers": ReadonlyArray<EnvironmentContainersContainer>;
    readonly "daemons": ReadonlyArray<EnvironmentDaemonsDaemon>;
    readonly "docker": LocalDocker;
    readonly "instances": ReadonlyArray<Instance>;
    readonly "overrides": ReadonlyArray<Override>;
    readonly "postgres": Readonly<Record<string, SettingValue>>;
    readonly "secrets"?: SecretSource | null;
    readonly "selfHosted": ReadonlyArray<SelfHostedService>;
    readonly "volumes": ReadonlyArray<EnvironmentVolumesVolume>;
}

export interface LocalDocker {
    readonly "cpus"?: number | null;
    readonly "memory"?: string | null;
    readonly "start"?: "login" | null;
}

export interface LocalValue {
    readonly "local": Expression;
    readonly "value": Expression;
}

export interface Location {
    readonly "region"?: string | null;
    readonly "zone"?: string | null;
}

export interface Lock {
    readonly "days": number | null;
    readonly "enabled": boolean;
    readonly "mode": string | null;
    readonly "years": number | null;
}

export interface LockActivity {
    readonly "fastpath_exceeded": number | bigint;
    readonly "reset": string | null;
    readonly "wait_seconds": number;
    readonly "waits": number | bigint;
}

export interface LockWait {
    readonly "blocker": Session | null;
    readonly "blockers": number | bigint;
    readonly "has_prepared_blocker": boolean;
    readonly "waited": number;
}

export type LogSeverity = "trace" | "debug" | "info" | "warn" | "error" | "fatal";

export interface Logs {
    readonly "maxFiles": number;
    readonly "maxSize": string;
}

export interface LogsInput {
    readonly "environment"?: string;
    readonly "name": string;
    readonly "since"?: string | null;
    readonly "tail"?: number | bigint | null;
    readonly "timestamps"?: boolean;
    readonly "until"?: string | null;
}

export interface Machine {
    readonly "architectures"?: ReadonlyArray<string>;
    readonly "disks": ReadonlyArray<MachineDisk>;
    readonly "ephemeral_data"?: boolean;
    readonly "gpus"?: number | null;
    readonly "hardwareWarning"?: string | null;
    readonly "interfaces": ReadonlyArray<NetworkInterface>;
    readonly "memoryBytes"?: number | bigint | null;
    readonly "power": PowerState;
    readonly "private": ReadonlyArray<string>;
    readonly "public": ReadonlyArray<string>;
    readonly "removal": Removal;
    readonly "size"?: string | null;
    readonly "state": string;
    readonly "temporary_disk"?: boolean;
    readonly "vcpus"?: number | null;
}

export interface MachineApplied {
    readonly "host": string;
    readonly "processes": ReadonlyArray<Launch>;
    readonly "services": ReadonlyArray<PublishedService>;
}

export interface MachineConnection {
    readonly "algorithms": SshAlgorithms;
    readonly "host"?: HostIdentity | null;
    readonly "identity"?: SshIdentity | null;
    readonly "jump"?: string | null;
    readonly "keepalive": string;
    readonly "port"?: number | null;
    readonly "private"?: boolean | null;
    readonly "sessions"?: number | null;
    readonly "timeout": string;
    readonly "unanswered": number;
    readonly "user"?: string | null;
}

export interface MachineDisk {
    readonly "boot": boolean;
    readonly "id": string | null;
    readonly "interface": string | null;
    readonly "retention": DiskRetention;
}

export interface MachineImage {
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "existing"?: string | null;
    readonly "id": string;
    readonly "machine": string;
    readonly "mark"?: string | null;
    readonly "protect"?: boolean;
}

export interface MachineSample {
    readonly "host": MachineSampleHostReading;
    readonly "readings": ReadonlyArray<MachineSampleHostReading>;
}

export interface MachineSampleHostReading {
    readonly "attributes"?: ReadonlyArray<JsonValue>;
    readonly "checkout"?: string | null;
    readonly "container"?: string | null;
    readonly "deployment"?: string | null;
    readonly "environment": string | null;
    readonly "failure"?: string | null;
    readonly "host"?: string | null;
    readonly "instance"?: string | null;
    readonly "namespace": string | null;
    readonly "observed": string;
    readonly "process"?: string | null;
    readonly "sample"?: Sample | null;
    readonly "service": string | null;
    readonly "session"?: string | null;
    readonly "source": string;
    readonly "version"?: string | null;
}

export type MachineStatus = MachineStatusMoved | MachineStatusEnrolled | MachineStatusReported;

export interface MachineStatusEnrolled {
    readonly "requested": string | null;
    readonly "state": "enrolled";
}

export interface MachineStatusMoved {
    readonly "state": "moved";
}

export interface MachineStatusReported {
    readonly "active": boolean;
    readonly "lastSeen": string;
    readonly "requested": string | null;
    readonly "state": "reported";
    readonly "version": string;
}

export interface MaintainInput {
    readonly "completed"?: string | null;
    readonly "environment": string;
    readonly "retry"?: string | null;
}

export interface Maintained {
    readonly "completed": string;
    readonly "machine": string;
    readonly "rebooted": boolean;
}

export interface Maintenance {
    readonly "opens": string;
    readonly "within": string;
}

export interface MaintenanceReport {
    readonly "deferred": Readonly<Record<string, string>>;
    readonly "environment": string;
    readonly "hosts": ReadonlyArray<Maintained>;
    readonly "open": boolean;
    readonly "pending": string | null;
    readonly "uncertain": Outstanding | null;
    readonly "window": Window | null;
}

export type Manager = "launchd" | "systemd";

export type Measure = "item" | "gibibyte" | "gigabyte";

export interface Measurements {
    readonly "cores": Cores | null;
    readonly "cpu": Readonly<Record<string, JsonValue>>;
    readonly "disk_bytes": ReadonlyArray<Readonly<Record<string, JsonValue>>> | null;
    readonly "major_faults": number | bigint | null;
    readonly "memory_bytes": number | bigint | null;
    readonly "memory_limit_hits": number | bigint | null;
    readonly "minor_faults": number | bigint | null;
    readonly "networks": Readonly<Record<string, Readonly<Record<string, number | bigint | null>>>> | null;
    readonly "online_cpus": number | null;
    readonly "rss_bytes": number | bigint | null;
    readonly "tasks": number | bigint | null;
    readonly "throttling": Readonly<Record<string, number | bigint | null>> | null;
    readonly "time": string;
    readonly "working_set_bytes": number | bigint | null;
}

export interface Member {
    readonly "because": ReadonlyArray<MemberBecauseReason>;
    readonly "role": MemberRole;
}

export type MemberBecauseReason = MemberBecauseReasonName | MemberBecauseReasonLink;

export interface MemberBecauseReasonLink {
    readonly "from": string;
    readonly "relation": Relation;
    readonly "to": string;
}

export type MemberBecauseReasonName = "chosen" | "absent" | "retained";

export type MemberRole = "included" | "required" | "affected";

export interface Memory {
    readonly "availableBytes": number | bigint | null;
    readonly "swap"?: Swap | null;
    readonly "totalBytes": number | bigint;
}

export type Mesh = MeshTailscaleTailnet | MeshNetbirdNetwork;

export interface MeshNetbirdNetwork {
    readonly "netbird.network": MeshNetbirdNetworkNetbirdNetwork;
}

export interface MeshNetbirdNetworkNetbirdNetwork {
    readonly "credential"?: string | null;
    readonly "endpoint": string;
}

export interface MeshTailscaleTailnet {
    readonly "tailscale.tailnet": MeshTailscaleTailnetTailscaleTailnet;
}

export interface MeshTailscaleTailnetTailscaleTailnet {
    readonly "credential"?: string | null;
    readonly "tailnet": string;
}

export interface Message {
    readonly "$defs": Readonly<Record<string, Subschema>>;
    readonly "$ref"?: string | null;
    readonly "additionalProperties"?: MessageAdditionalProperties | null;
    readonly "anyOf"?: ReadonlyArray<Subschema> | null;
    readonly "const"?: SettingValue | null;
    readonly "description"?: string | null;
    readonly "enum"?: ReadonlyArray<SettingValue> | null;
    readonly "items"?: Subschema | null;
    readonly "oneOf"?: ReadonlyArray<Subschema> | null;
    readonly "properties"?: Readonly<Record<string, Subschema>> | null;
    readonly "required": ReadonlyArray<string>;
    readonly "type"?: JsonType | null;
}

export type MessageAdditionalProperties = boolean | Subschema;

export type MessageBinding = MessageBindingStored | MessageBindingForwarded;

export interface MessageBindingForwarded {
    readonly "forwarded": string;
    readonly "name": string;
    readonly "native": string;
}

export interface MessageBindingStored {
    readonly "name": string;
    readonly "native": string;
    readonly "stored": MessageBindingStoredStored;
}

export interface MessageBindingStoredStored {
    readonly "partition": number | null;
    readonly "retention": string;
    readonly "senders": Readonly<Record<string, DirectSender>>;
    readonly "size": string | null;
}

export interface MetricsCollection {
    readonly "environment": string;
    readonly "machines": Readonly<Record<string, MachineSample>>;
    readonly "namespace": string;
    readonly "prometheus": ReadonlyArray<MachineSampleHostReading>;
}

export interface MetricsInput {
    readonly "environment"?: string;
    readonly "history"?: string | null;
    readonly "otlp"?: boolean;
    readonly "retain"?: boolean;
}

export type MissedTimes = "newest" | "all" | "skip";

export interface MissingImport {
    readonly "contract": string;
    readonly "reason": Absence;
}

export interface Monitoring {
    readonly "disabled": ReadonlyArray<DefaultAlert>;
    readonly "heartbeat"?: Heartbeat | null;
    readonly "on"?: string | null;
    readonly "probeFrom"?: string | null;
    readonly "rehearsals"?: Rehearsals | null;
    readonly "retain"?: string | null;
}

export interface MountPoint {
    readonly "path": string;
    readonly "replica": Replica;
}

export interface Nat {
    readonly "addresses": ReadonlyArray<string>;
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "existing"?: string | null;
    readonly "mark"?: string | null;
    readonly "protect"?: boolean;
    readonly "size"?: number | bigint | null;
    readonly "uplink"?: IpNet | null;
}

export interface NatGateway {
    readonly "addresses": ReadonlyArray<string>;
    readonly "placements": ReadonlyArray<Placement>;
    readonly "size": number | bigint | null;
    readonly "state": State;
    readonly "timeouts": TimeoutSeconds;
}

export interface NativeScope {
    readonly "location": Location;
    readonly "provider": string;
}

export interface Network {
    readonly "changes": ReadonlyArray<readonly [ResourceKey, Action]>;
    readonly "internetAccess"?: InternetAccess | null;
    readonly "observed": ReadonlyArray<readonly [ResourceKey, NetworkObservedItem2Observation]>;
}

export interface NetworkInterface {
    readonly "id": string;
    readonly "primary": boolean;
}

export interface NetworkObservedItem2Observation {
    readonly "failure"?: string | null;
    readonly "identity": Identity;
    readonly "location": Location;
    readonly "name"?: string | null;
    readonly "observed": NetworkObservedItem2ObservationObservedResource;
    readonly "owner"?: Owner | null;
    readonly "ready": boolean;
    readonly "revision"?: string | null;
}

export type NetworkObservedItem2ObservationObservedResource = NetworkObservedItem2ObservationObservedResourceNetwork | NetworkObservedItem2ObservationObservedResourceSubnet | NetworkObservedItem2ObservationObservedResourceFirewall | NetworkObservedItem2ObservationObservedResourceNatGateway | NetworkObservedItem2ObservationObservedResourcePeering | NetworkObservedItem2ObservationObservedResourceIpForwarding | NetworkObservedItem2ObservationObservedResourceRouteTable;

export interface NetworkObservedItem2ObservationObservedResourceFirewall {
    readonly "firewall": Firewall;
}

export interface NetworkObservedItem2ObservationObservedResourceIpForwarding {
    readonly "ipForwarding": IpForwarding;
}

export interface NetworkObservedItem2ObservationObservedResourceNatGateway {
    readonly "natGateway": NatGateway;
}

export interface NetworkObservedItem2ObservationObservedResourceNetwork {
    readonly "network": NetworkObservedItem2ObservationObservedResourceNetworkNetwork;
}

export interface NetworkObservedItem2ObservationObservedResourceNetworkNetwork {
    readonly "account": string | null;
    readonly "default": boolean;
    readonly "prefixes": ReadonlyArray<IpNet>;
    readonly "region": string | null;
}

export interface NetworkObservedItem2ObservationObservedResourcePeering {
    readonly "peering": Peering;
}

export interface NetworkObservedItem2ObservationObservedResourceRouteTable {
    readonly "routeTable": RouteTable;
}

export interface NetworkObservedItem2ObservationObservedResourceSubnet {
    readonly "subnet": Subnet;
}

export type NetworkProvider = NetworkProviderAwsVpc | NetworkProviderAzureVirtualNetwork | NetworkProviderDigitaloceanVpc | NetworkProviderGoogleVpc;

export interface NetworkProviderAwsVpc {
    readonly "aws.vpc": NetworkProviderAwsVpcAwsVpc;
}

export interface NetworkProviderAwsVpcAwsVpc {
    readonly "credential"?: string | null;
    readonly "region": string;
}

export interface NetworkProviderAzureVirtualNetwork {
    readonly "azure.virtualNetwork": NetworkProviderAzureVirtualNetworkAzureVirtualNetwork;
}

export interface NetworkProviderAzureVirtualNetworkAzureVirtualNetwork {
    readonly "credential"?: string | null;
    readonly "region": string;
    readonly "resourceGroup": string;
    readonly "subscription": string;
}

export interface NetworkProviderDigitaloceanVpc {
    readonly "digitalocean.vpc": NetworkProviderDigitaloceanVpcDigitaloceanVpc;
}

export interface NetworkProviderDigitaloceanVpcDigitaloceanVpc {
    readonly "credential"?: string | null;
    readonly "region": string;
}

export interface NetworkProviderGoogleVpc {
    readonly "google.vpc": NetworkProviderGoogleVpcGoogleVpc;
}

export interface NetworkProviderGoogleVpcGoogleVpc {
    readonly "credential"?: string | null;
    readonly "project": string;
}

export interface NetworkRemoval {
    readonly "before": ReadonlyArray<string>;
}

export type NextHop = NextHopAddress | NextHopInterface | NextHopInternetGateway | NextHopMachine | NextHopNatGateway | NextHopPeering;

export interface NextHopAddress {
    readonly "address": string;
}

export interface NextHopInterface {
    readonly "interface": string;
}

export interface NextHopInternetGateway {
    readonly "internetGateway": string;
}

export interface NextHopMachine {
    readonly "machine": string;
}

export interface NextHopNatGateway {
    readonly "natGateway": string;
}

export interface NextHopPeering {
    readonly "peering": string;
}

export interface NodePackage {
    readonly "build"?: ReadonlyArray<string> | null;
    readonly "cache": ReadonlyArray<string>;
    readonly "env": Readonly<Record<string, Expression>>;
    readonly "images"?: BuildImages | null;
    readonly "includeWorkspaceRoot": boolean;
    readonly "packages"?: SystemPackages | null;
    readonly "path": string;
    readonly "secrets": Readonly<Record<string, Expression>>;
}

export interface ObjectDifference {
    readonly "archive": JsonValue;
    readonly "current": JsonValue;
    readonly "object": string;
}

export type ObjectProperty = "contentType" | "contentEncoding" | "contentDisposition" | "contentLanguage" | "cacheControl" | "expires" | "websiteRedirect" | "userMetadata" | "tags" | "versionId" | "lastModified" | "retention" | "legalHold" | "eventHold";

export interface ObjectReference {
    readonly "account"?: string | null;
    readonly "identity": Identity;
    readonly "owner"?: string | null;
    readonly "scope"?: NativeScope | null;
}

export interface ObjectStorage {
    readonly "credential"?: string | null;
    readonly "region": string;
}

export interface Objective {
    readonly "alerts": ReadonlyArray<BurnRate>;
    readonly "endpoint": string;
    readonly "every": string;
    readonly "name": string;
    readonly "on"?: string | null;
    readonly "target": number;
    readonly "timeout"?: string | null;
    readonly "window": string;
}

export interface ObjectiveReport {
    readonly "alerts": ReadonlyArray<BurnRateState>;
    readonly "availability": number | null;
    readonly "budget_consumed": number;
    readonly "measured": BurnRateStateLongAvailability;
    readonly "objective": ServiceLevelObjective;
    readonly "outages": ReadonlyArray<Outage>;
    readonly "probe": ProbeIdentity;
    readonly "state": AlertState;
    readonly "through": string;
}

export interface Observation {
    readonly "failure"?: string | null;
    readonly "identity": Identity;
    readonly "location": Location;
    readonly "name"?: string | null;
    readonly "observed": AssetDetails;
    readonly "owner"?: Owner | null;
    readonly "ready": boolean;
    readonly "revision"?: string | null;
}

export interface ObservationStore {
    readonly "endpoint": string;
    readonly "listen": string;
    readonly "on": string;
}

export interface ObservedContainer {
    readonly "exitCode": number | bigint | null;
    readonly "health": string | null;
    readonly "ports": Readonly<Record<string, ReadonlyArray<string>>>;
    readonly "status": string | null;
}

export interface Occurrence {
    readonly "acknowledged": string | null;
    readonly "alert": AlertIdentity;
    readonly "evidence": JsonValue;
    readonly "occurrence": string;
    readonly "opened": string;
    readonly "severity": Severity;
    readonly "state": AlertState;
    readonly "through": string;
}

export interface Offer {
    readonly "engine": OfferEngine;
    readonly "extensions"?: ReadonlyArray<string> | null;
    readonly "highAvailability": boolean | null;
    readonly "memoryBytes": number | bigint | null;
    readonly "notes"?: ReadonlyArray<string>;
    readonly "priceWarnings"?: ReadonlyArray<string>;
    readonly "prices": ReadonlyArray<OfferPricesPrice>;
    readonly "replicas": boolean | null;
    readonly "restrictions"?: ReadonlyArray<Restriction>;
    readonly "storage": ReadonlyArray<string>;
    readonly "vcpus": number | null;
    readonly "versions": ReadonlyArray<string> | null;
    readonly "zones": ReadonlyArray<string>;
}

export type OfferEngine = "postgres" | "valkey";

export interface OfferPricesPrice {
    readonly "amount": string;
    readonly "charge": OfferPricesPriceCharge;
    readonly "count": number;
    readonly "currency": string;
    readonly "firstAmount": string | null;
    readonly "measure": Measure;
    readonly "period": Period;
    readonly "product": string;
}

export type OfferPricesPriceCharge = "usage" | "cap" | "prepaid";

export interface Offering {
    readonly "architectures"?: ReadonlyArray<string>;
    readonly "freeTierEligible"?: boolean | null;
    readonly "gpus"?: number | null;
    readonly "hardwareWarning"?: string | null;
    readonly "hostResources"?: HostResources | null;
    readonly "locations": ReadonlyArray<OfferingLocationsLocation>;
    readonly "memoryBytes"?: number | bigint | null;
    readonly "name": string;
    readonly "notes"?: ReadonlyArray<string>;
    readonly "priceWarnings"?: ReadonlyArray<string>;
    readonly "prices": ReadonlyArray<OfferPricesPrice>;
    readonly "provider": Provider;
    readonly "quotas"?: ReadonlyArray<Quota>;
    readonly "reservations"?: ReadonlyArray<Reservation>;
    readonly "storage": Storage | null;
    readonly "vcpus"?: number | null;
}

export type OfferingLocationsLocation = OfferingLocationsLocationRegion | OfferingLocationsLocationZone | OfferingLocationsLocationDataCenter | OfferingLocationsLocationProject;

export interface OfferingLocationsLocationDataCenter {
    readonly "availability": Availability;
    readonly "country": string | null;
    readonly "id": string;
    readonly "kind": "data-center";
}

export interface OfferingLocationsLocationProject {
    readonly "availability": Availability;
    readonly "id": string;
    readonly "kind": "project";
}

export interface OfferingLocationsLocationRegion {
    readonly "availability": Availability;
    readonly "id": string;
    readonly "kind": "region";
}

export interface OfferingLocationsLocationZone {
    readonly "availability": Availability;
    readonly "id": string;
    readonly "kind": "zone";
    readonly "region": string | null;
}

export type Omitted = OmittedRecords | OmittedBefore;

export interface OmittedBefore {
    readonly "kind": "before";
    readonly "value": number | bigint;
}

export interface OmittedRecords {
    readonly "kind": "records";
    readonly "value": number | bigint;
}

export type OnChange = "restart" | "reload" | "none";

export type OperationResult<T> = OperationResultCompleted<T> | OperationResultFailed<T>;

export interface OperationResultCompleted<T> {
    readonly "result": T;
    readonly "status": "completed";
}

export interface OperationResultFailed<T> {
    readonly "failure": Failure<T>;
    readonly "status": "failed";
}

export interface Order {
    readonly "capacity": Capacity;
    readonly "network": OrderNetwork | null;
    readonly "offering": HostedService;
    readonly "point": Point;
    readonly "region": string | null;
    readonly "source": ObjectReference;
    readonly "sources": ReadonlyArray<Source> | null;
}

export interface OrderNetwork {
    readonly "dnsZone"?: string | null;
    readonly "id": string;
    readonly "public"?: boolean;
}

export interface Origin {
    readonly "adopt"?: string | null;
    readonly "existing"?: string | null;
    readonly "mark"?: string | null;
}

export interface Original {
    readonly "connected": ReadonlyArray<Connection>;
    readonly "first": string;
    readonly "last": string;
    readonly "waited": string;
}

export type OsString = OsStringUnix | OsStringWindows;

export interface OsStringUnix {
    readonly "Unix": ReadonlyArray<number>;
}

export interface OsStringWindows {
    readonly "Windows": ReadonlyArray<number>;
}

export interface Otlp {
    readonly "endpoint": string;
    readonly "protocol"?: OtlpProtocol | null;
}

export type OtlpProtocol = "grpc" | "http/protobuf" | "http/json";

export interface Outage {
    readonly "began": string;
    readonly "causes": ReadonlyArray<string>;
    readonly "measured": BurnRateStateLongAvailability;
    readonly "recovered": string | null;
}

export interface OutboxStatistics {
    readonly "conflicts": number | bigint;
    readonly "oldest_pending": string | null;
    readonly "pending": number | bigint;
    readonly "queue": string;
}

export interface Outcome {
    readonly "settlement": Settlement;
    readonly "target": Target;
}

export interface OutdatedIndexes {
    readonly "indexes": ReadonlyArray<ExtensionIndex>;
    readonly "uncovered": ReadonlyArray<string>;
}

export type Output = OutputPublic | OutputSecret;

export interface OutputPublic {
    readonly "schema": string;
    readonly "visibility": "public";
}

export interface OutputSecret {
    readonly "visibility": "secret";
}

export interface Outputs {
    readonly "secrets": Readonly<Record<string, string>>;
    readonly "values": Readonly<Record<string, JsonValue>>;
}

export interface Outstanding {
    readonly "attempt": Attempt;
    readonly "command": PackageCommand;
    readonly "invocation": string;
}

export type Overlap = "skip" | "queue" | "allow";

export interface Override {
    readonly "app": string;
    readonly "resources": Readonly<Record<string, Binding>>;
    readonly "settings": Readonly<Record<string, Expression>>;
}

export type Owner = string;

export interface Ownership {
    readonly "category": ServiceKind;
    readonly "declared": string | null;
    readonly "engine": ServiceEngine;
    readonly "shares": Readonly<Record<string, string>>;
}

export interface Package {
    readonly "build"?: ReadonlyArray<string> | null;
    readonly "cache": ReadonlyArray<string>;
    readonly "env": Readonly<Record<string, Expression>>;
    readonly "images"?: BuildImages | null;
    readonly "packages"?: SystemPackages | null;
    readonly "path": string;
    readonly "secrets": Readonly<Record<string, Expression>>;
}

export type PackageCommand = "refresh" | "security" | "docker";

export interface PageOfErrorGroup {
    readonly "after": number | bigint;
    readonly "omitted"?: Omitted | null;
    readonly "records": ReadonlyArray<ErrorGroup>;
    readonly "since": string;
    readonly "until": string;
}

export interface PageOfRouteStatistics {
    readonly "after": number | bigint;
    readonly "omitted"?: Omitted | null;
    readonly "records": ReadonlyArray<RouteStatistics>;
    readonly "since": string;
    readonly "until": string;
}

export interface PageOfStoredBatch {
    readonly "after": number | bigint;
    readonly "omitted"?: Omitted | null;
    readonly "records": ReadonlyArray<StoredBatch>;
    readonly "since": string;
    readonly "until": string;
}

export interface PageOfStoredSeries {
    readonly "after": number | bigint;
    readonly "omitted"?: Omitted | null;
    readonly "records": ReadonlyArray<StoredSeries>;
    readonly "since": string;
    readonly "until": string;
}

export interface PageOfTrace {
    readonly "after": number | bigint;
    readonly "omitted"?: Omitted | null;
    readonly "records": ReadonlyArray<Trace>;
    readonly "since": string;
    readonly "until": string;
}

export type Part = PartName | PartSubnet | PartNatGateway | PartPeering | PartIpForwarding | PartRouteTable;

export interface PartIpForwarding {
    readonly "ipForwarding": string;
}

export type PartName = "network" | "firewall" | "ingress";

export interface PartNatGateway {
    readonly "natGateway": IpNet;
}

export interface PartPeering {
    readonly "peering": string;
}

export interface PartRouteTable {
    readonly "routeTable": IpNet;
}

export interface PartSubnet {
    readonly "subnet": IpNet;
}

export type Partition = PartitionEnvironment | PartitionPreview | PartitionPreviewIndex;

export interface PartitionEnvironment {
    readonly "kind": "environment";
    readonly "name": string;
}

export interface PartitionPreview {
    readonly "kind": "preview";
    readonly "name": string;
}

export interface PartitionPreviewIndex {
    readonly "kind": "previewIndex";
}

export type Passed = PassedName | PassedRefused | PassedFewer | PassedCosts | PassedIncomparable;

export interface PassedCosts {
    readonly "costs": Price;
}

export interface PassedFewer {
    readonly "fewer": PassedFewerFewer;
}

export interface PassedFewerFewer {
    readonly "goal": Goal;
    readonly "held": number | bigint;
    readonly "kept": number | bigint;
}

export interface PassedIncomparable {
    readonly "incomparable": PassedIncomparableIncomparable;
}

export interface PassedIncomparableIncomparable {
    readonly "machine": string;
    readonly "price": Price | null;
}

export type PassedName = "equal" | "better";

export interface PassedRefused {
    readonly "refused": string;
}

export type PathKind = PathKindPeering | PathKindGateway | PathKindOverlay;

export interface PathKindGateway {
    readonly "machine": string;
    readonly "type": "gateway";
}

export interface PathKindOverlay {
    readonly "type": "overlay";
}

export interface PathKindPeering {
    readonly "destinationNetwork": string;
    readonly "type": "peering";
}

export interface Peer {
    readonly "addresses": ReadonlyArray<string>;
    readonly "approved": boolean;
    readonly "connected": boolean | null;
    readonly "expires": string | null;
    readonly "groups": ReadonlyArray<string>;
    readonly "routes": Routes | null;
}

export interface Peering {
    readonly "network": string;
    readonly "remote": string;
    readonly "state": State;
}

export interface PendingEffect {
    readonly "key": string;
    readonly "name": string;
    readonly "parent": string | null;
    readonly "receipt": string | null;
}

export type Period = "second" | "hour" | "day" | "week" | "month" | "year" | "none";

export type Phase = PhasePreparing | PhaseStarted | PhaseWaiting | PhaseSubmitted | PhaseCompleted | PhaseFailed | PhaseWithheld;

export interface PhaseCompleted {
    readonly "status": "completed";
}

export interface PhaseFailed {
    readonly "failure": Failure<null>;
    readonly "status": "failed";
}

export interface PhasePreparing {
    readonly "status": "preparing";
}

export interface PhaseStarted {
    readonly "request": string;
    readonly "resumed": boolean;
    readonly "status": "started";
}

export interface PhaseSubmitted {
    readonly "object": string | null;
    readonly "status": "submitted";
}

export interface PhaseWaiting {
    readonly "needs": Readonly<Record<string, Wait>>;
    readonly "retryIn": Duration | null;
    readonly "status": "waiting";
}

export interface PhaseWithheld {
    readonly "needs": Readonly<Record<string, Wait>>;
    readonly "status": "withheld";
}

export interface Place {
    readonly "cpus"?: number | null;
    readonly "gpus"?: number | null;
    readonly "memory"?: string | null;
    readonly "on"?: PlaceOn | null;
    readonly "replicas": Replicas;
    readonly "workload": PlaceWorkload;
}

export type PlaceOn = string | ReadonlyArray<string>;

export type PlaceWorkload = string;

export interface Placement {
    readonly "defaultGateway": boolean;
    readonly "network": string;
    readonly "subnet": string | null;
}

export type Plan = PlanLocal | PlanNamed;

export interface PlanInput {
    readonly "apps"?: ReadonlyArray<string>;
    readonly "environment"?: string;
    readonly "out"?: string | null;
}

export interface PlanLocal {
    readonly "applications": Readonly<Record<string, Application>>;
    readonly "awaitingRestore"?: Readonly<Record<string, Readonly<Record<string, Wait>>>>;
    readonly "backend": string;
    readonly "changes": ReadonlyArray<Change> | null;
    readonly "containers": ReadonlyArray<Container>;
    readonly "daemons": ReadonlyArray<Daemon>;
    readonly "drift"?: Report | null;
    readonly "environment": string;
    readonly "exec": Readonly<Record<string, ReadonlyArray<string>>>;
    readonly "failures"?: ReadonlyArray<string>;
    readonly "imports"?: Readonly<Record<string, ImportReport>>;
    readonly "inputs"?: Readonly<Record<string, Inputs>>;
    readonly "instances": Readonly<Record<string, Service>>;
    readonly "observed": Readonly<Record<string, ObservedContainer>> | null;
    readonly "scope": "local";
    readonly "volumes"?: ReadonlyArray<Volume>;
}

export interface PlanNamed {
    readonly "applications": Readonly<Record<string, Application>>;
    readonly "assets"?: ReadonlyArray<readonly [string, Observation | null]>;
    readonly "awaitingRestore"?: Readonly<Record<string, Readonly<Record<string, Wait>>>>;
    readonly "backend": string;
    readonly "backup"?: Backups;
    readonly "backupCoverage"?: Coverage;
    readonly "basis": string | null;
    readonly "buckets": ReadonlyArray<BucketEvidence>;
    readonly "changes": ReadonlyArray<Change> | null;
    readonly "choices"?: Readonly<Record<string, Choice>>;
    readonly "connectivity"?: Readonly<Record<string, Network>>;
    readonly "containers": ReadonlyArray<Container>;
    readonly "copies"?: Readonly<Record<string, CopiedResource>>;
    readonly "daemons": ReadonlyArray<Daemon>;
    readonly "databases": Readonly<Record<string, Offer>>;
    readonly "declaredNetworks": ReadonlyArray<Vpc>;
    readonly "disks"?: Readonly<Record<string, Estimate>>;
    readonly "drift"?: Report | null;
    readonly "environment": string;
    readonly "exposure"?: Exposure | null;
    readonly "failures": ReadonlyArray<string>;
    readonly "holdings"?: ReadonlyArray<Holdings>;
    readonly "images": ReadonlyArray<string>;
    readonly "imports"?: Readonly<Record<string, ImportReport>>;
    readonly "ingress": Ingress | null;
    readonly "inputs"?: Readonly<Record<string, Inputs>>;
    readonly "instances": Readonly<Record<string, Service>>;
    readonly "machines": Readonly<Record<string, PlanNamedMachinesMachine>>;
    readonly "managed"?: Readonly<Record<string, PlanNamedManagedChange>>;
    readonly "missing": ReadonlyArray<string>;
    readonly "notes"?: ReadonlyArray<string>;
    readonly "overlay": string | null;
    readonly "peers": ReadonlyArray<PlanNamedPeersObservation>;
    readonly "platforms": Readonly<Record<string, ReadonlyArray<string>>>;
    readonly "privatePaths": Readonly<Record<string, Readonly<Record<string, ReadonlyArray<PrivatePath>>>>>;
    readonly "quotas"?: Readonly<Record<string, ReadonlyArray<Quota>>>;
    readonly "renamed"?: Readonly<Record<string, string>>;
    readonly "routes": ReadonlyArray<Addressed>;
    readonly "schemas"?: ReadonlyArray<Schema>;
    readonly "scope": "named";
    readonly "selection"?: Readonly<Record<string, Member>>;
    readonly "undeclared"?: Readonly<Record<string, Stays>>;
    readonly "unoffered"?: Readonly<Record<string, string>>;
    readonly "unscheduled"?: string | null;
    readonly "volumes"?: ReadonlyArray<Volume>;
    readonly "zones": ReadonlyArray<PlanNamedZonesObservation>;
}

export interface PlanNamedMachinesMachine {
    readonly "boot_price"?: Estimate | null;
    readonly "capacity": string;
    readonly "catalog_error"?: string | null;
    readonly "host"?: PlanNamedMachinesMachineHostObservation | null;
    readonly "observed": Offering | null;
    readonly "provision"?: Provision | null;
    readonly "requested": Demand;
    readonly "server"?: PlanNamedMachinesMachineServerObservation | null;
    readonly "services"?: Readonly<Record<string, PlanNamedMachinesMachineServicesService>>;
}

export interface PlanNamedMachinesMachineHostObservation {
    readonly "accelerators"?: ReadingOfAccelerators | null;
    readonly "activity": PlanNamedMachinesMachineHostObservationActivity;
    readonly "architecture": string;
    readonly "bootId": ReadingOfUuid;
    readonly "bootstrap"?: boolean;
    readonly "connectivity": ReadingOfArrayOfInterface;
    readonly "cpus": ReadingOfNonZeroU32;
    readonly "distribution": ReadingOfDistribution;
    readonly "docker": ReadingOfDocker;
    readonly "kernel": string;
    readonly "load": ReadingOfArraySize3OfFloat;
    readonly "memory": ReadingOfMemory;
    readonly "operatingSystem": string;
    readonly "pressure": PlanNamedMachinesMachineHostObservationPressure;
}

export interface PlanNamedMachinesMachineHostObservationActivity {
    readonly "cpuSeconds": ReadingOfMapOfDouble;
    readonly "disks": ReadingOfMapOfDiskActivity;
    readonly "filesystems": ReadingOfArrayOfFilesystem;
    readonly "interfaces": ReadingOfMapOfInterfaceActivity;
    readonly "uptimeSeconds": ReadingOfDouble;
}

export interface PlanNamedMachinesMachineHostObservationPressure {
    readonly "cpu"?: ReadingOfPressure;
    readonly "io"?: ReadingOfPressure;
    readonly "memory"?: ReadingOfPressure;
}

export interface PlanNamedMachinesMachineServerObservation {
    readonly "failure"?: string | null;
    readonly "identity": Identity;
    readonly "location": Location;
    readonly "name"?: string | null;
    readonly "observed": Machine;
    readonly "owner"?: Owner | null;
    readonly "ready": boolean;
    readonly "revision"?: string | null;
}

export interface PlanNamedMachinesMachineServicesService {
    readonly "created"?: string | null;
    readonly "extensions"?: Readonly<Record<string, ReadonlyArray<ExtensionChange>>> | null;
    readonly "image": string;
    readonly "outdatedCollations"?: Readonly<Record<string, string>>;
    readonly "outdatedIndexes"?: Readonly<Record<string, OutdatedIndexes>>;
    readonly "parameters"?: SettingChanges | null;
    readonly "pull"?: boolean | null;
    readonly "runningImage"?: string | null;
    readonly "volume"?: string | null;
}

export interface PlanNamedManagedChange {
    readonly "action": Action;
    readonly "admission": PlanNamedManagedChangeAdmission | null;
    readonly "configuration": Configuration;
    readonly "held": ObjectReference | null;
    readonly "observed": PlanNamedManagedChangeObservedObservation | null;
}

export interface PlanNamedManagedChangeAdmission {
    readonly "awaited": ReadonlyArray<string>;
    readonly "sources": ReadonlyArray<Source>;
}

export interface PlanNamedManagedChangeObservedObservation {
    readonly "failure"?: string | null;
    readonly "identity": Identity;
    readonly "location": Location;
    readonly "name"?: string | null;
    readonly "observed": Server;
    readonly "owner"?: Owner | null;
    readonly "ready": boolean;
    readonly "revision"?: string | null;
}

export interface PlanNamedPeersObservation {
    readonly "failure"?: string | null;
    readonly "identity": Identity;
    readonly "location": Location;
    readonly "name"?: string | null;
    readonly "observed": Peer;
    readonly "owner"?: Owner | null;
    readonly "ready": boolean;
    readonly "revision"?: string | null;
}

export interface PlanNamedZonesObservation {
    readonly "failure"?: string | null;
    readonly "identity": Identity;
    readonly "location": Location;
    readonly "name"?: string | null;
    readonly "observed": Zone;
    readonly "owner"?: Owner | null;
    readonly "ready": boolean;
    readonly "revision"?: string | null;
}

export type Point = PointLatest | PointBackup | PointTime;

export interface PointBackup {
    readonly "backup": string;
}

export type PointLatest = "latest";

export interface PointTime {
    readonly "time": string;
}

export interface Pool {
    readonly "active_clients": number | bigint;
    readonly "active_servers": number | bigint;
    readonly "database": string;
    readonly "idle_servers": number | bigint;
    readonly "mode": string | null;
    readonly "oldest_wait": Duration;
    readonly "starting_servers": number | bigint;
    readonly "user": string;
    readonly "waiting_clients": number | bigint;
}

export interface PoolerSample {
    readonly "pools": ReadonlyArray<Pool>;
    readonly "time": string;
}

export interface Ports {
    readonly "first": number;
    readonly "last": number;
}

export interface Position {
    readonly "file": string;
    readonly "line": number;
}

export interface Postgres {
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "copies"?: PostgresCopies | null;
    readonly "extensions": ReadonlyArray<Extension>;
    readonly "limits": PostgresLimits;
    readonly "protect"?: boolean;
    readonly "queries"?: string | null;
    readonly "settings": Readonly<Record<string, SettingValue>>;
    readonly "structure"?: PostgresStructure | null;
}

export interface PostgresCopies {
    readonly "omit": ReadonlyArray<string>;
    readonly "sanitize"?: string | null;
}

export interface PostgresLimits {
    readonly "reservedConnections": number;
    readonly "tempFilePercent"?: number | null;
}

export interface PostgresStore {
    readonly "credential"?: string | null;
    readonly "url": string;
}

export type PostgresStructure = string | Structure;

export type PowerState = "starting" | "running" | "stopping" | "halted" | "stopped" | "suspended" | "deleting" | "deleted" | "unknown";

export interface PreparedTransaction {
    readonly "database": string;
    readonly "name": string;
    readonly "transaction": number;
}

export interface Pressure {
    readonly "full"?: Readonly<Record<string, number>> | null;
    readonly "some": Readonly<Record<string, number>>;
}

export interface PreviewListInput {
    readonly "environment": string;
}

export interface PreviewRemoveInput {
    readonly "environment": string;
    readonly "preview": string;
}

export interface PreviewRemoveRemoved {
    readonly "environment": string;
    readonly "found": boolean;
    readonly "outcomes": ReadonlyArray<Outcome>;
    readonly "pending": boolean;
    readonly "preview": string;
}

export interface Price {
    readonly "currency": string;
    readonly "perSecond": string;
}

export interface PrivatePath {
    readonly "destination": string;
    readonly "kind"?: PathKind | null;
    readonly "network"?: string | null;
    readonly "observed"?: string | null;
    readonly "source": string;
}

export interface ProbeArguments {
    readonly "environment": string;
    readonly "every"?: string;
    readonly "location": string;
    readonly "name": string;
    readonly "namespace": string;
}

export interface ProbeIdentity {
    readonly "environment": string;
    readonly "location": string;
    readonly "name": string;
    readonly "namespace": string;
}

export interface Process {
    readonly "cpus": number | null;
    readonly "entry": ReadonlyArray<string> | null;
    readonly "gpus": number | null;
    readonly "keep": Lifecycle;
    readonly "memory": string | null;
    readonly "mounts"?: Readonly<Record<string, string>>;
    readonly "on": Readonly<Record<string, number | bigint>>;
    readonly "port": number | null;
    readonly "process": string;
    readonly "published": number | null;
    readonly "run": ProcessRun;
    readonly "timeout"?: string | null;
    readonly "unavailable": string | null;
}

export type ProcessRun = ProcessRunName | ProcessRunSeed | ProcessRunSchedule;

export type ProcessRunName = "continuous" | "release" | "manual";

export interface ProcessRunSchedule {
    readonly "schedule": Schedule;
}

export interface ProcessRunSeed {
    readonly "seed": string;
}

export type ProcessState = ProcessStateNotLoaded | ProcessStateRunning | ExitStatus;

export type ProcessStateNotLoaded = "not-loaded";

export interface ProcessStateRunning {
    readonly "running": ProcessStateRunningRunning;
}

export interface ProcessStateRunningRunning {
    readonly "pid": number;
}

export interface Program {
    readonly "name": string;
    readonly "pid": number;
}

export interface ProgramFile {
    readonly "change": OnChange;
    readonly "content": Expression;
    readonly "mode"?: string | null;
    readonly "owner"?: string | null;
}

export type Progress = ProgressRun | ProgressRunEvent | ProgressRevision | ProgressChange | ProgressCurrent | ProgressActivity | ProgressOutput | ProgressException | ProgressWritten | ProgressDashboard | ProgressFailed | ProgressSettled | ProgressResend | ProgressBucketRestore;

export interface ProgressActivity {
    readonly "activity": Activity | null;
    readonly "address": string;
    readonly "kind": "activity";
}

export interface ProgressBucketRestore {
    readonly "address": string;
    readonly "conditions": RestoreConditions;
    readonly "kind": "bucketRestore";
}

export interface ProgressChange {
    readonly "address": string;
    readonly "kind": "change";
    readonly "phase": Phase;
}

export interface ProgressCurrent {
    readonly "address": string;
    readonly "current": Current;
    readonly "kind": "current";
}

export interface ProgressDashboard {
    readonly "kind": "dashboard";
    readonly "url": string;
}

export interface ProgressException {
    readonly "address": string;
    readonly "exception": AppException;
    readonly "kind": "exception";
}

export interface ProgressFailed {
    readonly "failure": Failure<null>;
    readonly "kind": "failed";
}

export interface ProgressOutput {
    readonly "address": string;
    readonly "kind": "output";
    readonly "text": string;
}

export interface ProgressResend {
    readonly "delivery": string;
    readonly "kind": "resend";
    readonly "occurrence": string;
    readonly "part": number;
    readonly "receiver": string;
}

export interface ProgressRevision {
    readonly "kind": "revision";
    readonly "revision": string | null;
}

export interface ProgressRun {
    readonly "environment": string;
    readonly "id": string;
    readonly "kind": "run";
}

export interface ProgressRunEvent {
    readonly "address": string;
    readonly "at": string;
    readonly "attempt": number | bigint;
    readonly "environment": string;
    readonly "id": string;
    readonly "kind": "runEvent";
    readonly "phase": Phase;
    readonly "sequence": number | bigint;
}

export interface ProgressSettled {
    readonly "kind": "settled";
}

export interface ProgressWritten {
    readonly "address": string;
    readonly "kind": "written";
    readonly "path": string;
}

export interface ProjectBilling {
    readonly "billingEnabled": boolean;
    readonly "projectId": string;
}

export type Property = "host" | "port" | "user" | "password" | "database" | "url" | "poolUrl" | "endpoint" | "region" | "bucket" | "accessKeyId" | "secretAccessKey" | "forcePathStyle" | "requestChecksumCalculation" | "prefix" | "store" | "name" | "app" | "readUrl" | "tls" | "authority" | "issuer" | "discoveryUrl" | "jwksUrl" | "audience" | "clientId" | "clientSecret" | "callback" | "scopes" | "publicUrl" | "value";

export type Protocol = ProtocolName | ProtocolTcp | ProtocolUdp;

export type ProtocolName = "icmp" | "any";

export interface ProtocolTcp {
    readonly "tcp": Ports;
}

export interface ProtocolUdp {
    readonly "udp": Ports;
}

export type Provider = string;

export interface ProviderImpact {
    readonly "allocation": Allocation | null;
    readonly "id": string;
    readonly "immutable_id": string;
    readonly "provider": Provider;
    readonly "storage": StorageDisposition;
    readonly "volumes": ReadonlyArray<string>;
}

export type ProviderName = "aws" | "azure" | "backblaze" | "cloudflare" | "digitalocean" | "doppler" | "github" | "google" | "hostinger" | "incus" | "netbird" | "open-bao" | "rustfs" | "s3-compatible" | "seaweedfs" | "tailscale";

export type Provision = "allocate" | "initialize" | "adopt" | "resize" | "start";

export interface PruneInput {
    readonly "system"?: boolean;
}

export interface PruneRemoved {
    readonly "checkouts": ReadonlyArray<string>;
    readonly "engines": ReadonlyArray<string>;
    readonly "readings": number | bigint;
}

export interface Pruned {
    readonly "applied": boolean;
    readonly "archives": ReadonlyArray<Expired>;
    readonly "failures": ReadonlyArray<string>;
    readonly "unfinishedBefore": string | null;
    readonly "unread"?: ReadonlyArray<BackupCreateBackupsUnread>;
}

export interface PublicAccess {
    readonly "blockPublicAcls": boolean;
    readonly "blockPublicPolicy": boolean;
    readonly "ignorePublicAcls": boolean;
    readonly "restrictPublicBuckets": boolean;
}

export interface Published {
    readonly "host": string;
    readonly "port": number;
    readonly "url": string | null;
}

export interface PublishedCopy {
    readonly "expires": string | null;
    readonly "resources": Readonly<Record<string, CopiedResource>>;
    readonly "schedules": string | null;
}

export interface PublishedService {
    readonly "endpoint": string;
    readonly "instance": string;
    readonly "port": number;
}

export type Purpose = PurposeRelease | PurposeSeed;

export interface PurposeRelease {
    readonly "release": PurposeReleaseRelease;
}

export interface PurposeReleaseRelease {
    readonly "contents": string;
    readonly "data": string;
}

export interface PurposeSeed {
    readonly "seed": string;
}

export type QueryKind = "batches" | "errors" | "exports" | "routes" | "series" | "services" | "traces";

export type QueryReport = QueryReportBatches | QueryReportErrors | QueryReportExports | QueryReportRoutes | QueryReportSeries | QueryReportServices | QueryReportTraces;

export interface QueryReportBatches {
    readonly "kind": "batches";
    readonly "value": PageOfStoredBatch;
}

export interface QueryReportErrors {
    readonly "kind": "errors";
    readonly "value": PageOfErrorGroup;
}

export interface QueryReportExports {
    readonly "kind": "exports";
    readonly "value": ReadonlyArray<QueueStatus>;
}

export interface QueryReportRoutes {
    readonly "kind": "routes";
    readonly "value": PageOfRouteStatistics;
}

export interface QueryReportSeries {
    readonly "kind": "series";
    readonly "value": PageOfStoredSeries;
}

export interface QueryReportServices {
    readonly "kind": "services";
    readonly "value": PageOfRouteStatistics;
}

export interface QueryReportTraces {
    readonly "kind": "traces";
    readonly "value": PageOfTrace;
}

export interface Queue {
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "database"?: string | null;
    readonly "message"?: Message | null;
    readonly "name"?: string | null;
    readonly "protect"?: boolean;
    readonly "retention": string;
}

export interface QueueCancelInput {
    readonly "address": string;
    readonly "database"?: Database | null;
    readonly "environment"?: string;
    readonly "job": string;
}

export interface QueueConflictsInput {
    readonly "address": string;
    readonly "after"?: string | null;
    readonly "database"?: Database | null;
    readonly "environment"?: string;
    readonly "limit"?: number | null;
}

export interface QueueDeadInput {
    readonly "address": string;
    readonly "after"?: string | null;
    readonly "cause"?: DeadLetterCause | null;
    readonly "database"?: Database | null;
    readonly "environment"?: string;
    readonly "group"?: string | null;
    readonly "key"?: string | null;
    readonly "limit"?: number | null;
}

export interface QueueDiscardInput {
    readonly "address": string;
    readonly "database"?: Database | null;
    readonly "environment"?: string;
    readonly "finished": string;
    readonly "job": string;
}

export interface QueuePauseInput {
    readonly "address": string;
    readonly "database"?: Database | null;
    readonly "environment"?: string;
    readonly "resume"?: boolean;
}

export interface QueueReleaseInput {
    readonly "address": string;
    readonly "database"?: Database | null;
    readonly "environment"?: string;
    readonly "finished": string;
    readonly "job": string;
}

export interface QueueReplayInput {
    readonly "address": string;
    readonly "database"?: Database | null;
    readonly "environment"?: string;
    readonly "finished": string;
    readonly "job": string;
}

export interface QueueReport<T> {
    readonly "address": string;
    readonly "databases": ReadonlyArray<DatabaseReport<T>>;
}

export interface QueueResolveInput {
    readonly "address": string;
    readonly "database"?: Database | null;
    readonly "environment"?: string;
    readonly "message": string;
    readonly "resolution": ConflictResolution;
}

export interface QueueSeekInput {
    readonly "address": string;
    readonly "database"?: Database | null;
    readonly "environment"?: string;
    readonly "group": string;
    readonly "position": string;
}

export type QueueState = QueueStateStatistics | QueueStateJob;

export interface QueueStateJob {
    readonly "kind": "job";
    readonly "value": JobStatus | null;
}

export interface QueueStateStatistics {
    readonly "kind": "statistics";
    readonly "value": Statistics;
}

export interface QueueStatistics {
    readonly "dead": number | bigint;
    readonly "delayed": number | bigint;
    readonly "leased": number | bigint;
    readonly "name": string;
    readonly "oldest_ready": string | null;
    readonly "paused": boolean;
    readonly "ready": number | bigint;
    readonly "retired": boolean;
    readonly "suspended": number | bigint;
}

export interface QueueStatus {
    readonly "attempted": string | null;
    readonly "available": string | null;
    readonly "bytes": number | bigint;
    readonly "destination": string;
    readonly "dropped": number | bigint;
    readonly "failure": string | null;
    readonly "oldest": string | null;
    readonly "pending": number | bigint;
    readonly "refused": number | bigint;
    readonly "signal": TelemetrySignal;
}

export interface QueueStatusInput {
    readonly "address": string;
    readonly "database"?: Database | null;
    readonly "environment"?: string;
    readonly "job"?: string | null;
}

export interface QueueVersionInput {
    readonly "address": string;
    readonly "database"?: Database | null;
    readonly "environment"?: string;
    readonly "group"?: string | null;
    readonly "version": string;
}

export interface Quota {
    readonly "countsReservations": boolean;
    readonly "limit": number | bigint;
    readonly "name": string;
    readonly "observed": string;
    readonly "required": number | bigint;
    readonly "scope": QuotaScope;
    readonly "used": number | bigint;
}

export interface QuotaScope {
    readonly "account": string;
    readonly "provider": Provider;
    readonly "region": string | null;
}

export interface Quote {
    readonly "account": string | null;
    readonly "evidence": ReadingOfListing;
    readonly "product": string;
    readonly "resources": ReadonlyArray<string>;
}

export interface RangeOfString {
    readonly "end": string;
    readonly "start": string;
}

export type Readiness = "notify" | Ready;

export type Reading = ReadingUnknown | ReadingAbsent | ReadingValue;

export interface ReadingAbsent {
    readonly "state": "absent";
}

export type ReadingOfAccelerators = Accelerators | UnavailableReading;

export type ReadingOfArrayOfFilesystem = ReadonlyArray<Filesystem> | UnavailableReading;

export type ReadingOfArrayOfInterface = ReadonlyArray<Interface> | UnavailableReading;

export type ReadingOfArraySize3OfFloat = ReadonlyArray<number> | UnavailableReading;

export type ReadingOfContainerState = ContainerState | UnavailableReading;

export type ReadingOfDistribution = Distribution | UnavailableReading;

export type ReadingOfDocker = Docker | UnavailableReading;

export type ReadingOfDouble = number | UnavailableReading;

export type ReadingOfFilesystem = Filesystem | UnavailableReading;

export type ReadingOfListing = Listing | UnavailableReading;

export type ReadingOfMapOfContainer = Readonly<Record<string, ReadingOfMapOfContainerMeasuredContainer>> | UnavailableReading;

export interface ReadingOfMapOfContainerMeasuredContainer {
    readonly "id": string;
    readonly "process": string | null;
    readonly "release": string | null;
    readonly "running": boolean;
}

export type ReadingOfMapOfDiskActivity = Readonly<Record<string, DiskActivity>> | UnavailableReading;

export type ReadingOfMapOfDouble = Readonly<Record<string, number>> | UnavailableReading;

export type ReadingOfMapOfInterfaceActivity = Readonly<Record<string, InterfaceActivity>> | UnavailableReading;

export type ReadingOfMemory = Memory | UnavailableReading;

export type ReadingOfNonZeroU32 = number | UnavailableReading;

export type ReadingOfNullableMeasurements = Measurements | UnavailableReading | null;

export type ReadingOfPressure = Pressure | UnavailableReading;

export type ReadingOfSetOfString = ReadonlyArray<string> | UnavailableReading;

export type ReadingOfStatement = Statement | UnavailableReading;

export type ReadingOfUsage = Usage | UnavailableReading;

export type ReadingOfUuid = string | UnavailableReading;

export interface ReadingUnknown {
    readonly "state": "unknown";
}

export interface ReadingValue {
    readonly "state": "value";
    readonly "value": JsonValue;
}

export type Ready = ReadyHttp | ReadyTcp | ReadyExec;

export interface ReadyExec {
    readonly "exec": ReadonlyArray<string>;
    readonly "within"?: string;
}

export interface ReadyHttp {
    readonly "http": string;
    readonly "within"?: string;
}

export interface ReadyTcp {
    readonly "tcp": number;
    readonly "within"?: string;
}

export type Reason = ReasonName | ReasonDeclared | ReasonDrifted | ReasonRequired | ReasonAdopted;

export interface ReasonAdopted {
    readonly "adopted": string;
}

export interface ReasonDeclared {
    readonly "declared": ReadonlyArray<string>;
}

export interface ReasonDrifted {
    readonly "drifted": ReadonlyArray<string>;
}

export type ReasonName = "missing" | "unrecorded" | "undeclared" | "unfinished" | "stopped" | "requested" | "standing";

export interface ReasonRequired {
    readonly "required": string;
}

export interface RebindInput {
    readonly "engine": string;
    readonly "folder"?: string | null;
}

export interface Rebound {
    readonly "docker": CheckoutDocker;
    readonly "folder": string;
    readonly "former": string;
}

export interface Rebuilt {
    readonly "databases": Readonly<Record<string, OutdatedIndexes>>;
}

export interface Receive {
    readonly "database"?: string | null;
    readonly "queue": ReceivedQueue;
}

export interface ReceivedQueue {
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "message"?: Message | null;
    readonly "name": string;
    readonly "protect"?: boolean;
    readonly "retention": string;
}

export interface RecordSetFields {
    readonly "name": string;
    readonly "proxied"?: boolean;
    readonly "ttl"?: number | null;
    readonly "type": string;
    readonly "values": ReadonlyArray<string>;
}

export type Refusal = RefusalName | RefusalState | RefusalUnsupported | RefusalInvalid;

export interface RefusalInvalid {
    readonly "invalid": string;
}

export type RefusalName = "absent" | "replaced" | "foreign";

export interface RefusalState {
    readonly "state": string;
}

export interface RefusalUnsupported {
    readonly "unsupported": string;
}

export interface RefusedBatch {
    readonly "reason": string;
    readonly "records": number | bigint;
    readonly "sequence": number | bigint;
    readonly "signal": TelemetrySignal;
}

export type RegistryConnection = "http" | RegistryConnectionAuthority;

export interface RegistryConnectionAuthority {
    readonly "authority": string;
}

export interface Rehearsal {
    readonly "archive"?: string | null;
    readonly "data": Data;
    readonly "machine"?: string | null;
    readonly "restored": Rehearsed;
    readonly "version"?: string | null;
}

export interface Rehearsals {
    readonly "every": string;
    readonly "freshFor": string;
    readonly "on"?: string | null;
    readonly "within"?: string | null;
}

export type Rehearsed = RehearsedPostgres | RehearsedKeyValue | RehearsedFiles;

export interface RehearsedFiles {
    readonly "bytes": number | bigint;
    readonly "kind": "files";
}

export interface RehearsedKeyValue {
    readonly "keys": number | bigint;
    readonly "kind": "keyValue";
    readonly "source": Dataset;
}

export interface RehearsedPostgres {
    readonly "kind": "postgres";
    readonly "restored": VerifiedRestore;
    readonly "source": RehearsedPostgresSourceSnapshot;
}

export interface RehearsedPostgresSourceSnapshot {
    readonly "captured": string;
    readonly "database": string;
    readonly "image": string;
    readonly "settings": Readonly<Record<string, string>>;
    readonly "system": number | bigint;
}

export interface ReindexInput {
    readonly "database"?: Database | null;
    readonly "environment"?: string;
}

export type Relation = "runs" | "needs" | "configures" | "serves" | "uses" | "calls" | "references" | "follows" | "runs-on";

export interface ReleaseResumeInput {
    readonly "environment": string;
}

export type Reload = ReloadSignal | ReloadCommand;

export interface ReloadCommand {
    readonly "command": ReadonlyArray<string>;
}

export interface ReloadSignal {
    readonly "signal": Signal;
}

export type Removal = "stopped" | "running" | "term-end";

export type RemoveReport = RemoveReportReceipt | RemoveReportPlan | RemoveReportArchiveRemoved;

export interface RemoveReportArchiveRemoved {
    readonly "kind": "archiveRemoved";
    readonly "value": Removed;
}

export interface RemoveReportPlan {
    readonly "kind": "plan";
    readonly "value": RemoveReportPlanRemoval;
}

export interface RemoveReportPlanRemoval {
    readonly "archive": string;
    readonly "backend": string;
    readonly "bytes": number | bigint | null;
    readonly "captured": string | null;
    readonly "digest": string | null;
    readonly "environment": string;
    readonly "source": ArchivedSource;
    readonly "store": Store;
    readonly "subject": Subject;
    readonly "version": string | null;
}

export interface RemoveReportReceipt {
    readonly "kind": "receipt";
    readonly "value": RunHandle;
}

export interface Removed {
    readonly "archive": string;
    readonly "source": ArchivedSource;
    readonly "version": string | null;
    readonly "wasAbsent": boolean;
}

export interface RepairReport {
    readonly "environment": string;
    readonly "machine": string | null;
    readonly "pending": DeploymentIdentity | null;
    readonly "resources": Readonly<Record<string, ResultOfNullOrString>>;
    readonly "unrecorded": ReadonlyArray<string>;
}

export interface RepeatInput {
    readonly "environment": string;
    readonly "out"?: string | null;
    readonly "task": string;
}

export type RepeatReport = RepeatReportReceipt | RepeatReportPlan | RepeatReportApplied | RepeatReportPartialPlan;

export interface RepeatReportApplied {
    readonly "kind": "applied";
    readonly "value": Applied;
}

export interface RepeatReportPartialPlan {
    readonly "kind": "partialPlan";
    readonly "value": Plan;
}

export interface RepeatReportPlan {
    readonly "kind": "plan";
    readonly "value": Repetition;
}

export interface RepeatReportReceipt {
    readonly "kind": "receipt";
    readonly "value": RunHandle;
}

export interface Repetition {
    readonly "backend": string;
    readonly "environment": string;
    readonly "last": TaskRun;
    readonly "moves": Readonly<Record<string, string>>;
    readonly "output"?: string | null;
    readonly "request": string;
    readonly "task": string;
}

export type Replay = "queued" | "unavailable" | "key_in_use";

export interface Replica {
    readonly "machine": string | null;
    readonly "number": number | bigint | null;
    readonly "owner": string;
}

export type Replicas = ReplicasEach | number;

export type ReplicasEach = "each";

export interface Report {
    readonly "backend": string;
    readonly "differences": ReadonlyArray<Difference>;
    readonly "environment": string;
    readonly "observedAt": string;
    readonly "release"?: string | null;
    readonly "unread": ReadonlyArray<ReportUnread>;
}

export interface ReportUnread {
    readonly "address"?: string | null;
    readonly "reason": string;
}

export type Request = RequestPostgres | RequestBucket | RequestCache | RequestKv | RequestStream | RequestQueue | RequestReceive | RequestIdentity | RequestProcess;

export interface RequestBucket {
    readonly "bucket": Bucket;
}

export interface RequestCache {
    readonly "cache": ResourceOptions;
}

export interface RequestIdentity {
    readonly "identity": RequestIdentityIdentity;
}

export interface RequestIdentityIdentity {
    readonly "callback"?: string | null;
}

export interface RequestKv {
    readonly "kv": Kv;
}

export interface RequestPostgres {
    readonly "postgres": Postgres;
}

export interface RequestProcess {
    readonly "process": string;
}

export interface RequestQueue {
    readonly "queue": Queue;
}

export interface RequestReceive {
    readonly "receive": Receive;
}

export interface RequestStream {
    readonly "stream": Stream;
}

export interface Reservation {
    readonly "account": string;
    readonly "available": number;
    readonly "id": string;
    readonly "observed": string;
    readonly "zone": string;
}

export interface ReservedAddress {
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "credential"?: string | null;
    readonly "detached": boolean;
    readonly "existing"?: string | null;
    readonly "family": AddressFamily;
    readonly "id": string;
    readonly "interface"?: string | null;
    readonly "mark"?: string | null;
    readonly "on": string;
    readonly "protect"?: boolean;
    readonly "resourceGroup"?: string | null;
}

export type Resource = ResourceService | ResourceProcess | ResourceEndpoint | ResourceGranted | ResourceUnresolved;

export interface ResourceEndpoint {
    readonly "account": string | null;
    readonly "address": string;
    readonly "category": ServiceKind;
    readonly "owner": string;
    readonly "role": string | null;
    readonly "schema": SchemaAuthority;
    readonly "variables": ReadonlyArray<string>;
}

export interface ResourceGranted {
    readonly "address": string;
    readonly "category": ServiceKind;
    readonly "contract": string;
    readonly "role": string | null;
    readonly "variables": ReadonlyArray<string>;
}

export interface ResourceKey {
    readonly "network": string;
    readonly "part": Part;
}

export type ResourceKind = "postgres" | "bucket" | "cache" | "kv" | "stream" | "identity";

export interface ResourceOptions {
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "protect"?: boolean;
}

export interface ResourceProcess {
    readonly "address": string;
    readonly "category": ServiceKind;
    readonly "process": string;
    readonly "role": string | null;
    readonly "variables": ReadonlyArray<string>;
}

export interface ResourceService {
    readonly "address": string;
    readonly "category": ServiceKind;
    readonly "instance": string;
    readonly "owner": string;
    readonly "role": string | null;
    readonly "variables": ReadonlyArray<string>;
}

export interface ResourceUnresolved {
    readonly "address": string;
    readonly "category": ServiceKind;
    readonly "role": string | null;
    readonly "unresolved": string;
    readonly "variables": ReadonlyArray<string>;
}

export type Restart = "never" | "on-failure" | "always";

export interface Restorable {
    readonly "backups": ReadonlyArray<Backup>;
    readonly "instance": string;
    readonly "provider": Provider;
    readonly "server": string;
}

export interface Restoration {
    readonly "backend": string;
    readonly "entries": ReadonlyArray<Entry>;
    readonly "environment": string;
    readonly "id": string;
    readonly "keepUntil": string;
    readonly "scope": RestoreScope;
    readonly "store": Store;
}

export interface RestoreConditions {
    readonly "add": Enforcement | null;
    readonly "etagOmissions": ReadonlyArray<ObjectProperty>;
    readonly "provider": Provider;
    readonly "remove": Enforcement | null;
    readonly "replace": Enforcement | null;
}

export type RestoreReport = RestoreReportReceipt | RestoreReportPlan | RestoreReportDataRestored | RestoreReportHostedPlan | RestoreReportRestored | RestoreReportHostedBackups;

export interface RestoreReportDataRestored {
    readonly "kind": "dataRestored";
    readonly "value": RestoredData;
}

export interface RestoreReportHostedBackups {
    readonly "kind": "hostedBackups";
    readonly "value": Restorable;
}

export interface RestoreReportHostedPlan {
    readonly "kind": "hostedPlan";
    readonly "value": RestoreReportHostedPlanRestoration;
}

export interface RestoreReportHostedPlanRestoration {
    readonly "address": string;
    readonly "backend": string;
    readonly "databases": ReadonlyArray<string>;
    readonly "environment": string;
    readonly "instance": string;
    readonly "order": Order;
    readonly "provider": Provider;
}

export interface RestoreReportPlan {
    readonly "kind": "plan";
    readonly "value": Restoration;
}

export interface RestoreReportReceipt {
    readonly "kind": "receipt";
    readonly "value": RunHandle;
}

export interface RestoreReportRestored {
    readonly "kind": "restored";
    readonly "value": Restored;
}

export type RestoreScope = "selected" | "databases" | "machineRecovery";

export interface Restored {
    readonly "failures": ReadonlyArray<string>;
    readonly "former": ObjectReference;
    readonly "instance": string;
    readonly "machines": Readonly<Record<string, MachineApplied>>;
    readonly "plan": Plan;
    readonly "release": DeploymentIdentity | null;
    readonly "released": ReadonlyArray<string>;
    readonly "removed": ReadonlyArray<string>;
    readonly "server": ObjectReference;
    readonly "withheld": Readonly<Record<string, Readonly<Record<string, Wait>>>>;
}

export interface RestoredData {
    readonly "applied"?: Applied | null;
    readonly "backend": string;
    readonly "entries": ReadonlyArray<Entry>;
    readonly "environment": string;
    readonly "id": string;
    readonly "keepUntil": string;
    readonly "retained": ReadonlyArray<FormerDatabase>;
    readonly "scope": RestoreScope;
    readonly "store": Store;
    readonly "verified"?: Readonly<Record<string, VerifiedRestore>>;
}

export type Restriction = RestrictionUnversioned | RestrictionUnlisted | RestrictionRestricted;

export interface RestrictionRestricted {
    readonly "restricted": RestrictionRestrictedRestricted;
}

export interface RestrictionRestrictedRestricted {
    readonly "reason": string;
}

export interface RestrictionUnlisted {
    readonly "unlisted": RestrictionUnlistedUnlisted;
}

export interface RestrictionUnlistedUnlisted {
    readonly "major": number;
}

export type RestrictionUnversioned = "unversioned";

export type ResultOfNullOrString = ResultOfNullOrStringOk | ResultOfNullOrStringErr;

export interface ResultOfNullOrStringErr {
    readonly "Err": string;
}

export interface ResultOfNullOrStringOk {
    readonly "Ok": null;
}

export type ResultOfOutputsOrString = ResultOfOutputsOrStringOk | ResultOfOutputsOrStringErr;

export interface ResultOfOutputsOrStringErr {
    readonly "Err": string;
}

export interface ResultOfOutputsOrStringOk {
    readonly "Ok": Outputs;
}

export interface Resumed {
    readonly "environment": string;
    readonly "rollback": string | null;
}

export interface Retained {
    readonly "created": string | null;
    readonly "storage": VolumeStorage;
    readonly "volume": string;
}

export type Retention = RetentionName | RetentionFormer;

export interface RetentionFormer {
    readonly "former": string;
}

export type RetentionName = "source" | "lost";

export interface RetireMachine {
    readonly "capacity": EnvironmentMachinesMachineCapacity;
    readonly "machine": string;
    readonly "providerId": string;
    readonly "storage": StorageDisposition;
}

export interface Retirement {
    readonly "actions": ReadonlyArray<readonly [Target, Effect]>;
    readonly "backend": string;
    readonly "basis": Basis;
    readonly "engines": Readonly<Record<string, string>>;
    readonly "environment": string;
    readonly "graph": ReadonlyArray<Change>;
    readonly "outcomes": ReadonlyArray<Outcome>;
    readonly "selection": Selection;
    readonly "withdrawals": Readonly<Record<string, ReadonlyArray<string>>>;
}

export interface ReviewedRelease {
    readonly "fingerprint": string;
    readonly "scope": ReviewedReleaseScope;
}

export interface ReviewedReleaseScope {
    readonly "read": ReadonlyArray<string>;
    readonly "write": ReadonlyArray<string>;
}

export interface Revision {
    readonly "at": string;
    readonly "id": string;
}

export type Rewritten = RewrittenMoved | RewrittenShared;

export interface RewrittenMoved {
    readonly "backend": string;
    readonly "completed": ReadonlyArray<Partition>;
    readonly "from": Store | null;
    readonly "remaining": ReadonlyArray<Partition>;
    readonly "to": Store | null;
}

export interface RewrittenShared {
    readonly "backend": string;
    readonly "completed": ReadonlyArray<Partition>;
    readonly "readers": string;
    readonly "remaining": ReadonlyArray<Partition>;
}

export type Role = "primary" | "replica" | "unknown";

export interface Rollback {
    readonly "apps": Readonly<Record<string, RollbackAppsRestored>>;
    readonly "backend": string;
    readonly "basis": string;
    readonly "environment": string;
    readonly "moves": Readonly<Record<string, string>>;
    readonly "release": Revision | null;
    readonly "selected": ReadonlyArray<string>;
}

export interface RollbackAppsRestored {
    readonly "from": string | null;
    readonly "to": string | null;
}

export interface RollbackInput {
    readonly "environment": string;
    readonly "out"?: string | null;
    readonly "to"?: string | null;
}

export type RollbackReport = RollbackReportReceipt | RollbackReportPlan | RollbackReportApplied | RollbackReportPartialPlan;

export interface RollbackReportApplied {
    readonly "kind": "applied";
    readonly "value": Applied;
}

export interface RollbackReportPartialPlan {
    readonly "kind": "partialPlan";
    readonly "value": Plan;
}

export interface RollbackReportPlan {
    readonly "kind": "plan";
    readonly "value": Rollback;
}

export interface RollbackReportReceipt {
    readonly "kind": "receipt";
    readonly "value": RunHandle;
}

export interface RotateInput {
    readonly "addresses"?: ReadonlyArray<string>;
    readonly "apply"?: boolean;
    readonly "environment": string;
    readonly "id"?: string | null;
    readonly "interrupt"?: boolean;
    readonly "withdraw"?: boolean;
}

export type RotateReport = RotateReportPlan | RotateReportRotated;

export interface RotateReportPlan {
    readonly "kind": "plan";
    readonly "value": RotateReportPlan2;
}

export interface RotateReportPlan2 {
    readonly "addresses": ReadonlyArray<string>;
    readonly "backups": ReadonlyArray<string>;
    readonly "environment": string;
    readonly "id": string | null;
    readonly "machines": ReadonlyArray<string>;
    readonly "phase": RotateReportPlan2Phase;
    readonly "programs": Readonly<Record<string, Interruption>>;
    readonly "refusals": Readonly<Record<string, string>>;
    readonly "runs": ReadonlyArray<AwaitedRun>;
    readonly "unsupported": Readonly<Record<string, string>>;
}

export type RotateReportPlan2Phase = "issuing" | "moving" | "retiring" | "complete" | "returning" | "withdrawing" | "withdrawn";

export interface RotateReportRotated {
    readonly "kind": "rotated";
    readonly "value": Rotated;
}

export interface Rotated {
    readonly "addresses": ReadonlyArray<string>;
    readonly "apps": ReadonlyArray<string>;
    readonly "environment": string;
    readonly "id": string;
    readonly "phase": RotateReportPlan2Phase;
    readonly "unsupported": Readonly<Record<string, string>>;
    readonly "workloads": ReadonlyArray<string>;
}

export interface Route {
    readonly "destination": IpNet;
    readonly "id": string;
    readonly "nextHop": NextHop | null;
    readonly "owned": boolean;
    readonly "ready": boolean;
}

export interface RouteStatistics {
    readonly "baseline": Latency | null;
    readonly "change": LatencyChange | null;
    readonly "checkout"?: string | null;
    readonly "container"?: string | null;
    readonly "deployment"?: string | null;
    readonly "environment": string | null;
    readonly "host"?: string | null;
    readonly "instance"?: string | null;
    readonly "kind": string;
    readonly "latency": Latency | null;
    readonly "method": string | null;
    readonly "namespace": string | null;
    readonly "process"?: string | null;
    readonly "route": string | null;
    readonly "service": string | null;
    readonly "session"?: string | null;
    readonly "version"?: string | null;
}

export interface RouteTable {
    readonly "inherited": ReadonlyArray<Route>;
    readonly "network": string;
    readonly "routes": ReadonlyArray<Route>;
    readonly "subnets": ReadonlyArray<string>;
}

export interface Routes {
    readonly "advertised": ReadonlyArray<string>;
    readonly "enabled": ReadonlyArray<string>;
}

export type Run = "continuous" | "manual";

export interface RunCancelInput {
    readonly "after"?: number | bigint | null;
    readonly "environment"?: string;
    readonly "id": string;
}

export interface RunEvent {
    readonly "address": string;
    readonly "at": string;
    readonly "attempt": number | bigint;
    readonly "phase": Phase;
    readonly "sequence": number | bigint;
}

export interface RunFollowInput {
    readonly "after"?: number | bigint | null;
    readonly "environment"?: string;
    readonly "id": string;
}

export interface RunHandle {
    readonly "environment": string;
    readonly "id": string;
}

export interface RunReport {
    readonly "cursor": number | bigint;
    readonly "end": number | bigint | null;
    readonly "environment": string;
    readonly "events": ReadonlyArray<RunEvent>;
    readonly "id": string;
    readonly "status": RunState;
    readonly "supersedes": string | null;
    readonly "updatedAt": string;
}

export interface RunResumeInput {
    readonly "after"?: number | bigint | null;
    readonly "environment"?: string;
    readonly "id": string;
}

export type RunState = RunStateQueued | RunStateRunning | RunStateCancelling | RunStateSucceeded | RunStateFailed | RunStateCancelled;

export interface RunStateCancelled {
    readonly "failure": Failure<ApplyReport> | null;
    readonly "state": "cancelled";
}

export interface RunStateCancelling {
    readonly "state": "cancelling";
}

export interface RunStateFailed {
    readonly "failure": Failure<ApplyReport>;
    readonly "state": "failed";
}

export interface RunStateQueued {
    readonly "state": "queued";
}

export interface RunStateRunning {
    readonly "attempt": number | bigint;
    readonly "state": "running";
    readonly "worker": string;
}

export interface RunStateSucceeded {
    readonly "result": ApplyReport;
    readonly "state": "succeeded";
}

export interface S3Compatible {
    readonly "bucket": string;
    readonly "credential"?: string | null;
    readonly "endpoint": string;
    readonly "region": string;
}

export type Sample = SampleHost | SampleListing | SampleContainer | SamplePostgres | SampleDatabases | SamplePooler | SampleKeyValue | SampleExposition | SampleMetrics;

export interface SampleContainer {
    readonly "container": ContainerUsage;
}

export interface SampleDatabases {
    readonly "databases": DatabaseSizes;
}

export interface SampleExposition {
    readonly "exposition": Batch;
}

export interface SampleHost {
    readonly "host": HostSample;
}

export interface SampleKeyValue {
    readonly "keyValue": SampleKeyValueKeyServerSample;
}

export interface SampleKeyValueKeyServerSample {
    readonly "databases": Readonly<Record<string, Keyspace>>;
    readonly "info": Readonly<Record<string, string>>;
    readonly "time": string;
}

export interface SampleListing {
    readonly "listing": number | bigint;
}

export interface SampleMetrics {
    readonly "metrics": ReadonlyArray<JsonValue>;
}

export interface SamplePooler {
    readonly "pooler": PoolerSample;
}

export interface SamplePostgres {
    readonly "postgres": ServerSample;
}

export interface Schedule {
    readonly "cron": string;
    readonly "missed": MissedTimes;
    readonly "overlap": Overlap;
}

export interface Schema {
    readonly "digest": string;
    readonly "instance": string;
    readonly "owner": string;
}

export type SchemaAuthority = "read" | "reconcile";

export type SchemaRisk = "drop-schema" | "drop-table" | "drop-column" | "drop-sequence" | "drop-type" | "alter-column-type" | "restart-sequence" | "expose-rows";

export type Scope = "user" | "system";

export interface Scrape {
    readonly "endpoint": string;
    readonly "instance"?: string | null;
    readonly "maximum"?: string | null;
    readonly "service": string;
    readonly "timeout"?: string | null;
}

export type SealedFileIdentity = string | SealedFileIdentityFile;

export interface SealedFileIdentityFile {
    readonly "file": string;
}

export interface Secret {
    readonly "name"?: string | null;
}

export type SecretSource = SecretSourceEnvironmentSecrets | SecretSourceSealedFile | SecretSourceDopplerProject | SecretSourceAwsSecretsManager | SecretSourceGoogleSecretManager | SecretSourceAzureKeyVault | SecretSourceOpenBao;

export interface SecretSourceAwsSecretsManager {
    readonly "aws.secretsManager": SecretSourceAwsSecretsManagerAwsSecretsManager;
}

export interface SecretSourceAwsSecretsManagerAwsSecretsManager {
    readonly "credential"?: string | null;
    readonly "region"?: string | null;
    readonly "secret": string;
    readonly "stage"?: string | null;
}

export interface SecretSourceAzureKeyVault {
    readonly "azure.keyVault": SecretSourceAzureKeyVaultAzureKeyVault;
}

export interface SecretSourceAzureKeyVaultAzureKeyVault {
    readonly "credential"?: string | null;
    readonly "secret": string;
    readonly "vault": string;
    readonly "version"?: string | null;
}

export interface SecretSourceDopplerProject {
    readonly "doppler.project": SecretSourceDopplerProjectDopplerProject;
}

export interface SecretSourceDopplerProjectDopplerProject {
    readonly "config": string;
    readonly "project": string;
    readonly "token"?: string | null;
}

export interface SecretSourceEnvironmentSecrets {
    readonly "environmentSecrets": SecretSourceEnvironmentSecretsEnvironmentSecrets;
}

export type SecretSourceEnvironmentSecretsEnvironmentSecrets = Record<string, never>;

export interface SecretSourceGoogleSecretManager {
    readonly "google.secretManager": SecretSourceGoogleSecretManagerGoogleSecretManager;
}

export interface SecretSourceGoogleSecretManagerGoogleSecretManager {
    readonly "credential"?: string | null;
    readonly "endpoint"?: string | null;
    readonly "secret": string;
    readonly "version"?: string | null;
}

export interface SecretSourceOpenBao {
    readonly "openBao": SecretSourceOpenBaoOpenBao;
}

export interface SecretSourceOpenBaoOpenBao {
    readonly "endpoint": string;
    readonly "mount": string;
    readonly "namespace"?: string | null;
    readonly "path": string;
    readonly "token"?: string | null;
    readonly "version"?: number | bigint | null;
}

export interface SecretSourceSealedFile {
    readonly "sealedFile": SecretSourceSealedFileSealedFile;
}

export interface SecretSourceSealedFileSealedFile {
    readonly "file": string;
    readonly "identity": SealedFileIdentity;
}

export interface SecretSources {
    readonly "application"?: SecretSource | null;
    readonly "exchange"?: SecretSource | null;
    readonly "state"?: SecretSource | null;
    readonly "suppliers"?: SecretSource | null;
}

export type Selection = SelectionWorkloads | SelectionObsolete;

export interface SelectionObsolete {
    readonly "obsolete": SelectionObsoleteObsolete;
}

export interface SelectionObsoleteObsolete {
    readonly "data": ReadonlyArray<string>;
}

export type SelectionWorkloads = "workloads";

export type Selector = SelectorDatabase | SelectorResource;

export interface SelectorDatabase {
    readonly "database": Database;
}

export interface SelectorResource {
    readonly "resource": string;
}

export type SelfHostedService = "redis" | "rustfs";

export interface Server {
    readonly "administrator"?: string | null;
    readonly "capacity": Capacity | null;
    readonly "connectionName"?: string | null;
    readonly "createdAt"?: string | null;
    readonly "endpoints": ReadonlyArray<Endpoint>;
    readonly "engine": Software;
    readonly "expiresAt"?: string | null;
    readonly "managedAdministrator": boolean;
    readonly "network": string | null;
    readonly "role": Role;
    readonly "sources": ReadonlyArray<Source> | null;
    readonly "state": ServerState | null;
    readonly "version": string | null;
    readonly "zone"?: string | null;
}

export interface ServerSample {
    readonly "archives": ArchiverActivity | null;
    readonly "backends": ReadonlyArray<Backends>;
    readonly "checkpoints": Checkpoints;
    readonly "checksums": Checksums | null;
    readonly "databases": Readonly<Record<string, DatabaseActivity>>;
    readonly "exhausted_roles": Readonly<Record<string, number | bigint>>;
    readonly "has_monitor_privileges": boolean;
    readonly "lock_waits": Readonly<Record<string, LockActivity>>;
    readonly "maintenance": ReadonlyArray<string>;
    readonly "max_connections": number | bigint;
    readonly "oldest_lock_wait": LockWait | null;
    readonly "oldest_statement": Session | null;
    readonly "oldest_transaction": Session | null;
    readonly "pending_restart": ReadonlyArray<string>;
    readonly "prepared": ReadonlyArray<PreparedTransaction>;
    readonly "reserved_connections": number | bigint;
    readonly "senders": ReadonlyArray<WalSender>;
    readonly "slots": ReadonlyArray<Slot>;
    readonly "standby": Standby | null;
    readonly "time": string;
    readonly "version": number;
    readonly "wal": WalActivity;
}

export type ServerState = string;

export type ServerStateDeleting = "deleting";

export interface Service {
    readonly "bridge": Readonly<Record<string, string>>;
    readonly "category": ServiceKind;
    readonly "cpus"?: number | null;
    readonly "declared"?: string | null;
    readonly "memory"?: string | null;
    readonly "name": string;
    readonly "placed": InstancePlacement;
    readonly "proxy": string | null;
    readonly "ready": Readonly<Record<string, Ready>>;
    readonly "roles": Readonly<Record<string, Readonly<Record<string, ReadonlyArray<string>>>>>;
    readonly "settings"?: Readonly<Record<string, SettingValue>>;
    readonly "shares": ReadonlyArray<Share>;
    readonly "volume"?: string | null;
}

export type ServiceEngine = "postgres" | "valkey" | "redis" | "seaweedfs" | "rustfs" | "traefik" | "zitadel" | "cloudflared";

export interface ServiceId {
    readonly "name": string;
    readonly "scope": Scope;
}

export type ServiceKind = ServiceKindName | ResourceKind;

export type ServiceKindName = "queue" | "process" | "reverse-proxy";

export interface ServiceLevelObjective {
    readonly "interval": Duration;
    readonly "name": string;
    readonly "target": number;
    readonly "window": Duration;
}

export type ServiceReload = "notify" | Reload;

export interface ServiceStatus {
    readonly "active": ActiveState | null;
    readonly "drop_ins": ReadonlyArray<string>;
    readonly "enabled": boolean | null;
    readonly "exited_at"?: string | null;
    readonly "finished": boolean;
    readonly "fragment": string | null;
    readonly "last"?: string | null;
    readonly "masked": boolean;
    readonly "needs_reload": boolean;
    readonly "next"?: string | null;
    readonly "process": ProcessState;
    readonly "restarts": number | null;
    readonly "result"?: string | null;
    readonly "since"?: string | null;
}

export interface Session {
    readonly "application": string | null;
    readonly "database": string | null;
    readonly "kind": string;
    readonly "pid": number;
    readonly "role": string | null;
    readonly "state": string;
    readonly "statement": number | null;
    readonly "transaction": number | null;
    readonly "wait_event_type": string;
}

export interface SettingChanges {
    readonly "loaded": boolean;
    readonly "reconnect": ReadonlyArray<string>;
    readonly "reload": ReadonlyArray<string>;
    readonly "restart": ReadonlyArray<string>;
}

export type SettingValue = string | number | bigint | boolean;

export interface Settings {
    readonly "branch"?: string | null;
    readonly "environment"?: string | null;
    readonly "preview"?: string | null;
    readonly "previewFor"?: string | null;
    readonly "repository"?: string | null;
}

export type Settlement = SettlementName | SettlementKept | SettlementUnavailable;

export interface SettlementKept {
    readonly "kept": SettlementKeptKeptReason;
}

export type SettlementKeptKeptReason = SettlementKeptKeptReasonName | SettlementKeptKeptReasonData | SettlementKeptKeptReasonStored | SettlementKeptKeptReasonUnrecorded | SettlementKeptKeptReasonAttached | SettlementKeptKeptReasonProtected | SettlementKeptKeptReasonGranted | SettlementKeptKeptReasonRestoring | SettlementKeptKeptReasonHolding | SettlementKeptKeptReasonMoving | SettlementKeptKeptReasonUnretired | SettlementKeptKeptReasonUnnamed | SettlementKeptKeptReasonStated;

export interface SettlementKeptKeptReasonAttached {
    readonly "attached": ReadonlyArray<string>;
}

export interface SettlementKeptKeptReasonData {
    readonly "data": ReadonlyArray<string>;
}

export interface SettlementKeptKeptReasonGranted {
    readonly "granted": SettlementKeptKeptReasonGrantedGranted;
}

export interface SettlementKeptKeptReasonGrantedGranted {
    readonly "object": string;
    readonly "users": ReadonlyArray<string>;
}

export interface SettlementKeptKeptReasonHolding {
    readonly "holding": ReadonlyArray<string>;
}

export interface SettlementKeptKeptReasonMoving {
    readonly "moving": ReadonlyArray<string>;
}

export type SettlementKeptKeptReasonName = "declared" | "session" | "ingress" | "ingress-owner" | "recovery" | "transition" | "unidentified" | "auto-remove" | "vanished" | "undeclared" | "ordered";

export interface SettlementKeptKeptReasonProtected {
    readonly "protected": string;
}

export interface SettlementKeptKeptReasonRestoring {
    readonly "restoring": readonly [string, Retention];
}

export interface SettlementKeptKeptReasonStated {
    readonly "stated": string;
}

export interface SettlementKeptKeptReasonStored {
    readonly "stored": string;
}

export interface SettlementKeptKeptReasonUnnamed {
    readonly "unnamed": string;
}

export interface SettlementKeptKeptReasonUnrecorded {
    readonly "unrecorded": string | null;
}

export interface SettlementKeptKeptReasonUnretired {
    readonly "unretired": string;
}

export type SettlementName = "removed" | "absent" | "forgotten" | "emptied";

export interface SettlementUnavailable {
    readonly "unavailable": string;
}

export type Severity = "info" | "warning" | "error" | "critical";

export type Share = ShareDatabase | ShareBucket | SharePrefix | ShareIdentity;

export interface ShareBucket {
    readonly "adopt"?: string | null;
    readonly "existing"?: string | null;
    readonly "expire": string | null;
    readonly "kind": "bucket";
    readonly "lock": boolean;
    readonly "mark"?: string | null;
    readonly "name": string;
    readonly "origins": ReadonlyArray<string>;
    readonly "owner": string;
    readonly "public": boolean;
    readonly "replicas": number | bigint;
}

export type ShareCredentials = ShareCredentialsLogin | ShareCredentialsKey;

export interface ShareCredentialsKey {
    readonly "key": ShareCredentialsKeyKey;
}

export interface ShareCredentialsKeyKey {
    readonly "id": string;
    readonly "secret": string;
}

export interface ShareCredentialsLogin {
    readonly "login": ShareCredentialsLoginLogin;
}

export interface ShareCredentialsLoginLogin {
    readonly "password": string;
}

export interface ShareDatabase {
    readonly "adopt"?: string | null;
    readonly "existing"?: string | null;
    readonly "extensions": ReadonlyArray<Extension>;
    readonly "kind": "database";
    readonly "limits": PostgresLimits;
    readonly "mark"?: string | null;
    readonly "name": string;
    readonly "owner": string;
    readonly "queues": ReadonlyArray<MessageBinding>;
    readonly "replicas": number | bigint;
    readonly "settings": Readonly<Record<string, SettingValue>>;
    readonly "streams": ReadonlyArray<MessageBinding>;
    readonly "structure": Structure | null;
}

export interface ShareIdentity {
    readonly "adopt"?: string | null;
    readonly "callback"?: string | null;
    readonly "existing"?: string | null;
    readonly "kind": "identity";
    readonly "mark"?: string | null;
    readonly "name": string;
    readonly "owner": string;
    readonly "replicas": number | bigint;
}

export interface SharePrefix {
    readonly "adopt"?: string | null;
    readonly "existing"?: string | null;
    readonly "kind": "prefix";
    readonly "mark"?: string | null;
    readonly "name": string;
    readonly "owner": string;
    readonly "replicas": number | bigint;
}

export type Side = "above" | "below";

export type Signal = "HUP" | "INT" | "QUIT" | "KILL" | "USR1" | "USR2" | "TERM" | "WINCH";

export interface SignalLimit {
    readonly "age": string;
    readonly "backlog": string;
    readonly "size"?: string | null;
}

export interface SignalRetention {
    readonly "logs": SignalLimit;
    readonly "metrics": SignalLimit;
    readonly "traces": SignalLimit;
}

export interface Silence {
    readonly "created": string;
    readonly "definition": string;
    readonly "id": string;
    readonly "reason": string | null;
    readonly "rule": string | null;
    readonly "subject": Readonly<Record<string, string>>;
    readonly "until": string;
}

export type Skip = "missed" | "overlap" | "removed" | "recovery";

export interface Slot {
    readonly "inactive": number | null;
    readonly "invalidation_reason": string | null;
    readonly "name": string;
    readonly "retained_wal_bytes": number | bigint | null;
    readonly "safe_wal_bytes": number | bigint | null;
    readonly "state": SlotState;
}

export type SlotState = "active" | "synced" | "inactive" | "invalid";

export interface Snapshot {
    readonly "bytes": number | bigint | null;
    readonly "created_at": string | null;
    readonly "source": string | null;
}

export type SnapshotSource = string;

export type Software = string;

export type Source = SourceNetwork | SourceMachine | SourceTag | SourceSecurityGroup | SourceOther;

export interface SourceMachine {
    readonly "machine": string;
}

export interface SourceNetwork {
    readonly "network": IpNet;
}

export interface SourceOther {
    readonly "other": string;
}

export interface SourceSecurityGroup {
    readonly "securityGroup": string;
}

export interface SourceTag {
    readonly "tag": string;
}

export interface Ssh {
    readonly "host": string;
    readonly "port"?: number | null;
    readonly "user"?: string | null;
}

export interface SshAlgorithms {
    readonly "cipher": ReadonlyArray<string>;
    readonly "compression": ReadonlyArray<string>;
    readonly "hostKey": ReadonlyArray<string>;
    readonly "keyExchange": ReadonlyArray<string>;
    readonly "mac": ReadonlyArray<string>;
}

export type SshIdentity = SshIdentitySshAgent | SshIdentitySshCertificate;

export interface SshIdentitySshAgent {
    readonly "sshAgent": SshIdentitySshAgentSshAgent;
}

export interface SshIdentitySshAgentSshAgent {
    readonly "key"?: string | null;
    readonly "socket"?: string | null;
}

export interface SshIdentitySshCertificate {
    readonly "sshCertificate": SshIdentitySshCertificateSshCertificate;
}

export interface SshIdentitySshCertificateSshCertificate {
    readonly "certificate": string;
}

export type Stage = "workload" | "service-frontend" | "service";

export interface Standby {
    readonly "is_disconnected": boolean;
    readonly "receiver": string | null;
    readonly "replay_backlog_bytes": number | bigint | null;
    readonly "replay_delay": number | null;
}

export type Start = "boot" | "login" | "manual";

export type State = "pending" | "active" | "stale" | "deleting";

export interface StateAdoptInput {
    readonly "environment": string;
    readonly "machine": string;
}

export type StateDestination = StateDestinationLocal | Store;

export type StateDestinationLocal = "local";

export interface StateHistory {
    readonly "environment": string;
    readonly "revisions": ReadonlyArray<Committed>;
}

export interface StateHistoryInput {
    readonly "environment": string;
    readonly "limit"?: number | bigint | null;
}

export interface StateInspectInput {
    readonly "environment": string;
}

export interface StateMoveInput {
    readonly "to": StateDestination;
}

export interface StateRecord {
    readonly "applied": DeploymentIdentity | null;
    readonly "basis": string;
    readonly "contents": WithheldSnapshot;
    readonly "pending": DeploymentIdentity | null;
    readonly "revisions": ReadonlyArray<Committed>;
    readonly "rotation"?: Rotated | null;
}

export interface StateRepairInput {
    readonly "environment": string;
    readonly "machine"?: string | null;
}

export interface StateSettleInput {
    readonly "absent"?: boolean;
    readonly "environment": string;
    readonly "id"?: string | null;
    readonly "request": string;
}

export interface StateShareInput {
    readonly "readers": string;
}

export interface StateUnlockInput {
    readonly "addresses"?: ReadonlyArray<string>;
    readonly "environment": string;
}

export interface Statement {
    readonly "balances"?: ReadonlyArray<Balance>;
    readonly "billingAccountId": string | null;
    readonly "billingPeriod": RangeOfString;
    readonly "charges": ReadonlyArray<StatementChargesCharge>;
    readonly "projectBilling"?: ProjectBilling | null;
    readonly "provider": Provider;
    readonly "subscriptions"?: ReadonlyArray<Subscription>;
    readonly "warnings": ReadonlyArray<string>;
}

export interface StatementChargesCharge {
    readonly "billedCost": string;
    readonly "billingCurrency": string;
    readonly "chargeCategory": ChargeCategory;
    readonly "chargeDescription": string | null;
    readonly "chargePeriodStart": string;
    readonly "consumedQuantity": string | null;
    readonly "consumedUnit": string | null;
    readonly "estimated": boolean;
    readonly "owner": Owner | null;
    readonly "regionId": string | null;
    readonly "resourceGroup": string | null;
    readonly "resourceId": string | null;
    readonly "serviceName": string | null;
    readonly "skuId": string | null;
    readonly "subAccountId": string | null;
}

export interface StaticRoute {
    readonly "to": IpNet;
    readonly "via": string;
}

export interface Statistics {
    readonly "at": string;
    readonly "consumer_groups": ReadonlyArray<GroupStatistics>;
    readonly "draining_workers": ReadonlyArray<DrainingWorker>;
    readonly "outboxes": ReadonlyArray<OutboxStatistics>;
    readonly "queues": ReadonlyArray<QueueStatistics>;
    readonly "runs_schedules": boolean;
    readonly "streams": ReadonlyArray<StreamStatistics>;
}

export interface Status {
    readonly "environment": string;
    readonly "leader": string | null;
    readonly "machines": Readonly<Record<string, MachineStatus>>;
}

export type Stays = StaysName | StaysProtected;

export type StaysName = "undeclared" | "data" | "awaited" | "read" | "former";

export interface StaysProtected {
    readonly "protected": string;
}

export interface Stop {
    readonly "signal"?: Signal | null;
    readonly "within": string;
}

export type Storage = StorageIncluded | StorageLocal | StorageAttachmentLimit;

export interface StorageAttachmentLimit {
    readonly "attachment-limit": StorageAttachmentLimitAttachmentLimit;
}

export interface StorageAttachmentLimitAttachmentLimit {
    readonly "devices": number | null;
    readonly "total_bytes": number | bigint;
}

export type StorageDisposition = "retain" | "delete";

export interface StorageIncluded {
    readonly "included": number | bigint;
}

export interface StorageLocal {
    readonly "local": number | bigint;
}

export type Store = StoreAwsS3 | StoreCloudflareR2 | StoreBackblazeB2 | StoreGoogleStorage | StoreAzureBlob | StoreS3Compatible | StorePostgresStore;

export interface StoreAwsS3 {
    readonly "aws.s3": AwsS3;
}

export interface StoreAzureBlob {
    readonly "azure.blob": AzureBlob;
}

export interface StoreBackblazeB2 {
    readonly "backblaze.b2": AccountBucket;
}

export interface StoreCloudflareR2 {
    readonly "cloudflare.r2": AccountBucket;
}

export interface StoreGoogleStorage {
    readonly "google.storage": AccountBucket;
}

export interface StorePostgresStore {
    readonly "postgresStore": PostgresStore;
}

export interface StoreS3Compatible {
    readonly "s3Compatible": S3Compatible;
}

export interface StoredBatch {
    readonly "batch": Batch;
    readonly "received": string;
    readonly "sequence": number | bigint;
    readonly "traces": ReadonlyArray<string>;
}

export interface StoredSeries {
    readonly "attributes": Readonly<Record<string, JsonValue>>;
    readonly "instrument": Instrument;
    readonly "name": string;
    readonly "resource": Readonly<Record<string, JsonValue>>;
    readonly "samples": ReadonlyArray<StoredSeriesSamplesSample>;
    readonly "unit": string;
}

export interface StoredSeriesSamplesSample {
    readonly "age": string;
    readonly "at": string;
    readonly "rate": number | null;
    readonly "value": number | null;
}

export interface StoredSignal {
    readonly "sequence": number | bigint | null;
    readonly "signal": TelemetrySignal;
}

export interface Stream {
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "database"?: string | null;
    readonly "entriesPerPartition"?: number | null;
    readonly "message"?: Message | null;
    readonly "protect"?: boolean;
    readonly "retention": string;
    readonly "size"?: string | null;
}

export interface StreamOrigin {
    readonly "group": string;
    readonly "position": number | bigint;
}

export interface StreamStatistics {
    readonly "name": string;
    readonly "next_position": number | bigint;
    readonly "partition_size": number | bigint;
    readonly "paused": boolean;
    readonly "pending": number | bigint;
    readonly "retired": boolean;
}

export interface Structure {
    readonly "allow": ReadonlyArray<SchemaRisk>;
    readonly "folder": string;
    readonly "lockTimeout": string;
}

export interface Subject {
    readonly "name": string;
    readonly "service": string;
}

export interface Subnet {
    readonly "assigns_ipv6": boolean;
    readonly "default": boolean;
    readonly "location": string | null;
    readonly "network": string;
    readonly "prefixes": ReadonlyArray<IpNet>;
}

export interface Subschema {
    readonly "$ref"?: string | null;
    readonly "additionalProperties"?: SubschemaAdditionalProperties | null;
    readonly "anyOf"?: ReadonlyArray<Subschema> | null;
    readonly "const"?: SettingValue | null;
    readonly "description"?: string | null;
    readonly "enum"?: ReadonlyArray<SettingValue> | null;
    readonly "items"?: Subschema | null;
    readonly "oneOf"?: ReadonlyArray<Subschema> | null;
    readonly "properties"?: Readonly<Record<string, Subschema>> | null;
    readonly "required": ReadonlyArray<string>;
    readonly "type"?: JsonType | null;
}

export type SubschemaAdditionalProperties = boolean | Subschema;

export interface Subscription {
    readonly "billingPeriod": number | null;
    readonly "billingPeriodUnit": string | null;
    readonly "createdAt": string | null;
    readonly "currencyCode": string | null;
    readonly "expiresAt": string | null;
    readonly "id": string;
    readonly "isAutoRenewed": boolean | null;
    readonly "name": string | null;
    readonly "nextBillingAt": string | null;
    readonly "renewalPrice": string | null;
    readonly "status": string | null;
    readonly "totalPrice": string | null;
    readonly "upgradePrices": ReadonlyArray<UpgradePrice> | null;
}

export interface SuggestedArguments {
    readonly "environment": string;
}

export type SuggestedCall = SuggestedCallPlan | SuggestedCallDestroy | SuggestedCallStateInspect | SuggestedCallStateHistory | SuggestedCallStateRepair | SuggestedCallBackupList;

export interface SuggestedCallBackupList {
    readonly "arguments": SuggestedArguments;
    readonly "directory"?: string | null;
    readonly "name": "backup list";
}

export interface SuggestedCallDestroy {
    readonly "arguments": SuggestedRemoval;
    readonly "directory"?: string | null;
    readonly "name": "destroy";
}

export interface SuggestedCallPlan {
    readonly "arguments": SuggestedArguments;
    readonly "directory"?: string | null;
    readonly "name": "plan";
}

export interface SuggestedCallStateHistory {
    readonly "arguments": SuggestedArguments;
    readonly "directory"?: string | null;
    readonly "name": "state history";
}

export interface SuggestedCallStateInspect {
    readonly "arguments": SuggestedArguments;
    readonly "directory"?: string | null;
    readonly "name": "state inspect";
}

export interface SuggestedCallStateRepair {
    readonly "arguments": SuggestedArguments;
    readonly "directory"?: string | null;
    readonly "name": "state repair";
}

export type SuggestedRemoval = SuggestedRemovalObsolete | SuggestedRemovalWorkloads;

export interface SuggestedRemovalObsolete {
    readonly "delete": ReadonlyArray<string>;
    readonly "environment": string;
}

export interface SuggestedRemovalWorkloads {
    readonly "environment": string;
    readonly "workloads": true;
}

export interface Summary {
    readonly "environment": string;
    readonly "expires": string;
    readonly "phase": SummaryPhase;
    readonly "production": string;
    readonly "pull": number | bigint;
    readonly "repository": number | bigint;
    readonly "revision": string;
    readonly "template": string;
    readonly "urls": ReadonlyArray<string>;
}

export type SummaryPhase = "preparing" | "ready" | "removing";

export interface Supervision {
    readonly "attempts": Attempts;
    readonly "ready"?: Readiness | null;
    readonly "reload"?: ServiceReload | null;
    readonly "restart": Restart;
    readonly "start": Start;
    readonly "stop": Stop;
}

export interface Survey {
    readonly "absent"?: ReadonlyArray<string>;
    readonly "failures"?: ReadonlyArray<string>;
    readonly "managed": ReadonlyArray<string>;
    readonly "resources": ReadonlyArray<Surveyed>;
}

export interface Surveyed {
    readonly "declared"?: ReadonlyArray<readonly [string, SyncStatus]>;
    readonly "failure"?: string | null;
    readonly "holder": Holder;
    readonly "identity": Identity;
    readonly "location": Location;
    readonly "name"?: string | null;
    readonly "observed": Address;
    readonly "owner"?: Owner | null;
    readonly "ready": boolean;
    readonly "requested"?: string | null;
    readonly "revision"?: string | null;
}

export interface Swap {
    readonly "freeBytes": number | bigint;
    readonly "totalBytes": number | bigint;
}

export type SyncStatus = SyncStatusName | SyncStatusRefused;

export type SyncStatusName = "synced" | "progressing" | "out-of-sync";

export interface SyncStatusRefused {
    readonly "refused": Refusal;
}

export interface SystemPackages {
    readonly "builder": ReadonlyArray<string>;
    readonly "runtime": ReadonlyArray<string>;
}

export type Target = TargetResource | TargetContainer | TargetNetwork | TargetVolume;

export interface TargetContainer {
    readonly "container": TargetContainerContainer;
}

export interface TargetContainerContainer {
    readonly "id": string;
    readonly "machine": string;
    readonly "name": string;
}

export interface TargetNetwork {
    readonly "network": TargetNetworkNetwork;
}

export interface TargetNetworkNetwork {
    readonly "id": string;
    readonly "machine": string;
    readonly "name": string;
}

export interface TargetResource {
    readonly "resource": string;
}

export interface TargetVolume {
    readonly "volume": TargetVolumeVolume;
}

export interface TargetVolumeVolume {
    readonly "machine": string;
    readonly "name": string;
}

export interface TaskRun {
    readonly "at": string;
    readonly "cause": string | null;
    readonly "container": string;
    readonly "exit": number | null;
    readonly "machine": string | null;
    readonly "purpose": Purpose;
    readonly "timeout": string | null;
}

export interface Telemetry {
    readonly "endpoint": string;
    readonly "headers": Readonly<Record<string, string>>;
    readonly "logs"?: Otlp | null;
    readonly "metrics"?: Otlp | null;
    readonly "protocol"?: OtlpProtocol | null;
    readonly "request"?: string | null;
    readonly "response"?: string | null;
    readonly "traces"?: Otlp | null;
}

export interface TelemetryAlert {
    readonly "evidence": ThresholdState;
    readonly "rule": string;
    readonly "severity": Severity;
    readonly "state": AlertState;
    readonly "subject": Readonly<Record<string, string>>;
}

export interface TelemetryAlertInput {
    readonly "end"?: ReadonlyArray<string>;
    readonly "environment": string;
    readonly "history"?: string | null;
    readonly "until"?: string | null;
    readonly "webhook"?: string | null;
    readonly "webhookTimeout"?: string;
}

export interface TelemetryException {
    readonly "file": string | null;
    readonly "frame": string | null;
    readonly "function": string | null;
    readonly "kind": string | null;
    readonly "message": string | null;
}

export interface TelemetryProbeInput {
    readonly "endpoint": string;
    readonly "expectFrom"?: string | null;
    readonly "expectTo"?: string | null;
    readonly "headers"?: ReadonlyArray<string>;
    readonly "history"?: string | null;
    readonly "identity": ProbeArguments;
    readonly "method"?: string | null;
    readonly "timeout"?: string | null;
}

export interface TelemetryQueryInput {
    readonly "after"?: number | bigint | null;
    readonly "baseline"?: string | null;
    readonly "before"?: number | bigint | null;
    readonly "checkout"?: string | null;
    readonly "container"?: string | null;
    readonly "contains"?: string | null;
    readonly "deployment"?: string | null;
    readonly "environment"?: string | null;
    readonly "history"?: string | null;
    readonly "host"?: string | null;
    readonly "instance"?: string | null;
    readonly "kind"?: QueryKind | null;
    readonly "limit"?: number | null;
    readonly "metric"?: string | null;
    readonly "namespace"?: string | null;
    readonly "process"?: string | null;
    readonly "route"?: string | null;
    readonly "service"?: string | null;
    readonly "session"?: string | null;
    readonly "severity"?: LogSeverity | null;
    readonly "shared"?: string | null;
    readonly "signal"?: TelemetrySignal | null;
    readonly "since"?: string | null;
    readonly "step"?: string | null;
    readonly "trace"?: string | null;
    readonly "until"?: string | null;
}

export interface TelemetryReleasesInput {
    readonly "environment": string;
    readonly "history"?: string | null;
    readonly "otlp"?: boolean;
}

export interface TelemetryRetentionInput {
    readonly "abandon"?: string | null;
    readonly "age"?: string | null;
    readonly "checks"?: string | null;
    readonly "history"?: string | null;
    readonly "signal"?: TelemetrySignal | null;
}

export type TelemetrySignal = "metrics" | "logs" | "traces";

export interface TelemetrySloInput {
    readonly "alerts"?: ReadonlyArray<string>;
    readonly "history"?: string | null;
    readonly "identity": ProbeArguments;
    readonly "objective": string;
    readonly "target": number;
    readonly "until"?: string | null;
    readonly "webhook"?: string | null;
    readonly "webhookTimeout"?: string;
    readonly "window"?: string;
}

export type Threshold = ThresholdLimit | ThresholdAbsent;

export interface ThresholdAbsent {
    readonly "absent": ThresholdAbsentAbsent;
}

export interface ThresholdAbsentAbsent {
    readonly "held": Duration;
}

export interface ThresholdLimit {
    readonly "limit": Limit;
}

export interface ThresholdState {
    readonly "latest": readonly [string, number] | null;
    readonly "since": string | null;
    readonly "threshold": Threshold;
}

export interface TimeoutSeconds {
    readonly "icmp": number | null;
    readonly "tcp": number | null;
    readonly "udp": number | null;
}

export interface Trace {
    readonly "duration_ns": number | bigint;
    readonly "events": ReadonlyArray<TraceEvent>;
    readonly "id": string;
    readonly "spans": ReadonlyArray<TraceSpan>;
    readonly "start": string;
}

export interface TraceEvent {
    readonly "at": string;
    readonly "attributes": Readonly<Record<string, JsonValue>>;
    readonly "body": string | null;
    readonly "checkout"?: string | null;
    readonly "container"?: string | null;
    readonly "deployment"?: string | null;
    readonly "environment": string | null;
    readonly "exception": TelemetryException | null;
    readonly "host"?: string | null;
    readonly "instance"?: string | null;
    readonly "name": string | null;
    readonly "namespace": string | null;
    readonly "process"?: string | null;
    readonly "service": string | null;
    readonly "session"?: string | null;
    readonly "severity": number | null;
    readonly "version"?: string | null;
}

export interface TraceSpan {
    readonly "attributes": Readonly<Record<string, JsonValue>>;
    readonly "checkout"?: string | null;
    readonly "container"?: string | null;
    readonly "deployment"?: string | null;
    readonly "depth": number;
    readonly "duration_ns": number | bigint;
    readonly "environment": string | null;
    readonly "events": ReadonlyArray<TraceEvent>;
    readonly "failed": boolean;
    readonly "host"?: string | null;
    readonly "id": string;
    readonly "instance"?: string | null;
    readonly "kind": string;
    readonly "message": string | null;
    readonly "name": string;
    readonly "namespace": string | null;
    readonly "parent": string | null;
    readonly "process"?: string | null;
    readonly "service": string | null;
    readonly "session"?: string | null;
    readonly "start": string;
    readonly "version"?: string | null;
}

export interface Transfer {
    readonly "doneBytes": number | bigint;
    readonly "totalBytes": number | bigint | null;
}

export type Tree = TreeObject | TreeArray | number | Expression;

export interface TreeArray {
    readonly "array": ReadonlyArray<Tree | null>;
}

export interface TreeObject {
    readonly "object": Readonly<Record<string, Tree | null>>;
}

export interface UnavailableReading {
    readonly "error": string;
}

export interface Uninstall {
    readonly "docker": DockerCleanup;
    readonly "paths": ReadonlyArray<string>;
    readonly "units": ReadonlyArray<string>;
}

export interface Unread {
    readonly "machine": string;
    readonly "reason": string;
}

export interface UpInput {
    readonly "names"?: ReadonlyArray<string>;
    readonly "schedules"?: boolean;
}

export interface UpSession {
    readonly "components": Readonly<Record<string, Component>>;
    readonly "failure": Failure<null> | null;
    readonly "files": ReadonlyArray<string>;
    readonly "revision": string | null;
    readonly "settled": boolean;
    readonly "telemetry": string | null;
}

export interface UpgradePrice {
    readonly "itemPriceId": string | null;
    readonly "price": string | null;
}

export interface Upkeep {
    readonly "files": Readonly<Record<string, HostFile>>;
    readonly "firewall": boolean;
    readonly "packages": ReadonlyArray<string>;
    readonly "sysctls": Readonly<Record<string, string>>;
}

export interface Usage {
    readonly "ownBytes": number | bigint;
    readonly "promisedBytes": number | bigint;
}

export interface VerifiedRestore {
    readonly "changed": ReadonlyArray<InventoryDifference>;
    readonly "large_objects": number | bigint;
    readonly "relations": number | bigint;
    readonly "rows": number | bigint;
}

export type Visibility = "public" | "private";

export interface Volume {
    readonly "disk"?: string | null;
    readonly "id": string;
    readonly "on"?: string | null;
}

export interface VolumeIdentity {
    readonly "archive": string | null;
    readonly "owner": string;
}

export type VolumeStorage = VolumeStorageAnonymous | VolumeStorageMachine | VolumeStorageDisk;

export type VolumeStorageAnonymous = "anonymous";

export interface VolumeStorageDisk {
    readonly "disk": VolumeStorageDiskDisk;
}

export interface VolumeStorageDiskDisk {
    readonly "directory": string;
    readonly "disk": string;
    readonly "identity": VolumeIdentity;
}

export interface VolumeStorageMachine {
    readonly "machine": VolumeIdentity;
}

export interface Vpc {
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "blocks": ReadonlyArray<IpNet>;
    readonly "existing"?: string | null;
    readonly "id": string;
    readonly "ipv6": boolean;
    readonly "mark"?: string | null;
    readonly "operators"?: ReadonlyArray<IpNet>;
    readonly "peers"?: ReadonlyArray<string>;
    readonly "protect"?: boolean;
    readonly "provider"?: NetworkProvider | null;
    readonly "subnets": ReadonlyArray<VpcSubnetsSubnet>;
}

export interface VpcSubnetsSubnet {
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "cidr": IpNet;
    readonly "existing"?: string | null;
    readonly "ipv6": boolean;
    readonly "location"?: string | null;
    readonly "machines": ReadonlyArray<string>;
    readonly "mark"?: string | null;
    readonly "nat"?: Nat | null;
    readonly "protect"?: boolean;
    readonly "routes": ReadonlyArray<StaticRoute>;
}

export type Wait = WaitName | WaitValues;

export type WaitName = "end" | "success" | "release" | "restore";

export interface WaitValues {
    readonly "values": ReadonlyArray<string>;
}

export interface WalActivity {
    readonly "buffers_full": number | bigint;
    readonly "bytes": number | bigint;
    readonly "full_page_images": number | bigint;
    readonly "records": number | bigint;
    readonly "reset": string | null;
}

export interface WalSender {
    readonly "application": string | null;
    readonly "client": string;
    readonly "flush_lag": number | null;
    readonly "pid": number;
    readonly "replay_lag": number | null;
    readonly "replay_lag_bytes": number | bigint | null;
    readonly "state": string | null;
    readonly "sync_state": string | null;
    readonly "write_lag": number | null;
}

export interface Window {
    readonly "closes": string;
    readonly "opens": string;
}

export interface WithheldSnapshot {
    readonly "archive_owners"?: Readonly<Record<string, string>>;
    readonly "changed_by"?: Readonly<Record<string, string>>;
    readonly "checkout"?: Checkout | null;
    readonly "copy"?: DataCopy | null;
    readonly "declared"?: Environment | null;
    readonly "hosts"?: Readonly<Record<string, string>>;
    readonly "last_runs"?: Readonly<Record<string, TaskRun>>;
    readonly "pending"?: Readonly<Record<string, DeploymentIdentity>>;
    readonly "records"?: Readonly<Record<string, WithheldSnapshotRecordsRecord>>;
    readonly "release_key"?: string | null;
    readonly "releases"?: Readonly<Record<string, ReadonlyArray<Committed>>>;
    readonly "rollback_hold"?: string | null;
    readonly "services"?: WithheldSnapshotServicesRecord;
    readonly "stopped"?: boolean;
    readonly "volumes"?: ReadonlyArray<readonly [MountPoint, Retained]>;
}

export interface WithheldSnapshotRecordsRecord {
    readonly "abandoned": ReadonlyArray<WithheldSnapshotRecordsRecordAbandonedRequest>;
    readonly "current": WithheldSnapshotRecordsRecordAbandonedRequest | null;
    readonly "latest": WithheldSnapshotRecordsRecordAbandonedRequest | null;
}

export interface WithheldSnapshotRecordsRecordAbandonedRequest {
    readonly "action": Action;
    readonly "at": string;
    readonly "basis": string | null;
    readonly "dependencies": ReadonlyArray<string>;
    readonly "id": string;
    readonly "inputs": Outputs;
    readonly "outcome": WithheldSnapshotRecordsRecordAbandonedRequestOutcome | null;
    readonly "protected": boolean;
    readonly "receipt": JsonValue;
    readonly "references": ReadonlyArray<string>;
    readonly "release": string | null;
    readonly "scope": string | null;
    readonly "work": JsonValue;
}

export interface WithheldSnapshotRecordsRecordAbandonedRequestOutcome {
    readonly "at": string;
    readonly "result": ResultOfOutputsOrString;
}

export interface WithheldSnapshotServicesRecord {
    readonly "instances": Readonly<Record<string, WithheldSnapshotServicesRecordInstancesInstance>>;
}

export interface WithheldSnapshotServicesRecordInstancesInstance {
    readonly "cpus"?: number | null;
    readonly "memory"?: string | null;
    readonly "ownership"?: Ownership | null;
    readonly "ports": Readonly<Record<string, number>>;
    readonly "postgres"?: WithheldSnapshotServicesRecordInstancesInstancePostgresInstallation | null;
    readonly "secrets": Readonly<Record<string, string>>;
    readonly "shares": Readonly<Record<string, ShareCredentials>>;
    readonly "startup"?: Readonly<Record<string, SettingValue>>;
    readonly "system_identifier"?: number | bigint | null;
    readonly "volume"?: string | null;
}

export interface WithheldSnapshotServicesRecordInstancesInstancePostgresInstallation {
    readonly "databases"?: Readonly<Record<string, string>>;
    readonly "libraries"?: ReadonlyArray<string>;
    readonly "spatial": boolean;
}

export interface WorkloadHistory {
    readonly "environment": string;
    readonly "runs": ReadonlyArray<WorkloadRun>;
    readonly "workload": string;
}

export interface WorkloadReceipt {
    readonly "environment": string;
    readonly "run": WorkloadRun;
}

export interface WorkloadRun {
    readonly "due": string | null;
    readonly "id": string;
    readonly "machine": string | null;
    readonly "requested": string;
    readonly "status": WorkloadRunStatus;
    readonly "workload": string;
}

export interface WorkloadRunInput {
    readonly "environment"?: string;
    readonly "id"?: string | null;
    readonly "workload": string;
}

export type WorkloadRunStatus = WorkloadRunStatusQueued | WorkloadRunStatusStarting | WorkloadRunStatusRunning | WorkloadRunStatusExited | WorkloadRunStatusSkipped | WorkloadRunStatusUnknown;

export interface WorkloadRunStatusExited {
    readonly "code": number | null;
    readonly "ended": string;
    readonly "output": string | null;
    readonly "reason": string | null;
    readonly "signal": number | null;
    readonly "state": "exited";
    readonly "timedOut": boolean;
}

export interface WorkloadRunStatusQueued {
    readonly "state": "queued";
}

export interface WorkloadRunStatusRunning {
    readonly "began": string;
    readonly "state": "running";
    readonly "stopping": boolean;
}

export interface WorkloadRunStatusSkipped {
    readonly "reason": Skip;
    readonly "state": "skipped";
}

export interface WorkloadRunStatusStarting {
    readonly "sent": string;
    readonly "state": "starting";
}

export interface WorkloadRunStatusUnknown {
    readonly "output": string | null;
    readonly "reason": string;
    readonly "state": "unknown";
}

export interface WorkloadRunsInput {
    readonly "environment"?: string;
    readonly "limit"?: number | bigint;
    readonly "workload": string;
}

export interface Writers {
    readonly "containers": ReadonlyArray<string>;
    readonly "daemons": ReadonlyArray<ServiceId>;
}

export interface Written {
    readonly "files": ReadonlyArray<string>;
    readonly "kept": ReadonlyArray<string>;
    readonly "removed": ReadonlyArray<string>;
}

export interface Zone {
    readonly "account": string | null;
    readonly "domain": string;
    readonly "nameServers": ReadonlyArray<string>;
    readonly "plan": string | null;
    readonly "provider": Provider | null;
    readonly "status": string | null;
    readonly "visibility": Visibility | null;
}

export interface Operations {
    readonly "alert acknowledge": { readonly input: AlertAcknowledgeInput; readonly output: AlertAcknowledgeReport };
    readonly "alert list": { readonly input: AlertListInput; readonly output: AlertListReport };
    readonly "alert silence": { readonly input: AlertSilenceInput; readonly output: AlertSilenceReport };
    readonly "apply": { readonly input: ApplyInput; readonly output: ApplyReport };
    readonly "backup create": { readonly input: BackupCreateInput; readonly output: BackupCreateBackups };
    readonly "backup forget": { readonly input: BackupForgetInput; readonly output: ForgetReport };
    readonly "backup list": { readonly input: BackupListInput; readonly output: BackupCreateBackups };
    readonly "backup prune": { readonly input: BackupPruneInput; readonly output: Pruned };
    readonly "backup remove": { readonly input: BackupRemoveInput; readonly output: RemoveReport };
    readonly "backup restore": { readonly input: BackupRestoreInput; readonly output: RestoreReport };
    readonly "backup test": { readonly input: BackupTestInput; readonly output: Rehearsal };
    readonly "config": { readonly input: ConfigInput; readonly output: Backend };
    readonly "connect": { readonly input: ConnectInput; readonly output: Execution };
    readonly "controller install": { readonly input: ControllerInstallInput; readonly output: Status };
    readonly "controller remove": { readonly input: ControllerRemoveInput; readonly output: Status };
    readonly "controller status": { readonly input: ControllerStatusInput; readonly output: Status };
    readonly "controller update": { readonly input: ControllerUpdateInput; readonly output: Status };
    readonly "copy": { readonly input: CopyInput; readonly output: Copied };
    readonly "cost": { readonly input: CostInput; readonly output: CostReport };
    readonly "daemon restart": { readonly input: DaemonRestartInput; readonly output: DaemonRestartReport };
    readonly "daemon status": { readonly input: DaemonStatusInput; readonly output: DaemonRestartReport };
    readonly "delivery": { readonly input: DeliveryInput; readonly output: ReadonlyArray<DeliveryReport> };
    readonly "destroy": { readonly input: DestroyInput; readonly output: DestroyReport };
    readonly "drift": { readonly input: DriftInput; readonly output: Report };
    readonly "exec": { readonly input: ExecInput; readonly output: Execution };
    readonly "generate": { readonly input: GenerateInput; readonly output: Written };
    readonly "init": { readonly input: InitInput; readonly output: InitInstallation };
    readonly "inventory": { readonly input: InventoryInput; readonly output: AccountInventory };
    readonly "logs": { readonly input: LogsInput; readonly output: Execution };
    readonly "maintain": { readonly input: MaintainInput; readonly output: MaintenanceReport };
    readonly "metrics": { readonly input: MetricsInput; readonly output: MetricsCollection };
    readonly "plan": { readonly input: PlanInput; readonly output: Plan };
    readonly "preview list": { readonly input: PreviewListInput; readonly output: Listed };
    readonly "preview remove": { readonly input: PreviewRemoveInput; readonly output: PreviewRemoveRemoved };
    readonly "prune": { readonly input: PruneInput; readonly output: PruneRemoved };
    readonly "queue cancel": { readonly input: QueueCancelInput; readonly output: QueueReport<boolean> };
    readonly "queue conflicts": { readonly input: QueueConflictsInput; readonly output: QueueReport<ReadonlyArray<ConflictingMessage>> };
    readonly "queue dead": { readonly input: QueueDeadInput; readonly output: QueueReport<ReadonlyArray<DeadLetter>> };
    readonly "queue discard": { readonly input: QueueDiscardInput; readonly output: QueueReport<boolean> };
    readonly "queue pause": { readonly input: QueuePauseInput; readonly output: QueueReport<boolean> };
    readonly "queue release": { readonly input: QueueReleaseInput; readonly output: QueueReport<boolean> };
    readonly "queue replay": { readonly input: QueueReplayInput; readonly output: QueueReport<Replay> };
    readonly "queue resolve": { readonly input: QueueResolveInput; readonly output: QueueReport<boolean> };
    readonly "queue seek": { readonly input: QueueSeekInput; readonly output: QueueReport<GroupChange> };
    readonly "queue status": { readonly input: QueueStatusInput; readonly output: QueueReport<QueueState> };
    readonly "queue version": { readonly input: QueueVersionInput; readonly output: QueueReport<number | bigint> };
    readonly "rebind": { readonly input: RebindInput; readonly output: Rebound };
    readonly "reindex": { readonly input: ReindexInput; readonly output: Rebuilt };
    readonly "release resume": { readonly input: ReleaseResumeInput; readonly output: Resumed };
    readonly "repeat": { readonly input: RepeatInput; readonly output: RepeatReport };
    readonly "rollback": { readonly input: RollbackInput; readonly output: RollbackReport };
    readonly "rotate": { readonly input: RotateInput; readonly output: RotateReport };
    readonly "run cancel": { readonly input: RunCancelInput; readonly output: RunReport };
    readonly "run follow": { readonly input: RunFollowInput; readonly output: RunReport };
    readonly "run resume": { readonly input: RunResumeInput; readonly output: RunReport };
    readonly "state adopt": { readonly input: StateAdoptInput; readonly output: Adoption };
    readonly "state history": { readonly input: StateHistoryInput; readonly output: StateHistory };
    readonly "state inspect": { readonly input: StateInspectInput; readonly output: Inspection };
    readonly "state move": { readonly input: StateMoveInput; readonly output: Rewritten };
    readonly "state repair": { readonly input: StateRepairInput; readonly output: RepairReport };
    readonly "state settle": { readonly input: StateSettleInput; readonly output: Decision };
    readonly "state share": { readonly input: StateShareInput; readonly output: Rewritten };
    readonly "state unlock": { readonly input: StateUnlockInput; readonly output: ClaimRemoval };
    readonly "telemetry alert": { readonly input: TelemetryAlertInput; readonly output: ReadonlyArray<TelemetryAlert> };
    readonly "telemetry probe": { readonly input: TelemetryProbeInput; readonly output: Check };
    readonly "telemetry query": { readonly input: TelemetryQueryInput; readonly output: QueryReport };
    readonly "telemetry releases": { readonly input: TelemetryReleasesInput; readonly output: Import };
    readonly "telemetry retention": { readonly input: TelemetryRetentionInput; readonly output: Readonly<Record<string, Duration>> };
    readonly "telemetry slo": { readonly input: TelemetrySloInput; readonly output: ObjectiveReport };
    readonly "up": { readonly input: UpInput; readonly output: UpSession };
    readonly "workload run": { readonly input: WorkloadRunInput; readonly output: WorkloadReceipt };
    readonly "workload runs": { readonly input: WorkloadRunsInput; readonly output: WorkloadHistory };
}
