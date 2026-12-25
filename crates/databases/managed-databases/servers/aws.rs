use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use aws_sdk_rds::Client;
use aws_sdk_rds::config::Builder;
use aws_sdk_rds::primitives::DateTime;
use aws_sdk_rds::types::{DbInstance, DbSnapshot, Filter, Tag};
use aws_smithy_types_convert::date_time::DateTimeExt;
use futures::{StreamExt, TryStreamExt};
use reqwest::Method;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;
use zirbana_accounts::aws::{Account, home_region, items, read_error, write_error};
use zirbana_accounts::aws_sdk::ThrottledAlone;
use zirbana_accounts::{Discovery, Location, Observation, Operation, Owner, Provider, ProviderError, Refusal, Scope, Submission, Supplier, http, present};

use super::{Access, Backup, Capacity, Change, Connection, Endpoint, Engine, Login, Origin, Request, Role, Server, Software, Source, State, States, check_engine, has_standby, reachable};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

const STATES: States = States {
    ready: &["available", "storage-initialization", "storage-optimization"],
    ended: &[
        "failed",
        "inaccessible-encryption-credentials",
        "inaccessible-encryption-credentials-recoverable",
        "incompatible-create",
        "incompatible-network",
        "incompatible-option-group",
        "incompatible-parameters",
        "incompatible-restore",
        "insufficient-capacity",
        "restore-error",
        "stopped",
        "storage-full",
        "upgrade-failed",
    ],
    deleting: &["delete-precheck", "deleting"],
};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Server> for Account {
    fn list(&self) -> Discovery<'_, Server> {
        self.discover(|config| {
            let rows = Client::new(&config).describe_db_instances().into_paginator().items().send();
            items(rows, "list the RDS instances").map(|native| describe(&native?)).boxed()
        })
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
                call.send().await.map(|answer| Submission { id: answer.db_instance.and_then(|native| native.db_instance_identifier), operation: None }).map_err(write_error($operation))
            }};
        }
        match origin {
            Origin::Empty { version, administrator } => {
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
                let call = client.restore_db_instance_to_point_in_time().source_db_instance_identifier(server).target_db_instance_identifier(name);
                let call = call.restore_time(DateTime::from_jiff(at)).set_allocated_storage(storage);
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
                let held = instance(self, found).await?;
                let iops = held.iops.filter(|iops| matches!((held.storage_type(), iops), (Some("io1" | "io2"), _) | (Some("gp3"), 3001..)));
                call.db_instance_class(&capacity.size).set_multi_az(has_standby(capacity, PROVIDER)?).set_allocated_storage(grown).set_iops(grown.and(iops))
            }
            Change::Admit(sources) => call.set_vpc_security_group_ids(Some(security_groups(sources)?)),
        };
        call.send().await.map(|_| None).map_err(write_error("change the RDS instance"))
    }

    async fn delete(&self, found: &Observation<Server>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = writer(self, &found.location).delete_db_instance().db_instance_identifier(&found.identity.id);
        let state = if let Some(State::Native(state)) = &found.observed.state { state.as_str() } else { "" };
        let is_repairable = matches!(state, "inaccessible-encryption-credentials-recoverable" | "incompatible-option-group" | "incompatible-parameters" | "stopped" | "storage-full");
        let call = match found.observed.role {
            Role::Primary if state == "creating" || (found.failure.is_some() && !is_repairable) => call.skip_final_snapshot(true).delete_automated_backups(false),
            Role::Primary => call.final_db_snapshot_identifier(Owner::name("final", request)),
            Role::Replica | Role::Unknown => call.skip_final_snapshot(true),
        };
        present(call.send().await.map(drop).map_err(write_error("delete the RDS instance"))).map(|_| None)
    }
}

