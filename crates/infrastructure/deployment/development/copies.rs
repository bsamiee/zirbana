use core::fmt::{self, Display};
use core::iter;
use core::mem::{Discriminant, discriminant};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use bollard::models::ContainerSummary;
use futures::future::{join, join_all};
use itertools::{Either, Itertools};
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::nev;
use serde::Deserialize;
use sqlx::Transaction;
use tokio::sync::oneshot;
use tokio::time::Instant;
use zirbana::daemon::HostDuty;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::overrides::{Binding, DataOwner, ExternalEndpoint, Override, SchemaAuthority};
use zirbana::project::Document;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, RecordedName, Segment};
use zirbana::resource::connection::Property;
use zirbana_docker::containers::pause::Paused;
use zirbana_docker::projects::plan::Desired;
use zirbana_docker::{Docker, Label, ProjectClient};
use zirbana_machine::Machine;
use zirbana_machine::facts::network::{Program, Socket};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::selection::Target;
use zirbana_postgres::Server;
use zirbana_service_manager::{Control, ProcessState, ServiceError, ServiceId, ServiceManager};

use super::environment::{Lease, LocalEnvironment, Scope};
use super::sessions::{SessionAction, members};
use crate::continuity::data::Captured;
use crate::definition::target::local_intent;
use crate::definition::{Definition, EvaluationError};
use crate::errors::failure::report;
use crate::errors::{both, refused};
use crate::host::ownership::{Component, NAMESPACE, checkout};
use crate::host::paths::EngineHome;
use crate::host::{DefinitionSource, Host};
use crate::machines::daemons::{UnitName, service_prefix};
use crate::operator::{Claimed, Context, Operator};
use crate::services::postgres::queues::hold_deliveries;
use crate::services::traefik::Overwrites;
use crate::services::{ServiceHost, ServiceTarget, within};
use crate::state::checkouts::{Writers, recorded};
use crate::state::copies::{CopiedResource, CopySource, DataCopy};
use crate::state::record::Instance;
use crate::state::volumes::VolumeEntry;
use crate::state::work::continuity::{Data, Database, Resource};
use crate::state::work::registration::Executable;
use crate::state::{ClaimStore, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug)]
pub struct CopyRequest {
    pub source: CopyFrom,
    pub resources: BTreeSet<Address> = BTreeSet::new(),
    pub replace: bool = false,
    pub expire: Option<Duration> = None,
    pub schedules: bool = false,
}

impl CopyRequest {
    fn publish(&self, resources: BTreeMap<Address, CopiedResource>) -> DataCopy {
        let now = Timestamp::now();
        DataCopy { resources, schedules: self.schedules.then_some(now), expires: self.expire.map(|within| now.checked_add(within).unwrap_or(Timestamp::MAX)) }
    }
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

// --- [REPORTS]

#[report]
pub struct Copied {
    pub copy: DataCopy,
    pub empty: BTreeSet<Address>,
    pub omitted: BTreeSet<Address>,
    pub unbranched: Vec<String> = Vec::new(),
    pub original: Option<Original> = None,
}

impl Display for Copied {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { copy: DataCopy { resources, schedules, expires }, empty, omitted, unbranched, original } = self;
        resources.iter().try_for_each(|(owner, CopiedResource { source, captured, cleared })| {
            writeln!(out, "{owner} from {source}, as it was at {captured}")?;
            cleared.iter().try_for_each(|cleared| write!(out, "{cleared}"))
        })?;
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

#[report]
pub struct Original {
    #[schemars(with = "String")]
    pub first: Timestamp,
    #[schemars(with = "String")]
    pub last: Timestamp,
    #[schemars(with = "String")]
    pub waited: SignedDuration,
    pub connected: BTreeSet<Connection>,
}

#[report(PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display("{} (process {}) uses {instance} of the original", program.name, program.pid)]
pub struct Connection {
    pub program: Program,
    pub instance: Name,
}

// --- [PAUSES]

struct Pause<'claim> {
    claimed: Claimed<'claim, Context<'claim>>,
    lease: &'claim Lease,
    writers: Writers,
    deliveries: Vec<Transaction<'static, sqlx::Postgres>>,
    since: Instant,
}

impl Pause<'_> {
    async fn end(self) -> Result<SignedDuration, DeploymentError> {
        let Self { claimed, lease, deliveries, since, .. } = self;
        drop(join_all(deliveries.into_iter().map(Transaction::rollback)).await);
        lease.perform(SessionAction::Restore).await?;
        let waited = since.elapsed().as_millis().try_into().map_or(SignedDuration::MAX, SignedDuration::from_millis);
        claimed.record_pause(Writers::default()).await.map(|()| waited)
    }
}

