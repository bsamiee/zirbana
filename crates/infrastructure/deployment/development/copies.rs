use core::fmt::{self, Display};
use core::iter;
use core::mem::{self, Discriminant, discriminant};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use futures::future::{join, join_all};
use itertools::{Either, Itertools};
use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use sqlx::Transaction;
use tokio::net::UnixStream;
use tokio::sync::oneshot;
use tokio::time::Instant;
use zirbana::hosting::ServiceKind;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Kind, LOCAL};
use zirbana_docker::containers::{is_running, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{Docker, Project};
use zirbana_leases::{Client, Handle, Lease, LeaseError};
use zirbana_machine::Machine;
use zirbana_machine::facts::network::{Program, Socket};
use zirbana_postgres::Server;

use super::checkouts::{self, CheckoutError, Stack};
use super::docker::LocalEngine;
use super::environment::{self, LocalEnvironment, Reached, Scope, durable};
use super::sessions::{self, LeaseAction, LeaseRequest, SessionProcess};
use super::writers::{self, Writers, wake};
use crate::accounts::Secrets;
use crate::application::task::await_data;
use crate::continuity::data::{self, Captured, Data, Resource};
use crate::continuity::sanitized::newest;
use crate::continuity::{Database, copies};
use crate::definition::target::local_resources;
use crate::definition::{Definition, EvaluationError, Source};
use crate::errors::{both, refused};
use crate::host::ownership::checkout;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run};
use crate::machines::daemons::manager;
use crate::operator::Operator;
use crate::requests::development::{CopyData, CopyFrom};
use crate::services::ServiceTarget;
use crate::services::containers::{ServiceLifetime, specs};
use crate::services::postgres::queues::hold_deliveries;
use crate::services::traefik::Overwrites;
use crate::state::copies::{CopiedResource, CopySource, DataCopy, PublishedCopy};
use crate::state::record::{Instance, InstanceRecord};
use crate::state::{Claim, ClaimStore, Snapshot};
use crate::{DeploymentError, Exchange};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORT]

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Copied {
    pub copy: PublishedCopy,
    pub empty: BTreeSet<Address>,
    pub omitted: BTreeSet<Address>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original: Option<Original>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Original {
    #[schemars(with = "String")]
    pub first: Timestamp,
    #[schemars(with = "String")]
    pub last: Timestamp,
    #[schemars(with = "String")]
    pub waited: SignedDuration,
    pub connected: BTreeSet<Connection>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, schemars::JsonSchema)]
#[display("{} (process {}) uses {instance} of the original", program.name, program.pid)]
pub struct Connection {
    pub program: Program,
    pub instance: Name,
}

impl Display for Copied {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { copy: PublishedCopy { resources, schedules, expires }, empty, omitted, original } = self;
        resources.iter().try_for_each(|(owner, CopiedResource { source, captured, cleared })| {
            writeln!(out, "{owner} from {source}, as it was at {captured}")?;
            cleared.iter().try_for_each(|cleared| write!(out, "{cleared}"))
        })?;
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
    run: &'run Run,
    definition: &'run Definition,
    host: &'run Host,
    project: Project,
    state: Snapshot,
    data: BTreeMap<Address, Resource>,
    kept: BTreeSet<Address>,
}

impl<'run> Side<'run> {
    async fn open(run: &'run Run, definition: &'run Definition, host: &'run Host) -> Result<Self, DeploymentError> {
        let document = definition.document();
        let state = run.bounded(async || Ok::<_, DeploymentError>(ClaimStore::local(document, host).read(&literal!(Name, LOCAL)).await?)).await?;
        let declared = local_resources(document, &state.native())?;
        let data = data::resources(document, &declared.instances, declared.volumes.iter().map(|volume| Address::from(&volume.id)));
        let services = state.services.instances.values().filter(|instance| instance.keeps_data()).flat_map(Instance::owners);
        let volumes = state.volumes.0.keys().map(|point| &point.replica.owner).filter(|owner| data.contains_key(*owner));
        let kept = services.chain(volumes).filter(|owner| !state.awaited().contains(*owner)).cloned().collect();
        Ok(Self { run, definition, host, project: checkout(&document.backend, &host.root), state, data, kept })
    }

