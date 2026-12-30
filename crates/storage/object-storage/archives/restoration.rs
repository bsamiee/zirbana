use core::{fmt, num::NonZero};
use std::{collections::BTreeMap, path::Path};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use strum::VariantArray;
use zirbana_accounts::{Provider, ProviderError, Refusal};

use super::{BucketArchive, BucketError, Index, Member, Object, Observed, Revision, blocking};
use crate::capabilities::{Capabilities, Enforcement, ObjectProperty};
use crate::objects::write_objects;
use crate::s3::ObjectStorage;
use crate::transfers::{Condition, Contents, Properties, Upload};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
enum Operation {
    Add { version: Option<String> },
    Replace { version: Option<String>, current: Revision },
    Remove(Revision),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BucketChanges {
    pub added: usize,
    pub replaced: usize,
    pub removed: usize,
}

impl BucketChanges {
    fn count(operations: &BTreeMap<String, Operation>) -> Self {
        operations.values().fold(Self::default(), |changes, operation| match operation {
            Operation::Add { .. } => Self { added: changes.added + 1, ..changes },
            Operation::Replace { .. } => Self { replaced: changes.replaced + 1, ..changes },
            Operation::Remove(_) => Self { removed: changes.removed + 1, ..changes },
        })
    }
}

// --- [CONDITIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RestoreConditions {
    pub provider: Provider,
    pub add: Option<Enforcement>,
    pub replace: Option<Enforcement>,
    pub remove: Option<Enforcement>,
    pub etag_omissions: Vec<ObjectProperty>,
}

impl RestoreConditions {
    fn new(provider: Provider, capabilities: Capabilities, BucketChanges { added, replaced, removed }: BucketChanges) -> Self {
        let compared = replaced + removed;
        Self {
            provider,
            add: (added > 0).then_some(capabilities.conditional_writes),
            replace: (replaced > 0).then_some(capabilities.conditional_writes),
            remove: (removed > 0).then_some(capabilities.conditional_deletes),
            etag_omissions: ObjectProperty::VARIANTS.iter().copied().filter(|property| compared > 0 && capabilities.keeps(*property)).collect(),
        }
    }

    fn is_blocked(&self) -> bool { [self.add, self.replace, self.remove].contains(&Some(Enforcement::Unsupported)) }

    fn covers(&self, remaining: &Self) -> bool {
        let conditions = [(self.add, remaining.add), (self.replace, remaining.replace), (self.remove, remaining.remove)];
        !self.is_blocked()
            && conditions.iter().all(|(reviewed, needed)| needed.is_none() || needed == reviewed)
            && (remaining.etag_omissions.is_empty() || remaining.etag_omissions == self.etag_omissions)
    }
}

impl fmt::Display for RestoreConditions {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "Target {}", self.provider)?;
        let requests = [
            ("Add via PutObject or CompleteMultipartUpload with If-None-Match: * for an absent key", self.add),
            ("Replace via PutObject or CompleteMultipartUpload with If-Match on the reviewed ETag of the visible object", self.replace),
            ("Remove via DeleteObject with If-Match on the reviewed ETag of the visible object", self.remove),
        ];
        requests.iter().filter_map(|(request, enforcement)| Some((request, enforcement.as_ref()?))).try_for_each(|(request, enforcement)| write!(out, "\n  {request} ({enforcement})"))?;
        match self.etag_omissions.as_slice() {
            [] => Ok(()),
            properties => write!(out, "\nA change after the last read can leave the ETag unchanged. If-Match does not compare {}.", properties.iter().format(", ")),
        }?;
        match (self.add, self.replace, self.remove) {
            (None, None, None) => out.write_str(". No object changes."),
            _ => out.write_str("\nPause other writers throughout restore, including multipart uploads and changes to metadata, tags and holds."),
        }
    }
}

// --- [PLANS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BucketRestore {
    bucket: String,
    archive: [u8; 32],
    conditions: RestoreConditions,
    operations: BTreeMap<String, Operation>,
}

impl BucketRestore {
    #[must_use]
    pub fn changes(&self) -> BucketChanges { BucketChanges::count(&self.operations) }

    #[must_use]
    pub const fn conditions(&self) -> &RestoreConditions { &self.conditions }

