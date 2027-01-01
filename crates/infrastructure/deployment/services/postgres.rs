use core::{mem, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::{Itertools, chain};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::SecretString;
use zirbana::grant::Access;
use zirbana::reference::{Address, Origin};
use zirbana::resource::postgres::{Extension, Limits};
use zirbana::values::SettingValue;
use zirbana::{errors::Site, names::Name, quantities::Size};
use zirbana_docker::ProjectClient;
use zirbana_placement::catalog::postgres_image;
use zirbana_placement::postgres::{EngineRole, engine_role, role_names};
use zirbana_placement::services::{self, DatabaseShare, Share};
use zirbana_postgres::databases::{Acquisition, Contents, Database, DatabaseChange, DatabasePlan, Effect, LiveState, Refusal, Retirement, SchemaState, Subject};
use zirbana_postgres::docker::{self, Configuration, Container, Storage};
use zirbana_postgres::hazards::HazardKind;
use zirbana_postgres::installation::{Installation, InvalidSettings, PORT, RoleNames};
use zirbana_postgres::maintenance::OutdatedIndexes;
use zirbana_postgres::{Connection, DatabaseSpec, Demand, Hosting, PostgresError, Server, ServerPlan, ServerSpec};
use zirbana_postgres::{
    roles::connection_limits::ConnectionLimits,
    roles::{Client, IssuedLogin, LoginState, Principal, Role},
    schema::catalog::Compatibility,
    schema::execution::{self, Approved, Proposal},
    schema::version,
};
use zirbana_provisioning::desired::ObservedState;

use self::queues::{MessageExchange, QueueWork, SCHEMA};
use self::schemas::{SchemaInput, SchemaInputs};
use super::{Administration, ServiceTarget, ShareRequest};
use crate::DeploymentError;
use crate::changes::observation::{Field, Reading, ResourceObservation, fields};
use crate::containers::pinned;
use crate::state::Snapshot;
use crate::state::grants::{Content, Credential};
use crate::state::logins::{self, PasswordLogin};
use crate::state::record::{Instance, InstanceRecord};
use crate::state::work::continuity;
use crate::state::work::databases;
use crate::state::work::observed;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod maintenance;
pub(crate) mod queues;
pub(crate) mod schemas;
mod settlement;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DATABASES]

#[derive(Debug)]
pub(super) struct DatabaseRequest<'request> {
    pub(super) share: &'request Share,
    pub(super) recorded: Option<&'request databases::Share>,
    pub(super) roles: RoleNames,
    pub(super) extensions: BTreeMap<String, Option<String>>,
    pub(super) settings: BTreeMap<String, String>,
    pub(super) limits: Limits,
    pub(super) is_selected: bool = true,
    pub(super) is_compatible: bool = true,
    pub(super) schema: Option<&'request SchemaInput> = None,
    pub(super) needed_versions: BTreeSet<String>,
    pub(super) former_versions: BTreeSet<String>,
}

impl<'request> DatabaseRequest<'request> {
    pub(super) fn new(share: &'request Share, state: &'request Snapshot) -> Option<Self> {
        let DatabaseShare { extensions, settings, limits, structure, .. } = share.kind.try_as_database_ref()?;
        let mut roles = role_names(&share.native_name);
        roles.additional.extend(queues::producers(share).map(|sender| sender.role.clone()));
        Some(Self {
            share,
            recorded: state.work_of(&share.owner),
            roles,
            extensions: requested_extensions(extensions),
            settings: written(settings),
            limits: *limits,
            needed_versions: structure.as_ref().map_or_default(|_| schemas::needed(state, &share.owner)),
            former_versions: structure.as_ref().map_or_default(|_| schemas::former(state, &share.owner)),
            ..
        })
    }

    pub(super) fn contents<'run>(&'run self, docker: Option<&'run ProjectClient>) -> Contents<'run> {
        Contents {
            extensions: if self.is_compatible { &self.extensions } else { const { &BTreeMap::new() } },
            settings: &self.settings,
            schema: self.schema.and_then(|input| input.desired(docker, &self.needed_versions, &self.former_versions)),
            ..
        }
    }

