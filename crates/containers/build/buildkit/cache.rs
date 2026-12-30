use core::iter;
use std::collections::HashMap;

use bollard_buildkit_proto::moby::buildkit::v1::{CacheOptions, CacheOptionsEntry, frontend};
use oci_spec::distribution::Reference;
use oci_spec::image::Platform;
use serde::Serialize;
use zirbana_registry::{Client, Connection, Host, platforms, tagged};

use super::COMPRESSION;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Cache {
    pub export: Option<Reference> = None,
    pub imports: Vec<Reference> = Vec::new(),
}

impl Cache {
    pub(super) fn imports(&self, platform: &Platform, registry: &Client) -> Vec<Entry> { self.imports.iter().map(|reference| Entry::new(reference, platform, registry)).collect() }

    pub(super) fn exports(&self, platform: &Platform, registry: &Client) -> CacheOptions {
        let exports = self.export.iter().map(|reference| {
            let Entry { kind, attributes } = Entry::new(reference, platform, registry);
            let written = [("mode", "max"), ("compression", COMPRESSION), ("ignore-error", "true")].map(|(key, value)| (key.to_owned(), value.to_owned()));
            CacheOptionsEntry { r#type: kind.to_owned(), attrs: attributes.into_iter().chain(written).collect() }
        });
        CacheOptions { exports: exports.collect(), ..CacheOptions::default() }
    }
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Entry {
    #[serde(rename = "Type")]
    kind: &'static str,
    #[serde(rename = "Attrs")]
    attributes: HashMap<String, String>,
}

impl Entry {
    fn new(reference: &Reference, platform: &Platform, registry: &Client) -> Self {
        let name = with_platform(reference, platform).whole();
        let attributes = iter::once(("ref".to_owned(), name)).chain(insecure(registry, reference).map(|(key, value)| (key.to_owned(), value.to_owned())));
        Self { kind: "registry", attributes: attributes.collect() }
    }
}

impl From<Entry> for frontend::CacheOptionsEntry {
    fn from(Entry { kind, attributes }: Entry) -> Self { Self { r#type: kind.to_owned(), attrs: attributes } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
