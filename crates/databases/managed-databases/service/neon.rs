use core::{future::ready, iter, num::NonZero};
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
use url::Host;
use uuid::Uuid;
use zirbana_accounts::http::omit_nulls;
use zirbana_accounts::neon::Account;
use zirbana_accounts::{
    Condition, Guarantees, Idempotency, Kind, Location, Lookup, Mutations, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, present,
};

use super::DatabaseService;
use crate::offers::{Offer, Terms};
use crate::servers::{
    AdministratorLogin, AdministratorSource, Billing, Capabilities, Capacity, Change, CopyMethod, Copying, Endpoint, Engine, Login, Missing, Origin, Point, Request, Role, Server, Source,
    SuspendTimeout,
};

// --- [MODULES] -------------------------------------------------------------------------

mod offers;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Neon;

const CAPABILITIES: Capabilities = Capabilities { administrator: AdministratorSource::Supplier, opens_alone: true, most_nodes: NonZero::<u32>::MAX, sizes_storage: false, suspends: true, .. };

const BRANCHES_PER_PAGE: (&str, &str) = ("limit", "10000");

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ANSWERS]

#[derive(Deserialize)]
struct Answer<T> {
    #[serde(alias = "databases", alias = "endpoints", alias = "project", alias = "regions", alias = "role")]
    content: T,
}

// --- [PROJECTS]

