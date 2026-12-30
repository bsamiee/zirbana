use core::{fmt, future::ready, iter, num::NonZero, ops::RangeInclusive, str::FromStr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::{OptionFuture, join3};
use futures::{StreamExt, TryStreamExt, stream, stream::BoxStream};
use itertools::{Itertools, chain};
use jiff::{SignedDuration, Timestamp};
use reqwest::{Method, StatusCode};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::http::omit_nulls;
use zirbana_accounts::neon::{Account, Started};
use zirbana_accounts::{
    Discovery, Guarantees, Idempotency, Location, Lookup, MutationBatch, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, Supplier, observed, present,
};

use super::encoding::{POSTGRES_PORT, access_rules, parse_host};
use super::orders::Missing;
use super::tags::marks;
use super::{
    Access, AdministratorLogin, AdministratorSource, Backup, Billing, Capabilities, Capacity, Change, CopyMethod, Copying, Endpoint, Engine, Login, Origin, Point, Principal, Request, Role, Server,
    Source, State, SuspendTimeout, Trust,
};
use crate::pools::Pooling;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Neon;

const LONGEST_COPY: SignedDuration = SignedDuration::from_hours(30 * 24);

const PROJECTS_PER_PAGE: NonZero<usize> = NonZero::new(400).unwrap();

const BRANCHES_PER_PAGE: NonZero<usize> = NonZero::new(10_000).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROJECTS]

#[derive(Deserialize)]
struct ProjectPage {
    projects: Vec<Project>,
    #[serde(default)]
    unavailable_project_ids: Vec<String>,
}

#[derive(Deserialize)]
struct ProjectAnswer {
    project: Project,
}

