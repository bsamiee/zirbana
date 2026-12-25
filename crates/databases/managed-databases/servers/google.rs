use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream};
use google_cloud_gax::paginator::Paginator;
use google_cloud_sql_v1::client::{SqlBackupsService, SqlInstancesService};
use google_cloud_sql_v1::model::api_warning::SqlApiWarningCode;
use google_cloud_sql_v1::model::backup::SqlBackupState;
use google_cloud_sql_v1::model::database_instance::SqlInstanceState;
use google_cloud_sql_v1::model::database_instance::sql_out_of_disk_report::SqlOutOfDiskState;
use google_cloud_sql_v1::model::dns_name_mapping::{ConnectionType, DnsScope, RecordManager};
use google_cloud_sql_v1::model::ip_configuration::{CaMode, SslMode};
use google_cloud_sql_v1::model::settings::{Edition, SqlActivationPolicy};
use google_cloud_sql_v1::model::{
    AclEntry, DataCacheConfig, DatabaseInstance, InstancesRestoreBackupRequest, IpConfiguration, LocationPreference, Settings, SqlAvailabilityType, SqlInstanceType, SqlInstancesDeleteRequest,
    SqlInstancesInsertRequest, SqlInstancesPatchRequest, SqlInstancesRestoreBackupRequest, SqlInstancesUpdateRequest, SqlIpAddressType, SqlSuspensionReason,
};
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use uuid::Uuid;
use zirbana_accounts::cloud_sql::Mutation;
use zirbana_accounts::google::{Project, items, optional};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Scope, Submission, Supplier, present};

