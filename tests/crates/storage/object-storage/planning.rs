use core::num::NonZero;

use aws_sdk_iam::types::StatusType;
use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::types::builders::LifecycleRuleBuilder;
use aws_sdk_s3::types::{
    BucketVersioningStatus, DefaultRetention, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, NoncurrentVersionExpiration, ObjectLockConfiguration, ObjectLockEnabled,
    ObjectLockRetentionMode, ObjectLockRule, PublicAccessBlockConfiguration,
};
use proptest::collection::btree_map;
use proptest::prelude::*;
use proptest::sample::{select, subsequence};
use proptest::{option, property_test};
use serde_json::{Value, json};
use zirbana_accounts::{Provider, Refusal};
use zirbana_object_storage::buckets::access::Access;
use zirbana_object_storage::buckets::{Bucket, BucketChange, BucketSpec};
use zirbana_object_storage::seaweedfs::{Grant, Identity, Tenancy, Tenant, TenantChange};

// --- [VALUES] --------------------------------------------------------------------------

const TENANCY: Tenancy<'static> = Tenancy { user: "shop", bucket: "files" };
const KEY: &str = "current";
const LONGEST: u32 = 36_500;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Settings {
    switch: Option<bool>,
    policy: Option<Value>,
    block: Option<PublicAccessBlockConfiguration>,
    versioning: Option<BucketVersioningStatus>,
    lifecycle: Option<GetBucketLifecycleConfigurationOutput>,
    lock: Option<ObjectLockConfiguration>,
    retained_days: Option<u32>,
}

#[derive(Debug, Clone)]
struct Held {
    bucket: Option<Settings>,
    user: Option<Identity>,
    is_confirmed: bool,
}

impl Settings {
    fn retention(&self) -> Option<&DefaultRetention> { self.lock.as_ref()?.rule()?.default_retention() }

    fn held_days(&self) -> Option<i32> { self.retention().and_then(|held| held.days().or_else(|| held.years().map(|years| years * 365))) }

    fn statements(&self) -> Vec<&Value> {
        let listed = self.policy.iter().filter_map(|policy| policy.get("Statement")).flat_map(|field| field.as_array().map_or_else(|| core::slice::from_ref(field), Vec::as_slice));
        listed.filter(|statement| statement.get("Sid").is_none_or(|sid| sid != "PublicRead")).collect()
    }

    fn owns_access(&self) -> bool { self.policy.as_ref().is_some_and(|policy| policy.to_string().contains("PublicRead")) }

    fn states(&self, sid: &str) -> bool { self.statements().iter().any(|statement| statement.get("Sid").is_some_and(|held| held == sid)) }

    fn contradicts(&self, spec: BucketSpec) -> bool {
        let is_unversioned = self.lock.is_some() && !spec.append_only && spec.versioned == Some(false);
        is_unversioned || self.states("ForeignRead") || self.states("ForeignDenial") && spec.public || spec.expiration_days.is_some_and(|days| i32::try_from(days.get()).is_err())
    }

    fn rules(&self, is_owned: bool) -> Vec<&LifecycleRule> {
        self.lifecycle.iter().flat_map(GetBucketLifecycleConfigurationOutput::rules).filter(|rule| (rule.id() == Some("expiration")) == is_owned).collect()
    }

    fn observed(&self) -> Bucket {
        let Self { switch, policy, block, versioning, lifecycle, lock, retained_days } = self.clone();
        Bucket {
            access: Ok(switch.map_or(Access::Policy(policy), Access::Switch)),
            public_access_block: Ok(block),
            versioning: Ok(versioning),
            lifecycle: Ok(lifecycle),
            object_lock: Ok(lock),
            retained_days: Ok(retained_days),
            ..
        }
    }

