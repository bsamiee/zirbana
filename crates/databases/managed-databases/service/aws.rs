use core::{num::NonZero, ops::RangeInclusive};
use std::{collections::BTreeSet, error::Report};

use async_trait::async_trait;
use aws_sdk_rds::auth_token::{self, AuthTokenGenerator};
use aws_sdk_rds::operation::modify_db_instance::ModifyDBInstanceError;
use aws_sdk_rds::types::{DbInstance, Filter, OrderableDbInstanceOption, Parameter, Tag};
use aws_sdk_rds::{Client, config::Builder, primitives::DateTime};
use aws_smithy_types_convert::date_time::DateTimeExt;
use bytesize::ByteSize;
use futures::{StreamExt, TryStreamExt, future::join_all, future::join3};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use reqwest::Method;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use tokio::net::lookup_host;
use url::Host;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, home_region, items, read_error, secret, write_error};
use zirbana_accounts::aws_sdk::SafeMutationRetries;
use zirbana_accounts::{
    Condition, Discovery, Guarantees, Idempotency, Location, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, Supplier, http, present,
};
use zirbana_costs::prices::{Estimate, PriceList, Product, Query};

use super::instances::{EXPIRY, capacity, expiry, marks};
use super::{DatabaseService, Trust};
use crate::endpoints::ServerName;
use crate::offers::{Offer, Terms};
use crate::servers::{
    AdministratorLogin, AdministratorSource, Backup, Billing, Capabilities, Change, CopyMethod, Copying, Endpoint, Engine, Firewall, Login, Missing, Network, Origin, Point, Request, Role, Route,
    Server, Software, Source, major_version,
};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

const CAPABILITIES: Capabilities = Capabilities { administrator: AdministratorSource::SecretStore, firewall: Firewall::SecurityGroups, .. };

