use core::fmt;

use zirbana::network::{Mesh, Provider};
use zirbana_mesh_networks::peers::Peers;
use zirbana_mesh_networks::{netbird, tailscale};
use zirbana_virtual_networks::networks::{Networks, aws, azure, digitalocean, google};

use super::credentials::{NETBIRD, TAILSCALE};
use super::{AccountError, Accounts};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub async fn networks(&self, provider: &Provider, target: impl fmt::Display) -> Result<Networks, AccountError> {
        let account = self.scope(provider.credential_scope());
        Ok(match provider {
            Provider::Aws { region, .. } => Networks::Aws(aws::Networks::new(account.aws(region, target).await?)),
            Provider::Azure { subscription, resource_group, region, .. } =>
                Networks::Azure(azure::Networks { client: account.azure(target)?, subscription: subscription.clone(), resource_group: resource_group.clone(), region: region.clone() }),
            Provider::Digitalocean { region, .. } => Networks::Digitalocean(digitalocean::Networks { client: account.digitalocean(target)?, region: region.clone() }),
            Provider::Google { project, .. } => Networks::Google(google::Networks { client: account.google(target)?, project: project.clone() }),
        })
    }

    pub fn mesh_peers(&self, mesh: &Mesh) -> Result<Peers, AccountError> {
        let account = self.scope(mesh.credential_scope());
        Ok(match mesh {
            Mesh::Netbird { endpoint, .. } => Peers::Netbird(netbird::Client::connect(endpoint.clone(), account.token(NETBIRD, mesh)?)?),
            Mesh::Tailscale { tailnet, .. } => Peers::Tailscale(account.tailscale(mesh)?.tailnet(tailnet)),
        })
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
