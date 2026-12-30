// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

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

declaration::words! {
    Access {
        /// Read the data.
        Read = "read",
        /// Read and change the data.
        Write = "write",
    }
}

declaration::words! {
    AddressFamily {
        Ipv4 = "ipv4",
        Ipv6 = "ipv6",
    }
}

declaration::choice! {
    /// An IPv4 range, or `runner` for the public address of the computer that applies.
    Admission {
        fn runner = "runner";
        from text;
    }
}

declaration::choice! {
    /// Transport used to send alert notifications.
    AlertTransport {
        from AlertWebhook, AlertSlack, AlertPagerDuty, AlertMail;
    }
}

declaration::choice! {
    /// Description of what a process answers.
    Api {
        from Openapi, Grpc;
    }
}

declaration::choice! {
    AppFiles {
        from expression, ProgramFile;
    }
}

declaration::choice! {
    AppResources {
        from Request, Postgres, Bucket, Bucket<Unnamed>, Cache, Kv, Stream, Queue, Queue<Unnamed>, Receive, Identity;
        "process": { App as ProcessHandle, ProcessHandle };
    }
}

declaration::record! {
    ArchiveDeletion(
        /// Credential variable prefix for deletion. The writer uses a different credential.
        credential: String,
    ) {
        /// Machine that runs retention, for `continuous` too. It must not write archives. Omit to run retention through the operator.
        on: Machine;
    }
}

declaration::choice! {
    /// Maximum start attempts. Accepts a positive count or `unlimited`.
    Attempts {
        /// Retry without an attempt limit.
        fn unlimited = "unlimited";
        from i32, i64, u16, u32;
    }
}

declaration::record! {
    /// How controllers recover a lost machine.
    AutomaticRecovery {
        /// Time without contact to most controllers after which the machine counts as lost. Its supplier can confirm it earlier. Defaults to 2 minutes.
        after: String;
        /// Order a new server when the lost one is gone or does not start again. Servers with a paid term are never ordered this way. Defaults to true.
        replace: bool;
    }
}

declaration::record! {
    /// An explicit schedule and retention policy for recovery copies in the selected bucket.
    BackupSchedule(
        /// Time between scheduled backup attempts for one database or key-value store.
        every: String,
        /// Time to keep each copy the schedule made, such as `30d`. The newest one stays, and copies made on request stay until you remove them.
        keep: String,
    ) {
        /// Longest time one run may take before it is ended, so that it holds no later one back. Defaults to `every`, which it cannot exceed.
        within: String;
    }
}

declaration::record! {
    /// How long each step is watched, and what it is judged by.
    Bake(
        /// Time both versions serve at least before the next step, such as `10m`.
        time: String,
    ) {
        /// How much worse the new version may run. Above a limit the former one returns. Without limits the time alone passes.
        limits: ReleaseLimits;
        /// Time from the beginning of a step within which its limits have to be decided, such as `2h`. The step goes on as soon as they are, and waits for a person after it. Defaults to `time`. Few requests reach the new version in a small step, so it needs the longest.
        within: String;
    }
}

declaration::choice! {
    /// Source project built with its language toolchain and package manager.
    Base {
        from Node, Python, Dotnet, Rust;
    }
}

declaration::record! {
    /// How often whole PostgreSQL servers are copied. Most copies hold only what changed since the one before.
    BaseBackups {
        /// Time between two base backups. Defaults to a day. A recovery replays the log since one of them, so a shorter time makes it faster.
        every: String;
        /// Time between two full ones, and no less than `every`. Defaults to 7 days. A longer time uploads less, but a recovery reads more base backups, and the store holds expired ones for longer.
        full: String;
    }
}

declaration::choice! {
    /// Source of the daemon executable.
    Binary {
        /// Use an executable already installed on the host.
        fn present = "present";
        from BinaryFile;
    }
}

declaration::choice! {
    /// Object that satisfies a request: `existing` or `adopt` names one on the server that serves the app, `granted` one another environment grants, `endpoint` one elsewhere.
    Binding {
        /// Database or bucket on that server to use. The engine gives the app a login and never changes or removes the object.
        fn existing(existing: String);
        /// Database or bucket on that server to take over. The engine then manages it as one it created.
        fn adopt(adopt: String);
        /// Object another environment grants to this one, at the revision you reviewed: `<backend>/<environment>/<address>@<revision>`.
        fn granted(granted: String);
        /// Endpoint of an object nobody manages here.
        fn endpoint(endpoint: ExternalEndpoint);
    }
}

declaration::record! {
    /// Capacity and optional provider disk type for the boot disk of a new machine.
    BootDisk(size: String) {
        /// Provider disk type. Incus uses the type of its storage pool. Azure boot disks take no provisioned IOPS or throughput.
        kind: DiskKind;
    }
}

declaration::choice! {
    /// Input of a Dockerfile beside its context.
    BuildContext {
        /// Image that another app of this backend builds or names, for the same platform.
        fn app(app: App);
        /// Folder relative to the repository root.
        fn folder(folder: String);
        /// Existing container image pinned by digest.
        fn image(image: String);
    }
}

declaration::record! {
    BuildImages(builder: String, runtime: String) {}
}

declaration::choice! {
    /// Builder of container images, chosen independently of the machines that run them.
    Builder {
        /// Docker of the computer that deploys, such as a CI runner.
        fn local = "local";
        /// Docker of a machine in this environment, or of a server from one of its machine pools. A deployment that builds orders a member of the pool and gives it back afterwards. Neither runs a workload unless `place` names it.
        fn machine(machine: BuilderMachineMachine);
        /// BuildKit server that the computer that deploys can reach.
        fn buildkit(buildkit: Buildkit);
    }
}

declaration::choice! {
    BuilderMachineMachine {
        from Machine, MachinePool;
    }
}

declaration::record! {
    /// Address and TLS settings of a BuildKit server.
    Buildkit(
        /// Address of the server, such as `tcp://builder.internal:1234` or `unix:///run/buildkit/buildkitd.sock`.
        endpoint: String,
    ) {
        /// TLS settings. Omit for a server that takes unencrypted connections.
        tls: BuildkitTls;
    }
}

declaration::record! {
    /// Certificates of a connection to a BuildKit server.
    BuildkitTls {
        /// Authority that signed the certificate of the server, stated by the content of its PEM file. Omit to trust the authorities of the system.
        authority: String;
        /// Prefix of the supplier secrets `<prefix>_CERTIFICATE` and `<prefix>_KEY`, with which the engine proves its identity. Omit when the server asks for none.
        credential: String;
    }
}

declaration::record! {
    /// Where images are built and which finished steps builders share. An environment takes what it leaves out from the backend.
    Builds {
        /// Builders in order of preference. Each platform of an image goes to the first one that runs it without emulation. Without builders, images are built on the machines that run the app, which an empty list asks for too.
        builders: [Builder];
        /// Repository in which builders keep finished steps for each other, such as `ghcr.io/acme/shop-cache`. It holds source files too. An empty builder then runs only the steps that changed. Omit to keep steps on the builder that ran them.
        cache: String;
    }
}

declaration::record! {
    BurnRate(
        name: String,
        /// Fraction of the objective's error budget that can be used in both windows.
        budget: f64,
        short: String,
        long: String,
    ) {
        severity: Severity;
    }
}

declaration::choice! {
    /// Server at a provider, or an existing machine reached over SSH.
    Capacity {
        from Ssh, digitalocean::Droplet, aws::Ec2, azure::VirtualMachine, google::Compute, hostinger::Vps, incus::Machine;
    }
}

declaration::record! {
    /// Certificate authority that issues over ACME, in place of Let's Encrypt.
    CertificateAuthority(
        /// ACME directory URL over HTTPS.
        directory: String,
    ) {
        /// Account your team has at the authority. Google Trust Services and ZeroSSL issue to such accounts alone. Omit for an authority that asks for none.
        external_account = "externalAccount": ExternalAccount;
    }
}

declaration::choice! {
    /// Proof that a hostname is yours, as a certificate authority asks for it.
    Challenge {
        /// Answer at port 80 of the only entrance. It proves hostnames that lead there, and no wildcard.
        fn http = "http";
        /// Record in the zone of the hostname, or in the environment's where the engine cannot write the former. It also proves wildcards and names nobody can reach yet.
        fn dns = "dns";
        from Zone, cloudflare::Zone, digitalocean::Zone, aws::Route53, google::Dns, azure::Dns, ExternalZone;
    }
}

declaration::choice! {
    /// Cluster your team runs, or K3s that the engine installs.
    ClusterDistribution {
        from Kubernetes, K3s;
    }
}

declaration::record! {
    /// Base backups of whole PostgreSQL servers with the write-ahead log (WAL) of every change since, both written by pgBackRest. `lock` does not cover them, but a default retention of the bucket does. The alert `recovery-point-late` fires while changes older than `recoveryPointObjective` are in no archive.
    ContinuousArchiving(
        /// How far back you can return, in whole days such as `14d`. The store also holds the full base backup this time starts from, which is older.
        keep: String,
    ) {
        /// Copies of whole servers from which a recovery starts, to replay the log from there.
        base_backups = "baseBackups": BaseBackups;
        /// Recovery point objective (RPO): the longest time whose changes may be lost with a server. Defaults to 5 minutes. A server with new changes uploads its log at least this often, so a shorter time stores more files.
        recovery_point_objective = "recoveryPointObjective": String;
    }
}

declaration::record! {
    /// What a sanitized copy of an environment's data, from which a checkout or preview starts, leaves out.
    Copies {
        /// Keys or object names that stay behind, such as `session:*`, as the app writes them.
        omit: [String];
    }
}

declaration::words! {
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
}

declaration::words! {
    DiskFilesystem {
        Ext4 = "ext4",
        Xfs = "xfs",
    }
}

declaration::choice! {
    /// Azure resource group or Incus storage pool that holds the disk.
    DiskPlacement {
        fn resource_group(resource_group = "resourceGroup": String);
        fn storage_pool(storage_pool = "storagePool": String);
    }
}

declaration::choice! {
    /// Position at which the provider attaches the disk.
    DiskSlot {
        fn device(device: String);
        fn lun(lun: i64);
    }
}

declaration::record! {
    /// Configuration for Docker on the development computer.
    Docker {
        /// Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default.
        cpus: i64;
        /// Memory for the Linux guest on macOS. Omit to use Lima's default.
        memory: String;
        /// Automatic Docker startup policy. Omit to start Docker on first use.
        start: DockerStart;
    }
}

declaration::words! {
    /// Automatic Docker startup policy for the development computer.
    DockerStart {
        /// Automatic Docker startup policy for the development computer.
        Login = "login",
    }
}

declaration::record! {
    /// Dockerfile stage for development and the source `up` copies into its containers.
    DockerfileDevelopment(
        /// Absolute path in the container by folder or file of the build context, relative to the repository root. The image is built without them, so an edit there leaves it alone. Manifests and lockfiles stay in the build, and an edit of one builds it again, as every other edit in the context does.
        sync: {String},
    ) {
        /// Stage with the dependencies and tools of development. Defaults to `target` of the Dockerfile.
        target: String;
    }
}

declaration::choice! {
    /// An extension name from the server catalog, optionally pinned to one of its versions.
    Extension {
        fn version(name: String, version: String);
        from text;
    }
}

declaration::record! {
    /// Account at the authority to which it binds the ACME account (external account binding).
    ExternalAccount(
        /// Key ID that the authority issued.
        id: String,
        /// Name of the supplier secret that holds the MAC key issued with the ID, in base64url as the authority shows it.
        key: String,
    ) {}
}

declaration::record! {
    /// Endpoint of a database, cache, key-value store, bucket or program that runs elsewhere.
    ExternalEndpoint(
        /// Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`. State `authority` as one or more certificates in PEM. Each program that connects gets them in a file.
        fields: ExternalEndpointFields,
        /// Who owns the data there.
        owner: String,
    ) {
        /// Supplier account the endpoint is expected in. `up` refuses a database server it finds in another one.
        account: String;
        /// What the engine may change in the database. The default `read` changes nothing there. `reconcile` brings the declared structure, extensions and settings to it with the login of this endpoint.
        schema: SchemaAuthority;
    }
}

