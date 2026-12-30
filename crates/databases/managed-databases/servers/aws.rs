use core::{num::NonZero, ops::RangeInclusive};
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_rds::auth_token::{self, AuthTokenGenerator};
use aws_sdk_rds::operation::modify_db_instance::ModifyDBInstanceError;
use aws_sdk_rds::types::{DbInstance, Filter, Tag};
use aws_sdk_rds::{Client, config::Builder, primitives::DateTime};
use aws_smithy_types_convert::date_time::DateTimeExt;
use futures::{StreamExt, TryStreamExt};
use jiff::{SignedDuration, Timestamp};
use reqwest::Method;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, home_region, items, read_error, secret, write_error};
use zirbana_accounts::aws_sdk::SafeMutationRetries;
use zirbana_accounts::{Discovery, Guarantees, Idempotency, Location, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, Supplier, http, present};

use super::connections::find_alias;
use super::encoding::{EXPIRY, access_rules, expiry, parse_host};
use super::orders::Missing;
use super::tags::marks;
use super::{
    Access, AdministratorLogin, AdministratorSource, Backup, Billing, Capabilities, Capacity, Change, CopyMethod, Copying, Endpoint, Engine, Firewall, Login, Network, Origin, Point, Principal,
    Request, Role, Route, Server, Software, Source, State, Trust,
};
use crate::{endpoints::ServerName, pools::Pooling};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Changing,
    Creating,
    Deleting,
    Failed,
    Inoperable,
    Serving,
}

impl Status {
    fn parse(reported: &str) -> Self {
        match reported {
            "available" | "storage-initialization" | "storage-optimization" => Self::Serving,
            "creating" => Self::Creating,
            "delete-precheck" | "deleting" => Self::Deleting,
            "failed"
            | "inaccessible-encryption-credentials"
            | "incompatible-create"
            | "incompatible-network"
            | "incompatible-restore"
            | "insufficient-capacity"
            | "restore-error"
            | "upgrade-failed" => Self::Failed,
            "inaccessible-encryption-credentials-recoverable" | "incompatible-option-group" | "incompatible-parameters" | "stopped" | "storage-full" => Self::Inoperable,
            _ => Self::Changing,
        }
    }

    const fn takes_snapshot(self) -> bool { !matches!(self, Self::Creating | Self::Failed) }
}

