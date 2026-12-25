use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream};
use google_cloud_gax::paginator::Paginator;
use google_cloud_sql_v1::client::{SqlBackupsService, SqlConnectService, SqlInstancesService};
use google_cloud_sql_v1::model::backup::SqlBackupState;
use google_cloud_sql_v1::model::database_instance::SqlInstanceState;
use google_cloud_sql_v1::model::database_instance::sql_out_of_disk_report::SqlOutOfDiskState;
use google_cloud_sql_v1::model::dns_name_mapping::{ConnectionType, DnsScope};
use google_cloud_sql_v1::model::ip_configuration::SslMode;
use google_cloud_sql_v1::model::settings::{Edition, SqlActivationPolicy};
use google_cloud_sql_v1::model::{
    AclEntry, BackupConfiguration, CloneContext, DatabaseInstance, InstancesCloneRequest, InstancesRestoreBackupRequest, IpConfiguration, LocationPreference, Settings, SqlAvailabilityType,
    SqlInstanceType, SqlInstancesCloneRequest, SqlInstancesDeleteRequest, SqlInstancesInsertRequest, SqlInstancesPatchRequest, SqlInstancesRestoreBackupRequest, SqlInstancesUpdateRequest,
    SqlIpAddressType,
};
use jiff::Timestamp;
use secrecy::ExposeSecret;
use uuid::Uuid;
use zirbana_accounts::cloud_sql::Mutation;
use zirbana_accounts::google::{Project, items, optional};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Scope, Submission, Supplier, present};

use super::{Access, Backup, Capacity, Change, Connection, Endpoint, Engine, Login, Origin, Request, Role, Server, Software, Source, State, check_engine, has_standby, networks, reachable};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Server> for Project {
    fn list(&self) -> Discovery<'_, Server> {
        let rows = async move {
            let client = self.client.open(SqlInstancesService::builder()).await?;
            let pages = stream::unfold(client.list().set_project(&self.id).by_page(), async |mut pages| pages.next().await.map(|page| (page, pages)));
            let rows = pages.map_err(ProviderError::sdk(PROVIDER, "list the Cloud SQL instances")).map_ok(|page| {
                let unreachable = page.warnings.into_iter().filter(|warning| !warning.region.is_empty());
                let unread = unreachable.map(|warning| Err(ProviderError::unread(warning.region)(ProviderError::sdk(PROVIDER, "reach the region")(warning.message))));
                stream::iter(page.items.into_iter().map(describe).chain(unread))
            });
            Ok::<_, ProviderError>(rows.try_flatten())
        };
        rows.try_flatten_stream().boxed()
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
            Origin::Empty { version: Some(version), administrator } => {
                let access = IpConfiguration::new().set_ipv4_enabled(true).set_ssl_mode(SslMode::EncryptedOnly);
                let backups = BackupConfiguration::new().set_enabled(true).set_point_in_time_recovery_enabled(true);
                let body = DatabaseInstance::new()
                    .set_name(request.name)
                    .set_region(self.region()?)
                    .set_settings(stated(self, &request, owner, access)?.set_backup_configuration(backups))
                    .set_database_version(format!("POSTGRES_{version}").as_str())
                    .set_root_password(administrator.map_or_default(|login| login.password.expose_secret().to_owned()));
                SqlInstancesInsertRequest::new().set_body(body).submit(self).await.map(Some)
            }
            Origin::Backup { .. } | Origin::Time { .. } if let Some(held) = Supplier::<Server>::find(self, Lookup::Id(request.name)).await? =>
                held.is_owned_by(owner).then_some(None).ok_or_else(|| PROVIDER.refuse(request.name, Refusal::State("it exists, and a restore would replace its data"))),
            Origin::Backup { server, backup } => Box::pin(restore(self, &request, owner, server, backup)).await.map(Some),
            Origin::Time { server, at } => Box::pin(rewind(self, &request, owner, server, at)).await.map(Some),
        };
        Ok(Submission::new(request.name, operation?))
    }

    async fn mark(&self, found: &Observation<Server>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let body = DatabaseInstance::new().set_settings(Settings::new().set_user_labels(marks(&found.identity.id, owner)));
        SqlInstancesPatchRequest::new().set_instance(&found.identity.id).set_body(body).submit(self).await.map(Some)
    }

    async fn apply(&self, found: &Observation<Server>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Resize(capacity) => {
                let body = DatabaseInstance::new().set_settings(sized(capacity, capacity.growth(found))?);
                SqlInstancesPatchRequest::new().set_instance(id).set_body(body).submit(self).await.map(Some)
            }
            Change::Admit(sources) => {
                let held = native(self, id).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
                let settings = held.settings.unwrap_or_default();
                let access = settings.ip_configuration.clone().unwrap_or_default().set_authorized_networks(admitted(sources)?);
                let body = DatabaseInstance::new().set_database_version(held.database_version).set_settings(settings.set_ip_configuration(access));
                SqlInstancesUpdateRequest::new().set_instance(id).set_body(body).submit(self).await.map(Some)
            }
        }
    }

    async fn delete(&self, found: &Observation<Server>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let is_configured = native(self, id).await?.and_then(|held| held.settings?.final_backup_config?.enabled) == Some(true);
        let copy = (found.observed.role != Role::Replica && !is_configured).then_some(true);
        present(SqlInstancesDeleteRequest::new().set_instance(id).set_or_clear_enable_final_backup(copy).submit(self).await)
    }
}

