use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_rds::Client;
use aws_sdk_rds::config::Builder;
use aws_sdk_rds::primitives::DateTime;
use aws_sdk_rds::types::{DbInstance, DbSnapshot, Filter, Tag};
use aws_smithy_types_convert::date_time::DateTimeExt;
use futures::future::{OptionFuture, join};
use futures::{StreamExt, TryStreamExt};
use reqwest::{Method, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, home_region, items, read_error, write_error};
use zirbana_accounts::aws_sdk::ThrottledAlone;
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Scope, Submission, Supplier, http, present};

use super::{Access, Backup, Capacity, Change, Connection, Endpoint, Engine, Login, Origin, Request, Role, Server, Source, State, check_engine, has_standby, reachable};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Secret {
    username: String,
    password: SecretString,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Server> for Account {
    fn list(&self) -> Discovery<'_, Server> { servers(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Server>>, ProviderError> {
        let filters = if let Lookup::Id(id) = lookup { Some(vec![filter("db-instance-id", id)]) } else { None };
        lookup.select(PROVIDER, servers(self, filters)).await
    }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        check_engine(&request, PROVIDER)?;
        let Request { name, origin, capacity, network, sources, .. } = request;
        let (client, zone) = (writer(self, self.location()), self.location().zone.clone());
        let storage = capacity.storage_bytes.map(|bytes| PROVIDER.gibibytes(bytes)).transpose()?;
        let (standby, groups) = (has_standby(capacity, PROVIDER)?, sources.map(security_groups).transpose()?);
        macro_rules! submit {
            ($call:expr, $operation:literal) => {{
                let call = $call.engine("postgres").db_instance_class(&capacity.size).set_multi_az(standby).set_availability_zone(zone).copy_tags_to_snapshot(true).tags(tag(owner));
                let call = call.set_db_subnet_group_name(network.map(|network| network.id.clone())).set_publicly_accessible(network.map(|_| false)).set_vpc_security_group_ids(groups);
                let answer = call.send().await.map_err(write_error($operation))?;
                Ok(Submission { id: answer.db_instance.and_then(|native| native.db_instance_identifier), operation: None })
            }};
        }
        match origin {
            _ if let Some(id) = self.location().zone.as_ref().filter(|named| named.rsplit('-').next().is_some_and(|last| last.starts_with("az"))) =>
                Err(PROVIDER.refuse(id, Refusal::Unsupported("RDS takes a zone by its name, such as us-east-1a, and not by its ID"))),
            _ if let Some(dns_zone) = network.and_then(|network| network.dns_zone.as_ref()) => Err(PROVIDER.refuse(dns_zone, Refusal::Unsupported("RDS names its servers in a DNS zone of its own"))),
            Origin::Empty { edition: Some(edition), .. } => Err(PROVIDER.refuse(edition, Refusal::Unsupported("RDS has one edition of PostgreSQL"))),
            Origin::Empty { version, administrator, .. } => {
                let call = client.create_db_instance().db_instance_identifier(name).set_engine_version(version.map(str::to_owned)).allocated_storage(storage.unwrap_or(20)).storage_encrypted(true);
                let (user, password) = administrator.map(|login| (login.user.as_str(), login.password.expose_secret().to_owned())).unzip();
                let call = call.master_username(user.unwrap_or("administrator")).manage_master_user_password(password.is_none()).set_master_user_password(password);
                submit!(call, "create the RDS instance")
            }
            Origin::Backup { backup, .. } => {
                let call = client.restore_db_instance_from_db_snapshot().db_instance_identifier(name).db_snapshot_identifier(backup).set_allocated_storage(storage);
                submit!(call, "restore the RDS snapshot")
            }
            Origin::Time { server, at } => {
                let at = DateTime::from_jiff(at);
                let backups = Client::new(self.config()).describe_db_instance_automated_backups().filters(filter("db-instance-id", server));
                let listed = backups.send().await.map_err(read_error("list the automated RDS backups"))?.db_instance_automated_backups;
                let reaching = listed.into_iter().flatten().find(|held| held.restore_window().is_some_and(|window| (window.earliest_time()..=window.latest_time()).contains(&Some(&at))));
                let source = reaching.and_then(|held| held.dbi_resource_id).ok_or_else(|| PROVIDER.refuse(server, Refusal::State("none of its automated backups reaches the stated time")))?;
                let call = client.restore_db_instance_to_point_in_time().target_db_instance_identifier(name).source_dbi_resource_id(source).restore_time(at).set_allocated_storage(storage);
                submit!(call, "restore the RDS instance to a time")
            }
        }
    }

    async fn mark(&self, found: &Observation<Server>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let arn = instance(self, found).await?.db_instance_arn.ok_or_else(|| ProviderError::incomplete(PROVIDER, &found.identity.id))?;
        writer(self, &found.location).add_tags_to_resource().resource_name(arn).tags(tag(owner)).send().await.map(|_| None).map_err(write_error("tag the RDS instance with its owner"))
    }

    async fn apply(&self, found: &Observation<Server>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = writer(self, &found.location).modify_db_instance().db_instance_identifier(&found.identity.id).apply_immediately(true);
        let call = match change {
            Change::Resize(capacity) => {
                let grown = capacity.growth(found).map(|bytes| PROVIDER.gibibytes(bytes)).transpose()?;
                let provisioned = |held: DbInstance| match (held.storage_type.as_deref(), held.iops) {
                    (Some("io1" | "io2"), iops) | (Some("gp3"), iops @ Some(3001..)) => iops,
                    _ => None,
                };
                let iops = OptionFuture::from(grown.map(|_| instance(self, found))).await.transpose()?.and_then(provisioned);
                call.db_instance_class(&capacity.size).set_multi_az(has_standby(capacity, PROVIDER)?).set_allocated_storage(grown).set_iops(iops)
            }
            Change::Admit(sources) => call.set_vpc_security_group_ids(Some(security_groups(sources)?)),
        };
        call.send().await.map(|_| None).map_err(write_error("change the RDS instance"))
    }

    async fn delete(&self, found: &Observation<Server>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = writer(self, &found.location).delete_db_instance().db_instance_identifier(&found.identity.id);
        let call = match (found.observed.role, &found.observed.state) {
            (Role::Primary, Some(State::Native(state)))
                if matches!(
                    state.as_str(),
                    "creating"
                        | "failed"
                        | "inaccessible-encryption-credentials"
                        | "incompatible-create"
                        | "incompatible-network"
                        | "incompatible-restore"
                        | "insufficient-capacity"
                        | "restore-error"
                        | "upgrade-failed"
                ) =>
                call.skip_final_snapshot(true).delete_automated_backups(false),
            (Role::Primary, _) => call.final_db_snapshot_identifier(Owner::name("final", request)),
            (Role::Replica | Role::Unknown, _) => call.skip_final_snapshot(true),
        };
        present(call.send().await.map(drop).map_err(write_error("delete the RDS instance"))).map(|_| None)
    }
}

