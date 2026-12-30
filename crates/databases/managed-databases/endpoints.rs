use core::net::IpAddr;

use itertools::Itertools;
use zirbana_accounts::{Holder, Observation, Provider, ProviderError, Records, Supplier};

use crate::servers::{Access, Connection, Principal, Route, Server};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerName {
    pub provider: Provider,
    pub account: Option<String>,
    pub region: Option<String>,
    pub id: Option<String>,
}

impl ServerName {
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let name = name.trim_end_matches('.').to_ascii_lowercase();
        let named = |provider: Provider, region: Option<&str>, id: Option<&str>| Self { provider, account: None, region: region.map(str::to_owned), id: id.map(str::to_owned) };
        match name.rsplit('.').collect::<Vec<_>>().as_slice() {
            ["com" | "eu", "amazonaws", "rds", region, _, id] | ["cn", "com", "amazonaws", region, "rds", _, id] => Some(named(Provider::Aws, Some(region), Some(id))),
            ["com", "azure", "database", "postgres", .., id] | ["net", "usgovcloudapi", "database", "postgres", .., id] | ["cn", "chinacloudapi", "database", "postgres", .., id] =>
                Some(named(Provider::Azure, None, Some(id))),
            ["com", "ondigitalocean", "db", _, ..] => Some(named(Provider::Digitalocean, None, None)),
            ["tech", "neon", cloud, region, .., _] => Some(named(Provider::Neon, Some(&format!("{cloud}-{region}")), None)),
            ["goog", "sql" | "sql-psc", region, _, ..] => Some(named(Provider::Google, Some(*region).filter(|region| *region != "global"), None)),
            _ => {
                let [id, region, project] = name.rsplitn(3, ':').collect_array()?;
                let is_connection_name = name.trim_matches(['[', ']']).parse::<IpAddr>().is_err() && ![id, region, project].contains(&"");
                is_connection_name.then(|| Self { account: Some(project.to_owned()), ..named(Provider::Google, Some(region), Some(id)) })
            }
        }
    }
}

#[derive(Debug)]
pub struct Located {
    pub server: Observation<Server>,
    pub holder: Holder,
    pub connection: Connection,
}

impl Located {
    pub async fn find(servers: &dyn Access, name: &str, records: &Records, principal: Option<Principal<'_>>) -> Result<Option<Self>, ProviderError> {
        let Some(server) = servers.find_host(name).await? else { return Ok(None) };
        let account = servers.account().await?;
        let holder = (servers as &dyn Supplier<Server>).holder(&server, records, account.as_deref());
        let route = [Route::Host(name), Route::Public, Route::Private].into_iter().find(|route| server.observed.endpoint(*route).is_some()).unwrap_or(Route::Public);
        let connection = servers.connection(&server, route, principal).await?;
        Ok(Some(Self { server, holder, connection }))
    }
}
