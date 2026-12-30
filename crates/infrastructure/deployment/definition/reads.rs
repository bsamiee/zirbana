use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use zirbana_build::Edit;
use zirbana_build::ecosystems::Role;

use super::language::{Language, repository_folders};
use crate::host::Host;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Coverage {
    Lookups,
    Reads,
    Partial,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reads {
    pub(super) paths: BTreeSet<PathBuf>,
    coverage: Coverage,
}

impl Reads {
    pub(super) fn with_packages(self, host: &Host, language: Language) -> Self {
        let entries = repository_folders(&host.root).into_iter().flat_map(fs_err::read_dir).flatten().flatten();
        let manifests = entries.map(|entry| entry.path()).filter(|path| Role::of(path).is_some_and(Role::is_manifest));
        let installed = language.runtime().install_state(host);
        let relative = |path: PathBuf| path.strip_prefix(&host.root).map_or_else(|_| path.clone(), Path::to_owned);
        Self { paths: self.paths.into_iter().chain(manifests).chain(installed).map(relative).collect(), ..self }
    }

    pub(super) fn is_affected_by(&self, path: &Path, edit: Edit) -> bool {
        match (self.coverage, edit) {
            (Coverage::Partial, Edit::Created | Edit::Modified | Edit::Removed) | (Coverage::Reads, Edit::Created | Edit::Removed) => true,
            (Coverage::Lookups | Coverage::Reads, Edit::Modified) => self.paths.contains(path),
            (Coverage::Lookups, Edit::Created | Edit::Removed) =>
                path.ancestors().any(|place| self.paths.contains(place)) || path.parent() == Some(Path::new("")) && Role::of(path).is_some_and(Role::is_manifest),
        }
    }
}