    pub fn covers(&self, remaining: &Self) -> Result<(), BucketError> {
        let is_target = self.bucket == remaining.bucket && self.archive == remaining.archive && self.conditions.provider == remaining.conditions.provider;
        is_target.ok_or(BucketError::Plan)?;
        let changed = remaining.operations.iter().find(|(key, operation)| self.operations.get(*key) != Some(*operation));
        changed.map_or(Ok(()), |(key, _)| Err(BucketError::Changed(key.clone())))?;
        self.conditions.covers(&remaining.conditions).ok_or(BucketError::Plan)
    }
}

impl fmt::Display for BucketRestore {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let BucketChanges { added, replaced, removed } = self.changes();
        writeln!(out, "Bucket {} has {added} missing keys, {replaced} changed keys and {removed} keys absent from the archive", self.bucket.escape_debug())?;
        writeln!(out, "{}", self.conditions)?;
        self.operations.iter().try_for_each(|(key, operation)| match operation {
            Operation::Add { version } => writeln!(out, "  Add {} from {}", key.escape_debug(), version.as_deref().unwrap_or("an unversioned object")),
            Operation::Replace { version, current } => writeln!(out, "  Replace {} at {current} from {}", key.escape_debug(), version.as_deref().unwrap_or("an unversioned object")),
            Operation::Remove(current) => writeln!(out, "  Remove {} at {current}", key.escape_debug()),
        })
    }
}

struct Review {
    plan: BucketRestore,
    index: Index,
    etags: BTreeMap<String, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Object {
    fn has_properties(&self, observed: &Observed) -> bool {
        let tags = match (&self.properties.tags, &observed.properties.tags) {
            (None, _) => None,
            (Some(tags), None) if tags.is_empty() => Some(tags.clone()),
            (Some(_), current) => current.clone(),
        };
        self.bytes == observed.bytes && self.properties == Properties { tags, ..observed.properties.clone() }
    }
}

impl ObjectStorage {
    // --- [REVIEW]

    pub async fn stage_bucket(&self, bucket: &str, archive: &Path, concurrency: NonZero<usize>) -> Result<BucketRestore, BucketError> {
        self.review(bucket, archive, concurrency).await.map(|review| review.plan)
    }

    async fn review(&self, bucket: &str, archive: &Path, concurrency: NonZero<usize>) -> Result<Review, BucketError> {
        let path = archive.to_owned();
        let (etags, index) = futures::join!(self.etags(bucket), blocking(move || Index::read(&path)));
        let (etags, index) = (etags?, index?);
        index.members.iter().try_for_each(|(key, member)| self.require(format_args!("{bucket}/{key}"), member.object.properties.admitted(self.capabilities)))?;
        let is_tagged = index.members.values().any(|member| member.object.properties.is_tagged());

        let compared = stream::iter(&etags).map(async |(key, etag)| {
            let current = self.read_object(bucket, key, None).await?.filter(|current| current.revision.etag == *etag).ok_or_else(|| BucketError::Changed(key.clone()))?;
            let has_tags = current.properties.tags.is_some() || !is_tagged;
            self.require(format_args!("{bucket}/{key}"), has_tags.ok_or(Refusal::Unsupported("it keeps no object tags, and the archive has some")))?;
            let operation = match index.members.get(key) {
                None => Some(Operation::Remove(current.revision)),
                Some(member) if self.has_contents(bucket, member, &current).await? => None,
                Some(Member { object, .. }) => Some(Operation::Replace { version: object.version.clone(), current: current.revision }),
            };
            Ok::<_, BucketError>(operation.map(|operation| (key.clone(), operation)))
        });
        let missing = index.members.iter().filter(|(key, _)| !etags.contains_key(*key));
        let additions = missing.map(|(key, member)| Ok((key.clone(), Operation::Add { version: member.object.version.clone() })));
        let changes = compared.buffer_unordered(concurrency.get()).try_filter_map(async |change| Ok(change));
        let operations = changes.chain(stream::iter(additions)).try_collect().await?;
        let conditions = RestoreConditions::new(self.provider, self.capabilities, BucketChanges::count(&operations));
        let plan = BucketRestore { bucket: bucket.to_owned(), archive: index.fingerprint, conditions, operations };
        if plan.conditions.is_blocked() { Err(BucketError::Unsupported(Box::new(plan))) } else { Ok(Review { plan, index, etags }) }
    }

    async fn has_contents(&self, bucket: &str, Member { object, checksum, .. }: &Member, current: &Observed) -> Result<bool, BucketError> {
        match (object.has_properties(current), &current.checksum) {
            (false, _) => Ok(false),
            (true, Some(stored)) => Ok(stored == checksum),
            (true, None) => Ok(self.read_digest(bucket, &object.key, &current.revision).await? == object.digest),
        }
    }

