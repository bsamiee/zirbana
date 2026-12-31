// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use declaration::Body;

// --- [MODULES] -------------------------------------------------------------------------

mod declaration;
mod evaluation;

pub mod aws;
pub mod azure;
pub mod backblaze;
pub mod cloudflare;
pub mod digitalocean;
pub mod doppler;
pub mod github;
pub mod google;
pub mod granted;
pub mod hostinger;
pub mod incus;
pub mod neon;
pub mod netbird;
pub mod tailscale;
pub mod wireguard;

// --- [TYPES] ---------------------------------------------------------------------------

declaration::types! {
    /// An IPv4 range, or `runner` for the public address of the computer that applies.
    Admission from &str, String;
    /// Transport used to send alert notifications.
    AlertTransport from AlertWebhook, AlertSlack, AlertPagerDuty, AlertMail;
    /// Description of what a process answers.
    Api from Openapi, Grpc;
    AppResourcesValue from Request, Postgres, Bucket, Cache, Kv, Stream, Queue<Named>, Queue<Unnamed>, Receive, Identity, App as ProcessHandle => "process", ProcessHandle<Named> => "process", ProcessHandle<Unnamed> => "process";
    ArchiveDeletion from serde_json::Value;
    /// Maximum start attempts. Accepts a positive count or `unlimited`.
    Attempts from i32, i64, u16, u32;
    /// How controllers recover a lost machine.
    AutomaticRecovery: Default from serde_json::Value;
    /// An explicit schedule and retention policy for recovery copies in the selected bucket.
    BackupSchedule from serde_json::Value;
    /// How long each step is watched, and what it is judged by.
    Bake from serde_json::Value;
    /// Source project built with its language toolchain and package manager.
    Base from Node, Python, Dotnet, Rust;
    /// How often whole PostgreSQL servers are copied. Most copies hold only what changed since the one before.
    BaseBackups: Default from serde_json::Value;
    /// Source of the daemon executable.
    Binary from BinaryFile;
    /// Object that satisfies a request: `existing` or `adopt` names one on the server that serves the app, `granted` one another environment grants, `endpoint` one elsewhere.
    Binding;
    /// Capacity and optional provider disk type for the boot disk of a new machine.
    BootDisk from serde_json::Value;
    /// Input of a Dockerfile beside its context.
    BuildContext;
    BuildImages from serde_json::Value;
    /// Builder of container images, chosen independently of the machines that run them.
    Builder;
    /// Address and TLS settings of a BuildKit server.
    Buildkit from serde_json::Value;
    /// Certificates of a connection to a BuildKit server.
    BuildkitTls: Default from serde_json::Value;
    /// Where images are built and which finished steps builders share. An environment takes what it leaves out from the backend.
    Builds: Default from serde_json::Value;
    BurnRate from serde_json::Value;
    /// Server at a provider, or an existing machine reached over SSH.
    Capacity from Ssh, digitalocean::Droplet, aws::Ec2, azure::VirtualMachine, google::Compute, hostinger::Vps, incus::Machine;
    /// Certificate authority that issues over ACME, in place of Let's Encrypt.
    CertificateAuthority from serde_json::Value;
    /// Proof that a hostname is yours, as a certificate authority asks for it.
    Challenge from Zone, cloudflare::Zone, digitalocean::Zone, aws::Route53, google::Dns, azure::Dns, ExternalZone;
    /// Cluster your team runs, or K3s that the engine installs.
    ClusterDistribution from Kubernetes, K3s;
    /// Base backups of whole PostgreSQL servers with the write-ahead log (WAL) of every change since, both written by pgBackRest. `lock` does not cover them, but a default retention of the bucket does. The alert `recovery-point-late` fires while changes older than `recoveryPointObjective` are in no archive.
    ContinuousArchiving from serde_json::Value;
    /// What a sanitized copy of an environment's data, from which a checkout or preview starts, leaves out.
    Copies: Default from serde_json::Value;
    /// Azure resource group or Incus storage pool that holds the disk.
    DiskPlacement;
    /// Position at which the provider attaches the disk.
    DiskSlot;
    /// Configuration for Docker on the development computer.
    Docker: Default from serde_json::Value;
    /// Dockerfile stage for development and the source `up` copies into its containers.
    DockerfileDevelopment from serde_json::Value;
    /// An extension name from the server catalog, optionally pinned to one of its versions.
    Extension from &str, String;
    /// Account at the authority to which it binds the ACME account (external account binding).
    ExternalAccount from serde_json::Value;
    /// Endpoint of a database, cache, key-value store, bucket or program that runs elsewhere.
    ExternalEndpoint from serde_json::Value;
    /// Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`. State `authority` as one or more certificates in PEM. Each program that connects gets them in a file.
    ExternalEndpointFields: Default from serde_json::Value;
    /// How a standby takes the place of a lost writer. None does before the former writer is certain to write no more.
    Failover;
    /// Contents of a file a program reads, alone or beside its owner, its mode and what the program needs when they change.
    FileContent from ProgramFile;
    /// Where a shared filesystem keeps its files.
    FilesystemSource from Nfs, NfsExport, aws::Efs, azure::Files, google::Filestore;
    /// Database, cache, key-value store or bucket of an app, a shared bucket, or a process, container or machine.
    GrantFrom from Postgres, Bucket, Cache, Kv, Stream, Queue<Named>, Queue<Unnamed>, Receive, Identity, App as ProcessHandle, ProcessHandle<Named>, ProcessHandle<Unnamed>, Container, Machine;
    Heartbeat from serde_json::Value;
    /// Contents and mode of a host file. Keep secrets in secret sources.
    HostFile from serde_json::Value;
    /// OpenSSH host verification by pinned key or certificate authority.
    HostIdentity;
    /// Hosted service for a resource category. Regional offerings specify their own provider and region.
    HostedService from aws::Rds, azure::FlexibleServer, google::CloudSql, digitalocean::Postgres, neon::Postgres, aws::ObjectStorage, digitalocean::Spaces, cloudflare::ObjectStorage;
    /// Answers that an objective counts.
    Indicator from Probe, Requests;
    IndicatorRequestsFieldsTo from App as ProcessHandle, ProcessHandle<Named>, ProcessHandle<Unnamed>, Container;
    IngressEntrancesItem from Machine, Entrance, Gateway;
    InstanceServesItem from App, Queue<Named>, Queue<Unnamed>;
    /// Readiness, liveness and shutdown settings for an application process or container.
    Lifecycle: Default from serde_json::Value;
    /// When the engine removes a container.
    Lifetime from Expiring;
    /// Resource limits for a native service.
    Limits: Default from serde_json::Value;
    /// The workload is restarted once the probe has failed this many times in a row.
    Live;
    Liveness from Live;
    /// Log file limits for a Docker container or a launchd job.
    Logs: Default from serde_json::Value;
    /// SSH authentication, host verification, and connection settings.
    MachineConnection: Default from serde_json::Value;
    /// Machine or machine pool, such as `machine:web` or `machine-pool:burst`.
    MachineReference from Machine, MachinePool;
    /// Repeating window in which one enrolled machine at a time receives security updates, Docker updates and any reboot they require.
    Maintenance from serde_json::Value;
    /// Encrypted network that connects the machines of an environment across suppliers.
    Mesh from tailscale::Tailnet, netbird::Network, wireguard::Network;
    /// Cloud provider, account, and location of the private network.
    NetworkProvider from aws::Vpc, azure::VirtualNetwork, digitalocean::Vpc, google::Vpc;
    OverrideResourcesValue from Binding, Bucket<Granted> => "granted", Cache<Granted> => "granted", Postgres<Granted> => "granted", Kv<Granted> => "granted";
    Partitioning from PartitioningTime, PartitioningCount;
    PartitioningTime;
    PartitioningCount;
    PlaceOnItem from MachineReference, Machine, MachinePool, Cluster;
    /// App, process, container, daemon, volume, named instance, or resource category to place. The `on` of an app holds for each of its processes, tasks included, whose own rule states none. Its other fields count and size its only process. A volume without a rule goes where the rules of the programs that mount it agree.
    PlaceWorkload from ResourceKind, App, ProcessHandle<Named>, ProcessHandle<Unnamed>, Container, Daemon, Instance, Volume;
    /// What a sanitized copy of a database, from which a checkout or preview starts, leaves out and changes.
    PostgresCopies: Default from serde_json::Value;
    /// Limits for the connections and the disk space of one PostgreSQL database.
    PostgresLimits: Default from serde_json::Value;
    /// Desired schema, specified by a SQL folder path or a schema configuration with renames, allowed changes and partitions.
    PostgresStructure from Structure, &str, String;
    /// Application process or one-time task. Continuous processes restart after exit.
    Process: Default from serde_json::Value;
    /// Address of an app's process, such as `app:shop/process:web`.
    ProcessReference from App as ProcessHandle, ProcessHandle<Named>, ProcessHandle<Unnamed>;
    /// Run continuously, once per release, as a seed for a new database, on a schedule, or on request.
    ProcessRun;
    /// File a program reads, with its owner, its mode and what the program needs when it changes.
    ProgramFile from serde_json::Value;
    /// Address of a process, container or daemon, such as `app:shop/process:web`. An app stands for its only process.
    ProgramReference from App as ProcessHandle, ProcessHandle<Named>, ProcessHandle<Unnamed>, Container, Daemon;
    /// What something costs over time.
    Rate from serde_json::Value;
    Readiness from Ready;
    /// The workload is ready once the probe answers.
    Ready;
    /// What controllers do when a machine is lost. By default they recover it as far as its supplier, its data and its price allow.
    Recovery from AutomaticRecovery;
    /// How the engine, its builders and the Docker of each machine connect to an image registry.
    RegistryConnection;
    Rehearsals from serde_json::Value;
    /// How much worse than its predecessor a release may run.
    ReleaseLimits: Default from serde_json::Value;
    /// How a program takes up a changed file while it runs.
    Reload;
    Renamed from &str, String;
    /// Number of copies, `each` for one on every eligible machine, or a range that follows the use of the process.
    Replicas from Autoscale, i32, i64, u16, u32;
    /// Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend.
    Request from Postgres, Bucket, Cache, Kv, Stream, Queue<Named>, Queue<Unnamed>, Receive, Identity;
    /// How a new version takes over from the one that runs.
    Rollout: Default from serde_json::Value;
    /// Process, container, or identity endpoint that receives matching requests.
    RouteTarget from App as ProcessHandle, ProcessHandle<Named>, ProcessHandle<Unnamed>, Container;
    /// Use of the copies of a program, and the value to keep it at.
    ScalingTarget;
    /// A calendar command, with rules for runs missed during downtime and runs due while another is still active.
    Schedule from serde_json::Value;
    /// Location of the age post-quantum identity that opens the sealed file.
    SealedFileIdentity from &str, String;
    /// Existing source of named secret values. The definition holds locations and credential variable names.
    SecretSource from EnvironmentSecrets, SealedFile, doppler::Project, aws::SecretsManager, google::SecretManager, azure::KeyVault, OpenBao;
    /// Independent sources for application values and for the credentials of suppliers, state and exchange. Omitted environment fields inherit the backend's choice.
    SecretSources: Default from serde_json::Value;
    /// How a daemon takes up a changed file while it runs.
    ServiceReload from Reload;
    /// Text, a whole number or a boolean.
    SettingValue from &str, String, i32, i64, u16, u32, bool;
    SignalLimit: Default from serde_json::Value;
    SignalRetention: Default from serde_json::Value;
    /// Disk to capture. For a snapshot that already exists, a machine in its account and location also locates it.
    SnapshotSource from Disk, Machine;
    /// Application source to build, static files to serve, or an existing container image.
    Source from Files, Dockerfile, Image, Base, Node, Python, Dotnet, Rust;
    /// SSH algorithm preferences by category. Empty lists use the engine defaults.
    SshAlgorithms: Default from serde_json::Value;
    /// Alternative SSH credentials for signing in to the machine.
    SshIdentity from SshAgent, SshCertificate;
    /// PostgreSQL servers that repeat every change of the writer, the one server that apps write to. Each holds all of its data, on a machine of its own.
    Standbys from serde_json::Value;
    /// Shutdown signal and time before forced termination.
    Stop: Default from serde_json::Value;
    /// Existing store for remote state or backups.
    Store from aws::S3, cloudflare::R2, backblaze::B2, google::Storage, azure::Blob, S3Compatible, PostgresStore;
    /// SQL schema directory and reconciliation options.
    Structure from serde_json::Value;
    /// Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused.
    StructureAllow: Default from serde_json::Value;
    /// Startup, restart, readiness, liveness and shutdown settings for a daemon.
    Supervision: Default from serde_json::Value;
    SystemPackages: Default from serde_json::Value;
    /// Packages, files, kernel settings and inbound traffic the engine maintains on this Linux host.
    Upkeep: Default from serde_json::Value;
    /// Machines that can mount a volume at one time.
    VolumeAccess;
    /// Disk or shared filesystem that holds a volume.
    VolumeStorage from Disk, SharedFilesystem;
    /// Published versions of a volume. Programs read them, and none writes to them.
    VolumeVersions from serde_json::Value;
    /// DNS zone at its provider. Without `existing` or `adopt`, the engine reads the one public zone the account holds for this domain.
    Zone from cloudflare::Zone, digitalocean::Zone, aws::Route53, google::Dns, azure::Dns, ExternalZone;
    /// A request of the same app, by its handle or by the key the app gives it, for `postgres`.
    PostgresKey from &str, String, Postgres;
    /// One of the processes of `app()`, for builders that take one.
    ProcessHandle<Name = Unnamed> from ProcessHandle<Named>;
    Acme by acme;
    Alert by alert;
    AlertReceiver by alert_receiver;
    AlertWebhook by alert_webhook;
    AlertSlack by alert_slack;
    AlertPagerDuty by alert_pager_duty;
    AlertMail by alert_mail;
    Openapi by openapi;
    Grpc by grpc;
    App by app;
    Backend by backend;
    Backups by backups;
    Node by node;
    Python by python;
    Dotnet by dotnet;
    Rust by rust;
    BinaryFile by binary;
    Ssh by ssh;
    Cluster by cluster;
    Kubernetes by kubernetes;
    K3s by k3s;
    Collection by collection;
    Container by container;
    Daemon by daemon;
    Disk by disk;
    DiskKind by disk_kind;
    DiskSnapshot by disk_snapshot;
    Entrance by entrance;
    Environment by environment;
    Nfs by nfs;
    NfsExport by nfs_export;
    Gateway by gateway;
    Grant by grant;
    Probe by probe;
    Requests by requests;
    Ingress by ingress;
    Instance by instance;
    Expiring by expiring;
    Local by local;
    Machine<Origin = ()> by machine;
    MachineImage by machine_image;
    MachinePool by machine_pool;
    Monitoring by monitoring;
    Nat by nat;
    Objective by objective;
    ObservationStore by observation_store;
    Otlp by otlp;
    Override by override_;
    Place by place;
    Autoscale by autoscale;
    Postgres<Origin = ()> by postgres;
    Bucket<Origin = ()> by bucket;
    Cache<Origin = ()> by cache;
    Kv<Origin = ()> by kv;
    Stream by stream;
    Queue<Name = Named> by queue;
    Receive by receive;
    Identity by identity;
    ReservedAddress by reserved_address;
    RetireMachine by retire_machine;
    Route by route;
    Scrape by scrape;
    EnvironmentSecrets by environment_secrets;
    SealedFile by sealed_file;
    OpenBao by open_bao;
    SharedFilesystem by shared_filesystem;
    Files by files;
    Dockerfile by dockerfile;
    Image by image;
    SshAgent by ssh_agent;
    SshCertificate by ssh_certificate;
    StaticRoute by static_route;
    S3Compatible by s3_compatible;
    PostgresStore by postgres_store;
    Subnet by subnet;
    Telemetry by telemetry;
    Volume by volume;
    Vpc by vpc;
    ExternalZone by external_zone;
}

declaration::words! {
    Access {
        /// Read the data.
        Read = "read",
        /// Read and change the data.
        Write = "write",
    }
    AddressFamily {
        Ipv4 = "ipv4",
        Ipv6 = "ipv6",
    }
    /// Run continuously or create a fresh container on request.
    ContainerRun {
        Continuous = "continuous",
        Manual = "manual",
    }
    DefaultAlert {
        RouteUnreachable = "route-unreachable",
        BackupLate = "backup-late",
        RecoveryPointLate = "recovery-point-late",
        CertificateExpiring = "certificate-expiring",
        MachineSilent = "machine-silent",
        CollectionLate = "collection-late",
        DiskFull = "disk-full",
        DeadJob = "dead-job",
        RelayStuck = "relay-stuck",
        RestartLoop = "restart-loop",
        DatabaseUnreachable = "database-unreachable",
        RehearsalLate = "rehearsal-late",
        Drift = "drift",
        DutyFailing = "duty-failing",
        ControllerSilent = "controller-silent",
        DemandUnmet = "demand-unmet",
    }
    DiskFilesystem {
        Ext4 = "ext4",
        Xfs = "xfs",
    }
    /// Automatic Docker startup policy for the development computer.
    DockerStart {
        Login = "login",
    }
    /// Who can reach the IPv6 addresses of a subnet, where the firewall admits them.
    Ipv6Access {
        /// The network and its peers. Google Cloud takes the range from the one of the network, which needs `ipv6` too.
        Internal = "internal",
        /// Everybody on the internet. AWS takes the range from the one of the network, which needs `ipv6` too.
        External = "external",
    }
    MissedTimes {
        Newest = "newest",
        All = "all",
        Skip = "skip",
    }
    /// What a program needs when this file alone changes.
    OnChange {
        /// Restart it.
        Restart = "restart",
        /// Reload it and leave it running.
        Reload = "reload",
        /// Leave it running, as it watches the file.
        None = "none",
    }
    OtlpProtocol {
        Grpc = "grpc",
        HttpProtobuf = "http/protobuf",
        HttpJson = "http/json",
    }
    Overlap {
        Skip = "skip",
        Queue = "queue",
        Allow = "allow",
    }
    Property {
        Host = "host",
        Port = "port",
        User = "user",
        Password = "password",
        Database = "database",
        Url = "url",
        PoolUrl = "poolUrl",
        Endpoint = "endpoint",
        Region = "region",
        Bucket = "bucket",
        AccessKeyId = "accessKeyId",
        SecretAccessKey = "secretAccessKey",
        ForcePathStyle = "forcePathStyle",
        RequestChecksumCalculation = "requestChecksumCalculation",
        Prefix = "prefix",
        Store = "store",
        Name = "name",
        App = "app",
        ReadUrl = "readUrl",
        Tls = "tls",
        Authority = "authority",
        Issuer = "issuer",
        DiscoveryUrl = "discoveryUrl",
        JwksUrl = "jwksUrl",
        Audience = "audience",
        ClientId = "clientId",
        ClientSecret = "clientSecret",
        Callback = "callback",
        Scopes = "scopes",
        PublicUrl = "publicUrl",
        Value = "value",
    }
    /// Period of an amount. A month has 730 hours, and a year has twelve months.
    RatePeriod {
        Second = "second",
        Hour = "hour",
        Day = "day",
        Week = "week",
        Month = "month",
        Year = "year",
    }
    /// Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category.
    ResourceKind {
        /// PostgreSQL.
        Postgres = "postgres",
        /// Object storage.
        Bucket = "bucket",
        /// A cache.
        Cache = "cache",
        /// Durable key-value storage. Entries remain until deleted or expired.
        Kv = "kv",
        /// An append-only event stream backed by PostgreSQL.
        Stream = "stream",
        /// Identity provider for application sign-in.
        Identity = "identity",
    }
    /// Restart policy after a daemon exits.
    Restart {
        /// Leave it stopped after exit.
        Never = "never",
        /// Restart after a failed exit.
        OnFailure = "on-failure",
        /// Restart after every exit.
        Always = "always",
    }
    SchemaAuthority {
        /// Leave the database as it is. Neither the app's declared structure nor its release and seed tasks run against it.
        Read = "read",
        /// Apply the app's declared structure, extensions and settings with the login of the endpoint, and run its release tasks. Seeds do not run, and what nobody declared stays.
        Reconcile = "reconcile",
    }
    /// User or system service manager scope.
    Scope {
        /// Run under the current user's service manager.
        User = "user",
        /// Run under the system service manager.
        System = "system",
    }
    /// Self-hosted service implementation that replaces the default for its category.
    SelfHostedService {
        /// Use Redis for cache and durable key-value storage.
        Redis = "redis",
        /// Use RustFS for buckets.
        Rustfs = "rustfs",
    }
    Severity {
        Info = "info",
        Warning = "warning",
        Error = "error",
        Critical = "critical",
    }
    /// Shutdown signal name without the `SIG` prefix.
    Signal {
        Hup = "HUP",
        Int = "INT",
        Quit = "QUIT",
        Kill = "KILL",
        Usr1 = "USR1",
        Usr2 = "USR2",
        Term = "TERM",
        Winch = "WINCH",
    }
    /// When a daemon starts.
    Start {
        /// Start by itself, at boot in system scope and at login in user scope.
        Automatic = "automatic",
        /// Start on request.
        Manual = "manual",
    }
    StorageDisposition {
        Retain = "retain",
        Delete = "delete",
    }
    Visibility {
        Public = "public",
        Private = "private",
    }
}

