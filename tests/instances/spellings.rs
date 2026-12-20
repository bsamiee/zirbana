use std::collections::BTreeMap;

use rstest::rstest;
use zirbana_document::error::{By, Field, Refusal, Subject};
use zirbana_document::host::Os;
use zirbana_document::identity::Owner;
use zirbana_plan::resources::resolved;

use super::{Failure, app};
use crate::document::{assert_refusals, checked, decode};

// --- [IDENTITIES] ----------------------------------------------------------------------

#[test]
fn each_share_keeps_its_native_name_and_its_independent_instance() -> Result<(), Failure> {
    let document = decode(include_str!("../fixtures/definitions/spellings-full/document.json"))?;
    let resources = resolved(&document, Os::Linux).map_err(Failure::Declaration)?;
    let shares = resources
        .instances
        .iter()
        .flat_map(|instance| instance.shares.iter().map(move |share| (share.owner.to_string(), (instance.name().as_ref(), share.spelling.as_str()))))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        shares,
        BTreeMap::from([
            ("photo-desk.mainDb".to_owned(), ("main-app-photo-desk-maindb", "photo-desk_maindb")),
            ("ingest2.db".to_owned(), ("main-app-ingest2-db", "ingest2_db")),
            ("photo-desk.Files".to_owned(), ("object-storage-app-photo-desk-files", "photo-desk-files")),
            ("ingest2.THUMBS".to_owned(), ("object-storage-app-ingest2-thumbs", "ingest2-thumbs")),
            ("photo-desk.sessionCache".to_owned(), ("cache-app-photo-desk-sessioncache", "photo-desk_sessioncache")),
            ("photo-desk.loginState".to_owned(), ("key-value-app-photo-desk-loginstate", "photo-desk_loginstate")),
            ("photo-desk.orderEvents".to_owned(), ("main-app-photo-desk-orderevents", "photo-desk_orderevents")),
        ])
    );
    Ok(())
}

#[rstest]
#[case::reserved_suffix_after_case_folding("S3Alias", true, "shop-s3alias")]
#[case::nearby_suffix("S3AliasData", false, "shop-s3aliasdata")]
#[case::missing_last_letter("S3Alia", false, "shop-s3alia")]
fn only_the_reserved_bucket_suffix_is_refused(#[case] key: &str, #[case] reserved: bool, #[case] spelling: &str) -> Result<(), Failure> {
    let source = app("shop", &format!(r#","needs":{{"{key}":{{"bucket":{{}}}}}}"#));
    let text = format!(r#"{{"schema":"<version>","backend":"studio","apps":[{source}]}}"#);
    let owner = Owner::App { app: "app:shop".parse()?, key: key.parse()? };
    match reserved {
        true => {
            let refused = Refusal::Unhonored { subject: Subject::Owner(owner).into(), field: Field::Name, by: By::Spelling, within: Subject::Local.into() };
            assert_refusals(&text, |text| checked(text).map(|result| result.and_then(|document| resolved(&document, Os::Linux))), &[refused], spelling);
        }
        false => {
            let resources = resolved(&decode(&text)?, Os::Linux).map_err(Failure::Declaration)?;
            let shares = resources.instances.iter().flat_map(|instance| &instance.shares).map(|share| (&share.owner, share.spelling.as_str())).collect::<Vec<_>>();
            assert_eq!(shares, [(&owner, spelling)]);
        }
    }
    Ok(())
}
