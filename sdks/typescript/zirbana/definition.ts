// --- [DECLARATIONS] -------------------------------------------------------------------

import {attach, distinct, keyed, named, project, refer, reference, version, written} from "./values.ts";

export type Acme = {
    /** The ACME directory URL. Omit it to use the ingress provider's default. */
    readonly directory?: Endpoint | null;
    /** Contact address for the ACME account. */
    readonly email: string;
};

export type AddressAttachment = {
    /** Provider interface identity when the machine has no unique primary interface. */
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

/** An app of a backend: its identity and source, the parts it needs, the settings it reads, and the processes it runs. */
export type App = {
    /** Identity of this app: `app:` and the name its writer chose. */
    readonly id: `app:${string}`;
    /** Each share of a part this app requests, under the key its code reads it by. */
    readonly needs?: { readonly [key: string]: Request };
    /** Each process this app runs, by its name, each of which its builder returns with a reference that a place row and a route print. */
    readonly processes?: { readonly [key: string]: Process };
    /** Each setting this app reads, under its key. */
    readonly settings?: { readonly [key: string]: Setting };
    /** What the engine builds this app's image from. */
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

/** How many starts a supervisor tries: a count, or no limit. */
export type Attempts = "unlimited" | number;

/** An EC2 instance type in an AWS region. */
export type AwsEc2 = {
    /** Prefix of the credential variables for this account. */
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

/** Amazon S3 for app object storage in an AWS region. */
export type AwsObjectStorage = {
    readonly credential?: string | null;
    /** The AWS region. */
    readonly region: string;
};

/** Amazon RDS for PostgreSQL in an AWS region. */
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
    /** The identity of the zone, including its domain. */
    readonly id: `zone:${string}`;
    readonly resourceGroup: string;
    readonly subscription: string;
};

/** Azure Database for PostgreSQL Flexible Server in a subscription and region. */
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
    /** Prefix of the credential variables for this account. */
    readonly credential?: string | null;
    /** The Azure location name to query. */
    readonly region: string;
    /** The virtual machine SKU name. */
    readonly size: string;
    /** The Azure subscription ID whose restrictions apply. */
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

/** A bucket of Backblaze B2 a person named, in the region its key's account fixes, held as written for Backblaze to refuse. */
export type BackblazeB2 = {
    /** Name of the bucket: 6 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, never starting `b2-`, unique across every account. */
    readonly bucket: string;
    /** Prefix of the credential variables for this account. */
    readonly credential?: string | null;
};

/** An explicit schedule and retention policy for database recovery copies in the selected bucket. */
export type BackupPolicy = {
    /** Time between scheduled backup attempts for one database. */
    readonly every: Duration;
    /** Number of completed recovery copies kept for each database. */
    readonly keep: number;
};

/** A project folder on a named base, which the engine builds by its package manager's own recipe. */
export type Base = {
    readonly node: Package;
} | {
    readonly python: Package;
} | {
    readonly dotnet: Dotnet;
} | {
    readonly rust: Crate;
};

/** Where a daemon's program comes from. */
export type Binary = "present" | {
    readonly file: string;
};

/** An existing bucket at the named provider. */
export type Bucket = {
    readonly "backblaze.b2": BackblazeB2;
} | {
    readonly "cloudflare.r2": CloudflareR2;
} | {
    readonly "aws.s3": AwsS3;
} | {
    readonly "s3.compatible": S3Compatible;
};

/** What a machine runs on: a server a provider rents, or a machine a project owns. */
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

/** A Cloudflare R2 bucket reached with native S3 credentials. */
export type CloudflareR2 = {
    /** Name of the bucket: 3 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, unique within its account. */
    readonly bucket: string;
    /** Prefix of the R2 endpoint and credential variables for this account. */
    readonly credential?: string | null;
};

export type CloudflareZone = {
    /** The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain. */
    readonly account?: string | null;
    readonly credential?: string | null;
    /** The identity of the zone, including its domain. */
    readonly id: `zone:${string}`;
};

/** A Docker container for any purpose, with a lifetime. */
export type Container = {
    /** Arguments that replace its image's command, run through its image's entrypoint. */
    readonly command?: readonly [string, ...ReadonlyArray<string>] | null;
    /** Each variable its image reads, with its value. */
    readonly env?: { readonly [key: string]: string };
    /** Identity of this container: `container:` and the name its writer chose. */
    readonly id: `container:${string}`;
    /** Image it runs. */
    readonly image: string;
    /** How it is kept running. */
    readonly keep?: Keep;
    /** When it stops existing: stable unless stated. */
    readonly lifetime?: Lifetime;
    /** Its output, which Docker's `json-file` driver writes and rotates. */
    readonly logs?: Logs;
    /** Port it listens on, which a route to it and a `ready` probe naming no port reach. */
    readonly port?: number | null;
};

/** A crate folder and the binary its image runs, and how its build departs from building that binary. */
export type Crate = {
    /** Binary the image runs. */
    readonly bin?: string | null;
    /** Argument list run after the fetch, in place of building the binary. */
    readonly build?: readonly [string, ...ReadonlyArray<string>] | null;
    /** Folders kept between builds, each from the repository's root. */
    readonly cache?: ReadonlyArray<string>;
    /** Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key. */
    readonly env?: { readonly [key: string]: string | Setting };
    /** Crate folder, from the repository's root. */
    readonly folder: string;
};

/** A five-field GitHub Actions cron expression. */
export type Cron5 = string;

/** A program the supervisor of its host runs directly: launchd on a Mac, systemd on Linux. */
export type Daemon = {
    /** Daemons it starts after. */
    readonly after?: ReadonlyArray<`daemon:${string}`>;
    /** Where its program comes from: present on its host unless stated. */
    readonly binary?: Binary;
    /** Program and its arguments. */
    readonly command: readonly [string, ...ReadonlyArray<string>];
    /** Folder it runs in: its scope's engine folder unless stated. */
    readonly cwd?: WorkingDirectory | null;
    /** Each variable it reads, with its value: `PATH` alone unless stated, which a stated `PATH` replaces. */
    readonly env?: { readonly [key: string]: string };
    /** Identity of this daemon: `daemon:` and the name its writer chose. */
    readonly id: `daemon:${string}`;
    /** How it is kept running. */
    readonly keep?: Keep;
    /** Resources it may hold. */
    readonly limits?: Limits;
    /** File limits for launchd on macOS. Omit on Linux, where the journal controls retention. */
    readonly logs?: Logs;
    /** Whose supervisor runs it, where its environment decides otherwise: its user's in `local`, and the system's on a machine. */
    readonly scope?: Scope | null;
    /** User it runs as, under system scope: root unless stated. */
    readonly user?: UserName | null;
};

/** A time of whole days above zero, read as a duration is and counted in days, as `expire` of a bucket holds it. */
export type Days = string;

/** DigitalOcean Managed PostgreSQL in a DigitalOcean region. */
export type DigitaloceanPostgres = {
    readonly credential?: string | null;
    /** The DigitalOcean region slug. */
    readonly region: string;
    /** The database plan size slug. */
    readonly size: string;
};

/** A Droplet size and its optional region, resolved from DigitalOcean's current offerings. */
export type DigitaloceanServer = {
    /** Prefix of the credential variables for this account. */
    readonly credential?: string | null;
    /** A region slug. Omit it to discover the size in every offered region. */
    readonly region?: string | null;
    /** The size slug of the Droplet. */
    readonly size: string;
};

/** DigitalOcean Spaces for app object storage in a DigitalOcean region. */
export type DigitaloceanSpaces = {
    readonly credential?: string | null;
    /** The Spaces region slug. */
    readonly region: string;
};

export type DigitaloceanZone = {
    readonly credential?: string | null;
    readonly id: `zone:${string}`;
};

export type Disk = {
    /** Attach the disk to this machine after verifying native ownership and locality. */
    readonly attachment?: DiskAttachment | null;
    /** Credential prefix for this disk. Omit to use the account selected by its scope. */
    readonly credential?: string | null;
    readonly name: string;
    readonly placement?: DiskPlacement | null;
    /** Machine capacity declaration identifying this disk's provider and location. The disk can outlive the machine. */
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

/** Docker of this computer, as a writer departs from the engine's own choices. */
export type Docker = {
    /** Processors for the Linux guest on macOS. Lima chooses the initial count when omitted. */
    readonly cpus?: number | null;
    /** Memory for the Linux guest on macOS. Lima chooses the initial size when omitted. */
    readonly memory?: Size | null;
    /** When Docker starts, where the engine starts it on first use otherwise. */
    readonly start?: DockerStart | null;
};

/** When Docker of this computer starts, as a writer departs from its start on first use. */
export type DockerStart = "login";

/** One backend as its definition printed it, holding what its writer stated and nothing else. */
export type Document = {
    /** Apps of the backend, each of which every environment runs unless it narrows its apps. */
    readonly apps?: ReadonlyArray<App>;
    /** Name of the backend, which marks everything made for it. */
    readonly backend: string;
    /** How a code host promotes revisions and manages previews for this backend. */
    readonly delivery?: import("./providers/github.ts").Delivery | null;
    /** Environments of the backend beside `local`. */
    readonly environments?: ReadonlyArray<Environment>;
    /** Default hosted services for environments. Each environment may override a category or slot. */
    readonly forms?: ReadonlyArray<Form>;
    /** This computer, an environment every backend has whether or not it is stated. */
    readonly local?: Local;
    /** Private connectivity shared across machines and CI. */
    readonly network?: Network | null;
    /** Release that printed this document. */
    readonly schema: string;
    /** An existing dedicated bucket supporting conditional object writes for remote state. Local state stays on this host. */
    readonly state?: Bucket | null;
    /** Default OpenTelemetry export destination for application processes. */
    readonly telemetry?: Telemetry | null;
    /**
     * How long one act of this definition can take, counted from the command's start: when it passes, the run stops waiting on each call and fails naming it.
     *
     * Unstated, a run ends at its invoker's deadline alone: the `INT` or `TERM` a person, an agent's client, or CI at its job's limit sends.
     */
    readonly timeout?: Duration | null;
};

/** A .NET project file, and how its build departs from `dotnet publish`. */
export type Dotnet = {
    /** Argument list run after the restore, in place of `dotnet publish`. */
    readonly build?: readonly [string, ...ReadonlyArray<string>] | null;
    /** Folders kept between builds, each from the repository's root. */
    readonly cache?: ReadonlyArray<string>;
    /** Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key. */
    readonly env?: { readonly [key: string]: string | Setting };
    /** Project file, from the repository's root. */
    readonly project: string;
};

/**
 * A span of time above zero in whole microseconds, as jiff reads text: its friendly form (`'2d'`, `'30s'`, `'1h 30m'`) or ISO 8601 (`'PT30S'`).
 *
 * A day counts 24 hours, so `'2d'` and `'48h'` are one length, a month or a year, whose length no count of days fixes, is refused, and so is a part of a microsecond, which PostgreSQL's `interval` and systemd's times cannot hold.
 */
export type Duration = string;

export type Endpoint = string;

/** An environment of the backend, holding what its writer stated, each field left out at its own default or at the one the resolver derives. */
export type Environment = {
    /** Apps of the backend that run here, at least one: every app unless stated. */
    readonly apps?: readonly [`app:${string}`, ...ReadonlyArray<`app:${string}`>] | null;
    /** Bucket every stateful part of this environment backs up into, where the plan warns of none. */
    readonly backup?: Bucket | null;
    /** Scheduled backup frequency and retained copies. */
    readonly backupPolicy?: BackupPolicy | null;
    /** Containers of this environment. */
    readonly containers?: ReadonlyArray<Container>;
    /** Programs a host's supervisor runs here. */
    readonly daemons?: ReadonlyArray<Daemon>;
    /** Form of each category, and of each slot of the backend, where it differs here from the backend's `forms`. */
    readonly forms?: ReadonlyArray<Form>;
    /** Identity of this environment: `environment:` and the name its writer chose, which is never `local`. */
    readonly id: `environment:${string}`;
    /** Stable entry point for routes in this environment. */
    readonly ingress?: Ingress | null;
    /** Instances that need their own values, each replacing the instance its member derives here. */
    readonly instances?: ReadonlyArray<Instance>;
    /** Name prefixing each of its names, so it shares a zone and a list of routes with another environment. */
    readonly label?: string | null;
    /** Disks, snapshots, addresses, and images owned independently of any machine. */
    readonly machineAssets?: ReadonlyArray<Asset>;
    /** Machines this environment places things on, each stated whole here and in no other environment. */
    readonly machines?: ReadonlyArray<Machine>;
    /** Member serving each category in place of the catalog's default. */
    readonly members?: ReadonlyArray<Member>;
    /** Private address spaces, subnet membership and static routes. Each network has its own routing table. */
    readonly networks?: ReadonlyArray<VirtualNetwork>;
    /** Where a process, a container, a daemon, or an instance runs, and how many copies, beside the placement the engine derives and records. */
    readonly place?: ReadonlyArray<Place>;
    /** Server-start settings for PostgreSQL instances on machines in this environment, `idle_in_transaction_session_timeout` one minute unless stated. */
    readonly postgres?: { readonly [key: string]: PostgresSetting };
    /** Prometheus endpoints to scrape while observing the environment. */
    readonly prometheus?: ReadonlyArray<Scrape>;
    /** Recorded machines to retire. Omitting a machine from the deployment never retires it. */
    readonly retireMachines?: ReadonlyArray<RetireMachine>;
    /** Host names and paths that reach a process, a container, or the directory, beside the routes the resolver derives. */
    readonly routes?: ReadonlyArray<Route>;
    /** Docker Engine on each machine, or one K3s cluster across them: `'machine'` unless stated. */
    readonly scheduling?: Scheduling;
    /** Name of the selected secrets configuration. When omitted the environment's own name is used. */
    readonly secretConfig?: string | null;
    /** Values of an app's plain settings here, one row per app. */
    readonly settings?: ReadonlyArray<Override>;
    /** Override the telemetry collector for this environment. */
    readonly telemetry?: Telemetry | null;
    /** Hours in UTC when a step that pauses an instance's writes runs: the daily hour its instances took fewest writes, recorded and printed by every plan, unless stated. */
    readonly window?: Window | null;
    /** Zone its routes, its directory, and its mail answer under, where a route names no zone of its own. */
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

/** A folder of files a file server serves: one that needs no build, or the output folder of a base's build. */
export type Files = {
    /** Folder served, from the repository's root, or inside the output of `from`. */
    readonly folder: string;
    /** Base whose build writes the folder. */
    readonly from?: Base | null;
};

/** A hosted service selected for an app resource or backend slot. Each regional service names the scope of its own provider. */
export type Form = {
    readonly "aws.rds": AwsRds;
} | {
    readonly "azure.flexibleServer": AzureFlexibleServer;
} | {
    readonly "google.cloudSql": GoogleCloudSql;
} | {
    readonly "digitalocean.postgres": DigitaloceanPostgres;
} | {
    readonly "aws.objectStorage": AwsObjectStorage;
} | {
    readonly "digitalocean.spaces": DigitaloceanSpaces;
} | "cloudflare.r2" | "doppler.project";

/** GitHub delivery settings. An omitted repository and branch use the repository origin and its default branch. */
export type GitHubDelivery = {
    /** Production branch, using the repository's default when omitted. */
    readonly branch?: string | null;
    /** Cron schedule for GitHub Actions to inspect drift and expire previews. */
    readonly drift?: Cron5 | null;
    /** Isolated deployments for open pull requests and when to retire them. */
    readonly preview?: PreviewPolicy | null;
    /** Environment to promote after a revision reaches the production branch. */
    readonly production: `environment:${string}`;
    /** Repository owned by the named GitHub user or organization. */
    readonly repository?: Repository | null;
    /** GitHub Actions runner label for the workflow. */
    readonly runner?: string | null;
};

/** Cloud SQL for PostgreSQL in a Google Cloud project and region. */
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
    /** Prefix of the credential variables for this account. */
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
    /** The identity of the zone, including its domain. */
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

/** What a machine proves its identity by, in OpenSSH form. */
export type HostIdentity = {
    readonly hostKey: string;
} | {
    readonly hostAuthority: string;
};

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
    /** Prefix of the credential variables for this account. */
    readonly credential?: string | null;
    /** The VPS data center ID. Omit it to discover every VPS data center the account can see. */
    readonly dataCenter?: number | null;
    /** The billing catalog item ID of the VPS plan. */
    readonly plan: string;
};

/** Where an HTTP probe asks, written as a path with an optional port before it: `'/health'`, `':9100/metrics'`. */
export type Http = string;

/** The roles an app holds at its environment's directory beside a resource server's, each stated by its field. */
export type Identity = {
    /** Path of the app's sign-in callback, which makes it a sign-in client, confidential on an app with a process and public with PKCE on a `files` app. */
    readonly callback?: string | null;
    /** Redirects of a native client, given a client of its own where it lists one: none unless stated. */
    readonly native?: ReadonlyArray<Redirect>;
};

/** An image a consumer builds by its own means, the one escape from the bases. */
export type Image = {
    /** The image, named by digest. */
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

/** Capacity borrowed from an Incus project. */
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

/** An instance a writer names, for a part that needs its own values. */
export type Instance = {
    /** Identity of this instance: `instance:` and the name its writer chose, its part no part of it. */
    readonly id: `instance:${string}`;
    /** Major version it holds or raises, the one place a writer names a version, which a hosted form serves where its provider serves it. */
    readonly major?: number | null;
    /** Method of the move a change of its machine or form takes, in place of the method the plan derives. */
    readonly move?: Move | null;
    /** Part it runs, by the word of its request's builder. */
    readonly part: Part;
    /** Apps and named queues whose shares sit on it, taken from the first instance of its member: every app unless stated. */
    readonly serves?: readonly [{
        readonly queue: Queue & Required<Pick<Queue, "name">>;
    } | `app:${string}`, ...ReadonlyArray<{
        readonly queue: Queue & Required<Pick<Queue, "name">>;
    } | `app:${string}`>] | null;
};

/** An IPv4 or IPv6 address with prefix length */
export type IpNet = string;

/** An IPv4 address with prefix length */
export type Ipv4Net = string;

/** An IPv6 address with prefix length */
export type Ipv6Net = string;

/** How a daemon or a container is kept: when it starts and starts again, how many starts its supervisor tries, when it counts as ready, and how it stops. */
export type Keep = {
    /** How many starts its supervisor tries: no limit unless stated. */
    readonly attempts?: Attempts;
    /** When a started thing counts as ready, where none makes it ready once started. */
    readonly ready?: Ready | null;
    /** Whether it starts again after it exits: on failure for a daemon, always for a stable or expiring container, and never for an ephemeral one, unless stated. */
    readonly restart?: Restart | null;
    /** When it starts: at login under user scope and at boot under system scope for a daemon, at boot for a stable or expiring container, and at a stated act alone for an ephemeral one, unless stated. */
    readonly start?: Start | null;
    /** How it is stopped. */
    readonly stop?: Stop;
};

/** When a container stops existing. */
export type Lifetime = "ephemeral" | {
    readonly expiring: {
        /** What renews that time. */
        readonly renew?: Renew | null;
        /** Time until it is removed. */
        readonly time: Duration;
    };
} | "stable";

/** Resources a daemon may hold. */
export type Limits = {
    /** Processors it may use. */
    readonly cpus?: number | null;
    /** Files it may hold open. */
    readonly files?: number | null;
    /** Memory it may hold. */
    readonly memory?: Size | null;
};

/** What runs on this computer, the one implied machine of the environment every backend has. */
export type Local = {
    /** Containers this computer runs. */
    readonly containers?: ReadonlyArray<Container>;
    /** Programs the supervisor of this computer runs directly. */
    readonly daemons?: ReadonlyArray<Daemon>;
    /** Docker of this computer: the size of the Linux guest of a Mac, and when Docker starts. */
    readonly docker?: Docker;
    /** Service engines to use on this computer in place of catalog defaults. */
    readonly members?: ReadonlyArray<Member>;
    /** Server-start settings for PostgreSQL instances on this computer, `idle_in_transaction_session_timeout` one minute unless stated. */
    readonly postgres?: { readonly [key: string]: PostgresSetting };
};

/** Log file limits for a Docker container or a launchd job. */
export type Logs = {
    /** Maximum number of files including the active log. By default only the active log remains. */
    readonly maxFiles?: number;
    /** Size at which a file rotates: 50 MB unless stated. */
    readonly maxSize?: Size;
};

/** A machine of an environment, and what it runs on. */
export type Machine = {
    /** What it runs on: a server a provider rents, or a machine a project owns. */
    readonly capacity: Capacity;
    /** How SSH to it opens, where it departs from the key of the secret store and a direct route. */
    readonly connection?: MachineConnection;
    /** Identity of this machine: `machine:` and the name its writer chose. */
    readonly id: `machine:${string}`;
    /** An existing provider instance to use, or a server to provision. Without it a provider capacity only describes an offering. */
    readonly server?: Server | null;
};

/** How SSH to a machine opens. */
export type MachineConnection = {
    /** Algorithms offered to the machine, by their SSH names and most preferred first. */
    readonly algorithms?: SshAlgorithms;
    /** What the machine proves itself by. Unless stated, the first `apply` learns its host key and later ones require it. */
    readonly host?: HostIdentity | null;
    /** What signs the login. Unless stated, it is the private key the secret store holds by machine name. */
    readonly identity?: SshIdentity | null;
    /** Machine of this environment to connect through. */
    readonly jump?: `machine:${string}` | null;
    /** Silence after which the machine is asked whether it still answers: 15 seconds unless stated. */
    readonly keepalive?: Duration;
    /** Commands and streams open on it at once: as many as the work needs unless stated. OpenSSH accepts 10 by its own `MaxSessions`. */
    readonly sessions?: number | null;
    /** Longest wait for one connection to open and log in: 30 seconds unless stated. */
    readonly timeout?: Duration;
    /** Unanswered questions that end the connection: 3 unless stated. */
    readonly unanswered?: number;
};

export type MachineImage = {
    /** A stopped machine whose boot image is captured. */
    readonly machine: `machine:${string}`;
    readonly name: string;
};

/** A member of the catalog that serves its category in place of the category's default. */
export type Member = "redis" | "rustfs";

/** How a stateful instance moves to another machine or form, from the closed set a writer states one from. */
export type Move = "physical" | "logical" | "copy" | "import";

export type Nat = {
    /** An allocated, unassigned public IPv4 address from the provider account. */
    readonly address?: string | null;
    /** Native identity of an existing NAT gateway to adopt. */
    readonly existing?: string | null;
    /** Provider plan capacity, for providers that require a sized gateway. */
    readonly size?: number | null;
    /** A separate provider subnet with public egress when the gateway must live outside this private subnet. */
    readonly uplink?: Ipv4Net | null;
};

/** Private access over an existing overlay. Independent of cloud and container networking. */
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

/** The provider, account and location of a private network. Supply an existing network ID to adopt it. */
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

/** A bucket an app requests by its name, or by how its objects are served and kept, each option set with the engine's admin key and held by every form of object storage. */
export type Objects = {
    /** Time in whole days after which an object expires: never unless stated. */
    readonly expire?: Days | null;
    /** Whether no app key deletes, hides, or replaces what a key shows, from its first write until `expire` removes it: `false` unless stated. */
    readonly lock?: boolean;
    /** Name of the bucket, under which the backend owns it. */
    readonly name?: string;
    /** Whether anyone reads each object without signing, a listing and every write staying signed: `false` unless stated. */
    readonly public?: boolean;
};

export type Once = boolean | Seed;

export type OtlpProtocol = "grpc" | "http/protobuf" | "http/json";

/** Values of one app's plain settings in an environment. */
export type Override = {
    /** The app whose settings it overrides. */
    readonly app: `app:${string}`;
    /** Text of each plain setting it overrides, by the setting's key. */
    readonly values: { readonly [key: string]: string };
};

/** A package or project folder of a Node or Python workspace, and how its build departs from its base's own. */
export type Package = {
    /** Argument list run after the install at the workspace root, in place of the base's own build. */
    readonly build?: readonly [string, ...ReadonlyArray<string>] | null;
    /** Folders kept between builds, each from the repository's root. */
    readonly cache?: ReadonlyArray<string>;
    /** Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key. */
    readonly env?: { readonly [key: string]: string | Setting };
    /** Folder, from the repository's root. */
    readonly folder: string;
};

/**
 * Part a request names by its builder's word, passed uncalled.
 *
 * An instance runs one, and a place row places the instance its requests derive. A queue is none, since its share sits on PostgreSQL.
 */
export type Part = "postgres" | "bucket" | "cache" | "kv" | "stream" | "identity";

/** Where a thing of an environment runs, and how many copies run. */
export type Place = {
    /** Where it runs, a hard constraint: a machine of its environment, a list of them, or a hosted form of the thing's category, every machine of its environment unless stated. */
    readonly on?: `machine:${string}` | readonly [`machine:${string}`, ...ReadonlyArray<`machine:${string}`>] | Form | null;
    /** How many copies run in all, a stateful instance's primary and its standbys: one on each machine `on` counts unless stated. */
    readonly replicas?: number | null;
    /** What it places: a process of an app, a container, a daemon, an instance, or a part's builder passed uncalled for its derived instance. */
    readonly thing: ProcessReference | `container:${string}` | `daemon:${string}` | `instance:${string}` | Part;
};

/** A request of a PostgreSQL database. */
export type Postgres = {
    /** Extensions the database creates, each named once. */
    readonly extensions?: ReadonlyArray<Extension>;
    /** Share of its server the database may hold. */
    readonly limits?: PostgresLimits;
    /** Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration. */
    readonly settings?: { readonly [key: string]: PostgresSetting };
    /** Wanted structure of the database, written as its folder alone or with the hazards a change may carry. */
    readonly structure?: string | Structure | null;
};

/** Share of a PostgreSQL server one database may hold. */
export type PostgresLimits = {
    /** Connections to the server kept for direct sessions beyond one for each replica of its app, one unless stated. */
    readonly reservedConnections?: number;
    /** Percent of the disk's free space its queries may fill with temporary files, divided among its sessions. Unless stated, the sessions of every database share half of the free space. */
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

/** A process of an app, as its writer departs from a run of its base's entry with no port, which restarts whenever it exits. */
export type Process = {
    /** Processors one copy needs, and may use: no limit unless stated. */
    readonly cpus?: number | null;
    /** Arguments it runs, the first a program or a file of app code inside the built app: its base's entry unless stated. */
    readonly entry?: readonly [string, ...ReadonlyArray<string>] | null;
    /** GPUs one copy needs: none unless stated. */
    readonly gpus?: number | null;
    /** When a copy counts as ready, and how it stops: ready once started unless stated. */
    readonly keep?: Steady;
    /** Memory one copy needs, and may hold: no limit unless stated. */
    readonly memory?: Size | null;
    /** Run continuously, once per release, or once for the database named by an app-local PostgreSQL request. */
    readonly once?: Once;
    /** Port it listens on, which a route reaches: none unless stated, so no route reaches it. */
    readonly port?: number | null;
};

/** A process of an app, by the app's identity and the process's name, which the `app` builder attaches to each row it returns. */
export type ProcessReference = {
    /** The app that declares it. */
    readonly app: `app:${string}`;
    /** Its name under that app's `processes`. */
    readonly process: string;
};

/** A queue an app requests by its name, its retention, its database, or more, each stated with a value: the backend's where it states a name, and its app's alone otherwise. */
export type Queue = {
    /** The PostgreSQL request of its app its work commits in, where it holds several, which a builder takes as that request's value and prints as its key: a private queue's alone, since a named queue's receiver states its own. */
    readonly database?: string | {
        readonly postgres: Postgres;
    };
    /** The sender app's own PostgreSQL request, as its value or key. Required when the app has more than one PostgreSQL request. A receiver chooses its database independently. */
    readonly from?: string | {
        readonly postgres: Postgres;
    };
    /** Name of the queue, under which the backend owns it. */
    readonly name?: string;
    /** How long finished and dead work is kept: 7 days unless stated. */
    readonly retention?: Duration;
};

/** When a started thing counts as ready: on the word of systemd's notify protocol, or once a probe answers. */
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

/** A named queue an app receives, as the backend's queue value prints it, and the PostgreSQL request of its own its work commits in. */
export type Receive = {
    /** The PostgreSQL request of this app its work commits in, where it holds several, which a builder takes as that request's value and prints as its key. */
    readonly database?: string | {
        readonly postgres: Postgres;
    } | null;
    /** The queue, as `needs` prints its value. */
    readonly queue: {
        readonly queue: Queue & Required<Pick<Queue, "name">>;
    };
};

/** A redirect of a native client: an absolute URI of its own scheme or of `https`, or of `http` to `localhost` or a loopback address. */
export type Redirect = string;

/** What renews an expiring container's time. */
export type Renew = "activity";

export type Repository = {
    readonly name: string;
    readonly owner: string;
};

/** A service share or process reference. An unnamed share is private to its app. A named bucket or queue belongs to the backend. */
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
    /** Machine capacity identifying the provider and location of this address. */
    readonly scope: `machine:${string}`;
    readonly source: AddressSource;
};

/** Whether a kept thing starts again after it exits. */
export type Restart = "never" | "on-failure" | "always";

export type RetireMachine = {
    /** The account and location of the recorded machine. */
    readonly capacity: Capacity;
    readonly machine: `machine:${string}`;
    /** The native resource identity to retire. It must be recorded under this environment's ownership. */
    readonly providerId: string;
    readonly storage?: StorageDisposition;
};

/** A host name and path under its environment's zone, or a zone of its own, that reach a process, a container, or the directory. */
export type Route = {
    readonly edge?: import("./providers/cloudflare.ts").Edge | null;
    /** Path from `/` it answers under, every path below it included: `/` unless stated. */
    readonly path?: string | null;
    /** Labels under the zone it answers: the zone's apex unless stated, and the directory's `auth`. */
    readonly subdomain?: string | null;
    /** What it reaches, at that thing's `port`. */
    readonly target: ProcessReference | `container:${string}` | "identity";
    /** How long the reverse proxy waits for an answer: its member's own unless stated. */
    readonly timeout?: Duration | null;
    readonly visibility?: Visibility;
    /** Zone it answers under, where it is another than its environment's. */
    readonly zone?: Zone | null;
};

export type Route53Zone = {
    readonly credential?: string | null;
    /** The Route 53 hosted zone ID, which distinguishes zones with the same domain. */
    readonly hostedZone: string;
    /** The identity of the zone, including its domain. */
    readonly id: `zone:${string}`;
    /** The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint. */
    readonly region?: string | null;
};

export type S3Compatible = {
    readonly bucket: string;
    /** Prefix for this bucket's S3 credentials. */
    readonly credential?: string | null;
    readonly endpoint: Endpoint;
    readonly region: string;
};

/** How an environment places what runs on its machines. */
export type Scheduling = "machine" | "cluster";

export type SchemaRisk = "drop-schema" | "drop-table" | "drop-column" | "drop-sequence" | "drop-type" | "alter-column-type" | "restart-sequence";

/** Whose supervisor runs a daemon. */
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

export type Seed = {
    readonly seed: SeedTarget;
};

export type SeedTarget = {
    readonly database: string | {
        readonly postgres: Postgres;
    };
};

/** A server that supplies a machine's declared provider capacity. */
export type Server = {
    readonly existing: {
        /** The Droplet ID, EC2 instance ID, Compute Engine instance name, Azure VM resource ID or Hostinger VPS ID. */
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

/** A setting an app reads: a plain value with its default, or a secret the secret store holds. */
export type Setting = {
    readonly setting: string;
} | import("./values.ts").Distinct<"secret">;

/** A signal that asks a program to stop, by its name without `SIG`. */
export type Signal = "HUP" | "INT" | "QUIT" | "KILL" | "USR1" | "USR2" | "TERM" | "WINCH";

/** A size above zero, as bytesize reads text: a count of bytes, or a number and a unit, SI (`'50 MB'`) or IEC (`'8GiB'`). */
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

/** What an app's image is built from: a project folder on a named base, a folder of files, or an image by digest. */
export type Source = {
    readonly files: Files;
} | {
    readonly image: Image;
} | Base;

/** A machine a project owns, reached over SSH by a user who holds passwordless sudo there, its key held in the secret store by machine name. */
export type Ssh = {
    /** Its IP address or host name. */
    readonly host: string;
    /** TCP port of its SSH server: 22 unless stated. */
    readonly port?: number;
    /** User it is reached as: `root` unless stated. */
    readonly user?: UserName;
};

/** SSH algorithms by kind. Those of an empty list are the engine's own choice. */
export type SshAlgorithms = {
    readonly cipher?: ReadonlyArray<string>;
    readonly compression?: ReadonlyArray<string>;
    readonly hostKey?: ReadonlyArray<string>;
    readonly keyExchange?: ReadonlyArray<string>;
    readonly mac?: ReadonlyArray<string>;
};

/** What signs an SSH login in place of the secret store's private key alone. */
export type SshIdentity = {
    readonly sshAgent: {
        /** Public key of the identity in OpenSSH form, required where the agent holds more than one. A certificate the agent holds for it is preferred. */
        readonly key?: string | null;
        /** Socket of the agent: `SSH_AUTH_SOCK` unless stated. */
        readonly socket?: string | null;
    };
} | {
    readonly sshCertificate: {
        /** The certificate, as its `-cert.pub` file holds it. */
        readonly certificate: string;
    };
};

/** When a kept thing starts. */
export type Start = "boot" | "login" | "manual";

export type StaticRoute = {
    readonly to: IpNet;
    /** The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet. */
    readonly via: `machine:${string}`;
};

/**
 * How an app process is kept, as its writer departs from no probe and a stop's own defaults.
 *
 * It states when a copy counts as ready and how it stops, since a process restarts whenever it exits under every scheduling.
 */
export type Steady = {
    /** When a started copy counts as ready, where none makes it ready once started. */
    readonly ready?: Ready | null;
    /** How it is stopped. */
    readonly stop?: Stop;
};

/** How a kept thing is stopped. */
export type Stop = {
    /** Signal sent first, where its supervisor sends `TERM` or the image's own if none is stated. */
    readonly signal?: Signal | null;
    /** How long it may take to exit before it is killed: 10 seconds unless stated. */
    readonly within?: Duration;
};

export type StorageDisposition = "retain" | "delete";

/** A stream with separate retained history and an optional transactional publishing database. */
export type Stream = {
    /** The app's PostgreSQL request that publishes through its outbox. The sole PostgreSQL request is used when omitted. */
    readonly from?: string | {
        readonly postgres: Postgres;
    };
    /** Entries of one partition, which retention drops whole: 200,000 unless stated. */
    readonly partition?: number;
    /** How long an entry no group read is kept: 7 days unless stated. */
    readonly retention?: Duration;
    /** Bytes the stream keeps, past which its oldest partitions are dropped whole: no limit unless stated. */
    readonly size?: Size;
};

/** Wanted structure of a database: a folder of SQL in its app's folder, and the hazards a change of it may carry. */
export type Structure = {
    /** Kinds of potentially destructive changes permitted when reconciling this database. */
    readonly allow?: ReadonlyArray<SchemaRisk>;
    /** Folder of SQL. */
    readonly folder: string;
};

export type Subnet = {
    readonly cidr: IpNet;
    /** Native identity of an existing subnet to adopt. */
    readonly existing?: string | null;
    /** Provider availability zone or region for this subnet. */
    readonly location?: string | null;
    readonly machines?: ReadonlyArray<`machine:${string}`>;
    /** Managed IPv4 outbound translation for this subnet, with an optional fixed address. */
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
    /** Largest batch the engine sends in one request: 64 MiB unless stated. */
    readonly request?: Size | null;
    /** Largest reply the engine reads: 4 MiB unless stated. */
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
    /** Disjoint IPv4 or IPv6 CIDR blocks in this routing domain. */
    readonly blocks: readonly [IpNet, ...ReadonlyArray<IpNet>];
    readonly name: string;
    /** Ranges that reach SSH on machines of a network this environment creates: the address of the computer applying unless stated. */
    readonly operators?: ReadonlyArray<IpNet>;
    /** Other networks in this environment with an explicit peering relationship. One declaration owns each pair. */
    readonly peers?: ReadonlyArray<string>;
    readonly provider?: NetworkProvider | null;
    readonly subnets?: ReadonlyArray<Subnet>;
};

export type Visibility = "public" | "private";

/** A day of the week, by its first three letters. */
export type Weekday = "mon" | "tue" | "wed" | "thu" | "fri" | "sat" | "sun";

/** Whole hours in UTC, on each of its weekdays, inside which a step that pauses an instance's writes runs. */
export type Window = {
    /** Whole UTC hour it closes at, excluded, from 0 to 23 and other than `start`, below `start` where it closes past midnight. */
    readonly end: number;
    /** Whole UTC hour it opens at, from 0 to 23. */
    readonly start: number;
    /** Weekdays it opens on, at least one. */
    readonly weekdays: readonly [Weekday, ...ReadonlyArray<Weekday>];
};

/** A folder a daemon runs in: a path from `/` with no `..` name, no NUL character, and no whitespace at its end. */
export type WorkingDirectory = string;

/** An existing DNS zone named by its domain and the provider locator that owns it. */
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
        /** The identity of the zone, including its domain. */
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

/**
 * An app of a backend: its identity and source, the parts it needs, the settings it reads, and the processes it runs.
 *
 * @param name Identity of this app: `app:` and the name its writer chose.
 * @param source What the engine builds this app's image from.
 */
export function app<_Processes extends Readonly<Record<string, Process>> | undefined = undefined>(name: string, source: Source, options?: Omit<App, "id" | "source" | "needs" | "processes"> & {
    /** Each share of a part this app requests, under the key its code reads it by. */
    readonly needs?: { readonly [key: string]: Request | (Process & { readonly [reference]: ProcessReference }) };
    /** Each process this app runs, by its name, each of which its builder returns with a reference that a place row and a route print. */
    readonly processes?: _Processes;
}): Omit<App, "processes"> & (_Processes extends Readonly<Record<string, object>> ? { readonly processes: import("./values.ts").Attached<_Processes, ProcessReference> } : Pick<App, "processes">);
export function app(name: string, source: Source, options: Omit<App, "id" | "source" | "needs"> & {
    /** Each share of a part this app requests, under the key its code reads it by. */
    readonly needs?: { readonly [key: string]: Request | (Process & { readonly [reference]: ProcessReference }) };
} = {}): App {
    const { needs: _0, processes: _1, ..._options } = options;
    return written({ ..._options, id: named("app", name, "app", "name"), source: keyed(source, options.settings, [["files", "from", "node", "env", null], ["files", "from", "python", "env", null], ["files", "from", "dotnet", "env", null], ["files", "from", "rust", "env", null], ["node", "env", null], ["python", "env", null], ["dotnet", "env", null], ["rust", "env", null]]), ...(_0 !== undefined && { needs: keyed(project(_0), options.needs, [[null, "stream", "from"], [null, "queue", "database"], [null, "queue", "from"], [null, "receive", "database"], [null, "receive", "queue", "queue", "database"], [null, "receive", "queue", "queue", "from"]]) }), ...(_1 !== undefined && { processes: attach(keyed(_1, options.needs, [[null, "once", "seed", "database"]]), (key): ProcessReference => ({ app: named("app", name, "app", "name"), process: key }), "app", "processes") }) });
}

/** @param scope Machine capacity declaration identifying this disk's provider and location. The disk can outlive the machine. */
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

/** @param scope Machine capacity identifying the provider and location of this address. */
export function reservedAddress(name: string, scope: Machine, source: AddressSource, options: Omit<ReservedAddress, "name" | "scope" | "source"> = {}): {
    readonly reservedAddress: ReservedAddress;
} {
    return written({ reservedAddress: { ...options, name: name, scope: refer<`machine:${string}`>(scope, { kinds: ["machine"] }, "reservedAddress", "scope"), source: source } });
}

/** @param machine A stopped machine whose boot image is captured. */
export function machineImage(name: string, machine: Machine): {
    readonly machineImage: MachineImage;
} {
    return written({ machineImage: { name: name, machine: refer<`machine:${string}`>(machine, { kinds: ["machine"] }, "machineImage", "machine") } });
}

/**
 * A package folder of a pnpm workspace.
 *
 * @param folder Folder, from the repository's root.
 */
export function node(folder: string, options: Omit<Package, "folder" | "env"> & {
    /** Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key. */
    readonly env?: { readonly [key: string]: Setting };
} = {}): {
    readonly node: Package;
} {
    return written({ node: { ...options, folder: folder } });
}

/**
 * A project folder of a uv workspace.
 *
 * @param folder Folder, from the repository's root.
 */
export function python(folder: string, options: Omit<Package, "folder" | "env"> & {
    /** Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key. */
    readonly env?: { readonly [key: string]: Setting };
} = {}): {
    readonly python: Package;
} {
    return written({ python: { ...options, folder: folder } });
}

/**
 * A .NET project file.
 *
 * @param project Project file, from the repository's root.
 */
export function dotnet(project: string, options: Omit<Dotnet, "project" | "env"> & {
    /** Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key. */
    readonly env?: { readonly [key: string]: Setting };
} = {}): {
    readonly dotnet: Dotnet;
} {
    return written({ dotnet: { ...options, project: project } });
}

/**
 * A crate folder of a Cargo workspace.
 *
 * @param folder Crate folder, from the repository's root.
 */
export function rust(folder: string, options: Omit<Crate, "folder" | "env"> & {
    /** Each variable the build reads, with the setting of its app whose value it holds, which the document prints as that setting's key. */
    readonly env?: { readonly [key: string]: Setting };
} = {}): {
    readonly rust: Crate;
} {
    return written({ rust: { ...options, folder: folder } });
}

/** A file the engine uploads, by its path. */
export function file(file: string): {
    readonly file: string;
} {
    return written({ file: file });
}

/** An existing S3-compatible bucket whose store honors PutObject If-Match and If-None-Match. */
export function s3Compatible(bucket: string, options: Omit<S3Compatible, "bucket">): {
    readonly "s3.compatible": S3Compatible;
} {
    return written({ "s3.compatible": { ...options, bucket: bucket } });
}

/** A machine a project owns, reached over SSH. */
export function ssh(options: Ssh): {
    readonly ssh: Ssh;
} {
    return written({ ssh: { ...options } });
}

/**
 * A Docker container for any purpose, with a lifetime.
 *
 * @param name Identity of this container: `container:` and the name its writer chose.
 */
export function container(name: string, options: Omit<Container, "id">): Container {
    return written({ ...options, id: named("container", name, "container", "name") });
}

/**
 * A program the supervisor of its host runs directly: launchd on a Mac, systemd on Linux.
 *
 * @param name Identity of this daemon: `daemon:` and the name its writer chose.
 */
export function daemon(name: string, options: Omit<Daemon, "id" | "after"> & {
    /** Daemons it starts after. */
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

/**
 * One backend as its definition printed it, holding what its writer stated and nothing else.
 *
 * @param backend Name of the backend, which marks everything made for it.
 */
export function backend(backend: string, options: Omit<Document, "backend" | "schema"> = {}): Document {
    return written({ ...options, backend: backend, schema: version });
}

/**
 * An environment of the backend, holding what its writer stated, each field left out at its own default or at the one the resolver derives.
 *
 * @param name Identity of this environment: `environment:` and the name its writer chose, which is never `local`.
 */
export function environment(name: string, options: Omit<Environment, "id" | "apps"> & {
    /** Apps of the backend that run here, at least one: every app unless stated. */
    readonly apps?: readonly [App, ...ReadonlyArray<App>] | null;
} = {}): Environment {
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
 * An instance a writer names, for a part that needs its own values.
 *
 * @param part Part it runs, by the word of its request's builder.
 * @param name Identity of this instance: `instance:` and the name its writer chose, its part no part of it.
 */
export function instance(part: typeof postgres | typeof bucket | typeof cache | typeof kv | typeof stream | typeof identity, name: string, options: Omit<Instance, "part" | "id" | "serves"> & {
    /** Apps and named queues whose shares sit on it, taken from the first instance of its member: every app unless stated. */
    readonly serves?: readonly [{
        readonly queue: Queue & Required<Pick<Queue, "name">>;
    } | App, ...ReadonlyArray<{
        readonly queue: Queue & Required<Pick<Queue, "name">>;
    } | App>] | null;
} = {}): Instance {
    const { serves: _0, ..._options } = options;
    return written({ ..._options, part: refer<Part>(part, { builders: [[postgres, "postgres"], [bucket, "bucket"], [cache, "cache"], [kv, "kv"], [stream, "stream"], [identity, "identity"]] }, "instance", "part"), id: named("instance", name, "instance", "name"), ...(_0 !== undefined && { serves: _0 === null ? null : refer<readonly [{
        readonly queue: Queue & Required<Pick<Queue, "name">>;
    } | `app:${string}`, ...ReadonlyArray<{
        readonly queue: Queue & Required<Pick<Queue, "name">>;
    } | `app:${string}`>]>(_0, { each: { kinds: ["app"], tags: ["queue"] } }, "instance", "serves") }) });
}

/** Removed when it stops, or when its session's last connection closes. */
export function ephemeral(): "ephemeral" {
    return "ephemeral";
}

/**
 * Removed once a time passes, which a stated condition renews.
 *
 * @param time Time until it is removed.
 */
export function expiring(time: Duration, options: {
    /** What renews that time. */
    readonly renew?: Renew | null;
} = {}): {
    readonly expiring: {
        /** What renews that time. */
        readonly renew?: Renew | null;
        /** Time until it is removed. */
        readonly time: Duration;
    };
} {
    return written({ expiring: { ...options, time: time } });
}

/** Removed by a stated act of a person alone. */
export function stable(): "stable" {
    return "stable";
}

/**
 * A machine of an environment, and what it runs on.
 *
 * @param name Identity of this machine: `machine:` and the name its writer chose.
 * @param capacity What it runs on: a server a provider rents, or a machine a project owns.
 */
export function machine(name: string, capacity: Capacity, options: Omit<Machine, "id" | "capacity"> = {}): Machine {
    return written({ ...options, id: named("machine", name, "machine", "name"), capacity: capacity });
}

/** Use Redis for cache and durable key-value storage. */
export function redis(): "redis" {
    return "redis";
}

/** The member `rustfs`, for object storage. */
export function rustfs(): "rustfs" {
    return "rustfs";
}

export function nat(options: Nat = {}): Nat {
    return written({ ...options });
}

/**
 * Values of one app's plain settings in an environment.
 *
 * @param app The app whose settings it overrides.
 * @param values Text of each plain setting it overrides, by the setting's key.
 */
export function override(app: App, values: { readonly [key: string]: string }): Override {
    return written({ app: refer<`app:${string}`>(app, { kinds: ["app"] }, "override", "app"), values: values });
}

/**
 * Where a thing of an environment runs, and how many copies run.
 *
 * @param thing What it places: a process of an app, a container, a daemon, an instance, or a part's builder passed uncalled for its derived instance.
 */
export function place(thing: Process & { readonly [reference]: ProcessReference } | Container | Daemon | Instance | typeof postgres | typeof bucket | typeof cache | typeof kv | typeof stream | typeof identity, options: Omit<Place, "thing" | "on"> & {
    /** Where it runs, a hard constraint: a machine of its environment, a list of them, or a hosted form of the thing's category, every machine of its environment unless stated. */
    readonly on?: Machine | readonly [Machine, ...ReadonlyArray<Machine>] | Form | null;
} = {}): Place {
    const { on: _0, ..._options } = options;
    return written({ ..._options, thing: refer<ProcessReference | `container:${string}` | `daemon:${string}` | `instance:${string}` | Part>(thing, { kinds: ["container", "daemon", "instance"], rows: true, builders: [[postgres, "postgres"], [bucket, "bucket"], [cache, "cache"], [kv, "kv"], [stream, "stream"], [identity, "identity"]] }, "place", "thing"), ...(_0 !== undefined && { on: _0 === null ? null : refer<`machine:${string}` | readonly [`machine:${string}`, ...ReadonlyArray<`machine:${string}`>] | Form>(_0, { kinds: ["machine"], words: ["cloudflare.r2", "doppler.project"], tags: ["aws.rds", "azure.flexibleServer", "google.cloudSql", "digitalocean.postgres", "aws.objectStorage", "digitalocean.spaces"], each: { kinds: ["machine"] } }, "place", "on") }) });
}

/** A PostgreSQL database. */
export function postgres(options: Postgres = {}): {
    readonly postgres: Postgres;
} {
    return written({ postgres: { ...options } });
}

type BucketOptions = Omit<Objects, "name">;

/**
 * A bucket of object storage, with how its objects are served and kept, which the backend owns where it states a name and every app that passes it shares, and its app alone holds otherwise.
 *
 * @param name Name of the bucket, under which the backend owns it.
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

/** Key prefix on the server every app's cache shares, its keys evicted at any time, and pub/sub on its channels. */
export function cache(): "cache" {
    return "cache";
}

/** Key-value data kept until its time passes or a client deletes it, never evicted, sessions and locks among it. */
export function kv(): "kv" {
    return "kv";
}

/** A stream, with how long it keeps an entry no group read. */
export function stream(options: Omit<Stream, "from"> & {
    /** The app's PostgreSQL request that publishes through its outbox. The sole PostgreSQL request is used when omitted. */
    readonly from?: {
        readonly postgres: Postgres;
    };
} = {}): {
    readonly stream: Stream;
} {
    return written({ stream: { ...options } });
}

type QueueOptions = Omit<Queue, "name" | "database" | "from"> & {
    /** The PostgreSQL request of its app its work commits in, where it holds several, which a builder takes as that request's value and prints as its key: a private queue's alone, since a named queue's receiver states its own. */
    readonly database?: {
        readonly postgres: Postgres;
    };
    /** The sender app's own PostgreSQL request, as its value or key. Required when the app has more than one PostgreSQL request. A receiver chooses its database independently. */
    readonly from?: {
        readonly postgres: Postgres;
    };
};

/** A queue its app alone holds, kept at its default retention. */
export function queue(): "queue";
/**
 * A queue, which the backend owns where it states a name and every app that passes it sends to, and its app alone holds and receives otherwise.
 *
 * @param name Name of the queue, under which the backend owns it.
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
 * A queue the backend owns, which this app alone receives and works, every other app naming it sending to it.
 *
 * @param queue The queue, as `needs` prints its value.
 */
export function receive(queue: {
    readonly queue: Queue & Required<Pick<Queue, "name">>;
}, options: {
    /** The PostgreSQL request of this app its work commits in, where it holds several, which a builder takes as that request's value and prints as its key. */
    readonly database?: {
        readonly postgres: Postgres;
    } | null;
} = {}): {
    readonly receive: Receive;
} {
    return written({ receive: { ...options, queue: queue } });
}

/** The environment's directory, in the protocol roles this app holds: a resource server whose tokens it checks, and a sign-in client where it states one. */
export function identity(options: Identity = {}): {
    readonly identity: Identity;
} {
    return written({ identity: { ...options } });
}

/**
 * @param capacity The account and location of the recorded machine.
 * @param providerId The native resource identity to retire. It must be recorded under this environment's ownership.
 */
export function retireMachine(machine: Machine, capacity: Capacity, providerId: string, options: Omit<RetireMachine, "machine" | "capacity" | "providerId"> = {}): RetireMachine {
    return written({ ...options, machine: refer<`machine:${string}`>(machine, { kinds: ["machine"] }, "retireMachine", "machine"), capacity: capacity, providerId: providerId });
}

/**
 * A host name and path under its environment's zone, or a zone of its own, that reach a process, a container, or the directory.
 *
 * @param target What it reaches, at that thing's `port`.
 */
export function route(target: Process & { readonly [reference]: ProcessReference } | Container | typeof identity, options: Omit<Route, "target"> = {}): Route {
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

/** @param id The Droplet ID, EC2 instance ID, Compute Engine instance name, Azure VM resource ID or Hostinger VPS ID. */
export function existing(id: string, options: {
    readonly policy?: ExistingPolicy;
    readonly port?: number;
    /** Use a private address reachable from the engine. */
    readonly private?: boolean;
    readonly user?: UserName;
} = {}): {
    readonly existing: {
        /** The Droplet ID, EC2 instance ID, Compute Engine instance name, Azure VM resource ID or Hostinger VPS ID. */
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

/** A plain value, with its default. */
export function setting(setting: string): {
    readonly setting: string;
} {
    return written({ setting: setting });
}

/** A value never written in code. */
export function secret(): import("./values.ts").Distinct<"secret"> {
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
 * A folder served as it is.
 *
 * @param folder Folder served, from the repository's root, or inside the output of `from`.
 * @param from Base whose build writes the folder.
 */
export function files(folder: string, from?: Base | null): {
    readonly files: Files;
} {
    return written({ files: { folder: folder, ...(from !== undefined && { from: from }) } });
}

/**
 * An image built by a consumer's own means.
 *
 * @param reference The image, named by digest.
 */
export function image(reference: string): {
    readonly image: Image;
} {
    return written({ image: { reference: reference } });
}

/** An identity an SSH agent holds. No private key is asked for. */
export function sshAgent(options: {
    /** Public key of the identity in OpenSSH form, required where the agent holds more than one. A certificate the agent holds for it is preferred. */
    readonly key?: string | null;
    /** Socket of the agent: `SSH_AUTH_SOCK` unless stated. */
    readonly socket?: string | null;
} = {}): {
    readonly sshAgent: {
        /** Public key of the identity in OpenSSH form, required where the agent holds more than one. A certificate the agent holds for it is preferred. */
        readonly key?: string | null;
        /** Socket of the agent: `SSH_AUTH_SOCK` unless stated. */
        readonly socket?: string | null;
    };
} {
    return written({ sshAgent: { ...options } });
}

/**
 * An OpenSSH certificate of the secret store's private key.
 *
 * @param certificate The certificate, as its `-cert.pub` file holds it.
 */
export function sshCertificate(certificate: string): {
    readonly sshCertificate: {
        /** The certificate, as its `-cert.pub` file holds it. */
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

/** @param blocks Disjoint IPv4 or IPv6 CIDR blocks in this routing domain. */
export function vpc(name: string, blocks: readonly [IpNet, ...ReadonlyArray<IpNet>], options: Omit<VirtualNetwork, "name" | "blocks"> = {}): VirtualNetwork {
    return written({ ...options, name: name, blocks: blocks });
}

/**
 * An externally managed domain, observed through DNS without a provider credential.
 *
 * @param domain The identity of the zone, including its domain.
 */
export function externalZone(domain: string): {
    readonly externalZone: {
        /** The identity of the zone, including its domain. */
        readonly id: `zone:${string}`;
    };
} {
    return written({ externalZone: { id: named("zone", domain, "externalZone", "domain") } });
}
