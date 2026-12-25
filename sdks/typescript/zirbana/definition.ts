// --- [DECLARATIONS] --------------------------------------------------------------------

import {build, declaration} from "#/values";

/** Existing bucket located by name in the provider account. */
export type AccountBucket = {
    /** Provider-assigned bucket name. */
    readonly bucket: string;
    /** Credential variable prefix for the bucket's account. */
    readonly credential?: string;
};

/** Logical address of a declaration or of what an environment records for it, such as `app:shop/database:db` or `network:main/subnet:10.0.1.0/24`. */
export type Address = string;

export type AddressFamily = "ipv4" | "ipv6";

/** Maximum start attempts. Accepts a positive count or `unlimited`. */
export type Attempts = "unlimited" | number;

/** Backend definition containing apps, environments, and defaults shared across deployments. */
export type Backend = {
    /** Apps defined in this backend. Named environments run every app by default. */
    readonly apps?: ReadonlyArray<App>;
    /** Backend name used to identify its deployments and resources. */
    readonly backend: string;
    /** How a code host promotes revisions and manages previews for this backend. */
    readonly delivery?: Delivery;
    /** Named deployment environments, such as staging and production. */
    readonly environments?: ReadonlyArray<Environment>;
    /** Default hosted services by resource category. Named environments can override individual categories. */
    readonly hosted?: ReadonlyArray<HostedService>;
    /** Configuration for running the backend on the development computer. */
    readonly local?: Local;
    /** Private connectivity shared across machines and CI. */
    readonly network?: Mesh;
    /** Repository that receives images built from this definition and the source of each, such as `ghcr.io/acme/shop`. An environment can name its own. */
    readonly registry?: ImageRepository;
    /** Definition schema version emitted by the SDK. */
    readonly schema: string;
    /** Existing dedicated store for remote state. A bucket must support conditional object writes and be separate from the backup bucket. */
    readonly state?: Store;
    /** Default OpenTelemetry export destination for application processes. */
    readonly telemetry?: Telemetry;
    /** Maximum duration of an engine operation, measured from command start. Omit to use the caller's deadlines and cancellation. */
    readonly timeout?: Duration;
};

/** An explicit schedule and retention policy for database recovery copies in the selected bucket. */
export type BackupSchedule = {
    /** Time between scheduled backup attempts for one database. */
    readonly every: Duration;
    /** Number of completed recovery copies kept for each database. */
    readonly keep: number;
};

/** Source project built with its language toolchain and package manager. */
export type Base = {
    readonly node: Package;
} | {
    readonly python: Package;
} | {
    readonly dotnet: Package;
} | {
    readonly rust: Crate;
};

/** Source of the daemon executable. */
export type Binary = "present" | {
    readonly file: string;
};

/** Object storage bucket with optional sharing, public reads, expiration, and object locks. */
export type Bucket = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Expire objects after this many whole days. Omit to keep objects until deleted. */
    readonly expire?: Days;
    /** Prevent app credentials from deleting or replacing stored objects. Defaults to `false`. */
    readonly lock?: boolean;
    /** Shared bucket name. Omit to create a bucket private to the app. */
    readonly name?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Allow unauthenticated object reads. Listing and writes still require credentials. Defaults to `false`. */
    readonly public?: boolean;
};

/** Server at a provider, or an existing machine reached over SSH. */
export type Capacity = {
    readonly ssh: Ssh;
} | {
    readonly "digitalocean.droplet": import("#/providers/digitalocean").Droplet;
} | {
    readonly "aws.ec2": import("#/providers/aws").Ec2;
} | {
    readonly "azure.virtualMachine": import("#/providers/azure").VirtualMachine;
} | {
    readonly "google.compute": import("#/providers/google").Compute;
} | {
    readonly "hostinger.vps": import("#/providers/hostinger").Vps;
} | {
    readonly "incus.machine": import("#/providers/incus").Machine;
};

/** Build settings for a Rust crate and its executable. */
export type Crate = {
    /** Name of the executable to run in the image. */
    readonly bin?: string;
    /** Custom build command run after installing dependencies. Replaces the default build command. */
    readonly build?: readonly [string, ...ReadonlyArray<string>];
    /** Cache directories relative to the repository root, preserved between builds. */
    readonly cache?: ReadonlyArray<string>;
    /** Build environment. Every environment deploys the same build, so state values that differ between them as app settings. */
    readonly env?: { readonly [key: string]: string };
    /** Package folder, or a .NET project file, relative to the repository root. */
    readonly path: string;
};

/** PostgreSQL connection URI without a password, such as `postgresql://zirbana@state.internal/deployments?sslmode=verify-full`. */
export type DatabaseUrl = string;

/** Positive duration in whole 24-hour days, for policies such as bucket expiration. */
export type Days = string;

export type Delivery = {
    readonly "github.delivery": import("#/providers/github").Delivery;
};

/** Azure resource group or Incus storage pool that holds the disk. */
export type DiskPlacement = {
    readonly resourceGroup: string;
} | {
    readonly storagePool: string;
};

/** Position at which the provider attaches the disk. */
export type DiskSlot = {
    readonly device: string;
} | {
    readonly lun: number;
};

/** Configuration for Docker on the development computer. */
export type Docker = {
    /** Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default. */
    readonly cpus?: number;
    /** Memory for the Linux guest on macOS. Omit to use Lima's default. */
    readonly memory?: Size;
    /** Automatic Docker startup policy. Omit to start Docker on first use. */
    readonly start?: DockerStart;
};

/** Automatic Docker startup policy for the development computer. */
export type DockerStart = "login";

/** Positive duration with microsecond precision. Accepts compact values such as `2d`, `30s`, and `1h 30m`, as well as ISO 8601 values such as `PT30S`. A day is 24 hours. Use fixed units such as days or hours. */
export type Duration = string;

export type Edge = {
    readonly "cloudflare.tunnel": import("#/providers/cloudflare").Tunnel;
};

/** An extension name from the server catalog, optionally pinned to a PostgreSQL extension version. */
export type Extension = string | {
    readonly name: string;
    readonly version: string;
};

/** Static files served from the repository or from a build output directory. */
export type Files = {
    /** Directory to serve, relative to the repository root or the project built by `from`. */
    readonly folder: string;
    /** Source project that builds the files to serve. */
    readonly from?: Base;
};

/** OpenSSH host verification by pinned key or certificate authority. */
export type HostIdentity = {
    readonly hostKey: string;
} | {
    readonly hostAuthority: string;
};

/** Hosted service for a resource category. Regional offerings specify their own provider and region. */
export type HostedService = {
    readonly "aws.rds": import("#/providers/aws").Rds;
} | {
    readonly "azure.flexibleServer": import("#/providers/azure").FlexibleServer;
} | {
    readonly "google.cloudSql": import("#/providers/google").CloudSql;
} | {
    readonly "digitalocean.postgres": import("#/providers/digitalocean").Postgres;
} | {
    readonly "aws.objectStorage": ObjectStorage;
} | {
    readonly "digitalocean.spaces": ObjectStorage;
} | {
    readonly "cloudflare.objectStorage": Record<string, never>;
} | {
    readonly "doppler.project": Record<string, never>;
};

/** HTTP probe path with an optional port prefix, such as `/health` or `:9100/metrics`. */
export type HttpProbe = string;

/** Identity provider registration for an app or native client. */
export type Identity = {
    /** Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE. */
    readonly callback?: string;
    /** Redirect URIs for an optional separate native client. */
    readonly native?: ReadonlyArray<string>;
};

/** Prebuilt container image. */
export type Image = {
    /** Container image reference pinned by digest. */
    readonly reference: string;
};

/** Repository of an image registry without a tag or digest, such as `ghcr.io/acme/shop`. */
export type ImageRepository = string;

/** An IPv4 or IPv6 address with prefix length */
export type IpNet = Ipv4Net | Ipv6Net;

/** An IPv4 address with prefix length */
export type Ipv4Net = string;

/** An IPv6 address with prefix length */
export type Ipv6Net = string;

/** Isolated keys and channels on a shared key-value server. */
export type KeySpace = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
};

