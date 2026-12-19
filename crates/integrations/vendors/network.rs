use core::net::IpAddr;
use std::collections::BTreeSet;

use reqwest::Url;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use zirbana_document::{Network, Secret};

use crate::{Accounts, Provider, VendorsError, client, requested, sdk};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub addresses: BTreeSet<IpAddr>,
    pub connected: Option<bool>,
}

#[derive(Deserialize)]
struct Devices {
    devices: Vec<Device>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    id: String,
    node_id: Option<String>,
    hostname: String,
    addresses: BTreeSet<IpAddr>,
    connected_to_control: Option<bool>,
}

#[derive(Deserialize)]
struct Client {
    id: String,
    name: String,
    ip: IpAddr,
    #[serde(default, with = "serde_with::As::<serde_with::DefaultOnNull<serde_with::NoneAsEmptyString>>")]
    ipv6: Option<IpAddr>,
    connected: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn peers(network: &Network, accounts: &Accounts<'_>) -> Result<Vec<Peer>, VendorsError> {
    #[derive(Deserialize)]
    struct Token {
        access_token: SecretString,
    }
    let auth = network.credential();
    let required = || VendorsError::MissingCredential { target: network.to_string(), credential: Secret::Credential(auth) };
    let keys = accounts.select(auth, network)?;
    let client = client()?;
    let mut peers = match network {
        Network::Tailscale { tailnet } => {
            let provider = Provider::Tailscale;
            let mut url = Url::parse("https://api.tailscale.com/api/v2/").map_err(sdk(provider, "address the management API"))?;
            let token = match keys.as_slice() {
                [key] => SecretString::from(*key),
                [id, secret] => {
                    let endpoint = url.join("oauth/token").map_err(sdk(provider, "address the OAuth endpoint"))?;
                    let grant = [("grant_type", "client_credentials"), ("client_id", *id), ("client_secret", *secret)];
                    requested::<Token>(provider, client.post(endpoint).form(&grant)).await?.access_token
                }
                _ => return Err(required()),
            };
            url.path_segments_mut().map_err(|()| sdk(provider, "address the management API")("expected a hierarchical URL"))?.pop_if_empty().extend(["tailnet", tailnet, "devices"]);
            let devices = requested::<Devices>(provider, client.get(url).bearer_auth(token.expose_secret())).await?;
            devices
                .devices
                .into_iter()
                .map(|device| Peer { id: device.node_id.filter(|id| !id.is_empty()).unwrap_or(device.id), name: device.hostname, addresses: device.addresses, connected: device.connected_to_control })
                .collect::<Vec<_>>()
        }
        Network::Netbird { endpoint } => {
            let [token] = keys.as_slice() else { return Err(required()) };
            let mut url = endpoint.clone();
            url.path_segments_mut().map_err(|()| sdk(Provider::Netbird, "address the management API")("expected a hierarchical URL"))?.pop_if_empty().push("peers");
            let peers = client.get(url).header(reqwest::header::AUTHORIZATION, format!("Token {token}"));
            requested::<Vec<Client>>(Provider::Netbird, peers)
                .await?
                .into_iter()
                .map(|peer| Peer { id: peer.id, name: peer.name, addresses: core::iter::once(peer.ip).chain(peer.ipv6).collect(), connected: Some(peer.connected) })
                .collect()
        }
    };
    peers.sort_unstable_by(|left, right| (&left.name, &left.id).cmp(&(&right.name, &right.id)));
    Ok(peers)
}
