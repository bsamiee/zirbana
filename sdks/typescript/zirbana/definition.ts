// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import type * as aws from "#providers/aws";
import type * as azure from "#providers/azure";
import type * as backblaze from "#providers/backblaze";
import type * as cloudflare from "#providers/cloudflare";
import type * as digitalocean from "#providers/digitalocean";
import type * as doppler from "#providers/doppler";
import type * as github from "#providers/github";
import type * as google from "#providers/google";
import type * as granted from "#granted";
import type * as hostinger from "#providers/hostinger";
import type * as incus from "#providers/incus";
import type * as neon from "#providers/neon";
import type * as netbird from "#providers/netbird";
import type * as tailscale from "#providers/tailscale";
import type * as wireguard from "#providers/wireguard";
import { build } from "#values";
import type * as values from "#values";
export { type Encoding, type Entry, join, type Output, type Public, type Setting, setting } from "#values";
export { granted } from "#granted";

export type Access = "read" | "write";

/** Logical address of a declaration or of what an environment records for it, such as `app:shop/database:db` or `network:main/subnet:10.0.1.0/24`. */
export type Address = string;

export type AddressFamily = "ipv4" | "ipv6";

/** An IPv4 range, or `runner` for the public address of the computer that applies. */
export type Admission = "runner" | IpNet;

/** Transport used to send alert notifications. */
export type AlertTransport = AlertWebhook | AlertSlack | AlertPagerDuty | AlertMail;

/** Description of what a process answers. */
export type Api = Openapi | Grpc;

export type ArchiveDeletion = {
    /** Credential variable prefix for deletion. The writer uses a different credential. */
    readonly credential: string;
    /** Machine that runs retention, for `continuous` too. It must not write archives. Omit to run retention through the operator. */
    readonly on?: Machine;
};

/** Maximum start attempts. Accepts a positive count or `unlimited`. */
export type Attempts = "unlimited" | number;

/** How controllers recover a lost machine. */
export type AutomaticRecovery = {
    /** Time without contact to most controllers after which the machine counts as lost. Its supplier can confirm it earlier. Defaults to 2 minutes. */
    readonly after?: Duration;
    /** Order a new server when the lost one is gone or does not start again. Servers with a paid term are never ordered this way. Defaults to true. */
    readonly replace?: boolean;
};

/** An explicit schedule and retention policy for recovery copies in the selected bucket. */
export type BackupSchedule = {
    /** Time between scheduled backup attempts for one database or key-value store. */
    readonly every: Interval;
    /** Time to keep each copy the schedule made, such as `30d`. The newest one stays, and copies made on request stay until you remove them. */
    readonly keep: Duration;
    /** Longest time one run may take before it is ended, so that it holds no later one back. Defaults to `every`, which it cannot exceed. */
    readonly within?: Duration;
};

/** How long each step is watched, and what it is judged by. */
export type Bake = {
    /** Time both versions serve at least before the next step, such as `10m`. */
    readonly time: Duration;
    /** How much worse the new version may run. Above a limit the former one returns. Without limits the time alone passes. */
    readonly limits?: ReleaseLimits;
    /** Time from the beginning of a step within which its limits have to be decided, such as `2h`. The step goes on as soon as they are, and waits for a person after it. Defaults to `time`. Few requests reach the new version in a small step, so it needs the longest. */
    readonly within?: Duration;
};

/** Source project built with its language toolchain and package manager. */
export type Base = Node | Python | Dotnet | Rust;

/** How often whole PostgreSQL servers are copied. Most copies hold only what changed since the one before. */
export type BaseBackups = {
    /** Time between two base backups. Defaults to a day. A recovery replays the log since one of them, so a shorter time makes it faster. */
    readonly every?: Interval;
    /** Time between two full ones, and no less than `every`. Defaults to 7 days. A longer time uploads less, but a recovery reads more base backups, and the store holds expired ones for longer. */
    readonly full?: Duration;
};

/** Source of the daemon executable. */
export type Binary = "present" | BinaryFile;

/** Object that satisfies a request: `existing` or `adopt` names one on the server that serves the app, `granted` one another environment grants, `endpoint` one elsewhere. */
export type Binding = { readonly existing: string } | { readonly adopt: string } | { readonly granted: RecordedAddress } | { readonly endpoint: ExternalEndpoint };

/** Capacity and optional provider disk type for the boot disk of a new machine. */
export type BootDisk = {
    readonly size: Size;
    /** Provider disk type. Incus uses the type of its storage pool. Azure boot disks take no provisioned IOPS or throughput. */
    readonly kind?: DiskKind;
};

/** Input of a Dockerfile beside its context. */
export type BuildContext = { readonly app: App } | { readonly folder: string } | { readonly image: string };

export type BuildImages = { readonly builder: string; readonly runtime: string };

/** Builder of container images, chosen independently of the machines that run them. */
export type Builder = { readonly machine: MachineReference } | { readonly buildkit: Buildkit } | "local";

/** Address and TLS settings of a BuildKit server. */
export type Buildkit = {
    /** Address of the server, such as `tcp://builder.internal:1234` or `unix:///run/buildkit/buildkitd.sock`. */
    readonly endpoint: string;
    /** TLS settings. Omit for a server that takes unencrypted connections. */
    readonly tls?: BuildkitTls;
};

/** Certificates of a connection to a BuildKit server. */
export type BuildkitTls = {
    /** Authority that signed the certificate of the server, stated by the content of its PEM file. Omit to trust the authorities of the system. */
    readonly authority?: string;
    /** Prefix of the supplier secrets `<prefix>_CERTIFICATE` and `<prefix>_KEY`, with which the engine proves its identity. Omit when the server asks for none. */
    readonly credential?: string;
};

/** Where images are built and which finished steps builders share. An environment takes what it leaves out from the backend. */
export type Builds = {
    /** Builders in order of preference. Each platform of an image goes to the first one that runs it without emulation. Without builders, images are built on the machines that run the app, which an empty list asks for too. */
    readonly builders?: ReadonlyArray<Builder>;
    /** Repository in which builders keep finished steps for each other, such as `ghcr.io/acme/shop-cache`. It holds source files too. An empty builder then runs only the steps that changed. Omit to keep steps on the builder that ran them. */
    readonly cache?: ImageRepository;
};

export type BurnRate = {
    readonly name: string;
    /** Fraction of the objective's error budget that can be used in both windows. */
    readonly budget: number;
    readonly short: Duration;
    readonly long: Duration;
    readonly severity?: Severity;
};

/** Span of the calendar in UTC, in whole hours, days and weeks or in whole months and years, such as `12 hours` or `1 month`. */
export type CalendarSpan = string;

/** Server at a provider, or an existing machine reached over SSH. */
export type Capacity = Ssh | digitalocean.Droplet | aws.Ec2 | azure.VirtualMachine | google.Compute | hostinger.Vps | incus.Machine;

/** Certificate authority that issues over ACME, in place of Let's Encrypt. */
export type CertificateAuthority = {
    /** ACME directory URL over HTTPS. */
    readonly directory: string;
    /** Account your team has at the authority. Google Trust Services and ZeroSSL issue to such accounts alone. Omit for an authority that asks for none. */
    readonly externalAccount?: ExternalAccount;
};

/** Proof that a hostname is yours, as a certificate authority asks for it. */
export type Challenge = "http" | "dns" | Zone;

/** Cluster your team runs, or K3s that the engine installs. */
export type ClusterDistribution = Kubernetes | K3s;

/** Compute units of Neon from 0.25 up, such as `0.25` or `2`. A unit has about 4 GB of memory with the CPU that goes with it. */
export type ComputeUnits = number;

/** Base backups of whole PostgreSQL servers with the write-ahead log (WAL) of every change since, both written by pgBackRest. `lock` does not cover them, but a default retention of the bucket does. The alert `recovery-point-late` fires while changes older than `recoveryPointObjective` are in no archive. */
export type ContinuousArchiving = {
    /** How far back you can return, in whole days such as `14d`. The store also holds the full base backup this time starts from, which is older. */
    readonly keep: Days;
    /** Copies of whole servers from which a recovery starts, to replay the log from there. */
    readonly baseBackups?: BaseBackups;
    /** Recovery point objective (RPO): the longest time whose changes may be lost with a server. Defaults to 5 minutes. A server with new changes uploads its log at least this often, so a shorter time stores more files. */
    readonly recoveryPointObjective?: Duration;
};

/** What a sanitized copy of an environment's data, from which a checkout or preview starts, leaves out. */
export type Copies = {
    /** Keys or object names that stay behind, such as `session:*`, as the app writes them. */
    readonly omit?: ReadonlyArray<string>;
};

/** CPUs from 0.01 up, whole or in thousandths, such as `2` or `0.5`. */
export type Cpus = number;

/** Owner of data elsewhere: an environment as `<backend>/<environment>`, or a team by its name, such as `billing`. */
export type DataOwner = string;

/** PostgreSQL connection URI without a password, such as `postgresql://zirbana@state.internal/deployments?sslmode=verify-full`. */
export type DatabaseUrl = string;

/** Whole days from 1 to 65535, such as `30d`. A day is 24 hours, so `720h` and `P30D` state the same. */
export type Days = string;

export type DefaultAlert = "route-unreachable" | "backup-late" | "recovery-point-late" | "certificate-expiring" | "machine-silent" | "collection-late" | "disk-full" | "dead-job" | "relay-stuck" | "restart-loop" | "database-unreachable" | "rehearsal-late" | "drift" | "duty-failing" | "controller-silent" | "demand-unmet";

export type DiskFilesystem = "ext4" | "xfs";

/** Azure resource group or Incus storage pool that holds the disk. */
export type DiskPlacement = { readonly resourceGroup: string } | { readonly storagePool: string };

/** Position at which the provider attaches the disk. */
export type DiskSlot = { readonly device: string } | { readonly lun: number };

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

/** Dockerfile stage for development and the source `up` copies into its containers. */
export type DockerfileDevelopment = {
    /** Absolute path in the container by folder or file of the build context, relative to the repository root. The image is built without them, so an edit there leaves it alone. Manifests and lockfiles stay in the build, and an edit of one builds it again, as every other edit in the context does. */
    readonly sync: { readonly [key: string]: string };
    /** Stage with the dependencies and tools of development. Defaults to `target` of the Dockerfile. */
    readonly target?: string;
};

/** Time above zero, such as `30s`, `1h 30m` or `2d`, or in ISO 8601 such as `PT30S`. Units run from weeks to microseconds. A day is 24 hours. */
export type Duration = string;

/** Environment of a backend, such as `shop/production`. */
export type EnvironmentAddress = string;

/** Exported directory as `host:/path`, such as `nas.example.com:/archive`. An IPv6 address stands in brackets. */
export type ExportLocation = string;

/** Value a program, setting or build receives: a literal, a field of a declared object, a secret, a join of values, or structured data. */
export type Expression<Type extends values.Encoding = values.Encoding> = values.Literals[Type] | values.Output<Type>;

/** An extension name from the server catalog, optionally pinned to one of its versions. */
export type Extension = { readonly name: string; readonly version: string } | string;

/** Account at the authority to which it binds the ACME account (external account binding). */
export type ExternalAccount = {
    /** Key ID that the authority issued. */
    readonly id: string;
    /** Name of the supplier secret that holds the MAC key issued with the ID, in base64url as the authority shows it. */
    readonly key: string;
};

/** Endpoint of a database, cache, key-value store, bucket or program that runs elsewhere. */
export type ExternalEndpoint = {
    /** Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`. State `authority` as one or more certificates in PEM. Each program that connects gets them in a file. */
    readonly fields: {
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
    };
    /** Who owns the data there. */
    readonly owner: DataOwner;
    /** Supplier account the endpoint is expected in. `up` refuses a database server it finds in another one. */
    readonly account?: string;
    /** What the engine may change in the database. The default `read` changes nothing there. `reconcile` brings the declared structure, extensions and settings to it with the login of this endpoint. */
    readonly schema?: SchemaAuthority;
};

/** How a standby takes the place of a lost writer. None does before the former writer is certain to write no more. */
export type Failover = { readonly maxLag: Size } | "manual" | "lossless";

/** Contents of a file a program reads, alone or beside its owner, its mode and what the program needs when they change. */
export type FileContent = ProgramFile | Expression;

/** POSIX permission bits in octal, such as `0640`. */
export type FileMode = string;

/** Where a shared filesystem keeps its files. */
export type FilesystemSource = Nfs | NfsExport | aws.Efs | azure.Files | google.Filestore;

/** Part of a whole, above zero and up to one, such as `0.5`. */
export type Fraction = number;

/** Service to ask about after a slash, with an optional port in front, such as `/orders.v1.Orders` or `:9090/orders.v1.Orders`. A slash alone asks about the whole server. Without a slash, a server that has no health service passes too, once it answers. */
export type GrpcProbe = string;

export type Heartbeat = {
    /** External endpoint that accepts an HTTP POST and reports missed pings. */
    readonly endpoint: string;
    /** Minimum time between successful pings. */
    readonly every: Duration;
};

/** Contents and mode of a host file. Keep secrets in secret sources. */
export type HostFile = {
    readonly content: string;
    /** Permissions. Defaults to `0644`. */
    readonly mode?: FileMode;
};

/** OpenSSH host verification by pinned key or certificate authority. */
export type HostIdentity = { readonly hostKey: string } | { readonly hostAuthority: string };

/** Hosted service for a resource category. Regional offerings specify their own provider and region. */
export type HostedService = aws.Rds | azure.FlexibleServer | google.CloudSql | digitalocean.Postgres | neon.Postgres | aws.ObjectStorage | digitalocean.Spaces | cloudflare.ObjectStorage;

/** HTTP probe path with an optional port prefix, such as `/health` or `:9100/metrics?full=1`. */
export type HttpProbe = string;

/** Repository of an image registry without a tag or digest, such as `ghcr.io/acme/shop`. */
export type ImageRepository = string;

/** Answers that an objective counts. */
export type Indicator = Probe | Requests;

/** Time between two runs that every day or every week repeats, so that no restart moves it. Accepts whole minutes that divide a day, such as `15m` and `6h`, and whole hours that divide a week, such as `7d`. */
export type Interval = string;

/** An IPv4 or IPv6 address with prefix length */
export type IpNet = Ipv4Net | Ipv6Net;

/** An IPv4 address with prefix length */
export type Ipv4Net = string;

/** Who can reach the IPv6 addresses of a subnet, where the firewall admits them. */
export type Ipv6Access = "internal" | "external";

/** An IPv6 address with prefix length */
export type Ipv6Net = string;

/** Value of a K3s option, or a list for an option that repeats. */
export type K3sSetting = SettingValue | ReadonlyArray<SettingValue>;

/** Readiness, liveness and shutdown settings for an application process or container. */
export type Lifecycle = {
    /** Time that open connections, such as WebSockets, may go on after a copy gets no new requests and before it is told to stop. It ends early once none is left. Defaults to the grace period of `stop`. */
    readonly drain?: Duration;
    /** Liveness probe. Its machine restarts the program after failures in a row, once its start is over. A probe that never passed restarts nothing. Ask the program alone. A probe that asks a database restarts the copies when the database is down, and belongs in `ready`. Local runs do not probe. */
    readonly live?: Live;
    /** Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs. */
    readonly ready?: Ready;
    /** How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. */
    readonly reload?: Reload;
    /** Shutdown signal and grace period. */
    readonly stop?: Stop;
};

/** When the engine removes a container. */
export type Lifetime = Expiring | "stable";

/** Resource limits for a native service. */
export type Limits = {
    /** Maximum CPU allocation. */
    readonly cpus?: number;
    /** Maximum open file descriptors. */
    readonly files?: number;
    /** Maximum memory usage. */
    readonly memory?: Size;
};