const LOST: [&str; 8] =
    ["failed", "inaccessible-encryption-credentials", "incompatible-create", "incompatible-network", "incompatible-restore", "insufficient-capacity", "restore-error", "upgrade-failed"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Credentials {
    password: SecretString,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Server> for Account {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

    fn capabilities(&self) -> Capabilities { CAPABILITIES }

    fn list(&self) -> Discovery<'_, Server> { self.discover(|config| items(Client::new(&config).describe_db_instances().into_paginator().items().send()).map(|native| observe(&native?)).boxed()) }

    fn check(&self, request: &Request<'_>) -> Result<(), ProviderError> {
        request.check(PROVIDER, CAPABILITIES)?;
        let has_zone = request.network.is_some_and(|network| network.dns_zone.is_some());
        (!has_zone).ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("RDS takes no DNS zone for its network")))?;
        request.sources.map(security_groups).transpose().map(drop)
    }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let Request { name, origin, capacity, network, sources, expires_at } = request;
        let (storage, groups) = (capacity.storage_bytes.map(|bytes| PROVIDER.gibibytes(bytes)).transpose()?, sources.map(security_groups).transpose()?);
        let source = match origin {
            Origin::Empty { .. } => None,
            Origin::Restored { server, point: Point::Backup(_) } => present(read(self, self.location(), server).await)?,
            Origin::Restored { server, point: Point::Latest | Point::Time(_) } => Some(read(self, self.location(), server).await?),
        };
        let (client, zone, source) = (write_client(self, self.location()), self.zone_name().await?, source.as_ref());
        let subnet = network.map(|network| network.id.as_str()).or_else(|| source?.db_subnet_group()?.db_subnet_group_name()).map(str::to_owned);
        let public = network.map(|network| network.public).or_else(|| source?.publicly_accessible());
        let groups = groups.or_else(|| Some(source?.vpc_security_groups().iter().filter_map(|group| group.vpc_security_group_id().map(str::to_owned)).collect())).filter(|groups| !groups.is_empty());
        let parameters = source.and_then(|source| source.db_parameter_groups().iter().find_map(|group| group.db_parameter_group_name().map(str::to_owned)));
        let (iops, throughput) = source.map_or_default(provisioned);
        macro_rules! submit {
            ($call:expr) => {{
                let call = $call.db_instance_class(&capacity.size).set_multi_az(capacity.nodes.map(|nodes| nodes.get() > 1)).set_availability_zone(zone).copy_tags_to_snapshot(true);
                let call = call.set_tags(Some(tags(marks(owner, expires_at)))).set_db_subnet_group_name(subnet).set_publicly_accessible(public).set_vpc_security_group_ids(groups);
                let call = call.set_db_parameter_group_name(parameters).set_enable_iam_database_authentication(source.and_then(DbInstance::iam_database_authentication_enabled));
                let call = call.set_storage_type(source.and_then(|source| source.storage_type().map(str::to_owned))).set_iops(iops).set_storage_throughput(throughput);
                let answer = call.send().await.map_err(write_error)?;
                Ok(Submission { id: answer.db_instance.and_then(|native| native.db_instance_identifier), operation: Operation::default() })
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
                submit!(call.master_username(user.unwrap_or("administrator")).manage_master_user_password(password.is_none()).set_master_user_password(password))
            }
            Origin::Restored { server, point: Point::Backup(backup) } => {
                let is_available = self.backups(server).await?.iter().any(|copy| copy.id == *backup && copy.ready);
                is_available.ok_or_else(|| PROVIDER.refuse(backup, Refusal::State("the source instance has no such available snapshot")))?;
                let call = client.restore_db_instance_from_db_snapshot().db_instance_identifier(name).db_snapshot_identifier(backup).set_allocated_storage(storage);
                submit!(call.set_backup_retention_period(expires_at.map(|_| 0)))
            }
            Origin::Restored { server, point: Point::Latest } => submit!(restore(server).use_latest_restorable_time(true)),
            Origin::Restored { server, point: Point::Time(at) } => submit!(restore(server).restore_time(DateTime::from_jiff(*at))),
        }
    }

    async fn mark(&self, server: &Observation<Server>, owner: Uuid) -> Result<Operation, ProviderError> { add_tags(self, server, [(Owner::KEY, owner.to_string())]).await }

    async fn apply(&self, server: &Observation<Server>, change: &Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let Missing { capacity, sources, expires_at, managed_administrator } = change.missing(Some(&server.observed));
        if let Some(at) = expires_at {
            return add_tags(self, server, marks(PROVIDER.owner(server)?, Some(at))).await;
        }
        let (native, groups) = (current(self, server).await?, sources.as_deref().map(security_groups).transpose()?);
        let (nodes, storage) = capacity.as_ref().map_or_default(|capacity| (capacity.nodes, capacity.storage_bytes));
        let grown = storage.map(|bytes| PROVIDER.gibibytes(bytes)).transpose()?;
        let call = write_client(self, &server.location).modify_db_instance().db_instance_identifier(&server.identity.id).apply_immediately(true);
        let call = call.set_vpc_security_group_ids(groups).set_manage_master_user_password(managed_administrator.then_some(true));
        let call = call.set_db_instance_class(capacity.map(|capacity| capacity.size)).set_multi_az(nodes.map(|nodes| nodes.get() > 1));
        let call = call.set_allocated_storage(grown).set_iops(grown.and(provisioned(&native).0));
        call.send().await.map(|_| Operation::default()).map_err(|failure| {
            let is_changing = server.failure().is_none() && failure.as_service_error().is_some_and(ModifyDBInstanceError::is_invalid_db_instance_state_fault);
            let refusal = write_error(failure);
            if is_changing { refusal.unconfirmed() } else { refusal }
        })
    }

    async fn delete(&self, server: &Observation<Server>, request: Uuid) -> Result<Operation, ProviderError> {
        let call = write_client(self, &server.location).delete_db_instance().db_instance_identifier(&server.identity.id);
        let takes_snapshot = server.observed.state.as_deref().is_none_or(|status| status != "creating" && !LOST.contains(&status));
        let call = match server.observed.role {
            _ if server.observed.expires_at.is_some() => call.skip_final_snapshot(true).delete_automated_backups(true),
            Role::Primary if !takes_snapshot => call.skip_final_snapshot(true).delete_automated_backups(false),
            Role::Primary => call.final_db_snapshot_identifier(Owner::name("final", request)),
            Role::Replica | Role::Unknown => call.skip_final_snapshot(true),
        };
        call.send().await.map(|_| Operation::default()).map_err(write_error)
    }
}

