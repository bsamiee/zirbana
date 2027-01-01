use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::ErrorKind;

use futures::future;
use http::Method;
use itertools::{Either, Itertools};
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest};

use crate::client::Client;
use crate::connection::repeated;
use crate::content::{Content, all, walk, waves};
use crate::errors::RegistryError;
use crate::manifest::Document;
use crate::reference::{digest, referrers_tag, tagged};
use crate::repository::Repository;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StoredManifest {
    pub digest: Digest,
    pub tags: Vec<String> = Vec::new(),
    pub annotations: BTreeMap<String, String> = BTreeMap::new(),
    children: Vec<Digest> = Vec::new(),
    subject: Option<Digest> = None,
    version: Option<String> = None,
}

impl StoredManifest {
    fn named(&self) -> impl Iterator<Item = &Digest> { self.children.iter().chain(&self.subject) }
}

impl From<Document> for StoredManifest {
    fn from(Document { digest, manifest, .. }: Document) -> Self {
        let children = manifest.contents.children().iter().map(Descriptor::digest).cloned().collect();
        Self { digest, annotations: manifest.annotations(), children, subject: manifest.subject.as_ref().map(Descriptor::digest).cloned(), .. }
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
    known: HashMap<Digest, StoredManifest>,
}

impl Removal {
    async fn plan(target: &Repository, keep: Vec<Digest>, known: HashMap<Digest, StoredManifest>, may_leave: impl Fn(&StoredManifest) -> bool) -> Result<Self, RegistryError> {
        let listed = target.listed().await?;
        let walking = walk(listed.keys().chain(&keep).cloned().collect(), async |id: Digest| {
            let read = match known.get(&id) {
                Some(known) => Ok(known.clone()),
                None => target.manifest(&id).await.map(StoredManifest::from),
            };
            match read {
                Err(absent) if absent.kind() == ErrorKind::NotFound => Ok((Err(absent), Vec::new())),
                read => {
                    let (manifest, (tags, version)) = (read?, listed.get(&id).cloned().unwrap_or_default());
                    let next = manifest.named().cloned().collect();
                    Ok((Ok(StoredManifest { tags, version, ..manifest }), next))
                }
            }
        });
        let (known, absent): (HashMap<_, _>, HashMap<_, _>) = walking.await?.into_iter().partition_map(|(id, manifest)| match manifest {
            Ok(manifest) => Either::Left((id, manifest)),
            Err(absent) => Either::Right((id, absent)),
        });

        let subjects = known.keys().map(|id| (referrers_tag(id), id)).collect::<HashMap<_, _>>();
        let subject = |manifest: &StoredManifest| {
            let by_tag = || manifest.tags.iter().find_map(|tag| subjects.get(tag.split('.').next()?).copied());
            manifest.subject.as_ref().and_then(|subject| known.get_key_value(subject)).map(|(subject, _)| subject).or_else(by_tag)
        };
        let children = known.values().flat_map(|manifest| &manifest.children).collect::<HashSet<_>>();
        let artifacts = known.values().filter_map(|manifest| Some((subject(manifest)?, &manifest.digest))).into_group_map();
        let is_foreign = |manifest: &&StoredManifest| subject(manifest).is_none() && (!manifest.tags.is_empty() || !children.contains(&manifest.digest)) && !may_leave(manifest);
        let foreign = known.values().filter(is_foreign).map(|manifest| &manifest.digest).collect::<HashSet<_>>();

        let mut needed = foreign.iter().copied().chain(&keep).collect::<HashSet<_>>();
        let mut pending = needed.iter().copied().collect::<Vec<_>>();
        while let Some(id) = pending.pop() {
            let next = known.get(id).into_iter().flat_map(|manifest| &manifest.children).chain(artifacts.get(id).into_iter().flatten().copied());
            pending.extend(next.filter(|&next| needed.insert(next)));
        }
        if let Some((_, unread)) = absent.into_iter().find(|(id, _)| needed.contains(id) || listed.contains_key(id)) {
            return Err(unread);
        }
        let ordered = known.values().sorted_by_cached_key(|manifest| manifest.digest.to_string());
        let (refused, manifests) =
            ordered.filter(|manifest| foreign.contains(&manifest.digest) || !needed.contains(&manifest.digest)).cloned().partition(|manifest| foreign.contains(&manifest.digest));
        Ok(Self { manifests, refused, lists_untagged: target.registry.has_packages(), repository: target.reference.clone(), keep, known })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn removal(&self, repository: &Reference, keep: &[Digest], may_leave: impl Fn(&StoredManifest) -> bool) -> Result<Removal, RegistryError> {
        Removal::plan(&self.open(repository)?, keep.to_vec(), HashMap::new(), may_leave).await
    }

    pub async fn remove(&self, removal: Removal) -> Result<Vec<StoredManifest>, RegistryError> {
        let target = self.open(&removal.repository)?;
        let planned = removal.manifests.into_iter().collect::<HashSet<_>>();
        let is_planned = |manifest: &StoredManifest| planned.contains(manifest);
        let Removal { manifests, .. } = Removal::plan(&target, removal.keep, removal.known, is_planned).await?;
        let leaving = manifests.into_iter().filter(is_planned).map(|manifest| (manifest.digest.clone(), manifest)).collect::<HashMap<_, _>>();
        let mut removed = Vec::new();
        for wave in waves(&leaving, StoredManifest::named) {
            let deleting = wave.into_iter().map(async |manifest| target.delete(manifest).await.map(|()| manifest.clone()));
            let (deleted, failed): (Vec<_>, Vec<_>) = future::join_all(deleting).await.into_iter().partition_result();
            removed.extend(deleted);
            if let Some(source) = failed.into_iter().next() {
                let left = leaving.keys().filter(|id| removed.iter().all(|manifest: &StoredManifest| manifest.digest != **id)).cloned().collect();
                return Err(RegistryError::Removal { removed, left, source: Box::new(source) });
            }
        }
        Ok(removed)
    }
}

impl Repository {
    async fn listed(&self) -> Result<HashMap<Digest, (Vec<String>, Option<String>)>, RegistryError> {
        let repository = self.reference.repository();
        if self.registry.has_packages() {
            let versions = self.registry.versions(repository).await?.into_iter();
            return versions.map(|version| Ok((digest(repository, &version.name)?, (version.metadata.container.tags.into_iter().sorted().collect(), Some(version.url))))).collect();
        }
        let named = all(self.tags().await?.into_iter().map(async |tag| Ok(self.find(&tagged(&self.reference, &tag)).await?.map(|image| (image.digest, tag))))).await?;
        Ok(named.into_iter().flatten().into_group_map().into_iter().map(|(digest, tags)| (digest, (tags.into_iter().sorted().collect(), None))).collect())
    }

    async fn delete(&self, manifest: &StoredManifest) -> Result<(), RegistryError> {
        let deleting = repeated(async || match &manifest.version {
            Some(address) => self.registry.call(Method::DELETE, address).await.map(drop),
            None => self.registry.delete(self.reference.repository(), &manifest.digest).await,
        });
        match deleting.await {
            Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(()),
            answer => answer,
        }
    }
}
