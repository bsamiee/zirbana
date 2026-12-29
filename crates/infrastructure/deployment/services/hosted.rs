use core::future::ready;
use core::net::IpAddr;
use core::pin::pin;
use core::{iter, mem, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{sync::Arc, sync::nonpoison::Mutex};

use futures::future::{OptionFuture, join_all};
use futures::{FutureExt, TryStreamExt};
use ipnet::IpNet;
use itertools::{Either, Itertools};
use jiff::Timestamp;
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::net::lookup_host;
use url::Host;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site};
use zirbana::hosting::{self, HostedService, ResourceKind, ServiceKind};
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::{machine, names::Name};
use zirbana_accounts::{Declaration, Lookup, ObjectReference, Observation, Records, STEP_LIMIT, Supplier, Survey};
use zirbana_managed_databases::admission::{Opening, public_address};
use zirbana_managed_databases::pools::{self, Allotment, Pool};
use zirbana_managed_databases::servers::{self, AdministratorSource, Capabilities, Capacity, Connection, Endpoint, Engine, Login, Principal, Route, Server, Source, Trust};
use zirbana_placement::catalog::Generated;
use zirbana_placement::connection::DatabaseEndpoint;
use zirbana_placement::placement::Placement;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Hosting, Instance, InstancePlacement, ServicePlacement, Share, ShareKind};
use zirbana_postgres::connection;
use zirbana_postgres::installation::{ADMINISTRATOR, IDLE_IN_TRANSACTION};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, DataEffect, Interruption};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::providers::{Databases, Place};
use crate::accounts::suppliers::{Identities, Suppliers, obtain, unsupported_by};
use crate::application::task::intend_seeds;
use crate::changes::{ObservedState, ResourceObservation, acquisition_action};
use crate::errors::refused;
use crate::host::Run;
use crate::machines::connections::Connections;
use crate::operator::Operator;
use crate::plan::Planner;
use crate::services::postgres::queues::relays::Transfers;
use crate::services::postgres::{self, DatabaseRequest, Reconciled};
use crate::services::unserved;
use crate::state::record::{CredentialKind, CredentialRequest, InstanceRecord, draw_credentials, draw_secrets};
use crate::state::release::Running;
use crate::state::{self, Claim, Snapshot, object};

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
        let candidates = || crate::observation::monitoring::machines(environment);
        candidates().filter(|machine| self.machines.contains(*machine)).min().or_else(|| candidates().next())
    }

    fn is_sized(&self, server: &Observation<Server>) -> bool { server.observed.capacity.as_ref().is_some_and(|held| held.satisfies(&capacity(&self.provider))) }

    pub(crate) fn is_at(&self, place: &HostedService) -> bool { Place::from(&self.provider) == Place::from(place) }

    pub(crate) async fn account(&self, accounts: &Accounts) -> Result<Arc<dyn Databases>, DeploymentError> { Ok(accounts.database_account(&self.resource, &self.provider).await?) }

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

    async fn admission(&self, accounts: &Accounts, capabilities: Capabilities, named: &Environment, identities: Identities<'_>) -> Result<Option<Admission>, DeploymentError> {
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
                let sources = self.ranges().copied().map(Source::Network).chain(sources.into_iter().flatten()).collect::<BTreeSet<_>>();
                let is_open = !capabilities.admits_nobody && sources.is_empty() && awaited.is_empty();
                let has_runner = provider.terms().admits.is_some_and(|admits| admits.contains(&hosting::Admission::Runner));
                let own = OptionFuture::from((is_open || has_runner).then(public_address)).await.transpose()?;
                Ok(Some(Admission { sources: sources.into_iter().chain(own.map(Source::Network)).collect(), awaited }))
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
    pub(crate) held: Option<ObjectReference>,
    pub(crate) observed: Option<Observation<Server>>,
    admission: Option<Admission>,
    pub(crate) action: Action,
}

impl Change {
    pub(crate) fn address(&self) -> Address { Address::from(Segment::Instance(self.configuration.instance.clone())).child(Segment::Runtime) }