#[async_trait]
impl DatabaseService for Account {
    // --- [CONNECTIONS]

    async fn find_host(&self, name: &str) -> Result<Option<Observation<Server>>, ProviderError> {
        let (region, id) = match ServerName::parse(name) {
            Some(ServerName { provider: Provider::Aws, region: Some(region), id: Some(id), .. }) => (region, id),
            Some(_) => return Ok(None),
            None => return find_alias(Supplier::<Server>::list(self), name).await,
        };
        let location = Location { region: Some(region), zone: None };
        let Some(native) = present(read(self, &location, &id).await)? else { return Ok(None) };
        Ok(Some(Observation { location, ..observe(&native)? }).filter(|server| server.observed.endpoint(Route::Host(name)).is_some()))
    }

    async fn administrator_login(&self, server: &Observation<Server>, _: &Endpoint) -> Result<Option<Login>, ProviderError> {
        let native = current(self, server).await?;
        if native.master_user_secret().is_none() {
            return Ok(None);
        }
        let refuse = |reason| PROVIDER.refuse(&server.identity.id, Refusal::State(reason));
        let (arn, user) = managed_administrator(&native).ok_or_else(|| refuse("the administrator login is not ready"))?;
        let secret = secret(&self.at(&server.location), arn, None).await?.ok_or_else(|| refuse("the secret of its administrator no longer exists"))?;
        let Credentials { password } = http::parse(secret.value.expose_secret()).map_err(ProviderError::sdk(PROVIDER, "decode the RDS login"))?;
        Ok(Some(Login { user: user.to_owned(), password }))
    }

    async fn identity_login(&self, server: &Observation<Server>, endpoint: &Endpoint, user: &str) -> Result<Login, ProviderError> {
        let is_enabled = current(self, server).await?.iam_database_authentication_enabled() == Some(true);
        is_enabled.ok_or_else(|| PROVIDER.refuse(&server.identity.id, Refusal::State("its IAM database authentication is off")))?;
        let signer = auth_token::Config::builder().hostname(endpoint.host.to_string()).port(endpoint.port.get().into()).username(user).build().map(AuthTokenGenerator::new);
        let token = async { signer?.auth_token(&self.at(&server.location)).await }.await.map_err(ProviderError::sdk(PROVIDER, "sign the RDS login"))?;
        Ok(Login { user: user.to_owned(), password: token.as_str().into() })
    }

    async fn reset_administrator(&self, _: &Observation<Server>, _: &str, _: Option<&SecretString>, _: Uuid) -> Result<Operation, ProviderError> { Ok(Operation::default()) }

    async fn trust(&self, server: &Observation<Server>) -> Result<Trust, ProviderError> {
        let region = self.at(&server.location).region().map_or_default(ToString::to_string);
        self.cache.get(&region, async || certificate_authorities(&region).await).await
    }

    // --- [COPIES]

    fn copying(&self, _: &Observation<Server>, point: &Point) -> Result<Copying, ProviderError> {
        let includes_creation = !matches!(point, Point::Backup(_));
        Ok(Copying { method: CopyMethod::Restore, billing: Billing { includes_creation, minimum_seconds: 10 * 60, .. }, nests: false, .. })
    }

    async fn window(&self, server: &Observation<Server>) -> Result<RangeInclusive<Timestamp>, ProviderError> {
        let backups = Client::new(&self.at(&server.location)).describe_db_instance_automated_backups().dbi_resource_id(&server.identity.immutable).send().await.map_err(read_error)?;
        let earliest = backups.db_instance_automated_backups().iter().filter_map(|backup| backup.restore_window()?.earliest_time()?.to_jiff().ok()).min();
        let (_, latest) = self.latest(server).await?;
        Ok(earliest.or(server.observed.created_at).unwrap_or(latest)..=latest)
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        let rows = Client::new(self.config()).describe_db_snapshots().filters(Filter::builder().name("db-instance-id").values(server).build()).into_paginator().items().send();
        let backups = items(rows).map(|native| {
            let native = native?;
            Ok(Backup {
                id: native.db_snapshot_identifier.ok_or_else(|| ProviderError::incomplete(PROVIDER, "an RDS snapshot"))?,
                created_at: native.original_snapshot_create_time.or(native.snapshot_create_time).and_then(|at| at.to_jiff().ok()),
                bytes: native.full_snapshot_size_in_bytes.and_then(|size| size.try_into().ok()),
                ready: native.status.as_deref() == Some("available"),
            })
        });
        backups.try_collect().await
    }

