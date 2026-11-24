//! Vendor values and the account: what a writer states under `account`, as a machine's `capacity`, and under an environment's `forms`, `members`, and `backup`
//! decodes into the model unchanged, a value outside the forms of its slot is refused at its path, and check refuses a domain stated twice and a vendor value
//! with no secret store.

use core::iter;

use nonempty_collections::nebts;
use proptest::collection::vec;
use proptest::strategy::Strategy as _;
use proptest::{prop_assert_eq, proptest};
use rstest::rstest;
use zirbana_document::{Account, Bucket, Capacity, Document, DocumentError, Form, Member, Network, Repository, Secrets, Zone};
use zirbana_providers::{backblaze, cloudflare, doppler, github, hetzner};
use zirbana_types::{By, Field, Kind, Refusal, Rule, Subject, ZoneId};

use crate::document::{assert_refusals, checked, golden, thing};

/// The secret store of every document here but those check refuses for its absence (decision 162).
const SECRETS: &str = r#""secrets":{"doppler.project":{"name":"studio"}}"#;

/// The store of state of every document with an environment, since check refuses an environment with machines and no `store` (decision 162).
const STORE: &str = r#""store":{"backblaze.b2":{"bucket":"studio-state"}}"#;

/// The least environment that decodes: its identity alone, since an environment can hold no machine (decision 166).
const ENVIRONMENT: &str = r#"{"id":"environment:production"}"#;

/// What this slice reads of one environment: the capacity of each machine, its forms, its members, and its backup.
type Stated = (Vec<Capacity>, Vec<Form>, Vec<Member>, Option<Bucket>);