#[derive(Deserialize)]
struct ProjectPage {
    projects: Vec<Project>,
    #[serde(default)]
    unavailable_project_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct ProjectSettings {
    allowed_ips: AllowedAddresses,
    block_public_connections: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct AllowedAddresses {
    ips: Vec<String>,
    protected_branches_only: bool,
}

impl ProjectSettings {
    fn sources(&self, is_protected: bool) -> BTreeSet<Source> {
        let AllowedAddresses { ips, protected_branches_only } = &self.allowed_ips;
        match ips.as_slice() {
            _ if self.block_public_connections => BTreeSet::new(),
            [_, ..] if is_protected || !protected_branches_only => ips.iter().cloned().map(Source::from).collect(),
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
        let ips = Source::rules(sources, PROVIDER, "Neon admits addresses, networks and ranges of addresses", address)?;
        Ok(match ips.as_slice() {
            _ if sources.contains(&Source::EVERYONE) => Self::default(),
            [] => Self { block_public_connections: true, ..self.clone() },
            [_, ..] => {
                let protected_branches_only = self.allowed_ips.protected_branches_only && is_protected;
                Self { allowed_ips: AllowedAddresses { ips, protected_branches_only }, block_public_connections: false }
            }
        })
    }
}

// --- [BRANCHES]

#[derive(Deserialize)]
struct BranchPage {
    branches: Vec<Branch>,
    #[serde(default)]
    annotations: BTreeMap<String, Annotation>,
}

#[derive(Deserialize)]
struct BranchAnswer {
    branch: Branch,
    annotation: Option<Annotation>,
}

#[derive(Debug, Clone, Deserialize)]
struct Annotation {
    value: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Branch {
    id: String,
    project_id: String,
    name: String,
    parent_id: Option<String>,
    default: bool,
    protected: bool,
    current_state: String,
    pending_state: Option<String>,
    created_at: Timestamp,
    expires_at: Option<Timestamp>,
}

// --- [COMPUTES]

#[derive(Debug, Clone, Deserialize)]
struct Compute {
    id: String,
    branch_id: String,
    host: String,
    #[serde(rename = "type")]
    kind: ComputeKind,
    current_state: String,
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
        let endpoint = move |(host, pooled): (String, bool)| Some(Endpoint { host: Host::parse(&host).ok()?, port: const { NonZero::new(5432).unwrap() }, role, private, pooled });
        [(self.host.clone(), false), (format!("{compute}-pooler.{domain}"), true)].into_iter().filter_map(endpoint)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum ComputeKind {
    #[serde(rename = "read_write")]
    Writer,
    #[serde(rename = "read_only")]
    Replica,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Autoscaling {
    #[serde(rename = "autoscaling_limit_min_cu")]
    min: f64,
    #[serde(rename = "autoscaling_limit_max_cu")]
    max: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    suspend_timeout_seconds: Option<i64>,
}

impl Autoscaling {
    const NEVER: i64 = -1;

    fn parse(size: &str) -> Result<Self, ProviderError> {
        let (min, max) = size.split_once('-').unwrap_or((size, size));
        let range = min.parse().ok().zip(max.parse().ok()).map(|(min, max)| Self { min, max, suspend_timeout_seconds: None });
        let range = range.filter(|range| 0.0 < range.min && range.min <= range.max && range.max.is_finite() && range.size() == size);
        range.ok_or_else(|| PROVIDER.refuse(size, "a size is a range of compute units, such as `0.25-2`, or one number of them"))
    }

    fn size(self) -> String { if self.min < self.max { format!("{}-{}", self.min, self.max) } else { self.max.to_string() } }

    fn capacity(self, computes: usize) -> Capacity {
        let suspend_timeout = self.suspend_timeout_seconds.and_then(|seconds| match seconds {
            Self::NEVER => Some(SuspendTimeout::Never),
            0 => None,
            seconds => Some(SuspendTimeout::After(SignedDuration::from_secs(seconds))),
        });
        let nodes = u32::try_from(computes).ok().and_then(NonZero::new);
        Capacity { size: self.size(), nodes, storage_bytes: None, suspend_timeout }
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
        Ok(Self { suspend_timeout_seconds: suspend_timeout_seconds.transpose()?, ..Self::parse(&capacity.size)? })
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

#[derive(Debug, Clone, Deserialize)]
struct Database {
    id: i64,
    name: String,
    owner_name: String,
}

#[derive(Deserialize)]
struct Password {
    password: Option<SecretString>,
}

// --- [SERVERS]

#[derive(Debug, Clone)]
pub struct BranchServer {
    project: Arc<Project>,
    branch: Branch,
    annotation: Option<Annotation>,
    computes: Vec<Compute>,
    database: Option<Database>,
}

impl BranchServer {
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

    fn condition(&self) -> Condition {
        let Branch { current_state, pending_state, .. } = &self.branch;
        match (self.writer(), current_state.as_str(), pending_state.as_deref()) {
            (_, "storage_deleted", _) | (_, _, Some("storage_deleted")) => Condition::Leaving,
            (None, ..) => Condition::Failed("the branch has no read-write compute".to_owned()),
            (Some(compute), ..) if compute.disabled => Condition::Failed("the compute of the branch is disabled".to_owned()),
            (Some(compute), "ready" | "archived", None) => (compute.current_state != "init").into(),
            (Some(_), ..) => Condition::Pending,
        }
    }

    fn resized<'native>(&'native self, capacity: &Capacity) -> Result<(Vec<&'native Compute>, Vec<(Method, Vec<&'native str>, Value)>), ProviderError> {
        let desired = Autoscaling::try_from(capacity)?;
        let replicas = self.computes.iter().filter(|compute| compute.kind == ComputeKind::Replica).sorted_by_key(|compute| &compute.id).collect::<Vec<_>>();
        let count = capacity.nodes.map_or(replicas.len(), |nodes| nodes.get() as usize - 1);
        let (retained, surplus) = replicas.split_at(count.min(replicas.len()));
        let add = |kind| (Method::POST, vec!["endpoints"], json!({ "endpoint": ComputeOrder { kind, branch_id: Some(&self.branch.id), autoscaling: desired } }));
        let resize = |compute: &'native Compute| {
            let desired = Autoscaling { suspend_timeout_seconds: desired.suspend_timeout_seconds.or(compute.autoscaling.suspend_timeout_seconds), ..desired };
            (desired != compute.autoscaling).then(|| (Method::PATCH, vec!["endpoints", &*compute.id], json!({ "endpoint": desired })))
        };
        let added = iter::repeat_with(|| add(ComputeKind::Replica)).take(count.saturating_sub(replicas.len()));
        let writer = self.writer().map_or_else(|| Some(add(ComputeKind::Writer)), resize);
        Ok((surplus.to_vec(), chain!(retained.iter().copied().filter_map(resize), added, writer).collect()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Natives<BranchServer> for Account {
    type Endpoint = ();

    fn rows(&self, (): (), lookup: Option<Lookup<'_>>) -> BoxStream<'_, Result<BranchServer, ProviderError>> {
        match lookup {
            Some(Lookup::Owner(owner)) => servers(self, projects(self, Some(owner)), None).chain(servers(self, projects(self, None), Some(owner))).boxed(),
            Some(Lookup::Id(_)) | None => servers(self, projects(self, None), None),
        }
    }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<BranchServer>, ProviderError> {
        let [project, branch] = path(id)?;
        let answer = self.client.find::<BranchAnswer>(["projects", project, "branches", branch]);
        let computes = self.client.find::<Answer<Vec<Compute>>>(["projects", project, "branches", branch, "endpoints"]);
        let (project, answer, computes) = join3(read_project(self, project), answer, computes).await;
        let (Some(project), Some(BranchAnswer { branch, annotation }), computes) = (project?, answer?, computes?) else { return Ok(None) };
        Ok(Some(BranchServer { project: Arc::new(project), branch, annotation, computes: computes.map_or_default(|answer| answer.content), database: None }))
    }

    async fn erase<T: Sync>(&self, (): (), server: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> {
        let id = &server.identity.id;
        let [project, branch] = path(id)?;
        let branches = self.client.pages(["projects", project, "branches"], [BRANCHES_PER_PAGE], |page: BranchPage| page.branches).try_collect::<Vec<_>>().await?;
        let is_first = branches.iter().any(|other| other.default && other.id == branch);
        let depends = |other: &&Branch| if is_first { other.id != branch } else { other.parent_id.as_deref() == Some(branch) };
        match branches.iter().filter(depends).map(|other| &other.name).collect::<Vec<_>>().as_slice() {
            [] if is_first => self.client.delete(["projects", project]).await,
            [] => self.client.delete(["projects", project, "branches", branch]).await,
            dependents =>
                Err(PROVIDER.refuse(format_args!("{id}, on which the branches [{}] depend", dependents.iter().format(", ")), Refusal::State("they would lose their data. Remove them first"))),
        }
    }
}

#[async_trait]
impl Kind<Account> for Server {
    type Native = BranchServer;

    const ENDPOINT: () = ();
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::None };

    fn capabilities() -> Capabilities { CAPABILITIES }

    async fn complete(account: &Account, server: BranchServer) -> Result<BranchServer, ProviderError> {
        let databases = account.client.find::<Answer<Vec<Database>>>(["projects", &server.project.id, "branches", &server.branch.id, "databases"]).await?;
        Ok(BranchServer { database: databases.and_then(|answer| answer.content.into_iter().min_by_key(|database| database.id)), ..server })
    }

    fn observe(_: &Account, server: BranchServer, (): &()) -> Result<Observation<Self>, ProviderError> {
        let (id, condition, (name, owner)) = (server.id(), server.condition(), server.marked_name());
        let BranchServer { project, branch, computes, database, .. } = &server;
        let private = (!project.settings.block_public_connections).then_some(false);
        let observed = Self {
            engine: Engine::Postgres.into(),
            version: Some(project.pg_version.to_string()),
            capacity: server.writer().map(|compute| compute.autoscaling.capacity(computes.len())),
            state: Some(branch.current_state.clone()),
            role: Role::Primary,
            network: None,
            sources: Some(project.settings.sources(branch.protected)),
            endpoints: computes.iter().flat_map(|compute| compute.endpoints(private)).collect(),
            administrator: database.as_ref().map(|Database { name, owner_name, .. }| AdministratorLogin { user: owner_name.clone(), database: name.clone(), password: AdministratorSource::Supplier }),
            parent: branch.parent_id.as_ref().map(|parent| format!("{}/{parent}", project.id)),
            created_at: Some(branch.created_at),
            expires_at: branch.expires_at,
            retention: project.history_retention_seconds.map(SignedDuration::from_secs),
            ..
        };
        let location = Location { region: Some(project.region_id.clone()), zone: None };
        Ok(Observation { name: Some(name.to_owned()), location, ..Observation::new(id.clone(), id, owner, condition, observed) })
    }

    // --- [ORDERS]

    fn check(_: &Account, request: &Request<'_>) -> Result<(), ProviderError> {
        request.check(PROVIDER, CAPABILITIES)?;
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

    async fn find_order(account: &Account, request: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let candidates = match request.origin {
            Origin::Empty { .. } => servers(account, projects(account, Some(owner)), None),
            Origin::Restored { server, .. } => {
                let [project, _] = path(server)?;
                servers(account, stream::iter(read_project(account, project).await.transpose()).boxed(), Some(owner))
            }
        };
        let ordered = candidates.try_filter(|server| ready(server.marked_name().1 == Some(Owner::Request(owner)))).take(2).try_collect::<Vec<_>>().await?;
        let Some(server) = PROVIDER.unique(Lookup::Owner(owner), ordered)? else { return Ok(None) };
        <Self as Kind<Account>>::observe(account, <Self as Kind<Account>>::complete(account, server).await?, &()).map(Some)
    }

    async fn create(account: &Account, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (autoscaling, name, marks) = (Autoscaling::try_from(request.capacity)?, Owner::name(request.name, owner), json!({ (Owner::KEY): owner }));
        let (BranchAnswer { branch, .. }, operation) = match request.origin {
            Origin::Empty { version, .. } => {
                let settings = request.sources.map(|sources| ProjectSettings::default().admitting(sources, false)).transpose()?;
                let organization = account.organization().await?;
                let project = json!({
                    "name": name,
                    "org_id": organization.id,
                    "region_id": account.region()?,
                    "pg_version": version.map(str::parse::<u16>).transpose().map_err(ProviderError::sdk(PROVIDER, "read the major version"))?,
                    "store_passwords": true,
                    "branch": { "annotations": marks },
                    "default_endpoint_settings": autoscaling,
                    "settings": settings.filter(|settings| *settings != ProjectSettings::default()),
                });
                account.client.start(Method::POST, ["projects"], &omit_nulls(json!({ "project": project }))).await
            }
            Origin::Restored { server, point } => {
                let [project, branch] = path(server)?;
                let Project { settings, .. } = read_project(account, project).await?.ok_or_else(|| PROVIDER.refuse(server, Refusal::Absent))?;
                let is_shared = request.sources.is_none_or(|sources| settings.sources(false) == *sources);
                is_shared.ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("a branch has the allowed addresses of its project")))?;
                let at = if let Point::Time(at) = point { Some(at) } else { None };
                let replicas = request.capacity.nodes.map_or(0, |nodes| nodes.get() as usize - 1);
                let kinds = iter::chain([ComputeKind::Writer], iter::repeat_n(ComputeKind::Replica, replicas));
                let order = json!({
                    "branch": { "name": name, "parent_id": branch, "parent_timestamp": at, "expires_at": request.expires_at.map(whole_second) },
                    "endpoints": kinds.map(|kind| ComputeOrder { kind, branch_id: None, autoscaling }).collect::<Vec<_>>(),
                    "annotation_value": marks,
                });
                account.client.start(Method::POST, ["projects", project, "branches"], &omit_nulls(order)).await
            }
        }?;
        Ok(Submission::new(format!("{}/{}", branch.project_id, branch.id), operation))
    }

    // --- [CHANGES]

    async fn mark(account: &Account, server: &Observation<Self>, owner: Uuid) -> Result<Operation, ProviderError> {
        let native = <Self as Kind<Account>>::current(account, server).await?;
        let (project, fields) = (["projects", &native.project.id], json!({ "name": Owner::name(native.marked_name().0, owner) }));
        match native.branch {
            Branch { default: true, .. } => account.client.submit(Method::PATCH, project, Some(&json!({ "project": fields }))).await,
            Branch { id, .. } => account.client.submit(Method::PATCH, iter::chain(project, ["branches", &id]), Some(&json!({ "branch": fields }))).await,
        }
    }

    async fn apply(account: &Account, server: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let native = <Self as Kind<Account>>::current(account, server).await?;
        let (Missing { capacity, sources, expires_at, .. }, BranchServer { project, branch, .. }) = (change.missing(Some(&server.observed)), &native);
        let settings = sources.map(|sources| {
            branch.expires_at.is_none().ok_or_else(|| PROVIDER.refuse(native.id(), Refusal::Unsupported("a copy that ends has the allowed addresses of its project")))?;
            project.settings.admitting(&sources, branch.protected)
        });
        let settings = settings.transpose()?.map(|settings| (Method::PATCH, Vec::new(), json!({ "project": { "settings": settings } })));
        let (surplus, computes) = capacity.map(|capacity| native.resized(&capacity)).transpose()?.unwrap_or_default();
        let expiry = expires_at.map(|at| (Method::PATCH, vec!["branches", &*branch.id], json!({ "branch": { "expires_at": whole_second(at) } })));
        let client = account.client.at(["projects", &project.id])?;
        let removing = surplus.into_iter().map(|compute| client.delete(["endpoints", &compute.id]));
        let changing = chain!(settings, computes, expiry).map(async |(method, path, body)| client.submit(method, path, Some(&body)).await);
        Mutations::new().then_each(removing).then_each(changing).await
    }
}

#[async_trait]
impl DatabaseService for Account {
    // --- [CONNECTIONS]

    async fn administrator_login(&self, server: &Observation<Server>, _: &Endpoint) -> Result<Option<Login>, ProviderError> {
        let id = &server.identity.id;
        let Some(AdministratorLogin { user, .. }) = server.observed.administrator.clone() else { return Ok(None) };
        let [project, branch] = path(id)?;
        let password = match self.client.get::<Password>(["projects", project, "branches", branch, "roles", &user, "reveal_password"], &[]).await {
            Err(error) if error.status() == Some(StatusCode::PRECONDITION_FAILED) && server.owner.is_some() => {
                let (Answer { content: Password { password } }, operation) = reset_password(self, id, &user).await?;
                self.finish(&operation, "reset the password of the database administrator", self.limits().step).await?;
                password
            }
            revealed => revealed?.password,
        };
        Ok(password.map(|password| Login { user, password }))
    }

    async fn reset_administrator(&self, server: &Observation<Server>, user: &str, _: Option<&SecretString>, _: Uuid) -> Result<Operation, ProviderError> {
        reset_password(self, &server.identity.id, user).await.map(|(_, operation)| operation)
    }

    // --- [COPIES]

    fn copying(&self, _: &Observation<Server>, _: &Point) -> Result<Copying, ProviderError> {
        let billing = Billing { increment_seconds: const { NonZero::new(3_600).unwrap() }, .. };
        Ok(Copying { method: CopyMethod::Branch, billing, lifetime: Some(SignedDuration::from_hours(30 * 24)), nests: false, .. })
    }

    // --- [OFFERS]

    async fn find_offer(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> { offers::find(self, terms).await }
}

// --- [READS]

fn projects(account: &Account, owner: Option<Uuid>) -> BoxStream<'_, Result<Project, ProviderError>> {
    let listing = async move {
        let (organization, search) = (account.organization().await?, owner.map(|owner| owner.simple().to_string()));
        let query = iter::chain([("org_id", organization.id.as_str()), ("limit", "400")], search.as_deref().map(|name| ("search", name)));
        let rows = account.client.pages(["projects"], query, |ProjectPage { projects, unavailable_project_ids }: ProjectPage| {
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

async fn read_project(account: &Account, id: &str) -> Result<Option<Project>, ProviderError> {
    let organization = account.organization().await?;
    let project = account.client.find::<Answer<Project>>(["projects", id]).await?.map(|answer| answer.content);
    Ok(project.filter(|project| project.org_id.as_ref().is_none_or(|holder| *holder == organization.id)))
}

fn servers<'scope>(account: &'scope Account, projects: BoxStream<'scope, Result<Project, ProviderError>>, owner: Option<Uuid>) -> BoxStream<'scope, Result<BranchServer, ProviderError>> {
    let branches = projects.map_ok(move |project| branches(account, project, owner)).try_buffered(account.limits().concurrency.get());
    branches.map_ok(|servers| stream::iter(servers).map(Ok)).try_flatten().boxed()
}

async fn branches(account: &Account, project: Project, owner: Option<Uuid>) -> Result<Vec<BranchServer>, ProviderError> {
    let search = owner.map(|owner| owner.simple().to_string());
    let query = iter::chain([BRANCHES_PER_PAGE], search.as_deref().map(|name| ("search", name)));
    let rows = account.client.pages(["projects", &project.id, "branches"], query, |BranchPage { branches, mut annotations }: BranchPage| {
        branches.into_iter().map(|branch| (annotations.remove(&branch.id), branch)).collect::<Vec<_>>()
    });
    let rows = present(rows.try_collect::<Vec<_>>().await)?.unwrap_or_default();
    let computes = OptionFuture::from(rows.first().map(|_| account.client.find::<Answer<Vec<Compute>>>(["projects", &project.id, "endpoints"]))).await.transpose()?.flatten();
    let mut computes = computes.map_or_default(|answer| answer.content).into_iter().into_group_map_by(|compute| compute.branch_id.clone());
    let project = Arc::new(project);
    let servers = rows.into_iter().map(|(annotation, branch)| {
        let computes = computes.remove(&branch.id).unwrap_or_default();
        BranchServer { project: Arc::clone(&project), branch, annotation, computes, database: None }
    });
    Ok(servers.collect())
}

// --- [WRITES]

async fn reset_password(account: &Account, id: &str, user: &str) -> Result<(Answer<Password>, Operation), ProviderError> {
    let [project, branch] = path(id)?;
    account.client.start(Method::POST, ["projects", project, "branches", branch, "roles", user, "reset_password"], &json!({})).await
}

fn path(id: &str) -> Result<[&str; 2], ProviderError> { id.split_once('/').map(<[&str; 2]>::from).ok_or_else(|| PROVIDER.refuse(id, "its ID names its project, then its branch")) }

fn whole_second(at: Timestamp) -> Timestamp { Timestamp::from_second(at.as_second()).unwrap_or(at) }
