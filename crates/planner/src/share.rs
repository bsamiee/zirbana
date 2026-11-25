//! The shares of one instance, as steps over what a driver observed.
//!
//! What each request wants, what a driver observed of it, and the steps that bring the second to the first: a PostgreSQL instance's databases
//! and their roles, or every refusal of their folders (decisions 277, 278, 328 to 330, 337, 461 to 463, 550, 551, and 566), a Valkey instance's
//! users (decisions 262, 279, 484, and 493), and a SeaweedFS instance's buckets and their identities (decisions 281 and 545).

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

/// The `idle_in_transaction_session_timeout` each runtime role takes in its database, as `pg_db_role_setting` holds it (decision 566).
pub const IDLE: &str = "1min";

/// A database share a request wants.
///
/// It holds its owner, its spelling inside PostgreSQL (decision 271), its extensions, where its request states `structure` every file under its
/// folder by its path inside the folder, as its caller read them, and the replicas of the processes that reach it, each holding one pool of
/// four connections (decision 306).
#[derive(Debug, Clone, Copy)]
pub struct Wanted<'wanted> {
    pub owner: &'wanted Owner,
    pub spelling: &'wanted str,
    pub extensions: &'wanted BTreeSet<String>,
    pub folder: Option<&'wanted BTreeMap<PathBuf, Vec<u8>>>,
    pub replicas: u16,
    /// The work schema's row of each queue and stream its app names, none where it names none (decision 560).
    pub work: &'wanted [Row],
    /// The login role of each sender holding no PostgreSQL request, granted `send` and `emit` alone in it (decision 283).
    pub senders: &'wanted [String],
}

/// A row of the work schema's `zirbana.queue`: a queue or a stream by its name inside the schema, and where it commits (decisions 560 and 572).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Row {
    pub name: String,
    pub stream: bool,
    pub home: Home,
}

/// Where a row's queue or stream commits: in its database, its finished and dead work or its entries kept for that long, or in the database of
/// the app named, the row an outbox (decision 562).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Home {
    Here(SignedDuration),
    There { receiver: String },
}

/// What a driver observed of one PostgreSQL server: the bytes free on the volume of its data, and each share by spelling.
#[derive(Debug, Clone, Default)]
pub struct Server {
    pub free: u64,
    pub shares: BTreeMap<String, Observed>,
}

/// What a driver observed of one share: each of its roles `pg_roles` holds, by name, and its database where `pg_database` holds one.
#[derive(Debug, Clone, Default)]
pub struct Observed {
    pub roles: BTreeMap<String, Login>,
    pub database: Option<Database>,
}

/// How a role of a share logs in through `PgBouncer` with its record's password (decision 461).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    Passed,
    /// Refused on its password, which a hand edit of the record or of the server leaves.
    Refused,
    /// Held by `pg_roles` with no `rolcanlogin`, as decision 278 retires it.
    Retired,
}

/// A share's database as a driver observed it.
///
/// It holds its owner by `datdba`, the comment `shobj_description` reads, whether a relation no extension made sits in its schemas, its
/// `pg_extension`, whether `PUBLIC` holds a privilege on it, whether its runtime role holds what decisions 329 and 330 grant it from its
/// migrator (decisions 277, 462, and 550), and that role's bound where it holds a `CONNECTION LIMIT` and the database sets it a
/// `temp_file_limit` beside the `idle_in_transaction_session_timeout` of `IDLE` (decision 566).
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

/// The work schema of a share's database as a driver observed it.
///
/// It holds each row of `zirbana.queue`, whether the runtime role of the database's name holds every table, sequence, and function of the
/// schema, and each role granted `CONNECT`, the schema's `USAGE`, and `send` and `emit`.
#[derive(Debug, Clone, Default)]
pub struct Work {
    pub rows: BTreeSet<Row>,
    pub used: bool,
    pub senders: BTreeSet<String>,
}

/// A runtime role's `CONNECTION LIMIT` and its `temp_file_limit` in kB, each in PostgreSQL's own `int4` (decision 566).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bound {
    pub connections: i32,
    pub temp: i32,
}