use super::{Access, Backup, Capacity, Change, Connection, Endpoint, Engine, Login, Origin, Request, Role, Server, Source, State, check_engine, has_standby, networks, reachable};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Server> for Project {
    fn list(&self) -> Discovery<'_, Server> {
        let pages = async move {
            let client = self.client.open(SqlInstancesService::builder()).await?;
            let pages = stream::unfold(client.list().set_project(&self.id).by_page(), async |mut pages| pages.next().await.map(|page| (page, pages)));
            Ok::<_, ProviderError>(pages.map_err(ProviderError::sdk(PROVIDER, "list the Cloud SQL instances")))
        };
        let rows = pages.try_flatten_stream().map_ok(|page| {
            let unreachable = page.warnings.into_iter().filter(|warning| warning.code == SqlApiWarningCode::RegionUnreachable);
            let unread = unreachable.map(|warning| Err(ProviderError::unread(warning.region)(ProviderError::sdk(PROVIDER, "reach the region")(warning.message))));
            stream::iter(page.items.into_iter().map(describe).chain(unread))
        });
        rows.try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Server>>, ProviderError> {
        match lookup {
            Lookup::Owner(_) => lookup.select(PROVIDER, self.list()).await,
            Lookup::Id(id) => native(self, id).await?.map(describe).transpose(),
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        check_engine(&request, PROVIDER)?;
        let operation = match request.origin {
            Origin::Empty { version: None, .. } => Err(PROVIDER.refuse(request.name, "Cloud SQL creates MySQL unless the request states a PostgreSQL version")),
            Origin::Empty { administrator: Some(Login { user, .. }), .. } if user != "postgres" => Err(PROVIDER.refuse(user, Refusal::Unsupported("Cloud SQL sets the password of postgres alone"))),
            Origin::Empty { edition, version: Some(version), administrator } => {
                let body = declared(self, &request, owner, edition, None)?
                    .set_database_version(format!("POSTGRES_{version}").as_str())
                    .set_root_password(administrator.map_or_default(|login| login.password.expose_secret().to_owned()));
                SqlInstancesInsertRequest::new().set_body(body).submit(self).await.map(Some)
            }
            Origin::Backup { server, backup } => Box::pin(restore(self, &request, owner, server, backup)).await,
            Origin::Time { server, .. } => Err(PROVIDER.refuse(server, Refusal::Unsupported("Cloud SQL clones an instance to a time with its owner's label. Restore one of its backups"))),
        };
        Ok(Submission::new(request.name, operation?))
    }

    async fn mark(&self, found: &Observation<Server>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        Box::pin(patch(self, found, Settings::new().set_user_labels([(Owner::KEY, owner.to_string())]))).await
    }

    async fn apply(&self, found: &Observation<Server>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        match change {
            Change::Resize(capacity) => {
                let is_same_size = found.observed.capacity.as_ref().is_some_and(|held| held.size == capacity.size);
                let settings = if is_same_size { Settings::new() } else { sized(&capacity.size, None) };
                let storage = capacity.growth(found).map(|bytes| PROVIDER.gibibytes::<i64>(bytes)).transpose()?;
                let settings = settings.set_availability_type(has_standby(capacity, PROVIDER)?.map_or_default(availability)).set_or_clear_data_disk_size_gb(storage);
                Box::pin(patch(self, found, settings)).await
            }
            Change::Admit(sources) => {
                let (id, held) = (&found.identity.id, current(self, found).await?);
                let settings = held.settings.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                let access = admitted(settings.ip_configuration.clone().unwrap_or_default(), sources)?;
                let body = DatabaseInstance::new().set_database_version(held.database_version).set_settings(settings.set_collation("").set_ip_configuration(access));
                SqlInstancesUpdateRequest::new().set_instance(id).set_body(body).submit(self).await.map(Some)
            }
        }
    }

    async fn delete(&self, found: &Observation<Server>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let copy = match found.observed.role {
            Role::Replica => None,
            Role::Primary | Role::Unknown => (current(self, found).await?.settings.and_then(|held| held.final_backup_config?.enabled) != Some(true)).then_some(true),
        };
        present(SqlInstancesDeleteRequest::new().set_instance(&found.identity.id).set_or_clear_enable_final_backup(copy).submit(self).await)
    }
}

#[async_trait]
impl Access for Project {
    async fn connection(&self, server: &Observation<Server>, private: bool) -> Result<Connection, ProviderError> {
        let (id, endpoint) = (&server.identity.id, reachable(server, PROVIDER, private)?);
        let mode = current(self, server).await?.settings.and_then(|held| held.ip_configuration?.server_ca_mode);
        let client = self.client.open(SqlInstancesService::builder()).await?;
        let trusted = match mode {
            Some(CaMode::GoogleManagedCasCa | CaMode::CustomerManagedCasCa) => client.list_server_certificates().set_project(&self.id).set_instance(id).send().await.map(|listed| listed.ca_certs),
            _ => client.list_server_cas().set_project(&self.id).set_instance(id).send().await.map(|listed| listed.certs),
        };
        let trusted = trusted.map_err(ProviderError::sdk(PROVIDER, "read the certificate authorities of the Cloud SQL instance"))?;
        Ok(Connection {
            endpoint,
            login: None,
            database: (server.observed.engine == Engine::Postgres).then(|| "postgres".to_owned()),
            authority: filled(trusted.into_iter().map(|authority| authority.cert).filter(|text| !text.is_empty()).unique().join("\n")),
        })
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        let client = self.client.open(SqlBackupsService::builder()).await?;
        let listed = items(client.list_backups().set_parent(format!("projects/{}", self.id)).set_filter(format!("instance={server:?}")).by_item());
        let copies = listed.map_ok(|copy| Backup {
            id: copy.name,
            created_at: copy.backup_interval.and_then(|interval| interval.start_time).and_then(|at| Timestamp::new(at.seconds(), at.nanos()).ok()),
            bytes: copy.max_chargeable_bytes.and_then(|bytes| bytes.try_into().ok()),
            ready: copy.state == SqlBackupState::Successful,
        });
        copies.try_collect().await.map_err(ProviderError::sdk(PROVIDER, "list the Cloud SQL backups"))
    }
}

async fn native(project: &Project, id: &str) -> Result<Option<DatabaseInstance>, ProviderError> {
    let client = project.client.open(SqlInstancesService::builder()).await?;
    optional(client.get().set_project(&project.id).set_instance(id).send().await, "read the Cloud SQL instance")
}

async fn current(project: &Project, found: &Observation<Server>) -> Result<DatabaseInstance, ProviderError> {
    let id = &found.identity.id;
    let held = native(project, id).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
    (immutable(&held) == found.identity.immutable).then_some(held).ok_or_else(|| PROVIDER.refuse(id, Refusal::Replaced))
}

async fn restore(project: &Project, request: &Request<'_>, owner: Uuid, server: &str, backup: &str) -> Result<Option<Operation>, ProviderError> {
    let backups = project.client.open(SqlBackupsService::builder()).await?;
    let copy = optional(backups.get_backup().set_name(backup).send().await, "read the Cloud SQL backup");
    match Supplier::<Server>::find(project, Lookup::Id(request.name)).await? {
        Some(held) if held.is_owned_by(owner) => Ok(None),
        Some(_) => Err(PROVIDER.refuse(request.name, Refusal::State("it exists, and a restore would replace its data"))),
        None => {
            let copy = copy?
                .filter(|copy| copy.instance == server && copy.database_version.name().is_some_and(|version| version.starts_with("POSTGRES_")))
                .ok_or_else(|| PROVIDER.refuse(backup, Refusal::State("the stated server has no such PostgreSQL backup")))?;
            let source = copy.instance_settings.and_then(|source| source.settings).unwrap_or_default();
            let body = InstancesRestoreBackupRequest::new().set_backup(copy.name).set_restore_instance_settings(declared(project, request, owner, None, Some(source))?);
            SqlInstancesRestoreBackupRequest::new().set_instance(request.name).set_body(body).submit(project).await.map(Some)
        }
    }
}

async fn patch(project: &Project, found: &Observation<Server>, settings: Settings) -> Result<Option<Operation>, ProviderError> {
    let revision = found.revision.as_deref().map(str::parse::<i64>).transpose().map_err(ProviderError::sdk(PROVIDER, "read the settings version"))?;
    let body = DatabaseInstance::new().set_settings(settings.set_or_clear_settings_version(revision));
    SqlInstancesPatchRequest::new().set_instance(&found.identity.id).set_body(body).submit(project).await.map(Some)
}

fn declared(project: &Project, request: &Request<'_>, owner: Uuid, edition: Option<&str>, source: Option<Settings>) -> Result<DatabaseInstance, ProviderError> {
    let Request { name, capacity, network, sources, .. } = request;
    let is_stated = source.is_none() || network.is_some() || sources.is_some();
    let Settings { ip_configuration, backup_configuration, .. } = source.unwrap_or_default();
    let access = ip_configuration.unwrap_or_else(|| IpConfiguration::new().set_ipv4_enabled(true).set_ssl_mode(SslMode::EncryptedOnly));
    let access = match network {
        Some(network) => access.set_ipv4_enabled(false).set_private_network(&network.id),
        None => access,
    };
    let access = match sources {
        Some(sources) => admitted(access, sources)?,
        None => access,
    };
    let settings = sized(&capacity.size, edition)
        .set_availability_type(availability(has_standby(capacity, PROVIDER)? == Some(true)))
        .set_or_clear_data_disk_size_gb(capacity.storage_bytes.map(|bytes| PROVIDER.gibibytes::<i64>(bytes)).transpose()?)
        .set_user_labels([(Owner::KEY, owner.to_string())])
        .set_or_clear_location_preference(project.location.zone.as_ref().map(|zone| LocationPreference::new().set_zone(zone)))
        .set_backup_configuration(backup_configuration.unwrap_or_default().set_enabled(true).set_point_in_time_recovery_enabled(true))
        .set_or_clear_ip_configuration(is_stated.then_some(access));
    Ok(DatabaseInstance::new().set_name(*name).set_region(project.region()?).set_settings(settings))
}

fn admitted(access: IpConfiguration, sources: &BTreeSet<Source>) -> Result<IpConfiguration, ProviderError> {
    let entries = networks(sources, PROVIDER)?.into_iter().map(|network| {
        let entry = access.authorized_networks.iter().find(|entry| Source::network(entry.value.clone()) == Source::Network(*network));
        entry.cloned().unwrap_or_else(|| AclEntry::new().set_value(network.to_string()))
    });
    let entries = entries.collect::<Vec<_>>();
    Ok(access.set_authorized_networks(entries))
}

fn describe(native: DatabaseInstance) -> Result<Observation<Server>, ProviderError> {
    let (family, version) = native.database_version.name().and_then(|name| name.split_once('_')).ok_or_else(|| ProviderError::incomplete(PROVIDER, &native.name))?;
    let (engine, port) = match family {
        "POSTGRES" => (Engine::Postgres, 5432),
        "MYSQL" => (Engine::Other("mysql".to_owned()), 3306),
        family => (Engine::Other(family.to_ascii_lowercase()), 1433),
    };
    let immutable = immutable(&native);
    let role = match (native.master_instance_name.is_empty(), &native.instance_type) {
        (false, _) | (_, SqlInstanceType::ReadReplicaInstance | SqlInstanceType::ReadPoolInstance) => Role::Replica,
        (true, SqlInstanceType::CloudSqlInstance) => Role::Primary,
        (true, _) => Role::Unknown,
    };
    let addresses = native.ip_addresses.into_iter().filter_map(|mapping| match mapping.r#type {
        SqlIpAddressType::Primary => Some((mapping.ip_address, false)),
        SqlIpAddressType::Private => Some((mapping.ip_address, true)),
        _ => None,
    });
    let names = native.dns_names.into_iter().sorted_by_key(|mapping| mapping.record_manager != RecordManager::CloudSqlAutomation);
    let names = names.filter_map(|mapping| match (mapping.dns_scope, mapping.connection_type) {
        (DnsScope::Instance, ConnectionType::Public) => Some((mapping.name, false)),
        (DnsScope::Instance, ConnectionType::PrivateServicesAccess | ConnectionType::PrivateServiceConnect) => Some((mapping.name, true)),
        _ => None,
    });
    let endpoints = addresses.chain(names).filter(|(host, _)| !host.is_empty()).map(|(host, private)| Endpoint { host, port, role, private: Some(private), tls: None }).collect();
    let settings = native.settings.unwrap_or_default();
    let owner = Owner::among(settings.user_labels.iter().map(|(key, value)| (key.as_str(), value.as_str())));
    let is_full = native.out_of_disk_report.and_then(|report| report.sql_out_of_disk_state) == Some(SqlOutOfDiskState::SoftShutdown);
    let word = || native.state.name().map(|name| State::Native(name.to_owned()));
    let (state, failure) = match native.state {
        SqlInstanceState::Unspecified => (None, None),
        SqlInstanceState::PendingDelete => (Some(State::Deleting), None),
        SqlInstanceState::Failed => (word(), Some("the Cloud SQL instance failed".to_owned())),
        _ if is_full => (word(), Some("Cloud SQL stopped the instance because its storage is full".to_owned())),
        SqlInstanceState::Suspended => (word(), Some(iter::once("Cloud SQL suspended the instance").chain(native.suspension_reason.iter().filter_map(SqlSuspensionReason::name)).join(": "))),
        SqlInstanceState::Runnable if settings.activation_policy == SqlActivationPolicy::Never => (word(), Some("its owner stopped the Cloud SQL instance".to_owned())),
        _ => (word(), None),
    };
    let is_ready = native.state == SqlInstanceState::Runnable && failure.is_none();
    let capacity = filled(settings.tier).map(|size| {
        let held = Capacity::observed(size, settings.availability_type == SqlAvailabilityType::Regional, settings.data_disk_size_gb);
        Capacity { nodes: native.node_count.and_then(|count| NonZero::new(u32::try_from(count).ok()?)).or(held.nodes), ..held }
    });
    let access = settings.ip_configuration.unwrap_or_default();
    let observed = Server {
        engine,
        edition: settings.edition.name().filter(|_| settings.edition != Edition::Unspecified).map(str::to_owned),
        version: Some(version.to_owned()),
        capacity,
        state,
        role,
        zone: filled(native.gce_zone),
        network: filled(access.private_network),
        sources: Some(access.authorized_networks.into_iter().map(|entry| Source::network(entry.value)).collect()),
        endpoints,
        connection_name: filled(native.connection_name),
    };
    Ok(Observation {
        name: Some(native.name.clone()),
        location: Location { region: filled(native.region), zone: None },
        revision: settings.settings_version.map(|revision| revision.to_string()),
        failure,
        ..Observation::new(native.name, immutable, owner, is_ready, observed)
    })
}

fn immutable(native: &DatabaseInstance) -> String { native.create_time.as_ref().map_or_else(|| native.name.clone(), |at| format!("{}@{}.{:09}", native.name, at.seconds(), at.nanos())) }

fn filled(text: String) -> Option<String> { (!text.is_empty()).then_some(text) }

fn sized(size: &str, edition: Option<&str>) -> Settings {
    let edition = match (edition, size.split('-').nth(1)) {
        (Some(edition), _) => edition.into(),
        (None, Some("custom" | "f1" | "g1" | "n1")) => Edition::Enterprise,
        (None, _) => Edition::EnterprisePlus,
    };
    let uncached = size.starts_with("db-perf-optimized-C4D-").then(|| DataCacheConfig::new().set_data_cache_enabled(false));
    Settings::new().set_tier(size).set_edition(edition).set_or_clear_data_cache_config(uncached)
}

const fn availability(has_standby: bool) -> SqlAvailabilityType { if has_standby { SqlAvailabilityType::Regional } else { SqlAvailabilityType::Zonal } }
