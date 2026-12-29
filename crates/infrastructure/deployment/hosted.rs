use core::future::ready;
use core::net::{IpAddr, Ipv4Addr};
use core::{iter, mem, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{sync::Arc, sync::nonpoison::Mutex};

use backon::{ConstantBuilder, Retryable};
use futures::future::{OptionFuture, join_all};
use futures::{FutureExt, TryStreamExt};
use ipnet::IpNet;
use itertools::{Either, Itertools};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::postgres::PgSslMode;
use tokio::net::{TcpStream, lookup_host};
use tokio::sync::oneshot;
use tokio::time::timeout;
use url::Host;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site};
use zirbana::hosting::{self, HostedService, ResourceKind, ServiceKind};
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::{machine, names::Name};
use zirbana_accounts::{Declaration, Lookup, Observation, Provider, ProviderError, Recorded, Records, Resource, Standing, Supplier, Survey, http};
use zirbana_managed_databases::pools::{self, Pool};
use zirbana_managed_databases::servers::{self, Capacity, Connection, Endpoint, Engine, Login, Server, Source};
use zirbana_placement::catalog::Generated;
use zirbana_placement::connection::{HostedEndpoint, NamedPool, PostgresPool, Tls};
use zirbana_placement::placement::Placement;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Hosting, Instance, InstancePlacement, ServicePlacement, Share, ShareKind};
use zirbana_postgres::installation::{ADMINISTRATOR, IDLE_IN_TRANSACTION};
use zirbana_postgres::{Endpoints, connection};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::graph::{Action, DataEffect, Interruption};
use zirbana_provisioning::record::Record;

use crate::accounts::providers::{Cloud, Place};
use crate::application::task::intend_seeds;
use crate::changes::{ObservedState, ResourceObservation, acquisition_action};
use crate::host::Run;
use crate::record::{CredentialKind, CredentialRequest, InstanceRecord, draw_credentials, draw_secrets};
use crate::release::Running;
use crate::services::postgres::{self, DatabaseRequest, Reconciled};
use crate::services::unserved;
use crate::state::{Claim, Snapshot, object};
use crate::storage::refused;
use crate::suppliers::{Identities, Suppliers, obtain, unsupported_by};
use crate::worker::Transfers;
use crate::{DeploymentError, accounts::Accounts};
use crate::{machines::connections::Connections, operator::Operator, plan::Planner};

// --- [VALUES] --------------------------------------------------------------------------

const ADMITTED: &str = "admitted";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLANNING]

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Configuration {
    instance: Name,
    resource: String,
    pub provider: HostedService,
    major: NonZero<u16>,
    pub machines: BTreeSet<Id<{ Kind::Machine }>>,
    pub origin: Origin,
}

impl Configuration {
    pub(crate) const fn name(&self) -> &Name { &self.instance }

