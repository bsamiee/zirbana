use core::{fmt, num::NonZero};
use std::{collections::BTreeMap, path::Path};

use aws_s3_transfer::io::InputStream;
use aws_sdk_s3::primitives::DateTime;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use strum::VariantArray;
use url::form_urlencoded::Serializer;
use zirbana_accounts::{Provider, ProviderError, Refusal};

use super::{BucketArchive, BucketError, Index, Member, Object, Properties, Revision, blocking};
use crate::buckets::{Capabilities, Enforcement};
use crate::objects::{ObjectProperty, write_objects};
use crate::s3::ObjectStorage;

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

impl Properties {
    fn matches(&self, observed: Self) -> bool {
        match (&self.tags, &observed.tags) {
            (None, _) => *self == Self { tags: None, ..observed },
            (Some(tags), None) if tags.is_empty() => *self == Self { tags: Some(BTreeMap::new()), ..observed },
            (Some(_), _) => *self == observed,
        }
    }
}

impl ObjectStorage {
    // --- [REVIEW]

    pub async fn plan_bucket_restore(&self, bucket: &str, archive: &Path, concurrency: NonZero<usize>) -> Result<BucketRestore, BucketError> {
        self.review(bucket, archive, concurrency).await.map(|review| review.plan)
    }

    async fn review(&self, bucket: &str, archive: &Path, concurrency: NonZero<usize>) -> Result<Review, BucketError> {
        let path = archive.to_owned();
        let (etags, index) = futures::join!(self.etags(bucket), blocking(move || Index::read(&path)));
        let (etags, index) = (etags?, index?);
        let has = |property: fn(&Properties) -> bool| index.members.values().any(|member| property(&member.object.properties));
        let is_tagged = has(|properties| properties.tags.as_ref().is_some_and(|tags| !tags.is_empty()));
        let is_redirected = has(|properties| properties.website_redirect_location.is_some());
        let unsupported = |reason| self.provider.refuse(bucket, Refusal::Unsupported(reason));
        let require_tags = |are_kept: bool| (are_kept || !is_tagged).ok_or_else(|| unsupported("it does not keep the object tags in the bucket archive"));
        require_tags(self.capabilities.keeps(ObjectProperty::Tags))?;
        (self.capabilities.keeps(ObjectProperty::WebsiteRedirect) || !is_redirected).ok_or_else(|| unsupported("it does not keep the website redirects in the bucket archive"))?;

        let compared = stream::iter(&etags).map(async |(key, etag)| {
            let (current, properties) = self.read_object(bucket, key, None).await?.filter(|(revision, _)| revision.etag == *etag).ok_or_else(|| BucketError::Changed(key.clone()))?;
            require_tags(properties.tags.is_some())?;
            let operation = match index.members.get(key) {
                None => Some(Operation::Remove(current)),
                Some(Member { object, .. }) if self.matches_object(bucket, object, &current, properties).await? => None,
                Some(Member { object, .. }) => Some(Operation::Replace { version: object.version.clone(), current }),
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

    async fn matches_object(&self, bucket: &str, object: &Object, revision: &Revision, observed: Properties) -> Result<bool, BucketError> {
        const READ: &str = "read the bucket object's contents";
        if !object.properties.matches(observed) {
            return Ok(false);
        }
        let request = self.s3.get_object().bucket(bucket).key(&object.key).if_match(&revision.etag).set_version_id(revision.version.clone());
        let answer = request.send().await.map_err(|source| self.object_read_error(&object.key, READ, source))?;
        self.is_revision(revision, answer.e_tag(), answer.version_id()).ok_or_else(|| BucketError::Changed(object.key.clone()))?;
        let parts = stream::try_unfold(answer.body, async |mut body| body.try_next().await.map(|part| part.map(|part| (part, body))));
        let hash = parts.try_fold(Sha256::new(), async |hash, part| Ok(hash.chain_update(part))).await.map_err(ProviderError::sdk(self.provider, READ))?;
        let digest: [u8; 32] = hash.finalize().into();
        Ok(digest == object.digest)
    }

    // --- [CHANGES]

    pub async fn restore_bucket(&self, bucket: &str, archive: &Path, plan: &BucketRestore, concurrency: NonZero<usize>) -> Result<BucketArchive, BucketError> {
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

    async fn restore_object(&self, bucket: &str, archive: &Path, Member { object, offset }: &Member, reviewed: Option<&Revision>) -> Result<(String, String), BucketError> {
        let Object { key, properties, .. } = object;
        let changed = || BucketError::Changed(key.clone());
        let replaced_tags = match reviewed {
            None => None,
            Some(reviewed) => self.read_object(bucket, key, None).await?.filter(|(revision, _)| revision == reviewed).ok_or_else(changed)?.1.tags,
        };
        let tags = properties.tags.as_ref().or(replaced_tags.as_ref()).filter(|tags| !tags.is_empty());
        let failed = self.failed("restore the bucket object");
        let upload = self
            .transfer_client()
            .await?
            .upload()
            .bucket(bucket)
            .key(key)
            .body(InputStream::read_from().path(archive).offset(*offset).length(properties.bytes).build().map_err(&failed)?)
            .set_if_match(reviewed.map(|revision| revision.etag.clone()))
            .set_if_none_match(reviewed.is_none().then(|| "*".to_owned()))
            .set_content_type(properties.content_type.clone())
            .set_content_encoding(properties.content_encoding.clone())
            .set_content_disposition(properties.content_disposition.clone())
            .set_content_language(properties.content_language.clone())
            .set_cache_control(properties.cache_control.clone())
            .set_website_redirect_location(properties.website_redirect_location.clone())
            .set_expires(properties.expires.map(DateTime::from_secs))
            .set_metadata(Some(properties.metadata.iter().map(|(name, value)| (name.clone(), value.clone())).collect()))
            .set_tagging(tags.map(|tags| Serializer::new(String::new()).extend_pairs(tags).finish()))
            .initiate()
            .map_err(&failed)?;
        let uploaded = upload.join().await.map_err(|source| BucketError::transfer(key, source, |error| failed(error).mutation()))?;
        let written = self.read_object(bucket, key, None).await?.filter(|(revision, _)| self.is_revision(revision, uploaded.e_tag(), uploaded.version_id()));
        let (revision, observed) = written.ok_or_else(changed)?;
        self.matches_object(bucket, object, &revision, observed).await?.then(|| (key.clone(), revision.etag)).ok_or_else(changed)
    }

    async fn remove_reviewed(&self, bucket: &str, key: &str, reviewed: &Revision) -> Result<(), BucketError> {
        match self.read_object(bucket, key, None).await? {
            None => Ok(()),
            Some((revision, _)) if revision == *reviewed => self.remove_object(bucket, key, None, Some(revision.etag), false).await.map_err(|error| BucketError::conflict(key, error)),
            Some(_) => Err(BucketError::Changed(key.to_owned())),
        }
    }
}
