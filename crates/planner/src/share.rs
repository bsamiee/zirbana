use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use itertools::{Either, EitherOrBoth, Itertools as _};
use jiff::SignedDuration;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret as _, SecretString};
use serde_json::{Value, json};
use zirbana_resolver::spelled;
use zirbana_types::{By, Category, Field, MIGRATOR, MOVER, Owner, Refusal, Subject};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [POSTGRESQL]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    Passed,
    Refused,
    Retired,
}

// --- [VALKEY]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum User {
    Current,
    Stale,
    Off,
}

// --- [SEAWEEDFS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, derive_more::Display)]
pub enum Status {
    Active,
    Inactive,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const IDLE: &str = "1min";

// --- [MODELS] --------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Copy)]
pub struct Wanted<'wanted> {
    pub owner: &'wanted Owner,
    pub spelling: &'wanted str,
    pub extensions: &'wanted BTreeSet<String>,
    pub folder: Option<&'wanted BTreeMap<PathBuf, Vec<u8>>>,
    pub replicas: u16,
    pub work: &'wanted [Row],
}

// --- [POSTGRESQL]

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

#[derive(Debug, Clone, Default)]
pub struct Server {
    pub free: u64,
    pub shares: BTreeMap<String, Observed>,
}

#[derive(Debug, Clone, Default)]
pub struct Observed {
    pub roles: BTreeMap<String, Login>,
    pub database: Option<Database>,
}

#[derive(Debug, Clone, Default)]
pub struct Database {
    pub owner: String,
    pub comment: Option<String>,
    pub related: bool,
    pub extensions: BTreeSet<String>,
    pub public: bool,
    pub granted: bool,
    pub bound: Option<Bound>,
    pub work: Option<Work>,
}

#[derive(Debug, Clone, Default)]
pub struct Work {
    pub rows: BTreeSet<Row>,
    pub used: bool,
    pub senders: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bound {
    pub connections: i32,
    pub temp: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    CreateRole { role: String },
    ResetPassword { role: String },
    EnableLogin { role: String },
    Retire { role: String },
    CreateDatabase { name: String, owner: String },
    Own { database: String, owner: String },
    Grant { database: String, structured: bool },
    Bound { database: String, bound: Bound },
    CreateExtension { database: String, name: String },
    Install { database: String, mover: String },
    Queue { database: String, row: Row },
    Use { database: String, role: String },
    Send { database: String, role: String },
    Apply { database: String, files: Vec<(PathBuf, Vec<u8>)>, hash: String },
}

// --- [VALKEY]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Set,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acl {
    pub user: String,
    pub access: Access,
}

// --- [SEAWEEDFS]

#[derive(Debug, Clone, Copy)]
pub struct Kept<'kept> {
    pub spelling: &'kept str,
    pub key: &'kept str,
}

#[derive(Debug, Clone, Default)]
pub struct Objects {
    pub bucket: bool,
    pub user: Option<Identity>,
}

#[derive(Debug, Clone, Default)]
pub struct Identity {
    pub keys: BTreeMap<String, Status>,
    pub policy: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, strum::IntoStaticStr)]
