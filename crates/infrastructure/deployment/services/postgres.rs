use core::{future::ready, mem, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools, chain};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::SecretString;
use zirbana::grant::Access;
use zirbana::reference::{Address, Origin};
use zirbana::resource::postgres::{Extension, Limits, Structure};
use zirbana::values::SettingValue;
use zirbana::{errors::Site, names::Name, quantities::Size};
use zirbana_placement::catalog::{Generated, postgres_image};
use zirbana_placement::postgres::{EngineRole, engine_role, role_names};
use zirbana_placement::services::{self, Share, ShareKind};
use zirbana_postgres::databases::{Acquisition, Applied, Database, DatabaseChange, DatabasePlan, Effect, LiveState, Refusal, Retirement, SchemaState, Subject};
use zirbana_postgres::docker::{self, Configuration, Container, Storage};
use zirbana_postgres::hazards::HazardKind;
use zirbana_postgres::installation::{ADMINISTRATOR, Installation, InvalidSettings, POOLER_PORT, PORT, RoleNames};
use zirbana_postgres::pgbouncer::PoolerLimits;
use zirbana_postgres::{Connection, DatabaseSpec, Demand, Hosting, PostgresError, Server, ServerPlan, ServerSpec};
use zirbana_postgres::{
    roles::connection_limits::ConnectionLimits,
    roles::{Client, IssuedLogin, LoginState, OpenTransactions, PoolerChanges, Principal, Role},
    schema::catalog::Compatibility,
    schema::execution::{self, Approved, Progress, Proposal},
};
use zirbana_provisioning::desired::ObservedState;
use zirbana_state::exchange::{self, Task};

use self::indexes::OutdatedIndexes;
use self::queues::exchange::MessageExchange;
use self::queues::{QueueWork, SCHEMA};
use self::schemas::{SchemaInput, SchemaInputs};
use super::{Administration, Reconciled, ServiceTarget, ShareRequest, conclude};
use crate::changes::comparison::{Field, Reading, fields};
use crate::changes::observation::ResourceObservation;
use crate::containers::pinned;
use crate::operator::{Claimed, Context};
use crate::state::Snapshot;
use crate::state::grants::{Backends, Content, Credential, Login};
use crate::state::record::{self, Credentials, Instance, InstanceRecord};
use crate::state::work::continuity;
use crate::state::work::databases;
use crate::state::work::observed;
use crate::{DeploymentError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod indexes;
pub(crate) mod maintenance;
pub(crate) mod queues;
pub(crate) mod schemas;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const RESERVED_SCHEMAS: &[&str] = &[SCHEMA];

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
    pub(super) is_selected: bool,
    pub(super) schema: Option<&'request SchemaInput>,
    pub(super) needed_versions: BTreeSet<String>,
    pub(super) former_versions: BTreeSet<String>,
}

impl<'request> DatabaseRequest<'request> {
    pub(super) fn new(share: &'request Share, state: &'request Snapshot) -> Option<Self> {
        let ShareKind::Database { extensions, settings, limits, structure, .. } = &share.kind else { return None };
        let mut roles = role_names(&share.native_name);
        roles.additional.extend(queues::producers(share).map(|sender| sender.role.clone()));
        Some(Self {
            share,
            recorded: state.work_of(&share.owner),
            roles,
            extensions: requested_extensions(extensions),
            settings: written(settings),
            limits: *limits,
            is_selected: true,
            schema: None,
            needed_versions: structure.as_ref().map_or_default(|_| schemas::needed(state, &share.owner)),
            former_versions: structure.as_ref().map_or_default(|_| schemas::former(state, &share.owner)),
        })
    }

    fn spec<'run>(&'run self, container: Option<Container<'run>>, record: &Instance) -> DatabaseSpec<'run> {
        let (replicas, Limits { reserved_connections, temp_files, .. }) = (self.share.replicas, self.limits);
        let surge = self.recorded.map_or(replicas, |former| former.replicas.max(replicas));
        DatabaseSpec {
            name: self.share.object(),
            acquisition: match (self.is_selected, &self.share.origin) {
                (false, _) => Acquisition::Retain { schema: self.structure().is_some() },
                (true, Origin::Create) => Acquisition::Create,
                (true, Origin::Adopt { .. }) => Acquisition::Adopt,
                (true, Origin::Existing(_)) => Acquisition::Read,
            },
            roles: &self.roles,
            extensions: &self.extensions,
            settings: &self.settings,
            schema: self.schema.and_then(|input| input.desired(container, &self.needed_versions, &self.former_versions)),
            demand: Demand { replicas, surge, reserved_connections, poolers: poolers(record), direct_readers: record.poolers.is_empty() },
            temp_files,
            ..
        }
    }

    const fn structure(&self) -> Option<&'request Structure> { if let ShareKind::Database { structure, .. } = &self.share.kind { structure.as_ref() } else { None } }

    // --- [REVIEW]

    async fn compatibility(&self, server: &Server<'_>, plan: &ServerPlan<'_>) -> Result<BTreeMap<String, Compatibility>, PostgresError> {
        let name = self.share.object();
        let versions = self.needed_versions.iter().chain(self.schema.and_then(SchemaInput::returning)).cloned().collect::<BTreeSet<_>>();
        match plan.databases.get(name).and_then(|planned| planned.schema.as_ref()) {
            Some(approved) => Ok(approved.compatibility.clone()),
            None if versions.is_empty() || !plan.observed.databases.contains_key(name) => Ok(BTreeMap::new()),
            None => server.schema_compatibility(name, &versions).await,
        }
    }