/// One step of a database share.
///
/// Each runs as `postgres`, connected to the share's database once it exists, but `Apply`, run as its migrator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// `CREATE ROLE … LOGIN PASSWORD` with its record's password.
    CreateRole { role: String },
    /// `ALTER ROLE … PASSWORD` with its record's password, for a login refused on it.
    ResetPassword { role: String },
    /// `ALTER ROLE … LOGIN PASSWORD` with its record's password, for a retired role whose share is asked again.
    EnableLogin { role: String },
    /// `ALTER ROLE … NOLOGIN`, which keeps every object it owns (decision 278).
    Retire { role: String },
    /// `CREATE DATABASE … OWNER`, which leaves `PUBLIC` its `CONNECT` and `TEMPORARY` until `Grant`.
    CreateDatabase { name: String, owner: String },
    /// `ALTER DATABASE … OWNER TO`, for a database the folder takes as fresh under another owner (decision 551).
    Own { database: String, owner: String },
    /// `REVOKE ALL ON DATABASE … FROM PUBLIC`, and for a migrator the runtime role's `CONNECT` and `TEMPORARY` and the default privileges of
    /// decision 330.
    Grant { database: String, owner: String },
    /// `ALTER ROLE … CONNECTION LIMIT` of the runtime role of the database's name, and `ALTER ROLE … IN DATABASE … SET` of its
    /// `idle_in_transaction_session_timeout` and its `temp_file_limit` there.
    Bound { database: String, bound: Bound },
    /// `CREATE EXTENSION IF NOT EXISTS`.
    CreateExtension { database: String, name: String },
    /// `GRANT CONNECT, CREATE` on the database to its mover, which then runs the work schema's SQL where the database holds none, so the mover
    /// owns every object of it (decisions 560 and 562).
    Install { database: String, mover: String },
    /// The row of `zirbana.queue` of a queue or a stream, `zirbana.home` of one homed there and an upsert of an outbox row.
    Queue { database: String, row: Row },
    /// `USAGE` of the work schema, every right on its tables' rows and its sequences, and `EXECUTE` of its functions, for the runtime role of the
    /// database's name.
    Use { database: String, role: String },
    /// `CONNECT` on the database, `USAGE` of the work schema, and `EXECUTE` of `send` and `emit` alone, which run with their definer's rights,
    /// for a sender's role (decision 283).
    Send { database: String, role: String },
    /// The folder's `.sql` files in byte order of their names, in one transaction ending with `COMMENT ON DATABASE` of their hash.
    Apply { database: String, files: Vec<(PathBuf, Vec<u8>)>, hash: String },
}

/// The migrator of a share whose request states `structure`, beside its runtime role of its spelling's own name (decision 329).
#[must_use]
pub fn migrator(spelling: &str) -> String { format!("{spelling}_owner") }

/// The rows of a resolved database share's work schema and the login role of each sender it admits, each as PostgreSQL holds it.
///
/// A queue or a stream is named by its spelling, an outbox row's home by the app whose database it is, and a role by its sender's spelling
/// (decisions 271 and 283).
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

/// The mover's role in a share's database that holds the work schema, which takes from its outbox, admits into its homes, and keeps its
/// retention (decisions 283 and 562).
#[must_use]
pub fn mover(spelling: &str) -> String { format!("{spelling}_mover") }

