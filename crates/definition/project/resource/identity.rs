use url::{Host, Url};

use crate::app::process::{HttpPath, optional_route_path};
use crate::names::text;
use crate::resource::connection::Property;
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default, PartialOrd, Ord)]
#[schemars(description = "Identity provider registration for an app or native client.")]
pub struct Identity {
    #[schemars(description = "Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE.", with = "Option<String>")]
    #[serde(deserialize_with = "optional_route_path")]
    pub callback: Option<HttpPath> = None,
    #[schemars(description = "Redirect URIs for an optional separate native client.")]
    pub native: Vec<RedirectUri> = Vec::new(),
}

text! {
    RedirectUri("a native redirect: an absolute URI of the client's own scheme or of `https`, or of `http` to `localhost` or a loopback address")
        where |uri: &str| Url::parse(uri).is_ok_and(|uri| match uri.host() {
            Some(Host::Domain(name)) if uri.scheme() == "http" => name == "localhost",
            Some(Host::Ipv4(address)) if uri.scheme() == "http" => address.is_loopback(),
            Some(Host::Ipv6(address)) if uri.scheme() == "http" => address.is_loopback(),
            _ => true,
        });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "kebab-case")]
#[expect(clippy::enum_variant_names, reason = "OAuth's own client types, RFC 6749 2.1, each a client whose word ends in `client`")]
pub enum ClientType {
    PublicClient,
    ConfidentialClient,
}

impl ClientType {
    #[must_use]
    pub const fn properties(self) -> &'static [Property] {
        match self {
            Self::PublicClient => &[Property::ClientId, Property::Callback],
            Self::ConfidentialClient => &[Property::ClientId, Property::ClientSecret, Property::Callback, Property::Scopes],
        }
    }
}