impl Admission {
    pub fn runner() -> Self { Self(Body::of("runner")) }
}

impl ArchiveDeletion {
    /// - `credential`: Credential variable prefix for deletion. The writer uses a different credential.
    pub fn new(credential: impl Into<String>) -> Self { Self(Body::default().with("credential", credential)) }
    /// Machine that runs retention, for `continuous` too. It must not write archives. Omit to run retention through the operator.
    pub fn on(self, on: impl Into<Machine>) -> Self { Self(self.0.with("on", on)) }
}

impl Attempts {
    /// Retry without an attempt limit.
    pub fn unlimited() -> Self { Self(Body::of("unlimited")) }
}

impl AutomaticRecovery {
    /// Time without contact to most controllers after which the machine counts as lost. Its supplier can confirm it earlier. Defaults to 2 minutes.
    pub fn after(self, after: impl Into<String>) -> Self { Self(self.0.with("after", after)) }
    /// Order a new server when the lost one is gone or does not start again. Servers with a paid term are never ordered this way. Defaults to true.
    pub fn replace(self, replace: impl Into<bool>) -> Self { Self(self.0.with("replace", replace)) }
}

impl BackupSchedule {
    /// - `every`: Time between scheduled backup attempts for one database or key-value store.
    /// - `keep`: Time to keep each copy the schedule made, such as `30d`. The newest one stays, and copies made on request stay until you remove them.
    pub fn new(every: impl Into<String>, keep: impl Into<String>) -> Self { Self(Body::default().with("every", every).with("keep", keep)) }
    /// Longest time one run may take before it is ended, so that it holds no later one back. Defaults to `every`, which it cannot exceed.
    pub fn within(self, within: impl Into<String>) -> Self { Self(self.0.with("within", within)) }
}

impl Bake {
    /// - `time`: Time both versions serve at least before the next step, such as `10m`.
    pub fn new(time: impl Into<String>) -> Self { Self(Body::default().with("time", time)) }
    /// How much worse the new version may run. Above a limit the former one returns. Without limits the time alone passes.
    pub fn limits(self, limits: impl Into<ReleaseLimits>) -> Self { Self(self.0.with("limits", limits)) }
    /// Time from the beginning of a step within which its limits have to be decided, such as `2h`. The step goes on as soon as they are, and waits for a person after it. Defaults to `time`. Few requests reach the new version in a small step, so it needs the longest.
    pub fn within(self, within: impl Into<String>) -> Self { Self(self.0.with("within", within)) }
}

impl BaseBackups {
    /// Time between two base backups. Defaults to a day. A recovery replays the log since one of them, so a shorter time makes it faster.
    pub fn every(self, every: impl Into<String>) -> Self { Self(self.0.with("every", every)) }
    /// Time between two full ones, and no less than `every`. Defaults to 7 days. A longer time uploads less, but a recovery reads more base backups, and the store holds expired ones for longer.
    pub fn full(self, full: impl Into<String>) -> Self { Self(self.0.with("full", full)) }
}

impl Binary {
    /// Use an executable already installed on the host.
    pub fn present() -> Self { Self(Body::of("present")) }
}

impl Binding {
    /// Database or bucket on that server to use. The engine gives the app a login and never changes or removes the object.
    pub fn existing(existing: impl Into<String>) -> Self { Self(Body::default().with("existing", existing)) }
    /// Database or bucket on that server to take over. The engine then manages it as one it created.
    pub fn adopt(adopt: impl Into<String>) -> Self { Self(Body::default().with("adopt", adopt)) }
    /// Object another environment grants to this one, at the revision you reviewed: `<backend>/<environment>/<address>@<revision>`.
    pub fn granted(granted: impl Into<String>) -> Self { Self(Body::default().with("granted", granted)) }
    /// Endpoint of an object nobody manages here.
    pub fn endpoint(endpoint: impl Into<ExternalEndpoint>) -> Self { Self(Body::default().with("endpoint", endpoint)) }
}

impl BootDisk {
    pub fn new(size: impl Into<String>) -> Self { Self(Body::default().with("size", size)) }
    /// Provider disk type. Incus uses the type of its storage pool. Azure boot disks take no provisioned IOPS or throughput.
    pub fn kind(self, kind: impl Into<DiskKind>) -> Self { Self(self.0.with("kind", kind)) }
}

impl BuildContext {
    /// Image that another app of this backend builds or names, for the same platform.
    pub fn app(app: impl Into<App>) -> Self { Self(Body::default().with("app", app)) }
    /// Folder relative to the repository root.
    pub fn folder(folder: impl Into<String>) -> Self { Self(Body::default().with("folder", folder)) }
    /// Existing container image pinned by digest.
    pub fn image(image: impl Into<String>) -> Self { Self(Body::default().with("image", image)) }
}

impl BuildImages {
    pub fn new(builder: impl Into<String>, runtime: impl Into<String>) -> Self { Self(Body::default().with("builder", builder).with("runtime", runtime)) }
}

impl Builder {
    /// Docker of a machine in this environment, or of a server from one of its machine pools. A deployment that builds orders a member of the pool and gives it back afterwards. Neither runs a workload unless `place` names it.
    pub fn machine(machine: impl Into<MachineReference>) -> Self { Self(Body::default().with("machine", machine)) }
    /// BuildKit server that the computer that deploys can reach.
    pub fn buildkit(buildkit: impl Into<Buildkit>) -> Self { Self(Body::default().with("buildkit", buildkit)) }
    /// Docker of the computer that deploys, such as a CI runner.
    pub fn local() -> Self { Self(Body::of("local")) }
}

impl Buildkit {
    /// - `endpoint`: Address of the server, such as `tcp://builder.internal:1234` or `unix:///run/buildkit/buildkitd.sock`.
    pub fn new(endpoint: impl Into<String>) -> Self { Self(Body::default().with("endpoint", endpoint)) }
    /// TLS settings. Omit for a server that takes unencrypted connections.
    pub fn tls(self, tls: impl Into<BuildkitTls>) -> Self { Self(self.0.with("tls", tls)) }
}

impl BuildkitTls {
    /// Authority that signed the certificate of the server, stated by the content of its PEM file. Omit to trust the authorities of the system.
    pub fn authority(self, authority: impl Into<String>) -> Self { Self(self.0.with("authority", authority)) }
    /// Prefix of the supplier secrets `<prefix>_CERTIFICATE` and `<prefix>_KEY`, with which the engine proves its identity. Omit when the server asks for none.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl Builds {
    /// Builders in order of preference. Each platform of an image goes to the first one that runs it without emulation. Without builders, images are built on the machines that run the app, which an empty list asks for too.
    pub fn builders<Form>(self, builders: impl Elements<Builder, Form>) -> Self { Self(self.0.with_items("builders", builders)) }
    /// Repository in which builders keep finished steps for each other, such as `ghcr.io/acme/shop-cache`. It holds source files too. An empty builder then runs only the steps that changed. Omit to keep steps on the builder that ran them.
    pub fn cache(self, cache: impl Into<String>) -> Self { Self(self.0.with("cache", cache)) }
}

impl BurnRate {
    /// - `budget`: Fraction of the objective's error budget that can be used in both windows.
    pub fn new(name: impl Into<String>, budget: impl Into<f64>, short: impl Into<String>, long: impl Into<String>) -> Self { Self(Body::default().with("name", name).with("budget", budget).with("short", short).with("long", long)) }
    pub fn severity(self, severity: impl Into<Severity>) -> Self { Self(self.0.with("severity", severity)) }
}

impl CertificateAuthority {
    /// - `directory`: ACME directory URL over HTTPS.
    pub fn new(directory: impl Into<String>) -> Self { Self(Body::default().with("directory", directory)) }
    /// Account your team has at the authority. Google Trust Services and ZeroSSL issue to such accounts alone. Omit for an authority that asks for none.
    pub fn external_account(self, external_account: impl Into<ExternalAccount>) -> Self { Self(self.0.with("externalAccount", external_account)) }
}

impl Challenge {
    /// Answer at port 80 of the only entrance. It proves hostnames that lead there, and no wildcard.
    pub fn http() -> Self { Self(Body::of("http")) }
    /// Record in the zone of the hostname, or in the environment's where the engine cannot write the former. It also proves wildcards and names nobody can reach yet.
    pub fn dns() -> Self { Self(Body::of("dns")) }
}

impl ContinuousArchiving {
    /// - `keep`: How far back you can return, in whole days such as `14d`. The store also holds the full base backup this time starts from, which is older.
    pub fn new(keep: impl Into<String>) -> Self { Self(Body::default().with("keep", keep)) }
    /// Copies of whole servers from which a recovery starts, to replay the log from there.
    pub fn base_backups(self, base_backups: impl Into<BaseBackups>) -> Self { Self(self.0.with("baseBackups", base_backups)) }
    /// Recovery point objective (RPO): the longest time whose changes may be lost with a server. Defaults to 5 minutes. A server with new changes uploads its log at least this often, so a shorter time stores more files.
    pub fn recovery_point_objective(self, recovery_point_objective: impl Into<String>) -> Self { Self(self.0.with("recoveryPointObjective", recovery_point_objective)) }
}

impl Copies {
    /// Keys or object names that stay behind, such as `session:*`, as the app writes them.
    pub fn omit<Form>(self, omit: impl Elements<String, Form>) -> Self { Self(self.0.with_items("omit", omit)) }
}

impl DiskPlacement {
    pub fn resource_group(resource_group: impl Into<String>) -> Self { Self(Body::default().with("resourceGroup", resource_group)) }
    pub fn storage_pool(storage_pool: impl Into<String>) -> Self { Self(Body::default().with("storagePool", storage_pool)) }
}

impl DiskSlot {
    pub fn device(device: impl Into<String>) -> Self { Self(Body::default().with("device", device)) }
    pub fn lun(lun: impl Into<i64>) -> Self { Self(Body::default().with("lun", lun)) }
}

impl Docker {
    /// Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default.
    pub fn cpus(self, cpus: impl Into<i64>) -> Self { Self(self.0.with("cpus", cpus)) }
    /// Memory for the Linux guest on macOS. Omit to use Lima's default.
    pub fn memory(self, memory: impl Into<String>) -> Self { Self(self.0.with("memory", memory)) }
    /// Automatic Docker startup policy. Omit to start Docker on first use.
    pub fn start(self, start: impl Into<DockerStart>) -> Self { Self(self.0.with("start", start)) }
}

impl DockerfileDevelopment {
    /// - `sync`: Absolute path in the container by folder or file of the build context, relative to the repository root. The image is built without them, so an edit there leaves it alone. Manifests and lockfiles stay in the build, and an edit of one builds it again, as every other edit in the context does.
    pub fn new(sync: impl IntoIterator<Item = (impl Into<String>, impl Into<String>)>) -> Self { Self(Body::default().with_rows("sync", sync, Body::with_row)) }
    /// Stage with the dependencies and tools of development. Defaults to `target` of the Dockerfile.
    pub fn target(self, target: impl Into<String>) -> Self { Self(self.0.with("target", target)) }
}

impl Extension {
    pub fn version(name: impl Into<String>, version: impl Into<String>) -> Self { Self(Body::default().with("name", name).with("version", version)) }
}

impl ExternalAccount {
    /// - `id`: Key ID that the authority issued.
    /// - `key`: Name of the supplier secret that holds the MAC key issued with the ID, in base64url as the authority shows it.
    pub fn new(id: impl Into<String>, key: impl Into<String>) -> Self { Self(Body::default().with("id", id).with("key", key)) }
}

impl ExternalEndpoint {
    /// - `fields`: Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`. State `authority` as one or more certificates in PEM. Each program that connects gets them in a file.
    /// - `owner`: Who owns the data there.
    pub fn new(fields: impl Into<ExternalEndpointFields>, owner: impl Into<String>) -> Self { Self(Body::default().with("fields", fields).with("owner", owner)) }
    /// Supplier account the endpoint is expected in. `up` refuses a database server it finds in another one.
    pub fn account(self, account: impl Into<String>) -> Self { Self(self.0.with("account", account)) }
    /// What the engine may change in the database. The default `read` changes nothing there. `reconcile` brings the declared structure, extensions and settings to it with the login of this endpoint.
    pub fn schema(self, schema: impl Into<SchemaAuthority>) -> Self { Self(self.0.with("schema", schema)) }
}

impl ExternalEndpointFields {
    pub fn access_key_id(self, access_key_id: impl Into<Input>) -> Self { Self(self.0.with("accessKeyId", access_key_id)) }
    pub fn app(self, app: impl Into<Input>) -> Self { Self(self.0.with("app", app)) }
    pub fn audience(self, audience: impl Into<Input>) -> Self { Self(self.0.with("audience", audience)) }
    pub fn authority(self, authority: impl Into<Input>) -> Self { Self(self.0.with("authority", authority)) }
    pub fn bucket(self, bucket: impl Into<Input>) -> Self { Self(self.0.with("bucket", bucket)) }
    pub fn callback(self, callback: impl Into<Input>) -> Self { Self(self.0.with("callback", callback)) }
    pub fn client_id(self, client_id: impl Into<Input>) -> Self { Self(self.0.with("clientId", client_id)) }
    pub fn client_secret(self, client_secret: impl Into<Input>) -> Self { Self(self.0.with("clientSecret", client_secret)) }
    pub fn database(self, database: impl Into<Input>) -> Self { Self(self.0.with("database", database)) }
    pub fn discovery_url(self, discovery_url: impl Into<Input>) -> Self { Self(self.0.with("discoveryUrl", discovery_url)) }
    pub fn endpoint(self, endpoint: impl Into<Input>) -> Self { Self(self.0.with("endpoint", endpoint)) }
    pub fn force_path_style(self, force_path_style: impl Into<Input>) -> Self { Self(self.0.with("forcePathStyle", force_path_style)) }
    pub fn host(self, host: impl Into<Input>) -> Self { Self(self.0.with("host", host)) }
    pub fn issuer(self, issuer: impl Into<Input>) -> Self { Self(self.0.with("issuer", issuer)) }
    pub fn jwks_url(self, jwks_url: impl Into<Input>) -> Self { Self(self.0.with("jwksUrl", jwks_url)) }
    pub fn name(self, name: impl Into<Input>) -> Self { Self(self.0.with("name", name)) }
    pub fn password(self, password: impl Into<Input>) -> Self { Self(self.0.with("password", password)) }
    pub fn pool_url(self, pool_url: impl Into<Input>) -> Self { Self(self.0.with("poolUrl", pool_url)) }
    pub fn port(self, port: impl Into<Input>) -> Self { Self(self.0.with("port", port)) }
    pub fn prefix(self, prefix: impl Into<Input>) -> Self { Self(self.0.with("prefix", prefix)) }
    pub fn public_url(self, public_url: impl Into<Input>) -> Self { Self(self.0.with("publicUrl", public_url)) }
    pub fn read_url(self, read_url: impl Into<Input>) -> Self { Self(self.0.with("readUrl", read_url)) }
    pub fn region(self, region: impl Into<Input>) -> Self { Self(self.0.with("region", region)) }
    pub fn request_checksum_calculation(self, request_checksum_calculation: impl Into<Input>) -> Self { Self(self.0.with("requestChecksumCalculation", request_checksum_calculation)) }
    pub fn scopes(self, scopes: impl Into<Input>) -> Self { Self(self.0.with("scopes", scopes)) }
    pub fn secret_access_key(self, secret_access_key: impl Into<Input>) -> Self { Self(self.0.with("secretAccessKey", secret_access_key)) }
    pub fn store(self, store: impl Into<Input>) -> Self { Self(self.0.with("store", store)) }
    pub fn tls(self, tls: impl Into<Input>) -> Self { Self(self.0.with("tls", tls)) }
    pub fn url(self, url: impl Into<Input>) -> Self { Self(self.0.with("url", url)) }
    pub fn user(self, user: impl Into<Input>) -> Self { Self(self.0.with("user", user)) }
    pub fn value(self, value: impl Into<Input>) -> Self { Self(self.0.with("value", value)) }
}

impl Failover {
    /// Let the controller promote the standby that has the most, unless it lacks more of the write-ahead log (WAL) than this, such as `16 MB`. The commits it lacks are lost. What the writer wrote after its last known position is lost too, and this size does not count it.
    pub fn max_lag(max_lag: impl Into<String>) -> Self { Self(Body::default().with("maxLag", max_lag)) }
    /// Wait for a person to choose. The database takes no writes until then.
    pub fn manual() -> Self { Self(Body::of("manual")) }
    /// Let the controller promote a standby that has every commit an app was told of. It takes `synchronous`. While too few standbys answer to prove that, a person chooses.
    pub fn lossless() -> Self { Self(Body::of("lossless")) }
}

impl<Source> From<Source> for FileContent where Input: From<Source> {
    fn from(source: Source) -> Self { Self(Body::of(<Input>::from(source))) }
}

impl Heartbeat {
    /// - `endpoint`: External endpoint that accepts an HTTP POST and reports missed pings.
    /// - `every`: Minimum time between successful pings.
    pub fn new(endpoint: impl Into<String>, every: impl Into<String>) -> Self { Self(Body::default().with("endpoint", endpoint).with("every", every)) }
}

impl HostFile {
    pub fn new(content: impl Into<String>) -> Self { Self(Body::default().with("content", content)) }
    /// Permissions. Defaults to `0644`.
    pub fn mode(self, mode: impl Into<String>) -> Self { Self(self.0.with("mode", mode)) }
}

impl HostIdentity {
    /// Expected OpenSSH host public key.
    pub fn host_key(host_key: impl Into<String>) -> Self { Self(Body::default().with("hostKey", host_key)) }
    /// OpenSSH public key of the authority trusted to sign host certificates.
    pub fn host_authority(host_authority: impl Into<String>) -> Self { Self(Body::default().with("hostAuthority", host_authority)) }
}

impl Lifecycle {
    /// Time that open connections, such as WebSockets, may go on after a copy gets no new requests and before it is told to stop. It ends early once none is left. Defaults to the grace period of `stop`.
    pub fn drain(self, drain: impl Into<String>) -> Self { Self(self.0.with("drain", drain)) }
    /// Liveness probe. Its machine restarts the program after failures in a row, once its start is over. A probe that never passed restarts nothing. Ask the program alone. A probe that asks a database restarts the copies when the database is down, and belongs in `ready`. Local runs do not probe.
    pub fn live(self, live: impl Into<Live>) -> Self { Self(self.0.with("live", live)) }
    /// Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs.
    pub fn ready(self, ready: impl Into<Ready>) -> Self { Self(self.0.with("ready", ready)) }
    /// How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`.
    pub fn reload(self, reload: impl Into<Reload>) -> Self { Self(self.0.with("reload", reload)) }
    /// Shutdown signal and grace period.
    pub fn stop(self, stop: impl Into<Stop>) -> Self { Self(self.0.with("stop", stop)) }
}

impl Lifetime {
    /// Keep until explicitly removed.
    pub fn stable() -> Self { Self(Body::of("stable")) }
}

impl Limits {
    /// Maximum CPU allocation.
    pub fn cpus(self, cpus: impl Into<i64>) -> Self { Self(self.0.with("cpus", cpus)) }
    /// Maximum open file descriptors.
    pub fn files(self, files: impl Into<i64>) -> Self { Self(self.0.with("files", files)) }
    /// Maximum memory usage.
    pub fn memory(self, memory: impl Into<String>) -> Self { Self(self.0.with("memory", memory)) }
}

impl Live {
    /// Passes once an HTTP request answers.
    pub fn http(http: impl Into<String>) -> Self { Self(Body::default().with("http", http)) }
    /// Passes once the gRPC health service of the server answers `SERVING`.
    pub fn grpc(grpc: impl Into<String>) -> Self { Self(Body::default().with("grpc", grpc)) }
    /// Passes once a port accepts a connection.
    pub fn tcp(tcp: impl Into<i64>) -> Self { Self(Body::default().with("tcp", tcp)) }
    /// Passes once a command exits with success.
    pub fn exec<ExecForm>(exec: impl Elements<String, ExecForm>) -> Self { Self(Body::default().with_items("exec", exec)) }
    /// Time between two probes. Defaults to `10s`.
    pub fn every(self, every: impl Into<String>) -> Self { Self(self.0.with("every", every)) }
    /// Failures in a row before the restart. Defaults to 3.
    pub fn failures(self, failures: impl Into<i64>) -> Self { Self(self.0.with("failures", failures)) }
    /// Time one probe has to pass. Defaults to `2s`.
    pub fn within(self, within: impl Into<String>) -> Self { Self(self.0.with("within", within)) }
}

