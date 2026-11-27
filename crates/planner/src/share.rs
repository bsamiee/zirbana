use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use itertools::{Either, Itertools as _};
use jiff::SignedDuration;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret as _, SecretString};
use serde_json::{Value, json};
use zirbana_catalog::Category;
use zirbana_types::{By, Field, Owner, Refusal, Subject};

pub const IDLE: &str = "1min";

#[derive(Debug, Clone, Copy)]
pub struct Wanted<'wanted> {
    pub owner: &'wanted Owner,
    pub spelling: &'wanted str,
    pub extensions: &'wanted BTreeSet<String>,
    pub folder: Option<&'wanted BTreeMap<PathBuf, Vec<u8>>>,
    pub replicas: u16,
    pub work: &'wanted [Row],
    pub senders: &'wanted [String],
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Row {
    pub name: String,
    pub stream: bool,
    pub home: Home,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Home {
    Here(SignedDuration),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    Passed,
    Refused,
    Retired,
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
    Grant { database: String, owner: String },
    Bound { database: String, bound: Bound },
    CreateExtension { database: String, name: String },
    Install { database: String, mover: String },
    Queue { database: String, row: Row },
    Use { database: String, role: String },
    Send { database: String, role: String },
    Apply { database: String, files: Vec<(PathBuf, Vec<u8>)>, hash: String },
}

#[must_use]
pub fn migrator(spelling: &str) -> String { format!("{spelling}_owner") }

#[must_use]
pub fn worked(work: &BTreeSet<zirbana_resolver::Work>, senders: &BTreeSet<Owner>) -> (Vec<Row>, Vec<String>) {
    let rows = work.iter().map(|zirbana_resolver::Work { name, stream, home }| {
        let home = match home {
            zirbana_resolver::Home::Here(retention) => Home::Here(*retention.as_ref()),
            zirbana_resolver::Home::There(Owner::App { app, key: _ }) => Home::There { receiver: app.name.to_string() },
            zirbana_resolver::Home::There(Owner::Backend { name: receiver }) => Home::There { receiver: receiver.to_string() },
        };
        Row { name: zirbana_resolver::spelled(name, if *stream { Category::Stream } else { Category::Queue }), stream: *stream, home }
    });
    (rows.collect(), senders.iter().map(|sender| zirbana_resolver::spelled(sender, Category::RelationalDatabase)).collect())
}

#[must_use]
pub fn mover(spelling: &str) -> String { format!("{spelling}_mover") }

pub fn planned(wanted: &[Wanted<'_>], observed: &Server) -> Result<Vec<Step>, NEVec<Refusal>> {
    let (Server { free, shares }, nothing) = (observed, Observed::default());
    let limit = |replicas: u16| i32::from(replicas) * 4 + 2;
    let connections = wanted.iter().map(|share| u64::from(limit(share.replicas).unsigned_abs())).sum::<u64>();
    let temp = free.saturating_sub(1).checked_div(2048 * connections).and_then(u64::checked_ilog2).map_or(0, |power| 1 << power.min(30));
    let retired = |(role, login): (&String, &Login)| match login {
        Login::Passed | Login::Refused => Some(Step::Retire { role: role.clone() }),
        Login::Retired => None,
    };
    let (steps, refused) = wanted
        .iter()
        .map(|&Wanted { owner, spelling, extensions, folder, replicas, work, senders }| {
            let (seen, migrator, mover) = (shares.get(spelling).unwrap_or(&nothing), migrator(spelling), mover(spelling));
            let bound = Bound { connections: limit(replicas), temp };
            let refusal = |field: Field, by: By| Refusal::Unhonored { subject: Subject::Owner(owner.clone()), field, by };
            let sql = folder.into_iter().flatten().filter(|(path, _)| path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("sql")));
            let (applied, unrun) = sql.partition_map::<Vec<_>, Vec<_>, _, _, _>(|(path, bytes)| match (path.extension() == Some(OsStr::new("sql")), path.parent() == Some(Path::new(""))) {
                (true, true) => Either::Left((path.clone(), bytes.clone())),
                (true, false) => Either::Right(refusal(Field::Entry(Box::new(("structure", path.display().to_string()))), By::Nested)),
                (false, _) => Either::Right(refusal(Field::Entry(Box::new(("structure", path.display().to_string()))), By::Cased)),
            });
            let pieces = applied.iter().flat_map(|(path, bytes)| [path.as_os_str().as_encoded_bytes(), bytes.as_slice()]);
            let hash = folder.map(|_| {
                let digest = pieces.fold(Hash::new(), |mut digest, piece| {
                    digest.update((piece.len() as u64).to_be_bytes());
                    digest.update(piece);
                    digest
                });
                hex::encode(digest.finalize())
            });
            let wants = if folder.is_some() { migrator.as_str() } else { spelling };
            let fresh = |held: &Database| held.comment.is_none() && !held.related;
            let (apply, changed) = match (&hash, &seen.database) {
                (_, None) => (hash.is_some(), false),
                (Some(hash), Some(held)) if held.comment.as_ref() == Some(hash) => (false, false),
                (Some(_), Some(held)) => (fresh(held), !fresh(held)),
                (None, Some(held)) => (false, held.comment.is_some()),
            };
            let grant = Step::Grant { database: spelling.to_owned(), owner: wants.to_owned() };
            let database = seen.database.as_ref().map_or_else(
                || vec![Step::CreateDatabase { name: spelling.to_owned(), owner: wants.to_owned() }, grant.clone()],
                |held| {
                    let own = (fresh(held) && held.owner != wants).then(|| Step::Own { database: spelling.to_owned(), owner: wants.to_owned() });
                    iter::chain(own, (held.public || (folder.is_some() && !held.granted)).then(|| grant.clone())).collect()
                },
            );
            let worked = !work.is_empty();
            let roles = [Some(spelling.to_owned()), folder.map(|_| migrator.clone()), worked.then(|| mover.clone())].into_iter().flatten().chain(senders.iter().cloned()).collect::<BTreeSet<_>>();
            let roles = roles.into_iter().filter_map(|role| match shares.values().find_map(|held| held.roles.get(&role)) {
                None => Some(Step::CreateRole { role }),
                Some(Login::Passed) => None,
                Some(Login::Refused) => Some(Step::ResetPassword { role }),
                Some(Login::Retired) => Some(Step::EnableLogin { role }),
            });
            let stray = seen.roles.get_key_value(&migrator).filter(|_| folder.is_none()).and_then(retired);
            let unmoved = seen.roles.get_key_value(&mover).filter(|_| work.is_empty()).and_then(retired);
            let held = seen.database.as_ref();
            let bounded = (held.and_then(|held| held.bound) != Some(bound)).then(|| Step::Bound { database: spelling.to_owned(), bound });
            let created =
                extensions.iter().filter(|name| held.is_none_or(|held| !held.extensions.contains(*name))).map(|name| Step::CreateExtension { database: spelling.to_owned(), name: name.clone() });
            let schema = held.and_then(|held| held.work.as_ref()).filter(|_| worked);
            let installed = (worked && schema.is_none()).then(|| Step::Install { database: spelling.to_owned(), mover });
            let rows = work.iter().filter(|row| schema.is_none_or(|schema| !schema.rows.contains(*row))).map(|row| Step::Queue { database: spelling.to_owned(), row: row.clone() });
            let used = (worked && schema.is_none_or(|schema| !schema.used)).then(|| Step::Use { database: spelling.to_owned(), role: spelling.to_owned() });
            let sending = senders.iter().filter(|role| schema.is_none_or(|schema| !schema.senders.contains(*role))).map(|role| Step::Send { database: spelling.to_owned(), role: role.clone() });
            let folded = hash.filter(|_| apply).map(|hash| Step::Apply { database: spelling.to_owned(), files: applied.clone(), hash });
            let refused = iter::chain(unrun, changed.then(|| refusal(Field::Option("structure"), By::Changed))).collect::<Vec<_>>();
            let steps = roles.chain(stray).chain(unmoved).chain(database).chain(bounded).chain(created).chain(installed).chain(rows).chain(used).chain(sending).chain(folded);
            (steps.collect::<Vec<_>>(), refused)
        })
        .unzip::<_, _, Vec<_>, Vec<_>>();
    let roled = |spelling: &str| {
        wanted.iter().any(|share| share.spelling == spelling || (!share.work.is_empty() && mover(share.spelling) == spelling) || share.senders.iter().any(|sender| sender == spelling))
    };
    let unasked = shares.iter().filter(|(spelling, _)| !roled(spelling));
    let steps = steps.into_iter().flatten().chain(unasked.flat_map(|(_, seen)| seen.roles.iter().filter_map(retired))).collect();
    NEVec::try_from_vec(refused.into_iter().flatten().collect()).map_or(Ok(steps), Err)
}

#[must_use]
pub fn rules(user: &str, password: &SecretString) -> Vec<String> {
    let hash = format!("#{}", hex::encode(Hash::hash(password.expose_secret().as_bytes())));
    iter::chain(["on".to_owned(), hash, format!("~{user}:*"), format!("&{user}:*")], ["+@all", "-@admin", "-@dangerous", "+info"].map(str::to_owned)).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum User {
    Current,
    Stale,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acl {
    Set { user: String },
    Off { user: String },
    Save,
}

#[must_use]
pub fn users(wanted: &[&str], observed: &BTreeMap<String, User>) -> Vec<Acl> {
    let set = wanted.iter().filter(|user| observed.get(**user) != Some(&User::Current)).map(|user| Acl::Set { user: (*user).to_owned() });
    let unasked = observed.iter().filter(|(user, _)| !wanted.contains(&user.as_str()));
    let off = unasked.filter_map(|(user, state)| match state {
        User::Current | User::Stale => Some(Acl::Off { user: user.clone() }),
        User::Off => None,
    });
    let changed = set.chain(off).collect::<Vec<_>>();
    let save = (!changed.is_empty()).then_some(Acl::Save);
    iter::chain(changed, save).collect()
}

#[must_use]
pub fn policy(bucket: &str) -> Value {
    let actions = ["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:ListBucket", "s3:GetObjectTagging", "s3:PutObjectTagging"];
    json!({ "Version": "2012-10-17", "Statement": [{ "Effect": "Allow", "Action": actions, "Resource": [format!("arn:aws:s3:::{bucket}"), format!("arn:aws:s3:::{bucket}/*")] }] })
}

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
    pub keys: BTreeMap<String, bool>,
    pub policy: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    CreateBucket { bucket: String },
    CreateUser { user: String },
    CreateAccessKey { user: String },
    Enable { user: String, key: String },
    PutUserPolicy { user: String },
    Retire { user: String, key: String },
}

#[must_use]
pub fn calls(wanted: &[Kept<'_>], observed: &BTreeMap<String, Objects>) -> Vec<Call> {
    let nothing = Objects::default();
    let retired = |user: &str, identity: &Identity, kept: Option<&str>| {
        let active = identity.keys.iter().filter(move |(key, active)| **active && Some(key.as_str()) != kept);
        active.map(|(key, _)| Call::Retire { user: user.to_owned(), key: key.clone() }).collect::<Vec<_>>()
    };
    let asked = wanted.iter().flat_map(|&Kept { spelling, key }| {
        let seen = observed.get(spelling).unwrap_or(&nothing);
        let user = || spelling.to_owned();
        let bucket = (!seen.bucket).then(|| Call::CreateBucket { bucket: user() });
        let identity = match &seen.user {
            None => vec![Call::CreateUser { user: user() }, Call::CreateAccessKey { user: user() }, Call::PutUserPolicy { user: user() }],
            Some(identity) => {
                let made = match identity.keys.get(key) {
                    None => Some(Call::CreateAccessKey { user: user() }),
                    Some(false) => Some(Call::Enable { user: user(), key: key.to_owned() }),
                    Some(true) => None,
                };
                let policed = (identity.policy.as_ref() != Some(&policy(spelling))).then(|| Call::PutUserPolicy { user: user() });
                iter::chain(made, policed).chain(retired(spelling, identity, Some(key))).collect()
            }
        };
        iter::chain(bucket, identity)
    });
    let unasked = observed.iter().filter(|(spelling, _)| !wanted.iter().any(|share| share.spelling == spelling.as_str()));
    let unasked = unasked.flat_map(|(spelling, seen)| seen.user.iter().flat_map(|identity| retired(spelling, identity, None)));
    asked.chain(unasked).collect()
}
