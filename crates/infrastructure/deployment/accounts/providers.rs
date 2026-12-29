use core::{fmt, num::NonZero};
use std::sync::Arc;

use futures::TryStreamExt;
use jiff::Timestamp;
use zirbana::provider::{self, DnsZone, ObjectStorage};
use zirbana::{hosting::HostedService, machine::Capacity, machine::assets::DiskPlacement, network};
use zirbana_accounts::{Location, Observation, Provider, Resource, Supplier, aws, azure, cloudflare, digitalocean, google, incus};
use zirbana_compute::addresses::Address;
use zirbana_compute::disks::{Disk, Image, Snapshot};
use zirbana_compute::inventory::{Compute, Suppliers};
use zirbana_compute::machines::{Machine, hostinger};
use zirbana_dns::{ZoneClient, ZoneProvider, zones::Zone};
use zirbana_edge::{CacheRules, Tunnels};
use zirbana_managed_databases::offers::{Catalog, Offer, Terms};
use zirbana_managed_databases::servers::{self, Engine};
use zirbana_mesh_networks::{netbird, peers::Peer, tailscale};
use zirbana_virtual_networks::Networks;

use super::credentials::{AWS, AZURE, CredentialSets, DIGITALOCEAN, GOOGLE, HOSTINGER, INCUS, Login, NETBIRD, TAILSCALE};
use super::{AccountError, Accounts};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLACES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place<'declared> {
    Aws { region: &'declared str, zone: Option<&'declared str> },
    Azure { subscription: &'declared str, group: Option<&'declared str>, region: Option<&'declared str>, zone: Option<&'declared str> },
    Digitalocean { region: Option<&'declared str> },
    Google { project: &'declared str, region: Option<&'declared str>, zone: Option<&'declared str> },
    Hostinger { data_center: Option<NonZero<u64>> },
    Incus { machine: &'declared provider::incus::Machine, pool: Option<&'declared str> },
}

impl<'declared> Place<'declared> {
    pub(crate) fn of_capacity(capacity: &'declared Capacity, id: Option<&'declared str>) -> Option<Self> {
        Some(match capacity {
            Capacity::Ssh(_) => return None,
            Capacity::Aws(spec) => Self::Aws { region: &spec.region, zone: spec.zone.as_deref() },
            Capacity::Azure(spec) => {
                let holding = || id?.split('/').skip_while(|part| !part.eq_ignore_ascii_case("resourceGroups")).nth(1);
                Self::Azure { subscription: &spec.subscription, group: spec.resource_group.as_deref().or_else(holding), region: Some(&spec.region), zone: spec.zone.as_deref() }
            }
            Capacity::Digitalocean(spec) => Self::Digitalocean { region: spec.region.as_deref() },
            Capacity::Google(spec) => Self::Google { project: &spec.project, region: None, zone: Some(&spec.zone) },
            Capacity::Hostinger(spec) => Self::Hostinger { data_center: spec.data_center },
            Capacity::Incus(spec) => Self::Incus { machine: spec, pool: spec.pool.as_deref() },
        })
    }

    pub(crate) fn of_service(offering: &'declared HostedService) -> Option<Self> {
        match offering {
            HostedService::AwsRds(provider::aws::Rds { region, .. }) | HostedService::AwsObjectStorage(ObjectStorage { region, .. }) => Some(Self::Aws { region, zone: None }),
            HostedService::AzurePostgres(spec) => Some(Self::Azure { subscription: &spec.subscription, group: Some(&spec.resource_group), region: Some(&spec.region), zone: None }),
            HostedService::GoogleCloudSql(spec) => Some(Self::Google { project: &spec.project, region: Some(&spec.region), zone: None }),
            HostedService::DigitaloceanPostgres(spec) => Some(Self::Digitalocean { region: Some(&spec.region) }),
            HostedService::DigitaloceanSpaces(_) | HostedService::CloudflareR2 {} => None,
        }
    }

    pub(crate) fn of_zone(zone: &'declared DnsZone) -> Option<Self> {
        match zone {
            DnsZone::External { .. } | DnsZone::Cloudflare(_) => None,
            DnsZone::Aws(place) => Some(Self::Aws { region: place.at.region.as_deref().unwrap_or("us-east-1"), zone: None }),
            DnsZone::Azure(place) => Some(Self::Azure { subscription: &place.at.subscription, group: Some(&place.at.resource_group), region: None, zone: None }),
            DnsZone::Digitalocean(_) => Some(Self::Digitalocean { region: None }),
            DnsZone::Google(place) => Some(Self::Google { project: &place.at.project, region: None, zone: None }),
        }
    }

    pub(crate) const fn follows_server(self) -> bool { matches!(self, Self::Aws { zone: None, .. } | Self::Azure { zone: None, .. } | Self::Digitalocean { region: None }) }

    fn located(self, observed: &'declared Location) -> Self {
        match self {
            Self::Aws { region, zone: None } => Self::Aws { region, zone: observed.zone.as_deref() },
            Self::Azure { subscription, group, region, zone: None } => Self::Azure { subscription, group, region, zone: observed.zone.as_deref() },
            Self::Digitalocean { region: None } => Self::Digitalocean { region: observed.region.as_deref() },
            _ => self,
        }
    }

    fn within(self, placement: Option<&'declared DiskPlacement>) -> Self {
        match (self, placement) {
            (Self::Azure { subscription, region, zone, .. }, Some(DiskPlacement::ResourceGroup(group))) => Self::Azure { subscription, group: Some(group), region, zone },
            (Self::Incus { machine, .. }, Some(DiskPlacement::StoragePool(pool))) => Self::Incus { machine, pool: Some(pool) },
            (place, _) => place,
        }
    }

    pub(crate) const fn provider(&self) -> Provider { self.supplier().0 }

    pub(super) const fn supplier(&self) -> (Provider, CredentialSets) {
        match self {
            Self::Aws { .. } => (Provider::Aws, AWS),
            Self::Azure { .. } => (Provider::Azure, AZURE),
            Self::Digitalocean { .. } => (Provider::Digitalocean, DIGITALOCEAN),
            Self::Google { .. } => (Provider::Google, GOOGLE),
            Self::Hostinger { .. } => (Provider::Hostinger, HOSTINGER),
            Self::Incus { .. } => (Provider::Incus, INCUS),
        }
    }
}

impl<'declared> From<&'declared network::Provider> for Place<'declared> {
    fn from(provider: &'declared network::Provider) -> Self {
        match provider {
            network::Provider::Aws(network::Region { region, .. }) => Self::Aws { region, zone: None },
            network::Provider::Azure(network::ResourceGroup { subscription, resource_group, region, .. }) =>
                Self::Azure { subscription, group: Some(resource_group), region: Some(region), zone: None },
            network::Provider::Digitalocean(network::Region { region, .. }) => Self::Digitalocean { region: Some(region) },
            network::Provider::Google(network::CloudProject { project, .. }) => Self::Google { project, region: None, zone: None },
        }
    }
}

