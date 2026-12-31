use core::fmt::{self, Display};
use core::iter;
use core::mem::{Discriminant, discriminant};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::{join, join_all};
use itertools::{Either, Itertools};
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::nev;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind};
use zirbana_docker::projects::plan::{Desired, at_once};
use zirbana_machine::Machine;
use zirbana_machine::facts::network::{Program, Socket};
use zirbana_placement::selection::Target;

use super::environment::{Lease, LocalEnvironment, Scope};
use super::sessions::members;
use crate::continuity::data::Captured;
use crate::definition::target::local_resources;
use crate::definition::{EvaluationError, bind};
use crate::errors::{both, refused};
use crate::host::{DefinitionSource, Host};
use crate::operator::{Claimed, Context, Operator};
use crate::services::containers::{ServiceHost, within};
use crate::services::traefik::Overwrites;
use crate::services::{ServiceTarget, Terms};
use crate::state::checkouts::{BranchedDatabase, Writers};
use crate::state::copies::{CopiedResource, CopySource, DataCopy};
use crate::state::record::{Engine, Instance};
use crate::state::volumes::VolumeEntry;
use crate::state::work::continuity::{Data, Database, Resource};
use crate::state::{ClaimStore, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUEST]

#[derive(Debug)]
pub struct CopyRequest {
    pub source: CopyFrom,
    pub resources: BTreeSet<Address> = BTreeSet::new(),
    pub replace: bool = false,
    pub expire: Option<Duration> = None,
    pub schedules: bool = false,
}

#[derive(Debug, Clone, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(from = "String")]
#[schemars(with = "String", description = "Folder of another checkout of this backend, relative to this one, or the name of an environment with sanitized archives")]
pub enum CopyFrom {
    #[display("{}", _0.display())]
    Checkout(PathBuf),
    Environment(Name),
}

impl From<String> for CopyFrom {
    fn from(source: String) -> Self { source.parse().map_or_else(|_| Self::Checkout(source.into()), Self::Environment) }
}

impl CopyRequest {
    fn publish(&self, resources: BTreeMap<Address, CopiedResource>) -> DataCopy {
        let now = Timestamp::now();
        DataCopy { resources, schedules: self.schedules.then_some(now), expires: self.expire.map(|within| now.checked_add(within).unwrap_or(Timestamp::MAX)) }
    }
}

// --- [REPORT]

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct Copied {
    pub copy: DataCopy,
    pub empty: BTreeSet<Address>,
    pub omitted: BTreeSet<Address>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub branches: BTreeMap<Address, Branch>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unbranched: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<Original>,
}

#[derive(Debug, Clone, Deserialize, Serialize, derive_more::Display, schemars::JsonSchema)]
#[display("{age:#} old{}", expires.map_or_default(|expires| format!(", on a branch that its supplier ends on {expires}")))]
pub struct Branch {
    #[schemars(with = "String")]
    pub age: SignedDuration,
    #[schemars(with = "Option<String>")]
    pub expires: Option<Timestamp>,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct Original {
    #[schemars(with = "String")]
    pub first: Timestamp,
    #[schemars(with = "String")]
    pub last: Timestamp,
    #[schemars(with = "String")]
    pub waited: SignedDuration,
    pub connected: BTreeSet<Connection>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display, schemars::JsonSchema)]
#[display("{} (process {}) uses {instance} of the original", program.name, program.pid)]
pub struct Connection {
    pub program: Program,
    pub instance: Name,
}

