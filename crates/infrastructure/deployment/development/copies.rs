use core::fmt::{self, Display};
use core::iter;
use core::mem::{self, Discriminant, discriminant};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use futures::future::{join, join_all};
use itertools::{Either, Itertools};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind};
use zirbana_docker::projects::plan::{Desired, at_once};
use zirbana_machine::Machine;
use zirbana_machine::facts::network::{Program, Socket};

use super::checkouts::CheckoutError;
use super::environment::{Lease, LocalEnvironment, Reached, Scope};
use super::sessions::members;
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::continuity::data::Captured;
use crate::definition::target::local_resources;
use crate::definition::{EvaluationError, bind};
use crate::errors::{both, refused};
use crate::host::{DefinitionSource, Host};
use crate::operator::{Claimed, Context, Operator};
use crate::services::containers::{ServiceHost, ServiceLifetime, assemble};
use crate::services::hosts::durable;
use crate::services::traefik::Overwrites;
use crate::services::{ServiceTarget, Terms};
use crate::state::checkouts::{BranchedDatabase, Writers};
use crate::state::copies::{CopiedResource, CopySource, DataCopy, PublishedCopy};
use crate::state::record::Instance;
use crate::state::work::continuity::{Data, Database, Resource};
use crate::state::{ClaimStore, Snapshot};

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
    fn publish(&self, resources: BTreeMap<Address, CopiedResource>) -> PublishedCopy {
        let now = Timestamp::now();
        PublishedCopy { resources, schedules: self.schedules.then_some(now), expires: self.expire.map(|within| now.checked_add(within).unwrap_or(Timestamp::MAX)) }
    }
}

// --- [REPORT]

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct Copied {
    pub copy: PublishedCopy,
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
        let Self { copy: PublishedCopy { resources, schedules, expires }, empty, omitted, branches, unbranched, original } = self;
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

struct Side<'run> {
    context: &'run Context<'run>,
    state: Snapshot,
    data: BTreeMap<Address, Resource>,
    kept: BTreeSet<Address>,
}

impl<'run> Side<'run> {
    async fn open(context: &'run Context<'run>) -> Result<Self, DeploymentError> {
        let state = context.state().await?;
        let declared = local_resources(context.document, &state.native())?;
        let data = context.copied_resources(&declared.instances, declared.volumes.iter().map(|volume| Address::from(&volume.id)));
        let services = state.services.instances.values().filter(|instance| instance.keeps_data()).flat_map(Instance::owners);
        let volumes = state.volumes.named.keys().map(Address::from).filter(|owner| data.contains_key(owner));
        let branched = state.branched_databases().map(|(owner, _)| owner.clone());
        let kept = services.cloned().chain(volumes).filter(|owner| !state.awaited().contains(owner)).chain(branched).collect();
        Ok(Self { context, state, data, kept })
    }

    fn select(&mut self, chosen: &BTreeSet<Address>) -> Result<(BTreeMap<Address, Resource>, BTreeSet<Address>), DeploymentError> {
        let unknown = chosen.iter().filter(|address| !self.data.contains_key(*address));
        DeploymentError::all(unknown.map(|address| refused(address, "is no database, key-value store, bucket or volume that this checkout declares and stores itself")))?;
        let is_selected = |owner: &Address| if chosen.is_empty() { owner.kind() != Kind::Volume } else { chosen.contains(owner) };
        let (selected, others) = mem::take(&mut self.data).into_iter().partition::<BTreeMap<_, _>, _>(|(owner, _)| is_selected(owner));
        Ok((selected, others.into_keys().filter(|_| chosen.is_empty()).collect()))
    }