impl Liveness {
    /// Longest time between two `WATCHDOG=1` messages of the daemon to systemd, which restarts it after a longer silence.
    pub fn notify(notify: impl Into<String>) -> Self { Self(Body::default().with("notify", notify)) }
}

impl Logs {
    /// Maximum number of files including the active log. By default only the active log remains.
    pub fn max_files(self, max_files: impl Into<i64>) -> Self { Self(self.0.with("maxFiles", max_files)) }
    /// Log size before rotation. Defaults to 50 MB.
    pub fn max_size(self, max_size: impl Into<String>) -> Self { Self(self.0.with("maxSize", max_size)) }
}

impl MachineConnection {
    /// SSH algorithm preferences, ordered from most preferred to least preferred.
    pub fn algorithms(self, algorithms: impl Into<SshAlgorithms>) -> Self { Self(self.0.with("algorithms", algorithms)) }
    /// Expected SSH host key or certificate authority. Omit to record the host key on the first apply and require it on later connections.
    pub fn host(self, host: impl Into<HostIdentity>) -> Self { Self(self.0.with("host", host)) }
    /// SSH login identity. Defaults to the private key stored under the machine name.
    pub fn identity(self, identity: impl Into<SshIdentity>) -> Self { Self(self.0.with("identity", identity)) }
    /// Machine in this environment to use as an SSH jump host.
    pub fn jump(self, jump: impl Into<Machine>) -> Self { Self(self.0.with("jump", jump)) }
    /// Interval of inactivity before sending an SSH keepalive. Defaults to 15 seconds.
    pub fn keepalive(self, keepalive: impl Into<String>) -> Self { Self(self.0.with("keepalive", keepalive)) }
    /// SSH port on a provider's server. Defaults to 22. New servers listen on it from their first boot, on Hostinger only by a post-install script.
    pub fn port(self, port: impl Into<i64>) -> Self { Self(self.0.with("port", port)) }
    /// Use a private address reachable from the engine. Defaults to the kind a new server launches with. On a server that exists, a public address comes before a private one.
    pub fn private(self, private: impl Into<bool>) -> Self { Self(self.0.with("private", private)) }
    /// Maximum concurrent commands on the connection. Defaults to 10, the limit of an OpenSSH server that states none.
    pub fn sessions(self, sessions: impl Into<i64>) -> Self { Self(self.0.with("sessions", sessions)) }
    /// Timeout for connecting and authenticating. Defaults to 30 seconds.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", timeout)) }
    /// Consecutive unanswered keepalives before disconnecting. Defaults to 3.
    pub fn unanswered(self, unanswered: impl Into<i64>) -> Self { Self(self.0.with("unanswered", unanswered)) }
    /// Login on a provider's server. Defaults to `root`. AWS needs it stated. Azure, DigitalOcean and Google need one other than `root`, which Hostinger creates only by a post-install script.
    pub fn user(self, user: impl Into<String>) -> Self { Self(self.0.with("user", user)) }
}

impl Maintenance {
    /// - `opens`: Five-field cron expression in UTC, or with an IANA zone appended in brackets, such as `0 2 * * SUN [Europe/Vienna]`.
    /// - `within`: How long the window stays open. Work already dispatched finishes before another host starts.
    pub fn new(opens: impl Into<String>, within: impl Into<String>) -> Self { Self(Body::default().with("opens", opens).with("within", within)) }
}

impl Partitioning {
    /// Partitions by a time, with their bounds in UTC.
    ///
    /// - `every`: Time that one partition covers, such as `1 day` or `1 month`.
    pub fn time(every: impl Into<String>) -> PartitioningTime { PartitioningTime(Body::default().with("every", every)) }
    /// Partitions by a growing number.
    ///
    /// - `every`: How many numbers one partition covers.
    pub fn count(every: impl Into<i64>) -> PartitioningCount { PartitioningCount(Body::default().with("every", every)) }
}

impl PartitioningTime {
    /// Time for which partitions exist in advance. Defaults to four partitions, and to two days at least.
    pub fn ahead(self, ahead: impl Into<String>) -> Self { Self(self.0.with("ahead", ahead)) }
    /// Age at which a partition is dropped with its rows. Omit to keep all of them.
    pub fn keep(self, keep: impl Into<String>) -> Self { Self(self.0.with("keep", keep)) }
}

impl PartitioningCount {
    /// How many numbers partitions cover in advance. Defaults to four partitions.
    pub fn ahead(self, ahead: impl Into<i64>) -> Self { Self(self.0.with("ahead", ahead)) }
    /// How far behind the newest rows a partition is dropped with its rows. Omit to keep all of them.
    pub fn keep(self, keep: impl Into<i64>) -> Self { Self(self.0.with("keep", keep)) }
}

impl PostgresCopies {
    /// Tables whose rows stay behind, such as `audit.*`. The copy has them empty.
    pub fn omit<Form>(self, omit: impl Elements<String, Form>) -> Self { Self(self.0.with_items("omit", omit)) }
    /// Folder of SQL files relative to the application source. They run in name order in an isolated server before `omit` empties its tables, as an administrator from whom row-level security hides nothing.
    pub fn sanitize(self, sanitize: impl Into<String>) -> Self { Self(self.0.with("sanitize", sanitize)) }
}

impl PostgresLimits {
    /// Extra direct connections reserved beyond one per app replica. Defaults to one.
    pub fn reserved_connections(self, reserved_connections: impl Into<i64>) -> Self { Self(self.0.with("reservedConnections", reserved_connections)) }
    /// Part of the free disk for temporary files of queries, divided among the sessions. By default, all databases share half of it.
    pub fn temp_files(self, temp_files: impl Into<f64>) -> Self { Self(self.0.with("tempFiles", temp_files)) }
    /// Part of a table that may be unused space before maintenance rewrites it, beside its readers and writers. Defaults to 0.5.
    pub fn unused_space(self, unused_space: impl Into<f64>) -> Self { Self(self.0.with("unusedSpace", unused_space)) }
}

impl Process {
    /// Processes, containers and daemons that must be ready before this one starts. An app stands for its only process.
    pub fn after<Form>(self, after: impl Elements<ProgramReference, Form>) -> Self { Self(self.0.with_items("after", after)) }
    /// What the process answers on its port. Apps that name the process among their `resources` get a client with typed calls. By default they get its address alone.
    pub fn api(self, api: impl Into<Api>) -> Self { Self(self.0.with("api", api)) }
    /// CPUs requested and limited per replica, such as `2` or `0.5`. Omit for no limit.
    pub fn cpus(self, cpus: impl Into<f64>) -> Self { Self(self.0.with("cpus", cpus)) }
    /// Development server to run in place of `entry` under `up`, such as `["pnpm", "dev"]`. It gets edited files in place and reloads by itself. By default an edited version starts beside the running one and takes over once it is ready.
    pub fn develop<Form>(self, develop: impl Elements<String, Form>) -> Self { Self(self.0.with_items("develop", develop)) }
    /// Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command.
    pub fn entry<Form>(self, entry: impl Elements<String, Form>) -> Self { Self(self.0.with_items("entry", entry)) }
    /// Environment values for this process. These replace app environment values under the same variable names.
    pub fn env(self, name: impl Into<String>, value: impl Into<Input>) -> Self { Self(self.0.with_row("env", name, value)) }
    /// Files for this process, by absolute path in its container. These replace app files at the same path.
    pub fn files(self, name: impl Into<String>, value: impl Into<FileContent>) -> Self { Self(self.0.with_row("files", name, value)) }
    /// Number of GPUs required per replica. Omit to request none.
    pub fn gpus(self, gpus: impl Into<i64>) -> Self { Self(self.0.with("gpus", gpus)) }
    /// Files and folders whose changes run a release task again during development, relative to the repository root. By default every source file of the app counts.
    pub fn inputs<Form>(self, inputs: impl Elements<String, Form>) -> Self { Self(self.0.with_items("inputs", inputs)) }
    /// Readiness, liveness and shutdown behavior.
    pub fn keep(self, keep: impl Into<Lifecycle>) -> Self { Self(self.0.with("keep", keep)) }
    /// Memory requested and limited per replica. Omit for no limit.
    pub fn memory(self, memory: impl Into<String>) -> Self { Self(self.0.with("memory", memory)) }
    /// Named volumes by absolute path in the container.
    pub fn mounts(self, name: impl Into<String>, value: impl Into<Volume>) -> Self { Self(self.0.with_row("mounts", name, value)) }
    /// Listening port used by routes and readiness. Static file servers default to 8787. Tasks cannot listen on a port.
    pub fn port(self, port: impl Into<i64>) -> Self { Self(self.0.with("port", port)) }
    /// Run continuously, once per release, as a seed for a new database, on a schedule, or on request.
    pub fn run(self, run: impl Into<ProcessRun>) -> Self { Self(self.0.with("run", run)) }
    /// Time one run of a task may take before it is stopped and counts as failed. Omit for no limit. Continuous processes take none.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", timeout)) }
}

impl ProcessRun {
    pub fn seed(seed: impl Into<PostgresKey>) -> Self { Self(Body::default().with("seed", seed)) }
    pub fn schedule(schedule: impl Into<Schedule>) -> Self { Self(Body::default().with("schedule", schedule)) }
    pub fn continuous() -> Self { Self(Body::of("continuous")) }
    pub fn release() -> Self { Self(Body::of("release")) }
    pub fn manual() -> Self { Self(Body::of("manual")) }
}

impl ProgramFile {
    /// - `content`: Contents of the file. One private part makes all of it private.
    pub fn new(content: impl Into<Input>) -> Self { Self(Body::default().with("content", content)) }
    /// What the program needs when the contents change while it runs. Another path, owner or mode restarts it.
    pub fn change(self, change: impl Into<OnChange>) -> Self { Self(self.0.with("change", change)) }
    /// Permissions. Defaults to `0600` for private contents and `0644` for public ones.
    pub fn mode(self, mode: impl Into<String>) -> Self { Self(self.0.with("mode", mode)) }
    /// Owner as `user` or `user:group`, each by name or number. Defaults to the user the program runs as.
    pub fn owner(self, owner: impl Into<String>) -> Self { Self(self.0.with("owner", owner)) }
}

impl Rate {
    /// - `amount`: Amount in `currency`.
    /// - `currency`: Currency in which the supplier states its prices, such as `USD`.
    pub fn new(amount: impl Into<f64>, currency: impl Into<String>, per: impl Into<RatePeriod>) -> Self { Self(Body::default().with("amount", amount).with("currency", currency).with("per", per)) }
}

impl Readiness {
    /// The daemon notifies systemd when it is ready.
    pub fn notify() -> Self { Self(Body::of("notify")) }
}

impl Ready {
    /// Passes once an HTTP request answers.
    pub fn http(http: impl Into<String>) -> Self { Self(Body::default().with("http", http)) }
    /// Passes once the gRPC health service of the server answers `SERVING`.
    pub fn grpc(grpc: impl Into<String>) -> Self { Self(Body::default().with("grpc", grpc)) }
    /// Passes once a port accepts a connection.
    pub fn tcp(tcp: impl Into<i64>) -> Self { Self(Body::default().with("tcp", tcp)) }
    /// Passes once a command exits with success.
    pub fn exec<ExecForm>(exec: impl Elements<String, ExecForm>) -> Self { Self(Body::default().with_items("exec", exec)) }
    /// Time to become ready after a start. Defaults to `1m`.
    pub fn within(self, within: impl Into<String>) -> Self { Self(self.0.with("within", within)) }
}

impl Recovery {
    /// Report the loss and open an alert. A person decides on each act.
    pub fn manual() -> Self { Self(Body::of("manual")) }
}

impl RegistryConnection {
    /// HTTPS with a certificate of the authority in this PEM file, stated by its content.
    pub fn authority(authority: impl Into<String>) -> Self { Self(Body::default().with("authority", authority)) }
    /// Unencrypted HTTP, which also sends the registry's credential in the clear.
    pub fn http() -> Self { Self(Body::of("http")) }
}

impl Rehearsals {
    /// - `every`: Time between rehearsal attempts for each archive subject.
    /// - `fresh_for`: Time since the last successful rehearsal before the alert fires.
    pub fn new(every: impl Into<String>, fresh_for: impl Into<String>) -> Self { Self(Body::default().with("every", every).with("freshFor", fresh_for)) }
    /// Machine that runs disposable restorations. Defaults to the first shared store, or the first reachable machine in name order. Continuous archives are replayed on the disk of their own server.
    pub fn on(self, on: impl Into<Machine>) -> Self { Self(self.0.with("on", on)) }
    /// Maximum time for one rehearsal. Defaults to the interval between attempts.
    pub fn within(self, within: impl Into<String>) -> Self { Self(self.0.with("within", within)) }
}

impl ReleaseLimits {
    /// Probability with which a release that keeps the limits is never called worse. Defaults to 0.95.
    pub fn confidence(self, confidence: impl Into<f64>) -> Self { Self(self.0.with("confidence", confidence)) }
    /// Share of failed requests above that of the predecessor, such as 0.01.
    pub fn errors(self, errors: impl Into<f64>) -> Self { Self(self.0.with("errors", errors)) }
    /// Rise of the latency percentile over that of the predecessor, such as 0.2 for a fifth. No limit below the width of the buckets that count latencies can be kept.
    pub fn latency(self, latency: impl Into<f64>) -> Self { Self(self.0.with("latency", latency)) }
    /// Percentile that `latency` limits. Defaults to 0.95.
    pub fn percentile(self, percentile: impl Into<f64>) -> Self { Self(self.0.with("percentile", percentile)) }
    /// Restarts of copies that were ready before.
    pub fn restarts(self, restarts: impl Into<i64>) -> Self { Self(self.0.with("restarts", restarts)) }
}

impl Reload {
    /// Signal for its main process. Nothing reports when the program has handled it, so a readiness check right after it can still see the old state.
    pub fn signal(signal: impl Into<Signal>) -> Self { Self(Body::default().with("signal", signal)) }
    /// Command that reloads it and fails when it cannot.
    pub fn command<CommandForm>(command: impl Elements<String, CommandForm>) -> Self { Self(Body::default().with_items("command", command)) }
}

impl Renamed {
    pub fn converted(to: impl Into<String>, up: impl Into<String>, down: impl Into<String>) -> Self { Self(Body::default().with("to", to).with("up", up).with("down", down)) }
}

impl Replicas {
    pub fn each() -> Self { Self(Body::of("each")) }
}

impl Request {
    /// Another app's process, reached through its address.
    pub fn process(process: impl Into<ProcessReference>) -> Self { Self(Body::default().with("process", process)) }
}

impl Rollout {
    /// Watch every step, the last one included, before the release goes on.
    pub fn bake(self, bake: impl Into<Bake>) -> Self { Self(self.0.with("bake", bake)) }
    /// Growing parts of the copies, and of the visitors of a routed process, that the new version gets before it gets all, such as `[0.1, 0.5]`.
    pub fn steps<Form>(self, steps: impl Elements<f64, Form>) -> Self { Self(self.0.with_items("steps", steps)) }
    /// Copies that may run beyond the declared number meanwhile, as a share of it. By default every former copy stays until the last step has passed. At 0, one former copy stops before each new one starts.
    pub fn surge(self, surge: impl Into<f64>) -> Self { Self(self.0.with("surge", surge)) }
}

impl RouteTarget {
    pub fn identity() -> Self { Self(Body::of("identity")) }
}

impl ScalingTarget {
    /// Part of its CPU limit that a copy uses, at most 0.9.
    pub fn cpu(cpu: impl Into<f64>) -> Self { Self(Body::default().with("cpu", cpu)) }
    /// Part of its memory limit that a copy uses, at most 0.9.
    pub fn memory(memory: impl Into<f64>) -> Self { Self(Body::default().with("memory", memory)) }
    /// Requests per second that a copy gets.
    pub fn requests(requests: impl Into<f64>) -> Self { Self(Body::default().with("requests", requests)) }
    /// Age that the oldest job ready for the program may reach.
    pub fn queue_age(queue_age: impl Into<String>) -> Self { Self(Body::default().with("queueAge", queue_age)) }
}

impl Schedule {
    /// - `cron`: Five-field cron expression with an optional time zone, such as `0 2 * * * [Europe/Vienna]`. The default zone is UTC.
    pub fn new(cron: impl Into<String>) -> Self { Self(Body::default().with("cron", cron)) }
    /// Run the newest missed time, all missed times, or skip missed times.
    pub fn missed(self, missed: impl Into<MissedTimes>) -> Self { Self(self.0.with("missed", missed)) }
    /// Skip a run when another is active, wait for the earlier one, or allow both to run.
    pub fn overlap(self, overlap: impl Into<Overlap>) -> Self { Self(self.0.with("overlap", overlap)) }
}

impl SealedFileIdentity {
    /// - `file`: Identity file relative to the engine user's home directory.
    pub fn file(file: impl Into<String>) -> Self { Self(Body::default().with("file", file)) }
}

impl SecretSources {
    /// Program settings, build inputs, telemetry headers and alert destinations.
    pub fn application(self, application: impl Into<SecretSource>) -> Self { Self(self.0.with("application", application)) }
    /// Credentials of the store in `exchange`. Omit to use those of `state`.
    pub fn exchange(self, exchange: impl Into<SecretSource>) -> Self { Self(self.0.with("exchange", exchange)) }
    /// State store credentials and the `ZIRBANA_ROOT_KEY` identity.
    pub fn state(self, state: impl Into<SecretSource>) -> Self { Self(self.0.with("state", state)) }
    /// Machine keys, cloud and registry logins, archive and deletion credentials.
    pub fn suppliers(self, suppliers: impl Into<SecretSource>) -> Self { Self(self.0.with("suppliers", suppliers)) }
}

impl ServiceReload {
    /// Reload protocol of systemd 253 or later: `HUP`, answered by `RELOADING=1` and `READY=1`.
    pub fn notify() -> Self { Self(Body::of("notify")) }
}

impl SignalLimit {
    /// Maximum age from receipt.
    pub fn age(self, age: impl Into<String>) -> Self { Self(self.0.with("age", age)) }
    /// Maximum compressed bytes awaiting export per destination. Oldest deliveries drop first.
    pub fn backlog(self, backlog: impl Into<String>) -> Self { Self(self.0.with("backlog", backlog)) }
    /// Maximum total compressed payload bytes. Omit to limit by age alone.
    pub fn size(self, size: impl Into<String>) -> Self { Self(self.0.with("size", size)) }
}

impl SignalRetention {
    pub fn logs(self, logs: impl Into<SignalLimit>) -> Self { Self(self.0.with("logs", logs)) }
    pub fn metrics(self, metrics: impl Into<SignalLimit>) -> Self { Self(self.0.with("metrics", metrics)) }
    pub fn traces(self, traces: impl Into<SignalLimit>) -> Self { Self(self.0.with("traces", traces)) }
}

impl SshAlgorithms {
    pub fn cipher<Form>(self, cipher: impl Elements<String, Form>) -> Self { Self(self.0.with_items("cipher", cipher)) }
    pub fn compression<Form>(self, compression: impl Elements<String, Form>) -> Self { Self(self.0.with_items("compression", compression)) }
    pub fn host_key<Form>(self, host_key: impl Elements<String, Form>) -> Self { Self(self.0.with_items("hostKey", host_key)) }
    pub fn key_exchange<Form>(self, key_exchange: impl Elements<String, Form>) -> Self { Self(self.0.with_items("keyExchange", key_exchange)) }
    pub fn mac<Form>(self, mac: impl Elements<String, Form>) -> Self { Self(self.0.with_items("mac", mac)) }
}

impl Standbys {
    /// - `count`: Number of standbys. The instance takes one machine more, for the writer.
    pub fn new(count: impl Into<i64>) -> Self { Self(Body::default().with("count", count)) }
    /// How a standby takes the place of a lost writer. Defaults to `lossless` with `synchronous`, and to `manual` without it.
    pub fn failover(self, failover: impl Into<Failover>) -> Self { Self(self.0.with("failover", failover)) }
    /// Standbys that must have a commit on disk before the app hears that it succeeded, up to `count`. Defaults to 0, where no commit waits and the last ones can be lost with the writer. From 1 on, losing the writer loses no such commit, but writes wait while fewer standbys answer. State fewer than `count`, so that one can fail without stopping them.
    pub fn synchronous(self, synchronous: impl Into<i64>) -> Self { Self(self.0.with("synchronous", synchronous)) }
}

