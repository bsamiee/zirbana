use core::num::NonZero;
use std::{collections::BTreeMap, sync::Arc};

use futures::future::OptionFuture;
use jiff::Timestamp;
use serde_json::json;
use url::Host;
use uuid::Uuid;
use zirbana::filesystem::Source;
use zirbana::provider::{self, DnsZone, ProviderAccount, ProviderScope};
use zirbana::{hosting::HostedService, machine::Capacity, network};
use zirbana_accounts::{Kind, Location, Observation, Provider, Refusal, aws, azure, cloudflare, digitalocean, google, incus, neon};
use zirbana_compute::{Compute, machines::hostinger};
use zirbana_dns::name_servers::resolver;
use zirbana_dns::records::{RecordKey, RecordSet, Ttl};
use zirbana_dns::{DnsError, ZoneClient, ZoneProvider, zones::Zone};
use zirbana_edge::Tunnels;
use zirbana_managed_databases::endpoints::ServerName;
use zirbana_managed_databases::offers::{Offer, Terms};
use zirbana_managed_databases::{DatabaseService, ServerClient, servers::Engine};
use zirbana_mesh_networks::{Mesh, netbird};
use zirbana_postgres::installation::OLDEST_MAJOR;
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources::Network;
use zirbana_volumes::offers::Offers;

use super::credentials::{Azure, Cloudflare, Digitalocean, Google, Hostinger, Neon, Netbird, Tailscale, supplier};
use super::{Accounts, MissingCredential, lacking};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) type ServedRecords = Arc<BTreeMap<RecordKey, Result<BTreeMap<String, Ttl>, DnsError>>>;

pub(crate) trait Capability {
    const NAME: &'static str;

    fn among(account: Capabilities) -> Option<Arc<Self>>;
}

macro_rules! capabilities {
    ($($field:ident: $supplier:ty = $name:literal),+ $(,)?) => {
        pub(crate) struct Capabilities { $($field: Option<Arc<$supplier>> = None),+ }

        $(
            impl Capability for $supplier {
                const NAME: &'static str = $name;

                fn among(account: Capabilities) -> Option<Arc<Self>> { account.$field }
            }
        )+
    };
}

