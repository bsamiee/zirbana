// --- [OPERATIONS] ----------------------------------------------------------------------

export const PROGRESS_PREFIX = "\u001E";

export type JsonValue = null | boolean | number | bigint | string | readonly JsonValue[] | { readonly [key: string]: JsonValue };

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

export interface Account {
    readonly "environment_machines": ReadonlyArray<string>;
    readonly "evidence": ReadingOfStatement;
    readonly "scope": BillingScope;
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
    readonly "cpuSeconds": ReadingOfMapOfDouble;
    readonly "disks": ReadingOfMapOfDiskActivity;
    readonly "filesystems": ReadingOfArrayOfFilesystem;
    readonly "interfaces": ReadingOfMapOfInterfaceActivity;
    readonly "uptimeSeconds": ReadingOfDouble;
}

export interface Address {
    readonly "assigned": ReadonlyArray<Attachment>;
    readonly "ip": string | null;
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
    readonly "env"?: Readonly<Record<string, ProgramValue>>;
    readonly "id": string;
    readonly "processes": Readonly<Record<string, AppProcessesProcess>>;
    readonly "protect"?: boolean;
    readonly "resources": Readonly<Record<string, Request>>;
    readonly "settings": Readonly<Record<string, Setting>>;
    readonly "source": AppSource;
}

export interface AppProcessesProcess {
    readonly "cpus"?: number | null;
    readonly "entry"?: ReadonlyArray<string> | null;
    readonly "env"?: Readonly<Record<string, ProgramValue>>;
    readonly "gpus"?: number | null;
    readonly "keep": Lifecycle;
    readonly "memory"?: string | null;
    readonly "mounts"?: Readonly<Record<string, string>>;
    readonly "port"?: number | null;
    readonly "run": AppProcessesProcessRun;
    readonly "timeout"?: string | null;
}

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
    readonly "settings": Readonly<Record<string, SettingSource>>;
    readonly "source": string;
}

