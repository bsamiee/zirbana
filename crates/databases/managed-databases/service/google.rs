use core::{iter, num::NonZero, ops::RangeInclusive};
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, sync::Arc};

use async_trait::async_trait;
use bytesize::MIB;
use futures::{StreamExt, TryFutureExt, TryStreamExt, future::join3, stream};
use google_cloud_gax::paginator::Paginator;
use google_cloud_sql_v1::client::{SqlBackupsService, SqlConnectService, SqlFlagsService, SqlInstancesService, SqlTiersService};
use google_cloud_sql_v1::model::dns_name_mapping::{ConnectionType, DnsScope};
use google_cloud_sql_v1::model::ip_configuration::SslMode;
use google_cloud_sql_v1::model::settings::{Edition, SqlActivationPolicy};
use google_cloud_sql_v1::model::{
    AclEntry, BackupConfiguration, CloneContext, DatabaseInstance, FinalBackupConfig, Flag, InstancesCloneRequest, InstancesRestoreBackupRequest, IpConfiguration, LocationPreference, Settings,
    SqlAvailabilityType, SqlInstanceType, SqlInstancesCloneRequest, SqlInstancesDeleteRequest, SqlInstancesInsertRequest, SqlInstancesPatchRequest, SqlInstancesRestoreBackupRequest,
    SqlInstancesUpdateRequest, SqlIpAddressType, SqlUsersUpdateRequest, Tier, User, connect_settings, ip_configuration,
};
use google_cloud_sql_v1::{model::backup::SqlBackupState, model::database_instance::SqlInstanceState, model::database_instance::sql_out_of_disk_report::SqlOutOfDiskState};
use ipnet::IpNet;
use jiff::Timestamp;
use reqwest::StatusCode;
use rust_decimal::Decimal;
use secrecy::{ExposeSecret, SecretString};
use url::Host;
use uuid::Uuid;
use zirbana_accounts::google::{Mutation, Project, items, optional};
use zirbana_accounts::{
    Condition, Discovery, Guarantees, Idempotency, Location, Lookup, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, Supplier, present,
};
use zirbana_costs::Gap;
use zirbana_costs::prices::{Estimate, google::Meters};

use super::instances::{EXPIRY, capacity, expiry, marks};
use super::{DatabaseService, Trust, find_endpoint};
use crate::endpoints::ServerName;
use crate::offers::{Offer, Terms};
use crate::servers::{
    AdministratorLogin, AdministratorSource, Backup, Billing, Capabilities, Capacity, Change, CopyMethod, Copying, Endpoint, Engine, Login, Missing, Network, Origin, Point, Request, Role, Server,
    Software, Source,
};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

