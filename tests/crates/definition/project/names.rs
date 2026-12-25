use core::fmt::Display;
use core::str::FromStr;

use proptest::collection::vec;
use proptest::sample::select;
use proptest::{prop_assert_eq, property_test};
use rstest::rstest;
use zirbana::app::process::{CronExpression, Http, RoutePath};
use zirbana::app::source::{BinaryName, ImageDigest, ImageRepository};
use zirbana::container::ImageReference;
use zirbana::daemon::{Program, WorkingDirectory};
use zirbana::errors::InvalidValue;
use zirbana::machine::{Certificate, Cipher, Compression, HostKeyAlgorithm, KeyExchange, Mac, PublicKey};
use zirbana::names::{ContainerVariable, Domain, Endpoint, Folder, Host, HttpsEndpoint, Key, Name, Platform, UserName, VariableName};
use zirbana::provider::github::{Branch, Repository};
use zirbana::provider::incus::SocketPath;
use zirbana::provider::{DatabaseUrl, ProviderName};
use zirbana::quantities::{Days, Duration, Size};
use zirbana::reference::{Address, Id, Kind, ProcessReference, ZoneId};
use zirbana::resource::identity::RedirectUri;
use zirbana::resource::postgres::{ExtensionName, ExtensionVersion, Percent};
use zirbana::route::Email;
use zirbana_project_tests::project;

// --- [VALUES] --------------------------------------------------------------------------

const DIGEST: &str = "ghcr.io/acme/shop@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

const PARTS: &[&str] = &[
    "app:shop",
    "process:web",
    "replica:3",
    "database:mainDb",
    "queue:uploads-in",
    "bucket:Files",
    "network:main",
    "subnet:10.0.1.0/24",
    "subnet:fd00::/48",
    "route-table",
    "zone:example.com",
    "release",
];

// --- [OPERATIONS] ----------------------------------------------------------------------

fn kept<T: FromStr + Display>(text: &str) -> Option<String> { text.parse::<T>().ok().map(|value| value.to_string()) }

fn found<T: FromStr<Err = InvalidValue>>(text: &str) -> Option<String> { text.parse::<T>().err().and_then(|invalid| invalid.found) }

fn micros(text: &str) -> Option<u128> { text.parse::<Duration>().ok().map(|span| core::time::Duration::from(span).as_micros()) }

fn days(text: &str) -> Option<u128> { text.parse::<Days>().ok().map(|Days(days)| days.get().into()) }

fn percent(text: &str) -> Option<u128> { text.parse::<u8>().ok().and_then(|share| Percent::try_from(share).ok()).map(|share| share.get().get().into()) }

