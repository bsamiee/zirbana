use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::{NEVec, nev};

use super::{Application, Ecosystem, EcosystemError, dotnet, node, python, rust};
use crate::image::{Content, Dockerfile};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub content: Content,
    pub entry: Option<NEVec<String>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn discover(held: &BTreeMap<String, Vec<u8>>, selected: Option<&Path>) -> impl Iterator<Item = (PathBuf, Result<Candidate, EcosystemError>)> {
    held.iter().filter_map(move |(relative, bytes)| {
        let path = Path::new(relative);
        let folder = path.parent()?;
        let filename = path.file_name()?.to_str()?;
        let pip_lock = python::LOCKFILES.iter().any(|(file, tool)| *file == filename && matches!(tool, python::Lockfile::Pip | python::Lockfile::Requirements));
        let recognized = matches!(filename, node::MANIFEST | python::MANIFEST | rust::MANIFEST | "Dockerfile" | "index.html") || dotnet::is_project(path) || pip_lock;
        let explicit = selected == Some(path);
        let automatic = || !folder.iter().any(|part| part == "node_modules" || part == ".venv");
        (recognized && (explicit || selected.map_or_else(automatic, |selection| selection == folder))).then_some(())?;
        let preferred = || !explicit && folder.join("Dockerfile").to_str().is_some_and(|recipe| held.contains_key(recipe));
        let package = |project, ecosystem, entry| Candidate { content: Content::Application(Application { project, ecosystem, .. }), entry };
        let found = match filename {
            "Dockerfile" => Ok(Some(Candidate { content: Content::Dockerfile(Dockerfile { path: path.to_owned(), .. }), entry: None })),
            "index.html" if !folder.as_os_str().is_empty() && selected.is_some() && !preferred() =>
                Ok(Some(Candidate { content: Content::Files { folder: folder.to_owned(), from: None }, entry: None })),
            _ if preferred() => Ok(None),
            node::MANIFEST => node::runnable(relative, folder, bytes, held).map(|named| named.map(|app| Candidate { content: Content::Application(app), entry: None })),
            python::MANIFEST => python_candidate(relative, folder, Some(bytes), held),
            _ if pip_lock && !folder.join(python::MANIFEST).to_str().is_some_and(|manifest| held.contains_key(manifest)) => python_candidate(relative, folder, None, held),
            rust::MANIFEST =>
                rust::runnable(relative, folder, bytes, held).map(|named| named.map(|(project, binary)| package(project, Ecosystem::Rust { folder: folder.to_owned(), binary: Some(binary) }, None))),
            _ if dotnet::is_project(path) =>
                dotnet::runnable(relative, bytes, held).map(|entry| entry.map(|(name, entry)| package(name, Ecosystem::Dotnet { project: path.to_owned() }, entry.map(NEVec::new)))),
            _ => Ok(None),
        };
        found.transpose().map(|result| (path.to_owned(), result))
    })
}

fn python_candidate(path: &str, folder: &Path, bytes: Option<&[u8]>, held: &BTreeMap<String, Vec<u8>>) -> Result<Option<Candidate>, EcosystemError> {
    let manifest = python::manifest(path, bytes)?;
    let tool = |name: &str| manifest.get("tool")?.get(name);
    let field = |name: &str| manifest.get("project").and_then(|project| project.get(name)).or_else(|| tool("poetry")?.get(name));
    let name = field("name").and_then(toml::Value::as_str).unwrap_or_default();
    let script = field("scripts").and_then(toml::Value::as_table).and_then(|scripts| scripts.keys().find(|key| *key == name).or_else(|| scripts.keys().exactly_one().ok()));
    let module = name.split(['-', '_', '.']).filter(|part| !part.is_empty()).join("_").to_ascii_lowercase();
    let holds = |file: &Path| folder.join(file).to_str().is_some_and(|file| held.contains_key(file));
    let main = Path::new(&module).join("__main__.py");
    let module_main = !module.is_empty() && holds(&main);
    let packaged_main = !module.is_empty() && holds(&Path::new("src").join(main));
    let local = [("__main__.py", "."), ("main.py", "main.py")].into_iter().find(|(file, _)| holds(Path::new(file)));
    if script.is_none() && !module_main && !packaged_main && local.is_none() {
        return Ok(None);
    }
    let (_, lock) = python::lock(folder, held)?;
    if bytes.is_none() && lock.path != path {
        return Ok(None);
    }
    let packaged = manifest.contains_key("build-system");
    let installs = match lock.tool {
        python::Lockfile::Uv => tool("uv").and_then(|uv| uv.get("package")).and_then(toml::Value::as_bool).unwrap_or(packaged),
        python::Lockfile::Poetry => tool("poetry").and_then(|poetry| poetry.get("package-mode")).and_then(toml::Value::as_bool).unwrap_or(true),
        python::Lockfile::Pip | python::Lockfile::Requirements => packaged,
    };
    let sources = !installs || !matches!(lock.tool, python::Lockfile::Uv);
    let entry = match script.filter(|_| installs) {
        Some(command) => Some(NEVec::new(command.clone())),
        None if module_main || installs && packaged_main => Some(nev!["python".to_owned(), "-m".to_owned(), module]),
        None => local.filter(|_| sources).map(|(_, file)| nev!["python".to_owned(), file.to_owned()]),
    };
    entry
        .map(|entry| {
            let application = Application { project: name.to_owned(), ecosystem: Ecosystem::Python { folder: folder.to_owned() }, .. };
            python::read(&application, folder, held)?;
            Ok(Candidate { content: Content::Application(application), entry: Some(entry) })
        })
        .transpose()
}