impl Stop {
    /// Initial shutdown signal. Defaults to `TERM` or the container image's stop signal.
    pub fn signal(self, signal: impl Into<Signal>) -> Self { Self(self.0.with("signal", signal)) }
    /// Grace period before forced termination. Defaults to 10 seconds.
    pub fn within(self, within: impl Into<String>) -> Self { Self(self.0.with("within", within)) }
}

impl Structure {
    /// - `folder`: SQL directory relative to the application source.
    pub fn new(folder: impl Into<String>) -> Self { Self(Body::default().with("folder", folder)) }
    /// Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused.
    pub fn allow(self, allow: impl Into<StructureAllow>) -> Self { Self(self.0.with("allow", allow)) }
    /// Longest time the app waits for a change of the schema. A change that finds no moment for its lock in that time tries again. Defaults to 3 seconds.
    pub fn lock_timeout(self, lock_timeout: impl Into<String>) -> Self { Self(self.0.with("lockTimeout", lock_timeout)) }
    /// Tables partitioned by range whose partitions are created ahead of time and dropped by age. The SQL directory declares the table without partitions.
    pub fn partitions(self, name: impl Into<String>, value: impl Into<Partitioning>) -> Self { Self(self.0.with_row("partitions", name, value)) }
    /// New names by the former identity of an object as a plan prints it, such as `public.orders.note` or `public.total(integer)`. While a release that knows the former name can still run, both names work. Several former names can lead to one, for environments at different releases. Entries can stay after the rename.
    pub fn renames(self, name: impl Into<String>, value: impl Into<Renamed>) -> Self { Self(self.0.with_row("renames", name, value)) }
}

impl StructureAllow {
    pub fn alter_column_type<Form>(self, alter_column_type: impl Elements<String, Form>) -> Self { Self(self.0.with_items("alter-column-type", alter_column_type)) }
    pub fn drop_column<Form>(self, drop_column: impl Elements<String, Form>) -> Self { Self(self.0.with_items("drop-column", drop_column)) }
    pub fn drop_schema<Form>(self, drop_schema: impl Elements<String, Form>) -> Self { Self(self.0.with_items("drop-schema", drop_schema)) }
    pub fn drop_sequence<Form>(self, drop_sequence: impl Elements<String, Form>) -> Self { Self(self.0.with_items("drop-sequence", drop_sequence)) }
    pub fn drop_table<Form>(self, drop_table: impl Elements<String, Form>) -> Self { Self(self.0.with_items("drop-table", drop_table)) }
    pub fn drop_type<Form>(self, drop_type: impl Elements<String, Form>) -> Self { Self(self.0.with_items("drop-type", drop_type)) }
    pub fn expose_rows<Form>(self, expose_rows: impl Elements<String, Form>) -> Self { Self(self.0.with_items("expose-rows", expose_rows)) }
    pub fn restart_sequence<Form>(self, restart_sequence: impl Elements<String, Form>) -> Self { Self(self.0.with_items("restart-sequence", restart_sequence)) }
}

impl Supervision {
    /// Maximum number of start attempts. Unlimited by default.
    pub fn attempts(self, attempts: impl Into<Attempts>) -> Self { Self(self.0.with("attempts", attempts)) }
    /// How its machine tells that the daemon hangs, and restarts it: a probe that has passed before, or the time after which systemd misses its notification. Ask the program alone, as a probe that asks a database restarts the daemon when the database is down. Local runs do not probe.
    pub fn live(self, live: impl Into<Liveness>) -> Self { Self(self.0.with("live", live)) }
    /// Readiness probe. A daemon is ready at startup by default.
    pub fn ready(self, ready: impl Into<Readiness>) -> Self { Self(self.0.with("ready", ready)) }
    /// How the daemon takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. `notify` needs `ready` to be `notify` as well.
    pub fn reload(self, reload: impl Into<ServiceReload>) -> Self { Self(self.0.with("reload", reload)) }
    /// Restart policy after exit. Daemons restart after failure by default.
    pub fn restart(self, restart: impl Into<Restart>) -> Self { Self(self.0.with("restart", restart)) }
    /// When it starts. Defaults to `automatic`, which is at login for user daemons and at boot for system daemons.
    pub fn start(self, start: impl Into<Start>) -> Self { Self(self.0.with("start", start)) }
    /// Shutdown signal and grace period.
    pub fn stop(self, stop: impl Into<Stop>) -> Self { Self(self.0.with("stop", stop)) }
}

impl SystemPackages {
    pub fn builder<Form>(self, builder: impl Elements<String, Form>) -> Self { Self(self.0.with_items("builder", builder)) }
    pub fn runtime<Form>(self, runtime: impl Elements<String, Form>) -> Self { Self(self.0.with_items("runtime", runtime)) }
}

impl Upkeep {
    /// Plain text files, keyed by absolute host path. Removing a path leaves its file in place.
    pub fn files(self, name: impl Into<String>, value: impl Into<HostFile>) -> Self { Self(self.0.with_row("files", name, value)) }
    /// Use a host firewall with the same SSH operators and public routes as the provider. Requires nftables and systemd.
    pub fn firewall(self, firewall: impl Into<bool>) -> Self { Self(self.0.with("firewall", firewall)) }
    /// Native package names to keep installed. Removing a name leaves its package installed.
    pub fn packages<Form>(self, packages: impl Elements<String, Form>) -> Self { Self(self.0.with_items("packages", packages)) }
    /// Kernel settings written to the running kernel and kept at boot. Removing a setting clears its boot declaration.
    pub fn sysctls(self, name: impl Into<String>, value: impl Into<String>) -> Self { Self(self.0.with_row("sysctls", name, value)) }
}

impl VolumeAccess {
    /// Let programs on several machines read one published version. Programs change to another version one copy after the other.
    pub fn versions(versions: impl Into<VolumeVersions>) -> Self { Self(Body::default().with("versions", versions)) }
    /// Keep the programs that mount the volume on one machine.
    pub fn single_machine() -> Self { Self(Body::of("single-machine")) }
    /// Let programs on several machines read and write.
    pub fn shared() -> Self { Self(Body::of("shared")) }
}

impl VolumeVersions {
    /// - `keep`: Time to keep a version after its last use, such as `30d`.
    pub fn new(keep: impl Into<String>) -> Self { Self(Body::default().with("keep", keep)) }
}

impl ProcessHandle {
    /// Address in a definition, or why no single one belongs to this handle. A request without a name has one within an app, as in `api.select(&db).address()`.
    pub fn address(&self) -> std::io::Result<String> { self.0.requested_address() }
}

impl ProcessHandle<Named> {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
}

impl<Name> ProcessHandle<Name> {
    pub fn host(&self) -> Expression<Public> { self.0.output("host") }
    pub fn port(&self) -> Expression<Public> { self.0.output("port") }
    pub fn public_url(&self) -> Expression<Public> { self.0.output("publicUrl") }
    pub fn url(&self) -> Expression<Public> { self.0.output("url") }
}

impl From<&App> for ProcessHandle {
    fn from(owner: &App) -> Self { Self(owner.0.only_child("processes", "process", "web")) }
}

impl From<App> for ProcessHandle {
    fn from(owner: App) -> Self { (&owner).into() }
}

impl Selection<App> for str {
    type Selected = ProcessHandle<Named>;

    fn select(&self, owner: &App) -> ProcessHandle<Named> { ProcessHandle(owner.0.child("process", self)) }
}

impl Selection<App> for String {
    type Selected = ProcessHandle<Named>;

    fn select(&self, owner: &App) -> ProcessHandle<Named> { ProcessHandle(owner.0.child("process", self)) }
}

impl Acme {
    /// Certificate authority to order from. Defaults to Let's Encrypt.
    pub fn authority(self, authority: impl Into<CertificateAuthority>) -> Self { Self(self.0.with("authority", authority)) }
    /// How the authority sees that a hostname is yours. Defaults to `dns` for wildcards and beside a second entrance, and to `http` otherwise. Beside a wildcard, every hostname in a zone at its provider takes `dns` too.
    pub fn challenge(self, challenge: impl Into<Challenge>) -> Self { Self(self.0.with("challenge", challenge)) }
    /// Certificate profile that the authority offers. At Let's Encrypt, `shortlived` stands for certificates that last six days. Omit for the authority's default.
    pub fn profile(self, profile: impl Into<String>) -> Self { Self(self.0.with("profile", profile)) }
}

impl Alert {
    /// Judge the growth of a counter per second in place of its value.
    pub fn rate(self, rate: impl Into<bool>) -> Self { Self(self.0.with("rate", rate)) }
    /// Service whose series the rule judges. Defaults to every service of the environment.
    pub fn service(self, service: impl Into<String>) -> Self { Self(self.0.with("service", service)) }
    /// Severity for receiver routing. Defaults to warning.
    pub fn severity(self, severity: impl Into<Severity>) -> Self { Self(self.0.with("severity", severity)) }
}

impl AlertReceiver {
    /// Lowest severity to send to this receiver. Defaults to info.
    pub fn minimum(self, minimum: impl Into<Severity>) -> Self { Self(self.0.with("minimum", minimum)) }
    /// Time allowed for one delivery attempt. Defaults to the monitoring timeout.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", timeout)) }
}

impl AlertWebhook {
    /// Request headers and the variable names that supply their values.
    pub fn headers(self, name: impl Into<String>, value: impl Into<String>) -> Self { Self(self.0.with_row("headers", name, value)) }
}

impl AlertPagerDuty {
    /// Override the PagerDuty Events API v2 enqueue URL.
    pub fn endpoint(self, endpoint: impl Into<String>) -> Self { Self(self.0.with("endpoint", endpoint)) }
}

impl Openapi {
    /// Command that prints the document as JSON. It runs on your computer in the app's folder with the settings of the process, and `generate` writes what it prints into `document`. By default the file stays as you wrote it.
    pub fn print<Form>(self, print: impl Elements<String, Form>) -> Self { Self(self.0.with_items("print", print)) }
}

impl App {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::resource_options! {}
    /// Environment variables for every process of this app.
    pub fn env(self, name: impl Into<String>, value: impl Into<Input>) -> Self { Self(self.0.with_row("env", name, value)) }
    /// Files for every process of this app, by absolute path in its container. State the contents alone, or beside an owner and a mode.
    pub fn files(self, name: impl Into<String>, value: impl Into<FileContent>) -> Self { Self(self.0.with_row("files", name, value)) }
    /// Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process.
    pub fn processes(self, name: impl Into<String>, value: impl Into<Process>) -> Self { Self(self.0.with_row("processes", name, value)) }
    /// Resource and process requests keyed by the names the app uses to access them.
    pub fn resources(self, name: impl Into<String>, value: impl Into<AppResourcesValue>) -> Self { Self(self.0.with_row("resources", name, value).declaring("resources")) }
    /// Values the app reads by key, each with the type of its value. An environment can override them.
    pub fn settings(self, name: impl Into<String>, value: impl Into<Input<Unnamed>>) -> Self { Self(self.0.with_row("settings", name, value).declaring("settings")) }
    /// Take a part of it for another place: a request or a setting by its handle, or a process by its name.
    pub fn select<Part: Selection<Self> + ?Sized>(&self, part: &Part) -> Part::Selected { part.select(self) }
}

declaration::parts! { App: Postgres, Bucket, Cache, Kv, Stream, Queue<Named>, Queue<Unnamed>, Receive, Identity, Setting<Private>, Setting<Public> }

impl Backend {
    /// Builders of images and the steps they share. An environment can state its own. By default, images are built on the machines that run them.
    pub fn builds(self, builds: impl Into<Builds>) -> Self { Self(self.0.with("builds", builds)) }
    /// How a code host promotes revisions and manages previews for this backend.
    pub fn delivery(self, delivery: impl Into<github::Delivery>) -> Self { Self(self.0.with("delivery", delivery)) }
    /// Store through which environments of other backends read what this one grants. Defaults to `state`. State the same one in each backend that grants or uses.
    pub fn exchange(self, exchange: impl Into<Store>) -> Self { Self(self.0.with("exchange", exchange)) }
    /// Default hosted services by resource category. Named environments can override individual categories.
    pub fn hosted<Form>(self, hosted: impl Elements<HostedService, Form>) -> Self { Self(self.0.with_items("hosted", hosted)) }
    /// Encrypted network that the machines of each environment join. An environment can state its own.
    pub fn mesh(self, mesh: impl Into<Mesh>) -> Self { Self(self.0.with("mesh", mesh)) }
    /// Registries that need another connection than HTTPS with a publicly trusted certificate, by the host that images name. `apply` sets up the Docker of each machine for them, and `up` that of this computer.
    pub fn registries(self, name: impl Into<String>, value: impl Into<RegistryConnection>) -> Self { Self(self.0.with_row("registries", name, value)) }
    /// Repository that receives images built from this definition and the source of each, such as `ghcr.io/acme/shop`. An environment can name its own.
    pub fn registry(self, registry: impl Into<String>) -> Self { Self(self.0.with("registry", registry)) }
    /// Default sources for application values, supplier credentials and state credentials. Each unspecified scope uses the process environment.
    pub fn secrets(self, secrets: impl Into<SecretSources>) -> Self { Self(self.0.with("secrets", secrets)) }
    /// Existing dedicated store for remote state. A bucket must support conditional object writes and be separate from the backup bucket.
    pub fn state(self, state: impl Into<Store>) -> Self { Self(self.0.with("state", state)) }
    /// Maximum duration of an engine operation, measured from command start. Omit to use the caller's deadlines and cancellation.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", timeout)) }
    /// Apps defined in this backend. Named environments run every app by default.
    pub fn apps<Form>(self, apps: impl Elements<App, Form>) -> Self { Self(self.0.with_items("apps", apps).declaring("apps")) }
    /// Named deployment environments, such as staging and production.
    pub fn environments<Form>(self, environments: impl Elements<Environment, Form>) -> Self { Self(self.0.with_items("environments", environments).declaring("environments")) }
    /// Configuration for running the backend on the development computer.
    pub fn local(self, local: impl Into<Local>) -> Self { Self(self.0.with("local", local).declaring("local")) }
    /// Default OpenTelemetry export destination for application processes.
    pub fn telemetry(self, telemetry: impl Into<Telemetry>) -> Self { Self(self.0.with("telemetry", telemetry).declaring("telemetry")) }
}

impl Backups {
    /// Neon project of its own, stated as `neon.postgres`, in which previews and checkouts start within seconds. `backup create --sanitized` loads the sanitized archives of each PostgreSQL server into a branch there, and each preview or checkout is a branch of that one, which shares its storage. State another project than the one of an environment, as a key for Neon reaches a whole project. Omit to load archives into each preview and checkout.
    pub fn branches(self, branches: impl Into<HostedService>) -> Self { Self(self.0.with("branches", branches)) }
    /// Archive every change of each PostgreSQL server on your machines, to return to any moment within `keep`. State `schedule` beside it, as sanitized archives and moves to another major version or supplier start from copies of single databases. Hosted servers have the recovery of their supplier. Omit to return to scheduled and requested copies alone.
    pub fn continuous(self, continuous: impl Into<ContinuousArchiving>) -> Self { Self(self.0.with("continuous", continuous)) }
    /// Distinct credential used to remove expired archives and unfinished uploads. Omit to keep them all.
    pub fn deletion(self, deletion: impl Into<ArchiveDeletion>) -> Self { Self(self.0.with("deletion", deletion)) }
    /// Duration of the object lock placed on every completed archive, starting at upload. It leaves out the files of `continuous`, as pgBackRest locks none. A default retention of the bucket locks those too.
    pub fn lock(self, lock: impl Into<String>) -> Self { Self(self.0.with("lock", lock)) }
    /// Sanitized archives to make while the engine keeps running, from which checkouts and previews start. They hold the resources that state `copies`. Machines make those of their own data, and a controller those of PostgreSQL at a supplier, on a temporary copy of the server there. Omit to make them on request.
    pub fn sanitized(self, sanitized: impl Into<BackupSchedule>) -> Self { Self(self.0.with("sanitized", sanitized)) }
    /// Copies to take while the engine keeps running, one of each database, key-value store, bucket and volume. Omit to take copies on request.
    pub fn schedule(self, schedule: impl Into<BackupSchedule>) -> Self { Self(self.0.with("schedule", schedule)) }
}

impl Node {
    crate::package! {}
    /// Install the dependencies of a pnpm workspace's root too, for a build that runs tools declared there. npm, Yarn and Bun always install them.
    pub fn include_workspace_root(self, include_workspace_root: impl Into<bool>) -> Self { Self(self.0.with("includeWorkspaceRoot", include_workspace_root)) }
}

impl Python {
    crate::package! {}
}

impl Dotnet {
    crate::package! {}
}

impl Rust {
    crate::package! {}
    /// Cargo binary to build, and to run in a process without an `entry`. Omit to build every binary of the crate.
    pub fn bin(self, bin: impl Into<String>) -> Self { Self(self.0.with("bin", bin)) }
}

impl Ssh {
    /// SSH port. Defaults to 22.
    pub fn port(self, port: impl Into<i64>) -> Self { Self(self.0.with("port", port)) }
    /// SSH username. Defaults to `root`.
    pub fn user(self, user: impl Into<String>) -> Self { Self(self.0.with("user", user)) }
}

impl Cluster {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::resource_options! {}
    /// Existing namespace for the objects of this environment. Omit to create one named after the backend and the environment.
    pub fn namespace(self, namespace: impl Into<String>) -> Self { Self(self.0.with("namespace", namespace)) }
}

impl Kubernetes {
    /// Context of the kubeconfig. Omit to use its current context.
    pub fn context(self, context: impl Into<String>) -> Self { Self(self.0.with("context", context)) }
    /// Source ranges of connections that leave the cluster. Databases and firewalls outside it admit these ranges. With a range of a declared network, its programs reach the machines there at private addresses.
    pub fn egress<Form>(self, egress: impl Elements<String, Form>) -> Self { Self(self.0.with_items("egress", egress)) }
}

impl K3s {
    /// Machines that run workloads alone.
    pub fn agents<Form>(self, agents: impl Elements<Machine, Form>) -> Self { Self(self.0.with_items("agents", agents)) }
    /// IPv4 range of the pods, of which each member takes a `/24`. It overlaps no network that the members reach. A cluster keeps the range it started with.
    pub fn pods(self, pods: impl Into<String>) -> Self { Self(self.0.with("pods", pods)) }
    /// IPv4 range of the services. It overlaps no network that the members reach. A cluster keeps the range it started with.
    pub fn services(self, services: impl Into<String>) -> Self { Self(self.0.with("services", services)) }
    /// Further options of K3s for every member, by their names in its configuration file, such as `kube-apiserver-arg`. K3s checks their values when a member starts, and only logs a warning for a name it does not know. The engine refuses the options it sets itself. By default, `disable` leaves out Traefik and the load balancer of K3s.
    pub fn settings<Form>(self, name: impl Into<String>, value: impl Elements<SettingValue, Form>) -> Self { Self(self.0.with_row_items("settings", name, value)) }
}

impl Collection {
    /// Time between samples on each machine.
    pub fn every(self, every: impl Into<String>) -> Self { Self(self.0.with("every", every)) }
    /// How long each collecting machine and the team's stores keep observations, and how many bytes of them.
    pub fn keep(self, keep: impl Into<SignalRetention>) -> Self { Self(self.0.with("keep", keep)) }
    /// Receivers on machines of the environment that each hold the whole history. Commands and apps use the first one that answers. Omit when an external telemetry receiver stores the team's history.
    pub fn stores<Form>(self, stores: impl Elements<ObservationStore, Form>) -> Self { Self(self.0.with_items("stores", stores).declaring("stores")) }
}