/** The workload is restarted once the probe has failed this many times in a row. */
export type Live = {
    readonly http: HttpProbe;
    /** Time between two probes. Defaults to `10s`. */
    readonly every?: Duration;
    /** Failures in a row before the restart. Defaults to 3. */
    readonly failures?: number;
    /** Time one probe has to pass. Defaults to `2s`. */
    readonly within?: Duration;
} | {
    readonly grpc: GrpcProbe;
    /** Time between two probes. Defaults to `10s`. */
    readonly every?: Duration;
    /** Failures in a row before the restart. Defaults to 3. */
    readonly failures?: number;
    /** Time one probe has to pass. Defaults to `2s`. */
    readonly within?: Duration;
} | {
    readonly tcp: number;
    /** Time between two probes. Defaults to `10s`. */
    readonly every?: Duration;
    /** Failures in a row before the restart. Defaults to 3. */
    readonly failures?: number;
    /** Time one probe has to pass. Defaults to `2s`. */
    readonly within?: Duration;
} | {
    readonly exec: readonly [string, ...ReadonlyArray<string>];
    /** Time between two probes. Defaults to `10s`. */
    readonly every?: Duration;
    /** Failures in a row before the restart. Defaults to 3. */
    readonly failures?: number;
    /** Time one probe has to pass. Defaults to `2s`. */
    readonly within?: Duration;
};

export type Liveness = { readonly notify: Duration } | Live;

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
    /** SSH port on a provider's server. Defaults to 22. New servers listen on it from their first boot, on Hostinger only by a post-install script. */
    readonly port?: number;
    /** Use a private address reachable from the engine. Defaults to the kind a new server launches with. On a server that exists, a public address comes before a private one. */
    readonly private?: boolean;
    /** Maximum concurrent commands on the connection. Defaults to 10, the limit of an OpenSSH server that states none. */
    readonly sessions?: number;
    /** Timeout for connecting and authenticating. Defaults to 30 seconds. */
    readonly timeout?: Duration;
    /** Consecutive unanswered keepalives before disconnecting. Defaults to 3. */
    readonly unanswered?: number;
    /** Login on a provider's server. Defaults to `root`. AWS needs it stated. Azure, DigitalOcean and Google need one other than `root`, which Hostinger creates only by a post-install script. */
    readonly user?: string;
};

/** Machine or machine pool, such as `machine:web` or `machine-pool:burst`. */
export type MachineReference = Machine | MachinePool;

/** Repeating window in which one enrolled machine at a time receives security updates, Docker updates and any reboot they require. */
export type Maintenance = {
    /** Five-field cron expression in UTC, or with an IANA zone appended in brackets, such as `0 2 * * SUN [Europe/Vienna]`. */
    readonly opens: string;
    /** How long the window stays open. Work already dispatched finishes before another host starts. */
    readonly within: Duration;
};

/** Encrypted network that connects the machines of an environment across suppliers. */
export type Mesh = tailscale.Tailnet | netbird.Network | wireguard.Network;

/** JSON Schema of a message, as `schemars`, Pydantic, Zod or `JsonSchemaExporter` writes it. Draft 2020-12, with every `$ref` inside the schema itself. */
export type Message = object | boolean;

export type MissedTimes = "newest" | "all" | "skip";

/** Cloud provider, account, and location of the private network. */
export type NetworkProvider = aws.Vpc | azure.VirtualNetwork | digitalocean.Vpc | google.Vpc;

/** What a program needs when this file alone changes. */
export type OnChange = "restart" | "reload" | "none";

export type OtlpProtocol = "grpc" | "http/protobuf" | "http/json";

export type Overlap = "skip" | "queue" | "allow";

export type Partitioning = {
    /** Time that one partition covers, such as `1 day` or `1 month`. */
    readonly every: CalendarSpan;
    /** Time for which partitions exist in advance. Defaults to four partitions, and to two days at least. */
    readonly ahead?: CalendarSpan;
    /** Age at which a partition is dropped with its rows. Omit to keep all of them. */
    readonly keep?: CalendarSpan;
} | {
    /** How many numbers one partition covers. */
    readonly every: number;
    /** How many numbers partitions cover in advance. Defaults to four partitions. */
    readonly ahead?: number;
    /** How far behind the newest rows a partition is dropped with its rows. Omit to keep all of them. */
    readonly keep?: number;
};

/** What a sanitized copy of a database, from which a checkout or preview starts, leaves out and changes. */
export type PostgresCopies = {
    /** Tables whose rows stay behind, such as `audit.*`. The copy has them empty. */
    readonly omit?: ReadonlyArray<string>;
    /** Folder of SQL files relative to the application source. They run in name order in an isolated server before `omit` empties its tables, as an administrator from whom row-level security hides nothing. */
    readonly sanitize?: string;
};

/** Limits for the connections and the disk space of one PostgreSQL database. */
export type PostgresLimits = {
    /** Extra direct connections reserved beyond one per app replica. Defaults to one. */
    readonly reservedConnections?: number;
    /** Part of the free disk for temporary files of queries, divided among the sessions. By default, all databases share half of it. */
    readonly tempFiles?: Fraction;
    /** Part of a table that may be unused space before maintenance rewrites it, beside its readers and writers. Defaults to 0.5. */
    readonly unusedSpace?: Fraction;
};

/** Probability above zero and below one. */
export type Probability = number;

/** Application process or one-time task. Continuous processes restart after exit. */
export type Process = {
    /** Processes, containers and daemons that must be ready before this one starts. An app stands for its only process. */
    readonly after?: ReadonlyArray<ProgramReference>;
    /** What the process answers on its port. Apps that name the process among their `resources` get a client with typed calls. By default they get its address alone. */
    readonly api?: Api;
    /** CPUs requested and limited per replica, such as `2` or `0.5`. Omit for no limit. */
    readonly cpus?: Cpus;
    /** Development server to run in place of `entry` under `up`, such as `["pnpm", "dev"]`. It gets edited files in place and reloads by itself. By default an edited version starts beside the running one and takes over once it is ready. */
    readonly develop?: readonly [string, ...ReadonlyArray<string>];
    /** Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command. */
    readonly entry?: readonly [string, ...ReadonlyArray<string>];
    /** Environment values for this process. These replace app environment values under the same variable names. */
    readonly env?: { readonly [key: string]: Expression };
    /** Files for this process, by absolute path in its container. These replace app files at the same path. */
    readonly files?: { readonly [key: string]: FileContent };
    /** Number of GPUs required per replica. Omit to request none. */
    readonly gpus?: number;
    /** Files and folders whose changes run a release task again during development, relative to the repository root. By default every source file of the app counts. */
    readonly inputs?: ReadonlyArray<string>;
    /** Readiness, liveness and shutdown behavior. */
    readonly keep?: Lifecycle;
    /** Memory requested and limited per replica. Omit for no limit. */
    readonly memory?: Size;
    /** Named volumes by absolute path in the container. */
    readonly mounts?: { readonly [key: string]: Volume };
    /** Listening port used by routes and readiness. Static file servers default to 8787. Tasks cannot listen on a port. */
    readonly port?: number;
    /** Run continuously, once per release, as a seed for a new database, on a schedule, or on request. */
    readonly run?: { readonly seed: string | Postgres } | { readonly schedule: Schedule } | "continuous" | "release" | "manual";
    /** Time one run of a task may take before it is stopped and counts as failed. Omit for no limit. Continuous processes take none. */
    readonly timeout?: Duration;
};

/** Address of an app's process, such as `app:shop/process:web`. */
export type ProcessReference = App | ProcessHandle;

/** Object that supplies values: an address of this backend, or one another environment grants, written `<backend>/<environment>/<address>@<revision>`. */
export type Producer = string;

/** File a program reads, with its owner, its mode and what the program needs when it changes. */
export type ProgramFile = {
    /** Contents of the file. One private part makes all of it private. */
    readonly content: Expression;
    /** What the program needs when the contents change while it runs. Another path, owner or mode restarts it. */
    readonly change?: OnChange;
    /** Permissions. Defaults to `0600` for private contents and `0644` for public ones. */
    readonly mode?: FileMode;
    /** Owner as `user` or `user:group`, each by name or number. Defaults to the user the program runs as. */
    readonly owner?: string;
};

/** Address of a process, container or daemon, such as `app:shop/process:web`. An app stands for its only process. */
export type ProgramReference = App | ProcessHandle | Container | Daemon;

export type Property = "host" | "port" | "user" | "password" | "database" | "url" | "poolUrl" | "endpoint" | "region" | "bucket" | "accessKeyId" | "secretAccessKey" | "forcePathStyle" | "requestChecksumCalculation" | "prefix" | "store" | "name" | "app" | "readUrl" | "tls" | "authority" | "issuer" | "discoveryUrl" | "jwksUrl" | "audience" | "clientId" | "clientSecret" | "callback" | "scopes" | "publicUrl" | "value";

/** What something costs over time. */
export type Rate = {
    /** Amount in `currency`. */
    readonly amount: number;
    /** Currency in which the supplier states its prices, such as `USD`. */
    readonly currency: string;
    readonly per: RatePeriod;
};

/** Period of an amount. A month has 730 hours, and a year has twelve months. */
export type RatePeriod = "second" | "hour" | "day" | "week" | "month" | "year";

export type Readiness = "notify" | Ready;

/** The workload is ready once the probe answers. */
export type Ready = {
    readonly http: HttpProbe;
    /** Time to become ready after a start. Defaults to `1m`. */
    readonly within?: Duration;
} | {
    readonly grpc: GrpcProbe;
    /** Time to become ready after a start. Defaults to `1m`. */
    readonly within?: Duration;
} | {
    readonly tcp: number;
    /** Time to become ready after a start. Defaults to `1m`. */
    readonly within?: Duration;
} | {
    readonly exec: readonly [string, ...ReadonlyArray<string>];
    /** Time to become ready after a start. Defaults to `1m`. */
    readonly within?: Duration;
};

/** Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one. */
export type RecordedAddress = string;

/** What controllers do when a machine is lost. By default they recover it as far as its supplier, its data and its price allow. */
export type Recovery = "manual" | AutomaticRecovery;

/** How the engine, its builders and the Docker of each machine connect to an image registry. */
export type RegistryConnection = { readonly authority: string } | "http";

export type Rehearsals = {
    /** Time between rehearsal attempts for each archive subject. */
    readonly every: Interval;
    /** Time since the last successful rehearsal before the alert fires. */
    readonly freshFor: Duration;
    /** Machine that runs disposable restorations. Defaults to the first shared store, or the first reachable machine in name order. Continuous archives are replayed on the disk of their own server. */
    readonly on?: Machine;
    /** Maximum time for one rehearsal. Defaults to the interval between attempts. */
    readonly within?: Duration;
};

/** How much worse than its predecessor a release may run. */
export type ReleaseLimits = {
    /** Probability with which a release that keeps the limits is never called worse. Defaults to 0.95. */
    readonly confidence?: Probability;
    /** Share of failed requests above that of the predecessor, such as 0.01. */
    readonly errors?: Share;
    /** Rise of the latency percentile over that of the predecessor, such as 0.2 for a fifth. No limit below the width of the buckets that count latencies can be kept. */
    readonly latency?: Share;
    /** Percentile that `latency` limits. Defaults to 0.95. */
    readonly percentile?: Probability;
    /** Restarts of copies that were ready before. */
    readonly restarts?: number;
};

/** How a program takes up a changed file while it runs. */
export type Reload = { readonly signal: Signal } | { readonly command: readonly [string, ...ReadonlyArray<string>] };

export type Renamed = { readonly to: string; readonly up: string; readonly down: string } | string;

export type Renames = { readonly [key: string]: Renamed };

/** Number of copies, `each` for one on every eligible machine, or a range that follows the use of the process. */
export type Replicas = "each" | Autoscale | number;

/** Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend. */
export type Request = { readonly process: ProcessReference } | Postgres | Bucket | Cache | Kv | Stream | Queue | Receive | Identity;

/** Requests per second above zero, such as `50` or `0.2`. */
export type RequestRate = number;

/** Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category. */
export type ResourceKind = "postgres" | "bucket" | "cache" | "kv" | "stream" | "identity";

/** Restart policy after a daemon exits. */
export type Restart = "never" | "on-failure" | "always";

/** How a new version takes over from the one that runs. */
export type Rollout = {
    /** Watch every step, the last one included, before the release goes on. */
    readonly bake?: Bake;
    /** Growing parts of the copies, and of the visitors of a routed process, that the new version gets before it gets all, such as `[0.1, 0.5]`. */
    readonly steps?: ReadonlyArray<Weight>;
    /** Copies that may run beyond the declared number meanwhile, as a share of it. By default every former copy stays until the last step has passed. At 0, one former copy stops before each new one starts. */
    readonly surge?: Share;
};

/** Use of the copies of a program, and the value to keep it at. */
export type ScalingTarget = { readonly cpu: Weight } | { readonly memory: Weight } | { readonly requests: RequestRate } | { readonly queueAge: Duration };

/** A calendar command, with rules for runs missed during downtime and runs due while another is still active. */
export type Schedule = {
    /** Five-field cron expression with an optional time zone, such as `0 2 * * * [Europe/Vienna]`. The default zone is UTC. */
    readonly cron: string;
    /** Run the newest missed time, all missed times, or skip missed times. */
    readonly missed?: MissedTimes;
    /** Skip a run when another is active, wait for the earlier one, or allow both to run. */
    readonly overlap?: Overlap;
};

export type SchemaAuthority = "read" | "reconcile";

/** User or system service manager scope. */
export type Scope = "user" | "system";

/** Location of the age post-quantum identity that opens the sealed file. */
export type SealedFileIdentity = {
    /** Identity file relative to the engine user's home directory. */
    readonly file: string;
} | string;

/** Existing source of named secret values. The definition holds locations and credential variable names. */
export type SecretSource = EnvironmentSecrets | SealedFile | doppler.Project | aws.SecretsManager | google.SecretManager | azure.KeyVault | OpenBao;

/** Independent sources for application values and for the credentials of suppliers, state and exchange. Omitted environment fields inherit the backend's choice. */
export type SecretSources = {
    /** Program settings, build inputs, telemetry headers and alert destinations. */
    readonly application?: SecretSource;
    /** Credentials of the store in `exchange`. Omit to use those of `state`. */
    readonly exchange?: SecretSource;
    /** State store credentials and the `ZIRBANA_ROOT_KEY` identity. */
    readonly state?: SecretSource;
    /** Machine keys, cloud and registry logins, archive and deletion credentials. */
    readonly suppliers?: SecretSource;
};

/** Self-hosted service implementation that replaces the default for its category. */
export type SelfHostedService = "redis" | "rustfs";

/** How a daemon takes up a changed file while it runs. */
export type ServiceReload = "notify" | Reload;

/** Text, a whole number or a boolean. */
export type SettingValue = string | number | boolean;

export type Severity = "info" | "warning" | "error" | "critical";

/** Fraction between zero and one. */
export type Share = number;

/** Shutdown signal name without the `SIG` prefix. */
export type Signal = "HUP" | "INT" | "QUIT" | "KILL" | "USR1" | "USR2" | "TERM" | "WINCH";

export type SignalLimit = {
    /** Maximum age from receipt. */
    readonly age?: Duration;
    /** Maximum compressed bytes awaiting export per destination. Oldest deliveries drop first. */
    readonly backlog?: Size;
    /** Maximum total compressed payload bytes. Omit to limit by age alone. */
    readonly size?: Size;
};

export type SignalRetention = { readonly logs?: SignalLimit; readonly metrics?: SignalLimit; readonly traces?: SignalLimit };

/** Bytes above zero and below 8 EiB, as a plain count or with an SI or IEC unit such as `50 MB` or `8GiB`. */
export type Size = string;

/** Disk to capture. For a snapshot that already exists, a machine in its account and location also locates it. */
export type SnapshotSource = Disk | Machine;

/** Application source to build, static files to serve, or an existing container image. */
export type Source = Files | Dockerfile | Image | Base;

/** SSH algorithm preferences by category. Empty lists use the engine defaults. */
export type SshAlgorithms = {
    readonly cipher?: ReadonlyArray<string>;
    readonly compression?: ReadonlyArray<string>;
    readonly hostKey?: ReadonlyArray<string>;
    readonly keyExchange?: ReadonlyArray<string>;
    readonly mac?: ReadonlyArray<string>;
};

/** Alternative SSH credentials for signing in to the machine. */
export type SshIdentity = SshAgent | SshCertificate;

/** PostgreSQL servers that repeat every change of the writer, the one server that apps write to. Each holds all of its data, on a machine of its own. */
export type Standbys = {
    /** Number of standbys. The instance takes one machine more, for the writer. */
    readonly count: number;
    /** How a standby takes the place of a lost writer. Defaults to `lossless` with `synchronous`, and to `manual` without it. */
    readonly failover?: Failover;
    /** Standbys that must have a commit on disk before the app hears that it succeeded, up to `count`. Defaults to 0, where no commit waits and the last ones can be lost with the writer. From 1 on, losing the writer loses no such commit, but writes wait while fewer standbys answer. State fewer than `count`, so that one can fail without stopping them. */
    readonly synchronous?: number;
};

