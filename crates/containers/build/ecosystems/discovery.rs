use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;

use super::{Application, Ecosystem, EcosystemError, dotnet, node, python, rust, within};
use crate::image::{Content, Dockerfile};
use crate::source::Refusal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub content: Content,
    pub entry: Option<NEVec<String>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn discover(held: &BTreeMap<String, Vec<u8>>, selected: Option<&Path>, refused: impl Fn(&str) -> Option<Refusal>) -> impl Iterator<Item = (PathBuf, Result<Candidate, EcosystemError>)> {
    let selected = selected.map(|path| within(path).unwrap_or_else(|| path.to_owned()));
    held.iter().filter_map(move |(relative, bytes)| {
        let selected = selected.as_deref();
        let path = Path::new(relative);
        let folder = path.parent()?;
        let filename = path.file_name()?.to_str()?;
        let pip_lock = python::is_pip_lock(filename);
        let static_site = filename == "index.html" && !folder.as_os_str().is_empty() && selected.is_some();
        let recognized = matches!(filename, node::MANIFEST | python::MANIFEST | rust::MANIFEST | "Dockerfile") || dotnet::is_project(path) || pip_lock || static_site;
        let explicit = selected == Some(path);
        let automatic = || !folder.iter().any(|part| part == "node_modules" || part == ".venv");
        (recognized && (explicit || selected.map_or_else(automatic, |selection| selection == folder))).then_some(())?;
        let beside = |name: &str| folder.join(name).to_str().is_some_and(|file| held.contains_key(file));
        let package = |project, ecosystem, entry| Candidate { content: Content::Application(Application { project, ecosystem, .. }), entry };
        let found = match filename {
            _ if !explicit && filename != "Dockerfile" && beside("Dockerfile") => Ok(None),
            _ if !explicit && pip_lock && beside(python::MANIFEST) => Ok(None),
            _ if let Some(reason) = refused(relative) => Err(EcosystemError::malformed(relative)(reason)),
            "Dockerfile" => Ok(Some(Candidate { content: Content::Dockerfile(Dockerfile { path: path.to_owned(), .. }), entry: None })),
            "index.html" => Ok(Some(Candidate { content: Content::Files { folder: folder.to_owned(), from: None }, entry: None })),
            node::MANIFEST => node::runnable(relative, folder, bytes, held).map(|named| named.map(|app| Candidate { content: Content::Application(app), entry: None })),
            _ if filename == python::MANIFEST || pip_lock =>
                python::runnable(relative, folder, held).map(|named| named.map(|(app, entry)| Candidate { content: Content::Application(app), entry: Some(entry) })),
            rust::MANIFEST =>
                rust::runnable(relative, folder, bytes, held).map(|named| named.map(|(project, binary)| package(project, Ecosystem::Rust { folder: folder.to_owned(), binary: Some(binary) }, None))),
            _ if dotnet::is_project(path) =>
                dotnet::runnable(relative, bytes, held).map(|entry| entry.map(|(name, entry)| package(name, Ecosystem::Dotnet { project: path.to_owned() }, entry.map(NEVec::new)))),
            _ => Ok(None),
        };
        found.transpose().map(|result| (path.to_owned(), result))
    })
}
