use core::num::NonZero;
use std::collections::BTreeSet;

use http::StatusCode;
use itertools::Itertools;
use proptest::prelude::{Strategy, any};
use proptest::sample::{select, subsequence};
use proptest::{option, prop_assert, prop_assert_eq, property_test, test_runner::TestCaseError};
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Lookup, Observation, ProviderError, Refusal, Resource, Scope, Supplier, SyncStatus, cloudflare::Client, http::parse};
use zirbana_accounts_tests::{Outcome, online};
use zirbana_faults::block_on;
use zirbana_object_storage::buckets::{Bucket, BucketSpec, Versions, backblaze, cloudflare};

use crate::documents::{BUCKET, BucketStore, KEY, NATIVE};

// --- [VALUES] --------------------------------------------------------------------------

const SHOP: &str = "https://shop.example";
const PARTNER: &str = "https://partner.example";
const LONGEST: u16 = 36_500;

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DOCUMENTS]

fn statement(sid: &str, effect: &str, principal: &Value, prefix: &str) -> Value {
    json!({ "Sid": sid, "Effect": effect, "Principal": principal, "Action": "s3:GetObject", "Resource": format!("arn:aws:s3:::files/{prefix}*") })
}

fn policy(statements: &[Value]) -> String { json!({ "Version": "2012-10-17", "Statement": statements }).to_string() }

fn private() -> Value { statement("Analytics", "Allow", &json!({ "AWS": "arn:aws:iam::111122223333:role/analytics" }), "a/") }

fn access_block(is_closed: bool) -> String {
    let flags = [("BlockPublicAcls", true), ("BlockPublicPolicy", is_closed), ("RestrictPublicBuckets", is_closed)];
    format!("<PublicAccessBlockConfiguration>{}</PublicAccessBlockConfiguration>", flags.map(|(flag, is_set)| format!("<{flag}>{is_set}</{flag}>")).concat())
}

fn versioning(status: &str) -> String { format!("<VersioningConfiguration><Status>{status}</Status></VersioningConfiguration>") }

fn lifecycle(rules: &[(&str, &str, u16)]) -> String {
    let rules =
        rules.iter().map(|(id, prefix, days)| format!("<Rule><ID>{id}</ID><Filter><Prefix>{prefix}</Prefix></Filter><Status>Enabled</Status><Expiration><Days>{days}</Days></Expiration></Rule>"));
    format!("<LifecycleConfiguration>{}</LifecycleConfiguration>", rules.collect::<String>())
}

fn cors(rules: &[(&str, &str)]) -> String {
    let rules = rules.iter().map(|(id, origin)| format!("<CORSRule><ID>{id}</ID><AllowedMethod>GET</AllowedMethod><AllowedOrigin>{origin}</AllowedOrigin></CORSRule>"));
    format!("<CORSConfiguration>{}</CORSConfiguration>", rules.collect::<String>())
}

fn object_lock(retention: &str) -> String {
    let rule = if retention.is_empty() { String::new() } else { format!("<Rule><DefaultRetention>{retention}</DefaultRetention></Rule>") };
    format!("<ObjectLockConfiguration><ObjectLockEnabled>Enabled</ObjectLockEnabled>{rule}</ObjectLockConfiguration>")
}

fn tags(tags: &[(&str, &str)]) -> String {
    let tags = tags.iter().format_with("", |(key, value), write| write(&format_args!("<Tag><Key>{key}</Key><Value>{value}</Value></Tag>")));
    format!("<Tagging><TagSet>{tags}</TagSet></Tagging>")
}

// --- [BUCKETS]