declaration::record! {
    /// Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`. State `authority` as one or more certificates in PEM. Each program that connects gets them in a file.
    ExternalEndpointFields {
        access_key_id = "accessKeyId": Expression;
        app: Expression;
        audience: Expression;
        authority: Expression;
        bucket: Expression;
        callback: Expression;
        client_id = "clientId": Expression;
        client_secret = "clientSecret": Expression;
        database: Expression;
        discovery_url = "discoveryUrl": Expression;
        endpoint: Expression;
        force_path_style = "forcePathStyle": Expression;
        host: Expression;
        issuer: Expression;
        jwks_url = "jwksUrl": Expression;
        name: Expression;
        password: Expression;
        pool_url = "poolUrl": Expression;
        port: Expression;
        prefix: Expression;
        public_url = "publicUrl": Expression;
        read_url = "readUrl": Expression;
        region: Expression;
        request_checksum_calculation = "requestChecksumCalculation": Expression;
        scopes: Expression;
        secret_access_key = "secretAccessKey": Expression;
        store: Expression;
        tls: Expression;
        url: Expression;
        user: Expression;
        value: Expression;
    }
}

declaration::choice! {
    /// How a standby takes the place of a lost writer. None does before the former writer is certain to write no more.
    Failover {
        /// Wait for a person to choose. The database takes no writes until then.
        fn manual = "manual";
        /// Let the controller promote a standby that has every commit an app was told of. It takes `synchronous`. While too few standbys answer to prove that, a person chooses.
        fn lossless = "lossless";
        /// Let the controller promote the standby that has the most, unless it lacks more of the write-ahead log (WAL) than this, such as `16 MB`. The commits it lacks are lost. What the writer wrote after its last known position is lost too, and this size does not count it.
        fn max_lag(max_lag = "maxLag": String);
    }
}

declaration::choice! {
    /// Where a shared filesystem keeps its files.
    FilesystemSource {
        from Nfs, NfsExport, aws::Efs, azure::Files, google::Filestore;
    }
}

declaration::choice! {
    GrantFrom {
        from Postgres, Bucket, Bucket<Unnamed>, Cache, Kv, Stream, Queue, Queue<Unnamed>, Receive, Identity, App as ProcessHandle, ProcessHandle, Container, Machine;
    }
}

declaration::record! {
    Heartbeat(
        /// External endpoint that accepts an HTTP POST and reports missed pings.
        endpoint: String,
        /// Minimum time between successful pings.
        every: String,
    ) {}
}

declaration::record! {
    /// Contents and mode of a host file. Keep secrets in secret sources.
    HostFile(content: String) {
        /// Permissions. Defaults to `0644`.
        mode: String;
    }
}

declaration::choice! {
    /// OpenSSH host verification by pinned key or certificate authority.
    HostIdentity {
        /// Expected OpenSSH host public key.
        fn host_key(host_key = "hostKey": String);
        /// OpenSSH public key of the authority trusted to sign host certificates.
        fn host_authority(host_authority = "hostAuthority": String);
    }
}

declaration::choice! {
    /// Hosted service for a resource category. Regional offerings specify their own provider and region.
    HostedService {
        from aws::Rds, azure::FlexibleServer, google::CloudSql, digitalocean::Postgres, neon::Postgres, aws::ObjectStorage, digitalocean::Spaces, cloudflare::ObjectStorage;
    }
}

declaration::choice! {
    /// Answers that an objective counts.
    Indicator {
        from Probe, Requests;
    }
}

declaration::choice! {
    IndicatorRequestsFieldsTo {
        from App as ProcessHandle, ProcessHandle, Container;
    }
}

declaration::choice! {
    IngressEntrancesItem {
        from Machine, Entrance, Gateway;
    }
}

declaration::choice! {
    InstanceServes {
        from App, Queue, Queue<Unnamed>;
    }
}

declaration::words! {
    /// Who can reach the IPv6 addresses of a subnet, where the firewall admits them.
    Ipv6Access {
        /// The network and its peers. Google Cloud takes the range from the one of the network, which needs `ipv6` too.
        Internal = "internal",
        /// Everybody on the internet. AWS takes the range from the one of the network, which needs `ipv6` too.
        External = "external",
    }
}

declaration::record! {
    /// Readiness, liveness and shutdown settings for an application process or container.
    Lifecycle {
        /// Time that open connections, such as WebSockets, may go on after a copy gets no new requests and before it is told to stop. It ends early once none is left. Defaults to the grace period of `stop`.
        drain: String;
        /// Liveness probe. Its machine restarts the program after failures in a row, once its start is over. A probe that never passed restarts nothing. Ask the program alone. A probe that asks a database restarts the copies when the database is down, and belongs in `ready`. Local runs do not probe.
        live: Live;
        /// Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs.
        ready: Ready;
        /// How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`.
        reload: Reload;
        /// Shutdown signal and grace period.
        stop: Stop;
    }
}

declaration::choice! {
    /// When the engine removes a container.
    Lifetime {
        /// Keep until explicitly removed.
        fn stable = "stable";
        from Expiring;
    }
}

declaration::record! {
    /// Resource limits for a native service.
    Limits {
        /// Maximum CPU allocation.
        cpus: i64;
        /// Maximum open file descriptors.
        files: i64;
        /// Maximum memory usage.
        memory: String;
    }
}

declaration::choice! {
    /// The workload is restarted once the probe has failed this many times in a row.
    Live {
        /// Passes once an HTTP request answers.
        fn http(http: String) -> LiveHttp {
            /// Time between two probes. Defaults to `10s`.
            every: String;
            /// Failures in a row before the restart. Defaults to 3.
            failures: i64;
            /// Time one probe has to pass. Defaults to `2s`.
            within: String;
        };
        /// Passes once the gRPC health service of the server answers `SERVING`.
        fn grpc(grpc: String) -> LiveGrpc {
            /// Time between two probes. Defaults to `10s`.
            every: String;
            /// Failures in a row before the restart. Defaults to 3.
            failures: i64;
            /// Time one probe has to pass. Defaults to `2s`.
            within: String;
        };
        /// Passes once a port accepts a connection.
        fn tcp(tcp: i64) -> LiveTcp {
            /// Time between two probes. Defaults to `10s`.
            every: String;
            /// Failures in a row before the restart. Defaults to 3.
            failures: i64;
            /// Time one probe has to pass. Defaults to `2s`.
            within: String;
        };
        /// Passes once a command exits with success.
        fn exec(exec: [String; ExecForm]) -> LiveExec {
            /// Time between two probes. Defaults to `10s`.
            every: String;
            /// Failures in a row before the restart. Defaults to 3.
            failures: i64;
            /// Time one probe has to pass. Defaults to `2s`.
            within: String;
        };
    }
}

declaration::choice! {
    Liveness {
        /// Longest time between two `WATCHDOG=1` messages of the daemon to systemd, which restarts it after a longer silence.
        fn notify(notify: String);
        from Live;
    }
}

declaration::record! {
    /// Log file limits for a Docker container or a launchd job.
    Logs {
        /// Maximum number of files including the active log. By default only the active log remains.
        max_files = "maxFiles": i64;
        /// Log size before rotation. Defaults to 50 MB.
        max_size = "maxSize": String;
    }
}

declaration::record! {
    /// SSH authentication, host verification, and connection settings.
    MachineConnection {
        /// SSH algorithm preferences, ordered from most preferred to least preferred.
        algorithms: SshAlgorithms;
        /// Expected SSH host key or certificate authority. Omit to record the host key on the first apply and require it on later connections.
        host: HostIdentity;
        /// SSH login identity. Defaults to the private key stored under the machine name.
        identity: SshIdentity;
        /// Machine in this environment to use as an SSH jump host.
        jump: Machine;
        /// Interval of inactivity before sending an SSH keepalive. Defaults to 15 seconds.
        keepalive: String;
        /// SSH port on a provider's server. Defaults to 22. New servers listen on it from their first boot, on Hostinger only by a post-install script.
        port: i64;
        /// Use a private address reachable from the engine. Defaults to the kind a new server launches with. On a server that exists, a public address comes before a private one.
        private: bool;
        /// Maximum concurrent commands on the connection. Defaults to 10, the limit of an OpenSSH server that states none.
        sessions: i64;
        /// Timeout for connecting and authenticating. Defaults to 30 seconds.
        timeout: String;
        /// Consecutive unanswered keepalives before disconnecting. Defaults to 3.
        unanswered: i64;
        /// Login on a provider's server. Defaults to `root`. AWS needs it stated. Azure, DigitalOcean and Google need one other than `root`, which Hostinger creates only by a post-install script.
        user: String;
    }
}

declaration::record! {
    /// Repeating window in which one enrolled machine at a time receives security updates, Docker updates and any reboot they require.
    Maintenance(
        /// Five-field cron expression in UTC, or with an IANA zone appended in brackets, such as `0 2 * * SUN [Europe/Vienna]`.
        opens: String,
        /// How long the window stays open. Work already dispatched finishes before another host starts.
        within: String,
    ) {}
}

declaration::choice! {
    /// Encrypted network that connects the machines of an environment across suppliers.
    Mesh {
        from tailscale::Tailnet, netbird::Network, wireguard::Network;
    }
}

declaration::words! {
    MissedTimes {
        Newest = "newest",
        All = "all",
        Skip = "skip",
    }
}

declaration::choice! {
    /// Cloud provider, account, and location of the private network.
    NetworkProvider {
        from aws::Vpc, azure::VirtualNetwork, digitalocean::Vpc, google::Vpc;
    }
}

declaration::words! {
    /// What a program needs when this file alone changes.
    OnChange {
        /// Restart it.
        Restart = "restart",
        /// Reload it and leave it running.
        Reload = "reload",
        /// Leave it running, as it watches the file.
        None = "none",
    }
}

declaration::words! {
    OtlpProtocol {
        Grpc = "grpc",
        HttpProtobuf = "http/protobuf",
        HttpJson = "http/json",
    }
}

declaration::words! {
    Overlap {
        Skip = "skip",
        Queue = "queue",
        Allow = "allow",
    }
}

declaration::choice! {
    OverrideResources {
        from Binding;
        "granted": { granted::Bucket, granted::Cache, granted::Database, granted::Kv };
    }
}

declaration::choice! {
    Partitioning {
        /// Partitions by a time, with their bounds in UTC.
        fn time(
            /// Time that one partition covers, such as `1 day` or `1 month`.
            every: String,
        ) -> PartitioningTime {
            /// Time for which partitions exist in advance. Defaults to four partitions, and to two days at least.
            ahead: String;
            /// Age at which a partition is dropped with its rows. Omit to keep all of them.
            keep: String;
        };
        /// Partitions by a growing number.
        fn count(
            /// How many numbers one partition covers.
            every: i64,
        ) -> PartitioningCount {
            /// How many numbers partitions cover in advance. Defaults to four partitions.
            ahead: i64;
            /// How far behind the newest rows a partition is dropped with its rows. Omit to keep all of them.
            keep: i64;
        };
    }
}

declaration::choice! {
    PlaceOnItem {
        from Machine, MachinePool, Cluster;
    }
}

declaration::choice! {
    PlaceWorkload {
        from ResourceKind, App, ProcessHandle, Container, Daemon, Instance, Volume;
    }
}

declaration::record! {
    /// What a sanitized copy of a database, from which a checkout or preview starts, leaves out and changes.
    PostgresCopies {
        /// Tables whose rows stay behind, such as `audit.*`. The copy has them empty.
        omit: [String];
        /// Folder of SQL files relative to the application source. They run in name order in an isolated server before `omit` empties its tables, as an administrator from whom row-level security hides nothing.
        sanitize: String;
    }
}

declaration::record! {
    /// Limits for the connections and the disk space of one PostgreSQL database.
    PostgresLimits {
        /// Extra direct connections reserved beyond one per app replica. Defaults to one.
        reserved_connections = "reservedConnections": i64;
        /// Part of the free disk for temporary files of queries, divided among the sessions. By default, all databases share half of it.
        temp_files = "tempFiles": f64;
        /// Part of a table that may be unused space before maintenance rewrites it, beside its readers and writers. Defaults to 0.5.
        unused_space = "unusedSpace": f64;
    }
}

declaration::choice! {
    PostgresStructure {
        from text, Structure;
    }
}