export interface Applied {
    readonly "failures": ReadonlyArray<string>;
    readonly "machines": Readonly<Record<string, MachineApplied>>;
    readonly "plan": Plan;
    readonly "release": DeploymentIdentity | null;
    readonly "released": ReadonlyArray<string>;
    readonly "removed": ReadonlyArray<string>;
    readonly "withheld": Readonly<Record<string, ReadonlyArray<string>>>;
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

export type ApplyReport = ApplyReportReceipt | ApplyReportApplied | ApplyReportPartialPlan | ApplyReportRemoved | ApplyReportArchiveRemoved | ApplyReportRestored | ApplyReportServiceRestored | ApplyReportResourceRestored | ApplyReportFormerDataRemoved;

export interface ApplyReportApplied {
    readonly "kind": "applied";
    readonly "value": Applied;
}

export interface ApplyReportArchiveRemoved {
    readonly "kind": "archiveRemoved";
    readonly "value": Removed;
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
    readonly "outcomes": ReadonlyArray<ApplyReportRemovedAppliedOutcomesOutcome>;
}

export interface ApplyReportRemovedAppliedOutcomesOutcome {
    readonly "settlement": Settlement;
    readonly "target": Target;
}

export interface ApplyReportResourceRestored {
    readonly "kind": "resourceRestored";
    readonly "value": DataRestored;
}

export interface ApplyReportRestored {
    readonly "kind": "restored";
    readonly "value": Restored;
}

export interface ApplyReportServiceRestored {
    readonly "kind": "serviceRestored";
    readonly "value": RestoredService;
}

export interface Archive {
    readonly "bytes": number | bigint;
    readonly "captured": string;
    readonly "description": JsonValue;
    readonly "hold": Hold | null;
    readonly "id": string;
    readonly "isScheduled": boolean;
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
    readonly "interface": string | null;
    readonly "machine": string;
}

export interface Attempt {
    readonly "host": string;
    readonly "id": string;
}

export type Attempts = "unlimited" | number;

export type Availability = "offered" | "unknown" | "unavailable";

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

export interface Backing {
    readonly "archive": string | null;
    readonly "directory": string;
    readonly "disk": string;
    readonly "owner": string;
}

export interface Backup {
    readonly "bytes": number | bigint | null;
    readonly "createdAt": string | null;
    readonly "id": string;
    readonly "ready": boolean;
}

export interface BackupCreateBackups {
    readonly "archives": ReadonlyArray<Archive>;
    readonly "excluded"?: ReadonlyArray<Exclusion>;
    readonly "failures"?: ReadonlyArray<BackupCreateBackupsFailuresFailure>;
    readonly "unread"?: ReadonlyArray<BackupCreateBackupsUnread>;
}

export interface BackupCreateBackupsFailuresFailure {
    readonly "reason": string;
    readonly "subject": Subject;
}

export type BackupCreateBackupsUnread = BackupCreateBackupsUnreadField | BackupCreateBackupsUnreadUndescribed;

export interface BackupCreateBackupsUnreadField {
    readonly "bytes": number | bigint;
    readonly "field": string;
    readonly "hold": Hold | null;
    readonly "id": string;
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
    readonly "accounts": ReadonlyArray<Account>;
    readonly "dates": RangeOfString;
    readonly "unread": ReadonlyArray<string>;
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

export interface BootDisk {
    readonly "kind"?: DiskKind | null;
    readonly "size": string;
}

export type Bound = BoundAbsent | BoundAbove | BoundBelow;

export interface BoundAbove {
    readonly "above": BoundAboveAbove;
}

export interface BoundAboveAbove {
    readonly "fresh_for": Duration;
    readonly "limit": number;
}

export type BoundAbsent = "absent";

export interface BoundBelow {
    readonly "below": BoundBelowBelow;
}

export interface BoundBelowBelow {
    readonly "fresh_for": Duration;
    readonly "limit": number;
}

export interface Bucket {
    readonly "aliases"?: ReadonlyArray<string>;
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
    readonly "standing": Standing;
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

export type BucketStore = "aws" | "backblaze" | "cloudflare" | "digitalocean" | "rustfs" | "seaweedfs" | "s3Compatible";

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
    readonly "budget": number;
    readonly "long": Duration;
    readonly "name": string;
    readonly "short": Duration;
}

export interface BurnRateState {
    readonly "burn_rate": number;
    readonly "firing": boolean | null;
    readonly "limit": number;
    readonly "long": BurnRateStateLongAvailability;
    readonly "rule": BurnRateRule;
    readonly "short": BurnRateStateLongAvailability;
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
    readonly "dependencies": ReadonlyArray<string>;
    readonly "inputs": Readonly<Record<string, Input>>;
    readonly "interruption": Interruption;
    readonly "observed": JsonValue;
    readonly "outputs": Readonly<Record<string, Output>>;
    readonly "partOf": string | null;
    readonly "protected": boolean;
    readonly "reason": Reason;
    readonly "recorded": boolean;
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
    readonly "disk": OsString | null;
    readonly "docker": CheckoutDocker | null;
    readonly "folder": OsString;
    readonly "guest": LocalDocker | null;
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

export interface Container {
    readonly "adopt"?: string | null;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "command"?: ReadonlyArray<string> | null;
    readonly "cpus"?: number | null;
    readonly "env": Readonly<Record<string, ProgramValue>>;
    readonly "existing"?: string | null;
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

export type ContainerSample = ContainerSamplePostgres | ContainerSampleRedis | ContainerSampleBase;

export interface ContainerSampleBase {
    readonly "application"?: string | null;
    readonly "container": ReadingOfContainerState;
    readonly "instance"?: string | null;
    readonly "name": string | null;
    readonly "observed": string;
    readonly "pooler"?: PoolerSample | null;
    readonly "release"?: string | null;
    readonly "sample": ReadingOfNullableMeasurements;
    readonly "sizes"?: DatabaseSizes | null;
}

export interface ContainerSamplePostgres {
    readonly "application"?: string | null;
    readonly "container": ReadingOfContainerState;
    readonly "instance"?: string | null;
    readonly "name": string | null;
    readonly "observed": string;
    readonly "pooler"?: PoolerSample | null;
    readonly "postgres": ServerSample;
    readonly "release"?: string | null;
    readonly "sample": ReadingOfNullableMeasurements;
    readonly "sizes"?: DatabaseSizes | null;
}

export interface ContainerSampleRedis {
    readonly "application"?: string | null;
    readonly "container": ReadingOfContainerState;
    readonly "instance"?: string | null;
    readonly "name": string | null;
    readonly "observed": string;
    readonly "pooler"?: PoolerSample | null;
    readonly "redis": ContainerSampleRedisRedisServerSample;
    readonly "release"?: string | null;
    readonly "sample": ReadingOfNullableMeasurements;
    readonly "sizes"?: DatabaseSizes | null;
}

export interface ContainerSampleRedisRedisServerSample {
    readonly "databases": Readonly<Record<string, Readonly<Record<string, number | bigint>>>>;
    readonly "info": Readonly<Record<string, string>>;
    readonly "time": string;
}

export interface ContainerSamples {
    readonly "containers": Readonly<Record<string, ContainerSample>>;
    readonly "failures": ReadonlyArray<SampleFailure>;
    readonly "observed": string;
    readonly "project": string;
    readonly "unstarted": ReadonlyArray<string>;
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
    readonly "databases": ReadonlyArray<Quote>;
    readonly "disks": ReadonlyArray<CostReportDisksQuote>;
    readonly "environment": string;
    readonly "existing": ReadonlyArray<string>;
    readonly "machines": ReadonlyArray<CostReportMachinesQuote>;
    readonly "unpriced": ReadonlyArray<string>;
    readonly "unrecorded": ReadonlyArray<string>;
}

export interface CostReportDisksQuote {
    readonly "account": string | null;
    readonly "evidence": ReadingOfPrice;
    readonly "product": string;
    readonly "resources": ReadonlyArray<string>;
}

export interface CostReportMachinesQuote {
    readonly "account": string | null;
    readonly "evidence": ReadingOfOffering;
    readonly "product": string;
    readonly "resources": ReadonlyArray<string>;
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
    readonly "env": Readonly<Record<string, string>>;
    readonly "images"?: BuildImages | null;
    readonly "packages"?: SystemPackages | null;
    readonly "path": string;
    readonly "secrets": ReadonlyArray<string>;
}

export interface Daemon {
    readonly "adopt"?: string | null;
    readonly "after": ReadonlyArray<string>;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "binary": Binary;
    readonly "command": ReadonlyArray<string>;
    readonly "cwd"?: string | null;
    readonly "env": Readonly<Record<string, ProgramValue>>;
    readonly "existing"?: string | null;
    readonly "id": string;
    readonly "keep": Supervision;
    readonly "limits": Limits;
    readonly "logs"?: Logs | null;
    readonly "mark"?: string | null;
    readonly "protect"?: boolean;
    readonly "schedule"?: Schedule | null;
    readonly "scope": DaemonScope;
    readonly "timeout"?: string | null;
    readonly "user"?: string | null;
}

export type DaemonAction = "status" | "restart";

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

export type DaemonScope = "user" | "system";

export interface DaemonStatusInput {
    readonly "environment"?: string;
    readonly "machine"?: string | null;
    readonly "name": string;
}

export type Data = DataVolume | DataBucket;

export interface DataBucket {
    readonly "bucket": DataBucketBucket;
}

export interface DataBucketBucket {
    readonly "instance": string;
    readonly "name": string;
    readonly "owner": string;
    readonly "writable": boolean;
}

export type DataEffect = "none" | "retained" | "copied" | "rewritten" | "deleted" | "unknown";

export interface DataRestoration {
    readonly "archive": Archive;
    readonly "backend": string;
    readonly "bucket": BucketRestore | null;
    readonly "environment": string;
    readonly "id": string;
    readonly "interveningArchives"?: ReadonlyArray<Preservation>;
    readonly "keepUntil": string;
    readonly "machine": string;
    readonly "recovery"?: string | null;
    readonly "store": Store;
    readonly "target": Data;
    readonly "volume": Retained | null;
}

export interface DataRestored {
    readonly "archive": Archive;
    readonly "backend": string;
    readonly "bucket": BucketRestore | null;
    readonly "environment": string;
    readonly "formerArchive": string;
    readonly "id": string;
    readonly "interveningArchives"?: ReadonlyArray<Preservation>;
    readonly "keepUntil": string;
    readonly "machine": string;
    readonly "recovery"?: string | null;
    readonly "store": Store;
    readonly "target": Data;
    readonly "volume": Retained | null;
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

export type DeadLetterCause = "cancelled" | "failed" | "attempts" | "diverged";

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
    readonly "value": Pipeline;
}

export interface DeliveryStatus {
    readonly "accepted": string | null;
    readonly "attempts": number | bigint;
    readonly "completedParts": number;
    readonly "delivery": string;
    readonly "endpointId": string;
    readonly "failure": string | null;
    readonly "firing": boolean;
    readonly "occurrence": string;
    readonly "provider": string | null;
    readonly "receiver": string;
    readonly "refused": string | null;
    readonly "retryAt": string | null;
    readonly "suppressed": string | null;
    readonly "uncertain": boolean;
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

export type DockerStanding = DockerStandingName | DockerStandingHolding;

export interface DockerStandingHolding {
    readonly "holding": ReadonlyArray<string>;
}

export type DockerStandingName = "absent" | "found" | "removed";

export interface Dockerfile {
    readonly "context"?: string | null;
    readonly "env": Readonly<Record<string, string>>;
    readonly "path": string;
    readonly "secrets": ReadonlyArray<string>;
    readonly "target"?: string | null;
}

export interface DrainingWorker {
    readonly "cancellations": number | bigint;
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
    readonly "container": EffectContainerContainer;
}

export interface EffectContainerContainer {
    readonly "before": ReadonlyArray<string>;
    readonly "owner": string | null;
    readonly "stage": Stage;
    readonly "status": string | null;
    readonly "volumes": ReadonlyArray<string>;
}

export interface EffectHost {
    readonly "host": EffectHostHost;
}

export interface EffectHostHost {
    readonly "emptying": Emptying;
    readonly "firewall": boolean;
    readonly "sysctls": boolean;
}

export interface EffectMachine {
    readonly "machine": ProviderImpact;
}

export interface EffectNetwork {
    readonly "network": EffectNetworkNetwork;
}

export interface EffectNetworkNetwork {
    readonly "before": ReadonlyArray<string>;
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
    readonly "object": Recorded;
}

export interface EffectRecords {
    readonly "records": ReadonlyArray<RecordSetFields>;
}

export interface EffectStorage {
    readonly "storage": EffectStorageStorage;
}

export interface EffectStorageStorage {
    readonly "data": ReadonlyArray<string>;
    readonly "volumes": ReadonlyArray<readonly [MountPoint, Retained]>;
}

export type EffectUnits = "units";

export interface Emptying {
    readonly "docker": DockerStanding;
    readonly "paths": ReadonlyArray<string>;
    readonly "units": ReadonlyArray<string>;
}

export interface Endpoint {
    readonly "host": string;
    readonly "port": number;
    readonly "private": boolean | null;
    readonly "role": Role;
    readonly "tls": boolean | null;
}

export interface EndpointSample {
    readonly "endpoint": string;
    readonly "identity": ServiceIdentity;
    readonly "observed": string;
    readonly "outcome": ReadingOfBatch;
    readonly "refused"?: ReadonlyArray<string>;
    readonly "target": string;
}

export type Enforcement = "supported" | "requested" | "unsupported";

export interface Environment {
    readonly "addresses": ReadonlyArray<ReservedAddress>;
    readonly "alerts": ReadonlyArray<Alert>;
    readonly "apps"?: ReadonlyArray<string> | null;
    readonly "backup"?: Backups | null;
    readonly "billingExports": Readonly<Record<string, string>>;
    readonly "collection"?: Collection | null;
    readonly "containers": ReadonlyArray<Container>;
    readonly "daemons": ReadonlyArray<EnvironmentDaemonsDaemon>;
    readonly "disks": ReadonlyArray<EnvironmentDisksDisk>;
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

export interface EnvironmentDaemonsDaemon {
    readonly "adopt"?: string | null;
    readonly "after": ReadonlyArray<string>;
    readonly "aliases"?: ReadonlyArray<string>;
    readonly "binary": Binary;
    readonly "command": ReadonlyArray<string>;
    readonly "cwd"?: string | null;
    readonly "env": Readonly<Record<string, ProgramValue>>;
    readonly "existing"?: string | null;
    readonly "id": string;
    readonly "keep": EnvironmentDaemonsDaemonKeepSupervision;
    readonly "limits": Limits;
    readonly "logs"?: Logs | null;
    readonly "mark"?: string | null;
    readonly "protect"?: boolean;
    readonly "schedule"?: Schedule | null;
    readonly "scope": DaemonScope | null;
    readonly "timeout"?: string | null;
    readonly "user"?: string | null;
}

export interface EnvironmentDaemonsDaemonKeepSupervision {
    readonly "attempts": Attempts;
    readonly "ready"?: Readiness | null;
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
    readonly "resource": Readonly<Record<string, JsonValue>>;
    readonly "service": string | null;
    readonly "severity": number | null;
    readonly "span_events": number | bigint;
    readonly "version"?: string | null;
}

export interface Exclusion {
    readonly "instance": string;
    readonly "reason": ExclusionReason;
    readonly "resource": string;
}

export type ExclusionReason = "hosted-postgres" | "object-storage" | "retained-service" | "retained-volume" | "occupied";

export interface ExecInput {
    readonly "app": string;
    readonly "command": ReadonlyArray<string>;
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
    readonly "ingress": ReadonlyArray<IngressRule>;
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
    readonly "removed": ReadonlyArray<RetainedDatabase>;
}

export interface FormerData {
    readonly "backend": string;
    readonly "environment": string;
    readonly "id": string;
    readonly "keepUntil": string;
    readonly "resources"?: ReadonlyArray<DataRestoration>;
    readonly "restores": ReadonlyArray<Restoring>;
    readonly "retained": ReadonlyArray<RetainedDatabase>;
    readonly "scope": RestoreScope;
    readonly "store": Store;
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
    readonly "environment": string;
    readonly "lifetime": string;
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
    readonly "declared"?: ReadonlyArray<readonly [string, Standing]>;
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
    readonly "declared"?: ReadonlyArray<readonly [string, Standing]>;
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
    readonly "declared"?: ReadonlyArray<readonly [string, Standing]>;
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
    readonly "declared"?: ReadonlyArray<readonly [string, Standing]>;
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

export interface HostFile {
    readonly "content": string;
    readonly "mode": number;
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
    readonly "activity": Activity;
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
    readonly "file": string;
    readonly "skipped": Readonly<Record<string, string>>;
}

export interface Input {
    readonly "name": string;
    readonly "output": Output;
    readonly "producer": string;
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
    readonly "scope": DaemonScope;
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
    readonly "declared"?: ReadonlyArray<readonly [string, Standing]>;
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
    readonly "declared"?: ReadonlyArray<readonly [string, Standing]>;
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
    readonly "declared"?: ReadonlyArray<readonly [string, Standing]>;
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
    readonly "declared"?: ReadonlyArray<readonly [string, Standing]>;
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

export interface Job {
    readonly "environment"?: JobEnvironment | null;
    readonly "if": string;
    readonly "needs"?: ReadonlyArray<string>;
    readonly "outputs"?: Readonly<Record<string, string>>;
    readonly "permissions": Readonly<Record<string, string>>;
    readonly "runs-on": string;
    readonly "steps": ReadonlyArray<JsonValue>;
}

export interface JobEnvironment {
    readonly "deployment"?: boolean | null;
    readonly "name": string;
}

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

export type JsonType = "object" | "array" | "string" | "number" | "integer" | "boolean" | "null";

export type Language = "typescript" | "python";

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
    readonly "id": string | null;
    readonly "image": string;
    readonly "name": string;
    readonly "outcome": Outcome;
    readonly "port": number | null;
    readonly "predecessor": string | null;
    readonly "reference": string;
    readonly "replica": number | bigint | null;
}

export interface Lifecycle {
    readonly "ready"?: Ready | null;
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

export interface Local {
    readonly "containers": ReadonlyArray<Container>;
    readonly "daemons": ReadonlyArray<EnvironmentDaemonsDaemon>;
    readonly "docker": LocalDocker;
    readonly "instances": ReadonlyArray<Instance>;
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

export interface LocalVolume {
    readonly "archive": string | null;
    readonly "owner": string;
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
    readonly "blocker": LockWaitBlockerSession | null;
    readonly "blockers": number | bigint;
    readonly "has_prepared_blocker": boolean;
    readonly "waited": number;
}

export interface LockWaitBlockerSession {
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
    readonly "size": string;
    readonly "state": string;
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
    readonly "attempted": string;
    readonly "containers": ReadingOfContainerSamples;
    readonly "host"?: ReadingOfHostSample | null;
    readonly "readings"?: ReadonlyArray<MachineSampleReadingsReading>;
}

export interface MachineSampleReadingsReading {
    readonly "attributes"?: ReadonlyArray<JsonValue>;
    readonly "deployment"?: string | null;
    readonly "environment": string | null;
    readonly "failure"?: string | null;
    readonly "host"?: string | null;
    readonly "instance"?: string | null;
    readonly "metrics"?: ReadonlyArray<JsonValue>;
    readonly "namespace": string | null;
    readonly "observed": string;
    readonly "service": string | null;
    readonly "source": string;
    readonly "version"?: string | null;
}

export interface MachineStatus {
    readonly "active": boolean;
    readonly "desiredVersion": string | null;
    readonly "installed": boolean;
    readonly "lastSeen": string | null;
    readonly "version": string | null;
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
    readonly "anyOf"?: ReadonlyArray<Message> | null;
    readonly "const"?: SettingValue | null;
    readonly "description"?: string | null;
    readonly "enum"?: ReadonlyArray<SettingValue> | null;
    readonly "items"?: Message | null;
    readonly "oneOf"?: ReadonlyArray<Message> | null;
    readonly "properties"?: Readonly<Record<string, Message>> | null;
    readonly "required": ReadonlyArray<string>;
    readonly "type"?: JsonType | null;
}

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
    readonly "prometheus": ReadonlyArray<EndpointSample>;
}

export interface MetricsInput {
    readonly "environment"?: string;
    readonly "history"?: string | null;
    readonly "otlp"?: boolean;
    readonly "retain"?: boolean;
}

export type MissedTimes = "newest" | "all" | "skip";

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

export interface MovedPort {
    readonly "from": number;
    readonly "instance": string;
    readonly "port": number;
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
    readonly "env": Readonly<Record<string, string>>;
    readonly "images"?: BuildImages | null;
    readonly "includeWorkspaceRoot": boolean;
    readonly "packages"?: SystemPackages | null;
    readonly "path": string;
    readonly "secrets": ReadonlyArray<string>;
}

export interface ObjectDifference {
    readonly "archive": JsonValue;
    readonly "current": JsonValue;
    readonly "object": string;
}

export type ObjectProperty = "contentType" | "contentEncoding" | "contentDisposition" | "contentLanguage" | "cacheControl" | "expires" | "websiteRedirect" | "userMetadata" | "tags" | "versionId" | "lastModified" | "retention" | "legalHold" | "eventHold";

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
    readonly "met": boolean | null;
    readonly "objective": ServiceLevelObjective;
    readonly "outages": ReadonlyArray<Outage>;
    readonly "probe": ProbeIdentity;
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
    readonly "firing": boolean | null;
    readonly "occurrence": string;
    readonly "opened": string;
    readonly "recovered": string | null;
    readonly "severity": Severity;
    readonly "through": string;
}

export interface Offer {
    readonly "engine": OfferEngine;
    readonly "extensions"?: ReadonlyArray<string> | null;
    readonly "highAvailability": boolean | null;
    readonly "memoryBytes": number | bigint | null;
    readonly "notes"?: ReadonlyArray<string>;
    readonly "priceWarnings"?: ReadonlyArray<string>;
    readonly "prices"?: ReadonlyArray<OfferPricesPrice>;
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
    readonly "source": Recorded;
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

export type Outcome = OutcomeCompleted | OutcomeReady;

export type OutcomeCompleted = "completed";

export interface OutcomeReady {
    readonly "ready": OutcomeReadyReady;
}

export interface OutcomeReadyReady {
    readonly "endpoint": string | null;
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
    readonly "resources": Readonly<Record<string, Origin>>;
    readonly "settings": Readonly<Record<string, SettingValue>>;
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
    readonly "env": Readonly<Record<string, string>>;
    readonly "images"?: BuildImages | null;
    readonly "packages"?: SystemPackages | null;
    readonly "path": string;
    readonly "secrets": ReadonlyArray<string>;
}

export type PackageCommand = "refresh" | "configure" | "repair-security" | "security" | "repair-docker" | "docker";

export interface PageOfErrorGroup {
    readonly "before": number | bigint | null;
    readonly "omitted"?: number | bigint | null;
    readonly "records": ReadonlyArray<ErrorGroup>;
    readonly "since": string;
    readonly "until": string;
}

export interface PageOfQueueStatus {
    readonly "before": number | bigint | null;
    readonly "omitted"?: number | bigint | null;
    readonly "records": ReadonlyArray<QueueStatus>;
    readonly "since": string;
    readonly "until": string;
}

export interface PageOfRouteStatistics {
    readonly "before": number | bigint | null;
    readonly "omitted"?: number | bigint | null;
    readonly "records": ReadonlyArray<RouteStatistics>;
    readonly "since": string;
    readonly "until": string;
}

export interface PageOfStoredBatch {
    readonly "before": number | bigint | null;
    readonly "omitted"?: number | bigint | null;
    readonly "records": ReadonlyArray<StoredBatch>;
    readonly "since": string;
    readonly "until": string;
}

export interface PageOfStoredSeries {
    readonly "before": number | bigint | null;
    readonly "omitted"?: number | bigint | null;
    readonly "records": ReadonlyArray<StoredSeries>;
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

export type Phase = PhaseStarted | PhaseWaiting | PhaseSubmitted | PhaseCompleted | PhaseFailed | PhaseWithheld;

export interface PhaseCompleted {
    readonly "status": "completed";
}

export interface PhaseFailed {
    readonly "failure": Failure<null>;
    readonly "status": "failed";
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
    readonly "needs": ReadonlyArray<string>;
    readonly "retryIn": Duration | null;
    readonly "status": "waiting";
}

export interface PhaseWithheld {
    readonly "needs": ReadonlyArray<string>;
    readonly "status": "withheld";
}

export interface Pipeline {
    readonly "concurrency": Readonly<Record<string, string>>;
    readonly "defaults": Readonly<Record<string, Readonly<Record<string, string>>>>;
    readonly "env": Readonly<Record<string, string>>;
    readonly "jobs": Readonly<Record<string, Job>>;
    readonly "name": string;
    readonly "on": Readonly<Record<string, JsonValue>>;
    readonly "permissions": Readonly<Record<string, string>>;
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
    readonly "awaitingRestore"?: Readonly<Record<string, ReadonlyArray<string>>>;
    readonly "backend": string;
    readonly "changes": ReadonlyArray<Change> | null;
    readonly "containers": ReadonlyArray<Container>;
    readonly "daemons": ReadonlyArray<Daemon>;
    readonly "drift"?: Report | null;
    readonly "environment": string;
    readonly "exec": Readonly<Record<string, ReadonlyArray<string>>>;
    readonly "failures"?: ReadonlyArray<string>;
    readonly "instances": Readonly<Record<string, Service>>;
    readonly "observed": Readonly<Record<string, ObservedContainer>> | null;
    readonly "scope": "local";
    readonly "volumes"?: ReadonlyArray<Volume>;
}

export interface PlanNamed {
    readonly "applications": Readonly<Record<string, Application>>;
    readonly "assets"?: ReadonlyArray<readonly [string, Observation | null]>;
    readonly "awaitingRestore"?: Readonly<Record<string, ReadonlyArray<string>>>;
    readonly "backend": string;
    readonly "backup"?: Backups;
    readonly "backupCoverage"?: Coverage;
    readonly "basis": string | null;
    readonly "buckets": ReadonlyArray<BucketEvidence>;
    readonly "changes": ReadonlyArray<Change> | null;
    readonly "choices"?: Readonly<Record<string, Choice>>;
    readonly "connectivity"?: Readonly<Record<string, Network>>;
    readonly "containers": ReadonlyArray<Container>;
    readonly "daemons": ReadonlyArray<Daemon>;
    readonly "databases": Readonly<Record<string, Offer>>;
    readonly "declaredNetworks": ReadonlyArray<Vpc>;
    readonly "disks"?: Readonly<Record<string, OfferPricesPrice>>;
    readonly "drift"?: Report | null;
    readonly "environment": string;
    readonly "exposure"?: Exposure | null;
    readonly "failures": ReadonlyArray<string>;
    readonly "holdings"?: ReadonlyArray<Holdings>;
    readonly "images": ReadonlyArray<string>;
    readonly "ingress": Ingress | null;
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
    readonly "boot_price"?: OfferPricesPrice | null;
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
    readonly "activity": Activity;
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
    readonly "held": Recorded | null;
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

export type Point = PointBackup | PointTime;

export interface PointBackup {
    readonly "backup": string;
}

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
    readonly "extensions": ReadonlyArray<Extension>;
    readonly "limits": PostgresLimits;
    readonly "protect"?: boolean;
    readonly "queries"?: string | null;
    readonly "settings": Readonly<Record<string, SettingValue>>;
    readonly "structure"?: PostgresStructure | null;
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

export interface Preservation {
    readonly "id": string;
    readonly "keepUntil": string;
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
    readonly "outcomes": ReadonlyArray<ApplyReportRemovedAppliedOutcomesOutcome>;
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
    readonly "environment"?: Readonly<Record<string, string>>;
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

export type ProgramValue = string | ProgramValueConnectionField | ProgramValueAppSetting | ProgramValueNamedSecret | ProgramValuePublicUrl | ProgramValueMachineAddress | ProgramValueJoin;

export interface ProgramValueAppSetting {
    readonly "appSetting": ProgramValueAppSettingAppSetting;
}

export interface ProgramValueAppSettingAppSetting {
    readonly "app"?: string | null;
    readonly "key": string;
}

export interface ProgramValueConnectionField {
    readonly "connectionField": ProgramValueConnectionFieldConnectionField;
}

export interface ProgramValueConnectionFieldConnectionField {
    readonly "app"?: string | null;
    readonly "field": Property;
    readonly "key": string;
}

export interface ProgramValueJoin {
    readonly "join": ProgramValueJoinJoin;
}

export interface ProgramValueJoinJoin {
    readonly "parts": ReadonlyArray<ProgramValue>;
}

export interface ProgramValueMachineAddress {
    readonly "machineAddress": ProgramValueMachineAddressMachineAddress;
}

export interface ProgramValueMachineAddressMachineAddress {
    readonly "local"?: string | null;
    readonly "machine": string;
}

export interface ProgramValueNamedSecret {
    readonly "namedSecret": ProgramValueNamedSecretNamedSecret;
}

export interface ProgramValueNamedSecretNamedSecret {
    readonly "name": string;
}

export interface ProgramValuePublicUrl {
    readonly "publicUrl": ProgramValuePublicUrlPublicUrl;
}

export interface ProgramValuePublicUrlPublicUrl {
    readonly "domain": string;
    readonly "local"?: string | null;
}

export type Progress = ProgressSession | ProgressRun | ProgressSlackRetry | ProgressBucketRestore | ProgressRunEvent | ProgressChange;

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

export interface ProgressSession {
    readonly "kind": "session";
    readonly "value": Session;
}

export interface ProgressSlackRetry {
    readonly "delivery": string;
    readonly "kind": "slackRetry";
    readonly "occurrence": string;
    readonly "part": number;
    readonly "receiver": string;
}

export interface ProjectBilling {
    readonly "billingEnabled": boolean;
    readonly "projectId": string;
}

export type Property = "host" | "port" | "user" | "password" | "database" | "url" | "poolUrl" | "endpoint" | "region" | "bucket" | "accessKeyId" | "secretAccessKey" | "forcePathStyle" | "requestChecksumCalculation" | "prefix" | "store" | "name" | "app" | "readUrl" | "tls" | "issuer" | "discoveryUrl" | "jwksUrl" | "audience" | "clientId" | "clientSecret" | "callback" | "scopes";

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

export type ProviderName = "aws" | "azure" | "backblaze" | "cloudflare" | "digitalocean" | "doppler" | "github" | "google" | "hostinger" | "incus" | "netbird" | "open-bao" | "s3-compatible" | "tailscale";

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

export type QueryKind = "batches" | "errors" | "exports" | "routes" | "series" | "services";

export type QueryReport = QueryReportBatches | QueryReportErrors | QueryReportExports | QueryReportRoutes | QueryReportSeries | QueryReportServices;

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
    readonly "value": PageOfQueueStatus;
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
    readonly "observed"?: string | null;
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
    readonly "evidence": ReadingOfOffer;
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

export type ReadingOfBatch = Batch | UnavailableReading;

export type ReadingOfContainerSamples = ContainerSamples | UnavailableReading;

export type ReadingOfContainerState = ContainerState | UnavailableReading;

export type ReadingOfDistribution = Distribution | UnavailableReading;

export type ReadingOfDocker = Docker | UnavailableReading;

export type ReadingOfDouble = number | UnavailableReading;

export type ReadingOfFilesystem = Filesystem | UnavailableReading;

export type ReadingOfHostSample = HostSample | UnavailableReading;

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

export type ReadingOfOffer = Offer | UnavailableReading;

export type ReadingOfOffering = Offering | UnavailableReading;

export type ReadingOfPressure = Pressure | UnavailableReading;

export type ReadingOfPrice = OfferPricesPrice | UnavailableReading;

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

export interface Recorded {
    readonly "account"?: string | null;
    readonly "identity": Identity;
    readonly "owner"?: string | null;
    readonly "scope"?: NativeScope | null;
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

export interface Rehearsals {
    readonly "every": string;
    readonly "freshFor": string;
    readonly "on"?: string | null;
    readonly "within"?: string | null;
}

export interface ReindexInput {
    readonly "database"?: Database | null;
    readonly "environment"?: string;
}

export type Relation = "runs" | "needs" | "configures" | "uses" | "runs-on";

export interface ReleaseResumeInput {
    readonly "environment": string;
}

export type Removal = "stopped" | "running" | "term-end";

export type RemovalTarget = "archive" | "markers";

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
    readonly "source": RemovedSource;
    readonly "store": Store;
    readonly "subject": Subject;
    readonly "target": RemovalTarget;
    readonly "version": string | null;
}

export interface RemoveReportReceipt {
    readonly "kind": "receipt";
    readonly "value": RunHandle;
}

export interface Removed {
    readonly "archive": string;
    readonly "markerFailure"?: string | null;
    readonly "source": RemovedSource;
    readonly "version": string | null;
    readonly "wasAbsent": boolean;
}

export type RemovedSource = RemovedSourceDatabase | RemovedSourceResource;

export interface RemovedSourceDatabase {
    readonly "database": Database;
}

export interface RemovedSourceResource {
    readonly "resource": string;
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
    readonly "kv": ResourceOptions;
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

export type Resource = ResourceService | ResourceProcess | ResourceUnresolved;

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
    readonly "category": ServiceKind;
    readonly "process": string;
    readonly "role": string | null;
    readonly "variables": ReadonlyArray<string>;
}

export interface ResourceService {
    readonly "category": ServiceKind;
    readonly "instance": string;
    readonly "owner": string;
    readonly "role": string | null;
    readonly "variables": ReadonlyArray<string>;
}

export interface ResourceUnresolved {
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
    readonly "environment": string;
    readonly "id": string;
    readonly "keepUntil": string;
    readonly "resources"?: ReadonlyArray<DataRestoration>;
    readonly "restores": ReadonlyArray<Restoring>;
    readonly "scope": RestoreScope;
    readonly "store": Store;
}

export type RestoreCondition = RestoreConditionIfNoneMatchAny | RestoreConditionIfMatchEtag;

export interface RestoreConditionIfMatchEtag {
    readonly "enforcement": Enforcement;
    readonly "header": "ifMatchEtag";
}

export interface RestoreConditionIfNoneMatchAny {
    readonly "enforcement": Enforcement;
    readonly "header": "ifNoneMatchAny";
}

export interface RestoreConditions {
    readonly "add": UploadConditions | null;
    readonly "deleteObject": RestoreCondition | null;
    readonly "etagOmissions": ReadonlyArray<ObjectProperty>;
    readonly "replace": UploadConditions | null;
    readonly "store": BucketStore;
}

export type RestoreReport = RestoreReportReceipt | RestoreReportLocalPlan | RestoreReportServiceRestored | RestoreReportResourcePlan | RestoreReportResourceRestored | RestoreReportHostedPlan | RestoreReportRestored | RestoreReportHostedBackups;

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

export interface RestoreReportLocalPlan {
    readonly "kind": "localPlan";
    readonly "value": Restoration;
}

export interface RestoreReportReceipt {
    readonly "kind": "receipt";
    readonly "value": RunHandle;
}

export interface RestoreReportResourcePlan {
    readonly "kind": "resourcePlan";
    readonly "value": DataRestoration;
}

export interface RestoreReportResourceRestored {
    readonly "kind": "resourceRestored";
    readonly "value": DataRestored;
}

export interface RestoreReportRestored {
    readonly "kind": "restored";
    readonly "value": Restored;
}

export interface RestoreReportServiceRestored {
    readonly "kind": "serviceRestored";
    readonly "value": RestoredService;
}

export type RestoreScope = "database" | "allDatabases" | "machineRecovery";

export interface Restored {
    readonly "failures": ReadonlyArray<string>;
    readonly "former": Recorded;
    readonly "instance": string;
    readonly "machines": Readonly<Record<string, MachineApplied>>;
    readonly "plan": Plan;
    readonly "release": DeploymentIdentity | null;
    readonly "released": ReadonlyArray<string>;
    readonly "removed": ReadonlyArray<string>;
    readonly "server": Recorded;
    readonly "withheld": Readonly<Record<string, ReadonlyArray<string>>>;
}

export interface RestoredService {
    readonly "applied"?: Applied | null;
    readonly "backend": string;
    readonly "environment": string;
    readonly "id": string;
    readonly "keepUntil": string;
    readonly "resources"?: ReadonlyArray<DataRestoration>;
    readonly "restores": ReadonlyArray<Restoring>;
    readonly "retained": ReadonlyArray<RetainedDatabase>;
    readonly "scope": RestoreScope;
    readonly "store": Store;
    readonly "verified"?: Readonly<Record<string, VerifiedRestore>>;
}

export interface Restoring {
    readonly "archive": Archive;
    readonly "database": Database;
    readonly "difference": RestoringDifference;
    readonly "machine": string;
    readonly "recovery"?: string | null;
    readonly "resources": ReadonlyArray<string>;
    readonly "target": RestoringTarget;
}

export type RestoringDifference = RestoringDifferencePostgres | RestoringDifferenceKeyValue;

export interface RestoringDifferenceKeyValue {
    readonly "archivedKeys": number | bigint;
    readonly "currentKeys": number | bigint;
    readonly "kind": "keyValue";
}

export interface RestoringDifferencePostgres {
    readonly "bytes": number | bigint;
    readonly "kind": "postgres";
    readonly "objects": ReadonlyArray<ObjectDifference>;
    readonly "reader": ArchiveReader;
    readonly "requiredBytes": number | bigint;
    readonly "sourceSystem": number | bigint;
}

export type RestoringTarget = RestoringTargetPostgres | RestoringTargetKeyValue;

export interface RestoringTargetKeyValue {
    readonly "container": string;
    readonly "engine": RestoringTargetKeyValueEngine;
    readonly "kind": "keyValue";
    readonly "volume": Retained;
}

export type RestoringTargetKeyValueEngine = "valkey" | "redis";

export interface RestoringTargetPostgres {
    readonly "kind": "postgres";
    readonly "limit": number;
    readonly "oid": number;
    readonly "system": number | bigint;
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
    readonly "backing"?: Backing | null;
    readonly "created": string | null;
    readonly "local"?: LocalVolume | null;
    readonly "volume": string;
}

export interface RetainedDatabase {
    readonly "database": Database;
    readonly "location": string;
}

export interface RetireMachine {
    readonly "capacity": EnvironmentMachinesMachineCapacity;
    readonly "machine": string;
    readonly "providerId": string;
    readonly "storage": StorageDisposition;
}

export interface Retirement {
    readonly "actions": ReadonlyArray<readonly [Target, Effect]>;
    readonly "backend": string;
    readonly "basis": Readonly<Record<string, string>>;
    readonly "engines": Readonly<Record<string, string>>;
    readonly "environment": string;
    readonly "graph": ReadonlyArray<Change>;
    readonly "moves": Readonly<Record<string, string>>;
    readonly "outcomes": ReadonlyArray<ApplyReportRemovedAppliedOutcomesOutcome>;
    readonly "selection": Selection;
}

export interface ReviewedRelease {
    readonly "fingerprint": string;
    readonly "scope": Scope;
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
    readonly "environment": string;
    readonly "id"?: string | null;
}

export interface Rotated {
    readonly "addresses": ReadonlyArray<string>;
    readonly "apps": ReadonlyArray<string>;
    readonly "environment": string;
    readonly "id": string;
    readonly "phase": RotatedPhase;
    readonly "unsupported": Readonly<Record<string, string>>;
    readonly "workloads": ReadonlyArray<string>;
}

export type RotatedPhase = "issuing" | "moving" | "retiring" | "complete";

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
    readonly "deployment"?: string | null;
    readonly "environment": string | null;
    readonly "host"?: string | null;
    readonly "instance"?: string | null;
    readonly "kind": string;
    readonly "latency": Latency | null;
    readonly "method": string | null;
    readonly "namespace": string | null;
    readonly "route": string | null;
    readonly "service": string | null;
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

export interface Sample {
    readonly "age": string;
    readonly "at": string;
    readonly "rate": number | null;
    readonly "value": number | null;
}

export interface SampleFailure {
    readonly "error": string;
    readonly "observed": string;
    readonly "source": string;
    readonly "subject": string;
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

export type SchemaRisk = "drop-schema" | "drop-table" | "drop-column" | "drop-sequence" | "drop-type" | "alter-column-type" | "restart-sequence" | "expose-rows";

export interface Scope {
    readonly "read": ReadonlyArray<string>;
    readonly "write": ReadonlyArray<string>;
}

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

export type SelfHostedService = "redis" | "rustfs";

export interface Server {
    readonly "capacity": Capacity | null;
    readonly "connectionName"?: string | null;
    readonly "endpoints": ReadonlyArray<Endpoint>;
    readonly "engine": Software;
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
    readonly "oldest_statement": LockWaitBlockerSession | null;
    readonly "oldest_transaction": LockWaitBlockerSession | null;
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

export interface ServiceIdentity {
    readonly "deployment"?: string | null;
    readonly "environment": string | null;
    readonly "host"?: string | null;
    readonly "instance"?: string | null;
    readonly "namespace": string | null;
    readonly "service": string | null;
    readonly "version"?: string | null;
}

export type ServiceKind = ServiceKindName | ResourceKind;

export type ServiceKindName = "queue" | "process" | "reverse-proxy";

export interface ServiceLevelObjective {
    readonly "interval": Duration;
    readonly "name": string;
    readonly "target": number;
    readonly "window": Duration;
}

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
    readonly "earlier": ReadonlyArray<Launch>;
    readonly "failures": ReadonlyArray<string>;
    readonly "files": ReadonlyArray<string>;
    readonly "machines": Readonly<Record<string, MachineApplied>>;
    readonly "moved": ReadonlyArray<MovedPort>;
    readonly "ports": Readonly<Record<string, Readonly<Record<string, number>>>>;
    readonly "processes": ReadonlyArray<Launch>;
    readonly "release": DeploymentIdentity | null;
    readonly "released": ReadonlyArray<string>;
    readonly "removed": ReadonlyArray<string>;
    readonly "withheld": Readonly<Record<string, ReadonlyArray<string>>>;
}

export type Setting = SettingSecret | SettingLocalSetting | SettingValue;

export interface SettingChanges {
    readonly "loaded": boolean;
    readonly "reconnect": ReadonlyArray<string>;
    readonly "reload": ReadonlyArray<string>;
    readonly "restart": ReadonlyArray<string>;
}

export interface SettingLocalSetting {
    readonly "localSetting": SettingLocalSettingLocalSetting;
}

export interface SettingLocalSettingLocalSetting {
    readonly "local": SettingValue;
    readonly "value": SettingValue;
}

export interface SettingSecret {
    readonly "secret": SettingSecretSecret;
}

export interface SettingSecretSecret {
    readonly "name"?: string | null;
}

export type SettingSource = SettingSourceName | SettingSourceInput;

export interface SettingSourceInput {
    readonly "input": string;
}

export type SettingSourceName = "environment" | "local" | "declaration";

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

export type SettlementKeptKeptReason = SettlementKeptKeptReasonName | SettlementKeptKeptReasonData | SettlementKeptKeptReasonStored | SettlementKeptKeptReasonAttached | SettlementKeptKeptReasonProtected | SettlementKeptKeptReasonHolding | SettlementKeptKeptReasonMoving | SettlementKeptKeptReasonUnretired | SettlementKeptKeptReasonUnnamed | SettlementKeptKeptReasonStated;

export interface SettlementKeptKeptReasonAttached {
    readonly "attached": ReadonlyArray<string>;
}

export interface SettlementKeptKeptReasonData {
    readonly "data": ReadonlyArray<string>;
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

export interface SettlementKeptKeptReasonStated {
    readonly "stated": string;
}

export interface SettlementKeptKeptReasonStored {
    readonly "stored": string | null;
}

export interface SettlementKeptKeptReasonUnnamed {
    readonly "unnamed": string;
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

export type Standing = StandingName | StandingRefused;

export type StandingName = "settled" | "underway" | "differs";

export interface StandingRefused {
    readonly "refused": Refusal;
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
    readonly "streams": ReadonlyArray<StreamStatistics>;
}

export interface Status {
    readonly "desiredVersion": string | null;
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
    readonly "samples": ReadonlyArray<Sample>;
    readonly "unit": string;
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
    readonly "declared"?: ReadonlyArray<readonly [string, Standing]>;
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
    readonly "firing": boolean | null;
    readonly "rule": string;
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
    readonly "baseline"?: string | null;
    readonly "before"?: number | bigint | null;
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
    readonly "route"?: string | null;
    readonly "service"?: string | null;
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

export interface ThresholdRule {
    readonly "bound": Bound;
    readonly "held": Duration;
    readonly "name": string;
}

export interface ThresholdState {
    readonly "latest": readonly [string, number] | null;
    readonly "rule": ThresholdRule;
    readonly "since": string | null;
}

export interface TimeoutSeconds {
    readonly "icmp": number | null;
    readonly "tcp": number | null;
    readonly "udp": number | null;
}

export interface UnavailableReading {
    readonly "error": string;
}

export interface Unread {
    readonly "machine": string;
    readonly "reason": string;
}

export type UpInput = Record<string, never>;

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

export interface UploadConditions {
    readonly "completeMultipartUpload": RestoreCondition;
    readonly "putObject": RestoreCondition;
}

export interface Usage {
    readonly "ownBytes": number | bigint;
    readonly "promisedBytes": number | bigint;
}

export type Verification = VerificationDatabase | VerificationResource;

export interface VerificationDatabase {
    readonly "archive"?: string | null;
    readonly "database": Database;
    readonly "kind": "database";
    readonly "machine"?: string | null;
    readonly "version"?: string | null;
}

export interface VerificationResource {
    readonly "archive": string;
    readonly "bytes": number | bigint;
    readonly "kind": "resource";
    readonly "machine": string | null;
    readonly "resource": string;
    readonly "version": string | null;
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
    readonly "latest": WithheldSnapshotRecordsRecordLatestRequest | null;
    readonly "left": ReadonlyArray<WithheldSnapshotRecordsRecordLatestRequest>;
    readonly "standing": WithheldSnapshotRecordsRecordLatestRequest | null;
}

export interface WithheldSnapshotRecordsRecordLatestRequest {
    readonly "action": Action;
    readonly "at": string;
    readonly "basis": string | null;
    readonly "dependencies": ReadonlyArray<string>;
    readonly "ended": string | null;
    readonly "id": string;
    readonly "inputs": Outputs;
    readonly "outcome": ResultOfOutputsOrString | null;
    readonly "protected": boolean;
    readonly "receipt": JsonValue;
    readonly "release": string | null;
    readonly "scope": string | null;
    readonly "work": JsonValue;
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

export interface Written {
    readonly "files": ReadonlyArray<string>;
    readonly "kept": ReadonlyArray<string>;
    readonly "removed": ReadonlyArray<string>;
}

export interface Zone {
    readonly "account": string | null;
    readonly "domain": string;
    readonly "nameServers": ReadonlyArray<string>;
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
    readonly "backup test": { readonly input: BackupTestInput; readonly output: Verification };
    readonly "config": { readonly input: ConfigInput; readonly output: Backend };
    readonly "connect": { readonly input: ConnectInput; readonly output: Execution };
    readonly "controller install": { readonly input: ControllerInstallInput; readonly output: Status };
    readonly "controller remove": { readonly input: ControllerRemoveInput; readonly output: Status };
    readonly "controller status": { readonly input: ControllerStatusInput; readonly output: Status };
    readonly "controller update": { readonly input: ControllerUpdateInput; readonly output: Status };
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
    readonly "rotate": { readonly input: RotateInput; readonly output: Rotated };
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
    readonly "up": { readonly input: UpInput; readonly output: Session };
    readonly "workload run": { readonly input: WorkloadRunInput; readonly output: WorkloadReceipt };
    readonly "workload runs": { readonly input: WorkloadRunsInput; readonly output: WorkloadHistory };
}