    fn accept(&mut self, change: BucketChange) {
        match change {
            BucketChange::PutPublicAccessBlock(block) => self.block = Some(block),
            BucketChange::PutPolicy(policy) => {
                let is_blocked = self.block.as_ref().is_some_and(|block| block.block_public_policy == Some(true));
                assert!(!is_blocked || self.states("ForeignRead") || !Access::Policy(policy.clone()).is_public(), "the store refuses a public policy behind its block");
                self.policy = policy;
            }
            BucketChange::SetPublic(is_public) => assert!(self.switch.replace(is_public).is_some(), "the store has no such switch"),
            BucketChange::PutVersioning(status) => {
                assert!(self.lock.is_none() || status == BucketVersioningStatus::Enabled, "the store refuses to suspend the versions of a locked bucket");
                self.versioning = Some(status);
            }
            BucketChange::PutObjectLock { retention_days } => {
                assert_eq!(self.versioning, Some(BucketVersioningStatus::Enabled), "the store locks versions alone");
                let mode = self.retention().and_then(DefaultRetention::mode).cloned().unwrap_or(ObjectLockRetentionMode::Governance);
                self.lock = Some(locked(retention_days.map(|days| DefaultRetention::builder().mode(mode).days(days.cast_signed()).build())));
                self.retained_days = None;
            }
            BucketChange::RetainVersions { days } => {
                assert!(self.held_days().is_some(), "older versions follow an active rule");
                self.retained_days = Some(days);
            }
            BucketChange::PutLifecycle(stated) => self.lifecycle = stated,
        }
    }
}

impl Held {
    fn plan(&self, desired: Option<Grant<'_>>) -> Result<Vec<TenantChange>, TestCaseError> {
        let tenant = Tenant { bucket: self.bucket.as_ref().map(Settings::observed), user: self.user.clone() };
        tenant.plan(TENANCY, desired).map_err(|refused| TestCaseError::fail(format!("{refused:?}")))
    }

    fn active(&self) -> Vec<&str> { self.user.iter().flat_map(|user| &user.keys).filter(|(_, status)| **status == StatusType::Active).map(|(key, _)| key.as_str()).collect() }

    fn grants(&self, action: &str) -> bool {
        let policy = self.user.as_ref().and_then(|user| user.policy.as_ref());
        let is_listed = |field: &str, wanted: &str| policy.and_then(|policy| policy.get("Statement")?.get(0)?.get(field)?.as_array()).is_some_and(|held| held.iter().any(|item| item == wanted));
        is_listed("Action", action) && is_listed("Resource", "arn:aws:s3:::files/*")
    }