fn drawn_documents() -> impl Strategy<Value = Vec<(&'static str, String)>> {
    let former = statement("PublicRead", "Allow", &json!("*"), "old/");
    let policies = option::of(subsequence(vec![private(), former], 1..=2).prop_map(|statements| ("policy", policy(&statements))));
    let blocks = option::of(any::<bool>().prop_map(|is_closed| ("publicAccessBlock", access_block(is_closed))));
    let lifecycles = option::of(subsequence(vec![("archive", "archive/", 90), ("expiration", "", 30)], 1..=2).prop_map(|rules| ("lifecycle", lifecycle(&rules))));
    let pages = option::of(subsequence(vec![("partner", PARTNER), ("browser-access", SHOP)], 1..=2).prop_map(|rules| ("cors", cors(&rules))));
    let ours = "<Mode>GOVERNANCE</Mode><Days>30</Days>";
    let [team, lock, holds] = [("team", "media"), ("object-lock-default-days", "30"), ("object-lock-retained-days", "30")];
    let history = select(vec![
        vec![],
        vec![("versioning", versioning("Suspended"))],
        vec![("versioning", versioning("Enabled")), ("tagging", tags(&[("team", "media")]))],
        vec![("versioning", versioning("Enabled")), ("object-lock", object_lock(ours)), ("tagging", tags(&[team, lock, holds]))],
        vec![("versioning", versioning("Enabled")), ("object-lock", object_lock(ours)), ("tagging", tags(&[team, lock]))],
        vec![("versioning", versioning("Enabled")), ("object-lock", object_lock("<Mode>COMPLIANCE</Mode><Years>1</Years>"))],
        vec![("versioning", versioning("Enabled")), ("object-lock", object_lock("<DefaultEventHold><Days>30</Days></DefaultEventHold>"))],
        vec![("versioning", versioning("Enabled")), ("object-lock", object_lock(""))],
    ]);
    (policies, blocks, lifecycles, pages, history).prop_map(|(policy, block, lifecycle, cors, history)| [policy, block, lifecycle, cors].into_iter().flatten().chain(history).collect())
}

fn specs() -> impl Strategy<Value = BucketSpec> {
    let days = option::of(select(vec![1, 30, 366, LONGEST, u16::MAX]).prop_map(NonZero::new)).prop_map(Option::flatten);
    let origins = subsequence(vec![SHOP, "http://localhost:5173"], 0..=2).prop_map(|origins| origins.into_iter().map(str::to_owned).collect::<BTreeSet<_>>());
    let versions = select(vec![Versions::Unchanged, Versions::Enabled, Versions::Suspended, Versions::Locked]);
    (any::<bool>(), versions, days, origins).prop_map(|(public, versions, expiration_days, origins)| BucketSpec { public, versions, expiration_days, origins })
}

async fn observed(supplier: &dyn Supplier<Bucket>) -> Result<Observation<Bucket>, ProviderError> {
    supplier.read(Lookup::Id(BUCKET)).await?.ok_or_else(|| supplier.provider().refuse(BUCKET, Refusal::Absent))
}

fn native(changes: &Value) -> String {
    let mut native = json!({
        "bucketId": "b1", "bucketName": BUCKET, "bucketType": "allPrivate", "bucketInfo": { "team": "media" }, "revision": 1,
        "lifecycleRules": [{ "fileNamePrefix": "archive/", "daysFromUploadingToHiding": 90, "daysFromHidingToDeleting": null, "daysFromStartingToCancelingUnfinishedLargeFiles": null }],
        "corsRules": [], "defaultServerSideEncryption": { "value": { "algorithm": null } },
        "fileLockConfiguration": { "value": { "isFileLockEnabled": false, "defaultRetention": { "mode": null, "period": null } } }
    });
    native.as_object_mut().into_iter().for_each(|fields| fields.extend(changes.as_object().cloned().unwrap_or_default()));
    native.to_string()
}

async fn r2() -> Result<cloudflare::Buckets, ProviderError> { cloudflare::Buckets::at(Client::connect("token")?, "https://0a1b.r2.cloudflarestorage.com", KEY).await }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [S3]

