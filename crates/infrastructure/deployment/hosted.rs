use core::num::NonZero;
use std::collections::BTreeMap;

use backon::{BackoffBuilder, ExponentialBuilder};
use jiff::Timestamp;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tokio::time::{Instant, sleep, timeout_at};
use zirbana::catalog::postgres::{EngineRole, engine_role};
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::provider::Form;
use zirbana::provider::digitalocean::Postgres;
use zirbana::secret::Generated;
use zirbana_placement::connection::{HostedEndpoint, NamedPool, PostgresPool, Tls};
use zirbana_placement::services::{Hosting, Instance, Placed, ShareKind};
use zirbana_shares::postgres::server::Hosted;
use zirbana_state::environment::Claim;
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::record::{CredentialKind, draw_credentials};
use zirbana_state::unit::Revision;
use zirbana_vendors::account::Accounts;
use zirbana_vendors::database::{Cluster, ClusterSpec, Endpoint, Engine, PoolSpec};

use crate::DeploymentError;

// --- [PLACEMENT] -----------------------------------------------------------------------

pub(crate) fn unsupported<Machine>(instance: &Instance<Placed<Machine>>) -> Option<String> {
    match &instance.placed.form {
        Hosting::Machine { .. } => None,
        Hosting::Vendor(Form::DigitaloceanPostgres(_)) if instance.placed.r#move.is_some() =>
            Some(format!("{} needs a supported data transfer before changing its PostgreSQL placement", instance.name())),
        Hosting::Vendor(Form::DigitaloceanPostgres(_)) => instance.shares.iter().find_map(|share| match &share.kind {
            ShareKind::Database { extensions, settings, structure, queues, streams }
                if extensions.is_empty() && settings.is_empty() && structure.is_none() && queues.is_empty() && streams.is_empty() =>
                None,
            _ => Some(format!("{} cannot reconcile the schema, roles, or work declared for {} on managed PostgreSQL", instance.name(), share.owner)),
        }),
        Hosting::Vendor(form) => Some(format!("{} requires hosted provisioning for {form}", instance.name())),
    }
}

