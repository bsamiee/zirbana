use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream};
use google_cloud_gax::paginator::Paginator;
use google_cloud_sql_v1::client::{SqlBackupsService, SqlConnectService, SqlInstancesService};
use google_cloud_sql_v1::model::dns_name_mapping::{ConnectionType, DnsScope};
use google_cloud_sql_v1::model::ip_configuration::SslMode;
use google_cloud_sql_v1::model::settings::{Edition, SqlActivationPolicy};
use google_cloud_sql_v1::model::{
    AclEntry, BackupConfiguration, CloneContext, DatabaseInstance, InstancesCloneRequest, InstancesRestoreBackupRequest, IpConfiguration, LocationPreference, Settings, SqlAvailabilityType,
    SqlInstanceType, SqlInstancesCloneRequest, SqlInstancesDeleteRequest, SqlInstancesInsertRequest, SqlInstancesPatchRequest, SqlInstancesRestoreBackupRequest, SqlInstancesUpdateRequest,
    SqlIpAddressType, SqlUsersUpdateRequest, User,
};
use google_cloud_sql_v1::{model::backup::SqlBackupState, model::database_instance::SqlInstanceState, model::database_instance::sql_out_of_disk_report::SqlOutOfDiskState};
use jiff::Timestamp;
use secrecy::ExposeSecret;
use uuid::Uuid;
use zirbana_accounts::google::{Mutation, Project, items, optional};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Scope, Submission, Supplier, present};

use super::{Access, Backup, Capacity, Change, Connection, Endpoint, Engine, Login, Origin, Point, Request, Role, Server, Software, Source, State, access_rules};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Server> for Project {
    fn list(&self) -> Discovery<'_, Server> {
        let rows = async move {
            let client = self.client.open(SqlInstancesService::builder()).await?;
            let pages = stream::unfold(client.list().set_project(&self.id).by_page(), async |mut pages| pages.next().await.map(|page| (page, pages)));
            let rows = pages.map_err(ProviderError::sdk(Provider::Google, "list the Cloud SQL instances")).map_ok(|page| {
                let unreachable = page.warnings.into_iter().filter(|warning| !warning.region.is_empty());
                let unread = unreachable.map(|warning| Err(ProviderError::unread(warning.region)(ProviderError::sdk(Provider::Google, "reach the region")(warning.message))));
                stream::iter(page.items.into_iter().map(observe_instance).chain(unread))
            });
            Ok::<_, ProviderError>(rows.try_flatten())
        };
        rows.try_flatten_stream().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Server>>, ProviderError> {
        match lookup {
            Lookup::Owner(_) => lookup.select(Provider::Google, self.list()).await,
            Lookup::Id(id) => read_instance(self, id).await?.map(observe_instance).transpose(),
        }
    }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        request.require_postgres(Provider::Google)?;
        let operation = match request.origin {
            Origin::Empty { version: None, .. } => Err(Provider::Google.refuse(request.name, "Cloud SQL creates MySQL unless the request states a PostgreSQL version")),
            Origin::Empty { administrator: Some(Login { user, .. }), .. } if user != "postgres" =>
                Err(Provider::Google.refuse(user, Refusal::Unsupported("Cloud SQL sets the password of postgres alone"))),
            Origin::Empty { version: Some(version), administrator } => {
                let access = IpConfiguration::new().set_ipv4_enabled(true).set_ssl_mode(SslMode::EncryptedOnly);
                let backups = BackupConfiguration::new().set_enabled(true).set_point_in_time_recovery_enabled(true);
                let body = DatabaseInstance::new()
                    .set_name(request.name)
                    .set_region(self.region()?)
                    .set_settings(create_settings(self, &request, owner, access)?.set_backup_configuration(backups))
                    .set_database_version(format!("POSTGRES_{version}").as_str())
                    .set_root_password(administrator.map_or_default(|login| login.password.expose_secret().to_owned()));
                SqlInstancesInsertRequest::new().set_body(body).submit(self).await.map(Some)
            }
            Origin::Restored { .. } if let Some(held) = Supplier::<Server>::find(self, Lookup::Id(request.name)).await? =>
                held.is_owned_by(owner).then_some(None).ok_or_else(|| Provider::Google.refuse(request.name, Refusal::State("it exists, and a restore would replace its data"))),
            Origin::Restored { server, point: Point::Backup(backup) } => Box::pin(restore(self, &request, owner, server, backup)).await.map(Some),
            Origin::Restored { server, point: Point::Time(at) } => Box::pin(clone_at_time(self, &request, owner, server, *at)).await.map(Some),
        };
        Ok(Submission::new(request.name, operation?))
    }

    async fn mark(&self, found: &Observation<Server>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        patch(self, &found.identity.id, Settings::new().set_user_labels(owner_labels(&found.identity.id, owner))).await.map(Some)
    }

    async fn apply(&self, found: &Observation<Server>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Resize(capacity) => patch(self, id, resize_settings(capacity, found.observed.capacity.as_ref())?).await.map(Some),
            Change::Admit(sources) => {
                let held = current_instance(self, found).await?.ok_or_else(|| Provider::Google.refuse(id, Refusal::Absent))?;
                let mut settings = held.settings.unwrap_or_default();
                let access = settings.ip_configuration.take().unwrap_or_default().set_authorized_networks(networks(sources)?);
                let body = DatabaseInstance::new().set_database_version(held.database_version).set_settings(settings.set_ip_configuration(access));
                SqlInstancesUpdateRequest::new().set_instance(id).set_body(body).submit(self).await.map(Some)
            }
            Change::ManageAdministrator => Err(Provider::Google.refuse(id, Refusal::Unsupported("managed administrator credentials"))),
        }
    }

    async fn delete(&self, found: &Observation<Server>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let Some(held) = current_instance(self, found).await? else { return Ok(None) };
        let is_configured = held.settings.and_then(|settings| settings.final_backup_config?.enabled) == Some(true);
        let copy = (found.observed.role != Role::Replica && !is_configured).then_some(true);
        present(SqlInstancesDeleteRequest::new().set_instance(id).set_or_clear_enable_final_backup(copy).submit(self).await)
    }
}