/// The steps of one instance's database shares over what was observed of its server, or every refusal of their folders together.
///
/// `observed` holds each share by spelling, a spelling it lacks read as nothing observed. A share's steps run its roles, its database and its
/// owner, its grants, its runtime role's bound, its extensions, then its folder, each kind in byte order of its names, and a share `observed`
/// holds and no request wants retires each role that can still log in. A folder's hash is the lowercase hex SHA-256 of its applied files, each
/// name and each file's bytes behind its length as eight big-endian bytes, in byte order of names (decisions 363 and 462).
///
/// Each asked runtime role takes a `CONNECTION LIMIT` of its replicas times four and two more, and one `temp_file_limit` per process, the
/// largest power of two in kB whose product with the sum of those limits stays under half the free volume, capped at 2^30 under `INT_MAX`, so
/// a volume whose free bytes moved by less than half between two plans leaves every bound held (decision 566).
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
                (true, false) => Either::Right(refusal(Field::Sql(path.display().to_string()), By::Nested)),
                (false, _) => Either::Right(refusal(Field::Sql(path.display().to_string()), By::Cased)),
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
            // A database the folder takes as fresh: one this plan makes, or one holding no comment and no relation, a failed folder's (decision 462).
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
            // A migrator no `structure` wants keeps no login (decision 551).
            let stray = seen.roles.get_key_value(&migrator).filter(|_| folder.is_none()).and_then(retired);
            // A mover no row wants keeps no login.
            let unmoved = seen.roles.get_key_value(&mover).filter(|_| work.is_empty()).and_then(retired);
            let held = seen.database.as_ref();
            let bounded = (held.and_then(|held| held.bound) != Some(bound)).then(|| Step::Bound { database: spelling.to_owned(), bound });
            let created =
                extensions.iter().filter(|name| held.is_none_or(|held| !held.extensions.contains(*name))).map(|name| Step::CreateExtension { database: spelling.to_owned(), name: name.clone() });
            // The work schema where its rows ask for one, each row it lacks, and each grant of it its runtime role and its senders lack.
            let schema = held.and_then(|held| held.work.as_ref()).filter(|_| worked);
            let installed = (worked && schema.is_none()).then(|| Step::Install { database: spelling.to_owned(), mover });
            let rows = work.iter().filter(|row| schema.is_none_or(|schema| !schema.rows.contains(*row))).map(|row| Step::Queue { database: spelling.to_owned(), row: row.clone() });
            let used = (worked && schema.is_none_or(|schema| !schema.used)).then(|| Step::Use { database: spelling.to_owned(), role: spelling.to_owned() });
            let sending = senders.iter().filter(|role| schema.is_none_or(|schema| !schema.senders.contains(*role))).map(|role| Step::Send { database: spelling.to_owned(), role: role.clone() });
            let folded = hash.filter(|_| apply).map(|hash| Step::Apply { database: spelling.to_owned(), files: applied.clone(), hash });
            let refused = iter::chain(unrun, changed.then(|| refusal(Field::Structure, By::Changed))).collect::<Vec<_>>();
            let steps = roles.chain(stray).chain(unmoved).chain(database).chain(bounded).chain(created).chain(installed).chain(rows).chain(used).chain(sending).chain(folded);
            (steps.collect::<Vec<_>>(), refused)
        })
        .unzip::<_, _, Vec<_>, Vec<_>>();
    // A share the record holds as a mover's or a sender's login is asked where a wanted database takes that role.
    let roled = |spelling: &str| {
        wanted.iter().any(|share| share.spelling == spelling || (!share.work.is_empty() && mover(share.spelling) == spelling) || share.senders.iter().any(|sender| sender == spelling))
    };
    let unasked = shares.iter().filter(|(spelling, _)| !roled(spelling));
    let steps = steps.into_iter().flatten().chain(unasked.flat_map(|(_, seen)| seen.roles.iter().filter_map(retired))).collect();
    NEVec::try_from_vec(refused.into_iter().flatten().collect()).map_or(Ok(steps), Err)
}

/// The rules of a cache's or kept data's user `user` of decision 279, its password as the lowercase hex of its SHA-256.
///
/// They stand in the order and form `ACL GETUSER` reads them back: its flag, its password, its keys, its channels, and its commands.
/// `ACL SETUSER <user> reset` takes them, since `#` adds a password beside those a user holds and `reset` alone flushes them with its keys and
/// channels, so a user set again holds its record's password alone (`valkey@9.2.0:src/acl.c:1804-1820`, `:1860-1870`). The separator of
/// `~<user>:*` keeps the prefix from matching another user whose spelling begins with this one's.
#[must_use]
pub fn rules(user: &str, password: &SecretString) -> Vec<String> {
    let hash = format!("#{}", hex::encode(Hash::hash(password.expose_secret().as_bytes())));
    iter::chain(["on".to_owned(), hash, format!("~{user}:*"), format!("&{user}:*")], ["+@all", "-@admin", "-@dangerous", "+info"].map(str::to_owned)).collect()
}