impl Display for Copied {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { copy: DataCopy { resources, schedules, expires }, empty, omitted, branches, unbranched, original } = self;
        resources.iter().try_for_each(|(owner, CopiedResource { source, captured, cleared })| {
            writeln!(out, "{owner} from {source}, as it was at {captured}")?;
            cleared.iter().try_for_each(|cleared| write!(out, "{cleared}"))
        })?;
        branches.iter().try_for_each(|(owner, branch)| writeln!(out, "{owner} is {branch}"))?;
        unbranched.iter().try_for_each(|reason| writeln!(out, "No branch: {reason}"))?;
        empty.iter().try_for_each(|owner| writeln!(out, "{owner} gets no data, as the source has none"))?;
        omitted.iter().try_for_each(|volume| writeln!(out, "{volume} was left out. `--resource {volume}` copies it"))?;
        original.iter().try_for_each(|Original { waited, connected, .. }| {
            writeln!(out, "The original waited {waited:#}")?;
            connected.iter().try_for_each(|connection| writeln!(out, "{connection} and could not be paused, so the copy can hold part of what it was writing"))
        })?;
        schedules.is_none().then(|| writeln!(out, "Scheduled work waits for `zirbana up --schedules`")).transpose()?;
        expires.iter().try_for_each(|expires| writeln!(out, "All data of this checkout is removed after {expires}"))
    }
}

// --- [CHECKOUTS]

struct Checkout<'run> {
    context: Context<'run>,
    state: Snapshot,
    data: BTreeMap<Address, Data>,
}

impl<'run> Checkout<'run> {
    async fn open(context: Context<'run>) -> Result<Self, DeploymentError> {
        let state = context.state().await?;
        let servers = state.services.instances.iter().filter(|(_, held)| held.keeps_data()).filter_map(|(name, held)| Some((name, held.ownership.as_deref()?)));
        let shares = servers.flat_map(|(instance, held)| held.shares.iter().map(move |(native, owner)| (&held.engine, instance.clone(), native.clone(), owner)));
        let stored = shares.filter_map(|(engine, instance, name, owner)| match engine {
            Engine::Postgres(_) => Some((owner, Data::Database(Database { instance, name }))),
            Engine::KeyValue(_) => Some((owner, Data::Keys { instance, namespace: name })),
            Engine::ObjectStorage(_) => Some((owner, Data::Bucket { owner: owner.clone(), instance, name, writable: true })),
            Engine::ReverseProxy => None,
        });
        let managed = state.services.instances.values().flat_map(Instance::volumes).collect::<BTreeSet<_>>();
        let volumes = state.volumes.iter().filter(|volume| !managed.contains(volume.name())).filter_map(VolumeEntry::id).map(Address::from);
        let data = stored.map(|(owner, data)| (owner.clone(), data)).chain(volumes.map(|owner| (owner.clone(), Data::Volume(owner))));
        let data = data.filter(|(owner, _)| !state.awaited.contains(owner)).collect();
        Ok(Self { context, state, data })
    }

    // --- [RECEIVER]

    fn select(&self, chosen: &BTreeSet<Address>) -> Result<(BTreeMap<Address, Resource>, BTreeSet<Address>), DeploymentError> {
        let declared = local_resources(self.context.document, &self.state.native())?;
        let resources = self.context.copied_resources(&declared.instances, declared.volumes.iter().map(|volume| Address::from(&volume.id)));
        let unknown = chosen.iter().filter(|address| !resources.contains_key(*address));
        DeploymentError::all(unknown.map(|address| refused(address, "is no database, key-value store, bucket or volume that this checkout declares and stores itself")))?;
        let is_selected = |owner: &Address| if chosen.is_empty() { owner.kind() != Kind::Volume } else { chosen.contains(owner) };
        let (selected, others) = resources.into_iter().partition::<BTreeMap<_, _>, _>(|(owner, _)| is_selected(owner));
        Ok((selected, others.into_keys().filter(|_| chosen.is_empty()).collect()))
    }

    fn owners(&self) -> BTreeSet<Address> { self.data.keys().chain(self.state.branched_databases().map(|(owner, _)| owner)).cloned().collect() }

