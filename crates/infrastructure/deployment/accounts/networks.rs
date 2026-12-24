use core::fmt;

use zirbana::network::{Mesh, Provider};
use zirbana_accounts::Location;
use zirbana_accounts::azure::Subscription;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::google::Project;
use zirbana_mesh_networks::peers::Peers;
use zirbana_mesh_networks::{netbird, tailscale};
use zirbana_virtual_networks::networks::{Networks, aws, azure, digitalocean, google};

use super::credentials::{NETBIRD, TAILSCALE};
use super::{AccountError, Accounts};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn networks(&self, provider: &Provider, target: impl fmt::Display) -> Result<Networks, AccountError> {
        let account = self.scope(provider.credential_scope());
        let within = |region: &str| Location { region: Some(region.to_owned()), zone: None };
        Ok(match provider {
            Provider::Aws { region, .. } => aws::Networks::new(zirbana_accounts::aws::Account::new(&account.aws(region, target).await?, within(region))).into(),
            Provider::Azure { subscription, resource_group, region, .. } => {
                let scope = Subscription { client: account.azure(target)?, id: subscription.clone(), group: Some(resource_group.clone()), location: within(region) };
                azure::Networks::from(scope).into()
            }
            Provider::Digitalocean { region, .. } => digitalocean::Networks::from(Team::new(account.digitalocean(target)?, Some(region.clone()))).into(),
            Provider::Google { project, .. } => google::Networks::from(Project { client: account.google(target)?, id: project.clone(), location: Location::default() }).into(),
        })
    }

    pub(crate) fn mesh_peers(&self, mesh: &Mesh) -> Result<Peers, AccountError> {
        let account = self.scope(mesh.credential_scope());
        Ok(match mesh {
            Mesh::Netbird { endpoint, .. } => netbird::Client::connect(endpoint.clone(), account.token(NETBIRD, mesh)?)?.into(),
            Mesh::Tailscale { tailnet, .. } => account.tailscale(mesh)?.tailnet(tailnet).into(),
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
