use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use itertools::{EitherOrBoth, Itertools};
use jiff::SignedDuration;
use nonempty_collections::NEVec;
use zirbana_document::catalog::postgres::{EngineRole, Extension, Setting, engine_role};
use zirbana_document::error::{By, Field, Refusal, Subject};
use zirbana_document::identity::Owner;
use zirbana_worker::postgres::Postgres;

use self::extensions::ExtensionChange;
use self::server::SUPERUSER;
use self::structure::{Declaration, Structure};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Desired<'wanted> {
    pub owner: &'wanted Owner,
    pub spelling: &'wanted str,
    pub extensions: &'wanted BTreeSet<Extension>,
    pub settings: &'wanted BTreeMap<String, Setting>,
    pub folder: Option<Declaration<'wanted>>,
    pub replicas: usize,
    pub work: &'wanted [Row],
    pub transfers: usize,
    pub sender_replicas: &'wanted BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    Passed,
    Adoptable,
    Occupied,
    Refused,
    Draining,
    Retired,
}

impl Login {
    const fn claimed(self) -> bool { matches!(self, Self::Passed | Self::Refused | Self::Draining | Self::Retired) }
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const IDLE: &str = "1min";
const POOLER_FDS: u64 = 10;

pub const MAINTENANCE: &[(&str, &str)] = &[
    ("statement_timeout", "0"),
    ("lock_timeout", "0"),
    ("transaction_timeout", "0"),
    ("idle_in_transaction_session_timeout", "0"),
    ("idle_session_timeout", "0"),
    ("default_transaction_read_only", "off"),
    ("local_preload_libraries", ""),
    ("search_path", "public,pg_temp"),
];

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Row {
    pub name: String,
    pub stream: bool,
    pub home: Home,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Home {
    Here { retention: SignedDuration, senders: BTreeSet<String> },
    There { receiver: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capacity {
    pub max_connections: u32,
    pub superuser_reserved_connections: u32,
    pub reserved_connections: u32,
    pub nofile: u64,
}

#[derive(Debug, Clone)]
pub struct Server {
    pub free: Option<u64>,
    pub capacity: Capacity,
    pub extension_changes: BTreeMap<String, Vec<ExtensionChange>>,
    pub shares: BTreeMap<String, Observed>,
}

#[derive(Debug, Clone, Default)]
pub struct Observed {
    pub roles: BTreeMap<String, Role>,
    pub database: Option<Database>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Role {
    pub login: Login,
    pub connections: Option<i32>,
}

#[derive(Debug, Clone, Default)]
pub struct Database {
    pub owner: String,
    pub structure: DatabaseStructure,
    pub claimed: bool,
    pub settings_drift: bool,
    pub extension_path: Option<String>,
    pub granted: bool,
    pub temp: Option<i32>,
    pub work: Option<Work>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DatabaseStructure {
    #[default]
    Empty,
    Existing,
    Pending,
    Applied(String),
}

impl DatabaseStructure {
    #[must_use]
    pub fn digest(&self) -> Option<&str> {
        match self {
            Self::Applied(digest) => Some(digest),
            Self::Empty | Self::Existing | Self::Pending => None,
        }
    }

    const fn managed(&self) -> bool { matches!(self, Self::Pending | Self::Applied(_)) }
}

#[derive(Debug, Clone, Default)]
pub struct Work {
    pub current: bool,
    pub rows: BTreeSet<Row>,
    pub used: bool,
    pub senders: BTreeSet<String>,
    pub sender_grants: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    CreateRole { role: String },
    ResetPassword { role: String },
    EnableLogin { role: String },
    Retire { role: String },
    Limit { role: String, connections: i32 },
    CreateDatabase { name: String, owner: String },
    Own { database: String, owner: String },
    Grant { database: String, structured: bool },
    Bound { database: String, temp: i32 },
    Extensions { database: String, extensions: BTreeSet<Extension> },
    ExtensionPath { database: String, setting: Option<String> },
    Configure { database: String, settings: BTreeMap<String, Setting> },
    Install { database: String, mover: String },
    Queue { database: String, row: Row },
    Use { database: String, role: String },
    Send { database: String, role: String },
    RevokeSend { database: String, role: String },
    Apply { database: String, structure: Structure, hash: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target<'step> {
    Role(&'step str),
    Database(&'step str),
}

impl Change {
    #[must_use]
    pub fn target(&self) -> Target<'_> {
        match self {
            Self::CreateRole { role } | Self::ResetPassword { role } | Self::EnableLogin { role } | Self::Retire { role } | Self::Limit { role, .. } => Target::Role(role),
            Self::CreateDatabase { name, .. } => Target::Database(name),
            Self::Own { database, .. }
            | Self::Grant { database, .. }
            | Self::Bound { database, .. }
            | Self::Extensions { database, .. }
            | Self::ExtensionPath { database, .. }
            | Self::Configure { database, .. }
            | Self::Install { database, .. }
            | Self::Queue { database, .. }
            | Self::Use { database, .. }
            | Self::Send { database, .. }
            | Self::RevokeSend { database, .. }
            | Self::Apply { database, .. } => Target::Database(database),
        }
    }
}

#[derive(Debug)]
pub enum Interruption<'step> {
    Blocked { role: String },
    Close(crate::error::ShareFailure),
    Failed { operation: &'step Change, error: NEVec<crate::error::ShareFailure> },
}

#[derive(Debug, Default)]
pub struct Applied<'step> {
    pub completed: Vec<&'step Change>,
    pub interruption: Option<Interruption<'step>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    pub steps: Vec<Change>,
    pub limits: Option<Vec<u8>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
fn senders(rows: &[Row]) -> BTreeSet<&str> {
    let admitted = rows.iter().filter_map(|row| match &row.home {
        Home::Here { retention: _, senders } => Some(senders),
        Home::There { receiver: _ } => None,
    });
    admitted.flatten().map(String::as_str).collect()
}

pub fn roles<'work>(spelling: &'work str, work: &'work [Row]) -> impl Iterator<Item = String> + 'work {
    let moving = (!work.is_empty()).then(|| engine_role(spelling, EngineRole::Mover));
    iter::chain(moving, senders(work).into_iter().map(str::to_owned))
}

pub fn pooler_nofile(limits: &[u8]) -> io::Result<u64> {
    let limits = str::from_utf8(limits).map_err(|source| io::Error::new(io::ErrorKind::InvalidData, source))?;
    let limit = limits
        .lines()
        .find_map(|line| line.strip_prefix("Max open files")?.split_ascii_whitespace().next())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the running PgBouncer process reported no open-file limit"))?;
    let nofile = match limit {
        "unlimited" => u64::MAX,
        _ => limit.parse().map_err(|source| io::Error::new(io::ErrorKind::InvalidData, source))?,
    };
    (nofile >= POOLER_FDS + 2)
        .then_some(nofile)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("PgBouncer's open-file limit of {nofile} leaves no room for a client and server connection")))
}

pub fn plan(wanted: &[Desired<'_>], observed: &Server, current: Option<&[u8]>, bound: NonZero<usize>, within: &Subject) -> Result<Plan, NEVec<Refusal>> {
    struct Sessions {
        pool: u64,
        pooled: u64,
        direct: u64,
    }

    impl Sessions {
        const fn server_connections(&self) -> u64 { self.pooled + self.direct }
    }

    let Server { free, capacity: Capacity { max_connections, superuser_reserved_connections, reserved_connections, nofile }, extension_changes: proposals, shares } = observed;
    let maximum = u64::from(*max_connections);
    let backends = |count: u64| i32::try_from(count.min(maximum)).unwrap_or(i32::MAX);
    let copies = |share: &Desired<'_>| (share.replicas as u64).min(maximum);
    let weight = |share: &Desired<'_>| copies(share) + 1;
    let total = wanted.iter().map(weight).sum::<u64>();
    let databases = wanted.iter().map(|share| share.spelling).collect::<BTreeSet<_>>();
    let sockets = (*nofile).min(u64::from(i32::MAX.cast_unsigned())).saturating_sub(POOLER_FDS);
    let producers = wanted
        .iter()
        .flat_map(|share| {
            senders(share.work).into_iter().map(move |role| {
                let replicas = share.sender_replicas.get(role).copied().unwrap_or_default() as u64;
                let clients = replicas.saturating_mul(u64::from(Postgres::DEFAULT_POOL_CONNECTIONS)).min(sockets);
                (role, clients.saturating_sub(1))
            })
        })
        .filter(|(role, _)| !databases.contains(role))
        .into_grouping_map()
        .fold((0_u64, 0_u64), |(destinations, waiting), _, additional| (destinations + 1, waiting + additional))
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    let working = wanted.iter().flat_map(|share| {
        let reading = iter::once((engine_role(share.spelling, EngineRole::Reader), weight(share)));
        let migrating = share.folder.map(|_| (engine_role(share.spelling, EngineRole::Migrator), 1));
        let moving = (!share.work.is_empty()).then(|| (engine_role(share.spelling, EngineRole::Mover), 2 + (share.transfers.max(1) as u64).min(maximum)));
        reading.chain(migrating).chain(moving)
    });
    let inspecting = shares.values().filter(|share| share.database.is_some()).count();
    let administrators = bound.get().min(wanted.len().max(inspecting).max(1)) as u64;
    let engine = iter::chain([(SUPERUSER.to_owned(), administrators)], working)
        .map(|(role, direct)| (role, Sessions { pool: 1, pooled: 1, direct }))
        .chain(producers.iter().map(|(&role, &(destinations, _))| (role.to_owned(), Sessions { pool: 1, pooled: destinations, direct: 1 })))
        .collect::<BTreeMap<_, _>>();
    let engine_connections = engine.values().map(Sessions::server_connections).sum::<u64>() + wanted.len() as u64;
    let reserved = u64::from(*superuser_reserved_connections) + u64::from(*reserved_connections) + engine_connections;
    let engine_pooled = engine.values().map(|slots| slots.pooled).sum::<u64>();
    let minimum_pooled = engine_pooled + wanted.len() as u64;
    let sender_waiting_demand = producers.values().map(|&(_, waiting)| waiting).sum::<u64>();
    let reserved_clients = sockets.saturating_sub(2 * minimum_pooled).min(sender_waiting_demand);
    let serving = ((sockets - reserved_clients) / 2).saturating_sub(engine_pooled);
    let replica_connections = total - wanted.len() as u64;
    let rest = maximum.saturating_sub(reserved).min(replica_connections.saturating_add(serving));
    let portion = |of: u64, units: u64, aggregate: u64| {
        let amount = (u128::from(of) * u128::from(units)) / u128::from(aggregate.max(1));
        u64::try_from(amount).unwrap_or(u64::MAX)
    };
    let runtime = wanted
        .iter()
        .map(|share| {
            let connections = portion(rest, weight(share), total);
            let direct = copies(share).min(connections);
            let pooled = connections - direct;
            (share, Sessions { pool: pooled, pooled, direct: direct + 1 })
        })
        .collect::<Vec<_>>();
    let summed = runtime.iter().map(|(_, slots)| slots.server_connections()).sum::<u64>() + total + wanted.len() as u64;
    let pooled = engine_pooled + runtime.iter().map(|(_, slots)| slots.pooled).sum::<u64>();
    let clients = sockets.saturating_sub(pooled);
    let waiting = clients.saturating_sub(pooled);
    let temp = free.map(|bytes| (bytes.saturating_sub(1) / 2048).checked_div(summed).and_then(u64::checked_ilog2).map_or(0, |power| 1 << power.min(30)));
    let starved = runtime.iter().filter(|(_, slots)| slots.pooled == 0).map(|(share, _)| Refusal::Unhonored {
        subject: Subject::Owner(share.owner.clone()).into(),
        field: Field::Replicas,
        by: By::Capacity(backends(rest)),
        within: within.clone().into(),
    });
    let sender_waiting = waiting.min(sender_waiting_demand);
    let sender_admissions = producers
        .iter()
        .scan(0_u64, |demand, (&role, &(_, unserved))| {
            let previous = portion(sender_waiting, *demand, sender_waiting_demand);
            *demand += unserved;
            Some((role, portion(sender_waiting, *demand, sender_waiting_demand) - previous))
        })
        .collect::<BTreeMap<_, _>>();
    let probing = engine.iter().map(|(role, slots)| {
        let admitted = slots.pooled + sender_admissions.get(role.as_str()).copied().unwrap_or_default();
        (role.as_str(), (slots, admitted))
    });
    let pooling = runtime.iter().map(|(share, slots)| (share.spelling, (slots, slots.pooled + portion(waiting - sender_waiting, weight(share), total))));
    let sessions = iter::chain(probing, pooling).collect::<BTreeMap<_, _>>();
    let file = pooler::render(clients, sessions.iter().map(|(&role, &(slots, admitted))| (role, slots.pool, slots.pooled, admitted)));
    let limits = (current != Some(file.as_slice())).then_some(file);
    let logins = shares.values().flat_map(|seen| &seen.roles).map(|(role, held)| (role.as_str(), held)).collect::<BTreeMap<_, _>>();
    let required = sessions.iter().filter(|&(&role, _)| role != SUPERUSER).map(|(&role, &(slots, _))| (role, backends(slots.server_connections())));
    let roles = required.merge_join_by(logins, |&(role, _), &(held, _)| role.cmp(held)).flat_map(|joined| {
        let limited = |role: &str, connections, previous| (previous != Some(connections)).then(|| Change::Limit { role: role.to_owned(), connections });
        match joined {
            EitherOrBoth::Left((role, max)) => [Some(Change::CreateRole { role: role.to_owned() }), limited(role, max, None)],
            EitherOrBoth::Both((role, max), (_, Role { login: Login::Refused, connections })) => [Some(Change::ResetPassword { role: role.to_owned() }), limited(role, max, *connections)],
            EitherOrBoth::Both((role, max), (_, Role { login: Login::Draining | Login::Retired, connections })) =>
                [Some(Change::EnableLogin { role: role.to_owned() }), limited(role, max, *connections)],
            EitherOrBoth::Both((role, max), (_, Role { login: Login::Passed, connections })) => [None, limited(role, max, *connections)],
            EitherOrBoth::Both((role, max), (_, Role { login: Login::Adoptable, .. })) => [None, limited(role, max, None)],
            EitherOrBoth::Right((role, Role { login: Login::Passed | Login::Refused | Login::Draining, .. })) => [Some(Change::Retire { role: role.to_owned() }), None],
            EitherOrBoth::Both(_, (_, Role { login: Login::Occupied, .. })) | EitherOrBoth::Right((_, Role { login: Login::Retired | Login::Adoptable | Login::Occupied, .. })) => [None, None],
        }
    });
    let reconciled = wanted.iter().map(|&Desired { owner, spelling, extensions, settings, folder, work, .. }| {
        let found = shares.get(spelling).and_then(|seen| seen.database.as_ref());
        let refusal = move |field: Field, by: By| Refusal::Unhonored { subject: Subject::Owner(owner.clone()).into(), field, by, within: within.clone().into() };
        let (applied, mut unrun): (Vec<_>, Vec<_>) = folder
            .into_iter()
            .flat_map(Declaration::ordered)
            .map(|entry| entry.map(|(path, bytes)| (path.clone(), bytes.clone())).map_err(|(path, cause)| refusal(Field::StructureFile(path.clone()), cause)))
            .partition_result();
        let hash = folder.map(Declaration::digest);
        let migrating = folder.map(|_| engine_role(spelling, EngineRole::Migrator));
        let owning = migrating.as_deref().unwrap_or(spelling);
        let existing = found.map(|held| &held.structure);
        let (applying, changed) = match (hash, existing) {
            (stated, None | Some(DatabaseStructure::Empty)) => (stated, None),
            (Some(stated), Some(DatabaseStructure::Pending | DatabaseStructure::Applied(_))) => (Some(stated), None),
            (None, Some(DatabaseStructure::Existing)) => (None, None),
            _ => (None, Some(refusal(Field::Structure, By::Changed))),
        };
        let created = found.is_none().then(move || Change::CreateDatabase { name: spelling.to_owned(), owner: owning.to_owned() });
        let reader = engine_role(spelling, EngineRole::Reader);
        let ownership = found.is_some_and(|held| held.owner != owning && (held.structure == DatabaseStructure::Empty || held.owner == reader || held.structure.managed() == folder.is_some()));
        let owned = ownership.then(move || Change::Own { database: spelling.to_owned(), owner: owning.to_owned() });
        let different = proposals.get(spelling).map_or(found.is_none(), |changes| !changes.is_empty());
        let configured = found.map_or(!settings.is_empty(), |held| held.settings_drift).then(move || Change::Configure { database: spelling.to_owned(), settings: settings.clone() });
        let extending = !extensions.is_empty() && (different || configured.is_some());
        let extended = extending.then(move || Change::Extensions { database: spelling.to_owned(), extensions: extensions.clone() });
        let setting = extensions::requested_path(settings);
        let path = (extending && found.and_then(|held| held.extension_path.as_ref()) != setting.as_ref()).then(|| Change::ExtensionPath { database: spelling.to_owned(), setting });
        let granted = (ownership || extending || found.is_none_or(|held| !held.granted || !held.claimed)).then(move || Change::Grant { database: spelling.to_owned(), structured: folder.is_some() });
        let automatic = !settings.keys().any(|name| name.eq_ignore_ascii_case("temp_file_limit"));
        let bounded = temp.filter(|&temp| automatic && found.and_then(|held| held.temp) != Some(temp)).map(move |temp| Change::Bound { database: spelling.to_owned(), temp });
        let worked = !work.is_empty();
        let schema = found.and_then(|held| held.work.as_ref()).filter(move |_| worked);
        let installed = (worked && schema.is_none_or(|kept| !kept.current)).then(move || Change::Install { database: spelling.to_owned(), mover: engine_role(spelling, EngineRole::Mover) });
        let unqueued = work.iter().filter(move |&row| schema.is_none_or(move |kept| !kept.rows.contains(row)));
        let queued = unqueued.map(move |row| Change::Queue { database: spelling.to_owned(), row: row.clone() });
        let used = (worked && schema.is_none_or(|kept| !kept.used)).then(move || Change::Use { database: spelling.to_owned(), role: spelling.to_owned() });
        let wanted_senders = senders(work);
        let revoked = found
            .and_then(|held| held.work.as_ref())
            .into_iter()
            .flat_map(|held| &held.sender_grants)
            .filter(|role| !wanted_senders.contains(role.as_str()))
            .map(|role| Change::RevokeSend { database: spelling.to_owned(), role: role.clone() })
            .collect::<Vec<_>>();
        let unsent = wanted_senders.into_iter().filter(move |&role| schema.is_none_or(move |kept| !kept.senders.contains(role)));
        let sending = unsent.map(move |role| Change::Send { database: spelling.to_owned(), role: role.to_owned() });
        let apply = applying.zip(folder).map(move |(digest, declaration)| Change::Apply {
            database: spelling.to_owned(),
            structure: Structure::Declared { files: applied, allow: declaration.allow.clone() },
            hash: digest,
        });
        let steps = iter::chain(created, owned)
            .chain(path)
            .chain(extended)
            .chain(configured)
            .chain(granted)
            .chain(bounded)
            .chain(installed)
            .chain(queued)
            .chain(used)
            .chain(revoked)
            .chain(sending)
            .chain(apply);
        unrun.extend(changed);
        (steps.collect::<Vec<_>>(), unrun)
    });
    let (steps, refused) = reconciled.unzip::<_, _, Vec<_>, Vec<_>>();
    let steps = roles.flatten().chain(steps.into_iter().flatten()).collect();
    NEVec::try_from_vec(iter::chain(starved, refused.into_iter().flatten()).collect()).map_or(Ok(Plan { steps, limits }), Err)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod configuration;
pub mod extensions;
pub mod fixture;
pub mod pooler;
pub mod recovery;
pub mod server;
pub mod structure;