    pub(super) fn observation(&self, plan: &ServerPlan<'_>, compatibility: BTreeMap<String, Compatibility>) -> ResourceObservation {
        let (name, ServerPlan { observed, limits, .. }) = (self.share.object(), plan);
        let (found, planned) = (observed.databases.get(name), plan.databases.get(name));
        let managed = planned.filter(|_| !self.share.is_read());
        let is_created = managed.is_some_and(DatabasePlan::is_created);
        let proposal = managed.and_then(|managed| managed.schema.as_ref()).filter(|proposal| proposal.has_changes());
        let schema = self.schema_review(plan, is_created, proposal);
        let crowded = self.roles.runtime().into_iter().filter_map(|login| Some(format!("{} as `{login}`", limits.unserved.get(login)?))).collect::<Vec<_>>();
        let raised = crowded.first().map(|_| format!("`max_connections` of {} gives every copy its own", limits.required));
        let unserved = crowded.into_iter().chain(raised).collect();
        if is_created {
            return ResourceObservation::of_database(ObservedState::Absent, observed::Database { schema, unserved, ..observed::Database::default() });
        }
        let changes = managed.map_or(&[][..], |managed| managed.changes.as_slice());
        let returning = changes.iter().filter(|_| matches!(self.schema, Some(SchemaInput::Applied { .. })));
        let logins = plan.client_changes(name).map(|(user, changes)| (user.to_owned(), changes.iter().map(ToString::to_string).collect())).collect::<BTreeMap<_, _>>();
        let gains_access = self.share.is_read() && planned.is_some_and(|planned| planned.grants.iter().any(|grantees| *grantees.roles == self.roles));
        let others = [("privileges", gains_access), ("schema", matches!(schema, Some(observed::Schema::Changes { .. }))), ("logins", !logins.is_empty())];
        let parts = changes.iter().filter_map(part).chain(others.into_iter().filter_map(|(part, is_changed)| is_changed.then_some(part)));
        let state = ObservedState::from(parts.map(str::to_owned).collect::<BTreeSet<_>>());
        let database = observed::Database {
            schema,
            compatibility,
            unserved,
            settings: returning.clone().find_map(|change| if let DatabaseChange::Configure(settings) = change { Some(settings.declared.clone()) } else { None }),
            extensions: returning.clone().find_map(|change| if let DatabaseChange::UpdateExtensions { extensions, .. } = change { Some((*extensions).clone()) } else { None }),
            former_owners: changes.iter().find_map(|change| if let DatabaseChange::Grant { former_owners, .. } = change { Some(former_owners.clone()) } else { None }).unwrap_or_default(),
            logins,
        };
        let catalog = proposal.and_then(|proposal| {
            let recorded = found.filter(|found| found.schema.has_version(&proposal.version)).map(|_| &proposal.target);
            Field::of("schema.catalog", &proposal.target, recorded, &proposal.live)
        });
        let is_upgraded = observed.extension_changes.get(name).into_iter().flatten().any(|change| change.installed.is_some());
        let drift = found.filter(|_| self.is_served(limits)).map_or_default(|found| self.drift(found));
        ResourceObservation::of_database(state, database).with_effects(self.share.structure(), is_upgraded).with_fields(drift.into_iter().chain(catalog))
    }

    pub(super) async fn compatibility(&self, server: &Server<'_>, plan: &ServerPlan<'_>) -> Result<BTreeMap<String, Compatibility>, PostgresError> {
        let name = self.share.object();
        let versions = self.needed_versions.iter().chain(self.schema.and_then(SchemaInput::returning)).cloned().collect::<BTreeSet<_>>();
        match plan.databases.get(name).and_then(|planned| planned.schema.as_ref()) {
            Some(approved) => Ok(approved.compatibility.clone()),
            None if versions.is_empty() || !plan.observed.databases.contains_key(name) => Ok(BTreeMap::new()),
            None => server.schema_compatibility(name, &versions).await,
        }
    }

