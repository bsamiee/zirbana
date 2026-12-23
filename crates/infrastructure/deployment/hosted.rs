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
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::provider::digitalocean::Postgres;
use zirbana::service::Form;
use zirbana_managed_databases::connection_pools::PoolSpec;
use zirbana_managed_databases::connection_pools::digitalocean::ConnectionPools;
use zirbana_managed_databases::servers::digitalocean::Servers;
use zirbana_managed_databases::servers::{Connection, Endpoint, Engine, Server, ServerSpec};
use zirbana_placement::catalog::Generated;
use zirbana_placement::catalog::postgres::{EngineRole, IDLE_IN_TRANSACTION, engine_role};
use zirbana_placement::connection::{HostedEndpoint, NamedPool, PostgresPool, Tls};
use zirbana_placement::services::{Hosting, Instance, Placed, ShareKind};
use zirbana_postgres::databases::ApplyError;
use zirbana_postgres::{DatabaseSpec, Endpoints};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use crate::accounts::Accounts;
use crate::record::{CredentialKind, Deployed, draw_credentials};
use crate::services::postgres::DatabaseRequest;
use crate::shares::{credentials, postgres_server, raised, recorded_roles, refused};
use crate::{DeploymentError, DriverError};

// --- [PLACEMENT] -----------------------------------------------------------------------