#[async_trait]
impl Access for Project {
    async fn reset_administrator(&self, server: &Observation<Server>, login: &Login, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let user = User::new().set_password(login.password.expose_secret());
        SqlUsersUpdateRequest::new().set_instance(&server.identity.id).set_name(&login.user).set_body(user).submit(self).await.map(Some)
    }

    async fn sign_in(&self, server: &Observation<Server>, connection: Connection) -> Result<Connection, ProviderError> {
        let client = self.client.open(SqlConnectService::builder()).await?;
        let answer = client.get_connect_settings().set_project(&self.id).set_instance(&server.identity.id).send().await;
        let settings = answer.map_err(ProviderError::sdk(Provider::Google, "read the certificate authorities of the Cloud SQL instance"))?;
        Ok(Connection { authority: settings.server_ca_cert.map(|authority| authority.cert), ..connection })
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
        copies.try_collect().await.map_err(ProviderError::sdk(Provider::Google, "list the Cloud SQL backups"))
    }
}

async fn patch(project: &Project, id: &str, settings: Settings) -> Result<Operation, ProviderError> {
    SqlInstancesPatchRequest::new().set_instance(id).set_body(DatabaseInstance::new().set_settings(settings)).submit(project).await
}

async fn read_instance(project: &Project, id: &str) -> Result<Option<DatabaseInstance>, ProviderError> {
    let client = project.client.open(SqlInstancesService::builder()).await?;
    optional(client.get().set_project(&project.id).set_instance(id).send().await, "read the Cloud SQL instance")
}