/** When a daemon starts. */
export type Start = "automatic" | "manual";

/** Shutdown signal and time before forced termination. */
export type Stop = {
    /** Initial shutdown signal. Defaults to `TERM` or the container image's stop signal. */
    readonly signal?: Signal;
    /** Grace period before forced termination. Defaults to 10 seconds. */
    readonly within?: Duration;
};

export type StorageDisposition = "retain" | "delete";

/** Existing store for remote state or backups. */
export type Store = aws.S3 | cloudflare.R2 | backblaze.B2 | google.Storage | azure.Blob | S3Compatible | PostgresStore;

/** SQL schema directory and reconciliation options. */
export type Structure = {
    /** SQL directory relative to the application source. */
    readonly folder: string;
    /** Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused. */
    readonly allow?: {
        readonly "alter-column-type"?: ReadonlyArray<string>;
        readonly "drop-column"?: ReadonlyArray<string>;
        readonly "drop-schema"?: ReadonlyArray<string>;
        readonly "drop-sequence"?: ReadonlyArray<string>;
        readonly "drop-table"?: ReadonlyArray<string>;
        readonly "drop-type"?: ReadonlyArray<string>;
        readonly "expose-rows"?: ReadonlyArray<string>;
        readonly "restart-sequence"?: ReadonlyArray<string>;
    };
    /** Longest time the app waits for a change of the schema. A change that finds no moment for its lock in that time tries again. Defaults to 3 seconds. */
    readonly lockTimeout?: Duration;
    /** Tables partitioned by range whose partitions are created ahead of time and dropped by age. The SQL directory declares the table without partitions. */
    readonly partitions?: { readonly [key: string]: Partitioning };
    /** New names by the former identity of an object as a plan prints it, such as `public.orders.note` or `public.total(integer)`. While a release that knows the former name can still run, both names work. Several former names can lead to one, for environments at different releases. Entries can stay after the rename. */
    readonly renames?: Renames;
};

/** Startup, restart, readiness, liveness and shutdown settings for a daemon. */
export type Supervision = {
    /** Maximum number of start attempts. Unlimited by default. */
    readonly attempts?: Attempts;
    /** How its machine tells that the daemon hangs, and restarts it: a probe that has passed before, or the time after which systemd misses its notification. Ask the program alone, as a probe that asks a database restarts the daemon when the database is down. Local runs do not probe. */
    readonly live?: Liveness;
    /** Readiness probe. A daemon is ready at startup by default. */
    readonly ready?: Readiness;
    /** How the daemon takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. `notify` needs `ready` to be `notify` as well. */
    readonly reload?: ServiceReload;
    /** Restart policy after exit. Daemons restart after failure by default. */
    readonly restart?: Restart;
    /** When it starts. Defaults to `automatic`, which is at login for user daemons and at boot for system daemons. */
    readonly start?: Start;
    /** Shutdown signal and grace period. */
    readonly stop?: Stop;
};

export type SystemPackages = { readonly builder?: ReadonlyArray<string>; readonly runtime?: ReadonlyArray<string> };

/** Structured data: an object, a list, a number, `null`, or a value that keeps its type. */
export type Tree<Type extends values.Encoding = values.Encoding> = Expression<Type> | bigint | null | ReadonlyArray<Tree<Type>> | { readonly [key: string]: Tree<Type> };

/** Packages, files, kernel settings and inbound traffic the engine maintains on this Linux host. */
export type Upkeep = {
    /** Plain text files, keyed by absolute host path. Removing a path leaves its file in place. */
    readonly files?: { readonly [key: string]: HostFile };
    /** Use a host firewall with the same SSH operators and public routes as the provider. Requires nftables and systemd. */
    readonly firewall?: boolean;
    /** Native package names to keep installed. Removing a name leaves its package installed. */
    readonly packages?: ReadonlyArray<string>;
    /** Kernel settings written to the running kernel and kept at boot. Removing a setting clears its boot declaration. */
    readonly sysctls?: { readonly [key: string]: string };
};

export type Visibility = "public" | "private";

/** Machines that can mount a volume at one time. */
export type VolumeAccess = { readonly versions: VolumeVersions } | "single-machine" | "shared";

/** Disk or shared filesystem that holds a volume. */
export type VolumeStorage = Disk | SharedFilesystem;

/** Published versions of a volume. Programs read them, and none writes to them. */
export type VolumeVersions = {
    /** Time to keep a version after its last use, such as `30d`. */
    readonly keep: Duration;
};

/** Part of the whole, above zero and up to one. */
export type Weight = number;

/** DNS zone at its provider. Without `existing` or `adopt`, the engine reads the one public zone the account holds for this domain. */
export type Zone = cloudflare.Zone | digitalocean.Zone | aws.Route53 | google.Dns | azure.Dns | ExternalZone;

/** One of the processes of `app()`, for builders that take one. */
export interface ProcessHandle extends values.Declared<"Process"> {
    readonly host: values.Output<"text">;
    readonly port: values.Output<"port">;
    readonly publicUrl: values.Output<"text">;
    readonly url: values.Output<"text">;
}

export type AcmeOptions = {
    /** Certificate authority to order from. Defaults to Let's Encrypt. */
    readonly authority?: CertificateAuthority;
    /** How the authority sees that a hostname is yours. Defaults to `dns` for wildcards and beside a second entrance, and to `http` otherwise. Beside a wildcard, every hostname in a zone at its provider takes `dns` too. */
    readonly challenge?: Challenge;
    /** Certificate profile that the authority offers. At Let's Encrypt, `shortlived` stands for certificates that last six days. Omit for the authority's default. */
    readonly profile?: string;
};

/** Account at a certificate authority that orders TLS certificates. */
export interface Acme extends values.Declared<"acme"> {}

/**
 * Account at a certificate authority that orders TLS certificates.
 *
 * @param email Contact address for the ACME account.
 */
export function acme(email: string, options?: AcmeOptions): Acme;
export function acme(...stated: unknown[]): unknown {
    return build({"arguments":["email"],"builder":"acme","kind":"acme"}, stated);
}

export type AlertOptions = {
    /** Judge the growth of a counter per second in place of its value. */
    readonly rate?: boolean;
    /** Service whose series the rule judges. Defaults to every service of the environment. */
    readonly service?: string;
    /** Severity for receiver routing. Defaults to warning. */
    readonly severity?: Severity;
};

/** Limit on a stored metric of this environment, which `telemetry alert` judges for each series of the metric. */
export interface Alert extends values.Declared<"alert"> {}

/**
 * Limit on a stored metric of this environment, which `telemetry alert` judges for each series of the metric.
 *
 * @param rule Rule as name=above:limit:held:fresh-for, name=below:limit:held:fresh-for or name=absent:held. The name tells its alerts from those of the other rules.
 * @param metric Name of the metric whose series the rule judges.
 */
export function alert(rule: string, metric: string, options?: AlertOptions): Alert;
export function alert(...stated: unknown[]): unknown {
    return build({"arguments":["rule","metric"],"builder":"alert","kind":"alert"}, stated);
}

export type AlertReceiverOptions = {
    /** Lowest severity to send to this receiver. Defaults to info. */
    readonly minimum?: Severity;
    /** Time allowed for one delivery attempt. Defaults to the monitoring timeout. */
    readonly timeout?: Duration;
};

/** Named destination for firing alerts and their recoveries. */
export interface AlertReceiver extends values.Declared<"alertReceiver"> {}

/** Named destination for firing alerts and their recoveries. */
export function alertReceiver(name: string, transport: AlertTransport, options?: AlertReceiverOptions): AlertReceiver;
export function alertReceiver(...stated: unknown[]): unknown {
    return build({"arguments":["name","transport"],"builder":"alertReceiver","kind":"alertReceiver"}, stated);
}

export type AlertWebhookOptions = {
    /** Request headers and the variable names that supply their values. */
    readonly headers?: { readonly [key: string]: string };
};

/** POST a JSON notification to an HTTP or HTTPS receiver. */
export interface AlertWebhook extends values.Declared<"alertWebhook"> {}

/** POST a JSON notification to an HTTP or HTTPS receiver. */
export function alertWebhook(endpoint: string, options?: AlertWebhookOptions): AlertWebhook;
export function alertWebhook(...stated: unknown[]): unknown {
    return build({"arguments":["endpoint"],"builder":"alertWebhook","kind":"AlertTransport","tag":"alertWebhook"}, stated);
}

/** Post firing and recovery messages through a Slack incoming webhook. */
export interface AlertSlack extends values.Declared<"alertSlack"> {}

/**
 * Post firing and recovery messages through a Slack incoming webhook.
 *
 * @param url Variable holding the complete Slack incoming webhook URL.
 */
export function alertSlack(url: string): AlertSlack;
export function alertSlack(...stated: unknown[]): unknown {
    return build({"arguments":["url"],"builder":"alertSlack","kind":"AlertTransport","tag":"alertSlack"}, stated);
}

export type AlertPagerDutyOptions = {
    /** Override the PagerDuty Events API v2 enqueue URL. */
    readonly endpoint?: string;
};

/** Trigger and resolve through the PagerDuty Events API v2 integration. */
export interface AlertPagerDuty extends values.Declared<"alertPagerDuty"> {}

/**
 * Trigger and resolve through the PagerDuty Events API v2 integration.
 *
 * @param routingKey Variable holding the Events API v2 integration key.
 */
export function alertPagerDuty(routingKey: string, options?: AlertPagerDutyOptions): AlertPagerDuty;
export function alertPagerDuty(...stated: unknown[]): unknown {
    return build({"arguments":["routingKey"],"builder":"alertPagerDuty","kind":"AlertTransport","tag":"alertPagerDuty"}, stated);
}

/** Send a message through an SMTP relay for each firing alert and its recovery. */
export interface AlertMail extends values.Declared<"alertMail"> {}

/**
 * Send a message through an SMTP relay for each firing alert and its recovery.
 *
 * @param relay Variable holding the SMTP relay URL, including credentials when required.
 */
export function alertMail(relay: string, from: string, to: string): AlertMail;
export function alertMail(...stated: unknown[]): unknown {
    return build({"arguments":["relay","from","to"],"builder":"alertMail","kind":"AlertTransport","tag":"alertMail"}, stated);
}

export type OpenapiOptions = {
    /** Command that prints the document as JSON. It runs on your computer in the app's folder with the settings of the process, and `generate` writes what it prints into `document`. By default the file stays as you wrote it. */
    readonly print?: readonly [string, ...ReadonlyArray<string>];
};

/** HTTP operations of an OpenAPI document, version 3.0 to 3.2. */
export interface Openapi extends values.Declared<"openapi"> {}

/**
 * HTTP operations of an OpenAPI document, version 3.0 to 3.2.
 *
 * @param document Document as JSON or YAML, relative to the app's folder. Files it refers to stand in that folder too.
 */
export function openapi(document: string, options?: OpenapiOptions): Openapi;
export function openapi(...stated: unknown[]): unknown {
    return build({"arguments":["document"],"builder":"openapi","kind":"Api","tag":"openapi"}, stated);
}

/** gRPC services of `.proto` files. The proxy and the readiness probe speak HTTP/2 without TLS to the process then. */
export interface Grpc extends values.Declared<"grpc"> {}

/**
 * gRPC services of `.proto` files. The proxy and the readiness probe speak HTTP/2 without TLS to the process then.
 *
 * @param protos Folder of the `.proto` files, relative to the app's folder. Their imports start there.
 */
export function grpc(protos: string): Grpc;
export function grpc(...stated: unknown[]): unknown {
    return build({"arguments":["protos"],"builder":"grpc","kind":"Api","tag":"grpc"}, stated);
}

export type AppOptions<Processes extends string = string, Resources extends { readonly [key: string]: Request | App | ProcessHandle } = { readonly [key: string]: Request | App | ProcessHandle }, Settings extends { readonly [key: string]: Expression | values.Entry<values.Encoding> } = { readonly [key: string]: Expression | values.Entry<values.Encoding> }> = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Environment variables for every process of this app. */
    readonly env?: { readonly [key: string]: Expression };
    /** Files for every process of this app, by absolute path in its container. State the contents alone, or beside an owner and a mode. */
    readonly files?: { readonly [key: string]: FileContent };
    /** Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process. */
    readonly processes?: { readonly [Key in Processes]: Process };
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Resource and process requests keyed by the names the app uses to access them. */
    readonly resources?: Resources;
    /** Values the app reads by key, each with the type of its value. An environment can override them. */
    readonly settings?: Settings;
};

/** Deployable application with a source, processes, resource requests, and settings. */
export interface App extends values.Declared<"app"> {
    readonly processes: { readonly [key: string]: ProcessHandle };
    /** Select a resource by its declaration, to read its outputs elsewhere. */
    resource<Row extends Request>(row: Row): Row;
    /** Select a setting by its declaration, to read its outputs elsewhere. */
    setting<Row extends values.Setting>(row: Row): Row;
}

/** Deployable application with a source, processes, resource requests, and settings. */
export interface AppWith<Processes extends string, Resources extends { readonly [key: string]: Request | App | ProcessHandle }, Settings extends { readonly [key: string]: Expression | values.Entry<values.Encoding> }> extends App, values.Carrying<{ readonly resources: Resources; readonly settings: Settings }> {
    readonly processes: { readonly [Key in Processes]: ProcessHandle };
}

/**
 * Deployable application with a source, processes, resource requests, and settings.
 *
 * @param name Unique app name within the backend. The document writes it as `app:<name>`.
 * @param source Application build input, static files, or prebuilt image.
 */
export function app<Processes extends string = "web", Resources extends { readonly [key: string]: Request | App | ProcessHandle } = Record<never, never>, Settings extends { readonly [key: string]: Expression | values.Entry<values.Encoding> } = Record<never, never>>(name: string, source: Source, options?: AppOptions<Processes, Resources, Settings>): AppWith<Processes, Resources, Settings>;
export function app(...stated: unknown[]): unknown {
    return build({"arguments":["id","source"],"builder":"app","children":{"field":"processes","implied":"web","kind":"process","outputs":{"fields":{"host":"text","port":"port","publicUrl":"text","url":"text"},"segment":"process"},"row":"Process"},"converted":{"resources":{"linked":"process"}},"identity":["id","app"],"kind":"app","rows":{"resource":{"field":"resources","kind":"Request"},"setting":{"field":"settings","kind":"setting"}}}, stated);
}

export type BackendOptions = {
    /** Builders of images and the steps they share. An environment can state its own. By default, images are built on the machines that run them. */
    readonly builds?: Builds;
    /** How a code host promotes revisions and manages previews for this backend. */
    readonly delivery?: github.Delivery;
    /** Store through which environments of other backends read what this one grants. Defaults to `state`. State the same one in each backend that grants or uses. */
    readonly exchange?: Store;
    /** Default hosted services by resource category. Named environments can override individual categories. */
    readonly hosted?: ReadonlyArray<HostedService>;
    /** Encrypted network that the machines of each environment join. An environment can state its own. */
    readonly mesh?: Mesh;
    /** Registries that need another connection than HTTPS with a publicly trusted certificate, by the host that images name. `apply` sets up the Docker of each machine for them, and `up` that of this computer. */
    readonly registries?: { readonly [key: string]: RegistryConnection };
    /** Repository that receives images built from this definition and the source of each, such as `ghcr.io/acme/shop`. An environment can name its own. */
    readonly registry?: ImageRepository;
    /** Default sources for application values, supplier credentials and state credentials. Each unspecified scope uses the process environment. */
    readonly secrets?: SecretSources;
    /** Existing dedicated store for remote state. A bucket must support conditional object writes and be separate from the backup bucket. */
    readonly state?: Store;
    /** Maximum duration of an engine operation, measured from command start. Omit to use the caller's deadlines and cancellation. */
    readonly timeout?: Duration;
} & values.Undeclared;

/** Backend definition containing apps, environments, and defaults shared across deployments. */
export interface Backend extends values.Declared<"backend"> {}