declaration::record! {
    /// Application process or one-time task. Continuous processes restart after exit.
    Process {
        /// Processes, containers and daemons that must be ready before this one starts. An app stands for its only process.
        after: [ProcessAfter];
        /// What the process answers on its port. Apps that name the process among their `resources` get a client with typed calls. By default they get its address alone.
        api: Api;
        /// CPUs requested and limited per replica, such as `2` or `0.5`. Omit for no limit.
        cpus: f64;
        /// Development server to run in place of `entry` under `up`, such as `["pnpm", "dev"]`. It gets edited files in place and reloads by itself. By default an edited version starts beside the running one and takes over once it is ready.
        develop: [String];
        /// Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command.
        entry: [String];
        /// Environment values for this process. These replace app environment values under the same variable names.
        env: {Expression};
        /// Files for this process, by absolute path in its container. These replace app files at the same path.
        files: {AppFiles};
        /// Number of GPUs required per replica. Omit to request none.
        gpus: i64;
        /// Files and folders whose changes run a release task again during development, relative to the repository root. By default every source file of the app counts.
        inputs: [String];
        /// Readiness, liveness and shutdown behavior.
        keep: Lifecycle;
        /// Memory requested and limited per replica. Omit for no limit.
        memory: String;
        /// Named volumes by absolute path in the container.
        mounts: {Volume};
        /// Listening port used by routes and readiness. Static file servers default to 8787. Tasks cannot listen on a port.
        port: i64;
        /// Run continuously, once per release, as a seed for a new database, on a schedule, or on request.
        run: ProcessRun;
        /// Time one run of a task may take before it is stopped and counts as failed. Omit for no limit. Continuous processes take none.
        timeout: String;
    }
}

declaration::choice! {
    ProcessAfter {
        from App as ProcessHandle, ProcessHandle, Container, Daemon;
    }
}

declaration::choice! {
    /// Address of an app's process, such as `app:shop/process:web`.
    ProcessReference {
        from App as ProcessHandle, ProcessHandle;
    }
}

declaration::choice! {
    ProcessRun {
        fn continuous = "continuous";
        fn release = "release";
        fn manual = "manual";
        fn seed(seed: PostgresKey);
        fn schedule(schedule: Schedule);
    }
}

declaration::record! {
    /// File a program reads, with its owner, its mode and what the program needs when it changes.
    ProgramFile(
        /// Contents of the file. One private part makes all of it private.
        content: Expression,
    ) {
        /// What the program needs when the contents change while it runs. Another path, owner or mode restarts it.
        change: OnChange;
        /// Permissions. Defaults to `0600` for private contents and `0644` for public ones.
        mode: String;
        /// Owner as `user` or `user:group`, each by name or number. Defaults to the user the program runs as.
        owner: String;
    }
}

declaration::words! {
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
}

declaration::record! {
    /// What something costs over time.
    Rate(
        /// Amount in `currency`.
        amount: f64,
        /// Currency in which the supplier states its prices, such as `USD`.
        currency: String,
        per: RatePeriod,
    ) {}
}

declaration::words! {
    /// Period of an amount. A month has 730 hours, and a year has twelve months.
    RatePeriod {
        Second = "second",
        Hour = "hour",
        Day = "day",
        Week = "week",
        Month = "month",
        Year = "year",
    }
}

declaration::choice! {
    Readiness {
        /// The daemon notifies systemd when it is ready.
        fn notify = "notify";
        from Ready;
    }
}

declaration::choice! {
    /// The workload is ready once the probe answers.
    Ready {
        /// Passes once an HTTP request answers.
        fn http(http: String) -> ReadyHttp {
            /// Time to become ready after a start. Defaults to `1m`.
            within: String;
        };
        /// Passes once the gRPC health service of the server answers `SERVING`.
        fn grpc(grpc: String) -> ReadyGrpc {
            /// Time to become ready after a start. Defaults to `1m`.
            within: String;
        };
        /// Passes once a port accepts a connection.
        fn tcp(tcp: i64) -> ReadyTcp {
            /// Time to become ready after a start. Defaults to `1m`.
            within: String;
        };
        /// Passes once a command exits with success.
        fn exec(exec: [String; ExecForm]) -> ReadyExec {
            /// Time to become ready after a start. Defaults to `1m`.
            within: String;
        };
    }
}

declaration::choice! {
    /// What controllers do when a machine is lost. By default they recover it as far as its supplier, its data and its price allow.
    Recovery {
        /// Report the loss and open an alert. A person decides on each act.
        fn manual = "manual";
        from AutomaticRecovery;
    }
}

declaration::choice! {
    /// How the engine, its builders and the Docker of each machine connect to an image registry.
    RegistryConnection {
        /// Unencrypted HTTP, which also sends the registry's credential in the clear.
        fn http = "http";
        /// HTTPS with a certificate of the authority in this PEM file, stated by its content.
        fn authority(authority: String);
    }
}

declaration::record! {
    Rehearsals(
        /// Time between rehearsal attempts for each archive subject.
        every: String,
        /// Time since the last successful rehearsal before the alert fires.
        fresh_for = "freshFor": String,
    ) {
        /// Machine that runs disposable restorations. Defaults to the first shared store, or the first reachable machine in name order. Continuous archives are replayed on the disk of their own server.
        on: Machine;
        /// Maximum time for one rehearsal. Defaults to the interval between attempts.
        within: String;
    }
}

declaration::record! {
    /// How much worse than its predecessor a release may run.
    ReleaseLimits {
        /// Probability with which a release that keeps the limits is never called worse. Defaults to 0.95.
        confidence: f64;
        /// Share of failed requests above that of the predecessor, such as 0.01.
        errors: f64;
        /// Rise of the latency percentile over that of the predecessor, such as 0.2 for a fifth. No limit below the width of the buckets that count latencies can be kept.
        latency: f64;
        /// Percentile that `latency` limits. Defaults to 0.95.
        percentile: f64;
        /// Restarts of copies that were ready before.
        restarts: i64;
    }
}

declaration::choice! {
    /// How a program takes up a changed file while it runs.
    Reload {
        /// Signal for its main process. Nothing reports when the program has handled it, so a readiness check right after it can still see the old state.
        fn signal(signal: Signal);
        /// Command that reloads it and fails when it cannot.
        fn command(command: [String; CommandForm]);
    }
}

declaration::choice! {
    Renamed {
        fn converted(to: String, up: String, down: String);
        from text;
    }
}

declaration::choice! {
    /// Number of copies, `each` for one on every eligible machine, or a range that follows the use of the process.
    Replicas {
        fn each = "each";
        from Autoscale, i32, i64, u16, u32;
    }
}

declaration::choice! {
    /// Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend.
    Request {
        /// Another app's process, reached through its address.
        fn process(process: ProcessReference);
        from Postgres, Bucket, Bucket<Unnamed>, Cache, Kv, Stream, Queue, Queue<Unnamed>, Receive, Identity;
    }
}

declaration::words! {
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
}

declaration::words! {
    /// Restart policy after a daemon exits.
    Restart {
        /// Leave it stopped after exit.
        Never = "never",
        /// Restart after a failed exit.
        OnFailure = "on-failure",
        /// Restart after every exit.
        Always = "always",
    }
}

declaration::record! {
    /// How a new version takes over from the one that runs.
    Rollout {
        /// Watch every step, the last one included, before the release goes on.
        bake: Bake;
        /// Growing parts of the copies, and of the visitors of a routed process, that the new version gets before it gets all, such as `[0.1, 0.5]`.
        steps: [f64];
        /// Copies that may run beyond the declared number meanwhile, as a share of it. By default every former copy stays until the last step has passed. At 0, one former copy stops before each new one starts.
        surge: f64;
    }
}

declaration::choice! {
    RouteTarget {
        fn identity = "identity";
        from App as ProcessHandle, ProcessHandle, Container;
    }
}

declaration::words! {
    Run {
        Continuous = "continuous",
        Manual = "manual",
    }
}

declaration::choice! {
    /// Use of the copies of a program, and the value to keep it at.
    ScalingTarget {
        /// Part of its CPU limit that a copy uses, at most 0.9.
        fn cpu(cpu: f64);
        /// Part of its memory limit that a copy uses, at most 0.9.
        fn memory(memory: f64);
        /// Requests per second that a copy gets.
        fn requests(requests: f64);
        /// Age that the oldest job ready for the program may reach.
        fn queue_age(queue_age = "queueAge": String);
    }
}

declaration::record! {
    /// A calendar command, with rules for runs missed during downtime and runs due while another is still active.
    Schedule(
        /// Five-field cron expression with an optional time zone, such as `0 2 * * * [Europe/Vienna]`. The default zone is UTC.
        cron: String,
    ) {
        /// Run the newest missed time, all missed times, or skip missed times.
        missed: MissedTimes;
        /// Skip a run when another is active, wait for the earlier one, or allow both to run.
        overlap: Overlap;
    }
}

declaration::words! {
    SchemaAuthority {
        /// Leave the database as it is. Neither the app's declared structure nor its release and seed tasks run against it.
        Read = "read",
        /// Apply the app's declared structure, extensions and settings with the login of the endpoint, and run its release tasks. Seeds do not run, and what nobody declared stays.
        Reconcile = "reconcile",
    }
}

declaration::words! {
    /// User or system service manager scope.
    Scope {
        /// Run under the current user's service manager.
        User = "user",
        /// Run under the system service manager.
        System = "system",
    }
}

declaration::choice! {
    /// Location of the age post-quantum identity that opens the sealed file.
    SealedFileIdentity {
        fn file(
            /// Identity file relative to the engine user's home directory.
            file: String,
        );
        from text;
    }
}

declaration::choice! {
    /// Existing source of named secret values. The definition holds locations and credential variable names.
    SecretSource {
        from EnvironmentSecrets, SealedFile, doppler::Project, aws::SecretsManager, google::SecretManager, azure::KeyVault, OpenBao;
    }
}

declaration::record! {
    /// Independent sources for application values and for the credentials of suppliers, state and exchange. Omitted environment fields inherit the backend's choice.
    SecretSources {
        /// Program settings, build inputs, telemetry headers and alert destinations.
        application: SecretSource;
        /// Credentials of the store in `exchange`. Omit to use those of `state`.
        exchange: SecretSource;
        /// State store credentials and the `ZIRBANA_ROOT_KEY` identity.
        state: SecretSource;
        /// Machine keys, cloud and registry logins, archive and deletion credentials.
        suppliers: SecretSource;
    }
}

declaration::words! {
    /// Self-hosted service implementation that replaces the default for its category.
    SelfHostedService {
        /// Use Redis for cache and durable key-value storage.
        Redis = "redis",
        /// Use RustFS for buckets.
        Rustfs = "rustfs",
    }
}

declaration::choice! {
    /// How a daemon takes up a changed file while it runs.
    ServiceReload {
        /// Reload protocol of systemd 253 or later: `HUP`, answered by `RELOADING=1` and `READY=1`.
        fn notify = "notify";
        from Reload;
    }
}

declaration::choice! {
    /// Text, a whole number or a boolean.
    SettingValue {
        from text, i32, i64, u16, u32, bool;
    }
}

declaration::words! {
    Severity {
        Info = "info",
        Warning = "warning",
        Error = "error",
        Critical = "critical",
    }
}

declaration::words! {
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
}

declaration::record! {
    SignalLimit {
        /// Maximum age from receipt.
        age: String;
        /// Maximum compressed bytes awaiting export per destination. Oldest deliveries drop first.
        backlog: String;
        /// Maximum total compressed payload bytes. Omit to limit by age alone.
        size: String;
    }
}

declaration::record! {
    SignalRetention {
        logs: SignalLimit;
        metrics: SignalLimit;
        traces: SignalLimit;
    }
}

declaration::choice! {
    /// Disk to capture. For a snapshot that already exists, a machine in its account and location also locates it.
    SnapshotSource {
        from Disk, Machine;
    }
}

declaration::choice! {
    /// Application source to build, static files to serve, or an existing container image.
    Source {
        from Files, Dockerfile, Image, Base, Node, Python, Dotnet, Rust;
    }
}