    async fn outdated_indexes(&self, server: &Server<'_>, observed: &LiveState) -> Result<Option<(String, OutdatedIndexes)>, PostgresError> {
        let name = self.share.object();
        let is_extended = !self.share.is_read() && observed.databases.get(name).is_some_and(|found| !found.extensions.is_empty());
        let reading = is_extended.then(|| OutdatedIndexes::read(server, name, observed.extension_changes.get(name).map_or(&[][..], Vec::as_slice)));
        Ok(OptionFuture::from(reading).await.transpose()?.flatten().map(|outdated| (name.to_owned(), outdated)))
    }

    fn schema_review(&self, found: Option<&Database>, is_created: bool, proposal: Option<&Approved>) -> Option<observed::Schema> {
        let captured = self.schema.and_then(SchemaInput::captured);
        let reviewed = captured.and_then(|captured| captured.reviewed.as_deref());
        let Some(proposal) = proposal else {
            let pending = captured.filter(|_| reviewed.is_some_and(|reviewed| *reviewed != execution::Review::Unchanged));
            let is_settled = pending.zip(found).is_some_and(|(captured, found)| found.schema.has_version(&captured.declared().digest()));
            return is_settled.then_some(observed::Schema::Settled);
        };
        let is_empty = found.is_some_and(|found| matches!(found.schema, SchemaState::Empty | SchemaState::Pending));
        let is_first = is_created || self.share.origin == Origin::Create && is_empty && reviewed == Some(&execution::Review::Files);
        let exposes = proposal.hazards.iter().any(|hazard| hazard.kind == HazardKind::ExposeRows);
        Some(observed::Schema::Changes {
            first: self.schema.filter(|_| is_first).and_then(SchemaInput::files),
            readers: exposes.then(|| self.roles.runtime().map(str::to_owned).into()),
            preparation: Vec::new(),
            limitations: proposal.limitations.iter().map(ToString::to_string).collect(),
            change: Some(Box::new(Proposal::clone(proposal))),
        })
    }

    fn observation(&self, plan: &ServerPlan<'_>, compatibility: BTreeMap<String, Compatibility>) -> ResourceObservation {
        let (name, ServerPlan { observed, limits, .. }) = (self.share.object(), plan);
        let (found, planned) = (observed.databases.get(name), plan.databases.get(name));
        let managed = planned.filter(|_| !self.share.is_read());
        let is_created = managed.is_some_and(DatabasePlan::is_created);
        let proposal = managed.and_then(|managed| managed.schema.as_ref()).filter(|proposal| proposal.has_changes());
        let schema = self.schema_review(found, is_created, proposal);
        let crowded = self.roles.runtime().into_iter().filter_map(|login| Some(format!("{} as `{login}`", limits.unserved.get(login)?))).collect::<Vec<_>>();
        let raised = crowded.first().map(|_| format!("`max_connections` of {} gives every copy its own", limits.required));
        let unserved = crowded.into_iter().chain(raised).collect();
        if is_created {
            return ResourceObservation::of_database(ObservedState::Absent, observed::Database { schema, unserved, ..observed::Database::default() });
        }
        let changes = managed.map_or(&[][..], |managed| managed.changes.as_slice());
        let returning = changes.iter().filter(|_| matches!(self.schema, Some(SchemaInput::Applied { .. })));
        let logins = plan.client_changes(name).map(|(user, changes)| (user.to_owned(), changes.iter().map(ToString::to_string).collect())).collect::<BTreeMap<_, _>>();
        let gains_access = planned.is_some_and(|planned| planned.readers.contains(&&self.roles));
        let others = [("privileges", gains_access), ("schema", proposal.is_some()), ("logins", !logins.is_empty())];
        let parts = changes.iter().filter_map(part).chain(others.into_iter().filter_map(|(part, is_changed)| is_changed.then_some(part)));
        let state = ObservedState::from(parts.map(str::to_owned).collect::<BTreeSet<_>>());
        let database = observed::Database {
            schema,
            compatibility,
            unserved,
            settings: returning.clone().find_map(|change| if let DatabaseChange::Configure(settings) = change { Some(settings.declared.clone()) } else { None }),
            extensions: returning.clone().find_map(|change| if let DatabaseChange::UpdateExtensions { extensions, .. } = change { Some((*extensions).clone()) } else { None }),
            former_owners: changes.iter().find_map(|change| if let DatabaseChange::Grant { former_owners, .. } = change { former_owners.clone() } else { None }).unwrap_or_default(),
            logins,
        };
        let catalog = proposal.and_then(|proposal| {
            let recorded = found.filter(|found| found.schema.has_version(&proposal.version)).map(|_| &proposal.target);
            Field::of("schema.catalog", &proposal.target, recorded, &proposal.live)
        });
        let is_upgraded = observed.extension_changes.get(name).into_iter().flatten().any(|change| change.installed.is_some());
        ResourceObservation::of_database(state, database).with_effects(self.structure(), is_upgraded).with_fields(found.map_or_default(|found| self.drift(found)).into_iter().chain(catalog))
    }

