use core::fmt;
use std::sync::Arc;

use futures::TryStreamExt;
use zirbana::network::{Mesh, Provider};
use zirbana_accounts::aws::Account;
use zirbana_accounts::azure::Subscription;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::google::Project;
use zirbana_accounts::{Location, Observation, Supplier};
use zirbana_mesh_networks::peers::Peer;
use zirbana_mesh_networks::{netbird, tailscale};
use zirbana_virtual_networks::Networks;

use super::credentials::{NETBIRD, TAILSCALE};
use super::{AccountError, Accounts};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn networks(&self, provider: &Provider, target: impl fmt::Display) -> Result<Arc<dyn Networks>, AccountError> {
        let account = self.scope(provider.credential_scope());
        let within = |region: &str| Location { region: Some(region.to_owned()), zone: None };
        Ok(match provider {
            Provider::Aws { region, .. } => Arc::new(Account::new(&account.aws(region, target).await?, within(region))),
            Provider::Azure { subscription, resource_group, region, .. } =>
                Arc::new(Subscription { client: account.azure(target)?, id: subscription.clone(), group: Some(resource_group.clone()), location: within(region) }),
            Provider::Digitalocean { region, .. } => Arc::new(Team::new(account.digitalocean(target)?, Some(region.clone()))),
            Provider::Google { project, .. } => Arc::new(Project { client: account.google(target)?, id: project.clone(), location: Location::default() }),
        })
    }

    pub(crate) async fn mesh_peers(&self, mesh: &Mesh) -> Result<Vec<Observation<Peer>>, AccountError> {
        let account = self.scope(mesh.credential_scope());
        let peers: Arc<dyn Supplier<Peer>> = match mesh {
            Mesh::Netbird { endpoint, .. } => Arc::new(netbird::Client::connect(endpoint.clone(), account.token(NETBIRD, mesh)?)?),
            Mesh::Tailscale { tailnet, .. } => Arc::new(account.tailscale(mesh)?.tailnet(tailnet)),
        };
        Ok(peers.discover().try_collect().await?)
    }

    fn tailscale(&self, target: &Mesh) -> Result<tailscale::Client, AccountError> {
        self.clients
            .tailscale
            .get_or_try_init(|| {
                let credential = match self.token(TAILSCALE, target) {
                    Ok(token) => tailscale::Credential::AccessToken(token),
                    Err(_) => {
                        let [id, secret] = self.keys(TAILSCALE, target)?;
                        tailscale::Credential::OauthClient { id, secret }
                    }
                };
                Ok(tailscale::Client::connect(credential)?)
            })
            .cloned()
    }
}