    async fn admit(&self, copied: &BTreeSet<Address>, request: &CopyRequest) -> Result<(), DeploymentError> {
        let (replaced, others): (BTreeSet<_>, BTreeSet<_>) = self.owners().into_iter().partition(|owner| copied.contains(owner));
        let refuse = |reason: String| DeploymentError::refused(self.context.host.root.display(), reason);
        (request.replace || replaced.is_empty()).ok_or_else(|| refuse(format!("already holds {}. State `--replace` to give up what is there", replaced.iter().join(", "))))?;
        let is_copy = self.state.copy.is_some();
        let mixed = || format!("also holds {}, which this copy leaves alone. Expiry removes all data of a checkout, so leave out `--expire`", others.iter().join(", "));
        (request.expire.is_none() || is_copy || others.is_empty()).ok_or_else(|| refuse(mixed()))?;
        let Context { run, host, project, .. } = &self.context;
        let members = run.bounded(async || members(self.context.home(), &project.name).await).await?;
        let used = || format!("a session of checkout `{}` is running. End its `up` and `exec` before you copy data into it", host.root.display());
        members.is_none_or(|members| members == 0).ok_or_else(|| DeploymentError::reported(FailureClass::Retry, used()))
    }

    async fn start(&self, owners: &BTreeSet<Address>) -> Result<Arc<Lease>, DeploymentError> {
        let scope = Scope::Data(owners.iter().cloned().map(Target::Component).collect());
        let environment = self.context.run.bounded(async || LocalEnvironment::select(&self.context, scope).await).await?;
        let attempt = Box::pin(environment.start()).await;
        let lease = attempt.lease.clone();
        attempt.finish(Ok(lease)).await?.ok_or_else(|| DeploymentError::unresolved("a local Docker engine"))
    }

    async fn branch(&self, operator: &Operator<'_>, owners: &BTreeSet<Address>, request: &CopyRequest) -> Result<(BTreeSet<Address>, Vec<String>), DeploymentError> {
        let (Self { context, .. }, name) = (self, operator.name());
        let is_branching = operator.environment.backup.as_ref().is_some_and(|policy| policy.branches.is_some());
        let sample = BranchedDatabase { url: "postgresql://branch.invalid/db".to_owned(), environment: name.clone().into(), expires: None };
        let databases = owners.iter().filter(|owner| is_branching && owner.kind() == Kind::Database);
        let (bindable, unbranched): (BTreeSet<_>, Vec<_>) = databases.partition_map(|owner| {
            let bound = bind(context.document, [(owner, &sample)]).compile().map_err(DeploymentError::from);
            match bound {
                Ok(_) => Either::Left(owner.clone()),
                Err(refusal) => Either::Right(format!("{owner} is loaded from its archive. {}", context.located(refusal))),
            }
        });
        if bindable.is_empty() {
            return Ok((bindable, unbranched));
        }
        let shared = Box::pin(operator.shared_branches(&bindable)).await?;
        if shared.is_empty() {
            let missing = format!("none of {name} is ready. `zirbana backup create {name} --sanitized` makes one");
            return Ok((BTreeSet::new(), [unbranched, vec![missing]].concat()));
        }
        context.register().await?;
        let branching = context.entered(format!("copy {name}"), async |claimed| {
            claimed.settle_copy().await?;
            let published = request.publish(BTreeMap::new());
            let (resources, databases) = Box::pin(claimed.branch(name, &shared, &bindable, published.expires)).await?;
            let branched = resources.keys().cloned().collect();
            let recording = claimed.claim.update(|state| {
                if let Some(checkout) = &mut state.checkout {
                    checkout.databases.extend(databases);
                }
                state.publish_copy(DataCopy { resources, ..published });
            });
            recording.await?;
            Ok(branched)
        });
        Ok((Box::pin(branching).await?, unbranched))
    }

