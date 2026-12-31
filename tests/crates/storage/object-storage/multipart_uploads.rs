use core::{assert_matches, num::NonZero, time::Duration};
use std::collections::BTreeSet;
use std::sync::{Arc, nonpoison::Mutex};

use http::{Method, StatusCode};
use itertools::Itertools;
use jiff::Timestamp;
use zirbana_accounts::ProviderError;
use zirbana_accounts_tests::reply;

use crate::{BUCKET, STORE, asked, storage};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Upload {
    key: &'static str,
    id: &'static str,
    begun: u64,
    received: u64,
}

fn at(second: u64) -> Timestamp { Timestamp::UNIX_EPOCH + Duration::from_secs(second) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_upload_is_aborted_once_it_is_selected_and_receives_nothing_more() -> Result<(), ProviderError> {
    let uploads = [
        Upload { key: "video", id: "idle", begun: 10, received: 20 },
        Upload { key: "video", id: "receiving", begun: 10, received: 50 },
        Upload { key: "video", id: "late", begun: 60, received: 60 },
        Upload { key: "audio", id: "another", begun: 10, received: 20 },
    ];
    let open = Arc::new(Mutex::new(uploads.iter().map(|upload| upload.id).collect::<BTreeSet<_>>()));
    let left = Arc::clone(&open);
    let storage = storage(STORE, move |request| {
        let selected = asked(request, "uploadId").and_then(|id| uploads.iter().find(|upload| upload.id == id));
        Some(match (request.method(), selected) {
            (&Method::DELETE, Some(upload)) => {
                open.lock().remove(upload.id);
                reply(StatusCode::NO_CONTENT, "")
            }
            (_, Some(upload)) => {
                let part = format!("<Part><PartNumber>1</PartNumber><LastModified>{}</LastModified></Part>", at(upload.received));
                reply(StatusCode::OK, format!("<ListPartsResult><IsTruncated>false</IsTruncated>{part}</ListPartsResult>"))
            }
            (_, None) => {
                let listed = uploads
                    .iter()
                    .format_with("", |Upload { key, id, begun, .. }, write| write(&format_args!("<Upload><Key>{key}</Key><UploadId>{id}</UploadId><Initiated>{}</Initiated></Upload>", at(*begun))));
                reply(StatusCode::OK, format!("<ListMultipartUploadsResult><IsTruncated>false</IsTruncated>{listed}</ListMultipartUploadsResult>"))
            }
        })
    });
    let failed = storage.abort_uploads(BUCKET, "", |key, received| key == "video" && received <= at(40), NonZero::<usize>::MIN).await?;
    assert_matches!(failed.as_slice(), []);
    assert_eq!(*left.lock(), BTreeSet::from(["another", "late", "receiving"]));
    Ok(())
}