/** Readiness and shutdown settings for an application process. */
export type Lifecycle = {
    /** Readiness probe. A running process is ready by default unless its source supplies a probe. */
    readonly ready?: Ready;
    /** Shutdown signal and grace period. */
    readonly stop?: Stop;
};

/** When the engine removes a container. */
export type Lifetime = "ephemeral" | {
    readonly expiring: {
        /** Event that renews the container's lifetime. */
        readonly renew?: Renew;
        /** Lifetime before automatic removal. */
        readonly time: Duration;
    };
} | "stable";

/** Resource limits for a native service. */
export type Limits = {
    /** Maximum CPU allocation. */
    readonly cpus?: number;
    /** Maximum open file descriptors. */
    readonly files?: number;
    /** Maximum memory usage. */
    readonly memory?: Size;
};

/** Log file limits for a Docker container or a launchd job. */
export type Logs = {
    /** Maximum number of files including the active log. By default only the active log remains. */
    readonly maxFiles?: number;
    /** Log size before rotation. Defaults to 50 MB. */
    readonly maxSize?: Size;
};

/** SSH authentication, host verification, and connection settings. */
export type MachineConnection = {
    /** SSH algorithm preferences, ordered from most preferred to least preferred. */
    readonly algorithms?: SshAlgorithms;
    /** Expected SSH host key or certificate authority. Omit to record the host key on the first apply and require it on later connections. */
    readonly host?: HostIdentity;
    /** SSH login identity. Defaults to the private key stored under the machine name. */
    readonly identity?: SshIdentity;
    /** Machine in this environment to use as an SSH jump host. */
    readonly jump?: Machine;
    /** Interval of inactivity before sending an SSH keepalive. Defaults to 15 seconds. */
    readonly keepalive?: Duration;
    /** SSH port on a provider's server. Defaults to 22. */
    readonly port?: number;
    /** Use a private address reachable from the engine. Defaults to the kind of address the server has. */
    readonly private?: boolean;
    /** Maximum concurrent commands and streams on the connection. Defaults to workload demand, subject to the server's session limit. */
    readonly sessions?: number;
    /** Timeout for connecting and authenticating. Defaults to 30 seconds. */
    readonly timeout?: Duration;
    /** Consecutive unanswered keepalives before disconnecting. Defaults to 3. */
    readonly unanswered?: number;
    /** Login on a provider's server. Defaults to `root`. AWS, Azure and Google need the login their image or launch supplies. */
    readonly user?: string;
};

/** Private connectivity over an existing overlay network. */
export type Mesh = {
    readonly "tailscale.tailnet": {
        readonly credential?: string;
        readonly tailnet: string;
    };
} | {
    readonly "netbird.network": {
        readonly credential?: string;
        /** Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract. */
        readonly endpoint: string;
    };
};

/** Cloud provider, account, and location of the private network. */
export type NetworkProvider = {
    readonly "aws.vpc": {
        readonly credential?: string;
        readonly region: string;
    };
} | {
    readonly "azure.virtualNetwork": {
        readonly credential?: string;
        readonly region: string;
        readonly resourceGroup: string;
        readonly subscription: string;
    };
} | {
    readonly "digitalocean.vpc": {
        readonly credential?: string;
        readonly region: string;
    };
} | {
    readonly "google.vpc": {
        readonly credential?: string;
        readonly project: string;
    };
};

/** Regional hosted object storage configuration for app buckets. */
export type ObjectStorage = {
    /** Credential variable prefix for the provider account. */
    readonly credential?: string;
    /** Provider region for the bucket. */
    readonly region: string;
};

export type Origin = {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
};

export type Otlp = {
    /** Exact endpoint for this signal, including its complete path for OTLP over HTTP. */
    readonly endpoint: string;
    /** Transport for this signal. Inherits the collector protocol when omitted. */
    readonly protocol?: OtlpProtocol;
};

export type OtlpProtocol = "grpc" | "http/protobuf" | "http/json";

/** Build settings for a project of the repository. */
export type Package = {
    /** Custom build command run after installing dependencies. Replaces the default build command. */
    readonly build?: readonly [string, ...ReadonlyArray<string>];
    /** Cache directories relative to the repository root, preserved between builds. */
    readonly cache?: ReadonlyArray<string>;
    /** Build environment. Every environment deploys the same build, so state values that differ between them as app settings. */
    readonly env?: { readonly [key: string]: string };
    /** Package folder, or a .NET project file, relative to the repository root. */
    readonly path: string;
};

/** PostgreSQL database with its own connection settings, schema, and limits. */
export type Postgres = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** PostgreSQL extensions to install. List each extension once. */
    readonly extensions?: ReadonlyArray<Extension>;
    /** Limits for this database's use of its PostgreSQL server. */
    readonly limits?: PostgresLimits;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Folder of named SQL statements relative to the Node or Python app. Generation describes them in an isolated PostgreSQL database. */
    readonly queries?: string;
    /** Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration. */
    readonly settings?: { readonly [key: string]: SettingValue };
    /** Desired schema, specified by a SQL folder path or a schema configuration with allowed changes. */
    readonly structure?: string | Structure;
};

/** Connection and temporary disk space limits for one PostgreSQL database. */
export type PostgresLimits = {
    /** Extra direct connections reserved beyond one per app replica. Defaults to one. */
    readonly reservedConnections?: number;
    /** Percentage of free disk space available for temporary query files, divided among sessions. By default, all databases share half of the free space. */
    readonly tempFilePercent?: number;
};

export type PostgresStore = {
    /** Credential variable prefix for the login's password. */
    readonly credential?: string;
    readonly url: DatabaseUrl;
};

/** Application process or one-time task. Continuous processes restart after exit. */
export type Process = {
    /** CPUs requested and limited per replica. Omit for no limit. */
    readonly cpus?: number;
    /** Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command. */
    readonly entry?: readonly [string, ...ReadonlyArray<string>];
    /** Number of GPUs required per replica. Omit to request none. */
    readonly gpus?: number;
    /** Readiness criteria and shutdown behavior. */
    readonly keep?: Lifecycle;
    /** Memory requested and limited per replica. Omit for no limit. */
    readonly memory?: Size;
    /** Listening port used by routes and portless readiness probes. Static file servers default to 8787. Tasks cannot listen on a port. */
    readonly port?: number;
    /** What runs the command: `continuous`, `release` for once before each release starts, or `seed` for once on a new database of this app. */
    readonly run?: "continuous" | "release" | {
        readonly seed: string | {
            readonly postgres: Postgres;
        };
    };
};

/** Address of an app's process, such as `app:shop/process:web`. */
export type ProcessReference = App | ProcessHandle;

/** Job queue. A name lets another app receive its jobs. A queue without a name belongs to its app. */
export type Queue = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one. */
    readonly database?: string | {
        readonly postgres: Postgres;
    };
    /** Name shared by sending and receiving apps. */
    readonly name?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Retention of completed and dead-letter jobs. Defaults to 7 days. */
    readonly retention?: Duration;
};

/** When a started workload counts as ready: on the word of systemd's notify protocol, or once a probe answers. */
export type Ready = "notify" | {
    readonly http: HttpProbe;
    readonly within?: Duration;
} | {
    readonly tcp: number;
    readonly within?: Duration;
} | {
    readonly exec: readonly [string, ...ReadonlyArray<string>];
    readonly within?: Duration;
};

/** Receiver for a named queue. Jobs run in the app's chosen PostgreSQL database. */
export type Receive = {
    /** The app's PostgreSQL request for processing jobs. State it when the app has more than one. */
    readonly database?: string | {
        readonly postgres: Postgres;
    };
    /** Named queue this app receives from. */
    readonly queue: Queue;
};

/** Events that renew the lifetime of an expiring container. */
export type Renew = "activity";

/** Number of copies, or `each` for one on every eligible machine. */
export type Replicas = "each" | number;

/** Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend. */
export type Request = {
    readonly postgres: Postgres;
} | {
    readonly bucket: Bucket;
} | {
    readonly cache: KeySpace;
} | {
    readonly kv: KeySpace;
} | {
    readonly stream: Stream;
} | {
    readonly queue: Queue;
} | {
    readonly receive: Receive;
} | {
    readonly identity: Identity;
} | {
    readonly process: ProcessReference;
};

/** Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category. */
export type ResourceKind = "postgres" | "bucket" | "cache" | "kv" | "stream" | "identity";

/** Restart policy after a daemon or container exits. */
export type Restart = "never" | "on-failure" | "always";

export type S3Compatible = {
    readonly bucket: string;
    /** Credential variable prefix for the S3-compatible store. */
    readonly credential?: string;
    readonly endpoint: string;
    readonly region: string;
};

/** Scheduling mode for environment workloads. */
export type Scheduling = "machine" | "cluster";

export type SchemaRisk = "drop-schema" | "drop-table" | "drop-column" | "drop-sequence" | "drop-type" | "alter-column-type" | "restart-sequence";

/** User or system service manager scope. */
export type Scope = "user" | "system";

/** Self-hosted service implementation that replaces the default for its category. */
export type SelfHostedService = "redis" | "rustfs";

/** Application setting supplied as a plain value or retrieved from the secret store. */
export type Setting = {
    readonly secret: Record<string, never>;
} | SettingValue;

/** Text, a whole number or a boolean. */
export type SettingValue = string | number | boolean;

/** Shutdown signal name without the `SIG` prefix. */
export type Signal = "HUP" | "INT" | "QUIT" | "KILL" | "USR1" | "USR2" | "TERM" | "WINCH";

/** Positive byte count. Accepts bytes or SI and IEC units such as `50 MB` and `8GiB`. */
export type Size = string;

/** Disk to capture. For a snapshot that already exists, a machine in its account and location also locates it. */
export type SnapshotSource = Disk | Machine;

/** Application source to build, static files to serve, or an existing container image. */
export type Source = {
    readonly files: Files;
} | {
    readonly image: Image;
} | Base;

/** Existing machine reached over SSH. The login user must have passwordless sudo. By default, use the private key stored under the machine name. */
export type Ssh = {
    /** Hostname or IP address of the SSH server. */
    readonly host: string;
    /** SSH port. Defaults to 22. */
    readonly port?: number;
    /** SSH username. Defaults to `root`. */
    readonly user?: string;
};

/** SSH algorithm preferences by category. Empty lists use the engine defaults. */
export type SshAlgorithms = {
    readonly cipher?: ReadonlyArray<string>;
    readonly compression?: ReadonlyArray<string>;
    readonly hostKey?: ReadonlyArray<string>;
    readonly keyExchange?: ReadonlyArray<string>;
    readonly mac?: ReadonlyArray<string>;
};

/** Alternative SSH credentials for signing in to the machine. */
export type SshIdentity = {
    readonly sshAgent: {
        /** OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent. */
        readonly key?: string;
        /** SSH agent socket path. Defaults to `SSH_AUTH_SOCK`. */
        readonly socket?: string;
    };
} | {
    readonly sshCertificate: {
        /** Contents of the OpenSSH user certificate file, usually named `-cert.pub`. */
        readonly certificate: string;
    };
};

/** When a daemon or container starts. */
export type Start = "boot" | "login" | "manual";

/** Shutdown signal and time before forced termination. */
export type Stop = {
    /** Initial shutdown signal. Defaults to `TERM` or the container image's stop signal. */
    readonly signal?: Signal;
    /** Grace period before forced termination. Defaults to 10 seconds. */
    readonly within?: Duration;
};

export type StorageDisposition = "retain" | "delete";

/** Existing store for remote state or backups. */
export type Store = {
    readonly "aws.s3": import("#/providers/aws").S3;
} | {
    readonly "cloudflare.r2": AccountBucket;
} | {
    readonly "backblaze.b2": AccountBucket;
} | {
    readonly "google.storage": AccountBucket;
} | {
    readonly "azure.blob": import("#/providers/azure").Blob;
} | {
    readonly s3Compatible: S3Compatible;
} | {
    readonly postgresStore: PostgresStore;
};

/** A stream with separate retained history and an optional transactional publishing database. */
export type Stream = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** The app's PostgreSQL request it publishes from. Omit to use the app's only PostgreSQL request. */
    readonly database?: string | {
        readonly postgres: Postgres;
    };
    /** Entries per partition. Retention removes whole partitions. Defaults to 200,000. */
    readonly partition?: number;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Retention for unread entries. Defaults to 7 days. */
    readonly retention?: Duration;
    /** Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit. */
    readonly size?: Size;
};

/** SQL schema directory and reconciliation options. */
export type Structure = {
    /** Kinds of potentially destructive changes permitted when reconciling this database. */
    readonly allow?: ReadonlyArray<SchemaRisk>;
    /** SQL directory relative to the application source. */
    readonly folder: string;
    /** Maximum wait to acquire a statement lock before retrying. Defaults to 3 seconds. */
    readonly lockTimeout?: Duration;
};

/** Startup, restart, readiness, and shutdown settings for a daemon or container. */
export type Supervision = {
    /** Maximum number of start attempts. Unlimited by default. */
    readonly attempts?: Attempts;
    /** Readiness probe. A daemon or container is ready at startup by default. */
    readonly ready?: Ready;
    /** Restart policy after exit. Daemons restart after failure, persistent containers restart after any exit, and ephemeral containers run once by default. */
    readonly restart?: Restart;
    /** Start automatically at login for user daemons and at boot for system daemons and persistent containers. Ephemeral containers start on request. */
    readonly start?: Start;
    /** Shutdown signal and grace period. */
    readonly stop?: Stop;
};

export type Visibility = "public" | "private";

/** DNS zone at its provider. Without `existing` or `adopt`, the engine reads the zone the account serves for this domain. */
export type Zone = {
    readonly "cloudflare.zone": import("#/providers/cloudflare").Zone;
} | {
    readonly "digitalocean.zone": import("#/providers/digitalocean").Zone;
} | {
    readonly "aws.route53": import("#/providers/aws").Zone;
} | {
    readonly "google.dns": import("#/providers/google").Zone;
} | {
    readonly "azure.dns": import("#/providers/azure").Zone;
} | {
    readonly externalZone: {
        /** Domain of the zone. The document writes it as `zone:<domain>`. */
        readonly id: `zone:${string}`;
    };
};

declare class Acme {
    private readonly [declaration]: true;
    /** The ACME directory URL over HTTPS. Omit it to use the ingress provider's default. */
    readonly directory?: string;
    /** Contact address for the ACME account. */
    readonly email: string;
}

/** Deployable application with a source, processes, resource requests, and settings. */
declare class App {
    private readonly [declaration]: true;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Unique app name within the backend other than `pg`. The document writes it as `app:<name>`. */
    readonly id: `app:${string}`;
    /** Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process. */
    readonly processes?: { readonly [key: string]: ProcessHandle };
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Resource and process requests keyed by the names the app uses to access them. */
    readonly resources?: { readonly [key: string]: Request | App | ProcessHandle };
    /** Application settings keyed by name. Plain values can be overridden per environment. */
    readonly settings?: { readonly [key: string]: Setting };
    /** Application build input, static files, or prebuilt image. */
    readonly source: Source;
}

/** Deployable application with a source, processes, resource requests, and settings. */
declare class AppWith<Processes extends string, Resources extends string, Settings extends { readonly [key: string]: Setting }> extends App {
    /** Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process. */
    readonly processes: { readonly [Key in Processes]: ProcessHandle };
    /** Resource and process requests keyed by the names the app uses to access them. */
    readonly resources: { readonly [Key in Resources]: Request | App | ProcessHandle };
    /** Application settings keyed by name. Plain values can be overridden per environment. */
    readonly settings: Settings;
}

/** Bucket and schedule for database recovery copies. */
declare class Backups {
    private readonly [declaration]: true;
    /** Copies to take while the engine keeps running. Omit to take copies on request. */
    readonly schedule?: BackupSchedule;
    /** Existing bucket, separate from the backend's state. */
    readonly store: Store;
}

