use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::ErrorKind;

use futures::future;
use itertools::{Either, Itertools};
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest};

use crate::client::Client;
use crate::connection::repeated;
use crate::content::{Content, all, walk, waves};
use crate::errors::RegistryError;
use crate::manifest::Manifest;
use crate::reference::{digest, referrers_tag, tagged};
use crate::repository::Repository;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredManifest {
    pub digest: Digest,
    pub tags: Vec<String> = Vec::new(),
    pub annotations: BTreeMap<String, String> = BTreeMap::new(),
    version: Option<String> = None,
}

#[derive(Debug, Clone)]
struct Node {
    children: Vec<Digest>,
    subject: Option<Digest>,
    annotations: BTreeMap<String, String>,
}

impl From<&Manifest> for Node {
    fn from(manifest: &Manifest) -> Self {
        Self { children: manifest.children().iter().map(Descriptor::digest).cloned().collect(), subject: manifest.subject().cloned(), annotations: manifest.annotations() }
    }
}

#[derive(Debug)]
#[must_use]
pub struct Removal {
    pub mut(self) manifests: Vec<StoredManifest>,
    pub mut(self) refused: Vec<StoredManifest>,
    pub mut(self) lists_untagged: bool,
    repository: Reference,
    keep: Vec<Digest>,
    nodes: HashMap<Digest, Node>,
}

impl Removal {
    async fn plan(target: &Repository, keep: Vec<Digest>, known: HashMap<Digest, Node>, may_leave: impl Fn(&StoredManifest) -> bool) -> Result<Self, RegistryError> {
        let mut stored = target.stored().await?;
        let walking = walk(stored.keys().chain(&keep).cloned().collect(), async |id: Digest| {
            let node = match known.get(&id) {
                Some(node) => node.clone(),
                None => Node::from(&target.manifest(&id).await?.manifest),
            };
            let next = node.children.iter().chain(&node.subject).cloned().collect();
            Ok((node, next))
        });
        let (nodes, absent) = walking.await?;

        let children = nodes.values().flat_map(|node| &node.children).collect::<HashSet<_>>();
        let subjects = nodes.keys().map(|id| (referrers_tag(id), id)).collect::<HashMap<_, _>>();
        let manifests = nodes.iter().map(|(id, node)| {
            let manifest = StoredManifest { annotations: node.annotations.clone(), ..stored.remove(id).unwrap_or_else(|| StoredManifest { digest: id.clone(), .. }) };
            let by_tag = || manifest.tags.iter().find_map(|tag| subjects.get(tag.split('.').next()?).copied());
            let subject = node.subject.as_ref().filter(|&subject| nodes.contains_key(subject)).or_else(by_tag);
            (id, manifest, subject)
        });
        let manifests = manifests.collect::<Vec<_>>();
        let artifacts = manifests.iter().filter_map(|(id, _, subject)| Some(((*subject)?, *id))).into_group_map();
        let is_foreign = |id: &Digest, manifest: &StoredManifest| (!manifest.tags.is_empty() || !children.contains(id)) && !may_leave(manifest);
        let foreign = manifests.iter().filter(|(id, manifest, subject)| subject.is_none() && is_foreign(id, manifest)).map(|(id, ..)| *id).collect::<HashSet<_>>();

        let mut needed = foreign.iter().copied().chain(&keep).collect::<HashSet<_>>();
        let mut pending = needed.iter().copied().collect::<Vec<_>>();
        while let Some(id) = pending.pop() {
            let next = nodes.get(id).into_iter().flat_map(|node| &node.children).chain(artifacts.get(id).into_iter().flatten().copied());
            pending.extend(next.filter(|&next| needed.insert(next)));
        }
        if let Some((_, unread)) = absent.into_iter().find(|(id, _)| needed.contains(id) || stored.contains_key(id)) {
            return Err(unread);
        }
        let (manifests, refused) = manifests
            .into_iter()
            .sorted_by_cached_key(|(id, ..)| id.to_string())
            .filter(|(id, ..)| foreign.contains(id) || !needed.contains(id))
            .partition_map(|(id, manifest, _)| if needed.contains(id) { Either::Right(manifest) } else { Either::Left(manifest) });
        Ok(Self { manifests, refused, lists_untagged: target.registry.has_packages(), repository: target.reference.clone(), keep, nodes })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn removal(&self, repository: &Reference, keep: &[Digest], may_leave: impl Fn(&StoredManifest) -> bool) -> Result<Removal, RegistryError> {
        Removal::plan(&self.open(repository)?, keep.to_vec(), HashMap::new(), may_leave).await
    }

    pub async fn remove(&self, removal: Removal) -> Result<Vec<StoredManifest>, RegistryError> {
        let target = self.open(&removal.repository)?;
        let planned = removal.manifests.into_iter().map(|manifest| (manifest.digest.clone(), manifest)).collect::<HashMap<_, _>>();
        let is_planned = |manifest: &StoredManifest| planned.get(&manifest.digest) == Some(manifest);
        let Removal { manifests, nodes, .. } = Removal::plan(&target, removal.keep, removal.nodes, is_planned).await?;
        let leaving = manifests.into_iter().filter(is_planned).filter_map(|manifest| Some((manifest.digest.clone(), (nodes.get(&manifest.digest)?, manifest)))).collect::<HashMap<_, _>>();
        let mut left = leaving.keys().collect::<HashSet<_>>();
        for wave in waves(&leaving, |(node, _)| node.children.iter().chain(&node.subject)) {
            let deleting = wave.into_iter().map(async |(_, manifest)| target.delete(manifest).await.map(|()| &manifest.digest));
            let (deleted, failed): (Vec<_>, Vec<_>) = future::join_all(deleting).await.into_iter().partition_result();
            left = &left - &deleted.into_iter().collect();
            if let Some(source) = failed.into_iter().next() {
                return Err(RegistryError::Removal { left: left.into_iter().cloned().collect(), source: Box::new(source) });
            }
        }
        Ok(leaving.into_values().map(|(_, manifest)| manifest).collect())
    }
}

impl Repository {
    async fn stored(&self) -> Result<HashMap<Digest, StoredManifest>, RegistryError> {
        let repository = self.reference.repository();
        let manifests = if self.registry.has_packages() {
            let versions = self.registry.versions(repository).await?.into_iter();
            versions
                .map(|version| Ok(StoredManifest { digest: digest(repository, &version.name)?, tags: version.metadata.container.tags, version: Some(version.url), .. }))
                .collect::<Result<Vec<_>, RegistryError>>()?
        } else {
            let named = all(self.tags().await?.into_iter().map(async |tag| Ok(self.find(&tagged(&self.reference, &tag)).await?.map(|digest| (digest, tag))))).await?;
            named.into_iter().flatten().into_group_map().into_iter().map(|(digest, tags)| StoredManifest { digest, tags, .. }).collect()
        };
        Ok(manifests.into_iter().map(|manifest| (manifest.digest.clone(), StoredManifest { tags: manifest.tags.iter().sorted().cloned().collect(), ..manifest })).collect())
    }

    async fn delete(&self, manifest: &StoredManifest) -> Result<(), RegistryError> {
        let deleting = repeated(async || match &manifest.version {
            Some(address) => self.registry.delete_version(address).await,
            None => self.registry.delete(self.reference.repository(), &manifest.digest).await,
        });
        match deleting.await {
            Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(()),
            answer => answer,
        }
    }
}