    async fn receive(
        &self,
        request: &CopyRequest,
        owners: &BTreeSet<Address>,
        read: impl Future<Output = Result<(Vec<(Resource, CopySource, Captured)>, Option<Original>), DeploymentError>>,
    ) -> Result<(BTreeSet<Address>, Option<Original>), DeploymentError> {
        let context = &self.context;
        if owners.is_empty() {
            return Ok((BTreeSet::new(), None));
        }
        context.occupied(None, async |claimed| claimed.await_data(owners - &self.owners()).await).await?;
        let (servers, taken) = tokio::join!(Box::pin(self.start(owners)), Box::pin(read));
        let (lease, (copies, original)) = both(servers, taken)?;
        let recorded = |(resource, source, held): (Resource, CopySource, Captured)| ((resource.owner.clone(), CopiedResource { source, captured: held.at, cleared: None }), (resource, held));
        let (resources, copies): (BTreeMap<_, _>, Vec<_>) = copies.into_iter().map(recorded).unzip();
        let loaded = resources.keys().cloned().collect();
        let loading = context.entered(format!("copy {}", request.source), async |claimed| {
            let pause = claimed.pause(&lease, &[]).await?;
            let loading = Box::pin(claimed.load_copy(copies, request.publish(resources))).await;
            DeploymentError::cleaned(loading, pause.end().await.map(drop))
        });
        Box::pin(loading).await?;
        Ok((loaded, original))
    }

    // --- [ORIGINAL]

    fn paired(&self, selected: BTreeMap<Address, Resource>, omitted: &BTreeSet<Address>) -> Result<Vec<(Data, Resource)>, DeploymentError> {
        let renames = self.context.renames();
        let mut held = self.data.iter().map(|(owner, data)| (renames.current(owner), data.clone())).collect::<BTreeMap<_, _>>();
        let (mut pairs, others): (Vec<_>, Vec<_>) = selected.into_iter().partition_map(|(owner, resource)| match held.remove(&owner) {
            Some(data) => Either::Left((data, resource)),
            None => Either::Right(resource),
        });
        pairs.extend(others.into_iter().filter_map(|resource| {
            let (_, data) = held.extract_if(.., |_, data| native(data).is_some_and(|name| native(&resource.data) == Some(name))).next()?;
            Some((data, resource))
        }));
        let volumes = held.into_keys().filter(|owner| omitted.contains(owner)).collect::<Vec<_>>();
        let refusal = || match volumes.as_slice() {
            [] => empty(self.context.host),
            volumes => {
                let reason = format!("stores nothing but {}, and a copy leaves volumes out until `--resource` names each", volumes.iter().format(", "));
                DeploymentError::refused(self.context.host.root.display(), reason)
            }
        };
        pairs.is_empty().then(refusal).map_or(Ok(pairs), Err)
    }

    async fn serve(&self, claimed: &Claimed<'_, Context<'_>>, Lease { docker, daemon, owner, .. }: &Lease, needed: &BTreeSet<&Name>) -> Result<(), DeploymentError> {
        let (Context { run, project, .. }, state) = (&self.context, claimed.state());
        let fronts = state.services.fronts(None, Overwrites::Refused, |name| needed.contains(name));
        let stored = state.services.servers_on(None).filter(|server| needed.contains(server.name) || !fronts.is_empty() && matches!(server.instance.engine(), Some(Engine::ReverseProxy)));
        let docker = claimed.claim.fenced(docker.project(&project.clone().owned_by(owner.clone()), run.parallel));
        let observed = Box::pin(docker.observe()).await?;
        let targets = stored.map(|stored| ServiceTarget { docker: &docker, stored });
        let absent = targets.filter(|target| observed.running(&target.container()).is_none()).map(|target| {
            let host = ServiceHost { gateway: daemon.gateway, session: within(Some(owner), observed.container(&target.container())), fronts: &fronts, .. };
            Ok::<_, DeploymentError>(nev![target.service(&host, Terms { .. })?.container])
        });
        let absent = absent.collect::<Result<_, _>>()?;
        let plan = docker.plan(&Desired { containers: absent, keeps_undeclared: true, .. }, &observed)?;
        Ok(Box::pin(docker.apply(plan, at_once)).await.into_result().map(drop)?)
    }