pub(crate) fn unsupported<Machine>(instance: &Instance<Placed<Machine>>) -> Option<String> {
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
    instances: &[Instance<Placed>],
    accounts: &Accounts,
    revision: Revision,
    claim: &mut Claim<'_, Deployed>,
    (bound, deadline): (NonZero<usize>, Instant),
) -> Result<(BTreeMap<Name, HostedEndpoint>, Vec<(Name, DeploymentError)>), DeploymentError> {
    let mut endpoints = BTreeMap::new();
    let mut failures = Vec::new();
    for instance in instances.iter().filter(|instance| matches!(instance.placed.form, Hosting::Provider(_))) {
        let name = instance.name();
        let apply = async {
            let Hosting::Provider(Form::DigitaloceanPostgres(provider)) = &instance.placed.form else {
                return Err(refuse(name, unsupported(instance).unwrap_or_default()));
            };
            unsupported(instance).map_or(Ok(()), |reason| Err(refuse(name, reason)))?;
            (instance.shares.is_empty() || !claim.state().contents.volumes.contains_key(name)).ok_or_else(|| refuse(name, "the existing database volume needs a data transfer"))?;
            let resource = format!("db-{}", hex::encode(&hmac_sha256::Hash::hash(format!("{backend}/{}/{name}", environment.id.name()).as_bytes())[..12]));
            let version = instance.placed.major.map(|major| major.to_string());
            let settings = postgres(&resource, provider, version.as_deref());
            let request = NativeReceipt::ProviderOperation { locator: resource.clone(), operation: serde_json::to_value((provider, &version))? };
            let servers = accounts.database_servers(&resource, provider)?;
            let target = OperationTarget::ManagedDatabase(name.clone());
            let current_create = OperationId { revision, target: target.clone(), action: OperationAction::Create };
            let prior = claim
                .state()
                .journal()
                .current(&target)
                .and_then(|_| {
                    claim.state().journal().latest_where(&target, |id, operation| id.action == OperationAction::Create && !matches!(operation.outcome(), Some(OperationOutcome::Rejected { .. })))
                })
                .map(|(id, operation)| (id.clone(), cluster_receipt(operation), operation.outcome() == Some(&OperationOutcome::Applied), operation.request()));
            let (operation, attempt, held, settled) = match prior {
                None => {
                    if let Some(OperationOutcome::Rejected { reason }) = claim.state().journal().get(&current_create).and_then(Operation::outcome) {
                        return Err(refuse(name, reason));
                    }
                    let attempt = claim.dispatch(&current_create, Timestamp::now(), None, request.clone()).await?;
                    (current_create, attempt, None, false)
                }
                Some((id, held, settled, attempt)) => {
                    let held = held?;
                    claim.require_current().await?;
                    (id, attempt, held, settled)
                }
            };
            let cluster = match (held, servers.find(&settings, attempt).await?) {
                (Some(held), Some(found)) if held.id == found.id => found,
                (None, Some(found)) => {
                    claim.receive(&operation, evidence(&found)?).await?;
                    found
                }
                (None, None) if !settled => match servers.create(&settings, attempt).await {
                    Ok(created) => {
                        claim.receive(&operation, evidence(&created)?).await?;
                        created
                    }
                    Err(error) if error.rejected() => {
                        claim.finish(&operation, OperationOutcome::Rejected { reason: error.to_string() }, Timestamp::now()).await?;
                        return Err(error.into());
                    }
                    Err(error) => return Err(error.into()),
                },
                _ => return Err(refuse(name, "the recorded provider request has no matching database cluster")),
            };
            let mut pending_resize = match claim.state().journal().unsettled_for(&target, OperationAction::Resize) {
                Some((id, entry)) => {
                    let mismatched = entry.receipts().iter().rev().find_map(|receipt| match receipt {
                        NativeReceipt::ProviderOperation { .. } => Some(receipt != &request),
                        _ => None,
                    });
                    if mismatched == Some(true) {
                        return Err(refuse(name, "a resize operation is already pending for a different database configuration"));
                    }
                    Some((id.clone(), false))
                }
                None => None,
            };
            let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().build();
            let mut created = settled;
            let cluster = if cluster.ready && settings.matches_capacity(&cluster) {
                cluster
            } else {
                let mut current = cluster;
                loop {
                    if current.ready && settings.matches_capacity(&current) {
                        break current;
                    }
                    if current.ready {
                        if !created {
                            claim.complete(&operation, evidence(&current)?, Timestamp::now()).await?;
                            created = true;
                        }
                        if pending_resize.is_none() {
                            let resize = OperationId { revision, target: target.clone(), action: OperationAction::Resize };
                            match claim.state().journal().get(&resize).and_then(Operation::outcome) {
                                Some(OperationOutcome::Rejected { reason }) => return Err(refuse(name, reason)),
                                Some(OperationOutcome::Applied) => return Err(refuse(name, "the recorded resize completed without reaching the requested capacity")),
                                None => (),
                            }
                            claim.dispatch(&resize, Timestamp::now(), None, request.clone()).await?;
                            pending_resize = Some((resize, false));
                        }
                        if let Some((resize, submitted)) = pending_resize.as_mut()
                            && !*submitted
                        {
                            claim.receive(resize, evidence(&current)?).await?;
                            if let Err(error) = servers.update(&current.id, &settings, attempt).await {
                                if error.rejected() {
                                    claim.finish(resize, OperationOutcome::Rejected { reason: error.to_string() }, Timestamp::now()).await?;
                                }
                                return Err(error.into());
                            }
                            *submitted = true;
                        }
                    }
                    let delay = delays.next().ok_or_else(|| refuse(name, "the cluster did not become ready"))?;
                    sleep(delay).await;
                    if let Some(observed) = servers.find(&settings, attempt).await? {
                        (observed.id == current.id).ok_or_else(|| refuse(name, "the provider returned a different database cluster"))?;
                        current = observed;
                    }
                }
            };
            if !created {
                claim.complete(&operation, evidence(&cluster)?, Timestamp::now()).await?;
            }
            if let Some((resize, _)) = pending_resize {
                claim.complete(&resize, evidence(&cluster)?, Timestamp::now()).await?;
            }
            let access = servers.connection(&cluster.id, attempt, false).await?;
            let (host, port) = endpoint(name, &access.endpoint)?;
            let pools = share_databases(instance, &ConnectionPools { servers }, (&cluster.id, attempt), &access, claim, bound).await?;
            Ok::<_, DeploymentError>(HostedEndpoint { host, port, pool: Some(PostgresPool::Named(pools)), reader: None, region: Some(cluster.region), tls: Tls::Require })
        };
        let outcome = timeout_at(deadline, apply).await.map_err(|_| refuse(name, "the hosted database did not converge before the deadline")).and_then(core::convert::identity);
        match outcome {
            Ok(endpoint) => {
                endpoints.insert(name.clone(), endpoint);
            }
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(error) => failures.push((name.clone(), error)),
        }
    }
    Ok((endpoints, failures))
}