/**
 * Backend definition containing apps, environments, and defaults shared across deployments.
 *
 * @param backend Backend name used to identify its deployments and resources.
 * @param declarations What it holds, as the builders return it, and one object with its options.
 */
export function backend(backend: string, ...declarations: (
    | App
    | Environment
    | Local
    | Telemetry
    | BackendOptions
)[]): Backend;
export function backend(...stated: unknown[]): unknown {
    return build({"arguments":["backend"],"builder":"backend","constants":{"schema":"0.0.0"},"declarations":{"app":["apps"],"environment":["environments"],"local":"local","telemetry":"telemetry"},"kind":"backend"}, stated);
}

export type BackupsOptions = {
    /** Neon project of its own, stated as `neon.postgres`, in which previews and checkouts start within seconds. `backup create --sanitized` loads the sanitized archives of each PostgreSQL server into a branch there, and each preview or checkout is a branch of that one, which shares its storage. State another project than the one of an environment, as a key for Neon reaches a whole project. Omit to load archives into each preview and checkout. */
    readonly branches?: HostedService;
    /** Archive every change of each PostgreSQL server on your machines, to return to any moment within `keep`. State `schedule` beside it, as sanitized archives and moves to another major version or supplier start from copies of single databases. Hosted servers have the recovery of their supplier. Omit to return to scheduled and requested copies alone. */
    readonly continuous?: ContinuousArchiving;
    /** Distinct credential used to remove expired archives and unfinished uploads. Omit to keep them all. */
    readonly deletion?: ArchiveDeletion;
    /** Duration of the object lock placed on every completed archive, starting at upload. It leaves out the files of `continuous`, as pgBackRest locks none. A default retention of the bucket locks those too. */
    readonly lock?: Duration;
    /** Sanitized archives to make while the engine keeps running, from which checkouts and previews start. They hold the resources that state `copies`. Machines make those of their own data, and a controller those of PostgreSQL at a supplier, on a temporary copy of the server there. Omit to make them on request. */
    readonly sanitized?: BackupSchedule;
    /** Copies to take while the engine keeps running, one of each database, key-value store, bucket and volume. Omit to take copies on request. */
    readonly schedule?: BackupSchedule;
};

/** Store and policy for recovery copies of durable data. */
export interface Backups extends values.Declared<"backups"> {}

/**
 * Store and policy for recovery copies of durable data.
 *
 * @param store Existing bucket, separate from the backend's state.
 */
export function backups(store: Store, options?: BackupsOptions): Backups;
export function backups(...stated: unknown[]): unknown {
    return build({"arguments":["store"],"builder":"backups","kind":"backups"}, stated);
}

export type NodeOptions = {
    /** Custom build command run after installing dependencies. Replaces the default build command. */
    readonly build?: readonly [string, ...ReadonlyArray<string>];
    /** Cache directories relative to the repository root, preserved between builds. */
    readonly cache?: ReadonlyArray<string>;
    /** Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`. */
    readonly env?: { readonly [key: string]: Expression<values.Public> };
    /** Builder and runtime base images pinned by digest. The builder provides the project's tools. */
    readonly images?: BuildImages;
    /** Install the dependencies of a pnpm workspace's root too, for a build that runs tools declared there. npm, Yarn and Bun always install them. */
    readonly includeWorkspaceRoot?: boolean;
    /** Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again. */
    readonly inputs?: ReadonlyArray<string>;
    /** Debian packages installed in the builder or runtime image. */
    readonly packages?: SystemPackages;
    /** Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable. */
    readonly secrets?: { readonly [key: string]: Expression | values.Entry<values.Encoding> };
};

/** A package folder of a Node project locked by pnpm, npm, Yarn or Bun. A process without an `entry` runs `npm start`. */
export interface Node extends values.Declared<"node"> {}

/**
 * A package folder of a Node project locked by pnpm, npm, Yarn or Bun. A process without an `entry` runs `npm start`.
 *
 * @param path Path of the project relative to the repository root.
 */
export function node(path: string, options?: NodeOptions): Node;
export function node(...stated: unknown[]): unknown {
    return build({"arguments":["path"],"builder":"node","kind":"Base","tag":"node"}, stated);
}

export type PythonOptions = {
    /** Custom build command run after installing dependencies. Replaces the default build command. */
    readonly build?: readonly [string, ...ReadonlyArray<string>];
    /** Cache directories relative to the repository root, preserved between builds. */
    readonly cache?: ReadonlyArray<string>;
    /** Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`. */
    readonly env?: { readonly [key: string]: Expression<values.Public> };
    /** Builder and runtime base images pinned by digest. The builder provides the project's tools. */
    readonly images?: BuildImages;
    /** Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again. */
    readonly inputs?: ReadonlyArray<string>;
    /** Debian packages installed in the builder or runtime image. */
    readonly packages?: SystemPackages;
    /** Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable. */
    readonly secrets?: { readonly [key: string]: Expression | values.Entry<values.Encoding> };
};

/** A Python project folder locked by uv, Poetry or pip. Each process states its `entry`. */
export interface Python extends values.Declared<"python"> {}

/**
 * A Python project folder locked by uv, Poetry or pip. Each process states its `entry`.
 *
 * @param path Path of the project relative to the repository root.
 */
export function python(path: string, options?: PythonOptions): Python;
export function python(...stated: unknown[]): unknown {
    return build({"arguments":["path"],"builder":"python","kind":"Base","tag":"python"}, stated);
}

export type DotnetOptions = {
    /** Custom build command run after installing dependencies. Replaces the default build command. */
    readonly build?: readonly [string, ...ReadonlyArray<string>];
    /** Cache directories relative to the repository root, preserved between builds. */
    readonly cache?: ReadonlyArray<string>;
    /** Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`. */
    readonly env?: { readonly [key: string]: Expression<values.Public> };
    /** Builder and runtime base images pinned by digest. The builder provides the project's tools. */
    readonly images?: BuildImages;
    /** Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again. */
    readonly inputs?: ReadonlyArray<string>;
    /** Debian packages installed in the builder or runtime image. */
    readonly packages?: SystemPackages;
    /** Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable. */
    readonly secrets?: { readonly [key: string]: Expression | values.Entry<values.Encoding> };
};

/** A .NET project file. A process without an `entry` runs the executable named after the file, unless `build` replaces the build. */
export interface Dotnet extends values.Declared<"dotnet"> {}

/**
 * A .NET project file. A process without an `entry` runs the executable named after the file, unless `build` replaces the build.
 *
 * @param path Path of the project relative to the repository root.
 */
export function dotnet(path: string, options?: DotnetOptions): Dotnet;
export function dotnet(...stated: unknown[]): unknown {
    return build({"arguments":["path"],"builder":"dotnet","kind":"Base","tag":"dotnet"}, stated);
}

export type RustOptions = {
    /** Cargo binary to build, and to run in a process without an `entry`. Omit to build every binary of the crate. */
    readonly bin?: string;
    /** Custom build command run after installing dependencies. Replaces the default build command. */
    readonly build?: readonly [string, ...ReadonlyArray<string>];
    /** Cache directories relative to the repository root, preserved between builds. */
    readonly cache?: ReadonlyArray<string>;
    /** Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`. */
    readonly env?: { readonly [key: string]: Expression<values.Public> };
    /** Builder and runtime base images pinned by digest. The builder provides the project's tools. */
    readonly images?: BuildImages;
    /** Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again. */
    readonly inputs?: ReadonlyArray<string>;
    /** Debian packages installed in the builder or runtime image. */
    readonly packages?: SystemPackages;
    /** Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable. */
    readonly secrets?: { readonly [key: string]: Expression | values.Entry<values.Encoding> };
};

/** A crate folder of a Cargo workspace. A process without an `entry` runs `bin`, unless `build` replaces the build. */
export interface Rust extends values.Declared<"rust"> {}

/**
 * A crate folder of a Cargo workspace. A process without an `entry` runs `bin`, unless `build` replaces the build.
 *
 * @param path Path of the project relative to the repository root.
 */
export function rust(path: string, options?: RustOptions): Rust;
export function rust(...stated: unknown[]): unknown {
    return build({"arguments":["path"],"builder":"rust","kind":"Base","tag":"rust"}, stated);
}

/** Upload an executable from a path relative to the project. It gets the name the daemon's command starts with. */
export interface BinaryFile extends values.Declared<"binary"> {}

/** Upload an executable from a path relative to the project. It gets the name the daemon's command starts with. */
export function binary(file: string): BinaryFile;
export function binary(...stated: unknown[]): unknown {
    return build({"arguments":["file"],"builder":"binary","kind":"Binary"}, stated);
}

export type SshOptions = {
    /** Hostname or IP address of the SSH server. */
    readonly host: string;
    /** SSH port. Defaults to 22. */
    readonly port?: number;
    /** SSH username. Defaults to `root`. */
    readonly user?: string;
};

/** Existing machine reached over SSH. */
export interface Ssh extends values.Declared<"ssh"> {}

/** Existing machine reached over SSH. */
export function ssh(options: SshOptions): Ssh;
export function ssh(...stated: unknown[]): unknown {
    return build({"builder":"ssh","kind":"Capacity","tag":"ssh"}, stated);
}

export type ClusterOptions = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Existing namespace for the objects of this environment. Omit to create one named after the backend and the environment. */
    readonly namespace?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
};

/** Kubernetes cluster that can run apps of this environment, with their tasks and volumes. Select it with a placement rule. */
export interface Cluster extends values.Declared<"cluster"> {}

/**
 * Kubernetes cluster that can run apps of this environment, with their tasks and volumes. Select it with a placement rule.
 *
 * @param name Unique cluster name within its environment. The document writes it as `cluster:<name>`.
 * @param distribution Cluster your team runs, or K3s that the engine installs on machines of this environment.
 */
export function cluster(name: string, distribution: ClusterDistribution, options?: ClusterOptions): Cluster;
export function cluster(...stated: unknown[]): unknown {
    return build({"arguments":["id","distribution"],"builder":"cluster","identity":["id","cluster"],"kind":"cluster"}, stated);
}

export type KubernetesOptions = {
    /** Context of the kubeconfig. Omit to use its current context. */
    readonly context?: string;
    /** Source ranges of connections that leave the cluster. Databases and firewalls outside it admit these ranges. With a range of a declared network, its programs reach the machines there at private addresses. */
    readonly egress?: ReadonlyArray<IpNet>;
};

/** Cluster your team runs. The engine changes its own objects there and leaves nodes, add-ons and other workloads alone. Supply its kubeconfig as `ZIRBANA_CLUSTER_<NAME>_KUBECONFIG`. */
export interface Kubernetes extends values.Declared<"kubernetes"> {}

/** Cluster your team runs. The engine changes its own objects there and leaves nodes, add-ons and other workloads alone. Supply its kubeconfig as `ZIRBANA_CLUSTER_<NAME>_KUBECONFIG`. */
export function kubernetes(options?: KubernetesOptions): Kubernetes;
export function kubernetes(...stated: unknown[]): unknown {
    return build({"builder":"kubernetes","kind":"ClusterDistribution","tag":"kubernetes"}, stated);
}

export type K3sOptions = {
    /** Machines that run workloads alone. */
    readonly agents?: ReadonlyArray<Machine>;
    /** IPv4 range of the pods, of which each member takes a `/24`. It overlaps no network that the members reach. A cluster keeps the range it started with. */
    readonly pods?: Ipv4Net;
    /** IPv4 range of the services. It overlaps no network that the members reach. A cluster keeps the range it started with. */
    readonly services?: Ipv4Net;
    /** Further options of K3s for every member, by their names in its configuration file, such as `kube-apiserver-arg`. K3s checks their values when a member starts, and only logs a warning for a name it does not know. The engine refuses the options it sets itself. By default, `disable` leaves out Traefik and the load balancer of K3s. */
    readonly settings?: { readonly [key: string]: K3sSetting };
};

/** K3s on machines of this environment. The engine installs its members, upgrades and replaces them one at a time and keeps the quorum of its control plane. */
export interface K3s extends values.Declared<"k3s"> {}

/**
 * K3s on machines of this environment. The engine installs its members, upgrades and replaces them one at a time and keeps the quorum of its control plane.
 *
 * @param version Release to run, such as `v1.37.4+k3s1`. Change it to upgrade, by one minor version at a time.
 * @param servers Machines of the control plane, each with a copy of the cluster's state. Three keep it available after losing one, five after losing two.
 */
export function k3s(version: string, servers: readonly [Machine, ...ReadonlyArray<Machine>], options?: K3sOptions): K3s;
export function k3s(...stated: unknown[]): unknown {
    return build({"arguments":["version","servers"],"builder":"k3s","kind":"ClusterDistribution","tag":"k3s"}, stated);
}

export type CollectionOptions = {
    /** Time between samples on each machine. */
    readonly every?: Duration;
    /** How long each collecting machine and the team's stores keep observations, and how many bytes of them. */
    readonly keep?: SignalRetention;
} & values.Undeclared;

/** Continuous collection on the machines of an environment. */
export interface Collection extends values.Declared<"collection"> {}

/**
 * Continuous collection on the machines of an environment.
 *
 * @param declarations What it holds, as the builders return it, and one object with its options.
 */
export function collection(...declarations: (ObservationStore | CollectionOptions)[]): Collection;
export function collection(...stated: unknown[]): unknown {
    return build({"builder":"collection","declarations":{"observationStore":["stores"]},"kind":"collection"}, stated);
}

export type ContainerOptions = {
    /** Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time. */
    readonly image: string;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Processes, containers and daemons that must be ready before this one starts. An app stands for its only process. */
    readonly after?: ReadonlyArray<ProgramReference>;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Command arguments replacing the image's default command. The image entry point still runs. */
    readonly command?: readonly [string, ...ReadonlyArray<string>];
    /** CPUs requested and limited for this container. Omit for no limit. */
    readonly cpus?: Cpus;
    /** Environment variables passed to the container. */
    readonly env?: { readonly [key: string]: Expression };
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Files for the container, by absolute path. State the contents alone, or beside an owner and a mode. */
    readonly files?: { readonly [key: string]: FileContent };
    /** Readiness and shutdown settings. */
    readonly keep?: Lifecycle;
    /** Refuse a routed replacement that would have to stop the running container before its successor is ready. */
    readonly keepRunning?: boolean;
    /** Container removal policy. Defaults to `stable`. */
    readonly lifetime?: Lifetime;
    /** Rotation policy for Docker's `json-file` logging driver. */
    readonly logs?: Logs;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** Memory requested and limited for this container. Omit for no limit. */
    readonly memory?: Size;
    /** Named volumes by absolute path in the container. */
    readonly mounts?: { readonly [key: string]: Volume };
    /** Listening port used by routes and readiness. */
    readonly port?: number;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Run continuously or create a fresh container on request. */
    readonly run?: "continuous" | "manual";
    /** Time an on-demand container may run before it is stopped. */
    readonly timeout?: Duration;
};

/** Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request. */
export interface Container extends values.Declared<"container"> {
    readonly host: values.Output<"text">;
    readonly port: values.Output<"port">;
    readonly publicUrl: values.Output<"text">;
    readonly url: values.Output<"text">;
}

/**
 * Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request.
 *
 * @param name Unique container name within its environment. The document writes it as `container:<name>`.
 */
export function container(name: string, options: ContainerOptions): Container;
export function container(...stated: unknown[]): unknown {
    return build({"arguments":["id"],"builder":"container","identity":["id","container"],"kind":"container","outputs":{"fields":{"host":"text","port":"port","publicUrl":"text","url":"text"},"segment":"container"}}, stated);
}

export type DaemonOptions = {
    /** Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there. */
    readonly command: readonly [string, ...ReadonlyArray<string>];
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest. */
    readonly after?: ReadonlyArray<ProgramReference>;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Executable source. Defaults to a program already installed on the host. */
    readonly binary?: Binary;
    /** Working directory. Defaults to the engine directory for the service's scope. */
    readonly cwd?: string;
    /** Process environment. The default `PATH` is used unless overridden here. */
    readonly env?: { readonly [key: string]: Expression };
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change. */
    readonly files?: { readonly [key: string]: FileContent };
    /** Startup, restart, readiness, liveness and shutdown settings. */
    readonly keep?: Supervision;
    /** Resource limits for the daemon. */
    readonly limits?: Limits;
    /** File limits for launchd on macOS. Omit on Linux, where the journal controls retention. */
    readonly logs?: Logs;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Run the command to completion on a calendar instead of running as a continuous service. */
    readonly schedule?: Schedule;
    /** Service manager scope. Defaults to the user scope locally and system scope in named environments. */
    readonly scope?: Scope;
    /** Time a scheduled command may run before it is stopped. */
    readonly timeout?: Duration;
    /** Username for a system service. Defaults to `root`. */
    readonly user?: string;
};

