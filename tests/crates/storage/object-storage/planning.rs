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
use zirbana_accounts::{Provider, ProviderError, Refusal};
use zirbana_object_storage::AccessKey;
use zirbana_object_storage::buckets::access::{Access, public_policies, public_read};
use zirbana_object_storage::buckets::lifecycle::expiring;
use zirbana_object_storage::buckets::{Bucket, BucketChange, BucketSpec, Retained};
use zirbana_object_storage::seaweedfs::{Grant, Identity, Tenancy, Tenant, TenantChange};

// --- [VALUES] --------------------------------------------------------------------------

const TENANCY: Tenancy<'static> = Tenancy { user: "shop", bucket: "files" };
const KEY: &str = "current";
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
    lock: Option<ObjectLockConfiguration>,
    retained: Retained,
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

    fn owns_retention(&self) -> bool {
        let is_governed = self.retention().and_then(DefaultRetention::mode) == Some(&ObjectLockRetentionMode::Governance);
        is_governed && self.retained.default_days.is_some() && self.retained.default_days.map(u32::cast_signed) == self.retention().and_then(DefaultRetention::days)
    }

    fn is_kept_for(&self, days: u32) -> bool { self.versioning == Some(BucketVersioningStatus::Enabled) && self.held_days() >= Some(days.cast_signed()) && self.retained.days == Some(days) }

    fn statements(&self) -> Vec<&Value> {
        let listed = self.policy.iter().filter_map(|policy| policy.get("Statement")).flat_map(|field| field.as_array().map_or_else(|| core::slice::from_ref(field), Vec::as_slice));
        listed.filter(|statement| statement.get("Sid").is_none_or(|sid| sid != "PublicRead")).collect()
    }

    fn owns_access(&self) -> bool { self.policy.as_ref().is_some_and(|policy| policy.to_string().contains("PublicRead")) }

    fn states(&self, sid: &str) -> bool { self.statements().iter().any(|statement| statement.get("Sid").is_some_and(|held| held == sid)) }

    fn contradicts(&self, spec: BucketSpec, provider: Provider) -> bool {
        let is_unversioned = (self.lock.is_some() || provider == Provider::Backblaze) && !spec.append_only && spec.versioned == Some(false);
        is_unversioned || self.states("ForeignRead") || self.states("ForeignDenial") && spec.public || spec.expiration_days.is_some_and(|days| i32::try_from(days.get()).is_err())
    }

    fn rules(&self, is_owned: bool) -> Vec<&LifecycleRule> {
        self.lifecycle.iter().flat_map(GetBucketLifecycleConfigurationOutput::rules).filter(|rule| (rule.id() == Some("expiration")) == is_owned).collect()
    }

    fn observed(&self) -> Bucket {
        let Self { switch, policy, block, versioning, lifecycle, lock, retained } = self.clone();
        let access = Ok(switch.map_or(Access::Policy(policy), Access::Switch));
        Bucket { access, public_access_block: Ok(block), versioning: Ok(versioning), lifecycle: Ok(lifecycle), object_lock: Ok(lock), retained: Ok(retained), .. }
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
                self.lock = Some(locked(Some(DefaultRetention::builder().mode(mode).days(days.cast_signed()).build())));
                self.retained = Retained { default_days: is_ours.then_some(days), ..Retained::default() };
            }
            BucketChange::RetainVersions { days } => {
                assert!(self.held_days() >= Some(days.cast_signed()), "older versions follow an active rule");
                self.retained.days = Some(days);
            }
            BucketChange::Expire { days, replaced_days } => {
                let merged = expiring(self.lifecycle.as_ref(), days, replaced_days, provider)?;
                self.lifecycle = merged.or_else(|| self.lifecycle.take()).filter(|held| !held.rules().is_empty());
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
            TenantChange::DeleteAccessKey(id) => assert!(self.user.as_mut().and_then(|user| user.keys.remove(&id)).is_some(), "the key was missing"),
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

fn versions() -> impl Strategy<Value = (Option<BucketVersioningStatus>, Option<ObjectLockConfiguration>, Retained)> {
    let retention = (select(vec![ObjectLockRetentionMode::Governance, ObjectLockRetentionMode::Compliance]), prop_oneof![Just((Some(30), None)), Just((None, Some(1)))])
        .prop_map(|(mode, (days, years))| DefaultRetention::builder().mode(mode).set_days(days).set_years(years).build());
    let retained = (option::of(Just(30)), option::of(Just(30))).prop_map(|(default_days, days)| Retained { default_days, days, uploads_until: None });
    prop_oneof![
        select(vec![None, Some(BucketVersioningStatus::Suspended), Some(BucketVersioningStatus::Enabled)]).prop_map(|status| (status, None, Retained::default())),
        (option::of(retention), retained).prop_map(|(retention, retained)| (Some(BucketVersioningStatus::Enabled), Some(locked(retention)), retained)),
    ]
}

fn settings() -> impl Strategy<Value = Settings> {
    let blocks = (any::<bool>(), any::<bool>())
        .prop_map(|(policy, public)| PublicAccessBlockConfiguration::builder().block_public_acls(true).block_public_policy(policy).restrict_public_buckets(public).build());
    let access = prop_oneof![4 => (policies(), option::of(blocks)).prop_map(|(policy, block)| (None, policy, block)), 1 => any::<bool>().prop_map(|is_public| (Some(is_public), None, None))];
    (access, versions(), lifecycles()).prop_map(|((switch, policy, block), (versioning, lock, retained), lifecycle)| Settings { switch, policy, block, versioning, lifecycle, lock, retained })
}

fn tenants() -> impl Strategy<Value = Held> {
    let status = select(vec![StatusType::Active, StatusType::Inactive]);
    let policy = select(vec![None, Some(json!({ "Statement": [{ "Action": ["s3:GetObject"], "Resource": ["arn:aws:s3:::other/*"] }] }))]);
    let user = (btree_map(select(vec![KEY, "old", "older"]).prop_map(str::to_owned), status, 0..=3), policy).prop_map(|(keys, policy)| Identity { keys, policy });
    (option::of(settings()), option::of(user)).prop_map(|(bucket, user)| Held { bucket, user, is_confirmed: false })
}

fn specs() -> impl Strategy<Value = BucketSpec> {
    let days = option::of(select(vec![1, 30, 366, LONGEST_ON_BACKBLAZE + 1, LONGEST, LONGEST + 1, u32::MAX]).prop_filter_map("a day", NonZero::new));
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
    #[strategy = option::of(Just("old"))] former: Option<&'static str>,
    #[strategy = option::of(0..12_usize)] stop: Option<usize>,
) {
    let desired = stated.map(|(spec, is_read)| Grant { key: AccessKey { id: KEY, secret: "secret", session_token: None }, former, spec, is_read });
    let contradicts = desired.is_some_and(|grant| !grant.is_read && first.bucket.clone().unwrap_or_default().contradicts(grant.spec, Provider::S3Compatible));
    prop_assert_eq!(first.plan(desired).is_err(), contradicts, "a plan the store or another owner rules out is refused as a whole");
    if contradicts {
        return Ok(());
    }
    let mut held = first.clone();
    for limit in stop.into_iter().chain([usize::MAX]) {
        held.is_confirmed = false;
        for change in held.plan(desired)?.into_iter().take(limit) {
            let is_retired = matches!(change, TenantChange::DeleteAccessKey(_));
            prop_assert!(desired.is_none() || !is_retired || held.is_confirmed, "{:?} goes before the new key was seen to work", change);
            held.accept(change).map_err(|failure| TestCaseError::fail(failure.to_string()))?;
        }
    }
    prop_assert_eq!(held.plan(desired)?, [], "nothing is left to change");

    let changes_bucket = desired.is_none_or(|grant| !grant.is_read);
    let keys = held.user.iter().flat_map(|user| user.keys.keys().map(String::as_str)).filter(|key| Some(*key) != former).collect::<Vec<_>>();
    prop_assert_eq!(keys, desired.map_or_else(Vec::new, |_| vec![KEY]), "the stated key and the former one are left");
    prop_assert!(held.user.is_none() == desired.is_none() && desired.is_none_or(|_| held.active().contains(&KEY)), "the stated key opens the bucket");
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
        let wanted = spec.expiration_days.map_or(LONGEST, |days| days.get().min(LONGEST));
        prop_assert!(!spec.append_only || bucket.is_kept_for(wanted), "a locked bucket keeps every version for {} days", wanted);
        prop_assert!(spec.versioned != Some(true) || replaced.first() == expiry.first(), "asked to keep versions, replaced ones leave after {:?} days", replaced);
        let is_foreign = before.retention().is_some() && !before.owns_retention();
        prop_assert!(spec.append_only || !is_foreign || bucket.lock == before.lock, "the lock of others stays");
        prop_assert!(!is_foreign || bucket.held_days() >= before.held_days(), "the lock of others never gets shorter");
        let is_open = bucket.block.as_ref().is_some_and(|block| (block.block_public_policy, block.restrict_public_buckets) != (Some(true), Some(true)));
        let was_opened = before.owns_access() && !spec.public && !bucket.states("ForeignRead");
        prop_assert!(!was_opened || !is_open, "the block that public access opened closes with it");
        let is_compliant = before.retention().and_then(DefaultRetention::mode) == Some(&ObjectLockRetentionMode::Compliance);
        prop_assert!(!is_compliant || bucket.held_days() >= before.held_days(), "a compliance rule never gets shorter");
    }
}