    fn is_served(&self, limits: &ConnectionLimits<'_>) -> bool { limits.roles.contains_key(self.roles.writer.as_str()) }

    fn spec<'run>(&'run self, docker: Option<&'run ProjectClient>, record: &Instance) -> DatabaseSpec<'run> {
        let (replicas, Limits { reserved_connections, temp_files, .. }) = (self.share.replicas, self.limits);
        let surge = self.recorded.map_or(replicas, |former| former.replicas.max(replicas));
        DatabaseSpec {
            name: self.share.object(),
            roles: &self.roles,
            acquisition: match &self.share.origin {
                _ if !self.is_selected => Acquisition::Retain { schema: self.share.structure().is_some() },
                Origin::Create => Acquisition::Create(self.contents(docker)),
                Origin::Adopt { .. } => Acquisition::Adopt(self.contents(docker)),
                Origin::Existing(_) => Acquisition::Read,
            },
            demand: Demand { replicas, surge, reserved_connections, poolers: poolers(record) },
            temp_files,
        }
    }

    fn schema_review(&self, plan: &ServerPlan<'_>, is_created: bool, proposal: Option<&Approved<'_>>) -> Option<observed::Schema> {
        let name = self.share.object();
        let (found, preparation) = (plan.observed.databases.get(name), plan.databases.get(name).map_or_default(|planned| planned.preparation.clone()));
        let captured = self.schema.and_then(SchemaInput::captured);
        let reviewed = captured.and_then(|captured| captured.reviewed.as_deref());
        if proposal.is_none() && preparation.is_empty() {
            let pending = captured.filter(|_| reviewed.is_some_and(|reviewed| *reviewed != execution::Review::Unchanged));
            let is_settled = pending.zip(found).is_some_and(|(captured, found)| found.schema.has_version(&version(&captured.files)));
            return is_settled.then_some(observed::Schema::Settled);
        }
        let is_empty = found.is_some_and(|found| matches!(found.schema, SchemaState::Empty | SchemaState::Pending));
        let is_first = is_created || self.share.origin == Origin::Create && is_empty && reviewed == Some(&execution::Review::Files);
        let exposes = self.is_served(&plan.limits) && proposal.into_iter().flat_map(|proposal| &proposal.hazards).any(|hazard| hazard.kind == HazardKind::ExposeRows);
        Some(observed::Schema::Changes {
            first: self.schema.filter(|_| is_first).and_then(SchemaInput::files),
            readers: exposes.then(|| self.roles.runtime().map(str::to_owned).into()),
            preparation,
            limitations: proposal.into_iter().flat_map(|proposal| &proposal.limitations).map(ToString::to_string).collect(),
            change: proposal.map(|proposal| Box::new(Proposal::clone(proposal))),
        })
    }

    fn drift(&self, found: &Database) -> Vec<Field> {
        let former = self.recorded.and_then(|former| {
            let DatabaseShare { extensions, settings, structure, .. } = former.kind.try_as_database_ref()?;
            Some((written(settings), requested_extensions(extensions), role_names(&former.native_name).database_owner(structure.is_some()).to_owned()))
        });
        let managed = (!self.share.is_read()).then(|| {
            let live = found.settings.as_ref().map(|settings| if found.settings_drifted { settings } else { &self.settings });
            let settings = fields("settings", [Reading::known(Some(&self.settings)), Reading::known(former.as_ref().map(|(settings, ..)| settings)), Reading::known(live)]);
            let extensions = self.extensions.iter().flat_map(|(extension, version)| {
                let (former, live) = (former.as_ref().and_then(|(_, installed, _)| installed.get(extension)), found.extensions.get(extension));
                let presence = Field::of(format!("extensions.{extension}.installed"), true, former.map(|_| true), live.is_some());
                [presence, Field::of(format!("extensions.{extension}.version"), version, former, live)]
            });
            chain!(settings, extensions.flatten(), Field::of("owner", self.roles.database_owner(self.schema.is_some()), former.as_ref().map(|(.., owner)| owner), &found.owner)).collect::<Vec<_>>()
        });
        let access = Field::of("writerPrivileges", true, former.as_ref().map(|_| true), found.granted_writers.contains(&self.roles.writer));
        managed.into_iter().flatten().chain(access).collect()
    }

    fn login_fields<'held>(&'held self, plan: &'held ServerPlan<'_>, stored: &'held Instance) -> impl Iterator<Item = Field> {
        let principals = self.roles.iter().filter_map(move |role| Some((role, *plan.limits.roles.get(role)?)));
        let identities = principals.flat_map(move |(role, limit)| {
            let issued = stored.login(role).filter(|login| login.user != role).map(|login| (role, "issued", login.user.as_str(), true, Some(limit)));
            issued.into_iter().chain([(role, issued.map_or("principal", |_| "standby"), role, stored.logins.contains_key(role), None)])
        });
        identities.flat_map(move |(role, identity, user, is_recorded, connection_limit)| {
            let declared = Role { login: LoginState::Active, connection_limit, .. };
            let (part, declared, observed) = match plan.observed.roles.get(user) {
                None => (".login", Reading::known(Some(declared.login)), Reading::Absent),
                Some(Err(_)) => (".login", Reading::known(Some(declared.login)), Reading::known(Some("foreign"))),
                Some(Ok(observed)) => ("", Reading::known(Some(declared)), Reading::known(Some(Role { connection_limit: connection_limit.and(observed.connection_limit), ..observed.clone() }))),
            };
            let recorded = if is_recorded { declared.clone() } else { Reading::Unknown };
            fields(&format!("roles.{role}.{identity}{part}"), [declared, recorded, observed])
        })
    }
}

