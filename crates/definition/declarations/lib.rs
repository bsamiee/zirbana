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
pub mod hostinger;
pub mod incus;
pub mod netbird;
pub mod tailscale;

// --- [TYPES] ---------------------------------------------------------------------------

declaration::words! {
    Access {
        Read = "read",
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
        IpNet => |value| value.into_content();
        &str => |value| declaration::Content::text(value);
        String => |value| declaration::Content::text(value);
    }
}

impl Admission {
    pub fn runner() -> Self { Self(declaration::Content::text("runner")) }
}

declaration::choice! {
    /// Transport used to send alert notifications.
    AlertTransport {
        AlertWebhook => |value| value.into_content();
        &AlertWebhook => |value| value.clone().into_content();
        AlertSlack => |value| value.into_content();
        &AlertSlack => |value| value.clone().into_content();
        AlertPagerDuty => |value| value.into_content();
        &AlertPagerDuty => |value| value.clone().into_content();
        AlertMail => |value| value.into_content();
        &AlertMail => |value| value.clone().into_content();
    }
}

declaration::choice! {
    /// Files for every process of this app, by absolute path in its container. State the contents alone, or beside an owner and a mode.
    AppFiles {
        &str => |value| Expression::from(value).into_content();
        String => |value| Expression::from(value).into_content();
        bool => |value| Expression::from(value).into_content();
        i32 => |value| Expression::from(value).into_content();
        i64 => |value| Expression::from(value).into_content();
        u16 => |value| Expression::from(value).into_content();
        u32 => |value| Expression::from(value).into_content();
        Output => |value| Expression::from(value).into_content();
        PrivateOutput => |value| Expression::from(value).into_content();
        &Setting => |value| Expression::from(value).into_content();
        Setting => |value| Expression::from(value).into_content();
        Expression => |value| value.into_content();
        ProgramFile => |value| value.into_content();
        &ProgramFile => |value| value.clone().into_content();
    }
}

declaration::choice! {
    /// Resource and process requests keyed by the names the app uses to access them.
    AppResources {
        Request => |value| value.into_content();
        Postgres => |value| value.into_content();
        &Postgres => |value| value.clone().into_content();
        Bucket => |value| value.into_content();
        &Bucket => |value| value.clone().into_content();
        Cache => |value| value.into_content();
        &Cache => |value| value.clone().into_content();
        Kv => |value| value.into_content();
        &Kv => |value| value.clone().into_content();
        Stream => |value| value.into_content();
        &Stream => |value| value.clone().into_content();
        Queue => |value| value.into_content();
        &Queue => |value| value.clone().into_content();
        Receive => |value| value.into_content();
        &Receive => |value| value.clone().into_content();
        Identity => |value| value.into_content();
        &Identity => |value| value.clone().into_content();
        App => |value| declaration::Content::Only(value.0);
        &App => |value| declaration::Content::Only(value.clone().0);
        ProcessHandle => |value| value.into_content();
        &ProcessHandle => |value| value.clone().into_content();
    }
}

declaration::record! {
    ArchiveDeletion;
}

impl ArchiveDeletion {
    /// Credential variable prefix for deletion. The writer uses a different credential.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", declaration::Content::text(credential))) }

    /// Machine that runs retention. It must not write archives. Omit to run retention through the operator.
    pub fn on(self, on: impl Into<Machine>) -> Self { Self(self.0.with("on", Machine::into_content(on.into()))) }
}

declaration::choice! {
    /// Maximum start attempts. Accepts a positive count or `unlimited`.
    Attempts {
        i32 => |value| declaration::Content::integer(value);
        i64 => |value| declaration::Content::integer(value);
        u16 => |value| declaration::Content::integer(value);
        u32 => |value| declaration::Content::integer(value);
    }
}

impl Attempts {
    pub fn unlimited() -> Self { Self(declaration::Content::text("unlimited")) }
}

declaration::record! {
    /// An explicit schedule and retention policy for recovery copies in the selected bucket.
    BackupSchedule;
}

impl BackupSchedule {
    /// Time between scheduled backup attempts for one database or key-value store.
    pub fn every(self, every: impl Into<String>) -> Self { Self(self.0.with("every", declaration::Content::text(every))) }

    /// Time to keep each copy the schedule made, such as `30d`. The newest one stays, and copies made on request stay until you remove them.
    pub fn keep(self, keep: impl Into<String>) -> Self { Self(self.0.with("keep", declaration::Content::text(keep))) }

    /// Longest time one run may take before it is ended, so that it holds no later one back. Defaults to `every`, which it cannot exceed.
    pub fn within(self, within: impl Into<String>) -> Self { Self(self.0.with("within", declaration::Content::text(within))) }
}

declaration::choice! {
    /// Source project built with its language toolchain and package manager.
    Base {
        Node => |value| value.into_content();
        &Node => |value| value.clone().into_content();
        Python => |value| value.into_content();
        &Python => |value| value.clone().into_content();
        Dotnet => |value| value.into_content();
        &Dotnet => |value| value.clone().into_content();
        Rust => |value| value.into_content();
        &Rust => |value| value.clone().into_content();
    }
}

declaration::choice! {
    /// Source of the daemon executable.
    Binary {
        BinaryFile => |value| value.into_content();
        &BinaryFile => |value| value.clone().into_content();
    }
}

impl Binary {
    pub fn present() -> Self { Self(declaration::Content::text("present")) }
}

declaration::choice! {
    /// Object that satisfies a request: `existing` or `adopt` names one on the server that serves the app, `granted` one another environment grants, `endpoint` one elsewhere.
    Binding {

    }
}

impl Binding {
    /// Database or bucket on that server to use. The engine gives the app a login and never changes or removes the object.
    pub fn existing(existing: impl Into<String>) -> Self { Self(declaration::Content::record().with("existing", declaration::Content::text(existing))) }

    /// Database or bucket on that server to take over. The engine then manages it as one it created.
    pub fn adopt(adopt: impl Into<String>) -> Self { Self(declaration::Content::record().with("adopt", declaration::Content::text(adopt))) }

    /// Object another environment grants to this one, at the revision you reviewed: `<backend>/<environment>/<address>@<revision>`.
    pub fn granted(granted: impl Into<String>) -> Self { Self(declaration::Content::record().with("granted", declaration::Content::text(granted))) }

    /// Endpoint of an object nobody manages here.
    pub fn endpoint(endpoint: impl Into<ExternalEndpoint>) -> Self { Self(declaration::Content::record().with("endpoint", ExternalEndpoint::into_content(endpoint.into()))) }
}

declaration::record! {
    /// Capacity and optional provider disk type for the boot disk of a new machine.
    BootDisk;
}

impl BootDisk {
    /// Provider disk type. Incus uses the type of its storage pool. Azure boot disks take no provisioned IOPS or throughput.
    pub fn kind(self, kind: impl Into<DiskKind>) -> Self { Self(self.0.with("kind", DiskKind::into_content(kind.into()))) }

    pub fn size(self, size: impl Into<String>) -> Self { Self(self.0.with("size", declaration::Content::text(size))) }
}

declaration::record! {
    BuildImages;
}

impl BuildImages {
    pub fn builder(self, builder: impl Into<String>) -> Self { Self(self.0.with("builder", declaration::Content::text(builder))) }

    pub fn runtime(self, runtime: impl Into<String>) -> Self { Self(self.0.with("runtime", declaration::Content::text(runtime))) }
}

declaration::record! {
    BurnRate;
}

impl BurnRate {
    /// Fraction of the objective's error budget that can be used in both windows.
    pub fn budget(self, budget: impl Into<f64>) -> Self { Self(self.0.with("budget", declaration::Content::number(budget))) }

    pub fn long(self, long: impl Into<String>) -> Self { Self(self.0.with("long", declaration::Content::text(long))) }

    pub fn name(self, name: impl Into<String>) -> Self { Self(self.0.with("name", declaration::Content::text(name))) }

    pub fn severity(self, severity: Severity) -> Self { Self(self.0.with("severity", severity.into_content())) }

    pub fn short(self, short: impl Into<String>) -> Self { Self(self.0.with("short", declaration::Content::text(short))) }
}

declaration::choice! {
    /// Server at a provider, or an existing machine reached over SSH.
    Capacity {
        Ssh => |value| value.into_content();
        &Ssh => |value| value.clone().into_content();
        digitalocean::Droplet => |value| value.into_content();
        &digitalocean::Droplet => |value| value.clone().into_content();
        aws::Ec2 => |value| value.into_content();
        &aws::Ec2 => |value| value.clone().into_content();
        azure::VirtualMachine => |value| value.into_content();
        &azure::VirtualMachine => |value| value.clone().into_content();
        google::Compute => |value| value.into_content();
        &google::Compute => |value| value.clone().into_content();
        hostinger::Vps => |value| value.into_content();
        &hostinger::Vps => |value| value.clone().into_content();
        incus::Machine => |value| value.into_content();
        &incus::Machine => |value| value.clone().into_content();
    }
}

declaration::choice! {
    /// Processes, containers and daemons that must be ready before this one starts. An app stands for its only process.
    ContainerAfter {
        App => |value| declaration::Content::Only(value.0);
        &App => |value| declaration::Content::Only(value.clone().0);
        ProcessHandle => |value| value.into_content();
        &ProcessHandle => |value| value.clone().into_content();
        Container => |value| value.into_content();
        &Container => |value| value.clone().into_content();
        Daemon => |value| value.into_content();
        &Daemon => |value| value.clone().into_content();
    }
}

declaration::choice! {
    /// Files for the container, by absolute path. State the contents alone, or beside an owner and a mode.
    ContainerFiles {
        &str => |value| Expression::from(value).into_content();
        String => |value| Expression::from(value).into_content();
        bool => |value| Expression::from(value).into_content();
        i32 => |value| Expression::from(value).into_content();
        i64 => |value| Expression::from(value).into_content();
        u16 => |value| Expression::from(value).into_content();
        u32 => |value| Expression::from(value).into_content();
        Output => |value| Expression::from(value).into_content();
        PrivateOutput => |value| Expression::from(value).into_content();
        &Setting => |value| Expression::from(value).into_content();
        Setting => |value| Expression::from(value).into_content();
        Expression => |value| value.into_content();
        ProgramFile => |value| value.into_content();
        &ProgramFile => |value| value.clone().into_content();
    }
}

declaration::record! {
    /// What a sanitized copy of an environment's data, from which a checkout or preview starts, leaves out.
    Copies;
}

impl Copies {
    /// Keys or object names that stay behind, such as `session:*`, as the app writes them.
    pub fn omit(self, omit: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("omit", omit.into_iter().map(|item| declaration::Content::text(item)))) }
}

declaration::choice! {
    /// Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest.
    DaemonAfter {
        App => |value| declaration::Content::Only(value.0);
        &App => |value| declaration::Content::Only(value.clone().0);
        ProcessHandle => |value| value.into_content();
        &ProcessHandle => |value| value.clone().into_content();
        Container => |value| value.into_content();
        &Container => |value| value.clone().into_content();
        Daemon => |value| value.into_content();
        &Daemon => |value| value.clone().into_content();
    }
}

declaration::choice! {
    /// Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change.
    DaemonFiles {
        &str => |value| Expression::from(value).into_content();
        String => |value| Expression::from(value).into_content();
        bool => |value| Expression::from(value).into_content();
        i32 => |value| Expression::from(value).into_content();
        i64 => |value| Expression::from(value).into_content();
        u16 => |value| Expression::from(value).into_content();
        u32 => |value| Expression::from(value).into_content();
        Output => |value| Expression::from(value).into_content();
        PrivateOutput => |value| Expression::from(value).into_content();
        &Setting => |value| Expression::from(value).into_content();
        Setting => |value| Expression::from(value).into_content();
        Expression => |value| value.into_content();
        ProgramFile => |value| value.into_content();
        &ProgramFile => |value| value.clone().into_content();
    }
}

declaration::words! {
    DefaultAlert {
        RouteUnreachable = "route-unreachable",
        BackupLate = "backup-late",
        CertificateExpiring = "certificate-expiring",
        DiskFull = "disk-full",
        DeadJob = "dead-job",
        RelayStuck = "relay-stuck",
        RestartLoop = "restart-loop",
        DatabaseUnreachable = "database-unreachable",
        RehearsalLate = "rehearsal-late",
        Drift = "drift",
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

    }
}

impl DiskPlacement {
    pub fn resource_group(resource_group: impl Into<String>) -> Self { Self(declaration::Content::record().with("resourceGroup", declaration::Content::text(resource_group))) }

    pub fn storage_pool(storage_pool: impl Into<String>) -> Self { Self(declaration::Content::record().with("storagePool", declaration::Content::text(storage_pool))) }
}

declaration::choice! {
    /// Position at which the provider attaches the disk.
    DiskSlot {

    }
}

impl DiskSlot {
    pub fn device(device: impl Into<String>) -> Self { Self(declaration::Content::record().with("device", declaration::Content::text(device))) }

    pub fn lun(lun: impl Into<i64>) -> Self { Self(declaration::Content::record().with("lun", declaration::Content::integer(lun))) }
}

declaration::record! {
    /// Configuration for Docker on the development computer.
    Docker;
}

impl Docker {
    /// Virtual CPUs for the Linux guest on macOS. Omit to use Lima's default.
    pub fn cpus(self, cpus: impl Into<i64>) -> Self { Self(self.0.with("cpus", declaration::Content::integer(cpus))) }

    /// Memory for the Linux guest on macOS. Omit to use Lima's default.
    pub fn memory(self, memory: impl Into<String>) -> Self { Self(self.0.with("memory", declaration::Content::text(memory))) }

    /// Automatic Docker startup policy. Omit to start Docker on first use.
    pub fn start(self, start: DockerStart) -> Self { Self(self.0.with("start", start.into_content())) }
}

declaration::words! {
    /// Automatic Docker startup policy for the development computer.
    DockerStart {
        Login = "login",
    }
}

declaration::record! {
    /// Dockerfile stage for development and the source `up` copies into its containers.
    DockerfileDevelopment;
}

impl DockerfileDevelopment {
    /// Absolute path in the container by folder or file of the build context, relative to the repository root. The image is built without them, so an edit there leaves it alone. Manifests and lockfiles stay in the build, and an edit of one builds it again, as every other edit in the context does.
    pub fn sync(self, name: impl Into<String>, value: impl Into<String>) -> Self { Self(self.0.entered("sync", name, declaration::Content::text(value))) }

    /// Stage with the dependencies and tools of development. Defaults to `target` of the Dockerfile.
    pub fn target(self, target: impl Into<String>) -> Self { Self(self.0.with("target", declaration::Content::text(target))) }
}

declaration::choice! {
    /// An extension name from the server catalog, optionally pinned to one of its versions.
    Extension {
        &str => |value| declaration::Content::text(value);
        String => |value| declaration::Content::text(value);
    }
}

impl Extension {
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self { Self(declaration::Content::record().with("name", declaration::Content::text(name)).with("version", declaration::Content::text(version))) }
}

declaration::record! {
    /// Endpoint of a database, cache, key-value store, bucket or program that runs elsewhere.
    ExternalEndpoint;
}

impl ExternalEndpoint {
    /// Supplier account the endpoint is expected in. `up` refuses a database server it finds in another one.
    pub fn account(self, account: impl Into<String>) -> Self { Self(self.0.with("account", declaration::Content::text(account))) }

    /// Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`.
    pub fn fields(self, fields: impl Into<ExternalEndpointFields>) -> Self { Self(self.0.with("fields", ExternalEndpointFields::into_content(fields.into()))) }

    /// Who owns the data there.
    pub fn owner(self, owner: impl Into<String>) -> Self { Self(self.0.with("owner", declaration::Content::text(owner))) }

    /// What the engine may change in the database. The default `read` changes nothing there, and `reconcile` is refused so far.
    pub fn schema(self, schema: SchemaAuthority) -> Self { Self(self.0.with("schema", schema.into_content())) }
}

declaration::record! {
    /// Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`.
    ExternalEndpointFields;
}

impl ExternalEndpointFields {
    pub fn access_key_id(self, access_key_id: impl Into<Expression>) -> Self { Self(self.0.with("accessKeyId", Expression::into_content(access_key_id.into()))) }

    pub fn app(self, app: impl Into<Expression>) -> Self { Self(self.0.with("app", Expression::into_content(app.into()))) }

    pub fn audience(self, audience: impl Into<Expression>) -> Self { Self(self.0.with("audience", Expression::into_content(audience.into()))) }

    pub fn authority(self, authority: impl Into<Expression>) -> Self { Self(self.0.with("authority", Expression::into_content(authority.into()))) }

    pub fn bucket(self, bucket: impl Into<Expression>) -> Self { Self(self.0.with("bucket", Expression::into_content(bucket.into()))) }

    pub fn callback(self, callback: impl Into<Expression>) -> Self { Self(self.0.with("callback", Expression::into_content(callback.into()))) }

    pub fn client_id(self, client_id: impl Into<Expression>) -> Self { Self(self.0.with("clientId", Expression::into_content(client_id.into()))) }

    pub fn client_secret(self, client_secret: impl Into<Expression>) -> Self { Self(self.0.with("clientSecret", Expression::into_content(client_secret.into()))) }

    pub fn database(self, database: impl Into<Expression>) -> Self { Self(self.0.with("database", Expression::into_content(database.into()))) }

    pub fn discovery_url(self, discovery_url: impl Into<Expression>) -> Self { Self(self.0.with("discoveryUrl", Expression::into_content(discovery_url.into()))) }

    pub fn endpoint(self, endpoint: impl Into<Expression>) -> Self { Self(self.0.with("endpoint", Expression::into_content(endpoint.into()))) }

    pub fn force_path_style(self, force_path_style: impl Into<Expression>) -> Self { Self(self.0.with("forcePathStyle", Expression::into_content(force_path_style.into()))) }

    pub fn host(self, host: impl Into<Expression>) -> Self { Self(self.0.with("host", Expression::into_content(host.into()))) }

    pub fn issuer(self, issuer: impl Into<Expression>) -> Self { Self(self.0.with("issuer", Expression::into_content(issuer.into()))) }

    pub fn jwks_url(self, jwks_url: impl Into<Expression>) -> Self { Self(self.0.with("jwksUrl", Expression::into_content(jwks_url.into()))) }

    pub fn name(self, name: impl Into<Expression>) -> Self { Self(self.0.with("name", Expression::into_content(name.into()))) }

    pub fn password(self, password: impl Into<Expression>) -> Self { Self(self.0.with("password", Expression::into_content(password.into()))) }

    pub fn pool_url(self, pool_url: impl Into<Expression>) -> Self { Self(self.0.with("poolUrl", Expression::into_content(pool_url.into()))) }

    pub fn port(self, port: impl Into<Expression>) -> Self { Self(self.0.with("port", Expression::into_content(port.into()))) }

    pub fn prefix(self, prefix: impl Into<Expression>) -> Self { Self(self.0.with("prefix", Expression::into_content(prefix.into()))) }

    pub fn public_url(self, public_url: impl Into<Expression>) -> Self { Self(self.0.with("publicUrl", Expression::into_content(public_url.into()))) }

    pub fn read_url(self, read_url: impl Into<Expression>) -> Self { Self(self.0.with("readUrl", Expression::into_content(read_url.into()))) }

    pub fn region(self, region: impl Into<Expression>) -> Self { Self(self.0.with("region", Expression::into_content(region.into()))) }

    pub fn request_checksum_calculation(self, request_checksum_calculation: impl Into<Expression>) -> Self { Self(self.0.with("requestChecksumCalculation", Expression::into_content(request_checksum_calculation.into()))) }

    pub fn scopes(self, scopes: impl Into<Expression>) -> Self { Self(self.0.with("scopes", Expression::into_content(scopes.into()))) }

    pub fn secret_access_key(self, secret_access_key: impl Into<Expression>) -> Self { Self(self.0.with("secretAccessKey", Expression::into_content(secret_access_key.into()))) }

    pub fn store(self, store: impl Into<Expression>) -> Self { Self(self.0.with("store", Expression::into_content(store.into()))) }

    pub fn tls(self, tls: impl Into<Expression>) -> Self { Self(self.0.with("tls", Expression::into_content(tls.into()))) }

