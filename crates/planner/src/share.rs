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
use zirbana_document::postgres::{EngineRole, Extension, engine_role};
use zirbana_document::{By, Category, Field, Owner, Refusal, Subject};
use zirbana_resolver::spelled;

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
pub enum Access {
    Set,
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

pub const FIXTURE_REPLICAS: usize = 1;

// --- [MODELS] --------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Copy)]
pub struct Wanted<'wanted> {
    pub owner: &'wanted Owner,
    pub spelling: &'wanted str,
    pub extensions: &'wanted BTreeSet<Extension>,
    pub folder: Option<&'wanted BTreeMap<PathBuf, Vec<u8>>>,
    pub replicas: usize,
    pub work: &'wanted [Row],
    pub lock: bool,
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
    pub limits: Option<Vec<u8>>,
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
    pub current: bool,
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
    CreateExtension { database: String, name: Extension },
    Install { database: String, mover: String },
    Queue { database: String, row: Row },
    Use { database: String, role: String },
    Send { database: String, role: String },
    Apply { database: String, files: Vec<(PathBuf, Vec<u8>)>, hash: String },
    Limits { file: Vec<u8> },
}

// --- [VALKEY]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    On,
    Off,
    AllKeys,
    AllCommands,
    NoPass,
    Hash(String),
    Key(String),
    Channel(String),
    AddCategory(String),
    RemoveCategory(String),
    AddCommand(String),
    RemoveCommand(String),
    Selector(Vec<Self>),
    Other(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Held {
    pub flags: Vec<Rule>,
    pub hashes: Vec<Rule>,
    pub commands: Vec<Rule>,
    pub keys: Vec<Rule>,
    pub channels: Vec<Rule>,
    pub selectors: Vec<Rule>,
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
    pub lock: bool,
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
pub enum Action {
    CreateBucket { bucket: String },
    CreateUser { user: String },
    CreateAccessKey { user: String },
    UpdateAccessKey { user: String, key: String, status: Status },
    PutUserPolicy { user: String, policy: Value },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [POSTGRESQL]

#[must_use]
pub fn migrator(spelling: &str) -> String { engine_role(spelling, EngineRole::Migrator) }

#[must_use]
pub fn mover(spelling: &str) -> String { engine_role(spelling, EngineRole::Mover) }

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
                zirbana_resolver::Home::There(app) => Home::There { receiver: app.name().to_string() },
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

pub fn roles<'work>(spelling: &'work str, work: &'work [Row]) -> impl Iterator<Item = String> + 'work {
    let moving = (!work.is_empty()).then(|| mover(spelling));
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

#[must_use]
pub fn template(form: &[u8], files: Option<&BTreeMap<PathBuf, Vec<u8>>>) -> String {
    let pieces = files.into_iter().flatten().flat_map(|(path, bytes)| [path.as_os_str().as_encoded_bytes(), bytes.as_slice()]);
    format!("t_{:.16}", structure_hash(iter::chain([form], pieces)))
}

pub fn planned(wanted: &[Wanted<'_>], observed: &Server) -> Result<Vec<Step>, NEVec<Refusal>> {
    const MOVERS: u64 = 1;
    const SPARE: u64 = 10;
    let Server { free, capacity: Capacity { max_connections, superuser_reserved_connections, reserved_connections, nofile }, limits, shares } = observed;
    #[expect(clippy::expect_used, reason = "A count of connections is at most `max_connections`, which PostgreSQL holds under 2^18")]
    let backends = |count: u64| i32::try_from(count).expect("a count within PostgreSQL's limit of backends");
    let weight = |share: &Wanted<'_>| share.replicas as u64 + 1;
    let total = wanted.iter().map(weight).sum::<u64>();
    let engine = wanted.iter().map(|share| u64::from(share.folder.is_some()) + u64::from(!share.work.is_empty()) * (2 * MOVERS + 1)).sum::<u64>();
    let reserved = u64::from(*superuser_reserved_connections) + u64::from(*reserved_connections) + engine;
    let rest = u64::from(*max_connections).saturating_sub(reserved);
    let portion = |of: u64, share: &Wanted<'_>| of.saturating_mul(weight(share)).checked_div(total).unwrap_or_default();
    let counted = wanted.iter().map(|share| (share, portion(rest, share))).map(|(share, connections)| (share, connections, connections.saturating_sub(share.replicas as u64))).collect::<Vec<_>>();
    let (summed, pooled) = counted.iter().fold((0, 0), |(sum, pools), (_, held, pool)| (sum + held, pools + pool));
    let clients = nofile.saturating_sub(SPARE).saturating_sub(pooled);
    let temp = free.saturating_sub(1).checked_div(2048 * summed).and_then(u64::checked_ilog2).map_or(0, |power| 1 << power.min(30));
    let starved = counted.iter().filter(|(share, connections, _)| *connections < weight(share));
    let starved = starved.map(|(share, _, _)| Refusal::Unhonored {
        subject: Subject::Owner(share.owner.clone()).into(),
        field: Field::Replicas,
        by: By::Capacity(backends(rest)),
        within: Subject::Local.into(),
    });
    let rows = counted.iter().map(|(share, _, pool)| (share.spelling, format!("pool_size={pool} max_user_connections={pool} max_user_client_connections={}", portion(clients, share))));
    let users = rows.collect::<BTreeMap<_, _>>().into_iter().format_with("", |(role, row), line| line(&format_args!("{role} = {row}\n")));
    let file = format!("max_client_conn = {clients}\n\n[users]\n{users}").into_bytes();
    let limited = (limits.as_deref() != Some(file.as_slice())).then_some(Step::Limits { file });
    let logins = shares.values().flat_map(|seen| &seen.roles).collect::<BTreeMap<_, _>>();
    let asked = wanted
        .iter()
        .flat_map(|share| {
            let structured = share.folder.map(move |_| migrator(share.spelling));
            iter::chain([Some(share.spelling.to_owned()), structured].into_iter().flatten(), roles(share.spelling, share.work))
        })
        .collect::<BTreeSet<_>>();
    let roles = asked.iter().merge_join_by(logins, |role, &(held, _)| role.cmp(&held)).filter_map(|joined| match joined {
        EitherOrBoth::Left(role) => Some(Step::CreateRole { role: role.clone() }),
        EitherOrBoth::Both(role, (_, Login::Refused)) => Some(Step::ResetPassword { role: role.clone() }),
        EitherOrBoth::Both(role, (_, Login::Retired)) => Some(Step::EnableLogin { role: role.clone() }),
        EitherOrBoth::Right((role, Login::Passed | Login::Refused)) => Some(Step::Retire { role: role.clone() }),
        EitherOrBoth::Both(_, (_, Login::Passed)) | EitherOrBoth::Right((_, Login::Retired)) => None,
    });
    let reconciled = counted.iter().map(|&(&Wanted { owner, spelling, extensions, folder, replicas: _, work, lock: _ }, connections, _)| {
        let found = shares.get(spelling).and_then(|seen| seen.database.as_ref());
        let refusal = move |field: Field, by: By| Refusal::Unhonored { subject: Subject::Owner(owner.clone()).into(), field, by, within: Subject::Local.into() };
        let read = folder.into_iter().flatten().filter(|(path, _)| sql(path));
        let (applied, unrun) = read.partition_map::<Vec<_>, Vec<_>, _, _, _>(move |(path, bytes)| match (path.extension() == Some(OsStr::new("sql")), path.parent() == Some(Path::new(""))) {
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
        let migrating = folder.map(|_| migrator(spelling));
        let owning = migrating.as_deref().unwrap_or(spelling);
        let bound = Bound { connections: backends(connections), temp };
        let created = found.is_none().then(move || Step::CreateDatabase { name: spelling.to_owned(), owner: owning.to_owned() });
        let owned = found.filter(move |held| fresh && held.owner != owning).map(move |_| Step::Own { database: spelling.to_owned(), owner: owning.to_owned() });
        let granted = found.is_none_or(move |held| held.public || (folder.is_some() && !held.granted)).then(move || Step::Grant { database: spelling.to_owned(), structured: folder.is_some() });
        let bounded = (found.and_then(|held| held.bound) != Some(bound)).then(move || Step::Bound { database: spelling.to_owned(), bound });
        let missing = extensions.iter().filter(move |name| found.is_none_or(move |held| !held.extensions.contains(<&str>::from(**name))));
        let extended = missing.map(move |name| Step::CreateExtension { database: spelling.to_owned(), name: *name });
        let worked = !work.is_empty();
        let schema = found.and_then(|held| held.work.as_ref()).filter(move |_| worked);
        let installed = (worked && schema.is_none_or(|kept| !kept.current)).then(move || Step::Install { database: spelling.to_owned(), mover: mover(spelling) });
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
    let steps = roles.chain(steps.into_iter().flatten()).chain(limited).collect();
    NEVec::try_from_vec(iter::chain(starved, refused.into_iter().flatten()).collect()).map_or(Ok(steps), Err)
}

// --- [VALKEY]

#[must_use]
pub fn rules(user: &str, password: &SecretString) -> Held {
    let hash = hex::encode(Hash::hash(password.expose_secret().as_bytes()));
    let removed = ["admin", "dangerous"].map(|category| Rule::RemoveCategory(category.to_owned()));
    let commands = iter::chain([Rule::AddCategory("all".to_owned())], removed).chain([Rule::AddCommand("info".to_owned())]).collect();
    let pattern = format!("{user}:*");
    let (keys, channels) = (vec![Rule::Key(pattern.clone())], vec![Rule::Channel(pattern)]);
    Held { flags: vec![Rule::On], hashes: vec![Rule::Hash(hash)], commands, keys, channels, selectors: Vec::new() }
}

#[must_use]
pub fn users(wanted: &[(&str, &SecretString)], observed: &BTreeMap<String, Held>) -> Vec<Acl> {
    fn set(rules: &[Rule]) -> BTreeSet<&Rule> { rules.iter().collect() }
    let current = |stated: &Held, held: &Held| {
        let Held { flags, hashes, commands, keys, channels, selectors } = held;
        let stated_rules = [&stated.flags, &stated.hashes, &stated.keys, &stated.channels, &stated.selectors];
        iter::zip([flags, hashes, keys, channels, selectors], stated_rules).all(|(read, asked)| set(read) == set(asked)) && *commands == stated.commands
    };
    let asked = wanted.iter().map(|(user, password)| (*user, rules(user, password))).collect::<BTreeMap<_, _>>();
    let joined = asked.into_iter().merge_join_by(observed, |(user, _), (held, _)| (*user).cmp(held.as_str()));
    let changed = joined.filter_map(|pair| match pair {
        EitherOrBoth::Left((user, _)) => Some(Acl { user: user.to_owned(), access: Access::Set }),
        EitherOrBoth::Both((user, stated), (_, held)) => (!current(&stated, held)).then(|| Acl { user: user.to_owned(), access: Access::Set }),
        EitherOrBoth::Right((user, held)) => (!held.flags.contains(&Rule::Off)).then(|| Acl { user: user.clone(), access: Access::Off }),
    });
    changed.collect()
}

// --- [SEAWEEDFS]

#[must_use]
pub fn policy(bucket: &str, lock: bool) -> Value {
    let actions: &[&str] =
        if lock { &["s3:GetObject", "s3:PutObject", "s3:ListBucket"] } else { &["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:ListBucket", "s3:GetObjectTagging", "s3:PutObjectTagging"] };
    json!({ "Version": "2012-10-17", "Statement": [{ "Effect": "Allow", "Action": actions, "Resource": [format!("arn:aws:s3:::{bucket}"), format!("arn:aws:s3:::{bucket}/*")] }] })
}

#[must_use]
pub fn actions(wanted: &[Kept<'_>], observed: &BTreeMap<String, Objects>) -> Vec<Action> {
    let retired = |user: &str, identity: &Identity, kept: Option<&str>| {
        let active = identity.keys.iter().filter(move |&(key, status)| match status {
            Status::Active => Some(key.as_str()) != kept,
            Status::Inactive => false,
        });
        active.map(move |(key, _)| Action::UpdateAccessKey { user: user.to_owned(), key: key.clone(), status: Status::Inactive }).collect::<Vec<_>>()
    };
    let made = |user: &str, key: &str, lock: bool, seen: &Objects| {
        let (identity, stated) = (seen.user.as_ref(), policy(user, lock));
        let bucket = (!seen.bucket).then(move || Action::CreateBucket { bucket: user.to_owned() });
        let putting = Action::PutUserPolicy { user: user.to_owned(), policy: stated.clone() };
        let created = identity.is_none().then(|| [Action::CreateUser { user: user.to_owned() }, Action::CreateAccessKey { user: user.to_owned() }, putting.clone()]);
        let keyed = match identity.map(move |held| held.keys.get(key)) {
            Some(None) => Some(Action::CreateAccessKey { user: user.to_owned() }),
            Some(Some(Status::Inactive)) => Some(Action::UpdateAccessKey { user: user.to_owned(), key: key.to_owned(), status: Status::Active }),
            Some(Some(Status::Active)) | None => None,
        };
        let policed = identity.filter(|held| held.policy.as_ref() != Some(&stated)).map(|_| putting);
        let others = identity.into_iter().flat_map(move |held| retired(user, held, Some(key)));
        iter::chain(bucket, created.into_iter().flatten()).chain(keyed).chain(policed).chain(others).collect::<Vec<_>>()
    };
    let asked = wanted.iter().map(|share| (share.spelling, (share.key, share.lock))).collect::<BTreeMap<_, _>>();
    let nothing = Objects::default();
    let joined = asked.into_iter().merge_join_by(observed, |&(spelling, _), &(held, _)| spelling.cmp(held.as_str()));
    let changes = joined.flat_map(|pair| match pair {
        EitherOrBoth::Left((spelling, (key, lock))) => made(spelling, key, lock, &nothing),
        EitherOrBoth::Both((spelling, (key, lock)), (_, seen)) => made(spelling, key, lock, seen),
        EitherOrBoth::Right((spelling, seen)) => seen.user.iter().flat_map(move |held| retired(spelling.as_str(), held, None)).collect(),
    });
    changes.collect()
}
