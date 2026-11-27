use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::string::FromUtf8Error;

use hyper::StatusCode;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_catalog::{Member, ports};
use zirbana_planner::share::{Acl, Call, Kept, Step, Wanted};
use zirbana_store::{Instance, Share};
use zirbana_types::{Generated, Refusal};

use crate::{postgres, seaweedfs, valkey};

#[derive(Debug, thiserror::Error)]
pub enum ShareError {
    #[error("`PGOPTIONS` is set, whose settings every connection of a share procedure would send")]
    Options,
    #[error("the record holds no password of `{name}`")]
    Unkept { name: String },
    #[error("the record holds no {word} of the instance")]
    Unreached { word: Generated },
    #[error("the record holds no {word} of `{share}`")]
    Keyless { share: String, word: Generated },
    #[error("the record holds no loopback port of container port {port}")]
    Unported { port: u16 },
    #[error("{member} serves no share")]
    Unshared { member: Member },
    #[error("the shares are refused")]
    Refused(NEVec<Refusal>),
    #[error("database `{database}` holds version {installed} of the work schema, where this engine installs version {}", zirbana_catalog::WORK_VERSION)]
    Version { database: String, installed: i32 },
    #[error("PostgreSQL refused `{role}` on database `{database}`")]
    Postgres { role: String, database: String, source: sqlx::Error },
    #[error("`{}` holds no UTF-8 text", file.display())]
    Text { file: PathBuf, source: FromUtf8Error },
    #[error("the folder `{}`", folder.display())]
    Folder { folder: PathBuf, source: ignore::Error },
    #[error("Valkey refused `{command}` of user `{user}`")]
    Valkey { user: String, command: &'static str, source: redis::RedisError },
    #[error("`{share}` names no bucket")]
    Bucket { share: String, source: rusty_s3::BucketError },
    #[error("`{call}` of `{share}` was not answered")]
    Sent { call: &'static str, share: String, source: hyper_util::client::legacy::Error },
    #[error("`{call}` of `{share}` was answered in part")]
    Read { call: &'static str, share: String, source: hyper::Error },
    #[error("`{call}` of `{share}` was answered {status}: {body}")]
    Answered { call: &'static str, share: String, status: StatusCode, body: String },
    #[error("`{call}` of `{share}` was answered with no reply it reads")]
    Reply { call: &'static str, share: String, source: quick_xml::DeError },
    #[error("the policy of `{share}` is no JSON")]
    Policy { share: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(transparent)]
    Endpoint(#[from] url::ParseError),
    #[error(transparent)]
    Request(#[from] hyper::http::Error),
    #[error(transparent)]
    File(#[from] io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    Databases(Vec<Step>),
    Users(Vec<Acl>),
    Buckets(Vec<Call>),
}

fn secret(held: &Instance, name: Generated) -> Result<&SecretString, ShareError> { held.secrets.get(&name).ok_or_else(|| ShareError::Unreached { word: name }) }

fn ported<const COUNT: usize>(held: &Instance, member: Member) -> Result<[u16; COUNT], ShareError> {
    let published = ports(member).iter().map(|port| held.ports.get(port).map(|loopback| loopback.get()).ok_or(ShareError::Unported { port: port.get() })).collect::<Result<Vec<_>, _>>()?;
    published.try_into().map_err(|_: Vec<u16>| ShareError::Unshared { member })
}

fn passwords(held: &Instance) -> BTreeMap<String, SecretString> {
    let roles = held.shares.iter().flat_map(|(spelling, share)| match share {
        Share::Login { password } => vec![(spelling.clone(), password.clone())],
        Share::Migrated { password, migrator } => vec![(spelling.clone(), password.clone()), (zirbana_planner::share::migrator(spelling), migrator.clone())],
        Share::Key { id: _, secret: _ } => Vec::new(),
    });
    roles.collect()
}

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
