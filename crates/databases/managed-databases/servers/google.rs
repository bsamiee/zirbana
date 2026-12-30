use core::{iter, num::NonZero, ops::RangeInclusive, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream};
use google_cloud_gax::paginator::Paginator;
use google_cloud_sql_v1::client::{SqlBackupsService, SqlConnectService, SqlInstancesService};
use google_cloud_sql_v1::model::dns_name_mapping::{ConnectionType, DnsScope};
use google_cloud_sql_v1::model::ip_configuration::SslMode;
use google_cloud_sql_v1::model::settings::{Edition, SqlActivationPolicy};
use google_cloud_sql_v1::model::{
    AclEntry, BackupConfiguration, CloneContext, DatabaseInstance, FinalBackupConfig, InstancesCloneRequest, InstancesRestoreBackupRequest, IpConfiguration, LocationPreference, Settings,
    SqlAvailabilityType, SqlInstanceType, SqlInstancesCloneRequest, SqlInstancesDeleteRequest, SqlInstancesInsertRequest, SqlInstancesPatchRequest, SqlInstancesRestoreBackupRequest,
    SqlInstancesUpdateRequest, SqlIpAddressType, SqlUsersUpdateRequest, User, connect_settings, ip_configuration,
};
use google_cloud_sql_v1::{model::backup::SqlBackupState, model::database_instance::SqlInstanceState, model::database_instance::sql_out_of_disk_report::SqlOutOfDiskState};
use ipnet::IpNet;
use jiff::Timestamp;
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;
use zirbana_accounts::google::{Mutation, Project, items, optional};
use zirbana_accounts::{Discovery, Guarantees, Idempotency, Location, Lookup, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, Supplier, present};

use super::connections::{UNRECORDED, find_endpoint};
use super::encoding::{EXPIRY, POSTGRES_PORT, access_rules, expiry, parse_host};
use super::orders::Missing;
use super::tags::marks;
use super::{
    Access, AdministratorLogin, AdministratorSource, Backup, Billing, Capacity, Change, CopyMethod, Copying, Endpoint, Engine, Login, Network, Origin, Point, Principal, Request, Role, Server,
    Software, Source, State, Trust,
};
use crate::{endpoints::ServerName, pools::Pooling};

// --- [VALUES] --------------------------------------------------------------------------