    async fn latest(&self, server: &Observation<Server>) -> Result<(Point, Timestamp), ProviderError> {
        let latest = current(self, server).await?.latest_restorable_time.and_then(|at| at.to_jiff().ok());
        latest
            .map(|at| at - SignedDuration::from_secs(1))
            .map(|at| (Point::Time(at), at))
            .ok_or_else(|| PROVIDER.refuse(&server.identity.id, Refusal::State("it keeps no log to restore from, as its automated backups are off or have not run yet")))
    }

    // --- [OFFERS]

    async fn find_offer(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
        let (client, region) = (Client::new(self.config()), self.region()?);
        let rows = client.describe_orderable_db_instance_options().engine("postgres").db_instance_class(terms.size).into_paginator().page_size(1000).items().send();
        let classes = [("instanceType", terms.size), ("databaseEngine", "PostgreSQL"), ("productFamily", "Database Instance")];
        let products = self.products(Query { service: "AmazonRDS", region: Some(region), terms: &classes }, terms.at);
        let (orderable, products, extensions) = join3(items(rows).try_collect::<Vec<_>>(), products, extensions(&client, terms.major)).await;
        let orderable = orderable?;
        let options = orderable.iter().filter(|row| terms.major.is_none() || row.engine_version().and_then(major_version) == terms.major).collect::<Vec<_>>();
        let supported = |feature: fn(&OrderableDbInstanceOption) -> Option<bool>| options.iter().copied().map(feature).all_equal_value().ok().flatten();
        let replicas = supported(OrderableDbInstanceOption::read_replica_capable);
        let attribute = |name: &str| products.as_deref().unwrap_or_default().iter().map(|product| product.attribute(name)).all_equal_value().ok().flatten();
        let is_single = |product: &Product| product.attribute("group").is_none() && product.has("deploymentOption", "Single-AZ");
        let (extensions, unread) = extensions.map_or_else(|error| (None, Some(Report::new(error).to_string())), |names| (names, None));
        let unreported = replicas.is_none().then(|| format!("Read replica support differs or is unreported for {}", terms.size));
        Ok((!orderable.is_empty()).then(|| Offer {
            engine: terms.engine,
            versions: Some(orderable.iter().filter_map(|row| row.engine_version().map(str::to_owned)).collect()),
            zones: options.iter().flat_map(|row| row.availability_zones()).filter_map(|zone| zone.name().map(str::to_owned)).collect(),
            storage: options.iter().filter_map(|row| row.storage_type().map(str::to_owned)).collect(),
            high_availability: supported(OrderableDbInstanceOption::multi_az_capable),
            replicas,
            memory_bytes: attribute("memory").and_then(|size| size.parse::<ByteSize>().ok()).map(|size| size.as_u64()),
            vcpus: attribute("vcpu").and_then(|count| count.parse().ok()),
            extensions,
            estimate: Estimate::new(terms.size, &products, is_single),
            notes: unread.into_iter().chain(unreported).collect(),
            ..
        }))
    }
}

// --- [READS]

async fn read(account: &Account, location: &Location, id: &str) -> Result<DbInstance, ProviderError> {
    let answer = Client::new(&account.at(location)).describe_db_instances().db_instance_identifier(id).send().await.map_err(read_error)?;
    answer.db_instances.into_iter().flatten().find(|native| native.db_instance_identifier() == Some(id)).ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))
}

