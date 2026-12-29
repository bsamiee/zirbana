use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gix::object::tree::EntryKind;
use gix::traverse::tree::recorder::Entry;
use gix::{ObjectId, Repository};
use globset::{GlobBuilder, GlobMatcher};
use parse_dockerfile::{Flag, Instruction, Source, Stage};

use crate::ecosystems::{EcosystemError, is_dependency_input, join_within, reachable_from, within};
use crate::image::DockerfileFrontend;
use crate::source::{Snapshot, SourceError, entries};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Synchronization {
    places: BTreeMap<String, String>,
    named: Vec<(PathBuf, GlobMatcher)>,
}

impl Synchronization {
    pub(super) fn new(dockerfile: &str, frontend: &DockerfileFrontend, sync: &BTreeMap<PathBuf, String>) -> Result<Self, EcosystemError> {
        let DockerfileFrontend { filename, context, target } = frontend;
        let placed = |(source, place): (&PathBuf, &String)| {
            let source = join_within("", source)?;
            match Path::new(&source).strip_prefix(context) {
                Ok(below) => Ok((below.display().to_string(), place.clone())),
                Err(_) => Err(EcosystemError::OutsideContext { path: source.into(), context: context.clone() }),
            }
        };
        let places = sync.iter().map(placed).collect::<Result<_, EcosystemError>>()?;
        let sources = sources(dockerfile, target.as_deref()).map_err(|source| EcosystemError::Malformed { input: format!("`{filename}`"), source: source.into() })?;
        let matched = |source: PathBuf| {
            let glob = GlobBuilder::new(&source.display().to_string()).literal_separator(true).backslash_escape(true).build();
            glob.map(|glob| (source, glob.compile_matcher())).map_err(|source| EcosystemError::Malformed { input: format!("`{filename}`"), source: source.into() })
        };
        let named = sources.iter().filter_map(|source| within(Path::new(source.trim_start_matches('/')))).map(matched).collect::<Result<_, _>>()?;
        Ok(Self { places, named })
    }

    pub(super) async fn divide(self, context: &Snapshot) -> Result<(Snapshot, Snapshot, BTreeMap<String, String>), SourceError> {
        let division = Arc::new(self);
        let (building, synchronizing) = (Arc::clone(&division), Arc::clone(&division));
        let image = context.derive(move |repository, tree| building.image(repository, tree)).await?;
        let files = context.derive(move |repository, tree| select(repository, entries(repository, tree)?.into_iter().filter(|file| synchronizing.root(path(file)).is_some()), [])).await?;
        Ok((image, files, division.places.clone()))
    }

    fn image(&self, repository: &Repository, tree: ObjectId) -> Result<ObjectId, SourceError> {
        let files = entries(repository, tree)?.into_iter().filter(|file| file.mode.is_no_tree() && self.is_built(path(file))).collect::<Vec<_>>();
        let holds_nothing = |root: &&String| !files.iter().any(|file| path(file).starts_with(root)) && !self.places.keys().any(|other| other != *root && Path::new(other).starts_with(root));
        let source = repository.find_tree(tree)?;
        let emptied = self.places.keys().filter(|root| !root.is_empty()).filter(holds_nothing).map(|root| {
            let Some(entry) = source.lookup_entry_by_path(root)? else { return Ok(None) };
            Ok(Some(match entry.mode().kind() {
                EntryKind::Tree | EntryKind::Commit => (root.as_str(), EntryKind::Tree, ObjectId::empty_tree(repository.object_hash())),
                EntryKind::Blob | EntryKind::BlobExecutable | EntryKind::Link => (root.as_str(), EntryKind::Blob, repository.write_blob(b"")?.detach()),
            }))
        });
        let emptied = emptied.filter_map(Result::transpose).collect::<Result<Vec<_>, SourceError>>()?;
        select(repository, files, emptied)
    }

