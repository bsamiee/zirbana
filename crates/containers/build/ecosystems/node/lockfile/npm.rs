use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

use super::{Entry, Groups, Package, located, nearest};
use crate::ecosystems::node::package_manager::PackageManager;
use crate::ecosystems::{EcosystemError, Marker, decode};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Document {
    packages: BTreeMap<String, Location>,
}

#[derive(Deserialize)]
struct Location {
    name: Option<String>,
    resolved: Option<String>,
    #[serde(default)]
    link: bool,
    #[serde(flatten)]
    groups: Groups,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn read(root: &str, lock: &Marker<'_, PackageManager>) -> Result<BTreeMap<String, Entry>, EcosystemError> {
    let Document { packages } = decode(lock.path, lock.text.as_bytes())?;
    let target = |path: &String, location: &Location| location.resolved.clone().filter(|_| location.link).unwrap_or_else(|| path.clone());
    let keys = packages.iter().map(|(path, location)| (path.clone(), target(path, location))).collect::<BTreeMap<_, _>>();
    let entries = packages.iter().filter(|(_, location)| !location.link).map(|(path, Location { name, resolved, groups, .. })| {
        let is_installed = Path::new(path).iter().any(|folder| folder == "node_modules");
        let package = match resolved.as_deref().and_then(|resolved| resolved.strip_prefix("file:")) {
            _ if !is_installed => Package::Member { folder: located(root, path), name: name.clone() },
            Some(archive) => Package::Packed(located(root, archive)),
            None => Package::Remote,
        };
        let dependencies = groups.installed().chain(groups.peers()).filter_map(|(group, name, _)| Some((group, nearest(&keys, path, "node_modules", name)?)));
        (path.clone(), Entry { package, dependencies: dependencies.collect() })
    });
    Ok(entries.collect())
}