fn bytes(text: &str) -> Option<u128> { text.parse::<Size>().ok().map(|Size(bytes)| bytes.get().into()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::name(kept::<Name>, &["a", "to-ol-s1"], &["", "toOls", "9tools", "tools-", "xn--tools", "to_ols", "töols"])]
#[case::key(kept::<Key>, &["db", "apiURL", "a_b1"], &["", "_db", "db_", "a__b", "1db", "a-b"])]
#[case::domain(kept::<Domain>, &["a", "9.example.com", "xn--bcher-kva.example"], &["", "example.com.", ".com", "-a.com", "a-.com", "a..b", "Example.com", "*.example.com"])]
#[case::host(kept::<Host>, &["203.0.113.7", "2001:db8::7", "box.example.com", "7box"], &["", "example.7", "300.0.0.1", "box_1", "[::1]"])]
#[case::user(kept::<UserName>, &["_sync", "first last", "-a1"], &["", "sy:nc", "a/b", " sync", "sync ", ".", "..", "1001", "-1", "a\nb"])]
#[case::platform(kept::<Platform>, &["linux/amd64", "linux/arm64/v8"], &["linux", "linux/", "Linux/amd64", "linux/arm64/v8/x", "linux/release"])]
#[case::variable(kept::<VariableName>, &["_LOG9", "path"], &["", "1LOG", "API\nURL", "A-B"])]
#[case::folder(kept::<Folder>, &["", ".", "./apps/..web", "sql/"], &["/srv", "..", "apps/../../web", "a\0b"])]
#[case::container_variable(kept::<ContainerVariable>, &["1LOG", "a.b"], &["", "MODE=x", "a\0b"])]
#[case::program(
    kept::<Program>,
    &["sync", "my sync%$x-y@z", "/opt/my app/../bin/-sync"],
    &["", "bin/sync", "/", "/opt/sync/", "/opt/..", "..", ";", "-sync", "@sync", "/opt/sy\nnc", "sy\"nc", "sy\\nc", "sy?nc"]
)]
#[case::working_directory(kept::<WorkingDirectory>, &["/", "/srv/..sync/a b"], &["", "srv/sync", "/srv/../sync", "/srv/sync ", "/srv/a\0b", "/srv/a\nb", "/srv/a\\"])]
#[case::cron(
    kept::<CronExpression>,
    &["0 3 * * 6", "*/15 0-6 1,15 JAN-MAR MON-FRI", "0 0 29 2 *", "20/15 * * * *", "0 3 *,1 * sun-tue", "28 5,*/4,6-8 * * *"],
    &["0 3 * *", "0 0 3 * * 1", "0 3 * * 7", "0 3 * * FRI-SUN", "0 3 * * 1-7", "0 3 * SUN *", "*/0 * * * *", "0 /4 * * *", "0 3 * */FEB *", "60 3 * * *", "0 0 30 2 *", "@daily", "0 3 ? * *", "0 3 L * *"]
)]
#[case::binary(kept::<BinaryName>, &["worker", "my-app_2"], &["", "-worker", "bin/worker", "my app"])]
#[case::provider_name(kept::<ProviderName>, &["KVM 2", "projects/debian-cloud/global/images/family/debian-13"], &["", " ", "eu-west-1 ", "eu-\nwest-1"])]
#[case::public_key(
    kept::<PublicKey>,
    &["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti ops@example.com\n", "sk-ssh-ed25519@openssh.com AAAAGnNr"],
    &["", "ssh-ed25519", "AAAAC3NzaC1lZDI1NTE5", "/home/ops/.ssh/id_ed25519.pub", "ssh-ed25519-cert-v01@openssh.com AAAAIHNz", "ssh-ed25519 AAAAC3Nz\nssh-ed25519 AAAAC3Nz"]
)]
#[case::certificate(kept::<Certificate>, &["ssh-ed25519-cert-v01@openssh.com AAAAIHNz ops"], &["", "ssh-ed25519 AAAAC3Nz", "id_ed25519-cert.pub"])]
#[case::key_exchange(
    kept::<KeyExchange>,
    &["mlkem768x25519-sha256", "curve25519-sha256@libssh.org", "ecdh-sha2-nistp521", "diffie-hellman-group-exchange-sha256", "diffie-hellman-group1-sha1", "diffie-hellman-group18-sha512"],
    &["", "none", "curve25519", "ext-info-c", "kex-strict-c-v00@openssh.com", "diffie-hellman-group1-sha256"]
)]
#[case::host_key(kept::<HostKeyAlgorithm>, &["ssh-ed25519", "rsa-sha2-512", "ssh-mldsa87-p384"], &["", "ssh-dss", "ed25519", "x@y"])]
#[case::cipher(kept::<Cipher>, &["chacha20-poly1305@openssh.com", "aes128-gcm@openssh.com", "aes192-cbc"], &["", "none", "clear", "aes256", "aes192-gcm@openssh.com"])]
#[case::mac(kept::<Mac>, &["hmac-sha1", "hmac-sha2-512-etm@openssh.com"], &["", "none", "hmac-md5", "hmac-sha2-256-etm"])]
#[case::compression(kept::<Compression>, &["none", "zlib", "zlib@openssh.com"], &["", "gzip"])]
#[case::socket(kept::<SocketPath>, &["/run/incus/unix.socket"], &["", "/", "incus.socket", "/run/\0"])]
#[case::database_url(
    kept::<DatabaseUrl>,
    &["postgresql://zirbana@state.internal/studio?sslmode=verify-full"],
    &["", "state.internal/studio", "mysql://state.internal/studio", "postgresql:///studio", "postgresql://state.internal", "postgresql://state.internal//"]
)]
#[case::branch(kept::<Branch>, &["main", "release/1.2"], &["", "refs/heads/main", "-main", "a..b", "a b", "main.lock", "a/"])]
#[case::repository(kept::<Repository>, &["acme/shop.js"], &["acme", "acme/", "/shop", "acme/a/b", "acme/..", "ac me/shop"])]
#[case::image_digest(
    kept::<ImageDigest>,
    &[DIGEST],
    &["legacy:1.4", "Legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08", "legacy@sha256:9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08",
      "legacy@sha256:9f86", "localhost:0/a@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
      "legacy@sha512:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a089f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"]
)]
#[case::image_reference(kept::<ImageReference>, &["ghcr.io/acme/shop:1.2", DIGEST], &["", "ghcr.io/Acme/shop:1.2", "localhost:0/shop:1", "ghcr.io/acme/shop:"])]
#[case::image_repository(
    kept::<ImageRepository>,
    &["ghcr.io/acme/shop", "localhost:5000/shop"],
    &["", "ghcr.io", "localhost:5000", "ghcr.io/acme/shop:1", DIGEST, "ghcr.io/Acme/shop", "me:key@ghcr.io/acme/shop", "localhost:99999/shop"]
)]
#[case::probe(
    kept::<Http>,
    &["/", ":9100/health%2Fready?source=ready&full=0"],
    &["", "health", ":9100", ":+9100/a", ":0/a", ":65536/a", "9100/a", "/he alth", "/health\u{a0}", "/a#b"]
)]
#[case::route(kept::<RoutePath>, &["/", "/api/v%201"], &["", "api", "*", "/api?page=1", "/api#top", "/a pi", "/api\u{a0}"])]
#[case::email(kept::<Email>, &["ops@example.com"], &["", "ops", "Ops <ops@example.com>", "ops@"])]
#[case::redirect(
    kept::<RedirectUri>,
    &["com.example.shop:/callback", "https://shop.example/a", "http://localhost:1/a", "http://127.9.0.1/a", "http://[::1]/a"],
    &["", "/callback", "http://shop.example/a", "http://192.0.2.1/a", "https://shop.example/a#b"]
)]
#[case::extension(kept::<ExtensionName>, &["pg_trgm", "uuid-ossp"], &["", "-ossp", "uuid-", "uuid--ossp", "../vector"])]
#[case::extension_version(kept::<ExtensionVersion>, &["0.8.1", "1.0-beta"], &["", "1.0--1.1", "1/2"])]
#[case::endpoint(kept::<Endpoint>, &["https://a.example/v1", "http://192.0.2.1:4318/"], &["", "a.example", "ftp://a.example/", "unix:/run/a"])]
#[case::https_endpoint(kept::<HttpsEndpoint>, &["https://a.example/v1"], &["", "a.example", "http://a.example/v1", "https://"])]
#[case::zone(kept::<ZoneId>, &["zone:example.com", "zone:2.0.192.in-addr.arpa", "zone:7box"], &["example.com", "machine:example.com", "zone:Example.com", "zone:192.0.2.1", "zone:7"])]
#[case::environment(kept::<Id<{ Kind::Environment }>>, &["environment:pg"], &["environment:local", "production", "machine:web", "environment:Web"])]
#[case::app(kept::<Id<{ Kind::App }>>, &["app:local", "app:pg"], &["app", "app:", "app:shop/process:web"])]
#[case::process(kept::<ProcessReference>, &["app:shop/process:web"], &["app:shop", "process:web", "app:shop/database:db"])]
#[case::address(kept::<Address>, &["app:shop/runtime"], &["", "app", "shop", "app:shop/", "/app:shop", "app:Shop", "release:x", "app:shop/databse:db", "app:shop/24", "network:main/subnet:10.0.1.0"])]
fn a_text_its_grammar_admits_is_kept_as_written_and_any_other_is_refused(#[case] read: fn(&str) -> Option<String>, #[case] admitted: &[&str], #[case] refused: &[&str]) {
    assert_eq!(admitted.iter().map(|text| read(text)).collect::<Vec<_>>(), admitted.iter().map(|text| Some((*text).to_owned())).collect::<Vec<_>>());
    assert_eq!(refused.iter().filter(|text| read(text).is_some()).collect::<Vec<_>>(), Vec::<&&str>::new(), "each of these is refused");
}

