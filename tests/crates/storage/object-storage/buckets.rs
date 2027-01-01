use core::{assert_matches, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use http::StatusCode;
use proptest::array::uniform2;
use proptest::prelude::{Strategy, any};
use proptest::sample::{select, subsequence};
use proptest::{option, property_test};
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Lookup, Observation, ProviderError, Refusal, Resource, Scope, Supplier, SyncStatus, cloudflare::Account};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Request, Shelf, Suppliers, online, reply};
use zirbana_faults::block_on;
use zirbana_object_storage::buckets::{Bucket, BucketSpec, PublicAccessBlock, Versions, backblaze, cloudflare};

use crate::store::{Contents, Store};
use crate::{B2, BUCKET, KEY, R2, STORE};

// --- [VALUES] --------------------------------------------------------------------------

const DAYS: NonZero<u16> = NonZero::new(30).unwrap();
const PARTNER: &str = "https://partner.example";
const R2_BUCKET: &str = "accounts/0a1b/r2/buckets/files";
const SHOP: &str = "https://shop.example";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn observed(buckets: &dyn Supplier<Bucket>) -> Result<Observation<Bucket>, ProviderError> {
    buckets.read(Lookup::Id(BUCKET)).await?.ok_or_else(|| buckets.provider().refuse(BUCKET, Refusal::Absent))
}

async fn ends_as_declared(buckets: &dyn Supplier<Bucket>, spec: &BucketSpec) -> Result<Observation<Bucket>, ProviderError> {
    buckets.apply(&observed(buckets).await?, spec, Uuid::nil()).await?;
    let bucket = observed(buckets).await?;
    let left = Bucket::compare(&bucket, spec, buckets.capabilities());
    assert_eq!(left.status(), SyncStatus::Synced, "{:?} is left to change", left.differences);
    let settings = bucket.observed.settings();
    let days = spec.expiration_days.map(NonZero::get).map(u32::from).into_iter().collect::<BTreeSet<_>>();
    assert_eq!((settings.public, &settings.expiration_days), (Some(spec.public), &Some(days)), "who reads the bucket, and when all of its objects expire");
    let answered = settings.origins.unwrap_or_default();
    assert!(spec.origins.iter().all(|origin| answered.contains(origin.as_str())), "{answered:?} lack a page of {spec:?}");
    let longest = buckets.capabilities().longest_retention_days;
    let retained = spec.expiration_days.map(NonZero::get).min(longest).or(longest).map(i32::from).filter(|_| spec.versions == Versions::Locked);
    assert!(settings.object_lock.and_then(|lock| lock.days) >= retained, "{:?} holds for less than {retained:?} days", settings.object_lock);
    Ok(bucket)
}