pub(super) struct Halted {
    containers: Paused,
    daemons: BTreeSet<ServiceId>,
}

impl Halted {
    pub(super) async fn resume(self, home: &Path) -> Result<(), DeploymentError> {
        let (resumed, thawed) = join(self.containers.resume(), thaw(home, &self.daemons)).await;
        let moved = |ran: &BTreeSet<String>| format!("container {} ran on while its data was copied. Repeat the command", ran.iter().join(", "));
        let stood = resumed.map_err(DeploymentError::from).and_then(|ran| ran.is_empty().ok_or_else(|| DeploymentError::reported(FailureClass::Retry, moved(&ran))));
        DeploymentError::cleaned(stood, thawed)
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
        let shares = servers.flat_map(|(instance, held)| held.shares.iter().map(move |(native, owner)| (held.engine, instance.clone(), native.clone(), owner)));
        let stored = shares.filter_map(|(engine, instance, name, owner)| match engine {
            ServiceEngine::Postgres => Some((owner, Data::Database(Database { instance, name }))),
            ServiceEngine::KeyValue(_) => Some((owner, Data::Keys { instance, namespace: name })),
            ServiceEngine::ObjectStorage(_) => Some((owner, Data::Bucket { owner: owner.clone(), instance, name, writable: true })),
            ServiceEngine::Traefik | ServiceEngine::Zitadel => None,
        });
        let managed = state.services.instances.values().flat_map(Instance::volumes).collect::<BTreeSet<_>>();
        let volumes = state.volumes.iter().filter(|volume| !managed.contains(volume.name())).filter_map(VolumeEntry::id).map(Address::from);
        let data = stored.map(|(owner, data)| (owner.clone(), data)).chain(volumes.map(|owner| (owner.clone(), Data::Volume(owner))));
        let data = data.filter(|(owner, _)| !state.awaited.contains(owner)).collect();
        Ok(Self { context, state, data })
    }

    fn owners(&self) -> BTreeSet<Address> { self.data.keys().chain(self.state.branched_databases().map(|(owner, ..)| owner)).cloned().collect() }

    fn select(&self, chosen: &BTreeSet<Address>) -> Result<(BTreeMap<Address, Resource>, BTreeSet<Address>), DeploymentError> {
        let declared = local_intent(self.context.document, &self.state.native())?.resources;
        let resources = self.context.copied_resources(&declared.instances, declared.volumes.iter().map(|volume| Address::from(&volume.id)));
        let unknown = chosen.iter().filter(|address| !resources.contains_key(*address));
        DeploymentError::all(unknown.map(|address| refused(address, "is no database, key-value store, bucket or volume that this checkout declares and stores itself")))?;
        let is_selected = |owner: &Address| if chosen.is_empty() { owner.kind() != Kind::Volume } else { chosen.contains(owner) };
        let (selected, others) = resources.into_iter().partition::<BTreeMap<_, _>, _>(|(owner, _)| is_selected(owner));
        Ok((selected, others.into_keys().filter(|_| chosen.is_empty()).collect()))
    }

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