async fn current_instance(project: &Project, found: &Observation<Server>) -> Result<Option<DatabaseInstance>, ProviderError> {
    let id = &found.identity.id;
    let Some(native) = read_instance(project, id).await? else { return Ok(None) };
    let (immutable, owner) = ownership(&native);
    (native.name == *id && immutable == found.identity.immutable).ok_or_else(|| Provider::Google.refuse(id, Refusal::Replaced))?;
    (owner.filter(|mark| !mark.is_nobody()) == found.owner).ok_or_else(|| Provider::Google.refuse(id, Refusal::Foreign))?;
    Ok(Some(native))
}

async fn restore(project: &Project, request: &Request<'_>, owner: Uuid, server: &str, backup: &str) -> Result<Operation, ProviderError> {
    let backups = project.client.open(SqlBackupsService::builder()).await?;
    let copy = optional(backups.get_backup().set_name(backup).send().await, "read the Cloud SQL backup")?
        .filter(|copy| copy.instance == server && copy.database_version.name().is_some_and(|version| version.starts_with("POSTGRES_")))
        .ok_or_else(|| Provider::Google.refuse(backup, Refusal::State("the stated server has no such PostgreSQL backup")))?;
    let access = copy.instance_settings.and_then(|source| source.settings?.ip_configuration).unwrap_or_default();
    let target = DatabaseInstance::new().set_name(request.name).set_region(project.region()?).set_settings(create_settings(project, request, owner, access)?);
    let body = InstancesRestoreBackupRequest::new().set_backup(copy.name).set_restore_instance_settings(target);
    SqlInstancesRestoreBackupRequest::new().set_instance(request.name).set_body(body).submit(project).await
}

async fn clone_at_time(project: &Project, request: &Request<'_>, owner: Uuid, server: &str, at: Timestamp) -> Result<Operation, ProviderError> {
    let source = Supplier::<Server>::find(project, Lookup::Id(server)).await?.ok_or_else(|| Provider::Google.refuse(server, Refusal::Absent))?;
    let Server { engine, capacity, sources, network, .. } = &source.observed;
    let matches_source = *engine == Software::Known(request.engine)
        && source.location.region.as_deref() == Some(project.region()?)
        && capacity.as_ref().is_some_and(|held| held.satisfies(request.capacity))
        && request.network.is_none_or(|wanted| network.as_deref() == Some(wanted.id.as_str()))
        && request.sources.is_none_or(|stated| sources.as_ref() == Some(stated));
    let differs = "a server restored to a time starts with the engine, region, network, size and sources of its source. Change size and sources once it is ready";
    matches_source.ok_or_else(|| Provider::Google.refuse(request.name, Refusal::Unsupported(differs)))?;
    let window = project.client.open(SqlInstancesService::builder()).await?.get_latest_recovery_time().set_project(&project.id).set_instance(server).send().await;
    let window = window.map_err(ProviderError::sdk(Provider::Google, "read the times the Cloud SQL instance can return to"))?;
    let [earliest, latest] = [window.earliest_recovery_time, window.latest_recovery_time].map(|end| end.and_then(timestamp));
    let is_logged = earliest.is_none_or(|earliest| earliest <= at) && latest.is_some_and(|latest| at <= latest);
    is_logged.ok_or_else(|| Provider::Google.refuse(format_args!("{server} at {at}"), Refusal::State("the server keeps no log that reaches that time")))?;
    let marking = patch(project, server, Settings::new().set_user_labels([(owner_label(request.name), owner.to_string())])).await?;
    let copy = CloneContext::new()
        .set_destination_instance_name(request.name)
        .set_point_in_time(google_cloud_wkt::Timestamp::clamp(at.as_second(), at.subsec_nanosecond()))
        .set_or_clear_preferred_zone(project.location.zone.clone());
    let cloning = async {
        project.finish(&marking, "mark the Cloud SQL instance for its clone").await?;
        SqlInstancesCloneRequest::new().set_instance(server).set_body(InstancesCloneRequest::new().set_clone_context(copy)).submit(project).await
    };
    cloning.await.map_err(ProviderError::unconfirmed)
}

