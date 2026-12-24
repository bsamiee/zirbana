use core::num::NonZero;

use async_trait::async_trait;
use aws_sdk_rds::Client;
use aws_sdk_rds::types::{DbInstance, Filter, Tag};
use aws_smithy_types::DateTime;
use bytesize::GIB;
use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use secrecy::ExposeSecret;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, items, read_error, write_error};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Submission, Supplier, http};

use super::{Access, Backup, Capacity, Change, Connection, Endpoint, Engine, Login, Request, Restore, Role, Server, Source, is_standby, reachable};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

const AUTHORITIES: &str = "https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Server> for Account {
    fn list(&self) -> Discovery<'_, Server> { servers(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Server>>, ProviderError> {
        let id = if let Lookup::Id(id) = lookup { Some(id) } else { None };
        lookup.select(PROVIDER, servers(self, id)).await
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let client = Client::new(self.config());
        (request.engine == Engine::Postgres).ok_or_else(|| PROVIDER.refuse(request.engine, Refusal::Unsupported("RDS runs no such engine")))?;
        let (groups, standby, storage) = (security_groups(request.sources)?, is_standby(request.capacity, PROVIDER)?, storage(request.capacity)?);
        macro_rules! submit {
            ($call:expr, $operation:literal) => {{
                let call = $call.db_instance_class(&request.capacity.size).multi_az(standby).publicly_accessible(request.network.is_none()).tags(tag(owner));
                let call = call.set_db_subnet_group_name(request.network.map(|network| network.id.clone())).set_vpc_security_group_ids((!groups.is_empty()).then_some(groups));
                call.send().await.map(drop).map_err(write_error($operation))
            }};
        }
        match request.restore {
            None => {
                let call = client.create_db_instance().db_instance_identifier(request.name).engine("postgres").set_engine_version(request.version.map(str::to_owned));
                let call = call.allocated_storage(storage.unwrap_or(20)).storage_type("gp3").storage_encrypted(true).copy_tags_to_snapshot(true);
                let call = match request.administrator {
                    Some(Login { user, password }) => call.master_username(user).master_user_password(password.expose_secret()),
                    None => call.master_username("administrator").manage_master_user_password(true),
                };
                submit!(call, "create the RDS instance")
            }
            Some(Restore::Backup { backup, .. }) => {
                let call = client.restore_db_instance_from_db_snapshot().db_instance_identifier(request.name).db_snapshot_identifier(backup);
                submit!(call.set_allocated_storage(storage), "restore the RDS snapshot")
            }
            Some(Restore::Time { server, at }) => {
                let call = client.restore_db_instance_to_point_in_time().source_db_instance_identifier(server).target_db_instance_identifier(request.name);
                submit!(call.set_allocated_storage(storage).restore_time(DateTime::from_secs(at.as_second())), "restore the RDS instance to a time")
            }
        }
        .map(|()| Submission::new(request.name, None))
    }

    async fn mark(&self, found: &Observation<Server>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (client, id) = (Client::new(&self.at(&found.location)), &found.identity.id);
        let answer = client.describe_db_instances().db_instance_identifier(id).send().await.map_err(read_error("read the RDS instance"))?;
        let arn = answer.db_instances().first().and_then(DbInstance::db_instance_arn).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        client.add_tags_to_resource().resource_name(arn).tags(tag(owner)).send().await.map(|_| None).map_err(write_error("tag the RDS instance with its owner"))
    }

    async fn apply(&self, found: &Observation<Server>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = Client::new(&self.at(&found.location)).modify_db_instance().db_instance_identifier(&found.identity.id).apply_immediately(true);
        let call = match change {
            Change::Resize(capacity) => {
                let grows = capacity.storage_bytes > found.observed.capacity.as_ref().and_then(|held| held.storage_bytes);
                call.db_instance_class(&capacity.size).multi_az(is_standby(capacity, PROVIDER)?).set_allocated_storage(storage(capacity)?.filter(|_| grows))
            }
            Change::Admit(sources) => call.set_vpc_security_group_ids(Some(security_groups(sources)?)),
        };
        call.send().await.map(|_| None).map_err(write_error("change the RDS instance"))
    }

    async fn delete(&self, found: &Observation<Server>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = Client::new(&self.at(&found.location)).delete_db_instance().db_instance_identifier(&found.identity.id);
        call.final_db_snapshot_identifier(format!("final-{}", request.simple())).send().await.map(|_| None).map_err(write_error("delete the RDS instance"))
    }
}

#[async_trait]
impl Access for Account {
    async fn connection(&self, server: &Observation<Server>, private: bool) -> Result<Connection, ProviderError> {
        let endpoint = reachable(server, PROVIDER, private)?;
        let bundle = http::client()?.get(AUTHORITIES).send().await.and_then(reqwest::Response::error_for_status).map_err(ProviderError::Client)?;
        Ok(Connection { endpoint, login: None, database: Some("postgres".to_owned()), authority: Some(bundle.text().await.map_err(ProviderError::Client)?) })
    }