    fn select(&mut self, chosen: &BTreeSet<Address>) -> Result<(BTreeMap<Address, Resource>, BTreeSet<Address>), DeploymentError> {
        let unknown = chosen.iter().filter(|address| !self.data.contains_key(*address));
        DeploymentError::all(unknown.map(|address| refused(address, "is no database, key-value store, bucket or volume that this checkout declares and stores itself")))?;
        let is_selected = |owner: &Address| if chosen.is_empty() { owner.kind() != Kind::Volume } else { chosen.contains(owner) };
        let (selected, others) = mem::take(&mut self.data).into_iter().partition::<BTreeMap<_, _>, _>(|(owner, _)| is_selected(owner));
        Ok((selected, others.into_keys().filter(|_| chosen.is_empty()).collect()))
    }

    fn admit(&self, copied: &BTreeSet<Address>, request: &CopyData) -> Result<(), CheckoutError> {
        let (replaced, others): (BTreeSet<_>, BTreeSet<_>) = self.kept.iter().cloned().partition(|owner| copied.contains(owner));
        let root = || self.host.root.clone();
        (request.replace || replaced.is_empty()).ok_or_else(|| CheckoutError::Occupied { root: root(), resources: replaced })?;
        let is_copy = self.state.copy.as_ref().and_then(DataCopy::published).is_some();
        (request.expire.is_none() || is_copy || others.is_empty()).ok_or_else(|| CheckoutError::Mixed { root: root(), resources: others })
    }

    async fn require_idle(&self) -> Result<(), DeploymentError> {
        let Self { run, host, project, .. } = self;
        let members = run.bounded(async || sessions::members(EngineHome::User(&host.home), &project.name).await).await?;
        Ok(members.is_none_or(|members| members == 0).ok_or_else(|| CheckoutError::InUse { root: host.root.clone() })?)
    }

    async fn start(&self, owners: &BTreeSet<Address>) -> Result<environment::Lease, DeploymentError> {
        let Self { run, definition, host, .. } = self;
        let (stack, scope) = (Stack::checkout(definition.document(), host), Scope::Data(owners.clone()));
        let environment = run.bounded(async || LocalEnvironment::open(definition, host, stack, scope, Some(Secrets::default()), run.parallel).await).await?;
        let mut attempt = Box::pin(environment.start(run, None)).await?;
        let lease = attempt.lease.take().ok_or(DeploymentError::Unresolved("a local Docker engine"));
        attempt.finish(lease).await
    }

    async fn receive(
        &self,
        request: &CopyData,
        owners: &BTreeSet<Address>,
        read: impl Future<Output = Result<(Vec<(Resource, CopySource, Captured)>, Option<Original>), DeploymentError>>,
    ) -> Result<(PublishedCopy, Option<Original>), DeploymentError> {
        let Self { run, definition, host, project, kept, .. } = self;
        let document = definition.document();
        self.require_idle().await?;
        checkouts::register(host, project).await?;
        claimed(run, host, project, "copy", async |claim| await_data(document, claim, owners - kept).await).await?;
        let (servers, taken) = tokio::join!(Box::pin(self.start(owners)), Box::pin(read));
        let (servers, (copies, original)) = both(servers, taken)?;
        let recorded = |(resource, source, held): (Resource, CopySource, Captured)| ((resource.owner.clone(), CopiedResource { source, captured: held.at, cleared: None }), (resource, held));
        let (resources, copies): (BTreeMap<_, _>, Vec<_>) = copies.into_iter().map(recorded).unzip();
        let expires = request.expire.map(|within| Timestamp::now().checked_add(core::time::Duration::from(within)).unwrap_or(Timestamp::MAX));
        let published = PublishedCopy { resources, schedules: request.schedules.then(Timestamp::now), expires };
        let pausing = run.bounded(async || Pausing::open(host, &servers.reached).await).await?;
        let command = format_args!("copy {}", request.source);
        let loading = claimed(run, host, project, command, async |claim| {
            let pause = pausing.halt(claim, project, iter::empty()).await?;
            let loaded = Box::pin(copies::load(run, &Operator::connecting(run, document, None, host), claim, copies, published)).await;
            let loaded = DeploymentError::cleaned(loaded, pause.end().await.map(drop))?;
            let state = claim.state();
            let (schedules, expires) = state.copy.as_ref().and_then(DataCopy::published).map_or((loaded.schedules, loaded.expires), |copy| (copy.schedules, copy.expires));
            Ok(PublishedCopy { schedules, expires, ..loaded })
        });
        Ok((Box::pin(loading).await?, original))
    }
}

// --- [ORIGINAL]

struct Recorded<'run> {
    run: &'run Run,
    host: Host,
    project: Project,
    state: Snapshot,
    data: BTreeMap<Address, Data>,
}

