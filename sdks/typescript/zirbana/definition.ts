// --- [DECLARATIONS] -------------------------------------------------------------------

import {attach, compose, distinct, keyed, named, project, refer, reference, shared, version, written} from "#/values";

/** Existing bucket located by name in the provider account. */
export type AccountBucket = {
    /** Provider-assigned bucket name. */
    readonly bucket: string;
    /** Credential variable prefix for the bucket's account. */
    readonly credential?: string | null;
};

export type Acme = {
    /** The ACME directory URL. Omit it to use the ingress provider's default. */
    readonly directory?: Endpoint | null;
    /** Contact address for the ACME account. */
    readonly email: string;
};

export type AddressAttachment = {
    /** Provider network interface ID. Specify it when the machine has no unique primary interface. */
    readonly interface?: string | null;
    readonly machine: `machine:${string}`;
};

export type AddressFamily = "ipv4" | "ipv6";

export type AddressSource = {
    readonly allocateAddress: {
        readonly family: AddressFamily;
    };
} | {
    readonly adoptAddress: {
        readonly id: string;
    };
};

/** Deployable application with a source, processes, resource requests, and settings. */
export type App = {
    /** Unique app name within the backend. The serialized ID starts with `app:`. */
    readonly id: `app:${string}`;
    /** Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process. */
    readonly processes?: { readonly [key: string]: Process };
    /** Resource and process requests keyed by the names the app uses to access them. */
    readonly resources?: { readonly [key: string]: Request };
    /** Application settings keyed by name. Plain values can be overridden per environment. */
    readonly settings?: { readonly [key: string]: Setting };
    /** Application build input, static files, or prebuilt image. */
    readonly source: Source;
};

export type Asset = {
    readonly disk: Disk;
} | {
    readonly diskSnapshot: DiskSnapshot;
} | {
    readonly reservedAddress: ReservedAddress;
} | {
    readonly machineImage: MachineImage;
};

/** Maximum start attempts. Accepts a positive count or `unlimited`. */
export type Attempts = "unlimited" | number;

/** An EC2 instance type in an AWS region. */
export type AwsEc2 = {
    /** Credential variable prefix for the AWS account. */
    readonly credential?: string | null;
    /** The EC2 instance type, such as `c8g.large`. */
    readonly instanceType: string;
    /** The AWS region to query. */
    readonly region: string;
    /** An Availability Zone in that region. Omit it to discover all zone offerings. */
    readonly zone?: string | null;
};

/** Provision an EC2 instance in the selected subnet from the specified AMI. */
export type AwsLaunch = {
    readonly ami: string;
    readonly private?: boolean;
    /** Assign a public IPv4 address. Omit to inherit the subnet setting. */
    readonly publicIp?: boolean | null;
    readonly securityGroups?: ReadonlyArray<string>;
    readonly sshKey?: string | null;
    /** An existing subnet ID. Omit when a declared subnet assigns this machine. */
    readonly subnet?: string | null;
    /** The SSH login provided by the selected AMI. */
    readonly user: UserName;
};

/** Amazon RDS for PostgreSQL in an AWS region, available for planning. */
export type AwsRds = {
    /** The RDS database instance class. */
    readonly class: string;
    readonly credential?: string | null;
    /** The AWS region. */
    readonly region: string;
};

export type AwsS3 = {
    readonly bucket: string;
    /** Prefix for this bucket's AWS credentials. */
    readonly credential?: string | null;
    /** AWS region. When omitted the AWS SDK resolves the region. */
    readonly region?: string | null;
};

export type AzureDnsZone = {
    readonly credential?: string | null;
    /** Zone domain, serialized as `zone:<domain>`. */
    readonly id: `zone:${string}`;
    readonly resourceGroup: string;
    readonly subscription: string;
};

/** Azure Database for PostgreSQL Flexible Server, available for planning. */
export type AzureFlexibleServer = {
    readonly credential?: string | null;
    /** The Azure location name. */
    readonly region: string;
    /** The Flexible Server SKU name. */
    readonly size: string;
    /** The Azure subscription ID. */
    readonly subscription: string;
    /** The Flexible Server SKU tier. */
    readonly tier: string;
};

/** Provision a virtual machine with a caller-selected image. */
export type AzureLaunch = {
    readonly image: AzureVmImage;
    /** The ARM resource ID of an existing network interface. Omit it to create one in the machine's network. */
    readonly networkInterface?: string | null;
    readonly private?: boolean;
    readonly resourceGroup: string;
    /** Administrator username required by Azure for the VM. */
    readonly user: UserName;
};

/** An Azure virtual machine size in a subscription and location. */
export type AzureVirtualMachine = {
    /** Credential variable prefix for Azure. */
    readonly credential?: string | null;
    /** The Azure location name to query. */
    readonly region: string;
    /** The virtual machine SKU name. */
    readonly size: string;
    /** Azure subscription used to discover available VM sizes. */
    readonly subscription: string;
    /** A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings. */
    readonly zone?: string | null;
};

/** An Azure image resource ID or a version of a platform image. */
export type AzureVmImage = {
    readonly id: string;
} | {
    readonly marketplace: {
        readonly offer: string;
        readonly publisher: string;
        readonly sku: string;
        readonly version: string;
    };
};

/** An explicit schedule and retention policy for database recovery copies in the selected bucket. */
export type BackupPolicy = {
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
    readonly dotnet: Dotnet;
} | {
    readonly rust: Crate;
};

/** Source of the daemon executable. */
export type Binary = "present" | {
    readonly file: string;
};

/** Existing object storage bucket for remote state or backups. */
export type Bucket = {
    readonly "backblaze.b2": AccountBucket;
} | {
    readonly "cloudflare.r2": AccountBucket;
} | {
    readonly "aws.s3": AwsS3;
} | {
    readonly "s3.compatible": S3Compatible;
};

/** Provider offering or existing machine reached over SSH. */
export type Capacity = {
    readonly ssh: Ssh;
} | {
    readonly "digitalocean.server": DigitaloceanServer;
} | {
    readonly "aws.ec2": AwsEc2;
} | {
    readonly "azure.virtualMachine": AzureVirtualMachine;
} | {
    readonly "google.compute": GoogleCompute;
} | {
    readonly "hostinger.vps": HostingerVps;
} | {
    readonly "incus.machine": IncusMachine;
};

export type CloudflareZone = {
    /** The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain. */
    readonly account?: string | null;
    readonly credential?: string | null;
    /** Zone domain, serialized as `zone:<domain>`. */
    readonly id: `zone:${string}`;
};

/** Standalone Docker container with its own lifetime and restart policy. */
export type Container = {
    /** Command arguments replacing the image's default command. The image entry point still runs. */
    readonly command?: readonly [string, ...ReadonlyArray<string>] | null;
    /** Environment variables passed to the container. */
    readonly env?: { readonly [key: string]: string };
    /** Unique container name within its environment. The serialized ID starts with `container:`. */
    readonly id: `container:${string}`;
    /** Container image reference. */
    readonly image: string;
    /** Startup, restart, readiness, and shutdown settings. */
    readonly keep?: Keep;
    /** Container removal policy. Defaults to `stable`. */
    readonly lifetime?: Lifetime;
    /** Rotation policy for Docker's `json-file` logging driver. */
    readonly logs?: Logs;
    /** Listening port used by routes and readiness probes that omit a port. */
    readonly port?: number | null;
};

/** Build settings for a Rust crate and its executable. */
export type Crate = {
    /** Name of the executable to run in the image. */
    readonly bin?: string | null;
    /** Custom build command run after fetching dependencies. Replaces the default binary build. */
    readonly build?: readonly [string, ...ReadonlyArray<string>] | null;
    /** Cache directories relative to the repository root, preserved between builds. */
    readonly cache?: ReadonlyArray<string>;
    /** Build environment variables mapped to plain app settings by setting key. */
    readonly env?: { readonly [key: string]: string | Setting };
    /** Crate directory relative to the repository root. */
    readonly folder: string;
};

/** A five-field GitHub Actions cron expression. */
export type Cron5 = string;

/** Native service managed by launchd on macOS or systemd on Linux. */
export type Daemon = {
    /** Daemons that must start before this one. */
    readonly after?: ReadonlyArray<`daemon:${string}`>;
    /** Executable source. Defaults to a program already installed on the host. */
    readonly binary?: Binary;
    /** Executable and command arguments. */
    readonly command: readonly [string, ...ReadonlyArray<string>];
    /** Working directory. Defaults to the engine directory for the service's scope. */
    readonly cwd?: WorkingDirectory | null;
    /** Process environment. The default `PATH` is used unless overridden here. */
    readonly env?: { readonly [key: string]: string };
    /** Unique daemon name within its environment. The serialized ID starts with `daemon:`. */
    readonly id: `daemon:${string}`;
    /** Startup, restart, readiness, and shutdown settings. */
    readonly keep?: Keep;
    /** Resource limits for the daemon. */
    readonly limits?: Limits;
    /** File limits for launchd on macOS. Omit on Linux, where the journal controls retention. */
    readonly logs?: Logs;
    /** Service manager scope. Defaults to the user scope locally and system scope in named environments. */
    readonly scope?: Scope | null;
    /** Username for a system service. Defaults to `root`. */
    readonly user?: UserName | null;
};

