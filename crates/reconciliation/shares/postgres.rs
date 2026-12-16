use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use itertools::{Either, EitherOrBoth, Itertools as _};
use jiff::SignedDuration;
use nonempty_collections::NEVec;
use zirbana_document::postgres::{EngineRole, Extension, engine_role};
use zirbana_document::{By, Category, Field, Refusal, Subject};
use zirbana_plan::spelled;

use self::server::SUPERUSER;
use crate::Wanted;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    Passed,
    Refused,
    Retired,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const IDLE: &str = "1min";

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
    pub free: u64,
    pub capacity: Capacity,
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
    pub comment: Option<String>,
    pub related: bool,
    pub extensions: BTreeSet<String>,
    pub public: bool,
    pub granted: bool,
    pub temp: Option<i32>,
    pub work: Option<Work>,
}

#[derive(Debug, Clone, Default)]
pub struct Work {
    pub current: bool,
    pub rows: BTreeSet<Row>,
    pub used: bool,
    pub senders: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    CreateRole { role: String },
    ResetPassword { role: String },
    EnableLogin { role: String },
    Retire { role: String },
    Limit { role: String, connections: i32 },
    CreateDatabase { name: String, owner: String },
    Own { database: String, owner: String },
    Grant { database: String, structured: bool },
    Bound { database: String, temp: i32 },
    CreateExtension { database: String, name: Extension },
    Install { database: String, mover: String },
    Queue { database: String, row: Row },
    Use { database: String, role: String },
    Send { database: String, role: String },
    Apply { database: String, files: Vec<(PathBuf, Vec<u8>)>, hash: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Databases {
    pub steps: Vec<Step>,
    pub limits: Option<Vec<u8>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn worked(queues: &BTreeSet<zirbana_plan::Work>, streams: &BTreeSet<zirbana_plan::Work>) -> Vec<Row> {
    let kinds = [(queues, Category::Queue, false), (streams, Category::Stream, true)];
    let rows = kinds.into_iter().flat_map(|(listed, category, stream)| listed.iter().map(move |work| (work, category, stream)));
    rows.map(|(zirbana_plan::Work { name, home }, category, stream)| {
        let home = match home {
            zirbana_plan::Home::Here { retention, senders } => {
                let senders = senders.iter().map(|sender| spelled(sender, Category::RelationalDatabase));
                Home::Here { retention: *retention.as_ref(), senders: senders.collect() }
            }
            zirbana_plan::Home::There(app) => Home::There { receiver: app.name().to_string() },
        };
        Row { name: spelled(name, category), stream, home }
    })
    .collect()
}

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

#[must_use]
pub fn sql(path: &Path) -> bool { path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("sql")) }

#[must_use]
pub fn structure_hash<'piece>(pieces: impl IntoIterator<Item = &'piece [u8]>) -> String {
    let digest = pieces.into_iter().fold(Hash::new(), |mut digest, piece| {
        digest.update((piece.len() as u64).to_be_bytes());
        digest.update(piece);
        digest
    });
    hex::encode(digest.finalize())
}

pub fn planned(wanted: &[Wanted<'_>], observed: &Server, current: Option<&[u8]>, bound: NonZero<usize>) -> Result<Databases, NEVec<Refusal>> {
    const MOVERS: u64 = 1;
    const SPARE: u64 = 10;
    let Server { free, capacity: Capacity { max_connections, superuser_reserved_connections, reserved_connections, nofile }, shares } = observed;
    #[expect(clippy::expect_used, reason = "A count of connections is at most `max_connections`, which PostgreSQL holds under 2^18")]
    let backends = |count: u64| i32::try_from(count).expect("a count within PostgreSQL's limit of backends");
    let weight = |share: &Wanted<'_>| share.replicas as u64 + 1;
    let total = wanted.iter().map(weight).sum::<u64>();
    let working = wanted.iter().flat_map(|share| {
        let migrating = share.folder.map(|_| (engine_role(share.spelling, EngineRole::Migrator), 1));
        let moving = (!share.work.is_empty()).then(|| (engine_role(share.spelling, EngineRole::Mover), 2 * MOVERS + 1));
        iter::chain(migrating, moving)
    });
    let engine = iter::chain([(SUPERUSER.to_owned(), bound.get() as u64)], working).map(|(role, direct)| (role, 1, 1, direct)).collect::<Vec<_>>();
    let sessions = engine.iter().map(|(_, _, pooled, direct)| pooled + direct).sum::<u64>() + wanted.len() as u64;
    let reserved = u64::from(*superuser_reserved_connections) + u64::from(*reserved_connections) + sessions;
    let rest = u64::from(*max_connections).saturating_sub(reserved);
    let portion = |of: u64, share: &Wanted<'_>| of.saturating_mul(weight(share)).checked_div(total).unwrap_or_default();
    let counted = wanted.iter().map(|share| (share, portion(rest, share))).collect::<Vec<_>>();
    let runtime = counted.iter().map(|&(share, connections)| {
        let pool = connections.saturating_sub(share.replicas as u64);
        (share.spelling.to_owned(), pool, pool + 1, connections - pool)
    });
    let runtime = runtime.collect::<Vec<_>>();
    let summed = runtime.iter().map(|(_, _, pooled, direct)| pooled + direct).sum::<u64>();
    let clients = nofile.saturating_sub(SPARE).saturating_sub(iter::chain(&engine, &runtime).map(|(_, _, pooled, _)| pooled).sum::<u64>());
    let temp = free.saturating_sub(1).checked_div(2048 * summed).and_then(u64::checked_ilog2).map_or(0, |power| 1 << power.min(30));
    let starved = counted.iter().filter(|&&(share, connections)| connections < weight(share));
    let starved =
        starved.map(|(share, _)| Refusal::Unhonored { subject: Subject::Owner(share.owner.clone()).into(), field: Field::Replicas, by: By::Capacity(backends(rest)), within: Subject::Local.into() });
    let probing = engine.iter().map(|(role, pool, pooled, _)| (role.as_str(), (*pool, *pooled, *pooled)));
    let shared = clients.saturating_sub(engine.len() as u64);
    let pooling = iter::zip(&counted, &runtime).map(|((share, _), (role, pool, pooled, _))| (role.as_str(), (*pool, *pooled, portion(shared, share))));
    let rows = iter::chain(probing, pooling).collect::<BTreeMap<_, _>>().into_iter();
    let users = rows.format_with("", |(role, (pool, pooled, admitted)), line| line(&format_args!("{role} = pool_size={pool} max_user_connections={pooled} max_user_client_connections={admitted}\n")));
    let file = format!("max_client_conn = {clients}\n\n[users]\n{users}").into_bytes();
    let limits = (current != Some(file.as_slice())).then_some(file);
    let allowed = iter::chain(&engine, &runtime).map(|(role, _, pooled, direct)| (role.as_str(), backends(pooled + direct))).collect::<BTreeMap<_, _>>();
    let logins = shares.values().flat_map(|seen| &seen.roles).collect::<BTreeMap<_, _>>();
    let asked = wanted
        .iter()
        .flat_map(|share| {
            let structured = share.folder.map(move |_| engine_role(share.spelling, EngineRole::Migrator));
            iter::chain([Some(share.spelling.to_owned()), structured].into_iter().flatten(), roles(share.spelling, share.work))
        })
        .collect::<BTreeSet<_>>();
    let roles = asked.iter().merge_join_by(logins, |role, &(held, _)| role.cmp(&held)).flat_map(|joined| {
        let limited =
            |role: &String, held: Option<i32>| allowed.get(role.as_str()).filter(|&&connections| held != Some(connections)).map(|&connections| Step::Limit { role: role.clone(), connections });
        match joined {
            EitherOrBoth::Left(role) => [Some(Step::CreateRole { role: role.clone() }), limited(role, None)],
            EitherOrBoth::Both(role, (_, Role { login: Login::Refused, connections })) => [Some(Step::ResetPassword { role: role.clone() }), limited(role, *connections)],
            EitherOrBoth::Both(role, (_, Role { login: Login::Retired, connections })) => [Some(Step::EnableLogin { role: role.clone() }), limited(role, *connections)],
            EitherOrBoth::Both(role, (_, Role { login: Login::Passed, connections })) => [None, limited(role, *connections)],
            EitherOrBoth::Right((role, Role { login: Login::Passed | Login::Refused, connections: _ })) => [Some(Step::Retire { role: role.clone() }), None],
            EitherOrBoth::Right((_, Role { login: Login::Retired, connections: _ })) => [None, None],
        }
    });
    let reconciled = counted.iter().map(|&(&Wanted { owner, spelling, extensions, folder, replicas: _, work, lock: _ }, _)| {
        let found = shares.get(spelling).and_then(|seen| seen.database.as_ref());
        let refusal = move |field: Field, by: By| Refusal::Unhonored { subject: Subject::Owner(owner.clone()).into(), field, by, within: Subject::Local.into() };
        let read = folder.into_iter().flatten().filter(|(path, _)| sql(path));
        let (applied, mut unrun) = read.partition_map::<Vec<_>, Vec<_>, _, _, _>(move |(path, bytes)| match (path.extension() == Some(OsStr::new("sql")), path.parent() == Some(Path::new(""))) {
            (true, true) => Either::Left((path.clone(), bytes.clone())),
            (true, false) => Either::Right(refusal(Field::StructureFile(path.clone()), By::Nested)),
            (false, _) => Either::Right(refusal(Field::StructureFile(path.clone()), By::Cased)),
        });
        let pieces = applied.iter().flat_map(|(path, bytes)| [path.as_os_str().as_encoded_bytes(), bytes.as_slice()]);
        let hash = folder.map(move |_| structure_hash(pieces));
        let fresh = found.is_some_and(|held| held.comment.is_none() && !held.related);
        let (applying, changed) = match (hash, found) {
            (stated, None) => (stated, None),
            (Some(stated), Some(held)) if held.comment.as_ref() == Some(&stated) => (None, None),
            (Some(stated), Some(_)) if fresh => (Some(stated), None),
            (None, Some(held)) if held.comment.is_none() => (None, None),
            (Some(_) | None, Some(_)) => (None, Some(refusal(Field::Structure, By::Changed))),
        };
        let migrating = folder.map(|_| engine_role(spelling, EngineRole::Migrator));
        let owning = migrating.as_deref().unwrap_or(spelling);
        let created = found.is_none().then(move || Step::CreateDatabase { name: spelling.to_owned(), owner: owning.to_owned() });
        let owned = found.filter(move |held| fresh && held.owner != owning).map(move |_| Step::Own { database: spelling.to_owned(), owner: owning.to_owned() });
        let granted = found.is_none_or(move |held| held.public || (folder.is_some() && !held.granted)).then(move || Step::Grant { database: spelling.to_owned(), structured: folder.is_some() });
        let bounded = (found.and_then(|held| held.temp) != Some(temp)).then(move || Step::Bound { database: spelling.to_owned(), temp });
        let missing = extensions.iter().copied().filter(move |&name| found.is_none_or(move |held| !held.extensions.contains(<&str>::from(name))));
        let extended = missing.map(move |name| Step::CreateExtension { database: spelling.to_owned(), name });
        let worked = !work.is_empty();
        let schema = found.and_then(|held| held.work.as_ref()).filter(move |_| worked);
        let installed = (worked && schema.is_none_or(|kept| !kept.current)).then(move || Step::Install { database: spelling.to_owned(), mover: engine_role(spelling, EngineRole::Mover) });
        let unqueued = work.iter().filter(move |&row| schema.is_none_or(move |kept| !kept.rows.contains(row)));
        let queued = unqueued.map(move |row| Step::Queue { database: spelling.to_owned(), row: row.clone() });
        let used = (worked && schema.is_none_or(|kept| !kept.used)).then(move || Step::Use { database: spelling.to_owned(), role: spelling.to_owned() });
        let unsent = senders(work).into_iter().filter(move |&role| schema.is_none_or(move |kept| !kept.senders.contains(role)));
        let sending = unsent.map(move |role| Step::Send { database: spelling.to_owned(), role: role.to_owned() });
        let apply = applying.map(move |stated| Step::Apply { database: spelling.to_owned(), files: applied, hash: stated });
        let steps = iter::chain(created, owned).chain(granted).chain(bounded).chain(extended).chain(installed).chain(queued).chain(used).chain(sending).chain(apply);
        unrun.extend(changed);
        (steps.collect::<Vec<_>>(), unrun)
    });
    let (steps, refused) = reconciled.unzip::<_, _, Vec<_>, Vec<_>>();
    let steps = roles.flatten().chain(steps.into_iter().flatten()).collect();
    NEVec::try_from_vec(iter::chain(starved, refused.into_iter().flatten()).collect()).map_or(Ok(Databases { steps, limits }), Err)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod fixture;
mod server;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use fixture::{FIXTURE_REPLICAS, Fixture, Template, fixed, numbered, template, templated};
pub use server::{carried, observed, read};
