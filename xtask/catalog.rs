use core::num::NonZero;
use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use cargo_metadata::Metadata;
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, DigestAlgorithm, Platform};
use secrecy::{ExposeSecret, SecretString};
use toml_edit::{DocumentMut, Item};
use validated::Validated;
use zirbana_registry::{AuthConfig, Client};

use crate::artifacts::{self, Edit};
use crate::errors::Failure;
use crate::workspace::{decode, substitute};

#[derive(Debug, Clone)]
pub(crate) struct Assignment {
    key: String,
    digest: Digest,
}

impl FromStr for Assignment {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let (key, digest) = raw.split_once('=').filter(|(key, _)| !key.is_empty()).ok_or_else(|| "expected key=sha256:digest".to_owned())?;
        let digest = digest.parse::<Digest>().map_err(|error| error.to_string())?;
        (digest.algorithm() == &DigestAlgorithm::Sha256).then(|| Self { key: key.to_owned(), digest }).ok_or_else(|| "expected a SHA-256 digest".to_owned())
    }
}

struct Catalog {
    path: PathBuf,
    before: String,
    document: DocumentMut,
    entries: Vec<Entry>,
}

struct Entry {
    key: String,
    tagged: String,
    reference: Reference,
}

#[derive(Clone, Copy)]
enum Query<'pin> {
    Tag,
    Digest(&'pin Digest),
}

pub(crate) async fn bump(workspace: &Metadata, images: &[String], exclude: &[String], credentials: Option<&SecretString>, bound: NonZero<usize>, preview: bool) -> Result<(), Failure> {
    let paths = workspace.workspace_packages().iter().map(|package| package.manifest_path.as_std_path().with_file_name("images.toml")).collect::<BTreeSet<_>>();
    let catalogs = paths
        .into_iter()
        .filter_map(|path| match fs_err::read_to_string(&path) {
            Err(absent) if absent.kind() == ErrorKind::NotFound => None,
            source => Some(source.map_err(Failure::from).and_then(|before| {
                Catalog::read(path, before, |key| ((images.is_empty() || images.iter().any(|image| image == key)) && !exclude.iter().any(|image| image == key)).then_some(Query::Tag))
            })),
        })
        .collect::<Validated<Vec<_>, _>>()
        .ok()
        .map_err(Failure::Diagnostics)?;
    let keys = catalogs.iter().flat_map(|catalog| catalog.entries.iter().map(|entry| entry.key.as_str())).collect::<BTreeSet<_>>();
    let unknown = images.iter().find(|key| !keys.contains(key.as_str()) && !exclude.contains(key));
    match unknown {
        Some(key) => Err(Failure::Selection(key.clone())),
        None => update(workspace, catalogs, credentials, bound, preview).await,
    }
}

pub(crate) async fn pin(workspace: &Metadata, path: PathBuf, assignments: &[Assignment], credentials: Option<&SecretString>, bound: NonZero<usize>, preview: bool) -> Result<(), Failure> {
    if let Some(key) = assignments.iter().map(|entry| entry.key.as_str()).duplicates().next() {
        return Err(Failure::Duplicate { path, key: key.to_owned() });
    }
    let source = fs_err::read_to_string(&path)?;
    let updates = assignments.iter().map(|entry| (entry.key.as_str(), &entry.digest)).collect::<BTreeMap<_, _>>();
    let catalog = Catalog::read(path, source, |key| updates.get(key).copied().map(Query::Digest))?;
    match updates.keys().find(|key| !catalog.document.contains_key(key)) {
        Some(key) => Err(Failure::Selection(format!("{key} in {}", catalog.path.display()))),
        None => update(workspace, vec![catalog], credentials, bound, preview).await,
    }
}