// --- [SERVERS]

pub(crate) struct ServerRequest<'request> {
    pub(super) stored: InstanceRecord<'request>,
    pub(super) state: &'request Snapshot,
    pub(super) databases: Vec<DatabaseRequest<'request>>,
    exchange: &'request MessageExchange,
    former: Vec<(String, RoleNames)>,
    departed: BTreeSet<String> = BTreeSet::new(),
    retirement: Retirement = Retirement::Deferred,
    settled: Option<&'request dyn Fn(&Address, Result<(), DeploymentError>)> = None,
}

impl<'request> ServerRequest<'request> {
    pub(crate) fn retaining(stored: InstanceRecord<'request>, state: &'request Snapshot, exchange: &'request MessageExchange, shares: &'request [Share]) -> Self {
        Self::new(stored, state, exchange, shares.iter().filter_map(|share| Some(DatabaseRequest { is_selected: false, ..DatabaseRequest::new(share, state)? })))
    }

    pub(super) fn new(stored: InstanceRecord<'request>, state: &'request Snapshot, exchange: &'request MessageExchange, databases: impl IntoIterator<Item = DatabaseRequest<'request>>) -> Self {
        let databases = databases.into_iter().collect::<Vec<_>>();
        let declared = databases.iter().map(|request| request.roles.writer.as_str()).collect::<BTreeSet<_>>();
        let former = recorded_databases(stored.instance).filter(|login| !declared.contains(login)).map(|login| (login.to_owned(), role_names(login))).collect();
        Self { stored, state, databases, exchange, former, .. }
    }

    pub(super) async fn limits<T>(&self, server: &Server<'_>, read: impl AsyncFnOnce(&ConnectionLimits<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let Inspection { spec, observed, .. } = self.inspect(server).await?;
        read(&ConnectionLimits::divide(&spec, observed.capacity, server.concurrency)).await
    }

    pub(super) async fn copy(&self, server: &Server<'_>) -> Result<(), DeploymentError> {
        let address = self.databases.iter().exactly_one().map_or_else(|_| self.address(), |request| request.share.owner.clone());
        let copied = Box::pin(server.copy(&self.spec(server))).await;
        copied.map_err(|failure| attributed(failure, &address))?;
        let installing = self.databases.iter().map(async |request| match self.exchange.work(&self.database(&request.roles.writer), &request.roles)? {
            Some(work) => queues::apply(server, request.share.object(), &work, None).await,
            None => Ok(()),
        });
        DeploymentError::settled(installing).await
    }

    fn address(&self) -> Address { self.stored.address() }
    fn database(&self, name: &str) -> continuity::Database { continuity::Database { instance: self.stored.name.clone().into(), name: name.to_owned() } }
    fn selected(&self) -> impl Iterator<Item = &DatabaseRequest<'request>> { self.databases.iter().filter(|request| request.is_selected) }

