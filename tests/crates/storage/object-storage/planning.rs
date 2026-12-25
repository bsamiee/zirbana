use core::num::NonZero;
use std::collections::BTreeSet;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::types::builders::LifecycleRuleBuilder;
use aws_sdk_s3::types::{
    BucketVersioningStatus, CorsRule, DefaultRetention, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, NoncurrentVersionExpiration, ObjectLockConfiguration,
    ObjectLockEnabled, ObjectLockRetentionMode, ObjectLockRule, PublicAccessBlockConfiguration,
};
use proptest::collection::btree_map;
use proptest::prelude::*;
use proptest::sample::{select, subsequence};
use proptest::{option, property_test};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Provider, ProviderError, Refusal, Scope};
use zirbana_object_storage::buckets::access::{Access, public_policies, public_read};
use zirbana_object_storage::buckets::cloudflare::Buckets;
use zirbana_object_storage::buckets::cors::allowing;
use zirbana_object_storage::buckets::lifecycle::expiring;
use zirbana_object_storage::buckets::{Bucket, BucketChange, BucketSpec, Retained};
use zirbana_object_storage::seaweedfs::{Grant, Identity, Tenancy, Tenant, TenantChange};

// --- [VALUES] --------------------------------------------------------------------------

const TENANCY: Tenancy<'static> = Tenancy { user: "shop", bucket: "files" };
const KEY: &str = "current";
const SHOP: &str = "https://shop.example";
const LONGEST: u32 = 36_500;
const LONGEST_ON_BACKBLAZE: u32 = 3_000;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Settings {
    switch: Option<bool>,
    policy: Option<Value>,
    block: Option<PublicAccessBlockConfiguration>,
    versioning: Option<BucketVersioningStatus>,
    lifecycle: Option<GetBucketLifecycleConfigurationOutput>,
    cors: Vec<CorsRule>,
    lock: Option<ObjectLockConfiguration>,
    retained: Retained,
}

#[derive(Debug, Clone)]
struct Held {
    bucket: Option<Settings>,
    user: Option<Identity>,
    is_confirmed: bool,
    is_cut_off: bool,
}

#[derive(Debug, Clone)]
struct Change {
    first: Held,
    stated: Option<(BucketSpec, bool)>,
    former: Option<&'static str>,
    stop: Option<usize>,
}

impl Change {
    fn desired(&self) -> Option<Grant<'_>> {
        self.stated.as_ref().map(|(spec, is_read)| Grant { key: AccessKey { id: KEY, secret: "secret", session_token: None }, former: self.former, spec, is_read: *is_read })
    }

    fn contradicts(&self) -> bool { self.stated.as_ref().is_some_and(|(spec, is_read)| !is_read && self.first.bucket.clone().unwrap_or_default().contradicts(spec, Provider::S3Compatible)) }

    fn finished(&self) -> Result<Held, TestCaseError> {
        let mut held = self.first.clone();
        for limit in self.stop.into_iter().chain([usize::MAX]) {
            held.is_confirmed = false;
            let accepted = held.plan(self.desired())?.into_iter().take(limit).try_for_each(|change| held.accept(change));
            accepted.map_err(|failure| TestCaseError::fail(failure.to_string()))?;
        }
        Ok(held)
    }

    fn buckets(&self) -> Result<(Settings, Settings, BucketSpec), TestCaseError> {
        let [before, after] = [self.first.clone(), self.finished()?].map(|held| held.bucket.unwrap_or_default());
        Ok((before, after, self.stated.as_ref().map_or_default(|(spec, _)| spec.clone())))
    }
}

impl Settings {
    fn retention(&self) -> Option<&DefaultRetention> { self.lock.as_ref()?.rule()?.default_retention() }

    fn held_days(&self) -> Option<i32> { self.retention().and_then(|held| held.days().or_else(|| held.years().map(|years| years * 365))) }

    fn owns_retention(&self) -> bool {
        let is_governed = self.retention().and_then(DefaultRetention::mode) == Some(&ObjectLockRetentionMode::Governance);
        let rule = self.retention().and_then(DefaultRetention::days).map(i32::cast_unsigned);
        is_governed && rule.is_some() && (self.retained.days..=self.retained.default_days).contains(&rule)
    }

    fn is_kept_for(&self, days: u32) -> bool { self.versioning == Some(BucketVersioningStatus::Enabled) && self.held_days() >= Some(days.cast_signed()) && self.retained.days >= Some(days) }

