use nutype::nutype;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::{Host, Url};

use crate::app::process::{HttpPath, optional_route_path};
use crate::errors::InvalidValue;
use crate::names::text_schema;
use crate::resource::connection::Property;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "The roles an app holds at its environment's directory beside a resource server's, each stated by its field.")]
#[serde(default, deny_unknown_fields)]
pub struct Identity {
    #[schemars(description = "Path of the app's sign-in callback, which makes it a sign-in client, confidential on an app with a process and \
        public with PKCE on a `files` app.")]
    #[schemars(with = "Option<String>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(default, deserialize_with = "optional_route_path")]
    pub callback: Option<HttpPath> = None,
    #[schemars(description = "Redirects of a native client, given a client of its own where it lists one: none unless stated.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub native: Vec<RedirectUri> = Vec::new(),
}

#[nutype(
    validate(with = validate_redirect, error = InvalidValue),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct RedirectUri(String);

text_schema! {
    RedirectUri as "Redirect" { inline: false, "description": "A redirect of a native client: an absolute URI of its own scheme or of `https`, or of `http` to `localhost` or a loopback address." },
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn validate_redirect(uri: &str) -> Result<(), InvalidValue> {
    let parsed = Url::parse(uri).map_err(|reason| InvalidValue::new(format!("an absolute URI ({reason})"), uri))?;
    match (parsed.scheme(), parsed.host()) {
        ("http", Some(Host::Domain("localhost"))) => Ok(()),
        ("http", Some(Host::Ipv4(address))) if address.is_loopback() => Ok(()),
        ("http", Some(Host::Ipv6(address))) if address.is_loopback() => Ok(()),
        ("http", Some(Host::Domain(_) | Host::Ipv4(_) | Host::Ipv6(_)) | None) =>
            Err(InvalidValue::new("a native redirect: an absolute URI, whose `http` form names `localhost` or a loopback address", uri)),
        (_, _) => Ok(()),
    }
}