async fn refused(buckets: &dyn Supplier<Bucket>, spec: &BucketSpec) -> Result<Observation<Bucket>, ProviderError> {
    let bucket = observed(buckets).await?;
    let refusal = buckets.apply(&bucket, spec, Uuid::nil()).await.err().and_then(|error| error.refusal());
    assert_matches!(refusal, Some(Refusal::State(_)), "{spec:?}");
    Ok(bucket)
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [SETTINGS]

fn element(name: &str, contents: &str) -> String { format!("<{name}>{contents}</{name}>") }
fn versioning(status: &str) -> (String, String) { ("versioning".to_owned(), element("VersioningConfiguration", &element("Status", status))) }

fn policy(sid: &str, decision: &str) -> (String, String) {
    let statement = format!(r#"{{"Sid":"{sid}",{decision},"Action":"s3:GetObject","Resource":"arn:aws:s3:::files/a/*"}}"#);
    ("policy".to_owned(), format!(r#"{{"Version":"2012-10-17","Statement":[{statement}]}}"#))
}

fn object_lock(retention: &str) -> (String, String) {
    let rule = if retention.is_empty() { String::new() } else { element("Rule", &element("DefaultRetention", retention)) };
    ("object-lock".to_owned(), element("ObjectLockConfiguration", &["<ObjectLockEnabled>Enabled</ObjectLockEnabled>", &rule].concat()))
}

fn foreign_settings() -> impl Strategy<Value = BTreeMap<String, String>> {
    let blocks = option::of(any::<bool>().prop_map(|is_closed| {
        let flags = [("BlockPublicAcls", true), ("BlockPublicPolicy", is_closed), ("RestrictPublicBuckets", is_closed)];
        ("publicAccessBlock".to_owned(), element("PublicAccessBlockConfiguration", &flags.map(|(flag, is_set)| element(flag, &is_set.to_string())).concat()))
    }));
    let rule = |id: &str, prefix: &str, action: &str| format!("<Rule><ID>{id}</ID><Filter><Prefix>{prefix}</Prefix></Filter><Status>Enabled</Status>{action}</Rule>");
    let ending = |days: u8| element("AbortIncompleteMultipartUpload", &element("DaysAfterInitiation", &days.to_string()));
    let rules = vec![rule("archive", "archive/", "<Expiration><Days>90</Days></Expiration>"), rule("late", "", &ending(30)), rule("in-time", "", &ending(7))];
    let lifecycles = subsequence(rules, 0..=3).prop_map(|rules| (!rules.is_empty()).then(|| ("lifecycle".to_owned(), element("LifecycleConfiguration", &rules.concat()))));
    let page = format!("<CORSRule><ID>partner</ID><AllowedMethod>GET</AllowedMethod><AllowedOrigin>{PARTNER}</AllowedOrigin></CORSRule>");
    let others = vec![
        policy("Analytics", r#""Effect":"Allow","Principal":{"AWS":"arn:aws:iam::111122223333:role/analytics"}"#),
        ("cors".to_owned(), element("CORSConfiguration", &page)),
        ("tagging".to_owned(), element("Tagging", "<TagSet><Tag><Key>team</Key><Value>media</Value></Tag></TagSet>")),
    ];
    let histories = select(vec![
        vec![],
        vec![versioning("Suspended")],
        vec![versioning("Enabled")],
        vec![versioning("Enabled"), object_lock("<Mode>COMPLIANCE</Mode><Years>1</Years>")],
        vec![versioning("Enabled"), object_lock("<DefaultEventHold><Days>30</Days></DefaultEventHold>")],
        vec![versioning("Enabled"), object_lock("")],
    ]);
    (blocks, lifecycles, subsequence(others, 0..=3), histories).prop_map(|(block, lifecycle, others, history)| block.into_iter().chain(lifecycle).chain(others).chain(history).collect())
}

fn specs() -> impl Strategy<Value = BucketSpec> {
    let days = select(vec![None, Some(1), Some(30), Some(366), Some(36_500), Some(u16::MAX)]).prop_map(|days| days.and_then(NonZero::new));
    let origins = subsequence(vec![SHOP, "http://localhost:5173"], 0..=2).prop_map(|origins| origins.into_iter().map(str::to_owned).collect::<BTreeSet<_>>());
    let versions = select(vec![Versions::Unchanged, Versions::Enabled, Versions::Suspended, Versions::Locked]);
    let unfinished = select(vec![None, NonZero::new(7)]);
    (any::<bool>(), versions, days, unfinished, origins).prop_map(|(public, versions, expiration_days, unfinished_upload_days, origins)| BucketSpec {
        public,
        versions,
        expiration_days,
        unfinished_upload_days,
        origins,
    })
}

// --- [R2]

fn at_r2(setting: &'static str, contents: Value) -> Arc<Shelf> {
    let shelf = Shelf::cloudflare(move |objects| {
        objects.stock(R2_BUCKET, &json!({}));
        objects.stock(&format!("{R2_BUCKET}/{setting}"), &contents);
    });
    Arc::new(shelf)
}

fn r2(shelf: &Arc<Shelf>) -> Suppliers<2> {
    let european = Arc::clone(shelf).answering(usize::MAX, |request| {
        let is_elsewhere = request.headers().get("cf-r2-jurisdiction").is_none_or(|stated| stated != "eu");
        is_elsewhere.then(|| reply(StatusCode::NOT_FOUND, "{}"))
    });
    Suppliers([("cloudflare.com", Box::new(european)), ("r2.cloudflarestorage.com", Box::new(Store::default()))])
}

async fn r2_buckets() -> Result<cloudflare::Buckets, ProviderError> { cloudflare::Buckets::open(Account::connect("token")?, "https://0a1b.eu.r2.cloudflarestorage.com", KEY).await }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CHANGES]

#[property_test]
fn a_bucket_ends_as_declared_beside_what_others_put_there(
    #[strategy = foreign_settings()] foreign: BTreeMap<String, String>,
    #[strategy = specs()] former: BucketSpec,
    #[strategy = specs()] spec: BucketSpec,
    #[strategy = uniform2(option::of(0..12_usize))] cuts: [Option<usize>; 2],
) {
    let store = Store::from(Contents { settings: foreign, ..Contents::default() });
    let storage = store.open(STORE);
    let cut = async |spec: &BucketSpec, writes: Option<usize>| {
        let bucket = observed(&storage).await?;
        store.change(|contents| contents.writes_left = writes);
        let applied = storage.apply(&bucket, spec, Uuid::nil()).await;
        store.change(|contents| contents.writes_left = None);
        Ok::<_, ProviderError>(applied)
    };
    block_on(async {
        let [former_cut, next_cut] = cuts;
        drop(cut(&former, former_cut).await?);
        let before = store.settings();
        let had = |setting: &str, text: &str| before.get(setting).is_some_and(|contents| contents.contains(text));
        let interrupted = cut(&spec, next_cut).await?;
        if spec.versions == Versions::Suspended && before.contains_key("object-lock") {
            assert_eq!((interrupted.is_err(), store.settings()), (true, before.clone()), "a lock keeps its versions, and nothing is written");
            return Ok(());
        }
        let bucket = ends_as_declared(&storage, &spec).await?;
        let (settings, after) = (bucket.observed.settings(), store.settings());
        let has = |setting: &str, text: &str| after.get(setting).is_some_and(|contents| contents.contains(text));

        let flags = [PublicAccessBlock::IgnorePublicAcls, PublicAccessBlock::BlockPublicAcls, PublicAccessBlock::BlockPublicPolicy, PublicAccessBlock::RestrictPublicBuckets];
        let blocked = settings.public_access_block.map(|block| flags.map(|flag| block.contains(&flag)));
        let want = [true, had("publicAccessBlock", "<BlockPublicAcls>true"), !spec.public, !spec.public];
        assert_eq!(blocked, Some(want), "the policy alone decides who reads, a private bucket takes none that opens it, and an upload with a public ACL is still taken");
        let pages = spec.origins.iter().map(String::as_str).chain(had("cors", PARTNER).then_some(PARTNER)).collect::<BTreeSet<_>>();
        assert_eq!(settings.origins, Some(pages), "pages that get an answer");
        for (setting, foreign) in [("policy", "Analytics"), ("lifecycle", "<ID>archive</ID>"), ("lifecycle", "<ID>late</ID>"), ("lifecycle", "<ID>in-time</ID>"), ("tagging", "<Key>team</Key>")] {
            assert_eq!(has(setting, foreign), had(setting, foreign), "`{foreign}` of another owner in {setting}");
        }
        let is_released = spec.versions == Versions::Unchanged && had("tagging", "object-lock-default-days");
        let ends_uploads = spec.unfinished_upload_days.is_some() && !had("lifecycle", "<ID>in-time</ID>");
        assert_eq!(has("lifecycle", "<ID>expiration</ID>"), spec.expiration_days.is_some() || ends_uploads || is_released, "a rule of ours is there as long as something needs it");
        let replaced = spec.expiration_days.filter(|_| settings.versioning != Some("Unversioned")).map(|days| if is_released { 1 } else { days.get() });
        assert!(replaced.is_none_or(|days| has("lifecycle", &format!("<NoncurrentDays>{days}<"))), "what somebody replaced is kept and paid for without end");
        assert!(spec.unfinished_upload_days.is_none() || has("lifecycle", "<DaysAfterInitiation>7<"), "an upload nobody finishes is paid for without end");

        let lock = settings.object_lock.ok_or("the lock is readable")?;
        assert!(spec.versions != Versions::Locked || settings.versioning == Some("Enabled"), "{lock:?} without versions");
        let was_foreign = had("object-lock", "COMPLIANCE") || had("object-lock", "DefaultEventHold");
        assert!(!was_foreign || lock.days >= Some(365) || lock.event_hold_days == Some(30), "{lock:?} is shorter than the lock of another owner");
        Ok(())
    })?;
}

#[test]
fn an_r2_bucket_ends_as_declared_and_is_released_beside_the_rules_of_others() -> Outcome {
    let rules = json!({ "rules": [
        { "id": "logs", "enabled": true, "prefix": "logs/", "condition": { "type": "Indefinite" }, "note": "audit" },
        { "id": "campaign", "enabled": true, "prefix": "", "condition": { "type": "Date", "date": "2020-01-01T00:00:00Z" } },
    ] });
    let shelf = at_r2("lock", rules.clone());
    online(r2(&shelf), async |_| {
        let buckets = r2_buckets().await?;
        assert_eq!(buckets.account().await?.as_deref(), Some("0a1b"));
        assert_eq!(observed(&buckets).await?.observed.settings().object_lock.map(|lock| lock.enabled), Some(false), "a rule that ended and one for a part of the bucket");
        ends_as_declared(&buckets, &BucketSpec { public: true, versions: Versions::Locked, expiration_days: Some(DAYS), ..BucketSpec::default() }).await?;
        ends_as_declared(&buckets, &BucketSpec::default()).await?;
        assert_eq!(shelf.change(|objects| objects.get(&format!("{R2_BUCKET}/lock")).cloned()), Some(rules), "the rules of others outlast ours with every field");
        Ok(())
    })
}

#[test]
fn a_b2_bucket_ends_as_declared_and_is_released_between_the_changes_of_others() -> Outcome {
    let archive = json!({ "fileNamePrefix": "archive/", "daysFromUploadingToHiding": 90, "daysFromHidingToDeleting": null, "daysFromStartingToCancelingUnfinishedLargeFiles": null });
    let rules = json!([archive]);
    let shelf = Arc::new(Shelf::backblaze(move |objects| objects.stock("buckets/files", &json!({ "bucketInfo": { "team": "media" }, "lifecycleRules": rules }))));
    let rival = |request: &Request<Bytes>| {
        let marked = json!({ "bucketName": BUCKET, "bucketInfo": { "team": "media", "edition": "2" } }).to_string();
        request.uri().path().ends_with("b2_update_bucket").then(|| request.clone().map(|_| marked.into()))
    };
    let native = Arc::clone(&shelf).preceded(3, rival);
    online(Suppliers([("s3.us-west-004.backblazeb2.com", Box::new(Store::default())), ("backblazeb2.com", Box::new(native))]), async |_| {
        let buckets = backblaze::Buckets::open(KEY).await?;
        ends_as_declared(&buckets, &BucketSpec { public: true, versions: Versions::Locked, expiration_days: Some(DAYS), origins: [SHOP.to_owned()].into(), ..BucketSpec::default() }).await?;
        ends_as_declared(&buckets, &BucketSpec { unfinished_upload_days: NonZero::new(5), ..BucketSpec::default() }).await?;
        let bucket = shelf.change(|objects| objects.get("buckets/files").cloned()).ok_or("the bucket is gone")?;
        let released = json!({ "fileNamePrefix": "", "daysFromUploadingToHiding": null, "daysFromHidingToDeleting": 1, "daysFromStartingToCancelingUnfinishedLargeFiles": 5 });
        assert_eq!(bucket["lifecycleRules"], json!([archive, released]), "the rule of another owner stays beside ours, which deletes what the lock had kept");
        assert_eq!((&bucket["bucketInfo"]["team"], &bucket["bucketInfo"]["edition"], &bucket["bucketInfo"]["object-lock-default-days"]), (&json!("media"), &json!("2"), &Value::Null), "{bucket}");
        Ok(())
    })
}

// --- [REFUSALS]

#[rstest]
#[case::another_public_statement([policy("Partners", r#""Effect":"Allow","Principal":{"AWS":["*"]}"#)], None, BucketSpec::default())]
#[case::a_denial_for_everybody([policy("Closed", r#""Effect":"Deny","Principal":"*""#)], None, BucketSpec { public: true, ..BucketSpec::default() })]
#[case::a_denial_for_all_but_one_role([policy("Closed", r#""Effect":"Deny","NotPrincipal":{"AWS":"analytics"}"#)], None, BucketSpec { public: true, ..BucketSpec::default() })]
#[case::versions_a_lock_needs([object_lock("")], None, BucketSpec { versions: Versions::Suspended, ..BucketSpec::default() })]
#[case::an_unread_policy([versioning("Enabled")], Some("policy"), BucketSpec { public: true, ..BucketSpec::default() })]
#[case::an_unread_access_block_of_a_private_bucket([versioning("Enabled")], Some("publicAccessBlock"), BucketSpec::default())]
#[case::an_unread_expiry([versioning("Enabled")], Some("lifecycle"), BucketSpec { expiration_days: Some(DAYS), ..BucketSpec::default() })]
#[case::unread_origins([versioning("Enabled")], Some("cors"), BucketSpec { origins: [SHOP.to_owned()].into(), ..BucketSpec::default() })]
#[case::an_unread_lock([versioning("Enabled")], Some("object-lock"), BucketSpec { versions: Versions::Locked, ..BucketSpec::default() })]
#[case::an_unread_record_of_the_retention([versioning("Enabled")], Some("tagging"), BucketSpec { versions: Versions::Locked, ..BucketSpec::default() })]
#[case::unread_versions([versioning("Enabled")], Some("versioning"), BucketSpec { versions: Versions::Enabled, ..BucketSpec::default() })]
#[tokio::test]
async fn a_bucket_somebody_else_decides_about_or_nobody_could_read_is_left_as_it_is(
    #[case] settings: [(String, String); 1],
    #[case] unread: Option<&'static str>,
    #[case] spec: BucketSpec,
) -> Result<(), ProviderError> {
    let before = BTreeMap::from(settings);
    let store = Store::from(Contents { settings: before.clone(), unread: unread.into_iter().collect(), ..Contents::default() });
    let bucket = refused(&store.open(STORE), &spec).await?;
    let unresolved = bucket.observed.settings().unresolved;
    assert_eq!((store.settings(), unresolved.len()), (before, usize::from(unread.is_some())), "what is left, and what the caller hears about {unread:?}: {unresolved:?}");
    Ok(())
}

#[tokio::test]
async fn a_store_that_does_not_show_its_rules_refuses_no_bucket_for_unfinished_uploads() -> Result<(), ProviderError> {
    let store = Store::from(Contents { unread: ["lifecycle"].into(), ..Contents::default() });
    let (storage, spec) = (store.open(STORE), BucketSpec { unfinished_upload_days: NonZero::new(7), ..BucketSpec::default() });
    storage.apply(&observed(&storage).await?, &spec, Uuid::nil()).await?;
    assert_eq!(store.settings().get("lifecycle"), None, "a rule nobody could read is not written over");
    Ok(())
}

#[rstest]
#[case::versions_at_r2(R2, Versions::Enabled)]
#[case::one_version_at_b2(B2, Versions::Suspended)]
#[case::a_lock_at_spaces("https://fra1.digitaloceanspaces.com", Versions::Locked)]
fn a_bucket_its_store_cannot_provide_is_refused_before_it_is_ordered(#[case] url: &str, #[case] versions: Versions) {
    let buckets: &dyn Supplier<Bucket> = &Store::default().open(url);
    let refused = buckets.review(&(BUCKET, &BucketSpec { versions, ..BucketSpec::default() }));
    assert_matches!(refused.err().and_then(|error| error.refusal()), Some(Refusal::Unsupported(_)));
}

#[rstest]
#[case::lock_rule_with_our_name(
    "lock",
    json!({ "rules": [{ "id": "retention", "enabled": true, "prefix": "tax/", "condition": { "type": "Age", "maxAgeSeconds": 86_400 } }] }),
    BucketSpec { versions: Versions::Locked, ..BucketSpec::default() }
)]
#[case::custom_domain("domains/custom", json!({ "domains": [{ "domain": "media.example.com", "enabled": true }] }), BucketSpec::default())]
fn an_r2_bucket_somebody_else_decides_about_is_left_as_it_is(#[case] setting: &'static str, #[case] contents: Value, #[case] spec: BucketSpec) -> Outcome {
    online(r2(&at_r2(setting, contents)), async |internet| {
        refused(&r2_buckets().await?, &spec).await?;
        assert_eq!(internet.written(), 0, "requests that change something");
        Ok(())
    })
}
