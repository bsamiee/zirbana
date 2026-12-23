use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeMap;

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use sqlx::postgres::PgSslMode;
use tokio::time::{Instant, sleep, timeout_at};
use url::Host;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::provider::digitalocean::Postgres;
use zirbana::service::Form;
use zirbana_accounts::Progress;
use zirbana_managed_databases::servers::digitalocean::{PoolSpec, Servers};
use zirbana_managed_databases::servers::{Endpoint, Engine, Server, ServerProvider, ServerSpec};
use zirbana_placement::catalog::Generated;
use zirbana_placement::connection::{HostedEndpoint, NamedPool, PostgresPool, Tls};
use zirbana_placement::postgres::{EngineRole, IDLE_IN_TRANSACTION, engine_role};
use zirbana_placement::services::{Hosting, Instance, InstancePlacement, ShareKind};
use zirbana_postgres::{DatabaseSpec, Endpoints};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use crate::accounts::Accounts;
use crate::provisioning::{Provisioning, Steps, submission};
use crate::record::{CredentialKind, Deployed, InstanceRecord, draw_credentials};
use crate::services::postgres::{self, DatabaseRequest};
use crate::services::raised;
use crate::{DeploymentError, DriverError};

// --- [TYPES] ---------------------------------------------------------------------------

struct Cluster<'cluster> {
    name: &'cluster Name,
    settings: ServerSpec<'cluster>,
    servers: &'cluster Servers,
}

