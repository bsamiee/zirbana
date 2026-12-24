use core::num::NonZero;

use async_trait::async_trait;
use bytesize::GIB;
use futures::{FutureExt, StreamExt, TryStreamExt};
use google_cloud_sql_v1::client::{SqlBackupRunsService, SqlConnectService, SqlInstancesService};
use google_cloud_sql_v1::model::database_instance::SqlInstanceState;
use google_cloud_sql_v1::model::dns_name_mapping::{ConnectionType, DnsScope};
use google_cloud_sql_v1::model::ip_configuration::SslMode;
use google_cloud_sql_v1::model::settings::Edition;
use google_cloud_sql_v1::model::{
    AclEntry, BackupConfiguration, DatabaseInstance, InstancesRestoreBackupRequest, IpConfiguration, LocationPreference, RestoreBackupContext, Settings, SqlAvailabilityType, SqlBackupRunStatus,
    SqlDatabaseVersion, SqlInstanceType, SqlIpAddressType,
};
use google_cloud_wkt::Timestamp as WireTimestamp;
use ipnet::IpNet;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use uuid::Uuid;
use zirbana_accounts::cloud_sql::submitted;
use zirbana_accounts::google::{Project, items, optional, write_error};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Submission, Supplier};

use super::{Access, Backup, Capacity, Change, Connection, Engine, Request, Restore, Role, Server, Source, is_standby, networks, postgres_endpoint, reachable};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Server> for Project {
    fn list(&self) -> Discovery<'_, Server> {
        let rows = async move {
            let client = self.client.open(SqlInstancesService::builder()).await?;
            Ok::<_, ProviderError>(items(client.list().set_project(&self.id).by_item()).map_err(ProviderError::sdk(PROVIDER, "list the Cloud SQL instances")))
        };
        rows.into_stream().try_flatten().try_filter_map(|native| core::future::ready(describe(native).transpose())).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Server>>, ProviderError> {
        match lookup {
            Lookup::Owner(_) => lookup.select(PROVIDER, self.list()).await,
            Lookup::Id(id) => native(self, id).await?.and_then(describe).transpose(),
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        (request.engine == Engine::Postgres).ok_or_else(|| PROVIDER.refuse(request.engine, Refusal::Unsupported("Cloud SQL runs no such engine")))?;
        let region = self.location.region.as_deref().ok_or_else(|| PROVIDER.refuse(request.name, "a Cloud SQL instance needs a region"))?;
        let addresses = IpConfiguration::new()
            .set_ipv4_enabled(request.network.is_none())
            .set_private_network(request.network.map_or_default(|network| network.id.clone()))
            .set_ssl_mode(SslMode::EncryptedOnly)
            .set_authorized_networks(admitted(&networks(request.sources, PROVIDER)?));
        let settings = Settings::new()
            .set_tier(&request.capacity.size)
            .set_edition(edition(&request.capacity.size))
            .set_availability_type(availability(request.capacity)?)
            .set_or_clear_data_disk_size_gb(gibibytes(request.capacity)?)
            .set_user_labels([(Owner::KEY, owner.to_string())])
            .set_ip_configuration(addresses)
            .set_or_clear_location_preference(self.location.zone.as_ref().map(|zone| LocationPreference::new().set_zone(zone)))
            .set_backup_configuration(BackupConfiguration::new().set_enabled(true).set_point_in_time_recovery_enabled(true));
        let body = DatabaseInstance::new()
            .set_name(request.name)
            .set_region(region)
            .set_settings(settings)
            .set_database_version(request.version.map_or_else(SqlDatabaseVersion::default, |version| format!("POSTGRES_{version}").as_str().into()))
            .set_root_password(request.administrator.map_or_default(|login| login.password.expose_secret().to_owned()));
        let client = self.client.open(SqlInstancesService::builder()).await?;
        let answer = match request.restore {
            None => Box::pin(client.insert().set_project(&self.id).set_body(body).send()).await.map_err(write_error("create the Cloud SQL instance"))?,
            Some(Restore::Backup { server, backup }) => {
                let run = backup.parse::<i64>().map_err(ProviderError::sdk(PROVIDER, "read the backup run"))?;
                let origin = RestoreBackupContext::new().set_backup_run_id(run).set_instance_id(server).set_project(&self.id);
                let restored = InstancesRestoreBackupRequest::new().set_restore_backup_context(origin).set_restore_instance_settings(body);
                Box::pin(client.restore_backup().set_project(&self.id).set_instance(request.name).set_body(restored).send()).await.map_err(write_error("restore the Cloud SQL backup"))?
            }
            Some(Restore::Time { server, .. }) =>
                return Err(PROVIDER.refuse(server, Refusal::Unsupported("Cloud SQL clones an instance to a time with its owner's label. Restore one of its backups"))),
        };
        Ok(Submission::new(request.name, submitted(&self.id, answer)?))
    }

    async fn mark(&self, found: &Observation<Server>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        patch(self, found, |settings| {
            let labels = settings.user_labels.clone().into_iter().chain([(Owner::KEY.to_owned(), owner.to_string())]).collect::<Vec<_>>();
            Ok(settings.set_user_labels(labels))
        })
        .await
    }

    async fn apply(&self, found: &Observation<Server>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        patch(self, found, |settings| match change {
            Change::Resize(capacity) => {
                let grows = capacity.storage_bytes > found.observed.capacity.as_ref().and_then(|held| held.storage_bytes);
                let size = if grows { gibibytes(capacity)? } else { settings.data_disk_size_gb };
                Ok(settings.set_tier(&capacity.size).set_edition(edition(&capacity.size)).set_availability_type(availability(capacity)?).set_or_clear_data_disk_size_gb(size))
            }
            Change::Admit(sources) => {
                let addresses = settings.ip_configuration.clone().unwrap_or_default().set_authorized_networks(admitted(&networks(sources, PROVIDER)?));
                Ok(settings.set_ip_configuration(addresses))
            }
        })
        .await
    }

    async fn delete(&self, found: &Observation<Server>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let client = self.client.open(SqlInstancesService::builder()).await?;
        let call = client.delete().set_project(&self.id).set_instance(&found.identity.id).set_enable_final_backup(true);
        submitted(&self.id, call.send().await.map_err(write_error("delete the Cloud SQL instance"))?).map(Some)
    }
}

#[async_trait]
impl Access for Project {
    async fn connection(&self, server: &Observation<Server>, private: bool) -> Result<Connection, ProviderError> {
        let endpoint = reachable(server, PROVIDER, private)?;
        let connect = self.client.open(SqlConnectService::builder()).await?;
        let settings =
            connect.get_connect_settings().set_project(&self.id).set_instance(&server.identity.id).send().await.map_err(ProviderError::sdk(PROVIDER, "read the Cloud SQL server certificate"))?;
        Ok(Connection { endpoint, login: None, database: Some("postgres".to_owned()), authority: settings.server_ca_cert.map(|authority| authority.cert) })
    }

    async fn backups(&self, server: &Observation<Server>) -> Result<Vec<Backup>, ProviderError> {
        let client = self.client.open(SqlBackupRunsService::builder()).await?;
        let runs = items(client.list().set_project(&self.id).set_instance(&server.identity.id).by_item()).map_err(ProviderError::sdk(PROVIDER, "list the Cloud SQL backups"));
        runs.map_ok(|run| Backup {
            id: run.id.to_string(),
            created_at: run.end_time.and_then(moment),
            bytes: run.max_chargeable_bytes.and_then(|bytes| bytes.try_into().ok()),
            ready: run.status == SqlBackupRunStatus::Successful,
        })
        .try_collect()
        .await
    }
}

async fn native(project: &Project, id: &str) -> Result<Option<DatabaseInstance>, ProviderError> {
    let client = project.client.open(SqlInstancesService::builder()).await?;
    optional(client.get().set_project(&project.id).set_instance(id).send().await, "read the Cloud SQL instance")
}

async fn patch(project: &Project, found: &Observation<Server>, change: impl FnOnce(Settings) -> Result<Settings, ProviderError>) -> Result<Option<Operation>, ProviderError> {
    let id = &found.identity.id;
    let held = native(project, id).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
    (immutable(&held) == found.identity.immutable).ok_or_else(|| PROVIDER.refuse(id, Refusal::Replaced))?;
    let body = DatabaseInstance::new().set_settings(change(held.settings.unwrap_or_default())?);
    let client = project.client.open(SqlInstancesService::builder()).await?;
    let answer = Box::pin(client.patch().set_project(&project.id).set_instance(id).set_body(body).send()).await.map_err(write_error("change the Cloud SQL instance"))?;
    submitted(&project.id, answer).map(Some)
}

fn describe(native: DatabaseInstance) -> Option<Result<Observation<Server>, ProviderError>> {
    let version = native.database_version.name()?.strip_prefix("POSTGRES_")?.to_owned();
    let present = |text: String| (!text.is_empty()).then_some(text);
    let immutable = immutable(&native);
    let role = match (native.master_instance_name.is_empty(), &native.instance_type) {
        (false, _) | (_, SqlInstanceType::ReadReplicaInstance | SqlInstanceType::ReadPoolInstance) => Role::Replica,
        (true, SqlInstanceType::CloudSqlInstance) => Role::Primary,
        (true, _) => Role::Unknown,
    };
    let addresses = native.ip_addresses.into_iter().filter_map(|mapping| {
        let private = match mapping.r#type {
            SqlIpAddressType::Primary => false,
            SqlIpAddressType::Private => true,
            _ => return None,
        };
        present(mapping.ip_address).map(|host| postgres_endpoint(host, role, Some(private)))
    });
    let names = native.dns_names.into_iter().filter_map(|mapping| {
        let private = match (mapping.dns_scope, mapping.connection_type) {
            (DnsScope::Instance, ConnectionType::Public) => false,
            (DnsScope::Instance, ConnectionType::PrivateServicesAccess | ConnectionType::PrivateServiceConnect) => true,
            _ => return None,
        };
        present(mapping.name).map(|host| postgres_endpoint(host, role, Some(private)))
    });
    let endpoints = addresses.chain(names).collect();
    let settings = native.settings.unwrap_or_default();
    let owner = Owner::among(settings.user_labels.iter().map(|(key, value)| (key.as_str(), value.as_str())));
    let nodes = if settings.availability_type == SqlAvailabilityType::Regional { const { NonZero::new(2).unwrap() } } else { NonZero::<u32>::MIN };
    let storage_bytes = settings.data_disk_size_gb.and_then(|size| u64::try_from(size).ok()?.checked_mul(GIB)).and_then(NonZero::new);
    let access = settings.ip_configuration.unwrap_or_default();
    let state = native.state.name().filter(|_| native.state != SqlInstanceState::Unspecified).map(str::to_owned);
    let observed = Server {
        engine: Engine::Postgres,
        version: Some(version),
        capacity: present(settings.tier).map(|size| Capacity { size, nodes, storage_bytes }),
        state,
        role,
        network: present(access.private_network),
        sources: Some(access.authorized_networks.into_iter().map(|entry| Source::network(entry.value)).collect()),
        endpoints,
        connection_name: present(native.connection_name),
    };
    Some(Ok(Observation {
        name: Some(native.name.clone()),
        location: Location { region: present(native.region), zone: present(native.gce_zone) },
        revision: present(native.etag),
        failure: (native.state == SqlInstanceState::Failed).then(|| "the Cloud SQL instance failed".to_owned()),
        ..Observation::new(native.name, immutable, owner, native.state == SqlInstanceState::Runnable, observed)
    }))
}