    async fn read(&self, pairs: Vec<(Data, Resource)>) -> Result<(Vec<(Resource, CopySource, Captured)>, Option<Original>), DeploymentError> {
        let Context { run, host, .. } = &self.context;
        let recorded = self.state.checkout.as_ref().ok_or_else(|| empty(host))?;
        let lease = &run.bounded(async || Box::pin(self.context.join_session(None, Some(recorded))).await).await?;
        let reading = self.context.entered("copy its data to another checkout", async |claimed| {
            claimed.wake(&lease.docker).await?;
            self.serve(claimed, lease, &pairs.iter().filter_map(|(data, _)| data.instance()).collect()).await?;
            let state = claimed.state();
            let opening = pairs.iter().map(async |(data, resource)| Ok::<_, DeploymentError>((resource, data.open(&lease.docker, self.context.home(), &state).await?)));
            let opened = join_all(opening).await.into_iter().collect::<Result<Vec<_>, _>>()?;
            let (takes, taken): (Vec<_>, Vec<_>) = opened.iter().map(|_| oneshot::channel::<()>()).unzip();
            let databases = pairs.iter().filter_map(|(data, _)| data.database()).map(|database| {
                let server = *ServiceTarget { docker: &lease.docker, stored: state.writer(&database.instance)? }.postgres()?;
                Ok::<_, DeploymentError>((server, database.name.as_str()))
            });
            let pause = claimed.pause(lease, &databases.collect::<Result<Vec<_>, _>>()?).await?;
            let writers = pause.writers.clone();
            let capturing = iter::zip(&opened, takes).map(async |((resource, opened), take)| {
                opened.capture(|name: &[u8]| resource.omission.as_ref().is_some_and(|omission| omission.omits(name)), |_| take.send(()).unwrap_or_default()).await
            });
            let resuming = async {
                join_all(taken).await;
                pause.end().await
            };
            let (captured, resumed, connected) = tokio::join!(join_all(capturing), resuming, self.connected(&state, &writers));
            let (captured, waited) = both(captured.into_iter().collect::<Result<Vec<_>, _>>(), resumed)?;
            Ok((captured, waited, connected))
        });
        let (captured, waited, connected) = Box::pin(reading).await?;
        let (first, last) = captured.iter().map(|held| held.at).minmax().into_option().ok_or(DeploymentError::unresolved("moments of the captured data"))?;
        let source = CopySource::Checkout(host.root.display().to_string());
        let copies = iter::zip(pairs, captured).map(|((_, resource), captured)| (resource, source.clone(), captured)).collect();
        Ok((copies, Some(Original { first, last, waited, connected })))
    }

    async fn connected(&self, state: &Snapshot, writers: &Writers) -> BTreeSet<Connection> {
        let servers = state.services.ports(None).into_iter().map(|((instance, _), port)| (port.get(), instance)).collect::<BTreeMap<_, _>>();
        let engine = self.context.host.engine.path.file_name().and_then(OsStr::to_str);
        let services = self.context.home().services();
        let (sockets, frozen) = join(Socket::observe(&Machine::LOCAL), join_all(writers.daemons.iter().map(|daemon| services.processes(daemon)))).await;
        let frozen = frozen.into_iter().filter_map(Result::ok).flatten().collect::<BTreeSet<_>>();
        let sockets = sockets.unwrap_or_else(|failure| {
            tracing::warn!(error = %Report::new(failure), "could not look for programs on this computer that use the original and that nothing pauses");
            Vec::new()
        });
        let connected = sockets.into_iter().filter_map(|Socket { peer, program, .. }| {
            let (server, program) = peer.filter(|peer| peer.ip().is_loopback()).zip(program)?;
            let instance = servers.get(&server.port())?.clone();
            (!frozen.contains(&program.pid) && Some(program.name.as_str()) != engine).then_some(Connection { program, instance })
        });
        connected.collect()
    }
}

fn native(data: &Data) -> Option<(Discriminant<Data>, &str)> { data.object().map(|(_, name)| (discriminant(data), name)) }

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COPY]