/** Native service managed by launchd on macOS or systemd on Linux. */
export interface Daemon extends values.Declared<"daemon"> {}

/**
 * Native service managed by launchd on macOS or systemd on Linux.
 *
 * @param name Unique daemon name within its environment. The document writes it as `daemon:<name>`.
 */
export function daemon(name: string, options: DaemonOptions): Daemon;
export function daemon(...stated: unknown[]): unknown {
    return build({"arguments":["id"],"builder":"daemon","identity":["id","daemon"],"kind":"daemon"}, stated);
}

export type DiskOptions = {
    /** Machine to attach the disk to. It also selects the provider account and location. */
    readonly on: Machine;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Credential variable prefix for a detached disk. Omit to use the account selected by `on`, which an attached disk always does. */
    readonly credential?: string;
    /** Keep the disk in the machine's location without attaching it. */
    readonly detached?: boolean;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Filesystem to mount at boot and grow on the attached Linux machine. A blank new disk gets this filesystem. An existing filesystem keeps its data and must have this type. */
    readonly filesystem?: DiskFilesystem;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    readonly placement?: DiskPlacement;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Capacity. Required for a new disk. A larger size grows the disk. */
    readonly size?: Size;
    readonly slot?: DiskSlot;
    /** Snapshot whose contents a new disk starts with. */
    readonly snapshot?: DiskSnapshot;
} & values.Undeclared;

/** Block storage that outlives its machine. */
export interface Disk extends values.Declared<"disk"> {}

/**
 * Block storage that outlives its machine.
 *
 * @param name Unique disk name within its environment. The document writes it as `disk:<name>`.
 * @param declarations What it holds, as the builders return it.
 */
export function disk(name: string, options: DiskOptions, ...declarations: DiskKind[]): Disk;
export function disk(...stated: unknown[]): unknown {
    return build({"arguments":["id"],"builder":"disk","declarations":{"diskKind":"kind"},"identity":["id","disk"],"kind":"disk"}, stated);
}

export type DiskKindOptions = {
    /** Provisioned IOPS, for a type that takes them. */
    readonly iops?: number;
    /** Provisioned throughput in MiB per second, or MB per second at Azure, for a type that takes it. */
    readonly throughput?: number;
};

/** Type and speed of a disk at AWS, Azure or Google Cloud. */
export interface DiskKind extends values.Declared<"diskKind"> {}

/**
 * Type and speed of a disk at AWS, Azure or Google Cloud.
 *
 * @param name Name of the type at the provider, such as `io2`, `Premium_LRS` or `pd-ssd`.
 */
export function diskKind(name: string, options?: DiskKindOptions): DiskKind;
export function diskKind(...stated: unknown[]): unknown {
    return build({"arguments":["name"],"builder":"diskKind","kind":"diskKind"}, stated);
}

export type DiskSnapshotOptions = {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Credential variable prefix for a snapshot that a machine locates. Omit to use the account selected by `source`. A snapshot of a disk is in the account of the disk. */
    readonly credential?: string;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
};

/** Point-in-time copy of a disk. */
export interface DiskSnapshot extends values.Declared<"diskSnapshot"> {}

/**
 * Point-in-time copy of a disk.
 *
 * @param name Unique snapshot name within its environment. The document writes it as `snapshot:<name>`.
 */
export function diskSnapshot(name: string, source: SnapshotSource, options?: DiskSnapshotOptions): DiskSnapshot;
export function diskSnapshot(...stated: unknown[]): unknown {
    return build({"arguments":["id","source"],"builder":"diskSnapshot","identity":["id","snapshot"],"kind":"diskSnapshot"}, stated);
}

/** Machine that receives requests at addresses other than its own, as behind address translation or a load balancer. */
export interface Entrance extends values.Declared<"entrance"> {}

/**
 * Machine that receives requests at addresses other than its own, as behind address translation or a load balancer.
 *
 * @param addresses Stable IPv4 and IPv6 addresses that DNS records lead to, in place of the public addresses of the machine.
 */
export function entrance(machine: Machine, addresses: readonly [string, ...ReadonlyArray<string>]): Entrance;
export function entrance(...stated: unknown[]): unknown {
    return build({"arguments":["machine","addresses"],"builder":"entrance","kind":"entrance"}, stated);
}

export type EnvironmentOptions = {
    /** Apps to run in this environment. Omit to run every app in the backend. An empty list runs none, beside the containers and daemons. */
    readonly apps?: ReadonlyArray<App>;
    /** BigQuery table that receives the Cloud Billing export of each Google Cloud project, by project ID. `cost` reads the charges of the project there. */
    readonly billingExports?: { readonly [key: string]: string };
    /** Builders and shared steps of this environment. What it leaves out comes from the backend's `builds`. */
    readonly builds?: Builds;
    /** Hosted service overrides by resource category. Categories omitted here inherit the backend defaults. */
    readonly hosted?: ReadonlyArray<HostedService>;
    /** Label added to route subdomains so environments can share a DNS zone. */
    readonly label?: string;
    /** Recurring window for security and Docker updates and the reboots they require. */
    readonly maintenance?: Maintenance;
    /** Encrypted network that the machines of this environment join. Defaults to the backend's `mesh`. */
    readonly mesh?: Mesh;
    /** SSH source CIDRs for host and provider firewalls. A network with its own operators uses those instead. */
    readonly operators?: ReadonlyArray<IpNet>;
    /** Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default. */
    readonly postgres?: { readonly [key: string]: SettingValue };
    /** What controllers do when a machine is lost. State `manual` to leave each act to a person. */
    readonly recovery?: Recovery;
    /** Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`. */
    readonly registry?: ImageRepository;
    /** Secret source overrides for this environment, inheriting other scopes from the backend. */
    readonly secrets?: SecretSources;
    /** Overrides for default self-hosted service implementations. */
    readonly selfHosted?: ReadonlyArray<SelfHostedService>;
    /** Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it. */
    readonly zone?: Zone;
} & values.Undeclared;

/** Deployment environment with its own machines, services, application settings, and routes. */
export interface Environment extends values.Declared<"environment"> {}

/**
 * Deployment environment with its own machines, services, application settings, and routes.
 *
 * @param name Unique environment name within the backend other than `local`. The document writes it as `environment:<name>`.
 * @param declarations What it holds, as the builders return it, and one object with its options.
 */
export function environment(name: string, ...declarations: (
    | ReservedAddress
    | Alert
    | Backups
    | Cluster
    | Collection
    | Container
    | Daemon
    | Disk
    | Grant
    | MachineImage
    | Ingress
    | Instance
    | MachinePool
    | Machine
    | Monitoring
    | Vpc
    | Objective
    | Override
    | Place
    | Scrape
    | AlertReceiver
    | RetireMachine
    | Route
    | SharedFilesystem
    | DiskSnapshot
    | Telemetry
    | Volume
    | EnvironmentOptions
)[]): Environment;
export function environment(...stated: unknown[]): unknown {
    return build({"arguments":["id"],"builder":"environment","declarations":{"alert":["alerts"],"alertReceiver":["receivers"],"backups":"backup","cluster":["clusters"],"collection":"collection","container":["containers"],"daemon":["daemons"],"disk":["disks"],"diskSnapshot":["snapshots"],"grant":["grants"],"ingress":"ingress","instance":["instances"],"machine":["machines"],"machineImage":["images"],"machinePool":["machinePools"],"monitoring":"monitoring","objective":["objectives"],"override":["overrides"],"place":["place"],"reservedAddress":["addresses"],"retireMachine":["retireMachines"],"route":["routes"],"scrape":["prometheus"],"sharedFilesystem":["sharedFilesystems"],"telemetry":"telemetry","volume":["volumes"],"vpc":["networks"]},"identity":["id","environment"],"kind":"environment"}, stated);
}

/** Encoding of each field, for any object and for each kind that `from` can name. */
export interface FieldEncodings {
    readonly any: {
        readonly host: "text";
        readonly port: "port";
        readonly user: "text";
        readonly password: "secret";
        readonly database: "text";
        readonly url: "secret" | "text";
        readonly poolUrl: "secret";
        readonly endpoint: "text";
        readonly region: "text";
        readonly bucket: "text";
        readonly accessKeyId: "text";
        readonly secretAccessKey: "secret";
        readonly forcePathStyle: "flag";
        readonly requestChecksumCalculation: "text";
        readonly prefix: "text";
        readonly store: "text";
        readonly name: "text";
        readonly app: "text";
        readonly readUrl: "secret";
        readonly tls: "flag";
        readonly authority: "text";
        readonly issuer: "text";
        readonly discoveryUrl: "text";
        readonly jwksUrl: "text";
        readonly audience: "text";
        readonly clientId: "text";
        readonly clientSecret: "secret";
        readonly callback: "text";
        readonly scopes: "text";
        readonly publicUrl: "text";
        readonly value: values.Encoding;
    };
    readonly kinds: {
        readonly bucket: {
            readonly accessKeyId: "text";
            readonly authority: "text";
            readonly bucket: "text";
            readonly endpoint: "text";
            readonly forcePathStyle: "flag";
            readonly region: "text";
            readonly requestChecksumCalculation: "text";
            readonly secretAccessKey: "secret";
            readonly tls: "flag";
        };
        readonly cache: {
            readonly authority: "text";
            readonly host: "text";
            readonly password: "secret";
            readonly port: "port";
            readonly prefix: "text";
            readonly tls: "flag";
            readonly url: "secret";
            readonly user: "text";
        };
        readonly container: {
            readonly host: "text";
            readonly port: "port";
            readonly publicUrl: "text";
            readonly url: "text";
        };
        readonly database: {
            readonly authority: "text";
            readonly database: "text";
            readonly host: "text";
            readonly password: "secret";
            readonly poolUrl: "secret";
            readonly port: "port";
            readonly readUrl: "secret";
            readonly tls: "flag";
            readonly url: "secret";
            readonly user: "text";
        };
        readonly identity: {
            readonly audience: "text";
            readonly callback: "text";
            readonly clientId: "text";
            readonly clientSecret: "secret";
            readonly discoveryUrl: "text";
            readonly issuer: "text";
            readonly jwksUrl: "text";
            readonly scopes: "text";
            readonly tls: "flag";
        };
        readonly kv: {
            readonly authority: "text";
            readonly host: "text";
            readonly password: "secret";
            readonly port: "port";
            readonly prefix: "text";
            readonly tls: "flag";
            readonly url: "secret";
            readonly user: "text";
        };
        readonly machine: {
            readonly host: "text";
        };
        readonly process: {
            readonly host: "text";
            readonly port: "port";
            readonly publicUrl: "text";
            readonly url: "text";
        };
        readonly queue: {
            readonly name: "text";
            readonly poolUrl: "secret";
            readonly store: "text";
            readonly tls: "flag";
            readonly url: "secret";
        };
        readonly route: {
            readonly host: "text";
            readonly url: "text";
        };
        readonly stream: {
            readonly app: "text";
            readonly name: "text";
            readonly poolUrl: "secret";
            readonly store: "text";
            readonly tls: "flag";
            readonly url: "secret";
        };
    };
}

/**
 * Field of a declared object, resolved for the program that reads it.
 *
 * @param from Object that supplies the value, such as `app:shop/database:db`, `app:shop/process:web` or `machine:web`.
 * @param field Field of that object, such as `poolUrl`.
 */
export function output<const From extends Producer, const Field extends keyof values.EncodingsAt<FieldEncodings, From>>(from: From, field: Field): values.Output<Extract<values.EncodingsAt<FieldEncodings, From>[Field], values.Encoding>>;
export function output(...stated: unknown[]): unknown {
    return build({"arguments":["from","field"],"builder":"output","isValue":true,"kind":"Expression","tag":"output"}, stated);
}

/**
 * Entry of the application secret source.
 *
 * @param name Name of the entry. Omit it in an app setting to read the variable scoped to the app and its key, or in a build secret to read the entry with the name of that secret.
 */
export function secret(name: string): values.Output<"secret">;
/** Entry of the application secret source. */
export function secret(): values.Entry<"secret">;
export function secret(...stated: unknown[]): unknown {
    return build({"builder":"secret","isValue":true,"kind":"Expression","leading":"name","tag":"secret"}, stated);
}

/**
 * Value with another one of the same type on the development computer.
 *
 * @param value Value in named environments.
 * @param local Value on the development computer.
 */
export function localValue<const Value extends Expression | values.Entry<values.Encoding>, const Local extends Expression<values.Compatible<values.EncodingOf<Value>>> | values.Entry<values.Compatible<values.EncodingOf<Value>>>>(value: Value, local: Local): values.Derived<Value | Local>;
export function localValue(...stated: unknown[]): unknown {
    return build({"arguments":["value","local"],"builder":"localValue","isValue":true,"kind":"Expression","tag":"localValue"}, stated);
}

/**
 * Structured data as JSON text, each value with its type. Readers of YAML take it too.
 *
 * @param value Data to write.
 */
export function json(value: Tree<values.Public>): values.Output<"text">;
/**
 * Structured data as JSON text, each value with its type. Readers of YAML take it too.
 *
 * @param value Data to write.
 */
export function json(value: Tree): values.Output<"secret">;
export function json(...stated: unknown[]): unknown {
    return build({"arguments":["value"],"builder":"json","converted":{"value":"tree"},"isValue":true,"kind":"Expression","tag":"json"}, stated);
}

/**
 * Structured data as a TOML document, each value with its type.
 *
 * @param value Object to write. TOML has no `null`.
 */
export function toml(value: Tree<values.Public>): values.Output<"text">;
/**
 * Structured data as a TOML document, each value with its type.
 *
 * @param value Object to write. TOML has no `null`.
 */
export function toml(value: Tree): values.Output<"secret">;
export function toml(...stated: unknown[]): unknown {
    return build({"arguments":["value"],"builder":"toml","converted":{"value":"tree"},"isValue":true,"kind":"Expression","tag":"toml"}, stated);
}

/**
 * Bytes that Base64 text stands for, such as a keystore from a secret store.
 *
 * @param value Base64 text. It can have line breaks and leave out its padding.
 */
export function base64<const Value extends Expression | values.Entry<values.Encoding>>(value: Value): values.Derived<Value>;
export function base64(...stated: unknown[]): unknown {
    return build({"arguments":["value"],"builder":"base64","isValue":true,"kind":"Expression","tag":"base64"}, stated);
}

/** Disk whose files the engine serves over NFS from the machine it is attached to. */
export interface Nfs extends values.Declared<"nfs"> {}

/**
 * Disk whose files the engine serves over NFS from the machine it is attached to.
 *
 * @param disk Disk that holds the files. It needs a `filesystem`.
 */
export function nfs(disk: Disk): Nfs;
export function nfs(...stated: unknown[]): unknown {
    return build({"arguments":["disk"],"builder":"nfs","kind":"FilesystemSource","tag":"nfs"}, stated);
}

/** Directory that an NFS server outside this environment exports. */
export interface NfsExport extends values.Declared<"nfsExport"> {}

/** Directory that an NFS server outside this environment exports. */
export function nfsExport(location: ExportLocation): NfsExport;
export function nfsExport(...stated: unknown[]): unknown {
    return build({"arguments":["location"],"builder":"nfsExport","kind":"FilesystemSource","tag":"nfsExport"}, stated);
}

export type GatewayOptions = {
    /** Namespace of the gateway. Defaults to the one with the objects of this environment. */
    readonly namespace?: string;
};

/** Gateway of a Kubernetes cluster that answers public routes, as the Gateway API declares it. Your team runs it with its addresses, certificates and trusted proxies. DNS records lead to the addresses it reports. */
export interface Gateway extends values.Declared<"gateway"> {}

/**
 * Gateway of a Kubernetes cluster that answers public routes, as the Gateway API declares it. Your team runs it with its addresses, certificates and trusted proxies. DNS records lead to the addresses it reports.
 *
 * @param name Name of the `Gateway` object.
 * @param listener Listener of the gateway that takes the routes.
 */