    fn admit(&self, copied: &BTreeSet<Address>, request: &CopyRequest) -> Result<(), CheckoutError> {
        let (replaced, others): (BTreeSet<_>, BTreeSet<_>) = self.kept.iter().cloned().partition(|owner| copied.contains(owner));
        let root = || self.context.host.root.clone();
        (request.replace || replaced.is_empty()).ok_or_else(|| CheckoutError::Occupied { root: root(), resources: replaced })?;
        let is_copy = self.state.copy.as_ref().and_then(DataCopy::published).is_some();
        (request.expire.is_none() || is_copy || others.is_empty()).ok_or_else(|| CheckoutError::Mixed { root: root(), resources: others })
    }

    async fn require_idle(&self) -> Result<(), DeploymentError> {
        let Context { run, host, project, .. } = self.context;
        let members = run.bounded(async || members(self.context.home(), &project.name).await).await?;
        Ok(members.is_none_or(|members| members == 0).ok_or_else(|| CheckoutError::InUse { root: host.root.clone() })?)
    }

    async fn start(&self, owners: &BTreeSet<Address>) -> Result<Lease, DeploymentError> {
        let environment = LocalEnvironment::open(self.context, Scope::Data(owners.clone()), Some(Secrets::default())).await?;
        let lease = environment.lease().await?;
        Box::pin(environment.with_lease(lease.clone()).start()).await.finish(Ok(lease)).await
    }

    async fn branch(&self, operator: &Operator<'_>, owners: &BTreeSet<Address>, request: &CopyRequest) -> Result<Branched, DeploymentError> {
        let (Self { context, .. }, name) = (self, operator.name());
        if operator.environment.backup.as_ref().is_none_or(|policy| policy.branches.is_none()) {
            return Ok(Branched::default());
        }
        let sample = BranchedDatabase { url: "postgresql://branch.invalid/db".to_owned(), environment: name.clone().into(), expires: None };
        let databases = owners.iter().filter(|owner| owner.kind() == Kind::Database);
        let (bindable, unbranched): (BTreeSet<_>, Vec<_>) = databases.partition_map(|owner| {
            let bound = bind(context.document, [(owner, &sample)]).and_then(|document| Ok(document.compile()?));
            match bound {
                Ok(_) => Either::Left(owner.clone()),
                Err(refusal) => Either::Right(format!("{owner} is loaded from its archive. {}", Report::new(context.located(refusal)))),
            }
        });
        let shared = Box::pin(operator.shared_branches(&bindable)).await?;
        if shared.is_empty() {
            let missing = (!bindable.is_empty()).then(|| format!("none of {name} is ready. `zirbana backup create {name} --sanitized` makes one"));
            return Ok(Branched { unbranched: unbranched.into_iter().chain(missing).collect(), ..Branched::default() });
        }
        self.require_idle().await?;
        context.register().await?;
        let (command, published) = (format!("copy {name}"), request.publish(BTreeMap::new()));
        let branching = context.entered(command, async |claimed| {
            claimed.settle_copy().await?;
            let (resources, databases) = Box::pin(claimed.branch(name, &shared, &bindable, published.expires)).await?;
            let published = PublishedCopy { resources, ..published };
            let recording = claimed.claim.update(|state| {
                state.checkout.iter_mut().for_each(|checkout| checkout.databases.extend(databases.clone()));
                state.publish_copy(published.clone());
                Ok::<_, DeploymentError>(())
            });
            recording.await?;
            Ok((published, databases))
        });
        let (published, databases) = Box::pin(branching).await?;
        let now = Timestamp::now();
        let aged = published.resources.iter().filter_map(|(owner, copied)| {
            let age = SignedDuration::from_mins(now.duration_since(copied.captured).as_mins());
            Some((owner.clone(), Branch { age, expires: databases.get(owner)?.expires }))
        });
        let databases = aged.collect();
        Ok(Branched { published: Some(published), databases, unbranched })
    }