impl Container {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    pub fn host(&self) -> Expression<Public> { self.0.output("host") }
    pub fn port_output(&self) -> Expression<Public> { self.0.output("port") }
    pub fn public_url(&self) -> Expression<Public> { self.0.output("publicUrl") }
    pub fn url(&self) -> Expression<Public> { self.0.output("url") }
    crate::origin! {}
    crate::resource_options! {}
    /// Processes, containers and daemons that must be ready before this one starts. An app stands for its only process.
    pub fn after<Form>(self, after: impl Elements<ProgramReference, Form>) -> Self { Self(self.0.with_items("after", after)) }
    /// Command arguments replacing the image's default command. The image entry point still runs.
    pub fn command<Form>(self, command: impl Elements<String, Form>) -> Self { Self(self.0.with_items("command", command)) }
    /// CPUs requested and limited for this container. Omit for no limit.
    pub fn cpus(self, cpus: impl Into<f64>) -> Self { Self(self.0.with("cpus", cpus)) }
    /// Environment variables passed to the container.
    pub fn env(self, name: impl Into<String>, value: impl Into<Input>) -> Self { Self(self.0.with_row("env", name, value)) }
    /// Files for the container, by absolute path. State the contents alone, or beside an owner and a mode.
    pub fn files(self, name: impl Into<String>, value: impl Into<FileContent>) -> Self { Self(self.0.with_row("files", name, value)) }
    /// Readiness and shutdown settings.
    pub fn keep(self, keep: impl Into<Lifecycle>) -> Self { Self(self.0.with("keep", keep)) }
    /// Refuse a routed replacement that would have to stop the running container before its successor is ready.
    pub fn keep_running(self, keep_running: impl Into<bool>) -> Self { Self(self.0.with("keepRunning", keep_running)) }
    /// Container removal policy. Defaults to `stable`.
    pub fn lifetime(self, lifetime: impl Into<Lifetime>) -> Self { Self(self.0.with("lifetime", lifetime)) }
    /// Rotation policy for Docker's `json-file` logging driver.
    pub fn logs(self, logs: impl Into<Logs>) -> Self { Self(self.0.with("logs", logs)) }
    /// Memory requested and limited for this container. Omit for no limit.
    pub fn memory(self, memory: impl Into<String>) -> Self { Self(self.0.with("memory", memory)) }
    /// Named volumes by absolute path in the container.
    pub fn mounts(self, name: impl Into<String>, value: impl Into<Volume>) -> Self { Self(self.0.with_row("mounts", name, value)) }
    /// Listening port used by routes and readiness.
    pub fn port(self, port: impl Into<i64>) -> Self { Self(self.0.with("port", port)) }
    /// Run continuously or create a fresh container on request.
    pub fn run(self, run: impl Into<ContainerRun>) -> Self { Self(self.0.with("run", run)) }
    /// Time an on-demand container may run before it is stopped.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", timeout)) }
}

impl Daemon {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::origin! {}
    crate::resource_options! {}
    /// Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest.
    pub fn after<Form>(self, after: impl Elements<ProgramReference, Form>) -> Self { Self(self.0.with_items("after", after)) }
    /// Executable source. Defaults to a program already installed on the host.
    pub fn binary(self, binary: impl Into<Binary>) -> Self { Self(self.0.with("binary", binary)) }
    /// Working directory. Defaults to the engine directory for the service's scope.
    pub fn cwd(self, cwd: impl Into<String>) -> Self { Self(self.0.with("cwd", cwd)) }
    /// Process environment. The default `PATH` is used unless overridden here.
    pub fn env(self, name: impl Into<String>, value: impl Into<Input>) -> Self { Self(self.0.with_row("env", name, value)) }
    /// Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change.
    pub fn files(self, name: impl Into<String>, value: impl Into<FileContent>) -> Self { Self(self.0.with_row("files", name, value)) }
    /// Startup, restart, readiness, liveness and shutdown settings.
    pub fn keep(self, keep: impl Into<Supervision>) -> Self { Self(self.0.with("keep", keep)) }
    /// Resource limits for the daemon.
    pub fn limits(self, limits: impl Into<Limits>) -> Self { Self(self.0.with("limits", limits)) }
    /// File limits for launchd on macOS. Omit on Linux, where the journal controls retention.
    pub fn logs(self, logs: impl Into<Logs>) -> Self { Self(self.0.with("logs", logs)) }
    /// Run the command to completion on a calendar instead of running as a continuous service.
    pub fn schedule(self, schedule: impl Into<Schedule>) -> Self { Self(self.0.with("schedule", schedule)) }
    /// Service manager scope. Defaults to the user scope locally and system scope in named environments.
    pub fn scope(self, scope: impl Into<Scope>) -> Self { Self(self.0.with("scope", scope)) }
    /// Time a scheduled command may run before it is stopped.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", timeout)) }
    /// Username for a system service. Defaults to `root`.
    pub fn user(self, user: impl Into<String>) -> Self { Self(self.0.with("user", user)) }
}

impl Disk {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::origin! {}
    crate::resource_options! {}
    /// Credential variable prefix for a detached disk. Omit to use the account selected by `on`, which an attached disk always does.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// Keep the disk in the machine's location without attaching it.
    pub fn detached(self, detached: impl Into<bool>) -> Self { Self(self.0.with("detached", detached)) }
    /// Filesystem to mount at boot and grow on the attached Linux machine. A blank new disk gets this filesystem. An existing filesystem keeps its data and must have this type.
    pub fn filesystem(self, filesystem: impl Into<DiskFilesystem>) -> Self { Self(self.0.with("filesystem", filesystem)) }
    pub fn placement(self, placement: impl Into<DiskPlacement>) -> Self { Self(self.0.with("placement", placement)) }
    /// Capacity. Required for a new disk. A larger size grows the disk.
    pub fn size(self, size: impl Into<String>) -> Self { Self(self.0.with("size", size)) }
    pub fn slot(self, slot: impl Into<DiskSlot>) -> Self { Self(self.0.with("slot", slot)) }
    /// Snapshot whose contents a new disk starts with.
    pub fn snapshot(self, snapshot: impl Into<DiskSnapshot>) -> Self { Self(self.0.with("snapshot", snapshot)) }
    /// Type of a new disk. Omit for `gp3` at AWS, `Standard_LRS` at Azure and `pd-standard` at Google Cloud.
    pub fn kind(self, kind: impl Into<DiskKind>) -> Self { Self(self.0.with("kind", kind).declaring("kind")) }
}

impl DiskKind {
    /// Provisioned IOPS, for a type that takes them.
    pub fn iops(self, iops: impl Into<i64>) -> Self { Self(self.0.with("iops", iops)) }
    /// Provisioned throughput in MiB per second, or MB per second at Azure, for a type that takes it.
    pub fn throughput(self, throughput: impl Into<i64>) -> Self { Self(self.0.with("throughput", throughput)) }
}

impl DiskSnapshot {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::origin! {}
    crate::resource_options! {}
    /// Credential variable prefix for a snapshot that a machine locates. Omit to use the account selected by `source`. A snapshot of a disk is in the account of the disk.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl Environment {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    /// Apps to run in this environment. Omit to run every app in the backend. An empty list runs none, beside the containers and daemons.
    pub fn apps<Form>(self, apps: impl Elements<App, Form>) -> Self { Self(self.0.with_items("apps", apps)) }
    /// BigQuery table that receives the Cloud Billing export of each Google Cloud project, by project ID. `cost` reads the charges of the project there.
    pub fn billing_exports(self, name: impl Into<String>, value: impl Into<String>) -> Self { Self(self.0.with_row("billingExports", name, value)) }
    /// Builders and shared steps of this environment. What it leaves out comes from the backend's `builds`.
    pub fn builds(self, builds: impl Into<Builds>) -> Self { Self(self.0.with("builds", builds)) }
    /// Hosted service overrides by resource category. Categories omitted here inherit the backend defaults.
    pub fn hosted<Form>(self, hosted: impl Elements<HostedService, Form>) -> Self { Self(self.0.with_items("hosted", hosted)) }
    /// Label added to route subdomains so environments can share a DNS zone.
    pub fn label(self, label: impl Into<String>) -> Self { Self(self.0.with("label", label)) }
    /// Recurring window for security and Docker updates and the reboots they require.
    pub fn maintenance(self, maintenance: impl Into<Maintenance>) -> Self { Self(self.0.with("maintenance", maintenance)) }
    /// Encrypted network that the machines of this environment join. Defaults to the backend's `mesh`.
    pub fn mesh(self, mesh: impl Into<Mesh>) -> Self { Self(self.0.with("mesh", mesh)) }
    /// SSH source CIDRs for host and provider firewalls. A network with its own operators uses those instead.
    pub fn operators<Form>(self, operators: impl Elements<String, Form>) -> Self { Self(self.0.with_items("operators", operators)) }
    /// Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default.
    pub fn postgres(self, name: impl Into<String>, value: impl Into<SettingValue>) -> Self { Self(self.0.with_row("postgres", name, value)) }
    /// What controllers do when a machine is lost. State `manual` to leave each act to a person.
    pub fn recovery(self, recovery: impl Into<Recovery>) -> Self { Self(self.0.with("recovery", recovery)) }
    /// Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`.
    pub fn registry(self, registry: impl Into<String>) -> Self { Self(self.0.with("registry", registry)) }
    /// Secret source overrides for this environment, inheriting other scopes from the backend.
    pub fn secrets(self, secrets: impl Into<SecretSources>) -> Self { Self(self.0.with("secrets", secrets)) }
    /// Overrides for default self-hosted service implementations.
    pub fn self_hosted<Form>(self, self_hosted: impl Elements<SelfHostedService, Form>) -> Self { Self(self.0.with_items("selfHosted", self_hosted)) }
    /// Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it.
    pub fn zone(self, zone: impl Into<Zone>) -> Self { Self(self.0.with("zone", zone)) }
    /// Public addresses owned independently of any machine.
    pub fn addresses<Form>(self, addresses: impl Elements<ReservedAddress, Form>) -> Self { Self(self.0.with_items("addresses", addresses).declaring("addresses")) }
    /// Limits on stored metrics, which `telemetry alert` judges.
    pub fn alerts<Form>(self, alerts: impl Elements<Alert, Form>) -> Self { Self(self.0.with_items("alerts", alerts).declaring("alerts")) }
    /// Destination and schedule of recovery copies of databases, key-value stores, buckets, and volumes.
    pub fn backup(self, backup: impl Into<Backups>) -> Self { Self(self.0.with("backup", backup).declaring("backup")) }
    /// Kubernetes clusters available to processes of this environment.
    pub fn clusters<Form>(self, clusters: impl Elements<Cluster, Form>) -> Self { Self(self.0.with_items("clusters", clusters).declaring("clusters")) }
    /// Collect metrics, container output and service journals on each machine continuously. Alerts, objectives over requests, limits of a rollout and ranges of copies by use collect them by themselves.
    pub fn collection(self, collection: impl Into<Collection>) -> Self { Self(self.0.with("collection", collection).declaring("collection")) }
    /// Containers deployed in this environment.
    pub fn containers<Form>(self, containers: impl Elements<Container, Form>) -> Self { Self(self.0.with_items("containers", containers).declaring("containers")) }
    /// Programs to run under the host service manager.
    pub fn daemons<Form>(self, daemons: impl Elements<Daemon, Form>) -> Self { Self(self.0.with_items("daemons", daemons).declaring("daemons")) }
    /// Disks owned independently of any machine.
    pub fn disks<Form>(self, disks: impl Elements<Disk, Form>) -> Self { Self(self.0.with_items("disks", disks).declaring("disks")) }
    /// Objects that environments of other backends can use.
    pub fn grants<Form>(self, grants: impl Elements<Grant, Form>) -> Self { Self(self.0.with_items("grants", grants).declaring("grants")) }
    /// Images captured from machines.
    pub fn images<Form>(self, images: impl Elements<MachineImage, Form>) -> Self { Self(self.0.with_items("images", images).declaring("images")) }
    /// Entrances that receive the requests for all routes in this environment.
    pub fn ingress(self, ingress: impl Into<Ingress>) -> Self { Self(self.0.with("ingress", ingress).declaring("ingress")) }
    /// Named service instances that can serve requests from more than one app.
    pub fn instances<Form>(self, instances: impl Elements<Instance, Form>) -> Self { Self(self.0.with_items("instances", instances).declaring("instances")) }
    /// Machines that the engine orders while the others lack room, and retires once the work fits without them.
    pub fn machine_pools<Form>(self, machine_pools: impl Elements<MachinePool, Form>) -> Self { Self(self.0.with_items("machinePools", machine_pools).declaring("machinePools")) }
    /// Machines available to this environment. Each machine belongs to one environment.
    pub fn machines<Form>(self, machines: impl Elements<Machine, Form>) -> Self { Self(self.0.with_items("machines", machines).declaring("machines")) }
    /// Placement, lifetime, and default rules of unattended monitoring.
    pub fn monitoring(self, monitoring: impl Into<Monitoring>) -> Self { Self(self.0.with("monitoring", monitoring).declaring("monitoring")) }
    /// Private address spaces, subnet membership and static routes. Each network has its own routing table.
    pub fn networks<Form>(self, networks: impl Elements<Vpc, Form>) -> Self { Self(self.0.with_items("networks", networks).declaring("networks")) }
    /// Shares of probes or requests that have to be answered well, and their burn rate rules.
    pub fn objectives<Form>(self, objectives: impl Elements<Objective, Form>) -> Self { Self(self.0.with_items("objectives", objectives).declaring("objectives")) }
    /// Settings of one app that differ here, and the objects its requests are bound to.
    pub fn overrides<Form>(self, overrides: impl Elements<Override, Form>) -> Self { Self(self.0.with_items("overrides", overrides).declaring("overrides")) }
    /// Explicit workload and service placement rules. Omit a rule to let the engine choose placement.
    pub fn place<Form>(self, place: impl Elements<Place, Form>) -> Self { Self(self.0.with_items("place", place).declaring("place")) }
    /// Prometheus endpoints to scrape while observing the environment.
    pub fn prometheus<Form>(self, prometheus: impl Elements<Scrape, Form>) -> Self { Self(self.0.with_items("prometheus", prometheus).declaring("prometheus")) }
    /// Destinations for environment alerts, routed by severity. The last declaration of a receiver name takes effect.
    pub fn receivers<Form>(self, receivers: impl Elements<AlertReceiver, Form>) -> Self { Self(self.0.with_items("receivers", receivers).declaring("receivers")) }
    /// Recorded machines to retire explicitly. Removing a machine from `machines` leaves it in place.
    pub fn retire_machines<Form>(self, retire_machines: impl Elements<RetireMachine, Form>) -> Self { Self(self.0.with_items("retireMachines", retire_machines).declaring("retireMachines")) }
    /// Explicit hostname and path mappings for app processes, containers, and identity endpoints.
    pub fn routes<Form>(self, routes: impl Elements<Route, Form>) -> Self { Self(self.0.with_items("routes", routes).declaring("routes")) }
    /// Filesystems that several machines of this environment mount over NFS.
    pub fn shared_filesystems<Form>(self, shared_filesystems: impl Elements<SharedFilesystem, Form>) -> Self { Self(self.0.with_items("sharedFilesystems", shared_filesystems).declaring("sharedFilesystems")) }
    /// Copies of disks.
    pub fn snapshots<Form>(self, snapshots: impl Elements<DiskSnapshot, Form>) -> Self { Self(self.0.with_items("snapshots", snapshots).declaring("snapshots")) }
    /// Override the telemetry collector for this environment.
    pub fn telemetry(self, telemetry: impl Into<Telemetry>) -> Self { Self(self.0.with("telemetry", telemetry).declaring("telemetry")) }
    /// Named storage mounted by processes, containers and service instances.
    pub fn volumes<Form>(self, volumes: impl Elements<Volume, Form>) -> Self { Self(self.0.with_items("volumes", volumes).declaring("volumes")) }
}

impl Gateway {
    /// Namespace of the gateway. Defaults to the one with the objects of this environment.
    pub fn namespace(self, namespace: impl Into<String>) -> Self { Self(self.0.with("namespace", namespace)) }
}

impl Grant {
    /// What they can do with the data. Defaults to `read`.
    pub fn access(self, access: impl Into<Access>) -> Self { Self(self.0.with("access", access)) }
    /// Fields they can read. Omit to grant the whole connection, which a request of another backend needs. A process or container gives its `publicUrl`, a machine its `host`.
    pub fn fields<Form>(self, fields: impl Elements<Property, Form>) -> Self { Self(self.0.with_items("fields", fields)) }
}

impl Probe {
    /// Machine that runs this probe. Defaults to the machine that probes routes.
    pub fn on(self, on: impl Into<Machine>) -> Self { Self(self.0.with("on", on)) }
    /// Maximum time to wait for an answer. Defaults to the check interval.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", timeout)) }
}

impl Requests {
    /// Time within which an answer is good, such as `300ms`. Omit to count failures alone.
    pub fn within(self, within: impl Into<String>) -> Self { Self(self.0.with("within", within)) }
}

impl Ingress {
    /// Address ranges of proxies and load balancers in front of the entrances. Apps get the address and scheme of a visitor from what these forward. The same headers from anybody else are dropped. Omit when visitors connect directly.
    pub fn trusted_proxies<Form>(self, trusted_proxies: impl Elements<String, Form>) -> Self { Self(self.0.with_items("trustedProxies", trusted_proxies)) }
    /// Time to live for managed DNS records, in seconds. Amazon Route 53, Cloud DNS, Azure DNS and DigitalOcean need one.
    pub fn ttl(self, ttl: impl Into<i64>) -> Self { Self(self.0.with("ttl", ttl)) }
    /// Account that orders the certificates of public routes, and of private routes in a zone at its provider. Omit to answer public routes over HTTP. The environment's own authority issues to all other private routes.
    pub fn certificates(self, certificates: impl Into<Acme>) -> Self { Self(self.0.with("certificates", certificates).declaring("certificates")) }
}

impl Instance {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::origin! {}
    crate::resource_options! {}
    /// CPUs requested and limited for the self-hosted server. Omit for no limit.
    pub fn cpus(self, cpus: impl Into<f64>) -> Self { Self(self.0.with("cpus", cpus)) }
    /// Hosted service that runs this instance. Omit to use the hosted service of the environment or backend for the category, or a machine.
    pub fn hosted(self, hosted: impl Into<HostedService>) -> Self { Self(self.0.with("hosted", hosted)) }
    /// Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider.
    pub fn major(self, major: impl Into<i64>) -> Self { Self(self.0.with("major", major)) }
    /// Memory requested and limited for the self-hosted server. Omit for its default allocation.
    pub fn memory(self, memory: impl Into<String>) -> Self { Self(self.0.with("memory", memory)) }
    /// Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. A PostgreSQL instance takes a named queue whose receiving app has no database.
    pub fn serves<Form>(self, serves: impl Elements<InstanceServesItem, Form>) -> Self { Self(self.0.with_items("serves", serves)) }
    /// Startup settings of the selected self-hosted engine. PostgreSQL settings replace environment values of the same name.
    pub fn settings(self, name: impl Into<String>, value: impl Into<SettingValue>) -> Self { Self(self.0.with_row("settings", name, value)) }
    /// More PostgreSQL servers that repeat every change of this one. One of them can take its place when it is lost, and they answer the reads of apps that state `maxStaleness`. Each keeps its data on a machine of its own, so leave out `hosted` and `volume`. A development computer runs one server without them. Omit to run one server.
    pub fn standbys(self, standbys: impl Into<Standbys>) -> Self { Self(self.0.with("standbys", standbys)) }
    /// Named volume for the self-hosted server's data directory.
    pub fn volume(self, volume: impl Into<Volume>) -> Self { Self(self.0.with("volume", volume)) }
}

impl Expiring {
    /// Start the time again at each new connection from outside the container's network. By default the time runs out regardless of use.
    pub fn renew(self, renew: impl Into<bool>) -> Self { Self(self.0.with("renew", renew)) }
}

impl Local {
    /// Docker startup and macOS Linux guest settings.
    pub fn docker(self, docker: impl Into<Docker>) -> Self { Self(self.0.with("docker", docker)) }
    /// Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default.
    pub fn postgres(self, name: impl Into<String>, value: impl Into<SettingValue>) -> Self { Self(self.0.with_row("postgres", name, value)) }
    /// Source of application values on this computer. Omit to inherit the backend's application source.
    pub fn secrets(self, secrets: impl Into<SecretSource>) -> Self { Self(self.0.with("secrets", secrets)) }
    /// Overrides for default self-hosted service implementations on the development computer.
    pub fn self_hosted<Form>(self, self_hosted: impl Elements<SelfHostedService, Form>) -> Self { Self(self.0.with_items("selfHosted", self_hosted)) }
    /// Containers to run on the development computer.
    pub fn containers<Form>(self, containers: impl Elements<Container, Form>) -> Self { Self(self.0.with_items("containers", containers).declaring("containers")) }
    /// Programs to run under the development computer's service manager.
    pub fn daemons<Form>(self, daemons: impl Elements<Daemon, Form>) -> Self { Self(self.0.with_items("daemons", daemons).declaring("daemons")) }
    /// Named local service instances. Individual requests without an assignment get their own instance.
    pub fn instances<Form>(self, instances: impl Elements<Instance, Form>) -> Self { Self(self.0.with_items("instances", instances).declaring("instances")) }
    /// Settings of one app that differ here, and the objects its requests are bound to.
    pub fn overrides<Form>(self, overrides: impl Elements<Override, Form>) -> Self { Self(self.0.with_items("overrides", overrides).declaring("overrides")) }
    /// Named volumes held by the development computer's Docker engine.
    pub fn volumes<Form>(self, volumes: impl Elements<Volume, Form>) -> Self { Self(self.0.with_items("volumes", volumes).declaring("volumes")) }
}