fn create_settings(project: &Project, request: &Request<'_>, owner: Uuid, access: IpConfiguration) -> Result<Settings, ProviderError> {
    let access = match request.network {
        Some(network) => access.set_ipv4_enabled(network.public).set_private_network(&network.id),
        None => access,
    };
    let access = match request.sources {
        Some(sources) => access.set_authorized_networks(networks(sources)?),
        None => access,
    };
    Ok(resize_settings(request.capacity, None)?
        .set_user_labels(owner_labels(request.name, owner))
        .set_or_clear_location_preference(project.location.zone.as_ref().map(|zone| LocationPreference::new().set_zone(zone)))
        .set_ip_configuration(access))
}

fn resize_settings(capacity: &Capacity, held: Option<&Capacity>) -> Result<Settings, ProviderError> {
    let edition = if matches!(capacity.size.split('-').nth(1), Some("custom" | "f1" | "g1" | "n1")) { Edition::Enterprise } else { Edition::EnterprisePlus };
    let (standby, storage) = capacity.resize_settings::<i64>(held, Provider::Google)?;
    let availability = standby.map_or_default(|is_kept| if is_kept { SqlAvailabilityType::Regional } else { SqlAvailabilityType::Zonal });
    Ok(Settings::new().set_tier(&capacity.size).set_edition(edition).set_availability_type(availability).set_or_clear_data_disk_size_gb(storage))
}

fn networks(sources: &BTreeSet<Source>) -> Result<Vec<AclEntry>, ProviderError> {
    access_rules(
        sources,
        Provider::Google,
        "the provider admits networks alone",
        |source| if let Source::Network(network) = source { Some(AclEntry::new().set_value(network.to_string())) } else { None },
    )
}

fn ownership(native: &DatabaseInstance) -> (String, Option<Owner>) {
    let immutable = native.create_time.map_or_else(|| native.name.clone(), |at| format!("{}@{}.{:09}", native.name, at.seconds(), at.nanos()));
    let owner = native.settings.as_ref().and_then(|settings| settings.user_labels.get(&owner_label(&native.name))).cloned().map(Owner::from);
    (immutable, owner)
}

fn observe_instance(native: DatabaseInstance) -> Result<Observation<Server>, ProviderError> {
    let nonempty = |text: String| (!text.is_empty()).then_some(text);
    let (family, version) = native.database_version.name().and_then(|name| name.split_once('_')).ok_or_else(|| ProviderError::incomplete(Provider::Google, &native.name))?;
    let (engine, port) = match family {
        "POSTGRES" => (Engine::Postgres.into(), 5432),
        "MYSQL" => (Software::Other("mysql".to_owned()), 3306),
        family => (Software::Other(family.to_ascii_lowercase()), 1433),
    };
    let (immutable, owner) = ownership(&native);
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
        capacity: nonempty(settings.tier).map(|size| Capacity::from_gibibytes(size, settings.availability_type == SqlAvailabilityType::Regional, settings.data_disk_size_gb)),
        state,
        role,
        zone: nonempty(native.gce_zone),
        network: nonempty(access.private_network),
        sources: Some(access.authorized_networks.into_iter().map(|entry| Source::parse_network(entry.value)).collect()),
        endpoints,
        connection_name: nonempty(native.connection_name),
        ..
    };
    Ok(Observation {
        name: Some(native.name.clone()),
        location: Location { region: nonempty(native.region), zone: None },
        failure: failure.map(|reason| format!("the server is {reason}")),
        ..Observation::new(native.name, immutable, owner, native.state == SqlInstanceState::Runnable && failure.is_none(), observed)
    })
}

fn owner_labels(name: &str, owner: Uuid) -> [(String, String); 2] { [Owner::KEY.to_owned(), owner_label(name)].map(|key| (key, owner.to_string())) }

fn owner_label(name: &str) -> String { Owner::name(Owner::KEY, Uuid::new_v5(&Uuid::NAMESPACE_OID, name.as_bytes())) }

fn timestamp(at: google_cloud_wkt::Timestamp) -> Option<Timestamp> { Timestamp::new(at.seconds(), at.nanos()).ok() }