async fn share_databases(
    instance: &Instance<Placed>,
    pools: &ConnectionPools,
    (cluster, request): (&str, Uuid),
    access: &Connection,
    claim: &mut Claim<'_, Deployed>,
    bound: NonZero<usize>,
) -> Result<BTreeMap<String, BTreeMap<String, NamedPool>>, DeploymentError> {
    let name = instance.name();
    let logins = instance.shares.iter().flat_map(|share| [share.spelling.clone(), engine_role(&share.spelling, EngineRole::Reader)]).collect::<Vec<_>>();
    if !logins.is_empty() {
        claim
            .update(|state| {
                state.contents.record = draw_credentials(core::mem::take(&mut state.contents.record), name, logins.iter().map(|role| (role.as_str(), CredentialKind::Login)), UnwrapErr(SysRng));
                Ok::<_, DeploymentError>(())
            })
            .await?;
    }
    let Some(record) = claim.state().contents.record.instances.get(name) else { return Ok(BTreeMap::new()) };
    let requests = instance
        .shares
        .iter()
        .filter_map(|share| match &share.kind {
            ShareKind::Database { extensions, settings, limits, .. } =>
                Some(DatabaseRequest { limits: *limits, ..DatabaseRequest::new(&share.owner, &share.spelling, extensions, settings, None, share.replicas) }),
            _ => None,
        })
        .update(|desired| _ = desired.settings.entry(IDLE_IN_TRANSACTION.0.to_owned()).or_insert_with(|| IDLE_IN_TRANSACTION.1.to_owned()))
        .collect::<Vec<_>>();
    let databases = requests.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
    let recorded = recorded_roles(&requests, record);
    let spec = zirbana_postgres::ServerSpec { databases: &databases, logins: &[], recorded: &recorded };
    let (_, port) = endpoint(name, &access.endpoint)?;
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
    let server = postgres_server(endpoints, bound);
    let observed = server.observe(&spec, &credentials(record), None, None).await.map_err(raised)?;
    let planned = spec.plan(&observed, None, bound).map_err(|refusals| refused(&refusals, name, &requests))?;
    let applied = server.apply(&planned.changes, &|role| record.share_secret(role, Generated::Password)).await;
    let failures = applied.into_values().filter_map(|outcome| match outcome.failure {
        Some(ApplyError::Failed { error, .. }) => Some(DriverError::from(error)),
        Some(ApplyError::Blocked { .. }) | None => None,
    });
    NEVec::try_from_vec(failures.collect()).map_or(Ok(()), Err)?;
    for database in recorded.keys().filter(|database| !databases.iter().any(|kept| kept.name == *database)) {
        pools.remove(cluster, request, database, database).await?;
    }
    let sizes = spec.pooled_connections(&observed, bound);
    let shared = databases.iter().map(async |&DatabaseSpec { name: database, .. }| {
        let size = sizes.get(database).and_then(|&connections| NonZero::new(u32::try_from(connections).ok()?)).ok_or_else(|| refuse(name, "invalid pool size"))?;
        let pool = pools.apply(cluster, request, &PoolSpec { database, user: database, size, private: false }).await?;
        let (host, pooled) = endpoint(name, &pool.endpoint)?;
        let password = record.share_secret(database, Generated::Password).ok_or_else(|| refuse(name, format!("database role {database} is unrecorded")))?;
        Endpoints { host: &pool.endpoint.host, server: pooled, ..endpoints }.verify_login(database, password, &pool.database).await?;
        Ok::<_, DeploymentError>((database.to_owned(), BTreeMap::from([(database.to_owned(), NamedPool { host, port: pooled, database: pool.database })])))
    });
    futures::stream::iter(shared).then(core::convert::identity).try_collect().await
}

fn postgres<'settings>(resource: &'settings str, provider: &'settings Postgres, version: Option<&'settings str>) -> ServerSpec<'settings> {
    ServerSpec { name: resource, engine: Engine::Postgres, version, size: &provider.size, nodes: NonZero::<u32>::MIN, network: None, storage_bytes: None }
}