capabilities! {
    compute: dyn Compute = "machines",
    databases: dyn DatabaseService = "managed databases",
    filesystems: dyn Offers = "shared filesystems",
    networks: dyn Networks = "networks",
    zones: dyn ZoneProvider = "DNS zones",
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn network_capabilities(provider: &network::Provider) -> zirbana_virtual_networks::resources::NetworkCapabilities {
    match provider {
        network::Provider::Aws(_) => <Network as Kind<aws::Account>>::capabilities(),
        network::Provider::Azure(_) => <Network as Kind<azure::Subscription>>::capabilities(),
        network::Provider::Digitalocean(_) => <Network as Kind<digitalocean::Team>>::capabilities(),
        network::Provider::Google(_) => <Network as Kind<google::Project>>::capabilities(),
    }
}

macro_rules! supplying {
    ($account:expr => $($capability:ident),+) => {{
        let account = Arc::new($account);
        Capabilities { $($capability: Some(account.clone()),)+ .. }
    }};
}

impl Accounts {
    async fn open<T: Capability + ?Sized>(&self, scope: ProviderScope<'_>) -> Result<Arc<T>, DeploymentError> {
        let account = self.scope(scope.credential).capabilities(scope).await?;
        T::among(account).ok_or_else(|| lacking(supplier(scope.account).0, T::NAME))
    }

    async fn capabilities(&self, ProviderScope { account, region, zone, placement, .. }: ProviderScope<'_>) -> Result<Capabilities, DeploymentError> {
        let text = |name: Option<&str>| name.map(str::to_owned);
        let location = Location { region: text(region), zone: text(zone) };
        Ok(match account {
            ProviderAccount::Aws => supplying!(self.aws(region).await?.in_zone(zone) => compute, databases, filesystems, networks, zones),
            ProviderAccount::Azure { subscription } =>
                supplying!(azure::Subscription::new(self.client(Azure).await?, subscription, placement, location) => compute, databases, filesystems, networks, zones),
            ProviderAccount::Cloudflare { account } => supplying!(cloudflare::Account { id: text(account), ..self.client(Cloudflare).await? } => zones),
            ProviderAccount::Digitalocean => supplying!(digitalocean::Team { location, ..self.client(Digitalocean).await? } => compute, databases, networks, zones),
            ProviderAccount::Google { project } => supplying!(google::Project::new(self.client(Google).await?, project, location) => compute, databases, filesystems, networks, zones),
            ProviderAccount::Hostinger { data_center } => supplying!(hostinger::Account::new(self.client(Hostinger).await?, data_center) => compute),
            ProviderAccount::Incus { endpoint, project } => supplying!(incus::Project { pool: text(placement), ..self.incus(endpoint, project).await? } => compute),
            ProviderAccount::Neon { organization } => supplying!(neon::Account { id: text(organization), location, ..self.client(Neon).await? } => databases),
            ProviderAccount::Netbird { .. } | ProviderAccount::Tailscale { .. } => Capabilities { .. },
        })
    }

    // --- [MACHINES]

    pub(crate) async fn compute(&self, capacity: &Capacity, id: Option<&str>) -> Result<Arc<dyn Compute>, DeploymentError> {
        let scope = capacity.provider_scope().ok_or_else(|| lacking(capacity, "provider account"))?;
        self.account(scope, id).await
    }

    pub(crate) async fn account(&self, scope: ProviderScope<'_>, id: Option<&str>) -> Result<Arc<dyn Compute>, DeploymentError> {
        let placement = scope.placement.or_else(|| azure::ResourceId::parse(id?)?.resource_group());
        self.open(ProviderScope { placement, ..scope }).await
    }

    // --- [DATABASES]

    pub(crate) async fn database_account(&self, offering: &HostedService) -> Result<Arc<dyn DatabaseService>, DeploymentError> { self.open(offering.provider_scope()).await }

    pub(crate) async fn holder(&self, host: &Host<String>, declared: &str) -> Result<Option<String>, DeploymentError> {
        let name = host.to_string();
        let server = ServerName::parse(&name);
        let Some(account) = declared_account(host, server.as_ref(), declared) else { return Ok(None) };
        let region = server.as_ref().and_then(|server| server.region.as_deref());
        let account = match self.open::<dyn DatabaseService>(ProviderScope { credential: self.prefix.as_ref(), account, region, .. }).await {
            Err(absent) if absent.only::<MissingCredential>().is_some() => return Ok(None),
            account => account?,
        };
        match ServerClient::find(account, &name).await {
            Err(error) if error.signed_out().is_none() => Err(error.into()),
            found => Ok(found.ok().flatten().and_then(|client| client.reference.account)),
        }
    }

    pub(crate) async fn database_offer(&self, offering: &HostedService, major: Option<NonZero<u16>>, at: Timestamp) -> Result<Option<Offer>, DeploymentError> {
        let Some(size) = offering.terms().size else { return Ok(None) };
        let service = self.database_account(offering).await?;
        let admits = offering.terms().admits.is_some();
        Ok(Some(service.offer(&Terms { engine: Engine::Postgres, size: &size, major, oldest_major: Some(OLDEST_MAJOR), admits, at }).await?))
    }

    // --- [FILESYSTEMS]

    pub(crate) async fn filesystems<T: Capability + ?Sized>(&self, source: &Source) -> Result<Arc<T>, DeploymentError> {
        let scope = source.provider_scope().ok_or_else(|| lacking("a disk served over NFS", T::NAME))?;
        self.open(scope).await
    }

    // --- [NETWORKS]

    pub(crate) async fn networks(&self, provider: &network::Provider) -> Result<Arc<dyn Networks>, DeploymentError> { self.open(provider.provider_scope()).await }

    pub(crate) async fn mesh(&self, mesh: &network::Mesh) -> Result<Mesh, DeploymentError> {
        let account = self.scope(mesh.provider_scope().and_then(|scope| scope.credential));
        let open = async || match mesh {
            network::Mesh::Netbird(network::Netbird { endpoint, groups, .. }) => {
                let beside_wireguard = network::Wireguard { .. }.port.saturating_add(1);
                let client = netbird::Client::connect(endpoint.as_ref().clone(), account.login(Netbird).await?)?;
                Ok(client.in_groups(groups.iter().map(ToString::to_string).collect()).listening_on(beside_wireguard).into())
            }
            network::Mesh::Tailscale(network::Tailnet { tailnet, tags, .. }) => Ok(account.client(Tailscale).await?.tailnet(tailnet, tags.iter().map(ToString::to_string).collect()).into()),
            network::Mesh::Wireguard(_) => Err(lacking(mesh, "control plane")),
        };
        self.clients.get(&json!(mesh).to_string(), open).await
    }

    // --- [ZONES]

    pub(crate) async fn zone_provider(&self, zone: &DnsZone) -> Result<Option<Arc<dyn ZoneProvider>>, DeploymentError> {
        OptionFuture::from(zone.provider_scope().map(|scope| self.open(scope))).await.transpose()
    }

    pub(crate) async fn zone_client(&self, zone: &DnsZone) -> Result<ZoneClient, DeploymentError> { self.open_zone(zone, zone.managed().and_then(|(origin, _)| origin.id())).await }

    pub(crate) async fn recorded_zone(&self, zone: &DnsZone, id: &str, account: Option<&str>) -> Result<Option<ZoneClient>, DeploymentError> {
        let Some(provider) = self.zone_provider(zone).await? else { return Ok(Some(self.zone_client(zone).await?)) };
        let domain = zone.id().domain().as_ref();
        match self.open_zone(zone, Some(id)).await {
            Err(gone) if matches!(gone.only(), Some(DnsError::Provider(gone)) if gone.refusal() == Some(Refusal::Absent)) => Ok(provider.verify_scope(domain, account, None).await.map(|()| None)?),
            Ok(opened) if account.is_some() && opened.zone().observed.account.as_deref() != account => Err(provider.provider().refuse(domain, "the zone is in another account").into()),
            opened => opened.map(Some),
        }
    }

    pub(crate) async fn served_records(&self, zone: &ZoneClient, records: impl FnOnce() -> Vec<RecordSet>) -> Result<ServedRecords, DeploymentError> {
        let Observation { identity, observed, .. } = zone.zone();
        self.clients.get(&format!("{observed}/{}", identity.id), async || Ok(Arc::new(zone.values(&records()).await?))).await
    }

    pub(crate) async fn edge(&self, zone: &DnsZone, tunnel: &provider::cloudflare::Tunnel) -> Result<Tunnels, DeploymentError> {
        let id = self.zone_client(zone).await?.zone().observed.account.clone();
        let account = self.scope(tunnel.credential.as_ref()).client(Cloudflare).await?;
        Ok(Tunnels::open(cloudflare::Account { id, ..account }).await?)
    }

    pub(crate) async fn edge_zone(&self, zone: &DnsZone, authority: &Observation<Zone>) -> Result<Option<zirbana_edge::Zone>, DeploymentError> {
        let DnsZone::Cloudflare(provider::Zone { credential, .. }) = zone else { return Ok(None) };
        let account = self.scope(credential.as_ref()).client(Cloudflare).await?;
        Ok(Some(zirbana_edge::Zone { account, id: authority.identity.id.clone(), apex: zone.id().domain().to_string() }))
    }

    async fn open_zone(&self, zone: &DnsZone, id: Option<&str>) -> Result<ZoneClient, DeploymentError> {
        let domain = zone.id().domain().as_ref();
        let open = async || {
            Ok(match self.zone_provider(zone).await? {
                Some(provider) => ZoneClient::open(provider, domain, id).await?,
                None => ZoneClient::external(domain, resolver()?).await?,
            })
        };
        self.clients.get(&[json!(zone).to_string().as_str(), id.unwrap_or_default()].join("/"), open).await
    }
}

fn declared_account<'declared>(host: &Host<String>, name: Option<&'declared ServerName>, declared: &'declared str) -> Option<ProviderAccount<'declared>> {
    match name {
        Some(ServerName { provider: Provider::Aws, region: Some(_), .. }) => Some(ProviderAccount::Aws),
        Some(ServerName { provider: Provider::Azure, .. }) => Some(ProviderAccount::Azure { subscription: declared }),
        Some(ServerName { provider: Provider::Digitalocean, .. }) => Some(ProviderAccount::Digitalocean),
        Some(ServerName { provider: Provider::Neon, region: Some(_), .. }) => Some(ProviderAccount::Neon { organization: Some(declared) }),
        Some(ServerName { provider: Provider::Google, account, .. }) => Some(ProviderAccount::Google { project: account.as_deref().unwrap_or(declared) }),
        Some(_) => None,
        None => {
            let is_project = declared.starts_with(|first: char| first.is_ascii_lowercase()) && Uuid::try_parse(declared).is_err();
            (matches!(host, Host::Ipv4(_)) && is_project).then_some(ProviderAccount::Google { project: declared })
        }
    }
}