    // --- [DRIFT]

    fn drift(&self, found: &Database) -> Vec<Field> {
        let former = self.recorded.and_then(|former| {
            let ShareKind::Database { extensions, settings, structure, .. } = &former.kind else { return None };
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
            let login = stored.credentials.logins.get(role);
            let issued = login.map(|login| (role, "issued", login.user.as_str(), true, Some(limit)));
            issued.into_iter().chain([(role, login.map_or("principal", |_| "standby"), role, stored.shares.contains_key(role), None)])
        });
        let compared = identities.map(move |(role, identity, user, is_recorded, connection_limit)| {
            let declared = Role { login: LoginState::Active, connection_limit, .. };
            let expected = |expected: Reading| [expected.clone(), if is_recorded { expected } else { Reading::Unknown }];
            let unusable = |observed: Reading| {
                let [declared, recorded] = expected(Reading::known(Some(declared.login)));
                Field::compared(format!("roles.{role}.{identity}.login"), [declared, recorded, observed]).into_iter().collect()
            };
            match plan.observed.roles.get(user) {
                None => unusable(Reading::Absent),
                Some(Err(_)) => unusable(Reading::known(Some("foreign"))),
                Some(Ok(observed)) => {
                    let [declared, recorded] = expected(Reading::known(Some(&declared)));
                    let observed = Role { connection_limit: connection_limit.and(observed.connection_limit), ..observed.clone() };
                    fields(&format!("roles.{role}.{identity}"), [declared, recorded, Reading::known(Some(observed))])
                }
            }
        });
        compared.flatten()
    }
}

// --- [SERVERS]

pub(crate) struct ServerRequest<'request> {
    pub(super) stored: InstanceRecord<'request>,
    pub(super) state: &'request Snapshot,
    pub(super) databases: Vec<DatabaseRequest<'request>>,
    exchange: &'request MessageExchange,
    former: Vec<(String, RoleNames)>,
    is_compatible: bool,
}

struct Inspection<'request> {
    spec: ServerSpec<'request>,
    observed: LiveState,
    work: BTreeMap<&'request str, QueueWork<'request>>,
    unreviewed: BTreeMap<&'request str, DeploymentError>,
}

impl<'request> ServerRequest<'request> {
    pub(super) fn new(stored: InstanceRecord<'request>, state: &'request Snapshot, exchange: &'request MessageExchange, databases: impl IntoIterator<Item = DatabaseRequest<'request>>) -> Self {
        let databases = databases.into_iter().collect::<Vec<_>>();
        let declared = databases.iter().map(|request| request.roles.writer.as_str()).collect::<BTreeSet<_>>();
        let former = recorded_databases(stored.instance).filter(|login| !declared.contains(login)).map(|login| (login.to_owned(), role_names(login))).collect();
        Self { stored, state, databases, exchange, former, is_compatible: true }
    }

    pub(crate) fn retaining(stored: InstanceRecord<'request>, state: &'request Snapshot, exchange: &'request MessageExchange, shares: &'request [Share]) -> Self {
        Self::new(stored, state, exchange, shares.iter().filter_map(|share| Some(DatabaseRequest { is_selected: false, ..DatabaseRequest::new(share, state)? })))
    }

    fn address(&self) -> Address { self.stored.instance.address(self.stored.name) }

    fn database(&self, name: &str) -> continuity::Database { continuity::Database { instance: self.stored.name.clone().into(), name: name.to_owned() } }

    fn selected(&self) -> impl Iterator<Item = &DatabaseRequest<'request>> { self.databases.iter().filter(|request| request.is_selected) }

    // --- [SPECIFICATION]