#[rstest]
#[case::unknown_kind(found::<Address>, "app:shop/databse:db", "databse:db")]
#[case::part_of_an_address(found::<Address>, "network:main/subnet:10.0.1/24/gateway", "subnet:10.0.1/24")]
#[case::name_of_an_identity(found::<Id<{ Kind::Machine }>>, "machine:Web", "Web")]
#[case::domain_of_a_zone(found::<ZoneId>, "zone:Example.com", "Example.com")]
#[case::address_in_place_of_a_zone(found::<ZoneId>, "zone:192.0.2.1", "192.0.2.1")]
#[case::kind_of_an_identity(found::<ZoneId>, "machine:example.com", "machine:example.com")]
fn a_refusal_names_the_part_that_is_wrong(#[case] read: fn(&str) -> Option<String>, #[case] text: &str, #[case] want: &str) {
    assert_eq!(read(text).as_deref(), Some(want), "`{text}`");
}

#[rstest]
#[case::name(kept::<Name>, "a".repeat(63), "a".repeat(64))]
#[case::domain_label(kept::<Domain>, "a".repeat(63), "a".repeat(64))]
#[case::domain(kept::<Domain>, format!("{}a", "a.".repeat(126)), format!("{}aa", "a.".repeat(126)))]
#[case::program_name(kept::<Program>, format!("{}a", "é".repeat(127)), "é".repeat(128))]
#[case::program_path_name(kept::<Program>, format!("/opt/{}", "a".repeat(255)), format!("/opt/{}", "a".repeat(256)))]
#[case::program_path(kept::<Program>, format!("{}a", "/a".repeat(511)), format!("{}aa", "/a".repeat(511)))]
fn a_text_is_admitted_up_to_its_limit_in_bytes(#[case] read: fn(&str) -> Option<String>, #[case] last: String, #[case] past: String) {
    assert_eq!((read(&last).as_ref(), read(&past)), (Some(&last), None), "{} and {} bytes", last.len(), past.len());
}