declaration::record! {
    /// SSH algorithm preferences by category. Empty lists use the engine defaults.
    SshAlgorithms {
        cipher: [String];
        compression: [String];
        host_key = "hostKey": [String];
        key_exchange = "keyExchange": [String];
        mac: [String];
    }
}

declaration::choice! {
    /// Alternative SSH credentials for signing in to the machine.
    SshIdentity {
        from SshAgent, SshCertificate;
    }
}

declaration::record! {
    /// PostgreSQL servers that repeat every change of the writer, the one server that apps write to. Each holds all of its data, on a machine of its own.
    Standbys(
        /// Number of standbys. The instance takes one machine more, for the writer.
        count: i64,
    ) {
        /// How a standby takes the place of a lost writer. Defaults to `lossless` with `synchronous`, and to `manual` without it.
        failover: Failover;
        /// Standbys that must have a commit on disk before the app hears that it succeeded, up to `count`. Defaults to 0, where no commit waits and the last ones can be lost with the writer. From 1 on, losing the writer loses no such commit, but writes wait while fewer standbys answer. State fewer than `count`, so that one can fail without stopping them.
        synchronous: i64;
    }
}

declaration::words! {
    /// When a daemon starts.
    Start {
        /// Start at system boot.
        Boot = "boot",
        /// Start when the user signs in.
        Login = "login",
        /// Start on request.
        Manual = "manual",
    }
}

declaration::record! {
    /// Shutdown signal and time before forced termination.
    Stop {
        /// Initial shutdown signal. Defaults to `TERM` or the container image's stop signal.
        signal: Signal;
        /// Grace period before forced termination. Defaults to 10 seconds.
        within: String;
    }
}

declaration::words! {
    StorageDisposition {
        Retain = "retain",
        Delete = "delete",
    }
}

declaration::choice! {
    /// Existing store for remote state or backups.
    Store {
        from aws::S3, cloudflare::R2, backblaze::B2, google::Storage, azure::Blob, S3Compatible, PostgresStore;
    }
}

declaration::record! {
    /// SQL schema directory and reconciliation options.
    Structure(
        /// SQL directory relative to the application source.
        folder: String,
    ) {
        /// Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused.
        allow: StructureAllow;
        /// Longest time the app waits for a change of the schema. A change that finds no moment for its lock in that time tries again. Defaults to 3 seconds.
        lock_timeout = "lockTimeout": String;
        /// Tables partitioned by range whose partitions are created ahead of time and dropped by age. The SQL directory declares the table without partitions.
        partitions: {Partitioning};
        /// New names by the former identity of an object as a plan prints it, such as `public.orders.note` or `public.total(integer)`. While a release that knows the former name can still run, both names work. Several former names can lead to one, for environments at different releases. Entries can stay after the rename.
        renames: {Renamed};
    }
}

declaration::record! {
    /// Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused.
    StructureAllow {
        alter_column_type = "alter-column-type": [String];
        drop_column = "drop-column": [String];
        drop_schema = "drop-schema": [String];
        drop_sequence = "drop-sequence": [String];
        drop_table = "drop-table": [String];
        drop_type = "drop-type": [String];
        expose_rows = "expose-rows": [String];
        restart_sequence = "restart-sequence": [String];
    }
}

declaration::record! {
    /// Startup, restart, readiness, liveness and shutdown settings for a daemon.
    Supervision {
        /// Maximum number of start attempts. Unlimited by default.
        attempts: Attempts;
        /// How its machine tells that the daemon hangs, and restarts it: a probe that has passed before, or the time after which systemd misses its notification. Ask the program alone, as a probe that asks a database restarts the daemon when the database is down. Local runs do not probe.
        live: Liveness;
        /// Readiness probe. A daemon is ready at startup by default.
        ready: Readiness;
        /// How the daemon takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. `notify` needs `ready` to be `notify` as well.
        reload: ServiceReload;
        /// Restart policy after exit. Daemons restart after failure by default.
        restart: Restart;
        /// Start automatically at login for user daemons and at boot for system daemons.
        start: Start;
        /// Shutdown signal and grace period.
        stop: Stop;
    }
}

declaration::record! {
    SystemPackages {
        builder: [String];
        runtime: [String];
    }
}

declaration::record! {
    /// Packages, files, kernel settings and inbound traffic the engine maintains on this Linux host.
    Upkeep {
        /// Plain text files, keyed by absolute host path. Removing a path leaves its file in place.
        files: {HostFile};
        /// Use a host firewall with the same SSH operators and public routes as the provider. Requires nftables and systemd.
        firewall: bool;
        /// Native package names to keep installed. Removing a name leaves its package installed.
        packages: [String];
        /// Kernel settings written to the running kernel and kept at boot. Removing a setting clears its boot declaration.
        sysctls: {String};
    }
}

declaration::words! {
    Visibility {
        Public = "public",
        Private = "private",
    }
}

declaration::choice! {
    /// Machines that can mount a volume at one time.
    VolumeAccess {
        /// Keep the programs that mount the volume on one machine.
        fn single_machine = "single-machine";
        /// Let programs on several machines read and write.
        fn shared = "shared";
        /// Let programs on several machines read one published version. Programs change to another version one copy after the other.
        fn versions(versions: VolumeVersions);
    }
}

declaration::choice! {
    /// Disk or shared filesystem that holds a volume.
    VolumeStorage {
        from Disk, SharedFilesystem;
    }
}

declaration::record! {
    /// Published versions of a volume. Programs read them, and none writes to them.
    VolumeVersions(
        /// Time to keep a version after its last use, such as `30d`.
        keep: String,
    ) {}
}

declaration::choice! {
    /// DNS zone at its provider. Without `existing` or `adopt`, the engine reads the one public zone the account holds for this domain.
    Zone {
        from cloudflare::Zone, digitalocean::Zone, aws::Route53, google::Dns, azure::Dns, ExternalZone;
    }
}

declaration::choice! {
    /// A request of the same app, by its handle or by the key the app gives it, for `postgres`.
    PostgresKey {
        from text, Postgres;
    }
}

