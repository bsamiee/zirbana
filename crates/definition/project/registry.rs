use core::num::NonZero;

use oci_spec::distribution::Reference;
use oci_spec::image::Digest;

use crate::names::{parsed, text};
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[parsed(withheld "an image repository, such as `ghcr.io/acme/shop`: a registry and a lowercase path, with no tag, digest or credential", derive_more::AsRef, derive_more::Display)]
#[schemars(description = "Repository of an image registry without a tag or digest, such as `ghcr.io/acme/shop`.")]
#[display("{}/{}", _0.registry(), _0.repository())]
pub struct ImageRepository(Reference);

impl ImageRepository {
    fn read(text: &str) -> Option<Self> {
        let is_bare = !text.contains('@') && text.rsplit_once('/').is_some_and(|(_, name)| !name.contains(':'));
        parse_image_reference(text).filter(|_| is_bare).map(|(reference, _)| Self(reference))
    }
}

text! {
    RegistryHost(
        withheld "a registry host as an image names it, such as `registry.internal:5000`: in lowercase, with a dot or a port, and with no scheme, path or credential",
        r"[a-z0-9][a-z0-9-]*(?:(?:\.[a-z0-9][a-z0-9-]*)+(?::[1-9][0-9]*)?|:[1-9][0-9]*)|localhost"
    ) where |host: &str| parse_image_reference(&format!("{host}/image")).is_some_and(|(reference, _)| reference.registry() == host);
    RootCertificate(
        withheld "the content of a PEM file with certificates, which starts with `-----BEGIN CERTIFICATE-----`",
        r"(?:\s*-----BEGIN CERTIFICATE-----[A-Za-z0-9+/=\s]+-----END CERTIFICATE-----)+\s*"
    );
}

#[record]
#[schemars(description = "How the engine, its builders and the Docker of each machine connect to an image registry.", rename = "RegistryConnection")]
pub enum Connection {
    #[schemars(description = "Unencrypted HTTP, which also sends the registry's credential in the clear.")]
    Http,
    #[schemars(description = "HTTPS with a certificate of the authority in this PEM file, stated by its content.")]
    Authority(RootCertificate),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn parse_image_reference(text: &str) -> Option<(Reference, Option<Digest>)> {
    let reference = text.parse::<Reference>().ok()?;
    let digest = reference.digest().map(str::parse::<Digest>).transpose().ok()?;
    let is_reachable = reference.registry().rsplit_once(':').is_none_or(|(_, port)| !port.starts_with('0') && port.parse::<NonZero<u16>>().is_ok());
    let is_lowercase = !reference.repository().bytes().any(|byte| byte.is_ascii_uppercase());
    (is_reachable && is_lowercase).then_some((reference, digest))
}