export function gateway(cluster: Cluster, name: string, listener: string, options?: GatewayOptions): Gateway;
export function gateway(...stated: unknown[]): unknown {
    return build({"arguments":["cluster","name","listener"],"builder":"gateway","kind":"gateway"}, stated);
}

export type GrantOptions = {
    /** Environments that can use it, as `<backend>/<environment>`. */
    readonly to: readonly [EnvironmentAddress, ...ReadonlyArray<EnvironmentAddress>];
    /** What they can do with the data. Defaults to `read`. */
    readonly access?: Access;
    /** Fields they can read. Omit to grant the whole connection, which a request of another backend needs. A process or container gives its `publicUrl`, a machine its `host`. */
    readonly fields?: ReadonlyArray<Property>;
};

/** Object of this environment that environments of other backends can use. Each gets a login of its own. */
export interface Grant extends values.Declared<"grant"> {}

/**
 * Object of this environment that environments of other backends can use. Each gets a login of its own.
 *
 * @param from Database, cache, key-value store or bucket of an app, a shared bucket, or a process, container or machine.
 */
export function grant(from: Postgres | Bucket | Cache | Kv | Stream | Queue | Receive | Identity | App | ProcessHandle | Container | Machine, options: GrantOptions): Grant;
export function grant(...stated: unknown[]): unknown {
    return build({"arguments":["from"],"builder":"grant","converted":{"from":"sole"},"kind":"grant"}, stated);
}

export type ProbeOptions = {
    /** Machine that runs this probe. Defaults to the machine that probes routes. */
    readonly on?: Machine;
    /** Maximum time to wait for an answer. Defaults to the check interval. */
    readonly timeout?: Duration;
};

/** Checks of an endpoint, one in each interval. Any failure in an interval counts once. */
export interface Probe extends values.Declared<"probe"> {}

/**
 * Checks of an endpoint, one in each interval. Any failure in an interval counts once.
 *
 * @param endpoint An HTTP, HTTPS, TCP, or TLS endpoint, or one of the gRPC health protocol such as `grpcs://api.example.com/shop.Orders`. TCP endpoints include the port.
 */
export function probe(endpoint: string, every: Duration, options?: ProbeOptions): Probe;
export function probe(...stated: unknown[]): unknown {
    return build({"arguments":["endpoint","every"],"builder":"probe","kind":"Indicator","tag":"probe"}, stated);
}

export type RequestsOptions = {
    /** Time within which an answer is good, such as `300ms`. Omit to count failures alone. */
    readonly within?: Duration;
};

/** Requests that visitors send to a process or container over its routes, counted by the proxy. An answer with status 500 or above is bad. */
export interface Requests extends values.Declared<"requests"> {}

/** Requests that visitors send to a process or container over its routes, counted by the proxy. An answer with status 500 or above is bad. */
export function requests(to: App | ProcessHandle | Container, options?: RequestsOptions): Requests;
export function requests(...stated: unknown[]): unknown {
    return build({"arguments":["to"],"builder":"requests","converted":{"to":"sole"},"kind":"Indicator","tag":"requests"}, stated);
}

export type IngressOptions = {
    /** Address ranges of proxies and load balancers in front of the entrances. Apps get the address and scheme of a visitor from what these forward. The same headers from anybody else are dropped. Omit when visitors connect directly. */
    readonly trustedProxies?: ReadonlyArray<IpNet>;
    /** Time to live for managed DNS records, in seconds. Amazon Route 53, Cloud DNS, Azure DNS and DigitalOcean need one. */
    readonly ttl?: number;
} & values.Undeclared;

/** Entrances that receive the requests for every route, and what holds for all of them. */
export interface Ingress extends values.Declared<"ingress"> {}

/**
 * Entrances that receive the requests for every route, and what holds for all of them.
 *
 * @param entrances Machines that answer the requests, each with all routes and certificates, and gateways of Kubernetes clusters. DNS records lead to every one of them. Several keep the routes up when one is lost. State a machine with `addresses` where others than its own lead to it.
 * @param declarations What it holds, as the builders return it, and one object with its options.
 */
export function ingress(entrances: Machine | Entrance | Gateway | ReadonlyArray<Machine | Entrance | Gateway>, ...declarations: (Acme | IngressOptions)[]): Ingress;
export function ingress(...stated: unknown[]): unknown {
    return build({"arguments":["entrances"],"builder":"ingress","declarations":{"acme":"certificates"},"kind":"ingress"}, stated);
}

export type InstanceOptions = {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** CPUs requested and limited for the self-hosted server. Omit for no limit. */
    readonly cpus?: Cpus;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Hosted service that runs this instance. Omit to use the hosted service of the environment or backend for the category, or a machine. */
    readonly hosted?: HostedService;
    /** Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider. */
    readonly major?: number;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** Memory requested and limited for the self-hosted server. Omit for its default allocation. */
    readonly memory?: Size;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. A PostgreSQL instance takes a named queue whose receiving app has no database. */
    readonly serves?: readonly [App | Queue, ...ReadonlyArray<App | Queue>];
    /** Startup settings of the selected self-hosted engine. PostgreSQL settings replace environment values of the same name. */
    readonly settings?: { readonly [key: string]: SettingValue };
    /** More PostgreSQL servers that repeat every change of this one. One of them can take its place when it is lost, and they answer the reads of apps that state `maxStaleness`. Each keeps its data on a machine of its own, so leave out `hosted` and `volume`. A development computer runs one server without them. Omit to run one server. */
    readonly standbys?: Standbys;
    /** Named volume for the self-hosted server's data directory. */
    readonly volume?: Volume;
};

/** Named service instance. Assign resources to it with `serves` and select its machine with a placement rule. */
export interface Instance extends values.Declared<"instance"> {}

/**
 * Named service instance. Assign resources to it with `serves` and select its machine with a placement rule.
 *
 * @param service Resource category this instance serves, such as `postgres` or `bucket`.
 * @param name Unique instance name within its environment. The document writes it as `instance:<name>`.
 */
export function instance(service: ResourceKind, name: string, options?: InstanceOptions): Instance;
export function instance(...stated: unknown[]): unknown {
    return build({"arguments":["service","id"],"builder":"instance","identity":["id","instance"],"kind":"instance"}, stated);
}

export type ExpiringOptions = {
    /** Start the time again at each new connection from outside the container's network. By default the time runs out regardless of use. */
    readonly renew?: boolean;
};

/** Remove once the time has passed. */
export interface Expiring extends values.Declared<"expiring"> {}

/**
 * Remove once the time has passed.
 *
 * @param time Lifetime before automatic removal.
 */
export function expiring(time: Duration, options?: ExpiringOptions): Expiring;
export function expiring(...stated: unknown[]): unknown {
    return build({"arguments":["time"],"builder":"expiring","kind":"Lifetime","tag":"expiring"}, stated);
}

export type LocalOptions = {
    /** Docker startup and macOS Linux guest settings. */
    readonly docker?: Docker;
    /** Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default. */
    readonly postgres?: { readonly [key: string]: SettingValue };
    /** Source of application values on this computer. Omit to inherit the backend's application source. */
    readonly secrets?: SecretSource;
    /** Overrides for default self-hosted service implementations on the development computer. */
    readonly selfHosted?: ReadonlyArray<SelfHostedService>;
} & values.Undeclared;

/** Development configuration for the computer running the engine. */
export interface Local extends values.Declared<"local"> {}

/**
 * Development configuration for the computer running the engine.
 *
 * @param declarations What it holds, as the builders return it, and one object with its options.
 */
export function local(...declarations: (
    | Container
    | Daemon
    | Instance
    | Override
    | Volume
    | LocalOptions
)[]): Local;
export function local(...stated: unknown[]): unknown {
    return build({"builder":"local","declarations":{"container":["containers"],"daemon":["daemons"],"instance":["instances"],"override":["overrides"],"volume":["volumes"]},"kind":"local"}, stated);
}

export type MachineOptions = {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Boot disk for a new AWS, Azure, Google Cloud or Incus machine. */
    readonly boot?: BootDisk;
    /** SSH login, authentication, host verification, routing, and connection settings. */
    readonly connection?: MachineConnection;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Place that fails as a whole, such as a building or a rack. Copies and standbys are spread over machines whose sites differ. Defaults to the zone or region that the supplier names. Over SSH it is unknown until you state it. */
    readonly site?: string;
    readonly upkeep?: Upkeep;
};

/** Machine available for deployment in an environment. */
export interface Machine extends values.Declared<"machine"> {
    readonly host: values.Output<"text">;
}

/**
 * Machine available for deployment in an environment.
 *
 * @param name Unique machine name within the backend. The document writes it as `machine:<name>`.
 * @param capacity Server at a provider, or an existing machine reached over SSH.
 */
export function machine(name: string, capacity: Capacity, options?: MachineOptions): Machine;
export function machine(...stated: unknown[]): unknown {
    return build({"arguments":["id","capacity"],"builder":"machine","identity":["id","machine"],"kind":"machine","outputs":{"fields":{"host":"text"},"segment":"machine"}}, stated);
}

export type MachineImageOptions = {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
};

/** Machine image captured from a boot disk. */
export interface MachineImage extends values.Declared<"machineImage"> {}

/**
 * Machine image captured from a boot disk.
 *
 * @param name Unique image name within its environment. The document writes it as `image:<name>`.
 * @param machine Stopped machine whose boot disk becomes the image. For an image that already exists, any machine in its account and location.
 */
export function machineImage(name: string, machine: Machine, options?: MachineImageOptions): MachineImage;
export function machineImage(...stated: unknown[]): unknown {
    return build({"arguments":["id","machine"],"builder":"machineImage","identity":["id","image"],"kind":"machineImage"}, stated);
}

export type MachinePoolOptions = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Boot disk of each member at AWS, Azure, Google Cloud or Incus. */
    readonly boot?: BootDisk;
    /** SSH login, authentication, host verification, routing, and connection settings of each member. */
    readonly connection?: MachineConnection;
    /** Members to keep while the work fits without them. Defaults to none. */
    readonly min?: number;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Place that fails as a whole and holds every member, such as a building. Defaults to the zone or region that the supplier names for each. */
    readonly site?: string;
    /** Most that all members may cost together. The engine then orders no member without a known price in this currency. Omit to limit their number alone. */
    readonly spend?: Rate;
    /** Time for which the work has to fit without a member before it leaves. Defaults to 10 minutes. */
    readonly stabilization?: Duration;
    readonly upkeep?: Upkeep;
};

/** Machines that the engine orders while the others lack room, and retires once the work fits without them. Members are named after the pool, such as `machine:burst-1`. */
export interface MachinePool extends values.Declared<"machinePool"> {}

/**
 * Machines that the engine orders while the others lack room, and retires once the work fits without them. Members are named after the pool, such as `machine:burst-1`.
 *
 * @param name Unique machine-pool name within the backend. The document writes it as `machine-pool:<name>`.
 * @param capacity Server that each member is, with its `launch` or `order`.
 * @param max Most members at one time.
 */
export function machinePool(name: string, capacity: Capacity, max: number, options?: MachinePoolOptions): MachinePool;
export function machinePool(...stated: unknown[]): unknown {
    return build({"arguments":["id","capacity","max"],"builder":"machinePool","identity":["id","machine-pool"],"kind":"machinePool"}, stated);
}

export type MonitoringOptions = {
    /** Default rules to disable. A metric alert can also replace a default rule by name. */
    readonly disabled?: ReadonlyArray<DefaultAlert>;
    /** Ping an external uptime receiver after a successful evaluation. */
    readonly heartbeat?: Heartbeat;
    /** Time to keep recovered alerts and their evidence. Omit for 90 days. */
    readonly keep?: Duration;
    /** Machine that probes routes and objectives from outside their entrances. Omit to use the first shared store that is no entrance and answers, or the first other machine in name order. */
    readonly probeFrom?: Machine;
    /** Restore scheduled copies into disposable instances, and with `continuous` replay each PostgreSQL server to its newest instant beside it. Reports stale rehearsals. */
    readonly rehearsals?: Rehearsals;
};

/** Unattended alert policy and placement. */
export interface Monitoring extends values.Declared<"monitoring"> {}

/** Unattended alert policy and placement. */
export function monitoring(options?: MonitoringOptions): Monitoring;
export function monitoring(...stated: unknown[]): unknown {
    return build({"builder":"monitoring","kind":"monitoring"}, stated);
}

export type NatOptions = {
    /** Allocated, unassigned public IPv4 addresses of the provider account. DigitalOcean takes one, Azure up to 16. Omit to let the provider choose. */
    readonly addresses?: ReadonlyArray<string>;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Size of a DigitalOcean gateway, required for a new one. The other providers sell no sizes. */
    readonly size?: number;
    /** Range of another subnet that holds the AWS gateway and has its own way to the internet. State it for a subnet in a constrained Availability Zone, where AWS supports no gateway. */
    readonly uplink?: IpNet;
};

/** Gateway through which machines without a public address reach the internet. */
export interface Nat extends values.Declared<"nat"> {}

/** Gateway through which machines without a public address reach the internet. */
export function nat(options?: NatOptions): Nat;
export function nat(...stated: unknown[]): unknown {
    return build({"builder":"nat","kind":"nat"}, stated);
}

export type ObjectiveOptions = { readonly alerts?: ReadonlyArray<BurnRate> };

/** Share of answers that has to be good, with error budget thresholds. */
export interface Objective extends values.Declared<"objective"> {}

/**
 * Share of answers that has to be good, with error budget thresholds.
 *
 * @param of Answers it counts: those of a probe, or those to the requests of visitors.
 * @param target Expected fraction of good answers over the window, such as 0.999.
 */
export function objective(name: string, of: Indicator, target: number, window: Duration, options?: ObjectiveOptions): Objective;
export function objective(...stated: unknown[]): unknown {
    return build({"arguments":["name","of","target","window"],"builder":"objective","kind":"objective"}, stated);
}

/** An OTLP receiver and observation history that the team can query. */
export interface ObservationStore extends values.Declared<"observationStore"> {}

/**
 * An OTLP receiver and observation history that the team can query.
 *
 * @param on Machine that serves the shared observation history.
 * @param listen IP address and port the receiver listens on, such as `10.20.0.4:4318` or `[::]:4318`.
 * @param endpoint Receiver base URL reachable from the collecting machines, app containers and team clients.
 */
export function observationStore(on: Machine, listen: string, endpoint: string): ObservationStore;
export function observationStore(...stated: unknown[]): unknown {
    return build({"arguments":["on","listen","endpoint"],"builder":"observationStore","kind":"observationStore"}, stated);
}

export type OtlpOptions = {
    /** Transport for this signal. Inherits the collector protocol when omitted. */
    readonly protocol?: OtlpProtocol;
};

/** OTLP endpoint that receives one signal in place of the collector. */
export interface Otlp extends values.Declared<"otlp"> {}

/**
 * OTLP endpoint that receives one signal in place of the collector.
 *
 * @param endpoint Exact endpoint for this signal, including its complete path for OTLP over HTTP.
 */
export function otlp(endpoint: string, options?: OtlpOptions): Otlp;
export function otlp(...stated: unknown[]): unknown {
    return build({"arguments":["endpoint"],"builder":"otlp","kind":"otlp"}, stated);
}

export type OverrideOptions<Given extends App = App> = {
    /** Objects this backend does not create, by the app's resource key: one on the server that serves the app, one another environment grants, or an endpoint elsewhere. */
    readonly resources?: { readonly [Key in keyof values.RowsOf<Given, "resources">]?: Binding | values.Substitute<{
        readonly postgres: granted.Database;
        readonly bucket: granted.Bucket;
        readonly cache: granted.Cache;
        readonly kv: granted.Kv;
    }, values.RowsOf<Given, "resources">[Key]> };
    /** How a new release takes over from the one that runs. By default all its copies start, get every visitor once they are ready, and the former ones stop. */
    readonly rollout?: Rollout;
    /** Values that replace those of the app's settings under the same keys, each of the same type. */
    readonly settings?: { readonly [Key in keyof values.RowsOf<Given, "settings">]?: Expression<values.EncodingOf<values.RowsOf<Given, "settings">[Key]>> | values.Entry<values.EncodingOf<values.RowsOf<Given, "settings">[Key]>> };
};