declaration::child! {
    /// One of the processes of `app`, for builders that take one.
    ProcessHandle of App { field: "processes", kind: "process", implied: "web" }
    outputs {
        Public { host, port, public_url = "publicUrl", url }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

declaration::handle! {
    /// Account at a certificate authority that orders TLS certificates.
    pub fn acme(
        /// Contact address for the ACME account.
        email: String,
    ) -> Acme {
        options {
            /// Certificate authority to order from. Defaults to Let's Encrypt.
            authority: CertificateAuthority;
            /// How the authority sees that a hostname is yours. Defaults to `dns` for wildcards and beside a second entrance, and to `http` otherwise. Beside a wildcard, every hostname in a zone at its provider takes `dns` too.
            challenge: Challenge;
            /// Certificate profile that the authority offers. At Let's Encrypt, `shortlived` stands for certificates that last six days. Omit for the authority's default.
            profile: String;
        }
    }
}

declaration::handle! {
    /// Limit on a stored metric of this environment, which `telemetry alert` judges for each series of the metric.
    pub fn alert(
        /// Rule as name=above:limit:held:fresh-for, name=below:limit:held:fresh-for or name=absent:held. The name tells its alerts from those of the other rules.
        rule: String,
        /// Name of the metric whose series the rule judges.
        metric: String,
    ) -> Alert {
        options {
            /// Judge the growth of a counter per second in place of its value.
            rate: bool;
            /// Service whose series the rule judges. Defaults to every service of the environment.
            service: String;
            /// Severity for receiver routing. Defaults to warning.
            severity: Severity;
        }
    }
}

declaration::handle! {
    /// Named destination for firing alerts and their recoveries.
    pub fn alert_receiver(name: String, transport: AlertTransport) -> AlertReceiver {
        options {
            /// Lowest severity to send to this receiver. Defaults to info.
            minimum: Severity;
            /// Time allowed for one delivery attempt. Defaults to the monitoring timeout.
            timeout: String;
        }
    }
}

declaration::handle! {
    /// POST a JSON notification to an HTTP or HTTPS receiver.
    pub fn alert_webhook(endpoint: String) -> AlertWebhook {
        kind { tag: "alertWebhook" }
        options {
            /// Request headers and the variable names that supply their values.
            headers: {String};
        }
    }
}

declaration::handle! {
    /// Post firing and recovery messages through a Slack incoming webhook.
    pub fn alert_slack(
        /// Variable holding the complete Slack incoming webhook URL.
        url: String,
    ) -> AlertSlack {
        kind { tag: "alertSlack" }
    }
}

declaration::handle! {
    /// Trigger and resolve through the PagerDuty Events API v2 integration.
    pub fn alert_pager_duty(
        /// Variable holding the Events API v2 integration key.
        routing_key = "routingKey": String,
    ) -> AlertPagerDuty {
        kind { tag: "alertPagerDuty" }
        options {
            /// Override the PagerDuty Events API v2 enqueue URL.
            endpoint: String;
        }
    }
}

declaration::handle! {
    /// Send a message through an SMTP relay for each firing alert and its recovery.
    pub fn alert_mail(
        /// Variable holding the SMTP relay URL, including credentials when required.
        relay: String,
        from: String,
        to: String,
    ) -> AlertMail {
        kind { tag: "alertMail" }
    }
}

declaration::handle! {
    /// HTTP operations of an OpenAPI document, version 3.0 to 3.2.
    pub fn openapi(
        /// Document as JSON or YAML, relative to the app's folder. Files it refers to stand in that folder too.
        document: String,
    ) -> Openapi {
        kind { tag: "openapi" }
        options {
            /// Command that prints the document as JSON. It runs on your computer in the app's folder with the settings of the process, and `generate` writes what it prints into `document`. By default the file stays as you wrote it.
            print: [String];
        }
    }
}

declaration::handle! {
    /// gRPC services of `.proto` files. The proxy and the readiness probe speak HTTP/2 without TLS to the process then.
    pub fn grpc(
        /// Folder of the `.proto` files, relative to the app's folder. Their imports start there.
        protos: String,
    ) -> Grpc {
        kind { tag: "grpc" }
    }
}

declaration::handle! {
    /// Deployable application with a source, processes, resource requests, and settings.
    pub fn app(
        /// Unique app name within the backend. The document writes it as `app:<name>`.
        name = "id": String => address("app"),
        /// Application build input, static files, or prebuilt image.
        source: Source,
    ) -> App {
        options {
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Environment variables for every process of this app.
            env: {Expression};
            /// Files for every process of this app, by absolute path in its container. State the contents alone, or beside an owner and a mode.
            files: {AppFiles};
            /// Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process.
            processes: {Process};
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
        }
        declares {
            /// Resource and process requests keyed by the names the app uses to access them.
            resources: {AppResources};
            /// Values the app reads by key, each with the type of its value. An environment can override them.
            settings: {Expression<Unnamed>};
        }
        selects { Postgres, Bucket, Bucket<Unnamed>, Cache, Kv, Stream, Queue, Queue<Unnamed>, Receive, Identity, Setting, Setting<Public> }
    }
}

declaration::handle! {
    /// Backend definition containing apps, environments, and defaults shared across deployments.
    pub fn backend(
        /// Backend name used to identify its deployments and resources.
        backend: String,
    ) -> Backend {
        constants { schema: "0.0.0" }
        options {
            /// Builders of images and the steps they share. An environment can state its own. By default, images are built on the machines that run them.
            builds: Builds;
            /// How a code host promotes revisions and manages previews for this backend.
            delivery: github::Delivery;
            /// Store through which environments of other backends read what this one grants. Defaults to `state`. State the same one in each backend that grants or uses.
            exchange: Store;
            /// Default hosted services by resource category. Named environments can override individual categories.
            hosted: [HostedService];
            /// Encrypted network that the machines of each environment join. An environment can state its own.
            mesh: Mesh;
            /// Registries that need another connection than HTTPS with a publicly trusted certificate, by the host that images name. `apply` sets up the Docker of each machine for them, and `up` that of this computer.
            registries: {RegistryConnection};
            /// Repository that receives images built from this definition and the source of each, such as `ghcr.io/acme/shop`. An environment can name its own.
            registry: String;
            /// Default sources for application values, supplier credentials and state credentials. Each unspecified scope uses the process environment.
            secrets: SecretSources;
            /// Existing dedicated store for remote state. A bucket must support conditional object writes and be separate from the backup bucket.
            state: Store;
            /// Maximum duration of an engine operation, measured from command start. Omit to use the caller's deadlines and cancellation.
            timeout: String;
        }
        declares {
            apps: [App];
            environments: [Environment];
            local: Local;
            telemetry: Telemetry;
        }
    }
}

declaration::handle! {
    /// Store and policy for recovery copies of durable data.
    pub fn backups(
        /// Existing bucket, separate from the backend's state.
        store: Store,
    ) -> Backups {
        options {
            /// Neon project of its own, stated as `neon.postgres`, in which previews and checkouts start within seconds. `backup create --sanitized` loads the sanitized archives of each PostgreSQL server into a branch there, and each preview or checkout is a branch of that one, which shares its storage. State another project than the one of an environment, as a key for Neon reaches a whole project. Omit to load archives into each preview and checkout.
            branches: HostedService;
            /// Archive every change of each PostgreSQL server on your machines, to return to any moment within `keep`. State `schedule` beside it, as sanitized archives and moves to another major version or supplier start from copies of single databases. Hosted servers have the recovery of their supplier. Omit to return to scheduled and requested copies alone.
            continuous: ContinuousArchiving;
            /// Distinct credential used to remove expired archives and unfinished uploads. Omit to keep them all.
            deletion: ArchiveDeletion;
            /// Duration of the object lock placed on every completed archive, starting at upload. It leaves out the files of `continuous`, as pgBackRest locks none. A default retention of the bucket locks those too.
            lock: String;
            /// Sanitized archives to make while the engine keeps running, from which checkouts and previews start. They hold the resources that state `copies`. Machines make those of their own data, and a controller those of PostgreSQL at a supplier, on a temporary copy of the server there. Omit to make them on request.
            sanitized: BackupSchedule;
            /// Copies to take while the engine keeps running, one of each database, key-value store, bucket and volume. Omit to take copies on request.
            schedule: BackupSchedule;
        }
    }
}

declaration::handle! {
    /// A package folder of a Node project locked by pnpm, npm, Yarn or Bun. A process without an `entry` runs `npm start`.
    pub fn node(
        /// Path of the project relative to the repository root.
        path: String,
    ) -> Node {
        kind { tag: "node" }
        options {
            /// Custom build command run after installing dependencies. Replaces the default build command.
            build: [String];
            /// Cache directories relative to the repository root, preserved between builds.
            cache: [String];
            /// Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`.
            env: {Expression<Public>};
            /// Builder and runtime base images pinned by digest. The builder provides the project's tools.
            images: BuildImages;
            /// Install the dependencies of a pnpm workspace's root too, for a build that runs tools declared there. npm, Yarn and Bun always install them.
            include_workspace_root = "includeWorkspaceRoot": bool;
            /// Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again.
            inputs: [String];
            /// Debian packages installed in the builder or runtime image.
            packages: SystemPackages;
            /// Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable.
            secrets: {Expression<Unnamed>};
        }
    }
}

declaration::handle! {
    /// A Python project folder locked by uv, Poetry or pip. Each process states its `entry`.
    pub fn python(
        /// Path of the project relative to the repository root.
        path: String,
    ) -> Python {
        kind { tag: "python" }
        options {
            /// Custom build command run after installing dependencies. Replaces the default build command.
            build: [String];
            /// Cache directories relative to the repository root, preserved between builds.
            cache: [String];
            /// Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`.
            env: {Expression<Public>};
            /// Builder and runtime base images pinned by digest. The builder provides the project's tools.
            images: BuildImages;
            /// Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again.
            inputs: [String];
            /// Debian packages installed in the builder or runtime image.
            packages: SystemPackages;
            /// Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable.
            secrets: {Expression<Unnamed>};
        }
    }
}

declaration::handle! {
    /// A .NET project file. A process without an `entry` runs the executable named after the file, unless `build` replaces the build.
    pub fn dotnet(
        /// Path of the project relative to the repository root.
        path: String,
    ) -> Dotnet {
        kind { tag: "dotnet" }
        options {
            /// Custom build command run after installing dependencies. Replaces the default build command.
            build: [String];
            /// Cache directories relative to the repository root, preserved between builds.
            cache: [String];
            /// Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`.
            env: {Expression<Public>};
            /// Builder and runtime base images pinned by digest. The builder provides the project's tools.
            images: BuildImages;
            /// Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again.
            inputs: [String];
            /// Debian packages installed in the builder or runtime image.
            packages: SystemPackages;
            /// Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable.
            secrets: {Expression<Unnamed>};
        }
    }
}

declaration::handle! {
    /// A crate folder of a Cargo workspace. A process without an `entry` runs `bin`, unless `build` replaces the build.
    pub fn rust(
        /// Path of the project relative to the repository root.
        path: String,
    ) -> Rust {
        kind { tag: "rust" }
        options {
            /// Cargo binary to build, and to run in a process without an `entry`. Omit to build every binary of the crate.
            bin: String;
            /// Custom build command run after installing dependencies. Replaces the default build command.
            build: [String];
            /// Cache directories relative to the repository root, preserved between builds.
            cache: [String];
            /// Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`.
            env: {Expression<Public>};
            /// Builder and runtime base images pinned by digest. The builder provides the project's tools.
            images: BuildImages;
            /// Files and folders the build reads besides the app and its local packages, relative to the repository root, such as `schemas`. Without them, a `build` of your own reads the whole project, and every edit there builds the app again.
            inputs: [String];
            /// Debian packages installed in the builder or runtime image.
            packages: SystemPackages;
            /// Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable.
            secrets: {Expression<Unnamed>};
        }
    }
}

declaration::handle! {
    /// Upload an executable from a path relative to the project. It gets the name the daemon's command starts with.
    pub fn binary(file: String) -> BinaryFile {}
}

declaration::handle! {
    /// Existing machine reached over SSH.
    pub fn ssh(
        /// Hostname or IP address of the SSH server.
        host: String,
    ) -> Ssh {
        kind { tag: "ssh" }
        options {
            /// SSH port. Defaults to 22.
            port: i64;
            /// SSH username. Defaults to `root`.
            user: String;
        }
    }
}

declaration::handle! {
    /// Kubernetes cluster that can run apps of this environment, with their tasks and volumes. Select it with a placement rule.
    pub fn cluster(
        /// Unique cluster name within its environment. The document writes it as `cluster:<name>`.
        name = "id": String => address("cluster"),
        /// Cluster your team runs, or K3s that the engine installs on machines of this environment.
        distribution: ClusterDistribution,
    ) -> Cluster {
        options {
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Existing namespace for the objects of this environment. Omit to create one named after the backend and the environment.
            namespace: String;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
        }
    }
}

declaration::handle! {
    /// Cluster your team runs. The engine changes its own objects there and leaves nodes, add-ons and other workloads alone. Supply its kubeconfig as `ZIRBANA_CLUSTER_<NAME>_KUBECONFIG`.
    pub fn kubernetes() -> Kubernetes {
        kind { tag: "kubernetes" }
        options {
            /// Context of the kubeconfig. Omit to use its current context.
            context: String;
            /// Source ranges of connections that leave the cluster. Databases and firewalls outside it admit these ranges. With a range of a declared network, its programs reach the machines there at private addresses.
            egress: [String];
        }
    }
}

declaration::handle! {
    /// K3s on machines of this environment. The engine installs its members, upgrades and replaces them one at a time and keeps the quorum of its control plane.
    pub fn k3s(
        /// Release to run, such as `v1.37.4+k3s1`. Change it to upgrade, by one minor version at a time.
        version: String,
        /// Machines of the control plane, each with a copy of the cluster's state. Three keep it available after losing one, five after losing two.
        servers: [Machine; ServersForm],
    ) -> K3s {
        kind { tag: "k3s" }
        options {
            /// Machines that run workloads alone.
            agents: [Machine];
            /// IPv4 range of the pods, of which each member takes a `/24`. It overlaps no network that the members reach. A cluster keeps the range it started with.
            pods: String;
            /// IPv4 range of the services. It overlaps no network that the members reach. A cluster keeps the range it started with.
            services: String;
            /// Further options of K3s for every member, by their names in its configuration file, such as `kube-apiserver-arg`. K3s checks their values when a member starts, and only logs a warning for a name it does not know. The engine refuses the options it sets itself. By default, `disable` leaves out Traefik and the load balancer of K3s.
            settings: {[SettingValue]};
        }
    }
}

declaration::handle! {
    /// Continuous collection on the machines of an environment.
    pub fn collection() -> Collection {
        options {
            /// Time between samples on each machine.
            every: String;
            /// How long each collecting machine and the team's stores keep observations, and how many bytes of them.
            keep: SignalRetention;
        }
        declares {
            stores: [ObservationStore];
        }
    }
}

declaration::handle! {
    /// Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request.
    pub fn container(
        /// Unique container name within its environment. The document writes it as `container:<name>`.
        name = "id": String => address("container"),
        /// Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time.
        image: String,
    ) -> Container {
        kind { segment: "container" }
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Processes, containers and daemons that must be ready before this one starts. An app stands for its only process.
            after: [ProcessAfter];
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Command arguments replacing the image's default command. The image entry point still runs.
            command: [String];
            /// CPUs requested and limited for this container. Omit for no limit.
            cpus: f64;
            /// Environment variables passed to the container.
            env: {Expression};
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// Files for the container, by absolute path. State the contents alone, or beside an owner and a mode.
            files: {AppFiles};
            /// Readiness and shutdown settings.
            keep: Lifecycle;
            /// Refuse a routed replacement that would have to stop the running container before its successor is ready.
            keep_running = "keepRunning": bool;
            /// Container removal policy. Defaults to `stable`.
            lifetime: Lifetime;
            /// Rotation policy for Docker's `json-file` logging driver.
            logs: Logs;
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            /// Memory requested and limited for this container. Omit for no limit.
            memory: String;
            /// Named volumes by absolute path in the container.
            mounts: {Volume};
            /// Listening port used by routes and readiness.
            port: i64;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
            /// Run continuously or create a fresh container on request.
            run: Run;
            /// Time an on-demand container may run before it is stopped.
            timeout: String;
        }
        outputs {
            Public { host, port_output = "port", public_url = "publicUrl", url }
        }
    }
}

declaration::handle! {
    /// Native service managed by launchd on macOS or systemd on Linux.
    pub fn daemon(
        /// Unique daemon name within its environment. The document writes it as `daemon:<name>`.
        name = "id": String => address("daemon"),
        /// Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there.
        command: [String; CommandForm],
    ) -> Daemon {
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest.
            after: [ProcessAfter];
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Executable source. Defaults to a program already installed on the host.
            binary: Binary;
            /// Working directory. Defaults to the engine directory for the service's scope.
            cwd: String;
            /// Process environment. The default `PATH` is used unless overridden here.
            env: {Expression};
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change.
            files: {AppFiles};
            /// Startup, restart, readiness, liveness and shutdown settings.
            keep: Supervision;
            /// Resource limits for the daemon.
            limits: Limits;
            /// File limits for launchd on macOS. Omit on Linux, where the journal controls retention.
            logs: Logs;
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
            /// Run the command to completion on a calendar instead of running as a continuous service.
            schedule: Schedule;
            /// Service manager scope. Defaults to the user scope locally and system scope in named environments.
            scope: Scope;
            /// Time a scheduled command may run before it is stopped.
            timeout: String;
            /// Username for a system service. Defaults to `root`.
            user: String;
        }
    }
}

declaration::handle! {
    /// Block storage that outlives its machine.
    pub fn disk(
        /// Unique disk name within its environment. The document writes it as `disk:<name>`.
        name = "id": String => address("disk"),
        /// Machine to attach the disk to. It also selects the provider account and location.
        on: Machine,
    ) -> Disk {
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Credential variable prefix for a detached disk. Omit to use the account selected by `on`, which an attached disk always does.
            credential: String;
            /// Keep the disk in the machine's location without attaching it.
            detached: bool;
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// Filesystem to mount at boot and grow on the attached Linux machine. A blank new disk gets this filesystem. An existing filesystem keeps its data and must have this type.
            filesystem: DiskFilesystem;
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            placement: DiskPlacement;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
            /// Capacity. Required for a new disk. A larger size grows the disk.
            size: String;
            slot: DiskSlot;
            /// Snapshot whose contents a new disk starts with.
            snapshot: DiskSnapshot;
        }
        declares {
            kind: DiskKind;
        }
    }
}