    pub fn url(self, url: impl Into<Expression>) -> Self { Self(self.0.with("url", Expression::into_content(url.into()))) }

    pub fn user(self, user: impl Into<Expression>) -> Self { Self(self.0.with("user", Expression::into_content(user.into()))) }

    pub fn value(self, value: impl Into<Expression>) -> Self { Self(self.0.with("value", Expression::into_content(value.into()))) }
}

declaration::choice! {
    /// Database, cache, key-value store or bucket of an app, a shared bucket, or a process, container or machine.
    GrantFrom {
        Postgres => |value| value.into_content();
        &Postgres => |value| value.clone().into_content();
        Bucket => |value| value.into_content();
        &Bucket => |value| value.clone().into_content();
        Cache => |value| value.into_content();
        &Cache => |value| value.clone().into_content();
        Kv => |value| value.into_content();
        &Kv => |value| value.clone().into_content();
        Stream => |value| value.into_content();
        &Stream => |value| value.clone().into_content();
        Queue => |value| value.into_content();
        &Queue => |value| value.clone().into_content();
        Receive => |value| value.into_content();
        &Receive => |value| value.clone().into_content();
        Identity => |value| value.into_content();
        &Identity => |value| value.clone().into_content();
        App => |value| declaration::Content::Only(value.0);
        &App => |value| declaration::Content::Only(value.clone().0);
        ProcessHandle => |value| value.into_content();
        &ProcessHandle => |value| value.clone().into_content();
        Container => |value| value.into_content();
        &Container => |value| value.clone().into_content();
        Machine => |value| value.into_content();
        &Machine => |value| value.clone().into_content();
    }
}

declaration::record! {
    Heartbeat;
}

impl Heartbeat {
    /// External endpoint that accepts an HTTP POST and reports missed pings.
    pub fn endpoint(self, endpoint: impl Into<String>) -> Self { Self(self.0.with("endpoint", declaration::Content::text(endpoint))) }

    /// Minimum time between successful pings.
    pub fn every(self, every: impl Into<String>) -> Self { Self(self.0.with("every", declaration::Content::text(every))) }
}

declaration::record! {
    /// Contents and mode of a host file. Keep secrets in secret sources.
    HostFile;
}

impl HostFile {
    pub fn content(self, content: impl Into<String>) -> Self { Self(self.0.with("content", declaration::Content::text(content))) }

    /// Permissions. Defaults to `0644`.
    pub fn mode(self, mode: impl Into<String>) -> Self { Self(self.0.with("mode", declaration::Content::text(mode))) }
}

declaration::choice! {
    /// OpenSSH host verification by pinned key or certificate authority.
    HostIdentity {

    }
}

impl HostIdentity {
    /// Expected OpenSSH host public key.
    pub fn host_key(host_key: impl Into<String>) -> Self { Self(declaration::Content::record().with("hostKey", declaration::Content::text(host_key))) }

    /// OpenSSH public key of the authority trusted to sign host certificates.
    pub fn host_authority(host_authority: impl Into<String>) -> Self { Self(declaration::Content::record().with("hostAuthority", declaration::Content::text(host_authority))) }
}

declaration::choice! {
    /// Hosted service for a resource category. Regional offerings specify their own provider and region.
    HostedService {
        aws::Rds => |value| value.into_content();
        &aws::Rds => |value| value.clone().into_content();
        azure::FlexibleServer => |value| value.into_content();
        &azure::FlexibleServer => |value| value.clone().into_content();
        google::CloudSql => |value| value.into_content();
        &google::CloudSql => |value| value.clone().into_content();
        digitalocean::Postgres => |value| value.into_content();
        &digitalocean::Postgres => |value| value.clone().into_content();
        aws::ObjectStorage => |value| value.into_content();
        &aws::ObjectStorage => |value| value.clone().into_content();
        digitalocean::Spaces => |value| value.into_content();
        &digitalocean::Spaces => |value| value.clone().into_content();
        cloudflare::ObjectStorage => |value| value.into_content();
        &cloudflare::ObjectStorage => |value| value.clone().into_content();
    }
}

declaration::choice! {
    /// Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. A PostgreSQL instance takes a named queue whose receiving app has no database.
    InstanceServes {
        App => |value| value.into_content();
        &App => |value| value.clone().into_content();
        Queue => |value| value.into_content();
        &Queue => |value| value.clone().into_content();
    }
}

declaration::choice! {
    /// An IPv4 or IPv6 address with prefix length
    IpNet {
        &str => |value| declaration::Content::text(value);
        String => |value| declaration::Content::text(value);
    }
}

declaration::words! {
    /// Type of a JSON value.
    JsonType {
        Object = "object",
        Array = "array",
        String = "string",
        Number = "number",
        Integer = "integer",
        Boolean = "boolean",
        Null = "null",
    }
}

declaration::record! {
    /// Readiness and shutdown settings for an application process or container.
    Lifecycle;
}

impl Lifecycle {
    /// Readiness probe. By default the health check of the image decides, then a connection to `port`. Without either, it is ready once it runs.
    pub fn ready(self, ready: impl Into<Ready>) -> Self { Self(self.0.with("ready", Ready::into_content(ready.into()))) }

    /// How the program takes up a file whose `change` is `reload`. By default it gets the signal `HUP`.
    pub fn reload(self, reload: impl Into<Reload>) -> Self { Self(self.0.with("reload", Reload::into_content(reload.into()))) }

    /// Shutdown signal and grace period.
    pub fn stop(self, stop: impl Into<Stop>) -> Self { Self(self.0.with("stop", Stop::into_content(stop.into()))) }
}

declaration::choice! {
    /// When the engine removes a container.
    Lifetime {
        Expiring => |value| value.into_content();
        &Expiring => |value| value.clone().into_content();
    }
}

impl Lifetime {
    pub fn stable() -> Self { Self(declaration::Content::text("stable")) }
}

declaration::record! {
    /// Resource limits for a native service.
    Limits;
}

impl Limits {
    /// Maximum CPU allocation.
    pub fn cpus(self, cpus: impl Into<i64>) -> Self { Self(self.0.with("cpus", declaration::Content::integer(cpus))) }

    /// Maximum open file descriptors.
    pub fn files(self, files: impl Into<i64>) -> Self { Self(self.0.with("files", declaration::Content::integer(files))) }

    /// Maximum memory usage.
    pub fn memory(self, memory: impl Into<String>) -> Self { Self(self.0.with("memory", declaration::Content::text(memory))) }
}

declaration::record! {
    /// Log file limits for a Docker container or a launchd job.
    Logs;
}

impl Logs {
    /// Maximum number of files including the active log. By default only the active log remains.
    pub fn max_files(self, max_files: impl Into<i64>) -> Self { Self(self.0.with("maxFiles", declaration::Content::integer(max_files))) }

    /// Log size before rotation. Defaults to 50 MB.
    pub fn max_size(self, max_size: impl Into<String>) -> Self { Self(self.0.with("maxSize", declaration::Content::text(max_size))) }
}

declaration::record! {
    /// SSH authentication, host verification, and connection settings.
    MachineConnection;
}

impl MachineConnection {
    /// SSH algorithm preferences, ordered from most preferred to least preferred.
    pub fn algorithms(self, algorithms: impl Into<SshAlgorithms>) -> Self { Self(self.0.with("algorithms", SshAlgorithms::into_content(algorithms.into()))) }

    /// Expected SSH host key or certificate authority. Omit to record the host key on the first apply and require it on later connections.
    pub fn host(self, host: impl Into<HostIdentity>) -> Self { Self(self.0.with("host", HostIdentity::into_content(host.into()))) }

    /// SSH login identity. Defaults to the private key stored under the machine name.
    pub fn identity(self, identity: impl Into<SshIdentity>) -> Self { Self(self.0.with("identity", SshIdentity::into_content(identity.into()))) }

    /// Machine in this environment to use as an SSH jump host.
    pub fn jump(self, jump: impl Into<Machine>) -> Self { Self(self.0.with("jump", Machine::into_content(jump.into()))) }

    /// Interval of inactivity before sending an SSH keepalive. Defaults to 15 seconds.
    pub fn keepalive(self, keepalive: impl Into<String>) -> Self { Self(self.0.with("keepalive", declaration::Content::text(keepalive))) }

    /// SSH port on a provider's server. Defaults to 22. New servers listen on it from their first boot, on Hostinger only by a post-install script.
    pub fn port(self, port: impl Into<i64>) -> Self { Self(self.0.with("port", declaration::Content::integer(port))) }

    /// Use a private address reachable from the engine. Defaults to the kind a new server launches with. On a server that exists, a public address comes before a private one.
    pub fn private(self, private: bool) -> Self { Self(self.0.with("private", declaration::Content::flag(private))) }

    /// Maximum concurrent commands on the connection. Defaults to 10, the limit of an OpenSSH server that states none.
    pub fn sessions(self, sessions: impl Into<i64>) -> Self { Self(self.0.with("sessions", declaration::Content::integer(sessions))) }

    /// Timeout for connecting and authenticating. Defaults to 30 seconds.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", declaration::Content::text(timeout))) }

    /// Consecutive unanswered keepalives before disconnecting. Defaults to 3.
    pub fn unanswered(self, unanswered: impl Into<i64>) -> Self { Self(self.0.with("unanswered", declaration::Content::integer(unanswered))) }

    /// Login on a provider's server. Defaults to `root`. AWS needs it stated. Azure, DigitalOcean and Google need one other than `root`, which Hostinger creates only by a post-install script.
    pub fn user(self, user: impl Into<String>) -> Self { Self(self.0.with("user", declaration::Content::text(user))) }
}

declaration::record! {
    /// Repeating window in which one enrolled machine at a time receives security updates, Docker updates and any reboot they require.
    Maintenance;
}

impl Maintenance {
    /// Five-field cron expression in UTC, or with an IANA zone appended in brackets, such as `0 2 * * SUN [Europe/Vienna]`.
    pub fn opens(self, opens: impl Into<String>) -> Self { Self(self.0.with("opens", declaration::Content::text(opens))) }

    /// How long the window stays open. Work already dispatched finishes before another host starts.
    pub fn within(self, within: impl Into<String>) -> Self { Self(self.0.with("within", declaration::Content::text(within))) }
}

declaration::choice! {
    /// Private connectivity over an existing overlay network.
    Mesh {
        tailscale::Tailnet => |value| value.into_content();
        &tailscale::Tailnet => |value| value.clone().into_content();
        netbird::Network => |value| value.into_content();
        &netbird::Network => |value| value.clone().into_content();
    }
}

declaration::record! {
    /// JSON Schema of a message. State one type: `type` with its `properties` or `items`, `enum`, `const`, `anyOf`, `oneOf`, or a `$ref` to one of its `$defs`.
    Message;
}

impl Message {
    /// Schemas by name, which a `$ref` such as `#/$defs/Line` stands for. Each becomes a type of its own.
    pub fn defs(self, name: impl Into<String>, value: impl Into<Subschema>) -> Self { Self(self.0.entered("$defs", name, Subschema::into_content(value.into()))) }

    /// Schema it stands for: `#/$defs/<name>` for a definition, or `#` for the whole message. A schema can refer to itself.
    pub fn ref_(self, ref_: impl Into<String>) -> Self { Self(self.0.with("$ref", declaration::Content::text(ref_))) }

    /// Fields that `properties` does not name: `false` to refuse them, or a schema for their values. Without it they pass and have no type.
    pub fn additional_properties(self, additional_properties: impl Into<MessageAdditionalProperties>) -> Self { Self(self.0.with("additionalProperties", MessageAdditionalProperties::into_content(additional_properties.into()))) }

    /// Types it can have.
    pub fn any_of(self, any_of: impl IntoIterator<Item = impl Into<Subschema>>) -> Self { Self(self.0.extended("anyOf", any_of.into_iter().map(|item| Subschema::into_content(item.into())))) }

    /// The one value it can have.
    pub fn const_(self, const_: impl Into<SettingValue>) -> Self { Self(self.0.with("const", SettingValue::into_content(const_.into()))) }

    /// Comment that the generated type carries.
    pub fn description(self, description: impl Into<String>) -> Self { Self(self.0.with("description", declaration::Content::text(description))) }

    /// Every value it can have.
    pub fn enum_(self, enum_: impl IntoIterator<Item = impl Into<SettingValue>>) -> Self { Self(self.0.extended("enum", enum_.into_iter().map(|item| SettingValue::into_content(item.into())))) }

    /// Type of each item of an array.
    pub fn items(self, items: impl Into<Subschema>) -> Self { Self(self.0.with("items", Subschema::into_content(items.into()))) }

    /// Types it can have, exactly one at a time.
    pub fn one_of(self, one_of: impl IntoIterator<Item = impl Into<Subschema>>) -> Self { Self(self.0.extended("oneOf", one_of.into_iter().map(|item| Subschema::into_content(item.into())))) }

    /// Fields of an object by name.
    pub fn properties(self, name: impl Into<String>, value: impl Into<Subschema>) -> Self { Self(self.0.entered("properties", name, Subschema::into_content(value.into()))) }

    /// Names of the fields that every object has. The others can be absent.
    pub fn required(self, required: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("required", required.into_iter().map(|item| declaration::Content::text(item)))) }

    pub fn type_(self, type_: JsonType) -> Self { Self(self.0.with("type", type_.into_content())) }
}

declaration::choice! {
    /// Fields that `properties` does not name: `false` to refuse them, or a schema for their values. Without it they pass and have no type.
    MessageAdditionalProperties {
        bool => |value| declaration::Content::flag(value);
        Subschema => |value| value.into_content();
        &Subschema => |value| value.clone().into_content();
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
        aws::Vpc => |value| value.into_content();
        &aws::Vpc => |value| value.clone().into_content();
        azure::VirtualNetwork => |value| value.into_content();
        &azure::VirtualNetwork => |value| value.clone().into_content();
        digitalocean::Vpc => |value| value.into_content();
        &digitalocean::Vpc => |value| value.clone().into_content();
        google::Vpc => |value| value.into_content();
        &google::Vpc => |value| value.clone().into_content();
    }
}

