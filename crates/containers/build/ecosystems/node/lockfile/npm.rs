use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

use super::{Groups, Package, Source, located, nearest};
use crate::ecosystems::{EcosystemError, Project, json, parse};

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

pub(super) fn read(Project { root, lockfile, files, .. }: &Project<'_>) -> Result<BTreeMap<String, Package>, EcosystemError> {
    let Document { packages } = parse(lockfile, files, |text| json(text.as_bytes()))?;
    let target = |path: &String, location: &Location| location.resolved.clone().filter(|_| location.link).unwrap_or_else(|| path.clone());
    let keys = packages.iter().map(|(path, location)| (path.clone(), target(path, location))).collect::<BTreeMap<_, _>>();
    let entries = packages.iter().filter(|(_, location)| !location.link).map(|(path, Location { name, resolved, groups, .. })| {
        let is_installed = Path::new(path).iter().any(|folder| folder == "node_modules");
        let (source, place) = match resolved.as_deref().and_then(|resolved| resolved.strip_prefix("file:")) {
            _ if !is_installed => (Source::Member, located(root, path)),
            Some(archive) => (Source::Packed, located(root, archive)),
            None => (Source::Registry, String::new()),
        };
        let dependencies = groups.installed().chain(groups.peers()).filter_map(|(group, name, _)| Some((group, nearest(&keys, path, "node_modules", name)?)));
        (path.clone(), Package { source, path: place, name: name.clone(), dependencies: dependencies.collect() })
    });
    Ok(entries.collect())
}