    async fn branch(&self, operator: &Operator<'_>, owners: &BTreeSet<Address>, request: &CopyRequest) -> Result<(BTreeSet<Address>, Vec<String>), DeploymentError> {
        let (Self { context, .. }, name) = (self, operator.name());
        let is_branching = operator.environment.backup.as_ref().is_some_and(|policy| policy.branches.is_some());
        let databases = owners.iter().filter(|owner| is_branching && owner.kind() == Kind::Database);
        let (bindable, unbranched): (BTreeSet<_>, Vec<_>) = databases.partition_map(|owner| {
            let bound = bind(context.document, [(owner, ("postgresql://branch.invalid/db", &name.clone().into()))]).compile().map_err(DeploymentError::from);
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
    ) -> Result<Option<Original>, DeploymentError> {
        let context = &self.context;
        if owners.is_empty() {
            return Ok(None);
        }
        context.occupied(None, async |claimed| claimed.await_data(owners - &self.owners()).await).await?;
        let starting = async {
            let scope = Scope::Data(owners.iter().cloned().map(Target::Component).collect());
            let environment = context.run.bounded(async || LocalEnvironment::select(context, scope).await).await?;
            let attempt = Box::pin(environment.start()).await;
            let lease = attempt.lease.clone();
            attempt.finish(Ok(lease)).await?.ok_or_else(|| DeploymentError::unresolved("a local Docker engine"))
        };
        let (servers, taken) = tokio::join!(Box::pin(starting), Box::pin(read));
        let (lease, (copies, original)) = both(servers, taken)?;
        let recorded = |(resource, source, held): (Resource, CopySource, Captured)| ((resource.owner.clone(), CopiedResource { source, captured: held.at, cleared: None }), (resource, held));
        let (resources, copies): (BTreeMap<_, _>, Vec<_>) = copies.into_iter().map(recorded).unzip();
        let loading = context.entered(format!("copy {}", request.source), async |claimed| {
            let pause = claimed.pause(&lease, &[]).await?;
            let loading = Box::pin(claimed.load_copy(copies, request.publish(resources))).await;
            DeploymentError::cleaned(loading, pause.end().await.map(drop))
        });
        Box::pin(loading).await?;
        Ok(original)
    }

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

    async fn read(&self, pairs: Vec<(Data, Resource)>) -> Result<(Vec<(Resource, CopySource, Captured)>, Option<Original>), DeploymentError> {
        let Context { run, host, .. } = &self.context;
        let recorded = self.state.checkout.as_ref().ok_or_else(|| empty(host))?;
        let lease = &run.bounded(async || Box::pin(self.context.join_session(None, Some(recorded))).await).await?;
        let reading = self.context.entered("copy its data to another checkout", async |claimed| {
            claimed.wake(&lease.docker).await?;
            self.serve(claimed, lease, &pairs.iter().filter_map(|(data, _)| data.instance()).collect()).await?;
            let state = claimed.state();
            let opening = pairs.iter().map(async |(data, resource)| Ok::<_, DeploymentError>((resource, data.open(&lease.docker, self.context.home(), &state, None).await?)));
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

    async fn serve(&self, claimed: &Claimed<'_, Context<'_>>, Lease { docker, daemon, owner, .. }: &Lease, needed: &BTreeSet<&Name>) -> Result<(), DeploymentError> {
        let (Context { run, project, .. }, state) = (&self.context, claimed.state());
        let fronts = state.services.fronts(None, Overwrites::Refused, |name| needed.contains(name));
        let stored = state.services.servers_on(None).filter(|server| needed.contains(server.name) || !fronts.is_empty() && server.instance.engine() == Some(ServiceEngine::Traefik));
        let docker = claimed.claim.fenced(docker.project(&project.clone().owned_by(owner.clone()), run.parallel));
        let observed = Box::pin(docker.observe()).await?;
        let targets = stored.map(|stored| ServiceTarget { docker: &docker, stored });
        let absent = targets.filter(|target| observed.running(&target.container()).is_none()).map(|target| {
            let host = ServiceHost { gateway: daemon.gateway, session: within(Some(owner), observed.container(&target.container())), fronts: &fronts, .. };
            Ok::<_, DeploymentError>(nev![target.service(&host)?.container])
        });
        let absent = absent.collect::<Result<_, _>>()?;
        let plan = docker.plan(&Desired { containers: absent, keeps_undeclared: true, .. }, &observed)?;
        Ok(Box::pin(docker.apply(plan)).await.map(drop)?)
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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENTRY]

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
                let original = Box::pin(here.receive(&request, &owners, original.read(pairs))).await?;
                (owners, Vec::new(), original)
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
                let original = Box::pin(here.receive(&request, &owners, reading)).await?;
                (archived, unbranched, original)
            }
        };
        let published = self.state().await?.copy.ok_or_else(|| DeploymentError::unresolved("the record of the copy"))?;
        let resources = published.resources.into_iter().filter(|(owner, _)| copied.contains(owner)).collect::<BTreeMap<_, _>>();
        let held = here.owners();
        let empty = declared.into_iter().filter(|owner| !resources.contains_key(owner) && !held.contains(owner)).collect();
        Ok(Copied { copy: DataCopy { resources, ..published }, empty, omitted, unbranched, original })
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
fn native(data: &Data) -> Option<(Discriminant<Data>, &str)> { data.object().map(|(_, name)| (discriminant(data), name)) }

async fn locate(host: &Host, source: &Path) -> Result<Host, DeploymentError> {
    let folder = fs_err::tokio::canonicalize(host.root.join(source)).await?;
    let root = DefinitionSource::Project.root(&folder).await?.ok_or(EvaluationError::Missing)?;
    (root != host.root).ok_or_else(|| DeploymentError::refused(root.display(), "is this checkout itself"))?;
    Ok(Host { definition: DefinitionSource::Project, workspace: None, ..host.staged(root) })
}

// --- [BRANCHES]

impl Definition {
    pub(super) async fn bound(&self, host: &Host) -> Result<Option<Self>, DeploymentError> {
        let document = self.document();
        let state = recorded(EngineHome::User(&host.home), &checkout(&document.backend, &host.root).name).await?;
        branched(document, &state).map(|bound| self.with_document(&bound)).transpose()
    }
}

pub(super) fn branched(document: &Document, state: &Snapshot) -> Option<Document> {
    let now = Timestamp::now();
    let (current, ended): (Vec<_>, Vec<_>) = state.branched_databases().partition(|(.., expires)| expires.is_none_or(|expires| expires > now));
    ended.into_iter().for_each(|(owner, (_, environment), _)| {
        tracing::warn!(%owner, "its branch has ended, so a server of this checkout holds it. `zirbana copy {environment} --replace` starts it from another");
    });
    (!current.is_empty()).then(|| bind(document, current.into_iter().map(|(owner, database, _)| (owner, database))))
}

fn bind<'bound>(document: &Document, databases: impl IntoIterator<Item = (&'bound Address, (&'bound str, &'bound RecordedName))>) -> Document {
    let bindings = databases.into_iter().filter_map(|(owner, (url, environment))| {
        let [Segment::App(app), Segment::Database(key)] = owner.segments() else { return None };
        let owner = DataOwner::Environment(EnvironmentAddress { backend: document.backend.clone(), environment: environment.0.clone().into() });
        let endpoint = ExternalEndpoint { fields: BTreeMap::from([(Property::Url, url.to_owned().into())]), owner, schema: SchemaAuthority::Reconcile, .. };
        Some((Id::<{ Kind::App }>::from(app.clone()), [(key.clone(), Binding::Endpoint(endpoint))]))
    });
    let (mut bindings, mut bound) = (grouped::<_, _, BTreeMap<_, _>>(bindings), document.clone());
    let overrides = &mut bound.local.environment.overrides;
    overrides.iter_mut().for_each(|stated| stated.resources.extend(bindings.remove(&stated.app).unwrap_or_default()));
    overrides.extend(bindings.into_iter().map(|(app, resources)| Override { app, resources, .. }));
    bound
}

// --- [WRITERS]

impl<'claim> Claimed<'claim, Context<'claim>> {
    async fn pause(&self, lease: &'claim Lease, databases: &[(Server<'_>, &str)]) -> Result<Pause<'claim>, DeploymentError> {
        let writers = self.writers(&lease.docker).await?;
        self.record_pause(writers.clone()).await?;
        let since = Instant::now();
        if let Err(failure) = lease.perform(SessionAction::Halt(writers.clone())).await {
            return DeploymentError::cleaned(Err(failure), self.wake(&lease.docker).await);
        }
        let pause = Pause { claimed: *self, lease, writers, deliveries: Vec::new(), since };
        let holding = join_all(databases.iter().map(|(server, name)| hold_deliveries(server, name))).await;
        match holding.into_iter().collect::<Result<_, DeploymentError>>() {
            Ok(deliveries) => Ok(Pause { deliveries, ..pause }),
            Err(failure) => DeploymentError::cleaned(Err(failure), pause.end().await.map(drop)),
        }
    }
}

