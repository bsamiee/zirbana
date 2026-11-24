//! Vendor values and the account: what a writer states under `account`, as a machine's `capacity`, and under an environment's `forms`, `members`, and `backup`
//! decodes into the model unchanged, and a value outside the forms of its slot is refused at its path.
//!
//! The interface these tests state, which no crate holds yet:
//! - `zirbana_document::Document` gains `account: Option<Account>`, and the environment slice gives it `environments`, whose items these tests read through
//!   `machines` (each machine's `capacity`), `forms`, `members`, and `backup` alone; a machine is `{ "id": "machine:<name>", "capacity": ... }` (decision [148])
//! - `zirbana_document::Account { repository: Option<Repository>, zones: Vec<Zone>, network: Option<Network>, secrets: Option<Secrets>, store: Option<Bucket> }`,
//!   with no builder and every field optional (decision [179]), refusing every other key, `registry` among them (decision [180])
//! - Each slot is a plain enum of its forms in `document` (decision [126]), one variant per form, named for the vendor module that makes it:
//!   `Capacity::Hetzner(hetzner::Server)` beside the `ssh` form the environment slice adds, `Repository::Github(github::Repository)`, `Zone::Cloudflare(cloudflare::Zone)`,
//!   `Network::Tailscale`, `Secrets::Doppler(doppler::Project)`, `Bucket::Backblaze(backblaze::B2)` and `Bucket::Cloudflare(cloudflare::R2)` for both `store` and `backup`,
//!   `Form::Backblaze` and `Form::Cloudflare` for an item of `forms`, which holds a tag alone (decisions [168], [188]), and `Member::Rustfs` for an item of `members`
//! - Option types sit in `zirbana_providers::<vendor>` (decision [140]): `hetzner::Server { size: String, region: Option<String> }`, each known name held as written
//!   (decisions [183], [185]); `github::Repository { visibility: Option<github::Visibility>, merge: Option<github::Merge> }`, `Visibility` of `Public`, `Private`,
//!   `Internal` and `Merge` of `Merge`, `Squash`, `Rebase`, GitHub's own words (decision [189]); `cloudflare::Zone { id: ZoneId }`; `cloudflare::R2 { bucket: String }`;
//!   `backblaze::B2 { bucket: String }`; `doppler::Project { name: String }` (decision [191])
//! - `zirbana_types::ZoneId`, the identity of a zone, `zone:<domain>` (decision [142]): `FromStr` refuses any other text as
//!   `Refusal::Value { rule: Rule::Zone, found }` with the whole text, and `Display` writes it back as read
//! - Every type above derives `Debug` and `PartialEq`
//!
//! Text forms these tests hold to:
//! - A vendor value is tagged by its module, a dot, and its builder, as one key holding its fields, or as that text where it holds no field (decision [197])
//! - A zone prints its identity as `id`, as every builder that takes the name of what it makes by position prints it (decision [100]), its name being its domain
//! - A member value is tagged by its builder's name alone, a bare word where it takes no field (decision [101]), since decision [197] amends it for vendor modules alone
//!
//! The package `zirbana-tests` takes `zirbana-providers` as a development dependency. Golden documents of this slice hold no definition, since no vendor builder exists.

use proptest::arbitrary::any;
use proptest::collection::vec as list;
use proptest::strategy::Strategy as _;
use proptest::{prop_assert_eq, proptest};
use rstest::rstest;
use zirbana_document::{Account, Bucket, Capacity, Document, DocumentError, Form, Member, Network, Repository, Secrets, Zone, decoded};
use zirbana_providers::{backblaze, cloudflare, doppler, github, hetzner};
use zirbana_types::{Refusal, Rule, ZoneId};

const ENGINE: &str = env!("CARGO_PKG_VERSION");

/// The secret store of every document here, since check refuses a vendor value with no `secrets` (decision [162]).
const SECRETS: &str = r#""secrets":{"doppler.project":{"name":"studio"}}"#;

/// The store of state of every document with an environment, since check refuses an environment with machines and no `store` (decision [162]).
const STORE: &str = r#""store":{"backblaze.b2":{"bucket":"studio-state"}}"#;

/// The least environment that decodes: its identity alone, since an environment can hold no machine (decision [166]).
const ENVIRONMENT: &str = r#"{"id":"environment:production"}"#;

/// What this slice reads of one environment: the capacity of each machine, its forms, its members, and its backup.
type Stated = (Vec<Capacity>, Vec<Form>, Vec<Member>, Option<Bucket>);

/// A golden document with `<version>` written as the engine's, decoded.
fn golden(document: &str) -> Result<Document, Box<dyn core::error::Error>> { Ok(decoded(document.replace("<version>", ENGINE).as_bytes())?) }

