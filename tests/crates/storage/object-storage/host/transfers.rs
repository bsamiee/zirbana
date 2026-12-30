use std::io::{self, Write};

use aws_smithy_checksums::ChecksumAlgorithm;
use rstest::rstest;
use tempfile::NamedTempFile;
use zirbana_accounts::ProviderError;
use zirbana_docker_tests::Service;
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::servers::Engine;
use zirbana_object_storage::transfers::{Condition, Upload, Uploaded};

use super::{Failure, MULTIPART, bucket_on};

// --- [FIXTURES] ------------------------------------------------------------------------

const KEY: &str = "row";

fn checksum(contents: &[u8]) -> Result<String, Failure> {
    let mut checksum = ChecksumAlgorithm::Crc64Nvme.into_impl();
    checksum.update(contents);
    Ok(checksum.header_value().to_str()?.to_owned())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, Service::seaweedfs)]
#[case::rustfs(Engine::Rustfs, Service::rustfs)]
#[tokio::test]
async fn a_store_refuses_an_upload_that_differs_from_its_checksum(
    #[case] engine: Engine,
    #[case] start: fn(&str, &str) -> io::Result<Service>,
    #[values(3, MULTIPART)] size: usize,
) -> Result<(), Failure> {
    let (server, bucket) = bucket_on(engine, start).await?;
    let (storage, contents, mut file) = (server.storage(), vec![7; size], NamedTempFile::new()?);
    file.write_all(&contents)?;
    let upload = async |expected: &[u8]| {
        let upload = Upload { condition: Condition::Absent, checksum: Some(checksum(expected)?), ..Upload::default() };
        Ok::<_, Failure>(storage.upload(&bucket, KEY, file.path(), upload).await)
    };
    let refused = upload(b"other contents").await?;
    assert!(refused.as_ref().is_err_and(ProviderError::is_rejected), "{size} bytes that differ from their checksum: {refused:?}");
    let open = storage.s3().list_multipart_uploads().bucket(&bucket).send().await?;
    assert_eq!(open.uploads().len(), 0, "a refused upload leaves no parts: {open:?}");
    assert_eq!(upload(&contents).await??, Uploaded::Stored { version: None }, "the key is still free for {size} bytes as expected");

    let compatible = ObjectStorage::from(storage.s3().clone());
    let stored = compatible.upload(&bucket, "digested", file.path(), Upload::default()).await?;
    let returned = storage.s3().get_object().bucket(&bucket).key("digested").send().await?.body.collect().await?.into_bytes();
    assert_eq!((stored, returned.len()), (Uploaded::Stored { version: None }, size), "each request carries the MD5 digest the server compares");
    Ok(())
}