#[derive(Deserialize)]
struct Project {
    id: String,
    name: String,
    org_id: Option<String>,
    region_id: String,
    pg_version: NonZero<u16>,
    history_retention_seconds: Option<i64>,
    #[serde(default)]
    settings: ProjectSettings,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ProjectSettings {
    #[serde(default)]
    allowed_ips: AllowedAddresses,
    #[serde(default)]
    block_public_connections: bool,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct AllowedAddresses {
    #[serde(default)]
    ips: Vec<String>,
    #[serde(default)]
    protected_branches_only: bool,
}

impl ProjectSettings {
    fn sources(&self, is_protected: bool) -> BTreeSet<Source> {
        let AllowedAddresses { ips, protected_branches_only } = &self.allowed_ips;
        match ips.as_slice() {
            _ if self.block_public_connections => BTreeSet::new(),
            [_, ..] if is_protected || !protected_branches_only => ips.iter().cloned().map(Source::parse_network).collect(),
            [] | [_, ..] => [Source::EVERYONE].into(),
        }
    }

    fn admitting(&self, sources: &BTreeSet<Source>, is_protected: bool) -> Result<Self, ProviderError> {
        let address = |source: &Source| match source {
            Source::Network(network) if network.prefix_len() == network.max_prefix_len() => Some(network.addr().to_string()),
            Source::Network(network) => Some(network.to_string()),
            Source::Other(range) => Some(range.clone()),
            Source::Machine(_) | Source::Tag(_) | Source::SecurityGroup(_) => None,
        };
        match (sources.len(), sources.contains(&Source::EVERYONE)) {
            (0, _) => Ok(Self { block_public_connections: true, ..self.clone() }),
            (1, true) => Ok(Self::default()),
            (_, true) => Err(PROVIDER.refuse("every address beside other sources", Refusal::Unsupported("a project that is open to every address has no other rule"))),
            (_, false) => {
                let ips = access_rules(sources, PROVIDER, "Neon admits addresses, networks and ranges of addresses", address)?;
                let protected_branches_only = self.allowed_ips.protected_branches_only && is_protected;
                Ok(Self { allowed_ips: AllowedAddresses { ips, protected_branches_only }, block_public_connections: false })
            }
        }
    }
}

// --- [BRANCHES]

#[derive(Deserialize)]
struct BranchPage {
    branches: Vec<Branch>,
    #[serde(default)]
    annotations: BTreeMap<String, Annotation>,
}

impl BranchPage {
    fn annotated(self) -> Vec<(Branch, Option<Annotation>)> {
        let Self { branches, mut annotations } = self;
        let annotated = branches.into_iter().map(|branch| {
            let annotation = annotations.remove(&branch.id);
            (branch, annotation)
        });
        annotated.collect()
    }
}

#[derive(Deserialize)]
struct BranchAnswer {
    branch: Branch,
    annotation: Option<Annotation>,
}

#[derive(Deserialize)]
struct Annotation {
    value: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Branch {
    id: String,
    name: String,
    parent_id: Option<String>,
    default: bool,
    protected: bool,
    current_state: BranchState,
    pending_state: Option<BranchState>,
    created_at: Timestamp,
    expires_at: Option<Timestamp>,
}

#[derive(PartialEq, Eq, Deserialize, derive_more::Display)]
#[serde(rename_all = "snake_case")]
#[display(rename_all = "snake_case")]
enum BranchState {
    Init,
    Resetting,
    Ready,
    Archived,
    StorageDeleted,
    #[serde(untagged)]
    #[display("{_0}")]
    Other(String),
}

#[derive(Deserialize)]
struct Created {
    branch: BranchReference,
}

#[derive(Deserialize)]
struct BranchReference {
    id: String,
    project_id: String,
}

// --- [COMPUTES]

#[derive(Deserialize)]
struct Computes {
    endpoints: Vec<Compute>,
}

#[derive(Deserialize)]
struct Compute {
    id: String,
    branch_id: String,
    host: String,
    #[serde(rename = "type")]
    kind: ComputeKind,
    current_state: ComputeState,
    disabled: bool,
    #[serde(flatten)]
    autoscaling: Autoscaling,
}

impl Compute {
    fn endpoints(&self, private: Option<bool>) -> impl Iterator<Item = Endpoint> {
        let role = match self.kind {
            ComputeKind::Writer => Role::Primary,
            ComputeKind::Replica => Role::Replica,
        };
        let (compute, domain) = self.host.split_once('.').unwrap_or((self.host.as_str(), ""));
        let endpoint = move |(host, pooled): (String, bool)| Some(Endpoint { host: parse_host(&host)?, port: POSTGRES_PORT, role, private, pooled });
        [(self.host.clone(), false), (format!("{compute}-pooler.{domain}"), true)].into_iter().filter_map(endpoint)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum ComputeKind {
    #[serde(rename = "read_write")]
    Writer,
    #[serde(rename = "read_only")]
    Replica,
}

#[derive(PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ComputeState {
    Init,
    #[serde(other)]
    Started,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) struct ComputeRange {
    #[serde(rename = "autoscaling_limit_min_cu")]
    min: f64,
    #[serde(rename = "autoscaling_limit_max_cu")]
    pub(crate) max: f64,
}

impl FromStr for ComputeRange {
    type Err = ProviderError;

    fn from_str(size: &str) -> Result<Self, ProviderError> {
        let (min, max) = size.split_once('-').unwrap_or((size, size));
        let range = min.parse().ok().zip(max.parse().ok()).map(|(min, max)| Self { min, max });
        let range = range.filter(|range| 0.0 < range.min && range.min <= range.max && range.max.is_finite() && range.to_string() == size);
        range.ok_or_else(|| PROVIDER.refuse(size, "a size is a range of compute units, such as `0.25-2`, or one number of them"))
    }
}

impl fmt::Display for ComputeRange {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { min, max } = self;
        if min < max { write!(formatter, "{min}-{max}") } else { write!(formatter, "{max}") }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Autoscaling {
    #[serde(flatten)]
    range: ComputeRange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    suspend_timeout_seconds: Option<i64>,
}

impl Autoscaling {
    const NEVER: i64 = -1;

    fn satisfies(self, desired: Self) -> bool { self.range == desired.range && (desired.suspend_timeout_seconds.is_none() || self.suspend_timeout_seconds == desired.suspend_timeout_seconds) }

    fn capacity(self, computes: usize) -> Capacity {
        let suspend_timeout = self.suspend_timeout_seconds.and_then(|seconds| match seconds {
            Self::NEVER => Some(SuspendTimeout::Never),
            0 => None,
            seconds => Some(SuspendTimeout::After(SignedDuration::from_secs(seconds))),
        });
        let nodes = u32::try_from(computes).ok().and_then(NonZero::new);
        Capacity { size: self.range.to_string(), nodes, storage_bytes: None, suspend_timeout }
    }
}

impl TryFrom<&Capacity> for Autoscaling {
    type Error = ProviderError;

    fn try_from(capacity: &Capacity) -> Result<Self, ProviderError> {
        let suspend_timeout_seconds = capacity.suspend_timeout.map(|timeout| match timeout {
            SuspendTimeout::Never => Ok(Self::NEVER),
            SuspendTimeout::After(idle) if idle.is_positive() && idle.subsec_nanos() == 0 => Ok(idle.as_secs()),
            SuspendTimeout::After(_) => Err(PROVIDER.refuse(capacity, "compute suspends after whole seconds")),
        });
        Ok(Self { range: capacity.size.parse()?, suspend_timeout_seconds: suspend_timeout_seconds.transpose()? })
    }
}

#[derive(Serialize)]
struct ComputeOrder<'input> {
    #[serde(rename = "type")]
    kind: ComputeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch_id: Option<&'input str>,
    #[serde(flatten)]
    autoscaling: Autoscaling,
}

// --- [LOGINS]

#[derive(Deserialize)]
struct Databases {
    databases: Vec<Database>,
}

#[derive(Deserialize)]
struct Database {
    id: i64,
    name: String,
    owner_name: String,
}

#[derive(Deserialize)]
struct RoleAnswer {
    role: Password,
}

#[derive(Deserialize)]
struct Password {
    password: Option<SecretString>,
}

// --- [SERVERS]

enum Mutation<'native> {
    Project(Value),
    Branch(Value),
    Add(ComputeOrder<'native>),
    Resize(&'native str, Autoscaling),
    Remove(&'native str),
}

struct Native {
    project: Arc<Project>,
    branch: Branch,
    annotation: Option<Annotation>,
    computes: Vec<Compute>,
}

impl Native {
    fn id(&self) -> String { format!("{}/{}", self.project.id, self.branch.id) }

    fn writer(&self) -> Option<&Compute> { self.computes.iter().find(|compute| compute.kind == ComputeKind::Writer) }

    fn marked_name(&self) -> (&str, Option<Owner>) {
        let name = if self.branch.default { &self.project.name } else { &self.branch.name };
        let mark = name.rsplit_once('-').and_then(|(name, owner)| Some((name, Uuid::try_parse(owner).ok()?)));
        match mark {
            Some((name, owner)) => (name, Some(Owner::Request(owner))),
            None => (name, self.annotation.as_ref().and_then(|annotation| Owner::among(&annotation.value))),
        }
    }

    fn observation(&self, database: Option<Database>) -> Observation<Server> {
        let Self { project, branch, computes, .. } = self;
        let (name, owner) = self.marked_name();
        let writer = self.writer();
        let failure = match writer {
            None => Some("the branch has no read-write compute"),
            Some(compute) if compute.disabled => Some("the compute of the branch is disabled"),
            Some(_) => None,
        };
        let is_settled = matches!((&branch.current_state, &branch.pending_state), (BranchState::Ready | BranchState::Archived, None));
        let is_started = writer.is_some_and(|compute| compute.current_state != ComputeState::Init);
        let is_deleting = branch.current_state == BranchState::StorageDeleted || branch.pending_state == Some(BranchState::StorageDeleted);
        let private = (!project.settings.block_public_connections).then_some(false);
        let observed = Server {
            engine: Engine::Postgres.into(),
            version: Some(project.pg_version.to_string()),
            capacity: writer.map(|compute| compute.autoscaling.capacity(computes.len())),
            state: Some(if is_deleting { State::Deleting } else { State::Native(branch.current_state.to_string()) }),
            role: Role::Primary,
            network: None,
            sources: Some(project.settings.sources(branch.protected)),
            endpoints: computes.iter().flat_map(|compute| compute.endpoints(private)).collect(),
            administrator: database.map(|Database { name, owner_name, .. }| AdministratorLogin { user: owner_name, database: name, password: AdministratorSource::Supplier }),
            parent: branch.parent_id.as_ref().map(|parent| format!("{}/{parent}", project.id)),
            created_at: Some(branch.created_at),
            expires_at: branch.expires_at,
            ..
        };
        let id = self.id();
        Observation {
            name: Some(name.to_owned()),
            location: Location { region: Some(project.region_id.clone()), zone: None },
            failure: failure.map(str::to_owned),
            ..Observation::new(id.clone(), id, owner, is_settled && is_started && failure.is_none(), observed)
        }
    }

    fn mutations(&self, Missing { capacity, sources, expires_at, .. }: Missing<'_>) -> Result<Vec<Mutation<'_>>, ProviderError> {
        let admission = sources.map(|sources| {
            self.branch.expires_at.is_none().ok_or_else(|| PROVIDER.refuse(self.id(), Refusal::Unsupported("a copy that ends has the allowed addresses of its project")))?;
            self.project.settings.admitting(&sources, self.branch.protected).map(|settings| Mutation::Project(json!({ "settings": settings })))
        });
        let computes = capacity.map(|capacity| self.resizing(capacity)).transpose()?;
        let expiry = expires_at.map(|at| Mutation::Branch(json!({ "expires_at": whole_second(at) })));
        Ok(chain!(admission.transpose()?, computes.into_iter().flatten(), expiry).collect())
    }

    fn resizing<'native>(&'native self, capacity: &Capacity) -> Result<Vec<Mutation<'native>>, ProviderError> {
        let desired = Autoscaling::try_from(capacity)?;
        let replicas = self.computes.iter().filter(|compute| compute.kind == ComputeKind::Replica).sorted_by_key(|compute| &compute.id).collect::<Vec<_>>();
        let count = capacity.nodes.map_or(replicas.len(), |nodes| nodes.get() as usize - 1);
        let (retained, surplus) = replicas.split_at(count.min(replicas.len()));
        let add = |kind| Mutation::Add(ComputeOrder { kind, branch_id: Some(&self.branch.id), autoscaling: desired });
        let resize = |compute: &'native Compute| (!compute.autoscaling.satisfies(desired)).then_some(Mutation::Resize(&compute.id, desired));
        let removed = surplus.iter().map(|compute| Mutation::Remove(&compute.id));
        let added = iter::repeat_with(|| add(ComputeKind::Replica)).take(count.saturating_sub(replicas.len()));
        let writer = self.writer().map_or_else(|| Some(add(ComputeKind::Writer)), resize);
        Ok(chain!(removed, retained.iter().copied().filter_map(resize), added, writer).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Server> for Account {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::None } }

    fn capabilities(&self) -> Capabilities { Capabilities { administrator: AdministratorSource::Supplier, sizes_storage: false, suspends: true, .. } }

    fn list(&self) -> Discovery<'_, Server> { servers(self, projects(self, None), None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Server>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => OptionFuture::from(read(self, id).await?.map(|native| observe(self, native))).await.transpose(),
            Lookup::Owner(owner) => {
                let named = servers(self, projects(self, Some(owner)), None);
                lookup.select(PROVIDER, named.chain(servers(self, projects(self, None), Some(owner))).boxed()).await
            }
        }
    }

    async fn find_order(&self, request: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Server>>, ProviderError> {
        let candidates = match request.origin {
            Origin::Empty { .. } => servers(self, projects(self, Some(owner)), None),
            Origin::Restored { server, .. } => {
                let [project, _] = path(server)?;
                servers(self, stream::iter(read_project(self, project).await.transpose()).boxed(), Some(owner))
            }
        };
        Lookup::Owner(owner).select(PROVIDER, candidates).await
    }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        (self as &dyn Access).supports(&request)?;
        let (autoscaling, name) = (Autoscaling::try_from(request.capacity)?, Owner::name(request.name, owner));
        let marks = marks(owner, None).collect::<BTreeMap<_, _>>();
        let replicas = request.capacity.nodes.map_or(0, |nodes| nodes.get() as usize - 1);
        let Started { content: Created { branch: BranchReference { id, project_id } }, operation } = match request.origin {
            Origin::Empty { version, .. } => {
                let settings = request.sources.map(|sources| ProjectSettings::default().admitting(sources, false)).transpose()?;
                let organization = self.organization().await?;
                let project = json!({
                    "name": name,
                    "org_id": organization.id,
                    "region_id": self.region()?,
                    "pg_version": version.map(str::parse::<u16>).transpose().map_err(ProviderError::sdk(PROVIDER, "read the major version"))?,
                    "store_passwords": true,
                    "branch": { "annotations": marks },
                    "default_endpoint_settings": autoscaling,
                    "settings": settings.filter(|settings| *settings != ProjectSettings::default()),
                });
                self.client.change(Method::POST, &["projects"], &omit_nulls(json!({ "project": project }))).await
            }
            Origin::Restored { server, point } => {
                let [project, branch] = path(server)?;
                let Project { settings, .. } = read_project(self, project).await?.ok_or_else(|| PROVIDER.refuse(server, Refusal::Absent))?;
                let is_shared = request.sources.is_none_or(|sources| settings.sources(false) == *sources);
                is_shared.ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("a branch has the allowed addresses of its project")))?;
                let at = if let Point::Time(at) = point { Some(at) } else { None };
                let kinds = iter::chain([ComputeKind::Writer], iter::repeat_n(ComputeKind::Replica, replicas));
                let order = json!({
                    "branch": { "name": name, "parent_id": branch, "parent_timestamp": at, "expires_at": request.expires_at.map(whole_second) },
                    "endpoints": kinds.map(|kind| ComputeOrder { kind, branch_id: None, autoscaling }).collect::<Vec<_>>(),
                    "annotation_value": marks,
                });
                self.client.change(Method::POST, &["projects", project, "branches"], &omit_nulls(order)).await
            }
        }?;
        Ok(Submission::new(format!("{project_id}/{id}"), operation))
    }

    async fn mark(&self, server: &Observation<Server>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &server.identity.id;
        let native = current(self, server).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let fields = json!({ "name": Owner::name(native.marked_name().0, owner) });
        perform(self, id, if native.branch.default { Mutation::Project(fields) } else { Mutation::Branch(fields) }).await
    }

    async fn apply(&self, server: &Observation<Server>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &server.identity.id;
        let native = current(self, server).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let sending = native.mutations(change.missing(Some(&server.observed)))?.into_iter().map(|mutation| perform(self, id, mutation)).collect::<Vec<_>>();
        MutationBatch::default().then_each(sending).await.map(|sent| sent.operation)
    }

    async fn delete(&self, server: &Observation<Server>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &server.identity.id;
        let Some(native) = current(self, server).await? else { return Ok(None) };
        let [project, branch] = path(id)?;
        let depends = |other: &Branch| if native.branch.default { other.id != branch } else { other.parent_id.as_deref() == Some(branch) };
        let branches = self.client.rows(["projects", project, "branches"], [], BRANCHES_PER_PAGE, BranchPage::annotated).try_collect::<Vec<_>>().await?;
        match branches.iter().map(|(other, _)| other).filter(|other| depends(other)).map(|other| &other.name).collect::<Vec<_>>().as_slice() {
            [] if native.branch.default => self.client.delete(&["projects", project]).await,
            [] => self.client.delete(&["projects", project, "branches", branch]).await,
            dependents =>
                Err(PROVIDER.refuse(format_args!("{id}, on which the branches [{}] depend", dependents.iter().format(", ")), Refusal::State("they would lose their data. Remove them first"))),
        }
    }
}

#[async_trait]
impl Access for Account {
    fn encodes(&self, request: &Request<'_>) -> Result<(), ProviderError> {
        let refuse = |reason| Err(PROVIDER.refuse(request.name, Refusal::Unsupported(reason)));
        Autoscaling::try_from(request.capacity)?;
        request.sources.map(|sources| ProjectSettings::default().admitting(sources, false)).transpose()?;
        match request.origin {
            _ if request.network.is_some() => refuse("a server at Neon stands in no network of yours"),
            Origin::Empty { .. } if request.expires_at.is_some() => refuse("copies alone can end at a stated time"),
            Origin::Restored { point: Point::Backup(_), .. } => refuse("a branch starts from the present or from a time in the history of its project"),
            Origin::Restored { server, point: Point::Latest | Point::Time(_) } => path(server).map(drop),
            Origin::Empty { .. } => Ok(()),
        }
    }

    async fn login(&self, server: &Observation<Server>, _: &Endpoint, principal: Principal<'_>) -> Result<Option<Login>, ProviderError> {
        let id = &server.identity.id;
        let Principal::Administrator = principal else { return Err(PROVIDER.refuse(id, Refusal::Unsupported("a server at Neon takes the passwords of its roles alone"))) };
        let Some(AdministratorLogin { user, .. }) = server.observed.administrator.clone() else { return Ok(None) };
        let [project, branch] = path(id)?;
        let password = match self.client.get::<Password>(["projects", project, "branches", branch, "roles", &user, "reveal_password"], &[]).await {
            Err(error) if error.status() == Some(StatusCode::PRECONDITION_FAILED) && server.owner.is_some() => reset_password(self, id, &user, self.limits().step).await?,
            revealed => revealed?.password,
        };
        Ok(password.map(|password| Login { user, password }))
    }

    async fn trust(&self, _: &Observation<Server>) -> Result<Trust, ProviderError> { Ok(Trust::PublicRoots) }

    async fn reset_administrator(&self, server: &Observation<Server>, user: &str, _: Option<&SecretString>, _: Uuid, within: Duration) -> Result<(), ProviderError> {
        reset_password(self, &server.identity.id, user, within).await.map(drop)
    }

    fn copying(&self, _: &Observation<Server>, _: &Point) -> Result<Copying, ProviderError> {
        const HOUR: NonZero<u64> = NonZero::new(3_600).unwrap();
        Ok(Copying { method: CopyMethod::Branch, billing: Billing { increment_seconds: HOUR, .. }, lifetime: Some(LONGEST_COPY), nests: false, .. })
    }

    async fn backups(&self, _: &str) -> Result<Vec<Backup>, ProviderError> { Ok(Vec::new()) }

    async fn latest(&self, _: &Observation<Server>) -> Result<(Point, Timestamp), ProviderError> { Ok((Point::Latest, Timestamp::now())) }

    async fn window(&self, server: &Observation<Server>) -> Result<RangeInclusive<Timestamp>, ProviderError> {
        let (id, now) = (&server.identity.id, Timestamp::now());
        let [project, _] = path(id)?;
        let project = read_project(self, project).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let retained = project.history_retention_seconds.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        let oldest = now - SignedDuration::from_secs(retained);
        Ok(server.observed.created_at.map_or(oldest, |created| created.max(oldest))..=now)
    }
}

impl Pooling for Account {}

// --- [READS]

fn projects(account: &Account, owner: Option<Uuid>) -> BoxStream<'_, Result<Project, ProviderError>> {
    let listing = async move {
        let (organization, search) = (account.organization().await?, owner.map(|owner| owner.simple().to_string()));
        let query = iter::chain([("org_id", organization.id.as_str())], search.as_deref().map(|name| ("search", name)));
        let rows = account.client.rows(["projects"], query, PROJECTS_PER_PAGE, |ProjectPage { projects, unavailable_project_ids }: ProjectPage| {
            iter::chain(projects.into_iter().map(Ok), unavailable_project_ids.into_iter().map(Err)).collect::<Vec<Result<Project, String>>>()
        });
        Ok::<_, ProviderError>(rows.map_ok(move |row| listed_project(account, row)).try_buffered(account.limits().concurrency.get()).try_filter_map(|project| ready(Ok(project))))
    };
    stream::once(listing).try_flatten().boxed()
}

async fn listed_project(account: &Account, row: Result<Project, String>) -> Result<Option<Project>, ProviderError> {
    match row {
        Ok(project) => Ok(Some(project)),
        Err(unavailable) => read_project(account, &unavailable).await,
    }
}

fn servers<'scope>(account: &'scope Account, projects: BoxStream<'scope, Result<Project, ProviderError>>, owner: Option<Uuid>) -> Discovery<'scope, Server> {
    let branches = projects.map_ok(move |project| branches(account, project, owner)).try_buffered(account.limits().concurrency.get());
    observed(account.limits(), branches.map_ok(|natives| stream::iter(natives).map(Ok)).try_flatten().boxed(), move |native| observe(account, native))
}

async fn branches(account: &Account, project: Project, owner: Option<Uuid>) -> Result<Vec<Native>, ProviderError> {
    let search = owner.map(|owner| owner.simple().to_string());
    let rows = account.client.rows(["projects", &project.id, "branches"], search.as_deref().map(|name| ("search", name)), BRANCHES_PER_PAGE, BranchPage::annotated);
    let rows = present(rows.try_collect::<Vec<_>>().await)?.unwrap_or_default();
    let computes = OptionFuture::from(rows.first().map(|_| account.client.find::<Computes>(["projects", &project.id, "endpoints"]))).await.transpose()?.flatten();
    let mut computes = computes.map_or_default(|answer| answer.endpoints).into_iter().into_group_map_by(|compute| compute.branch_id.clone());
    let project = Arc::new(project);
    let natives = rows.into_iter().map(|(branch, annotation)| {
        let computes = computes.remove(&branch.id).unwrap_or_default();
        Native { project: Arc::clone(&project), branch, annotation, computes }
    });
    Ok(natives.collect())
}

async fn observe(account: &Account, native: Native) -> Result<Observation<Server>, ProviderError> {
    let databases = account.client.find::<Databases>(["projects", &native.project.id, "branches", &native.branch.id, "databases"]).await?;
    Ok(native.observation(databases.and_then(|answer| answer.databases.into_iter().min_by_key(|database| database.id))))
}

async fn read_project(account: &Account, id: &str) -> Result<Option<Project>, ProviderError> {
    let organization = account.organization().await?;
    let project = account.client.find::<ProjectAnswer>(["projects", id]).await?.map(|answer| answer.project);
    Ok(project.filter(|project| project.org_id.as_ref().is_none_or(|holder| *holder == organization.id)))
}

async fn read(account: &Account, id: &str) -> Result<Option<Native>, ProviderError> {
    let [project, branch] = path(id)?;
    let answer = account.client.find::<BranchAnswer>(["projects", project, "branches", branch]);
    let computes = account.client.find::<Computes>(["projects", project, "branches", branch, "endpoints"]);
    let (project, answer, computes) = join3(read_project(account, project), answer, computes).await;
    let (Some(project), Some(BranchAnswer { branch, annotation }), computes) = (project?, answer?, computes?) else { return Ok(None) };
    Ok(Some(Native { project: Arc::new(project), branch, annotation, computes: computes.map_or_default(|answer| answer.endpoints) }))
}

async fn current(account: &Account, server: &Observation<Server>) -> Result<Option<Native>, ProviderError> {
    let Some(native) = read(account, &server.identity.id).await? else { return Ok(None) };
    let owner = native.observation(None).owner;
    (owner == server.owner).then_some(Some(native)).ok_or_else(|| PROVIDER.refuse(&server.identity.id, Refusal::Foreign))
}

async fn perform(account: &Account, id: &str, mutation: Mutation<'_>) -> Result<Option<Operation>, ProviderError> {
    let [project, branch] = path(id)?;
    let sent = match mutation {
        Mutation::Project(fields) => account.client.change(Method::PATCH, &["projects", project], &json!({ "project": fields })).await,
        Mutation::Branch(fields) => account.client.change(Method::PATCH, &["projects", project, "branches", branch], &json!({ "branch": fields })).await,
        Mutation::Add(compute) => account.client.change(Method::POST, &["projects", project, "endpoints"], &json!({ "endpoint": compute })).await,
        Mutation::Resize(compute, autoscaling) => account.client.change(Method::PATCH, &["projects", project, "endpoints", compute], &json!({ "endpoint": autoscaling })).await,
        Mutation::Remove(compute) => account.client.delete(&["projects", project, "endpoints", compute]).await.map(|operation| Started { content: (), operation }),
    };
    sent.map(|started| started.operation)
}

async fn reset_password(account: &Account, id: &str, user: &str, within: Duration) -> Result<Option<SecretString>, ProviderError> {
    let [project, branch] = path(id)?;
    let Started { content: RoleAnswer { role }, operation } = account.client.change(Method::POST, &["projects", project, "branches", branch, "roles", user, "reset_password"], &json!({})).await?;
    account.finish(operation.as_ref(), "reset the password of the database administrator", within).await?;
    Ok(role.password)
}

// --- [ENCODING]

fn path(id: &str) -> Result<[&str; 2], ProviderError> { id.split_once('/').map(<[&str; 2]>::from).ok_or_else(|| PROVIDER.refuse(id, "its ID names its project, then its branch")) }

fn whole_second(at: Timestamp) -> Timestamp { Timestamp::from_second(at.as_second()).unwrap_or(at) }
