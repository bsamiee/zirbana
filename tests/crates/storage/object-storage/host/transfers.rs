use std::io::Write;

use aws_smithy_checksums::ChecksumAlgorithm;
use rstest::rstest;
use tempfile::NamedTempFile;
use zirbana_accounts::ProviderError;
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::servers::Engine;
use zirbana_object_storage::transfers::{Condition, Upload, Uploaded};

use super::{Failure, MULTIPART, bucket_on};

// --- [FIXTURES] ------------------------------------------------------------------------

fn checksum(contents: &[u8]) -> Result<String, Failure> {
    let mut checksum = ChecksumAlgorithm::Crc64Nvme.into_impl();
    checksum.update(contents);
    Ok(checksum.header_value().to_str()?.to_owned())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_store_refuses_an_upload_that_differs_from_its_checksum(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    let (server, bucket) = bucket_on(engine).await?;
    let (storage, compatible) = (server.storage(), ObjectStorage::from(server.storage().s3().clone()));
    for size in [3, MULTIPART] {
        let (key, contents, mut file) = (size.to_string(), vec![7; size], NamedTempFile::new()?);
        file.write_all(&contents)?;
        let upload = async |expected: &[u8]| {
            let upload = Upload { condition: Condition::Absent, checksum: Some(checksum(expected)?), ..Upload::default() };
            Ok::<_, Failure>(storage.upload(&bucket, &key, file.path(), upload).await)
        };
        let refused = upload(b"other contents").await?;
        assert!(refused.as_ref().is_err_and(ProviderError::is_rejected), "{size} bytes that differ from their checksum: {refused:?}");
        let open = storage.s3().list_multipart_uploads().bucket(&bucket).send().await?;
        assert_eq!(open.uploads().len(), 0, "a refused upload leaves no parts: {open:?}");
        assert_eq!(upload(&contents).await??, Uploaded::Stored { version: None }, "the key is still free for {size} bytes as expected");

        let stored = compatible.upload(&bucket, "digested", file.path(), Upload::default()).await?;
        let returned = storage.s3().get_object().bucket(&bucket).key("digested").send().await?.body.collect().await?.into_bytes();
        assert_eq!((stored, returned.len()), (Uploaded::Stored { version: None }, size), "each request carries the MD5 digest the server compares");
    }
    Ok(())
}