impl Claimed<'_, Context<'_>> {
    pub(super) async fn wake(&self, docker: &Docker) -> Result<(), DeploymentError> {
        let state = self.state();
        let Some(paused) = state.checkout.as_ref().map(|checkout| &checkout.paused).filter(|paused| !paused.is_empty()) else { return Ok(()) };
        let (woken, thawed) = join(docker.resume(&paused.containers), thaw(&self.host.home, &paused.daemons)).await;
        DeploymentError::cleaned(woken.map_err(DeploymentError::from), thawed)?;
        self.record_pause(Writers::default()).await
    }

    async fn writers(&self, docker: &Docker) -> Result<Writers, DeploymentError> {
        let containers = async {
            let (label, running) = (format!("{}={}", NAMESPACE.key(Label::Project), self.project), "running".to_owned());
            let listed = docker.containers([("label".to_owned(), vec![label]), ("status".to_owned(), vec![running])].into()).await?;
            let is_writer = |container: &ContainerSummary| matches!(Component::read(container.labels.as_ref()), Some(Component::Process { .. } | Component::Container(_)));
            Ok(listed.into_iter().filter(is_writer).filter_map(|container| container.id).collect())
        };
        let daemons = async {
            let (services, prefix) = (self.home().services(), service_prefix(&self.project));
            let scheduled = self.pending_workloads(|invocation| match &invocation.registration.executable {
                Executable::Daemon(daemon) => Some(ServiceId::new(invocation.name(), daemon.service.id.scope)),
                Executable::Container(_) => None,
            });
            let (known, scheduled) = join(services.services(&prefix), scheduled).await;
            let installed = known?.into_keys().filter(|id| UnitName::read(&self.project, &id.name) != Some(HostDuty::Workloads.into()));
            let reading = installed.chain(scheduled?).map(async |id| Ok::<_, DeploymentError>(is_running(&services, &id).await?.then_some(id)));
            join_all(reading).await.into_iter().filter_map(Result::transpose).collect()
        };
        let (containers, daemons) = join(containers, daemons).await;
        both(containers, daemons).map(|(containers, daemons)| Writers { containers, daemons })
    }