    pub(crate) fn drift(&self, state: &Snapshot) -> Result<Vec<crate::changes::comparison::Field>, DeploymentError> {
        use crate::changes::comparison::{Field, Reading};

        let address = &self.address();
        let recorded = state.record(address).and_then(|record| record.current.as_ref());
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
        let account = configuration.account(&operator.accounts).await?;
        let servers: &dyn Supplier<Server> = &*account;
        let has_password = state.services.instances.get(name).is_some_and(|instance| instance.secrets.contains_key(&Generated::Password));
        (servers.capabilities().administrator != AdministratorSource::Caller || origin.id().is_none() || has_password)
            .ok_or_else(|| refuse("its supplier tells nobody the password of its administrator, so the engine signs in to servers it ordered alone. Leave out `existing` or `adopt`"))?;
        let is_sent = state.record(&address).and_then(Record::open).is_some();
        let held = state.acquired(&address, origin, Some(servers.provider()))?;
        let observed = match (&held, origin.id()) {
            (Some(held), _) => servers.recorded(held).await?,
            (None, _) if is_sent => None,
            (None, Some(id)) => Some(found(servers, &address, id).await?),
            (None, None) => {
                let mut namesakes = pin!(servers.discover().try_filter(|server| ready(server.name.as_ref() == Some(&configuration.resource))));
                if let Some(Observation { identity, .. }) = namesakes.try_next().await? {
                    let remedy = match servers.capabilities().administrator {
                        AdministratorSource::Caller => "Delete that server there, or give the instance another name",
                        AdministratorSource::SecretStore | AdministratorSource::Supplier => "Take it over with its ID in `adopt`, delete it there, or give the instance another name",
                    };
                    let (supplier, resource) = (servers.provider(), &configuration.resource);
                    return Err(refused(
                        &address,
                        format!("cannot be ordered. {supplier} already has a server named `{resource}` with the ID `{}`, and no record says who ordered it. {remedy}", identity.id),
                    ));
                }
                let needed = instance.shares.iter().filter_map(|share| {
                    let ShareKind::Database { extensions, .. } = &share.kind else { return None };
                    Some(extensions.iter().map(move |extension| (&share.owner, extension.name())))
                });
                let needed = needed.flatten().collect::<Vec<_>>();
                let offer = OptionFuture::from(needed.first().map(async |_| operator.accounts.database_offer(provider, Some(major), Timestamp::now()).await)).await.transpose()?.flatten();
                let listed = offer.and_then(|offer| offer.extensions);
                let missing = needed.into_iter().find(|(_, extension)| listed.as_ref().is_none_or(|listed| !listed.contains(*extension)));
                let refusal = missing.map(|(owner, extension)| {
                    let reason = match &listed {
                        Some(_) => "does not have it",
                        None => "publishes no list of its extensions. Order the server without extensions and declare them once it runs",
                    };
                    refuse(&format!("{owner} needs PostgreSQL {major} with `{extension}`, and {} {reason}", servers.provider()))
                });
                refusal.map_or(Ok(()), Err)?;
                None
            }
        };
        let admission = match (&held, &observed) {
            (Some(_), None) => None,
            _ => configuration.admission(&operator.accounts, servers.capabilities(), named, state.into()).await?,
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
            return self.held.as_ref().map_or(Ok(()), |held| {
                Err(refused(
                    &address,
                    format!("{} is gone at its supplier. Once the instance is out of the definition, `destroy` drops its record, and declaring it again orders another server", held.identity.id),
                ))
            });
        };
        configuration.running(&address, server)?;
        match &configuration.origin {
            _ if state.record(&address).and_then(Record::open).is_some() => Ok(()),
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
        let live = changed.and_then(|_| match (observed, held) {
            (None, _) => Some(ResourceObservation::absent(serde_json::Value::Null)),
            (Some(_), None) => None,
            (Some(server), Some(_)) => Some(ResourceObservation {
                status: ObservedState::Differs(["admits".to_owned()].into()),
                effects: if configuration.is_sized(server) { (Interruption::None, DataEffect::None) } else { (Interruption::Connections, DataEffect::Retained) },
                shown: json!({ (servers::SOURCES): former }),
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
        let notice = notice.or_else(|| {
            let joins_default_group = matches!((&configuration.origin, held, observed, admission), (Origin::Create, None, None, None));
            joins_default_group
                .then(|| "joins the default security group of its network, as `securityGroups` names none. Members of that group reach the server, and so does whoever its rules admit".to_owned())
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
    fn interrupted(&self) -> Result<(), DeploymentError> {
        match self {
            Self::Command(Some(run)) => run.interrupted().now_or_never().map_or(Ok(()), |cancel| Err(run.ended(cancel))),
            Self::Command(None) | Self::Provisioning(_) => Ok(()),
        }
    }

    async fn admit(&self) -> Result<(), DeploymentError> {
        match self {
            Self::Command(_) => self.interrupted(),
            Self::Provisioning(step) => Ok(step.admit().await.map(drop)?),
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
    pub(crate) endpoint: DatabaseEndpoint,
    pub(crate) databases: Vec<(Address, Result<(), DeploymentError>)>,
    pub(crate) reconciled: Reconciled,
}

pub(crate) struct Opened {
    pub configuration: Configuration,
    pub account: Arc<dyn Databases>,
    pub held: ObjectReference,
    pub server: Observation<Server>,
}

impl Opened {
    pub(crate) async fn of(accounts: &Accounts, state: &Snapshot, address: &Address, held: Option<ObjectReference>) -> Result<Option<Self>, DeploymentError> {
        let Some((configuration, held)) = configuration(state, address)?.zip(held) else { return Ok(None) };
        let account = configuration.account(accounts).await?;
        let server = (&*account as &dyn Supplier<Server>).recorded(&held).await?;
        Ok(server.map(|server| Self { configuration, account, held, server }))
    }

    pub(crate) async fn prepare_restore(&self, address: &Address, state: &Snapshot, run: &Run) -> Result<(), DeploymentError> {
        self.configuration.running(address, &self.server)?;
        self.server.ready.ok_or_else(|| refused(address, "its replacement is not ready at its supplier"))?;
        self.administer(address, state, run.parallel, Some(run), async |server, _| {
            let administrator = server.administrator;
            let connect = async || administrator.with_session(async |_| Ok(())).await;
            match connect().await {
                Err(error) if self.account.capabilities().administrator == AdministratorSource::Caller && error.code() == Some("28P01") => {
                    let request = self.held.owner.ok_or_else(|| refused(address, "the replacement has no recorded order"))?;
                    let login = Login { user: administrator.user.to_owned(), password: administrator.password.clone() };
                    self.account.reset_administrator(&self.server, &login, request, STEP_LIMIT).await?;
                    Ok(connect().await?)
                }
                outcome => Ok(outcome?),
            }
        })
        .await?;
        Deadline::Command(Some(run)).interrupted()
    }

    pub(crate) async fn administer<'run, 'step: 'run, T>(
        &self,
        address: &Address,
        state: &Snapshot,
        bound: NonZero<usize>,
        deadline: impl Into<Deadline<'run, 'step>>,
        work: impl AsyncFnOnce(zirbana_postgres::Server<'_>, &Connection) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let Self { configuration: Configuration { instance, .. }, account, held, server } = self;
        let deadline = deadline.into();
        let access = deadline.bounded(async || Ok(account.connection(server, Route::Public, Some(Principal::Administrator)).await?)).await?;
        let recorded = state.services.instances.get(instance).and_then(|stored| stored.secrets.get(&Generated::Password));
        let login = access.login.as_ref().map(|login| (login.user.as_str(), &login.password)).or_else(|| Some((ADMINISTRATOR, recorded?)));
        let (user, password) = login.ok_or_else(|| {
            let remedy = match account.capabilities().administrator {
                AdministratorSource::Caller => "Its supplier never returns the password this environment drew, and the state no longer holds it. Restore the state of this environment",
                AdministratorSource::SecretStore => "Let its supplier manage the administrator's password in the secret store, for RDS under the master credentials of the server",
                AdministratorSource::Supplier => "Its supplier returned no login. The credential in use needs the right to read the credentials of databases",
            };
            refused(address, format!("has no administrator this command can sign in as on {}. {remedy}", held.identity.id))
        })?;
        let ((host, port), tls) = (endpoint(address, &access.endpoint)?, tls(access.trust.clone()));
        let database = access
            .endpoint
            .database
            .as_deref()
            .ok_or_else(|| refused(address, format!("got no database to sign in to from its supplier. The credential in use needs the right to read the connection of {}", held.identity.id)))?;
        let administrator = connection::Connection { host: &host, port, tls: &tls, user, password, database, .. };
        let session = async || work(postgres::server(administrator, zirbana_postgres::Hosting::Managed, bound), &access).await;
        deadline.admit().await?;
        let servers = Arc::clone(account);
        let mut opening = Opening::start(servers, held, server, &access.endpoint, None);
        let worked = deadline
            .bounded(async || {
                opening.ready(Duration::from_mins(5)).await?;
                session().await
            })
            .await;
        let closed = opening.close().await.map_err(DeploymentError::from);
        DeploymentError::cleaned(worked.and_then(|result| deadline.interrupted().map(|()| result)), closed)
    }

    pub(crate) async fn pool(
        &self,
        server: &zirbana_postgres::Server<'_>,
        address: &Address,
        (database, previous_database): (&str, Option<&str>),
        ((user, password), former): ((&str, &SecretString), &str),
        size: NonZero<u32>,
    ) -> Result<Option<connection::NamedPool>, DeploymentError> {
        let Some(pools) = self.account.pools() else { return Ok(None) };
        let [left, own] = [size.get().div_ceil(2), size.get() / 2].map(|part| NonZero::new(part).unwrap_or(NonZero::<u32>::MIN));
        let whole = pools::Request { server: &self.server, database, user, size };
        let beside = OptionFuture::from((former != user).then(async || pools.recorded(&Pool::of_user(&self.held, former)).await)).await.transpose()?.flatten();
        let request = match beside {
            None => whole,
            Some(_) => {
                pools::reconcile(pools, &self.held, pools::Request { user: former, size: left, ..whole }, previous_database).await?;
                pools::Request { size: own, ..whole }
            }
        };
        let pool = pools::reconcile(pools, &self.held, request, previous_database).await?.observed;
        let public = pool.endpoints.iter().find(|endpoint| endpoint.private != Some(true)).ok_or_else(|| refused(address, "has a pool without a public endpoint"))?;
        let (host, port) = endpoint(address, public)?;
        let login = connection::Connection { host: &host, port, user, password, database: &pool.connection_name, ..server.administrator };
        login.with_session(async |_| Ok(())).await?;
        Ok(Some(connection::NamedPool { host, port, database: pool.connection_name }))
    }

    pub(crate) async fn close_pools(&self, users: impl IntoIterator<Item: AsRef<str>>) -> Result<(), DeploymentError> {
        let Some(pools) = self.account.pools() else { return Ok(()) };
        let closing = users.into_iter().map(|user| Pool::of_user(&self.held, user.as_ref()));
        let closing = closing.map(async |pool| pools.remove(&pool, Uuid::new_v4()).await.map_err(|error| DeploymentError::from(error).during(format!("remove pool {}", pool.identity.id))));
        let closed = join_all(closing).await;
        DeploymentError::all(closed.into_iter().filter_map(Result::err))
    }

    pub(crate) async fn pool_sizes<P>(&self, server: &zirbana_postgres::Server<'_>, instance: &Instance<P>, state: &Snapshot) -> Result<BTreeMap<String, u64>, DeploymentError> {
        let requests = instance.shares.iter().filter_map(|share| DatabaseRequest::new(share, state)).collect::<Vec<_>>();
        match self.account.pools() {
            Some(_) => postgres::pool_sizes(server, state.services.stored(&self.configuration.instance)?, &requests).await,
            None => Ok(BTreeMap::new()),
        }
    }

    pub(crate) async fn join_pools(&self, logins: &[(&str, &str, &str)], sizes: &BTreeMap<String, u64>) -> Result<(), DeploymentError> {
        let Some(pools) = self.account.pools() else { return Ok(()) };
        self.close_pools(logins.iter().map(|(_, former, _)| former)).await?;
        let staying = logins.iter().filter_map(|&(role, _, next)| Some((next, NonZero::new(u32::try_from(*sizes.get(role)?).ok()?)?)));
        let (users, allotments): (Vec<_>, Vec<_>) = staying.map(|(user, size)| (user, Allotment { users: vec![user], size })).unzip();
        let allotted = pools::allot(&*self.account, (&self.held, &self.server), &allotments, sizes.values().sum()).await?;
        for (user, size) in iter::zip(users, allotted.unwrap_or_default()) {
            if let Some(current) = pools.recorded(&Pool::of_user(&self.held, user)).await? {
                pools::reconcile(pools, &self.held, pools::Request { server: &self.server, database: &current.observed.database, user, size }, None).await?;
            }
        }
        Ok(())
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
    servers.survey(records, id.map(|id| Declaration::new(id, [servers::Change { capacity: Some(&capacity), .. }])).as_slice()).await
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
    let admission = configuration.admission(accounts, servers.capabilities(), environment, Identities::of(state, step)).await?;
    let awaited = admission.as_ref().and_then(|admission| admission.awaited.first());
    awaited.map_or(Ok(()), |machine| Err(refused(address, format!("cannot admit {machine}, which its supplier does not show yet. Run `apply` again"))))?;
    let sources = admission.as_ref().map(|admission| &admission.sources);
    let create = async |ordering: &mut Step<'_, Address, DeploymentError>| {
        let version = configuration.major.to_string();
        let administrator = OptionFuture::from((servers.capabilities().administrator == AdministratorSource::Caller).then(|| administrator(claim, &configuration.instance))).await.transpose()?;
        let wanted = servers::Request {
            name: &configuration.resource,
            engine: Engine::Postgres,
            origin: servers::Origin::Empty { version: Some(&version), administrator: administrator.as_ref() },
            capacity: &capacity,
            network: None,
            sources,
            ..
        };
        Ok(ordering.create(servers, wanted).await?)
    };
    let (held, _) = obtain(servers, origin, state.acquired(address, origin, Some(servers.provider()))?, step, create).await?;
    if held.owner.is_some() {
        step.change(servers, &held, servers::Change { capacity: Some(&capacity), sources, .. }, None).await?;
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

// --- [DATABASES]

pub(crate) async fn share(
    (change, taken): (&Change, Option<ObjectReference>),
    instance: &Instance<InstancePlacement>,
    Operator { document, accounts, .. }: &Operator<'_>,
    claim: &Claim,
    is_included: &dyn Fn(&Address) -> bool,
    retires: bool,
    (bound, step): (NonZero<usize>, &Step<'_, Address, DeploymentError>),
) -> Result<Shared, DeploymentError> {
    let (name, address) = (instance.name(), instance.address().child(Segment::Runtime));
    let held = taken.or_else(|| change.held.clone()).ok_or_else(|| refused(&address, "has no recorded native identity"))?;
    let account = step.bounded(change.configuration.account(accounts)).await??;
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
            let (database, logical) = (request.share.object(), &request.roles.writer);
            let size = connections.and_then(|connections| NonZero::new(u32::try_from(connections).ok()?)).ok_or_else(|| unsupported_by(name, "invalid pool size"))?;
            let prior = state.record(&request.share.owner).and_then(|share| share.current.as_ref()).map(|prior| &prior.work);
            let prior = prior.filter(|work| work.get("name").and_then(serde_json::Value::as_str) == Some(logical.as_str())).and_then(crate::changes::origin);
            let previous_database = prior.as_ref().map(|origin| origin.id().unwrap_or(logical));
            let former = stored.instance.credentials.overlapping_logins.get(logical).map_or(logical.as_str(), |login| login.user.as_str());
            let pool = opened.pool(&server, &address, (database, previous_database), (stored.login(logical)?, former), size).await?;
            named.lock().entry(database.to_owned()).or_insert_with(BTreeMap::new).extend(pool.map(|pool| (logical.clone(), pool)));
            Ok(())
        };
        let recorded = state.services.stored(name)?.instance;
        let unclaimed = unclaimed(instance, &state);
        let departed = postgres::recorded_databases(recorded).filter(|database| unclaimed.contains(*database)).collect::<BTreeSet<_>>();
        let prepare = async |made: &BTreeSet<&Address>, sizes: &BTreeMap<&str, u64>| {
            let total = sizes.values().sum::<u64>();
            let sized = |connections: u64| NonZero::new(u32::try_from(connections).ok()?);
            let staying = requests.iter().filter(|request| request.is_selected).map(|request| request.roles.writer.as_str()).unique();
            let staying = staying.filter_map(|role| Some((role, sized(*sizes.get(role)?)?)));
            let leaving = departed.iter().filter(|_| !retires).filter_map(|role| Some((*role, sized(total)?)));
            let (roles, allotments): (Vec<_>, Vec<_>) = staying.chain(leaving).map(|(role, size)| (role, Allotment { users: users(recorded, role), size })).unzip();
            let allotted = pools::allot(&*opened.account, (&opened.held, &opened.server), &allotments, total).await?;
            let allotted = allotted
                .ok_or_else(|| refused(&address, "has no connection left for another pool, as the pools of its other apps hold them all. An `apply` of the whole environment divides them again"))?;
            intend_seeds(document, made, claim).await?;
            Ok::<_, DeploymentError>(iter::zip(roles, allotted).map(|(role, size)| (role.to_owned(), NonZero::<u64>::from(size).get())).collect())
        };
        let settled = |database: &Address, result| databases.lock().push((database.clone(), result));
        let closed = OptionFuture::from(retires.then(|| opened.close_pools(departed.iter().flat_map(|role| users(recorded, role))))).await.transpose();
        let reconciled = postgres::reconcile(&server, stored, &requests, (&Transfers::default(), retires), prepare, pooled, (!retires).then_some(settled)).await?;
        let reconciled = Reconciled { failures: reconciled.failures.into_iter().chain(closed.err()).collect(), ..reconciled };
        let pool = opened.account.pools().map(|_| connection::Pool::Named(named.into_inner()));
        let tls = tls(access.trust.clone());
        Ok::<_, DeploymentError>(Shared { endpoint: DatabaseEndpoint { host, port, tls, pool }, databases: databases.into_inner(), reconciled })
    };
    Box::pin(opened.administer(&address, &state, bound, step, reconciling)).await
}

fn users<'record>(recorded: &'record state::record::Instance, role: &'record str) -> Vec<&'record str> {
    let credentials = &recorded.credentials;
    let issued = [&credentials.logins, &credentials.overlapping_logins].into_iter().filter_map(|logins| Some(logins.get(role)?.user.as_str()));
    iter::once(role).chain(issued).unique().collect()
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

// --- [REMOVAL]

pub(crate) async fn others(address: &Address, known: &BTreeSet<&str>, accounts: &Accounts, state: &Snapshot, bound: NonZero<usize>) -> Result<BTreeSet<String>, DeploymentError> {
    let Some(opened) = Opened::of(accounts, state, address, state.held(address)?).await? else { return Ok(BTreeSet::new()) };
    opened.administer(address, state, bound, None, async |server, _| Ok(server.other_databases(known).await?)).await
}

pub(crate) async fn dispose(instance: &Address, database: &str, accounts: &Accounts, state: &Snapshot, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let address = instance.child(Segment::Runtime);
    let opened = Opened::of(accounts, state, &address, state.held(&address)?).await?.ok_or_else(|| refused(&address, "has no recorded server at its provider"))?;
    let stored = state.services.stored(&opened.configuration.instance)?;
    let recorded = [(database.to_owned(), stored.instance.database_roles(database))];
    opened.close_pools(recorded.iter().flat_map(|(_, roles)| roles.iter())).await?;
    Box::pin(opened.administer(&address, state, bound, None, async |server, _| Ok(server.drop_databases(&zirbana_postgres::ServerSpec { recorded: &recorded, .. }).await?))).await
}

pub(crate) async fn remove(accounts: &Accounts, held: &ObjectReference, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
    let configuration = configuration(state, address)?.ok_or_else(|| refused(address, "has no recorded database"))?;
    step.remove(&*configuration.account(accounts).await? as &dyn Supplier<Server>, held).await?;
    Ok(Outputs::default())
}

pub(crate) fn tls(trust: Trust) -> connection::Tls {
    match trust {
        Trust::Authority(authority) => connection::Tls::Verified { authority },
        Trust::PublicRoots => connection::Tls::PublicRoots,
        Trust::Unknown => connection::Tls::Require,
    }
}

pub(crate) fn endpoint(address: &Address, Endpoint { host, port, .. }: &Endpoint) -> Result<(Host<String>, NonZero<u16>), DeploymentError> {
    let port = NonZero::new(*port).ok_or_else(|| refused(address, "has no TCP port at its provider"))?;
    let host = match host.parse() {
        Ok(IpAddr::V4(ip)) => Host::Ipv4(ip),
        Ok(IpAddr::V6(ip)) => Host::Ipv6(ip),
        Err(_) => Host::parse(host).map_err(|source| refused(address, format!("has the unusable host {host}: {source}")))?,
    };
    Ok((host, port))
}