/** What differs for one app where it runs. */
export interface Override extends values.Declared<"override"> {}

/**
 * What differs for one app where it runs.
 *
 * @param app App receiving the overrides.
 */
export function override<Given extends App = App>(app: Given, options?: OverrideOptions<Given>): Override;
export function override(...stated: unknown[]): unknown {
    return build({"arguments":["app"],"builder":"override","converted":{"resources":{"linked":"granted"}},"kind":"override"}, stated);
}

export type PlaceOptions = {
    /** CPUs requested and limited per replica of a process here. Omit to use what the process states for every environment. */
    readonly cpus?: Cpus;
    /** GPUs required per replica of a process here. Omit to use what the process states for every environment. */
    readonly gpus?: number;
    /** Memory requested and limited per replica of a process here. Omit to use what the process states for every environment. */
    readonly memory?: Size;
    /** Eligible machines and machine pools, or one cluster for a process or a volume. Omit to use every machine in the environment that is reserved for nothing else, and its machine pools for a continuous process that keeps no data on a machine. An instance with `hosted` takes no machine. One with `standbys` takes one more than their `count`. */
    readonly on?: MachineReference | Cluster | ReadonlyArray<MachineReference | Cluster>;
    /** Copies of a continuous process, as a count or as a range that follows its use. Defaults to 1. Other workloads support one copy, and a PostgreSQL instance has `standbys`. Hosted services manage their own replicas. */
    readonly replicas?: Replicas;
    /** Existing Kubernetes service in the namespace that leads to this process from now on. The engine changes nothing of it but the pods it selects, and gives it back once the process or this field leaves. */
    readonly service?: string;
};

/** Placement rule for a workload or service instance, including where it can run, its replica count and process size. */
export interface Place extends values.Declared<"place"> {}

/**
 * Placement rule for a workload or service instance, including where it can run, its replica count and process size.
 *
 * @param workload App, process, container, daemon, volume, named instance, or resource category to place. The `on` of an app holds for each of its processes, tasks included, whose own rule states none. Its other fields count and size its only process. A volume without a rule goes where the rules of the programs that mount it agree.
 */
export function place(workload: ResourceKind | App | ProcessHandle | Container | Daemon | Instance | Volume, options?: PlaceOptions): Place;
export function place(...stated: unknown[]): unknown {
    return build({"arguments":["workload"],"builder":"place","kind":"place"}, stated);
}

export type AutoscaleOptions = {
    /** Time for which fewer copies have to suffice before any stops. Defaults to 5 minutes. More copies start at once. */
    readonly stabilization?: Duration;
};

/** Range of copies whose count follows the use of a program. */
export interface Autoscale extends values.Declared<"autoscale"> {}

/**
 * Range of copies whose count follows the use of a program.
 *
 * @param min Fewest copies. With `0`, the program has no copy until a job waits for it, which takes a `queueAge` target.
 * @param max Most copies.
 * @param targets Use that the copies should have on average. The target that takes the most copies decides their count.
 */
export function autoscale(min: number, max: number, targets: readonly [ScalingTarget, ...ReadonlyArray<ScalingTarget>], options?: AutoscaleOptions): Autoscale;
export function autoscale(...stated: unknown[]): unknown {
    return build({"arguments":["min","max","targets"],"builder":"autoscale","kind":"Replicas","tag":"autoscale"}, stated);
}

export type PostgresOptions = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** How to make a sanitized copy of this database. State `{}` to copy it unchanged. Omit to keep its rows where they are, so a copy starts with the schema and seeds. */
    readonly copies?: PostgresCopies;
    /** PostgreSQL extensions to install. List each extension once, by its name or with one version. */
    readonly extensions?: ReadonlyArray<Extension>;
    /** Limits for this database's use of its PostgreSQL server. */
    readonly limits?: PostgresLimits;
    /** How old the data may be that `readUrl` returns, such as `10s`. Standbys at most this far behind the writer then answer, and the writer where there is none. A read can miss a commit from just before it. Omit to read from the writer. */
    readonly maxStaleness?: Duration;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Folder of named SQL statements relative to the app. Generation describes them in an isolated PostgreSQL database and writes a typed function for each. */
    readonly queries?: string;
    /** Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration. */
    readonly settings?: { readonly [key: string]: SettingValue };
    /** Desired schema, specified by a SQL folder path or a schema configuration with renames, allowed changes and partitions. */
    readonly structure?: Structure | string;
};

/** A PostgreSQL database. */
export interface Postgres extends values.Declared<"postgres"> {
    readonly authority: values.Output<"text">;
    readonly database: values.Output<"text">;
    readonly host: values.Output<"text">;
    readonly password: values.Output<"secret">;
    readonly poolUrl: values.Output<"secret">;
    readonly port: values.Output<"port">;
    readonly readUrl: values.Output<"secret">;
    readonly tls: values.Output<"flag">;
    readonly url: values.Output<"secret">;
    readonly user: values.Output<"text">;
}

/** A PostgreSQL database. */
export function postgres(options?: PostgresOptions): Postgres;
export function postgres(...stated: unknown[]): unknown {
    return build({"builder":"postgres","kind":"Request","outputs":{"fields":{"authority":"text","database":"text","host":"text","password":"secret","poolUrl":"secret","port":"port","readUrl":"secret","tls":"flag","url":"secret","user":"text"},"segment":"database"},"tag":"postgres"}, stated);
}

export type BucketOptions = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** What a sanitized copy of these objects leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty. */
    readonly copies?: Copies;
    /** Expire objects after this many whole days. Omit to keep objects until deleted. */
    readonly expire?: Days;
    /** Keep app credentials from deleting or replacing stored objects. Each stays held until `expire`, for 36,500 days at most, even after `lock` is turned off. Defaults to `false`. */
    readonly lock?: boolean;
    /** Web origins, such as `https://shop.example.com`, whose pages can read and write objects with a signed URL. Omit to answer no page. */
    readonly origins?: ReadonlyArray<string>;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Allow object reads without credentials to everybody who reaches the store. On a machine that is its private addresses alone. Defaults to `false`. */
    readonly public?: boolean;
};

/** Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app. */
export interface Bucket<Named extends boolean = boolean> extends values.Declared<"bucket", Named> {
    readonly accessKeyId: values.Output<"text">;
    readonly authority: values.Output<"text">;
    readonly bucket: values.Output<"text">;
    readonly endpoint: values.Output<"text">;
    readonly forcePathStyle: values.Output<"flag">;
    readonly region: values.Output<"text">;
    readonly requestChecksumCalculation: values.Output<"text">;
    readonly secretAccessKey: values.Output<"secret">;
    readonly tls: values.Output<"flag">;
}

/**
 * Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app.
 *
 * @param name Shared bucket name. Omit to create a bucket private to the app.
 */
export function bucket(name: string, options?: BucketOptions): Bucket<true>;
/** Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app. */
export function bucket(options?: BucketOptions): Bucket<false>;
export function bucket(...stated: unknown[]): unknown {
    return build({"builder":"bucket","kind":"Request","leading":"name","outputs":{"fields":{"accessKeyId":"text","authority":"text","bucket":"text","endpoint":"text","forcePathStyle":"flag","region":"text","requestChecksumCalculation":"text","secretAccessKey":"secret","tls":"flag"},"segment":"bucket"},"shared":["name","bucket"],"tag":"bucket"}, stated);
}

export type CacheOptions = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
};

/** Cache with isolated keys and pub/sub channels. The server can evict cached keys. */
export interface Cache extends values.Declared<"cache"> {
    readonly authority: values.Output<"text">;
    readonly host: values.Output<"text">;
    readonly password: values.Output<"secret">;
    readonly port: values.Output<"port">;
    readonly prefix: values.Output<"text">;
    readonly tls: values.Output<"flag">;
    readonly url: values.Output<"secret">;
    readonly user: values.Output<"text">;
}

/** Cache with isolated keys and pub/sub channels. The server can evict cached keys. */
export function cache(options?: CacheOptions): Cache;
export function cache(...stated: unknown[]): unknown {
    return build({"builder":"cache","kind":"Request","outputs":{"fields":{"authority":"text","host":"text","password":"secret","port":"port","prefix":"text","tls":"flag","url":"secret","user":"text"},"segment":"cache"},"tag":"cache"}, stated);
}

export type KvOptions = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** What a sanitized copy of these keys leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty. */
    readonly copies?: Copies;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
};

/** Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired. */
export interface Kv extends values.Declared<"kv"> {
    readonly authority: values.Output<"text">;
    readonly host: values.Output<"text">;
    readonly password: values.Output<"secret">;
    readonly port: values.Output<"port">;
    readonly prefix: values.Output<"text">;
    readonly tls: values.Output<"flag">;
    readonly url: values.Output<"secret">;
    readonly user: values.Output<"text">;
}

/** Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired. */
export function kv(options?: KvOptions): Kv;
export function kv(...stated: unknown[]): unknown {
    return build({"builder":"kv","kind":"Request","outputs":{"fields":{"authority":"text","host":"text","password":"secret","port":"port","prefix":"text","tls":"flag","url":"secret","user":"text"},"segment":"kv"},"tag":"kv"}, stated);
}

export type StreamOptions = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** The app's PostgreSQL request it publishes from. Omit to use the app's only PostgreSQL request. */
    readonly database?: string | Postgres;
    /** Entries stored together in one partition. `keep` and `size` remove whole partitions. Defaults to 200,000. */
    readonly entriesPerPartition?: number;
    /** Time to keep an entry, read or not. Defaults to 7 days. */
    readonly keep?: Duration;
    /** Type of each record's payload, which the generated connection of each app carries. Without one, a payload is any JSON value. */
    readonly message?: Message;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit. */
    readonly size?: Size;
};

/** Append-only event stream that keeps its entries for a declared time. */
export interface Stream extends values.Declared<"stream"> {
    readonly app: values.Output<"text">;
    readonly name: values.Output<"text">;
    readonly poolUrl: values.Output<"secret">;
    readonly store: values.Output<"text">;
    readonly tls: values.Output<"flag">;
    readonly url: values.Output<"secret">;
}

/** Append-only event stream that keeps its entries for a declared time. */
export function stream(options?: StreamOptions): Stream;
export function stream(...stated: unknown[]): unknown {
    return build({"builder":"stream","kind":"Request","outputs":{"fields":{"app":"text","name":"text","poolUrl":"secret","store":"text","tls":"flag","url":"secret"},"segment":"stream"},"tag":"stream"}, stated);
}

export type QueueOptions = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one. */
    readonly database?: string | Postgres;
    /** Time to keep a job after it completes or fails. Defaults to 7 days. Dead letters also wait for alert delivery or manual release. */
    readonly keep?: Duration;
    /** Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value. */
    readonly message?: Message;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
};

/** Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs. */
export interface Queue<Named extends boolean = boolean> extends values.Declared<"queue", Named> {
    readonly name: values.Output<"text">;
    readonly poolUrl: values.Output<"secret">;
    readonly store: values.Output<"text">;
    readonly tls: values.Output<"flag">;
    readonly url: values.Output<"secret">;
}

/**
 * Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs.
 *
 * @param name Name shared by sending and receiving apps.
 */
export function queue(name: string, options?: QueueOptions): Queue<true>;
/** Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs. */
export function queue(options?: QueueOptions): Queue<false>;
export function queue(...stated: unknown[]): unknown {
    return build({"builder":"queue","kind":"Request","leading":"name","outputs":{"fields":{"name":"text","poolUrl":"secret","store":"text","tls":"flag","url":"secret"},"segment":"queue"},"shared":["name","queue"],"tag":"queue"}, stated);
}

export type ReceiveOptions = {
    /** The app's PostgreSQL request for processing jobs. State it when the app has more than one. */
    readonly database?: string | Postgres;
};

/** Receive and process jobs from a named queue. Exactly one app can receive from each named queue. */
export interface Receive extends values.Declared<"receive"> {
    readonly name: values.Output<"text">;
    readonly poolUrl: values.Output<"secret">;
    readonly store: values.Output<"text">;
    readonly tls: values.Output<"flag">;
    readonly url: values.Output<"secret">;
}

/**
 * Receive and process jobs from a named queue. Exactly one app can receive from each named queue.
 *
 * @param queue Named queue this app receives from.
 */
export function receive(queue: Queue<true>, options?: ReceiveOptions): Receive;
export function receive(...stated: unknown[]): unknown {
    return build({"arguments":["queue"],"builder":"receive","converted":{"queue":{"copied":{"dropped":["database"],"tag":"queue"}}},"kind":"Request","outputs":{"fields":{"name":"text","poolUrl":"secret","store":"text","tls":"flag","url":"secret"},"segment":"queue"},"tag":"receive"}, stated);
}

export type IdentityOptions = {
    /** Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE. */
    readonly callback?: string;
};

/** Request sign-in for an app. Identity provider deployment is unavailable. */
export interface Identity extends values.Declared<"identity"> {
    readonly audience: values.Output<"text">;
    readonly callback: values.Output<"text">;
    readonly clientId: values.Output<"text">;
    readonly clientSecret: values.Output<"secret">;
    readonly discoveryUrl: values.Output<"text">;
    readonly issuer: values.Output<"text">;
    readonly jwksUrl: values.Output<"text">;
    readonly scopes: values.Output<"text">;
    readonly tls: values.Output<"flag">;
}

/** Request sign-in for an app. Identity provider deployment is unavailable. */
export function identity(options?: IdentityOptions): Identity;
export function identity(...stated: unknown[]): unknown {
    return build({"builder":"identity","kind":"Request","outputs":{"fields":{"audience":"text","callback":"text","clientId":"text","clientSecret":"secret","discoveryUrl":"text","issuer":"text","jwksUrl":"text","scopes":"text","tls":"flag"},"segment":"identity"},"tag":"identity"}, stated);
}

export type ReservedAddressOptions = {
    /** Machine to assign the address to. It also selects the provider account and location. */
    readonly on: Machine;
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Credential variable prefix for a detached address. Omit to use the account selected by `on`, which an attached address always does. */
    readonly credential?: string;
    /** Reserve the address in the machine's location without assigning it. */
    readonly detached?: boolean;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Address family of a new address. Defaults to IPv4. */
    readonly family?: AddressFamily;
    /** Provider network interface ID. Specify it when the machine has no unique primary interface. */
    readonly interface?: string;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Azure resource group for the public address. Omit elsewhere. */
    readonly resourceGroup?: string;
};

/** Public address that outlives its machine. */
export interface ReservedAddress extends values.Declared<"reservedAddress"> {}

/**
 * Public address that outlives its machine.
 *
 * @param name Unique address name within its environment. The document writes it as `address:<name>`.
 */
export function reservedAddress(name: string, options: ReservedAddressOptions): ReservedAddress;
export function reservedAddress(...stated: unknown[]): unknown {
    return build({"arguments":["id"],"builder":"reservedAddress","identity":["id","address"],"kind":"reservedAddress"}, stated);
}

export type RetireMachineOptions = {
    /** What becomes of its disks. DigitalOcean, Hostinger and Incus delete the root disk with the server, so state `delete` there. */
    readonly storage?: StorageDisposition;
};

/** Server to remove from its provider account, declared where its machine was. */
export interface RetireMachine extends values.Declared<"retireMachine"> {}

/**
 * Server to remove from its provider account, declared where its machine was.
 *
 * @param capacity Account and location of the server to retire. At Hostinger, its renewal ends and it runs until its paid term is over.
 * @param providerId Provider-assigned ID of the server to retire. The environment must already manage it.
 */
export function retireMachine(machine: Machine, capacity: Capacity, providerId: string, options?: RetireMachineOptions): RetireMachine;
export function retireMachine(...stated: unknown[]): unknown {
    return build({"arguments":["machine","capacity","providerId"],"builder":"retireMachine","kind":"retireMachine"}, stated);
}

export type RouteOptions = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Edge network that publishes the route without opening a port of an entrance. Every public route of one hostname states the same edge. */
    readonly edge?: cloudflare.Tunnel;
    /** URL path prefix that matches the path and its descendants. Defaults to `/`. */
    readonly path?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Subdomain within the DNS zone. `*` answers for every name one level below the zone that no other route names, and `*.eu` for those below `eu`. Defaults to the zone apex for workloads and `auth` for identity. */
    readonly subdomain?: string;
    /** Time the reverse proxy waits for an upstream response. Omit for no limit. */
    readonly timeout?: Duration;
    /** Who the route answers. `public` publishes its hostname in the DNS zone. `private` answers over HTTPS at port 8443 of the addresses the entrances have in the environment's networks, and a DNS zone at its provider leads the hostname there. */
    readonly visibility?: Visibility;
    /** DNS zone override for this route. Defaults to the environment's zone. */
    readonly zone?: Zone;
};