    async fn read_digest(&self, bucket: &str, key: &str, revision: &Revision) -> Result<[u8; 32], BucketError> {
        const READ: &str = "read the bucket object's contents";
        let request = self.s3.get_object().bucket(bucket).key(key).if_match(&revision.etag).set_version_id(revision.version.clone());
        let answer = request.send().await.map_err(|source| self.object_read_error(key, READ, source))?;
        self.is_revision(revision, answer.e_tag(), answer.version_id()).ok_or_else(|| BucketError::Changed(key.to_owned()))?;
        let parts = stream::try_unfold(answer.body, async |mut body| body.try_next().await.map(|part| part.map(|part| (part, body))));
        let hash = parts.try_fold(Sha256::new(), async |hash, part| Ok(hash.chain_update(part))).await.map_err(ProviderError::sdk(self.provider, READ))?;
        Ok(hash.finalize().into())
    }

    // --- [CHANGES]

    pub async fn install_bucket(&self, archive: &Path, plan: &BucketRestore, concurrency: NonZero<usize>) -> Result<BucketArchive, BucketError> {
        let bucket = plan.bucket.as_str();
        let Review { plan: remaining, index, etags: mut expected } = self.review(bucket, archive, concurrency).await?;
        plan.covers(&remaining)?;
        let writes = remaining.operations.iter().filter_map(|(key, operation)| {
            let reviewed = match operation {
                Operation::Add { .. } => None,
                Operation::Replace { current, .. } => Some(current),
                Operation::Remove(_) => return None,
            };
            Some(self.restore_object(bucket, archive, index.members.get(key)?, reviewed))
        });
        expected.extend(write_objects(writes, concurrency).await?);
        let removals = remaining.operations.iter().filter_map(|(key, operation)| match operation {
            Operation::Remove(reviewed) => Some(self.remove_reviewed(bucket, key, reviewed)),
            Operation::Add { .. } | Operation::Replace { .. } => None,
        });
        write_objects(removals, concurrency).await?;
        expected.retain(|key, _| index.members.contains_key(key));
        (self.etags(bucket).await? == expected).ok_or_else(|| BucketError::Concurrent(bucket.to_owned()))?;
        Ok(index.contents())
    }

    async fn restore_object(&self, bucket: &str, archive: &Path, member: &Member, reviewed: Option<&Revision>) -> Result<(String, String), BucketError> {
        let Member { object: Object { key, properties, bytes, .. }, checksum, offset } = member;
        let changed = || BucketError::Changed(key.clone());
        let replaced_tags = match reviewed {
            None => None,
            Some(reviewed) => self.read_object(bucket, key, None).await?.filter(|current| current.revision == *reviewed).ok_or_else(changed)?.properties.tags,
        };
        let properties = Properties { tags: properties.tags.clone().or(replaced_tags), ..properties.clone() };
        let condition = reviewed.map_or(Condition::Absent, |revision| Condition::Matches(revision.etag.clone()));
        let checksum = self.capabilities.checksums.then(|| checksum.clone());
        let contents = Contents { path: archive, offset: *offset, length: *bytes };
        let failure = match self.put(bucket, key, &contents, Upload { properties, condition, checksum, lock: None }).await {
            Err(error) if error.is_rejected() => return Err(BucketError::rejected(key, None, error)),
            Err(error) => Some(error.into()),
            Ok(None) => Some(changed()),
            Ok(Some(_)) => None,
        };
        let restored = async {
            let current = self.read_object(bucket, key, None).await?.ok_or_else(changed)?;
            let is_restored = self.has_contents(bucket, member, &current).await?;
            is_restored.then(|| (key.clone(), current.revision.etag)).ok_or_else(changed)
        };
        restored.await.map_err(|error| failure.unwrap_or(error))
    }

    async fn remove_reviewed(&self, bucket: &str, key: &str, reviewed: &Revision) -> Result<(), BucketError> {
        match self.read_object(bucket, key, None).await? {
            None => Ok(()),
            Some(Observed { revision, .. }) if revision == *reviewed => {
                let condition = self.capabilities.conditional_deletes.is_requested().then_some(revision.etag);
                self.remove_object(bucket, key, None, condition, false).await.map_err(|error| BucketError::rejected(key, None, error))
            }
            Some(_) => Err(BucketError::Changed(key.to_owned())),
        }
    }
}