/** Positive duration in whole 24-hour days, for policies such as bucket expiration. */
export type Days = string;

/** DigitalOcean Managed PostgreSQL. The engine can provision databases without schema, queue, or stream reconciliation. */
export type DigitaloceanPostgres = {
    readonly credential?: string | null;
    /** The DigitalOcean region slug. */
    readonly region: string;
    /** The database plan size slug. */
    readonly size: string;
};

/** A Droplet size and its optional region, resolved from DigitalOcean's current offerings. */
export type DigitaloceanServer = {
    /** Credential variable prefix for DigitalOcean. */
    readonly credential?: string | null;
    /** A region slug. Omit it to discover the size in every offered region. */
    readonly region?: string | null;
    /** The size slug of the Droplet. */
    readonly size: string;
};

export type DigitaloceanZone = {
    readonly credential?: string | null;
    readonly id: `zone:${string}`;
};

export type Disk = {
    /** Machine attachment for the disk. The machine and disk must have compatible provider accounts and locations. */
    readonly attachment?: DiskAttachment | null;
    /** Credential variable prefix for the disk. Omit to use the account selected by `scope`. */
    readonly credential?: string | null;
    readonly name: string;
    readonly placement?: DiskPlacement | null;
    /** Machine declaration identifying the disk's provider and location. Disk lifetime is independent of the machine. */
    readonly scope: `machine:${string}`;
    readonly source: DiskSource;
};

export type DiskAttachment = {
    readonly machine: `machine:${string}`;
    readonly slot?: DiskSlot | null;
};

export type DiskPlacement = {
    readonly resourceGroup: string;
} | {
    readonly storagePool: string;
};

export type DiskSlot = {
    readonly device: string;
} | {
    readonly lun: number;
};

export type DiskSnapshot = {
    readonly name: string;
    readonly source: SnapshotSource;
};

export type DiskSource = {
    readonly newDisk: {
        readonly size: Size;
    };
} | {
    readonly adoptDisk: {
        readonly id: string;
        readonly size?: Size | null;
    };
} | {
    readonly restoreDisk: {
        readonly size: Size;
        readonly snapshot: string;
    };
};

/** Configuration for Docker on the development computer. */
export type Docker = {
    /** Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default. */
    readonly cpus?: number | null;
    /** Memory for the Linux guest on macOS. Omit to use Lima's default. */
    readonly memory?: Size | null;
    /** Automatic Docker startup policy. Omit to start Docker on first use. */
    readonly start?: DockerStart | null;
};

/** Automatic Docker startup policy for the development computer. */
export type DockerStart = "login";

/** Backend definition containing apps, environments, and defaults shared across deployments. */
export type Document = {
    /** Apps defined in this backend. Named environments run every app by default. */
    readonly apps?: ReadonlyArray<App>;
    /** Backend name used to identify its deployments and resources. */
    readonly backend: string;
    /** How a code host promotes revisions and manages previews for this backend. */
    readonly delivery?: import("#/providers/github").Delivery | null;
    /** Named deployment environments, such as staging and production. */
    readonly environments?: ReadonlyArray<Environment>;
    /** Default hosted services by resource category. Named environments can override individual categories. */
    readonly hosted?: ReadonlyArray<HostedService>;
    /** Configuration for running the backend on the development computer. */
    readonly local?: Local;
    /** Private connectivity shared across machines and CI. */
    readonly network?: Network | null;
    /** Definition schema version emitted by the SDK. */
    readonly schema: string;
    /** Existing dedicated bucket for remote state. It must support conditional object writes and be separate from the backup bucket. */
    readonly state?: Bucket | null;
    /** Default OpenTelemetry export destination for application processes. */
    readonly telemetry?: Telemetry | null;
    /** Maximum duration of an engine operation, measured from command start. Omit to use the caller's deadlines and cancellation. */
    readonly timeout?: Duration | null;
};

/** Build settings for a .NET project. */
export type Dotnet = {
    /** Custom build command run after restore. Replaces `dotnet publish`. */
    readonly build?: readonly [string, ...ReadonlyArray<string>] | null;
    /** Cache directories relative to the repository root, preserved between builds. */
    readonly cache?: ReadonlyArray<string>;
    /** Build environment variables mapped to plain app settings by setting key. */
    readonly env?: { readonly [key: string]: string | Setting };
    /** Project file path relative to the repository root. */
    readonly project: string;
};

/** Positive duration with microsecond precision. Accepts compact values such as `2d`, `30s`, and `1h 30m`, as well as ISO 8601 values such as `PT30S`. A day is 24 hours. Use fixed units such as days or hours. */
export type Duration = string;

export type Endpoint = string;

/** Deployment environment with its own machines, services, application settings, and routes. */
export type Environment = {
    /** Nonempty list of apps to run in this environment. Omit to run every app in the backend. */
    readonly apps?: readonly [`app:${string}`, ...ReadonlyArray<`app:${string}`>] | null;
    /** Existing bucket for database recovery copies. Required when `backupPolicy` is set. */
    readonly backup?: Bucket | null;
    /** Scheduled backup frequency and retained copies. */
    readonly backupPolicy?: BackupPolicy | null;
    /** Containers deployed in this environment. */
    readonly containers?: ReadonlyArray<Container>;
    /** Programs to run under the host service manager. */
    readonly daemons?: ReadonlyArray<Daemon>;
    /** Hosted service overrides by resource category. Categories omitted here inherit the backend defaults. */
    readonly hosted?: ReadonlyArray<HostedService>;
    /** Environment name. The serialized ID starts with `environment:`. `local` is reserved for development. */
    readonly id: `environment:${string}`;
    /** Stable entry point for routes in this environment. */
    readonly ingress?: Ingress | null;
    /** Named service instances that can serve requests from more than one app. */
    readonly instances?: ReadonlyArray<Instance>;
    /** Label added to route subdomains so environments can share a DNS zone. */
    readonly label?: string | null;
    /** Disks, snapshots, addresses, and images owned independently of any machine. */
    readonly machineAssets?: ReadonlyArray<Asset>;
    /** Machines available to this environment. Each machine belongs to one environment. */
    readonly machines?: ReadonlyArray<Machine>;
    /** Private address spaces, subnet membership and static routes. Each network has its own routing table. */
    readonly networks?: ReadonlyArray<VirtualNetwork>;
    /** Explicit workload and service placement rules. Omit a rule to let the engine choose placement. */
    readonly place?: ReadonlyArray<Place>;
    /** Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default. */
    readonly postgres?: { readonly [key: string]: PostgresSetting };
    /** Prometheus endpoints to scrape while observing the environment. */
    readonly prometheus?: ReadonlyArray<Scrape>;
    /** Recorded machines to retire explicitly. Removing a machine from `machines` leaves it in place. */
    readonly retireMachines?: ReadonlyArray<RetireMachine>;
    /** Explicit hostname and path mappings for app processes, containers, and identity endpoints. */
    readonly routes?: ReadonlyArray<Route>;
    /** Scheduling mode. The current engine supports `machine`, which runs workloads on Docker Engine. */
    readonly scheduling?: Scheduling;
    /** Secrets configuration name. Defaults to the environment name. */
    readonly secretConfig?: string | null;
    /** Overrides for default self-hosted service implementations. */
    readonly selfHosted?: ReadonlyArray<SelfHostedService>;
    /** Plain setting overrides, grouped by app. Secret settings come from the secret store. */
    readonly settings?: ReadonlyArray<Override>;
    /** Override the telemetry collector for this environment. */
    readonly telemetry?: Telemetry | null;
    /** UTC maintenance window for operations that pause writes. */
    readonly window?: Window | null;
    /** Default DNS zone for routes that omit their own zone. */
    readonly zone?: Zone | null;
};

export type ExistingPolicy = "observe" | "adopt" | "resize";

export type Exporter = {
    /** Exact endpoint for this signal, including its complete path for OTLP over HTTP. */
    readonly endpoint: Endpoint;
    /** Transport for this signal. Inherits the collector protocol when omitted. */
    readonly protocol?: OtlpProtocol | null;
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
    readonly from?: Base | null;
};

/** GitHub delivery settings. By default, use the Git repository's origin and default branch. */
export type GitHubDelivery = {
    /** Production branch, using the repository's default when omitted. */
    readonly branch?: string | null;
    /** Cron schedule for GitHub Actions to inspect drift and expire previews. */
    readonly drift?: Cron5 | null;
    /** Preview deployments for open pull requests and their expiration policy. */
    readonly preview?: PreviewPolicy | null;
    /** Environment deployed when a revision reaches the production branch. */
    readonly production: `environment:${string}`;
    /** Repository owned by the named GitHub user or organization. */
    readonly repository?: Repository | null;
    /** GitHub Actions runner label for the workflow. */
    readonly runner?: string | null;
};