/** Standalone Docker container with its own lifetime and restart policy. */
declare class Container {
    private readonly [declaration]: true;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Command arguments replacing the image's default command. The image entry point still runs. */
    readonly command?: readonly [string, ...ReadonlyArray<string>];
    /** Environment variables passed to the container. */
    readonly env?: { readonly [key: string]: string };
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Unique container name within its environment. The document writes it as `container:<name>`. */
    readonly id: `container:${string}`;
    /** Container image reference. */
    readonly image: string;
    /** Startup, restart, readiness, and shutdown settings. */
    readonly keep?: Supervision;
    /** Container removal policy. Defaults to `stable`. */
    readonly lifetime?: Lifetime;
    /** Rotation policy for Docker's `json-file` logging driver. */
    readonly logs?: Logs;
    /** Listening port used by routes and readiness probes that omit a port. */
    readonly port?: number;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

/** Native service managed by launchd on macOS or systemd on Linux. */
declare class Daemon {
    private readonly [declaration]: true;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Daemons that must start before this one. */
    readonly after?: ReadonlyArray<Daemon>;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Executable source. Defaults to a program already installed on the host. */
    readonly binary?: Binary;
    /** Executable and command arguments. */
    readonly command: readonly [string, ...ReadonlyArray<string>];
    /** Working directory. Defaults to the engine directory for the service's scope. */
    readonly cwd?: string;
    /** Process environment. The default `PATH` is used unless overridden here. */
    readonly env?: { readonly [key: string]: string };
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Unique daemon name within its environment. The document writes it as `daemon:<name>`. */
    readonly id: `daemon:${string}`;
    /** Startup, restart, readiness, and shutdown settings. */
    readonly keep?: Supervision;
    /** Resource limits for the daemon. */
    readonly limits?: Limits;
    /** File limits for launchd on macOS. Omit on Linux, where the journal controls retention. */
    readonly logs?: Logs;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Service manager scope. Defaults to the user scope locally and system scope in named environments. */
    readonly scope?: Scope;
    /** Username for a system service. Defaults to `root`. */
    readonly user?: string;
}

/** Block storage that outlives its machine. */
declare class Disk {
    private readonly [declaration]: true;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Credential variable prefix for the disk. Omit to use the account selected by `on`. */
    readonly credential?: string;
    /** Keep the disk in the machine's location without attaching it. */
    readonly detached?: boolean;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Unique disk name within its environment. The document writes it as `disk:<name>`. */
    readonly id: `disk:${string}`;
    /** Machine to attach the disk to. It also selects the provider account and location. */
    readonly on: Machine;
    readonly placement?: DiskPlacement;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Capacity. Required for a new disk. A larger size grows the disk. */
    readonly size?: Size;
    readonly slot?: DiskSlot;
    /** Snapshot whose contents a new disk starts with. */
    readonly snapshot?: DiskSnapshot;
}

/** Point-in-time copy of a disk. */
declare class DiskSnapshot {
    private readonly [declaration]: true;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Credential variable prefix for the snapshot. Omit to use the account selected by `source`. */
    readonly credential?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Unique snapshot name within its environment. The document writes it as `snapshot:<name>`. */
    readonly id: `snapshot:${string}`;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    readonly source: SnapshotSource;
}

/** Deployment environment with its own machines, services, application settings, and routes. */
declare class Environment {
    private readonly [declaration]: true;
    /** Public addresses owned independently of any machine. */
    readonly addresses?: ReadonlyArray<ReservedAddress>;
    /** Nonempty list of apps to run in this environment. Omit to run every app in the backend. */
    readonly apps?: readonly [App, ...ReadonlyArray<App>];
    /** Destination and schedule of database recovery copies. */
    readonly backup?: Backups;
    /** Containers deployed in this environment. */
    readonly containers?: ReadonlyArray<Container>;
    /** Programs to run under the host service manager. */
    readonly daemons?: ReadonlyArray<Daemon>;
    /** Disks owned independently of any machine. */
    readonly disks?: ReadonlyArray<Disk>;
    /** Hosted service overrides by resource category. Categories omitted here inherit the backend defaults. */
    readonly hosted?: ReadonlyArray<HostedService>;
    /** Unique environment name within the backend other than `local`. The document writes it as `environment:<name>`. */
    readonly id: `environment:${string}`;
    /** Images captured from machines. */
    readonly images?: ReadonlyArray<MachineImage>;
    /** Stable entry point for routes in this environment. */
    readonly ingress?: Ingress;
    /** Named service instances that can serve requests from more than one app. */
    readonly instances?: ReadonlyArray<Instance>;
    /** Label added to route subdomains so environments can share a DNS zone. */
    readonly label?: string;
    /** Machines available to this environment. Each machine belongs to one environment. */
    readonly machines?: ReadonlyArray<Machine>;
    /** Private address spaces, subnet membership and static routes. Each network has its own routing table. */
    readonly networks?: ReadonlyArray<Vpc>;
    /** Settings and native resources of one app that differ in this environment. */
    readonly overrides?: ReadonlyArray<Override>;
    /** Explicit workload and service placement rules. Omit a rule to let the engine choose placement. */
    readonly place?: ReadonlyArray<Place>;
    /** Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default. */
    readonly postgres?: { readonly [key: string]: SettingValue };
    /** Prometheus endpoints to scrape while observing the environment. */
    readonly prometheus?: ReadonlyArray<Scrape>;
    /** Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`. */
    readonly registry?: ImageRepository;
    /** Recorded machines to retire explicitly. Removing a machine from `machines` leaves it in place. */
    readonly retireMachines?: ReadonlyArray<RetireMachine>;
    /** Explicit hostname and path mappings for app processes, containers, and identity endpoints. */
    readonly routes?: ReadonlyArray<Route>;
    /** Scheduling mode. The current engine supports `machine`, which runs workloads on Docker Engine. */
    readonly scheduling?: Scheduling;
    /** Secrets configuration name. Defaults to the environment name. */
    readonly secretConfig?: string;
    /** Overrides for default self-hosted service implementations. */
    readonly selfHosted?: ReadonlyArray<SelfHostedService>;
    /** Copies of disks. */
    readonly snapshots?: ReadonlyArray<DiskSnapshot>;
    /** Override the telemetry collector for this environment. */
    readonly telemetry?: Telemetry;
    /** Docker volumes that outlive the containers using them. */
    readonly volumes?: ReadonlyArray<Volume>;
    /** Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it. */
    readonly zone?: Zone;
}

declare class Ingress {
    private readonly [declaration]: true;
    /** Stable IPv4 and IPv6 addresses. An empty list asks for the machine's observed public addresses. */
    readonly addresses?: ReadonlyArray<string>;
    readonly certificates?: Acme;
    /** The machine holding the stable route endpoint. */
    readonly machine: Machine;
    /** Time to live for managed DNS records, in seconds. */
    readonly ttl?: number;
}

/** Named service instance. Assign resources to it with `serves` and select its machine with a placement rule. */
declare class Instance {
    private readonly [declaration]: true;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Hosted service that runs this instance. Omit to use the environment's hosted service for the category, or its machines. */
    readonly hosted?: HostedService;
    /** Unique instance name within its environment. The document writes it as `instance:<name>`. */
    readonly id: `instance:${string}`;
    /** Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider. */
    readonly major?: number;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. Named queues with their own database can be assigned to PostgreSQL. */
    readonly serves?: readonly [App | {
        readonly queue: Queue;
    }, ...ReadonlyArray<App | {
        readonly queue: Queue;
    }>];
    /** Resource category this instance serves, such as `postgres` or `bucket`. */
    readonly service: ResourceKind;
    /** Volume holding the data of a self-hosted instance. Selecting a volume is unavailable. */
    readonly volume?: Volume;
}

/** Development configuration for the computer running the engine. */
declare class Local {
    private readonly [declaration]: true;
    /** Containers to run on the development computer. */
    readonly containers?: ReadonlyArray<Container>;
    /** Programs to run under the development computer's service manager. */
    readonly daemons?: ReadonlyArray<Daemon>;
    /** Docker startup and macOS Linux guest settings. */
    readonly docker?: Docker;
    /** Named local service instances. Individual requests without an assignment get their own instance. */
    readonly instances?: ReadonlyArray<Instance>;
    /** Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default. */
    readonly postgres?: { readonly [key: string]: SettingValue };
    /** Overrides for default self-hosted service implementations on the development computer. */
    readonly selfHosted?: ReadonlyArray<SelfHostedService>;
    /** Docker volumes that outlive the containers using them. */
    readonly volumes?: ReadonlyArray<Volume>;
}

/** Machine available for deployment in an environment. */
declare class Machine {
    private readonly [declaration]: true;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Server at a provider, or an existing machine reached over SSH. */
    readonly capacity: Capacity;
    /** SSH login, authentication, host verification, routing, and connection settings. */
    readonly connection?: MachineConnection;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Unique machine name within the backend. The document writes it as `machine:<name>`. */
    readonly id: `machine:${string}`;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

/** Machine image captured from a boot disk. */
declare class MachineImage {
    private readonly [declaration]: true;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Unique image name within its environment. The document writes it as `image:<name>`. */
    readonly id: `image:${string}`;
    /** Stopped machine whose boot disk becomes the image. For an image that already exists, any machine in its account and location. */
    readonly machine: Machine;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

declare class Nat {
    private readonly [declaration]: true;
    /** An allocated, unassigned public IPv4 address from the provider account. */
    readonly address?: string;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** DigitalOcean NAT gateway size. Required when creating a gateway. */
    readonly size?: number;
}

/** Values of one app that differ in an environment. */
declare class Override {
    private readonly [declaration]: true;
    /** App receiving the overrides. */
    readonly app: App;
    /** Databases and buckets made elsewhere on the server that serves the app, by the app's resource key. `existing` gives the app a login and changes nothing else. `adopt` takes over the object and the login with its name. */
    readonly resources?: { readonly [key: string]: Origin };
    /** Replacement values keyed by the app's plain setting names. */
    readonly settings?: { readonly [key: string]: SettingValue };
}

/** Placement rule for a workload or service instance, including its eligible machines and replica count. */
declare class Place {
    private readonly [declaration]: true;
    /** Eligible machines. Omit to use every machine in the environment. */
    readonly on?: Machine | ReadonlyArray<Machine>;
    /** Copies of a continuous process. Defaults to 1. Other workloads support one copy. Hosted services manage their own replicas. */
    readonly replicas?: Replicas;
    /** Process, container, daemon, named instance, or resource category to place. */
    readonly workload: ResourceKind | App | ProcessHandle | Container | Daemon | Instance;
}

/** Public address that outlives its machine. */
declare class ReservedAddress {
    private readonly [declaration]: true;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Credential variable prefix for the address. Omit to use the account selected by `on`. */
    readonly credential?: string;
    /** Reserve the address in the machine's location without assigning it. */
    readonly detached?: boolean;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Address family of a new address. Defaults to IPv4. */
    readonly family?: AddressFamily;
    /** Unique address name within its environment. The document writes it as `address:<name>`. */
    readonly id: `address:${string}`;
    /** Provider network interface ID. Specify it when the machine has no unique primary interface. */
    readonly interface?: string;
    /** Machine to assign the address to. It also selects the provider account and location. */
    readonly on: Machine;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Azure resource group for the public address. Omit elsewhere. */
    readonly resourceGroup?: string;
}

declare class RetireMachine {
    private readonly [declaration]: true;
    /** Account and location of the server to retire. */
    readonly capacity: Capacity;
    readonly machine: Machine;
    /** Provider-assigned ID of the server to retire. The environment must already manage it. */
    readonly providerId: string;
    readonly storage?: StorageDisposition;
}

/** Map a hostname and path to an app process, container, or identity endpoint. */
declare class Route {
    private readonly [declaration]: true;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    readonly edge?: Edge;
    /** URL path prefix that matches the path and its descendants. Defaults to `/`. */
    readonly path?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Subdomain within the DNS zone. Defaults to the zone apex for workloads and `auth` for identity. */
    readonly subdomain?: string;
    /** Process, container, or identity endpoint that receives matching requests. */
    readonly target: "identity" | App | ProcessHandle | Container;
    /** Time the reverse proxy waits for an upstream response. Omit to use the proxy's default. */
    readonly timeout?: Duration;
    readonly visibility?: Visibility;
    /** DNS zone override for this route. Defaults to the environment's zone. */
    readonly zone?: Zone;
}

/** An application or service endpoint that publishes Prometheus metrics in this environment. */
declare class Scrape {
    private readonly [declaration]: true;
    /** Exact HTTP or HTTPS metrics endpoint, including its path. */
    readonly endpoint: string;
    /** Maximum response size to ingest from this endpoint. */
    readonly maximum?: Size;
    /** Name identifying the service in the captured metrics. */
    readonly service: string;
    /** Time allowed for one scrape before recording the endpoint as unavailable. */
    readonly timeout?: Duration;
}

declare class StaticRoute {
    private readonly [declaration]: true;
    readonly to: IpNet;
    /** The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet. */
    readonly via: Machine;
}

declare class Subnet {
    private readonly [declaration]: true;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    readonly cidr: IpNet;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Provider availability zone or region for this subnet. */
    readonly location?: string;
    readonly machines?: ReadonlyArray<Machine>;
    /** DigitalOcean NAT gateway for outbound traffic from this IPv4 subnet. */
    readonly nat?: Nat;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    readonly routes?: ReadonlyArray<StaticRoute>;
}

declare class Telemetry {
    private readonly [declaration]: true;
    /** Collector base URL. HTTP exporters append the path for each signal. */
    readonly endpoint: string;
    readonly logs?: Otlp;
    readonly metrics?: Otlp;
    /** Export transport. Defaults to OTLP over HTTP with binary protobuf. */
    readonly protocol?: OtlpProtocol;
    /** Maximum export request size. Defaults to 64 MiB. */
    readonly request?: Size;
    /** Maximum collector response size. Defaults to 4 MiB. */
    readonly response?: Size;
    readonly traces?: Otlp;
}

/** Docker volume that outlives the containers using it. Declared volumes are unavailable. */
declare class Volume {
    private readonly [declaration]: true;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Unique volume name within its environment. The document writes it as `volume:<name>`. */
    readonly id: `volume:${string}`;
    /** Machine holding the volume. Omit to use the machine of the workload that mounts it. */
    readonly on?: Machine;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
}

/** Private address space with its subnets and routes. */
declare class Vpc {
    private readonly [declaration]: true;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Nonoverlapping IPv4 or IPv6 CIDR blocks for the network. */
    readonly blocks: readonly [IpNet, ...ReadonlyArray<IpNet>];
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Unique network name within its environment. The document writes it as `network:<name>`. */
    readonly id: `network:${string}`;
    /** Source CIDRs for public SSH on a virtual network this environment creates. Required when a machine in the network exposes SSH. */
    readonly operators?: ReadonlyArray<IpNet>;
    /** Other networks in this environment to peer with. Declare each peering once. */
    readonly peers?: ReadonlyArray<Vpc>;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    readonly provider?: NetworkProvider;
    readonly subnets?: ReadonlyArray<Subnet>;
}

/** Application process or one-time task. Continuous processes restart after exit. */
declare class ProcessHandle {
    private readonly [declaration]: true;
    /** CPUs requested and limited per replica. Omit for no limit. */
    readonly cpus?: number;
    /** Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command. */
    readonly entry?: readonly [string, ...ReadonlyArray<string>];
    /** Number of GPUs required per replica. Omit to request none. */
    readonly gpus?: number;
    /** Readiness criteria and shutdown behavior. */
    readonly keep?: Lifecycle;
    /** Memory requested and limited per replica. Omit for no limit. */
    readonly memory?: Size;
    /** Listening port used by routes and portless readiness probes. Static file servers default to 8787. Tasks cannot listen on a port. */
    readonly port?: number;
    /** What runs the command: `continuous`, `release` for once before each release starts, or `seed` for once on a new database of this app. */
    readonly run?: "continuous" | "release" | {
        readonly seed: string | {
            readonly postgres: Postgres;
        };
    };
}

export type { Acme, App, AppWith, Backups, Container, Daemon, Disk, DiskSnapshot, Environment, Ingress, Instance, Local, Machine, MachineImage, Nat, Override, Place, ReservedAddress, RetireMachine, Route, Scrape, StaticRoute, Subnet, Telemetry, Volume, Vpc, ProcessHandle };

/** @param email Contact address for the ACME account. */
export function acme(email: string, options?: Omit<Acme, "email">): Acme;
export function acme(...stated: unknown[]): unknown {
    return build({"builder":"acme","kind":"acme","arguments":["email"]}, stated);
}

/**
 * Deployable application with a source, processes, resource requests, and settings.
 *
 * @param name Unique app name within the backend other than `pg`. The document writes it as `app:<name>`.
 * @param source Application build input, static files, or prebuilt image.
 */
export function app<Processes extends string = never, Resources extends string = never, Settings extends NonNullable<App["settings"]> = Record<never, never>>(name: string, source: Source, options?: Omit<App, "id" | "source" | "processes" | "resources" | "settings"> & {
    /** Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process. */
    readonly processes?: { readonly [Key in Processes]: Process };
    /** Resource and process requests keyed by the names the app uses to access them. */
    readonly resources?: { readonly [Key in Resources]: Request | App | ProcessHandle };
    /** Application settings keyed by name. Plain values can be overridden per environment. */
    readonly settings?: Settings;
}): AppWith<Processes, Resources, Settings>;
export function app(...stated: unknown[]): unknown {
    return build({"builder":"app","kind":"app","arguments":["id","source"],"identity":["id","app"],"converted":{"processes":{"children":{"kind":"process","implied":"web","field":"processes","row":"Process","builder":"app"}},"resources":{"linked":{"tag":"process","shape":"Request","child":{"kind":"process","implied":"web","field":"processes","row":"Process","builder":"app"}}}}}, stated);
}

export type BackendDeclaration = App | Environment | Local | Telemetry;

export type BackendOptions = Omit<Backend, "backend" | "apps" | "environments" | "local" | "schema" | "telemetry"> & import("#/values").Undeclared;

/**
 * Backend definition containing apps, environments, and defaults shared across deployments.
 *
 * @param backend Backend name used to identify its deployments and resources.
 * @param declarations What it holds, as the builders return it, and one object with its options.
 */
export function backend(backend: string, ...declarations: (BackendDeclaration | BackendOptions)[]): Backend;
export function backend(...stated: unknown[]): unknown {
    return build({"builder":"backend","kind":"backend","arguments":["backend"],"constants":{"schema":"0.0.0"},"declarations":{"app":["apps"],"environment":["environments"],"local":"local","telemetry":"telemetry"}}, stated);
}

/**
 * Bucket and schedule for database recovery copies.
 *
 * @param store Existing bucket, separate from the backend's state.
 */
export function backups(store: Store, options?: Omit<Backups, "store">): Backups;
export function backups(...stated: unknown[]): unknown {
    return build({"builder":"backups","kind":"backups","arguments":["store"]}, stated);
}

/**
 * A package folder of a Node project locked by pnpm, npm, Yarn or Bun.
 *
 * @param path Package folder, or a .NET project file, relative to the repository root.
 */
export function node(path: string, options?: Omit<Package, "path">): {
    readonly node: Package;
};
export function node(...stated: unknown[]): unknown {
    return build({"builder":"node","kind":"Base","tag":"node","arguments":["path"]}, stated);
}

/**
 * A project folder of a uv workspace.
 *
 * @param path Package folder, or a .NET project file, relative to the repository root.
 */
export function python(path: string, options?: Omit<Package, "path">): {
    readonly python: Package;
};
export function python(...stated: unknown[]): unknown {
    return build({"builder":"python","kind":"Base","tag":"python","arguments":["path"]}, stated);
}

/**
 * A .NET project file.
 *
 * @param path Package folder, or a .NET project file, relative to the repository root.
 */
export function dotnet(path: string, options?: Omit<Package, "path">): {
    readonly dotnet: Package;
};
export function dotnet(...stated: unknown[]): unknown {
    return build({"builder":"dotnet","kind":"Base","tag":"dotnet","arguments":["path"]}, stated);
}

/**
 * A crate folder of a Cargo workspace.
 *
 * @param path Package folder, or a .NET project file, relative to the repository root.
 */
export function rust(path: string, options?: Omit<Crate, "path">): {
    readonly rust: Crate;
};
export function rust(...stated: unknown[]): unknown {
    return build({"builder":"rust","kind":"Base","tag":"rust","arguments":["path"]}, stated);
}

/** Upload an executable from the specified file path. */
export function binary(file: string): {
    readonly file: string;
};
export function binary(...stated: unknown[]): unknown {
    return build({"builder":"binary","kind":"Binary","arguments":["file"]}, stated);
}

/** Existing machine reached over SSH. */
export function ssh(options: Ssh): {
    readonly ssh: Ssh;
};
export function ssh(...stated: unknown[]): unknown {
    return build({"builder":"ssh","kind":"Capacity","tag":"ssh"}, stated);
}

/**
 * Standalone Docker container with its own lifetime and restart policy.
 *
 * @param name Unique container name within its environment. The document writes it as `container:<name>`.
 */
export function container(name: string, options: Omit<Container, "id">): Container;
export function container(...stated: unknown[]): unknown {
    return build({"builder":"container","kind":"container","arguments":["id"],"identity":["id","container"]}, stated);
}

/**
 * Native service managed by launchd on macOS or systemd on Linux.
 *
 * @param name Unique daemon name within its environment. The document writes it as `daemon:<name>`.
 */
export function daemon(name: string, options: Omit<Daemon, "id">): Daemon;
export function daemon(...stated: unknown[]): unknown {
    return build({"builder":"daemon","kind":"daemon","arguments":["id"],"identity":["id","daemon"]}, stated);
}

/**
 * Block storage that outlives its machine.
 *
 * @param name Unique disk name within its environment. The document writes it as `disk:<name>`.
 */
export function disk(name: string, options: Omit<Disk, "id">): Disk;
export function disk(...stated: unknown[]): unknown {
    return build({"builder":"disk","kind":"disk","arguments":["id"],"identity":["id","disk"]}, stated);
}

/**
 * Point-in-time copy of a disk.
 *
 * @param name Unique snapshot name within its environment. The document writes it as `snapshot:<name>`.
 */
export function diskSnapshot(name: string, source: SnapshotSource, options?: Omit<DiskSnapshot, "id" | "source">): DiskSnapshot;
export function diskSnapshot(...stated: unknown[]): unknown {
    return build({"builder":"diskSnapshot","kind":"diskSnapshot","arguments":["id","source"],"identity":["id","snapshot"]}, stated);
}

export type EnvironmentDeclaration = ReservedAddress | Backups | Container | Daemon | Disk | MachineImage | Ingress | Instance | Machine | Vpc | Override | Place | Scrape | RetireMachine | Route | DiskSnapshot | Telemetry | Volume;

export type EnvironmentOptions = Omit<Environment, "id" | "addresses" | "backup" | "containers" | "daemons" | "disks" | "images" | "ingress" | "instances" | "machines" | "networks" | "overrides" | "place" | "prometheus" | "retireMachines" | "routes" | "snapshots" | "telemetry" | "volumes"> & import("#/values").Undeclared;

/**
 * Deployment environment with its own machines, services, application settings, and routes.
 *
 * @param name Unique environment name within the backend other than `local`. The document writes it as `environment:<name>`.
 * @param declarations What it holds, as the builders return it, and one object with its options.
 */
export function environment(name: string, ...declarations: (EnvironmentDeclaration | EnvironmentOptions)[]): Environment;
export function environment(...stated: unknown[]): unknown {
    return build({"builder":"environment","kind":"environment","arguments":["id"],"identity":["id","environment"],"declarations":{"backups":"backup","container":["containers"],"daemon":["daemons"],"disk":["disks"],"diskSnapshot":["snapshots"],"ingress":"ingress","instance":["instances"],"machine":["machines"],"machineImage":["images"],"override":["overrides"],"place":["place"],"reservedAddress":["addresses"],"retireMachine":["retireMachines"],"route":["routes"],"scrape":["prometheus"],"telemetry":"telemetry","volume":["volumes"],"vpc":["networks"]}}, stated);
}

export type IngressDeclaration = Acme;

export type IngressOptions = Omit<Ingress, "machine" | "certificates"> & import("#/values").Undeclared;

/**
 * @param machine The machine holding the stable route endpoint.
 * @param declarations What it holds, as the builders return it, and one object with its options.
 */
export function ingress(machine: Machine, ...declarations: (IngressDeclaration | IngressOptions)[]): Ingress;
export function ingress(...stated: unknown[]): unknown {
    return build({"builder":"ingress","kind":"ingress","arguments":["machine"],"declarations":{"acme":"certificates"}}, stated);
}

/**
 * Named service instance. Assign resources to it with `serves` and select its machine with a placement rule.
 *
 * @param service Resource category this instance serves, such as `postgres` or `bucket`.
 * @param name Unique instance name within its environment. The document writes it as `instance:<name>`.
 */
export function instance(service: ResourceKind, name: string, options?: Omit<Instance, "service" | "id">): Instance;
export function instance(...stated: unknown[]): unknown {
    return build({"builder":"instance","kind":"instance","arguments":["service","id"],"identity":["id","instance"]}, stated);
}

/**
 * Remove when the lifetime expires. The renewal rule can extend it.
 *
 * @param time Lifetime before automatic removal.
 */
export function expiring(time: Duration, options?: {
    /** Event that renews the container's lifetime. */
    readonly renew?: Renew;
}): {
    readonly expiring: {
        /** Event that renews the container's lifetime. */
        readonly renew?: Renew;
        /** Lifetime before automatic removal. */
        readonly time: Duration;
    };
};
export function expiring(...stated: unknown[]): unknown {
    return build({"builder":"expiring","kind":"Lifetime","tag":"expiring","arguments":["time"]}, stated);
}

export type LocalDeclaration = Container | Daemon | Instance | Volume;

export type LocalOptions = Omit<Local, "containers" | "daemons" | "instances" | "volumes"> & import("#/values").Undeclared;

/**
 * Development configuration for the computer running the engine.
 *
 * @param declarations What it holds, as the builders return it, and one object with its options.
 */
export function local(...declarations: (LocalDeclaration | LocalOptions)[]): Local;
export function local(...stated: unknown[]): unknown {
    return build({"builder":"local","kind":"local","declarations":{"container":["containers"],"daemon":["daemons"],"instance":["instances"],"volume":["volumes"]}}, stated);
}

/**
 * Machine available for deployment in an environment.
 *
 * @param name Unique machine name within the backend. The document writes it as `machine:<name>`.
 * @param capacity Server at a provider, or an existing machine reached over SSH.
 */
export function machine(name: string, capacity: Capacity, options?: Omit<Machine, "id" | "capacity">): Machine;
export function machine(...stated: unknown[]): unknown {
    return build({"builder":"machine","kind":"machine","arguments":["id","capacity"],"identity":["id","machine"]}, stated);
}

/**
 * Machine image captured from a boot disk.
 *
 * @param name Unique image name within its environment. The document writes it as `image:<name>`.
 * @param machine Stopped machine whose boot disk becomes the image. For an image that already exists, any machine in its account and location.
 */
export function machineImage(name: string, machine: Machine, options?: Omit<MachineImage, "id" | "machine">): MachineImage;
export function machineImage(...stated: unknown[]): unknown {
    return build({"builder":"machineImage","kind":"machineImage","arguments":["id","machine"],"identity":["id","image"]}, stated);
}

export function nat(options?: Omit<Nat, never>): Nat;
export function nat(...stated: unknown[]): unknown {
    return build({"builder":"nat","kind":"nat"}, stated);
}

/** @param endpoint Exact endpoint for this signal, including its complete path for OTLP over HTTP. */
export function otlp(endpoint: string, options?: Omit<Otlp, "endpoint">): Otlp;
export function otlp(...stated: unknown[]): unknown {
    return build({"builder":"otlp","kind":"otlp","arguments":["endpoint"]}, stated);
}

/**
 * Values of one app that differ in an environment.
 *
 * @param app App receiving the overrides.
 */
export function override<Declared extends App>(app: Declared, options?: Omit<Override, "app" | "resources" | "settings"> & {
    /** Databases and buckets made elsewhere on the server that serves the app, by the app's resource key. `existing` gives the app a login and changes nothing else. `adopt` takes over the object and the login with its name. */
    readonly resources?: import("#/values").Keyed<NonNullable<Declared["resources"]>, Origin>;
    /** Replacement values keyed by the app's plain setting names. */
    readonly settings?: import("#/values").Keyed<NonNullable<Declared["settings"]>, SettingValue>;
}): Override;
export function override(...stated: unknown[]): unknown {
    return build({"builder":"override","kind":"override","arguments":["app"]}, stated);
}

/**
 * Placement rule for a workload or service instance, including its eligible machines and replica count.
 *
 * @param workload Process, container, daemon, named instance, or resource category to place.
 */
export function place(workload: ResourceKind | App | ProcessHandle | Container | Daemon | Instance, options?: Omit<Place, "workload">): Place;
export function place(...stated: unknown[]): unknown {
    return build({"builder":"place","kind":"place","arguments":["workload"],"converted":{"workload":{"sole":{"kind":"process","implied":"web","field":"processes","row":"Process","builder":"app"}}}}, stated);
}

/** A PostgreSQL database. */
export function postgres(options?: Postgres): {
    readonly postgres: Postgres;
};
export function postgres(...stated: unknown[]): unknown {
    return build({"builder":"postgres","kind":"Request","tag":"postgres"}, stated);
}

/**
 * Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app.
 *
 * @param name Shared bucket name. Omit to create a bucket private to the app.
 */
export function bucket(name: string, options?: Omit<Bucket, "name">): {
    readonly bucket: Bucket;
} & { readonly bucket: { readonly name: string } };
/** Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app. */
export function bucket(options?: Omit<Bucket, "name">): {
    readonly bucket: Bucket;
};
export function bucket(...stated: unknown[]): unknown {
    return build({"builder":"bucket","kind":"Request","tag":"bucket","leading":"name"}, stated);
}

/** Cache with isolated keys and pub/sub channels. The server can evict cached keys. */
export function cache(options?: KeySpace): {
    readonly cache: KeySpace;
};
export function cache(...stated: unknown[]): unknown {
    return build({"builder":"cache","kind":"Request","tag":"cache"}, stated);
}

/** Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired. */
export function kv(options?: KeySpace): {
    readonly kv: KeySpace;
};
export function kv(...stated: unknown[]): unknown {
    return build({"builder":"kv","kind":"Request","tag":"kv"}, stated);
}

/** Append-only event stream with configurable retention. */
export function stream(options?: Stream): {
    readonly stream: Stream;
};
export function stream(...stated: unknown[]): unknown {
    return build({"builder":"stream","kind":"Request","tag":"stream"}, stated);
}

/**
 * Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs.
 *
 * @param name Name shared by sending and receiving apps.
 */
export function queue(name: string, options?: Omit<Queue, "name">): {
    readonly queue: Queue;
} & { readonly queue: { readonly name: string } };
/** Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs. */
export function queue(options?: Omit<Queue, "name">): {
    readonly queue: Queue;
};
export function queue(...stated: unknown[]): unknown {
    return build({"builder":"queue","kind":"Request","tag":"queue","leading":"name","shared":["name","queue"]}, stated);
}

/**
 * Receive and process jobs from a named queue. Exactly one app can receive from each named queue.
 *
 * @param queue Named queue this app receives from.
 */
export function receive(queue: {
    readonly queue: Queue;
} & { readonly queue: { readonly name: string } }, options?: Omit<Receive, "queue">): {
    readonly receive: Receive;
};
export function receive(...stated: unknown[]): unknown {
    return build({"builder":"receive","kind":"Request","tag":"receive","arguments":["queue"],"converted":{"queue":{"copied":{"tag":"queue","dropped":["database"]}}}}, stated);
}

/** Request sign-in for an app or native client. Identity provider deployment is unavailable. */
export function identity(options?: Identity): {
    readonly identity: Identity;
};
export function identity(...stated: unknown[]): unknown {
    return build({"builder":"identity","kind":"Request","tag":"identity"}, stated);
}

/**
 * Public address that outlives its machine.
 *
 * @param name Unique address name within its environment. The document writes it as `address:<name>`.
 */
export function reservedAddress(name: string, options: Omit<ReservedAddress, "id">): ReservedAddress;
export function reservedAddress(...stated: unknown[]): unknown {
    return build({"builder":"reservedAddress","kind":"reservedAddress","arguments":["id"],"identity":["id","address"]}, stated);
}

/**
 * @param capacity Account and location of the server to retire.
 * @param providerId Provider-assigned ID of the server to retire. The environment must already manage it.
 */
export function retireMachine(machine: Machine, capacity: Capacity, providerId: string, options?: Omit<RetireMachine, "machine" | "capacity" | "providerId">): RetireMachine;
export function retireMachine(...stated: unknown[]): unknown {
    return build({"builder":"retireMachine","kind":"retireMachine","arguments":["machine","capacity","providerId"]}, stated);
}

/**
 * Map a hostname and path to an app process, container, or identity endpoint.
 *
 * @param target Process, container, or identity endpoint that receives matching requests.
 */
export function route(target: "identity" | App | ProcessHandle | Container, options?: Omit<Route, "target">): Route;
export function route(...stated: unknown[]): unknown {
    return build({"builder":"route","kind":"route","arguments":["target"],"converted":{"target":{"sole":{"kind":"process","implied":"web","field":"processes","row":"Process","builder":"app"}}}}, stated);
}

/**
 * An application or service endpoint that publishes Prometheus metrics in this environment.
 *
 * @param endpoint Exact HTTP or HTTPS metrics endpoint, including its path.
 * @param service Name identifying the service in the captured metrics.
 */
export function scrape(endpoint: string, service: string, options?: Omit<Scrape, "endpoint" | "service">): Scrape;
export function scrape(...stated: unknown[]): unknown {
    return build({"builder":"scrape","kind":"scrape","arguments":["endpoint","service"]}, stated);
}

/** Value resolved from the environment's secret store. */
export function secret(): {
    readonly secret: Record<string, never>;
};
export function secret(...stated: unknown[]): unknown {
    return build({"builder":"secret","kind":"Setting","tag":"secret"}, stated);
}

/**
 * Static files served directly or produced by an app build.
 *
 * @param folder Directory to serve, relative to the repository root or the project built by `from`.
 * @param from Source project that builds the files to serve.
 */
export function files(folder: string, from?: Base): {
    readonly files: Files;
};
export function files(...stated: unknown[]): unknown {
    return build({"builder":"files","kind":"Source","tag":"files","arguments":["folder","from"]}, stated);
}

/**
 * Existing container image pinned by digest.
 *
 * @param reference Container image reference pinned by digest.
 */
export function image(reference: string): {
    readonly image: Image;
};
export function image(...stated: unknown[]): unknown {
    return build({"builder":"image","kind":"Source","tag":"image","arguments":["reference"]}, stated);
}

/** Authenticate through a local SSH agent. */
export function sshAgent(options?: {
    /** OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent. */
    readonly key?: string;
    /** SSH agent socket path. Defaults to `SSH_AUTH_SOCK`. */
    readonly socket?: string;
}): {
    readonly sshAgent: {
        /** OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent. */
        readonly key?: string;
        /** SSH agent socket path. Defaults to `SSH_AUTH_SOCK`. */
        readonly socket?: string;
    };
};
export function sshAgent(...stated: unknown[]): unknown {
    return build({"builder":"sshAgent","kind":"SshIdentity","tag":"sshAgent"}, stated);
}

/**
 * OpenSSH user certificate for the private key stored under the machine name.
 *
 * @param certificate Contents of the OpenSSH user certificate file, usually named `-cert.pub`.
 */
export function sshCertificate(certificate: string): {
    readonly sshCertificate: {
        /** Contents of the OpenSSH user certificate file, usually named `-cert.pub`. */
        readonly certificate: string;
    };
};
export function sshCertificate(...stated: unknown[]): unknown {
    return build({"builder":"sshCertificate","kind":"SshIdentity","tag":"sshCertificate","arguments":["certificate"]}, stated);
}

/** @param via The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet. */
export function staticRoute(to: IpNet, via: Machine): StaticRoute;
export function staticRoute(...stated: unknown[]): unknown {
    return build({"builder":"staticRoute","kind":"staticRoute","arguments":["to","via"]}, stated);
}

/** Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`. */
export function s3Compatible(bucket: string, options: Omit<S3Compatible, "bucket">): {
    readonly s3Compatible: S3Compatible;
};
export function s3Compatible(...stated: unknown[]): unknown {
    return build({"builder":"s3Compatible","kind":"Store","tag":"s3Compatible","arguments":["bucket"]}, stated);
}

/** Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`. */
export function postgresStore(url: DatabaseUrl, options?: Omit<PostgresStore, "url">): {
    readonly postgresStore: PostgresStore;
};
export function postgresStore(...stated: unknown[]): unknown {
    return build({"builder":"postgresStore","kind":"Store","tag":"postgresStore","arguments":["url"]}, stated);
}

export type SubnetDeclaration = Nat | StaticRoute;

export type SubnetOptions = Omit<Subnet, "cidr" | "nat" | "routes"> & import("#/values").Undeclared;

/** @param declarations What it holds, as the builders return it, and one object with its options. */
export function subnet(cidr: IpNet, ...declarations: (SubnetDeclaration | SubnetOptions)[]): Subnet;
export function subnet(...stated: unknown[]): unknown {
    return build({"builder":"subnet","kind":"subnet","arguments":["cidr"],"declarations":{"nat":"nat","staticRoute":["routes"]}}, stated);
}

/** @param endpoint Collector base URL. HTTP exporters append the path for each signal. */
export function telemetry(endpoint: string, options?: Omit<Telemetry, "endpoint">): Telemetry;
export function telemetry(...stated: unknown[]): unknown {
    return build({"builder":"telemetry","kind":"telemetry","arguments":["endpoint"]}, stated);
}

/**
 * Docker volume that outlives the containers using it. Declared volumes are unavailable.
 *
 * @param name Unique volume name within its environment. The document writes it as `volume:<name>`.
 */
export function volume(name: string, options?: Omit<Volume, "id">): Volume;
export function volume(...stated: unknown[]): unknown {
    return build({"builder":"volume","kind":"volume","arguments":["id"],"identity":["id","volume"]}, stated);
}

export type VpcDeclaration = Subnet;

export type VpcOptions = Omit<Vpc, "id" | "blocks" | "subnets"> & import("#/values").Undeclared;

/**
 * Private address space with its subnets and routes.
 *
 * @param name Unique network name within its environment. The document writes it as `network:<name>`.
 * @param blocks Nonoverlapping IPv4 or IPv6 CIDR blocks for the network.
 * @param declarations What it holds, as the builders return it, and one object with its options.
 */
export function vpc(name: string, blocks: readonly [IpNet, ...ReadonlyArray<IpNet>], ...declarations: (VpcDeclaration | VpcOptions)[]): Vpc;
export function vpc(...stated: unknown[]): unknown {
    return build({"builder":"vpc","kind":"vpc","arguments":["id","blocks"],"identity":["id","network"],"declarations":{"subnet":["subnets"]}}, stated);
}

/**
 * Domain managed outside the engine. DNS records are observed through DNS queries.
 *
 * @param domain Domain of the zone. The document writes it as `zone:<domain>`.
 */
export function externalZone(domain: string): {
    readonly externalZone: {
        /** Domain of the zone. The document writes it as `zone:<domain>`. */
        readonly id: `zone:${string}`;
    };
};
export function externalZone(...stated: unknown[]): unknown {
    return build({"builder":"externalZone","kind":"Zone","tag":"externalZone","arguments":["id"],"identity":["id","zone"]}, stated);
}