    fn spec<'run>(&'run self, container: Option<Container<'run>>, work: &BTreeMap<&str, QueueWork<'run>>, retirement: Retirement) -> ServerSpec<'run> {
        let InstanceRecord { name, instance } = self.stored;
        let Credentials { logins, overlapping_logins, revoked, .. } = &instance.credentials;
        let roles = || self.databases.iter().map(|request| &request.roles).chain(self.former.iter().map(|(_, roles)| roles));
        let clients = self.state.lent_logins(name).filter_map(|(object, lease, lent)| {
            let (Content::Database(database), Some(Credential::Database { login, reader, .. })) = (&object.content, &lent.credential) else { return None };
            let roles = roles().find(|roles| roles.writer == object.share)?;
            let issued = |login: &'run Login, principal| IssuedLogin { user: &login.user, principal, password: &login.password, database };
            let principal = match lease.terms.access {
                Access::Read => Principal::Viewer(roles),
                Access::Write => Principal::Editor(roles),
            };
            Some(Client { login: issued(login, principal), reader: reader.as_ref().map(|reader| issued(reader, Principal::Viewer(roles))), demand: lease.demand().into() })
        });
        ServerSpec {
            databases: self.databases.iter().map(|request| request.spec(container, instance)).collect(),
            logins: self.queue_logins(work),
            issued: logins.iter().chain(overlapping_logins).map(|(principal, login)| login.issued(principal)).collect(),
            clients: clients.collect(),
            credentials: instance.shares.keys().filter_map(|role| Some((role.as_str(), instance.share_secret(role, Generated::Password)?))).collect(),
            recorded: &self.former,
            recorded_logins: recorded_principals(instance).collect(),
            revoked,
            retirement,
            ..
        }
    }

    async fn inspect<'run>(&'run self, server: &Server<'run>, retirement: Retirement) -> Result<Inspection<'run>, DeploymentError> {
        let mut spec = self.spec(server.container, &BTreeMap::new(), retirement);
        if !self.is_compatible {
            spec.databases.iter_mut().for_each(|database| database.extensions = const { &BTreeMap::new() });
        }
        let observed = server.observe(&spec).await?;
        let (work, unreviewed) = self.queue_work(&observed);
        let returning = self.selected().filter(|request| observed.databases.contains_key(request.share.object()));
        let returning = returning.filter_map(|request| Some((request.share, request.schema?.returning()?)));
        let unfit = stream::iter(returning).then(async |(share, version)| Some((share.object(), unfit_version(server, &share.owner, share.object(), version).await?)));
        let unfit = unfit.filter_map(ready).collect::<Vec<_>>().await;
        spec.logins = self.queue_logins(&work);
        Ok(Inspection { spec, observed, work, unreviewed: unreviewed.into_iter().chain(unfit).collect() })
    }

    // --- [CONNECTIONS]

    fn pooler(&self, limits: &ConnectionLimits<'_>) -> PoolerLimits {
        let senders = self.databases.iter().flat_map(|request| queues::producers(request.share)).map(|sender| sender.role.as_str());
        let served = self.databases.iter().map(|request| request.roles.writer.as_str()).chain(senders).collect::<BTreeSet<_>>();
        limits.pooler(|consumer| served.contains(consumer))
    }

    async fn limits<T>(&self, server: &Server<'_>, read: impl FnOnce(&ConnectionLimits<'_>) -> T) -> Result<T, DeploymentError> {
        let Inspection { spec, observed, .. } = self.inspect(server, Retirement::Deferred).await?;
        Ok(read(&ConnectionLimits::divide(&spec, observed.capacity, server.concurrency)))
    }

    pub(crate) async fn pool_sizes(&self, server: &Server<'_>) -> Result<BTreeMap<String, u64>, DeploymentError> {
        self.limits(server, |limits| limits.pooled.iter().map(|(login, size)| ((*login).to_owned(), *size)).collect()).await
    }

    pub(crate) async fn pooled(&self, server: &Server<'_>) -> Result<(PoolerLimits, BTreeMap<String, SecretString>), DeploymentError> {
        let limits = self.limits(server, |limits| self.pooler(limits)).await?;
        let logins = server.login_secrets(&limits.users.keys().map(String::as_str).collect::<Vec<_>>()).await?;
        Ok((limits, logins))
    }

    // --- [COPIES]

    pub(super) async fn copy(&self, server: &Server<'_>) -> Result<(), DeploymentError> {
        let address = self.databases.iter().exactly_one().map_or_else(|_| self.address(), |request| request.share.owner.clone());
        let copied = Box::pin(server.copy(&self.spec(server.container, &BTreeMap::new(), Retirement::Deferred))).await;
        copied.map_err(|failure| attributed(failure, &address))?;
        let installing = self.databases.iter().map(async |request| match self.exchange.work(&self.database(&request.roles.writer), &request.roles)? {
            Some(work) => queues::apply(server, request.share.object(), &work, None).await,
            None => Ok(()),
        });
        DeploymentError::all(join_all(installing).await.into_iter().filter_map(Result::err))
    }

    // --- [REVIEW]

    async fn review(&self, server: &Server<'_>) -> Result<Review, DeploymentError> {
        let undrawn = SecretString::default();
        let retirement = if self.databases.iter().all(|request| request.is_selected) { Retirement::Due } else { Retirement::Deferred };
        let Inspection { mut spec, observed, unreviewed, .. } = self.inspect(server, retirement).await?;
        self.databases.iter().flat_map(|request| request.roles.iter()).for_each(|role| _ = spec.credentials.entry(role).or_insert(&undrawn));
        let unevaluated = |request: &DatabaseRequest<'_>, observed: &LiveState| request.schema.filter(|_| !self.is_compatible && !observed.databases.contains_key(request.share.object()))?.files();
        spec.databases.iter_mut().zip(&self.databases).filter(|(_, request)| unevaluated(request, &observed).is_some()).for_each(|(database, _)| database.schema = None);
        let mut plan = server.plan(&spec, observed).await;
        let refusals = mem::take(&mut plan.refused);
        let is_planned = |name: &str| !refusals.contains_key(&Subject::Database(name.to_owned())) && !unreviewed.contains_key(name);
        let reading = stream::iter(self.selected()).map(async |request| {
            let owner = &request.share.owner;
            let judging = OptionFuture::from(is_planned(request.share.object()).then(|| request.compatibility(server, &plan)));
            let (judged, outdated) = tokio::join!(judging, request.outdated_indexes(server, &plan.observed));
            let (compatibility, unjudged) = judged.transpose().map_or_else(|failure| (Some(BTreeMap::new()), Some(failure)), |judged| (judged, None));
            let (outdated, uninspected) = outdated.map_or_else(|failure| (None, Some(failure)), |outdated| (outdated, None));
            let observation = compatibility.map(|compatibility| {
                let observation = match unevaluated(request, &plan.observed) {
                    Some(files) => {
                        let schema = observed::Schema::Unresolved { reason: "the selected PostgreSQL image is not running".to_owned(), first: Some(files) };
                        ResourceObservation { observed: Some(schema.into()), ..ObservedState::Absent.into() }
                    }
                    None => request.observation(&plan, compatibility),
                };
                let fields = observation.fields.into_values().flatten().chain(request.login_fields(&plan, self.stored.instance)).collect();
                (owner.clone(), ResourceObservation { fields: BTreeMap::from([(None, fields)]), ..observation })
            });
            let failures = unjudged.into_iter().chain(uninspected).map(|failure| (owner.clone(), attributed(failure, owner)));
            (observation, outdated, failures.collect::<Vec<_>>())
        });
        let (observations, outdated, unread): (Vec<_>, Vec<_>, Vec<_>) = reading.buffered(server.concurrency.get()).collect::<Vec<_>>().await.into_iter().multiunzip();
        let owner = |database: &str| self.selected().find(|request| request.share.object() == database).map_or_else(|| self.address(), |request| request.share.owner.clone());
        let refused = refusals.into_iter().map(|(subject, failure)| {
            let address = match &subject {
                Subject::Database(database) => owner(database),
                Subject::Role(_) | Subject::Pooler => self.address(),
            };
            let failure = attributed(failure, &address);
            (address, failure)
        });
        let unreviewed = unreviewed.into_iter().map(|(database, failure)| (owner(database), failure));
        Ok(Review {
            observed: plan.observed,
            observations: observations.into_iter().flatten().collect(),
            outdated_indexes: outdated.into_iter().flatten().collect(),
            failures: chain!(refused, unread.into_iter().flatten(), unreviewed).collect(),
        })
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
    pub(crate) observations: BTreeMap<Address, ResourceObservation>,
    pub(crate) outdated_indexes: BTreeMap<String, OutdatedIndexes>,
    pub(crate) failures: Vec<(Address, DeploymentError)>,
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
        let shares = instance.shares.iter().map(|share| ShareRequest::new(instance.name(), share, inputs, includes(&share.owner) && !inputs.is_unread(&share.owner)));
        let shares = shares.collect::<Result<Vec<_>, _>>()?;
        let databases = shares.iter().filter_map(|share| share.database(state)).collect::<Vec<_>>();
        if !databases.iter().any(|request| request.is_selected) {
            return Ok(Self::default());
        }
        let silent = match reached {
            Reached::Serving { target, is_compatible } => {
                let (server, request) = (target.postgres()?, ServerRequest { is_compatible, ..ServerRequest::new(*target.stored, state, exchange, databases) });
                return Box::pin(request.review(&server)).await;
            }
            Reached::Silent(reason) => Some(reason),
            Reached::New => None,
        };
        let observe = |request: &DatabaseRequest<'_>| match silent {
            Some(reason) => ResourceObservation::unread(reason.to_owned()),
            None => request.schema.map_or_else(|| ObservedState::Absent.into(), SchemaInput::absent),
        };
        let observations = databases.iter().filter(|request| request.is_selected).map(|request| (request.share.owner.clone(), observe(request))).collect();
        Ok(Self { observations, ..Self::default() })
    }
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