/** Map a hostname and path to an app process, container, or identity endpoint. */
export interface Route extends values.Declared<"route"> {}

/**
 * Map a hostname and path to an app process, container, or identity endpoint.
 *
 * @param target Process, container, or identity endpoint that receives matching requests.
 */
export function route(target: "identity" | App | ProcessHandle | Container, options?: RouteOptions): Route;
export function route(...stated: unknown[]): unknown {
    return build({"arguments":["target"],"builder":"route","converted":{"target":"sole"},"kind":"route"}, stated);
}

export type ScrapeOptions = {
    /** Stable name for this endpoint within the service. Defaults to its host, port and path. */
    readonly instance?: string;
    /** Maximum response size to ingest from this endpoint. Defaults to 16 MiB. */
    readonly maximum?: Size;
    /** Time allowed for one scrape before recording the endpoint as unavailable. Defaults to the backend's `timeout`, then to one minute. */
    readonly timeout?: Duration;
};

/** An application or service endpoint that publishes Prometheus metrics in this environment. */
export interface Scrape extends values.Declared<"scrape"> {}

/**
 * An application or service endpoint that publishes Prometheus metrics in this environment.
 *
 * @param endpoint Exact HTTP or HTTPS metrics endpoint, including its path.
 * @param service Service name in the captured metrics, and any name for a service outside this environment. Use an app's own name to read its metrics beside its containers.
 */
export function scrape(endpoint: string, service: string, options?: ScrapeOptions): Scrape;
export function scrape(...stated: unknown[]): unknown {
    return build({"arguments":["endpoint","service"],"builder":"scrape","kind":"scrape"}, stated);
}

/** Read from the engine's process environment. Supplier and state clients can also use the machine's cloud identity. */
export interface EnvironmentSecrets extends values.Declared<"environmentSecrets"> {}

/** Read from the engine's process environment. Supplier and state clients can also use the machine's cloud identity. */
export function environmentSecrets(): EnvironmentSecrets;
export function environmentSecrets(...stated: unknown[]): unknown {
    return build({"builder":"environmentSecrets","kind":"SecretSource","tag":"environmentSecrets"}, stated);
}

/** An age file relative to the project folder, holding a JSON object of string values. */
export interface SealedFile extends values.Declared<"sealedFile"> {}

/** An age file relative to the project folder, holding a JSON object of string values. */
export function sealedFile(file: string, identity: SealedFileIdentity): SealedFile;
export function sealedFile(...stated: unknown[]): unknown {
    return build({"arguments":["file","identity"],"builder":"sealedFile","kind":"SecretSource","tag":"sealedFile"}, stated);
}

export type OpenBaoOptions = {
    /** Namespace containing the mount. */
    readonly namespace?: string;
    /** Variable holding the OpenBao token. Omit to read `BAO_TOKEN`. */
    readonly token?: string;
    /** Version number. Omit to read the current entry. */
    readonly version?: number;
};

/** An OpenBao KV v2 entry holding string values. */
export interface OpenBao extends values.Declared<"openBao"> {}

/** An OpenBao KV v2 entry holding string values. */
export function openBao(endpoint: string, mount: string, path: string, options?: OpenBaoOptions): OpenBao;
export function openBao(...stated: unknown[]): unknown {
    return build({"arguments":["endpoint","mount","path"],"builder":"openBao","kind":"SecretSource","tag":"openBao"}, stated);
}

export type SharedFilesystemOptions = {
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
};

/** Filesystem that several machines mount over NFS. State it as `storage` of a volume. */
export interface SharedFilesystem extends values.Declared<"sharedFilesystem"> {}

/**
 * Filesystem that several machines mount over NFS. State it as `storage` of a volume.
 *
 * @param name Unique shared-filesystem name within its environment. The document writes it as `shared-filesystem:<name>`.
 * @param source Disk of this environment, directory of an NFS server outside it, or filesystem of a supplier.
 */
export function sharedFilesystem(name: string, source: FilesystemSource, options?: SharedFilesystemOptions): SharedFilesystem;
export function sharedFilesystem(...stated: unknown[]): unknown {
    return build({"arguments":["id","source"],"builder":"sharedFilesystem","identity":["id","shared-filesystem"],"kind":"sharedFilesystem"}, stated);
}

/** Static files served directly or produced by an app build. */
export interface Files extends values.Declared<"files"> {}

/**
 * Static files served directly or produced by an app build.
 *
 * @param folder Directory to serve, relative to the repository root or the project built by `from`.
 * @param from Source project that builds the files to serve.
 */
export function files(folder: string, from?: Base): Files;
export function files(...stated: unknown[]): unknown {
    return build({"arguments":["folder","from"],"builder":"files","kind":"Source","tag":"files"}, stated);
}

export type DockerfileOptions = {
    /** Build context relative to the repository root. Defaults to the Dockerfile's folder. */
    readonly context?: string;
    /** Further inputs by the name that `FROM` and `COPY --from` read. A name the Dockerfile uses for an image or a stage takes its place. */
    readonly contexts?: { readonly [key: string]: BuildContext };
    /** What `up` builds and which source it keeps outside the image. By default each edit builds the image. */
    readonly develop?: DockerfileDevelopment;
    /** Build arguments read by `ARG` instructions. They take what is known before anything starts, such as settings and public URLs. Everyone who can read the image can read them, so mount a private value in `secrets`. */
    readonly env?: { readonly [key: string]: Expression<values.Public> };
    /** Private values by the ID that `RUN --mount=type=secret` reads. The image keeps none of them. A `secret` without a name reads the entry with the name of the ID. */
    readonly secrets?: { readonly [key: string]: Expression | values.Entry<values.Encoding> };
    /** Dockerfile stage to export. Defaults to the final stage. */
    readonly target?: string;
};

/** Build an existing Dockerfile. A process without an `entry` runs the image command. */
export interface Dockerfile extends values.Declared<"dockerfile"> {}

/**
 * Build an existing Dockerfile. A process without an `entry` runs the image command.
 *
 * @param path Path of the Dockerfile relative to the repository root.
 */
export function dockerfile(path: string, options?: DockerfileOptions): Dockerfile;
export function dockerfile(...stated: unknown[]): unknown {
    return build({"arguments":["path"],"builder":"dockerfile","kind":"Source","tag":"dockerfile"}, stated);
}

/** Existing container image pinned by digest. */
export interface Image extends values.Declared<"image"> {}

/**
 * Existing container image pinned by digest.
 *
 * @param reference Container image reference pinned by digest.
 */
export function image(reference: string): Image;
export function image(...stated: unknown[]): unknown {
    return build({"arguments":["reference"],"builder":"image","kind":"Source","tag":"image"}, stated);
}

export type SshAgentOptions = {
    /** OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent. */
    readonly key?: string;
    /** SSH agent socket path. Defaults to `SSH_AUTH_SOCK`. */
    readonly socket?: string;
};

/** Authenticate through a local SSH agent. */
export interface SshAgent extends values.Declared<"sshAgent"> {}

/** Authenticate through a local SSH agent. */
export function sshAgent(options?: SshAgentOptions): SshAgent;
export function sshAgent(...stated: unknown[]): unknown {
    return build({"builder":"sshAgent","kind":"SshIdentity","tag":"sshAgent"}, stated);
}

/** OpenSSH user certificate for the private key stored under the machine name. */
export interface SshCertificate extends values.Declared<"sshCertificate"> {}

/**
 * OpenSSH user certificate for the private key stored under the machine name.
 *
 * @param certificate Contents of the OpenSSH user certificate file, usually named `-cert.pub`.
 */
export function sshCertificate(certificate: string): SshCertificate;
export function sshCertificate(...stated: unknown[]): unknown {
    return build({"arguments":["certificate"],"builder":"sshCertificate","kind":"SshIdentity","tag":"sshCertificate"}, stated);
}

/** Range of addresses that a subnet reaches through a machine of its network. */
export interface StaticRoute extends values.Declared<"staticRoute"> {}

/**
 * Range of addresses that a subnet reaches through a machine of its network.
 *
 * @param via The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet.
 */
export function staticRoute(to: IpNet, via: Machine): StaticRoute;
export function staticRoute(...stated: unknown[]): unknown {
    return build({"arguments":["to","via"],"builder":"staticRoute","kind":"staticRoute"}, stated);
}

export type S3CompatibleOptions = {
    /** URL of the S3 API without the bucket, such as `https://fra1.digitaloceanspaces.com`. */
    readonly endpoint: string;
    /** Region that signs the requests, as the store documents it. */
    readonly region: string;
    /** Credential variable prefix for the S3-compatible store. */
    readonly credential?: string;
};

/** Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`. */
export interface S3Compatible extends values.Declared<"s3Compatible"> {}

/** Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`. */
export function s3Compatible(bucket: string, options: S3CompatibleOptions): S3Compatible;
export function s3Compatible(...stated: unknown[]): unknown {
    return build({"arguments":["bucket"],"builder":"s3Compatible","kind":"Store","tag":"s3Compatible"}, stated);
}

export type PostgresStoreOptions = {
    /** Credential variable prefix for the login's password. */
    readonly credential?: string;
};

/** Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`. */
export interface PostgresStore extends values.Declared<"postgresStore"> {}

/** Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`. */
export function postgresStore(url: DatabaseUrl, options?: PostgresStoreOptions): PostgresStore;
export function postgresStore(...stated: unknown[]): unknown {
    return build({"arguments":["url"],"builder":"postgresStore","kind":"Store","tag":"postgresStore"}, stated);
}

export type SubnetOptions = {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Give the subnet an IPv6 range beside its `cidr`, at AWS or Google Cloud. Google Cloud never takes it back. */
    readonly ipv6?: Ipv6Access;
    /** AWS Availability Zone or Google Cloud region of the subnet, required for a new one. Omit it at other providers. */
    readonly location?: string;
    /** Machines with an address in the subnet, and pools whose members get one. A provider's machine joins one subnet. */
    readonly machines?: ReadonlyArray<MachineReference>;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
} & values.Undeclared;

/** Address range of a network, with the machines and routes in it. */
export interface Subnet extends values.Declared<"subnet"> {}

/**
 * Address range of a network, with the machines and routes in it.
 *
 * @param cidr Range of the subnet in a block of its network. New ones take `/16` to `/28` at AWS, to `/24` beside the first at DigitalOcean, and to `/29` at Azure and Google Cloud.
 * @param declarations What it holds, as the builders return it, and one object with its options.
 */
export function subnet(cidr: IpNet, ...declarations: (Nat | StaticRoute | SubnetOptions)[]): Subnet;
export function subnet(...stated: unknown[]): unknown {
    return build({"arguments":["cidr"],"builder":"subnet","declarations":{"nat":"nat","staticRoute":["routes"]},"kind":"subnet"}, stated);
}

export type TelemetryOptions = {
    /** Request headers the collector asks for, such as an API key, each with the name of the secret that holds its value. No plan, state or log shows the value. */
    readonly headers?: { readonly [key: string]: string };
    /** Destination of logs. Defaults to the collector. */
    readonly logs?: Otlp;
    /** Destination of metrics. Defaults to the collector. */
    readonly metrics?: Otlp;
    /** Export transport. Defaults to OTLP over HTTP with binary protobuf. */
    readonly protocol?: OtlpProtocol;
    /** Maximum export request size. Defaults to 64 MiB. */
    readonly request?: Size;
    /** Maximum collector response size. Defaults to 4 MiB. */
    readonly response?: Size;
    /** Destination of traces. Defaults to the collector. */
    readonly traces?: Otlp;
};

/** OpenTelemetry collector that receives the metrics, logs and traces of every app. */
export interface Telemetry extends values.Declared<"telemetry"> {}

/**
 * OpenTelemetry collector that receives the metrics, logs and traces of every app.
 *
 * @param endpoint Collector base URL. HTTP exporters append the path for each signal.
 */
export function telemetry(endpoint: string, options?: TelemetryOptions): Telemetry;
export function telemetry(...stated: unknown[]): unknown {
    return build({"arguments":["endpoint"],"builder":"telemetry","kind":"telemetry"}, stated);
}

export type VolumeOptions = {
    /** Machines that can mount the volume at one time. Defaults to `single-machine`. On machines, the other choices need a shared filesystem as `storage`. */
    readonly access?: VolumeAccess;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Permissions of the volume's root directory. They are set when the directory is created and when you change them. What programs change stays. */
    readonly mode?: FileMode;
    /** Owner of the volume's root directory in numbers, as `user` or `user:group`. It is set when the directory is created and when you change it. What programs change stays. */
    readonly owner?: string;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Space for everything the volume holds: all versions it keeps, and a restore beside the present data. A cluster requests it for the volume's claim, and grows it when you raise it. Docker sets no limit on a machine. Leave it out beside `storage`. */
    readonly size?: Size;
    /** Disk or shared filesystem that holds the volume. Omit to keep it where its programs run: in Docker on their machine, or in the default storage of their cluster. */
    readonly storage?: VolumeStorage;
};

/** Named storage that outlives the workloads mounting it. */
export interface Volume extends values.Declared<"volume"> {}

/**
 * Named storage that outlives the workloads mounting it.
 *
 * @param name Unique volume name within its environment. The document writes it as `volume:<name>`.
 */
export function volume(name: string, options?: VolumeOptions): Volume;
export function volume(...stated: unknown[]): unknown {
    return build({"arguments":["id"],"builder":"volume","identity":["id","volume"],"kind":"volume"}, stated);
}

export type VpcOptions = {
    /** Native ID of an existing object to take over. The engine then manages it as one it created. */
    readonly adopt?: string;
    /** Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data. */
    readonly aliases?: ReadonlyArray<Address>;
    /** Native ID of an object to read. The engine uses it and never changes or removes it. */
    readonly existing?: string;
    /** Have AWS or Google Cloud pick an IPv6 range for the network, beside its `blocks`. Azure takes one you state in `blocks`. */
    readonly ipv6?: boolean;
    /** UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused. */
    readonly mark?: string;
    /** SSH source CIDRs for this network, in place of the environment's operators. Required for public SSH on a new provider network when the environment has none. */
    readonly operators?: ReadonlyArray<IpNet>;
    /** Other networks in this environment to peer with. Declare each peering once. */
    readonly peers?: ReadonlyArray<Vpc>;
    /** Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it. */
    readonly protect?: boolean;
    /** Provider, account and location of the network. Omit it for a private network that already connects the machines. */
    readonly provider?: NetworkProvider;
} & values.Undeclared;

/** Private address space with its subnets and routes. */
export interface Vpc extends values.Declared<"vpc"> {}

/**
 * Private address space with its subnets and routes.
 *
 * @param name Unique network name within its environment. The document writes it as `network:<name>`.
 * @param blocks Nonoverlapping IPv4 or IPv6 CIDR blocks for the network. A new AWS VPC takes IPv4 blocks from `/16` to `/28`.
 * @param declarations What it holds, as the builders return it, and one object with its options.
 */
export function vpc(name: string, blocks: readonly [IpNet, ...ReadonlyArray<IpNet>], ...declarations: (Subnet | VpcOptions)[]): Vpc;
export function vpc(...stated: unknown[]): unknown {
    return build({"arguments":["id","blocks"],"builder":"vpc","declarations":{"subnet":["subnets"]},"identity":["id","network"],"kind":"vpc"}, stated);
}

/** Domain managed outside the engine. DNS records are observed through DNS queries. */
export interface ExternalZone extends values.Declared<"externalZone"> {}

/**
 * Domain managed outside the engine. DNS records are observed through DNS queries.
 *
 * @param domain Domain of the zone. The document writes it as `zone:<domain>`.
 */
export function externalZone(domain: string): ExternalZone;
export function externalZone(...stated: unknown[]): unknown {
    return build({"arguments":["id"],"builder":"externalZone","identity":["id","zone"],"kind":"Zone","tag":"externalZone"}, stated);
}
