use core::num::NonZero;
use std::collections::HashMap;
use std::io;

use aws_s3_transfer::config::RuntimeConfig;
use aws_s3_transfer::io::InputStream;
use aws_s3_transfer::types::{ChecksumMode, ChecksumStrategy, ChecksumValidation, NotValidatedReason};
use aws_sdk_s3::Client;
use aws_sdk_s3::operation::head_object::HeadObjectOutput;
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{Delete, ObjectIdentifier};
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use tempfile::NamedTempFile;
use tokio::runtime::{Handle, RuntimeFlavor};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana_vendors::objects::{Capabilities, Store, Support};

use super::postgres::Metadata;
use super::{Archive, BackupError, Database};
use crate::DeploymentError;

const CONTENT: &str = "application/x-tar";
const SNAPSHOT: &str = "zirbana-postgresql-snapshot";

pub(super) struct Storage<'destination> {
    client: Client,
    transfer: OnceCell<aws_s3_transfer::Client>,
    bucket: &'destination str,
    backend: &'destination Name,
    environment: &'destination Name,
    capabilities: Capabilities,
}

impl<'destination> Storage<'destination> {
    pub(super) fn new(store: &Store, bucket: &'destination str, backend: &'destination Name, environment: &'destination Name) -> Self {
        Self { client: store.connect(), transfer: OnceCell::new(), bucket, backend, environment, capabilities: store.capabilities() }
    }

    fn prefix(&self, database: Option<&Database>) -> String {
        let root = format!("{}/{}/backups/", self.backend, self.environment);
        database.map_or_else(|| root.clone(), |database| format!("{root}{}/{}/", database.instance, hex::encode(&database.name)))
    }

    pub(super) fn key(&self, database: &Database, id: Uuid) -> String { format!("{}{id}", self.prefix(Some(database))) }

    pub(super) async fn list(&self, database: Option<&Database>) -> Result<Vec<Archive>, DeploymentError> {
        let prefix = self.prefix(database);
        let root = self.prefix(None);
        let mut results = self.client.list_objects_v2().bucket(self.bucket).prefix(&prefix).into_paginator().send();
        let mut entries = Vec::new();
        let mut previous = None;
        while let Some(page) = results.try_next().await.map_err(self.failed(&prefix, "list backup objects"))? {
            if page.is_truncated() == Some(true) {
                let next = page.next_continuation_token().filter(|token| !token.is_empty());
                (next.is_some() && next != previous.as_deref())
                    .then_some(())
                    .ok_or_else(|| self.failed(&prefix, "list backup objects")("truncated object listing returned no advancing continuation token"))?;
                previous = next.map(str::to_owned);
            }
            itertools::process_results(
                page.contents().iter().filter_map(|item| {
                    let (source, id) = identity(item.key()?.strip_prefix(&root)?)?;
                    Some(archive(&source, id, item.last_modified(), item.size()))
                }),
                |items| entries.extend(items),
            )?;
        }
        entries.sort_unstable_by(|left, right| (&left.database, left.id, right.stored).cmp(&(&right.database, right.id, left.stored)));
        entries.dedup_by(|left, right| left.database == right.database && left.id == right.id);
        entries.sort_unstable_by_key(|entry| core::cmp::Reverse((entry.stored, entry.id)));
        Ok(entries)
    }

    async fn observed(&self, key: &str) -> Result<Option<HeadObjectOutput>, BackupError> {
        match self.client.head_object().bucket(self.bucket).key(key).send().await {
            Ok(result) => Ok(Some(result)),
            Err(error) if error.as_service_error().is_some_and(aws_sdk_s3::operation::head_object::HeadObjectError::is_not_found) => Ok(None),
            Err(error) => Err(self.failed(key, "find the archive")(error)),
        }
    }

    pub(super) async fn head(&self, database: &Database, id: Uuid) -> Result<Option<Archive>, DeploymentError> {
        let result = self.observed(&self.key(database, id)).await?;
        result
            .map(|result| {
                snapshot(result.content_type(), result.metadata())?.ok_or_else(|| missing(database, id))?;
                archive(database, id, result.last_modified(), result.content_length())
            })
            .transpose()
    }