pub(crate) fn invalid(instance: &Name) -> impl Fn(InvalidSettings) -> DeploymentError { move |source| DeploymentError::Unsupported { target: instance.clone(), reason: source.to_string() } }

const fn part(change: &DatabaseChange<'_>) -> Option<&'static str> {
    match change {
        DatabaseChange::Transfer { .. } => Some("owner"),
        DatabaseChange::RefreshCollations => Some("collation"),
        DatabaseChange::UpdateExtensions { .. } => Some("extensions"),
        DatabaseChange::Grant { .. } => Some("privileges"),
        DatabaseChange::Configure(_) => Some("settings"),
        DatabaseChange::Create { .. } | DatabaseChange::Copy { .. } | DatabaseChange::InstallWalPositions | DatabaseChange::LimitTempFiles { .. } => None,
    }
}

// --- [SERVERS]

impl<'target> ServiceTarget<'target> {
    pub(crate) fn postgres(self) -> Result<docker::Instance<'target>, RecordError> {
        let Self { docker, stored } = self;
        let (user, password) = stored.administrator(ADMINISTRATOR)?;
        let hosting = Hosting::SelfHosted { pooler: stored.member.ports.get(&POOLER_PORT).copied() };
        let server =
            Server { system: stored.instance.cluster().and_then(|cluster| cluster.system), ..server(Connection { port: stored.port(PORT)?, user, password, .. }, hosting, docker.concurrency) };
        let container = Container { docker, name: stored.name.as_ref(), .. };
        Ok(stored.member.directory.as_deref().map_or(container, |data_directory| Container { data_directory, ..container }).server(server))
    }
}