    pub(crate) fn collector<'env>(&self, environment: &'env Environment) -> Option<&'env Id<{ Kind::Machine }>> {
        let candidates = || crate::monitoring::machines(environment);
        candidates().filter(|machine| self.machines.contains(*machine)).min().or_else(|| candidates().next())
    }

    fn is_sized(&self, server: &Observation<Server>) -> bool { server.observed.capacity.as_ref().is_some_and(|held| held.satisfies(&capacity(&self.provider))) }

    pub(crate) fn is_at(&self, place: &HostedService) -> bool { Place::of_service(&self.provider) == Place::of_service(place) }

    pub(crate) const fn is_generated(&self) -> bool { matches!(self.provider, HostedService::AzurePostgres(_) | HostedService::GoogleCloudSql(_)) }

    async fn account(&self, accounts: &Accounts) -> Result<Arc<dyn Cloud>, DeploymentError> { Ok(accounts.database_account(&self.resource, &self.provider).await?) }

    fn running(&self, address: &Address, found: &Observation<Server>) -> Result<(), DeploymentError> {
        let runs = found.observed.runs(Engine::Postgres, None) && found.observed.major() == Some(self.major);
        runs.then_some(()).ok_or_else(|| refused(address, format!("does not run PostgreSQL {}. Declare the major it runs, or upgrade it at its provider", self.major)))
    }

    fn ranges(&self) -> impl Iterator<Item = &IpNet> {
        self.provider.terms().admits.into_iter().flatten().filter_map(|admit| match admit {
            hosting::Admission::Range(range) => Some(range),
            hosting::Admission::Runner => None,
        })
    }

    async fn admission(&self, accounts: &Accounts, named: &Environment, identities: Identities<'_>) -> Result<Option<Admission>, DeploymentError> {
        match (&self.origin, &self.provider) {
            (Origin::Existing(_), _) => Ok(None),
            (Origin::Create | Origin::Adopt(_), HostedService::AwsRds(server)) => {
                let sources = server.security_groups.iter().map(|group| Source::SecurityGroup(group.to_string())).collect::<BTreeSet<_>>();
                Ok((!sources.is_empty()).then_some(Admission { sources, awaited: BTreeSet::new() }))
            }
            (Origin::Create | Origin::Adopt(_), _) if self.ranges().any(|range| Source::Network(*range) == Source::EVERYONE) =>
                Ok(Some(Admission { sources: [Source::EVERYONE].into(), awaited: BTreeSet::new() })),
            (Origin::Create | Origin::Adopt(_), provider) => {
                let machines = named.machines.iter().filter(|machine| self.machines.contains(&machine.id));
                let reading = machines.map(async |machine| self.sources(accounts, machine, identities).await.map(|sources| sources.ok_or_else(|| machine.id.clone())));
                let (answers, failures): (Vec<_>, Vec<_>) = join_all(reading).await.into_iter().partition_result();
                DeploymentError::all(failures)?;
                let (sources, awaited): (Vec<_>, BTreeSet<_>) = answers.into_iter().partition_result();
                let is_open = matches!(provider, HostedService::DigitaloceanPostgres(_)) && self.ranges().next().is_none() && sources.iter().all(Vec::is_empty) && awaited.is_empty();
                let has_runner = provider.terms().admits.is_some_and(|admits| admits.contains(&hosting::Admission::Runner));
                let own = OptionFuture::from((is_open || has_runner).then(own_address)).await.transpose()?;
                let sources = self.ranges().copied().chain(own).map(Source::Network).chain(sources.into_iter().flatten()).collect();
                Ok(Some(Admission { sources, awaited }))
            }
        }
    }

    async fn sources(&self, accounts: &Accounts, machine: &machine::Machine, identities: Identities<'_>) -> Result<Option<Vec<Source>>, DeploymentError> {
        let unnamed =
            |reason: &str| refused(&Address::from(&machine.id), format!("{reason}, by which `{}` could admit it. State the address it connects from in `admits` of the server", self.instance));
        let reachable = |addresses: Vec<IpAddr>| {
            let public = addresses.iter().map(IpAddr::to_canonical).filter(|address| address.is_ipv4() && address.is_global()).map(|address| Source::Network(address.into())).collect::<Vec<_>>();
            (!public.is_empty() || self.ranges().next().is_some()).then_some(Some(public)).ok_or_else(|| unnamed("has no public IPv4 address"))
        };
        match (&machine.capacity, identities.held(&(&machine.id).into())?, &self.provider) {
            (machine::Capacity::Digitalocean(droplet), held, HostedService::DigitaloceanPostgres(server)) if droplet.credential == server.credential =>
                Ok(held.map(|held| vec![Source::Machine(held.identity.id)])),
            (machine::Capacity::Ssh(server), ..) => {
                let found = lookup_host((server.host.to_string(), 0)).await.map_err(|error| unnamed(&format!("has a host name that leads to no address ({error})")))?;
                reachable(found.map(|found| found.ip()).collect())
            }
            (.., None, _) => Ok(None),
            (capacity, Some(held), _) => reachable(accounts.compute(capacity, Some(&held.identity.id)).await?.machines().require(&held).await?.observed.public),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(crate) struct Admission {
    sources: BTreeSet<Source>,
    awaited: BTreeSet<Id<{ Kind::Machine }>>,
}

impl Admission {
    fn is_reached(&self, server: &Observation<Server>) -> bool { self.awaited.is_empty() && server.observed.sources.as_ref() == Some(&self.sources) }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(crate) struct Change {
    pub(crate) configuration: Configuration,
    pub(crate) held: Option<Recorded>,
    pub(crate) observed: Option<Observation<Server>>,
    admission: Option<Admission>,
    pub(crate) action: Action,
}

impl Change {
    pub(crate) fn address(&self) -> Address { Address::from(Segment::Instance(self.configuration.instance.clone())).child(Segment::Runtime) }

    pub(crate) fn drift(&self, state: &Snapshot) -> Result<Vec<crate::drift::Field>, DeploymentError> {
        use crate::drift::{Field, Reading};

        let address = &self.address();
        let recorded = state.record(address).and_then(|record| record.standing.as_ref());
        let recorded = recorded.map(|request| serde_path_to_error::deserialize::<_, Configuration>(&request.work)).transpose()?;
        let server = self.observed.as_ref().map(|seen| &seen.observed);
        let size = |capacity: Option<&Capacity>| capacity.filter(|capacity| !capacity.size.is_empty()).map_or(Reading::Unknown, |capacity| json!(capacity.size.to_ascii_lowercase()).into());
        let [desired, before] = [Some(&self.configuration), recorded.as_ref()].map(|configuration| configuration.map(|configuration| capacity(&configuration.provider)));
        let major = server.and_then(Server::major);
        let held = recorded.as_ref();
        let reading = |value: Option<serde_json::Value>| value.map_or(Reading::Unknown, Reading::from);
        let postgres = json!(Engine::Postgres);
        let sources = self.admission.as_ref().filter(|admission| admission.awaited.is_empty()).map(|admission| json!(admission.sources));
        let admitted = state.output(address, ADMITTED)?;
        Ok([
            Field::compared("resource", [json!(true).into(), reading(self.held.as_ref().map(|_| json!(true))), self.observed.as_ref().map(|_| json!(true)).into()]),
            Field::compared("engine", [postgres.clone().into(), reading(held.map(|_| postgres)), reading(server.map(|server| json!(server.engine)))]),
            Field::compared("major", [json!(self.configuration.major).into(), reading(held.map(|held| json!(held.major))), reading(major.map(|value| json!(value)))]),
            Field::compared("capacity.size", [size(desired.as_ref()), size(before.as_ref()), size(server.and_then(|server| server.capacity.as_ref()))]),
            Field::compared("admits", [reading(sources), reading(admitted), reading(server.and_then(|server| server.sources.as_ref()).map(|live| json!(live)))]),
            Field::compared("ready", [json!(true).into(), reading(held.map(|_| json!(true))), reading(self.observed.as_ref().map(|found| json!(found.ready)))]),
            Field::compared("identity", [Reading::Unknown, reading(self.held.as_ref().map(|record| json!(record.identity))), reading(self.observed.as_ref().map(|seen| json!(seen.identity)))]),
        ]
        .into_iter()
        .flatten()
        .collect())
    }

    pub(crate) async fn observe(Planner { operator, named, .. }: &Planner<'_>, placement: &Placement, instance: &Instance<InstancePlacement>, state: &Snapshot) -> Result<Self, DeploymentError> {
        let (name, address, backend) = (instance.name(), instance.address().child(Segment::Runtime), &operator.document.backend);
        let refuse = |reason: &str| unsupported_by(name, reason);
        let (provider, origin) = (managed(instance).ok_or_else(|| refuse("names no managed PostgreSQL"))?, origin(named, instance));
        let resource = format!("db-{}", hex::encode(&Sha256::digest(format!("{backend}/{}/{name}", named.id.name()).as_bytes()).0[..12]));
        let major = instance.placed.major.ok_or_else(|| refuse("no supported PostgreSQL major was resolved"))?;
        configuration(state, &address)?.is_none_or(|prior| prior.is_at(provider)).ok_or_else(|| refuse("moving a managed database to another supplier or region requires a data transfer"))?;
        let is_admitting = provider.terms().admits.is_some() && !matches!(origin, Origin::Existing(_));
        let machines = is_admitting.then(|| served(placement, instance, named, state)).transpose()?.unwrap_or_default();
        let configuration = Configuration { instance: name.clone(), resource, provider: provider.clone(), major, machines, origin: origin.clone() };
        let is_unknown = configuration.is_generated() && origin.id().is_some() && state.services.instances.get(name).is_none_or(|held| !held.secrets.contains_key(&Generated::Password));
        (!is_unknown).ok_or_else(|| refuse("its supplier tells nobody the password of its administrator, so the engine signs in to servers it ordered alone. Leave out `existing` or `adopt`"))?;
        let account = configuration.account(&operator.accounts).await?;
        let servers: &dyn Supplier<Server> = &*account;
        let is_sent = state.record(&address).and_then(Record::open).is_some_and(|request| request.receipt.is_some());
        let held = state.acquired(&address, origin, Some(servers.provider()))?;
        let observed = match (&held, origin.id()) {
            (Some(held), _) => servers.recorded(held).await?,
            (None, _) if is_sent => None,
            (None, Some(id)) => Some(found(servers, &address, id).await?),
            (None, None) => {
                let is_taken = servers.discover().try_any(|server| ready(server.name.as_ref() == Some(&configuration.resource))).await?;
                (!is_taken).ok_or_else(|| refused(&address, "already exists without a recorded owner"))?;
                let extension = instance.shares.iter().find_map(|share| {
                    let ShareKind::Database { extensions, .. } = &share.kind else { return None };
                    Some((&share.owner, extensions.first()?))
                });
                let unknown = extension.map(|(owner, extension)| format!("the offer of {} does not establish whether PostgreSQL {major} supplies `{extension}` for {owner}", servers.provider()));
                unknown.map_or(Ok(()), |unknown| Err(refuse(&format!("{unknown}. Use a server with a known extension catalog before ordering"))))?;
                None
            }
        };
        let admission = match (&held, &observed) {
            (Some(_), None) => None,
            _ => configuration.admission(&operator.accounts, named, state.into()).await?,
        };
        let action = match (&observed, origin) {
            (Some(_), _) if is_sent => Action::Update,
            (Some(server), _) if held.is_some() && configuration.is_sized(server) && admission.as_ref().is_none_or(|admission| admission.is_reached(server)) => Action::Keep,
            (Some(_), _) if held.is_some() => Action::Update,
            _ => acquisition_action(origin),
        };
        Ok(Self { configuration, held, observed, admission, action })
    }

    pub(crate) fn supported(&self, state: &Snapshot) -> Result<(), DeploymentError> {
        let (configuration, address) = (&self.configuration, self.address());
        let Some(server) = &self.observed else {
            return self.held.as_ref().map_or(Ok(()), |held| Err(refused(&address, format!("{} is gone at its supplier", held.identity.id))));
        };
        configuration.running(&address, server)?;
        match &configuration.origin {
            _ if state.record(&address).and_then(Record::open).is_some_and(|request| request.receipt.is_some()) => Ok(()),
            _ if !server.ready => Err(refused(&address, "is not ready for a change")),
            Origin::Existing(_) if !configuration.is_sized(server) =>
                Err(refused(&address, format!("does not have the declared size {}, and `existing` never changes it. `adopt` takes it over", capacity(&configuration.provider)))),
            Origin::Existing(_) if !configuration.ranges().all(|range| server.observed.admits(range)) =>
                Err(refused(&address, "shuts out a range in its `admits`, and `existing` never changes that. Admit it at the supplier, or take the server over with `adopt`")),
            _ => Ok(()),
        }
    }

    pub(crate) fn shown(&self) -> (Option<ResourceObservation>, impl Iterator<Item = String>) {
        let Self { configuration, held, observed, admission, .. } = self;
        let former = observed.as_ref().and_then(|server| server.observed.sources.as_ref());
        let changed = admission.as_ref().filter(|admission| observed.as_ref().is_none_or(|server| !admission.is_reached(server)));
        let live = changed.and_then(|wanted| match (observed, held) {
            (None, _) => Some(ResourceObservation::absent(serde_json::Value::Null)),
            (Some(_), None) => None,
            (Some(server), Some(_)) => Some(ResourceObservation {
                status: ObservedState::Differs(["admits".to_owned()].into()),
                effects: if configuration.is_sized(server) { (Interruption::None, DataEffect::None) } else { (Interruption::Connections, DataEffect::Retained) },
                shown: json!({ (<&str>::from(servers::Change::Admit(&wanted.sources))): former }),
                ..
            }),
        });
        let notice = changed.map(|Admission { sources, awaited }| {
            let pending = awaited.iter().map(|machine| format!("{machine} once it has an address"));
            let accepts = sources.iter().map(ToString::to_string).chain(pending).pad_using(1, |_| "nobody".to_owned()).format(", ");
            let removed = former.filter(|former| !former.is_subset(sources)).map(|former| former.difference(sources).format(", "));
            match (removed, held) {
                (None, _) => format!("accepts {accepts}"),
                (Some(removed), None) => format!("accepts {accepts} once `adopt` takes it over and removes the rules for {removed}. State in `admits` what still connects"),
                (Some(removed), Some(_)) => format!("accepts {accepts} and removes the rules for {removed}"),
            }
        });
        let is_open = admission.as_ref().map(|admission| &admission.sources).or(former).is_some_and(|sources| sources.contains(&Source::EVERYONE));
        (live, iter::chain(notice, is_open.then(|| "accepts connections from every address, with its password and TLS as the only protection".to_owned())))
    }
}

// --- [ACCESS]

#[derive(derive_more::From)]
pub(crate) enum Deadline<'run, 'step> {
    Command(Option<&'run Run>),
    Provisioning(&'run Step<'step, Address, DeploymentError>),
}

impl Deadline<'_, '_> {
    fn remaining(&self) -> Result<(), DeploymentError> {
        match self {
            Self::Command(Some(run)) => run.interrupted().now_or_never().map_or(Ok(()), |cancel| Err(run.ended(cancel))),
            Self::Command(None) => Ok(()),
            Self::Provisioning(step) => step.remaining().map(drop).map_err(DeploymentError::from),
        }
    }

    async fn bounded<T>(&self, work: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        match self {
            Self::Command(Some(run)) => run.bounded(work).await,
            Self::Command(None) => work().await,
            Self::Provisioning(step) => step.bounded(work()).await?,
        }
    }
}

pub(crate) struct Shared {
    pub(crate) endpoint: HostedEndpoint,
    pub(crate) databases: Vec<(Address, Result<(), DeploymentError>)>,
    pub(crate) reconciled: Reconciled,
}

pub(crate) struct Opened {
    pub configuration: Configuration,
    pub account: Arc<dyn Cloud>,
    pub held: Recorded,
    pub server: Observation<Server>,
}

impl Opened {
    pub(crate) async fn of(accounts: &Accounts, state: &Snapshot, address: &Address, held: Option<Recorded>) -> Result<Option<Self>, DeploymentError> {
        let Some((configuration, held)) = configuration(state, address)?.zip(held) else { return Ok(None) };
        let account = configuration.account(accounts).await?;
        let server = (&*account as &dyn Supplier<Server>).recorded(&held).await?;
        Ok(server.map(|server| Self { configuration, account, held, server }))
    }

    pub(crate) async fn prepare_restore(&self, address: &Address, state: &Snapshot, run: &Run) -> Result<(), DeploymentError> {
        self.configuration.running(address, &self.server)?;
        self.server.ready.ok_or_else(|| refused(address, "its replacement is not ready at its supplier"))?;
        self.administer(address, state, run.parallel, Some(run), async |server, _| {
            let endpoints = server.endpoints;
            let connect = async || endpoints.with_session(endpoints.database, async |_| Ok(())).await;
            match connect().await {
                Err(error) if self.configuration.is_generated() && error.code() == Some("28P01") => {
                    let request = self.held.owner.ok_or_else(|| refused(address, "the replacement has no recorded order"))?;
                    let login = Login { user: endpoints.administrator.to_owned(), password: endpoints.password.clone() };
                    let operation = self.account.reset_administrator(&self.server, &login, request).await?;
                    OptionFuture::from(operation.as_ref().map(|operation| self.account.finish(operation, "restore access to the database administrator"))).await.transpose()?;
                    Ok(connect().await?)
                }
                outcome => Ok(outcome?),
            }
        })
        .await?;
        Deadline::Command(Some(run)).remaining()
    }

    pub(crate) async fn administer<'run, 'step: 'run, T>(
        &self,
        address: &Address,
        state: &Snapshot,
        bound: NonZero<usize>,
        deadline: impl Into<Deadline<'run, 'step>>,
        work: impl AsyncFnOnce(zirbana_postgres::Server<'_>, &Connection) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let Self { configuration: Configuration { instance, provider, .. }, account, held, server } = self;
        let deadline = deadline.into();
        let guarded = held.owner.and(provider.terms().admits).and(server.observed.sources.as_ref()).filter(|sources| !sources.contains(&Source::EVERYONE));
        let (access, temporary) = deadline
            .bounded(async || {
                let access = account.connection(server, false).await?;
                let own = OptionFuture::from(guarded.map(|_| own_address())).await.transpose()?;
                Ok((access, guarded.zip(own).filter(|(_, own)| !server.observed.admits(own))))
            })
            .await?;
        let recorded = state.services.instances.get(instance).and_then(|stored| stored.secrets.get(&Generated::Password));
        let login = access.login.as_ref().map(|login| (login.user.as_str(), &login.password)).or_else(|| Some((ADMINISTRATOR, recorded?)));
        let (administrator, password) = login.ok_or_else(|| refused(address, "has no administrator its provider names, and no password of one is recorded"))?;
        let endpoints = Endpoints {
            host: &access.endpoint.host,
            server: endpoint(address, &access.endpoint)?.1,
            tls: access.authority.as_deref().map_or(connection::Tls::Mode(PgSslMode::Require), |authority| connection::Tls::Verified { authority }),
            administrator,
            superuser: false,
            password,
            database: access.database.as_deref().ok_or_else(|| refused(address, "has no maintenance database its provider names"))?,
            ..
        };
        let session = async || work(postgres::server(endpoints, bound), &access).await;
        let Some((sources, own)) = temporary else { return deadline.bounded(session).await };
        deadline.remaining()?;
        let (account, held, sources) = (Arc::clone(account), held.clone(), sources.clone());
        let (opened, ready) = oneshot::channel();
        let (mut granted_until, release) = oneshot::channel::<()>();
        let closing = tokio::spawn(async move {
            if granted_until.is_closed() {
                return Ok(());
            }
            let granted = sources.iter().cloned().chain([Source::Network(own)]).collect();
            let opening = admit(&*account, &held, &granted).await;
            match opening {
                Err(error) if error.is_rejected() => {
                    drop(opened.send(Err(error)));
                    Ok(())
                }
                result => {
                    drop(opened.send(result));
                    granted_until.closed().await;
                    admit(&*account, &held, &sources).await.map_err(DeploymentError::from)
                }
            }
        });
        let worked = deadline
            .bounded(async || {
                ready.await.map_err(std::io::Error::other)??;
                arrive(address, &access.endpoint).await?;
                session().await
            })
            .await;
        drop(release);
        let closed = closing.await.map_err(std::io::Error::from).map_err(DeploymentError::from).flatten();
        DeploymentError::cleaned(worked.and_then(|result| deadline.remaining().map(|()| result)), closed)
    }

    pub(crate) async fn close_pools(&self, accounts: &Accounts, users: impl IntoIterator<Item: AsRef<str>>) -> Result<(), DeploymentError> {
        let Some(team) = accounts.pooling_account(&self.configuration.instance, &self.configuration.provider)? else { return Ok(()) };
        let closing = users.into_iter().map(|user| pool(&self.held, user.as_ref()));
        let closed =
            join_all(closing.map(async |(holder, held)| {
                (&team as &dyn Supplier<Pool>).remove(&held, holder).await.map_err(|error| DeploymentError::from(error).during(format!("remove pool {}", held.identity.id)))
            }))
            .await;
        DeploymentError::all(closed.into_iter().filter_map(Result::err))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

pub(crate) fn managed<Machine>(instance: &Instance<InstancePlacement<Machine>>) -> Option<&HostedService> { instance.placed.provider().filter(|provider| provider.terms().size.is_some()) }

fn origin<'named, P>(named: &'named Environment, instance: &Instance<P>) -> &'named Origin {
    let declared = named.instances.iter().find(|declared| instance.declared.as_ref() == Some(&declared.id));
    declared.map_or(const { &Origin::Create }, |declared| &declared.origin)
}

async fn found(servers: &dyn Supplier<Server>, address: &Address, id: &str) -> Result<Observation<Server>, DeploymentError> {
    servers.read(Lookup::Id(id)).await?.ok_or_else(|| refused(address, "was not found at its declared native identity"))
}

pub(crate) async fn survey(servers: &dyn Supplier<Server>, provider: &HostedService, id: Option<&str>, records: &Records) -> Survey<Server> {
    let capacity = capacity(provider);
    servers.survey(records, id.map(|id| Declaration::new(id, [servers::Change::Resize(&capacity)])).as_slice()).await
}

fn capacity(provider: &HostedService) -> Capacity { Capacity { size: provider.terms().size.map_or_default(ToString::to_string), nodes: None, storage_bytes: None } }

pub(crate) async fn major<Machine>(instance: &Instance<InstancePlacement<Machine>>, named: &Environment, accounts: &Accounts, state: &Snapshot) -> Result<Option<NonZero<u16>>, DeploymentError> {
    let (name, address) = (instance.name(), instance.address().child(Segment::Runtime));
    let prior = configuration(state, &address)?;
    let Some(provider) = managed(instance) else {
        return prior.is_none().then_some(instance.placed.major).ok_or_else(|| unsupported_by(name, "moving the managed database to a machine requires a data transfer"));
    };
    let retained = state.home(name).map(|machine| format!("the retained volume on {machine} requires a data transfer before switching to managed hosting"));
    retained.map_or(Ok(()), |reason| Err(unsupported_by(name, reason)))?;
    match (instance.placed.major.or_else(|| prior.map(|prior| prior.major)), origin(named, instance).id()) {
        (None, Some(id)) => {
            let found = found(&*accounts.database_account(name.as_ref(), provider).await?, &address, id).await?;
            Ok(found.observed.major())
        }
        (major, _) => Ok(major),
    }
}

pub(crate) fn configuration(state: &Snapshot, address: &Address) -> Result<Option<Configuration>, DeploymentError> {
    let request = state.record(address).and_then(|record| record.live().find(|request| request.work.get("provider").is_some()));
    Ok(request.map(|request| serde_path_to_error::deserialize(&request.work)).transpose()?)
}

pub(crate) fn unsupported<Machine>(instance: &Instance<InstancePlacement<Machine>>) -> Option<Refusal> {
    let refused = |reason: String| Some(Site::from(instance.address()).refuse(reason));
    match &instance.placed.hosting {
        Hosting::Machine { .. } => None,
        Hosting::Unserved(engine) => Some(unserved(instance, *engine)),
        Hosting::Provider(offering) if offering.terms().size.is_some() => instance.shares.iter().find_map(|share| match &share.kind {
            ShareKind::Database { structure, queues, streams, .. } if structure.is_none() && queues.is_empty() && streams.is_empty() => None,
            _ => refused(format!("cannot apply the schema, queues or streams declared for {} on managed PostgreSQL. Leave them out, or serve it from a machine", share.owner)),
        }),
        Hosting::Provider(offering) => refused(format!("needs {offering}, which no deployment can order. Leave it out of `hosted`, and a machine serves {}", instance.category)),
    }
}

fn served(placement: &Placement, instance: &Instance<InstancePlacement>, named: &Environment, state: &Snapshot) -> Result<BTreeSet<Id<{ Kind::Machine }>>, DeploymentError> {
    let shares = instance.shares.iter().flat_map(Share::sources).collect::<BTreeSet<_>>();
    let users = placement.dependencies.connections().filter_map(|(program, source)| shares.contains(source).then_some(program)).collect::<BTreeSet<_>>();
    let consumes = |program: &Address| users.contains(program) || program.parent().is_some_and(|app| users.contains(&app));
    let processes = placement.processes.iter().filter(|run| consumes(&Address::from(&run.process))).flat_map(|run| run.on.keys());
    let containers = placement.resources.containers.iter().filter(|container| consumes(&Address::from(&container.id))).map(|container| &container.on);
    let daemons = placement.resources.daemons.iter().filter(|daemon| consumes(&Address::from(&daemon.id))).map(|daemon| &daemon.on);
    let placed = processes.chain(containers).chain(daemons).map(Id::name).cloned();
    let released = state.releasing().chain(state.released().map(|(_, request)| request)).filter_map(|request| Running::read(request).transpose());
    let released = released.collect::<Result<Vec<_>, _>>()?.into_iter().flat_map(|running| running.containers.into_keys());
    let on = released.filter(|replica| consumes(&replica.owner)).filter_map(|replica| replica.machine).chain(placed).collect::<BTreeSet<_>>();
    Ok(named.machines.iter().map(|machine| &machine.id).filter(|id| on.contains(id.name())).cloned().collect())
}

// --- [ACQUISITION]

pub(crate) async fn acquire(suppliers: &Suppliers<'_>, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let (Connections { environment, operator, .. }, claim, state) = (suppliers.connections, suppliers.claim, suppliers.state);
    let accounts = operator.supplier_accounts().await?;
    let configuration = serde_path_to_error::deserialize::<_, Configuration>(&step.request.work)?;
    let account = configuration.account(accounts).await?;
    let servers: &dyn Supplier<Server> = &*account;
    let capacity = capacity(&configuration.provider);
    let (address, origin) = (&step.change.address, &configuration.origin);
    let admission = configuration.admission(accounts, environment, Identities::of(state, step)).await?;
    let awaited = admission.as_ref().and_then(|admission| admission.awaited.first());
    awaited.map_or(Ok(()), |machine| Err(refused(address, format!("cannot admit {machine}, which its supplier does not show yet. Run `apply` again"))))?;
    let sources = admission.as_ref().map(|admission| &admission.sources);
    let create = async |ordering: &mut Step<'_, Address, DeploymentError>| {
        let version = configuration.major.to_string();
        let administrator = OptionFuture::from(configuration.is_generated().then(|| administrator(claim, &configuration.instance))).await.transpose()?;
        let wanted = servers::Request {
            name: &configuration.resource,
            engine: Engine::Postgres,
            origin: servers::Origin::Empty { version: Some(&version), administrator: administrator.as_ref() },
            capacity: &capacity,
            network: None,
            sources: sources.filter(|_| servers.provider() != Provider::Azure),
        };
        Ok(ordering.create(servers, wanted).await?)
    };
    let (held, _) = obtain(servers, origin, state.acquired(address, origin, Some(servers.provider()))?, step, create).await?;
    let changes = held.owner.into_iter().flat_map(|_| iter::chain([servers::Change::Resize(&capacity)], sources.map(servers::Change::Admit)));
    for change in changes {
        step.change(servers, &held, change, None).await?;
    }
    let outputs = object(step, &held, origin)?;
    match sources {
        Some(sources) => Ok(outputs.with(ADMITTED, sources)?),
        None => Ok(outputs),
    }
}

async fn administrator(claim: &Claim, instance: &Name) -> Result<Login, DeploymentError> {
    let wanted = [CredentialRequest { instance: instance.clone(), volume: None, secrets: &[Generated::Password] }];
    let drawing = claim.update(|state| {
        state.services = draw_secrets(mem::take(&mut state.services), &wanted, &BTreeSet::new(), UnwrapErr(SysRng))?;
        Ok::<_, DeploymentError>(())
    });
    drawing.await?;
    Ok(Login { user: ADMINISTRATOR.to_owned(), password: claim.state().services.stored(instance)?.secret(Generated::Password)?.clone() })
}

// --- [ADMISSION]

async fn own_address() -> Result<IpNet, DeploymentError> {
    let client = http::Client::hosted(Provider::Aws, "https://checkip.amazonaws.com")?;
    let answer = client.send(client.request(Method::GET, [])?).await?.accepted()?;
    let address = str::from_utf8(&answer.body).ok().and_then(|text| text.trim().parse::<Ipv4Addr>().ok());
    Ok(address.map(|address| IpAddr::V4(address).into()).ok_or_else(|| ProviderError::incomplete(Provider::Aws, "the public address of this computer"))?)
}

async fn admit(servers: &dyn Supplier<Server>, held: &Recorded, sources: &BTreeSet<Source>) -> Result<(), ProviderError> {
    let sent = servers.change(held, &servers::Change::Admit(sources), Uuid::new_v4()).await?;
    OptionFuture::from(sent.operation.as_ref().map(|operation| servers.finish(operation, "change who reaches the database server"))).await.transpose().map(drop).map_err(ProviderError::unconfirmed)
}

async fn arrive(address: &Address, Endpoint { host, port, .. }: &Endpoint) -> Result<(), DeploymentError> {
    const WITHIN: Duration = Duration::from_mins(5);
    let dialing = async || timeout(Duration::from_secs(5), TcpStream::connect((host.as_str(), *port))).await?;
    let dialed = timeout(WITHIN, dialing.retry(ConstantBuilder::default().without_max_times())).await;
    dialed.is_ok_and(|reached| reached.is_ok()).ok_or_else(|| refused(address, format!("did not answer at {host}:{port} within {} minutes after it admitted this computer", WITHIN.as_secs() / 60)))
}

// --- [DATABASES]

pub(crate) async fn share(
    (change, taken): (&Change, Option<Recorded>),
    instance: &Instance<InstancePlacement>,
    Operator { document, accounts, .. }: &Operator<'_>,
    claim: &Claim,
    is_included: &dyn Fn(&Address) -> bool,
    retires: bool,
    (bound, step): (NonZero<usize>, &Step<'_, Address, DeploymentError>),
) -> Result<Shared, DeploymentError> {
    let (name, address) = (instance.name(), instance.address().child(Segment::Runtime));
    let held = taken.or_else(|| change.held.clone()).ok_or_else(|| refused(&address, "has no recorded native identity"))?;
    let (account, pooling) = (step.bounded(change.configuration.account(accounts)).await??, accounts.pooling_account(name, &change.configuration.provider)?);
    let observed = step.bounded((&*account as &dyn Supplier<Server>).require(&held)).await??;
    change.configuration.running(&address, &observed)?;
    let opened = Opened { configuration: change.configuration.clone(), account, held, server: observed };
    let logins = instance.shares.iter().flat_map(|share| [share.native_name.clone(), engine_role(&share.native_name, EngineRole::Reader)]).collect::<BTreeSet<_>>();
    let drawing = claim.update(|state| {
        let record = mem::take(&mut state.services);
        state.services = draw_credentials(record, name, logins.iter().map(|role| (role.as_str(), CredentialKind::Login)), UnwrapErr(SysRng));
        Ok::<_, DeploymentError>(())
    });
    step.bounded(drawing).await??;
    let state = claim.state();
    let mut serving = state.services.stored(name)?.instance.clone();
    serving.shares.retain(|login, _| retires || logins.contains(login));
    let stored = InstanceRecord { name, instance: &serving };
    let requests = instance.shares.iter().filter_map(|share| Some(DatabaseRequest { is_selected: is_included(&share.owner), ..DatabaseRequest::new(share, &state)? }));
    let requests = requests.update(|desired| _ = desired.settings.entry(IDLE_IN_TRANSACTION.0.to_owned()).or_insert_with(|| IDLE_IN_TRANSACTION.1.to_owned())).collect::<Vec<_>>();
    let reconciling = async |server: zirbana_postgres::Server<'_>, access: &Connection| {
        let (host, port) = endpoint(&address, &access.endpoint)?;
        let (named, databases) = (Mutex::new(BTreeMap::new()), Mutex::new(Vec::new()));
        let pooled = async |request: &DatabaseRequest<'_>, connections: Option<u64>| {
            let Some(team) = &pooling else { return Ok(()) };
            let (pools, database, logical) = (team as &dyn Supplier<Pool>, request.share.object(), &request.roles.writer);
            let (user, password) = stored.login(logical)?;
            let size = connections.and_then(|connections| NonZero::new(u32::try_from(connections).ok()?)).ok_or_else(|| unsupported_by(name, "invalid pool size"))?;
            let (holder, record) = pool(&opened.held, user);
            let target = pools::Request { server: &opened.server, database, user, size };
            match pools.recorded(&record).await? {
                Some(_) => {
                    let prior = state.record(&request.share.owner).and_then(|share| share.standing.as_ref()).map(|prior| &prior.work);
                    let prior = prior.filter(|work| work.get("name").and_then(serde_json::Value::as_str) == Some(logical.as_str())).and_then(crate::changes::origin);
                    let previous_database = prior.as_ref().map(|origin| origin.id().unwrap_or(logical));
                    pools.change(&record, &pools::Change { target, previous_database }, holder).await
                }
                None => pools.create(target, holder).await,
            }?;
            let found = pools.require(&record).await?;
            (Pool::compare(&found, &pools::Change { target, previous_database: None }, pools.provider()) == Standing::Settled)
                .ok_or_else(|| refused(&address, format!("pool {} is not ready for {user} on {database} with {size} connections", record.identity.id)))?;
            let pool = found.observed;
            let public = pool.endpoints.iter().find(|endpoint| endpoint.private != Some(true)).ok_or_else(|| unsupported_by(name, "the pool has no public endpoint"))?;
            let (at, listening) = endpoint(&address, public)?;
            Endpoints { host: &public.host, server: listening, ..server.endpoints }.verify_login(user, password, &pool.connection_name).await?;
            named.lock().entry(database.to_owned()).or_insert_with(BTreeMap::new).insert(logical.clone(), NamedPool { host: at, port: listening, database: pool.connection_name });
            Ok(())
        };
        let created = async |made: &BTreeSet<&Address>| intend_seeds(document, made, claim).await;
        let settled = |database: &Address, result| databases.lock().push((database.clone(), result));
        let reconciled = postgres::reconcile(&server, stored, &requests, (&Transfers::default(), retires), created, pooled, (!retires).then_some(settled)).await?;
        let closed = OptionFuture::from(retires.then(async || {
            let unclaimed = unclaimed(instance, &state);
            let departed = postgres::recorded_databases(stored.instance).filter(|database| unclaimed.contains(*database)).collect::<BTreeSet<_>>();
            let credentials = &stored.instance.credentials;
            let issued = credentials.logins.iter().chain(&credentials.overlapping_logins);
            let aliases = issued.filter(|(principal, _)| departed.contains(principal.as_str())).map(|(_, login)| login.user.as_str());
            opened.close_pools(accounts, departed.iter().copied().chain(aliases).unique()).await
        }))
        .await
        .transpose();
        let reconciled = Reconciled { failures: reconciled.failures.into_iter().chain(closed.err()).collect(), ..reconciled };
        let pool = Some(pooling.as_ref().map_or_else(|| PostgresPool::Shared { host: host.clone(), port }, |_| PostgresPool::Named(named.into_inner())));
        let tls = access.authority.clone().map_or(Tls::Require, |authority| Tls::Verified { authority });
        Ok::<_, DeploymentError>(Shared {
            endpoint: HostedEndpoint { host, port, pool, reader: None, region: opened.server.location.region.clone(), tls },
            databases: databases.into_inner(),
            reconciled,
        })
    };
    Box::pin(opened.administer(&address, &state, bound, step, reconciling)).await
}

pub(crate) fn unclaimed(instance: &Instance<InstancePlacement>, state: &Snapshot) -> BTreeSet<String> {
    let Some(record) = state.services.instances.get(instance.name()) else { return BTreeSet::new() };
    let current = instance.shares.iter().flat_map(Share::logins).map(|(_, login)| login).collect::<BTreeSet<_>>();
    let recorded = match instance.category.server() {
        ServiceKind::Resource(ResourceKind::Postgres) => Either::Left(postgres::recorded_databases(record).chain(postgres::recorded_principals(record))),
        _ => Either::Right(record.ownership.iter().flat_map(|owner| owner.shares.keys()).chain(record.shares.keys()).map(String::as_str)),
    };
    recorded.filter(|name| !current.contains(*name) && !record.credentials.revoked.contains(*name)).map(str::to_owned).collect()
}

fn pool(server: &Recorded, user: &str) -> (Uuid, Recorded) {
    let holder = Uuid::new_v5(&Uuid::new_v5(&Uuid::NAMESPACE_OID, server.identity.id.as_bytes()), user.as_bytes());
    (holder, Pool::record(server, holder, user))
}

// --- [REMOVAL]

pub(crate) async fn others(address: &Address, known: &BTreeSet<&str>, accounts: &Accounts, state: &Snapshot, bound: NonZero<usize>) -> Result<BTreeSet<String>, DeploymentError> {
    let Some(opened) = Opened::of(accounts, state, address, state.held(address)?).await? else { return Ok(BTreeSet::new()) };
    opened.administer(address, state, bound, None, async |server, _| Ok(server.other_databases(known).await?)).await
}

pub(crate) async fn dispose(instance: &Address, database: &str, accounts: &Accounts, state: &Snapshot, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let address = instance.child(Segment::Runtime);
    let opened = Opened::of(accounts, state, &address, state.held(&address)?).await?.ok_or_else(|| refused(&address, "has no recorded server at its provider"))?;
    let stored = state.services.stored(&opened.configuration.instance)?;
    let roles = stored.instance.database_roles(database);
    opened.close_pools(accounts, roles.iter()).await?;
    Box::pin(opened.administer(&address, state, bound, None, async |server, _| Ok(server.drop_database(database, &roles).await?))).await
}

pub(crate) async fn remove(accounts: &Accounts, held: &Recorded, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
    let configuration = configuration(state, address)?.ok_or_else(|| refused(address, "has no recorded database"))?;
    step.remove(&*configuration.account(accounts).await? as &dyn Supplier<Server>, held).await?;
    Ok(Outputs::default())
}

fn endpoint(address: &Address, Endpoint { host, port, .. }: &Endpoint) -> Result<(Host<String>, NonZero<u16>), DeploymentError> {
    let port = NonZero::new(*port).ok_or_else(|| refused(address, "has no TCP port at its provider"))?;
    let host = match host.parse() {
        Ok(IpAddr::V4(ip)) => Host::Ipv4(ip),
        Ok(IpAddr::V6(ip)) => Host::Ipv6(ip),
        Err(_) => Host::parse(host).map_err(|source| refused(address, format!("has the unusable host {host}: {source}")))?,
    };
    Ok((host, port))
}
