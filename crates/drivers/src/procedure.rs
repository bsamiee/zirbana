//! The share procedure of each member, chosen by a `match` over the member that serves an instance's shares (decision 461).
//!
//! What the shares take over what the member's driver observes, and that plan carried out, each at the loopback ports and with the secrets the
//! store's record keeps for the instance.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::string::FromUtf8Error;

use hyper::StatusCode;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_catalog::{Member, ports};
use zirbana_planner::share::{Acl, Call, Kept, Step, Wanted};
use zirbana_store::Instance;
use zirbana_types::{Generated, Refusal};

use crate::{postgres, seaweedfs, valkey};

/// What stops a share procedure.
#[derive(Debug, thiserror::Error)]
pub enum ShareError {
    /// `PGOPTIONS` names settings `sqlx` sends to every session it opens, which a share's statements never take (decision 546).
    #[error("`PGOPTIONS` is set, whose settings every connection of a share procedure would send")]
    Options,
    /// The record holds no password of a login, a role or a user, that a step logs in as or sets.
    #[error("the record holds no password of `{name}`")]
    Unkept { name: String },
    /// The record holds no secret of this word of the instance's own, which a procedure reaches its member with.
    #[error("the record holds no {word} of the instance")]
    Unreached { word: Generated },
    /// The record holds no half of this word of a bucket share's key.
    #[error("the record holds no {word} of `{share}`")]
    Keyless { share: String, word: Generated },
    /// The record holds no loopback port the instance publishes this container port on.
    #[error("the record holds no loopback port of container port {port}")]
    Unported { port: u16 },
    /// A member that serves no share of its own.
    #[error("{member} serves no share")]
    Unshared { member: Member },
    /// The plan refuses a share, each refusal named.
    #[error("the shares are refused")]
    Refused(NEVec<Refusal>),
    /// A database holding the work schema at another version than the engine's, whose rows no step of this release changes (decision 560).
    #[error("database `{database}` holds version {installed} of the work schema, where this engine installs version {}", zirbana_catalog::WORK_VERSION)]
    Version { database: String, installed: i32 },
    #[error("PostgreSQL refused `{role}` on database `{database}`")]
    Postgres { role: String, database: String, source: sqlx::Error },
    /// A file of a share's folder whose bytes are no UTF-8, which PostgreSQL takes no statement in.
    #[error("`{}` holds no UTF-8 text", file.display())]
    Text { file: PathBuf, source: FromUtf8Error },
    #[error("the folder `{}`", folder.display())]
    Folder { folder: PathBuf, source: ignore::Error },
    /// Valkey refused the connection of its default user, `AUTH`, or an `ACL` command, `GETUSER`, `SETUSER`, or `SAVE`.
    #[error("Valkey refused `{command}` of user `{user}`")]
    Valkey { user: String, command: &'static str, source: redis::RedisError },
    /// A bucket share's spelling `rusty-s3` takes no bucket by.
    #[error("`{share}` names no bucket")]
    Bucket { share: String, source: rusty_s3::BucketError },
    #[error("`{call}` of `{share}` was not answered")]
    Sent { call: &'static str, share: String, source: hyper_util::client::legacy::Error },
    #[error("`{call}` of `{share}` was answered in part")]
    Read { call: &'static str, share: String, source: hyper::Error },
    /// An answer of no status the call succeeds or reads absence by, with the body the server wrote.
    #[error("`{call}` of `{share}` was answered {status}: {body}")]
    Answered { call: &'static str, share: String, status: StatusCode, body: String },
    /// An answer of success whose body holds none of what the call reads.
    #[error("`{call}` of `{share}` was answered with no reply it reads")]
    Reply { call: &'static str, share: String, source: quick_xml::DeError },
    /// A policy `GetUserPolicy` gave that is no JSON.
    #[error("the policy of `{share}` is no JSON")]
    Policy { share: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(transparent)]
    Endpoint(#[from] url::ParseError),
    #[error(transparent)]
    Request(#[from] hyper::http::Error),
    #[error(transparent)]
    File(#[from] io::Error),
}

/// What one instance's shares take, by the member that serves them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    Databases(Vec<Step>),
    Users(Vec<Acl>),
    Buckets(Vec<Call>),
}

/// Each secret of `name` the record keeps for the instance, its own or a share's.
fn secret(held: &Instance, name: Generated) -> Result<&SecretString, ShareError> { held.secrets.get(&name).ok_or_else(|| ShareError::Unreached { word: name }) }

/// The loopback port of each container port a member publishes, as the record keeps them (decision 360), a member publishing another count of
/// ports than its procedure reaches serving no share.
fn ported<const COUNT: usize>(held: &Instance, member: Member) -> Result<[u16; COUNT], ShareError> {
    let published = ports(member).iter().map(|port| held.ports.get(&port.get()).copied().ok_or(ShareError::Unported { port: port.get() })).collect::<Result<Vec<_>, _>>()?;
    published.try_into().map_err(|_: Vec<u16>| ShareError::Unshared { member })
}

/// Each secret every share of the instance keeps, by its name, which a login's is its role or user.
fn passwords(held: &Instance) -> BTreeMap<String, SecretString> { held.shares.values().flat_map(|share| share.secrets.iter().map(|(name, text)| (name.clone(), text.clone()))).collect() }

/// The steps of one instance's shares over what its member's driver observes of each share a request wants and each its record holds.
///
/// A database share reads every field of `wanted`, and a cache's, kept data's, or bucket's its spelling alone; `held` is the record of the
/// instance once the store drew each wanted share's secrets (decision 463).
pub async fn planned(member: Member, held: &Instance, wanted: &[Wanted<'_>]) -> Result<Plan, ShareError> {
    let spellings = wanted.iter().map(|share| share.spelling).chain(held.shares.keys().map(String::as_str)).collect::<BTreeSet<_>>();
    match member {
        Member::Postgres => {
            let [server, pooler] = ported(held, member)?;
            let (password, keys) = (secret(held, Generated::Password)?, passwords(held));
            let observed = postgres::observed(&postgres::Address { server, pooler, password }, spellings, &keys).await?;
            zirbana_planner::share::planned(wanted, &observed).map(Plan::Databases).map_err(ShareError::Refused)
        }
        Member::Valkey => {
            let [port] = ported(held, member)?;
            let observed = valkey::observed(&valkey::Address { port, password: secret(held, Generated::Password)? }, spellings, &passwords(held)).await?;
            Ok(Plan::Users(zirbana_planner::share::users(&wanted.iter().map(|share| share.spelling).collect::<Vec<_>>(), &observed)))
        }
        Member::Seaweedfs => {
            let [port] = ported(held, member)?;
            let address = seaweedfs::Address { port, key: secret(held, Generated::AccessKeyId)?, secret: secret(held, Generated::SecretAccessKey)? };
            let observed = seaweedfs::observed(&address, spellings).await?;
            let keys = wanted.iter().map(|share| seaweedfs::kept(held, share.spelling, Generated::AccessKeyId).map(|key| (share.spelling, key))).collect::<Result<Vec<_>, _>>()?;
            let kept = keys.iter().map(|(spelling, key)| Kept { spelling, key: key.expose_secret() }).collect::<Vec<_>>();
            Ok(Plan::Buckets(zirbana_planner::share::calls(&kept, &observed)))
        }
        Member::Rustfs | Member::Traefik | Member::Zitadel => Err(ShareError::Unshared { member }),
    }
}

/// Carries out a plan of one instance's shares in its order, on the member its kind names, each secret its record's.
pub async fn carried(held: &Instance, plan: &Plan) -> Result<(), ShareError> {
    match plan {
        Plan::Databases(steps) => {
            let [server, pooler] = ported(held, Member::Postgres)?;
            postgres::created(&postgres::Address { server, pooler, password: secret(held, Generated::Password)? }, steps, &passwords(held)).await
        }
        Plan::Users(steps) => {
            let [port] = ported(held, Member::Valkey)?;
            valkey::created(&valkey::Address { port, password: secret(held, Generated::Password)? }, steps, &passwords(held)).await
        }
        Plan::Buckets(calls) => {
            let [port] = ported(held, Member::Seaweedfs)?;
            seaweedfs::created(&seaweedfs::Address { port, key: secret(held, Generated::AccessKeyId)?, secret: secret(held, Generated::SecretAccessKey)? }, calls, held).await
        }
    }
}