pub(crate) const fn server(administrator: Connection<'_>, hosting: Hosting, concurrency: NonZero<usize>) -> Server<'_> {
    Server { administrator, hosting, owner: "zirbana", reserved_schemas: RESERVED_SCHEMAS, concurrency, .. }
}

pub(super) async fn unfit_version(server: &Server<'_>, owner: &Address, database: &str, version: &str) -> Option<DeploymentError> {
    let refuse = |reason: String| Site::from(owner.clone()).keys(&["postgres", "structure"]).refuse(reason).into();
    match server.schema_compatibility(database, &BTreeSet::from([version.to_owned()])).await {
        Err(failure) => Some(failure.into()),
        Ok(answers) => answers.into_values().find_map(|answer| match answer {
            Compatibility::Compatible { .. } => None,
            Compatibility::Unrecorded => Some(refuse(format!("the database has no record of the schema {version} that this release declared"))),
            Compatibility::Incompatible(obstacles) => Some(refuse(format!("this release no longer works with the database: {}", obstacles.iter().format(", ")))),
        }),
    }
}

pub(super) fn attributed(failure: PostgresError, owner: &Address) -> DeploymentError {
    let at = |field: &str| Site::from(owner.clone()).keys(&["postgres", field]);
    match failure {
        PostgresError::Independent(failures) => failures.into_nonempty_iter().map(|cause| attributed(cause, owner)).collect::<NEVec<_>>().into(),
        PostgresError::Refusal { subject: Subject::Database(_), reason: Refusal::Connections { available } } =>
            at("limits").refuse(format!("asks for more connections than its server has left, which gives {available} to every replica of it")).into(),
        refusal @ PostgresError::Refusal { reason: Refusal::SchemaManagement, .. } => at("structure").refuse(refusal.to_string()).into(),
        PostgresError::Refusal { reason: Refusal::SchemaFile { path }, .. } =>
            at("structure").refuse(format!("`{}` is no `.sql` file at the top of the folder, and nothing else runs", path.display())).into(),
        PostgresError::Refusal { reason: Refusal::SchemaStatement { path, statement, effect }, .. } => {
            let instead = match effect {
                Effect::Rows => "changes rows, where a schema has none. Run it from a process whose `run` is `release` or `seed`",
                Effect::Privileges => "changes privileges, where the roles of the database get theirs from Zirbana",
                Effect::Settings => "changes settings, where those of the database stand in its `settings`",
            };
            at("structure").refuse(format!("`{statement}` in `{}` {instead}", path.display())).into()
        }
        failure => failure.into(),
    }
}

// --- [RECORDS]

pub(crate) fn former_administrator(record: &Instance) -> Option<(String, SecretString)> {
    record.credentials.former_administrator.as_ref().map(|record::Login { user, password, .. }| (user.clone(), password.clone()))
}

fn poolers(record: &Instance) -> u32 { u32::try_from(record.poolers.len()).unwrap_or(u32::MAX).max(1) }

pub(crate) fn recorded_databases(record: &Instance) -> impl Iterator<Item = &str> {
    let owned = record.ownership.iter().flat_map(|owner| owner.shares.keys());
    let issued = record.shares.keys().filter(move |login| record.shares.contains_key(&engine_role(login, EngineRole::Reader)));
    owned.chain(issued).map(String::as_str).unique()
}

pub(crate) fn recorded_principals(record: &Instance) -> impl Iterator<Item = &str> {
    let related = recorded_databases(record).flat_map(|database| role_names(database).iter().map(str::to_owned).collect::<Vec<_>>()).collect::<BTreeSet<_>>();
    let aliases = record.credentials.logins.keys().chain(record.credentials.overlapping_logins.keys());
    record.shares.keys().chain(aliases).filter(move |login| !related.contains(*login)).map(String::as_str).unique()
}

// --- [REMOVAL]

pub(crate) fn departing<'record>(record: &'record Instance, names: &BTreeSet<&str>) -> (Vec<(String, RoleNames)>, Vec<&'record str>) {
    let is_last = recorded_databases(record).all(|recorded| names.contains(recorded));
    (names.iter().map(|&name| (name.to_owned(), record.database_roles(name))).collect(), recorded_principals(record).filter(|_| is_last).collect())
}

pub(crate) async fn discard(server: &Server<'_>, record: &Instance, names: &BTreeSet<&str>) -> Result<(), DeploymentError> {
    let (databases, recorded_logins) = departing(record, names);
    Ok(server.drop_databases(&ServerSpec { recorded: &databases, recorded_logins, .. }).await?)
}

// --- [CHANGES]

impl Claimed<'_, Context<'_>> {
    async fn apply_plan<E: From<PostgresError>>(
        &self,
        server: &Server<'_>,
        request: &ServerRequest<'_>,
        limits: &ConnectionLimits<'_>,
        applying: impl Future<Output = Applied<E>>,
        follows: bool,
    ) -> Result<Applied<E>, DeploymentError> {
        let changing = async {
            let Applied { poolers, failures } = applying.await;
            let (present, later) = if follows { (poolers, PoolerChanges::default()) } else { (PoolerChanges::default(), poolers) };
            let unfollowed = server.follow(present).await.err().map(|failure| (Subject::Pooler, failure.into()));
            Ok(Applied { poolers: later, failures: chain!(unfollowed, failures).collect() })
        };
        let applied = Box::pin(self.divide_routers(request.state, request.stored, &request.pooler(limits), changing)).await?;
        let copies = request.databases.iter().filter_map(|request| Some((request.share.owner.clone(), usize::try_from(*limits.copies.get(request.roles.writer.as_str())?).unwrap_or(usize::MAX))));
        self.claim.record_copies(request.stored.name, &copies.collect()).await?;
        Ok(applied)
    }