    async fn receive(
        &self,
        request: &CopyRequest,
        owners: &BTreeSet<Address>,
        read: impl Future<Output = Result<(Vec<(Resource, CopySource, Captured)>, Option<Original>), DeploymentError>>,
    ) -> Result<(PublishedCopy, Option<Original>), DeploymentError> {
        let Self { context, kept, .. } = self;
        self.require_idle().await?;
        context.register().await?;
        context.entered("copy", async |claimed| claimed.await_data(owners - kept).await).await?;
        let (servers, taken) = tokio::join!(Box::pin(self.start(owners)), Box::pin(read));
        let (lease, (copies, original)) = both(servers, taken)?;
        let recorded = |(resource, source, held): (Resource, CopySource, Captured)| ((resource.owner.clone(), CopiedResource { source, captured: held.at, cleared: None }), (resource, held));
        let (resources, copies): (BTreeMap<_, _>, Vec<_>) = copies.into_iter().map(recorded).unzip();
        let published = request.publish(resources);
        let loading = context.entered(format!("copy {}", request.source), async |claimed| {
            let pause = claimed.pause(&lease.reached, &[]).await?;
            let loaded = Box::pin(claimed.load_copy(copies, published)).await;
            let loaded = DeploymentError::cleaned(loaded, pause.end().await.map(drop))?;
            let state = claimed.state();
            let (schedules, expires) = state.copy.as_ref().and_then(DataCopy::published).map_or((loaded.schedules, loaded.expires), |copy| (copy.schedules, copy.expires));
            Ok(PublishedCopy { schedules, expires, ..loaded })
        });
        Ok((Box::pin(loading).await?, original))
    }
}

#[derive(Default)]
struct Branched {
    published: Option<PublishedCopy>,
    databases: BTreeMap<Address, Branch>,
    unbranched: Vec<String>,
}

// --- [ORIGINAL]

struct Recorded<'run> {
    context: Context<'run>,
    state: Snapshot,
    data: BTreeMap<Address, Data>,
}

impl<'run> Recorded<'run> {
    async fn open(here: &Context<'run>, host: &'run Host) -> Result<Self, DeploymentError> {
        let context = Context::new(here.run, host, here.document);
        let (project, store) = (context.project.clone(), ClaimStore::checkout(context.home(), &context.project.name));
        let context = context.with_project(project, store);
        let state = context.state().await?;
        let servers = state.services.instances.iter().filter(|(_, held)| held.keeps_data()).filter_map(|(name, held)| Some((name, held.ownership.as_deref()?)));
        let stored = servers.flat_map(|(instance, held)| held.shares.iter().map(move |(native, owner)| (instance, native, owner))).filter_map(|(instance, native, owner)| {
            let (instance, name) = (instance.clone(), native.clone());
            match owner.kind() {
                Kind::Database => Some((owner, Data::Database(Database { instance, name }))),
                Kind::Kv => Some((owner, Data::Keys { instance, namespace: name })),
                Kind::Bucket => Some((owner, Data::Bucket { owner: owner.clone(), instance, name, writable: true })),
                _ => None,
            }
        });
        let managed = state.services.instances.values().flat_map(Instance::volumes).collect::<BTreeSet<_>>();
        let volumes = state.volumes.named.iter().filter(|(_, recorded)| !managed.contains(recorded.volume.as_str())).map(|(id, _)| Address::from(id));
        let data = stored.map(|(owner, data)| (owner.clone(), data)).chain(volumes.map(|owner| (owner.clone(), Data::Volume(owner))));
        let data = data.filter(|(owner, _)| !state.awaited().contains(owner)).collect();
        Ok(Self { context, state, data })
    }

    fn paired(&self, selected: BTreeMap<Address, Resource>, omitted: &BTreeSet<Address>) -> Result<Vec<(Data, Resource)>, CheckoutError> {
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
        let volumes = held.into_keys().filter(|owner| omitted.contains(owner)).collect::<BTreeSet<_>>();
        let root = || self.context.host.root.clone();
        (!pairs.is_empty()).ok_or_else(|| if volumes.is_empty() { CheckoutError::Empty { root: root() } } else { CheckoutError::Unselected { root: root(), volumes } })?;
        Ok(pairs)
    }