declaration::handle! {
    /// Type and speed of a disk at AWS, Azure or Google Cloud.
    pub fn disk_kind(
        /// Name of the type at the provider, such as `io2`, `Premium_LRS` or `pd-ssd`.
        name: String,
    ) -> DiskKind {
        options {
            /// Provisioned IOPS, for a type that takes them.
            iops: i64;
            /// Provisioned throughput in MiB per second, or MB per second at Azure, for a type that takes it.
            throughput: i64;
        }
    }
}

declaration::handle! {
    /// Point-in-time copy of a disk.
    pub fn disk_snapshot(
        /// Unique snapshot name within its environment. The document writes it as `snapshot:<name>`.
        name = "id": String => address("snapshot"),
        source: SnapshotSource,
    ) -> DiskSnapshot {
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Credential variable prefix for a snapshot that a machine locates. Omit to use the account selected by `source`. A snapshot of a disk is in the account of the disk.
            credential: String;
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
        }
    }
}

declaration::handle! {
    /// Machine that receives requests at addresses other than its own, as behind address translation or a load balancer.
    pub fn entrance(
        machine: Machine,
        /// Stable IPv4 and IPv6 addresses that DNS records lead to, in place of the public addresses of the machine.
        addresses: [String; AddressesForm],
    ) -> Entrance {}
}

declaration::handle! {
    /// Deployment environment with its own machines, services, application settings, and routes.
    pub fn environment(
        /// Unique environment name within the backend other than `local`. The document writes it as `environment:<name>`.
        name = "id": String => address("environment"),
    ) -> Environment {
        options {
            /// Apps to run in this environment. Omit to run every app in the backend. An empty list runs none, beside the containers and daemons.
            apps: [App];
            /// BigQuery table that receives the Cloud Billing export of each Google Cloud project, by project ID. `cost` reads the charges of the project there.
            billing_exports = "billingExports": {String};
            /// Builders and shared steps of this environment. What it leaves out comes from the backend's `builds`.
            builds: Builds;
            /// Hosted service overrides by resource category. Categories omitted here inherit the backend defaults.
            hosted: [HostedService];
            /// Label added to route subdomains so environments can share a DNS zone.
            label: String;
            /// Recurring window for security and Docker updates and the reboots they require.
            maintenance: Maintenance;
            /// Encrypted network that the machines of this environment join. Defaults to the backend's `mesh`.
            mesh: Mesh;
            /// SSH source CIDRs for host and provider firewalls. A network with its own operators uses those instead.
            operators: [String];
            /// Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default.
            postgres: {SettingValue};
            /// What controllers do when a machine is lost. State `manual` to leave each act to a person.
            recovery: Recovery;
            /// Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`.
            registry: String;
            /// Secret source overrides for this environment, inheriting other scopes from the backend.
            secrets: SecretSources;
            /// Overrides for default self-hosted service implementations.
            self_hosted = "selfHosted": [SelfHostedService];
            /// Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it.
            zone: Zone;
        }
        declares {
            addresses: [ReservedAddress];
            alerts: [Alert];
            backup: Backups;
            clusters: [Cluster];
            collection: Collection;
            containers: [Container];
            daemons: [Daemon];
            disks: [Disk];
            grants: [Grant];
            images: [MachineImage];
            ingress: Ingress;
            instances: [Instance];
            machine_pools = "machinePools": [MachinePool];
            machines: [Machine];
            monitoring: Monitoring;
            networks: [Vpc];
            objectives: [Objective];
            overrides: [Override];
            place: [Place];
            prometheus: [Scrape];
            receivers: [AlertReceiver];
            retire_machines = "retireMachines": [RetireMachine];
            routes: [Route];
            shared_filesystems = "sharedFilesystems": [SharedFilesystem];
            snapshots: [DiskSnapshot];
            telemetry: Telemetry;
            volumes: [Volume];
        }
    }
}

declaration::expression! {
    /// Field of a declared object, resolved for the program that reads it.
    pub fn output(
        /// Object that supplies the value, such as `app:shop/database:db`, `app:shop/process:web` or `machine:web`.
        from: String,
        /// Field of that object, such as `poolUrl`.
        field: Property,
    ) -> Expression { tag: "output" }
}

declaration::expression! {
    /// Entry of the application secret source.
    pub fn secret<Naming: crate::Naming>(
        /// Name of the entry. Omit it in an app setting to read the variable scoped to the app and its key, or in a build secret to read the entry with the name of that secret.
        name: Name<Naming> => name(),
    ) -> Expression<Naming::Secrecy> { tag: "secret" }
}

declaration::expression! {
    /// Value with another one of the same type on the development computer.
    pub fn local_value(
        /// Value in named environments.
        value: |Value: Operand| => operand(),
        /// Value on the development computer.
        local: |Local: Operand| => operand(),
    ) -> Expression<<Value::Level as Secrecy>::With<Local::Level>> { tag: "localValue" }
}

declaration::expression! {
    /// Structured data as JSON text, each value with its type. Readers of YAML take it too.
    pub fn json(
        /// Data to write.
        value: |Value: Data| => data(),
    ) -> Expression<Value::Level> { tag: "json" }
}

declaration::expression! {
    /// Structured data as a TOML document, each value with its type.
    pub fn toml(
        /// Object to write. TOML has no `null`.
        value: |Value: Data| => data(),
    ) -> Expression<Value::Level> { tag: "toml" }
}

declaration::expression! {
    /// Bytes that Base64 text stands for, such as a keystore from a secret store.
    pub fn base64(
        /// Base64 text. It can have line breaks and leave out its padding.
        value: |Value: Operand| => operand(),
    ) -> Expression<Value::Level> { tag: "base64" }
}

declaration::handle! {
    /// Disk whose files the engine serves over NFS from the machine it is attached to.
    pub fn nfs(
        /// Disk that holds the files. It needs a `filesystem`.
        disk: Disk,
    ) -> Nfs {
        kind { tag: "nfs" }
    }
}

declaration::handle! {
    /// Directory that an NFS server outside this environment exports.
    pub fn nfs_export(location: String) -> NfsExport {
        kind { tag: "nfsExport" }
    }
}

declaration::handle! {
    /// Gateway of a Kubernetes cluster that answers public routes, as the Gateway API declares it. Your team runs it with its addresses, certificates and trusted proxies. DNS records lead to the addresses it reports.
    pub fn gateway(
        cluster: Cluster,
        /// Name of the `Gateway` object.
        name: String,
        /// Listener of the gateway that takes the routes.
        listener: String,
    ) -> Gateway {
        options {
            /// Namespace of the gateway. Defaults to the one with the objects of this environment.
            namespace: String;
        }
    }
}

declaration::handle! {
    /// Object of this environment that environments of other backends can use. Each gets a login of its own.
    pub fn grant(
        /// Database, cache, key-value store or bucket of an app, a shared bucket, or a process, container or machine.
        from: GrantFrom,
        /// Environments that can use it, as `<backend>/<environment>`.
        to: [String; ToForm],
    ) -> Grant {
        options {
            /// What they can do with the data. Defaults to `read`.
            access: Access;
            /// Fields they can read. Omit to grant the whole connection, which a request of another backend needs. A process or container gives its `publicUrl`, a machine its `host`.
            fields: [Property];
        }
    }
}

declaration::handle! {
    /// Checks of an endpoint, one in each interval. Any failure in an interval counts once.
    pub fn probe(
        /// An HTTP, HTTPS, TCP, or TLS endpoint. TCP endpoints include the port.
        endpoint: String,
        every: String,
    ) -> Probe {
        kind { tag: "probe" }
        options {
            /// Machine that runs this probe. Defaults to the machine that probes routes.
            on: Machine;
            /// Maximum time to wait for an answer. Defaults to the check interval.
            timeout: String;
        }
    }
}

declaration::handle! {
    /// Requests that visitors send to a process or container over its routes, counted by the proxy. An answer with status 500 or above is bad.
    pub fn requests(to: IndicatorRequestsFieldsTo) -> Requests {
        kind { tag: "requests" }
        options {
            /// Time within which an answer is good, such as `300ms`. Omit to count failures alone.
            within: String;
        }
    }
}

declaration::handle! {
    /// Entrances that receive the requests for every route, and what holds for all of them.
    pub fn ingress(
        /// Machines that answer the requests, each with all routes and certificates, and gateways of Kubernetes clusters. DNS records lead to every one of them. Several keep the routes up when one is lost. State a machine with `addresses` where others than its own lead to it.
        entrances: [IngressEntrancesItem; EntrancesForm],
    ) -> Ingress {
        options {
            /// Address ranges of proxies and load balancers in front of the entrances. Apps get the address and scheme of a visitor from what these forward. The same headers from anybody else are dropped. Omit when visitors connect directly.
            trusted_proxies = "trustedProxies": [String];
            /// Time to live for managed DNS records, in seconds. Amazon Route 53, Cloud DNS, Azure DNS and DigitalOcean need one.
            ttl: i64;
        }
        declares {
            certificates: Acme;
        }
    }
}

declaration::handle! {
    /// Named service instance. Assign resources to it with `serves` and select its machine with a placement rule.
    pub fn instance(
        /// Resource category this instance serves, such as `postgres` or `bucket`.
        service: ResourceKind,
        /// Unique instance name within its environment. The document writes it as `instance:<name>`.
        name = "id": String => address("instance"),
    ) -> Instance {
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// CPUs requested and limited for the self-hosted server. Omit for no limit.
            cpus: f64;
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// Hosted service that runs this instance. Omit to use the hosted service of the environment or backend for the category, or a machine.
            hosted: HostedService;
            /// Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider.
            major: i64;
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            /// Memory requested and limited for the self-hosted server. Omit for its default allocation.
            memory: String;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
            /// Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. A PostgreSQL instance takes a named queue whose receiving app has no database.
            serves: [InstanceServes];
            /// Startup settings of the selected self-hosted engine. PostgreSQL settings replace environment values of the same name.
            settings: {SettingValue};
            /// More PostgreSQL servers that repeat every change of this one. One of them can take its place when it is lost, and they answer the reads of apps that state `maxStaleness`. Each keeps its data on a machine of its own, so leave out `hosted` and `volume`. A development computer runs one server without them. Omit to run one server.
            standbys: Standbys;
            /// Named volume for the self-hosted server's data directory.
            volume: Volume;
        }
    }
}

declaration::handle! {
    /// Remove once the time has passed.
    pub fn expiring(
        /// Lifetime before automatic removal.
        time: String,
    ) -> Expiring {
        kind { tag: "expiring" }
        options {
            /// Start the time again at each new connection from outside the container's network. By default the time runs out regardless of use.
            renew: bool;
        }
    }
}

declaration::handle! {
    /// Development configuration for the computer running the engine.
    pub fn local() -> Local {
        options {
            /// Docker startup and macOS Linux guest settings.
            docker: Docker;
            /// Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default.
            postgres: {SettingValue};
            /// Source of application values on this computer. Omit to inherit the backend's application source.
            secrets: SecretSource;
            /// Overrides for default self-hosted service implementations on the development computer.
            self_hosted = "selfHosted": [SelfHostedService];
        }
        declares {
            containers: [Container];
            daemons: [Daemon];
            instances: [Instance];
            overrides: [Override];
            volumes: [Volume];
        }
    }
}

declaration::handle! {
    /// Machine available for deployment in an environment.
    pub fn machine(
        /// Unique machine name within the backend. The document writes it as `machine:<name>`.
        name = "id": String => address("machine"),
        /// Server at a provider, or an existing machine reached over SSH.
        capacity: Capacity,
    ) -> Machine {
        kind { segment: "machine" }
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Boot disk for a new AWS, Azure, Google Cloud or Incus machine.
            boot: BootDisk;
            /// SSH login, authentication, host verification, routing, and connection settings.
            connection: MachineConnection;
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
            /// Place that fails as a whole, such as a building or a rack. Copies and standbys are spread over machines whose sites differ. Defaults to the zone or region that the supplier names. Over SSH it is unknown until you state it.
            site: String;
            upkeep: Upkeep;
        }
        outputs {
            Public { host }
        }
    }
}

