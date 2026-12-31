use core::{cmp::Ordering, net::IpAddr, num::NonZero};
use std::collections::BTreeMap;
use std::io;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, Row};
use url::Host;

use crate::connection::Access;
use crate::errors::PostgresError;
use crate::installation::POOLER;
use crate::pgbouncer::{OPEN_FILES, count, listed};

// --- [VALUES] --------------------------------------------------------------------------

const LONGEST_DATABASE: usize = 58;

const COMMENT: &str = "; ";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("timeline {id} of cluster {system}")]
pub struct Timeline {
    pub system: u64,
    pub id: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Routes {
    pub timeline: Option<Timeline>,
    pub names: BTreeMap<String, Route>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub traffic: Traffic,
}

impl Route {
    pub(crate) fn is_beside(&self, other: &Self) -> bool { (&self.host, self.port) == (&other.host, other.port) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Traffic {
    Open,
    Paused,
    Draining,
}

impl Traffic {
    pub(crate) const fn waits(self) -> bool {
        match self {
            Self::Open => false,
            Self::Paused | Self::Draining => true,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Entry {
    pub(crate) route: Route,
    pub(crate) connections: u64,
}

impl Entry {
    pub(crate) const fn is_paused(&self) -> bool { self.route.traffic.waits() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Routes {
    pub fn fixed<Name: Into<String>>(databases: impl IntoIterator<Item = Name>, host: &Host<String>, port: NonZero<u16>) -> Self {
        let route = Route { host: host.clone(), port, traffic: Traffic::Open };
        Self { timeline: None, names: databases.into_iter().map(Into::<String>::into).flat_map(|database| Access::ALL.map(|access| (access.name(&database), route.clone()))).collect() }
    }

    pub fn with_traffic(self, traffic: Traffic) -> Self { Self { names: self.names.into_iter().map(|(name, route)| (name, Route { traffic, ..route })).collect(), ..self } }

    // --- [CHANGES]

    pub(crate) fn order(&self, held: &Self) -> Ordering {
        match (self.timeline, held.timeline) {
            (_, None) => Ordering::Greater,
            (None, Some(_)) => Ordering::Less,
            (Some(own), Some(held)) if own.system != held.system => Ordering::Greater,
            (Some(own), Some(held)) => own.id.cmp(&held.id),
        }
    }

    pub(crate) fn supersede(&self, held: &Self) -> Result<(), PostgresError> {
        (self.order(held) != Ordering::Less).ok_or_else(|| PostgresError::refused("pooler", format_args!("follows {}, and these routes are from before", held.timeline.iter().format(""))))
    }

    pub(crate) fn are_loaded(&self, (timeline, held): (Option<Timeline>, &BTreeMap<String, Entry>)) -> bool {
        timeline == self.timeline && self.names.len() == held.len() && self.names.iter().all(|(name, route)| held.get(name).is_some_and(|entry| entry.route.is_beside(route)))
    }

    pub(crate) fn due(&self, held: &BTreeMap<String, Entry>, is_due: impl Fn(&Route, Option<&Entry>) -> bool) -> Vec<String> {
        self.names.iter().filter(|(name, route)| is_due(route, held.get(*name))).map(|(name, _)| name.clone()).collect()
    }

    pub(crate) fn is_drained(&self, held: &BTreeMap<String, Entry>) -> bool {
        self.due(held, |route, entry| route.traffic == Traffic::Draining && entry.is_some_and(|entry| !entry.is_paused() || entry.connections > 0)).is_empty()
    }

    // --- [FILE]

    pub(crate) fn render(&self) -> Result<String, PostgresError> {
        let is_servable = |name: &str| name.len() <= LONGEST_DATABASE && ![POOLER, "*", ""].contains(&name) && !name.contains(|letter: char| "'\"~".contains(letter) || letter.is_control());
        let refused = self.names.keys().map(|name| Access::parse(name).0).filter(|name| !is_servable(name)).dedup();
        PostgresError::unless("pooler", refused.map(|name| format!("cannot serve database `{name}`, as its names have room for {LONGEST_DATABASE} bytes without quotes and `~`")))?;
        let entries = self.names.iter().format_with("", |(name, Route { host, port, .. }), write| {
            let (database, access) = Access::parse(name);
            let mode = match access {
                Access::Session => format!("session reserve_pool_size={OPEN_FILES} server_lifetime=1"),
                Access::Transaction | Access::Reading => "transaction".to_owned(),
            };
            write(&format_args!("'{name}' = host='{}' port={port} dbname='{database}' pool_mode={mode}\n", unbracketed(host)))
        });
        Ok(format!("{COMMENT}{}\n{entries}", serde_json::to_string(self).map_err(io::Error::from)?))
    }

    pub(crate) fn read(file: &str) -> Self {
        file.lines().find_map(|line| PostgresError::decode::<Self>("routes of the pooler", serde_json::Deserializer::from_str(line.strip_prefix(COMMENT)?)).ok()).unwrap_or_default()
    }
}

pub(crate) async fn entries(console: &mut PgConnection) -> Result<BTreeMap<String, Entry>, sqlx::Error> {
    let entries = listed(console, "SHOW DATABASES", |row| {
        let Some(host) = row.try_get::<Option<String>, _>("host")? else { return Ok(None) };
        let port = u16::try_from(count(row, "port")?).ok().and_then(NonZero::new).ok_or_else(|| sqlx::Error::Decode("PgBouncer names port 0".into()))?;
        let traffic = if count(row, "paused")? > 0 { Traffic::Paused } else { Traffic::Open };
        let route = Route { host: self::host(host), port, traffic };
        Ok(Some((row.try_get("name")?, Entry { route, connections: count(row, "current_connections")? })))
    });
    Ok(entries.await?.into_iter().flatten().collect())
}

fn unbracketed(host: &Host<String>) -> String {
    match host {
        Host::Ipv6(address) => address.to_string(),
        Host::Domain(_) | Host::Ipv4(_) => host.to_string(),
    }
}

fn host(text: String) -> Host<String> {
    match text.parse() {
        Ok(IpAddr::V4(address)) => Host::Ipv4(address),
        Ok(IpAddr::V6(address)) => Host::Ipv6(address),
        Err(_) => Host::Domain(text),
    }
}
