//! The database shares of one PostgreSQL instance, as steps over what a driver observed.
//!
//! What each request wants, what a driver observed of its roles and its database, and the steps that bring the second to the first, or every
//! refusal of its folder (decisions 277, 278, 328 to 330, 337, 461 to 463, 550, and 551).

use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use itertools::{Either, Itertools as _};
use nonempty_collections::NEVec;
use zirbana_types::{By, Field, Owner, Refusal, Subject};

/// A database share a request wants.
///
/// It holds its owner, its spelling inside PostgreSQL (decision 271), its extensions, and where its request states `structure` every file
/// under its folder by its path inside the folder, as its caller read them.
#[derive(Debug, Clone, Copy)]
pub struct Wanted<'wanted> {
    pub owner: &'wanted Owner,
    pub spelling: &'wanted str,
    pub extensions: &'wanted BTreeSet<String>,
    pub folder: Option<&'wanted BTreeMap<PathBuf, Vec<u8>>>,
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
/// `pg_extension`, whether `PUBLIC` holds a privilege on it, and whether its runtime role holds what decisions 329 and 330 grant it from its
/// migrator (decisions 277, 462, and 550).
#[derive(Debug, Clone, Default)]
pub struct Database {
    pub owner: String,
    pub comment: Option<String>,
    pub related: bool,
    pub extensions: BTreeSet<String>,
    pub public: bool,
    pub granted: bool,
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
    /// `CREATE EXTENSION IF NOT EXISTS`.
    CreateExtension { database: String, name: String },
    /// The folder's `.sql` files in byte order of their names, in one transaction ending with `COMMENT ON DATABASE` of their hash.
    Apply { database: String, files: Vec<(PathBuf, Vec<u8>)>, hash: String },
}

/// The migrator of a share whose request states `structure`, beside its runtime role of its spelling's own name (decision 329).
#[must_use]
pub fn migrator(spelling: &str) -> String { format!("{spelling}_owner") }

/// The steps of one instance's database shares over what was observed of each, or every refusal of their folders together.
///
/// `observed` holds each share by spelling, a spelling it lacks read as nothing observed. A share's steps run its roles, its database and its
/// owner, its grants, its extensions, then its folder, each kind in byte order of its names, and a share `observed` holds and no request wants
/// retires each role that can still log in. A folder's hash is the lowercase hex SHA-256 of its applied files, each name and each file's bytes
/// behind its length as eight big-endian bytes, in byte order of names (decisions 363 and 462).
pub fn planned(wanted: &[Wanted<'_>], observed: &BTreeMap<String, Observed>) -> Result<Vec<Step>, NEVec<Refusal>> {
    let nothing = Observed::default();
    let asked = wanted.iter().map(|share| share.spelling).collect::<BTreeSet<_>>();
    let retired = |(role, login): (&String, &Login)| match login {
        Login::Passed | Login::Refused => Some(Step::Retire { role: role.clone() }),
        Login::Retired => None,
    };
    let (steps, refused) = wanted
        .iter()
        .map(|&Wanted { owner, spelling, extensions, folder }| {
            let (seen, migrator) = (observed.get(spelling).unwrap_or(&nothing), migrator(spelling));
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
            let roles = [Some(spelling.to_owned()), folder.map(|_| migrator.clone())].into_iter().flatten().filter_map(|role| match seen.roles.get(&role) {
                None => Some(Step::CreateRole { role }),
                Some(Login::Passed) => None,
                Some(Login::Refused) => Some(Step::ResetPassword { role }),
                Some(Login::Retired) => Some(Step::EnableLogin { role }),
            });
            // A migrator no `structure` wants keeps no login (decision 551).
            let stray = seen.roles.get_key_value(&migrator).filter(|_| folder.is_none()).and_then(retired);
            let held = seen.database.as_ref().map(|held| &held.extensions);
            let created = extensions.iter().filter(|name| held.is_none_or(|held| !held.contains(*name))).map(|name| Step::CreateExtension { database: spelling.to_owned(), name: name.clone() });
            let folded = hash.filter(|_| apply).map(|hash| Step::Apply { database: spelling.to_owned(), files: applied.clone(), hash });
            let refused = iter::chain(unrun, changed.then(|| refusal(Field::Structure, By::Changed))).collect::<Vec<_>>();
            (roles.chain(stray).chain(database).chain(created).chain(folded).collect::<Vec<_>>(), refused)
        })
        .unzip::<_, _, Vec<_>, Vec<_>>();
    let unasked = observed.iter().filter(|(spelling, _)| !asked.contains(spelling.as_str())).flat_map(|(_, seen)| seen.roles.iter().filter_map(retired));
    let steps = steps.into_iter().flatten().chain(unasked).collect();
    NEVec::try_from_vec(refused.into_iter().flatten().collect()).map_or(Ok(steps), Err)
}