impl<'run> Recorded<'run> {
    async fn open(run: &'run Run, host: Host, backend: &Name) -> Result<Self, DeploymentError> {
        let project = checkout(backend, &host.root);
        let state = run.bounded(async || checkouts::recorded(EngineHome::User(&host.home), &project.name).await).await?;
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
        let managed = state.services.instances.values().filter_map(|held| held.volume.as_ref()).collect::<BTreeSet<_>>();
        let volumes = state.volumes.0.iter().filter(|(point, held)| point.replica.owner.kind() == Kind::Volume && !managed.contains(&held.volume)).map(|(point, _)| &point.replica.owner);
        let data = stored.chain(volumes.map(|owner| (owner, Data::Volume(owner.clone())))).filter(|(owner, _)| !state.awaited().contains(*owner));
        let data = data.map(|(owner, data)| (owner.clone(), data)).collect();
        Ok(Self { run, host, project, state, data })
    }

    fn paired(&self, here: &Document, selected: BTreeMap<Address, Resource>) -> Result<Vec<(Data, Resource)>, CheckoutError> {
        let renames = here.renames(None);
        let mut held = self.data.iter().map(|(owner, data)| (renames.current(owner), data.clone())).collect::<BTreeMap<_, _>>();
        let (mut pairs, others): (Vec<_>, Vec<_>) = selected.into_iter().partition_map(|(owner, resource)| match held.remove(&owner) {
            Some(data) => Either::Left((data, resource)),
            None => Either::Right(resource),
        });
        pairs.extend(others.into_iter().filter_map(|resource| {
            let (_, data) = held.extract_if(.., |_, data| native(data).is_some_and(|name| native(&resource.data) == Some(name))).next()?;
            Some((data, resource))
        }));
        (!pairs.is_empty()).ok_or_else(|| CheckoutError::Empty { root: self.host.root.clone() })?;
        Ok(pairs)
    }

    async fn serve(&self, claim: &Claim, Reached { docker, daemon, owner }: &Reached, needed: &BTreeSet<&Name>) -> Result<(), DeploymentError> {
        let (Self { run, project, .. }, state) = (self, claim.state());
        let owner = owner.as_ref().ok_or(DeploymentError::Unresolved("owner of the original's session"))?;
        let is_proxied = state.services.proxied().any(|name| needed.contains(name));
        let is_needed = |name: &Name, held: &Instance| needed.contains(name) || is_proxied && held.ownership.as_ref().is_some_and(|held| held.category == ServiceKind::ReverseProxy);
        let stored = state.services.instances.iter().filter(|(name, held)| is_needed(name, held)).map(|(name, instance)| InstanceRecord { name, instance });
        let docker = claim.fenced(docker.clone());
        let observed = Observation { retain_others: true, ..Box::pin(docker.observe_project(project, run.parallel)).await? };
        let running = observed.containers.iter().filter(|held| is_running(held)).filter_map(name_of).collect::<BTreeSet<_>>();
        let targets = stored.map(|stored| ServiceTarget { docker: &docker, project, stored, bound: run.parallel });
        let durable = durable(&observed).map(str::to_owned).collect();
        let lifetime = ServiceLifetime::Session { owner, durable: &durable };
        let absent = targets.filter(|target| !running.contains(target.container().as_str())).map(|target| target.service(lifetime, Overwrites::Refused)).collect::<Result<Vec<_>, _>>()?;
        let servers = specs(project, absent, &[], daemon.gateway, lifetime)?;
        let project = project.clone().owned_by(owner.clone());
        let plan = Plan::new(&project, &[], &servers, &observed)?;
        Ok(Box::pin(docker.apply_plan(&project, plan, run.parallel)).await.map(drop)?)
    }

    async fn lease(&self) -> Result<(Client<UnixStream>, Reached, Pausing), DeploymentError> {
        let Self { run, host, project, state, .. } = self;
        let recorded = state.checkout.as_ref().ok_or_else(|| CheckoutError::Empty { root: host.root.clone() })?;
        let (docker, daemon) = LocalEngine::find(EngineHome::User(&host.home))?.start(run, None).await?;
        recorded.require(daemon.info.id.as_deref())?;
        let process = SessionProcess::observed(&host.home, &host.engine, &docker, &daemon)?;
        let (session, owner) = (process.hold(&project.name).await?, Some(process.owner(&project.name)));
        let reached = Reached { docker, daemon, owner };
        let pausing = Pausing::open(host, &reached).await?;
        Ok((session, reached, pausing))
    }