    fn owner(&self, subject: &Subject) -> Address {
        let owner = self.selected().find(|request| matches!(subject, Subject::Database(database) if request.share.object() == database));
        owner.map_or_else(|| self.address(), |request| request.share.owner.clone())
    }

    fn spec<'run>(&'run self, server: &Server<'run>) -> ServerSpec<'run> {
        let (InstanceRecord { name, instance }, docker) = (self.stored, server.administrator.container.map(|container| container.docker));
        let roles = || self.databases.iter().map(|request| &request.roles).chain(self.former.iter().map(|(_, roles)| roles));
        let clients = self.state.lent_logins(name).filter_map(|(object, lease, lent)| {
            let (Content::Database(database), Some(Credential::Database { login, reader, .. })) = (&object.content, &lent.credential) else { return None };
            let roles = roles().find(|roles| roles.writer == object.share)?;
            let issued = |login, principal| issued(login, principal, database);
            let principal = match lease.terms.access {
                Access::Read => Principal::Viewer(roles),
                Access::Write => Principal::Editor(roles),
            };
            Some(Client { login: issued(login, principal), reader: reader.as_ref().map(|reader| issued(reader, Principal::Viewer(roles))), demand: lease.demand().into() })
        });
        let served = self.databases.iter().flat_map(|request| request.roles.iter()).collect::<BTreeSet<_>>();
        let withdrawn = self.former.iter().filter(|(login, _)| instance.is_revoked(login));
        let withdrawn = withdrawn.flat_map(|(_, roles)| roles.iter().filter(move |role| roles.additional.iter().all(|relay| relay != role)));
        let own = instance.logins.iter().flat_map(|(role, login)| {
            let renewed = login.in_use().filter_map(logins::Credential::try_as_password_ref).filter(move |held| held.user != *role);
            renewed.map(move |held| issued(held, Principal::Role(role), &login.object))
        });
        ServerSpec {
            databases: self.databases.iter().map(|request| request.spec(docker, instance)).collect(),
            logins: self.queue_logins(&BTreeMap::new()),
            issued: own.collect(),
            clients: clients.collect(),
            credentials: instance.logins.iter().filter_map(|(role, login)| Some((role.as_str(), &*login.standby().try_as_password_ref()?.password))).collect(),
            recorded: &self.former,
            recorded_logins: recorded_principals(instance).collect(),
            revoked: recorded_principals(instance).filter(|login| instance.is_revoked(login) && !served.contains(login)).chain(withdrawn).collect(),
            retirement: self.retirement,
            ..
        }
    }

    fn refused(&self, refused: BTreeMap<Subject, PostgresError>, unreviewed: BTreeMap<&str, DeploymentError>) -> impl Iterator<Item = (Subject, DeploymentError)> {
        let refused = refused.into_iter().map(|(subject, failure)| (subject.clone(), attributed(failure, &self.owner(&subject))));
        refused.chain(unreviewed.into_iter().map(|(database, failure)| (Subject::Database(database.to_owned()), failure)))
    }

    async fn inspect<'run>(&'run self, server: &Server<'run>) -> Result<Inspection<'run>, DeploymentError> {
        let mut spec = self.spec(server);
        let observed = server.observe(&spec).await?;
        let (work, unreviewed) = self.queue_work(&observed);
        let returning = self.selected().filter(|request| observed.databases.contains_key(request.share.object()));
        let returning = returning.filter_map(|request| Some((request.share, request.schema?.returning()?)));
        let unfit = stream::iter(returning).filter_map(async |(share, version)| Some((share.object(), require_schema_version(server, &share.owner, share.object(), version).await.err()?)));
        spec.logins = self.queue_logins(&work);
        let unfit = unfit.collect::<Vec<_>>().await;
        Ok(Inspection { spec, observed, work, unreviewed: unreviewed.into_iter().chain(unfit).collect() })
    }