    fn is_built(&self, path: &Path) -> bool {
        self.root(path).is_none_or(|root| {
            let is_named = |(source, pattern): &(PathBuf, GlobMatcher)| !Path::new(root).starts_with(source) && path.ancestors().any(|at| pattern.is_match(at));
            is_dependency_input(path) || self.named.iter().any(is_named)
        })
    }

    fn root(&self, path: &Path) -> Option<&str> { self.places.keys().rev().find(|root| path.starts_with(root)).map(String::as_str) }
}

struct Read<'text> {
    stage: Option<&'text str>,
    sources: Vec<&'text str>,
}

impl<'text> Read<'text> {
    fn mount(options: &'text str) -> Self {
        let options = options.split(',').filter_map(|option| option.split_once('=')).collect::<BTreeMap<_, _>>();
        let is_bind = options.get("type").is_none_or(|kind| *kind == "bind");
        let source = ["source", "src"].into_iter().find_map(|name| options.get(name).copied()).unwrap_or(".");
        Self { stage: options.get("from").copied(), sources: is_bind.then_some(source).into_iter().collect() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

fn path(file: &Entry) -> &Path { Path::new(OsStr::from_bytes(&file.filepath)) }

fn select<'path>(repository: &Repository, files: impl IntoIterator<Item = Entry>, emptied: impl IntoIterator<Item = (&'path str, EntryKind, ObjectId)>) -> Result<ObjectId, SourceError> {
    let mut selected = repository.edit_tree(ObjectId::empty_tree(repository.object_hash()))?;
    emptied.into_iter().try_for_each(|(path, kind, id)| selected.upsert(path, kind, id).map(drop))?;
    files.into_iter().filter(|file| file.mode.is_no_tree()).try_for_each(|file| selected.upsert(file.filepath, file.mode.kind(), file.oid).map(drop))?;
    Ok(selected.write()?.detach())
}

// --- [DOCKERFILES]

fn sources(text: &str, target: Option<&str>) -> Result<BTreeSet<String>, parse_dockerfile::Error> {
    let dockerfile = parse_dockerfile::parse(text)?;
    let stages = dockerfile.stages().collect::<Vec<_>>();
    let position = |name: &str| {
        let is_named = |stage: &Stage<'_, '_>| stage.from.as_.as_ref().is_some_and(|(_, alias)| alias.value.eq_ignore_ascii_case(name));
        stages.iter().position(is_named).or_else(|| name.parse().ok().filter(|index| *index < stages.len()))
    };
    let start = target.map_or_else(|| stages.len().checked_sub(1), position);
    let needed = reachable_from(start, |&index| {
        let stage = stages.get(index).into_iter();
        let parents = stage.flat_map(|stage| iter::once(&*stage.from.image.value).chain(stage.instructions.iter().flat_map(reads).filter_map(|read| read.stage)));
        Ok::<_, !>(parents.filter_map(position).collect())
    });
    let instructions = needed.into_ok().into_keys().filter_map(|index| stages.get(index)).flat_map(|stage| stage.instructions);
    Ok(instructions.flat_map(reads).filter(|read| read.stage.is_none()).flat_map(|read| read.sources).map(str::to_owned).collect())
}

fn reads<'text>(instruction: &'text Instruction<'_>) -> Vec<Read<'text>> {
    match instruction {
        Instruction::Copy(copy) => vec![Read { stage: values(&copy.options, "from").next(), sources: paths(&copy.src) }],
        Instruction::Add(add) => vec![Read { stage: None, sources: paths(&add.src) }],
        Instruction::Run(run) => values(&run.options, "mount").map(Read::mount).collect(),
        _ => Vec::new(),
    }
}

fn values<'text>(flags: &'text [Flag<'_>], name: &'static str) -> impl Iterator<Item = &'text str> {
    flags.iter().filter(move |flag| flag.name.value == name).filter_map(|flag| Some(&*flag.value.as_ref()?.value))
}

fn paths<'text>(sources: &'text [Source<'_>]) -> Vec<&'text str> {
    let path = |source: &'text Source<'_>| match source {
        Source::Path(path) => Some(&*path.value),
        _ => None,
    };
    sources.iter().filter_map(path).collect()
}