/** Cloud SQL for PostgreSQL in a Google Cloud project and region, available for planning. */
export type GoogleCloudSql = {
    readonly credential?: string | null;
    /** The Google Cloud project ID. */
    readonly project: string;
    /** The Google Cloud region. */
    readonly region: string;
    /** The Cloud SQL instance tier. */
    readonly tier: string;
};

/** A Compute Engine machine type in a Google Cloud project and zone. */
export type GoogleCompute = {
    /** Credential variable prefix for Google Cloud. */
    readonly credential?: string | null;
    /** The Compute Engine machine type name. */
    readonly machineType: string;
    /** The Google Cloud project ID. */
    readonly project: string;
    /** The Compute Engine zone to query. */
    readonly zone: string;
};

export type GoogleDnsZone = {
    readonly credential?: string | null;
    /** Zone domain, serialized as `zone:<domain>`. */
    readonly id: `zone:${string}`;
    /** The managed zone name or ID inside the project. */
    readonly managedZone: string;
    readonly project: string;
};

/** Provision a Compute Engine instance and boot disk on a selected network. */
export type GoogleLaunch = {
    readonly externalIp?: boolean;
    /** The source image resource path for the boot disk. */
    readonly image: string;
    /** An existing network resource path. Omit when a subnetwork identifies its network. */
    readonly network?: string | null;
    readonly private?: boolean;
    readonly subnetwork?: string | null;
    /** The SSH user enrolled through instance metadata. */
    readonly user: UserName;
};

/** OpenSSH host verification by pinned key or certificate authority. */
export type HostIdentity = {
    readonly hostKey: string;
} | {
    readonly hostAuthority: string;
};

/** Hosted service for a resource category. Regional offerings specify their own provider and region. */
export type HostedService = {
    readonly "aws.rds": AwsRds;
} | {
    readonly "azure.flexibleServer": AzureFlexibleServer;
} | {
    readonly "google.cloudSql": GoogleCloudSql;
} | {
    readonly "digitalocean.postgres": DigitaloceanPostgres;
} | {
    readonly "aws.objectStorage": ObjectStorage;
} | {
    readonly "digitalocean.spaces": ObjectStorage;
} | "cloudflare.r2" | "doppler.project";

/** Order and set up a prepaid VPS in the selected data center. */
export type HostingerLaunch = {
    readonly paymentMethod?: number | null;
    readonly postInstallScript?: number | null;
    /** The catalog price item ID including the selected currency and prepaid term. */
    readonly price: string;
    readonly template: number;
    readonly user?: UserName;
};

/** A VPS plan in the Hostinger billing catalog. */
export type HostingerVps = {
    /** Credential variable prefix for Hostinger. */
    readonly credential?: string | null;
    /** The VPS data center ID. Omit it to discover every VPS data center the account can see. */
    readonly dataCenter?: number | null;
    /** The billing catalog item ID of the VPS plan. */
    readonly plan: string;
};

/** HTTP probe path with an optional port prefix, such as `/health` or `:9100/metrics`. */
export type Http = string;

/** Identity provider registration for an app or native client. */
export type Identity = {
    /** Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE. */
    readonly callback?: string | null;
    /** Redirect URIs for an optional separate native client. */
    readonly native?: ReadonlyArray<Redirect>;
};

/** Prebuilt container image. */
export type Image = {
    /** Container image reference pinned by digest. */
    readonly reference: string;
};

export type IncusEndpoint = {
    readonly unix: string;
} | {
    readonly https: string;
};

/** Provision a virtual machine from an Incus image. */
export type IncusLaunch = {
    /** The image fingerprint or alias. */
    readonly image: string;
    readonly network?: string | null;
    readonly pool?: string | null;
    /** Use the guest's private address. Omit for the usual Incus private network. */
    readonly private?: boolean | null;
    readonly profiles?: ReadonlyArray<string>;
    readonly remote?: Endpoint | null;
    readonly user?: UserName;
};

/** Virtual machine capacity in an Incus project. */
export type IncusMachine = {
    readonly cpus?: number | null;
    readonly credential?: string | null;
    readonly endpoint: IncusEndpoint;
    /** VM memory limit in bytes. */
    readonly memoryBytes?: number | null;
    readonly project: string;
};

export type Ingress = {
    /** Stable IPv4 and IPv6 addresses. An empty list asks for the machine's observed public addresses. */
    readonly addresses?: ReadonlyArray<string>;
    readonly certificates?: Acme | null;
    /** The machine holding the stable route endpoint. */
    readonly machine: `machine:${string}`;
    /** Time to live for managed DNS records, in seconds. */
    readonly ttl?: number | null;
};

/** Named service instance. Assign resources to it with `serves` and select its location with a placement rule. */
export type Instance = {
    /** Unique instance name within its environment. The serialized ID starts with `instance:`. */
    readonly id: `instance:${string}`;
    /** Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider. */
    readonly major?: number | null;
    /** Data-transfer method when changing the instance's machine or provider. Available only in named environments. */
    readonly move?: Move | null;
    /** Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. Named queues with their own database can be assigned to PostgreSQL. */
    readonly serves?: readonly [{
        readonly queue: Queue & Required<Pick<Queue, "name">>;
    } | `app:${string}`, ...ReadonlyArray<{
        readonly queue: Queue & Required<Pick<Queue, "name">>;
    } | `app:${string}`>] | null;
    /** Resource category this instance serves, such as `postgres` or `bucket`. */
    readonly service: ResourceKind;
};

/** An IPv4 or IPv6 address with prefix length */
export type IpNet = string;

/** An IPv4 address with prefix length */
export type Ipv4Net = string;

/** An IPv6 address with prefix length */
export type Ipv6Net = string;

/** Startup, restart, readiness, and shutdown settings for a daemon or container. */
export type Keep = {
    /** Maximum number of start attempts. Unlimited by default. */
    readonly attempts?: Attempts;
    /** Readiness probe. A daemon or container is ready at startup by default. */
    readonly ready?: Ready | null;
    /** Restart policy after exit. Daemons restart after failure, persistent containers restart after any exit, and ephemeral containers run once by default. */
    readonly restart?: Restart | null;
    /** Start automatically at login for user daemons and at boot for system daemons and persistent containers. Ephemeral containers start on request. */
    readonly start?: Start | null;
    /** Shutdown signal and grace period. */
    readonly stop?: Stop;
};

/** When the engine removes a container. */
export type Lifetime = "ephemeral" | {
    readonly expiring: {
        /** Event that renews the container's lifetime. */
        readonly renew?: Renew | null;
        /** Lifetime before automatic removal. */
        readonly time: Duration;
    };
} | "stable";

/** Resource limits for a native service. */
export type Limits = {
    /** Maximum CPU allocation. */
    readonly cpus?: number | null;
    /** Maximum open file descriptors. */
    readonly files?: number | null;
    /** Maximum memory usage. */
    readonly memory?: Size | null;
};

/** Development configuration for the computer running the engine. */
export type Local = {
    /** Containers to run on the development computer. */
    readonly containers?: ReadonlyArray<Container>;
    /** Programs to run under the development computer's service manager. */
    readonly daemons?: ReadonlyArray<Daemon>;
    /** Docker startup and macOS Linux guest settings. */
    readonly docker?: Docker;
    /** Named local service instances. Individual requests without an assignment get their own instance. */
    readonly instances?: ReadonlyArray<Instance>;
    /** Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default. */
    readonly postgres?: { readonly [key: string]: PostgresSetting };
    /** Overrides for default self-hosted service implementations on the development computer. */
    readonly selfHosted?: ReadonlyArray<SelfHostedService>;
};

/** Log file limits for a Docker container or a launchd job. */
export type Logs = {
    /** Maximum number of files including the active log. By default only the active log remains. */
    readonly maxFiles?: number;
    /** Log size before rotation. Defaults to 50 MB. */
    readonly maxSize?: Size;
};

/** Machine available for deployment in an environment. */
export type Machine = {
    /** Provider offering or existing machine reached over SSH. */
    readonly capacity: Capacity;
    /** SSH authentication, host verification, routing, and connection settings. */
    readonly connection?: MachineConnection;
    /** Unique machine name within the backend. The serialized ID starts with `machine:`. */
    readonly id: `machine:${string}`;
    /** Provider server to create or use. Without this field, provider capacity describes an offering for planning only. */
    readonly server?: Server | null;
};

