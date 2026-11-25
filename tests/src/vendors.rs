//! Vendor values of the backend and its environments: what a writer states as the backend's `network` and `forms`, an environment's `zone`, a
//! machine's `capacity`, and an environment's `forms`, `members`, and `backup` decodes into the model unchanged, and a value outside the forms of its
//! slot is refused at its path.

use core::iter;
use std::collections::BTreeSet;

use proptest::collection::vec;
use proptest::strategy::Strategy as _;
use proptest::{prop_assert_eq, proptest};
use rstest::rstest;
use zirbana_document::{Bucket, Capacity, Document, DocumentError, Environment, Machine, Member, Network, Schema, Zone};
use zirbana_providers::{backblaze, cloudflare, digitalocean};
use zirbana_types::{Form, Name, Refusal, Rule, ZoneId};

use crate::document::golden;

/// An environment of no field but its identity.
const ENVIRONMENT: &str = r#"{"id":"environment:production"}"#;

/// A document of backend `studio` holding these fields.
fn backend(fields: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio",{fields}}}"#) }

/// A document of the backend's tailnet and object storage form, which an environment with machines needs (decisions 620 and 621), whose one
/// environment is this object.
fn with_environment(environment: &str) -> String { backend(&format!(r#""network":"tailscale.tailnet","forms":["backblaze.b2"],"environments":[{environment}]"#)) }

/// A document whose one environment holds this field.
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

// --- [GOLDEN]

#[test]
fn vendor_values_of_their_required_fields_alone_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let want = Document {
        schema: Schema,
        backend: Name::try_new("studio")?,
        network: Some(Network::Tailscale),
        forms: vec![Form::Backblaze],
        environments: vec![Environment {
            id: "environment:production".parse()?,
            machines: vec![Machine { id: "machine:web".parse()?, capacity: Capacity::Digitalocean(digitalocean::Server { size: "<plan>".to_owned(), region: None }) }],
            forms: vec![Form::Cloudflare],
            members: vec![Member::Rustfs],
            backup: Some(Bucket::Backblaze(backblaze::B2 { bucket: "studio-backup".to_owned() })),
            ..
        }],
        ..
    };
    assert_eq!(golden(include_str!("../fixtures/vendors-bare/document.json"))?, want, "`SHAPE.md` sections 03.1 and 03.2, required fields alone");
    Ok(())
}

#[test]
fn vendor_values_with_every_field_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let want = Document {
        schema: Schema,
        backend: Name::try_new("studio")?,
        network: Some(Network::Tailscale),
        forms: vec![Form::Cloudflare, Form::Doppler],
        environments: vec![Environment {
            id: "environment:production".parse()?,
            zone: Some(Zone::Cloudflare(cloudflare::Zone { id: "zone:example.com".parse()? })),
            machines: vec![Machine { id: "machine:web".parse()?, capacity: Capacity::Digitalocean(digitalocean::Server { size: "<plan>".to_owned(), region: Some("<region>".to_owned()) }) }],
            forms: vec![Form::Backblaze],
            members: vec![Member::Rustfs],
            backup: Some(Bucket::Cloudflare(cloudflare::R2 { bucket: "studio-backup".to_owned() })),
            ..
        }],
        ..
    };
    assert_eq!(golden(include_str!("../fixtures/vendors-full/document.json"))?, want, "`SHAPE.md` sections 03.1 and 03.2, every field");
    Ok(())
}

// --- [ACCEPTED]

#[test]
fn backend_stating_no_network_and_no_form_decodes_with_none() -> Result<(), DocumentError> {
    let document = golden(r#"{"schema":"<version>","backend":"studio"}"#)?;
    assert_eq!((document.network, document.forms), (None, Vec::new()), "`SHAPE.md` section 03.1: a backend with `local` alone states neither");
    Ok(())
}

#[rstest]
#[case::backend_forms(
    &backend(&format!(r#""network":"tailscale.tailnet","forms":[],"environments":[{ENVIRONMENT}]"#)),
    &backend(&format!(r#""network":"tailscale.tailnet","environments":[{ENVIRONMENT}]"#))
)]
#[case::forms(&in_environment("forms", "[]"), &with_environment(ENVIRONMENT))]
#[case::members(&in_environment("members", "[]"), &with_environment(ENVIRONMENT))]
fn empty_list_decodes_as_one_left_out(#[case] empty: &str, #[case] absent: &str) -> Result<(), DocumentError> {
    assert_eq!(golden(empty)?, golden(absent)?, "decision [373]: an empty list equals one left out where both mean none: {empty}");
    Ok(())
}

#[test]
fn two_forms_of_one_category_decode_for_the_resolver_to_refuse() -> Result<(), DocumentError> {
    let decoded = golden(&in_environment("forms", r#"["backblaze.b2","cloudflare.r2"]"#))?;
    let forms = decoded.environments.into_iter().map(|environment| environment.forms).collect::<Vec<_>>();
    assert_eq!(forms, [vec![Form::Backblaze, Form::Cloudflare]], "decision [164]: decode holds both forms of one category, which the resolver refuses");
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

#[test]
fn plan_and_region_complete_from_digitaloceans_lists_beside_any_text() {
    // `research/machine-vendors.md` section 04 names `s-2vcpu-4gb` the plan of a small backend and DigitalOcean's 16 open regions, read apart from the
    // lists decision [184] holds; the generated builder is what a writer's editor completes, and `cargo xtask check` holds it to the Rust types.
    let builder = include_str!("../../packages/javascript/zirbana/src/generated/zirbana/digitalocean.ts");
    let known = |field: &str| {
        let typed = builder.lines().find_map(|line| line.trim().strip_prefix("readonly ")?.strip_prefix(field))?;
        let (words, open) = typed.trim_start_matches('?').strip_prefix(": ")?.rsplit_once(" | ")?;
        Some((words.split(" | ").map(|word| word.trim_matches('"')).collect::<BTreeSet<_>>(), open))
    };
    let (sizes, open) = known("size").unzip();
    assert!(sizes.is_some_and(|sizes| sizes.contains("s-2vcpu-4gb")), "decisions [183] and [184]: size completes `s-2vcpu-4gb`");
    assert_eq!(open, Some("(string & {});"), "decision [183]: size takes any text beside its known names");
    let regions = ["nyc1", "nyc2", "nyc3", "ams3", "sfo2", "sfo3", "sgp1", "lon1", "fra1", "tor1", "blr1", "syd1", "atl1", "ric1", "mkc1", "mem1"];
    assert_eq!(known("region"), Some((regions.into(), "(string & {});")), "decisions [183] and [184]: region completes each open region and takes any text");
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
// Decisions 620 and 622: `account`, its repository, and its stated buckets and project leave.
#[case::account(r#""account":{}"#, &["account"])]
#[case::repository(r#""repository":{"github.repository":{}}"#, &["repository"])]
#[case::store(r#""store":{"backblaze.b2":{"bucket":"studio-state"}}"#, &["store"])]
#[case::forms_as_one_form(r#""forms":"cloudflare.r2""#, &["forms"])]
#[case::form_holding_its_bucket(r#""forms":[{"cloudflare.r2":{"bucket":"studio-state"}}]"#, &["forms", "[0]"])]
#[case::project_holding_its_name(r#""forms":[{"doppler.project":{"name":"studio"}}]"#, &["forms", "[0]"])]
#[case::tailnet_as_a_form(r#""forms":["tailscale.tailnet"]"#, &["forms", "[0]"])]
#[case::second_form_at_its_index(r#""forms":["cloudflare.r2","project"]"#, &["forms", "[1]"])]
fn refused_root_is_named_by_its_path(#[case] fields: &str, #[case] path: &[&str]) {
    assert_refused_at(&backend(fields), path.iter().copied(), "decisions [620], [621], and [622], `SHAPE.md` section 03.1");
}

#[rstest]
#[case::zones_as_a_list(r#"[{"cloudflare.zone":{"id":"zone:example.com"}}]"#)]
#[case::zone_as_its_identity_alone(r#""zone:example.com""#)]
#[case::zone_as_its_builders_text(r#""cloudflare.zone""#, &["cloudflare.zone"])]
#[case::no_form("{}")]
#[case::two_forms(r#"{"cloudflare.zone":{"id":"zone:example.com"},"backblaze.b2":{"bucket":"studio-state"}}"#)]
#[case::tag_of_its_builder_alone(r#"{"zone":{"id":"zone:example.com"}}"#)]
#[case::tag_of_its_vendor_alone(r#"{"cloudflare":{"id":"zone:example.com"}}"#)]
#[case::module_and_builder_nested(r#"{"cloudflare":{"zone":{"id":"zone:example.com"}}}"#)]
#[case::tag_capitalized(r#"{"Cloudflare.zone":{"id":"zone:example.com"}}"#)]
#[case::zone_without_identity(r#"{"cloudflare.zone":{}}"#, &["cloudflare.zone"])]
#[case::fields_as_a_list(r#"{"cloudflare.zone":["zone:example.com"]}"#, &["cloudflare.zone"])]
#[case::identity_as_a_number(r#"{"cloudflare.zone":{"id":7}}"#, &["cloudflare.zone", "id"])]
#[case::identity_as_null(r#"{"cloudflare.zone":{"id":null}}"#, &["cloudflare.zone", "id"])]
#[case::zone_of_a_refused_domain(r#"{"cloudflare.zone":{"id":"zone:Example.com"}}"#, &["cloudflare.zone", "id"])]
#[case::zone_naming_its_domain_apart(r#"{"cloudflare.zone":{"domain":"example.com"}}"#, &["cloudflare.zone", "domain"])]
#[case::zone_naming_its_account(r#"{"cloudflare.zone":{"id":"zone:example.com","account":null}}"#, &["cloudflare.zone", "account"])]
fn refused_zone_is_named_by_its_path(#[case] zone: &str, #[case(default)] inside: &[&str]) {
    // Decision [374] holds the identity as `id`, so `domain` is a field the zone does not hold.
    assert_refused_at(&in_environment("zone", zone), iter::chain(["environments", "[0]", "zone"], inside.iter().copied()), "decisions [142], [187], [197], [374], and [627]");
}

#[rstest]
#[case::tailnet_as_one_key_holding_null(r#"{"tailscale.tailnet":null}"#)]
#[case::tailnet_holding_no_field(r#"{"tailscale.tailnet":{}}"#)]
#[case::no_form("{}")]
#[case::tag_of_its_builder_alone(r#""tailnet""#)]
#[case::tag_of_its_vendor_alone(r#""tailscale""#)]
#[case::tag_capitalized(r#""Tailscale.tailnet""#)]
#[case::flag("true")]
fn refused_network_is_named_by_its_slot(#[case] network: &str) { assert_refused_at(&backend(&format!(r#""network":{network}"#)), ["network"], "decisions [101], [138], [190], [197], and [621]"); }

#[rstest]
#[case::backblaze_as_its_text(r#""backblaze.b2""#, &["backblaze.b2"])]
#[case::cloudflare_as_its_text(r#""cloudflare.r2""#, &["cloudflare.r2"])]
#[case::backblaze_without_bucket(r#"{"backblaze.b2":{}}"#, &["backblaze.b2"])]
#[case::cloudflare_without_bucket(r#"{"cloudflare.r2":{}}"#, &["cloudflare.r2"])]
#[case::backblaze_fields_as_a_list(r#"{"backblaze.b2":["studio-state"]}"#, &["backblaze.b2"])]
#[case::cloudflare_fields_as_a_list(r#"{"cloudflare.r2":["studio-state"]}"#, &["cloudflare.r2"])]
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
fn refused_backup_is_named_by_its_path(#[case] bucket: &str, #[case(default)] inside: &[&str]) {
    let path = iter::chain(["environments", "[0]", "backup"], inside.iter().copied());
    assert_refused_at(&in_environment("backup", bucket), path, "decisions [188] and [197]: a bucket is required, and one the engine makes holds no other field");
}

#[rstest]
#[case::plan_absent(r#"{"digitalocean.server":{"region":"<region>"}}"#, &["digitalocean.server"])]
#[case::no_field(r#"{"digitalocean.server":{}}"#, &["digitalocean.server"])]
#[case::server_as_its_builders_text(r#""digitalocean.server""#, &["digitalocean.server"])]
#[case::tag_of_its_builder_alone(r#"{"server":{"size":"<plan>"}}"#)]
#[case::tag_of_its_vendor_alone(r#"{"digitalocean":{"size":"<plan>"}}"#)]
#[case::module_and_builder_nested(r#"{"digitalocean":{"server":{"size":"<plan>"}}}"#)]
#[case::tag_capitalized(r#"{"DigitalOcean.server":{"size":"<plan>"}}"#)]
#[case::tag_of_its_resource(r#"{"digitalocean.droplet":{"size":"<plan>"}}"#)]
#[case::two_forms(r#"{"digitalocean.server":{"size":"<plan>"},"backblaze.b2":{"bucket":"studio-state"}}"#)]
#[case::no_form("{}")]
#[case::plan_as_a_number(r#"{"digitalocean.server":{"size":32}}"#, &["digitalocean.server", "size"])]
#[case::plan_as_null(r#"{"digitalocean.server":{"size":null}}"#, &["digitalocean.server", "size"])]
#[case::fields_as_a_list(r#"{"digitalocean.server":["<plan>","<region>"]}"#, &["digitalocean.server"])]
#[case::region_as_a_number(r#"{"digitalocean.server":{"size":"<plan>","region":1}}"#, &["digitalocean.server", "region"])]
#[case::name_of_its_own(r#"{"digitalocean.server":{"size":"<plan>","name":null}}"#, &["digitalocean.server", "name"])]
#[case::image_of_its_own(r#"{"digitalocean.server":{"size":"<plan>","image":"debian-13-x64"}}"#, &["digitalocean.server", "image"])]
#[case::plan_as_the_apis_slug(r#"{"digitalocean.server":{"slug":"<plan>"}}"#, &["digitalocean.server", "slug"])]
fn refused_capacity_is_named_by_its_path(#[case] capacity: &str, #[case(default)] inside: &[&str]) {
    // Decision [185] maps `size` and `region` to the fields of `digitalocean_droplet` that bear those names, and the engine states its `name` and `image`.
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
#[case::project_as_a_network(&backend(r#""network":"doppler.project""#), &["network"])]
#[case::server_as_a_zone(&in_environment("zone", r#"{"digitalocean.server":{"size":"<plan>"}}"#), &["environments", "[0]", "zone"])]
#[case::tailnet_as_a_zone(&in_environment("zone", r#""tailscale.tailnet""#), &["environments", "[0]", "zone"])]
#[case::bucket_as_a_capacity(&in_capacity(r#"{"backblaze.b2":{"bucket":"studio-state"}}"#), &["environments", "[0]", "machines", "[0]", "capacity"])]
#[case::tailnet_as_a_capacity(&in_capacity(r#""tailscale.tailnet""#), &["environments", "[0]", "machines", "[0]", "capacity"])]
#[case::tailnet_as_a_form(&in_environment("forms", r#"["tailscale.tailnet"]"#), &["environments", "[0]", "forms", "[0]"])]
#[case::member_as_a_form(&in_environment("forms", r#"["rustfs"]"#), &["environments", "[0]", "forms", "[0]"])]
#[case::server_as_a_form(&in_environment("forms", r#"[{"digitalocean.server":{"size":"<plan>"}}]"#), &["environments", "[0]", "forms", "[0]"])]
#[case::form_as_a_member(&in_environment("members", r#"["cloudflare.r2"]"#), &["environments", "[0]", "members", "[0]"])]
#[case::project_as_a_backup(&in_environment("backup", r#""doppler.project""#), &["environments", "[0]", "backup"])]
#[case::tailnet_as_a_backup(&in_environment("backup", r#""tailscale.tailnet""#), &["environments", "[0]", "backup"])]
fn value_of_another_slot_is_refused_at_its_slot(#[case] document: &str, #[case] path: &[&str]) {
    assert_refused_at(document, path.iter().copied(), "decision [126]: each slot is a closed set of its forms");
}

// --- [PROPERTIES]

/// A plan, a region, and a bucket a writer names, each held as written for its vendor alone to refuse at planning: the empty text, one a trim or a
/// case fold would change, and one of a control character, a quote, and a letter past ASCII.
#[rstest]
#[case::empty("")]
#[case::spaced_and_capitalized(" S-2VCPU-4GB\n")]
#[case::control_quote_and_letter("\u{0}\"ü")]
fn text_is_held_as_written_for_its_vendor_to_refuse(#[case] text: &str) -> Result<(), DocumentError> {
    let written = serde_json::Value::from(text);
    let capacities = |capacity: &str| {
        let environments = golden(&in_capacity(capacity))?.environments;
        Ok::<_, DocumentError>(environments.into_iter().flat_map(|environment| environment.machines).map(|machine| machine.capacity).collect::<Vec<_>>())
    };
    let size = Capacity::Digitalocean(digitalocean::Server { size: text.to_owned(), region: None });
    assert_eq!(capacities(&format!(r#"{{"digitalocean.server":{{"size":{written}}}}}"#))?, [size], "decision [183]: size");
    let region = Capacity::Digitalocean(digitalocean::Server { size: "<plan>".to_owned(), region: Some(text.to_owned()) });
    assert_eq!(capacities(&format!(r#"{{"digitalocean.server":{{"size":"<plan>","region":{written}}}}}"#))?, [region], "decision [183]: region");
    let backup = |bucket: &str| Ok::<_, DocumentError>(golden(&in_environment("backup", bucket))?.environments.into_iter().filter_map(|environment| environment.backup).collect::<Vec<_>>());
    let b2 = Bucket::Backblaze(backblaze::B2 { bucket: text.to_owned() });
    assert_eq!(backup(&format!(r#"{{"backblaze.b2":{{"bucket":{written}}}}}"#))?, [b2], "decision [389]: B2");
    let r2 = Bucket::Cloudflare(cloudflare::R2 { bucket: text.to_owned() });
    assert_eq!(backup(&format!(r#"{{"cloudflare.r2":{{"bucket":{written}}}}}"#))?, [r2], "decision [389]: R2");
    Ok(())
}

proptest! {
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

}