/// A share user as `ACL GETUSER` read it, against its rules and its record's password (decision 461).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum User {
    /// On under its rules and its record's password alone.
    Current,
    /// On under other rules or another password, as a hand edit of the server or of the record leaves it.
    Stale,
    /// Set `off`, as decision 278 retires it, its keys kept.
    Off,
}

/// One step of a Valkey instance's users.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acl {
    /// `ACL SETUSER` of the user's `rules` under its record's password.
    Set { user: String },
    /// `ACL SETUSER <user> off`, which keeps its keys (decision 278).
    Off { user: String },
    /// `ACL SAVE`, which writes the users to the ACL file Docker's restart reads (decision 262).
    Save,
}

/// The steps of one instance's share users over what `ACL GETUSER` read of each, `observed` lacking a user it found none of.
///
/// A wanted user takes its rules where it is missing, as after a recreate uploads the file of decision 493 over the saved one, stale, or
/// `off`; a user `observed` holds and no request wants is set `off` where it is on; and a plan that changes a user ends with one `ACL SAVE`.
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

/// The policy a bucket share's identity takes: read, write, list, and tagging on its bucket and its objects alone (decision 281).
///
/// SeaweedFS reads `s3:DeleteObject` as a write and `s3:ListBucket` on the bucket as its listing, and its key deletes no bucket, which
/// `Admin:<bucket>` alone allows (phase 06 plan refresh trial, section 05.3 row 05).
#[must_use]
pub fn policy(bucket: &str) -> Value {
    let actions = ["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:ListBucket", "s3:GetObjectTagging", "s3:PutObjectTagging"];
    json!({ "Version": "2012-10-17", "Statement": [{ "Effect": "Allow", "Action": actions, "Resource": [format!("arn:aws:s3:::{bucket}"), format!("arn:aws:s3:::{bucket}/*")] }] })
}

/// A bucket share a request wants, by its spelling, which names its bucket and its identity alike, and its record's access key id.
#[derive(Debug, Clone, Copy)]
pub struct Kept<'kept> {
    pub spelling: &'kept str,
    pub key: &'kept str,
}

/// What a driver observed of one bucket share: whether an admin-signed `HeadBucket` answered, and its identity where `GetUser` found it.
#[derive(Debug, Clone, Default)]
pub struct Objects {
    pub bucket: bool,
    pub user: Option<Identity>,
}

/// A bucket share's identity as a driver observed it (decision 545).
///
/// It holds each access key `ListAccessKeys` lists of it by its id, whether its `Status` is `Active`, and the policy `GetUserPolicy` gives
/// under its spelling, where it holds one.
#[derive(Debug, Clone, Default)]
pub struct Identity {
    pub keys: BTreeMap<String, bool>,
    pub policy: Option<Value>,
}

/// One IAM or S3 call of a bucket share, each signed by the admin key (decisions 281 and 544).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    CreateBucket {
        bucket: String,
    },
    CreateUser {
        user: String,
    },
    /// `CreateAccessKey` of the record's access key id and secret, which SeaweedFS takes from its caller.
    CreateAccessKey {
        user: String,
    },
    /// `UpdateAccessKey Status=Active` of an inactive key the record holds, for a share asked again (decision 545).
    Enable {
        user: String,
        key: String,
    },
    /// `PutUserPolicy` of `policy` under the share's spelling.
    PutUserPolicy {
        user: String,
    },
    /// `UpdateAccessKey Status=Inactive`, which keeps its bucket and its objects (decisions 278 and 545).
    Retire {
        user: String,
        key: String,
    },
}

/// The calls of one instance's bucket shares over what was observed of each, `observed` holding each share by spelling and a spelling it lacks
/// read as nothing observed.
///
/// A wanted share takes its bucket before its identity, since `CreateUser` and its key check no bucket (gap 04.8 row 04 of the phase 06 plan),
/// then its identity, its record's key, made where it is missing and enabled where it is inactive, and its policy where the one it holds differs,
/// and retires every other active key of its identity, which no record holds. A share `observed` holds and no request wants retires each active
/// key of its identity and keeps its bucket.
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