fn immutable(native: &DatabaseInstance) -> String { native.create_time.as_ref().map_or_else(|| native.name.clone(), |at| format!("{}@{}.{:09}", native.name, at.seconds(), at.nanos())) }

fn moment(at: WireTimestamp) -> Option<Timestamp> { Timestamp::new(at.seconds(), at.nanos()).ok() }

fn edition(tier: &str) -> Edition { if tier.starts_with("db-custom-") || matches!(tier, "db-f1-micro" | "db-g1-small") { Edition::Enterprise } else { Edition::EnterprisePlus } }

fn availability(capacity: &Capacity) -> Result<SqlAvailabilityType, ProviderError> {
    is_standby(capacity, PROVIDER).map(|standby| if standby { SqlAvailabilityType::Regional } else { SqlAvailabilityType::Zonal })
}

fn gibibytes(capacity: &Capacity) -> Result<Option<i64>, ProviderError> {
    capacity.storage_bytes.map(|bytes| i64::try_from(bytes.get().div_ceil(GIB))).transpose().map_err(ProviderError::sdk(PROVIDER, "represent the storage size in GiB"))
}

fn admitted(networks: &[&IpNet]) -> Vec<AclEntry> { networks.iter().map(|network| AclEntry::new().set_value(network.to_string())).collect() }