declaration::words! {
    /// What a program needs when this file alone changes.
    OnChange {
        Restart = "restart",
        Reload = "reload",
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
    /// Process, container, daemon, volume, named instance, or resource category to place.
    PlaceWorkload {
        ResourceKind => |value| value.into_content();
        App => |value| declaration::Content::Only(value.0);
        &App => |value| declaration::Content::Only(value.clone().0);
        ProcessHandle => |value| value.into_content();
        &ProcessHandle => |value| value.clone().into_content();
        Container => |value| value.into_content();
        &Container => |value| value.clone().into_content();
        Daemon => |value| value.into_content();
        &Daemon => |value| value.clone().into_content();
        Instance => |value| value.into_content();
        &Instance => |value| value.clone().into_content();
        Volume => |value| value.into_content();
        &Volume => |value| value.clone().into_content();
    }
}

declaration::record! {
    /// What a sanitized copy of a database, from which a checkout or preview starts, leaves out and changes.
    PostgresCopies;
}

impl PostgresCopies {
    /// Tables whose rows stay behind, such as `audit.*`. The copy has them empty.
    pub fn omit(self, omit: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("omit", omit.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Folder of SQL files relative to the application source. They run in name order in an isolated server before `omit` empties its tables, as an administrator from whom row-level security hides nothing.
    pub fn sanitize(self, sanitize: impl Into<String>) -> Self { Self(self.0.with("sanitize", declaration::Content::text(sanitize))) }
}

declaration::record! {
    /// Connection and temporary disk space limits for one PostgreSQL database.
    PostgresLimits;
}

impl PostgresLimits {
    /// Extra direct connections reserved beyond one per app replica. Defaults to one.
    pub fn reserved_connections(self, reserved_connections: impl Into<i64>) -> Self { Self(self.0.with("reservedConnections", declaration::Content::integer(reserved_connections))) }

    /// Percentage of free disk space available for temporary query files, divided among sessions. By default, all databases share half of the free space.
    pub fn temp_file_percent(self, temp_file_percent: impl Into<i64>) -> Self { Self(self.0.with("tempFilePercent", declaration::Content::integer(temp_file_percent))) }
}

declaration::choice! {
    /// Desired schema, specified by a SQL folder path or a schema configuration with allowed changes.
    PostgresStructure {
        &str => |value| declaration::Content::text(value);
        String => |value| declaration::Content::text(value);
        Structure => |value| value.into_content();
        &Structure => |value| value.clone().into_content();
    }
}

declaration::record! {
    /// Application process or one-time task. Continuous processes restart after exit.
    Process;
}

impl Process {
    /// Processes, containers and daemons that must be ready before this one starts. An app stands for its only process.
    pub fn after(self, after: impl IntoIterator<Item = impl Into<ProcessAfter>>) -> Self { Self(self.0.extended("after", after.into_iter().map(|item| ProcessAfter::into_content(item.into())))) }

    /// CPUs requested and limited per replica, such as `2` or `0.5`. Omit for no limit.
    pub fn cpus(self, cpus: impl Into<f64>) -> Self { Self(self.0.with("cpus", declaration::Content::number(cpus))) }

    /// Development server to run in place of `entry` under `up`, such as `["pnpm", "dev"]`. It gets edited files in place and reloads by itself. By default an edited version starts beside the running one and takes over once it is ready.
    pub fn develop(self, develop: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("develop", develop.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Command and arguments to run inside the image. Omit to use the source's default entry point or the image's configured command.
    pub fn entry(self, entry: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("entry", entry.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Environment values for this process. These replace app environment values under the same variable names.
    pub fn env(self, name: impl Into<String>, value: impl Into<Expression>) -> Self { Self(self.0.entered("env", name, Expression::into_content(value.into()))) }

    /// Files for this process, by absolute path in its container. These replace app files at the same path.
    pub fn files(self, name: impl Into<String>, value: impl Into<ProcessFiles>) -> Self { Self(self.0.entered("files", name, ProcessFiles::into_content(value.into()))) }

    /// Number of GPUs required per replica. Omit to request none.
    pub fn gpus(self, gpus: impl Into<i64>) -> Self { Self(self.0.with("gpus", declaration::Content::integer(gpus))) }

    /// Files and folders whose changes run a release task again during development, relative to the repository root. By default every source file of the app counts.
    pub fn inputs(self, inputs: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("inputs", inputs.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Readiness criteria and shutdown behavior.
    pub fn keep(self, keep: impl Into<Lifecycle>) -> Self { Self(self.0.with("keep", Lifecycle::into_content(keep.into()))) }

    /// Memory requested and limited per replica. Omit for no limit.
    pub fn memory(self, memory: impl Into<String>) -> Self { Self(self.0.with("memory", declaration::Content::text(memory))) }

    /// Named volumes by absolute path in the container.
    pub fn mounts(self, name: impl Into<String>, value: impl Into<Volume>) -> Self { Self(self.0.entered("mounts", name, Volume::into_content(value.into()))) }

    /// Listening port used by routes and readiness. Static file servers default to 8787. Tasks cannot listen on a port.
    pub fn port(self, port: impl Into<i64>) -> Self { Self(self.0.with("port", declaration::Content::integer(port))) }

    /// Run continuously, once per release, as a seed for a new database, on a schedule, or on request.
    pub fn run(self, run: impl Into<ProcessRun>) -> Self { Self(self.0.with("run", ProcessRun::into_content(run.into()))) }

    /// Time one run of a task may take before it is stopped and counts as failed. Omit for no limit. Continuous processes take none.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", declaration::Content::text(timeout))) }
}

declaration::choice! {
    /// Processes, containers and daemons that must be ready before this one starts. An app stands for its only process.
    ProcessAfter {
        App => |value| declaration::Content::Only(value.0);
        &App => |value| declaration::Content::Only(value.clone().0);
        ProcessHandle => |value| value.into_content();
        &ProcessHandle => |value| value.clone().into_content();
        Container => |value| value.into_content();
        &Container => |value| value.clone().into_content();
        Daemon => |value| value.into_content();
        &Daemon => |value| value.clone().into_content();
    }
}

declaration::choice! {
    /// Files for this process, by absolute path in its container. These replace app files at the same path.
    ProcessFiles {
        &str => |value| Expression::from(value).into_content();
        String => |value| Expression::from(value).into_content();
        bool => |value| Expression::from(value).into_content();
        i32 => |value| Expression::from(value).into_content();
        i64 => |value| Expression::from(value).into_content();
        u16 => |value| Expression::from(value).into_content();
        u32 => |value| Expression::from(value).into_content();
        Output => |value| Expression::from(value).into_content();
        PrivateOutput => |value| Expression::from(value).into_content();
        &Setting => |value| Expression::from(value).into_content();
        Setting => |value| Expression::from(value).into_content();
        Expression => |value| value.into_content();
        ProgramFile => |value| value.into_content();
        &ProgramFile => |value| value.clone().into_content();
    }
}

declaration::choice! {
    /// Address of an app's process, such as `app:shop/process:web`.
    ProcessReference {
        App => |value| declaration::Content::Only(value.0);
        &App => |value| declaration::Content::Only(value.clone().0);
        ProcessHandle => |value| value.into_content();
        &ProcessHandle => |value| value.clone().into_content();
    }
}

declaration::choice! {
    /// Run continuously, once per release, as a seed for a new database, on a schedule, or on request.
    ProcessRun {

    }
}

impl ProcessRun {
    pub fn continuous() -> Self { Self(declaration::Content::text("continuous")) }

    pub fn release() -> Self { Self(declaration::Content::text("release")) }

    pub fn manual() -> Self { Self(declaration::Content::text("manual")) }

    pub fn seed(seed: impl Into<PostgresKey>) -> Self { Self(declaration::Content::record().with("seed", PostgresKey::into_content(seed.into()))) }

    pub fn schedule(schedule: impl Into<Schedule>) -> Self { Self(declaration::Content::record().with("schedule", Schedule::into_content(schedule.into()))) }
}

declaration::record! {
    /// File a program reads, with its owner, its mode and what the program needs when it changes.
    ProgramFile;
}

impl ProgramFile {
    /// What the program needs when the contents change while it runs. Another path, owner or mode restarts it.
    pub fn change(self, change: OnChange) -> Self { Self(self.0.with("change", change.into_content())) }

    /// Contents of the file. One private part makes all of it private.
    pub fn content(self, content: impl Into<Expression>) -> Self { Self(self.0.with("content", Expression::into_content(content.into()))) }

    /// Permissions. Defaults to `0600` for private contents and `0644` for public ones.
    pub fn mode(self, mode: impl Into<String>) -> Self { Self(self.0.with("mode", declaration::Content::text(mode))) }

    /// Owner as `user` or `user:group`, each by name or number. Defaults to the user the program runs as.
    pub fn owner(self, owner: impl Into<String>) -> Self { Self(self.0.with("owner", declaration::Content::text(owner))) }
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

declaration::choice! {
    Readiness {
        Ready => |value| value.into_content();
    }
}

impl Readiness {
    pub fn notify() -> Self { Self(declaration::Content::text("notify")) }
}

declaration::choice! {
    /// The workload is ready once the probe answers.
    Ready {

    }
}

impl Ready {
    /// Ready once an HTTP request answers.
    pub fn http(http: impl Into<String>) -> Self { Self(declaration::Content::record().with("http", declaration::Content::text(http))) }

    /// Ready once a port accepts a connection.
    pub fn tcp(tcp: impl Into<i64>) -> Self { Self(declaration::Content::record().with("tcp", declaration::Content::integer(tcp))) }

    /// Ready once a command exits with success.
    pub fn exec(exec: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(declaration::Content::record().with("exec", declaration::Content::List(exec.into_iter().map(|item| declaration::Content::text(item)).collect()))) }

    pub fn within(self, within: impl Into<String>) -> Self { Self(self.0.with("within", declaration::Content::text(within))) }
}

declaration::choice! {
    /// How the engine and the Docker of each machine connect to an image registry.
    RegistryConnection {

    }
}

impl RegistryConnection {
    pub fn http() -> Self { Self(declaration::Content::text("http")) }

    /// HTTPS with a certificate of the authority in this PEM file, stated by its content.
    pub fn authority(authority: impl Into<String>) -> Self { Self(declaration::Content::record().with("authority", declaration::Content::text(authority))) }
}

declaration::record! {
    Rehearsals;
}

impl Rehearsals {
    /// Time between rehearsal attempts for each archive subject.
    pub fn every(self, every: impl Into<String>) -> Self { Self(self.0.with("every", declaration::Content::text(every))) }

    /// Time since the last successful rehearsal before the alert fires.
    pub fn fresh_for(self, fresh_for: impl Into<String>) -> Self { Self(self.0.with("freshFor", declaration::Content::text(fresh_for))) }

    /// Machine that runs disposable restorations. Defaults to the monitoring machine.
    pub fn on(self, on: impl Into<Machine>) -> Self { Self(self.0.with("on", Machine::into_content(on.into()))) }

    /// Maximum time for one rehearsal. Defaults to the interval between attempts.
    pub fn within(self, within: impl Into<String>) -> Self { Self(self.0.with("within", declaration::Content::text(within))) }
}

declaration::choice! {
    /// How a program takes up a changed file while it runs.
    Reload {

    }
}

impl Reload {
    /// Signal for its main process. Nothing reports when the program has handled it, so a readiness check right after it can still see the old state.
    pub fn signal(signal: Signal) -> Self { Self(declaration::Content::record().with("signal", signal.into_content())) }

    /// Command that reloads it and fails when it cannot.
    pub fn command(command: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(declaration::Content::record().with("command", declaration::Content::List(command.into_iter().map(|item| declaration::Content::text(item)).collect()))) }
}

declaration::choice! {
    /// Number of copies, or `each` for one on every eligible machine.
    Replicas {
        i32 => |value| declaration::Content::integer(value);
        i64 => |value| declaration::Content::integer(value);
        u16 => |value| declaration::Content::integer(value);
        u32 => |value| declaration::Content::integer(value);
    }
}

impl Replicas {
    pub fn each() -> Self { Self(declaration::Content::text("each")) }
}

declaration::choice! {
    /// Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend.
    Request {
        Postgres => |value| value.into_content();
        &Postgres => |value| value.clone().into_content();
        Bucket => |value| value.into_content();
        &Bucket => |value| value.clone().into_content();
        Cache => |value| value.into_content();
        &Cache => |value| value.clone().into_content();
        Kv => |value| value.into_content();
        &Kv => |value| value.clone().into_content();
        Stream => |value| value.into_content();
        &Stream => |value| value.clone().into_content();
        Queue => |value| value.into_content();
        &Queue => |value| value.clone().into_content();
        Receive => |value| value.into_content();
        &Receive => |value| value.clone().into_content();
        Identity => |value| value.into_content();
        &Identity => |value| value.clone().into_content();
    }
}

impl Request {
    /// Another app's process, reached through its address.
    pub fn process(process: impl Into<ProcessReference>) -> Self { Self(declaration::Content::record().with("process", ProcessReference::into_content(process.into()))) }
}

declaration::words! {
    /// Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category.
    ResourceKind {
        Postgres = "postgres",
        Bucket = "bucket",
        Cache = "cache",
        Kv = "kv",
        Stream = "stream",
        Identity = "identity",
    }
}

declaration::words! {
    /// Restart policy after a daemon exits.
    Restart {
        Never = "never",
        OnFailure = "on-failure",
        Always = "always",
    }
}

declaration::choice! {
    /// Process, container, or identity endpoint that receives matching requests.
    RouteTarget {
        App => |value| declaration::Content::Only(value.0);
        &App => |value| declaration::Content::Only(value.clone().0);
        ProcessHandle => |value| value.into_content();
        &ProcessHandle => |value| value.clone().into_content();
        Container => |value| value.into_content();
        &Container => |value| value.clone().into_content();
    }
}

impl RouteTarget {
    pub fn identity() -> Self { Self(declaration::Content::text("identity")) }
}

declaration::words! {
    Run {
        Continuous = "continuous",
        Manual = "manual",
    }
}

declaration::record! {
    /// A calendar command, with rules for runs missed during downtime and runs due while another is still active.
    Schedule;
}

impl Schedule {
    /// Five-field cron expression with an optional time zone, such as `0 2 * * * [Europe/Vienna]`. The default zone is UTC.
    pub fn cron(self, cron: impl Into<String>) -> Self { Self(self.0.with("cron", declaration::Content::text(cron))) }

    /// Run the newest missed time, all missed times, or skip missed times.
    pub fn missed(self, missed: MissedTimes) -> Self { Self(self.0.with("missed", missed.into_content())) }

    /// Skip a run when another is active, wait for the earlier one, or allow both to run.
    pub fn overlap(self, overlap: Overlap) -> Self { Self(self.0.with("overlap", overlap.into_content())) }
}

declaration::words! {
    SchemaAuthority {
        Read = "read",
        Reconcile = "reconcile",
    }
}

declaration::words! {
    SchemaRisk {
        DropSchema = "drop-schema",
        DropTable = "drop-table",
        DropColumn = "drop-column",
        DropSequence = "drop-sequence",
        DropType = "drop-type",
        AlterColumnType = "alter-column-type",
        RestartSequence = "restart-sequence",
        ExposeRows = "expose-rows",
    }
}

declaration::words! {
    /// User or system service manager scope.
    Scope {
        User = "user",
        System = "system",
    }
}

declaration::choice! {
    /// Location of the age post-quantum identity that opens the sealed file.
    SealedFileIdentity {
        &str => |value| declaration::Content::text(value);
        String => |value| declaration::Content::text(value);
    }
}

impl SealedFileIdentity {
    pub fn file(file: impl Into<String>) -> Self { Self(declaration::Content::record().with("file", declaration::Content::text(file))) }
}

declaration::choice! {
    /// Existing source of named secret values. The definition holds locations and credential variable names.
    SecretSource {
        EnvironmentSecrets => |value| value.into_content();
        &EnvironmentSecrets => |value| value.clone().into_content();
        SealedFile => |value| value.into_content();
        &SealedFile => |value| value.clone().into_content();
        doppler::Project => |value| value.into_content();
        &doppler::Project => |value| value.clone().into_content();
        aws::SecretsManager => |value| value.into_content();
        &aws::SecretsManager => |value| value.clone().into_content();
        google::SecretManager => |value| value.into_content();
        &google::SecretManager => |value| value.clone().into_content();
        azure::KeyVault => |value| value.into_content();
        &azure::KeyVault => |value| value.clone().into_content();
        OpenBao => |value| value.into_content();
        &OpenBao => |value| value.clone().into_content();
    }
}

declaration::record! {
    /// Independent sources for application values and for the credentials of suppliers, state and exchange. Omitted environment fields inherit the backend's choice.
    SecretSources;
}

impl SecretSources {
    /// Program settings, build inputs, telemetry headers and alert destinations.
    pub fn application(self, application: impl Into<SecretSource>) -> Self { Self(self.0.with("application", SecretSource::into_content(application.into()))) }

    /// Credentials of the store in `exchange`. Omit to use those of `state`.
    pub fn exchange(self, exchange: impl Into<SecretSource>) -> Self { Self(self.0.with("exchange", SecretSource::into_content(exchange.into()))) }

    /// State store credentials and the `ZIRBANA_ROOT_KEY` identity.
    pub fn state(self, state: impl Into<SecretSource>) -> Self { Self(self.0.with("state", SecretSource::into_content(state.into()))) }

    /// Machine keys, cloud and registry logins, archive and deletion credentials.
    pub fn suppliers(self, suppliers: impl Into<SecretSource>) -> Self { Self(self.0.with("suppliers", SecretSource::into_content(suppliers.into()))) }
}

declaration::words! {
    /// Self-hosted service implementation that replaces the default for its category.
    SelfHostedService {
        Redis = "redis",
        Rustfs = "rustfs",
    }
}

declaration::choice! {
    /// How a daemon takes up a changed file while it runs.
    ServiceReload {
        Reload => |value| value.into_content();
    }
}

impl ServiceReload {
    pub fn notify() -> Self { Self(declaration::Content::text("notify")) }
}

declaration::choice! {
    /// Text, a whole number or a boolean.
    SettingValue {
        &str => |value| declaration::Content::text(value);
        String => |value| declaration::Content::text(value);
        i32 => |value| declaration::Content::integer(value);
        i64 => |value| declaration::Content::integer(value);
        u16 => |value| declaration::Content::integer(value);
        u32 => |value| declaration::Content::integer(value);
        bool => |value| declaration::Content::flag(value);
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
    SignalLimit;
}

impl SignalLimit {
    /// Maximum age from receipt.
    pub fn age(self, age: impl Into<String>) -> Self { Self(self.0.with("age", declaration::Content::text(age))) }

    /// Maximum compressed bytes awaiting export per destination. Oldest deliveries drop first.
    pub fn backlog(self, backlog: impl Into<String>) -> Self { Self(self.0.with("backlog", declaration::Content::text(backlog))) }

    /// Maximum total compressed payload bytes. Omit to limit by age alone.
    pub fn size(self, size: impl Into<String>) -> Self { Self(self.0.with("size", declaration::Content::text(size))) }
}

declaration::record! {
    SignalRetention;
}

impl SignalRetention {
    pub fn logs(self, logs: impl Into<SignalLimit>) -> Self { Self(self.0.with("logs", SignalLimit::into_content(logs.into()))) }

    pub fn metrics(self, metrics: impl Into<SignalLimit>) -> Self { Self(self.0.with("metrics", SignalLimit::into_content(metrics.into()))) }

    pub fn traces(self, traces: impl Into<SignalLimit>) -> Self { Self(self.0.with("traces", SignalLimit::into_content(traces.into()))) }
}

declaration::choice! {
    /// Disk to capture. For a snapshot that already exists, a machine in its account and location also locates it.
    SnapshotSource {
        Disk => |value| value.into_content();
        &Disk => |value| value.clone().into_content();
        Machine => |value| value.into_content();
        &Machine => |value| value.clone().into_content();
    }
}

declaration::choice! {
    /// Application source to build, static files to serve, or an existing container image.
    Source {
        Files => |value| value.into_content();
        &Files => |value| value.clone().into_content();
        Dockerfile => |value| value.into_content();
        &Dockerfile => |value| value.clone().into_content();
        Image => |value| value.into_content();
        &Image => |value| value.clone().into_content();
        Base => |value| value.into_content();
        Node => |value| value.into_content();
        &Node => |value| value.clone().into_content();
        Python => |value| value.into_content();
        &Python => |value| value.clone().into_content();
        Dotnet => |value| value.into_content();
        &Dotnet => |value| value.clone().into_content();
        Rust => |value| value.into_content();
        &Rust => |value| value.clone().into_content();
    }
}

declaration::record! {
    /// SSH algorithm preferences by category. Empty lists use the engine defaults.
    SshAlgorithms;
}

impl SshAlgorithms {
    pub fn cipher(self, cipher: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("cipher", cipher.into_iter().map(|item| declaration::Content::text(item)))) }

    pub fn compression(self, compression: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("compression", compression.into_iter().map(|item| declaration::Content::text(item)))) }

    pub fn host_key(self, host_key: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("hostKey", host_key.into_iter().map(|item| declaration::Content::text(item)))) }

    pub fn key_exchange(self, key_exchange: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("keyExchange", key_exchange.into_iter().map(|item| declaration::Content::text(item)))) }

    pub fn mac(self, mac: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("mac", mac.into_iter().map(|item| declaration::Content::text(item)))) }
}

declaration::choice! {
    /// Alternative SSH credentials for signing in to the machine.
    SshIdentity {
        SshAgent => |value| value.into_content();
        &SshAgent => |value| value.clone().into_content();
        SshCertificate => |value| value.into_content();
        &SshCertificate => |value| value.clone().into_content();
    }
}

declaration::words! {
    /// When a daemon starts.
    Start {
        Boot = "boot",
        Login = "login",
        Manual = "manual",
    }
}

declaration::record! {
    /// Shutdown signal and time before forced termination.
    Stop;
}

impl Stop {
    /// Initial shutdown signal. Defaults to `TERM` or the container image's stop signal.
    pub fn signal(self, signal: Signal) -> Self { Self(self.0.with("signal", signal.into_content())) }

    /// Grace period before forced termination. Defaults to 10 seconds.
    pub fn within(self, within: impl Into<String>) -> Self { Self(self.0.with("within", declaration::Content::text(within))) }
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
        aws::S3 => |value| value.into_content();
        &aws::S3 => |value| value.clone().into_content();
        cloudflare::R2 => |value| value.into_content();
        &cloudflare::R2 => |value| value.clone().into_content();
        backblaze::B2 => |value| value.into_content();
        &backblaze::B2 => |value| value.clone().into_content();
        google::Storage => |value| value.into_content();
        &google::Storage => |value| value.clone().into_content();
        azure::Blob => |value| value.into_content();
        &azure::Blob => |value| value.clone().into_content();
        S3Compatible => |value| value.into_content();
        &S3Compatible => |value| value.clone().into_content();
        PostgresStore => |value| value.into_content();
        &PostgresStore => |value| value.clone().into_content();
    }
}

declaration::record! {
    /// SQL schema directory and reconciliation options.
    Structure;
}

impl Structure {
    /// Kinds of potentially destructive changes permitted when reconciling this database.
    pub fn allow(self, allow: impl IntoIterator<Item = SchemaRisk>) -> Self { Self(self.0.extended("allow", allow.into_iter().map(SchemaRisk::into_content))) }

    /// SQL directory relative to the application source.
    pub fn folder(self, folder: impl Into<String>) -> Self { Self(self.0.with("folder", declaration::Content::text(folder))) }

    /// Longest wait of one statement for a lock that blocks the app. Defaults to 3 seconds.
    pub fn lock_timeout(self, lock_timeout: impl Into<String>) -> Self { Self(self.0.with("lockTimeout", declaration::Content::text(lock_timeout))) }
}

declaration::record! {
    /// JSON Schema of a part of a message. State one type, as for the message itself.
    Subschema;
}

impl Subschema {
    /// Schema it stands for: `#/$defs/<name>` for a definition, or `#` for the whole message. A schema can refer to itself.
    pub fn ref_(self, ref_: impl Into<String>) -> Self { Self(self.0.with("$ref", declaration::Content::text(ref_))) }

    /// Fields that `properties` does not name: `false` to refuse them, or a schema for their values. Without it they pass and have no type.
    pub fn additional_properties(self, additional_properties: impl Into<SubschemaAdditionalProperties>) -> Self { Self(self.0.with("additionalProperties", SubschemaAdditionalProperties::into_content(additional_properties.into()))) }

    /// Types it can have.
    pub fn any_of(self, any_of: impl IntoIterator<Item = impl Into<Self>>) -> Self { Self(self.0.extended("anyOf", any_of.into_iter().map(|item| Self::into_content(item.into())))) }

    /// The one value it can have.
    pub fn const_(self, const_: impl Into<SettingValue>) -> Self { Self(self.0.with("const", SettingValue::into_content(const_.into()))) }

    /// Comment that the generated type carries.
    pub fn description(self, description: impl Into<String>) -> Self { Self(self.0.with("description", declaration::Content::text(description))) }

    /// Every value it can have.
    pub fn enum_(self, enum_: impl IntoIterator<Item = impl Into<SettingValue>>) -> Self { Self(self.0.extended("enum", enum_.into_iter().map(|item| SettingValue::into_content(item.into())))) }

    /// Type of each item of an array.
    pub fn items(self, items: impl Into<Self>) -> Self { Self(self.0.with("items", Self::into_content(items.into()))) }

    /// Types it can have, exactly one at a time.
    pub fn one_of(self, one_of: impl IntoIterator<Item = impl Into<Self>>) -> Self { Self(self.0.extended("oneOf", one_of.into_iter().map(|item| Self::into_content(item.into())))) }

    /// Fields of an object by name.
    pub fn properties(self, name: impl Into<String>, value: impl Into<Self>) -> Self { Self(self.0.entered("properties", name, Self::into_content(value.into()))) }

    /// Names of the fields that every object has. The others can be absent.
    pub fn required(self, required: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("required", required.into_iter().map(|item| declaration::Content::text(item)))) }

    pub fn type_(self, type_: JsonType) -> Self { Self(self.0.with("type", type_.into_content())) }
}

declaration::choice! {
    /// Fields that `properties` does not name: `false` to refuse them, or a schema for their values. Without it they pass and have no type.
    SubschemaAdditionalProperties {
        bool => |value| declaration::Content::flag(value);
        Subschema => |value| value.into_content();
        &Subschema => |value| value.clone().into_content();
    }
}

declaration::record! {
    /// Startup, restart, readiness, and shutdown settings for a daemon.
    Supervision;
}

impl Supervision {
    /// Maximum number of start attempts. Unlimited by default.
    pub fn attempts(self, attempts: impl Into<Attempts>) -> Self { Self(self.0.with("attempts", Attempts::into_content(attempts.into()))) }

    /// Readiness probe. A daemon is ready at startup by default.
    pub fn ready(self, ready: impl Into<Readiness>) -> Self { Self(self.0.with("ready", Readiness::into_content(ready.into()))) }

    /// How the daemon takes up a file whose `change` is `reload`. By default it gets the signal `HUP`. `notify` needs `ready` to be `notify` as well.
    pub fn reload(self, reload: impl Into<ServiceReload>) -> Self { Self(self.0.with("reload", ServiceReload::into_content(reload.into()))) }

    /// Restart policy after exit. Daemons restart after failure by default.
    pub fn restart(self, restart: Restart) -> Self { Self(self.0.with("restart", restart.into_content())) }

    /// Start automatically at login for user daemons and at boot for system daemons.
    pub fn start(self, start: Start) -> Self { Self(self.0.with("start", start.into_content())) }

    /// Shutdown signal and grace period.
    pub fn stop(self, stop: impl Into<Stop>) -> Self { Self(self.0.with("stop", Stop::into_content(stop.into()))) }
}

declaration::record! {
    SystemPackages;
}

impl SystemPackages {
    pub fn builder(self, builder: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("builder", builder.into_iter().map(|item| declaration::Content::text(item)))) }

    pub fn runtime(self, runtime: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("runtime", runtime.into_iter().map(|item| declaration::Content::text(item)))) }
}

declaration::record! {
    /// Packages, files, kernel settings and inbound traffic the engine maintains on this Linux host.
    Upkeep;
}

impl Upkeep {
    /// Plain text files, keyed by absolute host path. Removing a path leaves its file in place.
    pub fn files(self, name: impl Into<String>, value: impl Into<HostFile>) -> Self { Self(self.0.entered("files", name, HostFile::into_content(value.into()))) }

    /// Use a host firewall with the same SSH operators and public routes as the provider. Requires nftables and systemd.
    pub fn firewall(self, firewall: bool) -> Self { Self(self.0.with("firewall", declaration::Content::flag(firewall))) }

    /// Native package names to keep installed. Removing a name leaves its package installed.
    pub fn packages(self, packages: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("packages", packages.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Kernel settings written to the running kernel and kept at boot. Removing a setting clears its boot declaration.
    pub fn sysctls(self, name: impl Into<String>, value: impl Into<String>) -> Self { Self(self.0.entered("sysctls", name, declaration::Content::text(value))) }
}

declaration::words! {
    Visibility {
        Public = "public",
        Private = "private",
    }
}

declaration::choice! {
    /// DNS zone at its provider. Without `existing` or `adopt`, the engine reads the one public zone the account holds for this domain.
    Zone {
        cloudflare::Zone => |value| value.into_content();
        &cloudflare::Zone => |value| value.clone().into_content();
        digitalocean::Zone => |value| value.into_content();
        &digitalocean::Zone => |value| value.clone().into_content();
        aws::Route53 => |value| value.into_content();
        &aws::Route53 => |value| value.clone().into_content();
        google::Dns => |value| value.into_content();
        &google::Dns => |value| value.clone().into_content();
        azure::Dns => |value| value.into_content();
        &azure::Dns => |value| value.clone().into_content();
        ExternalZone => |value| value.into_content();
        &ExternalZone => |value| value.clone().into_content();
    }
}

declaration::choice! {
    /// A request of the same app, by its handle or by the key the app gives it, for `postgres`.
    PostgresKey {
        &str => |value| declaration::Content::text(value);
        String => |value| declaration::Content::text(value);
        Postgres => |value| value.into_content();
        &Postgres => |value| value.clone().into_content();
    }
}

declaration::child! {
    /// One of the processes of `app`, for builders that take one.
    ProcessHandle;
}

impl ProcessHandle {
    pub fn host(&self) -> Output { Output::new(declaration::Producer::Child(self.0.clone()), "host") }

    pub fn port(&self) -> Output { Output::new(declaration::Producer::Child(self.0.clone()), "port") }

    pub fn public_url(&self) -> Output { Output::new(declaration::Producer::Child(self.0.clone()), "publicUrl") }

    pub fn url(&self) -> Output { Output::new(declaration::Producer::Child(self.0.clone()), "url") }
}

declaration::handle! {
    /// ACME account that orders the TLS certificates of public routes.
    Acme = declaration::Kind { builder: "acme", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Acme {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Acme {
    /// The ACME directory URL over HTTPS. Omit it to use the ingress provider's default.
    pub fn directory(self, directory: impl Into<String>) -> Self { Self(self.0.with("directory", declaration::Content::text(directory))) }
}

declaration::handle! {
    /// Limit on a stored metric of this environment, which `telemetry alert` judges for each series of the metric.
    Alert = declaration::Kind { builder: "alert", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Alert {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Alert {
    /// Judge the growth of a counter per second in place of its value.
    pub fn rate(self, rate: bool) -> Self { Self(self.0.with("rate", declaration::Content::flag(rate))) }

    /// Service whose series the rule judges. Defaults to every service of the environment.
    pub fn service(self, service: impl Into<String>) -> Self { Self(self.0.with("service", declaration::Content::text(service))) }

    /// Severity for receiver routing. Defaults to warning.
    pub fn severity(self, severity: Severity) -> Self { Self(self.0.with("severity", severity.into_content())) }
}

declaration::handle! {
    /// Named destination for firing alerts and their recoveries.
    AlertReceiver = declaration::Kind { builder: "alertReceiver", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for AlertReceiver {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl AlertReceiver {
    /// Lowest severity to send to this receiver. Defaults to info.
    pub fn minimum(self, minimum: Severity) -> Self { Self(self.0.with("minimum", minimum.into_content())) }

    /// Time allowed for one delivery attempt. Defaults to the monitoring timeout.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", declaration::Content::text(timeout))) }
}

declaration::handle! {
    /// POST a JSON notification to an HTTP or HTTPS receiver.
    AlertWebhook = declaration::Kind { builder: "alertWebhook", tag: Some("alertWebhook"), identity: None, shared: None, segment: None, child: None };
}

impl AlertWebhook {
    /// Request headers and the variable names that supply their values.
    pub fn headers(self, name: impl Into<String>, value: impl Into<String>) -> Self { Self(self.0.entered("headers", name, declaration::Content::text(value))) }
}

declaration::handle! {
    /// Post firing and recovery messages through a Slack incoming webhook.
    AlertSlack = declaration::Kind { builder: "alertSlack", tag: Some("alertSlack"), identity: None, shared: None, segment: None, child: None };
}

declaration::handle! {
    /// Trigger and resolve through the PagerDuty Events API v2 integration.
    AlertPagerDuty = declaration::Kind { builder: "alertPagerDuty", tag: Some("alertPagerDuty"), identity: None, shared: None, segment: None, child: None };
}

impl AlertPagerDuty {
    /// Override the PagerDuty Events API v2 enqueue URL.
    pub fn endpoint(self, endpoint: impl Into<String>) -> Self { Self(self.0.with("endpoint", declaration::Content::text(endpoint))) }
}

declaration::handle! {
    /// Send a message through an SMTP relay for each firing alert and its recovery.
    AlertMail = declaration::Kind { builder: "alertMail", tag: Some("alertMail"), identity: None, shared: None, segment: None, child: None };
}

declaration::handle! {
    /// Deployable application with a source, processes, resource requests, and settings.
    App = declaration::Kind { builder: "app", tag: None, identity: Some("id"), shared: None, segment: None, child: Some(declaration::Child { field: "processes", kind: "process", implied: "web" }) };
}

impl From<&Self> for App {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl App {
    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Environment variables for every process of this app.
    pub fn env(self, name: impl Into<String>, value: impl Into<Expression>) -> Self { Self(self.0.entered("env", name, Expression::into_content(value.into()))) }

    /// Files for every process of this app, by absolute path in its container. State the contents alone, or beside an owner and a mode.
    pub fn files(self, name: impl Into<String>, value: impl Into<AppFiles>) -> Self { Self(self.0.entered("files", name, AppFiles::into_content(value.into()))) }

    /// Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process.
    pub fn process(self, name: impl Into<String>, value: impl Into<Process>) -> Self { Self(self.0.entered("processes", name, Process::into_content(value.into()))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    /// Resource and process requests keyed by the names the app uses to access them.
    pub fn resource(self, name: impl Into<String>, value: impl Into<AppResources>) -> Self { Self(self.0.entered("resources", name, AppResources::into_content(value.into()).linked("process"))) }

    /// Values the app reads by key, each with the type of its value. An environment can override them.
    pub fn setting(self, name: impl Into<String>, value: impl Into<Expression>) -> Self { Self(self.0.entered("settings", name, Expression::into_content(value.into()).declared())) }

    /// Take a part of it for another place: a request or a setting by its handle, or a process by its name.
    #[must_use]
    pub fn select<Part: Selection<Self>>(&self, part: Part) -> Part::Selected { part.select(self) }
}

impl Selection<App> for &Postgres {
    type Selected = Postgres;

    fn select(self, owner: &App) -> Postgres { Postgres(self.0.held_by(&owner.0)) }
}

impl Selection<App> for &Bucket {
    type Selected = Bucket;

    fn select(self, owner: &App) -> Bucket { Bucket(self.0.held_by(&owner.0)) }
}

impl Selection<App> for &Cache {
    type Selected = Cache;

    fn select(self, owner: &App) -> Cache { Cache(self.0.held_by(&owner.0)) }
}

impl Selection<App> for &Kv {
    type Selected = Kv;

    fn select(self, owner: &App) -> Kv { Kv(self.0.held_by(&owner.0)) }
}

impl Selection<App> for &Stream {
    type Selected = Stream;

    fn select(self, owner: &App) -> Stream { Stream(self.0.held_by(&owner.0)) }
}

impl Selection<App> for &Queue {
    type Selected = Queue;

    fn select(self, owner: &App) -> Queue { Queue(self.0.held_by(&owner.0)) }
}

impl Selection<App> for &Receive {
    type Selected = Receive;

    fn select(self, owner: &App) -> Receive { Receive(self.0.held_by(&owner.0)) }
}

impl Selection<App> for &Identity {
    type Selected = Identity;

    fn select(self, owner: &App) -> Identity { Identity(self.0.held_by(&owner.0)) }
}

impl Selection<App> for &Setting {
    type Selected = Setting;

    fn select(self, owner: &App) -> Setting { self.held_by(&owner.0) }
}

impl Selection<App> for &str {
    type Selected = ProcessHandle;

    fn select(self, owner: &App) -> ProcessHandle { ProcessHandle(owner.0.child(self)) }
}

declaration::handle! {
    /// Backend definition containing apps, environments, and defaults shared across deployments.
    Backend = declaration::Kind { builder: "backend", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl Backend {
    /// How a code host promotes revisions and manages previews for this backend.
    pub fn delivery(self, delivery: impl Into<github::Delivery>) -> Self { Self(self.0.with("delivery", github::Delivery::into_content(delivery.into()))) }

    /// Store through which environments of other backends read what this one grants. Defaults to `state`. State the same one in each backend that grants or uses.
    pub fn exchange(self, exchange: impl Into<Store>) -> Self { Self(self.0.with("exchange", Store::into_content(exchange.into()))) }

    /// Default hosted services by resource category. Named environments can override individual categories.
    pub fn hosted(self, hosted: impl IntoIterator<Item = impl Into<HostedService>>) -> Self { Self(self.0.extended("hosted", hosted.into_iter().map(|item| HostedService::into_content(item.into())))) }

    /// Private connectivity shared across machines and CI.
    pub fn network(self, network: impl Into<Mesh>) -> Self { Self(self.0.with("network", Mesh::into_content(network.into()))) }

    /// Registries that need another connection than HTTPS with a publicly trusted certificate, by the host that images name. `apply` sets up the Docker of each machine for them.
    pub fn registries(self, name: impl Into<String>, value: impl Into<RegistryConnection>) -> Self { Self(self.0.entered("registries", name, RegistryConnection::into_content(value.into()))) }

    /// Repository that receives images built from this definition and the source of each, such as `ghcr.io/acme/shop`. An environment can name its own.
    pub fn registry(self, registry: impl Into<String>) -> Self { Self(self.0.with("registry", declaration::Content::text(registry))) }

    /// Default sources for application values, supplier credentials and state credentials. Each unspecified scope uses the process environment.
    pub fn secrets(self, secrets: impl Into<SecretSources>) -> Self { Self(self.0.with("secrets", SecretSources::into_content(secrets.into()))) }

    /// Existing dedicated store for remote state. A bucket must support conditional object writes and be separate from the backup bucket.
    pub fn state(self, state: impl Into<Store>) -> Self { Self(self.0.with("state", Store::into_content(state.into()))) }

    /// Maximum duration of an engine operation, measured from command start. Omit to use the caller's deadlines and cancellation.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", declaration::Content::text(timeout))) }

    pub fn apps(self, apps: impl IntoIterator<Item = impl Into<App>>) -> Self { Self(self.0.extended("apps", apps.into_iter().map(|item| App::into_content(item.into()).declared()))) }

    pub fn environments(self, environments: impl IntoIterator<Item = impl Into<Environment>>) -> Self { Self(self.0.extended("environments", environments.into_iter().map(|item| Environment::into_content(item.into()).declared()))) }

    pub fn local(self, local: impl Into<Local>) -> Self { Self(self.0.with("local", Local::into_content(local.into()).declared())) }

    pub fn telemetry(self, telemetry: impl Into<Telemetry>) -> Self { Self(self.0.with("telemetry", Telemetry::into_content(telemetry.into()).declared())) }
}

declaration::handle! {
    /// Store and policy for recovery copies of durable data.
    Backups = declaration::Kind { builder: "backups", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Backups {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Backups {
    /// Distinct credential used to remove expired archives and unfinished uploads.
    pub fn deletion(self, deletion: impl Into<ArchiveDeletion>) -> Self { Self(self.0.with("deletion", ArchiveDeletion::into_content(deletion.into()))) }

    /// Duration of the object lock placed on every completed archive, starting at upload.
    pub fn lock(self, lock: impl Into<String>) -> Self { Self(self.0.with("lock", declaration::Content::text(lock))) }

    /// Sanitized archives to make while the engine keeps running, from which checkouts and previews start. They hold the resources that state `copies`. Omit to make them on request.
    pub fn sanitized(self, sanitized: impl Into<BackupSchedule>) -> Self { Self(self.0.with("sanitized", BackupSchedule::into_content(sanitized.into()))) }

    /// Copies to take while the engine keeps running. Omit to take copies on request.
    pub fn schedule(self, schedule: impl Into<BackupSchedule>) -> Self { Self(self.0.with("schedule", BackupSchedule::into_content(schedule.into()))) }
}

declaration::handle! {
    /// A package folder of a Node project locked by pnpm, npm, Yarn or Bun. A process without an `entry` runs `npm start`.
    Node = declaration::Kind { builder: "node", tag: Some("node"), identity: None, shared: None, segment: None, child: None };
}

impl Node {
    /// Custom build command run after installing dependencies. Replaces the default build command.
    pub fn build(self, build: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("build", build.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Cache directories relative to the repository root, preserved between builds.
    pub fn cache(self, cache: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("cache", cache.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`.
    pub fn env(self, name: impl Into<String>, value: impl Into<PublicExpression>) -> Self { Self(self.0.entered("env", name, PublicExpression::into_content(value.into()))) }

    /// Builder and runtime base images pinned by digest. The builder provides the project's tools.
    pub fn images(self, images: impl Into<BuildImages>) -> Self { Self(self.0.with("images", BuildImages::into_content(images.into()))) }

    /// Install the dependencies of a pnpm workspace's root too, for a build that runs tools declared there. npm, Yarn and Bun always install them.
    pub fn include_workspace_root(self, include_workspace_root: bool) -> Self { Self(self.0.with("includeWorkspaceRoot", declaration::Content::flag(include_workspace_root))) }

    /// Debian packages installed in the builder or runtime image.
    pub fn packages(self, packages: impl Into<SystemPackages>) -> Self { Self(self.0.with("packages", SystemPackages::into_content(packages.into()))) }

    /// Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable.
    pub fn secrets(self, name: impl Into<String>, value: impl Into<Expression>) -> Self { Self(self.0.entered("secrets", name, Expression::into_content(value.into()))) }
}

declaration::handle! {
    /// A Python project folder locked by uv, Poetry or pip. Each process states its `entry`.
    Python = declaration::Kind { builder: "python", tag: Some("python"), identity: None, shared: None, segment: None, child: None };
}

impl Python {
    /// Custom build command run after installing dependencies. Replaces the default build command.
    pub fn build(self, build: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("build", build.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Cache directories relative to the repository root, preserved between builds.
    pub fn cache(self, cache: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("cache", cache.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`.
    pub fn env(self, name: impl Into<String>, value: impl Into<PublicExpression>) -> Self { Self(self.0.entered("env", name, PublicExpression::into_content(value.into()))) }

    /// Builder and runtime base images pinned by digest. The builder provides the project's tools.
    pub fn images(self, images: impl Into<BuildImages>) -> Self { Self(self.0.with("images", BuildImages::into_content(images.into()))) }

    /// Debian packages installed in the builder or runtime image.
    pub fn packages(self, packages: impl Into<SystemPackages>) -> Self { Self(self.0.with("packages", SystemPackages::into_content(packages.into()))) }

    /// Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable.
    pub fn secrets(self, name: impl Into<String>, value: impl Into<Expression>) -> Self { Self(self.0.entered("secrets", name, Expression::into_content(value.into()))) }
}

declaration::handle! {
    /// A .NET project file. A process without an `entry` runs the executable named after the file, unless `build` replaces the build.
    Dotnet = declaration::Kind { builder: "dotnet", tag: Some("dotnet"), identity: None, shared: None, segment: None, child: None };
}

impl Dotnet {
    /// Custom build command run after installing dependencies. Replaces the default build command.
    pub fn build(self, build: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("build", build.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Cache directories relative to the repository root, preserved between builds.
    pub fn cache(self, cache: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("cache", cache.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`.
    pub fn env(self, name: impl Into<String>, value: impl Into<PublicExpression>) -> Self { Self(self.0.entered("env", name, PublicExpression::into_content(value.into()))) }

    /// Builder and runtime base images pinned by digest. The builder provides the project's tools.
    pub fn images(self, images: impl Into<BuildImages>) -> Self { Self(self.0.with("images", BuildImages::into_content(images.into()))) }

    /// Debian packages installed in the builder or runtime image.
    pub fn packages(self, packages: impl Into<SystemPackages>) -> Self { Self(self.0.with("packages", SystemPackages::into_content(packages.into()))) }

    /// Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable.
    pub fn secrets(self, name: impl Into<String>, value: impl Into<Expression>) -> Self { Self(self.0.entered("secrets", name, Expression::into_content(value.into()))) }
}

declaration::handle! {
    /// A crate folder of a Cargo workspace. A process without an `entry` runs `bin`, unless `build` replaces the build.
    Rust = declaration::Kind { builder: "rust", tag: Some("rust"), identity: None, shared: None, segment: None, child: None };
}

impl Rust {
    /// Cargo binary to build, and to run in a process without an `entry`. Omit to build every binary of the crate.
    pub fn bin(self, bin: impl Into<String>) -> Self { Self(self.0.with("bin", declaration::Content::text(bin))) }

    /// Custom build command run after installing dependencies. Replaces the default build command.
    pub fn build(self, build: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("build", build.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Cache directories relative to the repository root, preserved between builds.
    pub fn cache(self, cache: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("cache", cache.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Build arguments, read by every step after the dependencies. They take what is known before anything starts, such as settings and public URLs. Environments whose arguments are equal share an image. Everyone who can read the image can read them, so mount a private value in `secrets`.
    pub fn env(self, name: impl Into<String>, value: impl Into<PublicExpression>) -> Self { Self(self.0.entered("env", name, PublicExpression::into_content(value.into()))) }

    /// Builder and runtime base images pinned by digest. The builder provides the project's tools.
    pub fn images(self, images: impl Into<BuildImages>) -> Self { Self(self.0.with("images", BuildImages::into_content(images.into()))) }

    /// Debian packages installed in the builder or runtime image.
    pub fn packages(self, packages: impl Into<SystemPackages>) -> Self { Self(self.0.with("packages", SystemPackages::into_content(packages.into()))) }

    /// Private values that every build step reads, by variable, such as the token of a package registry. The image keeps none of them. A `secret` without a name reads the entry with the name of the variable.
    pub fn secrets(self, name: impl Into<String>, value: impl Into<Expression>) -> Self { Self(self.0.entered("secrets", name, Expression::into_content(value.into()))) }
}

declaration::handle! {
    /// Upload an executable from a path relative to the project. It gets the name the daemon's command starts with.
    BinaryFile = declaration::Kind { builder: "binary", tag: None, identity: None, shared: None, segment: None, child: None };
}

declaration::handle! {
    /// Existing machine reached over SSH.
    Ssh = declaration::Kind { builder: "ssh", tag: Some("ssh"), identity: None, shared: None, segment: None, child: None };
}

impl Ssh {
    /// Hostname or IP address of the SSH server.
    pub fn host(self, host: impl Into<String>) -> Self { Self(self.0.with("host", declaration::Content::text(host))) }

    /// SSH port. Defaults to 22.
    pub fn port(self, port: impl Into<i64>) -> Self { Self(self.0.with("port", declaration::Content::integer(port))) }

    /// SSH username. Defaults to `root`.
    pub fn user(self, user: impl Into<String>) -> Self { Self(self.0.with("user", declaration::Content::text(user))) }
}

declaration::handle! {
    /// Continuous collection on the machines of an environment.
    Collection = declaration::Kind { builder: "collection", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Collection {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Collection {
    /// Time between samples on each machine.
    pub fn every(self, every: impl Into<String>) -> Self { Self(self.0.with("every", declaration::Content::text(every))) }

    /// Retention for observations on each collecting machine and at the team's store.
    pub fn retention(self, retention: impl Into<SignalRetention>) -> Self { Self(self.0.with("retention", SignalRetention::into_content(retention.into()))) }

    pub fn store(self, store: impl Into<ObservationStore>) -> Self { Self(self.0.with("store", ObservationStore::into_content(store.into()).declared())) }
}

declaration::handle! {
    /// Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request.
    Container = declaration::Kind { builder: "container", tag: None, identity: Some("id"), shared: None, segment: Some("container"), child: None };
}

impl From<&Self> for Container {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Container {
    /// Native ID of an existing object to take over. The engine then manages it as one it created.
    pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", declaration::Content::text(adopt))) }

    /// Processes, containers and daemons that must be ready before this one starts. An app stands for its only process.
    pub fn after(self, after: impl IntoIterator<Item = impl Into<ContainerAfter>>) -> Self { Self(self.0.extended("after", after.into_iter().map(|item| ContainerAfter::into_content(item.into())))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Command arguments replacing the image's default command. The image entry point still runs.
    pub fn command(self, command: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("command", command.into_iter().map(|item| declaration::Content::text(item)))) }

    /// CPUs requested and limited for this container. Omit for no limit.
    pub fn cpus(self, cpus: impl Into<f64>) -> Self { Self(self.0.with("cpus", declaration::Content::number(cpus))) }

    /// Environment variables passed to the container.
    pub fn env(self, name: impl Into<String>, value: impl Into<Expression>) -> Self { Self(self.0.entered("env", name, Expression::into_content(value.into()))) }

    /// Native ID of an object to read. The engine uses it and never changes or removes it.
    pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", declaration::Content::text(existing))) }

    /// Files for the container, by absolute path. State the contents alone, or beside an owner and a mode.
    pub fn files(self, name: impl Into<String>, value: impl Into<ContainerFiles>) -> Self { Self(self.0.entered("files", name, ContainerFiles::into_content(value.into()))) }

    /// Container image by tag or digest, such as `busybox:1.37.0`. Each deployment resolves a tag to the digest it names at that time.
    pub fn image(self, image: impl Into<String>) -> Self { Self(self.0.with("image", declaration::Content::text(image))) }

    /// Readiness and shutdown settings.
    pub fn keep(self, keep: impl Into<Lifecycle>) -> Self { Self(self.0.with("keep", Lifecycle::into_content(keep.into()))) }

    /// Refuse a routed replacement that would have to stop the running container before its successor is ready.
    pub fn keep_running(self, keep_running: bool) -> Self { Self(self.0.with("keepRunning", declaration::Content::flag(keep_running))) }

    /// Container removal policy. Defaults to `stable`.
    pub fn lifetime(self, lifetime: impl Into<Lifetime>) -> Self { Self(self.0.with("lifetime", Lifetime::into_content(lifetime.into()))) }

    /// Rotation policy for Docker's `json-file` logging driver.
    pub fn logs(self, logs: impl Into<Logs>) -> Self { Self(self.0.with("logs", Logs::into_content(logs.into()))) }

    /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
    pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", declaration::Content::text(mark))) }

    /// Memory requested and limited for this container. Omit for no limit.
    pub fn memory(self, memory: impl Into<String>) -> Self { Self(self.0.with("memory", declaration::Content::text(memory))) }

    /// Named volumes by absolute path in the container.
    pub fn mounts(self, name: impl Into<String>, value: impl Into<Volume>) -> Self { Self(self.0.entered("mounts", name, Volume::into_content(value.into()))) }

    /// Listening port used by routes and readiness.
    pub fn port(self, port: impl Into<i64>) -> Self { Self(self.0.with("port", declaration::Content::integer(port))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    /// Run continuously or create a fresh container on request.
    pub fn run(self, run: Run) -> Self { Self(self.0.with("run", run.into_content())) }

    /// Time an on-demand container may run before it is stopped.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", declaration::Content::text(timeout))) }

    pub fn host(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "host") }

    pub fn port_output(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "port") }

    pub fn public_url(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "publicUrl") }

    pub fn url(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "url") }
}

declaration::handle! {
    /// Native service managed by launchd on macOS or systemd on Linux.
    Daemon = declaration::Kind { builder: "daemon", tag: None, identity: Some("id"), shared: None, segment: None, child: None };
}

impl From<&Self> for Daemon {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Daemon {
    /// Native ID of an existing object to take over. The engine then manages it as one it created.
    pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", declaration::Content::text(adopt))) }

    /// Processes, containers and daemons that must be ready first. An app stands for its only process. systemd orders daemons so at boot too, and `apply` waits for the rest.
    pub fn after(self, after: impl IntoIterator<Item = impl Into<DaemonAfter>>) -> Self { Self(self.0.extended("after", after.into_iter().map(|item| DaemonAfter::into_content(item.into())))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Executable source. Defaults to a program already installed on the host.
    pub fn binary(self, binary: impl Into<Binary>) -> Self { Self(self.0.with("binary", Binary::into_content(binary.into()))) }

    /// Program and its arguments. The program is a name on the search path of the host, a path from `/`, or the name an uploaded `binary` gets there.
    pub fn command(self, command: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("command", command.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Working directory. Defaults to the engine directory for the service's scope.
    pub fn cwd(self, cwd: impl Into<String>) -> Self { Self(self.0.with("cwd", declaration::Content::text(cwd))) }

    /// Process environment. The default `PATH` is used unless overridden here.
    pub fn env(self, name: impl Into<String>, value: impl Into<Expression>) -> Self { Self(self.0.entered("env", name, Expression::into_content(value.into()))) }

    /// Native ID of an object to read. The engine uses it and never changes or removes it.
    pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", declaration::Content::text(existing))) }

    /// Files for the daemon, by absolute path on its host or by a path from `~/` in user scope. State the contents alone, or beside an owner, a mode and a change.
    pub fn files(self, name: impl Into<String>, value: impl Into<DaemonFiles>) -> Self { Self(self.0.entered("files", name, DaemonFiles::into_content(value.into()))) }

    /// Startup, restart, readiness, and shutdown settings.
    pub fn keep(self, keep: impl Into<Supervision>) -> Self { Self(self.0.with("keep", Supervision::into_content(keep.into()))) }

    /// Resource limits for the daemon.
    pub fn limits(self, limits: impl Into<Limits>) -> Self { Self(self.0.with("limits", Limits::into_content(limits.into()))) }

    /// File limits for launchd on macOS. Omit on Linux, where the journal controls retention.
    pub fn logs(self, logs: impl Into<Logs>) -> Self { Self(self.0.with("logs", Logs::into_content(logs.into()))) }

    /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
    pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", declaration::Content::text(mark))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    /// Run the command to completion on a calendar instead of running as a continuous service.
    pub fn schedule(self, schedule: impl Into<Schedule>) -> Self { Self(self.0.with("schedule", Schedule::into_content(schedule.into()))) }

    /// Service manager scope. Defaults to the user scope locally and system scope in named environments.
    pub fn scope(self, scope: Scope) -> Self { Self(self.0.with("scope", scope.into_content())) }

    /// Time a scheduled command may run before it is stopped.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", declaration::Content::text(timeout))) }

    /// Username for a system service. Defaults to `root`.
    pub fn user(self, user: impl Into<String>) -> Self { Self(self.0.with("user", declaration::Content::text(user))) }
}

declaration::handle! {
    /// Block storage that outlives its machine.
    Disk = declaration::Kind { builder: "disk", tag: None, identity: Some("id"), shared: None, segment: None, child: None };
}

impl From<&Self> for Disk {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Disk {
    /// Native ID of an existing object to take over. The engine then manages it as one it created.
    pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", declaration::Content::text(adopt))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Credential variable prefix for a detached disk. Omit to use the account selected by `on`, which an attached disk always does.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", declaration::Content::text(credential))) }

    /// Keep the disk in the machine's location without attaching it.
    pub fn detached(self, detached: bool) -> Self { Self(self.0.with("detached", declaration::Content::flag(detached))) }

    /// Native ID of an object to read. The engine uses it and never changes or removes it.
    pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", declaration::Content::text(existing))) }

    /// Filesystem to mount at boot and grow on the attached Linux machine. A blank new disk gets this filesystem. An existing filesystem keeps its data and must have this type.
    pub fn filesystem(self, filesystem: DiskFilesystem) -> Self { Self(self.0.with("filesystem", filesystem.into_content())) }

    /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
    pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", declaration::Content::text(mark))) }

    /// Machine to attach the disk to. It also selects the provider account and location.
    pub fn on(self, on: impl Into<Machine>) -> Self { Self(self.0.with("on", Machine::into_content(on.into()))) }

    pub fn placement(self, placement: impl Into<DiskPlacement>) -> Self { Self(self.0.with("placement", DiskPlacement::into_content(placement.into()))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    /// Capacity. Required for a new disk. A larger size grows the disk.
    pub fn size(self, size: impl Into<String>) -> Self { Self(self.0.with("size", declaration::Content::text(size))) }

    pub fn slot(self, slot: impl Into<DiskSlot>) -> Self { Self(self.0.with("slot", DiskSlot::into_content(slot.into()))) }

    /// Snapshot whose contents a new disk starts with.
    pub fn snapshot(self, snapshot: impl Into<DiskSnapshot>) -> Self { Self(self.0.with("snapshot", DiskSnapshot::into_content(snapshot.into()))) }

    pub fn kind(self, kind: impl Into<DiskKind>) -> Self { Self(self.0.with("kind", DiskKind::into_content(kind.into()).declared())) }
}

declaration::handle! {
    /// Type and speed of a disk at AWS, Azure or Google Cloud.
    DiskKind = declaration::Kind { builder: "diskKind", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for DiskKind {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl DiskKind {
    /// Provisioned IOPS, for a type that takes them.
    pub fn iops(self, iops: impl Into<i64>) -> Self { Self(self.0.with("iops", declaration::Content::integer(iops))) }

    /// Provisioned throughput in MiB per second, or MB per second at Azure, for a type that takes it.
    pub fn throughput(self, throughput: impl Into<i64>) -> Self { Self(self.0.with("throughput", declaration::Content::integer(throughput))) }
}

declaration::handle! {
    /// Point-in-time copy of a disk.
    DiskSnapshot = declaration::Kind { builder: "diskSnapshot", tag: None, identity: Some("id"), shared: None, segment: None, child: None };
}

impl From<&Self> for DiskSnapshot {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl DiskSnapshot {
    /// Native ID of an existing object to take over. The engine then manages it as one it created.
    pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", declaration::Content::text(adopt))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Credential variable prefix for a snapshot that a machine locates. Omit to use the account selected by `source`. A snapshot of a disk is in the account of the disk.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", declaration::Content::text(credential))) }

    /// Native ID of an object to read. The engine uses it and never changes or removes it.
    pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", declaration::Content::text(existing))) }

    /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
    pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", declaration::Content::text(mark))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }
}

declaration::handle! {
    /// Deployment environment with its own machines, services, application settings, and routes.
    Environment = declaration::Kind { builder: "environment", tag: None, identity: Some("id"), shared: None, segment: None, child: None };
}

impl From<&Self> for Environment {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Environment {
    /// Apps to run in this environment. Omit to run every app in the backend. An empty list runs none, beside the containers and daemons.
    pub fn apps(self, apps: impl IntoIterator<Item = impl Into<App>>) -> Self { Self(self.0.extended("apps", apps.into_iter().map(|item| App::into_content(item.into())))) }

    /// BigQuery table that receives the Cloud Billing export of each Google Cloud project, by project ID. `cost` reads the charges of the project there.
    pub fn billing_exports(self, name: impl Into<String>, value: impl Into<String>) -> Self { Self(self.0.entered("billingExports", name, declaration::Content::text(value))) }

    /// Hosted service overrides by resource category. Categories omitted here inherit the backend defaults.
    pub fn hosted(self, hosted: impl IntoIterator<Item = impl Into<HostedService>>) -> Self { Self(self.0.extended("hosted", hosted.into_iter().map(|item| HostedService::into_content(item.into())))) }

    /// Label added to route subdomains so environments can share a DNS zone.
    pub fn label(self, label: impl Into<String>) -> Self { Self(self.0.with("label", declaration::Content::text(label))) }

    /// Recurring window for security and Docker updates and the reboots they require.
    pub fn maintenance(self, maintenance: impl Into<Maintenance>) -> Self { Self(self.0.with("maintenance", Maintenance::into_content(maintenance.into()))) }

    /// SSH source CIDRs for host and provider firewalls. A network with its own operators uses those instead.
    pub fn operators(self, operators: impl IntoIterator<Item = impl Into<IpNet>>) -> Self { Self(self.0.extended("operators", operators.into_iter().map(|item| IpNet::into_content(item.into())))) }

    /// Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default.
    pub fn postgres(self, name: impl Into<String>, value: impl Into<SettingValue>) -> Self { Self(self.0.entered("postgres", name, SettingValue::into_content(value.into()))) }

    /// Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`.
    pub fn registry(self, registry: impl Into<String>) -> Self { Self(self.0.with("registry", declaration::Content::text(registry))) }

    /// Secret source overrides for this environment, inheriting other scopes from the backend.
    pub fn secrets(self, secrets: impl Into<SecretSources>) -> Self { Self(self.0.with("secrets", SecretSources::into_content(secrets.into()))) }

    /// Overrides for default self-hosted service implementations.
    pub fn self_hosted(self, self_hosted: impl IntoIterator<Item = SelfHostedService>) -> Self { Self(self.0.extended("selfHosted", self_hosted.into_iter().map(SelfHostedService::into_content))) }

    /// Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it.
    pub fn zone(self, zone: impl Into<Zone>) -> Self { Self(self.0.with("zone", Zone::into_content(zone.into()))) }

    pub fn addresses(self, addresses: impl IntoIterator<Item = impl Into<ReservedAddress>>) -> Self { Self(self.0.extended("addresses", addresses.into_iter().map(|item| ReservedAddress::into_content(item.into()).declared()))) }

    pub fn alerts(self, alerts: impl IntoIterator<Item = impl Into<Alert>>) -> Self { Self(self.0.extended("alerts", alerts.into_iter().map(|item| Alert::into_content(item.into()).declared()))) }

    pub fn backup(self, backup: impl Into<Backups>) -> Self { Self(self.0.with("backup", Backups::into_content(backup.into()).declared())) }

    pub fn collection(self, collection: impl Into<Collection>) -> Self { Self(self.0.with("collection", Collection::into_content(collection.into()).declared())) }

    pub fn containers(self, containers: impl IntoIterator<Item = impl Into<Container>>) -> Self { Self(self.0.extended("containers", containers.into_iter().map(|item| Container::into_content(item.into()).declared()))) }

    pub fn daemons(self, daemons: impl IntoIterator<Item = impl Into<Daemon>>) -> Self { Self(self.0.extended("daemons", daemons.into_iter().map(|item| Daemon::into_content(item.into()).declared()))) }

    pub fn disks(self, disks: impl IntoIterator<Item = impl Into<Disk>>) -> Self { Self(self.0.extended("disks", disks.into_iter().map(|item| Disk::into_content(item.into()).declared()))) }

    pub fn grants(self, grants: impl IntoIterator<Item = impl Into<Grant>>) -> Self { Self(self.0.extended("grants", grants.into_iter().map(|item| Grant::into_content(item.into()).declared()))) }

    pub fn images(self, images: impl IntoIterator<Item = impl Into<MachineImage>>) -> Self { Self(self.0.extended("images", images.into_iter().map(|item| MachineImage::into_content(item.into()).declared()))) }

    pub fn ingress(self, ingress: impl Into<Ingress>) -> Self { Self(self.0.with("ingress", Ingress::into_content(ingress.into()).declared())) }

    pub fn instances(self, instances: impl IntoIterator<Item = impl Into<Instance>>) -> Self { Self(self.0.extended("instances", instances.into_iter().map(|item| Instance::into_content(item.into()).declared()))) }

    pub fn machines(self, machines: impl IntoIterator<Item = impl Into<Machine>>) -> Self { Self(self.0.extended("machines", machines.into_iter().map(|item| Machine::into_content(item.into()).declared()))) }

    pub fn monitoring(self, monitoring: impl Into<Monitoring>) -> Self { Self(self.0.with("monitoring", Monitoring::into_content(monitoring.into()).declared())) }

    pub fn networks(self, networks: impl IntoIterator<Item = impl Into<Vpc>>) -> Self { Self(self.0.extended("networks", networks.into_iter().map(|item| Vpc::into_content(item.into()).declared()))) }

    pub fn objectives(self, objectives: impl IntoIterator<Item = impl Into<Objective>>) -> Self { Self(self.0.extended("objectives", objectives.into_iter().map(|item| Objective::into_content(item.into()).declared()))) }

    pub fn overrides(self, overrides: impl IntoIterator<Item = impl Into<Override>>) -> Self { Self(self.0.extended("overrides", overrides.into_iter().map(|item| Override::into_content(item.into()).declared()))) }

    pub fn place(self, place: impl IntoIterator<Item = impl Into<Place>>) -> Self { Self(self.0.extended("place", place.into_iter().map(|item| Place::into_content(item.into()).declared()))) }

    pub fn prometheus(self, prometheus: impl IntoIterator<Item = impl Into<Scrape>>) -> Self { Self(self.0.extended("prometheus", prometheus.into_iter().map(|item| Scrape::into_content(item.into()).declared()))) }

    pub fn receivers(self, receivers: impl IntoIterator<Item = impl Into<AlertReceiver>>) -> Self { Self(self.0.extended("receivers", receivers.into_iter().map(|item| AlertReceiver::into_content(item.into()).declared()))) }

    pub fn retire_machines(self, retire_machines: impl IntoIterator<Item = impl Into<RetireMachine>>) -> Self { Self(self.0.extended("retireMachines", retire_machines.into_iter().map(|item| RetireMachine::into_content(item.into()).declared()))) }

    pub fn routes(self, routes: impl IntoIterator<Item = impl Into<Route>>) -> Self { Self(self.0.extended("routes", routes.into_iter().map(|item| Route::into_content(item.into()).declared()))) }

    pub fn snapshots(self, snapshots: impl IntoIterator<Item = impl Into<DiskSnapshot>>) -> Self { Self(self.0.extended("snapshots", snapshots.into_iter().map(|item| DiskSnapshot::into_content(item.into()).declared()))) }

    pub fn telemetry(self, telemetry: impl Into<Telemetry>) -> Self { Self(self.0.with("telemetry", Telemetry::into_content(telemetry.into()).declared())) }

    pub fn volumes(self, volumes: impl IntoIterator<Item = impl Into<Volume>>) -> Self { Self(self.0.extended("volumes", volumes.into_iter().map(|item| Volume::into_content(item.into()).declared()))) }
}

declaration::handle! {
    /// Object of this environment that environments of other backends can use. Each gets a login of its own.
    Grant = declaration::Kind { builder: "grant", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Grant {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Grant {
    /// What they can do with the data. Defaults to `read`.
    pub fn access(self, access: Access) -> Self { Self(self.0.with("access", access.into_content())) }

    /// Fields they can read. Omit to grant the whole connection, which a request of another backend needs. A process or container gives its `publicUrl`, a machine its `host`.
    pub fn fields(self, fields: impl IntoIterator<Item = Property>) -> Self { Self(self.0.extended("fields", fields.into_iter().map(Property::into_content))) }

    /// Environments that can use it, as `<backend>/<environment>`.
    pub fn to(self, to: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("to", to.into_iter().map(|item| declaration::Content::text(item)))) }
}

declaration::handle! {
    /// Machine that receives the requests for every route, and the addresses that DNS records lead to.
    Ingress = declaration::Kind { builder: "ingress", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Ingress {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Ingress {
    /// Stable IPv4 and IPv6 addresses that DNS records lead to. Omit to use the public addresses of the machine.
    pub fn addresses(self, addresses: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("addresses", addresses.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Time to live for managed DNS records, in seconds. Amazon Route 53, Cloud DNS, Azure DNS and DigitalOcean need one.
    pub fn ttl(self, ttl: impl Into<i64>) -> Self { Self(self.0.with("ttl", declaration::Content::integer(ttl))) }

    pub fn certificates(self, certificates: impl Into<Acme>) -> Self { Self(self.0.with("certificates", Acme::into_content(certificates.into()).declared())) }
}

declaration::handle! {
    /// Named service instance. Assign resources to it with `serves` and select its machine with a placement rule.
    Instance = declaration::Kind { builder: "instance", tag: None, identity: Some("id"), shared: None, segment: None, child: None };
}

impl From<&Self> for Instance {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Instance {
    /// Native ID of an existing object to take over. The engine then manages it as one it created.
    pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", declaration::Content::text(adopt))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// CPUs requested and limited for the self-hosted server. Omit for no limit.
    pub fn cpus(self, cpus: impl Into<f64>) -> Self { Self(self.0.with("cpus", declaration::Content::number(cpus))) }

    /// Native ID of an object to read. The engine uses it and never changes or removes it.
    pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", declaration::Content::text(existing))) }

    /// Hosted service that runs this instance. Omit to use the hosted service of the environment or backend for the category, or a machine.
    pub fn hosted(self, hosted: impl Into<HostedService>) -> Self { Self(self.0.with("hosted", HostedService::into_content(hosted.into()))) }

    /// Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider.
    pub fn major(self, major: impl Into<i64>) -> Self { Self(self.0.with("major", declaration::Content::integer(major))) }

    /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
    pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", declaration::Content::text(mark))) }

    /// Memory requested and limited for the self-hosted server. Omit for its default allocation.
    pub fn memory(self, memory: impl Into<String>) -> Self { Self(self.0.with("memory", declaration::Content::text(memory))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    /// Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. A PostgreSQL instance takes a named queue whose receiving app has no database.
    pub fn serves(self, serves: impl IntoIterator<Item = impl Into<InstanceServes>>) -> Self { Self(self.0.extended("serves", serves.into_iter().map(|item| InstanceServes::into_content(item.into())))) }

    /// Startup settings of the selected self-hosted engine. PostgreSQL settings replace environment values of the same name.
    pub fn settings(self, name: impl Into<String>, value: impl Into<SettingValue>) -> Self { Self(self.0.entered("settings", name, SettingValue::into_content(value.into()))) }

    /// Named volume for the self-hosted server's data directory.
    pub fn volume(self, volume: impl Into<Volume>) -> Self { Self(self.0.with("volume", Volume::into_content(volume.into()))) }
}

declaration::handle! {
    /// Remove once the time has passed.
    Expiring = declaration::Kind { builder: "expiring", tag: Some("expiring"), identity: None, shared: None, segment: None, child: None };
}

impl Expiring {
    /// Start the time again at each new connection from outside the container's network. By default the time runs out regardless of use.
    pub fn renew(self, renew: bool) -> Self { Self(self.0.with("renew", declaration::Content::flag(renew))) }
}

declaration::handle! {
    /// Development configuration for the computer running the engine.
    Local = declaration::Kind { builder: "local", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Local {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Local {
    /// Docker startup and macOS Linux guest settings.
    pub fn docker(self, docker: impl Into<Docker>) -> Self { Self(self.0.with("docker", Docker::into_content(docker.into()))) }

    /// Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default.
    pub fn postgres(self, name: impl Into<String>, value: impl Into<SettingValue>) -> Self { Self(self.0.entered("postgres", name, SettingValue::into_content(value.into()))) }

    /// Source of application values on this computer. Omit to inherit the backend's application source.
    pub fn secrets(self, secrets: impl Into<SecretSource>) -> Self { Self(self.0.with("secrets", SecretSource::into_content(secrets.into()))) }

    /// Overrides for default self-hosted service implementations on the development computer.
    pub fn self_hosted(self, self_hosted: impl IntoIterator<Item = SelfHostedService>) -> Self { Self(self.0.extended("selfHosted", self_hosted.into_iter().map(SelfHostedService::into_content))) }

    pub fn containers(self, containers: impl IntoIterator<Item = impl Into<Container>>) -> Self { Self(self.0.extended("containers", containers.into_iter().map(|item| Container::into_content(item.into()).declared()))) }

    pub fn daemons(self, daemons: impl IntoIterator<Item = impl Into<Daemon>>) -> Self { Self(self.0.extended("daemons", daemons.into_iter().map(|item| Daemon::into_content(item.into()).declared()))) }

    pub fn instances(self, instances: impl IntoIterator<Item = impl Into<Instance>>) -> Self { Self(self.0.extended("instances", instances.into_iter().map(|item| Instance::into_content(item.into()).declared()))) }

    pub fn overrides(self, overrides: impl IntoIterator<Item = impl Into<Override>>) -> Self { Self(self.0.extended("overrides", overrides.into_iter().map(|item| Override::into_content(item.into()).declared()))) }

    pub fn volumes(self, volumes: impl IntoIterator<Item = impl Into<Volume>>) -> Self { Self(self.0.extended("volumes", volumes.into_iter().map(|item| Volume::into_content(item.into()).declared()))) }
}

declaration::handle! {
    /// Machine available for deployment in an environment.
    Machine = declaration::Kind { builder: "machine", tag: None, identity: Some("id"), shared: None, segment: Some("machine"), child: None };
}

impl From<&Self> for Machine {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Machine {
    /// Native ID of an existing object to take over. The engine then manages it as one it created.
    pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", declaration::Content::text(adopt))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Boot disk for a new AWS, Azure, Google Cloud or Incus machine.
    pub fn boot(self, boot: impl Into<BootDisk>) -> Self { Self(self.0.with("boot", BootDisk::into_content(boot.into()))) }

    /// SSH login, authentication, host verification, routing, and connection settings.
    pub fn connection(self, connection: impl Into<MachineConnection>) -> Self { Self(self.0.with("connection", MachineConnection::into_content(connection.into()))) }

    /// Native ID of an object to read. The engine uses it and never changes or removes it.
    pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", declaration::Content::text(existing))) }

    /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
    pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", declaration::Content::text(mark))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    pub fn upkeep(self, upkeep: impl Into<Upkeep>) -> Self { Self(self.0.with("upkeep", Upkeep::into_content(upkeep.into()))) }

    pub fn host(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "host") }
}

declaration::handle! {
    /// Machine image captured from a boot disk.
    MachineImage = declaration::Kind { builder: "machineImage", tag: None, identity: Some("id"), shared: None, segment: None, child: None };
}

impl From<&Self> for MachineImage {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl MachineImage {
    /// Native ID of an existing object to take over. The engine then manages it as one it created.
    pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", declaration::Content::text(adopt))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Native ID of an object to read. The engine uses it and never changes or removes it.
    pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", declaration::Content::text(existing))) }

    /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
    pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", declaration::Content::text(mark))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }
}

declaration::handle! {
    /// Unattended alert policy and placement.
    Monitoring = declaration::Kind { builder: "monitoring", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Monitoring {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Monitoring {
    /// Default rules to disable. A metric alert can also replace a default rule by name.
    pub fn disabled(self, disabled: impl IntoIterator<Item = DefaultAlert>) -> Self { Self(self.0.extended("disabled", disabled.into_iter().map(DefaultAlert::into_content))) }

    /// Ping an external uptime receiver after a successful evaluation.
    pub fn heartbeat(self, heartbeat: impl Into<Heartbeat>) -> Self { Self(self.0.with("heartbeat", Heartbeat::into_content(heartbeat.into()))) }

    /// Machine that keeps environment-wide alerts. Omit to use the shared observation store or the first reachable machine in name order.
    pub fn on(self, on: impl Into<Machine>) -> Self { Self(self.0.with("on", Machine::into_content(on.into()))) }

    /// Machine that probes routes from outside their ingress. Omit to use a different reachable machine in name order.
    pub fn probe_from(self, probe_from: impl Into<Machine>) -> Self { Self(self.0.with("probeFrom", Machine::into_content(probe_from.into()))) }

    /// Restore scheduled copies into disposable instances and report stale rehearsals.
    pub fn rehearsals(self, rehearsals: impl Into<Rehearsals>) -> Self { Self(self.0.with("rehearsals", Rehearsals::into_content(rehearsals.into()))) }

    /// Time to retain recovered alerts and their evidence. Omit to keep alert history for 90 days.
    pub fn retain(self, retain: impl Into<String>) -> Self { Self(self.0.with("retain", declaration::Content::text(retain))) }
}

declaration::handle! {
    /// Gateway through which machines without a public address reach the internet.
    Nat = declaration::Kind { builder: "nat", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Nat {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Nat {
    /// Allocated, unassigned public IPv4 addresses of the provider account. DigitalOcean takes one, Azure up to 16. Omit to let the provider choose.
    pub fn addresses(self, addresses: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("addresses", addresses.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Native ID of an existing object to take over. The engine then manages it as one it created.
    pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", declaration::Content::text(adopt))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Native ID of an object to read. The engine uses it and never changes or removes it.
    pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", declaration::Content::text(existing))) }

    /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
    pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", declaration::Content::text(mark))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    /// Size of a DigitalOcean gateway, required for a new one. The other providers sell no sizes.
    pub fn size(self, size: impl Into<i64>) -> Self { Self(self.0.with("size", declaration::Content::integer(size))) }

    /// Range of the subnet that holds an AWS gateway, which has its own way to the internet. Required at AWS alone.
    pub fn uplink(self, uplink: impl Into<IpNet>) -> Self { Self(self.0.with("uplink", IpNet::into_content(uplink.into()))) }
}

declaration::handle! {
    /// Availability objective for a probe, with error budget thresholds.
    Objective = declaration::Kind { builder: "objective", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Objective {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Objective {
    pub fn alerts(self, alerts: impl IntoIterator<Item = impl Into<BurnRate>>) -> Self { Self(self.0.extended("alerts", alerts.into_iter().map(|item| BurnRate::into_content(item.into())))) }

    /// Machine that runs this probe. Defaults to the public route probe machine, then the monitoring machine.
    pub fn on(self, on: impl Into<Machine>) -> Self { Self(self.0.with("on", Machine::into_content(on.into()))) }

    /// Maximum time to wait for an answer. Defaults to the check interval.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", declaration::Content::text(timeout))) }
}

declaration::handle! {
    /// An OTLP receiver and observation history that the team can query.
    ObservationStore = declaration::Kind { builder: "observationStore", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for ObservationStore {
    fn from(handle: &Self) -> Self { handle.clone() }
}

declaration::handle! {
    /// OTLP endpoint that receives one signal in place of the collector.
    Otlp = declaration::Kind { builder: "otlp", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Otlp {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Otlp {
    /// Transport for this signal. Inherits the collector protocol when omitted.
    pub fn protocol(self, protocol: OtlpProtocol) -> Self { Self(self.0.with("protocol", protocol.into_content())) }
}

declaration::handle! {
    /// What differs for one app where it runs.
    Override = declaration::Kind { builder: "override", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Override {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Override {
    /// Objects this backend does not create, by the app's resource key: one on the server that serves the app, one another environment grants, or an endpoint elsewhere.
    pub fn resources(self, name: impl Into<String>, value: impl Into<Binding>) -> Self { Self(self.0.entered("resources", name, Binding::into_content(value.into()))) }

    /// Values that replace those of the app's settings under the same keys, each of the same type.
    pub fn settings(self, name: impl Into<String>, value: impl Into<Expression>) -> Self { Self(self.0.entered("settings", name, Expression::into_content(value.into()))) }
}

declaration::handle! {
    /// Placement rule for a workload or service instance, including its eligible machines, replica count and process size.
    Place = declaration::Kind { builder: "place", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Place {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Place {
    /// CPUs requested and limited per replica of a process here. Omit to use what the process states for every environment.
    pub fn cpus(self, cpus: impl Into<f64>) -> Self { Self(self.0.with("cpus", declaration::Content::number(cpus))) }

    /// GPUs required per replica of a process here. Omit to use what the process states for every environment.
    pub fn gpus(self, gpus: impl Into<i64>) -> Self { Self(self.0.with("gpus", declaration::Content::integer(gpus))) }

    /// Memory requested and limited per replica of a process here. Omit to use what the process states for every environment.
    pub fn memory(self, memory: impl Into<String>) -> Self { Self(self.0.with("memory", declaration::Content::text(memory))) }

    /// Eligible machines. Omit to use every machine in the environment. An instance with `hosted` takes no machine.
    pub fn on(self, on: impl IntoIterator<Item = impl Into<Machine>>) -> Self { Self(self.0.extended("on", on.into_iter().map(|item| Machine::into_content(item.into())))) }

    /// Copies of a continuous process. Defaults to 1. Other workloads support one copy. Hosted services manage their own replicas.
    pub fn replicas(self, replicas: impl Into<Replicas>) -> Self { Self(self.0.with("replicas", Replicas::into_content(replicas.into()))) }
}

declaration::handle! {
    /// A PostgreSQL database.
    Postgres = declaration::Kind { builder: "postgres", tag: Some("postgres"), identity: None, shared: None, segment: Some("database"), child: None };
}

impl From<&Self> for Postgres {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Postgres {
    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// How to make a sanitized copy of this database. State `{}` to copy it unchanged. Omit to keep its rows where they are, so a copy starts with the schema and seeds.
    pub fn copies(self, copies: impl Into<PostgresCopies>) -> Self { Self(self.0.with("copies", PostgresCopies::into_content(copies.into()))) }

    /// PostgreSQL extensions to install. List each extension once, by its name or with one version.
    pub fn extensions(self, extensions: impl IntoIterator<Item = impl Into<Extension>>) -> Self { Self(self.0.extended("extensions", extensions.into_iter().map(|item| Extension::into_content(item.into())))) }

    /// Limits for this database's use of its PostgreSQL server.
    pub fn limits(self, limits: impl Into<PostgresLimits>) -> Self { Self(self.0.with("limits", PostgresLimits::into_content(limits.into()))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    /// Folder of named SQL statements relative to the app. Generation describes them in an isolated PostgreSQL database and writes a typed function for each.
    pub fn queries(self, queries: impl Into<String>) -> Self { Self(self.0.with("queries", declaration::Content::text(queries))) }

    /// Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration.
    pub fn settings(self, name: impl Into<String>, value: impl Into<SettingValue>) -> Self { Self(self.0.entered("settings", name, SettingValue::into_content(value.into()))) }

    /// Desired schema, specified by a SQL folder path or a schema configuration with allowed changes.
    pub fn structure(self, structure: impl Into<PostgresStructure>) -> Self { Self(self.0.with("structure", PostgresStructure::into_content(structure.into()))) }

    pub fn authority(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "authority") }

    pub fn database(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "database") }

    pub fn host(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "host") }

    pub fn password(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "password") }

    pub fn pool_url(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "poolUrl") }

    pub fn port(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "port") }

    pub fn read_url(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "readUrl") }

    pub fn tls(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "tls") }

    pub fn url(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "url") }

    pub fn user(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "user") }
}

declaration::handle! {
    /// Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app.
    Bucket = declaration::Kind { builder: "bucket", tag: Some("bucket"), identity: None, shared: Some(("name", "bucket")), segment: Some("bucket"), child: None };
}

impl Bucket {
    /// Shared bucket name. Omit to create a bucket private to the app.
    pub fn name(self, name: impl Into<String>) -> Self { Self(self.0.with("name", declaration::Content::text(name))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// What a sanitized copy of these objects leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty.
    pub fn copies(self, copies: impl Into<Copies>) -> Self { Self(self.0.with("copies", Copies::into_content(copies.into()))) }

    /// Expire objects after this many whole days. Omit to keep objects until deleted.
    pub fn expire(self, expire: impl Into<String>) -> Self { Self(self.0.with("expire", declaration::Content::text(expire))) }

    /// Keep app credentials from deleting or replacing stored objects. Each stays held until `expire`, for 36,500 days at most, even after `lock` is turned off. Defaults to `false`.
    pub fn lock(self, lock: bool) -> Self { Self(self.0.with("lock", declaration::Content::flag(lock))) }

    /// Web origins, such as `https://shop.example.com`, whose pages can read and write objects with a signed URL. Omit to answer no page.
    pub fn origins(self, origins: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("origins", origins.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    /// Allow object reads without credentials to everybody who reaches the store. On a machine that is its private addresses alone. Defaults to `false`.
    pub fn public(self, public: bool) -> Self { Self(self.0.with("public", declaration::Content::flag(public))) }

    pub fn access_key_id(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "accessKeyId") }

    pub fn authority(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "authority") }

    pub fn bucket(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "bucket") }

    pub fn endpoint(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "endpoint") }

    pub fn force_path_style(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "forcePathStyle") }

    pub fn region(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "region") }

    pub fn request_checksum_calculation(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "requestChecksumCalculation") }

    pub fn secret_access_key(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "secretAccessKey") }

    pub fn tls(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "tls") }
}

declaration::handle! {
    /// Cache with isolated keys and pub/sub channels. The server can evict cached keys.
    Cache = declaration::Kind { builder: "cache", tag: Some("cache"), identity: None, shared: None, segment: Some("cache"), child: None };
}

impl Cache {
    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    pub fn authority(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "authority") }

    pub fn host(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "host") }

    pub fn password(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "password") }

    pub fn port(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "port") }

    pub fn prefix(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "prefix") }

    pub fn tls(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "tls") }

    pub fn url(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "url") }

    pub fn user(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "user") }
}

declaration::handle! {
    /// Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired.
    Kv = declaration::Kind { builder: "kv", tag: Some("kv"), identity: None, shared: None, segment: Some("kv"), child: None };
}

impl Kv {
    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// What a sanitized copy of these keys leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty.
    pub fn copies(self, copies: impl Into<Copies>) -> Self { Self(self.0.with("copies", Copies::into_content(copies.into()))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    pub fn authority(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "authority") }

    pub fn host(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "host") }

    pub fn password(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "password") }

    pub fn port(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "port") }

    pub fn prefix(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "prefix") }

    pub fn tls(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "tls") }

    pub fn url(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "url") }

    pub fn user(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "user") }
}

declaration::handle! {
    /// Append-only event stream with configurable retention.
    Stream = declaration::Kind { builder: "stream", tag: Some("stream"), identity: None, shared: None, segment: Some("stream"), child: None };
}

impl Stream {
    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// The app's PostgreSQL request it publishes from. Omit to use the app's only PostgreSQL request.
    pub fn database(self, database: impl Into<PostgresKey>) -> Self { Self(self.0.with("database", PostgresKey::into_content(database.into()))) }

    /// Entries stored together in one partition. Retention and `size` remove whole partitions. Defaults to 200,000.
    pub fn entries_per_partition(self, entries_per_partition: impl Into<i64>) -> Self { Self(self.0.with("entriesPerPartition", declaration::Content::integer(entries_per_partition))) }

    /// Type of each record's payload, which the generated connection of each app carries. Without one, a payload is any JSON value.
    pub fn message(self, message: impl Into<Message>) -> Self { Self(self.0.with("message", Message::into_content(message.into()))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    /// Retention for unread entries. Defaults to 7 days.
    pub fn retention(self, retention: impl Into<String>) -> Self { Self(self.0.with("retention", declaration::Content::text(retention))) }

    /// Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit.
    pub fn size(self, size: impl Into<String>) -> Self { Self(self.0.with("size", declaration::Content::text(size))) }

    pub fn app(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "app") }

    pub fn name(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "name") }

    pub fn pool_url(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "poolUrl") }

    pub fn store(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "store") }

    pub fn tls(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "tls") }

    pub fn url(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "url") }
}

declaration::handle! {
    /// Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs.
    Queue = declaration::Kind { builder: "queue", tag: Some("queue"), identity: None, shared: Some(("name", "queue")), segment: Some("queue"), child: None };
}

impl From<&Self> for Queue {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Queue {
    /// Name shared by sending and receiving apps.
    pub fn name(self, name: impl Into<String>) -> Self { Self(self.0.with("name", declaration::Content::text(name))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one.
    pub fn database(self, database: impl Into<PostgresKey>) -> Self { Self(self.0.with("database", PostgresKey::into_content(database.into()))) }

    /// Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value.
    pub fn message(self, message: impl Into<Message>) -> Self { Self(self.0.with("message", Message::into_content(message.into()))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    /// Retention from completion or failure. Defaults to 7 days. Dead letters also wait for alert delivery or manual release.
    pub fn retention(self, retention: impl Into<String>) -> Self { Self(self.0.with("retention", declaration::Content::text(retention))) }

    pub fn name_output(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "name") }

    pub fn pool_url(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "poolUrl") }

    pub fn store(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "store") }

    pub fn tls(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "tls") }

    pub fn url(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "url") }
}

declaration::handle! {
    /// Receive and process jobs from a named queue. Exactly one app can receive from each named queue.
    Receive = declaration::Kind { builder: "receive", tag: Some("receive"), identity: None, shared: None, segment: Some("queue"), child: None };
}

impl Receive {
    /// The app's PostgreSQL request for processing jobs. State it when the app has more than one.
    pub fn database(self, database: impl Into<PostgresKey>) -> Self { Self(self.0.with("database", PostgresKey::into_content(database.into()))) }

    pub fn name(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "name") }

    pub fn pool_url(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "poolUrl") }

    pub fn store(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "store") }

    pub fn tls(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "tls") }

    pub fn url(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "url") }
}

declaration::handle! {
    /// Request sign-in for an app. Identity provider deployment is unavailable.
    Identity = declaration::Kind { builder: "identity", tag: Some("identity"), identity: None, shared: None, segment: Some("identity"), child: None };
}

impl Identity {
    /// Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE.
    pub fn callback(self, callback: impl Into<String>) -> Self { Self(self.0.with("callback", declaration::Content::text(callback))) }

    pub fn audience(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "audience") }

    pub fn callback_output(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "callback") }

    pub fn client_id(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "clientId") }

    pub fn client_secret(&self) -> PrivateOutput { PrivateOutput::new(declaration::Producer::Declared(self.0.clone()), "clientSecret") }

    pub fn discovery_url(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "discoveryUrl") }

    pub fn issuer(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "issuer") }

    pub fn jwks_url(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "jwksUrl") }

    pub fn scopes(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "scopes") }

    pub fn tls(&self) -> Output { Output::new(declaration::Producer::Declared(self.0.clone()), "tls") }
}

declaration::handle! {
    /// Public address that outlives its machine.
    ReservedAddress = declaration::Kind { builder: "reservedAddress", tag: None, identity: Some("id"), shared: None, segment: None, child: None };
}

impl From<&Self> for ReservedAddress {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl ReservedAddress {
    /// Native ID of an existing object to take over. The engine then manages it as one it created.
    pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", declaration::Content::text(adopt))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Credential variable prefix for a detached address. Omit to use the account selected by `on`, which an attached address always does.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", declaration::Content::text(credential))) }

    /// Reserve the address in the machine's location without assigning it.
    pub fn detached(self, detached: bool) -> Self { Self(self.0.with("detached", declaration::Content::flag(detached))) }

    /// Native ID of an object to read. The engine uses it and never changes or removes it.
    pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", declaration::Content::text(existing))) }

    /// Address family of a new address. Defaults to IPv4.
    pub fn family(self, family: AddressFamily) -> Self { Self(self.0.with("family", family.into_content())) }

    /// Provider network interface ID. Specify it when the machine has no unique primary interface.
    pub fn interface(self, interface: impl Into<String>) -> Self { Self(self.0.with("interface", declaration::Content::text(interface))) }

    /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
    pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", declaration::Content::text(mark))) }

    /// Machine to assign the address to. It also selects the provider account and location.
    pub fn on(self, on: impl Into<Machine>) -> Self { Self(self.0.with("on", Machine::into_content(on.into()))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    /// Azure resource group for the public address. Omit elsewhere.
    pub fn resource_group(self, resource_group: impl Into<String>) -> Self { Self(self.0.with("resourceGroup", declaration::Content::text(resource_group))) }
}

declaration::handle! {
    /// Server to remove from its provider account, declared where its machine was.
    RetireMachine = declaration::Kind { builder: "retireMachine", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for RetireMachine {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl RetireMachine {
    /// What becomes of its disks. DigitalOcean, Hostinger and Incus delete the root disk with the server, so state `delete` there.
    pub fn storage(self, storage: StorageDisposition) -> Self { Self(self.0.with("storage", storage.into_content())) }
}

declaration::handle! {
    /// Map a hostname and path to an app process, container, or identity endpoint.
    Route = declaration::Kind { builder: "route", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Route {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Route {
    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Edge network that publishes the route without opening a port of the ingress machine. Every public route of one hostname states the same edge.
    pub fn edge(self, edge: impl Into<cloudflare::Tunnel>) -> Self { Self(self.0.with("edge", cloudflare::Tunnel::into_content(edge.into()))) }

    /// URL path prefix that matches the path and its descendants. Defaults to `/`.
    pub fn path(self, path: impl Into<String>) -> Self { Self(self.0.with("path", declaration::Content::text(path))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    /// Subdomain within the DNS zone. Defaults to the zone apex for workloads and `auth` for identity.
    pub fn subdomain(self, subdomain: impl Into<String>) -> Self { Self(self.0.with("subdomain", declaration::Content::text(subdomain))) }

    /// Time the reverse proxy waits for an upstream response. Omit for no limit.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", declaration::Content::text(timeout))) }

    /// Who the route answers. `public` publishes its hostname in the DNS zone. `private` answers only at the ingress machine's addresses in the environment's networks.
    pub fn visibility(self, visibility: Visibility) -> Self { Self(self.0.with("visibility", visibility.into_content())) }

    /// DNS zone override for this route. Defaults to the environment's zone.
    pub fn zone(self, zone: impl Into<Zone>) -> Self { Self(self.0.with("zone", Zone::into_content(zone.into()))) }
}

declaration::handle! {
    /// An application or service endpoint that publishes Prometheus metrics in this environment.
    Scrape = declaration::Kind { builder: "scrape", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Scrape {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Scrape {
    /// Stable name for this endpoint within the service. Defaults to its host, port and path.
    pub fn instance(self, instance: impl Into<String>) -> Self { Self(self.0.with("instance", declaration::Content::text(instance))) }

    /// Maximum response size to ingest from this endpoint. Defaults to 16 MiB.
    pub fn maximum(self, maximum: impl Into<String>) -> Self { Self(self.0.with("maximum", declaration::Content::text(maximum))) }

    /// Time allowed for one scrape before recording the endpoint as unavailable. Defaults to the backend's `timeout`, then to one minute.
    pub fn timeout(self, timeout: impl Into<String>) -> Self { Self(self.0.with("timeout", declaration::Content::text(timeout))) }
}

declaration::handle! {
    /// Read from the engine's process environment. Supplier and state clients can also use the machine's cloud identity.
    EnvironmentSecrets = declaration::Kind { builder: "environmentSecrets", tag: Some("environmentSecrets"), identity: None, shared: None, segment: None, child: None };
}

declaration::handle! {
    /// An age file relative to the project folder, holding a JSON object of string values.
    SealedFile = declaration::Kind { builder: "sealedFile", tag: Some("sealedFile"), identity: None, shared: None, segment: None, child: None };
}

declaration::handle! {
    /// An OpenBao KV v2 entry holding string values.
    OpenBao = declaration::Kind { builder: "openBao", tag: Some("openBao"), identity: None, shared: None, segment: None, child: None };
}

impl OpenBao {
    /// Namespace containing the mount.
    pub fn namespace(self, namespace: impl Into<String>) -> Self { Self(self.0.with("namespace", declaration::Content::text(namespace))) }

    /// Variable holding the OpenBao token. Omit to read `BAO_TOKEN`.
    pub fn token(self, token: impl Into<String>) -> Self { Self(self.0.with("token", declaration::Content::text(token))) }

    /// Version number. Omit to read the current entry.
    pub fn version(self, version: impl Into<i64>) -> Self { Self(self.0.with("version", declaration::Content::integer(version))) }
}

declaration::handle! {
    /// Static files served directly or produced by an app build.
    Files = declaration::Kind { builder: "files", tag: Some("files"), identity: None, shared: None, segment: None, child: None };
}

impl Files {
    /// Source project that builds the files to serve.
    pub fn from(self, from: impl Into<Base>) -> Self { Self(self.0.with("from", Base::into_content(from.into()))) }
}

declaration::handle! {
    /// Build an existing Dockerfile. A process without an `entry` runs the image command.
    Dockerfile = declaration::Kind { builder: "dockerfile", tag: Some("dockerfile"), identity: None, shared: None, segment: None, child: None };
}

impl Dockerfile {
    /// Build context relative to the repository root. Defaults to the Dockerfile's folder.
    pub fn context(self, context: impl Into<String>) -> Self { Self(self.0.with("context", declaration::Content::text(context))) }

    /// What `up` builds and which source it keeps outside the image. By default each edit builds the image.
    pub fn develop(self, develop: impl Into<DockerfileDevelopment>) -> Self { Self(self.0.with("develop", DockerfileDevelopment::into_content(develop.into()))) }

    /// Build arguments read by `ARG` instructions. They take what is known before anything starts, such as settings and public URLs. Everyone who can read the image can read them, so mount a private value in `secrets`.
    pub fn env(self, name: impl Into<String>, value: impl Into<PublicExpression>) -> Self { Self(self.0.entered("env", name, PublicExpression::into_content(value.into()))) }

    /// Private values by the ID that `RUN --mount=type=secret` reads. The image keeps none of them. A `secret` without a name reads the entry with the name of the ID.
    pub fn secrets(self, name: impl Into<String>, value: impl Into<Expression>) -> Self { Self(self.0.entered("secrets", name, Expression::into_content(value.into()))) }

    /// Dockerfile stage to export. Defaults to the final stage.
    pub fn target(self, target: impl Into<String>) -> Self { Self(self.0.with("target", declaration::Content::text(target))) }
}

declaration::handle! {
    /// Existing container image pinned by digest.
    Image = declaration::Kind { builder: "image", tag: Some("image"), identity: None, shared: None, segment: None, child: None };
}

declaration::handle! {
    /// Authenticate through a local SSH agent.
    SshAgent = declaration::Kind { builder: "sshAgent", tag: Some("sshAgent"), identity: None, shared: None, segment: None, child: None };
}

impl SshAgent {
    /// OpenSSH public key to select when the agent holds several identities. The engine prefers a matching certificate from the agent.
    pub fn key(self, key: impl Into<String>) -> Self { Self(self.0.with("key", declaration::Content::text(key))) }

    /// SSH agent socket path. Defaults to `SSH_AUTH_SOCK`.
    pub fn socket(self, socket: impl Into<String>) -> Self { Self(self.0.with("socket", declaration::Content::text(socket))) }
}

declaration::handle! {
    /// OpenSSH user certificate for the private key stored under the machine name.
    SshCertificate = declaration::Kind { builder: "sshCertificate", tag: Some("sshCertificate"), identity: None, shared: None, segment: None, child: None };
}

declaration::handle! {
    /// Range of addresses that a subnet reaches through a machine of its network.
    StaticRoute = declaration::Kind { builder: "staticRoute", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for StaticRoute {
    fn from(handle: &Self) -> Self { handle.clone() }
}

declaration::handle! {
    /// Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`.
    S3Compatible = declaration::Kind { builder: "s3Compatible", tag: Some("s3Compatible"), identity: None, shared: None, segment: None, child: None };
}

impl S3Compatible {
    /// Credential variable prefix for the S3-compatible store.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", declaration::Content::text(credential))) }

    /// URL of the S3 API without the bucket, such as `https://fra1.digitaloceanspaces.com`.
    pub fn endpoint(self, endpoint: impl Into<String>) -> Self { Self(self.0.with("endpoint", declaration::Content::text(endpoint))) }

    /// Region that signs the requests, as the store documents it.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", declaration::Content::text(region))) }
}

declaration::handle! {
    /// Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`.
    PostgresStore = declaration::Kind { builder: "postgresStore", tag: Some("postgresStore"), identity: None, shared: None, segment: None, child: None };
}

impl PostgresStore {
    /// Credential variable prefix for the login's password.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", declaration::Content::text(credential))) }
}

declaration::handle! {
    /// Address range of a network, with the machines and routes in it.
    Subnet = declaration::Kind { builder: "subnet", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Subnet {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Subnet {
    /// Native ID of an existing object to take over. The engine then manages it as one it created.
    pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", declaration::Content::text(adopt))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Native ID of an object to read. The engine uses it and never changes or removes it.
    pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", declaration::Content::text(existing))) }

    /// Give the subnet a part of the IPv6 range that AWS picks for the network, beside its `cidr`.
    pub fn ipv6(self, ipv6: bool) -> Self { Self(self.0.with("ipv6", declaration::Content::flag(ipv6))) }

    /// AWS Availability Zone or Google Cloud region of the subnet, required for a new one. Omit it at other providers.
    pub fn location(self, location: impl Into<String>) -> Self { Self(self.0.with("location", declaration::Content::text(location))) }

    /// Machines with an address in the subnet. A provider's machine joins one subnet.
    pub fn machines(self, machines: impl IntoIterator<Item = impl Into<Machine>>) -> Self { Self(self.0.extended("machines", machines.into_iter().map(|item| Machine::into_content(item.into())))) }

    /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
    pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", declaration::Content::text(mark))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    pub fn nat(self, nat: impl Into<Nat>) -> Self { Self(self.0.with("nat", Nat::into_content(nat.into()).declared())) }

    pub fn routes(self, routes: impl IntoIterator<Item = impl Into<StaticRoute>>) -> Self { Self(self.0.extended("routes", routes.into_iter().map(|item| StaticRoute::into_content(item.into()).declared()))) }
}

declaration::handle! {
    /// OpenTelemetry collector that receives the metrics, logs and traces of every app.
    Telemetry = declaration::Kind { builder: "telemetry", tag: None, identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Telemetry {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Telemetry {
    /// Request headers the collector asks for, such as an API key, each with the name of the secret that holds its value. No plan, state or log shows the value.
    pub fn headers(self, name: impl Into<String>, value: impl Into<String>) -> Self { Self(self.0.entered("headers", name, declaration::Content::text(value))) }

    /// Destination of logs. Defaults to the collector.
    pub fn logs(self, logs: impl Into<Otlp>) -> Self { Self(self.0.with("logs", Otlp::into_content(logs.into()))) }

    /// Destination of metrics. Defaults to the collector.
    pub fn metrics(self, metrics: impl Into<Otlp>) -> Self { Self(self.0.with("metrics", Otlp::into_content(metrics.into()))) }

    /// Export transport. Defaults to OTLP over HTTP with binary protobuf.
    pub fn protocol(self, protocol: OtlpProtocol) -> Self { Self(self.0.with("protocol", protocol.into_content())) }

    /// Maximum export request size. Defaults to 64 MiB.
    pub fn request(self, request: impl Into<String>) -> Self { Self(self.0.with("request", declaration::Content::text(request))) }

    /// Maximum collector response size. Defaults to 4 MiB.
    pub fn response(self, response: impl Into<String>) -> Self { Self(self.0.with("response", declaration::Content::text(response))) }

    /// Destination of traces. Defaults to the collector.
    pub fn traces(self, traces: impl Into<Otlp>) -> Self { Self(self.0.with("traces", Otlp::into_content(traces.into()))) }
}

declaration::handle! {
    /// Named storage that outlives the workloads mounting it.
    Volume = declaration::Kind { builder: "volume", tag: None, identity: Some("id"), shared: None, segment: None, child: None };
}

impl From<&Self> for Volume {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Volume {
    /// Native ID of an existing object to take over. The engine then manages it as one it created.
    pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", declaration::Content::text(adopt))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Disk holding this volume. It must be attached with a filesystem. Omit for storage on the chosen machine's Docker engine.
    pub fn disk(self, disk: impl Into<Disk>) -> Self { Self(self.0.with("disk", Disk::into_content(disk.into()))) }

    /// Native ID of an object to read. The engine uses it and never changes or removes it.
    pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", declaration::Content::text(existing))) }

    /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
    pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", declaration::Content::text(mark))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }
}

declaration::handle! {
    /// Private address space with its subnets and routes.
    Vpc = declaration::Kind { builder: "vpc", tag: None, identity: Some("id"), shared: None, segment: None, child: None };
}

impl From<&Self> for Vpc {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Vpc {
    /// Native ID of an existing object to take over. The engine then manages it as one it created.
    pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", declaration::Content::text(adopt))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| declaration::Content::text(item)))) }

    /// Native ID of an object to read. The engine uses it and never changes or removes it.
    pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", declaration::Content::text(existing))) }

    /// Have AWS pick an IPv6 range for the network, beside its `blocks`. Azure takes one you state in `blocks`.
    pub fn ipv6(self, ipv6: bool) -> Self { Self(self.0.with("ipv6", declaration::Content::flag(ipv6))) }

    /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
    pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", declaration::Content::text(mark))) }

    /// SSH source CIDRs for this network, in place of the environment's operators. Required for public SSH on a new provider network when the environment has none.
    pub fn operators(self, operators: impl IntoIterator<Item = impl Into<IpNet>>) -> Self { Self(self.0.extended("operators", operators.into_iter().map(|item| IpNet::into_content(item.into())))) }

    /// Other networks in this environment to peer with. Declare each peering once.
    pub fn peers(self, peers: impl IntoIterator<Item = impl Into<Self>>) -> Self { Self(self.0.extended("peers", peers.into_iter().map(|item| Self::into_content(item.into())))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", declaration::Content::flag(protect))) }

    /// Provider, account and location of the network. Omit it for a private network that already connects the machines.
    pub fn provider(self, provider: impl Into<NetworkProvider>) -> Self { Self(self.0.with("provider", NetworkProvider::into_content(provider.into()))) }

    pub fn subnets(self, subnets: impl IntoIterator<Item = impl Into<Subnet>>) -> Self { Self(self.0.extended("subnets", subnets.into_iter().map(|item| Subnet::into_content(item.into()).declared()))) }
}

declaration::handle! {
    /// Domain managed outside the engine. DNS records are observed through DNS queries.
    ExternalZone = declaration::Kind { builder: "externalZone", tag: Some("externalZone"), identity: Some("id"), shared: None, segment: None, child: None };
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// ACME account that orders the TLS certificates of public routes.
#[track_caller]
pub fn acme(email: impl Into<String>) -> Acme { Acme(declaration::Declaration::new(&Acme::KIND).with("email", declaration::Content::text(email))) }

/// Limit on a stored metric of this environment, which `telemetry alert` judges for each series of the metric.
#[track_caller]
pub fn alert(rule: impl Into<String>, metric: impl Into<String>) -> Alert { Alert(declaration::Declaration::new(&Alert::KIND).with("rule", declaration::Content::text(rule)).with("metric", declaration::Content::text(metric))) }

/// Named destination for firing alerts and their recoveries.
#[track_caller]
pub fn alert_receiver(name: impl Into<String>, transport: impl Into<AlertTransport>) -> AlertReceiver { AlertReceiver(declaration::Declaration::new(&AlertReceiver::KIND).with("name", declaration::Content::text(name)).with("transport", AlertTransport::into_content(transport.into()))) }

/// POST a JSON notification to an HTTP or HTTPS receiver.
#[track_caller]
pub fn alert_webhook(endpoint: impl Into<String>) -> AlertWebhook { AlertWebhook(declaration::Declaration::new(&AlertWebhook::KIND).with("endpoint", declaration::Content::text(endpoint))) }

/// Post firing and recovery messages through a Slack incoming webhook.
#[track_caller]
pub fn alert_slack(url: impl Into<String>) -> AlertSlack { AlertSlack(declaration::Declaration::new(&AlertSlack::KIND).with("url", declaration::Content::text(url))) }

/// Trigger and resolve through the PagerDuty Events API v2 integration.
#[track_caller]
pub fn alert_pager_duty(routing_key: impl Into<String>) -> AlertPagerDuty { AlertPagerDuty(declaration::Declaration::new(&AlertPagerDuty::KIND).with("routingKey", declaration::Content::text(routing_key))) }

/// Send a message through an SMTP relay for each firing alert and its recovery.
#[track_caller]
pub fn alert_mail(relay: impl Into<String>, from: impl Into<String>, to: impl Into<String>) -> AlertMail { AlertMail(declaration::Declaration::new(&AlertMail::KIND).with("relay", declaration::Content::text(relay)).with("from", declaration::Content::text(from)).with("to", declaration::Content::text(to))) }

/// Deployable application with a source, processes, resource requests, and settings.
#[track_caller]
pub fn app(name: impl Into<String>, source: impl Into<Source>) -> App { App(declaration::Declaration::new(&App::KIND).with("id", declaration::Content::address("app", name)).with("source", Source::into_content(source.into()))) }

/// Backend definition containing apps, environments, and defaults shared across deployments.
#[track_caller]
pub fn backend(backend: impl Into<String>) -> Backend { Backend(declaration::Declaration::new(&Backend::KIND).with("backend", declaration::Content::text(backend)).with("schema", declaration::Content::text("0.0.0"))) }

/// Store and policy for recovery copies of durable data.
#[track_caller]
pub fn backups(store: impl Into<Store>) -> Backups { Backups(declaration::Declaration::new(&Backups::KIND).with("store", Store::into_content(store.into()))) }

/// A package folder of a Node project locked by pnpm, npm, Yarn or Bun. A process without an `entry` runs `npm start`.
#[track_caller]
pub fn node(path: impl Into<String>) -> Node { Node(declaration::Declaration::new(&Node::KIND).with("path", declaration::Content::text(path))) }

/// A Python project folder locked by uv, Poetry or pip. Each process states its `entry`.
#[track_caller]
pub fn python(path: impl Into<String>) -> Python { Python(declaration::Declaration::new(&Python::KIND).with("path", declaration::Content::text(path))) }

/// A .NET project file. A process without an `entry` runs the executable named after the file, unless `build` replaces the build.
#[track_caller]
pub fn dotnet(path: impl Into<String>) -> Dotnet { Dotnet(declaration::Declaration::new(&Dotnet::KIND).with("path", declaration::Content::text(path))) }

/// A crate folder of a Cargo workspace. A process without an `entry` runs `bin`, unless `build` replaces the build.
#[track_caller]
pub fn rust(path: impl Into<String>) -> Rust { Rust(declaration::Declaration::new(&Rust::KIND).with("path", declaration::Content::text(path))) }

/// Upload an executable from a path relative to the project. It gets the name the daemon's command starts with.
#[track_caller]
pub fn binary(file: impl Into<String>) -> BinaryFile { BinaryFile(declaration::Declaration::new(&BinaryFile::KIND).with("file", declaration::Content::text(file))) }

/// Existing machine reached over SSH.
#[track_caller]
pub fn ssh() -> Ssh { Ssh(declaration::Declaration::new(&Ssh::KIND)) }

/// Continuous collection on the machines of an environment.
#[track_caller]
pub fn collection() -> Collection { Collection(declaration::Declaration::new(&Collection::KIND)) }

/// Standalone Docker container. Docker restarts continuous containers after exit and at boot. Manual containers run once per request.
#[track_caller]
pub fn container(name: impl Into<String>) -> Container { Container(declaration::Declaration::new(&Container::KIND).with("id", declaration::Content::address("container", name))) }

/// Native service managed by launchd on macOS or systemd on Linux.
#[track_caller]
pub fn daemon(name: impl Into<String>) -> Daemon { Daemon(declaration::Declaration::new(&Daemon::KIND).with("id", declaration::Content::address("daemon", name))) }

/// Block storage that outlives its machine.
#[track_caller]
pub fn disk(name: impl Into<String>) -> Disk { Disk(declaration::Declaration::new(&Disk::KIND).with("id", declaration::Content::address("disk", name))) }

/// Type and speed of a disk at AWS, Azure or Google Cloud.
#[track_caller]
pub fn disk_kind(name: impl Into<String>) -> DiskKind { DiskKind(declaration::Declaration::new(&DiskKind::KIND).with("name", declaration::Content::text(name))) }

/// Point-in-time copy of a disk.
#[track_caller]
pub fn disk_snapshot(name: impl Into<String>, source: impl Into<SnapshotSource>) -> DiskSnapshot { DiskSnapshot(declaration::Declaration::new(&DiskSnapshot::KIND).with("id", declaration::Content::address("snapshot", name)).with("source", SnapshotSource::into_content(source.into()))) }

/// Deployment environment with its own machines, services, application settings, and routes.
#[track_caller]
pub fn environment(name: impl Into<String>) -> Environment { Environment(declaration::Declaration::new(&Environment::KIND).with("id", declaration::Content::address("environment", name))) }

/// Field of a declared object, resolved for the program that reads it.
#[track_caller]
pub fn output(from: impl Into<String>, field: Property) -> Expression { Expression(declaration::Content::Given(declaration::Declaration::new(&declaration::Kind { builder: "output", tag: Some("output"), identity: None, shared: None, segment: None, child: None }).with("from", declaration::Content::text(from)).with("field", field.into_content()))) }

/// Entry of the application secret source.
#[track_caller]
pub fn secret(name: impl Into<Option<&'static str>>) -> Expression { Expression(declaration::Content::Given(declaration::Declaration::new(&declaration::Kind { builder: "secret", tag: Some("secret"), identity: None, shared: None, segment: None, child: None }).given("name", name.into().map(declaration::Content::text)))) }

/// Value with another one of the same type on the development computer.
#[track_caller]
pub fn local_value(value: impl Into<Expression>, local: impl Into<Expression>) -> Expression { Expression(declaration::Content::Given(declaration::Declaration::new(&declaration::Kind { builder: "localValue", tag: Some("localValue"), identity: None, shared: None, segment: None, child: None }).with("value", Expression::into_content(value.into())).with("local", Expression::into_content(local.into())))) }

/// Structured data as JSON text, each value with its type. Readers of YAML take it too.
#[track_caller]
pub fn json(value: impl Into<Tree>) -> Expression { Expression(declaration::Content::Given(declaration::Declaration::new(&declaration::Kind { builder: "json", tag: Some("json"), identity: None, shared: None, segment: None, child: None }).with("value", Tree::into_content(value.into())))) }

/// Structured data as a TOML document, each value with its type.
#[track_caller]
pub fn toml(value: impl Into<Tree>) -> Expression { Expression(declaration::Content::Given(declaration::Declaration::new(&declaration::Kind { builder: "toml", tag: Some("toml"), identity: None, shared: None, segment: None, child: None }).with("value", Tree::into_content(value.into())))) }

/// Bytes that Base64 text stands for, such as a keystore from a secret store.
#[track_caller]
pub fn base64(value: impl Into<Expression>) -> Expression { Expression(declaration::Content::Given(declaration::Declaration::new(&declaration::Kind { builder: "base64", tag: Some("base64"), identity: None, shared: None, segment: None, child: None }).with("value", Expression::into_content(value.into())))) }

/// Object of this environment that environments of other backends can use. Each gets a login of its own.
#[track_caller]
pub fn grant(from: impl Into<GrantFrom>) -> Grant { Grant(declaration::Declaration::new(&Grant::KIND).with("from", GrantFrom::into_content(from.into()))) }

/// Machine that receives the requests for every route, and the addresses that DNS records lead to.
#[track_caller]
pub fn ingress(machine: impl Into<Machine>) -> Ingress { Ingress(declaration::Declaration::new(&Ingress::KIND).with("machine", Machine::into_content(machine.into()))) }

/// Named service instance. Assign resources to it with `serves` and select its machine with a placement rule.
#[track_caller]
pub fn instance(service: ResourceKind, name: impl Into<String>) -> Instance { Instance(declaration::Declaration::new(&Instance::KIND).with("service", service.into_content()).with("id", declaration::Content::address("instance", name))) }

/// Remove once the time has passed.
#[track_caller]
pub fn expiring(time: impl Into<String>) -> Expiring { Expiring(declaration::Declaration::new(&Expiring::KIND).with("time", declaration::Content::text(time))) }

/// Development configuration for the computer running the engine.
#[track_caller]
pub fn local() -> Local { Local(declaration::Declaration::new(&Local::KIND)) }

/// Machine available for deployment in an environment.
#[track_caller]
pub fn machine(name: impl Into<String>, capacity: impl Into<Capacity>) -> Machine { Machine(declaration::Declaration::new(&Machine::KIND).with("id", declaration::Content::address("machine", name)).with("capacity", Capacity::into_content(capacity.into()))) }

/// Machine image captured from a boot disk.
#[track_caller]
pub fn machine_image(name: impl Into<String>, machine: impl Into<Machine>) -> MachineImage { MachineImage(declaration::Declaration::new(&MachineImage::KIND).with("id", declaration::Content::address("image", name)).with("machine", Machine::into_content(machine.into()))) }

/// Unattended alert policy and placement.
#[track_caller]
pub fn monitoring() -> Monitoring { Monitoring(declaration::Declaration::new(&Monitoring::KIND)) }

/// Gateway through which machines without a public address reach the internet.
#[track_caller]
pub fn nat() -> Nat { Nat(declaration::Declaration::new(&Nat::KIND)) }

/// Availability objective for a probe, with error budget thresholds.
#[track_caller]
pub fn objective(name: impl Into<String>, endpoint: impl Into<String>, target: impl Into<f64>, window: impl Into<String>, every: impl Into<String>) -> Objective { Objective(declaration::Declaration::new(&Objective::KIND).with("name", declaration::Content::text(name)).with("endpoint", declaration::Content::text(endpoint)).with("target", declaration::Content::number(target)).with("window", declaration::Content::text(window)).with("every", declaration::Content::text(every))) }

/// An OTLP receiver and observation history that the team can query.
#[track_caller]
pub fn observation_store(on: impl Into<Machine>, listen: impl Into<String>, endpoint: impl Into<String>) -> ObservationStore { ObservationStore(declaration::Declaration::new(&ObservationStore::KIND).with("on", Machine::into_content(on.into())).with("listen", declaration::Content::text(listen)).with("endpoint", declaration::Content::text(endpoint))) }

/// OTLP endpoint that receives one signal in place of the collector.
#[track_caller]
pub fn otlp(endpoint: impl Into<String>) -> Otlp { Otlp(declaration::Declaration::new(&Otlp::KIND).with("endpoint", declaration::Content::text(endpoint))) }

/// What differs for one app where it runs.
#[track_caller]
pub fn override_(app: impl Into<App>) -> Override { Override(declaration::Declaration::new(&Override::KIND).with("app", App::into_content(app.into()))) }

/// Placement rule for a workload or service instance, including its eligible machines, replica count and process size.
#[track_caller]
pub fn place(workload: impl Into<PlaceWorkload>) -> Place { Place(declaration::Declaration::new(&Place::KIND).with("workload", PlaceWorkload::into_content(workload.into()))) }

/// A PostgreSQL database.
#[track_caller]
pub fn postgres() -> Postgres { Postgres(declaration::Declaration::new(&Postgres::KIND)) }

/// Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app.
#[track_caller]
pub fn bucket() -> Bucket { Bucket(declaration::Declaration::new(&Bucket::KIND)) }

/// Cache with isolated keys and pub/sub channels. The server can evict cached keys.
#[track_caller]
pub fn cache() -> Cache { Cache(declaration::Declaration::new(&Cache::KIND)) }

/// Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired.
#[track_caller]
pub fn kv() -> Kv { Kv(declaration::Declaration::new(&Kv::KIND)) }

/// Append-only event stream with configurable retention.
#[track_caller]
pub fn stream() -> Stream { Stream(declaration::Declaration::new(&Stream::KIND)) }

/// Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs.
#[track_caller]
pub fn queue() -> Queue { Queue(declaration::Declaration::new(&Queue::KIND)) }

/// Receive and process jobs from a named queue. Exactly one app can receive from each named queue.
#[track_caller]
pub fn receive(queue: impl Into<Queue>) -> Receive { Receive(declaration::Declaration::new(&Receive::KIND).with("queue", declaration::Content::Copied(Into::<Queue>::into(queue).0, &["database"]))) }

/// Request sign-in for an app. Identity provider deployment is unavailable.
#[track_caller]
pub fn identity() -> Identity { Identity(declaration::Declaration::new(&Identity::KIND)) }

/// Public address that outlives its machine.
#[track_caller]
pub fn reserved_address(name: impl Into<String>) -> ReservedAddress { ReservedAddress(declaration::Declaration::new(&ReservedAddress::KIND).with("id", declaration::Content::address("address", name))) }

/// Server to remove from its provider account, declared where its machine was.
#[track_caller]
pub fn retire_machine(machine: impl Into<Machine>, capacity: impl Into<Capacity>, provider_id: impl Into<String>) -> RetireMachine { RetireMachine(declaration::Declaration::new(&RetireMachine::KIND).with("machine", Machine::into_content(machine.into())).with("capacity", Capacity::into_content(capacity.into())).with("providerId", declaration::Content::text(provider_id))) }

/// Map a hostname and path to an app process, container, or identity endpoint.
#[track_caller]
pub fn route(target: impl Into<RouteTarget>) -> Route { Route(declaration::Declaration::new(&Route::KIND).with("target", RouteTarget::into_content(target.into()))) }

/// An application or service endpoint that publishes Prometheus metrics in this environment.
#[track_caller]
pub fn scrape(endpoint: impl Into<String>, service: impl Into<String>) -> Scrape { Scrape(declaration::Declaration::new(&Scrape::KIND).with("endpoint", declaration::Content::text(endpoint)).with("service", declaration::Content::text(service))) }

/// Read from the engine's process environment. Supplier and state clients can also use the machine's cloud identity.
#[track_caller]
pub fn environment_secrets() -> EnvironmentSecrets { EnvironmentSecrets(declaration::Declaration::new(&EnvironmentSecrets::KIND)) }

/// An age file relative to the project folder, holding a JSON object of string values.
#[track_caller]
pub fn sealed_file(file: impl Into<String>, identity: impl Into<SealedFileIdentity>) -> SealedFile { SealedFile(declaration::Declaration::new(&SealedFile::KIND).with("file", declaration::Content::text(file)).with("identity", SealedFileIdentity::into_content(identity.into()))) }

/// An OpenBao KV v2 entry holding string values.
#[track_caller]
pub fn open_bao(endpoint: impl Into<String>, mount: impl Into<String>, path: impl Into<String>) -> OpenBao { OpenBao(declaration::Declaration::new(&OpenBao::KIND).with("endpoint", declaration::Content::text(endpoint)).with("mount", declaration::Content::text(mount)).with("path", declaration::Content::text(path))) }

/// Static files served directly or produced by an app build.
#[track_caller]
pub fn files(folder: impl Into<String>) -> Files { Files(declaration::Declaration::new(&Files::KIND).with("folder", declaration::Content::text(folder))) }

/// Build an existing Dockerfile. A process without an `entry` runs the image command.
#[track_caller]
pub fn dockerfile(path: impl Into<String>) -> Dockerfile { Dockerfile(declaration::Declaration::new(&Dockerfile::KIND).with("path", declaration::Content::text(path))) }

/// Existing container image pinned by digest.
#[track_caller]
pub fn image(reference: impl Into<String>) -> Image { Image(declaration::Declaration::new(&Image::KIND).with("reference", declaration::Content::text(reference))) }

/// Authenticate through a local SSH agent.
#[track_caller]
pub fn ssh_agent() -> SshAgent { SshAgent(declaration::Declaration::new(&SshAgent::KIND)) }

/// OpenSSH user certificate for the private key stored under the machine name.
#[track_caller]
pub fn ssh_certificate(certificate: impl Into<String>) -> SshCertificate { SshCertificate(declaration::Declaration::new(&SshCertificate::KIND).with("certificate", declaration::Content::text(certificate))) }

/// Range of addresses that a subnet reaches through a machine of its network.
#[track_caller]
pub fn static_route(to: impl Into<IpNet>, via: impl Into<Machine>) -> StaticRoute { StaticRoute(declaration::Declaration::new(&StaticRoute::KIND).with("to", IpNet::into_content(to.into())).with("via", Machine::into_content(via.into()))) }

/// Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`.
#[track_caller]
pub fn s3_compatible(bucket: impl Into<String>) -> S3Compatible { S3Compatible(declaration::Declaration::new(&S3Compatible::KIND).with("bucket", declaration::Content::text(bucket))) }

/// Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`.
#[track_caller]
pub fn postgres_store(url: impl Into<String>) -> PostgresStore { PostgresStore(declaration::Declaration::new(&PostgresStore::KIND).with("url", declaration::Content::text(url))) }

/// Address range of a network, with the machines and routes in it.
#[track_caller]
pub fn subnet(cidr: impl Into<IpNet>) -> Subnet { Subnet(declaration::Declaration::new(&Subnet::KIND).with("cidr", IpNet::into_content(cidr.into()))) }

/// OpenTelemetry collector that receives the metrics, logs and traces of every app.
#[track_caller]
pub fn telemetry(endpoint: impl Into<String>) -> Telemetry { Telemetry(declaration::Declaration::new(&Telemetry::KIND).with("endpoint", declaration::Content::text(endpoint))) }

/// Named storage that outlives the workloads mounting it.
#[track_caller]
pub fn volume(name: impl Into<String>) -> Volume { Volume(declaration::Declaration::new(&Volume::KIND).with("id", declaration::Content::address("volume", name))) }

/// Private address space with its subnets and routes.
#[track_caller]
pub fn vpc(name: impl Into<String>, blocks: impl IntoIterator<Item = impl Into<IpNet>>) -> Vpc { Vpc(declaration::Declaration::new(&Vpc::KIND).with("id", declaration::Content::address("network", name)).with("blocks", declaration::Content::List(blocks.into_iter().map(|item| IpNet::into_content(item.into())).collect()))) }

/// Domain managed outside the engine. DNS records are observed through DNS queries.
#[track_caller]
pub fn external_zone(domain: impl Into<String>) -> ExternalZone { ExternalZone(declaration::Declaration::new(&ExternalZone::KIND).with("id", declaration::Content::address("zone", domain))) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use declaration::{Expression, Output, PrivateOutput, PublicExpression, Selection, Setting, Tree, setting};
pub use serde_json::{self, json};