impl Cluster<'_> {
    async fn acquire(&self, claim: &mut Claim<'_, Deployed>, revision: Revision, request: &NativeReceipt) -> Result<(Server, Uuid), DeploymentError> {
        let target = OperationTarget::ManagedDatabase(self.name.clone());
        let prior = claim
            .state()
            .journal()
            .current(&target)
            .and_then(|_| creation(claim.state(), &target))
            .map(|(id, operation)| (id.clone(), cluster_receipt(operation), operation.outcome().is_some(), operation.request()));
        let (operation, held, settled, attempt) = match prior {
            Some((id, held, settled, attempt)) => {
                claim.require_current().await?;
                (id, held?, settled, attempt)
            }
            None => {
                let create = OperationId { revision, target, action: OperationAction::Create };
                self.require_accepted(claim.state(), &create)?;
                let attempt = claim.dispatch(&create, Timestamp::now(), None, request.clone()).await?;
                (create, None, false, attempt)
            }
        };
        let cluster = match (held, self.servers.find(&self.settings, attempt).await?) {
            (Some(held), Some(found)) if held.id == found.id => found,
            (None, Some(found)) => {
                claim.receive(&operation, evidence(&found)?).await?;
                found
            }
            (None, None) if !settled => {
                let created = accepted(claim, &operation, self.servers.create(&self.settings, attempt).await).await?;
                claim.receive(&operation, evidence(&created)?).await?;
                created
            }
            _ => return Err(refuse(self.name, "the recorded provider request has no matching database cluster")),
        };
        let cluster = self.settle(cluster, attempt, |observed| observed.ready).await?;
        if !settled {
            claim.complete(&operation, evidence(&cluster)?, Timestamp::now()).await?;
        }
        Ok((cluster, attempt))
    }

    async fn resize(&self, cluster: Server, attempt: Uuid, claim: &mut Claim<'_, Deployed>, revision: Revision, request: &NativeReceipt) -> Result<Server, DeploymentError> {
        let target = OperationTarget::ManagedDatabase(self.name.clone());
        let pending = claim.state().journal().unsettled_for(&target, OperationAction::Resize).map(|(id, entry)| (id.clone(), requested(entry).is_none_or(|held| held == request)));
        let resize = match pending {
            Some((_, false)) => return Err(refuse(self.name, "a resize operation is already pending for a different database configuration")),
            Some((id, true)) => id,
            None if self.settings.matches_capacity(&cluster) => return Ok(cluster),
            None => {
                let resize = OperationId { revision, target, action: OperationAction::Resize };
                self.require_accepted(claim.state(), &resize)?;
                claim.dispatch(&resize, Timestamp::now(), None, request.clone()).await?;
                resize
            }
        };
        let resized = if self.settings.matches_capacity(&cluster) {
            cluster
        } else {
            claim.receive(&resize, evidence(&cluster)?).await?;
            accepted(claim, &resize, self.servers.update(&cluster.id, &self.settings, attempt).await).await?;
            self.settle(cluster, attempt, |observed| observed.ready && self.settings.matches_capacity(observed)).await?
        };
        claim.complete(&resize, evidence(&resized)?, Timestamp::now()).await?;
        Ok(resized)
    }

    async fn settle(&self, mut cluster: Server, attempt: Uuid, is_settled: impl Fn(&Server) -> bool) -> Result<Server, DeploymentError> {
        for delay in ExponentialBuilder::default().with_jitter().without_max_times().build() {
            if is_settled(&cluster) {
                break;
            }
            sleep(delay).await;
            if let Some(observed) = self.servers.find(&self.settings, attempt).await? {
                (observed.id == cluster.id).ok_or_else(|| refuse(self.name, "the provider returned a different database cluster"))?;
                cluster = observed;
            }
        }
        Ok(cluster)
    }

    fn require_accepted(&self, state: &Snapshot<Deployed>, operation: &OperationId) -> Result<(), DeploymentError> {
        match state.journal().get(operation).and_then(Operation::outcome) {
            Some(OperationOutcome::Rejected { reason }) => Err(refuse(self.name, reason)),
            Some(OperationOutcome::Applied) => Err(refuse(self.name, format!("the recorded {} completed without reaching the requested configuration", operation.action))),
            None => Ok(()),
        }
    }

    async fn share(
        &self,
        instance: &Instance<InstancePlacement>,
        cluster: &str,
        attempt: Uuid,
        claim: &mut Claim<'_, Deployed>,
        bound: NonZero<usize>,
    ) -> Result<(Host<String>, NonZero<u16>, BTreeMap<String, BTreeMap<String, NamedPool>>), DeploymentError> {
        let (name, servers) = (self.name, self.servers);
        let access = servers.connection(cluster, attempt, false).await?;
        let (host, port) = endpoint(name, &access.endpoint)?;
        let logins = instance.shares.iter().flat_map(|share| [share.spelling.clone(), engine_role(&share.spelling, EngineRole::Reader)]).collect::<Vec<_>>();
        if !logins.is_empty() {
            claim
                .update(|state| {
                    let record = core::mem::take(&mut state.contents.record);
                    state.contents.record = draw_credentials(record, name, logins.iter().map(|role| (role.as_str(), CredentialKind::Login)), UnwrapErr(SysRng));
                    Ok::<_, DeploymentError>(())
                })
                .await?;
        }
        let Some(record) = claim.state().contents.record.instances.get(name) else { return Ok((host, port, BTreeMap::new())) };
        let requests = instance
            .shares
            .iter()
            .filter_map(|share| match &share.kind {
                ShareKind::Database { extensions, settings, limits, .. } => Some(DatabaseRequest::new((&share.owner, &share.spelling), (extensions, settings), *limits, share.replicas)),
                _ => None,
            })
            .update(|desired| _ = desired.settings.entry(IDLE_IN_TRANSACTION.0.to_owned()).or_insert_with(|| IDLE_IN_TRANSACTION.1.to_owned()))
            .collect::<Vec<_>>();
        let databases = requests.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
        let recorded = postgres::recorded_roles(&requests, record);
        let spec = zirbana_postgres::ServerSpec { databases: &databases, logins: &[], recorded: &recorded, .. };
        let endpoints = Endpoints {
            host: &access.endpoint.host,
            server: port,
            ssl_mode: PgSslMode::Require,
            administrator: &access.user,
            superuser: false,
            password: &access.password,
            database: access.database.as_deref().ok_or_else(|| refuse(name, "the provider supplied no maintenance database"))?,
            ..
        };
        let server = postgres::server(endpoints, bound);
        let observed = server.observe(&spec, &postgres::passwords(record)).await.map_err(raised)?;
        let planned = spec.plan(&observed, bound).map_err(|refusals| postgres::refused(&refusals, name, &requests))?;
        let applied = server.apply(&planned.changes, &|role| record.share_secret(role, Generated::Password)).await;
        NEVec::try_from_vec(postgres::failures(applied).collect()).map_or(Ok(()), |failures: NEVec<DriverError>| Err(DeploymentError::Driver(failures)))?;
        for database in recorded.keys().filter(|database| !databases.iter().any(|kept| kept.name == *database)) {
            servers.remove_pool(cluster, attempt, database, database).await?;
        }
        let sizes = spec.pooled_connections(&observed, bound);
        let stored = InstanceRecord { name, instance: record };
        let pools = futures::stream::iter(&databases).then(async |&DatabaseSpec { name: database, .. }| {
            let size = sizes.get(database).and_then(|&connections| NonZero::new(u32::try_from(connections).ok()?)).ok_or_else(|| refuse(name, "invalid pool size"))?;
            let pool = servers.apply_pool(cluster, attempt, &PoolSpec { database, user: database, size, private: false }).await?;
            let (pool_host, pool_port) = endpoint(name, &pool.endpoint)?;
            Endpoints { host: &pool.endpoint.host, server: pool_port, ..endpoints }.verify_login(database, stored.credential(database, Generated::Password)?, &pool.database).await?;
            Ok::<_, DeploymentError>((database.to_owned(), BTreeMap::from([(database.to_owned(), NamedPool { host: pool_host, port: pool_port, database: pool.database })])))
        });
        Ok((host, port, pools.try_collect().await?))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unsupported<Machine>(instance: &Instance<InstancePlacement<Machine>>) -> Option<String> {
    match &instance.placed.form {
        Hosting::Machine { .. } => None,
        Hosting::Provider(Form::DigitaloceanPostgres(_)) if instance.placed.r#move.is_some() =>
            Some(format!("{} needs a supported data transfer before changing its PostgreSQL placement", instance.name())),
        Hosting::Provider(Form::DigitaloceanPostgres(_)) => instance.shares.iter().find_map(|share| match &share.kind {
            ShareKind::Database { structure, queues, streams, .. } if structure.is_none() && queues.is_empty() && streams.is_empty() => None,
            _ => Some(format!("{} cannot apply the schema, queues or streams declared for {} on managed PostgreSQL", instance.name(), share.owner)),
        }),
        Hosting::Provider(form) => Some(format!("{} requires hosted provisioning for {form}", instance.name())),
    }
}

pub(crate) async fn reconcile(
    backend: &Name,
    environment: &Environment,
    instances: &[Instance<InstancePlacement>],
    accounts: &Accounts,
    revision: Revision,
    claim: &mut Claim<'_, Deployed>,
    (bound, deadline): (NonZero<usize>, Instant),
) -> Result<(BTreeMap<Name, HostedEndpoint>, Vec<(Name, DeploymentError)>), DeploymentError> {
    let mut endpoints = BTreeMap::new();
    let mut failures = Vec::new();
    for (instance, form) in instances.iter().filter_map(|instance| match &instance.placed.form {
        Hosting::Provider(form) => Some((instance, form)),
        Hosting::Machine { .. } => None,
    }) {
        let name = instance.name();
        let apply = async {
            unsupported(instance).map_or(Ok(()), |reason| Err(refuse(name, reason)))?;
            let Form::DigitaloceanPostgres(provider) = form else { return Err(refuse(name, format!("{form} has no hosted provisioning"))) };
            (instance.shares.is_empty() || !claim.state().contents.volumes.contains_key(name)).ok_or_else(|| refuse(name, "the existing database volume needs a data transfer"))?;
            let resource = format!("db-{}", hex::encode(&hmac_sha256::Hash::hash(format!("{backend}/{}/{name}", environment.id.name()).as_bytes())[..12]));
            let version = instance.placed.major.map(|major| major.to_string());
            let request = NativeReceipt::ProviderOperation { locator: resource.clone(), operation: serde_json::to_value((provider, &version))? };
            let servers = accounts.database_servers(&resource, provider)?;
            let managed = Cluster { name, settings: settings(&resource, provider, version.as_deref()), servers: &servers };
            let (cluster, attempt) = managed.acquire(claim, revision, &request).await?;
            let cluster = managed.resize(cluster, attempt, claim, revision, &request).await?;
            let (host, port, pools) = managed.share(instance, &cluster.id, attempt, claim, bound).await?;
            Ok::<_, DeploymentError>(HostedEndpoint { host, port, pool: Some(PostgresPool::Named(pools)), reader: None, region: Some(cluster.region), tls: Tls::Require })
        };
        match timeout_at(deadline, apply).await.unwrap_or_else(|_| Err(refuse(name, "the hosted database did not converge before the deadline"))) {
            Ok(endpoint) => drop(endpoints.insert(name.clone(), endpoint)),
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(error) => failures.push((name.clone(), error)),
        }
    }
    Ok((endpoints, failures))
}

pub(crate) async fn repair(accounts: &Accounts, claim: &mut Claim<'_, Deployed>, id: &OperationId) -> Result<bool, DeploymentError> {
    let Some(entry) = claim.state().journal().get(id).filter(|entry| entry.outcome().is_none()) else { return Ok(false) };
    let Some((resource, provider, version)) = request(entry)? else { return Ok(false) };
    let Some(cluster) = find(accounts, claim.state(), &id.target).await?.filter(|cluster| cluster.ready) else { return Ok(false) };
    let reached = id.action == OperationAction::Create || settings(&resource, &provider, version.as_deref()).matches_capacity(&cluster);
    if reached {
        claim.complete(id, evidence(&cluster)?, Timestamp::now()).await?;
    }
    Ok(reached)
}

pub(crate) async fn find(accounts: &Accounts, state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<Server>, DeploymentError> {
    let Some((servers, request, id)) = recorded(accounts, state, target)? else { return Ok(None) };
    match id {
        Some(id) => Ok(servers.read(&id).await?),
        None => Ok(servers.list().await?.into_iter().find(|server| server.name == request.0)),
    }
}

pub(crate) async fn remove(accounts: &Accounts, target: &OperationTarget, claim: &mut Claim<'_, Deployed>, (revision, deadline): (Revision, Instant)) -> Result<OperationId, DeploymentError> {
    let held = recorded(accounts, claim.state(), target)?;
    let found = find(accounts, claim.state(), target).await?;
    let run = &mut Provisioning { claim, revision, deadline: Some(deadline) };
    let steps = Steps::of(
        async |_| match (&held, &found) {
            (Some((servers, ..)), Some(found)) => Ok(servers.read(&found.id).await?),
            _ => Ok(None),
        },
        |found, _| found.is_none(),
        async |live, _| {
            if let Some(((servers, (_, owner), _), server)) = held.as_ref().zip(live) {
                servers.delete(&server.id, *owner).await?;
            }
            Ok(submission(None, None))
        },
        async |_| Ok(Progress::Finished),
    );
    run.retire(target, steps).await
}

fn recorded(accounts: &Accounts, state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<(Servers, (String, Uuid), Option<String>)>, DeploymentError> {
    let Some((_, entry)) = creation(state, target) else { return Ok(None) };
    let Some((name, provider, _)) = request(entry)? else { return Ok(None) };
    let cluster = cluster_receipt(entry)?.map(|cluster| cluster.id);
    Ok(Some((accounts.database_servers(&name, &provider)?, (name, entry.request()), cluster)))
}

pub(crate) fn request(entry: &Operation) -> Result<Option<(String, Postgres, Option<String>)>, DeploymentError> {
    let Some(NativeReceipt::ProviderOperation { locator, operation }) = requested(entry) else { return Ok(None) };
    let (provider, version) = serde_path_to_error::deserialize(operation)?;
    Ok(Some((locator.clone(), provider, version)))
}

fn settings<'settings>(resource: &'settings str, provider: &'settings Postgres, version: Option<&'settings str>) -> ServerSpec<'settings> {
    ServerSpec { name: resource, engine: Engine::Postgres, version, size: &provider.size, nodes: NonZero::<u32>::MIN, network: None, storage_bytes: None }
}

async fn accepted<T>(claim: &mut Claim<'_, Deployed>, operation: &OperationId, outcome: Result<T, zirbana_accounts::ProviderError>) -> Result<T, DeploymentError> {
    if let Some(error) = outcome.as_ref().err().filter(|error| error.rejected()) {
        claim.finish(operation, OperationOutcome::Rejected { reason: error.to_string() }, Timestamp::now()).await?;
    }
    Ok(outcome?)
}

fn creation<'state>(state: &'state Snapshot<Deployed>, target: &OperationTarget) -> Option<(&'state OperationId, &'state Operation)> {
    state.journal().latest_where(target, |id, operation| id.action == OperationAction::Create && !matches!(operation.outcome(), Some(OperationOutcome::Rejected { .. })))
}

