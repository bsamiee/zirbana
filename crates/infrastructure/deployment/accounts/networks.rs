use core::fmt;
use std::collections::BTreeSet;

use zirbana::network::{Mesh, Provider};
use zirbana_mesh_networks::peers::{Peer, Peers};
use zirbana_mesh_networks::{netbird, tailscale};
use zirbana_virtual_networks::networks::{Networks, aws, azure, digitalocean, google};

use super::credentials::{NETBIRD, TAILSCALE};
use super::{AccountError, Accounts};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn networks(&self, provider: &Provider, target: impl fmt::Display) -> Result<Networks, AccountError> {
        let account = self.scope(provider.credential_scope());
        Ok(match provider {
            Provider::Aws { region, .. } => aws::Networks::new(account.aws(region, target).await?).into(),
            Provider::Azure { subscription, resource_group, region, .. } =>
                azure::Networks { client: account.azure(target)?, subscription: subscription.clone(), resource_group: resource_group.clone(), region: region.clone() }.into(),
            Provider::Digitalocean { region, .. } => digitalocean::Networks { client: account.digitalocean(target)?, region: region.clone() }.into(),
            Provider::Google { project, .. } => google::Networks { client: account.google(target)?, project: project.clone() }.into(),
        })
    }

    pub(crate) async fn mesh_peers(&self, mesh: &Mesh) -> Result<BTreeSet<Peer>, AccountError> {
        let account = self.scope(mesh.credential_scope());
        let peers: Peers = match mesh {
            Mesh::Netbird { endpoint, .. } => netbird::Client::connect(endpoint.clone(), account.token(NETBIRD, mesh)?)?.into(),
            Mesh::Tailscale { tailnet, .. } => account.tailscale(mesh)?.tailnet(tailnet).into(),
        };
        Ok(peers.list().await?)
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