    async fn review(&self, server: &Server<'_>) -> Result<Review, DeploymentError> {
        let undrawn = SecretString::default();
        let Inspection { mut spec, observed, unreviewed, .. } = self.inspect(server).await?;
        self.databases.iter().flat_map(|request| request.roles.iter()).for_each(|role| _ = spec.credentials.entry(role).or_insert(&undrawn));
        let unevaluated = |request: &DatabaseRequest<'_>, observed: &LiveState| request.schema.filter(|_| !request.is_compatible && !observed.databases.contains_key(request.share.object()))?.files();
        let unevaluable = spec.databases.iter_mut().zip(&self.databases).filter(|(_, request)| unevaluated(request, &observed).is_some());
        unevaluable.for_each(|(database, request)| *database = request.spec(None, self.stored.instance));
        let mut plan = server.propose(&spec, observed).await;
        let refusals = mem::take(&mut plan.refused);
        let is_planned = |name: &str| !refusals.contains_key(&Subject::Database(name.to_owned())) && !unreviewed.contains_key(name);
        let reading = stream::iter(self.selected()).map(async |request| {
            let (owner, name) = (&request.share.owner, request.share.object());
            let judging = OptionFuture::from(is_planned(name).then(|| request.compatibility(server, &plan)));
            let extended = plan.observed.databases.get(name).filter(|found| !request.share.is_read() && !found.extensions.is_empty());
            let updates = plan.observed.extension_changes.get(name).map_or(&[][..], Vec::as_slice);
            let (judged, outdated) = tokio::join!(judging, OptionFuture::from(extended.map(|_| server.outdated_indexes(name, updates))));
            let observation = judged.as_ref().map(|judged| {
                let observation = match unevaluated(request, &plan.observed) {
                    Some(files) => {
                        let schema = observed::Schema::Unresolved { reason: "the selected PostgreSQL image is not running".to_owned(), first: Some(files) };
                        ResourceObservation { observed: Some(schema.into()), ..ObservedState::Absent.into() }
                    }
                    None => request.observation(&plan, judged.as_ref().ok().cloned().unwrap_or_default()),
                };
                let fields = observation.fields.into_iter().chain(request.login_fields(&plan, self.stored.instance)).collect();
                ResourceObservation { fields, ..observation }
            });
            let (outdated, uninspected) = outdated.transpose().map_or_else(|failure| (None, Some(failure)), |outdated| (outdated.flatten().map(|outdated| (name.to_owned(), outdated)), None));
            let failures = judged.and_then(Result::err).into_iter().chain(uninspected).map(|failure| Err(attributed(failure, owner)));
            (observation.map(Ok).into_iter().chain(failures).map(|finding| (owner.clone(), finding)).collect::<Vec<_>>(), outdated)
        });
        let (findings, outdated): (Vec<_>, Vec<_>) = reading.buffered(server.concurrency.get()).unzip().await;
        let refused = self.refused(refusals, unreviewed).map(|(subject, failure)| (self.owner(&subject), Err(failure)));
        Ok(Review { observed: plan.observed, findings: refused.chain(findings.into_iter().flatten()).collect(), outdated_indexes: outdated.into_iter().flatten().collect() })
    }
}