fn requested(operation: &Operation) -> Option<&NativeReceipt> { operation.receipts().iter().rev().find(|receipt| matches!(receipt, NativeReceipt::ProviderOperation { .. })) }

fn endpoint(name: &Name, Endpoint { host, port, .. }: &Endpoint) -> Result<(Host<String>, NonZero<u16>), DeploymentError> {
    let port = NonZero::new(*port).ok_or_else(|| refuse(name, "the database service provided no TCP port"))?;
    let host = match host.parse() {
        Ok(IpAddr::V4(address)) => Host::Ipv4(address),
        Ok(IpAddr::V6(address)) => Host::Ipv6(address),
        Err(_) => Host::parse(host).map_err(|source| refuse(name, source.to_string()))?,
    };
    Ok((host, port))
}

fn cluster_receipt(operation: &Operation) -> Result<Option<Server>, DeploymentError> {
    Ok(operation.receipts().iter().rev().find_map(|receipt| receipt.provider_data().transpose()).transpose()?.map(|(_, cluster)| cluster))
}

fn evidence(server: &Server) -> Result<NativeReceipt, DeploymentError> { Ok(NativeReceipt::ProviderAllocation { identity: server.id.clone(), receipt: serde_json::to_value(server)? }) }

fn refuse(name: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: name.clone(), reason: reason.into() } }
