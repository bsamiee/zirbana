use core::{fmt, iter};
use std::{collections::BTreeMap, path::Path};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use strum::VariantArray;
use zirbana_accounts::{Provider, Refusal};

use super::{ArchivedObject, BucketArchive, BucketError, Index, Member, Observed, Revision, blocking};
use crate::capabilities::{Capabilities, Enforcement, ObjectProperty};
use crate::objects::{Object, write_objects};
use crate::s3::ObjectStorage;
use crate::transfers::{Condition, Properties, Upload, Uploaded};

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

    const fn enforced(&self) -> [Option<Enforcement>; 3] { [self.add, self.replace, self.remove] }

    fn covers(&self, remaining: &Self) -> bool {
        iter::zip(self.enforced(), remaining.enforced()).all(|(reviewed, needed)| needed.is_none() || needed == reviewed)
            && remaining.etag_omissions.iter().all(|property| self.etag_omissions.contains(property))
    }
}

impl fmt::Display for RestoreConditions {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "Target {}", self.provider)?;
        let requests = ["Add a missing key with If-None-Match: *", "Replace the reviewed ETag with If-Match", "Remove the reviewed ETag with If-Match"];
        iter::zip(requests, self.enforced()).try_for_each(|(request, enforcement)| enforcement.map_or(Ok(()), |enforcement| write!(out, "\n  {request} ({enforcement})")))?;
        if !self.etag_omissions.is_empty() {
            write!(out, "\nA change after the last read can leave the ETag unchanged. If-Match does not compare {}.", self.etag_omissions.iter().format(", "))?;
        }
        out.write_str(match self.enforced() {
            [None, None, None] => ". No object changes.",
            _ => "\nPause other writers throughout restore, including multipart uploads and changes to metadata, tags and holds.",
        })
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
    pub fn changes(&self) -> BucketChanges { BucketChanges::count(&self.operations) }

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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Member {
    fn has_properties(&self, observed: &Observed) -> bool {
        let ArchivedObject { bytes, properties, .. } = &self.object;
        let tags = match (&properties.tags, &observed.properties.tags) {
            (None, _) => None,
            (Some(tags), None) if tags.is_empty() => Some(tags.clone()),
            (Some(_), current) => current.clone(),
        };
        *bytes == observed.bytes && *properties == Properties { tags, ..observed.properties.clone() }
    }

    async fn is_stored(&self, object: Object<'_>, current: &Observed) -> Result<bool, BucketError> {
        match (self.has_properties(current), &current.checksum) {
            (false, _) => Ok(false),
            (true, Some(stored)) => Ok(*stored == self.object.checksum),
            (true, None) => (Object { version: current.revision.version.as_deref(), ..object }).fetch(Some(&current.revision.etag)).await.map(|(_, _, checksum)| checksum == self.object.checksum),
        }
    }
}

impl ObjectStorage {
    // --- [REVIEW]

    pub async fn stage_bucket(&self, bucket: &str, archive: &Path) -> Result<BucketRestore, BucketError> { self.review(bucket, archive).await.map(|(plan, ..)| plan) }

    async fn visible_etags(&self, bucket: &str) -> Result<BTreeMap<String, String>, BucketError> {
        Ok(self.visible_objects(bucket, false).await?.into_iter().filter_map(|(key, object)| Some((key, object.e_tag?))).collect())
    }