pub(crate) enum Reached<'target> {
    New,
    Serving { target: ServiceTarget<'target>, is_compatible: bool },
    Silent(&'static str),
}

#[derive(Default)]
pub(crate) struct Review {
    pub(crate) observed: LiveState,
    pub(crate) findings: Vec<(Address, Result<ResourceObservation, DeploymentError>)>,
    pub(crate) outdated_indexes: BTreeMap<String, OutdatedIndexes>,
}

impl Review {
    pub(crate) async fn of<P>(
        instance: &services::Instance<P>,
        exchange: &MessageExchange,
        inputs: &SchemaInputs,
        state: &Snapshot,
        includes: impl Fn(&Address) -> bool,
        reached: Reached<'_>,
    ) -> Result<Self, DeploymentError> {
        let shares = instance.shares.iter().map(|share| ShareRequest::new(share, inputs, includes(&share.owner) && !inputs.is_unread(&share.owner)));
        let shares = shares.collect::<Vec<_>>();
        DeploymentError::all(shares.iter().filter_map(ShareRequest::refusal).cloned())?;
        let databases = shares.iter().filter_map(|share| share.database(state)).collect::<Vec<_>>();
        if !databases.iter().any(|request| request.is_selected) {
            return Ok(Self::default());
        }
        let selected = databases.iter().filter(|request| request.is_selected).map(|request| (request.share.owner.clone(), request.schema));
        let findings = match reached {
            Reached::Serving { target, is_compatible } => {
                let retirement = if databases.iter().all(|request| request.is_selected) { Retirement::Due } else { Retirement::Deferred };
                let databases = databases.into_iter().map(|request| DatabaseRequest { is_compatible, ..request });
                let request = ServerRequest { retirement, ..ServerRequest::new(*target.stored, state, exchange, databases) };
                return Box::pin(request.review(&*target.postgres()?)).await;
            }
            Reached::Silent(reason) => selected.map(|(owner, _)| (owner, Ok(ResourceObservation::unread(reason.to_owned())))).collect(),
            Reached::New => selected.map(|(owner, schema)| (owner, Ok(schema.map_or_else(|| ObservedState::Absent.into(), SchemaInput::absent)))).collect(),
        };
        Ok(Self { findings, ..Self::default() })
    }
}

struct Inspection<'request> {
    spec: ServerSpec<'request>,
    observed: LiveState,
    work: BTreeMap<&'request str, QueueWork<'request>>,
    unreviewed: BTreeMap<&'request str, DeploymentError>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SETTINGS]

pub(crate) fn requested_extensions(declared: &BTreeSet<Extension>) -> BTreeMap<String, Option<String>> {
    declared.iter().map(|extension| (extension.name().to_owned(), extension.version().map(str::to_owned))).collect()
}

pub(crate) fn written(settings: &BTreeMap<String, SettingValue>) -> BTreeMap<String, String> { settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.to_string())).collect() }

pub(crate) fn configuration(installation: &Installation, settings: &BTreeMap<String, SettingValue>, memory: Option<Size>, storage: Storage) -> Result<Configuration, InvalidSettings> {
    Ok(Configuration { image: pinned(postgres_image(installation)), settings: installation.parameters(settings)?, memory: memory.map(|Size(bytes)| bytes), storage, .. })
}

pub(crate) fn invalid(instance: &Name) -> impl Fn(InvalidSettings) -> DeploymentError { move |source| DeploymentError::refused(instance, source) }

const fn part(change: &DatabaseChange<'_>) -> Option<&'static str> {
    match change {
        DatabaseChange::Transfer { .. } => Some("owner"),
        DatabaseChange::RefreshCollations => Some("collation"),
        DatabaseChange::UpdateExtensions { .. } => Some("extensions"),
        DatabaseChange::Grant { .. } => Some("privileges"),
        DatabaseChange::Configure(_) => Some("settings"),
        DatabaseChange::Create { .. } | DatabaseChange::Copy { .. } | DatabaseChange::InstallWalPositions | DatabaseChange::LimitTempFiles { .. } | DatabaseChange::RenewSessions => None,
    }
}

// --- [SERVERS]

impl<'target> ServiceTarget<'target> {
    pub(crate) fn postgres(self) -> Result<docker::Instance<'target>, DeploymentError> {
        let Self { docker, stored } = self;
        let PasswordLogin { user, password } = stored.administrator()?;
        let administrator = Connection { port: stored.port(PORT)?, user, password, .. };
        let server = Server { system: stored.instance.system(), ..server(administrator, Hosting::SelfHosted, docker.concurrency) };
        let container = Container { docker, name: stored.name.as_ref(), .. };
        Ok(stored.member.directory.as_deref().map_or(container, |data_directory| Container { data_directory, ..container }).server(server))
    }

    pub(super) fn administration(self) -> Result<Administration<'target>, DeploymentError> { Ok(Administration { server: *self.postgres()?, hosted: None }) }
}