declaration::handle! {
    /// Machine image captured from a boot disk.
    pub fn machine_image(
        /// Unique image name within its environment. The document writes it as `image:<name>`.
        name = "id": String => address("image"),
        /// Stopped machine whose boot disk becomes the image. For an image that already exists, any machine in its account and location.
        machine: Machine,
    ) -> MachineImage {
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
        }
    }
}

declaration::handle! {
    /// Machines that the engine orders while the others lack room, and retires once the work fits without them. Members are named after the pool, such as `machine:burst-1`.
    pub fn machine_pool(
        /// Unique machine-pool name within the backend. The document writes it as `machine-pool:<name>`.
        name = "id": String => address("machine-pool"),
        /// Server that each member is, with its `launch` or `order`.
        capacity: Capacity,
        /// Most members at one time.
        max: i64,
    ) -> MachinePool {
        options {
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Boot disk of each member at AWS, Azure, Google Cloud or Incus.
            boot: BootDisk;
            /// SSH login, authentication, host verification, routing, and connection settings of each member.
            connection: MachineConnection;
            /// Members to keep while the work fits without them. Defaults to none.
            min: i64;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
            /// Place that fails as a whole and holds every member, such as a building. Defaults to the zone or region that the supplier names for each.
            site: String;
            /// Most that all members may cost together. The engine then orders no member without a known price in this currency. Omit to limit their number alone.
            spend: Rate;
            /// Time for which the work has to fit without a member before it leaves. Defaults to 10 minutes.
            stabilization: String;
            upkeep: Upkeep;
        }
    }
}

declaration::handle! {
    /// Unattended alert policy and placement.
    pub fn monitoring() -> Monitoring {
        options {
            /// Default rules to disable. A metric alert can also replace a default rule by name.
            disabled: [DefaultAlert];
            /// Ping an external uptime receiver after a successful evaluation.
            heartbeat: Heartbeat;
            /// Time to keep recovered alerts and their evidence. Omit for 90 days.
            keep: String;
            /// Machine that probes routes and objectives from outside their entrances. Omit to use the first shared store that is no entrance and answers, or the first other machine in name order.
            probe_from = "probeFrom": Machine;
            /// Restore scheduled copies into disposable instances, and with `continuous` replay each PostgreSQL server to its newest instant beside it. Reports stale rehearsals.
            rehearsals: Rehearsals;
        }
    }
}

declaration::handle! {
    /// Gateway through which machines without a public address reach the internet.
    pub fn nat() -> Nat {
        options {
            /// Allocated, unassigned public IPv4 addresses of the provider account. DigitalOcean takes one, Azure up to 16. Omit to let the provider choose.
            addresses: [String];
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
            /// Size of a DigitalOcean gateway, required for a new one. The other providers sell no sizes.
            size: i64;
            /// Range of another subnet that holds the AWS gateway and has its own way to the internet. State it for a subnet in a constrained Availability Zone, where AWS supports no gateway.
            uplink: String;
        }
    }
}

declaration::handle! {
    /// Share of answers that has to be good, with error budget thresholds.
    pub fn objective(
        name: String,
        /// Answers it counts: those of a probe, or those to the requests of visitors.
        of: Indicator,
        /// Expected fraction of good answers over the window, such as 0.999.
        target: f64,
        window: String,
    ) -> Objective {
        options {
            alerts: [BurnRate];
        }
    }
}

declaration::handle! {
    /// An OTLP receiver and observation history that the team can query.
    pub fn observation_store(
        /// Machine that serves the shared observation history.
        on: Machine,
        /// IP address and port the receiver listens on, such as `10.20.0.4:4318` or `[::]:4318`.
        listen: String,
        /// Receiver base URL reachable from the collecting machines, app containers and team clients.
        endpoint: String,
    ) -> ObservationStore {}
}

declaration::handle! {
    /// OTLP endpoint that receives one signal in place of the collector.
    pub fn otlp(
        /// Exact endpoint for this signal, including its complete path for OTLP over HTTP.
        endpoint: String,
    ) -> Otlp {
        options {
            /// Transport for this signal. Inherits the collector protocol when omitted.
            protocol: OtlpProtocol;
        }
    }
}

declaration::handle! {
    /// What differs for one app where it runs.
    pub fn override_(
        /// App receiving the overrides.
        app: App,
    ) -> Override {
        options {
            /// Objects this backend does not create, by the app's resource key: one on the server that serves the app, one another environment grants, or an endpoint elsewhere.
            resources: {OverrideResources};
            /// How a new release takes over from the one that runs. By default all its copies start, get every visitor once they are ready, and the former ones stop.
            rollout: Rollout;
            /// Values that replace those of the app's settings under the same keys, each of the same type.
            settings: {Expression};
        }
    }
}

declaration::handle! {
    /// Placement rule for a workload or service instance, including where it can run, its replica count and process size.
    pub fn place(
        /// App, process, container, daemon, volume, named instance, or resource category to place. The `on` of an app holds for each of its processes, tasks included, whose own rule states none. Its other fields count and size its only process. A volume without a rule goes where the rules of the programs that mount it agree.
        workload: PlaceWorkload,
    ) -> Place {
        options {
            /// CPUs requested and limited per replica of a process here. Omit to use what the process states for every environment.
            cpus: f64;
            /// GPUs required per replica of a process here. Omit to use what the process states for every environment.
            gpus: i64;
            /// Memory requested and limited per replica of a process here. Omit to use what the process states for every environment.
            memory: String;
            /// Eligible machines and machine pools, or one cluster for a process or a volume. Omit to use every machine in the environment that is reserved for nothing else, and its machine pools for a continuous process that keeps no data on a machine. An instance with `hosted` takes no machine. One with `standbys` takes one more than their `count`.
            on: [PlaceOnItem];
            /// Copies of a continuous process, as a count or as a range that follows its use. Defaults to 1. Other workloads support one copy, and a PostgreSQL instance has `standbys`. Hosted services manage their own replicas.
            replicas: Replicas;
            /// Existing Kubernetes service in the namespace that leads to this process from now on. The engine changes nothing of it but the pods it selects, and gives it back once the process or this field leaves.
            service: String;
        }
    }
}

declaration::handle! {
    /// Range of copies whose count follows the use of a program.
    pub fn autoscale(
        /// Fewest copies. With `0`, the program has no copy until a job waits for it, which takes a `queueAge` target.
        min: i64,
        /// Most copies.
        max: i64,
        /// Use that the copies should have on average. The target that takes the most copies decides their count.
        targets: [ScalingTarget; TargetsForm],
    ) -> Autoscale {
        kind { tag: "autoscale" }
        options {
            /// Time for which fewer copies have to suffice before any stops. Defaults to 5 minutes. More copies start at once.
            stabilization: String;
        }
    }
}

declaration::handle! {
    /// A PostgreSQL database.
    pub fn postgres() -> Postgres {
        kind { tag: "postgres", segment: "database" }
        options {
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// How to make a sanitized copy of this database. State `{}` to copy it unchanged. Omit to keep its rows where they are, so a copy starts with the schema and seeds.
            copies: PostgresCopies;
            /// PostgreSQL extensions to install. List each extension once, by its name or with one version.
            extensions: [Extension];
            /// Limits for this database's use of its PostgreSQL server.
            limits: PostgresLimits;
            /// How old the data may be that `readUrl` returns, such as `10s`. Standbys at most this far behind the writer then answer, and the writer where there is none. A read can miss a commit from just before it. Omit to read from the writer.
            max_staleness = "maxStaleness": String;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
            /// Folder of named SQL statements relative to the app. Generation describes them in an isolated PostgreSQL database and writes a typed function for each.
            queries: String;
            /// Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration.
            settings: {SettingValue};
            /// Desired schema, specified by a SQL folder path or a schema configuration with renames, allowed changes and partitions.
            structure: PostgresStructure;
        }
        outputs {
            Public { authority, database, host, port, tls, user }
            Private { password, pool_url = "poolUrl", read_url = "readUrl", url }
        }
    }
}

declaration::handle! {
    /// Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app.
    pub fn bucket<Naming>(
        /// Shared bucket name. Omit to create a bucket private to the app.
        name: Name<Naming> => name(),
    ) -> Bucket<Naming> {
        kind { tag: "bucket", segment: "bucket", shared: ("name", "bucket") }
        options {
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// What a sanitized copy of these objects leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty.
            copies: Copies;
            /// Expire objects after this many whole days. Omit to keep objects until deleted.
            expire: String;
            /// Keep app credentials from deleting or replacing stored objects. Each stays held until `expire`, for 36,500 days at most, even after `lock` is turned off. Defaults to `false`.
            lock: bool;
            /// Web origins, such as `https://shop.example.com`, whose pages can read and write objects with a signed URL. Omit to answer no page.
            origins: [String];
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
            /// Allow object reads without credentials to everybody who reaches the store. On a machine that is its private addresses alone. Defaults to `false`.
            public: bool;
        }
        outputs {
            Public { access_key_id = "accessKeyId", authority, bucket, endpoint, force_path_style = "forcePathStyle", region, request_checksum_calculation = "requestChecksumCalculation", tls }
            Private { secret_access_key = "secretAccessKey" }
        }
    }
}

declaration::handle! {
    /// Cache with isolated keys and pub/sub channels. The server can evict cached keys.
    pub fn cache() -> Cache {
        kind { tag: "cache", segment: "cache" }
        options {
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
        }
        outputs {
            Public { authority, host, port, prefix, tls, user }
            Private { password, url }
        }
    }
}

declaration::handle! {
    /// Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired.
    pub fn kv() -> Kv {
        kind { tag: "kv", segment: "kv" }
        options {
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// What a sanitized copy of these keys leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty.
            copies: Copies;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
        }
        outputs {
            Public { authority, host, port, prefix, tls, user }
            Private { password, url }
        }
    }
}

declaration::handle! {
    /// Append-only event stream that keeps its entries for a declared time.
    pub fn stream() -> Stream {
        kind { tag: "stream", segment: "stream" }
        options {
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// The app's PostgreSQL request it publishes from. Omit to use the app's only PostgreSQL request.
            database: PostgresKey;
            /// Entries stored together in one partition. `keep` and `size` remove whole partitions. Defaults to 200,000.
            entries_per_partition = "entriesPerPartition": i64;
            /// Time to keep an entry, read or not. Defaults to 7 days.
            keep: String;
            /// Type of each record's payload, which the generated connection of each app carries. Without one, a payload is any JSON value.
            message: serde_json::Value;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
            /// Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit.
            size: String;
        }
        outputs {
            Public { app, name, store, tls }
            Private { pool_url = "poolUrl", url }
        }
    }
}

declaration::handle! {
    /// Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs.
    pub fn queue<Naming>(
        /// Name shared by sending and receiving apps.
        name: Name<Naming> => name(),
    ) -> Queue<Naming> {
        kind { tag: "queue", segment: "queue", shared: ("name", "queue") }
        options {
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one.
            database: PostgresKey;
            /// Time to keep a job after it completes or fails. Defaults to 7 days. Dead letters also wait for alert delivery or manual release.
            keep: String;
            /// Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value.
            message: serde_json::Value;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
        }
        outputs {
            Public { name, store, tls }
            Private { pool_url = "poolUrl", url }
        }
    }
}

declaration::handle! {
    /// Receive and process jobs from a named queue. Exactly one app can receive from each named queue.
    pub fn receive(
        /// Named queue this app receives from.
        queue: Queue => without(["database"]),
    ) -> Receive {
        kind { tag: "receive", segment: "queue" }
        options {
            /// The app's PostgreSQL request for processing jobs. State it when the app has more than one.
            database: PostgresKey;
        }
        outputs {
            Public { name, store, tls }
            Private { pool_url = "poolUrl", url }
        }
    }
}

declaration::handle! {
    /// Request sign-in for an app. Identity provider deployment is unavailable.
    pub fn identity() -> Identity {
        kind { tag: "identity", segment: "identity" }
        options {
            /// Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE.
            callback: String;
        }
        outputs {
            Public { audience, callback_output = "callback", client_id = "clientId", discovery_url = "discoveryUrl", issuer, jwks_url = "jwksUrl", scopes, tls }
            Private { client_secret = "clientSecret" }
        }
    }
}