#[derive(Deserialize)]
struct Credentials {
    password: SecretString,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Server> for Account {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

    fn capabilities(&self) -> Capabilities { Capabilities { administrator: AdministratorSource::SecretStore, firewall: Firewall::SecurityGroups, .. } }

    fn list(&self) -> Discovery<'_, Server> {
        self.discover(|config| {
            let rows = Client::new(&config).describe_db_instances().into_paginator().items().send();
            items(rows, "list the RDS instances").map(|row| observe_instance(&row?)).boxed()
        })
    }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        (self as &dyn Access).supports(&request)?;
        let Request { name, origin, capacity, network, sources, expires_at } = request;
        let (client, zone) = (write_client(self, self.location()), self.location().zone.clone());
        let ((standby, storage), groups) = (capacity.resize_settings(None, Provider::Aws)?, sources.map(security_groups).transpose()?);
        let inherited = match origin {
            Origin::Empty { .. } => None,
            Origin::Restored { server, point: Point::Backup(_) } => present(read_instance(self, self.location(), server).await)?,
            Origin::Restored { server, point: Point::Latest | Point::Time(_) } => Some(read_instance(self, self.location(), server).await?),
        };
        let subnet = network.map(|network| network.id.clone()).or_else(|| Some(inherited.as_ref()?.db_subnet_group()?.db_subnet_group_name()?.to_owned()));
        let public = network.map(|network| network.public).or_else(|| inherited.as_ref()?.publicly_accessible());
        let groups = groups.or_else(|| {
            let inherited_groups = inherited.as_ref()?.vpc_security_groups().iter().filter_map(|group| group.vpc_security_group_id().map(str::to_owned)).collect::<Vec<_>>();
            (!inherited_groups.is_empty()).then_some(inherited_groups)
        });
        let parameters = inherited.as_ref().and_then(|source| source.db_parameter_groups().iter().find_map(|group| group.db_parameter_group_name().map(str::to_owned)));
        let signs_in_identities = inherited.as_ref().and_then(DbInstance::iam_database_authentication_enabled);
        let disk = inherited.as_ref().and_then(|source| source.storage_type().map(str::to_owned));
        let (iops, throughput) = inherited.as_ref().map(provisioned).unzip();
        macro_rules! submit {
            ($call:expr, $operation:literal) => {{
                let call = $call.db_instance_class(&capacity.size).set_multi_az(standby).set_availability_zone(zone).copy_tags_to_snapshot(true).set_tags(Some(tags(marks(owner, expires_at))));
                let call = call.set_db_subnet_group_name(subnet).set_publicly_accessible(public).set_vpc_security_group_ids(groups).set_db_parameter_group_name(parameters);
                let call = call.set_enable_iam_database_authentication(signs_in_identities).set_storage_type(disk).set_iops(iops.flatten()).set_storage_throughput(throughput.flatten());
                call.send().await.map(|answer| Submission { id: answer.db_instance.and_then(|native| native.db_instance_identifier), operation: None }).map_err(write_error($operation))
            }};
        }
        let restore = |server: &str| {
            let call = client.restore_db_instance_to_point_in_time().source_db_instance_identifier(server).target_db_instance_identifier(name);
            call.set_allocated_storage(storage).set_backup_retention_period(expires_at.map(|_| 0))
        };
        match origin {
            Origin::Empty { version, administrator, .. } => {
                let call = client.create_db_instance().db_instance_identifier(name).engine("postgres").set_engine_version(version.map(str::to_owned));
                let call = call.allocated_storage(storage.unwrap_or(20)).storage_encrypted(true);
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
                let call = call.set_backup_retention_period(expires_at.map(|_| 0));
                submit!(call, "restore the RDS snapshot")
            }
            Origin::Restored { server, point: Point::Latest } => submit!(restore(server).use_latest_restorable_time(true), "copy the RDS instance"),
            Origin::Restored { server, point: Point::Time(at) } => submit!(restore(server).restore_time(DateTime::from_jiff(*at)), "restore the RDS instance to a time"),
        }
    }

    async fn mark(&self, server: &Observation<Server>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { add_tags(self, server, [(Owner::KEY, owner.to_string())]).await }

    async fn apply(&self, server: &Observation<Server>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Missing { capacity, sources, expires_at, managed_administrator } = change.missing(Some(&server.observed));
        if let Some(at) = expires_at {
            return add_tags(self, server, marks(Provider::Aws.owner(server)?, Some(at))).await;
        }
        let (native, groups) = (current_instance(self, server).await?, sources.as_deref().map(security_groups).transpose()?);
        let resized = capacity.map(|capacity| capacity.resize_settings(server.observed.capacity.as_ref(), Provider::Aws)).transpose()?;
        let (standby, grown) = resized.unwrap_or_default();
        let call = write_client(self, &server.location).modify_db_instance().db_instance_identifier(&server.identity.id).apply_immediately(true);
        let call = call.set_vpc_security_group_ids(groups).set_manage_master_user_password(managed_administrator.then_some(true));
        let call = call.set_db_instance_class(capacity.map(|capacity| capacity.size.clone())).set_multi_az(standby).set_allocated_storage(grown).set_iops(grown.and(provisioned(&native).0));
        call.send().await.map(|_| None).map_err(|failure| {
            let is_changing = server.failure.is_none() && failure.as_service_error().is_some_and(ModifyDBInstanceError::is_invalid_db_instance_state_fault);
            let refusal = write_error("change the RDS instance")(failure);
            if is_changing { refusal.unconfirmed() } else { refusal }
        })
    }

    async fn delete(&self, server: &Observation<Server>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = write_client(self, &server.location).delete_db_instance().db_instance_identifier(&server.identity.id);
        let takes_snapshot = match &server.observed.state {
            Some(State::Native(reported)) => Status::parse(reported).takes_snapshot(),
            Some(State::Deleting) | None => true,
        };
        let call = match server.observed.role {
            _ if server.observed.expires_at.is_some() => call.skip_final_snapshot(true).delete_automated_backups(true),
            Role::Primary if !takes_snapshot => call.skip_final_snapshot(true).delete_automated_backups(false),
            Role::Primary => call.final_db_snapshot_identifier(Owner::name("final", request)),
            Role::Replica | Role::Unknown => call.skip_final_snapshot(true),
        };
        present(call.send().await.map(drop).map_err(write_error("delete the RDS instance"))).map(|_| None)
    }
}