    pub(crate) async fn divide_connections(&self, server: &Server<'_>, request: &ServerRequest<'_>) -> Result<(PoolerLimits, BTreeMap<String, SecretString>), DeploymentError> {
        let Inspection { spec, observed, .. } = request.inspect(server, Retirement::Deferred).await?;
        let plan = server.plan(&spec, observed).await;
        let Applied { failures, .. } = self.apply_plan(server, request, &plan.limits, server.apply(&plan), true).await?;
        DeploymentError::all(failures.into_values().map(DeploymentError::from))?;
        request.pooled(server).await
    }

    pub(super) async fn reconcile_databases(
        &self,
        server: &Server<'_>,
        request: &ServerRequest<'_>,
        retires: bool,
        allot: impl AsyncFnOnce(&BTreeMap<&str, u64>) -> Result<BTreeMap<String, u64>, DeploymentError>,
        open: impl AsyncFn(&DatabaseRequest<'_>, Option<u64>) -> Result<(), DeploymentError>,
        settled: Option<&impl Fn(&Address, Result<(), DeploymentError>)>,
    ) -> Result<Reconciled, DeploymentError> {
        let own = request.address();
        let Inspection { spec, observed, work, unreviewed } = request.inspect(server, if retires { Retirement::Due } else { Retirement::Deferred }).await?;
        let mut plan = server.plan(&spec, observed).await;
        let sharing = request.selected().into_group_map_by(|request| request.share.object());
        let owners = |database: &str| sharing.get(database).into_iter().flatten().map(|request| &request.share.owner);
        let lent = spec.clients.iter().flat_map(Client::logins).map(|login| login.user).collect::<BTreeSet<_>>();
        let is_own = |subject: &Subject| !matches!(subject, Subject::Role(role) if lent.contains(role.as_str()));
        let refused = mem::take(&mut plan.refused).into_iter().filter(|(subject, _)| is_own(subject));
        let (unplanned, unusable): (Vec<_>, Vec<_>) = refused.partition_map(|(subject, failure)| match subject {
            Subject::Database(database) => {
                let failure = attributed(failure, owners(&database).next().unwrap_or(&own));
                Either::Left((database, failure))
            }
            Subject::Role(_) | Subject::Pooler => Either::Right(attributed(failure, &own)),
        });
        let unreviewed = unreviewed.into_iter().filter(|(database, _)| plan.databases.contains_key(*database)).map(|(database, failure)| (database.to_owned(), failure));
        let failed = unreviewed.chain(unplanned).collect::<BTreeMap<_, _>>();
        let plan = plan.without(|database| failed.contains_key(database));
        let sizes = allot(&plan.limits.pooled).await?;
        self.intend_seeds(&plan.created().flat_map(owners).collect()).await?;
        let undone = failed.into_iter().filter_map(|(database, failure)| conclude(owners(&database), &database, settled, Err(failure)).err()).collect::<Vec<_>>();
        let install = async |database: &str| match work.get(database) {
            Some(queued) => queues::apply(server, database, queued, request.state.runs_queue_schedules()).await,
            None => Ok(()),
        };
        let complete = async |database: &str, applied: Result<(), DeploymentError>| {
            let requests = sharing.get(database).into_iter().flatten();
            let is_settled = plan.databases.get(database).is_some_and(|planned| planned.schema.is_some());
            let mut owned = requests.clone().filter(|request| !request.share.is_read() && !is_settled);
            let structure = owned.find_map(|request| request.structure());
            let completing = async {
                applied?;
                OptionFuture::from(structure.map(|structure| maintenance::create(server, database, structure))).await.transpose()?;
                for request in requests {
                    open(request, sizes.get(&request.roles.writer).copied()).await?;
                }
                Ok::<_, DeploymentError>(())
            };
            conclude(owners(database), database, settled, Box::pin(completing).await)
        };
        let observers = sharing.keys().filter_map(|&database| Some((database, self.run.schema_observer(owners(database).next()?)))).collect::<BTreeMap<_, _>>();
        let report = |database: &str, progress: Progress<'_>| observers.get(database).into_iter().for_each(|observe| observe(progress));
        let has_routers = request.stored.instance.poolers.values().any(|pooler| pooler.is_ready);
        let Applied { poolers: changes, failures } = self.apply_plan(server, request, &plan.limits, server.apply_with(&plan, install, report, complete), !has_routers).await?;
        let failures = failures.into_iter().filter(|(subject, _)| is_own(subject)).map(|(_, failure)| failure);
        Ok(Reconciled { leaves_databases: plan.defers, changes, failures: chain!(failures, unusable, undone).collect(), .. })
    }
}

// --- [LENT_LOGINS]

impl Claimed<'_> {
    pub(super) async fn end_client(&self, server: &Administration<'_>, task: &Task<Backends>) -> Result<(), DeploymentError> {
        let users = || task.credential.iter().flat_map(Credential::users);
        if let Some(hosted) = server.hosted {
            hosted.close_pools(users()).await?;
        }
        for user in users() {
            self.claim.admit().await?;
            server.follow(server.remove_login(user, OpenTransactions::End).await?).await?;
        }
        Ok(())
    }