pub(crate) async fn find(accounts: &Accounts, state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<Server>, DeploymentError> {
    let Some((servers, request, id)) = recorded(accounts, state, target)? else { return Ok(None) };
    match id {
        Some(id) => Ok(servers.read(&id).await?),
        None => Ok(servers.list().await?.into_iter().find(|server| server.name == request.0)),
    }
}

pub(crate) async fn remove(accounts: &Accounts, target: &OperationTarget, claim: &mut Claim<'_, Deployed>, (revision, deadline): (Revision, Instant)) -> Result<OperationId, DeploymentError> {
    let found = find(accounts, claim.state(), target).await?;
    let owner = recorded(accounts, claim.state(), target)?;
    let id = crate::network::withdrawn(claim, target, revision).await?;
    claim.intend(&id, Timestamp::now(), None).await?;
    if let Some((found, (servers, (_, owner), _))) = found.zip(owner) {
        let deleting = async {
            let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().build();
            let deleted = servers.delete(&found.id, owner).await;
            crate::network::answered(claim, &id, deleted).await?;
            while servers.read(&found.id).await?.is_some() {
                sleep(delays.next().unwrap_or_default()).await;
            }
            Ok::<_, DeploymentError>(())
        };
        timeout_at(deadline, deleting)
            .await
            .map_err(|_| DeploymentError::Destination { name: target.to_string(), reason: "the provider has not confirmed its removal before the deadline".to_owned() })??;
    }
    claim.complete(&id, NativeReceipt::Removed, Timestamp::now()).await?;
    Ok(id)
}

fn recorded(accounts: &Accounts, state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<(Servers, (String, Uuid), Option<String>)>, DeploymentError> {
    let Some((_, entry)) = state.journal().latest_where(target, |id, entry| id.action == OperationAction::Create && !matches!(entry.outcome(), Some(OperationOutcome::Rejected { .. }))) else {
        return Ok(None);
    };
    let Some((name, provider, _)) = request(entry)? else { return Ok(None) };
    let cluster = cluster_receipt(entry)?.map(|cluster| cluster.id);
    Ok(Some((accounts.database_servers(&name, &provider)?, (name, entry.request()), cluster)))
}

pub(crate) fn request(entry: &Operation) -> Result<Option<(String, Postgres, Option<String>)>, DeploymentError> {
    let stated = entry.receipts().iter().rev().find_map(|receipt| match receipt {
        NativeReceipt::ProviderOperation { locator, operation } => Some((locator, operation)),
        _ => None,
    });
    let Some((locator, operation)) = stated else { return Ok(None) };
    let (provider, version) = serde_path_to_error::deserialize(operation)?;
    Ok(Some((locator.clone(), provider, version)))
}

pub(crate) async fn repair(accounts: &Accounts, claim: &mut Claim<'_, Deployed>, id: &OperationId) -> Result<bool, DeploymentError> {
    let Some(entry) = claim.state().journal().get(id).filter(|entry| entry.outcome().is_none()) else { return Ok(false) };
    let Some((name, provider, version)) = request(entry)? else { return Ok(false) };
    let origin = match id.action {
        OperationAction::Create => entry,
        _ => match claim
            .state()
            .journal()
            .latest_where(&id.target, |prior, operation| prior.action == OperationAction::Create && !matches!(operation.outcome(), Some(OperationOutcome::Rejected { .. })))
        {
            Some((_, origin)) => origin,
            None => return Ok(false),
        },
    };
    let settings = postgres(&name, &provider, version.as_deref());
    let servers = accounts.database_servers(&name, &provider)?;
    let expected = cluster_receipt(origin)?;
    let observed = servers
        .find(&settings, origin.request())
        .await?
        .filter(|cluster| cluster.ready && expected.as_ref().is_none_or(|expected| expected.id == cluster.id) && (id.action == OperationAction::Create || settings.matches_capacity(cluster)));
    match observed {
        Some(cluster) => {
            claim.complete(id, evidence(&cluster)?, Timestamp::now()).await?;
            Ok(true)
        }
        None => Ok(false),
    }
}

fn endpoint(name: &Name, Endpoint { host, port, .. }: &Endpoint) -> Result<(url::Host<String>, NonZero<u16>), DeploymentError> {
    let port = NonZero::new(*port).ok_or_else(|| refuse(name, "the database service provided no TCP port"))?;
    let authority = match host.parse::<core::net::Ipv6Addr>() {
        Ok(address) => format!("[{address}]:{port}"),
        Err(_) => format!("{host}:{port}"),
    };
    let url = reqwest::Url::parse(&format!("https://{authority}")).map_err(|source| refuse(name, source.to_string()))?;
    let parsed = url.host().map(|value| value.to_owned()).ok_or_else(|| refuse(name, "the database service returned an invalid endpoint"))?;
    Ok((parsed, port))
}

fn cluster_receipt(operation: &Operation) -> Result<Option<Server>, DeploymentError> {
    operation.receipts().iter().rev().find_map(|receipt| receipt.provider_data().transpose()).transpose().map(|held| held.map(|(_, cluster)| cluster)).map_err(DeploymentError::from)
}

fn evidence(server: &Server) -> Result<NativeReceipt, DeploymentError> { Ok(NativeReceipt::ProviderAllocation { identity: server.id.clone(), receipt: serde_json::to_value(server)? }) }

fn refuse(name: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: name.clone(), reason: reason.into() } }