#[property_test]
fn a_store_that_keeps_every_version_locks_for_as_long_as_it_can(#[strategy = settings()] held: Settings, #[strategy = specs()] spec: BucketSpec) {
    let mut bucket = Settings { versioning: Some(BucketVersioningStatus::Enabled), ..held };
    let plan = |current: &Settings| current.observed().changes("files", Some(spec), Provider::Backblaze);
    let planned = plan(&bucket);
    prop_assert_eq!(planned.is_err(), bucket.contradicts(spec, Provider::Backblaze), "{:?} is refused before anything is written", spec);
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
    #[strategy = 0..6_usize] field: usize,
    is_lacking: bool,
) {
    let (mut observed, mut readable) = (held.observed(), held.clone());
    let failure = Provider::S3Compatible.refuse("files", if is_lacking { Refusal::Unsupported("no such setting") } else { Refusal::State("access denied") });
    let is_needed = match field {
        0 => {
            observed.access = Err(failure);
            readable.policy = None;
            spec.public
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
        _ => {
            observed.retained = Err(failure);
            spec.append_only
        }
    };
    let changes = observed.changes("files", Some(spec), Provider::S3Compatible);
    let is_refused = is_needed || readable.contradicts(spec, Provider::S3Compatible);
    prop_assert_eq!(changes.is_err(), is_refused, "{:?} is refused for the missing setting only when it needs that setting", spec);
    let is_overwritten = changes.unwrap_or_default().iter().any(|change| match change {
        BucketChange::SetPublic(_) => field == 0,
        BucketChange::PutVersioning(_) => field == 2,
        BucketChange::Expire { .. } => field == 3,
        BucketChange::PutObjectLock { .. } => field == 4,
        BucketChange::RetainVersions { .. } => field == 5,
    });
    prop_assert!(!is_overwritten, "the unread setting is written");
}