    pub(super) async fn put(&self, database: &Database, id: Uuid, metadata: &Metadata, file: &NamedTempFile) -> Result<Archive, DeploymentError> {
        metadata.portable()?;
        let key = self.key(database, id);
        let failed = self.failed(&key, "upload the archive");
        let size = file.as_file().metadata()?.len();
        let transfer = self.transfer(&key).await?;
        let write = transfer
            .upload()
            .bucket(self.bucket)
            .key(&key)
            .content_type(CONTENT)
            .metadata(SNAPSHOT, serde_json::to_string(metadata)?)
            .set_if_none_match(Some("*".to_owned()))
            .set_checksum_strategy((self.capabilities.additional_checksums == Support::Supported).then(ChecksumStrategy::default))
            .body(InputStream::read_from().path(file.path()).length(size).build().map_err(&failed)?)
            .initiate()
            .map_err(&failed)?
            .join()
            .await
            .map_err(failed);
        let observed = async {
            let result = self.observed(&key).await?.ok_or_else(|| missing(database, id))?;
            let saved = archive(database, id, result.last_modified(), result.content_length())?;
            (saved.bytes == size && snapshot(result.content_type(), result.metadata())?.as_ref() == Some(metadata)).then_some(saved).ok_or_else(|| missing(database, id).into())
        }
        .await;
        observed.map_err(|source| write.err().map_or(source, DeploymentError::from))
    }

    pub(super) async fn abort_unfinished(&self, database: &Database, id: Uuid) -> Result<(), DeploymentError> {
        let key = self.key(database, id);
        let mut cursor: (Option<String>, Option<String>) = (None, None);
        loop {
            let found = self
                .client
                .list_multipart_uploads()
                .bucket(self.bucket)
                .prefix(&key)
                .set_key_marker(cursor.0.clone())
                .set_upload_id_marker(cursor.1.clone())
                .send()
                .await
                .map_err(self.failed(&key, "find partial archive uploads"))?;
            for upload in found.uploads().iter().filter(|upload| upload.key() == Some(key.as_str())).filter_map(aws_sdk_s3::types::MultipartUpload::upload_id) {
                match self.client.abort_multipart_upload().bucket(self.bucket).key(&key).upload_id(upload).send().await {
                    Ok(_) => (),
                    Err(error) if error.as_service_error().is_some_and(aws_sdk_s3::operation::abort_multipart_upload::AbortMultipartUploadError::is_no_such_upload) => (),
                    Err(error) => return Err(self.failed(&key, "abort the unfinished archive upload")(error).into()),
                }
            }
            match found.is_truncated() {
                Some(true) => {
                    let next = (found.next_key_marker, found.next_upload_id_marker);
                    (next.0.as_deref().is_some_and(|marker| !marker.is_empty()) && next != cursor)
                        .then_some(())
                        .ok_or_else(|| self.failed(&key, "find partial archive uploads")("truncated multipart upload listing returned no advancing marker"))?;
                    cursor = next;
                }
                Some(false) | None => break Ok(()),
            }
        }
    }

    pub(super) async fn get(&self, database: &Database, id: Uuid, file: &NamedTempFile) -> Result<Metadata, DeploymentError> {
        let key = self.key(database, id);
        let failed = self.failed(&key, "download the archive");
        let download = self
            .transfer(&key)
            .await?
            .download()
            .bucket(self.bucket)
            .key(&key)
            .set_checksum_mode((self.capabilities.additional_checksums == Support::Supported).then_some(ChecksumMode::Enabled))
            .write_to_file(file.reopen()?)
            .map_err(&failed)?;
        let result = download.join().await.map_err(|error| if matches!(error.code(), Some("NotFound" | "NoSuchKey")) { missing(database, id) } else { failed(error) })?;
        if self.capabilities.additional_checksums == Support::Supported
            && let ChecksumValidation::NotValidated { reason: reason @ (NotValidatedReason::Disabled | NotValidatedReason::PartialCoverage), .. } = result.integrity_checks().checksum_validation()
        {
            return Err(self.failed(&key, "verify the archive checksum")(format!("download checksum validation failed with {reason:?}")).into());
        }
        let metadata = snapshot(result.object_meta.content_type(), result.object_meta.metadata())?.ok_or_else(|| missing(database, id))?;
        metadata.portable()?;
        Ok(metadata)
    }