impl Machine {
    crate::origin! {}
    crate::resource_options! {}
    /// Boot disk for a new AWS, Azure, Google Cloud or Incus machine.
    pub fn boot(self, boot: impl Into<BootDisk>) -> Self { Self(self.0.with("boot", boot)) }
    /// SSH login, authentication, host verification, routing, and connection settings.
    pub fn connection(self, connection: impl Into<MachineConnection>) -> Self { Self(self.0.with("connection", connection)) }
    /// Place that fails as a whole, such as a building or a rack. Copies and standbys are spread over machines whose sites differ. Defaults to the zone or region that the supplier names. Over SSH it is unknown until you state it.
    pub fn site(self, site: impl Into<String>) -> Self { Self(self.0.with("site", site)) }
    pub fn upkeep(self, upkeep: impl Into<Upkeep>) -> Self { Self(self.0.with("upkeep", upkeep)) }
}

impl<Origin> Machine<Origin> {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    pub fn host(&self) -> Expression<Public> { self.0.output("host") }
}

impl MachineImage {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::origin! {}
    crate::resource_options! {}
}

impl MachinePool {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::resource_options! {}
    /// Boot disk of each member at AWS, Azure, Google Cloud or Incus.
    pub fn boot(self, boot: impl Into<BootDisk>) -> Self { Self(self.0.with("boot", boot)) }
    /// SSH login, authentication, host verification, routing, and connection settings of each member.
    pub fn connection(self, connection: impl Into<MachineConnection>) -> Self { Self(self.0.with("connection", connection)) }
    /// Members to keep while the work fits without them. Defaults to none.
    pub fn min(self, min: impl Into<i64>) -> Self { Self(self.0.with("min", min)) }
    /// Place that fails as a whole and holds every member, such as a building. Defaults to the zone or region that the supplier names for each.
    pub fn site(self, site: impl Into<String>) -> Self { Self(self.0.with("site", site)) }
    /// Most that all members may cost together. The engine then orders no member without a known price in this currency. Omit to limit their number alone.
    pub fn spend(self, spend: impl Into<Rate>) -> Self { Self(self.0.with("spend", spend)) }
    /// Time for which the work has to fit without a member before it leaves. Defaults to 10 minutes.
    pub fn stabilization(self, stabilization: impl Into<String>) -> Self { Self(self.0.with("stabilization", stabilization)) }
    pub fn upkeep(self, upkeep: impl Into<Upkeep>) -> Self { Self(self.0.with("upkeep", upkeep)) }
}

impl Monitoring {
    /// Default rules to disable. A metric alert can also replace a default rule by name.
    pub fn disabled<Form>(self, disabled: impl Elements<DefaultAlert, Form>) -> Self { Self(self.0.with_items("disabled", disabled)) }
    /// Ping an external uptime receiver after a successful evaluation.
    pub fn heartbeat(self, heartbeat: impl Into<Heartbeat>) -> Self { Self(self.0.with("heartbeat", heartbeat)) }
    /// Time to keep recovered alerts and their evidence. Omit for 90 days.
    pub fn keep(self, keep: impl Into<String>) -> Self { Self(self.0.with("keep", keep)) }
    /// Machine that probes routes and objectives from outside their entrances. Omit to use the first shared store that is no entrance and answers, or the first other machine in name order.
    pub fn probe_from(self, probe_from: impl Into<Machine>) -> Self { Self(self.0.with("probeFrom", probe_from)) }
    /// Restore scheduled copies into disposable instances, and with `continuous` replay each PostgreSQL server to its newest instant beside it. Reports stale rehearsals.
    pub fn rehearsals(self, rehearsals: impl Into<Rehearsals>) -> Self { Self(self.0.with("rehearsals", rehearsals)) }
}

impl Nat {
    crate::origin! {}
    crate::resource_options! {}
    /// Allocated, unassigned public IPv4 addresses of the provider account. DigitalOcean takes one, Azure up to 16. Omit to let the provider choose.
    pub fn addresses<Form>(self, addresses: impl Elements<String, Form>) -> Self { Self(self.0.with_items("addresses", addresses)) }
    /// Size of a DigitalOcean gateway, required for a new one. The other providers sell no sizes.
    pub fn size(self, size: impl Into<i64>) -> Self { Self(self.0.with("size", size)) }
    /// Range of another subnet that holds the AWS gateway and has its own way to the internet. State it for a subnet in a constrained Availability Zone, where AWS supports no gateway.
    pub fn uplink(self, uplink: impl Into<String>) -> Self { Self(self.0.with("uplink", uplink)) }
}

impl Objective {
    pub fn alerts<Form>(self, alerts: impl Elements<BurnRate, Form>) -> Self { Self(self.0.with_items("alerts", alerts)) }
}

impl Otlp {
    /// Transport for this signal. Inherits the collector protocol when omitted.
    pub fn protocol(self, protocol: impl Into<OtlpProtocol>) -> Self { Self(self.0.with("protocol", protocol)) }
}

impl Override {
    /// Objects this backend does not create, by the app's resource key: one on the server that serves the app, one another environment grants, or an endpoint elsewhere.
    pub fn resources(self, name: impl Into<String>, value: impl Into<OverrideResourcesValue>) -> Self { Self(self.0.with_row("resources", name, value)) }
    /// How a new release takes over from the one that runs. By default all its copies start, get every visitor once they are ready, and the former ones stop.
    pub fn rollout(self, rollout: impl Into<Rollout>) -> Self { Self(self.0.with("rollout", rollout)) }
    /// Values that replace those of the app's settings under the same keys, each of the same type.
    pub fn settings(self, name: impl Into<String>, value: impl Into<Input>) -> Self { Self(self.0.with_row("settings", name, value)) }
}

impl Place {
    /// CPUs requested and limited per replica of a process here. Omit to use what the process states for every environment.
    pub fn cpus(self, cpus: impl Into<f64>) -> Self { Self(self.0.with("cpus", cpus)) }
    /// GPUs required per replica of a process here. Omit to use what the process states for every environment.
    pub fn gpus(self, gpus: impl Into<i64>) -> Self { Self(self.0.with("gpus", gpus)) }
    /// Memory requested and limited per replica of a process here. Omit to use what the process states for every environment.
    pub fn memory(self, memory: impl Into<String>) -> Self { Self(self.0.with("memory", memory)) }
    /// Eligible machines and machine pools, or one cluster for a process or a volume. Omit to use every machine in the environment that is reserved for nothing else, and its machine pools for a continuous process that keeps no data on a machine. An instance with `hosted` takes no machine. One with `standbys` takes one more than their `count`.
    pub fn on<Form>(self, on: impl Elements<PlaceOnItem, Form>) -> Self { Self(self.0.with_items("on", on)) }
    /// Copies of a continuous process, as a count or as a range that follows its use. Defaults to 1. Other workloads support one copy, and a PostgreSQL instance has `standbys`. Hosted services manage their own replicas.
    pub fn replicas(self, replicas: impl Into<Replicas>) -> Self { Self(self.0.with("replicas", replicas)) }
    /// Existing Kubernetes service in the namespace that leads to this process from now on. The engine changes nothing of it but the pods it selects, and gives it back once the process or this field leaves.
    pub fn service(self, service: impl Into<String>) -> Self { Self(self.0.with("service", service)) }
}

impl Autoscale {
    /// Time for which fewer copies have to suffice before any stops. Defaults to 5 minutes. More copies start at once.
    pub fn stabilization(self, stabilization: impl Into<String>) -> Self { Self(self.0.with("stabilization", stabilization)) }
}

impl Postgres {
    crate::resource_options! {}
    /// How to make a sanitized copy of this database. State `{}` to copy it unchanged. Omit to keep its rows where they are, so a copy starts with the schema and seeds.
    pub fn copies(self, copies: impl Into<PostgresCopies>) -> Self { Self(self.0.with("copies", copies)) }
    /// PostgreSQL extensions to install. List each extension once, by its name or with one version.
    pub fn extensions<Form>(self, extensions: impl Elements<Extension, Form>) -> Self { Self(self.0.with_items("extensions", extensions)) }
    /// Limits for this database's use of its PostgreSQL server.
    pub fn limits(self, limits: impl Into<PostgresLimits>) -> Self { Self(self.0.with("limits", limits)) }
    /// How old the data may be that `readUrl` returns, such as `10s`. Standbys at most this far behind the writer then answer, and the writer where there is none. A read can miss a commit from just before it. Omit to read from the writer.
    pub fn max_staleness(self, max_staleness: impl Into<String>) -> Self { Self(self.0.with("maxStaleness", max_staleness)) }
    /// Folder of named SQL statements relative to the app. Generation describes them in an isolated PostgreSQL database and writes a typed function for each.
    pub fn queries(self, queries: impl Into<String>) -> Self { Self(self.0.with("queries", queries)) }
    /// Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration.
    pub fn settings(self, name: impl Into<String>, value: impl Into<SettingValue>) -> Self { Self(self.0.with_row("settings", name, value)) }
    /// Desired schema, specified by a SQL folder path or a schema configuration with renames, allowed changes and partitions.
    pub fn structure(self, structure: impl Into<PostgresStructure>) -> Self { Self(self.0.with("structure", structure)) }
}

impl<Origin> Postgres<Origin> {
    /// Address in a definition, or why no single one belongs to this handle. A request without a name has one within an app, as in `api.select(&db).address()`.
    pub fn address(&self) -> std::io::Result<String> { self.0.requested_address() }
    pub fn authority(&self) -> Expression<Public> { self.0.output("authority") }
    pub fn database(&self) -> Expression<Public> { self.0.output("database") }
    pub fn host(&self) -> Expression<Public> { self.0.output("host") }
    pub fn password(&self) -> Expression<Private> { self.0.output("password") }
    pub fn pool_url(&self) -> Expression<Private> { self.0.output("poolUrl") }
    pub fn port(&self) -> Expression<Public> { self.0.output("port") }
    pub fn read_url(&self) -> Expression<Private> { self.0.output("readUrl") }
    pub fn tls(&self) -> Expression<Public> { self.0.output("tls") }
    pub fn url(&self) -> Expression<Private> { self.0.output("url") }
    pub fn user(&self) -> Expression<Public> { self.0.output("user") }
}

impl Bucket {
    crate::resource_options! {}
    /// What a sanitized copy of these objects leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty.
    pub fn copies(self, copies: impl Into<Copies>) -> Self { Self(self.0.with("copies", copies)) }
    /// Expire objects after this many whole days. Omit to keep objects until deleted.
    pub fn expire(self, expire: impl Into<String>) -> Self { Self(self.0.with("expire", expire)) }
    /// Keep app credentials from deleting or replacing stored objects. Each stays held until `expire`, for 36,500 days at most, even after `lock` is turned off. Defaults to `false`.
    pub fn lock(self, lock: impl Into<bool>) -> Self { Self(self.0.with("lock", lock)) }
    /// Web origins, such as `https://shop.example.com`, whose pages can read and write objects with a signed URL. Omit to answer no page.
    pub fn origins<Form>(self, origins: impl Elements<String, Form>) -> Self { Self(self.0.with_items("origins", origins)) }
    /// Allow object reads without credentials to everybody who reaches the store. On a machine that is its private addresses alone. Defaults to `false`.
    pub fn public(self, public: impl Into<bool>) -> Self { Self(self.0.with("public", public)) }
}

impl<Origin> Bucket<Origin> {
    /// Address in a definition, or why no single one belongs to this handle. A request without a name has one within an app, as in `api.select(&db).address()`.
    pub fn address(&self) -> std::io::Result<String> { self.0.requested_address() }
    pub fn access_key_id(&self) -> Expression<Public> { self.0.output("accessKeyId") }
    pub fn authority(&self) -> Expression<Public> { self.0.output("authority") }
    pub fn bucket(&self) -> Expression<Public> { self.0.output("bucket") }
    pub fn endpoint(&self) -> Expression<Public> { self.0.output("endpoint") }
    pub fn force_path_style(&self) -> Expression<Public> { self.0.output("forcePathStyle") }
    pub fn region(&self) -> Expression<Public> { self.0.output("region") }
    pub fn request_checksum_calculation(&self) -> Expression<Public> { self.0.output("requestChecksumCalculation") }
    pub fn secret_access_key(&self) -> Expression<Private> { self.0.output("secretAccessKey") }
    pub fn tls(&self) -> Expression<Public> { self.0.output("tls") }
}

impl Cache {
    crate::resource_options! {}
}

impl<Origin> Cache<Origin> {
    /// Address in a definition, or why no single one belongs to this handle. A request without a name has one within an app, as in `api.select(&db).address()`.
    pub fn address(&self) -> std::io::Result<String> { self.0.requested_address() }
    pub fn authority(&self) -> Expression<Public> { self.0.output("authority") }
    pub fn host(&self) -> Expression<Public> { self.0.output("host") }
    pub fn password(&self) -> Expression<Private> { self.0.output("password") }
    pub fn port(&self) -> Expression<Public> { self.0.output("port") }
    pub fn prefix(&self) -> Expression<Public> { self.0.output("prefix") }
    pub fn tls(&self) -> Expression<Public> { self.0.output("tls") }
    pub fn url(&self) -> Expression<Private> { self.0.output("url") }
    pub fn user(&self) -> Expression<Public> { self.0.output("user") }
}

impl Kv {
    crate::resource_options! {}
    /// What a sanitized copy of these keys leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty.
    pub fn copies(self, copies: impl Into<Copies>) -> Self { Self(self.0.with("copies", copies)) }
}

impl<Origin> Kv<Origin> {
    /// Address in a definition, or why no single one belongs to this handle. A request without a name has one within an app, as in `api.select(&db).address()`.
    pub fn address(&self) -> std::io::Result<String> { self.0.requested_address() }
    pub fn authority(&self) -> Expression<Public> { self.0.output("authority") }
    pub fn host(&self) -> Expression<Public> { self.0.output("host") }
    pub fn password(&self) -> Expression<Private> { self.0.output("password") }
    pub fn port(&self) -> Expression<Public> { self.0.output("port") }
    pub fn prefix(&self) -> Expression<Public> { self.0.output("prefix") }
    pub fn tls(&self) -> Expression<Public> { self.0.output("tls") }
    pub fn url(&self) -> Expression<Private> { self.0.output("url") }
    pub fn user(&self) -> Expression<Public> { self.0.output("user") }
}

impl Stream {
    /// Address in a definition, or why no single one belongs to this handle. A request without a name has one within an app, as in `api.select(&db).address()`.
    pub fn address(&self) -> std::io::Result<String> { self.0.requested_address() }
    pub fn app(&self) -> Expression<Public> { self.0.output("app") }
    pub fn name(&self) -> Expression<Public> { self.0.output("name") }
    pub fn pool_url(&self) -> Expression<Private> { self.0.output("poolUrl") }
    pub fn store(&self) -> Expression<Public> { self.0.output("store") }
    pub fn tls(&self) -> Expression<Public> { self.0.output("tls") }
    pub fn url(&self) -> Expression<Private> { self.0.output("url") }
    crate::resource_options! {}
    /// The app's PostgreSQL request it publishes from. Omit to use the app's only PostgreSQL request.
    pub fn database(self, database: impl Into<PostgresKey>) -> Self { Self(self.0.with("database", database)) }
    /// Entries stored together in one partition. `keep` and `size` remove whole partitions. Defaults to 200,000.
    pub fn entries_per_partition(self, entries_per_partition: impl Into<i64>) -> Self { Self(self.0.with("entriesPerPartition", entries_per_partition)) }
    /// Time to keep an entry, read or not. Defaults to 7 days.
    pub fn keep(self, keep: impl Into<String>) -> Self { Self(self.0.with("keep", keep)) }
    /// Type of each record's payload, which the generated connection of each app carries. Without one, a payload is any JSON value.
    pub fn message(self, message: impl Into<serde_json::Value>) -> Self { Self(self.0.with("message", message)) }
    /// Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit.
    pub fn size(self, size: impl Into<String>) -> Self { Self(self.0.with("size", size)) }
}

impl<Name> Queue<Name> {
    /// Address in a definition, or why no single one belongs to this handle. A request without a name has one within an app, as in `api.select(&db).address()`.
    pub fn address(&self) -> std::io::Result<String> { self.0.requested_address() }
    pub fn name(&self) -> Expression<Public> { self.0.output("name") }
    pub fn pool_url(&self) -> Expression<Private> { self.0.output("poolUrl") }
    pub fn store(&self) -> Expression<Public> { self.0.output("store") }
    pub fn tls(&self) -> Expression<Public> { self.0.output("tls") }
    pub fn url(&self) -> Expression<Private> { self.0.output("url") }
    crate::resource_options! {}
    /// The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one.
    pub fn database(self, database: impl Into<PostgresKey>) -> Self { Self(self.0.with("database", database)) }
    /// Time to keep a job after it completes or fails. Defaults to 7 days. Dead letters also wait for alert delivery or manual release.
    pub fn keep(self, keep: impl Into<String>) -> Self { Self(self.0.with("keep", keep)) }
    /// Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value.
    pub fn message(self, message: impl Into<serde_json::Value>) -> Self { Self(self.0.with("message", message)) }
}

impl Receive {
    /// Address in a definition, or why no single one belongs to this handle. A request without a name has one within an app, as in `api.select(&db).address()`.
    pub fn address(&self) -> std::io::Result<String> { self.0.requested_address() }
    pub fn name(&self) -> Expression<Public> { self.0.output("name") }
    pub fn pool_url(&self) -> Expression<Private> { self.0.output("poolUrl") }
    pub fn store(&self) -> Expression<Public> { self.0.output("store") }
    pub fn tls(&self) -> Expression<Public> { self.0.output("tls") }
    pub fn url(&self) -> Expression<Private> { self.0.output("url") }
    /// The app's PostgreSQL request for processing jobs. State it when the app has more than one.
    pub fn database(self, database: impl Into<PostgresKey>) -> Self { Self(self.0.with("database", database)) }
}

impl Identity {
    /// Address in a definition, or why no single one belongs to this handle. A request without a name has one within an app, as in `api.select(&db).address()`.
    pub fn address(&self) -> std::io::Result<String> { self.0.requested_address() }
    pub fn audience(&self) -> Expression<Public> { self.0.output("audience") }
    pub fn callback_output(&self) -> Expression<Public> { self.0.output("callback") }
    pub fn client_id(&self) -> Expression<Public> { self.0.output("clientId") }
    pub fn client_secret(&self) -> Expression<Private> { self.0.output("clientSecret") }
    pub fn discovery_url(&self) -> Expression<Public> { self.0.output("discoveryUrl") }
    pub fn issuer(&self) -> Expression<Public> { self.0.output("issuer") }
    pub fn jwks_url(&self) -> Expression<Public> { self.0.output("jwksUrl") }
    pub fn scopes(&self) -> Expression<Public> { self.0.output("scopes") }
    pub fn tls(&self) -> Expression<Public> { self.0.output("tls") }
    /// Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE.
    pub fn callback(self, callback: impl Into<String>) -> Self { Self(self.0.with("callback", callback)) }
}

impl ReservedAddress {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::origin! {}
    crate::resource_options! {}
    /// Credential variable prefix for a detached address. Omit to use the account selected by `on`, which an attached address always does.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// Reserve the address in the machine's location without assigning it.
    pub fn detached(self, detached: impl Into<bool>) -> Self { Self(self.0.with("detached", detached)) }
    /// Address family of a new address. Defaults to IPv4.
    pub fn family(self, family: impl Into<AddressFamily>) -> Self { Self(self.0.with("family", family)) }
    /// Provider network interface ID. Specify it when the machine has no unique primary interface.
    pub fn interface(self, interface: impl Into<String>) -> Self { Self(self.0.with("interface", interface)) }
    /// Azure resource group for the public address. Omit elsewhere.
    pub fn resource_group(self, resource_group: impl Into<String>) -> Self { Self(self.0.with("resourceGroup", resource_group)) }
}

impl RetireMachine {
    /// What becomes of its disks. DigitalOcean, Hostinger and Incus delete the root disk with the server, so state `delete` there.
    pub fn storage(self, storage: impl Into<StorageDisposition>) -> Self { Self(self.0.with("storage", storage)) }
}

