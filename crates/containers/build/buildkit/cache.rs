use core::iter;
use std::collections::HashMap;

use bollard_buildkit_proto::moby::buildkit::v1::{CacheOptions, CacheOptionsEntry, frontend};
use oci_spec::distribution::Reference;
use oci_spec::image::Platform;
use zirbana_registry::{Client, Connection, Host, platforms, tagged};

use super::{COMPRESSION, frontend::option};

// --- [VALUES] --------------------------------------------------------------------------

const REGISTRY: &str = "registry";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Cache {
    pub export: Option<Reference> = None,
    pub imports: Vec<Reference> = Vec::new(),
}

impl Cache {
    pub(super) fn imports(&self, platform: &Platform, registry: &Client) -> Vec<frontend::CacheOptionsEntry> {
        self.imports.iter().map(|reference| frontend::CacheOptionsEntry { r#type: REGISTRY.to_owned(), attrs: attributes(reference, platform, registry, &[]) }).collect()
    }

    pub(super) fn exports(&self, platform: &Platform, registry: &Client) -> CacheOptions {
        let written = [("mode", "max"), ("compression", COMPRESSION), ("ignore-error", "true")];
        let exports = self.export.iter().map(|reference| CacheOptionsEntry { r#type: REGISTRY.to_owned(), attrs: attributes(reference, platform, registry, &written) });
        CacheOptions { exports: exports.collect(), ..CacheOptions::default() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn attributes(reference: &Reference, platform: &Platform, registry: &Client, written: &[(&str, &str)]) -> HashMap<String, String> {
    let name = with_platform(reference, platform).whole();
    iter::once(("ref", name.as_str())).chain(insecure(registry, reference)).chain(written.iter().copied()).map(|(key, value)| option(key, value)).collect()
}

pub(super) fn insecure(registry: &Client, reference: &Reference) -> Option<(&'static str, &'static str)> {
    match registry.connection(&Host::from(reference)) {
        Some(Connection::Http) => Some(("registry.insecure", "true")),
        Some(Connection::Authority(_)) | None => None,
    }
}

pub(crate) fn with_platform(reference: &Reference, platform: &Platform) -> Reference {
    let tag = format!("{}-{}", reference.tag().unwrap_or("latest"), platforms::display(platform));
    tagged(reference, &tag.replace(|mark: char| !mark.is_ascii_alphanumeric() && !"_.-".contains(mark), "-"))
}