    pub(super) async fn retain(&self, current: &Archive, keep: NonZero<usize>, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        let candidates = self.list(Some(&current.database)).await?.into_iter().filter(|archive| archive.id != current.id);
        let observed = stream::iter(candidates)
            .map(async |archive| {
                let key = self.key(&archive.database, archive.id);
                let Some(held) = self.observed(&key).await? else { return Ok::<_, DeploymentError>(None) };
                Ok(snapshot(held.content_type(), held.metadata())?.map(|_| (key, held.version_id)))
            })
            .buffered(bound.get())
            .try_collect::<Vec<_>>()
            .await?;
        let expired = observed.into_iter().flatten().skip(keep.get() - 1).collect::<Vec<_>>();
        let prefix = self.prefix(Some(&current.database));
        let failures = if self.capabilities.batch_delete == Support::Supported {
            stream::iter(expired.chunks(1_000))
                .map(async |chunk| self.remove(&prefix, chunk).await)
                .buffered(bound.get())
                .filter_map(async |result| result.err())
                .flat_map(|error| {
                    stream::iter(match error {
                        BackupError::Retention(errors) => errors,
                        single => vec![single],
                    })
                })
                .collect::<Vec<_>>()
                .await
        } else {
            stream::iter(expired)
                .map(async |(key, version)| self.client.delete_object().bucket(self.bucket).key(&key).set_version_id(version).send().await.map_err(self.failed(&key, "remove the expired archive")))
                .buffered(bound.get())
                .filter_map(async |result| result.err())
                .collect()
                .await
        };
        match failures.as_slice() {
            [] => Ok(()),
            _ => Err(BackupError::Retention(failures).into()),
        }
    }

    async fn remove(&self, prefix: &str, chunk: &[(String, Option<String>)]) -> Result<(), BackupError> {
        let objects = chunk
            .iter()
            .map(|(key, version)| ObjectIdentifier::builder().key(key).set_version_id(version.clone()).build().map_err(self.failed(key, "address the expired archive")))
            .collect::<Result<Vec<_>, _>>()?;
        let remove = self.failed(prefix, "remove expired archives");
        let delete = Delete::builder().set_objects(Some(objects)).quiet(true).build().map_err(self.failed(prefix, "prepare archive deletion"))?;
        let result = self.client.delete_objects().bucket(self.bucket).delete(delete).send().await.map_err(remove)?;
        match result.errors() {
            [] => Ok(()),
            errors => Err(BackupError::Retention(
                errors
                    .iter()
                    .map(|error| BackupError::Deletion {
                        bucket: self.bucket.to_owned(),
                        key: error.key().map(str::to_owned),
                        code: error.code().map(str::to_owned),
                        message: error.message().map(str::to_owned),
                    })
                    .collect(),
            )),
        }
    }

    async fn transfer(&self, key: &str) -> Result<&aws_s3_transfer::Client, BackupError> {
        self.transfer
            .get_or_try_init(async || {
                let runtime = match Handle::current().runtime_flavor() {
                    RuntimeFlavor::MultiThread => RuntimeConfig::multi_thread_tokio(),
                    _ => RuntimeConfig::default(),
                };
                let configuration =
                    aws_s3_transfer::Config::builder().s3_config(self.client.config().to_builder()).runtime_config(runtime).build().map_err(self.failed(key, "configure the transfer"))?;
                Ok(aws_s3_transfer::Client::new(configuration))
            })
            .await
    }

    fn failed<'scope, E>(&'scope self, key: &'scope str, operation: &'static str) -> impl Fn(E) -> BackupError + 'scope
    where E: Into<Box<dyn core::error::Error + Send + Sync>> {
        move |source| BackupError::Storage { bucket: self.bucket.to_owned(), key: key.to_owned(), operation, source: source.into() }
    }
}

fn snapshot(content: Option<&str>, metadata: Option<&HashMap<String, String>>) -> Result<Option<Metadata>, DeploymentError> {
    metadata.filter(|_| content == Some(CONTENT)).and_then(|fields| fields.get(SNAPSHOT)).map(|value| zirbana::wire::read(value.as_bytes()).map_err(DeploymentError::from)).transpose()
}

fn identity(key: &str) -> Option<(Database, Uuid)> {
    let (instance, rest) = key.split_once('/')?;
    let (name, id) = rest.split_once('/')?;
    let database = Database { instance: instance.parse().ok()?, name: String::from_utf8(hex::decode(name).ok()?).ok()? };
    let archive = id.parse::<Uuid>().ok()?;
    (archive.hyphenated().to_string() == id && hex::encode(&database.name) == name).then_some((database, archive))
}

fn archive(database: &Database, id: Uuid, date: Option<&DateTime>, bytes: Option<i64>) -> Result<Archive, DeploymentError> {
    let stored = date.map(|value| Timestamp::new(value.secs(), value.subsec_nanos().cast_signed())).transpose().map_err(io::Error::other)?;
    stored.zip(bytes.and_then(|bytes| u64::try_from(bytes).ok())).map(|(stored, bytes)| Archive { database: database.clone(), id, stored, bytes }).ok_or_else(|| missing(database, id).into())
}

fn missing(database: &Database, id: Uuid) -> BackupError { BackupError::Missing { database: database.clone(), id } }