async fn find_alias(discovery: Discovery<'_, Server>, name: &str) -> Result<Option<Observation<Server>>, ProviderError> {
    let addresses = async |host: String| lookup_host((host, 0)).await.map_or_else(|_| BTreeSet::new(), |addresses| addresses.map(|address| address.ip()).collect::<BTreeSet<_>>());
    let named = &addresses(name.to_owned()).await;
    let leads_here = async |server: &Observation<Server>| {
        let hosts = server.observed.endpoints.iter().map(|endpoint| addresses(endpoint.host.to_string()));
        join_all(hosts).await.iter().any(|host| !host.is_disjoint(named))
    };
    let servers = if named.is_empty() { Vec::new() } else { discovery.try_collect::<Vec<_>>().await? };
    let answers = join_all(servers.iter().map(leads_here)).await;
    Ok(servers.into_iter().zip(answers).find(|(_, is_named)| *is_named).map(|(server, _)| server))
}

async fn current(account: &Account, server: &Observation<Server>) -> Result<DbInstance, ProviderError> {
    let native = read(account, &server.location, &server.identity.id).await?;
    server.confirm(PROVIDER, Some(observe(&native)?)).map(|_| native)
}

async fn extensions(client: &Client, major: Option<NonZero<u16>>) -> Result<Option<BTreeSet<String>>, ProviderError> {
    let versions = items(client.describe_db_engine_versions().engine("postgres").into_paginator().items().send()).try_collect::<Vec<_>>().await?;
    let newest = versions.iter().filter_map(|version| Some((version.engine_version().and_then(major_version)?, version.db_parameter_group_family()?)));
    let Some((_, family)) = newest.filter(|(release, _)| major.is_none_or(|major| *release == major)).max_by_key(|(release, _)| *release) else { return Ok(None) };
    let settings = client.describe_engine_default_parameters().db_parameter_group_family(family).into_paginator().items().send();
    let settings = items(settings).try_collect::<Vec<_>>().await?;
    let names = settings.iter().find(|setting| setting.parameter_name() == Some("rds.extensions")).and_then(Parameter::parameter_value);
    Ok(names.map(|names| names.split(',').map(|name| name.trim().to_owned()).collect()))
}

async fn certificate_authorities(region: &str) -> Result<Trust, ProviderError> {
    let store = match home_region(region).as_str() {
        "cn-northwest-1" => "https://rds-truststore.s3.cn-north-1.amazonaws.com.cn",
        "eusc-de-east-1" => "https://rds-truststore.s3.eusc-de-east-1.amazonaws.eu",
        "us-gov-west-1" => "https://truststore.pki.us-gov-west-1.rds.amazonaws.com",
        "us-east-1" => "https://truststore.pki.rds.amazonaws.com",
        _ => return Ok(Trust::Unknown),
    };
    let store = http::Client::hosted(PROVIDER, store)?;
    let bundle = store.send(store.request(Method::GET, [region, &format!("{region}-bundle.pem")])?).await?.body;
    String::from_utf8(bundle.into()).map(Trust::Authority).map_err(ProviderError::sdk(PROVIDER, "decode the RDS certificate authorities"))
}

// --- [WRITES]

fn write_client(account: &Account, location: &Location) -> Client { Client::from_conf(Builder::from(&account.at(location)).retry_classifier(SafeMutationRetries).build()) }