#[async_trait]
impl Access for Account {
    async fn connection(&self, server: &Observation<Server>, private: bool) -> Result<Connection, ProviderError> {
        let (endpoint, config, native) = (reachable(server, PROVIDER, private)?, self.at(&server.location), instance(self, server).await?);
        let login = match native.master_user_secret.and_then(|secret| secret.secret_arn).zip(native.master_username) {
            None => None,
            Some((arn, user)) => {
                let held = aws_sdk_secretsmanager::Client::new(&config).get_secret_value().secret_id(&arn).send().await.map_err(read_error("read the RDS login"))?;
                let secret = http::parse::<BTreeMap<String, SecretString>>(held.secret_string().unwrap_or_default().as_bytes());
                let password = secret.map_err(ProviderError::sdk(PROVIDER, "decode the RDS login"))?.remove("password");
                Some(Login { user, password: password.ok_or_else(|| ProviderError::incomplete(PROVIDER, &arn))? })
            }
        };
        let database = (server.observed.engine == Software::Known(Engine::Postgres)).then(|| "postgres".to_owned());
        let authority = Some(authority(config.region().map_or("", AsRef::as_ref)).await?);
        Ok(Connection { endpoint, login, database, authority })
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        let rows = Client::new(self.config()).describe_db_snapshots().filters(Filter::builder().name("db-instance-id").values(server).build()).into_paginator().items().send();
        let backup = async |native: DbSnapshot| {
            Ok::<_, ProviderError>(Backup {
                id: native.db_snapshot_identifier.ok_or_else(|| ProviderError::incomplete(PROVIDER, "an RDS snapshot"))?,
                created_at: native.original_snapshot_create_time.and_then(|at| at.to_jiff().ok()),
                bytes: native.full_snapshot_size_in_bytes.and_then(|size| size.try_into().ok()),
                ready: native.status.as_deref() == Some("available"),
            })
        };
        items(rows, "list the RDS snapshots").and_then(backup).try_collect().await
    }
}

fn writer(account: &Account, location: &Location) -> Client { Client::from_conf(Builder::from(&account.at(location)).retry_classifier(ThrottledAlone).build()) }

fn tag(owner: Uuid) -> Tag { Tag::builder().key(Owner::KEY).value(owner).build() }

fn security_groups(sources: &BTreeSet<Source>) -> Result<Vec<String>, ProviderError> {
    (!sources.is_empty()).ok_or_else(|| PROVIDER.refuse("an empty set of sources", Refusal::Unsupported("an RDS instance always has a security group")))?;
    let of = |source: &Source| match source {
        Source::SecurityGroup(id) => Ok(id.clone()),
        source => Err(PROVIDER.refuse(source, Refusal::Unsupported("RDS admits the members of its security groups"))),
    };
    sources.iter().map(of).collect()
}

async fn instance(account: &Account, server: &Observation<Server>) -> Result<DbInstance, ProviderError> {
    let request = Client::new(&account.at(&server.location)).describe_db_instances().db_instance_identifier(&server.identity.id);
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
    let bundle = store.send(store.request(Method::GET, [region, &format!("{region}-bundle.pem")])?).await?.accepted()?.body;
    String::from_utf8(bundle.into()).map_err(ProviderError::sdk(PROVIDER, "decode the RDS certificate authorities"))
}

fn describe(native: &DbInstance) -> Result<Observation<Server>, ProviderError> {
    let missing = || ProviderError::incomplete(PROVIDER, native.db_instance_identifier().unwrap_or("an RDS instance"));
    let (id, immutable) = native.db_instance_identifier().zip(native.dbi_resource_id()).ok_or_else(missing)?;
    let (state, ready, failure) = STATES.read(native.db_instance_status());
    let origins = [native.db_cluster_identifier(), native.read_replica_source_db_instance_identifier(), native.read_replica_source_db_cluster_identifier()];
    let role = match origins.map(Option::unwrap_or_default) {
        ["", "", ""] => Role::Primary,
        ["", ..] => Role::Replica,
        _ => Role::Unknown,
    };
    let address = native.endpoint().and_then(|endpoint| Some((endpoint.address().filter(|host| !host.is_empty())?.to_owned(), endpoint.port()?.try_into().ok()?)));
    let observed = Server {
        engine: match native.engine().ok_or_else(missing)? {
            "postgres" => Engine::Postgres.into(),
            engine => Software::Other(engine.to_owned()),
        },
        version: native.engine_version().map(str::to_owned),
        capacity: native.db_instance_class().map(|size| Capacity::observed(size.to_owned(), native.multi_az() == Some(true), native.allocated_storage())),
        state,
        role,
        zone: native.availability_zone().map(str::to_owned),
        network: native.db_subnet_group().and_then(|group| group.db_subnet_group_name()).map(str::to_owned),
        sources: Some(native.vpc_security_groups().iter().filter_map(|group| Some(Source::SecurityGroup(group.vpc_security_group_id()?.to_owned()))).collect()),
        endpoints: address.map(|(host, port)| Endpoint { host, port, role, private: (native.publicly_accessible() == Some(false)).then_some(true), .. }).into_iter().collect(),
        ..
    };
    let owner = Owner::among(native.tag_list().iter().filter_map(|tag| tag.key().zip(tag.value())));
    Ok(Observation { name: Some(id.to_owned()), failure, ..Observation::new(id, immutable, owner, ready, observed) })
}