/** SSH authentication, host verification, and connection settings. */
export type MachineConnection = {
    /** SSH algorithm preferences, ordered from most preferred to least preferred. */
    readonly algorithms?: SshAlgorithms;
    /** Expected SSH host key or certificate authority. Omit to record the host key on the first apply and require it on later connections. */
    readonly host?: HostIdentity | null;
    /** SSH login identity. Defaults to the private key stored under the machine name. */
    readonly identity?: SshIdentity | null;
    /** Machine in this environment to use as an SSH jump host. */
    readonly jump?: `machine:${string}` | null;
    /** Interval of inactivity before sending an SSH keepalive. Defaults to 15 seconds. */
    readonly keepalive?: Duration;
    /** Maximum concurrent commands and streams on the connection. Defaults to workload demand, subject to the server's session limit. */
    readonly sessions?: number | null;
    /** Timeout for connecting and authenticating. Defaults to 30 seconds. */
    readonly timeout?: Duration;
    /** Consecutive unanswered keepalives before disconnecting. Defaults to 3. */
    readonly unanswered?: number;
};

export type MachineImage = {
    /** Stopped machine whose boot disk becomes the image. */
    readonly machine: `machine:${string}`;
    readonly name: string;
};

/** Data-transfer method for a stateful service changing machines or providers. */
export type Move = "physical" | "logical" | "copy" | "import";

export type Nat = {
    /** An allocated, unassigned public IPv4 address from the provider account. */
    readonly address?: string | null;
    /** Native identity of an existing NAT gateway to adopt. */
    readonly existing?: string | null;
    /** DigitalOcean NAT gateway size. Required when creating a gateway. */
    readonly size?: number | null;
    /** Separate public subnet for providers that place NAT gateways outside the private subnet. Leave unset for DigitalOcean. */
    readonly uplink?: Ipv4Net | null;
};

/** Private connectivity over an existing overlay network. */
export type Network = {
    readonly "tailscale.tailnet": {
        readonly credential?: string | null;
        readonly tailnet: string;
    };
} | {
    readonly "netbird.network": {
        readonly credential?: string | null;
        /** Management API root, including its API path. Hosted and self-managed endpoints use the same contract. */
        readonly endpoint: string;
    };
};

/** Cloud provider, account, and location of the private network. Supply an existing ID to adopt a network. */
export type NetworkProvider = {
    readonly "aws.vpc": {
        readonly credential?: string | null;
        readonly existing?: string | null;
        readonly region: string;
    };
} | {
    readonly "azure.virtualNetwork": {
        readonly credential?: string | null;
        readonly existing?: string | null;
        readonly region: string;
        readonly resourceGroup: string;
        readonly subscription: string;
    };
} | {
    readonly "digitalocean.vpc": {
        readonly credential?: string | null;
        readonly existing?: string | null;
        readonly region: string;
    };
} | {
    readonly "google.vpc": {
        readonly credential?: string | null;
        readonly existing?: string | null;
        readonly project: string;
    };
};

/** Regional hosted object storage configuration for app buckets. */
export type ObjectStorage = {
    /** Credential variable prefix for the provider account. */
    readonly credential?: string | null;
    /** Provider region for the bucket. */
    readonly region: string;
};

/** Object storage bucket with optional sharing, public reads, expiration, and object locks. */
export type Objects = {
    /** Expire objects after this many whole days. Omit to keep objects until deleted. */
    readonly expire?: Days | null;
    /** Prevent app credentials from deleting or replacing stored objects. Defaults to `false`. */
    readonly lock?: boolean;
    /** Shared bucket name. Omit to create a bucket private to the app. */
    readonly name?: string;
    /** Allow unauthenticated object reads. Listing and writes still require credentials. Defaults to `false`. */
    readonly public?: boolean;
};

export type Once = boolean | {
    readonly seed: {
        readonly database: string | {
            readonly postgres: Postgres;
        };
    };
};

export type OtlpProtocol = "grpc" | "http/protobuf" | "http/json";

/** Overrides for one app's plain settings in an environment. */
export type Override = {
    /** App receiving the overrides. */
    readonly app: `app:${string}`;
    /** Replacement values keyed by the app's declared setting names. */
    readonly values: { readonly [key: string]: string };
};

/** Build settings for a package in a Node.js or Python workspace. */
export type Package = {
    /** Custom build command run after installing workspace dependencies. Replaces the default build command. */
    readonly build?: readonly [string, ...ReadonlyArray<string>] | null;
    /** Cache directories relative to the repository root, preserved between builds. */
    readonly cache?: ReadonlyArray<string>;
    /** Build environment variables mapped to plain app settings by setting key. */
    readonly env?: { readonly [key: string]: string | Setting };
    /** Package directory relative to the repository root. */
    readonly folder: string;
};

/** Placement rule for a workload or service instance, including its eligible destinations and replica count. */
export type Place = {
    /** Eligible machines or a hosted service in the same category. Omit to use the configured hosted service or all machines in the environment. */
    readonly on?: `machine:${string}` | readonly [`machine:${string}`, ...ReadonlyArray<`machine:${string}`>] | HostedService | null;
    /** Total copies of a continuous process. Omit to run one per eligible machine. Other workloads support one copy. Hosted services manage their own replicas. */
    readonly replicas?: number | null;
    /** Process, container, daemon, named instance, or resource category to place. */
    readonly workload: ProcessReference | `container:${string}` | `daemon:${string}` | `instance:${string}` | ResourceKind;
};

/** PostgreSQL database with its own connection settings, schema, and limits. */
export type Postgres = {
    /** PostgreSQL extensions to install. List each extension once. */
    readonly extensions?: ReadonlyArray<Extension>;
    /** Limits for this database's use of its PostgreSQL server. */
    readonly limits?: PostgresLimits;
    /** Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration. */
    readonly settings?: { readonly [key: string]: PostgresSetting };
    /** Desired schema, specified by a SQL folder path or a schema configuration with allowed changes. */
    readonly structure?: string | Structure | null;
};

/** Connection and temporary disk space limits for one PostgreSQL database. */
export type PostgresLimits = {
    /** Extra direct connections reserved beyond one per app replica. Defaults to one. */
    readonly reservedConnections?: number;
    /** Percentage of free disk space available for temporary query files, divided among sessions. By default, all databases share half of the free space. */
    readonly tempFilePercent?: number | null;
};

/** A PostgreSQL setting. Use text for units, lists, decimal values and other PostgreSQL syntax. */
export type PostgresSetting = string | number | boolean;

export type PreviewPolicy = {
    /** Named environment to use as the preview template. */
    readonly environment: `environment:${string}`;
    /** Maximum lifetime from pull request creation. */
    readonly lifetime: Duration;
};

/** Application process or one-time task. Continuous processes restart after exit. */
export type Process = {
    /** CPUs requested and limited per replica. Omit for no limit. */
    readonly cpus?: number | null;
    /** Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command. */
    readonly entry?: readonly [string, ...ReadonlyArray<string>] | null;
    /** Number of GPUs required per replica. Omit to request none. */
    readonly gpus?: number | null;
    /** Readiness criteria and shutdown behavior. */
    readonly keep?: Steady;
    /** Memory requested and limited per replica. Omit for no limit. */
    readonly memory?: Size | null;
    /** Choose continuous execution, a task that runs once per release, or a seed task for an app-local PostgreSQL request. */
    readonly once?: Once;
    /** Listening port used by routes and portless readiness probes. Static file servers default to 8787. Tasks cannot listen on a port. */
    readonly port?: number | null;
};

/** Reference to a process by app and process name. Use it in route and placement definitions. */
export type ProcessReference = {
    /** App that declares the process. */
    readonly app: `app:${string}`;
    /** Process name as declared in the app's `processes` map. */
    readonly process: string;
};

/** Job queue options, including identity, retention, and transactional database selection. */
export type Queue = {
    /** PostgreSQL request used by a private queue. For a named queue, configure the receiving database on `receive`. */
    readonly database?: string | {
        readonly postgres: Postgres;
    };
    /** PostgreSQL request for transactional sending. Specify it when the sending app has more than one PostgreSQL request. The receiver chooses its database separately. */
    readonly from?: string | {
        readonly postgres: Postgres;
    };
    /** Name shared by sending and receiving apps. Omit for an app-private queue. */
    readonly name?: string;
    /** Retention of completed and dead-letter jobs. Defaults to 7 days. */
    readonly retention?: Duration;
};

/** When a started workload counts as ready: on the word of systemd's notify protocol, or once a probe answers. */
export type Ready = "notify" | {
    /** Where the request goes. */
    readonly http: Http;
    /** How long a start may take to pass its probe: 60 seconds unless stated. */
    readonly within?: Duration;
} | {
    /** Port that accepts. */
    readonly tcp: number;
    /** How long a start may take to pass its probe: 60 seconds unless stated. */
    readonly within?: Duration;
} | {
    /** Command that succeeds. */
    readonly exec: readonly [string, ...ReadonlyArray<string>];
    /** How long a start may take to pass its probe: 60 seconds unless stated. */
    readonly within?: Duration;
};