const ADMINISTRATOR: &str = "postgres";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Server> for Project {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, Server> {
        let rows = async move {
            let client = self.client.open(SqlInstancesService::builder()).await?;
            let pages = stream::unfold(client.list().set_project(&self.id).by_page(), async |mut pages| pages.next().await.map(|page| (page, pages)));
            let rows = pages.map_err(ProviderError::sdk(PROVIDER, "list the Cloud SQL instances")).map_ok(|page| {
                let unreachable = page.warnings.into_iter().filter(|warning| !warning.region.is_empty());
                let unread = unreachable.map(|warning| Err(ProviderError::unread(warning.region)(ProviderError::sdk(PROVIDER, "reach the region")(warning.message))));
                stream::iter(page.items.into_iter().map(observe).chain(unread))
            });
            Ok::<_, ProviderError>(rows.try_flatten())
        };
        rows.try_flatten_stream().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Server>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return lookup.select(PROVIDER, self.list()).await };
        present(read(self, id).await)?.map(observe).transpose()
    }

    // --- [ORDERS]

    fn check(&self, request: &Request<'_>) -> Result<(), ProviderError> {
        request.check(PROVIDER, Capabilities { .. })?;
        match request.origin {
            Origin::Empty { administrator: Some(Login { user, .. }), .. } if user != ADMINISTRATOR => Err(PROVIDER.refuse(user, Refusal::Unsupported("Cloud SQL sets the password of postgres alone"))),
            Origin::Empty { version, .. } => database_version(request.name, version).map(drop),
            Origin::Restored { .. } => Ok(()),
        }?;
        request.sources.map(networks).transpose().map(drop)
    }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let name = match request.origin {
            Origin::Restored { point: Point::Latest | Point::Time(_), .. } if named_owner(request.name) != Some(Owner::Request(owner)) => Owner::name(request.name, owner),
            Origin::Empty { .. } | Origin::Restored { .. } => request.name.to_owned(),
        };
        let request = Request { name: &name, ..request };
        let operation = match request.origin {
            Origin::Empty { version, administrator, .. } => {
                let access = IpConfiguration::new().set_ipv4_enabled(true).set_ssl_mode(SslMode::EncryptedOnly);
                let body = DatabaseInstance::new()
                    .set_name(&name)
                    .set_region(self.region()?)
                    .set_settings(ordered(self, &request, owner, access)?)
                    .set_database_version(database_version(&name, version)?.as_str())
                    .set_root_password(administrator.map_or_default(|login| login.password.expose_secret().to_owned()));
                SqlInstancesInsertRequest::new().set_body(body).submit(self).await
            }
            Origin::Restored { .. } if let Some(server) = Supplier::<Server>::find(self, Lookup::Id(&name)).await? =>
                server.is_owned_by(owner).then(Operation::default).ok_or_else(|| PROVIDER.refuse(&name, Refusal::State("it exists, and a restore would replace its data"))),
            Origin::Restored { server, point: Point::Backup(backup) } => Box::pin(restore(self, &request, owner, server, backup)).await,
            Origin::Restored { server, point: Point::Latest } => Box::pin(clone_instance(self, &request, server, None)).await,
            Origin::Restored { server, point: Point::Time(at) } => Box::pin(clone_instance(self, &request, server, Some(*at))).await,
        };
        Ok(Submission::new(&name, operation?))
    }

    // --- [CHANGES]

    async fn mark(&self, server: &Observation<Server>, owner: Uuid) -> Result<Operation, ProviderError> {
        let id = &server.identity.id;
        let body = DatabaseInstance::new().set_settings(Settings::new().set_user_labels(labels(id, owner, None)));
        SqlInstancesPatchRequest::new().set_instance(id).set_body(body).submit(self).await
    }

    async fn apply(&self, server: &Observation<Server>, change: &Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let (id, native) = (&server.identity.id, current(self, server).await?);
        let settings = changed(native.settings.unwrap_or_default(), (id, PROVIDER.owner(server)?), change.missing(Some(&server.observed)))?;
        let body = DatabaseInstance::new().set_database_version(native.database_version).set_settings(settings);
        SqlInstancesUpdateRequest::new().set_instance(id).set_body(body).submit(self).await.map_err(|refusal| match refusal.status() {
            Some(StatusCode::PRECONDITION_FAILED) => refusal.unconfirmed(),
            _ => refusal,
        })
    }

    async fn delete(&self, server: &Observation<Server>, _: Uuid) -> Result<Operation, ProviderError> {
        let is_configured = current(self, server).await?.settings.and_then(|settings| settings.final_backup_config?.enabled) == Some(true);
        let copy = match server.observed.expires_at {
            Some(_) => Some(false),
            None => (server.observed.role != Role::Replica && !is_configured).then_some(true),
        };
        SqlInstancesDeleteRequest::new().set_instance(&server.identity.id).set_or_clear_enable_final_backup(copy).submit(self).await
    }
}

#[async_trait]
impl DatabaseService for Project {
    // --- [CONNECTIONS]