const ADMINISTRATOR: &str = "postgres";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Server> for Project {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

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
        (self as &dyn Access).supports(&request)?;
        let name = match request.origin {
            Origin::Restored { point: Point::Latest | Point::Time(_), .. } if named_owner(request.name) != Some(Owner::Request(owner)) => Owner::name(request.name, owner),
            Origin::Empty { .. } | Origin::Restored { .. } => request.name.to_owned(),
        };
        let request = Request { name: &name, ..request };
        let operation = match request.origin {
            Origin::Empty { version, administrator, .. } => {
                let access = IpConfiguration::new().set_ipv4_enabled(true).set_ssl_mode(SslMode::EncryptedOnly);
                let body = DatabaseInstance::new()
                    .set_name(request.name)
                    .set_region(self.region()?)
                    .set_settings(create_settings(self, &request, owner, access)?)
                    .set_database_version(database_version(request.name, version)?.as_str())
                    .set_root_password(administrator.map_or_default(|login| login.password.expose_secret().to_owned()));
                SqlInstancesInsertRequest::new().set_body(body).submit(self).await.map(Some)
            }
            Origin::Restored { .. } if let Some(server) = Supplier::<Server>::find(self, Lookup::Id(request.name)).await? =>
                server.is_owned_by(owner).then_some(None).ok_or_else(|| Provider::Google.refuse(request.name, Refusal::State("it exists, and a restore would replace its data"))),
            Origin::Restored { server, point: Point::Backup(backup) } => Box::pin(restore(self, &request, owner, server, backup)).await.map(Some),
            Origin::Restored { server, point: Point::Latest } => Box::pin(clone_instance(self, &request, server, None)).await.map(Some),
            Origin::Restored { server, point: Point::Time(at) } => Box::pin(clone_instance(self, &request, server, Some(*at))).await.map(Some),
        };
        Ok(Submission::new(&name, operation?))
    }

    async fn mark(&self, server: &Observation<Server>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        patch(self, &server.identity.id, Settings::new().set_user_labels(labels(&server.identity.id, owner, None))).await.map(Some)
    }

    async fn apply(&self, server: &Observation<Server>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, Missing { capacity, sources, expires_at, .. }) = (&server.identity.id, change.missing(Some(&server.observed)));
        let native = current_instance(self, server).await?.ok_or_else(|| Provider::Google.refuse(id, Refusal::Absent))?;
        let settings = native.settings.unwrap_or_default();
        let settings = match capacity {
            Some(capacity) => {
                let (tier, edition, standby, storage) = size_settings(capacity, server.observed.capacity.as_ref())?;
                let settings = settings.set_tier(tier).set_edition(edition);
                let settings = standby.into_iter().fold(settings, Settings::set_availability_type);
                storage.into_iter().fold(settings, Settings::set_data_disk_size_gb)
            }
            None => settings,
        };
        let settings = match sources {
            Some(sources) => {
                let access = settings.ip_configuration.clone().unwrap_or_default().set_authorized_networks(networks(&sources)?);
                settings.set_ip_configuration(access)
            }
            None => settings,
        };
        let settings = match expires_at {
            Some(at) => {
                let labels = iter::chain(settings.user_labels.clone(), labels(id, Provider::Google.owner(server)?, Some(at))).collect::<BTreeMap<_, _>>();
                disposable(settings).set_user_labels(labels)
            }
            None => settings,
        };
        let body = DatabaseInstance::new().set_database_version(native.database_version).set_settings(settings);
        SqlInstancesUpdateRequest::new().set_instance(id).set_body(body).submit(self).await.map(Some).map_err(|refusal| match refusal.status() {
            Some(StatusCode::PRECONDITION_FAILED) => refusal.unconfirmed(),
            _ => refusal,
        })
    }

    async fn delete(&self, server: &Observation<Server>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &server.identity.id;
        let Some(native) = current_instance(self, server).await? else { return Ok(None) };
        let is_configured = native.settings.and_then(|settings| settings.final_backup_config?.enabled) == Some(true);
        let copy = match server.observed.expires_at {
            Some(_) => Some(false),
            None => (server.observed.role != Role::Replica && !is_configured).then_some(true),
        };
        present(SqlInstancesDeleteRequest::new().set_instance(id).set_or_clear_enable_final_backup(copy).submit(self).await)
    }
}

#[async_trait]
impl Access for Project {
    fn encodes(&self, request: &Request<'_>) -> Result<(), ProviderError> {
        match request.origin {
            Origin::Empty { administrator: Some(Login { user, .. }), .. } if user != ADMINISTRATOR =>
                Err(Provider::Google.refuse(user, Refusal::Unsupported("Cloud SQL sets the password of postgres alone"))),
            Origin::Empty { version, .. } => database_version(request.name, version).map(drop),
            Origin::Restored { .. } => Ok(()),
        }?;
        request.sources.map(networks).transpose()?;
        size_settings(request.capacity, None).map(drop)
    }

    async fn reset_administrator(&self, server: &Observation<Server>, user: &str, password: Option<&SecretString>, _: Uuid, within: Duration) -> Result<(), ProviderError> {
        let password = password.ok_or_else(|| Provider::Google.refuse(&server.identity.id, Refusal::State(UNRECORDED)))?;
        let body = User::new().set_password(password.expose_secret());
        let operation = SqlUsersUpdateRequest::new().set_instance(&server.identity.id).set_name(user).set_body(body).submit(self).await?;
        self.finish(Some(&operation), "set the password of the database administrator", within).await
    }

    async fn find_host(&self, name: &str) -> Result<Option<Observation<Server>>, ProviderError> {
        match ServerName::parse(name) {
            Some(ServerName { account: Some(project), region, id: Some(id), .. }) if project == self.id =>
                Ok(read_instance(self, &id).await?.map(observe_instance).transpose()?.filter(|server| server.location.region == region)),
            Some(ServerName { account: Some(_), .. }) => Ok(None),
            Some(ServerName { account: None, .. }) | None => find_endpoint(Supplier::<Server>::list(self), name).await,
        }
    }