    pub(crate) async fn lend_databases(
        &self,
        server: &Administration<'_>,
        request: &ServerRequest<'_>,
        tasks: Vec<Task<Backends>>,
    ) -> Result<Vec<Result<Task<Backends>, (Address, DeploymentError)>>, DeploymentError> {
        let (stored, address) = (request.stored, request.address());
        let (ending, issuing): (Vec<_>, Vec<_>) = tasks.into_iter().partition(|task| matches!(task.effect, exchange::Effect::End));
        let ended = stream::iter(ending).then(async |task| (self.end_client(server, &task).await, task)).collect::<Vec<_>>().await;

        let Inspection { spec, observed, .. } = request.inspect(server, Retirement::Deferred).await?;
        let mut plan = server.plan(&spec, observed).await;
        let refused = mem::take(&mut plan.refused);
        self.claim.admit().await?;
        let Applied { failures, .. } = self.context().apply_plan(server, request, &plan.limits, server.apply(&plan), true).await?;
        let pooled = || plan.limits.pooled.iter().map(|(login, size)| (*login, *size));
        let connections = plan.limits.pooled.values().sum::<u64>() + request.databases.iter().flat_map(|request| queues::producers(request.share)).count() as u64;
        let dividing = server.hosted.filter(|_| !issuing.is_empty()).map(|hosted| hosted.divide_pools(stored, pooled(), connections));
        let divided = OptionFuture::from(dividing).await.transpose().map_err(Arc::new);
        let sizes = divided.as_ref().ok().and_then(Option::as_ref);

        let client = |task: &Task<Backends>| spec.clients.iter().find(|client| task.credential.as_ref().is_some_and(|credential| credential.user() == client.login.user));
        let concerns = |subject: &Subject, client: &Client<'_>| {
            client.logins().any(|login| match subject {
                Subject::Role(role) => [login.user, login.principal.role()].contains(&role.as_str()),
                Subject::Database(name) => login.database == name,
                Subject::Pooler => false,
            })
        };
        let failed = chain!(refused.into_iter().map(|refusal| (true, refusal)), failures.into_iter().map(|failure| (false, failure)));
        let failed = failed.map(|(is_refused, (subject, failure))| (subject, is_refused, Arc::new(attributed(failure, &address)))).collect::<Vec<_>>();
        let unanswered = failed.iter().filter(|(subject, ..)| !issuing.iter().filter_map(client).any(|client| concerns(subject, client)));
        let (common, others): (Vec<_>, Vec<_>) = unanswered.partition_map(|(subject, is_refused, failure)| match (subject, is_refused) {
            (Subject::Pooler, _) | (Subject::Role(_), true) => Either::Left(Arc::clone(failure)),
            (Subject::Role(_), false) | (Subject::Database(_), _) => Either::Right((address.clone(), DeploymentError::from(Arc::clone(failure)))),
        });
        let common = common.into_iter().chain(divided.as_ref().err().cloned()).collect::<Vec<_>>();
        let entering = stream::iter(issuing).map(async |mut task| {
            let entered = async {
                let client = client(&task).ok_or_else(|| stored.missing(format!("login of `{}` to `{}`", task.consumer, task.object)))?;
                let hindered = failed.iter().filter(|(subject, ..)| concerns(subject, client)).map(|(.., failure)| failure).chain(&common);
                DeploymentError::all(hindered.map(|failure| Arc::clone(failure).into()))?;
                for login in client.logins() {
                    server.verify_login(login.user, login.password, login.database).await?;
                }
                let IssuedLogin { user, password, database, .. } = client.login;
                let size = sizes.and_then(|sizes| sizes.get(user)).copied();
                let opening = server.hosted.zip(size).map(|(hosted, size)| hosted.pool(server, (database, None), ((user, password), user), size));
                Ok::<_, DeploymentError>(OptionFuture::from(opening).await.transpose()?.flatten())
            };
            match entered.await {
                Ok(pool) => {
                    task.credential = task.credential.map(|credential| credential.pooled(pool));
                    Ok(task)
                }
                Err(failure) => Err((task.object, failure)),
            }
        });
        let issued = entering.buffer_unordered(server.concurrency.get()).collect::<Vec<_>>().await;
        let widening = server.hosted.filter(|_| common.is_empty()).map(|hosted| hosted.settle_pools(stored, pooled(), connections));
        let widened = OptionFuture::from(widening).await.unwrap_or(Ok(()));
        let common = common.into_iter().chain(widened.err().map(Arc::new)).collect::<Vec<_>>();
        let concluded = |task: Task<Backends>, own: Option<DeploymentError>| match DeploymentError::all(own.into_iter().chain(common.iter().map(|failure| Arc::clone(failure).into()))) {
            Ok(()) => Ok(task),
            Err(failure) => Err((task.object, failure)),
        };
        let ended = ended.into_iter().map(|(ended, task)| concluded(task, ended.err()));
        let issued = issued.into_iter().map(|issued| issued.and_then(|task| concluded(task, None)));
        Ok(chain!(ended, issued, others.into_iter().map(Err)).collect())
    }
}