    async fn find_host(&self, name: &str) -> Result<Option<Observation<Server>>, ProviderError> {
        match ServerName::parse(name) {
            Some(ServerName { account: Some(project), region, id: Some(id), .. }) if project == self.id =>
                Ok(present(read(self, &id).await)?.map(observe).transpose()?.filter(|server| server.location.region == region)),
            Some(ServerName { account: Some(_), .. }) => Ok(None),
            Some(ServerName { account: None, .. }) | None => find_endpoint(Supplier::<Server>::list(self), name).await,
        }
    }

    async fn identity_login(&self, _: &Observation<Server>, _: &Endpoint, user: &str) -> Result<Login, ProviderError> {
        Ok(Login { user: user.strip_suffix(".gserviceaccount.com").unwrap_or(user).to_owned(), password: self.client.token().await?.into() })
    }

    async fn trust(&self, server: &Observation<Server>) -> Result<Trust, ProviderError> {
        let client = self.client.open(SqlConnectService::builder()).await?;
        let answer = client.get_connect_settings().set_project(&self.id).set_instance(&server.identity.id).send().await;
        let settings = answer.map_err(ProviderError::sdk(PROVIDER, "read the certificate authorities of the Cloud SQL instance"))?;
        Ok(match (settings.server_ca_cert, settings.server_ca_mode) {
            (None, _) => Trust::Unknown,
            (Some(authority), connect_settings::CaMode::Unspecified | connect_settings::CaMode::GoogleManagedInternalCa) => Trust::Server(authority.cert),
            (Some(authority), _) => Trust::Authority(authority.cert),
        })
    }

    async fn reset_administrator(&self, server: &Observation<Server>, user: &str, password: Option<&SecretString>, _: Uuid) -> Result<Operation, ProviderError> {
        let login = User::new().set_password(password.map_or_default(ExposeSecret::expose_secret));
        SqlUsersUpdateRequest::new().set_instance(&server.identity.id).set_name(user).set_body(login).submit(self).await
    }

    // --- [COPIES]

    fn copying(&self, server: &Observation<Server>, point: &Point) -> Result<Copying, ProviderError> {
        (server.observed.role == Role::Primary).ok_or_else(|| PROVIDER.refuse(&server.identity.id, Refusal::Unsupported("Cloud SQL clones no replica. Copy its primary")))?;
        let method = match point {
            Point::Latest if clone_zone(self, &server.observed).is_none() => CopyMethod::Clone,
            Point::Latest | Point::Time(_) | Point::Backup(_) => CopyMethod::Restore,
        };
        Ok(Copying { method, billing: Billing { .. }, .. })
    }