async fn update(workspace: &Metadata, catalogs: Vec<Catalog>, credentials: Option<&SecretString>, bound: NonZero<usize>, preview: bool) -> Result<(), Failure> {
    let cargo = workspace.workspace_root.as_std_path().join("Cargo.toml");
    let platforms = platforms(workspace, &cargo)?;
    let ordered = catalogs.iter().flat_map(|catalog| catalog.entries.iter().map(|entry| &entry.reference)).map(|reference| (reference.whole(), reference)).collect::<BTreeMap<_, _>>();
    let client = Client::new(credentials.map_or_else(|| Ok(AuthConfig::default()), |text| text.expose_secret().parse())).map_err(|source| Failure::RegistryClient(Box::new(source)))?;
    let mut inspected = client.inspect_all(ordered.values().copied(), bound).await;
    let digests = ordered
        .into_iter()
        .map(|(name, reference)| {
            let image = inspected
                .remove(reference)
                .ok_or_else(|| Failure::MissingImage(Box::new(reference.clone())))?
                .map_err(|source| Failure::Registry { reference: Box::new(reference.clone()), source: Box::new(source) })?;
            let failures = platforms
                .iter()
                .filter_map(|platform| {
                    let count = image.variants.iter().filter(|entry| zirbana_registry::platforms::matches(&entry.platform, platform)).map(|entry| entry.manifest.as_ref()).unique().count();
                    (count != 1).then(|| Failure::Platform { reference: Box::new(reference.clone()), platform: Box::new(platform.clone()), count })
                })
                .collect();
            match NEVec::try_from_vec(failures) {
                Some(failures) => Err(Failure::Diagnostics(failures)),
                None => Ok((name, image.image.digest)),
            }
        })
        .collect::<Validated<BTreeMap<_, _>, _>>()
        .ok()
        .map_err(Failure::Diagnostics)?;

    let edits = catalogs.into_iter().map(|catalog| catalog.edit(&digests)).filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
    artifacts::publish(workspace.workspace_root.as_std_path(), &edits, preview, None)
}

impl Catalog {
    fn read<'read>(path: PathBuf, before: String, query: impl Fn(&str) -> Option<Query<'read>>) -> Result<Self, Failure> {
        let document = decode(&path, &before)?;
        let entries = document.iter().filter_map(|(key, item)| query(key).map(|query| parse(&path, key, item, query))).collect::<Validated<Vec<_>, _>>().ok().map_err(Failure::Diagnostics)?;
        Ok(Self { path, before, document, entries })
    }

    fn edit(mut self, digests: &BTreeMap<String, Digest>) -> Result<Option<Edit>, Failure> {
        self.entries.into_iter().try_for_each(|Entry { key, tagged, reference }| {
            let digest = digests.get(&reference.whole()).ok_or_else(|| Failure::MissingImage(Box::new(reference.clone())))?;
            (digest.algorithm() == &DigestAlgorithm::Sha256).then_some(()).ok_or_else(|| Failure::Digest { path: self.path.clone(), key: key.clone(), digest: digest.to_string() })?;
            self.document.get_mut(&key).and_then(Item::as_value_mut).into_iter().for_each(|value| substitute(value, &format!("{tagged}@{digest}")));
            Ok::<(), Failure>(())
        })?;
        Ok(Edit::replace(self.path, Some(self.before.into_bytes()), self.document.to_string()))
    }
}

fn parse(path: &Path, key: &str, value: &Item, query: Query<'_>) -> Result<Entry, Failure> {
    let missing = || Failure::Tag { path: path.to_owned(), key: key.to_owned() };
    let raw = value.as_str().ok_or_else(missing)?;
    let reference = raw.parse::<Reference>().map_err(|source| Failure::Reference { path: path.to_owned(), key: key.to_owned(), source })?;
    let tagged = raw.split_once('@').map_or(raw, |(tagged, _)| tagged);
    let tag = reference.tag().filter(|_| tagged.rsplit('/').next().is_some_and(|repo| repo.contains(':'))).ok_or_else(missing)?;
    let reference = match query {
        Query::Tag => Reference::with_tag(reference.registry().to_owned(), reference.repository().to_owned(), tag.to_owned()),
        Query::Digest(digest) => reference.clone_with_digest(digest.to_string()),
    };
    Ok(Entry { key: key.to_owned(), tagged: tagged.to_owned(), reference })
}

fn platforms(workspace: &Metadata, path: &Path) -> Result<NEVec<Platform>, Failure> {
    let declared = workspace
        .workspace_metadata
        .get("image-platforms")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| Failure::Field { path: path.to_owned(), field: "workspace.metadata.image-platforms" })?;
    let platforms = declared
        .iter()
        .map(|value| value.as_str().and_then(zirbana_registry::platforms::parse).ok_or_else(|| Failure::PlatformSpec { path: path.to_owned(), spec: value.to_string() }))
        .collect::<Validated<Vec<_>, _>>()
        .ok()
        .map_err(Failure::Diagnostics)?;
    NEVec::try_from_vec(platforms).ok_or_else(|| Failure::Field { path: path.to_owned(), field: "at least one workspace.metadata.image-platforms entry" })
}