    async fn login(&self, _: &Observation<Server>, _: &Endpoint, principal: Principal<'_>) -> Result<Option<Login>, ProviderError> {
        match principal {
            Principal::Administrator => Ok(None),
            Principal::Identity(user) => Ok(Some(Login { user: user.strip_suffix(".gserviceaccount.com").unwrap_or(user).to_owned(), password: self.client.token().await?.into() })),
        }
    }

    fn copying(&self, server: &Observation<Server>, point: &Point) -> Result<Copying, ProviderError> {
        (server.observed.role == Role::Primary).ok_or_else(|| Provider::Google.refuse(&server.identity.id, Refusal::Unsupported("Cloud SQL clones no replica. Copy its primary")))?;
        let method = match point {
            Point::Latest if clone_zone(self, &server.observed).is_none() => CopyMethod::Clone,
            Point::Latest | Point::Time(_) | Point::Backup(_) => CopyMethod::Restore,
        };
        Ok(Copying { method, billing: Billing { .. }, .. })
    }

    async fn window(&self, server: &Observation<Server>) -> Result<RangeInclusive<Timestamp>, ProviderError> {
        let id = &server.identity.id;
        let answer = self.client.open(SqlInstancesService::builder()).await?.get_latest_recovery_time().set_project(&self.id).set_instance(id).send().await;
        let answer = answer.map_err(ProviderError::sdk(Provider::Google, "read the times the Cloud SQL instance can return to"))?;
        let latest = answer.latest_recovery_time.and_then(timestamp).ok_or_else(|| Provider::Google.refuse(id, Refusal::State("it keeps no log to restore from")))?;
        Ok(answer.earliest_recovery_time.and_then(timestamp).or(server.observed.created_at).unwrap_or(latest)..=latest)
    }

    async fn trust(&self, server: &Observation<Server>) -> Result<Trust, ProviderError> {
        let client = self.client.open(SqlConnectService::builder()).await?;
        let answer = client.get_connect_settings().set_project(&self.id).set_instance(&server.identity.id).send().await;
        let settings = answer.map_err(ProviderError::sdk(Provider::Google, "read the certificate authorities of the Cloud SQL instance"))?;
        Ok(match (settings.server_ca_cert, settings.server_ca_mode) {
            (None, _) => Trust::Unknown,
            (Some(authority), connect_settings::CaMode::Unspecified | connect_settings::CaMode::GoogleManagedInternalCa) => Trust::Server(authority.cert),
            (Some(authority), _) => Trust::Authority(authority.cert),
        })
    }