#[rstest]
#[case::friendly(micros, "1h 30m", Some(5_400_000_000))]
#[case::iso_8601(micros, "PT1H30M", Some(5_400_000_000))]
#[case::day_of_24_hours(micros, "1d", Some(86_400_000_000))]
#[case::no_time(micros, "0s", None)]
#[case::time_before_now(micros, "-5s", None)]
#[case::month(micros, "1mo", None)]
#[case::finer_than_a_microsecond(micros, "1s 1ns", None)]
#[case::week(micros, "1w", Some(604_800_000_000))]
#[case::longest_time(micros, "175307616h", Some(631_107_417_600_000_000))]
#[case::time_past_the_longest(micros, "175307616h 1s", None)]
#[case::whole_days(days, "P7D", Some(7))]
#[case::days_in_hours(days, "48h", Some(2))]
#[case::part_of_a_day(days, "36h", None)]
#[case::no_day(days, "0d", None)]
#[case::most_days(days, "65535d", Some(65_535))]
#[case::days_past_the_most(days, "3000000000d", None)]
#[case::whole(percent, "100", Some(100))]
#[case::no_percent(percent, "0", None)]
#[case::more_than_whole(percent, "101", None)]
#[case::decimal_unit(bytes, "50 MB", Some(50_000_000))]
#[case::binary_unit(bytes, "8GiB", Some(8 << 30))]
#[case::largest_size(bytes, "9223372036854775807 B", Some((1 << 63) - 1))]
#[case::no_byte(bytes, "0", None)]
#[case::size_past_the_largest(bytes, "8 EiB", None)]
fn a_quantity_reads_in_its_unit_or_not_at_all(#[case] read: fn(&str) -> Option<u128>, #[case] text: &str, #[case] want: Option<u128>) {
    assert_eq!(read(text), want, "`{text}`");
}

