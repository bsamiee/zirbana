use core::fmt;
use core::num::NonZero;
use std::sync::Arc;

use futures::TryStreamExt;
use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::hosting::HostedService;
use zirbana::machine::{Capacity, DiskPlacement};
use zirbana::network;
use zirbana::provider::aws::Rds;
use zirbana::provider::digitalocean::Postgres;
use zirbana::provider::incus::Machine as Limits;
use zirbana::provider::{DnsZone, ObjectStorage, cloudflare};
use zirbana_accounts::{Location, Observation, Provider, Resource, Supplier, aws, azure, digitalocean, google, incus};
use zirbana_compute::addresses::Address;
use zirbana_compute::inventory::Compute;
use zirbana_compute::machines::{Machine, hostinger};
use zirbana_dns::zones::{Zone, cloudflare as zones};
use zirbana_dns::{ZoneClient, ZoneProvider};
use zirbana_edge::cloudflare::{CacheRules, Tunnels};
use zirbana_managed_databases::offers::{Catalog, Offer, Terms};
use zirbana_managed_databases::servers::Engine;
use zirbana_mesh_networks::peers::Peer;
use zirbana_mesh_networks::{netbird, tailscale};
use zirbana_virtual_networks::Networks;

use super::credentials::{NETBIRD, TAILSCALE};
use super::{AccountError, Accounts};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLACES]