// --- [ACCOUNTS]

pub(crate) trait Cloud: Compute + Networks + ZoneProvider + Catalog + servers::Access {}

impl<Held: Compute + Networks + ZoneProvider + Catalog + servers::Access> Cloud for Held {}

#[derive(Debug)]
pub(crate) struct Account(Arc<dyn Compute>);

impl Account {
    pub(crate) fn compute(&self) -> &dyn Compute { &*self.0 }

    pub(crate) fn machines(&self) -> &dyn Supplier<Machine> { self.0.suppliers().machines }

    pub(crate) fn storage<T: ComputeResource>(&self) -> Result<&dyn Supplier<T>, AccountError> {
        T::among(self.0.suppliers()).ok_or_else(|| AccountError::Unavailable { target: self.0.provider().to_string(), missing: T::NAME })
    }
}

pub(crate) trait ComputeResource: Resource {
    const NAME: &'static str;

    fn among(suppliers: Suppliers<'_>) -> Option<&dyn Supplier<Self>>;
}

macro_rules! compute_resources {
    ($($kind:ident in $field:ident),+) => {$(
        impl ComputeResource for $kind {
            const NAME: &'static str = concat!("independent ", stringify!($field));

            fn among(suppliers: Suppliers<'_>) -> Option<&dyn Supplier<Self>> { suppliers.$field }
        }
    )+};
}

compute_resources!(Disk in disks, Snapshot in snapshots, Image in images, Address in addresses);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    async fn cloud(&self, place: Place<'_>, target: impl fmt::Display) -> Result<Arc<dyn Cloud>, AccountError> {
        let located = |region: Option<&str>, zone: Option<&str>| Location { region: region.map(str::to_owned), zone: zone.map(str::to_owned) };
        Ok(match place {
            Place::Aws { region, zone } => Arc::new(aws::Account::new(&self.aws(Some(region), target).await?, located(Some(region), zone))),
            Place::Azure { subscription, group, region, zone } =>
                Arc::new(azure::Subscription { client: self.azure(target)?, id: subscription.to_owned(), group: group.map(str::to_owned), location: located(region, zone) }),
            Place::Digitalocean { region } => Arc::new(digitalocean::Team::new(self.digitalocean(target)?, region.map(str::to_owned))),
            Place::Google { project, region, zone } => Arc::new(google::Project { client: self.google(target)?, id: project.to_owned(), location: located(region, zone) }),
            Place::Hostinger { .. } | Place::Incus { .. } => return Err(AccountError::Unavailable { target: place.provider().to_string(), missing: "networks, DNS zones or managed databases" }),
        })
    }

    pub(crate) async fn compute(&self, capacity: &Capacity, id: Option<&str>) -> Result<Account, AccountError> { self.scope(capacity.credential_scope()).placed(capacity, id, None, None).await }

    pub(crate) async fn placed(&self, capacity: &Capacity, id: Option<&str>, placement: Option<&DiskPlacement>, location: Option<&Location>) -> Result<Account, AccountError> {
        let place = Place::of_capacity(capacity, id).ok_or_else(|| AccountError::Unavailable { target: capacity.to_string(), missing: "provider account" })?;
        let place = location.map_or(place, |location| place.located(location));
        Ok(Account(match place.within(placement) {
            Place::Hostinger { data_center } => Arc::new(hostinger::Account::new(self.hostinger(capacity)?, data_center)),
            Place::Incus { machine, pool } => Arc::new(incus::Project::new(self.incus(machine)?, pool.map(str::to_owned))),
            place => self.cloud(place, capacity).await?,
        }))
    }

    pub(crate) async fn database_account(&self, target: impl fmt::Display, offering: &HostedService) -> Result<Arc<dyn Cloud>, AccountError> {
        let place = Place::of_service(offering).ok_or_else(|| AccountError::Unavailable { target: offering.to_string(), missing: "managed databases" })?;
        self.scope(offering.terms().credential).cloud(place, target).await
    }

    pub(crate) fn pooling_account(&self, target: impl fmt::Display, offering: &HostedService) -> Result<Option<digitalocean::Team>, AccountError> {
        let HostedService::DigitaloceanPostgres(spec) = offering else { return Ok(None) };
        Ok(Some(digitalocean::Team::new(self.scope(spec.credential.as_ref()).digitalocean(target)?, Some(spec.region.to_string()))))
    }

    pub(crate) async fn database_offer(&self, offering: &HostedService, major: Option<NonZero<u16>>, at: Timestamp) -> Result<Option<Offer>, AccountError> {
        let (size, tier) = match (offering, offering.terms().size) {
            (_, None) => return Ok(None),
            (HostedService::AzurePostgres(spec), Some(size)) => (size, Some(spec.tier.as_ref())),
            (_, Some(size)) => (size, None),
        };
        let catalog: Arc<dyn Catalog> = self.database_account(offering, offering).await?;
        Ok(Some(catalog.offer(&Terms { engine: Engine::Postgres, size, tier, major, at }).await?))
    }

    // --- [NETWORKS]

    pub(crate) async fn networks(&self, provider: &network::Provider, target: impl fmt::Display) -> Result<Arc<dyn Networks>, AccountError> {
        Ok(self.scope(provider.credential_scope()).cloud(provider.into(), target).await?)
    }

    pub(crate) async fn mesh_peers(&self, mesh: &network::Mesh) -> Result<Vec<Observation<Peer>>, AccountError> {
        let account = self.scope(mesh.credential_scope());
        let peers: Arc<dyn Supplier<Peer>> = match mesh {
            network::Mesh::Netbird(network::Netbird { endpoint, .. }) => {
                let token = account.login(NETBIRD, mesh, Login::secret)?;
                Arc::new(netbird::Client::connect(endpoint.as_ref().clone(), token)?)
            }
            network::Mesh::Tailscale(network::Tailnet { tailnet, .. }) => {
                let client = account.client(&account.clients().tailscale, TAILSCALE, mesh, |login| match login {
                    Login::Secret([token]) => Some(tailscale::Client::connect(tailscale::Credential::AccessToken(token))),
                    Login::OauthClient([id, secret]) => Some(tailscale::Client::connect(tailscale::Credential::OauthClient { id, secret })),
                    _ => None,
                });
                Arc::new(client?.tailnet(tailnet))
            }
        };
        Ok(peers.discover().try_collect().await?)
    }

    // --- [ZONES]

    pub(crate) async fn zone_provider(&self, zone: &DnsZone) -> Result<Option<Arc<dyn ZoneProvider>>, AccountError> {
        let account = self.scope(zone.credential_scope());
        Ok(match (zone, Place::of_zone(zone)) {
            (DnsZone::Cloudflare(place), _) => Some(Arc::new(cloudflare::Account { client: account.cloudflare(zone.id())?, id: place.at.account.as_ref().map(ToString::to_string) })),
            (_, Some(place)) => Some(account.cloud(place, zone.id()).await?),
            (_, None) => None,
        })
    }

    pub(crate) async fn zone_client(&self, zone: &DnsZone) -> Result<ZoneClient, AccountError> {
        let domain = zone.id().domain().as_ref();
        Ok(match self.zone_provider(zone).await? {
            Some(provider) => ZoneClient::open(provider, domain, zone.managed().and_then(|(origin, _)| origin.id())).await?,
            None => ZoneClient::external(domain).await?,
        })
    }

    pub(crate) async fn edge(&self, zone: &DnsZone, tunnel: &provider::cloudflare::Tunnel) -> Result<Tunnels, DeploymentError> {
        let bound = self.zone_client(zone).await?;
        let account = cloudflare::Account { client: self.scope(tunnel.credential.as_ref()).cloudflare(zone.id())?, id: bound.zone().observed.account.clone() };
        Ok(Tunnels::open(account).await?)
    }

    pub(crate) fn cache_rules(&self, zone: &DnsZone, authority: &Observation<Zone>) -> Result<Option<CacheRules>, AccountError> {
        let rules = || Ok(CacheRules::new(self.scope(zone.credential_scope()).cloudflare(zone.id())?, authority.identity.id.clone()));
        (authority.observed.provider == Some(Provider::Cloudflare)).then(rules).transpose()
    }
}