    async fn serve(&self, claimed: &Claimed<'_, Context<'_>>, Reached { docker, daemon, owner }: &Reached, needed: &BTreeSet<&Name>) -> Result<(), DeploymentError> {
        let (Context { run, project, .. }, state) = (&self.context, claimed.state());
        let fronts = state.services.fronts(None, Overwrites::Refused, |name| needed.contains(name));
        let is_needed = |name: &Name, held: &Instance| needed.contains(name) || !fronts.is_empty() && held.ownership.as_ref().is_some_and(|held| held.category == ServiceKind::ReverseProxy);
        let stored = state.services.instances.iter().filter(|(name, held)| is_needed(name, held)).filter_map(|(name, _)| state.services.member(name, None).ok());
        let docker = claimed.claim.fenced(docker.project(&project.clone().owned_by(owner.clone()), run.parallel));
        let observed = Box::pin(docker.observe()).await?;
        let running = observed.containers.iter().filter(|held| held.is_running()).map(|held| held.name.as_str()).collect::<BTreeSet<_>>();
        let targets = stored.map(|stored| ServiceTarget { docker: &docker, stored });
        let durable = durable(&observed).map(str::to_owned).collect();
        let lifetime = ServiceLifetime::Session { owner, durable: &durable };
        let absent = targets
            .filter(|target| !running.contains(target.container().as_str()))
            .map(|target| target.service(Terms { lifetime, memory: target.memory(), fronts: &fronts, .. }))
            .collect::<Result<Vec<_>, _>>()?;
        let servers = assemble(project, ServiceHost { gateway: daemon.gateway, lifetime, .. }, absent, &[])?.into_iter().map(|service| service.containers);
        let plan = docker.plan(&Desired { containers: servers.collect(), keeps_undeclared: true, .. }, &observed)?;
        Ok(Box::pin(docker.apply(plan, at_once)).await.into_result().map(drop)?)
    }

