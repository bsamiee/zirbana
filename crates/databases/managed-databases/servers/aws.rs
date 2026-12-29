use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_rds::types::{DbInstance, Filter, Tag};
use aws_sdk_rds::{Client, config::Builder, primitives::DateTime};
use aws_smithy_types_convert::date_time::DateTimeExt;
use futures::{StreamExt, TryStreamExt};
use reqwest::Method;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, home_region, items, read_error, write_error};
use zirbana_accounts::aws_sdk::SafeMutationRetries;
use zirbana_accounts::{Discovery, Location, Observation, Operation, Owner, Provider, ProviderError, Refusal, Scope, Submission, Supplier, http, present};

use super::{Access, Backup, Capacity, Change, Connection, Endpoint, Engine, Login, Origin, Point, Request, Role, Server, Software, Source, State, access_rules};

// --- [VALUES] --------------------------------------------------------------------------

const FAILED_STATES: [&str; 8] =
    ["failed", "inaccessible-encryption-credentials", "incompatible-create", "incompatible-network", "incompatible-restore", "insufficient-capacity", "restore-error", "upgrade-failed"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Credentials {
    password: SecretString,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Server> for Account {
    fn list(&self) -> Discovery<'_, Server> {
        self.discover(|config| {
            let rows = Client::new(&config).describe_db_instances().into_paginator().items().send();
            items(rows, "list the RDS instances").map(|row| observe_instance(&row?)).boxed()
        })
    }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        request.require_postgres(Provider::Aws)?;
        let Request { name, origin, capacity, network, sources, .. } = request;
        let (client, zone) = (write_client(self, self.location()), self.location().zone.clone());
        let ((standby, storage), groups) = (capacity.resize_settings(None, Provider::Aws)?, sources.map(security_groups).transpose()?);
        let inherited = match origin {
            Origin::Restored { .. } if network.is_some() && sources.is_some() => None,
            Origin::Empty { .. } => None,
            Origin::Restored { server, point: Point::Backup(_) } => present(read_instance(self, self.location(), server).await)?,
            Origin::Restored { server, point: Point::Time(_) } => Some(read_instance(self, self.location(), server).await?),
        };
        let subnet = network.map(|network| network.id.clone()).or_else(|| Some(inherited.as_ref()?.db_subnet_group()?.db_subnet_group_name()?.to_owned()));
        let public = network.map(|network| network.public).or_else(|| inherited.as_ref()?.publicly_accessible());
        let groups = groups.or_else(|| {
            let inherited_groups = inherited.as_ref()?.vpc_security_groups().iter().filter_map(|group| group.vpc_security_group_id().map(str::to_owned)).collect::<Vec<_>>();
            (!inherited_groups.is_empty()).then_some(inherited_groups)
        });
        macro_rules! submit {
            ($call:expr, $operation:literal) => {{
                let call = $call.engine("postgres").db_instance_class(&capacity.size).set_multi_az(standby).set_availability_zone(zone).copy_tags_to_snapshot(true).tags(ownership_tag(owner));
                let call = call.set_db_subnet_group_name(subnet).set_publicly_accessible(public).set_vpc_security_group_ids(groups);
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
            Origin::Restored { server, point: Point::Backup(backup) } => {
                self.backups(server)
                    .await?
                    .iter()
                    .any(|copy| copy.id == *backup && copy.ready)
                    .ok_or_else(|| Provider::Aws.refuse(backup, Refusal::State("the source instance has no such available snapshot")))?;
                let call = client.restore_db_instance_from_db_snapshot().db_instance_identifier(name).db_snapshot_identifier(backup).set_allocated_storage(storage);
                submit!(call, "restore the RDS snapshot")
            }
            Origin::Restored { server, point: Point::Time(at) } => {
                let call = client.restore_db_instance_to_point_in_time().source_db_instance_identifier(server).target_db_instance_identifier(name);
                let call = call.restore_time(DateTime::from_jiff(*at)).set_allocated_storage(storage);
                submit!(call, "restore the RDS instance to a time")
            }
        }
    }

    async fn mark(&self, found: &Observation<Server>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let arn = current_instance(self, found).await?.db_instance_arn.ok_or_else(|| ProviderError::incomplete(Provider::Aws, &found.identity.id))?;
        write_client(self, &found.location).add_tags_to_resource().resource_name(arn).tags(ownership_tag(owner)).send().await.map(|_| None).map_err(write_error("tag the RDS instance with its owner"))
    }

    async fn apply(&self, found: &Observation<Server>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = write_client(self, &found.location).modify_db_instance().db_instance_identifier(&found.identity.id).apply_immediately(true);
        let call = match change {
            Change::Resize(capacity) => {
                let (standby, grown) = capacity.resize_settings(found.observed.capacity.as_ref(), Provider::Aws)?;
                let native = current_instance(self, found).await?;
                let iops = native.iops.filter(|iops| matches!((native.storage_type(), iops), (Some("io1" | "io2"), _) | (Some("gp3"), 3001..)));
                call.db_instance_class(&capacity.size).set_multi_az(standby).set_allocated_storage(grown).set_iops(grown.and(iops))
            }
            Change::Admit(sources) => call.set_vpc_security_group_ids(Some(security_groups(sources)?)),
            Change::ManageAdministrator => call.manage_master_user_password(true),
        };
        call.send().await.map(|_| None).map_err(write_error("change the RDS instance"))
    }

    async fn delete(&self, found: &Observation<Server>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = write_client(self, &found.location).delete_db_instance().db_instance_identifier(&found.identity.id);
        let cannot_snapshot = |state: &State| matches!(state, State::Native(state) if state == "creating" || FAILED_STATES.contains(&state.as_str()));
        let call = match found.observed.role {
            Role::Primary if found.observed.state.as_ref().is_some_and(cannot_snapshot) => call.skip_final_snapshot(true).delete_automated_backups(false),
            Role::Primary => call.final_db_snapshot_identifier(Owner::name("final", request)),
            Role::Replica | Role::Unknown => call.skip_final_snapshot(true),
        };
        present(call.send().await.map(drop).map_err(write_error("delete the RDS instance"))).map(|_| None)
    }
}

#[async_trait]
impl Access for Account {
    async fn sign_in(&self, server: &Observation<Server>, connection: Connection) -> Result<Connection, ProviderError> {
        let (config, native) = (self.at(&server.location), current_instance(self, server).await?);
        let login = match native.master_user_secret() {
            None => None,
            Some(_) => {
                let (arn, user) = administrator(&native).ok_or_else(|| Provider::Aws.refuse(&server.identity.id, Refusal::State("the administrator login is not ready")))?;
                let held = aws_sdk_secretsmanager::Client::new(&config).get_secret_value().secret_id(arn).send().await.map_err(read_error("read the RDS login"))?;
                let secret = http::parse::<Credentials>(held.secret_string().unwrap_or_default().as_bytes()).map_err(ProviderError::sdk(Provider::Aws, "decode the RDS login"))?;
                Some(Login { user: user.to_owned(), password: secret.password })
            }
        };
        Ok(Connection { login, authority: Some(certificate_bundle(config.region().map_or("", AsRef::as_ref)).await?), ..connection })
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        let rows = Client::new(self.config()).describe_db_snapshots().filters(Filter::builder().name("db-instance-id").values(server).build()).into_paginator().items().send();
        items(rows, "list the RDS snapshots")
            .map(|native| {
                let native = native?;
                Ok(Backup {
                    id: native.db_snapshot_identifier.ok_or_else(|| ProviderError::incomplete(Provider::Aws, "an RDS snapshot"))?,
                    created_at: native.original_snapshot_create_time.or(native.snapshot_create_time).and_then(|at| at.to_jiff().ok()),
                    bytes: native.full_snapshot_size_in_bytes.and_then(|size| size.try_into().ok()),
                    ready: native.status.as_deref() == Some("available"),
                })
            })
            .try_collect()
            .await
    }
}

fn write_client(account: &Account, location: &Location) -> Client { Client::from_conf(Builder::from(&account.at(location)).retry_classifier(SafeMutationRetries).build()) }

fn ownership_tag(owner: Uuid) -> Tag { Tag::builder().key(Owner::KEY).value(owner).build() }

fn owner(native: &DbInstance) -> Option<Owner> { Owner::among(native.tag_list().iter().filter_map(|tag| tag.key().zip(tag.value()))) }

fn administrator(native: &DbInstance) -> Option<(&str, &str)> {
    let secret = native.master_user_secret()?;
    let arn = secret.secret_arn().filter(|arn| !arn.is_empty())?;
    let user = native.master_username().filter(|user| !user.is_empty())?;
    matches!(secret.secret_status(), Some("active" | "impaired")).then_some((arn, user))
}

fn security_groups(sources: &BTreeSet<Source>) -> Result<Vec<String>, ProviderError> {
    (!sources.is_empty()).ok_or_else(|| Provider::Aws.refuse("an empty set of sources", Refusal::Unsupported("an RDS instance always has a security group")))?;
    access_rules(sources, Provider::Aws, "RDS admits the members of its security groups", |source| if let Source::SecurityGroup(id) = source { Some(id.clone()) } else { None })
}

async fn read_instance(account: &Account, location: &Location, id: &str) -> Result<DbInstance, ProviderError> {
    let request = Client::new(&account.at(location)).describe_db_instances().db_instance_identifier(id);
    let answer = request.send().await.map_err(read_error("read the RDS instance"))?;
    answer.db_instances.into_iter().flatten().find(|native| native.db_instance_identifier() == Some(id)).ok_or_else(|| Provider::Aws.refuse(id, Refusal::Absent))
}

async fn current_instance(account: &Account, found: &Observation<Server>) -> Result<DbInstance, ProviderError> {
    let native = read_instance(account, &found.location, &found.identity.id).await?;
    let refuse = |reason: Refusal| Provider::Aws.refuse(&found.identity.id, reason);
    (native.dbi_resource_id() == Some(found.identity.immutable.as_str())).ok_or_else(|| refuse(Refusal::Replaced))?;
    (owner(&native).filter(|mark| !mark.is_nobody()) == found.owner).then_some(native).ok_or_else(|| refuse(Refusal::Foreign))
}

async fn certificate_bundle(region: &str) -> Result<String, ProviderError> {
    let store = match home_region(region) {
        "cn-northwest-1" => "https://rds-truststore.s3.cn-north-1.amazonaws.com.cn",
        "eusc-de-east-1" => "https://rds-truststore.s3.eusc-de-east-1.amazonaws.eu",
        "us-gov-west-1" => "https://truststore.pki.us-gov-west-1.rds.amazonaws.com",
        _ => "https://truststore.pki.rds.amazonaws.com",
    };
    let store = http::Client::hosted(Provider::Aws, store)?;
    let bundle = store.send(store.request(Method::GET, [region, &format!("{region}-bundle.pem")])?).await?.accepted()?.body;
    String::from_utf8(bundle.into()).map_err(ProviderError::sdk(Provider::Aws, "decode the RDS certificate authorities"))
}

fn observe_instance(native: &DbInstance) -> Result<Observation<Server>, ProviderError> {
    let missing = || ProviderError::incomplete(Provider::Aws, native.db_instance_identifier().unwrap_or("an RDS instance"));
    let (id, immutable) = native.db_instance_identifier().zip(native.dbi_resource_id()).ok_or_else(missing)?;
    let status = native.db_instance_status().unwrap_or_default();
    let is_inoperable = matches!(status, "inaccessible-encryption-credentials-recoverable" | "incompatible-option-group" | "incompatible-parameters" | "stopped" | "storage-full");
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
        capacity: native.db_instance_class().map(|size| Capacity::from_gibibytes(size.to_owned(), native.multi_az() == Some(true), native.allocated_storage())),
        state: native.db_instance_status().map(|reported| match reported {
            "delete-precheck" | "deleting" => State::Deleting,
            reported => State::Native(reported.to_owned()),
        }),
        role,
        zone: native.availability_zone().map(str::to_owned),
        network: native.db_subnet_group().and_then(|group| group.db_subnet_group_name()).map(str::to_owned),
        sources: Some(native.vpc_security_groups().iter().filter_map(|group| Some(Source::SecurityGroup(group.vpc_security_group_id()?.to_owned()))).collect()),
        endpoints: address.map(|(host, port)| Endpoint { host, port, role, private: (native.publicly_accessible() == Some(false)).then_some(true), .. }).into_iter().collect(),
        managed_administrator: native.master_user_secret().is_some(),
        ..
    };
    let failure = (is_inoperable || FAILED_STATES.contains(&status)).then(|| format!("the server is {status}"));
    let ready = matches!(status, "available" | "storage-initialization" | "storage-optimization") && (!observed.managed_administrator || administrator(native).is_some());
    Ok(Observation { name: Some(id.to_owned()), failure, ..Observation::new(id, immutable, owner(native), ready, observed) })
}