#[async_trait]
impl Access for Account {
    fn encodes(&self, request: &Request<'_>) -> Result<(), ProviderError> {
        let has_zone = request.network.is_some_and(|network| network.dns_zone.is_some());
        (!has_zone).ok_or_else(|| Provider::Aws.refuse(request.name, Refusal::Unsupported("RDS takes no DNS zone for its network")))?;
        request.sources.map(security_groups).transpose()?;
        request.capacity.resize_settings::<i32>(None, Provider::Aws).map(drop)
    }

    async fn find_host(&self, name: &str) -> Result<Option<Observation<Server>>, ProviderError> {
        let (region, id) = match ServerName::parse(name) {
            Some(ServerName { provider: Provider::Aws, region: Some(region), id: Some(id), .. }) => (region, id),
            Some(_) => return Ok(None),
            None => return find_alias(Supplier::<Server>::list(self), name).await,
        };
        let location = Location { region: Some(region), zone: None };
        let Some(native) = present(read_instance(self, &location, &id).await)? else { return Ok(None) };
        Ok(Some(Observation { location, ..observe_instance(&native)? }).filter(|server| server.observed.endpoint(Route::Host(name)).is_some()))
    }

    async fn login(&self, server: &Observation<Server>, endpoint: &Endpoint, principal: Principal<'_>) -> Result<Option<Login>, ProviderError> {
        let (config, native) = (self.at(&server.location), current_instance(self, server).await?);
        let refuse = |reason| Provider::Aws.refuse(&server.identity.id, Refusal::State(reason));
        match principal {
            Principal::Identity(user) => {
                (native.iam_database_authentication_enabled() == Some(true)).ok_or_else(|| refuse("its IAM database authentication is off"))?;
                let signer = auth_token::Config::builder().hostname(endpoint.host.to_string()).port(endpoint.port.get().into()).username(user).build().map(AuthTokenGenerator::new);
                let token = async { signer?.auth_token(&config).await }.await.map_err(ProviderError::sdk(Provider::Aws, "sign the RDS login"))?;
                Ok(Some(Login { user: user.to_owned(), password: token.as_str().into() }))
            }
            Principal::Administrator if native.master_user_secret().is_none() => Ok(None),
            Principal::Administrator => {
                let (arn, user) = administrator(&native).ok_or_else(|| refuse("the administrator login is not ready"))?;
                let secret = secret(&config, arn, None).await?.ok_or_else(|| refuse("the secret of its administrator no longer exists"))?;
                let Credentials { password } = http::parse(secret.value.expose_secret()).map_err(ProviderError::sdk(Provider::Aws, "decode the RDS login"))?;
                Ok(Some(Login { user: user.to_owned(), password }))
            }
        }
    }

    async fn trust(&self, server: &Observation<Server>) -> Result<Trust, ProviderError> {
        let region = self.at(&server.location).region().map_or_default(ToString::to_string);
        self.cache.get(&region, async || certificate_authorities(&region).await).await
    }

    fn copying(&self, _: &Observation<Server>, point: &Point) -> Result<Copying, ProviderError> {
        let includes_creation = !matches!(point, Point::Backup(_));
        Ok(Copying { method: CopyMethod::Restore, billing: Billing { includes_creation, minimum_seconds: 10 * 60, .. }, nests: false, .. })
    }