    async fn window(&self, server: &Observation<Server>) -> Result<RangeInclusive<Timestamp>, ProviderError> {
        let id = &server.identity.id;
        let answer = self.client.open(SqlInstancesService::builder()).await?.get_latest_recovery_time().set_project(&self.id).set_instance(id).send().await;
        let answer = answer.map_err(ProviderError::sdk(PROVIDER, "read the times the Cloud SQL instance can return to"))?;
        let latest = answer.latest_recovery_time.and_then(timestamp).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("it keeps no log to restore from")))?;
        Ok(answer.earliest_recovery_time.and_then(timestamp).or(server.observed.created_at).unwrap_or(latest)..=latest)
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        let client = self.client.open(SqlBackupsService::builder()).await?;
        let listed = items(client.list_backups().set_parent(format!("projects/{}", self.id)).set_filter(format!("instance={server:?}")).by_item());
        let copies = listed.map_ok(|copy| Backup {
            id: copy.name,
            created_at: copy.backup_interval.and_then(|interval| interval.start_time).and_then(timestamp),
            bytes: copy.max_chargeable_bytes.and_then(|bytes| bytes.try_into().ok()),
            ready: copy.state == SqlBackupState::Successful,
        });
        copies.try_collect().await
    }

    // --- [OFFERS]

    async fn find_offer(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
        let (size, region, client) = (terms.size, self.region()?, &self.client);
        let tiers = async || {
            let answer = client.open(SqlTiersService::builder()).await?.list().set_project(&self.id).send().await;
            answer.map(|answer| Arc::<[Tier]>::from(answer.items)).map_err(ProviderError::sdk(PROVIDER, "list the Cloud SQL tiers"))
        };
        let version = terms.major.map_or_default(|major| format!("POSTGRES_{major}"));
        let flags = async || {
            let answer = client.open(SqlFlagsService::builder()).await?.list().set_database_version(&version).send().await;
            answer.map(|answer| Arc::<[Flag]>::from(answer.items)).map_err(ProviderError::sdk(PROVIDER, "list the PostgreSQL releases of Cloud SQL"))
        };
        let (tiers, flags, meters) = join3(client.cache.get(&self.id, tiers), client.cache.get(&version, flags), Meters::read(client, "9662-B51E-5089", region, terms.at)).await;
        let tier = tiers?.iter().find(|tier| tier.tier == size).cloned().unwrap_or_default();
        let (edition, vcpus, declared_memory) = match size.split('-').collect::<Vec<_>>().as_slice() {
            ["db", "custom", .., cpus, memory] => (Some(String::new()), cpus.parse::<u32>().ok(), memory.parse::<u64>().ok().map(|mebibytes| mebibytes.saturating_mul(MIB))),
            ["db", "n1", _, cpus] => (Some(String::new()), cpus.parse().ok(), None),
            ["db", "perf", "optimized", series, cpus] | ["db", series, _, cpus] => (Some(format!("Enterprise Plus {series} ")), cpus.parse().ok(), None),
            _ => (None, None, None),
        };
        let memory_bytes = u64::try_from(tier.ram).ok().filter(|bytes| *bytes > 0).or(declared_memory);
        let parts = edition.zip(vcpus).zip(memory_bytes).map(|((edition, vcpus), bytes)| {
            [("vCPU", Decimal::from(vcpus)), ("RAM", Decimal::from(bytes))].map(|(part, quantity)| (format!("Cloud SQL for PostgreSQL: Zonal - {edition}{part}"), quantity))
        });
        let unpriced = || Gap::Omitted(format!("The price list does not say which rates {size} is billed at")).into();
        let estimate = meters.as_ref().map_or_else(Estimate::unknown, |meters| parts.map_or_else(unpriced, |parts| meters.hourly(size, &parts)));
        let is_unplaced = memory_bytes.is_some() && tier.region.is_empty();
        let missing = "Cloud SQL lists no release compatibility, zones, storage types or extensions for a tier, and bills storage and a standby beside it".to_owned();
        let unplaced = is_unplaced.then(|| format!("Cloud SQL does not state whether {region} offers {size}"));
        let notes = iter::once(missing).chain(unplaced).chain(flags.as_ref().err().map(|error| Report::new(error).to_string())).collect();
        let versions = flags.ok().map(|flags| {
            let releases = flags.iter().flat_map(|flag| &flag.applies_to);
            releases.filter_map(|release| release.name()?.strip_prefix("POSTGRES_").map(str::to_owned)).collect()
        });
        let is_offered = is_unplaced || tier.region.iter().any(|name| name == region);
        Ok(is_offered.then_some(Offer { engine: terms.engine, versions, memory_bytes, vcpus, estimate, notes, .. }))
    }
}

// --- [READS]

async fn read(project: &Project, id: &str) -> Result<DatabaseInstance, ProviderError> {
    let client = project.client.open(SqlInstancesService::builder()).await?;
    client.get().set_project(&project.id).set_instance(id).send().await.map_err(ProviderError::sdk(PROVIDER, "read the Cloud SQL instance"))
}

async fn current(project: &Project, server: &Observation<Server>) -> Result<DatabaseInstance, ProviderError> {
    let native = read(project, &server.identity.id).await?;
    server.confirm(PROVIDER, Some(observe(native.clone())?)).map(|_| native)
}