#[async_trait]
impl Access for Account {
    async fn connection(&self, server: &Observation<Server>, private: bool) -> Result<Connection, ProviderError> {
        let (endpoint, config) = (reachable(server, PROVIDER, private)?, self.at(&server.location));
        let login = async {
            match instance(self, server).await?.master_user_secret.and_then(|secret| secret.secret_arn) {
                None => Ok::<_, ProviderError>(None),
                Some(arn) => {
                    let held = aws_sdk_secretsmanager::Client::new(&config).get_secret_value().secret_id(&arn).send().await.map_err(read_error("read the RDS login"))?;
                    let text = held.secret_string().ok_or_else(|| ProviderError::incomplete(PROVIDER, &arn))?;
                    let Secret { username, password } = http::parse(text.as_bytes()).map_err(ProviderError::sdk(PROVIDER, "decode the RDS login"))?;
                    Ok(Some(Login { user: username, password }))
                }
            }
        };
        let (login, authority) = join(login, authority(config.region().map_or("", AsRef::as_ref))).await;
        let database = (server.observed.engine == Engine::Postgres).then(|| "postgres".to_owned());
        Ok(Connection { endpoint, login: login?, database, authority: Some(authority?) })
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        let snapshots = self.discover(move |config| {
            let rows = Client::new(&config).describe_db_snapshots().filters(filter("db-instance-id", server)).into_paginator().items().send();
            items(rows, "list the RDS snapshots").map(|native| backup(native?)).boxed()
        });
        snapshots.map_ok(|found| found.observed).try_collect().await
    }
}

// --- [REQUESTS]

fn writer(account: &Account, location: &Location) -> Client { Client::from_conf(Builder::from(&account.at(location)).retry_classifier(ThrottledAlone).build()) }

fn filter(name: &str, value: &str) -> Filter { Filter::builder().name(name).values(value).build() }

fn tag(owner: Uuid) -> Tag { Tag::builder().key(Owner::KEY).value(owner).build() }

fn security_groups(sources: &BTreeSet<Source>) -> Result<Vec<String>, ProviderError> {
    (!sources.is_empty()).ok_or_else(|| PROVIDER.refuse("an empty set of sources", Refusal::Unsupported("an RDS instance always has a security group")))?;
    let of = |source: &Source| match source {
        Source::SecurityGroup(id) => Ok(id.clone()),
        source => Err(PROVIDER.refuse(source, Refusal::Unsupported("RDS admits the members of its security groups"))),
    };
    sources.iter().map(of).collect()
}

// --- [ANSWERS]

fn servers(account: &Account, filters: Option<Vec<Filter>>) -> Discovery<'_, Server> {
    account.discover(move |config| {
        let rows = Client::new(&config).describe_db_instances().set_filters(filters.clone()).into_paginator().items().send();
        items(rows, "list the RDS instances").map(|native| describe(&native?)).boxed()
    })
}

