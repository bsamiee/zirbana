use core::fmt;

use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use strum::VariantArray;
use zirbana_accounts::Provider;

use crate::{BucketChanges, Capability, ObjectStorage};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, strum::Display)]
#[serde(rename_all = "camelCase")]
pub enum BucketStore {
    #[strum(to_string = "Amazon S3")]
    Aws,
    #[strum(to_string = "Backblaze B2")]
    Backblaze,
    #[strum(to_string = "Cloudflare R2")]
    Cloudflare,
    #[strum(to_string = "DigitalOcean Spaces")]
    Digitalocean,
    #[strum(to_string = "RustFS")]
    Rustfs,
    #[strum(to_string = "SeaweedFS")]
    Seaweedfs,
    #[strum(to_string = "S3-compatible storage")]
    S3Compatible,
}

impl BucketStore {
    pub(crate) const fn for_provider(provider: Provider) -> Self {
        match provider {
            Provider::Aws => Self::Aws,
            Provider::Backblaze => Self::Backblaze,
            Provider::Cloudflare => Self::Cloudflare,
            Provider::Digitalocean => Self::Digitalocean,
            _ => Self::S3Compatible,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, strum::Display)]
#[serde(rename_all = "camelCase")]
pub enum Enforcement {
    #[strum(to_string = "supported by the selected store")]
    Supported,
    #[strum(to_string = "requested, server enforcement unconfirmed")]
    Requested,
    #[strum(to_string = "unsupported, restore blocked")]
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, strum::Display)]
#[serde(tag = "header", deny_unknown_fields)]
pub enum RestoreCondition {
    #[serde(rename = "ifNoneMatchAny")]
    #[strum(to_string = "If-None-Match: * for an absent key ({enforcement})")]
    AbsentKey { enforcement: Enforcement },
    #[serde(rename = "ifMatchEtag")]
    #[strum(to_string = "If-Match on the reviewed ETag of the visible object ({enforcement})")]
    ReviewedEtag { enforcement: Enforcement },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadConditions {
    pub put_object: RestoreCondition,
    pub complete_multipart_upload: RestoreCondition,
}

impl fmt::Display for UploadConditions {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.put_object, self.complete_multipart_upload) {
            (put, complete) if put == complete => write!(out, "PutObject or CompleteMultipartUpload with {put}"),
            (put, complete) => write!(out, "PutObject with {put} or CompleteMultipartUpload with {complete}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, strum::Display, strum::VariantArray)]
#[serde(rename_all = "camelCase")]
pub enum ObjectProperty {
    #[strum(to_string = "Content-Type")]
    ContentType,
    #[strum(to_string = "Content-Encoding")]
    ContentEncoding,
    #[strum(to_string = "Content-Disposition")]
    ContentDisposition,
    #[strum(to_string = "Content-Language")]
    ContentLanguage,
    #[strum(to_string = "Cache-Control")]
    CacheControl,
    Expires,
    #[strum(to_string = "website redirects")]
    WebsiteRedirect,
    #[strum(to_string = "user metadata")]
    UserMetadata,
    #[strum(to_string = "object tags")]
    Tags,
    #[strum(to_string = "version ID")]
    VersionId,
    #[strum(to_string = "modification time")]
    LastModified,
    #[strum(to_string = "retention")]
    Retention,
    #[strum(to_string = "legal holds")]
    LegalHold,
    #[strum(to_string = "event holds")]
    EventHold,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RestoreConditions {
    pub store: BucketStore,
    pub add: Option<UploadConditions>,
    pub replace: Option<UploadConditions>,
    #[serde(rename = "deleteObject")]
    pub remove: Option<RestoreCondition>,
    pub etag_omissions: Vec<ObjectProperty>,
}

impl RestoreConditions {
    pub(crate) fn covers(&self, remaining: &Self) -> bool {
        !self.blocked()
            && (remaining.add.is_none() || remaining.add == self.add)
            && (remaining.replace.is_none() || remaining.replace == self.replace)
            && (remaining.remove.is_none() || remaining.remove == self.remove)
            && (remaining.etag_omissions.is_empty() || remaining.etag_omissions == self.etag_omissions)
    }

    pub(crate) fn blocked(&self) -> bool {
        [self.add, self.replace].into_iter().flatten().flat_map(|upload| [upload.put_object, upload.complete_multipart_upload]).chain(self.remove).any(|condition| match condition {
            RestoreCondition::AbsentKey { enforcement } | RestoreCondition::ReviewedEtag { enforcement } => enforcement == Enforcement::Unsupported,
        })
    }
}

impl fmt::Display for RestoreConditions {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "Target {}", self.store)?;
        [("Add", self.add), ("Replace", self.replace)]
            .into_iter()
            .filter_map(|(action, upload)| upload.map(|conditions| (action, conditions)))
            .try_for_each(|(action, conditions)| write!(out, "\n  {action} via {conditions}"))?;
        self.remove.map_or(Ok(()), |condition| write!(out, "\n  Remove via DeleteObject with {condition}"))?;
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub(crate) fn restore_conditions(&self, changes: BucketChanges) -> RestoreConditions {
        let enforcement = |capability| match self.store {
            _ if !self.supports(capability) => Enforcement::Unsupported,
            BucketStore::Aws | BucketStore::Cloudflare | BucketStore::Rustfs | BucketStore::Seaweedfs => Enforcement::Supported,
            _ => Enforcement::Requested,
        };
        let upload = |condition| UploadConditions { put_object: condition, complete_multipart_upload: condition };
        let write = enforcement(Capability::ConditionalWrite);
        let etag_omissions = ObjectProperty::VARIANTS
            .iter()
            .copied()
            .filter(|property| match property {
                _ if changes.replaced == 0 && changes.removed == 0 => false,
                ObjectProperty::WebsiteRedirect => self.store != BucketStore::Cloudflare,
                ObjectProperty::Tags => !matches!(self.store, BucketStore::Backblaze | BucketStore::Cloudflare),
                ObjectProperty::VersionId => self.supports(Capability::Versions),
                ObjectProperty::Retention | ObjectProperty::LegalHold => self.supports(Capability::ObjectLock),
                ObjectProperty::EventHold => matches!(self.store, BucketStore::Aws | BucketStore::S3Compatible),
                ObjectProperty::ContentType
                | ObjectProperty::ContentEncoding
                | ObjectProperty::ContentDisposition
                | ObjectProperty::ContentLanguage
                | ObjectProperty::CacheControl
                | ObjectProperty::Expires
                | ObjectProperty::LastModified
                | ObjectProperty::UserMetadata => true,
            })
            .collect();
        RestoreConditions {
            store: self.store,
            add: (changes.added > 0).then(|| upload(RestoreCondition::AbsentKey { enforcement: write })),
            replace: (changes.replaced > 0).then(|| upload(RestoreCondition::ReviewedEtag { enforcement: write })),
            remove: (changes.removed > 0).then(|| RestoreCondition::ReviewedEtag { enforcement: enforcement(Capability::ConditionalDelete) }),
            etag_omissions,
        }
    }
}