impl Route {
    crate::resource_options! {}
    /// Edge network that publishes the route without opening a port of an entrance. Every public route of one hostname states the same edge.
    pub fn edge(self, edge: impl Into<cloudflare::Tunnel>) -> Self { Self(self.0.with("edge", edge)) }
    /// URL path prefix that matches the path and its descendants. Defaults to `/`.
    pub fn path(self, path: impl Into<String>) -> Self { Self(self.0.with("path", path)) }
    /// Subdomain within the DNS zone. `*` answers for every name one level below the zone that no other route names, and `*.eu` for those below `eu`. Defaults to the zone apex for workloads and `auth` for identity.
    pub fn subdomain(self, subdomain: impl Into<String>) -> Self { Self(self.0.with("subdomain", subdomain)) }
    /// Time the reverse proxy waits for an upstream response. Omit for no limit.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", timeout)) }
    /// Who the route answers. `public` publishes its hostname in the DNS zone. `private` answers over HTTPS at port 8443 of the addresses the entrances have in the environment's networks, and a DNS zone at its provider leads the hostname there.
    pub fn visibility(self, visibility: impl Into<Visibility>) -> Self { Self(self.0.with("visibility", visibility)) }
    /// DNS zone override for this route. Defaults to the environment's zone.
    pub fn zone(self, zone: impl Into<Zone>) -> Self { Self(self.0.with("zone", zone)) }
}

impl Scrape {
    /// Stable name for this endpoint within the service. Defaults to its host, port and path.
    pub fn instance(self, instance: impl Into<String>) -> Self { Self(self.0.with("instance", instance)) }
    /// Maximum response size to ingest from this endpoint. Defaults to 16 MiB.
    pub fn maximum(self, maximum: impl Into<String>) -> Self { Self(self.0.with("maximum", maximum)) }
    /// Time allowed for one scrape before recording the endpoint as unavailable. Defaults to the backend's `timeout`, then to one minute.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", timeout)) }
}

impl OpenBao {
    /// Namespace containing the mount.
    pub fn namespace(self, namespace: impl Into<String>) -> Self { Self(self.0.with("namespace", namespace)) }
    /// Variable holding the OpenBao token. Omit to read `BAO_TOKEN`.
    pub fn token(self, token: impl Into<String>) -> Self { Self(self.0.with("token", token)) }
    /// Version number. Omit to read the current entry.
    pub fn version(self, version: impl Into<i64>) -> Self { Self(self.0.with("version", version)) }
}

impl SharedFilesystem {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::resource_options! {}
}

impl Files {
    /// Source project that builds the files to serve.
    pub fn from_(self, from_: impl Into<Base>) -> Self { Self(self.0.with("from", from_)) }
}

impl Dockerfile {
    /// Build context relative to the repository root. Defaults to the Dockerfile's folder.
    pub fn context(self, context: impl Into<String>) -> Self { Self(self.0.with("context", context)) }
    /// Further inputs by the name that `FROM` and `COPY --from` read. A name the Dockerfile uses for an image or a stage takes its place.
    pub fn contexts(self, name: impl Into<String>, value: impl Into<BuildContext>) -> Self { Self(self.0.with_row("contexts", name, value)) }
    /// What `up` builds and which source it keeps outside the image. By default each edit builds the image.
    pub fn develop(self, develop: impl Into<DockerfileDevelopment>) -> Self { Self(self.0.with("develop", develop)) }
    /// Build arguments read by `ARG` instructions. They take what is known before anything starts, such as settings and public URLs. Everyone who can read the image can read them, so mount a private value in `secrets`.
    pub fn env(self, name: impl Into<String>, value: impl Into<Input<Public>>) -> Self { Self(self.0.with_row("env", name, value)) }
    /// Private values by the ID that `RUN --mount=type=secret` reads. The image keeps none of them. A `secret` without a name reads the entry with the name of the ID.
    pub fn secrets(self, name: impl Into<String>, value: impl Into<Input<Unnamed>>) -> Self { Self(self.0.with_row("secrets", name, value)) }
    /// Dockerfile stage to export. Defaults to the final stage.
    pub fn target(self, target: impl Into<String>) -> Self { Self(self.0.with("target", target)) }
}

impl SshAgent {
    /// OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent.
    pub fn key(self, key: impl Into<String>) -> Self { Self(self.0.with("key", key)) }
    /// SSH agent socket path. Defaults to `SSH_AUTH_SOCK`.
    pub fn socket(self, socket: impl Into<String>) -> Self { Self(self.0.with("socket", socket)) }
}

impl S3Compatible {
    /// Credential variable prefix for the S3-compatible store.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl PostgresStore {
    /// Credential variable prefix for the login's password.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl Subnet {
    crate::origin! {}
    crate::resource_options! {}
    /// Give the subnet an IPv6 range beside its `cidr`, at AWS or Google Cloud. Google Cloud never takes it back.
    pub fn ipv6(self, ipv6: impl Into<Ipv6Access>) -> Self { Self(self.0.with("ipv6", ipv6)) }
    /// AWS Availability Zone or Google Cloud region of the subnet, required for a new one. Omit it at other providers.
    pub fn location(self, location: impl Into<String>) -> Self { Self(self.0.with("location", location)) }
    /// Machines with an address in the subnet, and pools whose members get one. A provider's machine joins one subnet.
    pub fn machines<Form>(self, machines: impl Elements<MachineReference, Form>) -> Self { Self(self.0.with_items("machines", machines)) }
    /// NAT gateway for outbound traffic from this IPv4 subnet.
    pub fn nat(self, nat: impl Into<Nat>) -> Self { Self(self.0.with("nat", nat).declaring("nat")) }
    pub fn routes<Form>(self, routes: impl Elements<StaticRoute, Form>) -> Self { Self(self.0.with_items("routes", routes).declaring("routes")) }
}

impl Telemetry {
    /// Request headers the collector asks for, such as an API key, each with the name of the secret that holds its value. No plan, state or log shows the value.
    pub fn headers(self, name: impl Into<String>, value: impl Into<String>) -> Self { Self(self.0.with_row("headers", name, value)) }
    /// Destination of logs. Defaults to the collector.
    pub fn logs(self, logs: impl Into<Otlp>) -> Self { Self(self.0.with("logs", logs)) }
    /// Destination of metrics. Defaults to the collector.
    pub fn metrics(self, metrics: impl Into<Otlp>) -> Self { Self(self.0.with("metrics", metrics)) }
    /// Export transport. Defaults to OTLP over HTTP with binary protobuf.
    pub fn protocol(self, protocol: impl Into<OtlpProtocol>) -> Self { Self(self.0.with("protocol", protocol)) }
    /// Maximum export request size. Defaults to 64 MiB.
    pub fn request(self, request: impl Into<String>) -> Self { Self(self.0.with("request", request)) }
    /// Maximum collector response size. Defaults to 4 MiB.
    pub fn response(self, response: impl Into<String>) -> Self { Self(self.0.with("response", response)) }
    /// Destination of traces. Defaults to the collector.
    pub fn traces(self, traces: impl Into<Otlp>) -> Self { Self(self.0.with("traces", traces)) }
}

impl Volume {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::resource_options! {}
    /// Machines that can mount the volume at one time. Defaults to `single-machine`. On machines, the other choices need a shared filesystem as `storage`.
    pub fn access(self, access: impl Into<VolumeAccess>) -> Self { Self(self.0.with("access", access)) }
    /// Permissions of the volume's root directory. They are set when the directory is created and when you change them. What programs change stays.
    pub fn mode(self, mode: impl Into<String>) -> Self { Self(self.0.with("mode", mode)) }
    /// Owner of the volume's root directory in numbers, as `user` or `user:group`. It is set when the directory is created and when you change it. What programs change stays.
    pub fn owner(self, owner: impl Into<String>) -> Self { Self(self.0.with("owner", owner)) }
    /// Space for everything the volume holds: all versions it keeps, and a restore beside the present data. A cluster requests it for the volume's claim, and grows it when you raise it. Docker sets no limit on a machine. Leave it out beside `storage`.
    pub fn size(self, size: impl Into<String>) -> Self { Self(self.0.with("size", size)) }
    /// Disk or shared filesystem that holds the volume. Omit to keep it where its programs run: in Docker on their machine, or in the default storage of their cluster.
    pub fn storage(self, storage: impl Into<VolumeStorage>) -> Self { Self(self.0.with("storage", storage)) }
}

impl Vpc {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::origin! {}
    crate::resource_options! {}
    /// Have AWS or Google Cloud pick an IPv6 range for the network, beside its `blocks`. Azure takes one you state in `blocks`.
    pub fn ipv6(self, ipv6: impl Into<bool>) -> Self { Self(self.0.with("ipv6", ipv6)) }
    /// SSH source CIDRs for this network, in place of the environment's operators. Required for public SSH on a new provider network when the environment has none.
    pub fn operators<Form>(self, operators: impl Elements<String, Form>) -> Self { Self(self.0.with_items("operators", operators)) }
    /// Other networks in this environment to peer with. Declare each peering once.
    pub fn peers<Form>(self, peers: impl Elements<Self, Form>) -> Self { Self(self.0.with_items("peers", peers)) }
    /// Provider, account and location of the network. Omit it for a private network that already connects the machines.
    pub fn provider(self, provider: impl Into<NetworkProvider>) -> Self { Self(self.0.with("provider", provider)) }
    pub fn subnets<Form>(self, subnets: impl Elements<Subnet, Form>) -> Self { Self(self.0.with_items("subnets", subnets).declaring("subnets")) }
}

impl ExternalZone {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
}

macro_rules! origin {
    () => {
        /// Native ID of an existing object to take over. The engine then manages it as one it created.
        pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", adopt)) }
        /// Native ID of an object to read. The engine uses it and never changes or removes it.
        pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", existing)) }
        /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", mark)) }
    };
}

pub(crate) use origin;

macro_rules! package {
    () => {
        /// Custom build command run after installing dependencies. Replaces the default build command.
        pub fn build<Form>(self, build: impl crate::Elements<String, Form>) -> Self { Self(self.0.with_items("build", build)) }
        /// Cache directories relative to the repository root, preserved between builds.
        pub fn cache<Form>(self, cache: impl crate::Elements<String, Form>) -> Self { Self(self.0.with_items("cache", cache)) }
        /// Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`.
        pub fn env(self, name: impl Into<String>, value: impl Into<crate::Input<crate::Public>>) -> Self { Self(self.0.with_row("env", name, value)) }
        /// Builder and runtime base images pinned by digest. The builder provides the project's tools.
        pub fn images(self, images: impl Into<crate::BuildImages>) -> Self { Self(self.0.with("images", images)) }
        /// Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again.
        pub fn inputs<Form>(self, inputs: impl crate::Elements<String, Form>) -> Self { Self(self.0.with_items("inputs", inputs)) }
        /// Debian packages installed in the builder or runtime image.
        pub fn packages(self, packages: impl Into<crate::SystemPackages>) -> Self { Self(self.0.with("packages", packages)) }
        /// Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable.
        pub fn secrets(self, name: impl Into<String>, value: impl Into<crate::Input<crate::Unnamed>>) -> Self { Self(self.0.with_row("secrets", name, value)) }
    };
}

pub(crate) use package;

macro_rules! resource_options {
    () => {
        /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        pub fn aliases<Form>(self, aliases: impl crate::Elements<String, Form>) -> Self { Self(self.0.with_items("aliases", aliases)) }
        /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
        pub fn protect(self, protect: impl Into<bool>) -> Self { Self(self.0.with("protect", protect)) }
    };
}

pub(crate) use resource_options;

// --- [OPERATIONS] ----------------------------------------------------------------------

/// Account at a certificate authority that orders TLS certificates.
///
/// - `email`: Contact address for the ACME account.
#[track_caller]
pub fn acme(email: impl Into<String>) -> Acme { Acme(Body::declared("acme", None, None).with("email", email)) }

/// Limit on a stored metric of this environment, which `telemetry alert` judges for each series of the metric.
///
/// - `rule`: Rule as name=above:limit:held:fresh-for, name=below:limit:held:fresh-for or name=absent:held. The name tells its alerts from those of the other rules.
/// - `metric`: Name of the metric whose series the rule judges.
#[track_caller]
pub fn alert(rule: impl Into<String>, metric: impl Into<String>) -> Alert { Alert(Body::declared("alert", None, None).with("rule", rule).with("metric", metric)) }

/// Named destination for firing alerts and their recoveries.
#[track_caller]
pub fn alert_receiver(name: impl Into<String>, transport: impl Into<AlertTransport>) -> AlertReceiver { AlertReceiver(Body::declared("alert_receiver", None, None).with("name", name).with("transport", transport)) }

/// POST a JSON notification to an HTTP or HTTPS receiver.
#[track_caller]
pub fn alert_webhook(endpoint: impl Into<String>) -> AlertWebhook { AlertWebhook(Body::declared("alert_webhook", Some("alertWebhook"), None).with("endpoint", endpoint)) }

/// Post firing and recovery messages through a Slack incoming webhook.
///
/// - `url`: Variable holding the complete Slack incoming webhook URL.
#[track_caller]
pub fn alert_slack(url: impl Into<String>) -> AlertSlack { AlertSlack(Body::declared("alert_slack", Some("alertSlack"), None).with("url", url)) }

/// Trigger and resolve through the PagerDuty Events API v2 integration.
///
/// - `routing_key`: Variable holding the Events API v2 integration key.
#[track_caller]
pub fn alert_pager_duty(routing_key: impl Into<String>) -> AlertPagerDuty { AlertPagerDuty(Body::declared("alert_pager_duty", Some("alertPagerDuty"), None).with("routingKey", routing_key)) }

/// Send a message through an SMTP relay for each firing alert and its recovery.
///
/// - `relay`: Variable holding the SMTP relay URL, including credentials when required.
#[track_caller]
pub fn alert_mail(relay: impl Into<String>, from: impl Into<String>, to: impl Into<String>) -> AlertMail { AlertMail(Body::declared("alert_mail", Some("alertMail"), None).with("relay", relay).with("from", from).with("to", to)) }

/// HTTP operations of an OpenAPI document, version 3.0 to 3.2.
///
/// - `document`: Document as JSON or YAML, relative to the app's folder. Files it refers to stand in that folder too.
#[track_caller]
pub fn openapi(document: impl Into<String>) -> Openapi { Openapi(Body::declared("openapi", Some("openapi"), None).with("document", document)) }

/// gRPC services of `.proto` files.
///
/// The proxy and the readiness probe speak HTTP/2 without TLS to the process then.
///
/// - `protos`: Folder of the `.proto` files, relative to the app's folder. Their imports start there.
#[track_caller]
pub fn grpc(protos: impl Into<String>) -> Grpc { Grpc(Body::declared("grpc", Some("grpc"), None).with("protos", protos)) }

/// Deployable application with a source, processes, resource requests, and settings.
///
/// - `name`: Unique app name within the backend. The document writes it as `app:<name>`.
/// - `source`: Application build input, static files, or prebuilt image.
#[track_caller]
pub fn app(name: impl Into<String>, source: impl Into<Source>) -> App { App(Body::declared("app", None, None).with_address("app", name).with("source", source)) }

/// Backend definition containing apps, environments, and defaults shared across deployments.
///
/// - `backend`: Backend name used to identify its deployments and resources.
#[track_caller]
pub fn backend(backend: impl Into<String>) -> Backend { Backend(Body::declared("backend", None, None).set("schema", "0.0.0").with("backend", backend)) }

/// Store and policy for recovery copies of durable data.
///
/// - `store`: Existing bucket, separate from the backend's state.
#[track_caller]
pub fn backups(store: impl Into<Store>) -> Backups { Backups(Body::declared("backups", None, None).with("store", store)) }

/// A package folder of a Node project locked by pnpm, npm, Yarn or Bun.
///
/// A process without an `entry` runs `npm start`.
///
/// - `path`: Path of the project relative to the repository root.
#[track_caller]
pub fn node(path: impl Into<String>) -> Node { Node(Body::declared("node", Some("node"), None).with("path", path)) }

/// A Python project folder locked by uv, Poetry or pip.
///
/// Each process states its `entry`.
///
/// - `path`: Path of the project relative to the repository root.
#[track_caller]
pub fn python(path: impl Into<String>) -> Python { Python(Body::declared("python", Some("python"), None).with("path", path)) }

/// A .NET project file.
///
/// A process without an `entry` runs the executable named after the file, unless `build` replaces the build.
///
/// - `path`: Path of the project relative to the repository root.
#[track_caller]
pub fn dotnet(path: impl Into<String>) -> Dotnet { Dotnet(Body::declared("dotnet", Some("dotnet"), None).with("path", path)) }

/// A crate folder of a Cargo workspace.
///
/// A process without an `entry` runs `bin`, unless `build` replaces the build.
///
/// - `path`: Path of the project relative to the repository root.
#[track_caller]
pub fn rust(path: impl Into<String>) -> Rust { Rust(Body::declared("rust", Some("rust"), None).with("path", path)) }

/// Upload an executable from a path relative to the project. It gets the name the daemon's command starts with.
#[track_caller]
pub fn binary(file: impl Into<String>) -> BinaryFile { BinaryFile(Body::declared("binary", None, None).with("file", file)) }

/// Existing machine reached over SSH.
///
/// - `host`: Hostname or IP address of the SSH server.
#[track_caller]
pub fn ssh(host: impl Into<String>) -> Ssh { Ssh(Body::declared("ssh", Some("ssh"), None).with("host", host)) }

/// Kubernetes cluster that can run apps of this environment, with their tasks and volumes.
///
/// Select it with a placement rule.
///
/// - `name`: Unique cluster name within its environment. The document writes it as `cluster:<name>`.
/// - `distribution`: Cluster your team runs, or K3s that the engine installs on machines of this environment.
#[track_caller]
pub fn cluster(name: impl Into<String>, distribution: impl Into<ClusterDistribution>) -> Cluster { Cluster(Body::declared("cluster", None, None).with_address("cluster", name).with("distribution", distribution)) }

/// Cluster your team runs. The engine changes its own objects there and leaves nodes, add-ons and other workloads alone. Supply its kubeconfig as `ZIRBANA_CLUSTER_<NAME>_KUBECONFIG`.
#[track_caller]
pub fn kubernetes() -> Kubernetes { Kubernetes(Body::declared("kubernetes", Some("kubernetes"), None)) }

/// K3s on machines of this environment.
///
/// The engine installs its members, upgrades and replaces them one at a time and keeps the quorum of its control plane.
///
/// - `version`: Release to run, such as `v1.37.4+k3s1`. Change it to upgrade, by one minor version at a time.
/// - `servers`: Machines of the control plane, each with a copy of the cluster's state. Three keep it available after losing one, five after losing two.
#[track_caller]
pub fn k3s<ServersForm>(version: impl Into<String>, servers: impl Elements<Machine, ServersForm>) -> K3s { K3s(Body::declared("k3s", Some("k3s"), None).with("version", version).with_items("servers", servers)) }

/// Continuous collection on the machines of an environment.
#[track_caller]
pub fn collection() -> Collection { Collection(Body::declared("collection", None, None)) }

/// Standalone Docker container.
///
/// Docker restarts continuous containers after exit and at boot. Manual containers run once per request.
///
/// - `name`: Unique container name within its environment. The document writes it as `container:<name>`.
/// - `image`: Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time.
#[track_caller]
pub fn container(name: impl Into<String>, image: impl Into<String>) -> Container { Container(Body::declared("container", None, Some("container")).with_address("container", name).with("image", image)) }

/// Native service managed by launchd on macOS or systemd on Linux.
///
/// - `name`: Unique daemon name within its environment. The document writes it as `daemon:<name>`.
/// - `command`: Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there.
#[track_caller]
pub fn daemon<CommandForm>(name: impl Into<String>, command: impl Elements<String, CommandForm>) -> Daemon { Daemon(Body::declared("daemon", None, None).with_address("daemon", name).with_items("command", command)) }

/// Block storage that outlives its machine.
///
/// - `name`: Unique disk name within its environment. The document writes it as `disk:<name>`.
/// - `on`: Machine to attach the disk to. It also selects the provider account and location.
#[track_caller]
pub fn disk(name: impl Into<String>, on: impl Into<Machine>) -> Disk { Disk(Body::declared("disk", None, None).with_address("disk", name).with("on", on)) }

/// Type and speed of a disk at AWS, Azure or Google Cloud.
///
/// - `name`: Name of the type at the provider, such as `io2`, `Premium_LRS` or `pd-ssd`.
#[track_caller]
pub fn disk_kind(name: impl Into<String>) -> DiskKind { DiskKind(Body::declared("disk_kind", None, None).with("name", name)) }

/// Point-in-time copy of a disk.
///
/// - `name`: Unique snapshot name within its environment. The document writes it as `snapshot:<name>`.
#[track_caller]
pub fn disk_snapshot(name: impl Into<String>, source: impl Into<SnapshotSource>) -> DiskSnapshot { DiskSnapshot(Body::declared("disk_snapshot", None, None).with_address("snapshot", name).with("source", source)) }