/** Receiver for a named queue. Jobs run in the app's chosen PostgreSQL database. */
export type Receive = {
    /** This app's PostgreSQL request for processing jobs. Specify it when the app has more than one PostgreSQL request. */
    readonly database?: string | {
        readonly postgres: Postgres;
    } | null;
    /** Named queue this app receives from. */
    readonly queue: {
        readonly queue: Queue & Required<Pick<Queue, "name">>;
    };
};

/** A redirect of a native client: an absolute URI of its own scheme or of `https`, or of `http` to `localhost` or a loopback address. */
export type Redirect = string;

/** Events that renew the lifetime of an expiring container. */
export type Renew = "activity";

export type Repository = {
    readonly name: string;
    readonly owner: string;
};

/** Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend. */
export type Request = {
    readonly postgres: Postgres;
} | {
    readonly bucket: Objects;
} | "cache" | "kv" | {
    readonly stream: Stream;
} | {
    readonly queue: Queue;
} | {
    readonly receive: Receive;
} | {
    readonly identity: Identity;
} | ProcessReference | "queue";

export type ReservedAddress = {
    readonly attachment?: AddressAttachment | null;
    readonly credential?: string | null;
    readonly name: string;
    /** Azure resource group for the public address. Omit elsewhere. */
    readonly resourceGroup?: string | null;
    /** Machine declaration identifying the reserved address's provider and location. */
    readonly scope: `machine:${string}`;
    readonly source: AddressSource;
};

/** Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category. */
export type ResourceKind = "postgres" | "bucket" | "cache" | "kv" | "stream" | "identity";

/** Restart policy after a daemon or container exits. */
export type Restart = "never" | "on-failure" | "always";

export type RetireMachine = {
    /** Account and location of the server to retire. */
    readonly capacity: Capacity;
    readonly machine: `machine:${string}`;
    /** Provider-assigned ID of the server to retire. The environment must already manage it. */
    readonly providerId: string;
    readonly storage?: StorageDisposition;
};

/** Map a hostname and path to an app process, container, or identity endpoint. */
export type Route = {
    readonly edge?: import("#/providers/cloudflare").Edge | null;
    /** URL path prefix that matches the path and its descendants. Defaults to `/`. */
    readonly path?: string | null;
    /** Subdomain within the DNS zone. Defaults to the zone apex for workloads and `auth` for identity. */
    readonly subdomain?: string | null;
    /** Process, container, or identity endpoint that receives matching requests. */
    readonly target: ProcessReference | `container:${string}` | "identity";
    /** Time the reverse proxy waits for an upstream response. Omit to use the proxy's default. */
    readonly timeout?: Duration | null;
    readonly visibility?: Visibility;
    /** DNS zone override for this route. Defaults to the environment's zone. */
    readonly zone?: Zone | null;
};

export type Route53Zone = {
    readonly credential?: string | null;
    /** The Route 53 hosted zone ID, which distinguishes zones with the same domain. */
    readonly hostedZone: string;
    /** Zone domain, serialized as `zone:<domain>`. */
    readonly id: `zone:${string}`;
    /** The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint. */
    readonly region?: string | null;
};

export type S3Compatible = {
    readonly bucket: string;
    /** Credential variable prefix for the S3-compatible store. */
    readonly credential?: string | null;
    readonly endpoint: Endpoint;
    readonly region: string;
};

/** Scheduling mode for environment workloads. */
export type Scheduling = "machine" | "cluster";

export type SchemaRisk = "drop-schema" | "drop-table" | "drop-column" | "drop-sequence" | "drop-type" | "alter-column-type" | "restart-sequence";

/** User or system service manager scope. */
export type Scope = "user" | "system";

/** An application or service endpoint that publishes Prometheus metrics in this environment. */
export type Scrape = {
    /** Exact HTTP or HTTPS metrics endpoint, including its path. */
    readonly endpoint: Endpoint;
    /** Maximum response size to ingest from this endpoint. */
    readonly maximum?: Size | null;
    /** Name identifying the service in the captured metrics. */
    readonly service: string;
    /** Time allowed for one scrape before recording the endpoint as unavailable. */
    readonly timeout?: Duration | null;
};

/** Self-hosted service implementation that replaces the default for its category. */
export type SelfHostedService = "redis" | "rustfs";

/** Provider server to create or use for a machine. */
export type Server = {
    readonly existing: {
        /** Provider-assigned server ID, name, or resource path in the selected account. */
        readonly id: string;
        readonly policy?: ExistingPolicy;
        readonly port?: number;
        /** Use a private address reachable from the engine. */
        readonly private?: boolean;
        readonly user?: UserName;
    };
} | {
    readonly "digitalocean.droplet": {
        /** An image slug or numeric ID in the declared region. */
        readonly image: string;
        readonly ipv6?: boolean;
        /** An existing subnet UUID. Omit when a declared subnet assigns this machine. */
        readonly subnet?: string | null;
        /** VPC UUID. Omit to use the regional default VPC. */
        readonly vpc?: string | null;
    };
} | {
    readonly "aws.instance": AwsLaunch;
} | {
    readonly "google.instance": GoogleLaunch;
} | {
    readonly "azure.vm": AzureLaunch;
} | {
    readonly "hostinger.order": HostingerLaunch;
} | {
    readonly "incus.instance": IncusLaunch;
};

/** Application setting supplied as a plain value or retrieved from the secret store. */
export type Setting = {
    readonly setting: string;
} | import("#/values").Distinct<"secret">;

/** Shutdown signal name without the `SIG` prefix. */
export type Signal = "HUP" | "INT" | "QUIT" | "KILL" | "USR1" | "USR2" | "TERM" | "WINCH";

/** Positive byte count. Accepts bytes or SI and IEC units such as `50 MB` and `8GiB`. */
export type Size = string;

export type SnapshotSource = {
    readonly copyDisk: {
        readonly disk: string;
    };
} | {
    readonly adoptSnapshot: {
        readonly credential?: string | null;
        readonly id: string;
        readonly scope: `machine:${string}`;
    };
};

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
    readonly user?: UserName;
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
        readonly key?: string | null;
        /** SSH agent socket path. Defaults to `SSH_AUTH_SOCK`. */
        readonly socket?: string | null;
    };
} | {
    readonly sshCertificate: {
        /** Contents of the OpenSSH user certificate file, usually named `-cert.pub`. */
        readonly certificate: string;
    };
};

/** When a daemon or container starts. */
export type Start = "boot" | "login" | "manual";

export type StaticRoute = {
    readonly to: IpNet;
    /** The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet. */
    readonly via: `machine:${string}`;
};

/** Readiness and shutdown settings for an application process. */
export type Steady = {
    /** Readiness probe. A running process is ready by default unless its source supplies a probe. */
    readonly ready?: Ready | null;
    /** Shutdown signal and grace period. */
    readonly stop?: Stop;
};

/** Shutdown signal and time before forced termination. */
export type Stop = {
    /** Initial shutdown signal. Defaults to `TERM` or the container image's stop signal. */
    readonly signal?: Signal | null;
    /** Grace period before forced termination. Defaults to 10 seconds. */
    readonly within?: Duration;
};

export type StorageDisposition = "retain" | "delete";