    fn statements(&self, is_owned: bool) -> Vec<&Value> {
        let listed = self.policy.iter().filter_map(|policy| policy.get("Statement")).flat_map(|field| field.as_array().map_or_else(|| core::slice::from_ref(field), Vec::as_slice));
        listed.filter(|statement| statement.get("Sid").is_some_and(|sid| sid == "PublicRead") == is_owned).collect()
    }

    fn states(&self, sid: &str) -> bool { self.statements(false).iter().any(|statement| statement.get("Sid").is_some_and(|held| held == sid)) }

    fn contradicts(&self, spec: &BucketSpec, provider: Provider) -> bool {
        let is_unversioned = (self.lock.is_some() || provider == Provider::Backblaze) && !spec.append_only && spec.versioned == Some(false);
        is_unversioned || self.states("ForeignRead") || self.states("ForeignDenial") && spec.public || spec.expiration_days.is_some_and(|days| i32::try_from(days.get()).is_err())
    }

    fn rules(&self, is_owned: bool) -> Vec<&LifecycleRule> {
        self.lifecycle.iter().flat_map(GetBucketLifecycleConfigurationOutput::rules).filter(|rule| (rule.id() == Some("expiration")) == is_owned).collect()
    }

    fn observed(&self) -> Bucket {
        let Self { switch, policy, block, versioning, lifecycle, cors, lock, retained } = self.clone();
        let access = Ok(switch.map_or(Access::Policy(policy), Access::Switch));
        Bucket { access, public_access_block: Ok(block), versioning: Ok(versioning), lifecycle: Ok(lifecycle), cors: Ok(cors), object_lock: Ok(lock), retained: Ok(retained), .. }
    }

    fn accept(&mut self, change: BucketChange, provider: Provider) -> Result<(), ProviderError> {
        let switched = |block: Option<PublicAccessBlockConfiguration>, are_blocked| public_policies(block.as_ref(), are_blocked).or(block);
        match change {
            BucketChange::SetPublic(public) if self.switch.is_some() => self.switch = Some(public),
            BucketChange::SetPublic(public) => {
                let merged = public_read(self.policy.as_ref(), "files", public, provider)?;
                self.block = if public { switched(self.block.take(), false) } else { self.block.take() };
                self.policy = merged.or_else(|| self.policy.take()).filter(|policy| policy.get("Statement").and_then(Value::as_array).is_none_or(|listed| !listed.is_empty()));
                let is_open = Access::Policy(self.policy.clone()).is_public();
                self.block = if public || is_open { self.block.take() } else { switched(self.block.take(), true) };
                let is_blocked = self.block.as_ref().is_some_and(|block| block.block_public_policy == Some(true));
                assert!(!is_blocked || !is_open || self.states("ForeignRead"), "the store refuses a public policy behind its block");
            }
            BucketChange::PutVersioning(status) => {
                assert!(self.lock.is_none() || status == BucketVersioningStatus::Enabled, "the store refuses to suspend the versions of a locked bucket");
                assert_ne!(provider, Provider::Backblaze, "the store keeps the versions of every bucket");
                self.versioning = Some(status);
            }
            BucketChange::PutObjectLock { retention_days: None } => {
                self.lock = if self.owns_retention() { Some(locked(None)) } else { self.lock.take() };
                self.retained = Retained::default();
            }
            BucketChange::PutObjectLock { retention_days: Some(days) } => {
                assert_eq!(self.versioning, Some(BucketVersioningStatus::Enabled), "the store locks versions alone");
                assert!(provider != Provider::Backblaze || days <= LONGEST_ON_BACKBLAZE, "the store holds no version for {days} days");
                let is_ours = self.retention().is_none() || self.owns_retention();
                let mode = self.retention().and_then(DefaultRetention::mode).cloned().unwrap_or(ObjectLockRetentionMode::Governance);
                let held_days = self.retained.days.min(self.held_days().map(i32::cast_unsigned)).min(Some(days));
                self.lock = Some(locked(Some(DefaultRetention::builder().mode(mode).days(days.cast_signed()).build())));
                self.retained = Retained { default_days: is_ours.then_some(days), days: held_days, uploads_until: None };
            }
            BucketChange::RetainVersions { days } => {
                assert!(self.held_days() >= Some(days.cast_signed()), "older versions follow an active rule");
                self.retained.days = Some(days);
            }
            BucketChange::Expire { days, replaced_days } => {
                let merged = expiring(self.lifecycle.as_ref(), days, replaced_days, provider)?;
                self.lifecycle = merged.or_else(|| self.lifecycle.take()).filter(|held| !held.rules().is_empty());
            }
            BucketChange::AllowOrigins(origins) => {
                self.cors = allowing(&self.cors, &origins, provider)?.unwrap_or_default();
                self.cors.iter_mut().for_each(|rule| rule.allowed_methods.reverse());
            }
        }
        Ok(())
    }
}