    async fn read(&self, pairs: Vec<(Data, Resource)>) -> Result<(Vec<(Resource, CopySource, Captured)>, Option<Original>), DeploymentError> {
        let Self { run, host, project, .. } = self;
        let (_session, reached, pausing) = run.bounded(async || Box::pin(self.lease()).await).await?;
        let reading = claimed(run, host, project, "copy its data to another checkout", async |claim| {
            wake(&reached.docker, &host.home, claim).await?;
            self.serve(claim, &reached, &pairs.iter().filter_map(|(data, _)| instance(data)).collect()).await?;
            let state = claim.state();
            let opening = pairs.iter().map(async |(data, resource)| Ok::<_, DeploymentError>((resource, data.open(&reached.docker, project, &state, run.parallel).await?)));
            let opened = join_all(opening).await.into_iter().collect::<Result<Vec<_>, _>>()?;
            let (takes, taken): (Vec<_>, Vec<_>) = opened.iter().map(|_| oneshot::channel::<()>()).unzip();
            let databases = pairs.iter().filter_map(|(data, _)| if let Data::Database(database) = data { Some(database) } else { None }).map(|database| {
                let server = ServiceTarget { docker: &reached.docker, project, stored: state.services.stored(&database.instance)?, bound: run.parallel }.postgres()?;
                Ok::<_, DeploymentError>((server, database.name.as_str()))
            });
            let pause = pausing.halt(claim, project, databases).await?;
            let writers = pause.writers.clone();
            let capturing = iter::zip(&opened, takes).map(async |((resource, opened), take)| opened.capture(|name: &[u8]| resource.omits(name), |_| take.send(()).unwrap_or_default()).await);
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
        let servers = state.services.ports().into_iter().map(|((instance, _), port)| (port.get(), instance)).collect::<BTreeMap<_, _>>();
        let engine = self.host.engine.path.file_name().and_then(OsStr::to_str);
        let services = manager(Machine::Local, &self.host.home);
        let (sockets, frozen) = join(Socket::observe(&Machine::Local), join_all(writers.daemons.iter().map(|daemon| services.processes(daemon)))).await;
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

const fn instance(data: &Data) -> Option<&Name> {
    match data {
        Data::Database(Database { instance, .. }) | Data::Bucket { instance, .. } | Data::Keys { instance, .. } => Some(instance),
        Data::Volume(_) => None,
    }
}

// --- [PAUSE]

struct Pausing {
    docker: Docker,
    home: PathBuf,
    client: Client<UnixStream>,
    handle: Handle,
}

impl Pausing {
    async fn open(host: &Host, Reached { docker, daemon, .. }: &Reached) -> Result<Self, DeploymentError> {
        let mut client = SessionProcess::observed(&host.home, &host.engine, docker, daemon)?.client().await?;
        let Lease { handle, values: () } = client.acquire(&LeaseRequest::Pause).await.map_err(failed)?;
        Ok(Self { docker: docker.clone(), home: host.home.clone(), client, handle })
    }

    async fn halt<'claim, 'server>(
        mut self,
        claim: &'claim Claim,
        project: &Project,
        databases: impl Iterator<Item = Result<(Server<'server>, &'server str), DeploymentError>>,
    ) -> Result<Pause<'claim>, DeploymentError> {
        let databases = databases.collect::<Result<Vec<_>, _>>()?;
        let writers = Writers::running(&self.docker, project, &self.home).await?;
        writers::record(claim, writers.clone()).await?;
        let since = Instant::now();
        if let Err(failure) = self.client.perform(self.handle, &LeaseAction::Halt(writers.clone())).await {
            return DeploymentError::cleaned(Err(failed(failure)), wake(&self.docker, &self.home, claim).await);
        }
        let pause = Pause { claim, client: self.client, handle: self.handle, writers, deliveries: Vec::new(), since };
        let held = join_all(databases.iter().map(|(server, name)| hold_deliveries(server, name))).await.into_iter().collect::<Result<_, DeploymentError>>();
        match held {
            Ok(deliveries) => Ok(Pause { deliveries, ..pause }),
            Err(failure) => DeploymentError::cleaned(Err(failure), pause.end().await.map(drop)),
        }
    }
}

struct Pause<'claim> {
    claim: &'claim Claim,
    client: Client<UnixStream>,
    handle: Handle,
    writers: Writers,
    deliveries: Vec<Transaction<'static, sqlx::Postgres>>,
    since: Instant,
}

impl Pause<'_> {
    async fn end(self) -> Result<SignedDuration, DeploymentError> {
        let Self { claim, mut client, handle, deliveries, since, .. } = self;
        drop(join_all(deliveries.into_iter().map(Transaction::rollback)).await);
        client.release(handle).await.map_err(failed)?;
        let waited = since.elapsed().as_millis().try_into().map_or(SignedDuration::MAX, SignedDuration::from_millis);
        writers::record(claim, Writers::default()).await.map(|()| waited)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COPY]

pub(crate) async fn copy(run: &Run, definition: &Definition, host: &Host, request: CopyData) -> Result<Copied, DeploymentError> {
    let document = definition.document();
    let mut here = Side::open(run, definition, host).await?;
    let (selected, omitted) = here.select(&request.resource.iter().cloned().collect())?;
    let declared = selected.keys().cloned().collect::<BTreeSet<_>>();
    let (copy, original) = match &request.source {
        CopyFrom::Checkout(folder) => {
            let original = Recorded::open(run, locate(host, folder).await?, &document.backend).await?;
            let pairs = original.paired(document, selected)?;
            let owners = pairs.iter().map(|(_, resource)| resource.owner.clone()).collect();
            here.admit(&owners, &request)?;
            Box::pin(here.receive(&request, &owners, original.read(pairs))).await?
        }
        CopyFrom::Environment(name) => {
            let mut selected = selected;
            let archives = Box::pin(newest(run, document, name, host, &declared)).await?;
            let copies = archives.into_iter().filter_map(|(owner, archive, held)| Some((selected.remove(&owner)?, CopySource::Environment { name: name.clone(), archive }, held))).collect::<Vec<_>>();
            let owners = copies.iter().map(|(resource, ..)| resource.owner.clone()).collect();
            here.admit(&owners, &request)?;
            Box::pin(here.receive(&request, &owners, async { Ok((copies, None)) })).await?
        }
    };
    let empty = declared.into_iter().filter(|owner| !copy.resources.contains_key(owner) && !here.kept.contains(owner)).collect();
    Ok(Copied { copy, empty, omitted, original })
}

async fn locate(host: &Host, source: &Path) -> Result<Host, DeploymentError> {
    let folder = fs_err::tokio::canonicalize(host.root.join(source)).await?;
    let root = Source::Project.root(&folder).await?.ok_or(EvaluationError::Missing)?;
    (root != host.root).ok_or_else(|| DeploymentError::Destination { name: root.display().to_string(), reason: "is this checkout itself".to_owned() })?;
    Ok(Host { root, definition: Source::Project, secret_root: None, sql: None, ..host.clone() })
}

async fn claimed<T>(run: &Run, host: &Host, project: &Project, command: impl Display, work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let entering = async || {
        let entered = checkouts::reclaimed(EngineHome::User(&host.home), &project.name, &host.claimant(command)).await?;
        Ok::<_, DeploymentError>(entered.ok_or_else(|| CheckoutError::Empty { root: host.root.clone() })?)
    };
    let (_holding, claim) = run.bounded(entering).await?;
    let worked = run.bounded(async || work(&claim).await).await;
    claim.finish(worked).await
}

const fn failed(source: LeaseError) -> DeploymentError { DeploymentError::Session { exchange: Exchange::Hold, source } }

// --- [RECORDS]

pub(super) async fn settle(run: &Run, LocalEnvironment { document, host, scope, .. }: &LocalEnvironment<'_>, claim: &Claim) -> Result<(), DeploymentError> {
    copies::settle(run, &Operator::connecting(run, document, None, host), claim).await?;
    let is_abandoned = matches!(scope, Scope::Session(_)) && !claim.state().awaited().is_empty();
    if is_abandoned { await_data(document, claim, BTreeSet::new()).await } else { Ok(()) }
}

pub(super) fn announce(recorded: &Snapshot) {
    let expires = recorded.copy.as_ref().and_then(DataCopy::published).and_then(|copy| copy.expires);
    expires.into_iter().for_each(|expires| tracing::info!(%expires, "this checkout holds a copy, and all of its data is removed then"));
}

pub(crate) async fn start_schedules(run: &Run, document: &Document, host: &Host) -> Result<(), DeploymentError> {
    let (home, project) = (EngineHome::User(&host.home), checkout(&document.backend, &host.root));
    let Some((_holding, claim)) = run.bounded(async || checkouts::reclaimed(home, &project.name, &host.claimant("up --schedules")).await).await? else { return Ok(()) };
    let started = claim.update(|state| copies::start_schedules(state, Timestamp::now())).await;
    claim.finish(started).await
}
