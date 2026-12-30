use core::{num::NonZero, str::FromStr};

use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use schemars::JsonSchema;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::errors::InvalidValue;
use crate::names::text;
use crate::schema::record;

// --- [VALUES] --------------------------------------------------------------------------

const HOST: &str = r"[a-z0-9][a-z0-9-]*(?:(?:\.[a-z0-9][a-z0-9-]*)+(?::[1-9][0-9]*)?|:[1-9][0-9]*)|localhost";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::AsRef, derive_more::Display, crate::Rewrite)]
#[schemars(with = "String", description = "Repository of an image registry without a tag or digest, such as `ghcr.io/acme/shop`.")]
#[display("{}/{}", _0.registry(), _0.repository())]
pub struct ImageRepository(Reference);

impl FromStr for ImageRepository {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let is_bare = !text.contains('@') && text.rsplit_once('/').is_some_and(|(_, name)| !name.contains(':'));
        let named = parse_image_reference(text).ok().filter(|_| is_bare).map(|(reference, _)| Self(reference));
        named.ok_or_else(|| InvalidValue::withheld("an image repository, such as `ghcr.io/acme/shop`: a registry and a lowercase path, with no tag, digest or credential"))
    }
}

text! {
    RegistryHost(withheld "a registry host as an image names it, such as `registry.internal:5000`: in lowercase, with a dot or a port, and with no scheme, path or credential", HOST)
        where |host: &str| parse_image_reference(&format!("{host}/image")).is_ok_and(|(reference, _)| reference.registry() == host);
    RootCertificate(
        withheld "the content of a PEM file with certificates, which starts with `-----BEGIN CERTIFICATE-----`",
        r"(?:\s*-----BEGIN CERTIFICATE-----[A-Za-z0-9+/=\s]+-----END CERTIFICATE-----)+\s*"
    );
}

crate::Rewrite! { RegistryHost, RootCertificate }

#[record]
#[schemars(description = "How the engine, its builders and the Docker of each machine connect to an image registry.", rename = "RegistryConnection")]
pub enum Connection {
    #[schemars(description = "Unencrypted HTTP, which also sends the registry's credential in the clear.")]
    Http,
    #[schemars(description = "HTTPS with a certificate of the authority in this PEM file, stated by its content.")]
    Authority(RootCertificate),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn parse_image_reference(text: &str) -> Result<(Reference, Option<Digest>), InvalidValue> {
    let read = || {
        let reference = text.parse::<Reference>().ok()?;
        let digest = reference.digest().map(str::parse::<Digest>).transpose().ok()?;
        let is_reachable = reference.registry().rsplit_once(':').is_none_or(|(_, port)| !port.starts_with('0') && port.parse::<NonZero<u16>>().is_ok());
        let is_lowercase = !reference.repository().bytes().any(|byte| byte.is_ascii_uppercase());
        (is_reachable && is_lowercase).then_some((reference, digest))
    };
    read().ok_or_else(|| InvalidValue::withheld("an image with its name in lowercase, such as `ghcr.io/acme/shop:1.2` or `nginx@sha256:<64 hexadecimal digits>`"))
}