impl Held {
    fn plan<'grant>(&self, desired: Option<Grant<'grant>>) -> Result<Vec<TenantChange<'grant>>, TestCaseError> {
        let tenant = Tenant { bucket: self.bucket.as_ref().map(Settings::observed), user: self.user.clone() };
        tenant.plan(TENANCY, desired).map_err(|refused| TestCaseError::fail(format!("{refused:?}")))
    }

    fn active(&self) -> Vec<&str> { self.user.iter().flat_map(|user| &user.keys).filter(|(_, status)| **status == StatusType::Active).map(|(key, _)| key.as_str()).collect() }

    fn grants(&self, action: &str) -> bool {
        let policy = self.user.as_ref().and_then(|user| user.policy.as_ref());
        let is_listed = |field: &str, wanted: &str| policy.and_then(|policy| policy.get("Statement")?.get(0)?.get(field)?.as_array()).is_some_and(|held| held.iter().any(|item| item == wanted));
        is_listed("Action", action) && is_listed("Resource", "arn:aws:s3:::files/*")
    }

    fn accept(&mut self, change: TenantChange<'_>) -> Result<(), ProviderError> {
        let key = |user: &mut Option<Identity>, id: &str| user.as_mut().and_then(|user| user.keys.insert(id.to_owned(), StatusType::Active));
        match change {
            TenantChange::CreateBucket => assert!(self.bucket.replace(Settings::default()).is_none(), "the bucket was there"),
            TenantChange::ChangeBucket(change) => self.bucket.get_or_insert_default().accept(change, Provider::S3Compatible)?,
            TenantChange::CreateUser => assert!(self.user.replace(Identity::default()).is_none(), "the user was there"),
            TenantChange::PutUserPolicy(policy) => assert!(self.user.as_mut().map(|user| user.policy = Some(policy)).is_some(), "a policy belongs to a user"),
            TenantChange::CreateAccessKey(issued) => assert_eq!(key(&mut self.user, issued.id), None, "the key was there"),
            TenantChange::ActivateAccessKey(id) => assert!(key(&mut self.user, id).is_some(), "the key was missing"),
            TenantChange::ConfirmAccess(login) => {
                assert!(self.active().contains(&login.id) && self.grants("s3:ListBucket"), "the new key cannot list the bucket yet");
                self.is_confirmed = true;
            }
            TenantChange::DeleteAccessKey(id) => {
                self.is_cut_off |= !self.is_confirmed;
                assert!(self.user.as_mut().and_then(|user| user.keys.remove(&id)).is_some(), "the key was missing");
            }
            TenantChange::DeleteUser => assert!(self.user.take().is_some_and(|user| user.keys.is_empty()), "a user with keys stays"),
        }
        Ok(())
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn locked(retention: Option<DefaultRetention>) -> ObjectLockConfiguration {
    let rule = retention.map(|retention| ObjectLockRule::builder().default_retention(retention).build());
    ObjectLockConfiguration::builder().object_lock_enabled(ObjectLockEnabled::Enabled).set_rule(rule).build()
}

fn mostly<Drawn: Strategy>(drawn: Drawn) -> impl Strategy<Value = Option<Drawn::Value>> { option::weighted(0.8, drawn) }

fn rule(id: &str, prefix: &str) -> LifecycleRuleBuilder { LifecycleRule::builder().id(id).status(ExpirationStatus::Enabled).filter(LifecycleRuleFilter::builder().prefix(prefix).build()) }

fn policies() -> impl Strategy<Value = Option<Value>> {
    let statement = |sid: &str, effect: &str, principal: Value, prefix: &str| {
        json!({ "Sid": sid, "Effect": effect, "Principal": principal, "Action": "s3:GetObject",
        "Resource": format!("arn:aws:s3:::files/{prefix}*") })
    };
    let owned = [statement("PublicRead", "Allow", json!("*"), ""), statement("PublicRead", "Allow", json!("*"), "old/")];
    let private = statement("Analytics", "Allow", json!({ "AWS": "arn:aws:iam::111122223333:role/analytics" }), "a/");
    let anonymous = [statement("ForeignRead", "Allow", json!({ "AWS": ["*"] }), "b/"), statement("ForeignDenial", "Deny", json!("*"), "c/")];
    let listed = (subsequence([&owned[..], &[private]].concat(), 0..=3), prop_oneof![4 => Just(None), 1 => select(anonymous.to_vec()).prop_map(Some)]);
    option::of(listed.prop_map(|(statements, foreign)| match &*[statements, foreign.into_iter().collect()].concat() {
        [alone] => json!({ "Version": "2012-10-17", "Statement": alone }),
        several => json!({ "Version": "2012-10-17", "Statement": several }),
    }))
}

fn lifecycles() -> impl Strategy<Value = Option<GetBucketLifecycleConfigurationOutput>> {
    let days = |days: i32| LifecycleExpiration::builder().days(days).build();
    let foreign = rule("archive", "archive/").expiration(days(90)).build().ok();
    let owned = (select(vec![1, 30]), option::of(select(vec![1, 30]))).prop_map(move |(current, replaced)| {
        let replaced = replaced.map(|noncurrent| NoncurrentVersionExpiration::builder().noncurrent_days(noncurrent).build());
        rule("expiration", "").expiration(days(current)).set_noncurrent_version_expiration(replaced).build().ok()
    });
    (prop_oneof![Just(None), Just(foreign)], prop_oneof![Just(None), owned]).prop_map(|(foreign, owned)| {
        let rules = Option::into_iter(foreign).chain(owned).collect::<Vec<_>>();
        (!rules.is_empty()).then(|| GetBucketLifecycleConfigurationOutput::builder().set_rules(Some(rules)).build())
    })
}

fn pages() -> impl Strategy<Value = Vec<CorsRule>> {
    let rule = |id: &str, origin: &str| CorsRule::builder().id(id).allowed_methods("GET").allowed_origins(origin).build().ok();
    let rules = [rule("partner", "https://partner.example"), rule("browser-access", SHOP)];
    subsequence(rules.into_iter().flatten().collect::<Vec<_>>(), 0..=2)
}

fn versions() -> impl Strategy<Value = (Option<BucketVersioningStatus>, Option<ObjectLockConfiguration>, Retained)> {
    let retention =
        (select(vec![ObjectLockRetentionMode::Governance, ObjectLockRetentionMode::Compliance]), prop_oneof![2 => select(vec![1, 30]).prop_map(|days| (Some(days), None)), 1 => Just((None, Some(1)))])
            .prop_map(|(mode, (days, years))| DefaultRetention::builder().mode(mode).set_days(days).set_years(years).build());
    let retained = (option::of(select(vec![1, 30])), mostly(select(vec![1, 30]))).prop_map(|(default_days, days)| Retained { default_days, days, uploads_until: None });
    prop_oneof![
        1 => select(vec![None, Some(BucketVersioningStatus::Suspended), Some(BucketVersioningStatus::Enabled)]).prop_map(|status| (status, None, Retained::default())),
        2 => (mostly(retention), retained).prop_map(|(retention, retained)| (Some(BucketVersioningStatus::Enabled), Some(locked(retention)), retained)),
    ]
}

fn settings() -> impl Strategy<Value = Settings> {
    let blocks = (any::<bool>(), any::<bool>())
        .prop_map(|(policy, public)| PublicAccessBlockConfiguration::builder().block_public_acls(true).block_public_policy(policy).restrict_public_buckets(public).build());
    let access = prop_oneof![4 => (policies(), option::of(blocks)).prop_map(|(policy, block)| (None, policy, block)), 1 => any::<bool>().prop_map(|is_public| (Some(is_public), None, None))];
    (access, versions(), lifecycles(), pages()).prop_map(|((switch, policy, block), (versioning, lock, retained), lifecycle, cors)| Settings {
        switch,
        policy,
        block,
        versioning,
        lifecycle,
        cors,
        lock,
        retained,
    })
}

fn tenants() -> impl Strategy<Value = Held> {
    let status = select(vec![StatusType::Active, StatusType::Inactive]);
    let policy = select(vec![None, Some(json!({ "Statement": [{ "Action": ["s3:GetObject"], "Resource": ["arn:aws:s3:::other/*"] }] }))]);
    let user = (btree_map(select(vec![KEY, "old", "older"]).prop_map(str::to_owned), status, 0..=3), policy).prop_map(|(keys, policy)| Identity { keys, policy });
    (mostly(settings()), option::of(user)).prop_map(|(bucket, user)| Held { bucket, user, is_confirmed: false, is_cut_off: false })
}

fn specs() -> impl Strategy<Value = BucketSpec> {
    let days = prop_oneof![3 => select(vec![1, 30, 366]), 1 => select(vec![LONGEST_ON_BACKBLAZE + 1, LONGEST, LONGEST + 1, u32::MAX])];
    let days = mostly(days.prop_filter_map("a day", NonZero::new));
    let origins = subsequence(vec![SHOP, "http://localhost:5173"], 0..=2).prop_map(|origins| origins.into_iter().map(str::to_owned).collect::<BTreeSet<_>>());
    (any::<bool>(), select(vec![None, Some(true), Some(false)]), days, any::<bool>(), origins).prop_map(|(public, versioned, expiration_days, append_only, origins)| BucketSpec {
        public,
        versioned,
        expiration_days,
        append_only,
        origins,
    })
}

fn changes(is_read: impl Strategy<Value = bool>) -> impl Strategy<Value = Change> {
    let drawn = (tenants(), mostly((specs(), is_read)), option::of(Just("old")), option::of(0..12_usize));
    drawn.prop_map(|(first, stated, former, stop)| Change { first, stated, former, stop })
}

fn finishable(is_read: impl Strategy<Value = bool>) -> impl Strategy<Value = Change> { changes(is_read).prop_filter("the store or another owner rules it out", |change| !change.contradicts()) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PLANS]

#[property_test]
fn a_plan_the_store_or_another_owner_rules_out_is_refused_as_a_whole(#[strategy = changes(any::<bool>())] change: Change) {
    prop_assert_eq!(change.first.plan(change.desired()).is_err(), change.contradicts());
}

#[property_test]
fn a_plan_stopped_after_any_change_is_finished_by_the_next_one(#[strategy = finishable(any::<bool>())] change: Change) {
    prop_assert_eq!(change.finished()?.plan(change.desired())?, []);
}

// --- [LOGINS]

#[property_test]
fn an_old_key_goes_only_after_the_new_one_was_seen_to_work(#[strategy = finishable(any::<bool>())] change: Change) {
    prop_assert!(change.stated.is_none() || !change.finished()?.is_cut_off);
}

#[property_test]
fn a_login_holds_its_stated_keys_and_leaves_with_its_request(#[strategy = finishable(any::<bool>())] change: Change) {
    let held = change.finished()?;
    let kept = change.former.filter(|former| change.first.user.as_ref().is_some_and(|user| user.keys.contains_key(*former)));
    let keys = held.user.as_ref().map(|user| user.keys.keys().map(String::as_str).collect::<Vec<_>>());
    prop_assert_eq!(keys, change.stated.as_ref().map(|_| core::iter::once(KEY).chain(kept).collect()));
    prop_assert!(change.stated.is_none() || held.active().contains(&KEY), "the stated key is active");
}

#[property_test]
fn a_login_writes_to_its_bucket_and_deletes_unless_the_bucket_is_locked(#[strategy = finishable(any::<bool>())] change: Change) {
    let (held, stated) = (change.finished()?, change.stated.map(|(spec, _)| (true, !spec.append_only)));
    prop_assert_eq!((held.grants("s3:PutObject"), held.grants("s3:DeleteObject")), stated.unwrap_or_default());
}

// --- [BUCKETS]

#[rstest]
#[case::the_default_jurisdiction("https://0a1b.r2.cloudflarestorage.com", Some("0a1b"))]
#[case::a_jurisdiction_of_two_words("https://0a1b.fedramp-high.r2.cloudflarestorage.com/", Some("0a1b"))]
#[case::no_known_jurisdiction("https://0a1b.moon.r2.cloudflarestorage.com", None)]
#[case::another_store("https://0a1b.example.com", None)]
#[tokio::test]
async fn an_r2_endpoint_names_the_account_that_says_who_reads_its_buckets(#[case] endpoint: &str, #[case] account: Option<&str>) -> Result<(), ProviderError> {
    let buckets = Buckets::at(Client::connect("token")?, endpoint, AccessKey { id: KEY, secret: "secret", session_token: None }).await;
    assert_eq!(buckets.is_ok(), account.is_some(), "{endpoint}");
    let Ok(buckets) = buckets else { return Ok(()) };
    assert_eq!(buckets.account().await?.as_deref(), account);
    Ok(())
}

#[property_test]
fn a_login_that_reads_the_bucket_of_another_changes_none_of_its_settings(#[strategy = finishable(Just(true))] change: Change) {
    let (before, after, _) = change.buckets()?;
    prop_assert!(change.stated.is_none() || format!("{before:?}") == format!("{after:?}"), "{:?} became {:?}", before, after);
}

#[property_test]
fn statements_rules_and_locks_of_others_outlast_every_change(#[strategy = finishable(Just(false))] change: Change) {
    let (before, after, spec) = change.buckets()?;
    let foreign = |held: &Settings| held.cors.iter().filter(|rule| rule.id() == Some("partner")).cloned().collect::<Vec<_>>();
    prop_assert_eq!((after.statements(false), after.rules(false), foreign(&after)), (before.statements(false), before.rules(false), foreign(&before)));
    let is_foreign = before.retention().is_some() && !before.owns_retention();
    prop_assert!(spec.append_only || !is_foreign || after.lock == before.lock, "{:?} became {:?}", before.lock, after.lock);
    prop_assert!(!is_foreign || after.held_days() >= before.held_days(), "a lock of others got shorter");
}

#[property_test]
fn a_bucket_is_open_to_everybody_exactly_while_it_is_stated_public(#[strategy = finishable(Just(false))] change: Change) {
    let (before, after, spec) = change.buckets()?;
    let own = json!({ "Sid": "PublicRead", "Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": "arn:aws:s3:::files/*" });
    let expected = (spec.public && after.switch.is_none()).then_some(&own).into_iter().collect::<Vec<_>>();
    prop_assert_eq!((after.switch, after.statements(true)), (before.switch.map(|_| spec.public), expected));
    let is_blocked = after.block.as_ref().map(|block| (block.block_public_policy, block.restrict_public_buckets));
    prop_assert!(!spec.public || is_blocked.is_none_or(|flags| flags == (Some(false), Some(false))), "the block still closes the bucket");
    let was_opened = !before.statements(true).is_empty() && !spec.public && !after.states("ForeignRead");
    prop_assert!(!was_opened || is_blocked.is_none_or(|flags| flags == (Some(true), Some(true))), "the block that public access opened stays open");
}

#[property_test]
fn pages_of_the_stated_origins_alone_read_and_upload(#[strategy = finishable(Just(false))] change: Change) {
    let (_, after, spec) = change.buckets()?;
    let texts = |held: &[String]| held.iter().cloned().collect::<BTreeSet<_>>();
    let owned = after.cors.iter().filter(|rule| rule.id() == Some("browser-access"));
    let answered = owned.map(|rule| [rule.allowed_origins(), rule.allowed_methods(), rule.allowed_headers(), rule.expose_headers()].map(texts)).collect::<Vec<_>>();
    let [methods, headers, exposed] = [&["DELETE", "GET", "HEAD", "POST", "PUT"][..], &["*"], &["ETag"]].map(|words| words.iter().map(|word| (*word).to_owned()).collect());
    let expected = (!spec.origins.is_empty()).then_some([spec.origins, methods, headers, exposed]);
    prop_assert_eq!(answered, expected.into_iter().collect::<Vec<_>>());
}

#[property_test]
fn objects_and_their_replaced_versions_expire_as_stated(#[strategy = finishable(Just(false))] change: Change) {
    let (_, after, spec) = change.buckets()?;
    let days = spec.expiration_days.map(|days| days.get().cast_signed());
    let rules = after.rules(true).into_iter().map(|rule| {
        let replaced = rule.noncurrent_version_expiration().and_then(NoncurrentVersionExpiration::noncurrent_days);
        (rule.status(), rule.filter().and_then(LifecycleRuleFilter::prefix), rule.expiration().and_then(LifecycleExpiration::days), replaced)
    });
    let rules = rules.collect::<Vec<_>>();
    prop_assert_eq!(rules.iter().filter_map(|(.., current, _)| *current).collect::<Vec<_>>(), days.into_iter().collect::<Vec<_>>());
    prop_assert!(rules.iter().all(|(status, prefix, ..)| (*status, *prefix) == (&ExpirationStatus::Enabled, Some(""))), "{:?} leaves some objects out", rules);
    let replaced = rules.iter().find_map(|(.., replaced)| *replaced);
    prop_assert!(after.versioning.is_none() || days.is_none() || replaced.is_some(), "replaced versions of a bucket that expires stay for good");
    prop_assert!(spec.versioned != Some(true) || replaced == days, "asked to keep versions, replaced ones leave after {:?} days", replaced);
}

#[property_test]
fn a_locked_bucket_holds_every_version_for_at_least_the_days_asked(#[strategy = finishable(Just(false))] change: Change) {
    let stated = change.stated.map(|(spec, is_read)| (BucketSpec { append_only: true, ..spec }, is_read));
    let (_, after, spec) = Change { stated, ..change }.buckets()?;
    let wanted = spec.expiration_days.map_or(LONGEST, |days| days.get().min(LONGEST));
    prop_assert!(!spec.append_only || after.is_kept_for(wanted), "{:?} is not kept for {} days", after, wanted);
}

#[property_test]
fn a_store_that_keeps_every_version_locks_for_as_long_as_it_can(#[strategy = settings()] held: Settings, #[strategy = specs()] spec: BucketSpec) {
    let mut bucket = Settings { versioning: Some(BucketVersioningStatus::Enabled), ..held };
    let plan = |current: &Settings| current.observed().changes("files", Some(&spec), Provider::Backblaze);
    let planned = plan(&bucket);
    prop_assert_eq!(planned.is_err(), bucket.contradicts(&spec, Provider::Backblaze), "{:?} is refused before anything is written", spec);
    let Ok(changes) = planned else { return Ok(()) };
    let accepted = changes.into_iter().try_for_each(|change| bucket.accept(change, Provider::Backblaze));
    accepted.map_err(|failure| TestCaseError::fail(failure.to_string()))?;
    prop_assert_eq!(plan(&bucket).ok(), Some(Vec::new()), "nothing is left to change");
    let wanted = spec.expiration_days.map_or(LONGEST_ON_BACKBLAZE, |days| days.get().min(LONGEST_ON_BACKBLAZE));
    prop_assert!(!spec.append_only || bucket.is_kept_for(wanted), "a locked bucket keeps every version for {} days", wanted);
}

#[property_test]
fn a_setting_nobody_could_read_is_neither_guessed_nor_overwritten(
    #[strategy = settings()] held: Settings,
    #[strategy = specs()] spec: BucketSpec,
    #[strategy = 0..7_usize] field: usize,
    is_lacking: bool,
) {
    let (mut observed, mut readable) = (held.observed(), held.clone());
    let failure = Provider::S3Compatible.refuse("files", if is_lacking { Refusal::Unsupported("no such setting") } else { Refusal::State("access denied") });
    let is_needed = match field {
        0 => {
            observed.access = Err(failure);
            readable.policy = None;
            spec.public || !is_lacking
        }
        1 => {
            observed.public_access_block = Err(failure);
            spec.public && !is_lacking && held.switch.is_none()
        }
        2 => {
            observed.versioning = Err(failure);
            spec.versioned.is_some() || spec.append_only && held.lock.is_none() && !is_lacking
        }
        3 => {
            observed.lifecycle = Err(failure);
            spec.expiration_days.is_some()
        }
        4 => {
            observed.object_lock = Err(failure);
            readable.lock = None;
            spec.append_only
        }
        5 => {
            observed.cors = Err(failure);
            !spec.origins.is_empty()
        }
        _ => {
            observed.retained = Err(failure);
            spec.append_only
        }
    };
    let changes = observed.changes("files", Some(&spec), Provider::S3Compatible);
    let is_refused = is_needed || readable.contradicts(&spec, Provider::S3Compatible);
    prop_assert_eq!(changes.is_err(), is_refused, "{:?} is refused for a setting it needs, and for readers it cannot tell", spec);
    let is_overwritten = changes.unwrap_or_default().iter().any(|change| match change {
        BucketChange::SetPublic(_) => field == 0,
        BucketChange::PutVersioning(_) => field == 2,
        BucketChange::Expire { .. } => field == 3,
        BucketChange::PutObjectLock { .. } => field == 4,
        BucketChange::AllowOrigins(_) => field == 5,
        BucketChange::RetainVersions { .. } => field == 6,
    });
    prop_assert!(!is_overwritten, "the unread setting is written");
}