#[property_test]
fn a_bucket_ends_as_declared_beside_what_others_put_there(
    #[strategy = drawn_documents()] documents: Vec<(&'static str, String)>,
    #[strategy = specs()] spec: BucketSpec,
    #[strategy = option::of(0..12_usize)] stop: Option<usize>,
) {
    let store = BucketStore::with_documents(documents);
    let (before, storage) = (store.documents(), store.storage());
    let find = async || storage.bucket(BUCKET).await.map_err(|error| TestCaseError::fail(format!("{error:?}")))?.ok_or_else(|| TestCaseError::fail("the bucket is gone"));
    let reconciled = async {
        let bucket = find().await?;
        let refusal = Bucket::compare(&bucket, &spec, storage.provider(), Supplier::<Bucket>::capabilities(&storage)).refusal;
        store.stop_after(stop);
        let interrupted = storage.apply(&bucket, &spec, Uuid::nil()).await;
        store.stop_after(None);
        if refusal.is_some() {
            prop_assert_eq!((interrupted.is_err(), store.documents()), (true, before.clone()), "{:?} is refused before anything is written", refusal);
            return Ok(());
        }
        storage.apply(&find().await?, &spec, Uuid::nil()).await.map_err(|error| TestCaseError::fail(format!("{error:?} after {interrupted:?}")))?;
        let done = find().await?;
        let left = Bucket::compare(&done, &spec, storage.provider(), Supplier::<Bucket>::capabilities(&storage));
        prop_assert_eq!(left.status(), SyncStatus::Synced, "{:?} is left to change", left.differences);

        let settings = done.observed.settings();
        prop_assert_eq!(settings.public, Some(spec.public));
        let acls = settings.public_access_block.map(|block| (block.acls.ignore_public_acls, block.acls.block_public_acls));
        prop_assert_eq!(acls, Some((true, before.contains_key("publicAccessBlock"))), "the policy alone decides who reads, and an upload with a public ACL is still taken");
        let days = spec.expiration_days.map(|days| NonZero::<u32>::from(days).get()).into_iter().collect::<BTreeSet<_>>();
        prop_assert_eq!(settings.expiration_days.as_ref(), Some(&days), "objects of the whole bucket expire as declared");
        let has_partner = before.get("cors").is_some_and(|rules| rules.contains(PARTNER));
        let origins = spec.origins.iter().map(String::as_str).chain(has_partner.then_some(PARTNER)).collect::<BTreeSet<_>>();
        prop_assert_eq!(settings.origins, Some(origins));
        for (document, foreign) in [("policy", "Analytics"), ("lifecycle", "<ID>archive</ID>"), ("tagging", "<Key>team</Key>")] {
            let had_it = before.get(document).is_some_and(|text| text.contains(foreign));
            prop_assert_eq!(store.document(document).contains(foreign), had_it, "`{}` of another owner in {}", foreign, document);
        }

        let lock = settings.object_lock.ok_or_else(|| TestCaseError::fail("the lock is readable"))?;
        let retention_days = lock.days.max(lock.years.map(|years| years * 365));
        let was_foreign = before.get("object-lock").is_some_and(|lock| lock.contains("COMPLIANCE") || lock.contains("DefaultEventHold"));
        let declared_days = spec.expiration_days.map_or(LONGEST, |days| days.get().min(LONGEST));
        prop_assert!(
            spec.versions != Versions::Locked || retention_days >= Some(i32::from(declared_days)) && settings.versioning == Some("Enabled"),
            "{:?} holds for less than {} days",
            lock,
            declared_days
        );
        prop_assert!(!was_foreign || retention_days >= Some(365) || lock.event_hold_days == Some(30), "{:?} shortens the lock of another owner", lock);
        Ok(())
    };
    block_on(async { Ok(reconciled.await) })??;
}

#[rstest]
#[case::another_public_statement([("policy", policy(&[statement("ForeignRead", "Allow", &json!({ "AWS": ["*"] }), "b/")]))], BucketSpec::default())]
#[case::a_denial_for_everybody([("policy", policy(&[statement("ForeignDenial", "Deny", &json!("*"), "c/")]))], BucketSpec { public: true, ..BucketSpec::default() })]
#[case::versions_a_lock_needs([("object-lock", object_lock(""))], BucketSpec { versions: Versions::Suspended, ..BucketSpec::default() })]
#[tokio::test]
async fn a_bucket_somebody_else_decides_about_is_refused(#[case] documents: [(&'static str, String); 1], #[case] spec: BucketSpec) -> Result<(), ProviderError> {
    let store = BucketStore::with_documents(documents);
    let (before, storage) = (store.documents(), store.storage());
    let bucket = storage.bucket(BUCKET).await?.ok_or_else(|| storage.provider().refuse(BUCKET, Refusal::Absent))?;
    let refused = storage.apply(&bucket, &spec, Uuid::nil()).await.err().and_then(|error| error.refusal());
    assert!(matches!(refused, Some(Refusal::State(_))), "{refused:?} for {spec:?}");
    assert_eq!(store.documents(), before, "nothing is written");
    Ok(())
}