    fn accept(&mut self, change: TenantChange) {
        let set = |user: &mut Option<Identity>, key: String, status| user.as_mut().and_then(|user| user.keys.insert(key, status));
        match change {
            TenantChange::CreateBucket { .. } => assert!(self.bucket.replace(Settings::default()).is_none(), "the bucket was there"),
            TenantChange::ChangeBucket { change, .. } => self.bucket.get_or_insert_default().accept(change),
            TenantChange::CreateUser { .. } => assert!(self.user.replace(Identity::default()).is_none(), "the user was there"),
            TenantChange::CreateAccessKey { .. } => assert_eq!(set(&mut self.user, KEY.to_owned(), StatusType::Active), None, "the key was there"),
            TenantChange::UpdateAccessKey { key: named, status, .. } => assert!(set(&mut self.user, named, status).is_some(), "the key was missing"),
            TenantChange::PutUserPolicy { policy, .. } => assert!(self.user.as_mut().map(|user| user.policy = Some(policy)).is_some(), "a policy belongs to a user"),
            TenantChange::ConfirmAccess { .. } => {
                assert!(self.active().contains(&KEY) && self.grants("s3:ListBucket"), "the new key cannot list the bucket yet");
                self.is_confirmed = true;
            }
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn locked(retention: Option<DefaultRetention>) -> ObjectLockConfiguration {
    let rule = retention.map(|retention| ObjectLockRule::builder().default_retention(retention).build());
    ObjectLockConfiguration::builder().object_lock_enabled(ObjectLockEnabled::Enabled).set_rule(rule).build()
}

fn rule(id: &str, prefix: &str) -> LifecycleRuleBuilder { LifecycleRule::builder().id(id).status(ExpirationStatus::Enabled).filter(LifecycleRuleFilter::builder().prefix(prefix).build()) }

fn policies() -> impl Strategy<Value = Option<Value>> {
    let statement = |sid: &str, effect: &str, principal: Value, prefix: &str| json!({ "Sid": sid, "Effect": effect, "Principal": principal, "Action": "s3:GetObject", "Resource": format!("arn:aws:s3:::files/{prefix}*") });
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

fn versions() -> impl Strategy<Value = (Option<BucketVersioningStatus>, Option<ObjectLockConfiguration>, Option<u32>)> {
    let retention = (select(vec![ObjectLockRetentionMode::Governance, ObjectLockRetentionMode::Compliance]), prop_oneof![Just((Some(30), None)), Just((None, Some(1)))])
        .prop_map(|(mode, (days, years))| DefaultRetention::builder().mode(mode).set_days(days).set_years(years).build());
    prop_oneof![
        select(vec![None, Some(BucketVersioningStatus::Suspended), Some(BucketVersioningStatus::Enabled)]).prop_map(|status| (status, None, None)),
        (option::of(retention), option::of(Just(30))).prop_map(|(retention, retained)| (Some(BucketVersioningStatus::Enabled), Some(locked(retention)), retained)),
    ]
}

fn settings() -> impl Strategy<Value = Settings> {
    let blocks = (any::<bool>(), any::<bool>())
        .prop_map(|(policy, public)| PublicAccessBlockConfiguration::builder().block_public_acls(true).block_public_policy(policy).restrict_public_buckets(public).build());
    let access = prop_oneof![4 => (policies(), option::of(blocks)).prop_map(|(policy, block)| (None, policy, block)), 1 => any::<bool>().prop_map(|is_public| (Some(is_public), None, None))];
    (access, versions(), lifecycles()).prop_map(|((switch, policy, block), (versioning, lock, retained_days), lifecycle)| Settings {
        switch,
        policy,
        block,
        versioning,
        lifecycle,
        lock,
        retained_days,
    })
}

fn tenants() -> impl Strategy<Value = Held> {
    let status = select(vec![StatusType::Active, StatusType::Inactive]);
    let policy = select(vec![None, Some(json!({ "Statement": [{ "Action": ["s3:GetObject"], "Resource": ["arn:aws:s3:::other/*"] }] }))]);
    let user = (btree_map(select(vec![KEY, "old", "older"]).prop_map(str::to_owned), status, 0..=3), policy).prop_map(|(keys, policy)| Identity { keys, policy });
    (option::of(settings()), option::of(user)).prop_map(|(bucket, user)| Held { bucket, user, is_confirmed: false })
}

fn specs() -> impl Strategy<Value = BucketSpec> {
    let days = option::of(select(vec![1, 30, 366, LONGEST, LONGEST + 1, u32::MAX]).prop_filter_map("a day", NonZero::new));
    (any::<bool>(), select(vec![None, Some(true), Some(false)]), days, any::<bool>()).prop_map(|(public, versioned, expiration_days, append_only)| BucketSpec {
        public,
        versioned,
        expiration_days,
        append_only,
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_plan_stopped_after_any_change_is_finished_by_the_next_one(
    #[strategy = tenants()] first: Held,
    #[strategy = option::of((specs(), any::<bool>()))] stated: Option<(BucketSpec, bool)>,
    #[strategy = option::of(0..12_usize)] stop: Option<usize>,
) {
    let desired = stated.map(|(spec, is_read)| Grant { key: KEY, spec, is_read });
    let contradicts = desired.is_some_and(|grant| !grant.is_read && first.bucket.clone().unwrap_or_default().contradicts(grant.spec));
    prop_assert_eq!(first.plan(desired).is_err(), contradicts, "a plan the store or another owner rules out is refused as a whole");
    if contradicts {
        return Ok(());
    }
    let mut held = first.clone();
    for limit in stop.into_iter().chain([usize::MAX]) {
        held.is_confirmed = false;
        for change in held.plan(desired)?.into_iter().take(limit) {
            let is_retired = matches!(change, TenantChange::UpdateAccessKey { status: StatusType::Inactive, .. });
            prop_assert!(desired.is_none() || !is_retired || held.is_confirmed, "{:?} goes before the new key was seen to work", change);
            held.accept(change);
        }
    }
    prop_assert_eq!(held.plan(desired)?, [], "nothing is left to change");

    let changes_bucket = desired.is_none_or(|grant| !grant.is_read);
    prop_assert_eq!(held.active(), desired.map_or_else(Vec::new, |_| vec![KEY]));
    prop_assert!(desired.is_none_or(|grant| held.grants("s3:PutObject") && held.grants("s3:DeleteObject") != grant.spec.append_only));
    let (Some(bucket), spec) = (&held.bucket, desired.map_or_default(|grant| grant.spec)) else {
        prop_assert!(!changes_bucket || desired.is_none());
        return Ok(());
    };
    let before = first.bucket.unwrap_or_default();
    prop_assert_eq!((bucket.statements(), bucket.rules(false)), (before.statements(), before.rules(false)), "settings of others stay");
    if changes_bucket {
        let expiry = bucket.rules(true).iter().filter_map(|rule| rule.expiration()?.days()).collect::<Vec<_>>();
        prop_assert!(bucket.states("ForeignRead") || bucket.observed().is_public() == Some(spec.public), "public access is as stated");
        prop_assert_eq!(&expiry, &spec.expiration_days.map(|days| days.get().cast_signed()).into_iter().collect::<Vec<_>>());
        let replaced = bucket.rules(true).iter().filter_map(|rule| rule.noncurrent_version_expiration()?.noncurrent_days()).collect::<Vec<_>>();
        prop_assert!(bucket.versioning.is_none() || expiry.is_empty() || !replaced.is_empty(), "replaced versions of a bucket that expires stay for good");
        let wanted = spec.expiration_days.map_or(LONGEST, |days| days.get().min(LONGEST)).cast_signed();
        let is_kept = bucket.versioning == Some(BucketVersioningStatus::Enabled) && bucket.held_days() >= Some(wanted) && bucket.retained_days == Some(wanted.cast_unsigned());
        prop_assert!(!spec.append_only || is_kept, "a locked bucket keeps every version for {} days", wanted);
        prop_assert!(spec.versioned != Some(true) || replaced.first() == expiry.first(), "asked to keep versions, replaced ones leave after {:?} days", replaced);
        let is_foreign = before.retention().is_some() && before.retained_days.is_none();
        prop_assert!(spec.append_only || !is_foreign || bucket.lock == before.lock, "the lock of others stays");
        let is_open = bucket.block.as_ref().is_some_and(|block| (block.block_public_policy, block.restrict_public_buckets) != (Some(true), Some(true)));
        let was_opened = before.owns_access() && !spec.public && !bucket.states("ForeignRead");
        prop_assert!(!was_opened || !is_open, "the block that public access opened closes with it");
        let is_compliant = before.retention().and_then(DefaultRetention::mode) == Some(&ObjectLockRetentionMode::Compliance);
        prop_assert!(!is_compliant || bucket.held_days() >= before.held_days(), "a compliance rule never gets shorter");
    }
}

#[property_test]
fn a_setting_nobody_could_read_is_neither_guessed_nor_overwritten(
    #[strategy = settings()] held: Settings,
    #[strategy = specs()] spec: BucketSpec,
    #[strategy = 0..6_usize] field: usize,
    is_lacking: bool,
) {
    let mut observed = held.observed();
    let failure = Provider::S3Compatible.refuse("files", if is_lacking { Refusal::Unsupported("no such setting") } else { Refusal::State("access denied") });
    let is_needed = match field {
        0 => {
            observed.access = Err(failure);
            spec.public
        }
        1 => {
            observed.public_access_block = Err(failure);
            spec.public && !is_lacking && held.switch.is_none()
        }
        2 => {
            observed.versioning = Err(failure);
            spec.versioned.is_some()
        }
        3 => {
            observed.lifecycle = Err(failure);
            spec.expiration_days.is_some()
        }
        4 => {
            observed.object_lock = Err(failure);
            spec.append_only
        }
        _ => {
            observed.retained_days = Err(failure);
            spec.append_only
        }
    };
    let changes = observed.changes("files", Some(spec), Provider::S3Compatible);
    prop_assert!(!is_needed || changes.is_err(), "{:?} needs the missing setting", spec);
    let is_overwritten = changes.unwrap_or_default().iter().any(|change| match change {
        BucketChange::SetPublic(_) | BucketChange::PutPolicy(_) => field == 0,
        BucketChange::PutPublicAccessBlock(_) => field == 1,
        BucketChange::PutVersioning(_) => field == 2,
        BucketChange::PutLifecycle(_) => field == 3,
        BucketChange::PutObjectLock { .. } => field == 4,
        BucketChange::RetainVersions { .. } => field == 5,
    });
    prop_assert!(!is_overwritten, "the unread setting is written");
}