/// A document of backend `studio` holding these fields beside its schema and name.
fn backend(fields: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio",{fields}}}"#) }

/// A document whose `account` is this object, with no environment.
fn with_account(account: &str) -> String { backend(&format!(r#""account":{account}"#)) }

/// A document whose `account` holds this field beside its secret store.
fn in_account(field: &str, value: &str) -> String { with_account(&format!(r#"{{{SECRETS},"{field}":{value}}}"#)) }

/// A document whose account holds its secret store and its store of state, and whose one environment is this object.
fn with_environment(environment: &str) -> String { backend(&format!(r#""account":{{{SECRETS},{STORE}}},"environments":[{environment}]"#)) }

/// A document with no account, whose one environment is this object.
fn unsecured(environment: &str) -> String { backend(&format!(r#""environments":[{environment}]"#)) }

/// A document whose one environment `production` holds this field beside its identity.
fn in_environment(field: &str, value: &str) -> String { with_environment(&format!(r#"{{"id":"environment:production","{field}":{value}}}"#)) }

/// A document whose one environment holds one machine `web` of this capacity.
fn in_capacity(capacity: &str) -> String { in_environment("machines", &format!(r#"[{{"id":"machine:web","capacity":{capacity}}}]"#)) }

/// Asserts that a document's text is refused at the path of these segments, compared one at a time since a tag holds a `.` of its own.
#[track_caller]
fn assert_refused_at<'path>(text: &str, path: impl IntoIterator<Item = &'path str>, context: &str) {
    let (refused, path) = (&golden(text), path.into_iter().collect::<Vec<_>>());
    assert!(
        matches!(refused, Err(DocumentError::Shape(error)) if error.path().iter().map(ToString::to_string).eq(path.iter().copied())),
        "{context}: {text}\n  got:  {refused:?}\n  want: refused at {path:?}"
    );
}

/// The account and what this slice reads of each environment of a decoded document.
fn stated(document: Document) -> (Option<Account>, Vec<Stated>) {
    let environments =
        document.environments.into_iter().map(|environment| (environment.machines.into_iter().map(|machine| machine.capacity).collect(), environment.forms, environment.members, environment.backup));
    (document.account, environments.collect())
}

/// The account of a document whose `account` holds this field beside its secret store.
fn stated_account(field: &str, value: &str) -> Result<Option<Account>, DocumentError> { golden(&in_account(field, value)).map(|document| document.account) }

/// What this slice reads of each environment of a document's text.
fn stated_environments(text: &str) -> Result<Vec<Stated>, DocumentError> { golden(text).map(|document| stated(document).1) }

/// A document whose account holds this store of state beside its secret store, and the path of `store`.
fn in_store(bucket: &str) -> (String, &'static [&'static str]) { (in_account("store", bucket), &["account", "store"]) }

/// A document whose one environment holds this backup, and the path of `backup`.
fn in_backup(bucket: &str) -> (String, &'static [&'static str]) { (in_environment("backup", bucket), &["environments", "[0]", "backup"]) }

// --- [GOLDEN]

#[test]
fn vendor_values_of_their_required_fields_alone_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let account = Account {
        zones: vec![Zone::Cloudflare(cloudflare::Zone { id: "zone:example.com".parse()? })],
        network: Some(Network::Tailscale),
        secrets: Some(Secrets::Doppler(doppler::Project { name: "studio".to_owned() })),
        store: Some(Bucket::Backblaze(backblaze::B2 { bucket: "studio-state".to_owned() })),
        ..
    };
    let environments = vec![(
        vec![Capacity::Hetzner(hetzner::Server { size: "<plan>".to_owned(), region: None })],
        vec![Form::Cloudflare],
        vec![Member::Rustfs],
        Some(Bucket::Backblaze(backblaze::B2 { bucket: "studio-backup".to_owned() })),
    )];
    let document = golden(include_str!("../fixtures/vendors-bare/document.json"))?;
    assert_eq!(stated(document), (Some(account), environments), "the sketches of `SHAPE.md` sections 03.1 and 03.2, each value with only the fields its builder requires");
    Ok(())
}

#[test]
fn vendor_values_with_every_field_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let account = Account {
        repository: Some(Repository::Github(github::Repository { visibility: Some(github::Visibility::Private), merge: Some(github::Merge::Rebase) })),
        zones: vec![Zone::Cloudflare(cloudflare::Zone { id: "zone:example.com".parse()? }), Zone::Cloudflare(cloudflare::Zone { id: "zone:docs.example.org".parse()? })],
        network: Some(Network::Tailscale),
        secrets: Some(Secrets::Doppler(doppler::Project { name: "studio".to_owned() })),
        store: Some(Bucket::Cloudflare(cloudflare::R2 { bucket: "studio-state".to_owned() })),
    };
    let environments = vec![(
        vec![Capacity::Hetzner(hetzner::Server { size: "<plan>".to_owned(), region: Some("<region>".to_owned()) })],
        vec![Form::Backblaze],
        vec![Member::Rustfs],
        Some(Bucket::Cloudflare(cloudflare::R2 { bucket: "studio-backup".to_owned() })),
    )];
    let document = golden(include_str!("../fixtures/vendors-full/document.json"))?;
    assert_eq!(stated(document), (Some(account), environments), "every field of every vendor value of `SHAPE.md` sections 03.1 and 03.2 stated");
    Ok(())
}

// --- [ACCEPTED]

#[test]
fn backend_stating_no_account_decodes_with_none() -> Result<(), DocumentError> {
    assert_eq!(golden(r#"{"schema":"<version>","backend":"studio"}"#)?.account, None, "`SHAPE.md` section 03.1: a backend with `local` alone needs no account");
    Ok(())
}

#[test]
fn account_stating_no_field_decodes_with_none_of_them() -> Result<(), DocumentError> {
    assert_eq!(golden(&with_account("{}"))?.account, Some(Account { .. }), "decision [179]: every field of `account` is optional");
    Ok(())
}

#[rstest]
#[case::no_option(r#"{"github.repository":{}}"#, github::Repository { visibility: None, merge: None })]
#[case::public(r#"{"github.repository":{"visibility":"public"}}"#, github::Repository { visibility: Some(github::Visibility::Public), merge: None })]
#[case::internal(r#"{"github.repository":{"visibility":"internal"}}"#, github::Repository { visibility: Some(github::Visibility::Internal), merge: None })]
#[case::merge_commits(r#"{"github.repository":{"merge":"merge"}}"#, github::Repository { visibility: None, merge: Some(github::Merge::Merge) })]
#[case::squash(r#"{"github.repository":{"merge":"squash"}}"#, github::Repository { visibility: None, merge: Some(github::Merge::Squash) })]
fn stated_repository_decodes_as_written(#[case] repository: &str, #[case] want: github::Repository) -> Result<(), DocumentError> {
    // Decision [189] gives GitHub's words, rule [08] of `SHAPE.md` section 02 a default to each, and `postgres()` the record of no field a builder of optional fields
    // prints; `private` with `rebase` is the full golden's.
    assert_eq!(stated_account("repository", repository)?.and_then(|account| account.repository), Some(Repository::Github(want)), "repository: {repository}");
    Ok(())
}

#[rstest]
#[case::zones(&in_account("zones", "[]"), &with_account(&format!("{{{SECRETS}}}")))]
#[case::forms(&in_environment("forms", "[]"), &with_environment(ENVIRONMENT))]
#[case::members(&in_environment("members", "[]"), &with_environment(ENVIRONMENT))]
fn empty_list_decodes_as_one_left_out(#[case] empty: &str, #[case] absent: &str) -> Result<(), DocumentError> {
    assert_eq!(golden(empty)?, golden(absent)?, "decision [373]: an empty list equals one left out where both mean none: {empty}");
    Ok(())
}

#[test]
fn two_forms_of_one_category_decode_for_the_resolver_to_refuse() -> Result<(), DocumentError> {
    assert_eq!(
        stated_environments(&in_environment("forms", r#"["backblaze.b2","cloudflare.r2"]"#))?,
        [(Vec::new(), vec![Form::Backblaze, Form::Cloudflare], Vec::new(), None)],
        "decision [164]: the resolver refuses two forms of one category, and decode holds both as written"
    );
    Ok(())
}

#[test]
fn environment_stating_no_form_member_or_backup_decodes_with_none() -> Result<(), DocumentError> {
    assert_eq!(
        stated_environments(&with_environment(ENVIRONMENT))?,
        [(Vec::new(), Vec::new(), Vec::new(), None)],
        "decision [99] and `DESIGN.md` section 03 row [05]: no form, no member, and no backup, with the catalog's defaults applied by the resolver"
    );
    Ok(())
}

#[rstest]
#[case::one_label("zone:example")]
#[case::label_of_one_letter("zone:a.b")]
#[case::last_label_of_63_characters(&format!("zone:example.{}", "a".repeat(63)))]
#[case::domain_of_253_characters(&format!("zone:{}", ["a".repeat(63), "a".repeat(63), "a".repeat(63), "a".repeat(61)].join(".")))]
fn zone_under_the_domain_rule_is_kept_as_written(#[case] zone: &str) -> Result<(), Refusal> {
    // Decision [142]: labels joined by `.`, each a lowercase letter or digit, then lowercase letters, digits, and inner hyphens, 63 characters at most, 253 in all,
    // the last row 63 + 63 + 63 + 61 + 3 dots = 253; decision [369] keeps one label and `a.b`, which Cloudflare refuses at planning. The properties below hold
    // every other domain under the rule.
    assert_eq!(zone.parse::<ZoneId>()?.to_string(), zone, "decisions [142] and [369]: zone: {zone:?}");
    Ok(())
}

// --- [REFUSED]

#[rstest]
#[case::capital_letter("zone:Example.com")]
#[case::empty_label("zone:example..com")]
#[case::leading_dot("zone:.example.com")]
#[case::trailing_dot("zone:example.com.")]
#[case::label_opening_with_a_hyphen("zone:-example.com")]
#[case::last_label_opening_with_a_hyphen("zone:example.-com")]
#[case::label_closing_with_a_hyphen("zone:example-.com")]
#[case::last_label_closing_with_a_hyphen("zone:example.com-")]
#[case::underscore("zone:exa_mple.com")]
#[case::leading_space(" zone:example.com")]
#[case::trailing_newline("zone:example.com\n")]
#[case::letter_outside_ascii("zone:bücher.example")]
#[case::no_domain("zone:")]
#[case::domain_without_its_kind("example.com")]
#[case::kind_of_a_machine("machine:example.com")]
#[case::kind_capitalized("Zone:example.com")]
#[case::another_separator("zone.example.com")]
#[case::empty("")]
#[case::first_label_of_64_characters(&format!("zone:{}.example", "a".repeat(64)))]
#[case::domain_of_254_characters(&format!("zone:{}", ["a".repeat(63), "a".repeat(63), "a".repeat(63), "a".repeat(62)].join(".")))]
fn zone_outside_the_domain_rule_is_refused_as_written(#[case] zone: &str) {
    // The last row is 63 + 63 + 63 + 62 + 3 dots = 254 characters, one past decision [142]'s 253; the properties below hold every other mark and every longer label.
    assert_eq!(zone.parse::<ZoneId>().map(|_| ()), Err(Refusal::Value { rule: Rule::Zone, found: zone.to_owned() }), "decision [142]: zone: {zone:?}");
}

#[rstest]
#[case::account_as_a_list(&with_account("[]"), &["account"])]
#[case::registry_before_the_cluster_step(&in_account("registry", "null"), &["account", "registry"])]
fn refused_account_is_named_by_its_path(#[case] document: &str, #[case] path: &[&str]) {
    // `null` passes any field typed `Option`, so the key itself is what is refused.
    assert_refused_at(document, path.iter().copied(), "decisions [179] and [180], `SHAPE.md` section 03.1");
}

#[rstest]
#[case::repository_as_its_builders_text(r#""github.repository""#, &["github.repository"])]
#[case::no_form("{}")]
#[case::tag_of_its_builder_alone(r#"{"repository":{}}"#)]
#[case::tag_of_its_vendor_alone(r#"{"github":{}}"#)]
#[case::module_and_builder_nested(r#"{"github":{"repository":{}}}"#)]
#[case::tag_capitalized(r#"{"Github.repository":{}}"#)]
#[case::two_forms(r#"{"github.repository":{},"backblaze.b2":{"bucket":"studio-state"}}"#)]
#[case::repository_as_a_list("[]")]
#[case::visibility_capitalized(r#"{"github.repository":{"visibility":"Public"}}"#, &["github.repository", "visibility"])]
#[case::visibility_with_a_trailing_space(r#"{"github.repository":{"visibility":"private "}}"#, &["github.repository", "visibility"])]
#[case::visibility_outside_githubs_words(r#"{"github.repository":{"visibility":"secret"}}"#, &["github.repository", "visibility"])]
#[case::visibility_of_empty_text(r#"{"github.repository":{"visibility":""}}"#, &["github.repository", "visibility"])]
#[case::visibility_of_a_merge_method(r#"{"github.repository":{"visibility":"squash"}}"#, &["github.repository", "visibility"])]
#[case::visibility_as_a_flag(r#"{"github.repository":{"visibility":true}}"#, &["github.repository", "visibility"])]
#[case::visibility_as_one_key_holding_null(r#"{"github.repository":{"visibility":{"public":null}}}"#, &["github.repository", "visibility"])]
#[case::merge_capitalized(r#"{"github.repository":{"merge":"Squash"}}"#, &["github.repository", "merge"])]
#[case::merge_with_a_trailing_newline(r#"{"github.repository":{"merge":"rebase\n"}}"#, &["github.repository", "merge"])]
#[case::merge_outside_githubs_words(r#"{"github.repository":{"merge":"fast-forward"}}"#, &["github.repository", "merge"])]
#[case::merge_of_a_visibility(r#"{"github.repository":{"merge":"public"}}"#, &["github.repository", "merge"])]
#[case::merge_of_empty_text(r#"{"github.repository":{"merge":""}}"#, &["github.repository", "merge"])]
#[case::merge_as_one_key_holding_null(r#"{"github.repository":{"merge":{"squash":null}}}"#, &["github.repository", "merge"])]
#[case::merge_of_two_methods(r#"{"github.repository":{"merge":["squash","rebase"]}}"#, &["github.repository", "merge"])]
#[case::name_of_the_repository(r#"{"github.repository":{"name":null}}"#, &["github.repository", "name"])]
#[case::private_flag(r#"{"github.repository":{"private":null}}"#, &["github.repository", "private"])]
fn refused_repository_is_named_by_its_path(#[case] repository: &str, #[case(default)] inside: &[&str]) {
    assert_refused_at(&in_account("repository", repository), iter::chain(["account", "repository"], inside.iter().copied()), "decisions [189] and [197], `SHAPE.md` section 03.1");
}

#[rstest]
#[case::zones_as_one_zone(r#"{"cloudflare.zone":{"id":"zone:example.com"}}"#)]
#[case::zones_as_null("null")]
#[case::zone_as_its_identity_alone(r#"["zone:example.com"]"#, &["[0]"])]
#[case::zone_as_its_builders_text(r#"["cloudflare.zone"]"#, &["[0]", "cloudflare.zone"])]
#[case::no_form("[{}]", &["[0]"])]
#[case::two_forms(r#"[{"cloudflare.zone":{"id":"zone:example.com"},"backblaze.b2":{"bucket":"studio-state"}}]"#, &["[0]"])]
#[case::tag_of_its_builder_alone(r#"[{"zone":{"id":"zone:example.com"}}]"#, &["[0]"])]
#[case::tag_of_its_vendor_alone(r#"[{"cloudflare":{"id":"zone:example.com"}}]"#, &["[0]"])]
#[case::module_and_builder_nested(r#"[{"cloudflare":{"zone":{"id":"zone:example.com"}}}]"#, &["[0]"])]
#[case::tag_capitalized(r#"[{"Cloudflare.zone":{"id":"zone:example.com"}}]"#, &["[0]"])]
#[case::zone_without_identity(r#"[{"cloudflare.zone":{}}]"#, &["[0]", "cloudflare.zone"])]
#[case::identity_as_a_number(r#"[{"cloudflare.zone":{"id":7}}]"#, &["[0]", "cloudflare.zone", "id"])]
#[case::identity_as_null(r#"[{"cloudflare.zone":{"id":null}}]"#, &["[0]", "cloudflare.zone", "id"])]
#[case::zone_of_a_refused_domain(r#"[{"cloudflare.zone":{"id":"zone:Example.com"}}]"#, &["[0]", "cloudflare.zone", "id"])]
#[case::zone_naming_its_domain_apart(r#"[{"cloudflare.zone":{"domain":"example.com"}}]"#, &["[0]", "cloudflare.zone", "domain"])]
#[case::zone_naming_its_account(r#"[{"cloudflare.zone":{"id":"zone:example.com","account":null}}]"#, &["[0]", "cloudflare.zone", "account"])]
#[case::second_zone_at_its_index(r#"[{"cloudflare.zone":{"id":"zone:example.com"}},{"cloudflare.zone":{"id":"zone:example..org"}}]"#, &["[1]", "cloudflare.zone", "id"])]
fn refused_zone_is_named_by_its_path(#[case] zones: &str, #[case(default)] inside: &[&str]) {
    // Decision [374] holds the identity as `id`, so `domain` is a field the zone does not hold.
    assert_refused_at(&in_account("zones", zones), iter::chain(["account", "zones"], inside.iter().copied()), "decisions [142], [187], [197], and [374]");
}

#[rstest]
#[case::tailnet_as_one_key_holding_null(r#"{"tailscale.tailnet":null}"#)]
#[case::tailnet_holding_no_field(r#"{"tailscale.tailnet":{}}"#)]
#[case::no_form("{}")]
#[case::tag_of_its_builder_alone(r#""tailnet""#)]
#[case::tag_of_its_vendor_alone(r#""tailscale""#)]
#[case::tag_capitalized(r#""Tailscale.tailnet""#)]
#[case::flag("true")]
fn refused_network_is_named_by_its_slot(#[case] network: &str) { assert_refused_at(&in_account("network", network), ["account", "network"], "decisions [101], [138], [190], and [197]"); }

#[rstest]
#[case::project_without_name(r#"{"doppler.project":{}}"#, &["doppler.project"])]
#[case::project_as_its_builders_text(r#""doppler.project""#, &["doppler.project"])]
#[case::no_form("{}")]
#[case::two_forms(r#"{"doppler.project":{"name":"studio"},"backblaze.b2":{"bucket":"studio-state"}}"#)]
#[case::project_tagged_by_its_builder_alone(r#"{"project":{"name":"studio"}}"#)]
#[case::tag_of_its_vendor_alone(r#"{"doppler":{"name":"studio"}}"#)]
#[case::module_and_builder_nested(r#"{"doppler":{"project":{"name":"studio"}}}"#)]
#[case::tag_capitalized(r#"{"Doppler.project":{"name":"studio"}}"#)]
#[case::name_as_a_number(r#"{"doppler.project":{"name":7}}"#, &["doppler.project", "name"])]
#[case::name_as_null(r#"{"doppler.project":{"name":null}}"#, &["doppler.project", "name"])]
#[case::config_of_the_project(r#"{"doppler.project":{"name":"studio","config":null}}"#, &["doppler.project", "config"])]
fn refused_secret_store_is_named_by_its_path(#[case] secrets: &str, #[case(default)] inside: &[&str]) {
    assert_refused_at(&with_account(&format!(r#"{{"secrets":{secrets}}}"#)), iter::chain(["account", "secrets"], inside.iter().copied()), "decisions [191], [197], and [374]");
}

#[rstest]
#[case::backblaze_as_its_text(r#""backblaze.b2""#, &["backblaze.b2"])]
#[case::cloudflare_as_its_text(r#""cloudflare.r2""#, &["cloudflare.r2"])]
#[case::backblaze_without_bucket(r#"{"backblaze.b2":{}}"#, &["backblaze.b2"])]
#[case::cloudflare_without_bucket(r#"{"cloudflare.r2":{}}"#, &["cloudflare.r2"])]
#[case::bucket_as_a_number(r#"{"backblaze.b2":{"bucket":7}}"#, &["backblaze.b2", "bucket"])]
#[case::backblaze_bucket_as_null(r#"{"backblaze.b2":{"bucket":null}}"#, &["backblaze.b2", "bucket"])]
#[case::cloudflare_bucket_as_null(r#"{"cloudflare.r2":{"bucket":null}}"#, &["cloudflare.r2", "bucket"])]
#[case::region_of_a_backblaze_bucket(r#"{"backblaze.b2":{"bucket":"studio-state","region":null}}"#, &["backblaze.b2", "region"])]
#[case::location_of_a_cloudflare_bucket(r#"{"cloudflare.r2":{"bucket":"studio-state","location":null}}"#, &["cloudflare.r2", "location"])]
#[case::tag_of_its_builder_alone(r#"{"b2":{"bucket":"studio-state"}}"#)]
#[case::tag_of_its_vendor_alone(r#"{"backblaze":{"bucket":"studio-state"}}"#)]
#[case::module_and_builder_nested(r#"{"backblaze":{"b2":{"bucket":"studio-state"}}}"#)]
#[case::tag_capitalized(r#"{"Backblaze.b2":{"bucket":"studio-state"}}"#)]
#[case::two_forms(r#"{"backblaze.b2":{"bucket":"studio-state"},"cloudflare.r2":{"bucket":"studio-state"}}"#)]
#[case::no_form("{}")]
fn refused_store_and_backup_are_each_named_by_their_path(#[case] bucket: &str, #[case(default)] inside: &[&str], #[values(in_store, in_backup)] slot: fn(&str) -> (String, &'static [&'static str])) {
    let (document, prefix) = slot(bucket);
    assert_refused_at(&document, iter::chain(prefix, inside).copied(), "decisions [188] and [197]: a bucket is required, and one the engine makes holds no other field");
}

#[rstest]
#[case::plan_absent(r#"{"hetzner.server":{"region":"<region>"}}"#, &["hetzner.server"])]
#[case::no_field(r#"{"hetzner.server":{}}"#, &["hetzner.server"])]
#[case::server_as_its_builders_text(r#""hetzner.server""#, &["hetzner.server"])]
#[case::tag_of_its_builder_alone(r#"{"server":{"size":"<plan>"}}"#)]
#[case::tag_of_its_vendor_alone(r#"{"hetzner":{"size":"<plan>"}}"#)]
#[case::module_and_builder_nested(r#"{"hetzner":{"server":{"size":"<plan>"}}}"#)]
#[case::tag_capitalized(r#"{"Hetzner.Server":{"size":"<plan>"}}"#)]
#[case::two_forms(r#"{"hetzner.server":{"size":"<plan>"},"backblaze.b2":{"bucket":"studio-state"}}"#)]
#[case::no_form("{}")]
#[case::plan_as_a_number(r#"{"hetzner.server":{"size":32}}"#, &["hetzner.server", "size"])]
#[case::plan_as_null(r#"{"hetzner.server":{"size":null}}"#, &["hetzner.server", "size"])]
#[case::fields_as_a_list(r#"{"hetzner.server":["<plan>","<region>"]}"#, &["hetzner.server"])]
#[case::region_as_a_number(r#"{"hetzner.server":{"size":"<plan>","region":1}}"#, &["hetzner.server", "region"])]
#[case::name_of_its_own(r#"{"hetzner.server":{"size":"<plan>","name":null}}"#, &["hetzner.server", "name"])]
#[case::plan_in_hetzners_word(r#"{"hetzner.server":{"server_type":"<plan>"}}"#, &["hetzner.server", "server_type"])]
#[case::region_in_hetzners_word(r#"{"hetzner.server":{"size":"<plan>","location":"<region>"}}"#, &["hetzner.server", "location"])]
fn refused_capacity_is_named_by_its_path(#[case] capacity: &str, #[case(default)] inside: &[&str]) {
    let path = iter::chain(["environments", "[0]", "machines", "[0]", "capacity"], inside.iter().copied());
    assert_refused_at(&in_capacity(capacity), path, "decisions [185] and [197]: a required `size`, an optional `region`, and no other field");
}

#[rstest]
#[case::cloudflare_holding_its_bucket("forms", r#"[{"cloudflare.r2":{"bucket":"studio-files"}}]"#, &["[0]"])]
#[case::backblaze_holding_its_bucket("forms", r#"[{"backblaze.b2":{"bucket":"studio-files"}}]"#, &["[0]"])]
#[case::form_as_one_key_holding_null("forms", r#"[{"cloudflare.r2":null}]"#, &["[0]"])]
#[case::tag_of_its_builder_alone("forms", r#"["r2"]"#, &["[0]"])]
#[case::tag_of_its_vendor_alone("forms", r#"["cloudflare"]"#, &["[0]"])]
#[case::tag_capitalized("forms", r#"["cloudflare.R2"]"#, &["[0]"])]
#[case::second_form_at_its_index("forms", r#"["cloudflare.r2","b2"]"#, &["[1]"])]
#[case::forms_as_one_form("forms", r#""cloudflare.r2""#)]
#[case::forms_as_null("forms", "null")]
#[case::member_holding_no_field("members", r#"[{"rustfs":{}}]"#, &["[0]"])]
#[case::member_as_one_key_holding_null("members", r#"[{"rustfs":null}]"#, &["[0]"])]
#[case::member_with_no_builder("members", r#"["postgres"]"#, &["[0]"])]
#[case::member_capitalized("members", r#"["RustFS"]"#, &["[0]"])]
#[case::member_tagged_by_a_module("members", r#"["zirbana.rustfs"]"#, &["[0]"])]
#[case::members_as_one_member("members", r#""rustfs""#)]
#[case::members_as_null("members", "null")]
fn refused_form_or_member_is_named_by_its_path(#[case] field: &str, #[case] value: &str, #[case(default)] inside: &[&str]) {
    assert_refused_at(&in_environment(field, value), iter::chain(["environments", "[0]", field], inside.iter().copied()), "decisions [101], [138], [173], [188], and [197]");
}

#[rstest]
#[case::project_as_a_network(&in_account("network", r#"{"doppler.project":{"name":"studio"}}"#), &["account", "network"])]
#[case::tailnet_as_a_repository(&in_account("repository", r#""tailscale.tailnet""#), &["account", "repository"])]
#[case::project_as_a_repository(&in_account("repository", r#"{"doppler.project":{"name":"studio"}}"#), &["account", "repository"])]
#[case::server_as_a_zone(&in_account("zones", r#"[{"hetzner.server":{"size":"<plan>"}}]"#), &["account", "zones", "[0]"])]
#[case::tailnet_as_a_zone(&in_account("zones", r#"["tailscale.tailnet"]"#), &["account", "zones", "[0]"])]
#[case::bucket_as_a_secret_store(&with_account(r#"{"secrets":{"backblaze.b2":{"bucket":"studio-state"}}}"#), &["account", "secrets"])]
#[case::tailnet_as_a_secret_store(&with_account(r#"{"secrets":"tailscale.tailnet"}"#), &["account", "secrets"])]
#[case::project_as_a_store(&in_account("store", r#"{"doppler.project":{"name":"studio"}}"#), &["account", "store"])]
#[case::tailnet_as_a_store(&in_account("store", r#""tailscale.tailnet""#), &["account", "store"])]
#[case::bucket_as_a_capacity(&in_capacity(r#"{"backblaze.b2":{"bucket":"studio-state"}}"#), &["environments", "[0]", "machines", "[0]", "capacity"])]
#[case::tailnet_as_a_capacity(&in_capacity(r#""tailscale.tailnet""#), &["environments", "[0]", "machines", "[0]", "capacity"])]
#[case::tailnet_as_a_form(&in_environment("forms", r#"["tailscale.tailnet"]"#), &["environments", "[0]", "forms", "[0]"])]
#[case::member_as_a_form(&in_environment("forms", r#"["rustfs"]"#), &["environments", "[0]", "forms", "[0]"])]
#[case::server_as_a_form(&in_environment("forms", r#"[{"hetzner.server":{"size":"<plan>"}}]"#), &["environments", "[0]", "forms", "[0]"])]
#[case::form_as_a_member(&in_environment("members", r#"["cloudflare.r2"]"#), &["environments", "[0]", "members", "[0]"])]
#[case::project_as_a_backup(&in_environment("backup", r#"{"doppler.project":{"name":"studio"}}"#), &["environments", "[0]", "backup"])]
#[case::tailnet_as_a_backup(&in_environment("backup", r#""tailscale.tailnet""#), &["environments", "[0]", "backup"])]
fn value_of_another_slot_is_refused_at_its_slot(#[case] document: &str, #[case] path: &[&str]) {
    assert_refused_at(document, path.iter().copied(), "decision [126]: each slot is a closed set of its forms");
}

// --- [CHECK]

#[rstest]
#[case::twice(r#"[{"cloudflare.zone":{"id":"zone:example.com"}},{"cloudflare.zone":{"id":"zone:example.com"}}]"#)]
#[case::three_times(r#"[{"cloudflare.zone":{"id":"zone:example.com"}},{"cloudflare.zone":{"id":"zone:example.com"}},{"cloudflare.zone":{"id":"zone:example.com"}}]"#)]
#[case::twice_around_another(r#"[{"cloudflare.zone":{"id":"zone:example.com"}},{"cloudflare.zone":{"id":"zone:example.org"}},{"cloudflare.zone":{"id":"zone:example.com"}}]"#)]
fn domain_stated_more_than_once_in_zones_is_refused_once_by_the_account(#[case] zones: &str) -> Result<(), Refusal> {
    let want = Refusal::Duplicate { subject: Subject::Zone("zone:example.com".parse()?), by: nebts![Subject::Account] };
    assert_refusals(&in_account("zones", zones), checked, &[want], "decision [370]: zones");
    Ok(())
}

#[rstest]
#[case::repository(&with_account(r#"{"repository":{"github.repository":{}}}"#), Ok(Subject::Account), Field::Repository)]
#[case::zones(&with_account(r#"{"zones":[{"cloudflare.zone":{"id":"zone:example.com"}}]}"#), Ok(Subject::Account), Field::Zones)]
#[case::network(&with_account(r#"{"network":"tailscale.tailnet"}"#), Ok(Subject::Account), Field::Network)]
#[case::store(&with_account(&format!("{{{STORE}}}")), Ok(Subject::Account), Field::Store)]
#[case::form(&unsecured(r#"{"id":"environment:production","forms":["cloudflare.r2"]}"#), thing(Kind::Environment, "production"), Field::Forms)]
#[case::backup(&unsecured(r#"{"id":"environment:production","backup":{"backblaze.b2":{"bucket":"studio-backup"}}}"#), thing(Kind::Environment, "production"), Field::Backup)]
fn vendor_value_with_no_secret_store_is_refused_by_what_holds_it(#[case] document: &str, #[case] subject: Result<Subject, Refusal>, #[case] field: Field) -> Result<(), Refusal> {
    // Whether two zones or two forms with no `secrets` are refused once or once each is left open by decision [162], and no row here holds it.
    let want = Refusal::Unhonored { subject: subject?, field, by: By::NoSecrets };
    assert_refusals(document, checked, &[want], "decision [162]: a vendor value with no `secrets`");
    Ok(())
}

#[test]
fn rented_machine_with_no_secret_store_is_refused_beside_its_store() -> Result<(), Refusal> {
    // An environment with machines needs `store` (decision [162]), and the store is a vendor value of its own.
    let machine = r#"{"id":"environment:production","machines":[{"id":"machine:web","capacity":{"hetzner.server":{"size":"<plan>"}}}]}"#;
    let want = [
        Refusal::Unhonored { subject: thing(Kind::Machine, "web")?, field: Field::Capacity, by: By::NoSecrets },
        Refusal::Unhonored { subject: Subject::Account, field: Field::Store, by: By::NoSecrets },
    ];
    let text = backend(&format!(r#""account":{{{STORE}}},"environments":[{machine}]"#));
    assert_refusals(&text, checked, &want, "decision [162]: the machine's capacity and the store, in any order");
    Ok(())
}

#[test]
fn member_with_no_secret_store_is_kept() {
    let document = unsecured(r#"{"id":"environment:production","members":["rustfs"]}"#);
    assert_refusals(&document, checked, &[], "decisions [101] and [162]: `rustfs` is a member of the catalog and no vendor value");
}

// --- [PROPERTIES]

proptest! {
    /// Every text is a plan, a region, a bucket a writer names, and the slug of a project, each held as written for its vendor alone to refuse at planning.
    #[test]
    fn every_text_is_held_as_written_for_its_vendor_to_refuse(text in "(?s).*") {
        let written = serde_json::to_string(&text)?;
        let alone = |server| vec![(vec![Capacity::Hetzner(server)], Vec::new(), Vec::new(), None)];
        let size = alone(hetzner::Server { size: text.clone(), region: None });
        prop_assert_eq!(stated_environments(&in_capacity(&format!(r#"{{"hetzner.server":{{"size":{written}}}}}"#)))?, size, "decision [183]: size");
        let region = alone(hetzner::Server { size: "<plan>".to_owned(), region: Some(text.clone()) });
        prop_assert_eq!(stated_environments(&in_capacity(&format!(r#"{{"hetzner.server":{{"size":"<plan>","region":{written}}}}}"#)))?, region, "decision [183]: region");
        let b2 = Bucket::Backblaze(backblaze::B2 { bucket: text.clone() });
        prop_assert_eq!(stated_account("store", &format!(r#"{{"backblaze.b2":{{"bucket":{written}}}}}"#))?.and_then(|account| account.store), Some(b2), "decision [389]: B2");
        let r2 = Bucket::Cloudflare(cloudflare::R2 { bucket: text.clone() });
        prop_assert_eq!(stated_account("store", &format!(r#"{{"cloudflare.r2":{{"bucket":{written}}}}}"#))?.and_then(|account| account.store), Some(r2), "decision [389]: R2");
        let project = Secrets::Doppler(doppler::Project { name: text });
        let secrets = golden(&with_account(&format!(r#"{{"secrets":{{"doppler.project":{{"name":{written}}}}}}}"#)))?.account.and_then(|account| account.secrets);
        prop_assert_eq!(secrets, Some(project), "decision [191]: name");
    }

    /// Every domain of one to five labels under the rule, 253 characters at most, is a zone kept as written.
    #[test]
    fn every_domain_under_the_rule_is_a_zone_kept_as_written(
        labels in vec("[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?", 1..=5).prop_filter("253 characters in all", |labels| labels.join(".").len() <= 253),
    ) {
        let domain = labels.join(".");
        let zone = format!("zone:{domain}").parse::<ZoneId>();
        prop_assert_eq!(zone.as_ref().map(|kept| kept.domain.as_ref()), Ok(domain.as_str()));
    }

    /// Every domain holding a character that is no lowercase letter, digit, hyphen, or dot, a control character among them, is refused as written, in any label.
    #[test]
    fn every_domain_with_a_character_outside_the_rule_is_refused_as_written(
        before in vec("[a-z0-9]{1,8}", 0..=2),
        head in "[a-z0-9]{0,8}",
        mark in r"[\x00-,/:-@A-Z\[-`{-\x7Füé]",
        tail in "[a-z0-9]{0,8}",
        after in vec("[a-z0-9]{1,8}", 0..=2),
    ) {
        let zone = format!("zone:{}", [before, vec![format!("{head}{mark}{tail}")], after].concat().join("."));
        prop_assert_eq!(zone.parse::<ZoneId>().map(|_| ()), Err(Refusal::Value { rule: Rule::Zone, found: zone }));
    }

    /// Every label past 63 characters, digits and inner hyphens among them, is refused as written, in any position.
    #[test]
    fn every_label_past_63_characters_is_refused_as_written(
        before in vec("[a-z0-9]{1,8}", 0..=2),
        label in "[a-z0-9][a-z0-9-]{62,94}[a-z0-9]",
        after in vec("[a-z0-9]{1,8}", 0..=2),
    ) {
        let zone = format!("zone:{}", [before, vec![label], after].concat().join("."));
        prop_assert_eq!(zone.parse::<ZoneId>().map(|_| ()), Err(Refusal::Value { rule: Rule::Zone, found: zone }));
    }

    /// Every text but GitHub's six words, a control character among them, is refused at `visibility` and at `merge`.
    #[test]
    fn every_text_outside_githubs_words_is_refused_at_its_field(
        text in "(?s).*".prop_filter("a text outside GitHub's words", |text| !["public", "private", "internal", "merge", "squash", "rebase"].contains(&text.as_str())),
    ) {
        let written = serde_json::to_string(&text)?;
        for field in ["visibility", "merge"] {
            assert_refused_at(&in_account("repository", &format!(r#"{{"github.repository":{{"{field}":{written}}}}}"#)), ["account", "repository", "github.repository", field], field);
        }
    }
}