declaration::handle! {
    /// Public address that outlives its machine.
    pub fn reserved_address(
        /// Unique address name within its environment. The document writes it as `address:<name>`.
        name = "id": String => address("address"),
        /// Machine to assign the address to. It also selects the provider account and location.
        on: Machine,
    ) -> ReservedAddress {
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Credential variable prefix for a detached address. Omit to use the account selected by `on`, which an attached address always does.
            credential: String;
            /// Reserve the address in the machine's location without assigning it.
            detached: bool;
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// Address family of a new address. Defaults to IPv4.
            family: AddressFamily;
            /// Provider network interface ID. Specify it when the machine has no unique primary interface.
            interface: String;
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
            /// Azure resource group for the public address. Omit elsewhere.
            resource_group = "resourceGroup": String;
        }
    }
}

declaration::handle! {
    /// Server to remove from its provider account, declared where its machine was.
    pub fn retire_machine(
        machine: Machine,
        /// Account and location of the server to retire. At Hostinger, its renewal ends and it runs until its paid term is over.
        capacity: Capacity,
        /// Provider-assigned ID of the server to retire. The environment must already manage it.
        provider_id = "providerId": String,
    ) -> RetireMachine {
        options {
            /// What becomes of its disks. DigitalOcean, Hostinger and Incus delete the root disk with the server, so state `delete` there.
            storage: StorageDisposition;
        }
    }
}

declaration::handle! {
    /// Map a hostname and path to an app process, container, or identity endpoint.
    pub fn route(
        /// Process, container, or identity endpoint that receives matching requests.
        target: RouteTarget,
    ) -> Route {
        options {
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Edge network that publishes the route without opening a port of an entrance. Every public route of one hostname states the same edge.
            edge: cloudflare::Tunnel;
            /// URL path prefix that matches the path and its descendants. Defaults to `/`.
            path: String;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
            /// Subdomain within the DNS zone. `*` answers for every name one level below the zone that no other route names, and `*.eu` for those below `eu`. Defaults to the zone apex for workloads and `auth` for identity.
            subdomain: String;
            /// Time the reverse proxy waits for an upstream response. Omit for no limit.
            timeout: String;
            /// Who the route answers. `public` publishes its hostname in the DNS zone. `private` answers over HTTPS at port 8443 of the addresses the entrances have in the environment's networks, and a DNS zone at its provider leads the hostname there.
            visibility: Visibility;
            /// DNS zone override for this route. Defaults to the environment's zone.
            zone: Zone;
        }
    }
}

declaration::handle! {
    /// An application or service endpoint that publishes Prometheus metrics in this environment.
    pub fn scrape(
        /// Exact HTTP or HTTPS metrics endpoint, including its path.
        endpoint: String,
        /// Service name in the captured metrics, and any name for a service outside this environment. Use an app's own name to read its metrics beside its containers.
        service: String,
    ) -> Scrape {
        options {
            /// Stable name for this endpoint within the service. Defaults to its host, port and path.
            instance: String;
            /// Maximum response size to ingest from this endpoint. Defaults to 16 MiB.
            maximum: String;
            /// Time allowed for one scrape before recording the endpoint as unavailable. Defaults to the backend's `timeout`, then to one minute.
            timeout: String;
        }
    }
}

declaration::handle! {
    /// Read from the engine's process environment. Supplier and state clients can also use the machine's cloud identity.
    pub fn environment_secrets() -> EnvironmentSecrets {
        kind { tag: "environmentSecrets" }
    }
}

declaration::handle! {
    /// An age file relative to the project folder, holding a JSON object of string values.
    pub fn sealed_file(file: String, identity: SealedFileIdentity) -> SealedFile {
        kind { tag: "sealedFile" }
    }
}

declaration::handle! {
    /// An OpenBao KV v2 entry holding string values.
    pub fn open_bao(endpoint: String, mount: String, path: String) -> OpenBao {
        kind { tag: "openBao" }
        options {
            /// Namespace containing the mount.
            namespace: String;
            /// Variable holding the OpenBao token. Omit to read `BAO_TOKEN`.
            token: String;
            /// Version number. Omit to read the current entry.
            version: i64;
        }
    }
}

declaration::handle! {
    /// Filesystem that several machines mount over NFS. State it as `storage` of a volume.
    pub fn shared_filesystem(
        /// Unique shared-filesystem name within its environment. The document writes it as `shared-filesystem:<name>`.
        name = "id": String => address("shared-filesystem"),
        /// Disk of this environment, directory of an NFS server outside it, or filesystem of a supplier.
        source: FilesystemSource,
    ) -> SharedFilesystem {
        options {
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
        }
    }
}

declaration::handle! {
    /// Static files served directly or produced by an app build.
    pub fn files(
        /// Directory to serve, relative to the repository root or the project built by `from`.
        folder: String,
    ) -> Files {
        kind { tag: "files" }
        options {
            /// Source project that builds the files to serve.
            from_ = "from": Base;
        }
    }
}

declaration::handle! {
    /// Build an existing Dockerfile. A process without an `entry` runs the image command.
    pub fn dockerfile(
        /// Path of the Dockerfile relative to the repository root.
        path: String,
    ) -> Dockerfile {
        kind { tag: "dockerfile" }
        options {
            /// Build context relative to the repository root. Defaults to the Dockerfile's folder.
            context: String;
            /// Further inputs by the name that `FROM` and `COPY --from` read. A name the Dockerfile uses for an image or a stage takes its place.
            contexts: {BuildContext};
            /// What `up` builds and which source it keeps outside the image. By default each edit builds the image.
            develop: DockerfileDevelopment;
            /// Build arguments read by `ARG` instructions. They take what is known before anything starts, such as settings and public URLs. Everyone who can read the image can read them, so mount a private value in `secrets`.
            env: {Expression<Public>};
            /// Private values by the ID that `RUN --mount=type=secret` reads. The image keeps none of them. A `secret` without a name reads the entry with the name of the ID.
            secrets: {Expression<Unnamed>};
            /// Dockerfile stage to export. Defaults to the final stage.
            target: String;
        }
    }
}

declaration::handle! {
    /// Existing container image pinned by digest.
    pub fn image(
        /// Container image reference pinned by digest.
        reference: String,
    ) -> Image {
        kind { tag: "image" }
    }
}

declaration::handle! {
    /// Authenticate through a local SSH agent.
    pub fn ssh_agent() -> SshAgent {
        kind { tag: "sshAgent" }
        options {
            /// OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent.
            key: String;
            /// SSH agent socket path. Defaults to `SSH_AUTH_SOCK`.
            socket: String;
        }
    }
}

declaration::handle! {
    /// OpenSSH user certificate for the private key stored under the machine name.
    pub fn ssh_certificate(
        /// Contents of the OpenSSH user certificate file, usually named `-cert.pub`.
        certificate: String,
    ) -> SshCertificate {
        kind { tag: "sshCertificate" }
    }
}

declaration::handle! {
    /// Range of addresses that a subnet reaches through a machine of its network.
    pub fn static_route(
        to: String,
        /// The next hop. AWS, Azure, and Google use a machine in a separate subnet of this network. DigitalOcean uses a machine attached to the source subnet.
        via: Machine,
    ) -> StaticRoute {}
}

declaration::handle! {
    /// Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`.
    pub fn s3_compatible(
        bucket: String,
        /// URL of the S3 API without the bucket, such as `https://fra1.digitaloceanspaces.com`.
        endpoint: String,
        /// Region that signs the requests, as the store documents it.
        region: String,
    ) -> S3Compatible {
        kind { tag: "s3Compatible" }
        options {
            /// Credential variable prefix for the S3-compatible store.
            credential: String;
        }
    }
}

declaration::handle! {
    /// Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`.
    pub fn postgres_store(url: String) -> PostgresStore {
        kind { tag: "postgresStore" }
        options {
            /// Credential variable prefix for the login's password.
            credential: String;
        }
    }
}

declaration::handle! {
    /// Address range of a network, with the machines and routes in it.
    pub fn subnet(
        /// Range of the subnet inside a block of its network. New subnets take `/16` to `/28` at AWS and DigitalOcean, and up to `/29` at Azure and Google Cloud.
        cidr: String,
    ) -> Subnet {
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// Give the subnet an IPv6 range beside its `cidr`, at AWS or Google Cloud. Google Cloud never takes it back.
            ipv6: Ipv6Access;
            /// AWS Availability Zone or Google Cloud region of the subnet, required for a new one. Omit it at other providers.
            location: String;
            /// Machines with an address in the subnet, and pools whose members get one. A provider's machine joins one subnet.
            machines: [BuilderMachineMachine];
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
        }
        declares {
            nat: Nat;
            routes: [StaticRoute];
        }
    }
}

declaration::handle! {
    /// OpenTelemetry collector that receives the metrics, logs and traces of every app.
    pub fn telemetry(
        /// Collector base URL. HTTP exporters append the path for each signal.
        endpoint: String,
    ) -> Telemetry {
        options {
            /// Request headers the collector asks for, such as an API key, each with the name of the secret that holds its value. No plan, state or log shows the value.
            headers: {String};
            /// Destination of logs. Defaults to the collector.
            logs: Otlp;
            /// Destination of metrics. Defaults to the collector.
            metrics: Otlp;
            /// Export transport. Defaults to OTLP over HTTP with binary protobuf.
            protocol: OtlpProtocol;
            /// Maximum export request size. Defaults to 64 MiB.
            request: String;
            /// Maximum collector response size. Defaults to 4 MiB.
            response: String;
            /// Destination of traces. Defaults to the collector.
            traces: Otlp;
        }
    }
}

declaration::handle! {
    /// Named storage that outlives the workloads mounting it.
    pub fn volume(
        /// Unique volume name within its environment. The document writes it as `volume:<name>`.
        name = "id": String => address("volume"),
    ) -> Volume {
        options {
            /// Machines that can mount the volume at one time. Defaults to `single-machine`. On machines, the other choices need a shared filesystem as `storage`.
            access: VolumeAccess;
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Permissions of the volume's root directory. They are set when the directory is created and when you change them. What programs change stays.
            mode: String;
            /// Owner of the volume's root directory in numbers, as `user` or `user:group`. It is set when the directory is created and when you change it. What programs change stays.
            owner: String;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
            /// Space for everything the volume holds: all versions it keeps, and a restore beside the present data. A cluster requests it for the volume's claim, and grows it when you raise it. Docker sets no limit on a machine. Leave it out beside `storage`.
            size: String;
            /// Disk or shared filesystem that holds the volume. Omit to keep it where its programs run: in Docker on their machine, or in the default storage of their cluster.
            storage: VolumeStorage;
        }
    }
}

declaration::handle! {
    /// Private address space with its subnets and routes.
    pub fn vpc(
        /// Unique network name within its environment. The document writes it as `network:<name>`.
        name = "id": String => address("network"),
        /// Nonoverlapping IPv4 or IPv6 CIDR blocks for the network. A new AWS VPC takes IPv4 blocks from `/16` to `/28`.
        blocks: [String; BlocksForm],
    ) -> Vpc {
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// Have AWS or Google Cloud pick an IPv6 range for the network, beside its `blocks`. Azure takes one you state in `blocks`.
            ipv6: bool;
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            /// SSH source CIDRs for this network, in place of the environment's operators. Required for public SSH on a new provider network when the environment has none.
            operators: [String];
            /// Other networks in this environment to peer with. Declare each peering once.
            peers: [Vpc];
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
            /// Provider, account and location of the network. Omit it for a private network that already connects the machines.
            provider: NetworkProvider;
        }
        declares {
            subnets: [Subnet];
        }
    }
}

declaration::handle! {
    /// Domain managed outside the engine. DNS records are observed through DNS queries.
    pub fn external_zone(
        /// Domain of the zone. The document writes it as `zone:<domain>`.
        domain = "id": String => address("zone"),
    ) -> ExternalZone {
        kind { tag: "externalZone" }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use declaration::{Admitted, Data, Elements, Expression, Name, Named, Naming, Operand, Private, Public, Secrecy, Selection, Setting, Tree, Unnamed, setting};
pub use serde_json::{self, json};