/** A stream with separate retained history and an optional transactional publishing database. */
export type Stream = {
    /** PostgreSQL request for transactional publishing through its outbox. Omit to use the app's sole PostgreSQL request when one exists. */
    readonly from?: string | {
        readonly postgres: Postgres;
    };
    /** Entries per partition. Retention removes whole partitions. Defaults to 200,000. */
    readonly partition?: number;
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

export type Subnet = {
    readonly cidr: IpNet;
    /** Native identity of an existing subnet to adopt. */
    readonly existing?: string | null;
    /** Provider availability zone or region for this subnet. */
    readonly location?: string | null;
    readonly machines?: ReadonlyArray<`machine:${string}`>;
    /** DigitalOcean NAT gateway for outbound traffic from this IPv4 subnet. */
    readonly nat?: Nat | null;
    readonly routes?: ReadonlyArray<StaticRoute>;
};

export type Telemetry = {
    /** Collector base URL. HTTP exporters append the path for each signal. */
    readonly endpoint: Endpoint;
    readonly logs?: Exporter | null;
    readonly metrics?: Exporter | null;
    /** Export transport. Defaults to OTLP over HTTP with binary protobuf. */
    readonly protocol?: OtlpProtocol | null;
    /** Maximum export request size. Defaults to 64 MiB. */
    readonly request?: Size | null;
    /** Maximum collector response size. Defaults to 4 MiB. */
    readonly response?: Size | null;
    readonly traces?: Exporter | null;
};

export type Tunnel = {
    /** Enable Cloudflare caching where the origin's response permits it. */
    readonly cache?: boolean;
    /** Credential prefix for the account managing this tunnel. */
    readonly credential?: string | null;
};

/** Name of a user of a host: one a daemon runs as, or one a machine is reached as. */
export type UserName = string;

export type VirtualNetwork = {
    /** Nonoverlapping IPv4 or IPv6 CIDR blocks for the network. */
    readonly blocks: readonly [IpNet, ...ReadonlyArray<IpNet>];
    readonly name: string;
    /** Source CIDRs for public SSH on a virtual network this environment creates. Required when a machine in the network exposes SSH. */
    readonly operators?: ReadonlyArray<IpNet>;
    /** Other networks in this environment to peer with. Declare each peering once. */
    readonly peers?: ReadonlyArray<string>;
    readonly provider?: NetworkProvider | null;
    readonly subnets?: ReadonlyArray<Subnet>;
};

export type Visibility = "public" | "private";

/** A day of the week, by its first three letters. */
export type Weekday = "mon" | "tue" | "wed" | "thu" | "fri" | "sat" | "sun";

/** Weekly UTC maintenance window for operations that pause writes. */
export type Window = {
    /** Exclusive end hour in UTC, from 0 through 23. An earlier end crosses midnight. Start and end must differ. */
    readonly end: number;
    /** Inclusive start hour in UTC, from 0 through 23. */
    readonly start: number;
    /** Weekdays on which the window starts. Specify at least one. */
    readonly weekdays: readonly [Weekday, ...ReadonlyArray<Weekday>];
};

/** A folder a daemon runs in: a path from `/` with no `..` name, no NUL character, and no whitespace at its end. */
export type WorkingDirectory = string;

/** Existing DNS zone and the information needed to locate it at its provider. */
export type Zone = {
    readonly "cloudflare.zone": CloudflareZone;
} | {
    readonly "digitalocean.zone": DigitaloceanZone;
} | {
    readonly "aws.route53": Route53Zone;
} | {
    readonly "google.dns": GoogleDnsZone;
} | {
    readonly "azure.dns": AzureDnsZone;
} | {
    readonly externalZone: {
        /** Zone domain, serialized as `zone:<domain>`. */
        readonly id: `zone:${string}`;
    };
};

/** @param email Contact address for the ACME account. */
export function acme(email: string, options: Omit<Acme, "email"> = {}): Acme {
    return written({ ...options, email: email });
}

export function allocateAddress(family: AddressFamily): {
    readonly allocateAddress: {
        readonly family: AddressFamily;
    };
} {
    return written({ allocateAddress: { family: family } });
}

export function adoptAddress(id: string): {
    readonly adoptAddress: {
        readonly id: string;
    };
} {
    return written({ adoptAddress: { id: id } });
}

export type AppDeclaration<_Processes extends Readonly<Record<string, Process>> | undefined = undefined> = Omit<App, "processes"> & (_Processes extends Readonly<Record<string, object>> ? { readonly processes: import("#/values").Attached<_Processes, ProcessReference> } : Pick<App, "processes">) & { readonly [reference]: ProcessReference };

/**
 * Deployable application with a source, processes, resource requests, and settings.
 *
 * @param name Unique app name within the backend. The serialized ID starts with `app:`.
 * @param source Application build input, static files, or prebuilt image.
 */
export function app<_Processes extends Readonly<Record<string, Process>> | undefined = undefined>(name: string, source: Source, options?: Omit<App, "id" | "source" | "processes" | "resources"> & {
    /** Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process. */
    readonly processes?: _Processes;
    /** Resource and process requests keyed by the names the app uses to access them. */
    readonly resources?: { readonly [key: string]: Request | ((Process | App) & { readonly [reference]: ProcessReference }) };
}): AppDeclaration<_Processes>;
export function app(name: string, source: Source, options: Omit<App, "id" | "source" | "resources"> & {
    /** Resource and process requests keyed by the names the app uses to access them. */
    readonly resources?: { readonly [key: string]: Request | ((Process | App) & { readonly [reference]: ProcessReference }) };
} = {}): App {
    const { processes: _0, resources: _1, ..._options } = options;
    return written({ ..._options, id: named("app", name, "app", "name"), source: keyed(source, options.settings, [["files", "from", "node", "env", null], ["files", "from", "python", "env", null], ["files", "from", "dotnet", "env", null], ["files", "from", "rust", "env", null], ["node", "env", null], ["python", "env", null], ["dotnet", "env", null], ["rust", "env", null]]), ...(_0 !== undefined && { processes: attach(keyed(_0, options.resources, [[null, "once", "seed", "database"]]), (key): ProcessReference => ({ app: named("app", name, "app", "name"), process: key }), "app", "processes") }), ...(_1 !== undefined && { resources: keyed(project(_1), options.resources, [[null, "stream", "from"], [null, "queue", "database"], [null, "queue", "from"], [null, "receive", "database"]]) }) }, { field: "processes", implied: { app: named("app", name, "app", "name"), process: "web" } });
}

/** @param scope Machine declaration identifying the disk's provider and location. Disk lifetime is independent of the machine. */
export function disk(name: string, scope: Machine, source: DiskSource, options: Omit<Disk, "name" | "scope" | "source"> = {}): {
    readonly disk: Disk;
} {
    return written({ disk: { ...options, name: name, scope: refer<`machine:${string}`>(scope, { kinds: ["machine"] }, "disk", "scope"), source: source } });
}

export function diskSnapshot(name: string, source: SnapshotSource): {
    readonly diskSnapshot: DiskSnapshot;
} {
    return written({ diskSnapshot: { name: name, source: source } });
}

/** @param scope Machine declaration identifying the reserved address's provider and location. */
export function reservedAddress(name: string, scope: Machine, source: AddressSource, options: Omit<ReservedAddress, "name" | "scope" | "source"> = {}): {
    readonly reservedAddress: ReservedAddress;
} {
    return written({ reservedAddress: { ...options, name: name, scope: refer<`machine:${string}`>(scope, { kinds: ["machine"] }, "reservedAddress", "scope"), source: source } });
}

/** @param machine Stopped machine whose boot disk becomes the image. */
export function machineImage(name: string, machine: Machine): {
    readonly machineImage: MachineImage;
} {
    return written({ machineImage: { name: name, machine: refer<`machine:${string}`>(machine, { kinds: ["machine"] }, "machineImage", "machine") } });
}

/**
 * A package folder of a pnpm workspace.
 *
 * @param folder Package directory relative to the repository root.
 */
export function node(folder: string, options: Omit<Package, "folder" | "env"> & {
    /** Build environment variables mapped to plain app settings by setting key. */
    readonly env?: { readonly [key: string]: Setting };
} = {}): {
    readonly node: Package;
} {
    return written({ node: { ...options, folder: folder } });
}

/**
 * A project folder of a uv workspace.
 *
 * @param folder Package directory relative to the repository root.
 */
export function python(folder: string, options: Omit<Package, "folder" | "env"> & {
    /** Build environment variables mapped to plain app settings by setting key. */
    readonly env?: { readonly [key: string]: Setting };
} = {}): {
    readonly python: Package;
} {
    return written({ python: { ...options, folder: folder } });
}

/**
 * A .NET project file.
 *
 * @param project Project file path relative to the repository root.
 */
export function dotnet(project: string, options: Omit<Dotnet, "project" | "env"> & {
    /** Build environment variables mapped to plain app settings by setting key. */
    readonly env?: { readonly [key: string]: Setting };
} = {}): {
    readonly dotnet: Dotnet;
} {
    return written({ dotnet: { ...options, project: project } });
}

/**
 * A crate folder of a Cargo workspace.
 *
 * @param folder Crate directory relative to the repository root.
 */
export function rust(folder: string, options: Omit<Crate, "folder" | "env"> & {
    /** Build environment variables mapped to plain app settings by setting key. */
    readonly env?: { readonly [key: string]: Setting };
} = {}): {
    readonly rust: Crate;
} {
    return written({ rust: { ...options, folder: folder } });
}

/** Upload an executable from the specified file path. */
export function file(file: string): {
    readonly file: string;
} {
    return written({ file: file });
}

/** Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`. */
export function s3Compatible(bucket: string, options: Omit<S3Compatible, "bucket">): {
    readonly "s3.compatible": S3Compatible;
} {
    return written({ "s3.compatible": { ...options, bucket: bucket } });
}

/** Existing machine reached over SSH. */
export function ssh(options: Ssh): {
    readonly ssh: Ssh;
} {
    return written({ ssh: { ...options } });
}

/**
 * Standalone Docker container with its own lifetime and restart policy.
 *
 * @param name Unique container name within its environment. The serialized ID starts with `container:`.
 */
export function container(name: string, options: Omit<Container, "id">): Container {
    return written({ ...options, id: named("container", name, "container", "name") });
}

/**
 * Native service managed by launchd on macOS or systemd on Linux.
 *
 * @param name Unique daemon name within its environment. The serialized ID starts with `daemon:`.
 */
export function daemon(name: string, options: Omit<Daemon, "id" | "after"> & {
    /** Daemons that must start before this one. */
    readonly after?: ReadonlyArray<Daemon>;
}): Daemon {
    const { after: _0, ..._options } = options;
    return written({ ..._options, id: named("daemon", name, "daemon", "name"), ...(_0 !== undefined && { after: refer<ReadonlyArray<`daemon:${string}`>>(_0, { each: { kinds: ["daemon"] } }, "daemon", "after") }) });
}

export function newDisk(size: Size): {
    readonly newDisk: {
        readonly size: Size;
    };
} {
    return written({ newDisk: { size: size } });
}

export function adoptDisk(id: string, options: {
    readonly size?: Size | null;
} = {}): {
    readonly adoptDisk: {
        readonly id: string;
        readonly size?: Size | null;
    };
} {
    return written({ adoptDisk: { ...options, id: id } });
}

export function restoreDisk(snapshot: string, size: Size): {
    readonly restoreDisk: {
        readonly size: Size;
        readonly snapshot: string;
    };
} {
    return written({ restoreDisk: { snapshot: snapshot, size: size } });
}

type BackendOptions = Omit<Document, "backend" | "apps" | "environments" | "local" | "schema">;

/**
 * Backend definition containing apps, environments, and defaults shared across deployments.
 *
 * @param backend Backend name used to identify its deployments and resources.
 */
export function backend(backend: string, ...declarations: (App | Environment | Local)[] | [...(App | Environment | Local)[], options: BackendOptions]): Document {
    const options = compose<BackendOptions>(declarations, { app: "apps", environment: "environments", local: "local" }, "backend");
    return written({ ...options, backend: backend, schema: version });
}

type EnvironmentOptions = Omit<Environment, "id" | "apps" | "containers" | "daemons" | "instances" | "machines"> & {
    /** Nonempty list of apps to run in this environment. Omit to run every app in the backend. */
    readonly apps?: readonly [App, ...ReadonlyArray<App>] | null;
};

/**
 * Deployment environment with its own machines, services, application settings, and routes.
 *
 * @param name Environment name. The serialized ID starts with `environment:`. `local` is reserved for development.
 */
export function environment(name: string, ...declarations: (Container | Daemon | Instance | Machine)[] | [...(Container | Daemon | Instance | Machine)[], options: EnvironmentOptions]): Environment {
    const options = compose<EnvironmentOptions>(declarations, { container: "containers", daemon: "daemons", instance: "instances", machine: "machines" }, "environment");
    const { apps: _0, ..._options } = options;
    return written({ ..._options, id: named("environment", name, "environment", "name"), ...(_0 !== undefined && { apps: _0 === null ? null : refer<readonly [`app:${string}`, ...ReadonlyArray<`app:${string}`>]>(_0, { each: { kinds: ["app"] } }, "environment", "apps") }) });
}

/** @param endpoint Exact endpoint for this signal, including its complete path for OTLP over HTTP. */
export function otlp(endpoint: Endpoint, options: Omit<Exporter, "endpoint"> = {}): Exporter {
    return written({ ...options, endpoint: endpoint });
}

/** @param machine The machine holding the stable route endpoint. */
export function ingress(machine: Machine, options: Omit<Ingress, "machine"> = {}): Ingress {
    return written({ ...options, machine: refer<`machine:${string}`>(machine, { kinds: ["machine"] }, "ingress", "machine") });
}

/**
 * Named service instance. Assign resources to it with `serves` and select its location with a placement rule.
 *
 * @param service Resource category this instance serves, such as `postgres` or `bucket`.
 * @param name Unique instance name within its environment. The serialized ID starts with `instance:`.
 */
export function instance(service: typeof postgres | typeof bucket | typeof cache | typeof kv | typeof stream | typeof identity, name: string, options: Omit<Instance, "service" | "id" | "serves"> & {
    /** Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. Named queues with their own database can be assigned to PostgreSQL. */
    readonly serves?: readonly [{
        readonly queue: Queue & Required<Pick<Queue, "name">>;
    } | App, ...ReadonlyArray<{
        readonly queue: Queue & Required<Pick<Queue, "name">>;
    } | App>] | null;
} = {}): Instance {
    const { serves: _0, ..._options } = options;
    return written({ ..._options, service: refer<ResourceKind>(service, { builders: [[postgres, "postgres"], [bucket, "bucket"], [cache, "cache"], [kv, "kv"], [stream, "stream"], [identity, "identity"]] }, "instance", "service"), id: named("instance", name, "instance", "name"), ...(_0 !== undefined && { serves: _0 === null ? null : refer<readonly [{
        readonly queue: Queue & Required<Pick<Queue, "name">>;
    } | `app:${string}`, ...ReadonlyArray<{
        readonly queue: Queue & Required<Pick<Queue, "name">>;
    } | `app:${string}`>]>(_0, { each: { kinds: ["app"], tags: ["queue"] } }, "instance", "serves") }) });
}

/** Remove when the container stops or the last session connection closes. */
export function ephemeral(): "ephemeral" {
    return "ephemeral";
}

/**
 * Remove when the lifetime expires. The renewal rule can extend it.
 *
 * @param time Lifetime before automatic removal.
 */
export function expiring(time: Duration, options: {
    /** Event that renews the container's lifetime. */
    readonly renew?: Renew | null;
} = {}): {
    readonly expiring: {
        /** Event that renews the container's lifetime. */
        readonly renew?: Renew | null;
        /** Lifetime before automatic removal. */
        readonly time: Duration;
    };
} {
    return written({ expiring: { ...options, time: time } });
}

/** Keep until explicitly removed. */
export function stable(): "stable" {
    return "stable";
}

type LocalOptions = Omit<Local, "containers" | "daemons" | "instances">;

/** Development configuration for the computer running the engine. */
export function local(...declarations: (Container | Daemon | Instance)[] | [...(Container | Daemon | Instance)[], options: LocalOptions]): Local {
    const options = compose<LocalOptions>(declarations, { container: "containers", daemon: "daemons", instance: "instances" }, "local");
    return written({ ...options }, "local");
}

/**
 * Machine available for deployment in an environment.
 *
 * @param name Unique machine name within the backend. The serialized ID starts with `machine:`.
 * @param capacity Provider offering or existing machine reached over SSH.
 */
export function machine(name: string, capacity: Capacity, options: Omit<Machine, "id" | "capacity"> = {}): Machine {
    return written({ ...options, id: named("machine", name, "machine", "name"), capacity: capacity });
}

export function nat(options: Nat = {}): Nat {
    return written({ ...options });
}

/**
 * Overrides for one app's plain settings in an environment.
 *
 * @param app App receiving the overrides.
 * @param values Replacement values keyed by the app's declared setting names.
 */
export function override(app: App, values: { readonly [key: string]: string }): Override {
    return written({ app: refer<`app:${string}`>(app, { kinds: ["app"] }, "override", "app"), values: values });
}

/**
 * Placement rule for a workload or service instance, including its eligible destinations and replica count.
 *
 * @param workload Process, container, daemon, named instance, or resource category to place.
 */
export function place(workload: (Process | App) & { readonly [reference]: ProcessReference } | Container | Daemon | Instance | typeof postgres | typeof bucket | typeof cache | typeof kv | typeof stream | typeof identity, options: Omit<Place, "workload" | "on"> & {
    /** Eligible machines or a hosted service in the same category. Omit to use the configured hosted service or all machines in the environment. */
    readonly on?: Machine | readonly [Machine, ...ReadonlyArray<Machine>] | HostedService | null;
} = {}): Place {
    const { on: _0, ..._options } = options;
    return written({ ..._options, workload: refer<ProcessReference | `container:${string}` | `daemon:${string}` | `instance:${string}` | ResourceKind>(workload, { kinds: ["container", "daemon", "instance"], rows: true, builders: [[postgres, "postgres"], [bucket, "bucket"], [cache, "cache"], [kv, "kv"], [stream, "stream"], [identity, "identity"]] }, "place", "workload"), ...(_0 !== undefined && { on: _0 === null ? null : refer<`machine:${string}` | readonly [`machine:${string}`, ...ReadonlyArray<`machine:${string}`>] | HostedService>(_0, { kinds: ["machine"], words: ["cloudflare.r2", "doppler.project"], tags: ["aws.rds", "azure.flexibleServer", "google.cloudSql", "digitalocean.postgres", "aws.objectStorage", "digitalocean.spaces"], each: { kinds: ["machine"] } }, "place", "on") }) });
}

/** A PostgreSQL database. */
export function postgres(options: Postgres = {}): {
    readonly postgres: Postgres;
} {
    return written({ postgres: { ...options } });
}

type BucketOptions = Omit<Objects, "name">;

/**
 * Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app.
 *
 * @param name Shared bucket name. Omit to create a bucket private to the app.
 */
export function bucket(name?: string, options?: BucketOptions): {
    readonly bucket: Objects;
};
export function bucket(options: BucketOptions): {
    readonly bucket: Objects;
};
export function bucket(name?: string | BucketOptions, options: BucketOptions = {}): {
    readonly bucket: Objects;
} {
    if (typeof name === "object") [name, options] = [undefined, name];
    return written({ bucket: { ...options, ...(name !== undefined && { name: name }) } });
}

/** Cache with isolated keys and pub/sub channels. The server can evict cached keys. */
export function cache(): "cache" {
    return "cache";
}

/** Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired. */
export function kv(): "kv" {
    return "kv";
}

/** Append-only event stream with configurable retention. */
export function stream(options: Omit<Stream, "from"> & {
    /** PostgreSQL request for transactional publishing through its outbox. Omit to use the app's sole PostgreSQL request when one exists. */
    readonly from?: string | {
        readonly postgres: Postgres;
    };
} = {}): {
    readonly stream: Stream;
} {
    return written({ stream: { ...options } });
}

type QueueOptions = Omit<Queue, "name" | "database" | "from"> & {
    /** PostgreSQL request used by a private queue. For a named queue, configure the receiving database on `receive`. */
    readonly database?: string | {
        readonly postgres: Postgres;
    };
    /** PostgreSQL request for transactional sending. Specify it when the sending app has more than one PostgreSQL request. The receiver chooses its database separately. */
    readonly from?: string | {
        readonly postgres: Postgres;
    };
};

/** A queue its app alone holds, kept at its default retention. */
export function queue(): "queue";
/**
 * Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs.
 *
 * @param name Name shared by sending and receiving apps. Omit for an app-private queue.
 */
export function queue(name: string, options?: QueueOptions & { readonly database?: never }): { readonly queue: Queue & Required<Pick<Queue, "name">> };
export function queue(options: QueueOptions & { readonly from?: never; } & (Required<Pick<QueueOptions, "database">> | Required<Pick<QueueOptions, "retention">>)): {
    readonly queue: Queue;
};
export function queue(options: QueueOptions & { readonly from?: never; }): "queue" | {
    readonly queue: Queue;
};
export function queue(name?: string | QueueOptions, options: QueueOptions = {}): "queue" | {
    readonly queue: Queue;
} {
    if (typeof name === "object") [name, options] = [undefined, name];
    return name === undefined && options.database === undefined && options.from === undefined && options.retention === undefined ? "queue" : written({ queue: { ...options, ...(name !== undefined && { name: name }) } });
}

/**
 * Receive and process jobs from a named queue. Exactly one app can receive from each named queue.
 *
 * @param queue Named queue this app receives from.
 */
export function receive(queue: {
    readonly queue: Queue & Required<Pick<Queue, "name">>;
}, options: {
    /** This app's PostgreSQL request for processing jobs. Specify it when the app has more than one PostgreSQL request. */
    readonly database?: string | {
        readonly postgres: Postgres;
    } | null;
} = {}): {
    readonly receive: Receive;
} {
    return written({ receive: { ...options, queue: shared(queue, "queue", "from") } });
}

/** Access to the environment's identity provider. An app can validate tokens and register a client for sign-in. */
export function identity(options: Identity = {}): {
    readonly identity: Identity;
} {
    return written({ identity: { ...options } });
}

/**
 * @param capacity Account and location of the server to retire.
 * @param providerId Provider-assigned ID of the server to retire. The environment must already manage it.
 */
export function retireMachine(machine: Machine, capacity: Capacity, providerId: string, options: Omit<RetireMachine, "machine" | "capacity" | "providerId"> = {}): RetireMachine {
    return written({ ...options, machine: refer<`machine:${string}`>(machine, { kinds: ["machine"] }, "retireMachine", "machine"), capacity: capacity, providerId: providerId });
}

/**
 * Map a hostname and path to an app process, container, or identity endpoint.
 *
 * @param target Process, container, or identity endpoint that receives matching requests.
 */
export function route(target: (Process | App) & { readonly [reference]: ProcessReference } | Container | typeof identity, options: Omit<Route, "target"> = {}): Route {
    return written({ ...options, target: refer<ProcessReference | `container:${string}` | "identity">(target, { kinds: ["container"], rows: true, builders: [[identity, "identity"]] }, "route", "target") });
}

/**
 * An application or service endpoint that publishes Prometheus metrics in this environment.
 *
 * @param endpoint Exact HTTP or HTTPS metrics endpoint, including its path.
 * @param service Name identifying the service in the captured metrics.
 */
export function scrape(endpoint: Endpoint, service: string, options: Omit<Scrape, "endpoint" | "service"> = {}): Scrape {
    return written({ ...options, endpoint: endpoint, service: service });
}

/** Use Redis for cache and durable key-value storage. */
export function redis(): "redis" {
    return "redis";
}

/** RustFS object storage. Self-hosted deployment with RustFS is unavailable. */
export function rustfs(): "rustfs" {
    return "rustfs";
}

/** @param id Provider-assigned server ID, name, or resource path in the selected account. */
export function existing(id: string, options: {
    readonly policy?: ExistingPolicy;
    readonly port?: number;
    /** Use a private address reachable from the engine. */
    readonly private?: boolean;
    readonly user?: UserName;
} = {}): {
    readonly existing: {
        /** Provider-assigned server ID, name, or resource path in the selected account. */
        readonly id: string;
        readonly policy?: ExistingPolicy;
        readonly port?: number;
        /** Use a private address reachable from the engine. */
        readonly private?: boolean;
        readonly user?: UserName;
    };
} {
    return written({ existing: { ...options, id: id } });
}

/** Plain default value that an environment can override. */
export function setting(setting: string): {
    readonly setting: string;
} {
    return written({ setting: setting });
}

/** Value resolved from the environment's secret store. */
export function secret(): import("#/values").Distinct<"secret"> {
    return distinct("secret");
}

export function copyDisk(disk: string): {
    readonly copyDisk: {
        readonly disk: string;
    };
} {
    return written({ copyDisk: { disk: disk } });
}

export function adoptSnapshot(scope: Machine, id: string, options: {
    readonly credential?: string | null;
} = {}): {
    readonly adoptSnapshot: {
        readonly credential?: string | null;
        readonly id: string;
        readonly scope: `machine:${string}`;
    };
} {
    return written({ adoptSnapshot: { ...options, scope: refer<`machine:${string}`>(scope, { kinds: ["machine"] }, "adoptSnapshot", "scope"), id: id } });
}

/**
 * Static files served directly or produced by an app build.
 *
 * @param folder Directory to serve, relative to the repository root or the project built by `from`.
 * @param from Source project that builds the files to serve.
 */
export function files(folder: string, from?: Base | null): {
    readonly files: Files;
} {
    return written({ files: { folder: folder, ...(from !== undefined && { from: from }) } });
}

/**
 * Existing container image pinned by digest.
 *
 * @param reference Container image reference pinned by digest.
 */
export function image(reference: string): {
    readonly image: Image;
} {
    return written({ image: { reference: reference } });
}

/** Authenticate through a local SSH agent. */
export function sshAgent(options: {
    /** OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent. */
    readonly key?: string | null;
    /** SSH agent socket path. Defaults to `SSH_AUTH_SOCK`. */
    readonly socket?: string | null;
} = {}): {
    readonly sshAgent: {
        /** OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent. */
        readonly key?: string | null;
        /** SSH agent socket path. Defaults to `SSH_AUTH_SOCK`. */
        readonly socket?: string | null;
    };
} {
    return written({ sshAgent: { ...options } });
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
} {
    return written({ sshCertificate: { certificate: certificate } });
}

/** @param via The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet. */
export function staticRoute(to: IpNet, via: Machine): StaticRoute {
    return written({ to: to, via: refer<`machine:${string}`>(via, { kinds: ["machine"] }, "staticRoute", "via") });
}

export function subnet(cidr: IpNet, options: Omit<Subnet, "cidr" | "machines"> & {
    readonly machines?: ReadonlyArray<Machine>;
} = {}): Subnet {
    const { machines: _0, ..._options } = options;
    return written({ ..._options, cidr: cidr, ...(_0 !== undefined && { machines: refer<ReadonlyArray<`machine:${string}`>>(_0, { each: { kinds: ["machine"] } }, "subnet", "machines") }) });
}

/** @param endpoint Collector base URL. HTTP exporters append the path for each signal. */
export function telemetry(endpoint: Endpoint, options: Omit<Telemetry, "endpoint"> = {}): Telemetry {
    return written({ ...options, endpoint: endpoint });
}

/** @param blocks Nonoverlapping IPv4 or IPv6 CIDR blocks for the network. */
export function vpc(name: string, blocks: readonly [IpNet, ...ReadonlyArray<IpNet>], options: Omit<VirtualNetwork, "name" | "blocks"> = {}): VirtualNetwork {
    return written({ ...options, name: name, blocks: blocks });
}

/**
 * Domain managed outside the engine. DNS records are observed through DNS queries.
 *
 * @param domain Zone domain, serialized as `zone:<domain>`.
 */
export function externalZone(domain: string): {
    readonly externalZone: {
        /** Zone domain, serialized as `zone:<domain>`. */
        readonly id: `zone:${string}`;
    };
} {
    return written({ externalZone: { id: named("zone", domain, "externalZone", "domain") } });
}