    async fn backups(&self, server: &Observation<Server>) -> Result<Vec<Backup>, ProviderError> {
        let snapshots = Client::new(&self.at(&server.location)).describe_db_snapshots().db_instance_identifier(&server.identity.id).into_paginator().items().send();
        let described = items(snapshots, "list the RDS snapshots").try_filter_map(async |snapshot| {
            Ok(snapshot.db_snapshot_identifier.clone().map(|id| Backup {
                id,
                created_at: snapshot.snapshot_create_time().and_then(|at| Timestamp::from_second(at.secs()).ok()),
                bytes: snapshot.allocated_storage().and_then(|size| u64::try_from(size).ok()?.checked_mul(GIB)),
                ready: snapshot.status() == Some("available"),
            }))
        });
        described.try_collect().await
    }
}

fn servers<'scope>(account: &'scope Account, id: Option<&str>) -> Discovery<'scope, Server> {
    let filters = [("engine", Some("postgres")), ("db-instance-id", id)].into_iter().filter_map(|(name, value)| Some(Filter::builder().name(name).values(value?).build())).collect::<Vec<_>>();
    account.discover(move |config| {
        let rows = Client::new(&config).describe_db_instances().set_filters(Some(filters.clone())).into_paginator().items().send();
        items(rows, "list the RDS instances").map(|native| describe(&native?)).boxed()
    })
}

fn describe(native: &DbInstance) -> Result<Observation<Server>, ProviderError> {
    let missing = || ProviderError::incomplete(PROVIDER, native.db_instance_identifier().unwrap_or("an RDS instance"));
    let (id, immutable) = native.db_instance_identifier().zip(native.dbi_resource_id()).ok_or_else(missing)?;
    let is_replica = [native.read_replica_source_db_instance_identifier(), native.read_replica_source_db_cluster_identifier()].into_iter().flatten().any(|source| !source.is_empty());
    let role = if is_replica { Role::Replica } else { Role::Primary };
    let endpoint = native.endpoint().and_then(|endpoint| {
        let host = endpoint.address().filter(|address| !address.is_empty())?.to_owned();
        let port = u16::try_from(endpoint.port()?).ok().filter(|&port| port > 0)?;
        Some(Endpoint { host, port, role, private: native.publicly_accessible().map(|public| !public), tls: None })
    });
    let nodes = if native.multi_az() == Some(true) { const { NonZero::new(2).unwrap() } } else { NonZero::<u32>::MIN };
    let capacity = native.db_instance_class().map(|size| Capacity {
        size: size.to_owned(),
        nodes,
        storage_bytes: native.allocated_storage().and_then(|held| u64::try_from(held).ok()?.checked_mul(GIB)).and_then(NonZero::new),
    });
    let is_failed =
        native.db_instance_status().is_some_and(|status| matches!(status, "failed" | "restore-error" | "storage-full") || status.starts_with("incompatible-") || status.starts_with("inaccessible-"));
    let observed = Server {
        engine: Engine::Postgres,
        version: native.engine_version().map(str::to_owned),
        capacity,
        state: native.db_instance_status().map(str::to_owned),
        role,
        network: native.db_subnet_group().and_then(|group| group.db_subnet_group_name()).map(str::to_owned),
        sources: Some(native.vpc_security_groups().iter().filter_map(|group| Some(Source::SecurityGroup(group.vpc_security_group_id()?.to_owned()))).collect()),
        endpoints: endpoint.into_iter().collect(),
        connection_name: None,
    };
    let owner = Owner::among(native.tag_list().iter().filter_map(|tag| tag.key().zip(tag.value())));
    Ok(Observation {
        name: Some(id.to_owned()),
        location: Location { region: None, zone: native.availability_zone().map(str::to_owned) },
        failure: is_failed.then(|| format!("the RDS instance is {}", native.db_instance_status().unwrap_or_default())),
        ..Observation::new(id, immutable, owner, native.db_instance_status() == Some("available"), observed)
    })
}

fn tag(owner: Uuid) -> Tag { Tag::builder().key(Owner::KEY).value(owner.to_string()).build() }

fn storage(capacity: &Capacity) -> Result<Option<i32>, ProviderError> {
    capacity.storage_bytes.map(|bytes| i32::try_from(bytes.get().div_ceil(GIB))).transpose().map_err(ProviderError::sdk(PROVIDER, "represent the storage size in GiB"))
}

fn security_groups(sources: &std::collections::BTreeSet<Source>) -> Result<Vec<String>, ProviderError> {
    let of = |source: &Source| match source {
        Source::SecurityGroup(id) => Ok(id.clone()),
        source => Err(PROVIDER.refuse(source, Refusal::Unsupported("RDS admits the members of its security groups"))),
    };
    sources.iter().map(of).collect()
}