#[async_trait]
impl Access for Project {
    async fn connection(&self, server: &Observation<Server>, private: bool) -> Result<Connection, ProviderError> {
        let endpoint = reachable(server, PROVIDER, private)?;
        let client = self.client.open(SqlConnectService::builder()).await?;
        let answer = client.get_connect_settings().set_project(&self.id).set_instance(&server.identity.id).send().await;
        let settings = answer.map_err(ProviderError::sdk(PROVIDER, "read the certificate authorities of the Cloud SQL instance"))?;
        let database = (server.observed.engine == Software::Known(Engine::Postgres)).then(|| "postgres".to_owned());
        Ok(Connection { endpoint, login: None, database, authority: settings.server_ca_cert.map(|authority| authority.cert) })
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        let client = self.client.open(SqlBackupsService::builder()).await?;
        let listed = items(client.list_backups().set_parent(format!("projects/{}", self.id)).set_filter(format!("instance={server:?}")).by_item());
        let copies = listed.map_ok(|copy| Backup {
            id: copy.name,
            created_at: copy.backup_interval.and_then(|interval| interval.start_time).and_then(moment),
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

async fn restore(project: &Project, request: &Request<'_>, owner: Uuid, server: &str, backup: &str) -> Result<Operation, ProviderError> {
    let backups = project.client.open(SqlBackupsService::builder()).await?;
    let copy = optional(backups.get_backup().set_name(backup).send().await, "read the Cloud SQL backup")?
        .filter(|copy| copy.instance == server && copy.database_version.name().is_some_and(|version| version.starts_with("POSTGRES_")))
        .ok_or_else(|| PROVIDER.refuse(backup, Refusal::State("the stated server has no such PostgreSQL backup")))?;
    let access = copy.instance_settings.and_then(|source| source.settings?.ip_configuration).unwrap_or_default();
    let target = DatabaseInstance::new().set_name(request.name).set_region(project.region()?).set_settings(stated(project, request, owner, access)?);
    let body = InstancesRestoreBackupRequest::new().set_backup(copy.name).set_restore_instance_settings(target);
    SqlInstancesRestoreBackupRequest::new().set_instance(request.name).set_body(body).submit(project).await
}

async fn rewind(project: &Project, request: &Request<'_>, owner: Uuid, server: &str, at: Timestamp) -> Result<Operation, ProviderError> {
    let source = Supplier::<Server>::find(project, Lookup::Id(server)).await?.ok_or_else(|| PROVIDER.refuse(server, Refusal::Absent))?;
    let Server { engine, capacity, sources, .. } = &source.observed;
    let is_alike = *engine == Software::Known(request.engine)
        && source.location.region.as_deref() == Some(project.region()?)
        && capacity.as_ref().is_some_and(|held| held.holds(request.capacity))
        && request.sources.is_none_or(|stated| sources.as_ref() == Some(stated));
    let differs = "a server restored to a time starts with the engine, region, size and sources of its source. Change size and sources once it is ready";
    is_alike.ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported(differs)))?;
    let window = project.client.open(SqlInstancesService::builder()).await?.get_latest_recovery_time().set_project(&project.id).set_instance(server).send().await;
    let window = window.map_err(ProviderError::sdk(PROVIDER, "read the times the Cloud SQL instance can return to"))?;
    let [earliest, latest] = [window.earliest_recovery_time, window.latest_recovery_time].map(|end| end.and_then(moment));
    let is_logged = earliest.is_none_or(|earliest| earliest <= at) && latest.is_some_and(|latest| at <= latest);
    is_logged.ok_or_else(|| PROVIDER.refuse(format_args!("{server} at {at}"), Refusal::State("the server keeps no log that reaches that time")))?;
    let labelled = DatabaseInstance::new().set_settings(Settings::new().set_user_labels([(mark(request.name), owner.to_string())]));
    let marking = SqlInstancesPatchRequest::new().set_instance(server).set_body(labelled).submit(project).await?;
    let copy = CloneContext::new()
        .set_destination_instance_name(request.name)
        .set_point_in_time(google_cloud_wkt::Timestamp::clamp(at.as_second(), at.subsec_nanosecond()))
        .set_or_clear_preferred_zone(project.location.zone.clone())
        .set_or_clear_destination_network(request.network.map(|network| network.id.clone()));
    let cloning = async {
        project.finish(&marking, "mark the Cloud SQL instance for its clone").await?;
        SqlInstancesCloneRequest::new().set_instance(server).set_body(InstancesCloneRequest::new().set_clone_context(copy)).submit(project).await
    };
    cloning.await.map_err(ProviderError::unconfirmed)
}

fn stated(project: &Project, request: &Request<'_>, owner: Uuid, access: IpConfiguration) -> Result<Settings, ProviderError> {
    let access = match request.network {
        Some(network) => access.set_ipv4_enabled(false).set_private_network(&network.id),
        None => access,
    };
    let access = match request.sources {
        Some(sources) => access.set_authorized_networks(admitted(sources)?),
        None => access,
    };
    Ok(sized(request.capacity, request.capacity.storage_bytes)?
        .set_user_labels(marks(request.name, owner))
        .set_or_clear_location_preference(project.location.zone.as_ref().map(|zone| LocationPreference::new().set_zone(zone)))
        .set_ip_configuration(access))
}

fn sized(capacity: &Capacity, storage: Option<NonZero<u64>>) -> Result<Settings, ProviderError> {
    let edition = if matches!(capacity.size.split('-').nth(1), Some("custom" | "f1" | "g1" | "n1")) { Edition::Enterprise } else { Edition::EnterprisePlus };
    let availability = has_standby(capacity, PROVIDER)?.map_or_default(|is_kept| if is_kept { SqlAvailabilityType::Regional } else { SqlAvailabilityType::Zonal });
    let storage = storage.map(|bytes| PROVIDER.gibibytes::<i64>(bytes)).transpose()?;
    Ok(Settings::new().set_tier(&capacity.size).set_edition(edition).set_availability_type(availability).set_or_clear_data_disk_size_gb(storage))
}

fn admitted(sources: &BTreeSet<Source>) -> Result<Vec<AclEntry>, ProviderError> { Ok(networks(sources, PROVIDER)?.into_iter().map(|network| AclEntry::new().set_value(network.to_string())).collect()) }

fn describe(native: DatabaseInstance) -> Result<Observation<Server>, ProviderError> {
    let (family, version) = native.database_version.name().and_then(|name| name.split_once('_')).ok_or_else(|| ProviderError::incomplete(PROVIDER, &native.name))?;
    let (engine, port) = match family {
        "POSTGRES" => (Engine::Postgres.into(), 5432),
        "MYSQL" => (Software::Other("mysql".to_owned()), 3306),
        family => (Software::Other(family.to_ascii_lowercase()), 1433),
    };
    let immutable = native.create_time.map_or_else(|| native.name.clone(), |at| format!("{}@{}.{:09}", native.name, at.seconds(), at.nanos()));
    let role = match native.instance_type {
        SqlInstanceType::ReadReplicaInstance | SqlInstanceType::ReadPoolInstance => Role::Replica,
        SqlInstanceType::CloudSqlInstance => Role::Primary,
        _ => Role::Unknown,
    };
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
    let endpoints = addresses.chain(names).map(|(host, private)| Endpoint { host, port, role, private: Some(private), .. }).collect();
    let settings = native.settings.unwrap_or_default();
    let owner = settings.user_labels.get(&mark(&native.name)).cloned().map(Owner::from);
    let is_full = native.out_of_disk_report.and_then(|report| report.sql_out_of_disk_state) == Some(SqlOutOfDiskState::SoftShutdown);
    let failure = match native.state {
        _ if is_full => Some("out of storage"),
        SqlInstanceState::Runnable if settings.activation_policy == SqlActivationPolicy::Never => Some("stopped by its owner"),
        SqlInstanceState::Failed | SqlInstanceState::Suspended => native.state.name(),
        _ => None,
    };
    let state = native.state.name().map(|name| if native.state == SqlInstanceState::PendingDelete { State::Deleting } else { State::Native(name.to_owned()) });
    let access = settings.ip_configuration.unwrap_or_default();
    let observed = Server {
        engine,
        version: Some(version.to_owned()),
        capacity: filled(settings.tier).map(|size| Capacity::observed(size, settings.availability_type == SqlAvailabilityType::Regional, settings.data_disk_size_gb)),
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
        failure: failure.map(|reason| format!("the server is {reason}")),
        ..Observation::new(native.name, immutable, owner, native.state == SqlInstanceState::Runnable && failure.is_none(), observed)
    })
}

fn marks(name: &str, owner: Uuid) -> [(String, String); 2] { [Owner::KEY.to_owned(), mark(name)].map(|key| (key, owner.to_string())) }

fn mark(name: &str) -> String { Owner::name(Owner::KEY, Uuid::new_v5(&Uuid::NAMESPACE_OID, name.as_bytes())) }

fn moment(at: google_cloud_wkt::Timestamp) -> Option<Timestamp> { Timestamp::new(at.seconds(), at.nanos()).ok() }

fn filled(text: String) -> Option<String> { (!text.is_empty()).then_some(text) }
