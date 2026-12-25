use url::{Host, Url};

use crate::app::process::RoutePath;
use crate::names::text;
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default, PartialOrd, Ord)]
#[schemars(description = "Identity provider registration for an app or native client.")]
pub struct Identity {
    #[schemars(description = "Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE.")]
    pub callback: Option<RoutePath> = None,
    #[schemars(description = "Redirect URIs for an optional separate native client.")]
    pub native: Vec<RedirectUri> = Vec::new(),
}

text! {
    RedirectUri(withheld "a native redirect such as `com.example.shop:/callback`: an absolute URI with no `#`, whose `http` form names `localhost` or a loopback address")
        where |uri: &str| Url::parse(uri).is_ok_and(|uri| {
            let is_local = || match uri.host() {
                Some(Host::Domain(name)) => name == "localhost",
                Some(Host::Ipv4(address)) => address.is_loopback(),
                Some(Host::Ipv6(address)) => address.is_loopback(),
                None => false,
            };
            uri.fragment().is_none() && (uri.scheme() != "http" || is_local())
        });
}