#[derive(Debug, Clone)]
pub(crate) enum Place<'declared> {
    Aws { region: &'declared str, zone: Option<&'declared str> },
    Azure { subscription: &'declared str, group: Option<String>, region: Option<&'declared str>, zone: Option<&'declared str> },
    Digitalocean { region: Option<&'declared str> },
    Google { project: &'declared str, region: Option<&'declared str>, zone: Option<&'declared str> },
    Hostinger { data_center: Option<NonZero<u64>> },
    Incus { machine: &'declared Limits, pool: Option<String> },
}

impl<'declared> Place<'declared> {
    pub(crate) fn of_capacity(capacity: &'declared Capacity, id: Option<&str>) -> Option<Self> {
        Some(match capacity {
            Capacity::Ssh(_) => return None,
            Capacity::Aws(spec) => Self::Aws { region: &spec.region, zone: spec.zone.as_deref() },
            Capacity::Azure(spec) => {
                let holding = |path: &str| path.split('/').tuple_windows().find_map(|(part, group)| part.eq_ignore_ascii_case("resourceGroups").then(|| group.to_owned()));
                Self::Azure { subscription: &spec.subscription, group: spec.resource_group.clone().or_else(|| holding(id?)), region: Some(&spec.region), zone: spec.zone.as_deref() }
            }
            Capacity::Digitalocean(spec) => Self::Digitalocean { region: spec.region.as_deref() },
            Capacity::Google(spec) => Self::Google { project: &spec.project, region: None, zone: Some(&spec.zone) },
            Capacity::Hostinger(spec) => Self::Hostinger { data_center: spec.data_center },
            Capacity::Incus(spec) => Self::Incus { machine: spec, pool: spec.pool.clone() },
        })
    }

    pub(crate) fn of_service(offering: &'declared HostedService) -> Option<Self> {
        match offering {
            HostedService::AwsRds(Rds { region, .. }) | HostedService::AwsObjectStorage(ObjectStorage { region, .. }) => Some(Self::Aws { region, zone: None }),
            HostedService::AzurePostgres(spec) => Some(Self::Azure { subscription: &spec.subscription, group: None, region: Some(&spec.region), zone: None }),
            HostedService::GoogleCloudSql(spec) => Some(Self::Google { project: &spec.project, region: Some(&spec.region), zone: None }),
            HostedService::DigitaloceanPostgres(spec) => Some(Self::Digitalocean { region: Some(&spec.region) }),
            HostedService::DigitaloceanSpaces(_) | HostedService::CloudflareR2 {} | HostedService::DopplerProject {} => None,
        }
    }

    pub(crate) fn of_zone(zone: &'declared DnsZone) -> Option<Self> {
        match zone {
            DnsZone::External { .. } | DnsZone::Cloudflare(_) => None,
            DnsZone::Aws(place) => Some(Self::Aws { region: place.at.region.as_deref().unwrap_or("us-east-1"), zone: None }),
            DnsZone::Azure(place) => Some(Self::Azure { subscription: &place.at.subscription, group: Some(place.at.resource_group.clone()), region: None, zone: None }),
            DnsZone::Digitalocean(_) => Some(Self::Digitalocean { region: None }),
            DnsZone::Google(place) => Some(Self::Google { project: &place.at.project, region: None, zone: None }),
        }
    }

    pub(crate) fn within(self, placement: Option<DiskPlacement>) -> Self {
        match (self, placement) {
            (Self::Azure { subscription, region, zone, .. }, Some(DiskPlacement::ResourceGroup(group))) => Self::Azure { subscription, group: Some(group), region, zone },
            (Self::Incus { machine, .. }, Some(DiskPlacement::StoragePool(pool))) => Self::Incus { machine, pool: Some(pool) },
            (place, _) => place,
        }
    }

    pub(crate) const fn provider(&self) -> Provider {
        match self {
            Self::Aws { .. } => Provider::Aws,
            Self::Azure { .. } => Provider::Azure,
            Self::Digitalocean { .. } => Provider::Digitalocean,
            Self::Google { .. } => Provider::Google,
            Self::Hostinger { .. } => Provider::Hostinger,
            Self::Incus { .. } => Provider::Incus,
        }
    }
}

impl<'declared> From<&'declared network::Provider> for Place<'declared> {
    fn from(provider: &'declared network::Provider) -> Self {
        match provider {
            network::Provider::Aws { region, .. } => Self::Aws { region, zone: None },
            network::Provider::Azure { subscription, resource_group, region, .. } => Self::Azure { subscription, group: Some(resource_group.clone()), region: Some(region), zone: None },
            network::Provider::Digitalocean { region, .. } => Self::Digitalocean { region: Some(region) },
            network::Provider::Google { project, .. } => Self::Google { project, region: None, zone: None },
        }
    }
}

// --- [ACCOUNTS]

#[derive(Debug, Clone)]
pub(crate) enum Account {
    Aws(Arc<aws::Account>),
    Azure(Arc<azure::Subscription>),
    Digitalocean(Arc<digitalocean::Team>),
    Google(Arc<google::Project>),
    Hostinger(Arc<hostinger::Account>),
    Incus(Arc<incus::Project>),
}

macro_rules! offered {
    ($account:expr, [$($provider:ident),+], $held:ident => $use:expr $(, $missing:literal)?) => {
        match $account {
            $(Account::$provider($held) => $use,)+
            $(account => Err(AccountError::Unavailable { target: account.machines().provider().to_string(), missing: $missing }),)?
        }
    };
}

impl Account {
    pub(crate) fn machines(&self) -> &dyn Supplier<Machine> { offered!(self, [Aws, Azure, Digitalocean, Google, Hostinger, Incus], held => &**held) }

    pub(crate) fn stock(&self) -> &dyn Compute { offered!(self, [Aws, Azure, Digitalocean, Google, Hostinger, Incus], held => &**held) }

    pub(crate) fn addresses(&self) -> Result<&dyn Supplier<Address>, AccountError> { offered!(self, [Aws, Azure, Digitalocean, Google], held => Ok(&**held), "independent addresses") }

    pub(crate) fn storage<T: Resource>(&self) -> Result<&dyn Supplier<T>, AccountError>
    where
        aws::Account: Supplier<T>,
        azure::Subscription: Supplier<T>,
        digitalocean::Team: Supplier<T>,
        google::Project: Supplier<T>,
        incus::Project: Supplier<T>,
    {
        offered!(self, [Aws, Azure, Digitalocean, Google, Incus], held => Ok(&**held), "independent storage or images")
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn at(&self, place: Place<'_>, target: impl fmt::Display) -> Result<Account, AccountError> {
        let located = |region: Option<&str>, zone: Option<&str>| Location { region: region.map(str::to_owned), zone: zone.map(str::to_owned) };
        Ok(match place {
            Place::Aws { region, zone } => Account::Aws(aws::Account::new(&self.aws(region, target).await?, located(Some(region), zone)).into()),
            Place::Azure { subscription, group, region, zone } =>
                Account::Azure(azure::Subscription { client: self.azure(target)?, id: subscription.to_owned(), group, location: located(region, zone) }.into()),
            Place::Digitalocean { region } => Account::Digitalocean(digitalocean::Team::new(self.digitalocean(target)?, region.map(str::to_owned)).into()),
            Place::Google { project, region, zone } => Account::Google(google::Project { client: self.google(target)?, id: project.to_owned(), location: located(region, zone) }.into()),
            Place::Hostinger { data_center } => Account::Hostinger(hostinger::Account::new(self.hostinger(target)?, data_center).into()),
            Place::Incus { machine, pool } => Account::Incus(incus::Project::new(self.incus(machine)?, pool).into()),
        })
    }

    pub(crate) async fn compute(&self, capacity: &Capacity, id: Option<&str>) -> Result<Account, AccountError> { self.scope(capacity.credential_scope()).placed(capacity, id, None).await }

    pub(crate) async fn placed(&self, capacity: &Capacity, id: Option<&str>, placement: Option<DiskPlacement>) -> Result<Account, AccountError> {
        let place = Place::of_capacity(capacity, id).ok_or_else(|| AccountError::Unavailable { target: capacity.to_string(), missing: "a provider account" })?;
        self.at(place.within(placement), capacity).await
    }

    pub(crate) fn database_account(&self, target: impl fmt::Display, spec: &Postgres) -> Result<digitalocean::Team, AccountError> {
        Ok(digitalocean::Team::new(self.scope(spec.credential.as_ref()).digitalocean(target)?, Some(spec.region.clone())))
    }

    pub(crate) async fn database_offer(&self, offering: &HostedService, major: Option<NonZero<u16>>, at: Timestamp) -> Result<Option<Offer>, AccountError> {
        let (size, tier) = match offering {
            HostedService::AwsRds(spec) => (&spec.class, None),
            HostedService::AzurePostgres(spec) => (&spec.size, Some(spec.tier.as_str())),
            HostedService::GoogleCloudSql(spec) => (&spec.tier, None),
            HostedService::DigitaloceanPostgres(spec) => (&spec.size, None),
            _ => return Ok(None),
        };
        let Some(place) = Place::of_service(offering) else { return Ok(None) };
        let account = self.scope(offering.credential_scope()).at(place, offering).await?;
        let catalog: Result<Arc<dyn Catalog>, _> = offered!(account, [Aws, Azure, Digitalocean, Google], held => Ok(held), "managed databases");
        Ok(Some(catalog?.offer(&Terms { engine: Engine::Postgres, size, tier, major, at }).await?))
    }

    // --- [NETWORKS]

    pub(crate) async fn networks(&self, provider: &network::Provider, target: impl fmt::Display) -> Result<Arc<dyn Networks>, AccountError> {
        let account = self.scope(provider.credential_scope()).at(provider.into(), target).await?;
        offered!(account, [Aws, Azure, Digitalocean, Google], held => Ok(held), "virtual networks")
    }

    pub(crate) async fn mesh_peers(&self, mesh: &network::Mesh) -> Result<Vec<Observation<Peer>>, AccountError> {
        let account = self.scope(mesh.credential_scope());
        let peers: Arc<dyn Supplier<Peer>> = match mesh {
            network::Mesh::Netbird { endpoint, .. } => Arc::new(netbird::Client::connect(endpoint.as_ref().clone(), account.token(NETBIRD, mesh)?)?),
            network::Mesh::Tailscale { tailnet, .. } => Arc::new(account.tailscale(mesh)?.tailnet(tailnet)),
        };
        Ok(peers.discover().try_collect().await?)
    }

    fn tailscale(&self, target: &network::Mesh) -> Result<tailscale::Client, AccountError> {
        let connect = || {
            let credential = match self.token(TAILSCALE, target) {
                Ok(token) => tailscale::Credential::AccessToken(token),
                Err(_) => self.keys(TAILSCALE, target).map(|[id, secret]| tailscale::Credential::OauthClient { id, secret })?,
            };
            Ok(tailscale::Client::connect(credential)?)
        };
        self.clients.tailscale.get_or_try_init(connect).cloned()
    }

    // --- [ZONES]

    pub(crate) async fn zone_client(&self, zone: &DnsZone) -> Result<ZoneClient, AccountError> {
        let (account, domain, id) = (self.scope(zone.credential_scope()), zone.id().domain.as_ref(), zone.managed().and_then(|(origin, _)| origin.id()));
        let provider: Result<Arc<dyn ZoneProvider>, _> = match (zone, Place::of_zone(zone)) {
            (DnsZone::Cloudflare(place), _) => Ok(Arc::new(zones::Zones { client: account.cloudflare(zone.id())?, account: place.at.account.clone() })),
            (_, Some(place)) => offered!(account.at(place, zone.id()).await?, [Aws, Azure, Digitalocean, Google], held => Ok(held), "DNS zones"),
            (_, None) => return Ok(ZoneClient::external(domain).await?),
        };
        Ok(ZoneClient::open(provider?, domain, id).await?)
    }

    pub(crate) async fn edge(&self, zone: &DnsZone, tunnel: &cloudflare::Tunnel) -> Result<(Tunnels, CacheRules), DeploymentError> {
        let refused = |reason: &str| DeploymentError::Destination { name: zone.id().to_string(), reason: reason.to_owned() };
        let elsewhere = || refused("Cloudflare proxies a tunnel's hostname from a Cloudflare zone alone");
        let DnsZone::Cloudflare(place) = zone else { return Err(elsewhere()) };
        let client = self.scope(tunnel.credential.as_ref()).cloudflare(zone.id())?;
        let tunnels = match place.at.account.as_deref() {
            Some(account) => Tunnels::new(client, account.parse().map_err(|_| refused("the Cloudflare account ID is invalid"))?),
            None => Tunnels::connect(client).await?,
        };
        let bound = self.zone_client(zone).await?;
        let rules = self.cache_rules(zone, bound.zone())?.ok_or_else(elsewhere)?;
        let owner = bound.zone().observed.account.as_deref().and_then(|account| account.parse::<Uuid>().ok());
        (owner == Some(tunnels.id())).ok_or_else(|| refused("Cloudflare proxies a tunnel's hostname from a zone of the tunnel's own account alone"))?;
        Ok((tunnels, rules))
    }

    pub(crate) fn cache_rules(&self, zone: &DnsZone, authority: &Observation<Zone>) -> Result<Option<CacheRules>, AccountError> {
        let client = (authority.observed.provider == Some(Provider::Cloudflare)).then(|| self.scope(zone.credential_scope()).cloudflare(zone.id())).transpose()?;
        Ok(client.map(|client| CacheRules::new(client, authority.identity.id.clone())))
    }
}