    async fn read(&self, pairs: Vec<(Data, Resource)>) -> Result<(Vec<(Resource, CopySource, Captured)>, Option<Original>), DeploymentError> {
        let Context { run, host, .. } = &self.context;
        let recorded = self.state.checkout.as_ref().ok_or_else(|| CheckoutError::Empty { root: host.root.clone() })?;
        let Lease { reached, .. } = &run.bounded(async || Box::pin(self.context.join_session(None, Some(recorded))).await).await?;
        let reading = self.context.entered("copy its data to another checkout", async |claimed| {
            claimed.wake(&reached.docker).await?;
            self.serve(claimed, reached, &pairs.iter().filter_map(|(data, _)| data.instance()).collect()).await?;
            let state = claimed.state();
            let opening = pairs.iter().map(async |(data, resource)| Ok::<_, DeploymentError>((resource, data.open(&reached.docker, self.context.home(), &state).await?)));
            let opened = join_all(opening).await.into_iter().collect::<Result<Vec<_>, _>>()?;
            let (takes, taken): (Vec<_>, Vec<_>) = opened.iter().map(|_| oneshot::channel::<()>()).unzip();
            let databases = pairs.iter().filter_map(|(data, _)| data.database()).map(|database| {
                let server = *ServiceTarget { docker: &reached.docker, stored: state.writer(&database.instance)? }.postgres()?;
                Ok::<_, DeploymentError>((server, database.name.as_str()))
            });
            let pause = claimed.pause(reached, &databases.collect::<Result<Vec<_>, _>>()?).await?;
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
        let (first, last) = captured.iter().map(|held| held.at).minmax().into_option().ok_or(DeploymentError::Unresolved("moments of the captured data"))?;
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

fn native(data: &Data) -> Option<(Discriminant<Data>, &str)> {
    let (Data::Database(Database { name, .. }) | Data::Bucket { name, .. } | Data::Keys { namespace: name, .. }) = data else { return None };
    Some((discriminant(data), name))
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COPY]

impl Context<'_> {
    pub async fn copy(&self, request: CopyRequest) -> Result<Copied, DeploymentError> {
        let mut here = Side::open(self).await?;
        let (selected, omitted) = here.select(&request.resources)?;
        let declared = selected.keys().cloned().collect::<BTreeSet<_>>();
        let (copy, original, branched) = match &request.source {
            CopyFrom::Checkout(folder) => {
                let elsewhere = locate(self.host, folder).await?;
                let original = Recorded::open(self, &elsewhere).await?;
                let pairs = original.paired(selected, &omitted)?;
                let owners = pairs.iter().map(|(_, resource)| resource.owner.clone()).collect();
                here.admit(&owners, &request)?;
                let (copy, original) = Box::pin(here.receive(&request, &owners, original.read(pairs))).await?;
                (copy, original, Branched::default())
            }
            CopyFrom::Environment(name) => {
                let operator = self.operator(name)?;
                let archived = Box::pin(operator.latest_sanitized(&declared)).await?.into_iter().map(|(owner, _)| owner).collect::<BTreeSet<_>>();
                here.admit(&archived, &request)?;
                let mut branched = match Box::pin(here.branch(&operator, &archived, &request)).await {
                    Err(ended @ DeploymentError::Ended { .. }) => return Err(ended),
                    branched => DeploymentError::contained(branched)?.unwrap_or_else(|failure| Branched { unbranched: vec![Report::new(failure).to_string()], ..Branched::default() }),
                };
                let published = branched.published.take();
                let owners = archived.into_iter().filter(|owner| !branched.databases.contains_key(owner)).collect::<BTreeSet<_>>();
                let reading = async {
                    let mut selected = selected;
                    let archives = Box::pin(operator.download_sanitized(&owners)).await?;
                    let source = |archive| CopySource::Environment { name: name.clone().into(), archive };
                    Ok((archives.into_iter().filter_map(|(owner, archive, captured)| Some((selected.remove(&owner)?, source(archive), captured))).collect(), None))
                };
                let copy = match published {
                    Some(published) if owners.is_empty() => published,
                    published => {
                        let (copy, _) = Box::pin(here.receive(&request, &owners, reading)).await?;
                        let resources = published.into_iter().flat_map(|published| published.resources).chain(copy.resources).collect();
                        PublishedCopy { resources, ..copy }
                    }
                };
                (copy, None, branched)
            }
        };
        let empty = declared.into_iter().filter(|owner| !copy.resources.contains_key(owner) && !here.kept.contains(owner)).collect();
        Ok(Copied { copy, empty, omitted, branches: branched.databases, unbranched: branched.unbranched, original })
    }

    pub(crate) async fn start_schedules(&self) -> Result<(), DeploymentError> {
        let starting = self.registered("up --schedules", async |claimed| {
            let starting = claimed.claim.update(|state| {
                state.start_schedules(Timestamp::now());
                Ok::<_, DeploymentError>(())
            });
            starting.await
        });
        starting.await.map(drop)
    }

    async fn entered<T>(&self, command: impl Display, work: impl AsyncFnOnce(&Claimed<'_, Self>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.registered(command, work).await?.ok_or_else(|| CheckoutError::Empty { root: self.host.root.clone() }.into())
    }
}

async fn locate(host: &Host, source: &Path) -> Result<Host, DeploymentError> {
    let folder = fs_err::tokio::canonicalize(host.root.join(source)).await?;
    let root = DefinitionSource::Project.root(&folder).await?.ok_or(EvaluationError::Missing)?;
    (root != host.root).ok_or_else(|| DeploymentError::Destination { name: root.display().to_string(), reason: "is this checkout itself".to_owned() })?;
    Ok(Host { definition: DefinitionSource::Project, workspace: None, ..host.staged(root) })
}

// --- [RECORDS]

pub(super) fn announce(recorded: &Snapshot) {
    let expires = recorded.copy.as_ref().and_then(DataCopy::published).and_then(|copy| copy.expires);
    expires.into_iter().for_each(|expires| tracing::info!(%expires, "this checkout holds a copy, and all of its data is removed then"));
}