fn tags(marks: impl IntoIterator<Item = (&'static str, String)>) -> Vec<Tag> { marks.into_iter().map(|(key, value)| Tag::builder().key(key).value(value).build()).collect() }

async fn add_tags(account: &Account, server: &Observation<Server>, marks: impl IntoIterator<Item = (&'static str, String)>) -> Result<Operation, ProviderError> {
    let marks = tags(marks);
    let arn = current(account, server).await?.db_instance_arn.ok_or_else(|| ProviderError::incomplete(PROVIDER, &server.identity.id))?;
    write_client(account, &server.location).add_tags_to_resource().resource_name(arn).set_tags(Some(marks)).send().await.map(|_| Operation::default()).map_err(write_error)
}

fn security_groups(sources: &BTreeSet<Source>) -> Result<Vec<String>, ProviderError> {
    Source::rules(sources, PROVIDER, "RDS admits the members of its security groups", |source| if let Source::SecurityGroup(id) = source { Some(id.clone()) } else { None })
}

// --- [OBSERVATIONS]

fn managed_administrator(native: &DbInstance) -> Option<(&str, &str)> {
    let secret = native.master_user_secret()?;
    let arn = secret.secret_arn().filter(|arn| !arn.is_empty())?;
    let user = native.master_username().filter(|user| !user.is_empty())?;
    matches!(secret.secret_status(), Some("active" | "impaired")).then_some((arn, user))
}

fn provisioned(native: &DbInstance) -> (Option<i32>, Option<i32>) {
    let iops = native.iops.filter(|iops| matches!((native.storage_type(), iops), (Some("io1" | "io2"), _) | (Some("gp3"), 3001..)));
    (iops, native.storage_throughput.filter(|throughput| native.storage_type() == Some("gp3") && *throughput > 125))
}

fn condition(native: &DbInstance) -> Condition {
    let is_signing_in = native.master_user_secret().is_none() || managed_administrator(native).is_some();
    match native.db_instance_status().unwrap_or_default() {
        "available" | "storage-initialization" | "storage-optimization" => is_signing_in.into(),
        "delete-precheck" | "deleting" => Condition::Leaving,
        status
            if LOST.contains(&status) || matches!(status, "inaccessible-encryption-credentials-recoverable" | "incompatible-option-group" | "incompatible-parameters" | "stopped" | "storage-full") =>
            Condition::Failed(format!("the server is {status}")),
        _ => Condition::Pending,
    }
}

fn observe(native: &DbInstance) -> Result<Observation<Server>, ProviderError> {
    let missing = || ProviderError::incomplete(PROVIDER, native.db_instance_identifier().unwrap_or("an RDS instance"));
    let (id, immutable) = native.db_instance_identifier().zip(native.dbi_resource_id()).ok_or_else(missing)?;
    let origins = [native.db_cluster_identifier(), native.read_replica_source_db_instance_identifier(), native.read_replica_source_db_cluster_identifier()];
    let role = match origins.map(Option::unwrap_or_default) {
        ["", "", ""] => Role::Primary,
        ["", ..] => Role::Replica,
        _ => Role::Unknown,
    };
    let address = native.endpoint().and_then(|endpoint| Some((Host::parse(endpoint.address()?).ok()?, endpoint.port()?.try_into().ok().and_then(NonZero::<u16>::new)?)));
    let password = native.master_user_secret().map_or(AdministratorSource::Caller, |_| AdministratorSource::SecretStore);
    let marks = || native.tag_list().iter().filter_map(|tag| tag.key().zip(tag.value()));
    let observed = Server {
        engine: match native.engine().ok_or_else(missing)? {
            "postgres" => Engine::Postgres.into(),
            engine => Software::Other(engine.to_owned()),
        },
        version: native.engine_version().map(str::to_owned),
        capacity: native.db_instance_class().map(|size| capacity(size.to_owned(), native.multi_az() == Some(true), native.allocated_storage())),
        state: native.db_instance_status().map(str::to_owned),
        role,
        zone: native.availability_zone().map(str::to_owned),
        network: native.db_subnet_group().and_then(|group| group.db_subnet_group_name()).map(|id| Network { id: id.to_owned(), dns_zone: None, public: native.publicly_accessible() != Some(false) }),
        sources: Some(native.vpc_security_groups().iter().filter_map(|group| Some(Source::SecurityGroup(group.vpc_security_group_id()?.to_owned()))).collect()),
        endpoints: address.map(|(host, port)| Endpoint { host, port, role, private: (native.publicly_accessible() == Some(false)).then_some(true), .. }).into_iter().collect(),
        administrator: native.master_username().map(|user| AdministratorLogin { user: user.to_owned(), database: "postgres".to_owned(), password }),
        created_at: native.instance_create_time().and_then(|at| at.to_jiff().ok()),
        expires_at: marks().find(|(key, _)| *key == EXPIRY).and_then(|(_, at)| expiry(at)),
        ..
    };
    Ok(Observation { name: Some(id.to_owned()), ..Observation::new(id, immutable, Owner::among(marks()), condition(native), observed) })
}