#[rstest]
#[case::policy("policy", BucketSpec { public: true, ..BucketSpec::default() })]
#[case::expiry("lifecycle", BucketSpec { expiration_days: NonZero::new(30), ..BucketSpec::default() })]
#[case::origins("cors", BucketSpec { origins: [SHOP.to_owned()].into(), ..BucketSpec::default() })]
#[case::lock("object-lock", BucketSpec { versions: Versions::Locked, ..BucketSpec::default() })]
#[case::recorded_retention("tagging", BucketSpec { versions: Versions::Locked, ..BucketSpec::default() })]
#[case::versions("versioning", BucketSpec { versions: Versions::Enabled, ..BucketSpec::default() })]
#[tokio::test]
async fn a_setting_that_was_not_read_is_named_and_only_blocks_what_needs_it(
    #[case] document: &str,
    #[case] spec: BucketSpec,
    #[values((StatusCode::FORBIDDEN, "AccessDenied"), (StatusCode::NOT_IMPLEMENTED, "NotImplemented"))] (status, code): (StatusCode, &'static str),
) -> Result<(), ProviderError> {
    let store = BucketStore::with_documents([("versioning", versioning("Enabled"))]);
    store.refuse(document, status, code);
    let (before, storage) = (store.documents(), store.storage());
    let bucket = storage.bucket(BUCKET).await?.ok_or_else(|| storage.provider().refuse(BUCKET, Refusal::Absent))?;
    let is_lacking = status == StatusCode::NOT_IMPLEMENTED;
    assert_eq!(bucket.observed.settings().unresolved.is_empty(), is_lacking, "a setting the store does not have is no failed read");
    let refused = storage.apply(&bucket, &spec, Uuid::nil()).await.err().and_then(|error| error.refusal());
    let is_expected = if is_lacking { matches!(refused, Some(Refusal::Unsupported(_))) } else { matches!(refused, Some(Refusal::State(_))) };
    assert!(is_expected, "{refused:?} without {document}, answered with {status}");
    assert_eq!(store.documents(), before, "an unread setting is not overwritten");
    Ok(())
}

#[tokio::test]
async fn a_private_bucket_whose_access_block_was_not_read_is_refused() -> Result<(), ProviderError> {
    let store = BucketStore::with_documents([("versioning", versioning("Enabled"))]);
    store.refuse("publicAccessBlock", StatusCode::FORBIDDEN, "AccessDenied");
    let (before, storage) = (store.documents(), store.storage());
    let bucket = storage.bucket(BUCKET).await?.ok_or_else(|| storage.provider().refuse(BUCKET, Refusal::Absent))?;
    let refused = storage.apply(&bucket, &BucketSpec::default(), Uuid::nil()).await.err().and_then(|error| error.refusal());
    assert!(matches!(refused, Some(Refusal::State(_))), "{refused:?}, while a public ACL may still open it");
    assert_eq!(store.documents(), before, "nothing is written");
    Ok(())
}

// --- [R2]

#[test]
fn an_r2_bucket_is_locked_opened_and_released_beside_the_rules_of_others() -> Outcome {
    let logs = json!({ "id": "logs", "enabled": true, "prefix": "logs/", "condition": { "type": "Indefinite" }, "note": "audit" });
    let store = BucketStore::with_documents([("lock", json!({ "rules": [logs] }).to_string())]);
    online(store.clone(), async |_| {
        let buckets = r2().await?;
        assert_eq!(buckets.account().await?.as_deref(), Some("0a1b"));
        let spec = BucketSpec { public: true, versions: Versions::Locked, expiration_days: NonZero::new(30), ..BucketSpec::default() };
        buckets.apply(&observed(&buckets).await?, &spec, Uuid::nil()).await?;
        let bucket = observed(&buckets).await?;
        assert_eq!(Bucket::compare(&bucket, &spec, buckets.provider(), Supplier::<Bucket>::capabilities(&buckets)).status(), SyncStatus::Synced);
        let settings = bucket.observed.settings();
        assert_eq!((settings.public, settings.object_lock.and_then(|lock| lock.days)), (Some(true), Some(30)));
        buckets.apply(&bucket, &BucketSpec::default(), Uuid::nil()).await?;
        assert_eq!(parse::<Value>(store.document("lock").as_bytes())?, json!({ "rules": [logs] }), "the rule of another owner outlasts ours with every field");
        Ok(())
    })
}