// --- [ORDERS]

async fn restore(project: &Project, request: &Request<'_>, owner: Uuid, server: &str, backup: &str) -> Result<Operation, ProviderError> {
    let backups = project.client.open(SqlBackupsService::builder()).await?;
    let copy = optional(backups.get_backup().set_name(backup).send().await, "read the Cloud SQL backup")?
        .filter(|copy| copy.instance == server && copy.database_version.name().is_some_and(|version| version.starts_with("POSTGRES_")))
        .ok_or_else(|| PROVIDER.refuse(backup, Refusal::State("the stated server has no such PostgreSQL backup")))?;
    let access = copy.instance_settings.and_then(|source| source.settings?.ip_configuration).unwrap_or_default();
    let target = DatabaseInstance::new().set_name(request.name).set_region(project.region()?).set_settings(ordered(project, request, owner, access)?);
    let body = InstancesRestoreBackupRequest::new().set_backup(copy.name).set_restore_instance_settings(target);
    SqlInstancesRestoreBackupRequest::new().set_instance(request.name).set_body(body).submit(project).await
}

async fn clone_instance(project: &Project, request: &Request<'_>, server: &str, at: Option<Timestamp>) -> Result<Operation, ProviderError> {
    let source = Supplier::<Server>::find(project, Lookup::Id(server)).await?.ok_or_else(|| PROVIDER.refuse(server, Refusal::Absent))?;
    let is_at_source =
        source.location.region.as_deref() == Some(project.region()?) && request.network.is_none_or(|desired| source.observed.network.as_ref().is_some_and(|current| current.id == desired.id));
    is_at_source.ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("a clone keeps the region and network of its source")))?;
    if let Some(at) = at {
        let is_logged = project.window(&source).await?.contains(&at);
        is_logged.ok_or_else(|| PROVIDER.refuse(format_args!("{server} at {at}"), Refusal::State("the server keeps no log that reaches that time")))?;
    }
    let zone = at.map_or_else(|| clone_zone(project, &source.observed), |_| project.location.zone.as_ref());
    let copy = CloneContext::new()
        .set_destination_instance_name(request.name)
        .set_or_clear_point_in_time(at.map(|at| google_cloud_wkt::Timestamp::clamp(at.as_second(), at.subsec_nanosecond())))
        .set_or_clear_preferred_zone(zone.cloned());
    SqlInstancesCloneRequest::new().set_instance(server).set_body(InstancesCloneRequest::new().set_clone_context(copy)).submit(project).await
}

fn clone_zone<'project>(project: &'project Project, source: &Server) -> Option<&'project String> { project.location.zone.as_ref().filter(|selected| source.zone.as_ref() != Some(*selected)) }

fn ordered(project: &Project, request: &Request<'_>, owner: Uuid, access: IpConfiguration) -> Result<Settings, ProviderError> {
    let access = request.network.into_iter().fold(access, |access, network| access.set_ipv4_enabled(network.public).set_private_network(&network.id));
    let backups = BackupConfiguration::new().set_enabled(true).set_point_in_time_recovery_enabled(true);
    let zone = project.location.zone.as_ref().map(|zone| LocationPreference::new().set_zone(zone));
    let settings = Settings::new().set_ip_configuration(access).set_backup_configuration(backups).set_or_clear_location_preference(zone);
    changed(settings.set_user_labels(labels(request.name, owner, None)), (request.name, owner), request.change(Capabilities { .. }).missing(None))
}