pub enum Call {
    CreateBucket { bucket: String },
    CreateUser { user: String },
    CreateAccessKey { user: String },
    UpdateAccessKey { user: String, key: String, status: Status },
    PutUserPolicy { user: String },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [POSTGRESQL]

#[must_use]
pub fn migrator(spelling: &str) -> String { format!("{spelling}{MIGRATOR}") }

#[must_use]
pub fn mover(spelling: &str) -> String { format!("{spelling}{MOVER}") }

#[must_use]
pub fn worked(queues: &BTreeSet<zirbana_resolver::Work>, streams: &BTreeSet<zirbana_resolver::Work>) -> Vec<Row> {
    let kinds = [(queues, Category::Queue, false), (streams, Category::Stream, true)];
    let rows = kinds.into_iter().flat_map(|(listed, category, stream)| {
        listed.iter().map(move |zirbana_resolver::Work { name, home }| {
            let home = match home {
                zirbana_resolver::Home::Here { retention, senders } => {
                    let senders = senders.iter().map(|sender| spelled(sender, Category::RelationalDatabase));
                    Home::Here { retention: *retention.as_ref(), senders: senders.collect() }
                }
                zirbana_resolver::Home::There(app) => Home::There { receiver: app.name.to_string() },
            };
            Row { name: spelled(name, category), stream, home }
        })
    });
    rows.collect()
}

#[must_use]
pub fn senders(rows: &[Row]) -> BTreeSet<&str> {
    let admitted = rows.iter().filter_map(|row| match &row.home {
        Home::Here { retention: _, senders } => Some(senders),
        Home::There { receiver: _ } => None,
    });
    admitted.flatten().map(String::as_str).collect()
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

pub fn planned(wanted: &[Wanted<'_>], observed: &Server) -> Result<Vec<Step>, NEVec<Refusal>> {
    let Server { free, shares } = observed;
    let limit = |replicas: u16| i32::from(replicas) * 4 + 2;
    let connections = wanted.iter().map(|share| u64::from(limit(share.replicas).unsigned_abs())).sum::<u64>();
    let temp = free.saturating_sub(1).checked_div(2048 * connections).and_then(u64::checked_ilog2).map_or(0, |power| 1 << power.min(30));
    let logins = shares.values().flat_map(|seen| &seen.roles).collect::<BTreeMap<_, _>>();
    let asked = wanted
        .iter()
        .flat_map(|share| {
            let structured = share.folder.map(move |_| migrator(share.spelling));
            let moving = (!share.work.is_empty()).then(move || mover(share.spelling));
            let admitted = senders(share.work).into_iter().map(str::to_owned);
            iter::chain([Some(share.spelling.to_owned()), structured, moving].into_iter().flatten(), admitted)
        })
        .collect::<BTreeSet<_>>();
    let roles = asked.iter().merge_join_by(logins, |role, &(held, _)| role.cmp(&held)).filter_map(|joined| match joined {
        EitherOrBoth::Left(role) => Some(Step::CreateRole { role: role.clone() }),
        EitherOrBoth::Both(role, (_, Login::Refused)) => Some(Step::ResetPassword { role: role.clone() }),
        EitherOrBoth::Both(role, (_, Login::Retired)) => Some(Step::EnableLogin { role: role.clone() }),
        EitherOrBoth::Right((role, Login::Passed | Login::Refused)) => Some(Step::Retire { role: role.clone() }),
        EitherOrBoth::Both(_, (_, Login::Passed)) | EitherOrBoth::Right((_, Login::Retired)) => None,
    });
    let reconciled = wanted.iter().map(|&Wanted { owner, spelling, extensions, folder, replicas, work }| {
        let found = shares.get(spelling).and_then(|seen| seen.database.as_ref());
        let refusal = move |field: Field, by: By| Refusal::Unhonored { subject: Subject::Owner(owner.clone()), field, by };
        let read = folder.into_iter().flatten().filter(|(path, _)| sql(path));
        let (applied, unrun) = read.partition_map::<Vec<_>, Vec<_>, _, _, _>(move |(path, bytes)| match (path.extension() == Some(OsStr::new("sql")), path.parent() == Some(Path::new(""))) {
            (true, true) => Either::Left((path.clone(), bytes.clone())),
            (true, false) => Either::Right(refusal(Field::Entry(Box::new(("structure", path.display().to_string()))), By::Nested)),
            (false, _) => Either::Right(refusal(Field::Entry(Box::new(("structure", path.display().to_string()))), By::Cased)),
        });
        let pieces = applied.iter().flat_map(|(path, bytes)| [path.as_os_str().as_encoded_bytes(), bytes.as_slice()]);
        let hash = folder.map(move |_| structure_hash(pieces));
        let fresh = found.is_some_and(|held| held.comment.is_none() && !held.related);
        let (applying, changed) = match (hash, found) {
            (stated, None) => (stated, None),
            (Some(stated), Some(held)) if held.comment.as_ref() == Some(&stated) => (None, None),
            (Some(stated), Some(_)) if fresh => (Some(stated), None),
            (None, Some(held)) if held.comment.is_none() => (None, None),
            (Some(_) | None, Some(_)) => (None, Some(refusal(Field::Option("structure"), By::Changed))),
        };
        let migrating = folder.map(|_| migrator(spelling));
        let owning = migrating.as_deref().unwrap_or(spelling);
        let bound = Bound { connections: limit(replicas), temp };
        let created = found.is_none().then(move || Step::CreateDatabase { name: spelling.to_owned(), owner: owning.to_owned() });
        let owned = found.filter(move |held| fresh && held.owner != owning).map(move |_| Step::Own { database: spelling.to_owned(), owner: owning.to_owned() });
        let granted = found.is_none_or(move |held| held.public || (folder.is_some() && !held.granted)).then(move || Step::Grant { database: spelling.to_owned(), structured: folder.is_some() });
        let bounded = (found.and_then(|held| held.bound) != Some(bound)).then(move || Step::Bound { database: spelling.to_owned(), bound });
        let missing = extensions.iter().filter(move |name| found.is_none_or(move |held| !held.extensions.contains(*name)));
        let extended = missing.map(move |name| Step::CreateExtension { database: spelling.to_owned(), name: name.clone() });
        let worked = !work.is_empty();
        let schema = found.and_then(|held| held.work.as_ref()).filter(move |_| worked);
        let installed = (worked && schema.is_none()).then(move || Step::Install { database: spelling.to_owned(), mover: mover(spelling) });
        let unqueued = work.iter().filter(move |row| schema.is_none_or(move |kept| !kept.rows.contains(*row)));
        let queued = unqueued.map(move |row| Step::Queue { database: spelling.to_owned(), row: row.clone() });
        let used = (worked && schema.is_none_or(|kept| !kept.used)).then(move || Step::Use { database: spelling.to_owned(), role: spelling.to_owned() });
        let unsent = senders(work).into_iter().filter(move |role| schema.is_none_or(move |kept| !kept.senders.contains(*role)));
        let sending = unsent.map(move |role| Step::Send { database: spelling.to_owned(), role: role.to_owned() });
        let apply = applying.map(move |stated| Step::Apply { database: spelling.to_owned(), files: applied, hash: stated });
        let steps = iter::chain(created, owned).chain(granted).chain(bounded).chain(extended).chain(installed).chain(queued).chain(used).chain(sending).chain(apply);
        (steps.collect::<Vec<_>>(), iter::chain(unrun, changed).collect::<Vec<_>>())
    });
    let (steps, refused) = reconciled.unzip::<_, _, Vec<_>, Vec<_>>();
    let steps = roles.chain(steps.into_iter().flatten()).collect();
    NEVec::try_from_vec(refused.into_iter().flatten().collect()).map_or(Ok(steps), Err)
}

// --- [VALKEY]

#[must_use]
pub fn rules(user: &str, password: &SecretString) -> Vec<String> {
    let hash = format!("#{}", hex::encode(Hash::hash(password.expose_secret().as_bytes())));
    iter::chain(["on".to_owned(), hash, format!("~{user}:*"), format!("&{user}:*")], ["+@all", "-@admin", "-@dangerous", "+info"].map(str::to_owned)).collect()
}

#[must_use]
pub fn users(wanted: &[&str], observed: &BTreeMap<String, User>) -> Vec<Acl> {
    let asked = wanted.iter().copied().collect::<BTreeSet<_>>();
    let joined = asked.into_iter().merge_join_by(observed, |user, &(held, _)| (*user).cmp(held.as_str()));
    joined
        .filter_map(|pair| match pair {
            EitherOrBoth::Left(user) | EitherOrBoth::Both(user, (_, User::Stale | User::Off)) => Some(Acl { user: user.to_owned(), access: Access::Set }),
            EitherOrBoth::Right((user, User::Current | User::Stale)) => Some(Acl { user: user.clone(), access: Access::Off }),
            EitherOrBoth::Both(_, (_, User::Current)) | EitherOrBoth::Right((_, User::Off)) => None,
        })
        .collect()
}

// --- [SEAWEEDFS]

#[must_use]
pub fn policy(bucket: &str) -> Value {
    let actions = ["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:ListBucket", "s3:GetObjectTagging", "s3:PutObjectTagging"];
    json!({ "Version": "2012-10-17", "Statement": [{ "Effect": "Allow", "Action": actions, "Resource": [format!("arn:aws:s3:::{bucket}"), format!("arn:aws:s3:::{bucket}/*")] }] })
}

#[must_use]
pub fn calls(wanted: &[Kept<'_>], observed: &BTreeMap<String, Objects>) -> Vec<Call> {
    let retired = |user: &str, identity: &Identity, kept: Option<&str>| {
        let active = identity.keys.iter().filter(move |&(key, status)| match status {
            Status::Active => Some(key.as_str()) != kept,
            Status::Inactive => false,
        });
        active.map(move |(key, _)| Call::UpdateAccessKey { user: user.to_owned(), key: key.clone(), status: Status::Inactive }).collect::<Vec<_>>()
    };
    let made = |user: &str, key: &str, seen: &Objects| {
        let identity = seen.user.as_ref();
        let bucket = (!seen.bucket).then(move || Call::CreateBucket { bucket: user.to_owned() });
        let created = identity.is_none().then(move || [Call::CreateUser { user: user.to_owned() }, Call::CreateAccessKey { user: user.to_owned() }, Call::PutUserPolicy { user: user.to_owned() }]);
        let keyed = match identity.map(move |held| held.keys.get(key)) {
            Some(None) => Some(Call::CreateAccessKey { user: user.to_owned() }),
            Some(Some(Status::Inactive)) => Some(Call::UpdateAccessKey { user: user.to_owned(), key: key.to_owned(), status: Status::Active }),
            Some(Some(Status::Active)) | None => None,
        };
        let policed = identity.filter(move |held| held.policy.as_ref() != Some(&policy(user))).map(move |_| Call::PutUserPolicy { user: user.to_owned() });
        let others = identity.into_iter().flat_map(move |held| retired(user, held, Some(key)));
        iter::chain(bucket, created.into_iter().flatten()).chain(keyed).chain(policed).chain(others).collect::<Vec<_>>()
    };
    let asked = wanted.iter().map(|share| (share.spelling, share.key)).collect::<BTreeMap<_, _>>();
    let nothing = Objects::default();
    let joined = asked.into_iter().merge_join_by(observed, |&(spelling, _), &(held, _)| spelling.cmp(held.as_str()));
    let changes = joined.flat_map(|pair| match pair {
        EitherOrBoth::Left((spelling, key)) => made(spelling, key, &nothing),
        EitherOrBoth::Both((spelling, key), (_, seen)) => made(spelling, key, seen),
        EitherOrBoth::Right((spelling, seen)) => seen.user.iter().flat_map(move |held| retired(spelling.as_str(), held, None)).collect(),
    });
    changes.collect()
}