    async fn record_pause(&self, paused: Writers) -> Result<(), DeploymentError> { Ok(self.claim.update(|state| state.checkout.as_mut().map_or((), |checkout| checkout.paused = paused)).await?) }
}

impl Writers {
    pub(super) async fn halt(self, docker: &ProjectClient, home: &Path) -> Result<Halted, DeploymentError> {
        const LONGEST: Duration = Duration::from_hours(1);
        let services = EngineHome::User(home).services();
        let halted = Halted { containers: docker.pause(self.containers, Some(LONGEST)).await?, daemons: self.daemons };
        match DeploymentError::settled(halted.daemons.iter().map(async |id| Ok(services.control(id, Control::Freeze).await?))).await {
            Ok(()) => Ok(halted),
            Err(failure) => DeploymentError::cleaned(Err(failure), halted.resume(home).await),
        }
    }
}

async fn is_running(services: &ServiceManager, id: &ServiceId) -> Result<bool, ServiceError> {
    let status = services.status(id).await?;
    Ok(status.is_some_and(|status| matches!(status.process, ProcessState::Running { .. })))
}

async fn thaw(home: &Path, daemons: &BTreeSet<ServiceId>) -> Result<(), DeploymentError> {
    let services = EngineHome::User(home).services();
    let thawing = daemons.iter().map(async |id| if is_running(&services, id).await? { Ok(services.control(id, Control::Thaw).await?) } else { Ok(()) });
    DeploymentError::settled(thawing).await
}