    async fn latest(&self, _: &Observation<Server>) -> Result<(Point, Timestamp), ProviderError> { Ok((Point::Latest, Timestamp::now())) }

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

impl Pooling for Project {}

async fn patch(project: &Project, id: &str, settings: Settings) -> Result<Operation, ProviderError> {
    SqlInstancesPatchRequest::new().set_instance(id).set_body(DatabaseInstance::new().set_settings(settings)).submit(project).await
}

async fn read_instance(project: &Project, id: &str) -> Result<Option<DatabaseInstance>, ProviderError> {
    let client = project.client.open(SqlInstancesService::builder()).await?;
    optional(client.get().set_project(&project.id).set_instance(id).send().await, "read the Cloud SQL instance")
}

async fn current_instance(project: &Project, server: &Observation<Server>) -> Result<Option<DatabaseInstance>, ProviderError> {
    let id = &server.identity.id;
    let Some(native) = read_instance(project, id).await? else { return Ok(None) };
    let (immutable, owner) = ownership(&native);
    (native.name == *id && immutable == server.identity.immutable).ok_or_else(|| Provider::Google.refuse(id, Refusal::Replaced))?;
    (owner == server.owner).ok_or_else(|| Provider::Google.refuse(id, Refusal::Foreign))?;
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

async fn clone_instance(project: &Project, request: &Request<'_>, server: &str, at: Option<Timestamp>) -> Result<Operation, ProviderError> {
    let source = Supplier::<Server>::find(project, Lookup::Id(server)).await?.ok_or_else(|| Provider::Google.refuse(server, Refusal::Absent))?;
    let is_at_source =
        source.location.region.as_deref() == Some(project.region()?) && request.network.is_none_or(|desired| source.observed.network.as_ref().is_some_and(|current| current.id == desired.id));
    is_at_source.ok_or_else(|| Provider::Google.refuse(request.name, Refusal::Unsupported("a clone keeps the region and network of its source")))?;
    let zone = at.map_or_else(|| clone_zone(project, &source.observed), |_| project.location.zone.as_ref());
    if let Some(at) = at {
        let is_logged = project.window(&source).await?.contains(&at);
        is_logged.ok_or_else(|| Provider::Google.refuse(format_args!("{server} at {at}"), Refusal::State("the server keeps no log that reaches that time")))?;
    }
    let copy = CloneContext::new()
        .set_destination_instance_name(request.name)
        .set_or_clear_point_in_time(at.map(|at| google_cloud_wkt::Timestamp::clamp(at.as_second(), at.subsec_nanosecond())))
        .set_or_clear_preferred_zone(zone.cloned());
    SqlInstancesCloneRequest::new().set_instance(server).set_body(InstancesCloneRequest::new().set_clone_context(copy)).submit(project).await
}

fn clone_zone<'project>(project: &'project Project, source: &Server) -> Option<&'project String> { project.location.zone.as_ref().filter(|selected| source.zone.as_ref() != Some(*selected)) }

fn create_settings(project: &Project, request: &Request<'_>, owner: Uuid, access: IpConfiguration) -> Result<Settings, ProviderError> {
    let access = match request.network {
        Some(network) => access.set_ipv4_enabled(network.public).set_private_network(&network.id),
        None => access,
    };
    let access = match request.sources {
        Some(sources) => access.set_authorized_networks(networks(sources)?),
        None => access,
    };
    let (tier, edition, standby, storage) = size_settings(request.capacity, None)?;
    let settings = Settings::new().set_tier(tier).set_edition(edition).set_availability_type(standby.unwrap_or_default()).set_or_clear_data_disk_size_gb(storage);
    let backups = BackupConfiguration::new().set_enabled(true).set_point_in_time_recovery_enabled(true);
    let settings = if request.expires_at.is_some() { disposable(settings) } else { settings.set_backup_configuration(backups) };
    Ok(settings
        .set_user_labels(labels(request.name, owner, request.expires_at))
        .set_or_clear_location_preference(project.location.zone.as_ref().map(|zone| LocationPreference::new().set_zone(zone)))
        .set_ip_configuration(access))
}

fn size_settings(capacity: &Capacity, current: Option<&Capacity>) -> Result<(String, Edition, Option<SqlAvailabilityType>, Option<i64>), ProviderError> {
    let edition = if matches!(capacity.size.split('-').nth(1), Some("custom" | "f1" | "g1" | "n1")) { Edition::Enterprise } else { Edition::EnterprisePlus };
    let (standby, storage) = capacity.resize_settings::<i64>(current, Provider::Google)?;
    let availability = standby.map(|is_kept| if is_kept { SqlAvailabilityType::Regional } else { SqlAvailabilityType::Zonal });
    Ok((capacity.size.clone(), edition, availability, storage))
}

fn database_version(name: &str, version: Option<&str>) -> Result<String, ProviderError> {
    version.map(|version| format!("POSTGRES_{version}")).ok_or_else(|| Provider::Google.refuse(name, "Cloud SQL creates MySQL unless the request states a PostgreSQL version"))
}

fn disposable(settings: Settings) -> Settings {
    let backups = BackupConfiguration::new().set_enabled(false).set_point_in_time_recovery_enabled(false);
    let settings = settings.set_backup_configuration(backups).set_final_backup_config(FinalBackupConfig::new().set_enabled(false));
    settings.set_retain_backups_on_delete(false).set_deletion_protection_enabled(false)
}

fn networks(sources: &BTreeSet<Source>) -> Result<Vec<AclEntry>, ProviderError> {
    let entry = |source: &Source| match source {
        Source::Network(IpNet::V4(network)) if !network.addr().is_private() => Some(AclEntry::new().set_value(network.to_string())),
        _ => None,
    };
    access_rules(sources, Provider::Google, "Cloud SQL admits public IPv4 networks alone", entry)
}

fn ownership(native: &DatabaseInstance) -> (String, Option<Owner>) {
    let immutable = native.create_time.map_or_else(|| native.name.clone(), |at| format!("{}@{}.{:09}", native.name, at.seconds(), at.nanos()));
    let mark = native.settings.as_ref().and_then(|settings| settings.user_labels.get(&label(Owner::KEY, &native.name)));
    (immutable, mark.map_or_else(|| named_owner(&native.name), |mark| Owner::parse(mark)))
}

fn observe_instance(native: DatabaseInstance) -> Result<Observation<Server>, ProviderError> {
    let nonempty = |text: String| (!text.is_empty()).then_some(text);
    let (family, version) = native.database_version.name().and_then(|name| name.split_once('_')).ok_or_else(|| ProviderError::incomplete(Provider::Google, &native.name))?;
    let (engine, port) = match family {
        "POSTGRES" => (Engine::Postgres.into(), POSTGRES_PORT),
        "MYSQL" => (Software::Other("mysql".to_owned()), const { NonZero::new(3306).unwrap() }),
        family => (Software::Other(family.to_ascii_lowercase()), const { NonZero::new(1433).unwrap() }),
    };
    let (immutable, owner) = ownership(&native);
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
    let (addresses, names) = (addresses.collect::<Vec<_>>(), names.collect::<Vec<_>>());
    let hosts = match access.server_ca_mode {
        None | Some(ip_configuration::CaMode::Unspecified | ip_configuration::CaMode::GoogleManagedInternalCa) => [addresses, names],
        Some(_) => [names, addresses],
    };
    let endpoints =
        hosts.into_iter().flatten().filter_map(|(host, private)| Some((parse_host(&host)?, private))).map(|(host, private)| Endpoint { host, port, role, private: Some(private), .. }).collect();
    let is_full = native.out_of_disk_report.and_then(|report| report.sql_out_of_disk_state) == Some(SqlOutOfDiskState::SoftShutdown);
    let failure = match native.state {
        _ if is_full => Some("out of storage"),
        SqlInstanceState::Runnable if settings.activation_policy == SqlActivationPolicy::Never => Some("stopped by its owner"),
        SqlInstanceState::Failed | SqlInstanceState::Suspended => native.state.name(),
        _ => None,
    };
    let state = native.state.name().map(|name| if native.state == SqlInstanceState::PendingDelete { State::Deleting } else { State::Native(name.to_owned()) });
    let is_public = access.ipv4_enabled == Some(true);
    let administrator =
        (engine == Software::Known(Engine::Postgres)).then(|| AdministratorLogin { user: ADMINISTRATOR.to_owned(), database: "postgres".to_owned(), password: AdministratorSource::Caller });
    let observed = Server {
        engine,
        version: Some(version.to_owned()),
        capacity: nonempty(settings.tier).map(|size| Capacity::from_gibibytes(size, settings.availability_type == SqlAvailabilityType::Regional, settings.data_disk_size_gb)),
        state,
        role,
        zone: nonempty(native.gce_zone),
        network: nonempty(access.private_network).map(|id| Network { id, dns_zone: None, public: is_public }),
        sources: Some(access.authorized_networks.into_iter().map(|entry| Source::parse_network(entry.value)).collect()),
        endpoints,
        administrator,
        created_at: native.create_time.and_then(timestamp),
        expires_at: settings.user_labels.get(&label(EXPIRY, &native.name)).and_then(|at| expiry(at)),
        ..
    };
    Ok(Observation {
        name: Some(native.name.clone()),
        location: Location { region: nonempty(native.region), zone: None },
        failure: failure.map(|reason| format!("the server is {reason}")),
        ..Observation::new(native.name, immutable, owner, native.state == SqlInstanceState::Runnable && failure.is_none(), observed)
    })
}

fn labels(name: &str, owner: Uuid, expires_at: Option<Timestamp>) -> impl Iterator<Item = (String, String)> {
    iter::chain([(Owner::KEY.to_owned(), owner.to_string())], marks(owner, expires_at).map(move |(key, value)| (label(key, name), value)))
}

fn label(key: &str, name: &str) -> String { Owner::name(key, Uuid::new_v5(&Uuid::NAMESPACE_OID, name.as_bytes())) }

fn named_owner(name: &str) -> Option<Owner> { name.rsplit_once('-').and_then(|(_, id)| Uuid::try_parse(id).ok()).map(Owner::Request) }

fn timestamp(at: google_cloud_wkt::Timestamp) -> Option<Timestamp> { Timestamp::new(at.seconds(), at.nanos()).ok() }