    async fn review(&self, bucket: &str, archive: &Path) -> Result<(BucketRestore, Index, BTreeMap<String, String>), BucketError> {
        let path = archive.to_owned();
        let (etags, index) = futures::join!(self.visible_etags(bucket), blocking(move || Index::read(&path)));
        let (etags, index) = (etags?, index?);
        index.members.iter().try_for_each(|(key, member)| self.require(self.object(bucket, key), member.object.properties.admitted(self.capabilities)))?;
        let is_tagged = index.members.values().any(|member| member.object.properties.is_tagged());

        let compared = stream::iter(&etags).map(async |(key, etag)| {
            let object = self.object(bucket, key);
            let current = object.observe_listed(Some(etag)).await?;
            let has_tags = current.properties.tags.is_some() || !is_tagged;
            self.require(object, has_tags.ok_or(Refusal::Unsupported("it keeps no object tags, and the archive has some")))?;
            let operation = match index.members.get(key) {
                None => Some(Operation::Remove(current.revision)),
                Some(member) if member.is_stored(object, &current).await? => None,
                Some(member) => Some(Operation::Replace { version: member.object.version.clone(), current: current.revision }),
            };
            Ok::<_, BucketError>(operation.map(|operation| (key.clone(), operation)))
        });
        let missing = index.members.iter().filter(|(key, _)| !etags.contains_key(*key));
        let additions = missing.map(|(key, member)| Ok((key.clone(), Operation::Add { version: member.object.version.clone() })));
        let changes = compared.buffer_unordered(self.limits.concurrency.get()).try_filter_map(async |change| Ok(change));
        let operations = changes.chain(stream::iter(additions)).try_collect().await?;
        let conditions = RestoreConditions::new(self.provider, self.capabilities, BucketChanges::count(&operations));
        let is_blocked = conditions.enforced().contains(&Some(Enforcement::Unsupported));
        let plan = BucketRestore { bucket: bucket.to_owned(), archive: index.fingerprint, conditions, operations };
        if is_blocked { Err(BucketError::Unsupported(Box::new(plan))) } else { Ok((plan, index, etags)) }
    }

    // --- [CHANGES]

    pub async fn install_bucket(&self, archive: &Path, plan: &BucketRestore) -> Result<BucketArchive, BucketError> {
        let bucket = plan.bucket.as_str();
        let (remaining, index, mut expected) = self.review(bucket, archive).await?;
        plan.covers(&remaining)?;
        let writes = index.members.iter().filter_map(|(key, member)| {
            let reviewed = match remaining.operations.get(key)? {
                Operation::Add { .. } => None,
                Operation::Replace { current, .. } | Operation::Remove(current) => Some(current),
            };
            Some(self.object(bucket, key).restore(archive, member, reviewed))
        });
        expected.extend(write_objects(writes, self.limits.concurrency).await?);
        let removals = remaining.operations.iter().filter_map(|(key, operation)| if let Operation::Remove(reviewed) = operation { Some(self.object(bucket, key).remove(reviewed)) } else { None });
        write_objects(removals, self.limits.concurrency).await?;
        expected.retain(|key, _| index.members.contains_key(key));
        (self.visible_etags(bucket).await? == expected).ok_or_else(|| BucketError::Concurrent(bucket.to_owned()))?;
        Ok(index.contents())
    }
}

impl Object<'_> {
    async fn restore(self, archive: &Path, member: &Member, reviewed: Option<&Revision>) -> Result<(String, String), BucketError> {
        let Member { object: ArchivedObject { properties, bytes, checksum, .. }, offset } = member;
        let replaced_tags = match reviewed {
            None => None,
            Some(reviewed) => self.observe().await?.filter(|current| current.revision == *reviewed).ok_or_else(|| self.changed())?.properties.tags,
        };
        let upload = Upload {
            section: Some(*offset..offset.saturating_add(*bytes)),
            properties: Properties { tags: properties.tags.clone().or(replaced_tags), ..properties.clone() },
            condition: reviewed.map_or(Condition::Absent, |revision| Condition::Matches(revision.etag.clone())),
            checksum: self.storage.capabilities.checksums.then(|| checksum.clone()),
            lock: None,
        };
        let failure = match self.upload(archive, upload).await {
            Err(error) if error.is_rejected() => return Err(self.rejected(error)),
            Err(error) => Some(error.into()),
            Ok(Uploaded::PreconditionFailed) => Some(self.changed()),
            Ok(Uploaded::Stored { .. }) => None,
        };
        let restored = async {
            let current = self.observe().await?.ok_or_else(|| self.changed())?;
            let is_restored = member.is_stored(self, &current).await?;
            is_restored.then(|| (self.key.to_owned(), current.revision.etag)).ok_or_else(|| self.changed())
        };
        restored.await.map_err(|error| failure.unwrap_or(error))
    }

    async fn remove(self, reviewed: &Revision) -> Result<(), BucketError> {
        let Some(Observed { revision, .. }) = self.observe().await? else { return Ok(()) };
        (revision == *reviewed).ok_or_else(|| self.changed())?;
        let condition = self.storage.capabilities.conditional_deletes.is_requested().then_some(revision.etag);
        self.delete_with(|request| request.set_if_match(condition)).await.map_err(|error| self.rejected(error))
    }
}