#[rstest]
#[case::lock_rule_with_our_name(
    "lock",
    json!({ "rules": [{ "id": "retention", "enabled": true, "prefix": "tax/", "condition": { "type": "Age", "maxAgeSeconds": 86_400 } }] }),
    BucketSpec { versions: Versions::Locked, ..BucketSpec::default() }
)]
#[case::custom_domain("domains/custom", json!({ "domains": [{ "domain": "media.example.com", "enabled": true }] }), BucketSpec::default())]
fn an_r2_bucket_somebody_else_decides_about_is_refused(#[case] document: &'static str, #[case] contents: Value, #[case] spec: BucketSpec) -> Outcome {
    let store = BucketStore::with_documents([(document, contents.to_string())]);
    online(store.clone(), async |_| {
        let (before, buckets) = (store.documents(), r2().await?);
        let refused = buckets.apply(&observed(&buckets).await?, &spec, Uuid::nil()).await.err().and_then(|error| error.refusal());
        assert!(matches!(refused, Some(Refusal::State(_))), "{refused:?} beside {document}");
        assert_eq!(store.documents(), before, "nothing is written");
        Ok(())
    })
}

#[test]
fn a_lock_rule_of_r2_that_ended_holds_nothing() -> Outcome {
    let ended = json!({ "id": "campaign", "enabled": true, "prefix": "", "condition": { "type": "Date", "date": "2020-01-01T00:00:00Z" } });
    online(BucketStore::with_documents([("lock", json!({ "rules": [ended] }).to_string())]), async |_| {
        let bucket = observed(&r2().await?).await?;
        assert_eq!(bucket.observed.settings().object_lock.map(|lock| lock.enabled), Some(false));
        Ok(())
    })
}

#[rstest]
#[case::no_known_jurisdiction("https://0a1b.moon.r2.cloudflarestorage.com")]
#[case::another_store("https://0a1b.example.com")]
#[tokio::test]
async fn an_endpoint_without_an_r2_account_is_refused(#[case] endpoint: &str) -> Result<(), ProviderError> {
    let refused = cloudflare::Buckets::at(Client::connect("token")?, endpoint, KEY).await.err().and_then(|error| error.refusal());
    assert!(matches!(refused, Some(Refusal::Invalid(_))), "{refused:?} for {endpoint}");
    Ok(())
}

// --- [B2]

#[test]
fn a_b2_bucket_ends_as_declared_after_other_writers_and_keeps_their_rules() -> Outcome {
    let store = BucketStore::with_documents([(NATIVE, native(&json!({})))]);
    online(store.clone(), async |_| {
        let buckets = backblaze::Buckets::open(KEY).await?;
        let spec = BucketSpec { public: true, versions: Versions::Locked, expiration_days: NonZero::new(30), origins: [SHOP.to_owned()].into() };
        store.conflict(3);
        buckets.apply(&observed(&buckets).await?, &spec, Uuid::nil()).await?;
        let bucket = observed(&buckets).await?;
        let left = Bucket::compare(&bucket, &spec, buckets.provider(), Supplier::<Bucket>::capabilities(&buckets));
        assert_eq!(left.status(), SyncStatus::Synced, "{:?} is left to change", left.differences);
        let settings = bucket.observed.settings();
        assert_eq!((settings.public, settings.expiration_days, settings.object_lock.and_then(|lock| lock.days)), (Some(true), Some([30].into()), Some(30)));

        buckets.apply(&bucket, &BucketSpec::default(), Uuid::nil()).await?;
        let native = store.native();
        assert_eq!((native.get("bucketType"), native.get("corsRules")), (Some(&json!("allPrivate")), Some(&json!([]))));
        assert_eq!((native.pointer("/bucketInfo/team"), native.pointer("/bucketInfo/object-lock-default-days")), (Some(&json!("media")), None), "{native}");
        assert_eq!(native.pointer("/lifecycleRules/0/fileNamePrefix"), Some(&json!("archive/")), "the rule of another owner stays: {native}");
        Ok(())
    })
}

#[test]
fn a_b2_bucket_cannot_stop_keeping_versions() -> Outcome {
    online(BucketStore::with_documents([(NATIVE, native(&json!({})))]), async |_| {
        let buckets = backblaze::Buckets::open(KEY).await?;
        let spec = BucketSpec { versions: Versions::Suspended, ..BucketSpec::default() };
        let refused = buckets.apply(&observed(&buckets).await?, &spec, Uuid::nil()).await.err().and_then(|error| error.refusal());
        assert!(matches!(refused, Some(Refusal::Unsupported(_))), "{refused:?}");
        Ok(())
    })
}