pub(crate) const fn server(administrator: Connection<'_>, hosting: Hosting, concurrency: NonZero<usize>) -> Server<'_> {
    Server { administrator, hosting, owner: "zirbana", reserved_schemas: &[SCHEMA], concurrency, .. }
}

pub(super) async fn require_schema_version(server: &Server<'_>, owner: &Address, database: &str, version: &str) -> Result<(), DeploymentError> {
    let refuse = |reason: String| Err(Site::from(owner.clone()).keys(&["postgres", "structure"]).refuse(reason).into());
    let answers = server.schema_compatibility(database, &BTreeSet::from([version.to_owned()])).await?;
    answers.into_values().try_for_each(|answer| match answer {
        Compatibility::Compatible { .. } => Ok(()),
        Compatibility::Unrecorded => refuse(format!("the database has no record of the schema {version} that this release declared")),
        Compatibility::Incompatible(obstacles) => refuse(format!("this release no longer works with the database: {}", obstacles.iter().format(", "))),
    })
}

pub(super) fn attributed(failure: PostgresError, owner: &Address) -> DeploymentError {
    let (field, refusal, remedy) = match failure {
        PostgresError::Independent(failures) => return failures.into_nonempty_iter().map(|cause| attributed(cause, owner)).collect::<NEVec<_>>().into(),
        refusal @ PostgresError::Refusal { subject: Subject::Database(_), reason: Refusal::Connections { .. } } => ("limits", refusal, ""),
        refusal @ PostgresError::Refusal { reason: Refusal::SchemaManagement, .. } => ("structure", refusal, ""),
        refusal @ PostgresError::Refusal { reason: Refusal::SchemaStatement { effect: Effect::Rows, .. }, .. } => ("structure", refusal, ". Run it from a process whose `run` is `release` or `seed`"),
        refusal @ PostgresError::Refusal { reason: Refusal::SchemaStatement { effect: Effect::Privileges, .. }, .. } => ("structure", refusal, ". The roles of the database get theirs from Zirbana"),
        refusal @ PostgresError::Refusal { reason: Refusal::SchemaStatement { effect: Effect::Settings, .. }, .. } => ("structure", refusal, ". State those of the database in its `settings`"),
        failure => return failure.into(),
    };
    Site::from(owner.clone()).keys(&["postgres", field]).refuse(format!("{refusal}{remedy}")).into()
}

// --- [RECORDS]

pub(crate) fn former_administrator(record: &Instance) -> Option<(String, SecretString)> {
    let PasswordLogin { user, password } = record.administrator.as_ref()?.overlapping()?.try_as_password_ref()?;
    Some((user.clone(), SecretString::clone(password)))
}

pub(crate) fn recorded_databases(record: &Instance) -> impl Iterator<Item = &str> {
    let issued = record.logins.keys().filter(move |login| record.logins.contains_key(&engine_role(login, EngineRole::Reader)));
    record.shares().map(|(database, _)| database).chain(issued.map(String::as_str)).unique()
}

pub(crate) fn recorded_principals(record: &Instance) -> impl Iterator<Item = &str> {
    let related = recorded_databases(record).flat_map(|database| role_names(database).iter().map(str::to_owned).collect::<Vec<_>>()).collect::<BTreeSet<_>>();
    record.logins.keys().filter(move |login| !related.contains(*login)).map(String::as_str)
}

pub(crate) fn recorded_names(record: &Instance) -> impl Iterator<Item = &str> { recorded_databases(record).chain(recorded_principals(record)) }

fn poolers(record: &Instance) -> u32 { u32::try_from(record.poolers.len()).unwrap_or(u32::MAX) }

fn issued<'spec>(PasswordLogin { user, password }: &'spec PasswordLogin, principal: Principal<'spec>, database: &'spec str) -> IssuedLogin<'spec> {
    IssuedLogin { user, principal, password, database }
}

// --- [REMOVAL]

pub(crate) async fn discard(server: &Administration<'_>, record: &Instance, names: &BTreeSet<&str>) -> Result<(), DeploymentError> {
    let (databases, recorded_logins) = departing(record, names);
    let users = databases.iter().flat_map(|(_, roles)| roles.iter()).chain(recorded_logins.iter().copied());
    server.close_pools(users).await?;
    Ok(server.drop_databases(&ServerSpec { recorded: &databases, recorded_logins, .. }).await?)
}

fn departing<'record>(record: &'record Instance, names: &BTreeSet<&str>) -> (Vec<(String, RoleNames)>, Vec<&'record str>) {
    let is_last = recorded_databases(record).all(|recorded| names.contains(recorded));
    (names.iter().map(|&name| (name.to_owned(), record.database_roles(name))).collect(), recorded_principals(record).filter(|_| is_last).collect())
}