async fn instance(account: &Account, server: &Observation<Server>) -> Result<DbInstance, ProviderError> {
    let request = Client::new(&account.at(&server.location)).describe_db_instances().filters(filter("dbi-resource-id", &server.identity.immutable));
    let answer = request.send().await.map_err(read_error("read the RDS instance"))?;
    answer.db_instances.into_iter().flatten().next().ok_or_else(|| PROVIDER.refuse(&server.identity.id, Refusal::Absent))
}

async fn authority(region: &str) -> Result<String, ProviderError> {
    let store = match home_region(region) {
        "cn-northwest-1" => "https://rds-truststore.s3.cn-north-1.amazonaws.com.cn",
        "eusc-de-east-1" => "https://rds-truststore.s3.eusc-de-east-1.amazonaws.eu",
        "us-gov-west-1" => "https://truststore.pki.us-gov-west-1.rds.amazonaws.com",
        _ => "https://truststore.pki.rds.amazonaws.com",
    };
    let store = http::Client::hosted(PROVIDER, store)?;
    let answer = store.send(store.request(Method::GET, [region, &format!("{region}-bundle.pem")])?).await?;
    (answer.status != StatusCode::FORBIDDEN).ok_or_else(|| PROVIDER.refuse(region, Refusal::Unsupported("RDS publishes no certificate authorities of this region")))?;
    String::from_utf8(answer.accepted()?.body.into()).map_err(ProviderError::sdk(PROVIDER, "decode the RDS certificate authorities"))
}

fn describe(native: &DbInstance) -> Result<Observation<Server>, ProviderError> {
    let missing = || ProviderError::incomplete(PROVIDER, native.db_instance_identifier().unwrap_or("an RDS instance"));
    let (id, immutable) = native.db_instance_identifier().zip(native.dbi_resource_id()).ok_or_else(missing)?;
    let status = native.db_instance_status();
    let ready = matches!(status, Some("available" | "storage-initialization" | "storage-optimization"));
    let is_final = |reported: &&str| {
        matches!(*reported, "failed" | "insufficient-capacity" | "restore-error" | "stopped" | "storage-full" | "upgrade-failed")
            || ["incompatible-", "inaccessible-"].iter().any(|defect| reported.starts_with(defect))
    };
    let failure = status.filter(is_final).map(|status| format!("the RDS instance reports {status}"));
    let pending = native.pending_modified_values().filter(|_| !ready && failure.is_none());
    let (size, standby, storage) = pending.map_or_default(|pending| (pending.db_instance_class(), pending.multi_az(), pending.allocated_storage()));
    let (has_standby, storage) = (standby.or(native.multi_az()) == Some(true), storage.or(native.allocated_storage()));
    let origins = [native.db_cluster_identifier(), native.read_replica_source_db_instance_identifier(), native.read_replica_source_db_cluster_identifier()];
    let role = match origins.map(Option::unwrap_or_default) {
        ["", "", ""] => Role::Primary,
        ["", ..] => Role::Replica,
        _ => Role::Unknown,
    };
    let endpoint = native.endpoint().and_then(|endpoint| {
        let host = endpoint.address().filter(|address| !address.is_empty())?.to_owned();
        let port = endpoint.port()?.try_into().ok()?;
        Some(Endpoint { host, port, role, private: (native.publicly_accessible() == Some(false)).then_some(true), tls: None })
    });
    let observed = Server {
        engine: match native.engine().ok_or_else(missing)? {
            "postgres" => Engine::Postgres,
            engine => Engine::Other(engine.to_owned()),
        },
        edition: None,
        version: native.engine_version().map(str::to_owned),
        capacity: size.or(native.db_instance_class()).map(|size| Capacity::observed(size.to_owned(), has_standby, storage)),
        state: status.map(|reported| match reported {
            "deleting" | "delete-precheck" => State::Deleting,
            other => State::Native(other.to_owned()),
        }),
        role,
        zone: native.availability_zone().map(str::to_owned),
        network: native.db_subnet_group().and_then(|group| group.db_subnet_group_name()).map(str::to_owned),
        sources: Some(native.vpc_security_groups().iter().filter_map(|group| Some(Source::SecurityGroup(group.vpc_security_group_id()?.to_owned()))).collect()),
        endpoints: endpoint.into_iter().collect(),
        connection_name: None,
    };
    let owner = Owner::among(native.tag_list().iter().filter_map(|tag| tag.key().zip(tag.value())));
    Ok(Observation { name: Some(id.to_owned()), failure, ..Observation::new(id, immutable, owner, ready, observed) })
}

fn backup(native: DbSnapshot) -> Result<Observation<Backup>, ProviderError> {
    let (id, arn) = native.db_snapshot_identifier.zip(native.db_snapshot_arn).ok_or_else(|| ProviderError::incomplete(PROVIDER, "an RDS snapshot"))?;
    let ready = native.status.as_deref() == Some("available");
    let created_at = native.original_snapshot_create_time.and_then(|at| at.to_jiff().ok());
    let bytes = native.full_snapshot_size_in_bytes.and_then(|size| size.try_into().ok());
    Ok(Observation::new(id.clone(), arn, None, ready, Backup { id, created_at, bytes, ready }))
}