impl Context<'_> {
    pub async fn copy(&self, request: CopyRequest) -> Result<Copied, DeploymentError> {
        let here = Checkout::open(self.clone()).await?;
        let (mut selected, omitted) = here.select(&request.resources)?;
        let declared = selected.keys().cloned().collect::<BTreeSet<_>>();
        let (copied, unbranched, original) = match &request.source {
            CopyFrom::Checkout(folder) => {
                let elsewhere = locate(self.host, folder).await?;
                let there = Context::new(self.run, &elsewhere, self.document);
                let (project, store) = (there.project.clone(), ClaimStore::checkout(there.home(), &there.project.name));
                let original = Checkout::open(there.with_project(project, store)).await?;
                let pairs = original.paired(selected, &omitted)?;
                let owners = pairs.iter().map(|(_, resource)| resource.owner.clone()).collect();
                here.admit(&owners, &request).await?;
                let (loaded, original) = Box::pin(here.receive(&request, &owners, original.read(pairs))).await?;
                (loaded, Vec::new(), original)
            }
            CopyFrom::Environment(name) => {
                let operator = self.operator(name)?;
                let archived = Box::pin(operator.latest_sanitized(&declared)).await?.into_iter().map(|(owner, _)| owner).collect::<BTreeSet<_>>();
                here.admit(&archived, &request).await?;
                let (branched, unbranched) = match Box::pin(here.branch(&operator, &archived, &request)).await {
                    Err(ended) if ended.cancel().is_some() => return Err(ended),
                    branched => DeploymentError::contained(branched)?.unwrap_or_else(|failure| (BTreeSet::new(), vec![failure.to_string()])),
                };
                let owners = &archived - &branched;
                let reading = async {
                    let archives = Box::pin(operator.download_sanitized(&owners)).await?;
                    let source = |archive| CopySource::Environment { name: name.clone().into(), archive };
                    Ok((archives.into_iter().filter_map(|(owner, archive, captured)| Some((selected.remove(&owner)?, source(archive), captured))).collect(), None))
                };
                let (loaded, original) = Box::pin(here.receive(&request, &owners, reading)).await?;
                (&branched | &loaded, unbranched, original)
            }
        };
        let (state, now) = (self.state().await?, Timestamp::now());
        let published = state.copy.clone().ok_or_else(|| DeploymentError::unresolved("the record of the copy"))?;
        let resources = published.resources.into_iter().filter(|(owner, _)| copied.contains(owner)).collect::<BTreeMap<_, _>>();
        let branches = state.branched_databases().filter_map(|(owner, branched)| {
            let age = SignedDuration::from_mins(now.duration_since(resources.get(owner)?.captured).as_mins());
            Some((owner.clone(), Branch { age, expires: branched.expires }))
        });
        let (branches, empty) = (branches.collect(), &(&declared - &copied) - &here.owners());
        Ok(Copied { copy: DataCopy { resources, ..published }, empty, omitted, branches, unbranched, original })
    }

    pub(crate) async fn start_schedules(&self) -> Result<(), DeploymentError> {
        let starting = self.registered("up --schedules", async |claimed| Ok(claimed.claim.update(|state| state.start_schedules(Timestamp::now())).await?));
        starting.await.map(drop)
    }

    async fn entered<T>(&self, command: impl Display, work: impl AsyncFnOnce(&Claimed<'_, Self>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.registered(command, work).await?.ok_or_else(|| empty(self.host))
    }
}

fn empty(host: &Host) -> DeploymentError { DeploymentError::refused(host.root.display(), "holds no data that this backend can copy. Run `zirbana up` there first") }

async fn locate(host: &Host, source: &Path) -> Result<Host, DeploymentError> {
    let folder = fs_err::tokio::canonicalize(host.root.join(source)).await?;
    let root = DefinitionSource::Project.root(&folder).await?.ok_or(EvaluationError::Missing)?;
    (root != host.root).ok_or_else(|| DeploymentError::refused(root.display(), "is this checkout itself"))?;
    Ok(Host { definition: DefinitionSource::Project, workspace: None, ..host.staged(root) })
}

// --- [RECORDS]

pub(super) fn announce(recorded: &Snapshot) {
    let expires = recorded.copy.as_ref().and_then(|copy| copy.expires);
    expires.into_iter().for_each(|expires| tracing::info!(%expires, "this checkout holds a copy, and all of its data is removed then"));
}