/// A document of backend `studio` whose `account` is this object, with no environment.
fn with_account(account: &str) -> String { format!(r#"{{"schema":"{ENGINE}","backend":"studio","account":{account}}}"#) }

/// A document whose `account` holds this field beside its secret store.
fn in_account(field: &str, value: &str) -> String { with_account(&format!(r#"{{{SECRETS},"{field}":{value}}}"#)) }

/// A document whose account holds its secret store and its store of state, and whose one environment is this object.
fn with_environment(environment: &str) -> String { format!(r#"{{"schema":"{ENGINE}","backend":"studio","account":{{{SECRETS},{STORE}}},"environments":[{environment}]}}"#) }

/// A document whose one environment `production` holds this field beside its identity.
fn in_environment(field: &str, value: &str) -> String { with_environment(&format!(r#"{{"id":"environment:production","{field}":{value}}}"#)) }

/// A document whose one environment holds one machine `web` of this capacity.
fn in_capacity(capacity: &str) -> String { in_environment("machines", &format!(r#"[{{"id":"machine:web","capacity":{capacity}}}]"#)) }

/// The path of the field a document is refused at, one item per segment since a tag holds a `.` of its own, or what it decoded into.
fn fault(text: &str) -> Result<Document, Vec<String>> {
    decoded(text.as_bytes()).map_err(|error| match error {
        DocumentError::Shape(source) => source.path().iter().map(ToString::to_string).collect(),
        DocumentError::Rules(refusals) => vec![format!("no field, and rules across fields: {refusals:?}")],
    })
}

/// A refusal at the path of these segments.
fn at(path: &[&str]) -> Result<(), Vec<String>> { Err(path.iter().map(|segment| (*segment).to_owned()).collect()) }

/// The account and what this slice reads of each environment of a decoded document.
fn stated(document: Document) -> (Option<Account>, Vec<Stated>) {
    let environments =
        document.environments.into_iter().map(|environment| (environment.machines.into_iter().map(|machine| machine.capacity).collect(), environment.forms, environment.members, environment.backup));
    (document.account, environments.collect())
}

/// The account of a document whose `account` holds this field beside its secret store.
fn stated_account(field: &str, value: &str) -> Result<Option<Account>, Vec<String>> { fault(&in_account(field, value)).map(|document| stated(document).0) }

/// What this slice reads of each environment of a document's text.
fn stated_environments(text: &str) -> Result<Vec<Stated>, Vec<String>> { fault(text).map(|document| stated(document).1) }

/// One environment's reading that holds this one capacity and nothing else.
fn capacity_alone(capacity: Capacity) -> Vec<Stated> { vec![(vec![capacity], Vec::new(), Vec::new(), None)] }

// --- [GOLDEN]

#[test]
fn vendor_values_of_their_required_fields_alone_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let account = Account {
        repository: None,
        zones: vec![Zone::Cloudflare(cloudflare::Zone { id: "zone:example.com".parse()? })],
        network: Some(Network::Tailscale),
        secrets: Some(Secrets::Doppler(doppler::Project { name: "studio".to_owned() })),
        store: Some(Bucket::Backblaze(backblaze::B2 { bucket: "studio-state".to_owned() })),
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
fn backend_stating_no_account_decodes_with_none() {
    assert_eq!(fault(&format!(r#"{{"schema":"{ENGINE}","backend":"studio"}}"#)).map(|document| stated(document).0), Ok(None), "`SHAPE.md` section 03.1: a backend with `local` alone needs no account");
}

#[test]
fn account_stating_no_field_decodes_with_none_of_them() {
    let want = Account { repository: None, zones: Vec::new(), network: None, secrets: None, store: None };
    assert_eq!(fault(&with_account("{}")).map(|document| stated(document).0), Ok(Some(want)), "decision [179]: every field of `account` is optional");
}

#[rstest]
#[case::word_of_no_option(r#""github.repository""#, github::Repository { visibility: None, merge: None })]
#[case::public(r#"{"github.repository":{"visibility":"public"}}"#, github::Repository { visibility: Some(github::Visibility::Public), merge: None })]
#[case::private(r#"{"github.repository":{"visibility":"private"}}"#, github::Repository { visibility: Some(github::Visibility::Private), merge: None })]
#[case::internal(r#"{"github.repository":{"visibility":"internal"}}"#, github::Repository { visibility: Some(github::Visibility::Internal), merge: None })]
#[case::merge_commits(r#"{"github.repository":{"merge":"merge"}}"#, github::Repository { visibility: None, merge: Some(github::Merge::Merge) })]
#[case::squash(r#"{"github.repository":{"merge":"squash"}}"#, github::Repository { visibility: None, merge: Some(github::Merge::Squash) })]
#[case::rebase(r#"{"github.repository":{"merge":"rebase"}}"#, github::Repository { visibility: None, merge: Some(github::Merge::Rebase) })]
#[case::the_sketch(
    r#"{"github.repository":{"visibility":"public","merge":"squash"}}"#,
    github::Repository { visibility: Some(github::Visibility::Public), merge: Some(github::Merge::Squash) }
)]
fn stated_repository_decodes_as_written(#[case] repository: &str, #[case] want: github::Repository) {
    // Decision [189] gives GitHub's words, rule [08] of `SHAPE.md` section 02 a default to each, and decision [182] the word to a builder whose argument is absent.
    assert_eq!(stated_account("repository", repository).map(|account| account.map(|account| account.repository)), Ok(Some(Some(Repository::Github(want)))), "repository: {repository}");
}

#[rstest]
#[case::one_zone(r#"[{"cloudflare.zone":{"id":"zone:example.com"}}]"#, &["zone:example.com"])]
#[case::zone_of_a_label_opening_with_a_digit(r#"[{"cloudflare.zone":{"id":"zone:1password.com"}}]"#, &["zone:1password.com"])]
#[case::two_zones(r#"[{"cloudflare.zone":{"id":"zone:example.com"}},{"cloudflare.zone":{"id":"zone:example.org"}}]"#, &["zone:example.com", "zone:example.org"])]
fn stated_zones_decode_as_written(#[case] zones: &str, #[case] ids: &[&str]) -> Result<(), Refusal> {
    let want = ids.iter().map(|id| id.parse().map(|id| Zone::Cloudflare(cloudflare::Zone { id }))).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(stated_account("zones", zones).map(|account| account.map(|account| account.zones)), Ok(Some(want)), "decisions [142] and [197]: zones: {zones}");
    Ok(())
}

#[test]
fn tailnet_decodes_from_its_text() {
    assert_eq!(
        stated_account("network", r#""tailscale.tailnet""#).map(|account| account.map(|account| account.network)),
        Ok(Some(Some(Network::Tailscale))),
        "decision [190]: `tailscale.tailnet()` prints `\"tailscale.tailnet\"`"
    );
}

#[test]
fn secret_store_decodes_with_its_project() {
    let want = Secrets::Doppler(doppler::Project { name: "tools".to_owned() });
    let account = fault(&with_account(r#"{"secrets":{"doppler.project":{"name":"tools"}}}"#)).map(|document| stated(document).0.map(|account| account.secrets));
    assert_eq!(account, Ok(Some(Some(want))), "decision [191]: the name of a project by position");
}

#[rstest]
#[case::backblaze(r#"{"backblaze.b2":{"bucket":"studio-state"}}"#, Bucket::Backblaze(backblaze::B2 { bucket: "studio-state".to_owned() }))]
#[case::cloudflare(r#"{"cloudflare.r2":{"bucket":"studio-state"}}"#, Bucket::Cloudflare(cloudflare::R2 { bucket: "studio-state".to_owned() }))]
fn stated_store_decodes_with_its_bucket(#[case] store: &str, #[case] want: Bucket) {
    assert_eq!(stated_account("store", store).map(|account| account.map(|account| account.store)), Ok(Some(Some(want))), "decision [188]: `store` requires a bucket: {store}");
}

#[rstest]
#[case::plan_alone(r#"{"hetzner.server":{"size":"<plan>"}}"#, hetzner::Server { size: "<plan>".to_owned(), region: None })]
#[case::plan_and_region(r#"{"hetzner.server":{"size":"<plan>","region":"<region>"}}"#, hetzner::Server { size: "<plan>".to_owned(), region: Some("<region>".to_owned()) })]
#[case::region_before_plan(r#"{"hetzner.server":{"region":"<region>","size":"<plan>"}}"#, hetzner::Server { size: "<plan>".to_owned(), region: Some("<region>".to_owned()) })]
fn stated_server_decodes_as_written(#[case] capacity: &str, #[case] want: hetzner::Server) {
    assert_eq!(stated_environments(&in_capacity(capacity)), Ok(capacity_alone(Capacity::Hetzner(want))), "decision [185]: a required `size` and an optional `region`: {capacity}");
}

#[rstest]
#[case::form_of_backblaze("forms", r#"["backblaze.b2"]"#, (Vec::new(), vec![Form::Backblaze], Vec::new(), None))]
#[case::form_of_cloudflare("forms", r#"["cloudflare.r2"]"#, (Vec::new(), vec![Form::Cloudflare], Vec::new(), None))]
#[case::member_of_object_storage("members", r#"["rustfs"]"#, (Vec::new(), Vec::new(), vec![Member::Rustfs], None))]
#[case::backup_at_backblaze(
    "backup",
    r#"{"backblaze.b2":{"bucket":"studio-backup"}}"#,
    (Vec::new(), Vec::new(), Vec::new(), Some(Bucket::Backblaze(backblaze::B2 { bucket: "studio-backup".to_owned() })))
)]
#[case::backup_at_cloudflare(
    "backup",
    r#"{"cloudflare.r2":{"bucket":"studio-backup"}}"#,
    (Vec::new(), Vec::new(), Vec::new(), Some(Bucket::Cloudflare(cloudflare::R2 { bucket: "studio-backup".to_owned() })))
)]
fn stated_field_of_an_environment_decodes_as_written(#[case] field: &str, #[case] value: &str, #[case] want: Stated) {
    assert_eq!(stated_environments(&in_environment(field, value)), Ok(vec![want]), "decisions [188] and [197], `SHAPE.md` section 03.2: {field}: {value}");
}

#[test]
fn environment_stating_no_form_member_or_backup_decodes_with_none() {
    assert_eq!(
        stated_environments(&with_environment(ENVIRONMENT)),
        Ok(vec![(Vec::new(), Vec::new(), Vec::new(), None)]),
        "decision [99] and `DESIGN.md` section 03 row [05]: no form, no member, and no backup, with the catalog's defaults applied by the resolver"
    );
}

#[rstest]
#[case::zones(&in_account("zones", "[]"), &with_account(&format!("{{{SECRETS}}}")))]
#[case::forms(&in_environment("forms", "[]"), &with_environment(ENVIRONMENT))]
#[case::members(&in_environment("members", "[]"), &with_environment(ENVIRONMENT))]
fn empty_list_decodes_as_that_list_left_out(#[case] empty: &str, #[case] left_out: &str) {
    let left_out = fault(left_out);
    assert!(left_out.is_ok(), "the document with that list left out decodes: {left_out:?}");
    assert_eq!(fault(empty), left_out, "landed form [13] of `research/environment.md`: an empty list equals a list left out: {empty}");
}

#[rstest]
#[case::two_labels("zone:example.com")]
#[case::three_labels("zone:docs.example.org")]
#[case::five_labels("zone:a.b.example.co.uk")]
#[case::label_opening_with_a_digit("zone:1password.com")]
#[case::label_of_one_digit("zone:0.example.com")]
#[case::label_of_digits_alone("zone:123.example")]
#[case::label_with_inner_hyphens("zone:xn--bcher-kva.example")]
#[case::label_of_one_letter("zone:a.b")]
fn zone_under_the_domain_rule_is_kept_as_written(#[case] zone: &str) -> Result<(), Refusal> {
    assert_eq!(zone.parse::<ZoneId>()?.to_string(), zone, "decision [142]: labels joined by `.`, each a lowercase letter or digit, then lowercase letters, digits, and inner hyphens");
    Ok(())
}

#[test]
fn label_of_63_characters_is_kept_as_written() -> Result<(), Refusal> {
    let zone = format!("zone:{}.example", "a".repeat(63));
    assert_eq!(zone.parse::<ZoneId>()?.to_string(), zone, "decision [142]: a label of 63 characters at most");
    Ok(())
}

#[test]
fn domain_of_253_characters_is_kept_as_written() -> Result<(), Refusal> {
    let domain = [63, 63, 63, 61].map(|length| "a".repeat(length)).join(".");
    let zone = format!("zone:{domain}");
    assert_eq!((domain.len(), zone.parse::<ZoneId>()?.to_string()), (253, zone.clone()), "decision [142]: 253 characters in all");
    Ok(())
}

// --- [REFUSED]

#[rstest]
#[case::capital_letter("zone:Example.com")]
#[case::empty_label("zone:example..com")]
#[case::leading_dot("zone:.example.com")]
#[case::trailing_dot("zone:example.com.")]
#[case::label_opening_with_a_hyphen("zone:-example.com")]
#[case::label_closing_with_a_hyphen("zone:example-.com")]
#[case::underscore("zone:exa_mple.com")]
#[case::space("zone:exam ple.com")]
#[case::letter_outside_ascii("zone:bücher.example")]
#[case::wildcard("zone:*.example.com")]
#[case::port("zone:example.com:443")]
#[case::path("zone:example.com/")]
#[case::scheme("zone:https://example.com")]
#[case::no_domain("zone:")]
#[case::domain_without_its_kind("example.com")]
#[case::kind_of_a_machine("machine:example.com")]
#[case::kind_capitalized("Zone:example.com")]
#[case::another_separator("zone.example.com")]
#[case::empty("")]
fn zone_outside_the_domain_rule_is_refused_as_written(#[case] zone: &str) {
    assert_eq!(zone.parse::<ZoneId>().map(|_| ()), Err(Refusal::Value { rule: Rule::Zone, found: zone.to_owned() }), "decision [142]: zone: {zone:?}");
}

#[test]
fn label_of_64_characters_is_refused_as_written() {
    let zone = format!("zone:{}.example", "a".repeat(64));
    assert_eq!(zone.parse::<ZoneId>().map(|_| ()), Err(Refusal::Value { rule: Rule::Zone, found: zone.clone() }), "decision [142]: a label of 63 characters at most");
}

#[test]
fn domain_of_254_characters_is_refused_as_written() {
    let domain = [63, 63, 63, 62].map(|length| "a".repeat(length)).join(".");
    let zone = format!("zone:{domain}");
    assert_eq!((domain.len(), zone.parse::<ZoneId>().map(|_| ())), (254, Err(Refusal::Value { rule: Rule::Zone, found: zone.clone() })), "decision [142]: 253 characters in all");
}

#[rstest]
#[case::account_as_a_list(&with_account("[]"), &["account"])]
#[case::account_as_text(&with_account(r#""studio""#), &["account"])]
#[case::registry_before_the_cluster_step(&in_account("registry", r#""github.registry""#), &["account", "registry"])]
#[case::registry_holding_fields(&in_account("registry", r#"{"github.registry":{}}"#), &["account", "registry"])]
#[case::machines_under_the_account(&in_account("machines", "[]"), &["account", "machines"])]
#[case::credential_beside_the_account(&in_account("token", r#""<token>""#), &["account", "token"])]
fn refused_account_is_named_by_its_path(#[case] document: &str, #[case] path: &[&str]) {
    assert_eq!(fault(document).map(|_| ()), at(path), "decisions [179] and [180], `SHAPE.md` section 03.1: {document}");
}

#[rstest]
#[case::visibility_capitalized(r#"{"github.repository":{"visibility":"Public"}}"#, "visibility")]
#[case::visibility_outside_githubs_words(r#"{"github.repository":{"visibility":"secret"}}"#, "visibility")]
#[case::visibility_of_empty_text(r#"{"github.repository":{"visibility":""}}"#, "visibility")]
#[case::visibility_as_a_flag(r#"{"github.repository":{"visibility":true}}"#, "visibility")]
#[case::merge_capitalized(r#"{"github.repository":{"merge":"Squash"}}"#, "merge")]
#[case::merge_outside_githubs_words(r#"{"github.repository":{"merge":"fast-forward"}}"#, "merge")]
#[case::merge_in_the_providers_words(r#"{"github.repository":{"merge":"allow_squash_merge"}}"#, "merge")]
#[case::merge_of_empty_text(r#"{"github.repository":{"merge":""}}"#, "merge")]
#[case::merge_of_two_methods(r#"{"github.repository":{"merge":["squash","rebase"]}}"#, "merge")]
#[case::merge_of_one_method_in_a_list(r#"{"github.repository":{"merge":["squash"]}}"#, "merge")]
#[case::name_of_the_repository(r#"{"github.repository":{"name":"studio"}}"#, "name")]
#[case::owner_of_the_repository(r#"{"github.repository":{"owner":"<owner>"}}"#, "owner")]
#[case::private_flag(r#"{"github.repository":{"private":true}}"#, "private")]
#[case::merge_method_as_its_flag(r#"{"github.repository":{"allow_squash_merge":true}}"#, "allow_squash_merge")]
fn refused_field_of_a_repository_is_named_by_its_path(#[case] repository: &str, #[case] field: &str) {
    let document = in_account("repository", repository);
    assert_eq!(fault(&document).map(|_| ()), at(&["account", "repository", "github.repository", field]), "decision [189] and `SHAPE.md` section 03.1: {document}");
}

#[rstest]
#[case::zones_as_one_zone(&in_account("zones", r#"{"cloudflare.zone":{"id":"zone:example.com"}}"#), &["account", "zones"])]
#[case::zone_as_its_identity_alone(&in_account("zones", r#"["zone:example.com"]"#), &["account", "zones", "[0]"])]
#[case::zone_as_its_builders_text(&in_account("zones", r#"["cloudflare.zone"]"#), &["account", "zones", "[0]"])]
#[case::zone_tagged_by_its_builder_alone(&in_account("zones", r#"[{"zone":{"id":"zone:example.com"}}]"#), &["account", "zones", "[0]"])]
#[case::zone_without_identity(&in_account("zones", r#"[{"cloudflare.zone":{}}]"#), &["account", "zones", "[0]", "cloudflare.zone"])]
#[case::zone_of_a_refused_domain(&in_account("zones", r#"[{"cloudflare.zone":{"id":"zone:Example.com"}}]"#), &["account", "zones", "[0]", "cloudflare.zone", "id"])]
#[case::zone_of_a_domain_without_its_kind(&in_account("zones", r#"[{"cloudflare.zone":{"id":"example.com"}}]"#), &["account", "zones", "[0]", "cloudflare.zone", "id"])]
#[case::zone_naming_its_domain_apart(&in_account("zones", r#"[{"cloudflare.zone":{"domain":"example.com"}}]"#), &["account", "zones", "[0]", "cloudflare.zone", "domain"])]
#[case::zone_naming_its_account(
    &in_account("zones", r#"[{"cloudflare.zone":{"id":"zone:example.com","account":"<account>"}}]"#),
    &["account", "zones", "[0]", "cloudflare.zone", "account"]
)]
#[case::zone_naming_its_type(&in_account("zones", r#"[{"cloudflare.zone":{"id":"zone:example.com","type":"full"}}]"#), &["account", "zones", "[0]", "cloudflare.zone", "type"])]
#[case::second_zone_at_its_index(
    &in_account("zones", r#"[{"cloudflare.zone":{"id":"zone:example.com"}},{"cloudflare.zone":{"id":"zone:example..org"}}]"#),
    &["account", "zones", "[1]", "cloudflare.zone", "id"]
)]
fn refused_zone_is_named_by_its_path(#[case] document: &str, #[case] path: &[&str]) {
    assert_eq!(fault(document).map(|_| ()), at(path), "decisions [142], [187], and [197]: {document}");
}

#[rstest]
#[case::tailnet_holding_no_field(r#"{"tailscale.tailnet":{}}"#)]
#[case::tailnet_naming_its_tailnet(r#"{"tailscale.tailnet":{"tailnet":"-"}}"#)]
#[case::tag_of_its_builder_alone(r#""tailnet""#)]
#[case::tag_of_its_vendor_alone(r#""tailscale""#)]
#[case::tag_capitalized(r#""Tailscale.tailnet""#)]
#[case::flag("true")]
#[case::list_of_it(r#"["tailscale.tailnet"]"#)]
fn refused_network_is_named_by_its_slot(#[case] network: &str) {
    let document = in_account("network", network);
    assert_eq!(fault(&document).map(|_| ()), at(&["account", "network"]), "decisions [190] and [197]: {document}");
}

#[rstest]
#[case::project_without_name(r#"{"doppler.project":{}}"#, &["account", "secrets", "doppler.project"])]
#[case::project_as_its_builders_text(r#""doppler.project""#, &["account", "secrets"])]
#[case::project_tagged_by_its_builder_alone(r#"{"project":{"name":"studio"}}"#, &["account", "secrets"])]
#[case::name_as_a_number(r#"{"doppler.project":{"name":7}}"#, &["account", "secrets", "doppler.project", "name"])]
#[case::description_of_the_project(r#"{"doppler.project":{"name":"studio","description":"<text>"}}"#, &["account", "secrets", "doppler.project", "description"])]
#[case::config_of_the_project(r#"{"doppler.project":{"name":"studio","config":"prd"}}"#, &["account", "secrets", "doppler.project", "config"])]
fn refused_secret_store_is_named_by_its_path(#[case] secrets: &str, #[case] path: &[&str]) {
    let document = with_account(&format!(r#"{{"secrets":{secrets}}}"#));
    assert_eq!(fault(&document).map(|_| ()), at(path), "decisions [191] and [197]: {document}");
}

#[rstest]
#[case::backblaze_as_its_text(r#""backblaze.b2""#, &[])]
#[case::cloudflare_as_its_text(r#""cloudflare.r2""#, &[])]
#[case::backblaze_without_bucket(r#"{"backblaze.b2":{}}"#, &["backblaze.b2"])]
#[case::cloudflare_without_bucket(r#"{"cloudflare.r2":{}}"#, &["cloudflare.r2"])]
#[case::bucket_as_a_number(r#"{"backblaze.b2":{"bucket":7}}"#, &["backblaze.b2", "bucket"])]
#[case::type_of_a_backblaze_bucket(r#"{"backblaze.b2":{"bucket":"studio-state","bucket_type":"allPrivate"}}"#, &["backblaze.b2", "bucket_type"])]
#[case::backblaze_bucket_made_public(r#"{"backblaze.b2":{"bucket":"studio-state","public":true}}"#, &["backblaze.b2", "public"])]
#[case::region_of_a_backblaze_bucket(r#"{"backblaze.b2":{"bucket":"studio-state","region":"<region>"}}"#, &["backblaze.b2", "region"])]
#[case::location_of_a_cloudflare_bucket(r#"{"cloudflare.r2":{"bucket":"studio-state","location":"weur"}}"#, &["cloudflare.r2", "location"])]
#[case::jurisdiction_of_a_cloudflare_bucket(r#"{"cloudflare.r2":{"bucket":"studio-state","jurisdiction":"eu"}}"#, &["cloudflare.r2", "jurisdiction"])]
#[case::tag_of_its_builder_alone(r#"{"b2":{"bucket":"studio-state"}}"#, &[])]
#[case::two_forms(r#"{"backblaze.b2":{"bucket":"studio-state"},"cloudflare.r2":{"bucket":"studio-state"}}"#, &[])]
#[case::no_form("{}", &[])]
fn refused_store_and_backup_are_each_named_by_their_path(#[case] bucket: &str, #[case] inside: &[&str]) {
    let (store, backup) = (in_account("store", bucket), in_environment("backup", bucket));
    let (store_path, backup_path) = (["account", "store"].iter().chain(inside).copied().collect::<Vec<_>>(), ["environments", "[0]", "backup"].iter().chain(inside).copied().collect::<Vec<_>>());
    assert_eq!(fault(&store).map(|_| ()), at(&store_path), "decision [188]: `store` requires a bucket, and a bucket the engine makes holds no other field: {store}");
    assert_eq!(fault(&backup).map(|_| ()), at(&backup_path), "decision [188]: `backup` requires a bucket, and a bucket the engine makes holds no other field: {backup}");
}

#[rstest]
#[case::plan_absent(r#"{"hetzner.server":{"region":"<region>"}}"#, &["hetzner.server"])]
#[case::no_field(r#"{"hetzner.server":{}}"#, &["hetzner.server"])]
#[case::server_as_its_builders_text(r#""hetzner.server""#, &[])]
#[case::tag_of_its_builder_alone(r#"{"server":{"size":"<plan>"}}"#, &[])]
#[case::tag_of_its_vendor_alone(r#"{"hetzner":{"size":"<plan>"}}"#, &[])]
#[case::module_and_builder_nested(r#"{"hetzner":{"server":{"size":"<plan>"}}}"#, &[])]
#[case::tag_capitalized(r#"{"Hetzner.Server":{"size":"<plan>"}}"#, &[])]
#[case::two_forms(r#"{"hetzner.server":{"size":"<plan>"},"backblaze.b2":{"bucket":"studio-state"}}"#, &[])]
#[case::no_form("{}", &[])]
#[case::plan_as_a_number(r#"{"hetzner.server":{"size":32}}"#, &["hetzner.server", "size"])]
#[case::plan_as_a_list(r#"{"hetzner.server":{"size":["<plan>"]}}"#, &["hetzner.server", "size"])]
#[case::region_as_a_number(r#"{"hetzner.server":{"size":"<plan>","region":1}}"#, &["hetzner.server", "region"])]
#[case::name_of_its_own(r#"{"hetzner.server":{"size":"<plan>","name":"web"}}"#, &["hetzner.server", "name"])]
#[case::plan_in_hetzners_word(r#"{"hetzner.server":{"server_type":"<plan>"}}"#, &["hetzner.server", "server_type"])]
#[case::region_in_hetzners_word(r#"{"hetzner.server":{"size":"<plan>","location":"<region>"}}"#, &["hetzner.server", "location"])]
#[case::image(r#"{"hetzner.server":{"size":"<plan>","image":"<image>"}}"#, &["hetzner.server", "image"])]
#[case::keys(r#"{"hetzner.server":{"size":"<plan>","ssh_keys":["<key>"]}}"#, &["hetzner.server", "ssh_keys"])]
#[case::labels(r#"{"hetzner.server":{"size":"<plan>","labels":{}}}"#, &["hetzner.server", "labels"])]
#[case::backups(r#"{"hetzner.server":{"size":"<plan>","backups":true}}"#, &["hetzner.server", "backups"])]
fn refused_capacity_is_named_by_its_path(#[case] capacity: &str, #[case] inside: &[&str]) {
    let document = in_capacity(capacity);
    let path = ["environments", "[0]", "machines", "[0]", "capacity"].iter().chain(inside).copied().collect::<Vec<_>>();
    assert_eq!(fault(&document).map(|_| ()), at(&path), "decisions [185] and [197]: a required `size`, an optional `region`, and no other field: {document}");
}

#[rstest]
#[case::cloudflare_holding_its_bucket("forms", r#"[{"cloudflare.r2":{"bucket":"studio-files"}}]"#, &["[0]"])]
#[case::backblaze_holding_its_bucket("forms", r#"[{"backblaze.b2":{"bucket":"studio-files"}}]"#, &["[0]"])]
#[case::cloudflare_holding_no_field("forms", r#"[{"cloudflare.r2":{}}]"#, &["[0]"])]
#[case::tag_of_its_builder_alone("forms", r#"["r2"]"#, &["[0]"])]
#[case::tag_of_its_vendor_alone("forms", r#"["cloudflare"]"#, &["[0]"])]
#[case::tag_capitalized("forms", r#"["cloudflare.R2"]"#, &["[0]"])]
#[case::second_form_at_its_index("forms", r#"["cloudflare.r2","b2"]"#, &["[1]"])]
#[case::forms_as_one_form("forms", r#""cloudflare.r2""#, &[])]
#[case::member_holding_no_field("members", r#"[{"rustfs":{}}]"#, &["[0]"])]
#[case::member_with_no_builder("members", r#"["postgres"]"#, &["[0]"])]
#[case::member_capitalized("members", r#"["RustFS"]"#, &["[0]"])]
#[case::member_tagged_by_a_module("members", r#"["zirbana.rustfs"]"#, &["[0]"])]
#[case::members_as_one_member("members", r#""rustfs""#, &[])]
fn refused_form_or_member_is_named_by_its_path(#[case] field: &str, #[case] value: &str, #[case] inside: &[&str]) {
    let document = in_environment(field, value);
    let path = ["environments", "[0]", field].iter().chain(inside).copied().collect::<Vec<_>>();
    assert_eq!(fault(&document).map(|_| ()), at(&path), "decisions [101], [173], [188], and [197]: {document}");
}

#[rstest]
#[case::project_as_a_network(&in_account("network", r#"{"doppler.project":{"name":"studio"}}"#), &["account", "network"])]
#[case::repository_as_a_network(&in_account("network", r#"{"github.repository":{"visibility":"private"}}"#), &["account", "network"])]
#[case::tailnet_as_a_repository(&in_account("repository", r#""tailscale.tailnet""#), &["account", "repository"])]
#[case::server_as_a_zone(&in_account("zones", r#"[{"hetzner.server":{"size":"<plan>"}}]"#), &["account", "zones", "[0]"])]
#[case::bucket_as_a_zone(&in_account("zones", r#"[{"backblaze.b2":{"bucket":"studio-state"}}]"#), &["account", "zones", "[0]"])]
#[case::bucket_as_a_secret_store(&with_account(r#"{"secrets":{"backblaze.b2":{"bucket":"studio-state"}}}"#), &["account", "secrets"])]
#[case::tailnet_as_a_secret_store(&with_account(r#"{"secrets":"tailscale.tailnet"}"#), &["account", "secrets"])]
#[case::project_as_a_store(&in_account("store", r#"{"doppler.project":{"name":"studio"}}"#), &["account", "store"])]
#[case::zone_as_a_store(&in_account("store", r#"{"cloudflare.zone":{"id":"zone:example.com"}}"#), &["account", "store"])]
#[case::server_as_a_store(&in_account("store", r#"{"hetzner.server":{"size":"<plan>"}}"#), &["account", "store"])]
#[case::bucket_as_a_capacity(&in_capacity(r#"{"backblaze.b2":{"bucket":"studio-state"}}"#), &["environments", "[0]", "machines", "[0]", "capacity"])]
#[case::zone_as_a_capacity(&in_capacity(r#"{"cloudflare.zone":{"id":"zone:example.com"}}"#), &["environments", "[0]", "machines", "[0]", "capacity"])]
#[case::tailnet_as_a_capacity(&in_capacity(r#""tailscale.tailnet""#), &["environments", "[0]", "machines", "[0]", "capacity"])]
#[case::tailnet_as_a_form(&in_environment("forms", r#"["tailscale.tailnet"]"#), &["environments", "[0]", "forms", "[0]"])]
#[case::member_as_a_form(&in_environment("forms", r#"["rustfs"]"#), &["environments", "[0]", "forms", "[0]"])]
#[case::server_as_a_form(&in_environment("forms", r#"[{"hetzner.server":{"size":"<plan>"}}]"#), &["environments", "[0]", "forms", "[0]"])]
#[case::form_as_a_member(&in_environment("members", r#"["cloudflare.r2"]"#), &["environments", "[0]", "members", "[0]"])]
#[case::project_as_a_backup(&in_environment("backup", r#"{"doppler.project":{"name":"studio"}}"#), &["environments", "[0]", "backup"])]
#[case::repository_as_a_backup(&in_environment("backup", r#"{"github.repository":{"visibility":"private"}}"#), &["environments", "[0]", "backup"])]
#[case::tailnet_as_a_backup(&in_environment("backup", r#""tailscale.tailnet""#), &["environments", "[0]", "backup"])]
fn value_of_another_slot_is_refused_at_its_slot(#[case] document: &str, #[case] path: &[&str]) {
    assert_eq!(fault(document).map(|_| ()), at(path), "decision [126]: each slot is a closed set of its forms: {document}");
}

// --- [PROPERTIES]

proptest! {
    /// Every text is a plan, held as written for Hetzner alone to refuse at planning.
    #[test]
    fn every_text_is_a_plan_kept_as_written(size in any::<String>()) {
        let written = serde_json::to_string(&size)?;
        let want = capacity_alone(Capacity::Hetzner(hetzner::Server { size, region: None }));
        prop_assert_eq!(stated_environments(&in_capacity(&format!(r#"{{"hetzner.server":{{"size":{written}}}}}"#))), Ok(want));
    }

    /// Every text is a region, held as written for Hetzner alone to refuse at planning.
    #[test]
    fn every_text_is_a_region_kept_as_written(region in any::<String>()) {
        let written = serde_json::to_string(&region)?;
        let want = capacity_alone(Capacity::Hetzner(hetzner::Server { size: "<plan>".to_owned(), region: Some(region) }));
        prop_assert_eq!(stated_environments(&in_capacity(&format!(r#"{{"hetzner.server":{{"size":"<plan>","region":{written}}}}}"#))), Ok(want));
    }

    /// Every domain of two to four labels under the rule is a zone kept as written; a label is held to 61 characters here so that four fit in 253, and rows hold each limit.
    #[test]
    fn every_domain_under_the_rule_is_a_zone_kept_as_written(labels in list("[a-z0-9]([a-z0-9-]{0,59}[a-z0-9])?", 2..=4)) {
        let zone = format!("zone:{}", labels.join("."));
        prop_assert_eq!(zone.parse::<ZoneId>().map(|kept| kept.to_string()), Ok(zone));
    }

    /// Every domain holding a character that is no lowercase letter, digit, hyphen, or dot is refused as written, wherever that character sits in a label.
    #[test]
    fn every_domain_with_a_character_outside_the_rule_is_refused_as_written(head in "[a-z0-9]{0,8}", mark in r"[ -,/:-@A-Z\[-`{-~üé]", tail in "[a-z0-9]{0,8}") {
        let zone = format!("zone:{head}{mark}{tail}.example");
        prop_assert_eq!(zone.parse::<ZoneId>().map(|_| ()), Err(Refusal::Value { rule: Rule::Zone, found: zone }));
    }

    /// Every label past 63 characters is refused as written.
    #[test]
    fn every_label_past_63_characters_is_refused_as_written(label in "[a-z]{64,96}") {
        let zone = format!("zone:{label}.example");
        prop_assert_eq!(zone.parse::<ZoneId>().map(|_| ()), Err(Refusal::Value { rule: Rule::Zone, found: zone }));
    }

    /// Every text but GitHub's three words of visibility is refused at `visibility`.
    #[test]
    fn every_text_outside_githubs_visibility_is_refused_at_its_field(
        visibility in any::<String>().prop_filter("a text outside GitHub's words", |text| !["public", "private", "internal"].contains(&text.as_str())),
    ) {
        let written = serde_json::to_string(&visibility)?;
        let document = in_account("repository", &format!(r#"{{"github.repository":{{"visibility":{written}}}}}"#));
        prop_assert_eq!(fault(&document).map(|_| ()), at(&["account", "repository", "github.repository", "visibility"]));
    }

    /// Every text but GitHub's three merge methods is refused at `merge`.
    #[test]
    fn every_text_outside_githubs_merge_methods_is_refused_at_its_field(
        merge in any::<String>().prop_filter("a text outside GitHub's words", |text| !["merge", "squash", "rebase"].contains(&text.as_str())),
    ) {
        let written = serde_json::to_string(&merge)?;
        let document = in_account("repository", &format!(r#"{{"github.repository":{{"merge":{written}}}}}"#));
        prop_assert_eq!(fault(&document).map(|_| ()), at(&["account", "repository", "github.repository", "merge"]));
    }
}