fn changed(settings: Settings, (name, owner): (&str, Uuid), Missing { capacity, sources, expires_at, .. }: Missing<'_>) -> Result<Settings, ProviderError> {
    let settings = sources.as_deref().map(networks).transpose()?.into_iter().fold(settings, |settings, networks| {
        let access = settings.ip_configuration.clone().unwrap_or_default().set_authorized_networks(networks);
        settings.set_ip_configuration(access)
    });
    let settings = capacity.into_iter().try_fold(settings, sized)?;
    let Some(at) = expires_at else { return Ok(settings) };
    let marks = iter::chain(settings.user_labels.clone(), labels(name, owner, Some(at))).collect::<BTreeMap<_, _>>();
    let backups = BackupConfiguration::new().set_enabled(false).set_point_in_time_recovery_enabled(false);
    let settings = settings.set_user_labels(marks).set_backup_configuration(backups).set_final_backup_config(FinalBackupConfig::new().set_enabled(false));
    Ok(settings.set_retain_backups_on_delete(false).set_deletion_protection_enabled(false))
}

fn sized(settings: Settings, Capacity { size, nodes, storage_bytes, .. }: Capacity) -> Result<Settings, ProviderError> {
    let edition = if matches!(size.split('-').nth(1), Some("custom" | "f1" | "g1" | "n1")) { Edition::Enterprise } else { Edition::EnterprisePlus };
    let availability = nodes.map(|nodes| if nodes.get() > 1 { SqlAvailabilityType::Regional } else { SqlAvailabilityType::Zonal });
    let settings = availability.into_iter().fold(settings.set_tier(size).set_edition(edition), Settings::set_availability_type);
    storage_bytes.into_iter().try_fold(settings, |settings, bytes| Ok(settings.set_data_disk_size_gb(PROVIDER.gibibytes::<i64>(bytes)?)))
}

fn database_version(name: &str, version: Option<&str>) -> Result<String, ProviderError> {
    version.map(|version| format!("POSTGRES_{version}")).ok_or_else(|| PROVIDER.refuse(name, "Cloud SQL creates MySQL unless the request states a PostgreSQL version"))
}

fn networks(sources: &BTreeSet<Source>) -> Result<Vec<AclEntry>, ProviderError> {
    let entry = |source: &Source| match source {
        Source::Network(IpNet::V4(network)) if !network.addr().is_private() => Some(AclEntry::new().set_value(network.to_string())),
        Source::Network(_) | Source::Machine(_) | Source::Tag(_) | Source::SecurityGroup(_) | Source::Other(_) => None,
    };
    Source::rules(sources, PROVIDER, "Cloud SQL admits public IPv4 networks alone", entry)
}

// --- [OBSERVATIONS]