pub(crate) async fn reconcile(
    backend: &Name,
    environment: &Environment,
    instances: &[Instance<Placed>],
    accounts: &Accounts,
    revision: Revision,
    claim: &mut Claim<'_>,
    deadline: Instant,
) -> Result<(BTreeMap<Name, HostedEndpoint>, Vec<(Name, DeploymentError)>), DeploymentError> {
    let mut endpoints = BTreeMap::new();
    let mut failures = Vec::new();
    for instance in instances.iter().filter(|instance| matches!(instance.placed.form, Hosting::Vendor(_))) {
        let name = instance.name();
        let apply = async {
            let Hosting::Vendor(Form::DigitaloceanPostgres(provider)) = &instance.placed.form else {
                return Err(refuse(name, unsupported(instance).unwrap_or_default()));
            };
            unsupported(instance).map_or(Ok(()), |reason| Err(refuse(name, reason)))?;
            (instance.shares.is_empty() || !claim.state().volumes.contains_key(name)).ok_or_else(|| refuse(name, "the existing database volume needs a data transfer"))?;
            let resource = format!("db-{}", hex::encode(&hmac_sha256::Hash::hash(format!("{backend}/{}/{name}", environment.id.name()).as_bytes())[..12]));
            let version = instance.placed.major.map(|major| major.to_string());
            let settings = postgres(&resource, provider, version.as_deref());
            let request = NativeReceipt::ProviderOperation { locator: resource.clone(), operation: serde_json::to_value((provider, &version))? };
            let account = accounts.scope(provider.credential.as_ref());
            let target = OperationTarget::ManagedDatabase(name.clone());
            let current_create = OperationId { revision, target: target.clone(), action: OperationAction::Create };
            let prior = claim
                .state()
                .journal()
                .latest_where(&target, |id, operation| id.action == OperationAction::Create && !matches!(operation.outcome(), Some(OperationOutcome::Rejected { .. })))
                .map(|(id, operation)| (id.clone(), cluster_receipt(operation), operation.outcome() == Some(&OperationOutcome::Applied), operation.request()));
            let (operation, attempt, fresh, held, settled) = match prior {
                None => {
                    if let Some(OperationOutcome::Rejected { reason }) = claim.state().journal().get(&current_create).and_then(Operation::outcome) {
                        return Err(refuse(name, reason));
                    }
                    let attempt = claim.dispatch(&current_create, Timestamp::now(), None, request.clone()).await?;
                    (current_create, attempt, true, None, false)
                }
                Some((id, held, settled, attempt)) => {
                    let held = held?;
                    claim.require_current().await?;
                    (id, attempt, false, held, settled)
                }
            };
            let cluster = match (held, settings.observe(&account, attempt).await?) {
                (Some(held), Some(found)) if held.id == found.id => found,
                (None, Some(found)) => {
                    claim.receive(&operation, evidence(&found)?).await?;
                    found
                }
                (None, None) if fresh => match settings.create(&account, attempt).await {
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
                    let submitted = entry.receipts().iter().any(|receipt| matches!(receipt, NativeReceipt::ProviderAllocation { .. }));
                    Some((id.clone(), submitted))
                }
                None => None,
            };
            let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().build();
            let capacity = |current: &Cluster| current.size.as_deref() == Some(settings.size) && current.num_nodes == Some(settings.nodes);
            let mut created = settled;
            let cluster = if cluster.ready() && capacity(&cluster) {
                cluster
            } else {
                let mut current = cluster;
                loop {
                    if current.ready() && capacity(&current) {
                        break current;
                    }
                    if current.ready() {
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
                            if let Err(error) = settings.resize(&account, &current, attempt).await {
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
                    if let Some(observed) = settings.observe(&account, attempt).await? {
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
            let access = settings.connection(&account, &cluster, attempt, false).await?;
            let (host, port) = endpoint(name, &access.endpoint)?;
            let mut pools = BTreeMap::new();
            if !instance.shares.is_empty() {
                let maintenance = access.database.as_deref().ok_or_else(|| refuse(name, "the provider supplied no maintenance database"))?;
                let database = Hosted::new(&access.endpoint.host, port, &access.user, &access.password, maintenance)?;
                let logins = instance.shares.iter().flat_map(|share| [share.spelling.clone(), engine_role(&share.spelling, EngineRole::Reader)]).collect::<Vec<_>>();
                claim
                    .update(|state| {
                        state.record = draw_credentials(core::mem::take(&mut state.record), name, logins.iter().map(|role| (role.as_str(), CredentialKind::Login)), UnwrapErr(SysRng));
                        Ok::<_, DeploymentError>(())
                    })
                    .await?;
                let stored = claim.state().record.instances.get(name).ok_or_else(|| refuse(name, "the database credentials were not recorded"))?;
                let available = u32::try_from(database.pool_capacity().await?).map_err(|error| refuse(name, error.to_string()))?;
                let demand = instance
                    .shares
                    .iter()
                    .try_fold(0_u32, |total, share| u32::try_from(share.replicas.max(1)).ok().and_then(|next| total.checked_add(next)))
                    .ok_or_else(|| refuse(name, "connection demand exceeds PostgreSQL capacity"))?;
                (demand <= available).ok_or_else(|| refuse(name, format!("{demand} connections requested, {available} available")))?;
                for share in &instance.shares {
                    let password = |role: &str| stored.share_secret(role, Generated::Password).ok_or_else(|| refuse(name, format!("database role {role} is unrecorded")));
                    let writer = password(&share.spelling)?;
                    database.reconcile(&share.spelling, writer, password(&engine_role(&share.spelling, EngineRole::Reader))?).await?;
                    let size = u32::try_from(share.replicas.max(1)).ok().and_then(NonZero::new).ok_or_else(|| refuse(name, "invalid pool size"))?;
                    let (native, pooled) = settings.pool(&account, &cluster, attempt, PoolSpec { database: &share.spelling, user: &share.spelling, size, private: false }).await?;
                    let (pool_host, pool_port) = endpoint(name, &native)?;
                    database.pooled(&native.host, pool_port, &pooled, &share.spelling, writer).await?;
                    pools.insert(share.spelling.clone(), BTreeMap::from([(share.spelling.clone(), NamedPool { host: pool_host, port: pool_port, database: pooled })]));
                }
            }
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

fn postgres<'settings>(resource: &'settings str, provider: &'settings Postgres, version: Option<&'settings str>) -> ClusterSpec<'settings> {
    ClusterSpec { name: resource, region: &provider.region, size: &provider.size, engine: Engine::Postgres, version, nodes: NonZero::<u32>::MIN, network: None, storage_mib: None }
}

pub(crate) async fn repair(accounts: &Accounts, claim: &mut Claim<'_>, id: &OperationId) -> Result<bool, DeploymentError> {
    let Some(entry) = claim.state().journal().get(id).filter(|entry| entry.outcome().is_none()) else { return Ok(false) };
    let Some((name, provider, version)) = entry
        .receipts()
        .iter()
        .rev()
        .find_map(|receipt| match receipt {
            NativeReceipt::ProviderOperation { locator, operation } =>
                Some(serde_path_to_error::deserialize::<_, (Postgres, Option<String>)>(operation).map(|(provider, version)| (locator, provider, version))),
            _ => None,
        })
        .transpose()?
    else {
        return Ok(false);
    };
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
    let settings = postgres(name, &provider, version.as_deref());
    let account = accounts.scope(provider.credential.as_ref());
    let expected = cluster_receipt(origin)?;
    let observed = settings.observe(&account, origin.request()).await?.filter(|cluster| {
        cluster.ready()
            && expected.as_ref().is_none_or(|expected| expected.id == cluster.id)
            && (id.action == OperationAction::Create || cluster.size.as_deref() == Some(settings.size) && cluster.num_nodes == Some(settings.nodes))
    });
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

fn cluster_receipt(operation: &Operation) -> Result<Option<Cluster>, DeploymentError> {
    operation.receipts().iter().rev().find_map(|receipt| receipt.provider_data().transpose()).transpose().map(|held| held.map(|(_, cluster)| cluster)).map_err(DeploymentError::from)
}

fn evidence(cluster: &Cluster) -> Result<NativeReceipt, DeploymentError> { Ok(NativeReceipt::ProviderAllocation { identity: cluster.id.to_string(), receipt: serde_json::to_value(cluster)? }) }

fn refuse(name: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: name.clone(), reason: reason.into() } }