/// Machine that receives requests at addresses other than its own, as behind address translation or a load balancer.
///
/// - `addresses`: Stable IPv4 and IPv6 addresses that DNS records lead to, in place of the public addresses of the machine.
#[track_caller]
pub fn entrance<AddressesForm>(machine: impl Into<Machine>, addresses: impl Elements<String, AddressesForm>) -> Entrance { Entrance(Body::declared("entrance", None, None).with("machine", machine).with_items("addresses", addresses)) }

/// Deployment environment with its own machines, services, application settings, and routes.
///
/// - `name`: Unique environment name within the backend other than `local`. The document writes it as `environment:<name>`.
#[track_caller]
pub fn environment(name: impl Into<String>) -> Environment { Environment(Body::declared("environment", None, None).with_address("environment", name)) }

/// Field of a declared object, resolved for the program that reads it.
///
/// - `from`: Object that supplies the value, such as `app:shop/database:db`, `app:shop/process:web` or `machine:web`.
/// - `field`: Field of that object, such as `poolUrl`.
#[track_caller]
pub fn output(from: impl Into<String>, field: impl Into<Property>) -> Expression { Expression(Body::declared("output", Some("output"), None).with("from", from).with("field", field)) }

/// Entry of the application secret source.
///
/// - `name`: Name of the entry. Omit it in an app setting to read the variable scoped to the app and its key, or in a build secret to read the entry with the name of that secret.
#[track_caller]
pub fn secret<Naming: crate::Naming>(name: Naming) -> Expression<Naming::Secrecy> { Expression(Body::declared("secret", Some("secret"), None).with_name("name", name)) }

/// Value with another one of the same type on the development computer.
///
/// - `value`: Value in named environments.
/// - `local`: Value on the development computer.
#[track_caller]
pub fn local_value<Value: Operand, Local: Operand>(value: Value, local: Local) -> Expression<<Value::Level as Secrecy>::With<Local::Level>> { Expression(Body::declared("local_value", Some("localValue"), None).set("value", value.into_expression()).set("local", local.into_expression())) }

/// Structured data as JSON text, each value with its type.
///
/// Readers of YAML take it too.
///
/// - `value`: Data to write.
#[track_caller]
pub fn json<ValueLevel>(value: impl Into<Tree<ValueLevel>>) -> Expression<ValueLevel> { Expression(Body::declared("json", Some("json"), None).with("value", value)) }

/// Structured data as a TOML document, each value with its type.
///
/// - `value`: Object to write. TOML has no `null`.
#[track_caller]
pub fn toml<ValueLevel>(value: impl Into<Tree<ValueLevel>>) -> Expression<ValueLevel> { Expression(Body::declared("toml", Some("toml"), None).with("value", value)) }

/// Bytes that Base64 text stands for, such as a keystore from a secret store.
///
/// - `value`: Base64 text. It can have line breaks and leave out its padding.
#[track_caller]
pub fn base64<Value: Operand>(value: Value) -> Expression<Value::Level> { Expression(Body::declared("base64", Some("base64"), None).set("value", value.into_expression())) }

/// Disk whose files the engine serves over NFS from the machine it is attached to.
///
/// - `disk`: Disk that holds the files. It needs a `filesystem`.
#[track_caller]
pub fn nfs(disk: impl Into<Disk>) -> Nfs { Nfs(Body::declared("nfs", Some("nfs"), None).with("disk", disk)) }

/// Directory that an NFS server outside this environment exports.
#[track_caller]
pub fn nfs_export(location: impl Into<String>) -> NfsExport { NfsExport(Body::declared("nfs_export", Some("nfsExport"), None).with("location", location)) }

/// Gateway of a Kubernetes cluster that answers public routes, as the Gateway API declares it.
///
/// Your team runs it with its addresses, certificates and trusted proxies. DNS records lead to the addresses it reports.
///
/// - `name`: Name of the `Gateway` object.
/// - `listener`: Listener of the gateway that takes the routes.
#[track_caller]
pub fn gateway(cluster: impl Into<Cluster>, name: impl Into<String>, listener: impl Into<String>) -> Gateway { Gateway(Body::declared("gateway", None, None).with("cluster", cluster).with("name", name).with("listener", listener)) }

/// Object of this environment that environments of other backends can use.
///
/// Each gets a login of its own.
///
/// - `from`: Database, cache, key-value store or bucket of an app, a shared bucket, or a process, container or machine.
/// - `to`: Environments that can use it, as `<backend>/<environment>`.
#[track_caller]
pub fn grant<ToForm>(from: impl Into<GrantFrom>, to: impl Elements<String, ToForm>) -> Grant { Grant(Body::declared("grant", None, None).with("from", from).with_items("to", to)) }

/// Checks of an endpoint, one in each interval.
///
/// Any failure in an interval counts once.
///
/// - `endpoint`: An HTTP, HTTPS, TCP, or TLS endpoint, or one of the gRPC health protocol such as `grpcs://api.example.com/shop.Orders`. TCP endpoints include the port.
#[track_caller]
pub fn probe(endpoint: impl Into<String>, every: impl Into<String>) -> Probe { Probe(Body::declared("probe", Some("probe"), None).with("endpoint", endpoint).with("every", every)) }

/// Requests that visitors send to a process or container over its routes, counted by the proxy. An answer with status 500 or above is bad.
#[track_caller]
pub fn requests(to: impl Into<IndicatorRequestsFieldsTo>) -> Requests { Requests(Body::declared("requests", Some("requests"), None).with("to", to)) }

/// Entrances that receive the requests for every route, and what holds for all of them.
///
/// - `entrances`: Machines that answer the requests, each with all routes and certificates, and gateways of Kubernetes clusters. DNS records lead to every one of them. Several keep the routes up when one is lost. State a machine with `addresses` where others than its own lead to it.
#[track_caller]
pub fn ingress<EntrancesForm>(entrances: impl Elements<IngressEntrancesItem, EntrancesForm>) -> Ingress { Ingress(Body::declared("ingress", None, None).with_items("entrances", entrances)) }

/// Named service instance.
///
/// Assign resources to it with `serves` and select its machine with a placement rule.
///
/// - `service`: Resource category this instance serves, such as `postgres` or `bucket`.
/// - `name`: Unique instance name within its environment. The document writes it as `instance:<name>`.
#[track_caller]
pub fn instance(service: impl Into<ResourceKind>, name: impl Into<String>) -> Instance { Instance(Body::declared("instance", None, None).with("service", service).with_address("instance", name)) }

/// Remove once the time has passed.
///
/// - `time`: Lifetime before automatic removal.
#[track_caller]
pub fn expiring(time: impl Into<String>) -> Expiring { Expiring(Body::declared("expiring", Some("expiring"), None).with("time", time)) }

/// Development configuration for the computer running the engine.
#[track_caller]
pub fn local() -> Local { Local(Body::declared("local", None, None)) }

/// Machine available for deployment in an environment.
///
/// - `name`: Unique machine name within the backend. The document writes it as `machine:<name>`.
/// - `capacity`: Server at a provider, or an existing machine reached over SSH.
#[track_caller]
pub fn machine(name: impl Into<String>, capacity: impl Into<Capacity>) -> Machine { Machine(Body::declared("machine", None, Some("machine")).with_address("machine", name).with("capacity", capacity)) }

/// Machine image captured from a boot disk.
///
/// - `name`: Unique image name within its environment. The document writes it as `image:<name>`.
/// - `machine`: Stopped machine whose boot disk becomes the image. For an image that already exists, any machine in its account and location.
#[track_caller]
pub fn machine_image(name: impl Into<String>, machine: impl Into<Machine>) -> MachineImage { MachineImage(Body::declared("machine_image", None, None).with_address("image", name).with("machine", machine)) }

/// Machines that the engine orders while the others lack room, and retires once the work fits without them.
///
/// Members are named after the pool, such as `machine:burst-1`.
///
/// - `name`: Unique machine-pool name within the backend. The document writes it as `machine-pool:<name>`.
/// - `capacity`: Server that each member is, with its `launch` or `order`.
/// - `max`: Most members at one time.
#[track_caller]
pub fn machine_pool(name: impl Into<String>, capacity: impl Into<Capacity>, max: impl Into<i64>) -> MachinePool { MachinePool(Body::declared("machine_pool", None, None).with_address("machine-pool", name).with("capacity", capacity).with("max", max)) }

/// Unattended alert policy and placement.
#[track_caller]
pub fn monitoring() -> Monitoring { Monitoring(Body::declared("monitoring", None, None)) }

/// Gateway through which machines without a public address reach the internet.
#[track_caller]
pub fn nat() -> Nat { Nat(Body::declared("nat", None, None)) }

/// Share of answers that has to be good, with error budget thresholds.
///
/// - `of`: Answers it counts: those of a probe, or those to the requests of visitors.
/// - `target`: Expected fraction of good answers over the window, such as 0.999.
#[track_caller]
pub fn objective(name: impl Into<String>, of: impl Into<Indicator>, target: impl Into<f64>, window: impl Into<String>) -> Objective { Objective(Body::declared("objective", None, None).with("name", name).with("of", of).with("target", target).with("window", window)) }

/// An OTLP receiver and observation history that the team can query.
///
/// - `on`: Machine that serves the shared observation history.
/// - `listen`: IP address and port the receiver listens on, such as `10.20.0.4:4318` or `[::]:4318`.
/// - `endpoint`: Receiver base URL reachable from the collecting machines, app containers and team clients.
#[track_caller]
pub fn observation_store(on: impl Into<Machine>, listen: impl Into<String>, endpoint: impl Into<String>) -> ObservationStore { ObservationStore(Body::declared("observation_store", None, None).with("on", on).with("listen", listen).with("endpoint", endpoint)) }

/// OTLP endpoint that receives one signal in place of the collector.
///
/// - `endpoint`: Exact endpoint for this signal, including its complete path for OTLP over HTTP.
#[track_caller]
pub fn otlp(endpoint: impl Into<String>) -> Otlp { Otlp(Body::declared("otlp", None, None).with("endpoint", endpoint)) }

/// What differs for one app where it runs.
///
/// - `app`: App receiving the overrides.
#[track_caller]
pub fn override_(app: impl Into<App>) -> Override { Override(Body::declared("override_", None, None).with("app", app)) }

/// Placement rule for a workload or service instance, including where it can run, its replica count and process size.
///
/// - `workload`: App, process, container, daemon, volume, named instance, or resource category to place. The `on` of an app holds for each of its processes, tasks included, whose own rule states none. Its other fields count and size its only process. A volume without a rule goes where the rules of the programs that mount it agree.
#[track_caller]
pub fn place(workload: impl Into<PlaceWorkload>) -> Place { Place(Body::declared("place", None, None).with("workload", workload)) }

/// Range of copies whose count follows the use of a program.
///
/// - `min`: Fewest copies. With `0`, the program has no copy until a job waits for it, which takes a `queueAge` target.
/// - `max`: Most copies.
/// - `targets`: Use that the copies should have on average. The target that takes the most copies decides their count.
#[track_caller]
pub fn autoscale<TargetsForm>(min: impl Into<i64>, max: impl Into<i64>, targets: impl Elements<ScalingTarget, TargetsForm>) -> Autoscale { Autoscale(Body::declared("autoscale", Some("autoscale"), None).with("min", min).with("max", max).with_items("targets", targets)) }

/// A PostgreSQL database.
#[track_caller]
pub fn postgres() -> Postgres { Postgres(Body::declared("postgres", Some("postgres"), Some("database"))) }

/// Object storage bucket.
///
/// A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app.
///
/// - `name`: Shared bucket name. Omit to create a bucket private to the app.
#[track_caller]
pub fn bucket<Naming: crate::Naming>(name: Naming) -> Bucket { Bucket(Body::declared("bucket", Some("bucket"), Some("bucket")).with_name("name", name)) }

/// Cache with isolated keys and pub/sub channels. The server can evict cached keys.
#[track_caller]
pub fn cache() -> Cache { Cache(Body::declared("cache", Some("cache"), Some("cache"))) }

/// Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired.
#[track_caller]
pub fn kv() -> Kv { Kv(Body::declared("kv", Some("kv"), Some("kv"))) }

/// Append-only event stream that keeps its entries for a declared time.
#[track_caller]
pub fn stream() -> Stream { Stream(Body::declared("stream", Some("stream"), Some("stream"))) }

/// Job queue.
///
/// A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs.
///
/// - `name`: Name shared by sending and receiving apps.
#[track_caller]
pub fn queue<Naming: crate::Naming>(name: Naming) -> Queue<Naming::Form> { Queue(Body::declared("queue", Some("queue"), Some("queue")).with_name("name", name)) }

/// Receive and process jobs from a named queue.
///
/// Exactly one app can receive from each named queue.
///
/// - `queue`: Named queue this app receives from.
#[track_caller]
pub fn receive(queue: impl Into<Queue>) -> Receive { Receive(Body::declared("receive", Some("receive"), Some("queue")).with_copy("queue", queue, &["database"])) }

/// Request sign-in for an app. Identity provider deployment is unavailable.
#[track_caller]
pub fn identity() -> Identity { Identity(Body::declared("identity", Some("identity"), Some("identity"))) }

/// Public address that outlives its machine.
///
/// - `name`: Unique address name within its environment. The document writes it as `address:<name>`.
/// - `on`: Machine to assign the address to. It also selects the provider account and location.
#[track_caller]
pub fn reserved_address(name: impl Into<String>, on: impl Into<Machine>) -> ReservedAddress { ReservedAddress(Body::declared("reserved_address", None, None).with_address("address", name).with("on", on)) }

/// Server to remove from its provider account, declared where its machine was.
///
/// - `capacity`: Account and location of the server to retire. At Hostinger, its renewal ends and it runs until its paid term is over.
/// - `provider_id`: Provider-assigned ID of the server to retire. The environment must already manage it.
#[track_caller]
pub fn retire_machine(machine: impl Into<Machine>, capacity: impl Into<Capacity>, provider_id: impl Into<String>) -> RetireMachine { RetireMachine(Body::declared("retire_machine", None, None).with("machine", machine).with("capacity", capacity).with("providerId", provider_id)) }

/// Map a hostname and path to an app process, container, or identity endpoint.
///
/// - `target`: Process, container, or identity endpoint that receives matching requests.
#[track_caller]
pub fn route(target: impl Into<RouteTarget>) -> Route { Route(Body::declared("route", None, None).with("target", target)) }

/// An application or service endpoint that publishes Prometheus metrics in this environment.
///
/// - `endpoint`: Exact HTTP or HTTPS metrics endpoint, including its path.
/// - `service`: Service name in the captured metrics, and any name for a service outside this environment. Use an app's own name to read its metrics beside its containers.
#[track_caller]
pub fn scrape(endpoint: impl Into<String>, service: impl Into<String>) -> Scrape { Scrape(Body::declared("scrape", None, None).with("endpoint", endpoint).with("service", service)) }

/// Read from the engine's process environment. Supplier and state clients can also use the machine's cloud identity.
#[track_caller]
pub fn environment_secrets() -> EnvironmentSecrets { EnvironmentSecrets(Body::declared("environment_secrets", Some("environmentSecrets"), None)) }

/// An age file relative to the project folder, holding a JSON object of string values.
#[track_caller]
pub fn sealed_file(file: impl Into<String>, identity: impl Into<SealedFileIdentity>) -> SealedFile { SealedFile(Body::declared("sealed_file", Some("sealedFile"), None).with("file", file).with("identity", identity)) }

/// An OpenBao KV v2 entry holding string values.
#[track_caller]
pub fn open_bao(endpoint: impl Into<String>, mount: impl Into<String>, path: impl Into<String>) -> OpenBao { OpenBao(Body::declared("open_bao", Some("openBao"), None).with("endpoint", endpoint).with("mount", mount).with("path", path)) }

/// Filesystem that several machines mount over NFS.
///
/// State it as `storage` of a volume.
///
/// - `name`: Unique shared-filesystem name within its environment. The document writes it as `shared-filesystem:<name>`.
/// - `source`: Disk of this environment, directory of an NFS server outside it, or filesystem of a supplier.
#[track_caller]
pub fn shared_filesystem(name: impl Into<String>, source: impl Into<FilesystemSource>) -> SharedFilesystem { SharedFilesystem(Body::declared("shared_filesystem", None, None).with_address("shared-filesystem", name).with("source", source)) }

/// Static files served directly or produced by an app build.
///
/// - `folder`: Directory to serve, relative to the repository root or the project built by `from`.
#[track_caller]
pub fn files(folder: impl Into<String>) -> Files { Files(Body::declared("files", Some("files"), None).with("folder", folder)) }

/// Build an existing Dockerfile.
///
/// A process without an `entry` runs the image command.
///
/// - `path`: Path of the Dockerfile relative to the repository root.
#[track_caller]
pub fn dockerfile(path: impl Into<String>) -> Dockerfile { Dockerfile(Body::declared("dockerfile", Some("dockerfile"), None).with("path", path)) }

/// Existing container image pinned by digest.
///
/// - `reference`: Container image reference pinned by digest.
#[track_caller]
pub fn image(reference: impl Into<String>) -> Image { Image(Body::declared("image", Some("image"), None).with("reference", reference)) }

/// Authenticate through a local SSH agent.
#[track_caller]
pub fn ssh_agent() -> SshAgent { SshAgent(Body::declared("ssh_agent", Some("sshAgent"), None)) }

/// OpenSSH user certificate for the private key stored under the machine name.
///
/// - `certificate`: Contents of the OpenSSH user certificate file, usually named `-cert.pub`.
#[track_caller]
pub fn ssh_certificate(certificate: impl Into<String>) -> SshCertificate { SshCertificate(Body::declared("ssh_certificate", Some("sshCertificate"), None).with("certificate", certificate)) }

/// Range of addresses that a subnet reaches through a machine of its network.
///
/// - `via`: The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet.
#[track_caller]
pub fn static_route(to: impl Into<String>, via: impl Into<Machine>) -> StaticRoute { StaticRoute(Body::declared("static_route", None, None).with("to", to).with("via", via)) }

/// Existing S3-compatible bucket.
///
/// Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`.
///
/// - `endpoint`: URL of the S3 API without the bucket, such as `https://fra1.digitaloceanspaces.com`.
/// - `region`: Region that signs the requests, as the store documents it.
#[track_caller]
pub fn s3_compatible(bucket: impl Into<String>, endpoint: impl Into<String>, region: impl Into<String>) -> S3Compatible { S3Compatible(Body::declared("s3_compatible", Some("s3Compatible"), None).with("bucket", bucket).with("endpoint", endpoint).with("region", region)) }

/// Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`.
#[track_caller]
pub fn postgres_store(url: impl Into<String>) -> PostgresStore { PostgresStore(Body::declared("postgres_store", Some("postgresStore"), None).with("url", url)) }

/// Address range of a network, with the machines and routes in it.
///
/// - `cidr`: Range of the subnet in a block of its network. New ones take `/16` to `/28` at AWS, to `/24` beside the first at DigitalOcean, and to `/29` at Azure and Google Cloud.
#[track_caller]
pub fn subnet(cidr: impl Into<String>) -> Subnet { Subnet(Body::declared("subnet", None, None).with("cidr", cidr)) }

/// OpenTelemetry collector that receives the metrics, logs and traces of every app.
///
/// - `endpoint`: Collector base URL. HTTP exporters append the path for each signal.
#[track_caller]
pub fn telemetry(endpoint: impl Into<String>) -> Telemetry { Telemetry(Body::declared("telemetry", None, None).with("endpoint", endpoint)) }

/// Named storage that outlives the workloads mounting it.
///
/// - `name`: Unique volume name within its environment. The document writes it as `volume:<name>`.
#[track_caller]
pub fn volume(name: impl Into<String>) -> Volume { Volume(Body::declared("volume", None, None).with_address("volume", name)) }

/// Private address space with its subnets and routes.
///
/// - `name`: Unique network name within its environment. The document writes it as `network:<name>`.
/// - `blocks`: Nonoverlapping IPv4 or IPv6 CIDR blocks for the network. A new AWS VPC takes IPv4 blocks from `/16` to `/28`.
#[track_caller]
pub fn vpc<BlocksForm>(name: impl Into<String>, blocks: impl Elements<String, BlocksForm>) -> Vpc { Vpc(Body::declared("vpc", None, None).with_address("network", name).with_items("blocks", blocks)) }

/// Domain managed outside the engine.
///
/// DNS records are observed through DNS queries.
///
/// - `domain`: Domain of the zone. The document writes it as `zone:<domain>`.
#[track_caller]
pub fn external_zone(domain: impl Into<String>) -> ExternalZone { ExternalZone(Body::declared("external_zone", Some("externalZone"), None).with_address("zone", domain)) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use declaration::{Admitted, Elements, Expression, Granted, Input, Named, Naming, Operand, Private, Public, Secrecy, Selection, Setting, Tree, Unnamed, setting};
pub use serde_json::{self, json};