fn observe(native: DatabaseInstance) -> Result<Observation<Server>, ProviderError> {
    let nonempty = |text: String| (!text.is_empty()).then_some(text);
    let (family, version) = native.database_version.name().and_then(|name| name.split_once('_')).ok_or_else(|| ProviderError::incomplete(PROVIDER, &native.name))?;
    let (engine, port) = match family {
        "POSTGRES" => (Engine::Postgres.into(), const { NonZero::new(5432).unwrap() }),
        "MYSQL" => (Software::Other("mysql".to_owned()), const { NonZero::new(3306).unwrap() }),
        family => (Software::Other(family.to_ascii_lowercase()), const { NonZero::new(1433).unwrap() }),
    };
    let role = match native.instance_type {
        SqlInstanceType::ReadReplicaInstance | SqlInstanceType::ReadPoolInstance => Role::Replica,
        SqlInstanceType::CloudSqlInstance => Role::Primary,
        _ => Role::Unknown,
    };
    let settings = native.settings.unwrap_or_default();
    let access = settings.ip_configuration.unwrap_or_default();
    let addresses = native.ip_addresses.into_iter().filter_map(|mapping| match mapping.r#type {
        SqlIpAddressType::Primary => Some((mapping.ip_address, false)),
        SqlIpAddressType::Private => Some((mapping.ip_address, true)),
        _ => None,
    });
    let names = native.dns_names.into_iter().filter_map(|mapping| match (mapping.dns_scope, mapping.connection_type) {
        (DnsScope::Instance, ConnectionType::Public) => Some((mapping.name, false)),
        (DnsScope::Instance, ConnectionType::PrivateServicesAccess | ConnectionType::PrivateServiceConnect) => Some((mapping.name, true)),
        _ => None,
    });
    let hosts = match access.server_ca_mode {
        None | Some(ip_configuration::CaMode::Unspecified | ip_configuration::CaMode::GoogleManagedInternalCa) => iter::chain(addresses, names).collect::<Vec<_>>(),
        Some(_) => iter::chain(names, addresses).collect(),
    };
    let host = |name: &str| Host::parse(name).or_else(|_| Host::parse(&format!("[{name}]"))).ok();
    let endpoints = hosts.iter().filter_map(|(name, private)| Some(Endpoint { host: host(name)?, port, role, private: Some(*private), .. })).collect();
    let is_full = native.out_of_disk_report.and_then(|report| report.sql_out_of_disk_state) == Some(SqlOutOfDiskState::SoftShutdown);
    let condition = match native.state {
        SqlInstanceState::PendingDelete => Condition::Leaving,
        _ if is_full => Condition::Failed("the server is out of storage".to_owned()),
        SqlInstanceState::Runnable if settings.activation_policy == SqlActivationPolicy::Never => Condition::Failed("the server is stopped by its owner".to_owned()),
        SqlInstanceState::Runnable => Condition::Ready,
        SqlInstanceState::Failed | SqlInstanceState::Suspended => Condition::Failed(format!("the server is {}", native.state.name().unwrap_or_default())),
        _ => Condition::Pending,
    };
    let immutable = native.create_time.map_or_else(|| native.name.clone(), |at| format!("{}@{}.{:09}", native.name, at.seconds(), at.nanos()));
    let owner = settings.user_labels.get(&label(Owner::KEY, &native.name)).map_or_else(|| named_owner(&native.name), |mark| Owner::parse(mark));
    let is_postgres = engine == Software::Known(Engine::Postgres);
    let observed = Server {
        engine,
        version: Some(version.to_owned()),
        capacity: nonempty(settings.tier).map(|size| capacity(size, settings.availability_type == SqlAvailabilityType::Regional, settings.data_disk_size_gb)),
        state: native.state.name().map(str::to_owned),
        role,
        zone: nonempty(native.gce_zone),
        network: nonempty(access.private_network).map(|id| Network { id, dns_zone: None, public: access.ipv4_enabled == Some(true) }),
        sources: Some(access.authorized_networks.into_iter().map(|entry| Source::from(entry.value)).collect()),
        endpoints,
        administrator: is_postgres.then(|| AdministratorLogin { user: ADMINISTRATOR.to_owned(), database: "postgres".to_owned(), password: AdministratorSource::Caller }),
        created_at: native.create_time.and_then(timestamp),
        expires_at: settings.user_labels.get(&label(EXPIRY, &native.name)).and_then(|at| expiry(at)),
        ..
    };
    let location = Location { region: nonempty(native.region), zone: None };
    Ok(Observation { name: Some(native.name.clone()), location, ..Observation::new(native.name, immutable, owner, condition, observed) })
}

fn labels(name: &str, owner: Uuid, expires_at: Option<Timestamp>) -> impl Iterator<Item = (String, String)> {
    iter::chain([(Owner::KEY.to_owned(), owner.to_string())], marks(owner, expires_at).map(move |(key, value)| (label(key, name), value)))
}

fn label(key: &str, name: &str) -> String { Owner::name(key, Uuid::new_v5(&Uuid::NAMESPACE_OID, name.as_bytes())) }

fn named_owner(name: &str) -> Option<Owner> { name.rsplit_once('-').and_then(|(_, id)| Uuid::try_parse(id).ok()).map(Owner::Request) }

fn timestamp(at: google_cloud_wkt::Timestamp) -> Option<Timestamp> { Timestamp::new(at.seconds(), at.nanos()).ok() }