#[rstest]
#[case::a_microsecond_past("1s 1us", 2)]
#[case::a_microsecond_short("999999us", 1)]
#[case::whole("1s", 1)]
fn a_deadline_in_whole_seconds_never_ends_early(#[case] text: &str, #[case] want: i64) -> Result<(), InvalidValue> {
    assert_eq!(text.parse::<Duration>()?.seconds(), want, "`{text}`");
    Ok(())
}

#[rstest]
#[case::in_its_login("postgresql://zirbana:hush@state.internal/studio")]
#[case::in_its_options("postgresql://zirbana@state.internal/studio?password=hush")]
#[case::of_its_key("postgresql://zirbana@state.internal/studio?sslpassword=hush")]
#[case::in_an_address_no_parser_reads("postgresql://zirbana:hush/x@state.internal/studio")]
fn a_password_in_a_store_address_is_refused_and_never_repeated(#[case] text: &str) {
    let refusal = text.parse::<DatabaseUrl>().err().map(|refusal| refusal.to_string().contains("hush"));
    assert_eq!(refusal, Some(false), "`{text}`");
}

#[rstest]
#[case::as_text(r#"{"secret":"hush"}"#, "{}")]
#[case::in_an_option(r#"{"secret":{"value":"hush"}}"#, "{}")]
#[case::in_a_list(r#"{"secret":["hush"]}"#, "{}")]
#[case::in_an_override(r#"{"secret":{}}"#, r#"{"stripeKey":"hush"}"#)]
#[case::as_a_reference_in_an_override(r#"{"secret":{}}"#, r#"{"stripeKey":{"secret":"hush"}}"#)]
fn a_secret_written_in_a_definition_is_refused_and_never_repeated(#[case] setting: &str, #[case] overriding: &str) {
    let app = format!(r#"{{"id":"app:shop","source":{{"node":{{"path":"shop"}}}},"settings":{{"stripeKey":{setting}}}}}"#);
    let environment = format!(r#"{{"id":"environment:production","overrides":[{{"app":"app:shop","settings":{overriding}}}]}}"#);
    let refusal = project(&format!(r#"{{"schema":"<version>","backend":"studio","apps":[{app}],"environments":[{environment}]}}"#)).err();
    assert_eq!(refusal.map(|refusal| format!("{refusal} {refusal:?}").contains("hush")), Some(false), "{setting} beside {overriding}");
}

#[rstest]
#[case::both_from_their_current_folder("./apps/portfolio", "./sql", "apps/portfolio/sql")]
#[case::outer_empty("", "sql/./schema", "sql/schema")]
#[case::inner_empty("./apps/docs", "", "apps/docs")]
fn a_folder_inside_another_drops_what_names_no_folder(#[case] outer: &str, #[case] inner: &str, #[case] want: &str) -> Result<(), InvalidValue> {
    let [outer, inner, want] = [outer, inner, want].map(str::parse::<Folder>);
    assert_eq!(outer?.join(&inner?), want?);
    Ok(())
}

#[property_test]
fn an_address_is_its_parts_and_moves_with_the_one_above_it(
    #[strategy = vec(select(PARTS), 1..3)] above: Vec<&'static str>,
    #[strategy = vec(select(PARTS), 0..3)] below: Vec<&'static str>,
    #[strategy = vec(select(PARTS), 1..3)] target: Vec<&'static str>,
) {
    let read = |parts: &[&[&str]]| parts.concat().join("/").parse::<Address>();
    let (parent, address) = (read(&[&above])?, read(&[&above, &below])?);
    prop_assert_eq!((address.to_string(), address.segments().len()), ([above.clone(), below.clone()].concat().join("/"), above.len() + below.len()));
    prop_assert_eq!(read(&[&above, &["runtime"]])?.parent(), Some(parent.clone()));
    prop_assert_eq!((parent.contains(&address), address.contains(&parent)), (true, below.is_empty()));
    prop_assert_eq!(address.moved(&parent, &read(&[&target])?), Some(read(&[&target, &below])?));
}