    async fn window(&self, server: &Observation<Server>) -> Result<RangeInclusive<Timestamp>, ProviderError> {
        let backups = Client::new(&self.at(&server.location)).describe_db_instance_automated_backups().dbi_resource_id(&server.identity.immutable).send().await;
        let backups = backups.map_err(read_error("read the automated backups of the RDS instance"))?;
        let earliest = backups.db_instance_automated_backups().iter().filter_map(|backup| backup.restore_window()?.earliest_time()?.to_jiff().ok()).min();
        let (_, latest) = self.latest(server).await?;
        Ok(earliest.or(server.observed.created_at).unwrap_or(latest)..=latest)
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

    async fn latest(&self, server: &Observation<Server>) -> Result<(Point, Timestamp), ProviderError> {
        let latest = current_instance(self, server).await?.latest_restorable_time.and_then(|at| at.to_jiff().ok());
        latest
            .map(|at| at - SignedDuration::from_secs(1))
            .map(|at| (Point::Time(at), at))
            .ok_or_else(|| Provider::Aws.refuse(&server.identity.id, Refusal::State("it keeps no log to restore from, as its automated backups are off or have not run yet")))
    }
}

impl Pooling for Account {}

fn write_client(account: &Account, location: &Location) -> Client { Client::from_conf(Builder::from(&account.at(location)).retry_classifier(SafeMutationRetries).build()) }

fn tags(marks: impl IntoIterator<Item = (&'static str, String)>) -> Vec<Tag> { marks.into_iter().map(|(key, value)| Tag::builder().key(key).value(value).build()).collect() }

async fn add_tags(account: &Account, server: &Observation<Server>, marks: impl IntoIterator<Item = (&'static str, String)>) -> Result<Option<Operation>, ProviderError> {
    let marks = tags(marks);
    let arn = current_instance(account, server).await?.db_instance_arn.ok_or_else(|| ProviderError::incomplete(Provider::Aws, &server.identity.id))?;
    write_client(account, &server.location).add_tags_to_resource().resource_name(arn).set_tags(Some(marks)).send().await.map(|_| None).map_err(write_error("tag the RDS instance"))
}

fn owner(native: &DbInstance) -> Option<Owner> { Owner::among(native.tag_list().iter().filter_map(|tag| tag.key().zip(tag.value()))) }

fn administrator(native: &DbInstance) -> Option<(&str, &str)> {
    let secret = native.master_user_secret()?;
    let arn = secret.secret_arn().filter(|arn| !arn.is_empty())?;
    let user = native.master_username().filter(|user| !user.is_empty())?;
    matches!(secret.secret_status(), Some("active" | "impaired")).then_some((arn, user))
}

fn provisioned(native: &DbInstance) -> (Option<i32>, Option<i32>) {
    let iops = native.iops.filter(|iops| matches!((native.storage_type(), iops), (Some("io1" | "io2"), _) | (Some("gp3"), 3001..)));
    (iops, native.storage_throughput.filter(|throughput| native.storage_type() == Some("gp3") && *throughput > 125))
}

fn security_groups(sources: &BTreeSet<Source>) -> Result<Vec<String>, ProviderError> {
    access_rules(sources, Provider::Aws, "RDS admits the members of its security groups", |source| if let Source::SecurityGroup(id) = source { Some(id.clone()) } else { None })
}

async fn read_instance(account: &Account, location: &Location, id: &str) -> Result<DbInstance, ProviderError> {
    let request = Client::new(&account.at(location)).describe_db_instances().db_instance_identifier(id);
    let answer = request.send().await.map_err(read_error("read the RDS instance"))?;
    answer.db_instances.into_iter().flatten().find(|native| native.db_instance_identifier() == Some(id)).ok_or_else(|| Provider::Aws.refuse(id, Refusal::Absent))
}

async fn current_instance(account: &Account, server: &Observation<Server>) -> Result<DbInstance, ProviderError> {
    let native = read_instance(account, &server.location, &server.identity.id).await?;
    let refuse = |reason: Refusal| Provider::Aws.refuse(&server.identity.id, reason);
    (native.dbi_resource_id() == Some(server.identity.immutable.as_str())).ok_or_else(|| refuse(Refusal::Replaced))?;
    (owner(&native) == server.owner).then_some(native).ok_or_else(|| refuse(Refusal::Foreign))
}

async fn certificate_authorities(region: &str) -> Result<Trust, ProviderError> {
    let store = match home_region(region).as_str() {
        "cn-northwest-1" => "https://rds-truststore.s3.cn-north-1.amazonaws.com.cn",
        "eusc-de-east-1" => "https://rds-truststore.s3.eusc-de-east-1.amazonaws.eu",
        "us-gov-west-1" => "https://truststore.pki.us-gov-west-1.rds.amazonaws.com",
        "us-east-1" => "https://truststore.pki.rds.amazonaws.com",
        _ => return Ok(Trust::Unknown),
    };
    let store = http::Client::hosted(Provider::Aws, store)?;
    let bundle = store.send(store.request(Method::GET, [region, &format!("{region}-bundle.pem")])?).await?.accepted()?.body;
    String::from_utf8(bundle.into()).map(Trust::Authority).map_err(ProviderError::sdk(Provider::Aws, "decode the RDS certificate authorities"))
}

fn observe_instance(native: &DbInstance) -> Result<Observation<Server>, ProviderError> {
    let missing = || ProviderError::incomplete(Provider::Aws, native.db_instance_identifier().unwrap_or("an RDS instance"));
    let (id, immutable) = native.db_instance_identifier().zip(native.dbi_resource_id()).ok_or_else(missing)?;
    let status = native.db_instance_status().map_or(Status::Changing, Status::parse);
    let origins = [native.db_cluster_identifier(), native.read_replica_source_db_instance_identifier(), native.read_replica_source_db_cluster_identifier()];
    let role = match origins.map(Option::unwrap_or_default) {
        ["", "", ""] => Role::Primary,
        ["", ..] => Role::Replica,
        _ => Role::Unknown,
    };
    let address = native.endpoint().and_then(|endpoint| Some((parse_host(endpoint.address()?)?, endpoint.port()?.try_into().ok().and_then(NonZero::<u16>::new)?)));
    let password = native.master_user_secret().map_or(AdministratorSource::Caller, |_| AdministratorSource::SecretStore);
    let observed = Server {
        engine: match native.engine().ok_or_else(missing)? {
            "postgres" => Engine::Postgres.into(),
            engine => Software::Other(engine.to_owned()),
        },
        version: native.engine_version().map(str::to_owned),
        capacity: native.db_instance_class().map(|size| Capacity::from_gibibytes(size.to_owned(), native.multi_az() == Some(true), native.allocated_storage())),
        state: native.db_instance_status().map(|reported| if status == Status::Deleting { State::Deleting } else { State::Native(reported.to_owned()) }),
        role,
        zone: native.availability_zone().map(str::to_owned),
        network: native.db_subnet_group().and_then(|group| group.db_subnet_group_name()).map(|id| Network { id: id.to_owned(), dns_zone: None, public: native.publicly_accessible() != Some(false) }),
        sources: Some(native.vpc_security_groups().iter().filter_map(|group| Some(Source::SecurityGroup(group.vpc_security_group_id()?.to_owned()))).collect()),
        endpoints: address.map(|(host, port)| Endpoint { host, port, role, private: (native.publicly_accessible() == Some(false)).then_some(true), .. }).into_iter().collect(),
        administrator: native.master_username().map(|user| AdministratorLogin { user: user.to_owned(), database: "postgres".to_owned(), password }),
        created_at: native.instance_create_time().and_then(|at| at.to_jiff().ok()),
        expires_at: native.tag_list().iter().find(|tag| tag.key() == Some(EXPIRY)).and_then(|tag| expiry(tag.value()?)),
        ..
    };
    let failure = native.db_instance_status().filter(|_| matches!(status, Status::Failed | Status::Inoperable)).map(|reported| format!("the server is {reported}"));
    let ready = status == Status::Serving && (password == AdministratorSource::Caller || administrator(native).is_some());
    Ok(Observation { name: Some(id.to_owned()), failure, ..Observation::new(id, immutable, owner(native), ready, observed) })
}
