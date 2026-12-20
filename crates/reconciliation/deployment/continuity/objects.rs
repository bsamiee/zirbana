use core::num::NonZero;
use std::collections::HashMap;
use std::io;

use aws_s3_transfer::io::InputStream;
use aws_s3_transfer::types::{ChecksumMode, ChecksumStrategy};
use aws_sdk_s3::Client;
use aws_sdk_s3::operation::head_object::HeadObjectOutput;
use aws_sdk_s3::primitives::DateTime;
use jiff::Timestamp;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana_document::names::Name;

use super::postgres::Metadata;
use super::{Archive, BackupError, Database};
use crate::error::DeploymentError;

const CONTENT: &str = "application/x-tar";
const SNAPSHOT: &str = "zirbana-postgresql-snapshot";

pub(super) struct Storage<'destination> {
    pub(super) client: Client,
    pub(super) bucket: &'destination str,
    pub(super) backend: &'destination Name,
    pub(super) environment: &'destination Name,
    pub(super) conditional: bool,
}

impl Storage<'_> {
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
        while let Some(page) = results.try_next().await.map_err(self.failed(&prefix, "list backup objects"))? {
            entries.extend(page.contents().iter().filter_map(|item| {
                let (database, id) = identity(item.key()?.strip_prefix(&root)?)?;
                Some(archive(&database, id, item.last_modified(), item.size()))
            }).collect::<Result<Vec<_>, _>>()?);
        }
        entries.sort_unstable_by(|a, b| (b.stored, b.id).cmp(&(a.stored, a.id)));
        Ok(entries)
    }

    async fn observed(&self, key: &str) -> Result<Option<HeadObjectOutput>, BackupError> {
        match self.client.head_object().bucket(self.bucket).key(key).send().await {
            Ok(result) => Ok(Some(result)),
            Err(error) if error.as_service_error().is_some_and(|answer| answer.is_not_found()) => Ok(None),
            Err(error) => Err(self.failed(key, "find the archive")(error)),
        }
    }

    pub(super) async fn head(&self, database: &Database, id: Uuid) -> Result<Option<Archive>, DeploymentError> {
        let result = self.observed(&self.key(database, id)).await?;
        result
            .map(|result| {
                snapshot(result.content_type(), result.metadata()).ok_or_else(|| missing(database, id))?;
                archive(database, id, result.last_modified(), result.content_length())
            })
            .transpose()
    }

    pub(super) async fn put(&self, database: &Database, id: Uuid, metadata: &Metadata, file: &NamedTempFile) -> Result<Archive, DeploymentError> {
        metadata.portable()?;
        let key = self.key(database, id);
        let failed = self.failed(&key, "upload the archive");
        let size = file.as_file().metadata()?.len();
        let transfer = self.transfer(&key)?;
        let write = transfer
            .upload()
            .bucket(self.bucket)
            .key(&key)
            .content_type(CONTENT)
            .metadata(SNAPSHOT, serde_json::to_string(metadata)?)
            .set_if_none_match(self.conditional.then(|| "*".to_owned()))
            .set_checksum_strategy(self.conditional.then(ChecksumStrategy::default))
            .body(InputStream::from_path(file.path()).map_err(&failed)?)
            .initiate()
            .map_err(&failed)?
            .join()
            .await
            .map_err(failed);
        let observed = async {
            let result = self.observed(&key).await?.ok_or_else(|| missing(database, id))?;
            let saved = archive(database, id, result.last_modified(), result.content_length())?;
            (saved.bytes == size && snapshot(result.content_type(), result.metadata()).as_ref() == Some(metadata)).then_some(saved).ok_or_else(|| missing(database, id).into())
        }
        .await;
        observed.or_else(|source| Err(write.err().map_or(source, DeploymentError::from)))
    }

    pub(super) async fn abort_unfinished(&self, database: &Database, id: Uuid) -> Result<(), DeploymentError> {
        let key = self.key(database, id);
        let mut cursor = (None, None);
        loop {
            let found = self
                .client
                .list_multipart_uploads()
                .bucket(self.bucket)
                .prefix(&key)
                .set_key_marker(cursor.0)
                .set_upload_id_marker(cursor.1)
                .send()
                .await
                .map_err(self.failed(&key, "find partial archive uploads"))?;
            for upload in found.uploads().iter().filter(|upload| upload.key() == Some(key.as_str())).filter_map(aws_sdk_s3::types::MultipartUpload::upload_id) {
                self.client.abort_multipart_upload().bucket(self.bucket).key(&key).upload_id(upload).send().await.map_err(self.failed(&key, "abort the unfinished archive upload"))?;
            }
            match found.is_truncated() {
                Some(true) => cursor = (found.next_key_marker, found.next_upload_id_marker),
                Some(false) | None => break Ok(()),
            }
        }
    }

    pub(super) async fn get(&self, database: &Database, id: Uuid, file: &NamedTempFile) -> Result<Metadata, DeploymentError> {
        let key = self.key(database, id);
        let failed = self.failed(&key, "download the archive");
        let download =
            self.transfer(&key)?.download().bucket(self.bucket).key(&key).set_checksum_mode(self.conditional.then_some(ChecksumMode::Enabled)).write_to_file(file.reopen()?).map_err(&failed)?;
        let result = download.join().await.map_err(|error| match error.is_not_found() {
            true => missing(database, id),
            false => failed(error),
        })?;
        let metadata = snapshot(result.object_meta.content_type(), result.object_meta.metadata()).ok_or_else(|| missing(database, id))?;
        metadata.portable()?;
        Ok(metadata)
    }

    pub(super) async fn retain(&self, current: &Archive, keep: NonZero<usize>) -> Result<(), DeploymentError> {
        let mut remaining = keep.get() - 1;
        for archive in self.list(Some(&current.database)).await?.into_iter().filter(|archive| archive.id != current.id) {
            let key = self.key(&archive.database, archive.id);
            match self.observed(&key).await? {
                Some(result) if snapshot(result.content_type(), result.metadata()).is_some() => match remaining.checked_sub(1) {
                    Some(count) => remaining = count,
                    None => {
                        self.client.delete_object().bucket(self.bucket).key(&key).set_version_id(result.version_id).send().await.map_err(self.failed(&key, "remove the expired archive"))?;
                    }
                },
                _ => (),
            }
        }
        Ok(())
    }

    fn transfer(&self, key: &str) -> Result<aws_s3_transfer::Client, BackupError> {
        let configuration = aws_s3_transfer::Config::builder().s3_config(self.client.config().to_builder()).build().map_err(self.failed(key, "configure the transfer"))?;
        Ok(aws_s3_transfer::Client::new(configuration))
    }

    fn failed<'scope, E>(&'scope self, key: &'scope str, operation: &'static str) -> impl Fn(E) -> BackupError + 'scope
    where E: Into<Box<dyn core::error::Error + Send + Sync>> {
        move |source| BackupError::Storage { bucket: self.bucket.to_owned(), key: key.to_owned(), operation, source: source.into() }
    }
}

fn snapshot(content: Option<&str>, metadata: Option<&HashMap<String, String>>) -> Option<Metadata> {
    (content == Some(CONTENT)).then_some(())?;
    serde_json::from_str(metadata?.get(SNAPSHOT)?).ok()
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
    Ok(stored.zip(bytes.and_then(|bytes| u64::try_from(bytes).ok())).map(|(stored, bytes)| Archive { database: database.clone(), id, stored, bytes }).ok_or_else(|| missing(database, id))?)
}

fn missing(database: &Database, id: Uuid) -> BackupError { BackupError::Missing { database: database.clone(), id } }
