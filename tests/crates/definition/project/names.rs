use core::fmt::Display;
use core::str::FromStr;
use core::time;

use proptest::collection::vec;
use proptest::sample::select;
use proptest::{prop_assert_eq, property_test};
use rstest::rstest;
use zirbana::app::process::{CronExpression, Http, RoutePath};
use zirbana::app::source::{BinaryName, ImageDigest, ImageRepository, RegistryHost, RootCertificate};
use zirbana::container::ImageReference;
use zirbana::daemon::{Program, WorkingDirectory};
use zirbana::errors::InvalidValue;
use zirbana::machine::{Certificate, Cipher, Compression, HostKeyAlgorithm, KeyExchange, Mac, PublicKey};
use zirbana::names::{ContainerVariable, Domain, Endpoint, Folder, Host, HttpsEndpoint, Key, Name, Platform, Threshold, UserName, VariableName};
use zirbana::provider::github::{Branch, Repository};
use zirbana::provider::google::BillingExport;
use zirbana::provider::incus::SocketPath;
use zirbana::provider::{DatabaseUrl, ProviderName};
use zirbana::quantities::{Days, Duration, Interval, Size};
use zirbana::reference::{Address, Id, Kind, ProcessReference, RecordedAddress, ZoneId};
use zirbana::resource::bucket::WebOrigin;
use zirbana::resource::postgres::{ExtensionName, ExtensionVersion};
use zirbana::route::Email;
use zirbana_project_tests::project;

// --- [VALUES] --------------------------------------------------------------------------

const PARTS: &[&str] = &["app:shop", "replica:3", "bucket:mainFiles", "queue:uploads-in", "subnet:10.0.1.0/24", "subnet:fd00::/48", "route-table", "zone:example.com"];

// --- [OPERATIONS] ----------------------------------------------------------------------

fn kept<T: FromStr + Display>(text: &str) -> Option<String> { text.parse::<T>().ok().map(|value| value.to_string()) }

fn found<T: FromStr<Err = InvalidValue>>(text: &str) -> Option<String> { text.parse::<T>().err().and_then(|invalid| invalid.found) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::name(kept::<Name>, &["a", "to-9l"], &["9to", "to-", "to--9", "tO"])]
#[case::key(kept::<Key>, &["Db_2x"], &["_db", "db_", "a__b", "1db", "a-b"])]
#[case::domain(kept::<Domain>, &["9.xn--bcher-kva.example"], &["example.com.", "-a.com", "a-.com", "a..b", "Example.com"])]
#[case::host(kept::<Host>, &["203.0.113.7", "2001:db8::7", "7box.example.com"], &["example.7", "box_1"])]
#[case::user(kept::<UserName>, &["first last", "-a1"], &["sy:nc", "a/b", "a\nb", " sync", "sync ", ".", "..", "1001", "-1"])]
#[case::platform(kept::<Platform>, &["linux/amd64", "linux/arm64/v8"], &["linux", "Linux/amd64", "linux/arm64/v8/x", "linux/release"])]
#[case::variable(kept::<VariableName>, &["_Log9"], &["1LOG", "A-B"])]
#[case::folder(kept::<Folder>, &["", ".", "./apps/..web", "sql/"], &["/srv", "..", "apps/../../web", "a\0b", "https://git.example/shop"])]
#[case::container_variable(kept::<ContainerVariable>, &["1.a"], &["", "MODE=x", "a\0b"])]
#[case::program(
    kept::<Program>,
    &["my sync%$x-y@z", "/opt/my app/../bin/-sync"],
    &["bin/sync", "/opt/sync/", "/opt/..", "..", ";", "+sync", "sy\nnc", "sy\"nc", "sy*nc"]
)]
#[case::working_directory(kept::<WorkingDirectory>, &["/", "/srv/..sync/a b"], &["srv/sync", "/srv/../sync", "/srv/sync ", "/srv/a\0b", "/srv/a\nb", "/srv/a\\"])]
#[case::cron(
    kept::<CronExpression>,
    &["*/15 0-6 1,15 JAN-MAR MON-FRI", "20/15 * * * *", "0 3 *,1 * sun-tue"],
    &["0 3 * *", "0 3 * * 5-7", "0 3 * SUN *", "*/0 * * * *", "0 /4 * * *", "0 3 * */FEB *", "0 0 30 2 *", "0 3 L * *", "0 3 * * 5#1"]
)]
#[case::binary(kept::<BinaryName>, &["worker", "my-app_2"], &["", "-worker", "bin/worker", "my app"])]
#[case::billing_export(
    kept::<BillingExport>,
    &["shop.billing.gcp_billing_export_resource_v1_0A1B2C_3D4E5F", "example.com:shop.billing.charges-view"],
    &["", "gcp_billing_export_v1_1", "billing.gcp_billing_export_v1_1", "shop.billing.", "shop.billing.a` WHERE TRUE"]
)]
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
#[case::branch(kept::<Branch>, &["release/1.2"], &["refs/heads/main", "-main", "a..b"])]
#[case::repository(kept::<Repository>, &["acme/shop.js"], &["acme", "/shop", "acme/a/b", "acme/.."])]
#[case::image_digest(
    kept::<ImageDigest>,
    &["ghcr.io/acme/shop@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"],
    &["ghcr.io/acme/shop:1", "ghcr.io/acme/shop@sha512:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a089f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"]
)]
#[case::image_reference(kept::<ImageReference>, &["ghcr.io/acme/shop:1.2"], &["", "ghcr.io/Acme/shop:1.2", "localhost:0/shop:1", "ghcr.io/acme/shop:"])]
#[case::image_repository(kept::<ImageRepository>, &["localhost:5000/shop"], &["ghcr.io", "ghcr.io/acme/shop:1", "Acme/shop", "localhost:0/shop", "localhost:65536/shop"])]
#[case::registry_host(
    kept::<RegistryHost>,
    &["registry.internal:5000", "registry:5000", "10.0.0.7", "localhost"],
    &["", "registry", "Registry.internal", "http://registry.internal", "registry.internal/shop", "studio:hush@registry.internal", "registry.internal:0", "registry.internal:65536", ".."]
)]
#[case::root_certificate(
    kept::<RootCertificate>,
    &["-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n", "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nMIIC\n-----END CERTIFICATE-----"],
    &["", "/etc/ssl/authority.pem", "-----BEGIN PRIVATE KEY-----\nMIIB\n-----END PRIVATE KEY-----"]
)]
#[case::probe(kept::<Http>, &["/", ":9100/ready?full=0"], &["health", "9100/a", ":+9100/a", "/a\u{a0}b", "/a#b"])]
#[case::route(kept::<RoutePath>, &["/", "/api/v%201"], &["", "api", "*", "/api?page=1", "/api#top", "/a pi", "/api\u{a0}"])]
#[case::email(kept::<Email>, &["ops@example.com"], &["", "ops", "Ops <ops@example.com>", "ops@"])]
#[case::extension(kept::<ExtensionName>, &["pg_trgm", "uuid-ossp"], &["", "-ossp", "uuid-", "uuid--ossp", "../vector"])]
#[case::extension_version(kept::<ExtensionVersion>, &["0.8.1", "1.0-beta"], &["", "1.0--1.1", "1/2"])]
#[case::endpoint(kept::<Endpoint>, &["https://a.example/v1", "http://192.0.2.1:4318/"], &["ftp://a.example/"])]
#[case::database(
    kept::<DatabaseUrl>,
    &["postgres://state.internal/studio", "postgresql://zirbana@state.internal/studio?sslmode=verify-full"],
    &["mysql://state.internal/studio", "postgresql://state.internal/", "postgresql:/studio", "postgresql://state.internal//"]
)]
#[case::https_endpoint(kept::<HttpsEndpoint>, &["https://a.example/v1"], &["http://a.example/v1"])]
#[case::web_origin(
    kept::<WebOrigin>,
    &["https://shop.example.com", "http://localhost:5173", "http://[::1]:8080"],
    &["*", "https://*.example.com", "https://shop.example.com/", "https://shop.example.com:443", "https://Shop.example.com", "shop.example.com", "ftp://shop.example.com", "null"]
)]
#[case::threshold(
    kept::<Threshold>,
    &["disk=above:0.9:10m:3m", "load=below:-1:1h 30m:3m", "heartbeat=absent:5m"],
    &["=absent:5m", "disk=near:0.9:10m:3m", "disk=above:0.9:10m", "disk=above:0.9:10:3m", "disk=above:0.9:10x:3m", "heartbeat=absent:0.9:5m", "heartbeat=absent:0s"]
)]
#[case::zone(kept::<ZoneId>, &["zone:2.0.192.in-addr.arpa", "zone:7box"], &["example.com", "zone:192.0.2.1", "zone:7"])]
#[case::environment(kept::<Id<{ Kind::Environment }>>, &["environment:pg"], &["environment:local", "production", "machine:web"])]
#[case::app(kept::<Id<{ Kind::App }>>, &["app:local", "app:pg"], &["app:shop/process:web"])]
#[case::process(kept::<ProcessReference>, &["app:shop/process:web"], &["app:shop", "app:shop/process:web/replica:1"])]
#[case::address(kept::<Address>, &["app:shop/runtime"], &["app", "shop", "release:x", "/app:shop", "app:shop/web", "app:shop/databse:db", "app:shop/24", "bucket:a-b_c"])]
#[case::recorded_address(
    kept::<RecordedAddress>,
    &["studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8", "studio/production/network:main/subnet:10.0.1.0/24@67e55044-10b1-426f-9247-bb680e5fe0c8"],
    &[
        "app:shop/database:db",
        "studio/production/app:shop",
        "studio/production@67e55044-10b1-426f-9247-bb680e5fe0c8",
        "studio/local/app:shop@67e55044-10b1-426f-9247-bb680e5fe0c8",
        "studio/production/app:shop@latest"
    ]
)]
#[case::duration(kept::<Duration>, &["1h 30m", "175307616h"], &["0s", "-5s", "1mo", "1s 1ns", "175307616h 1s"])]
#[case::days(kept::<Days>, &["7d", "65535d"], &["0d", "36h", "1d 1ms", "3000000000d"])]
#[case::interval(kept::<Interval>, &["1m", "45m", "7h", "84h", "168h"], &["36h", "48h", "7m", "61m", "90s", "14d", "1h 1ms"])]
#[case::size(kept::<Size>, &["9223372036854775807"], &["0", "8 EiB"])]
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
#[case::cipher_with_a_domain(found::<Cipher>, "chacha20-poly1035@openssh.com", "chacha20-poly1035@openssh.com")]
#[case::kind_of_an_identity(found::<ZoneId>, "machine:example.com", "machine:example.com")]
fn a_refusal_names_the_part_that_is_wrong(#[case] read: fn(&str) -> Option<String>, #[case] text: &str, #[case] want: &str) {
    assert_eq!(read(text).as_deref(), Some(want), "`{text}`");
}

#[rstest]
#[case::iso_8601(kept::<Duration>, "PT1H30M", "1h 30m")]
#[case::day_of_24_hours(kept::<Duration>, "1d", "24h")]
#[case::days_in_hours(kept::<Days>, "48h", "2d")]
#[case::size_in_a_unit(kept::<Size>, "50 MB", "50000000")]
#[case::repository_of_a_remote(kept::<Repository>, "acme/shop.git", "acme/shop")]
fn a_value_in_another_spelling_is_the_same_value(#[case] read: fn(&str) -> Option<String>, #[case] text: &str, #[case] want: &str) {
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
#[case::whole(time::Duration::from_secs(1), Some(1))]
#[case::a_microsecond_past(time::Duration::from_micros(1_000_001), Some(2))]
#[case::finer_than_a_microsecond(time::Duration::from_nanos(1_000_000_001), None)]
#[case::no_time(time::Duration::ZERO, None)]
fn a_deadline_keeps_its_microseconds_and_never_ends_early_in_whole_seconds(#[case] measured: time::Duration, #[case] seconds: Option<i64>) {
    let deadline = Duration::try_from(measured).ok();
    assert_eq!(deadline.map(|held| (held.seconds(), time::Duration::from(held))), seconds.map(|count| (count, measured)), "{measured:?}");
}

#[rstest]
#[case::in_its_login("postgresql://zirbana:hush@state.internal/studio")]
#[case::in_its_options("postgresql://zirbana@state.internal/studio?password=hush")]
#[case::of_its_key("postgresql://zirbana@state.internal/studio?sslpassword=hush")]
#[case::of_its_identity_provider("postgresql://zirbana@state.internal/studio?oauth_client_secret=hush")]
#[case::in_an_address_no_parser_reads("postgresql://zirbana:hush/x@state.internal/studio")]
fn a_password_in_a_store_address_is_refused_and_never_repeated(#[case] text: &str) {
    let repeated = text.parse::<DatabaseUrl>().err().map(|refusal| refusal.to_string().contains("hush"));
    assert_eq!(repeated, Some(false), "`{text}`");
}

#[rstest]
#[case::as_text(r#"{"secret":"hush"}"#, "{}")]
#[case::in_an_option(r#"{"secret":{"value":"hush"}}"#, "{}")]
#[case::in_a_list(r#"{"secret":["hush"]}"#, "{}")]
#[case::in_an_override(r#"{"secret":{}}"#, r#"{"stripeKey":"hush"}"#)]
#[case::as_a_plain_value_beside_another_type(r#""hush""#, r#"{"stripeKey":1}"#)]
#[case::as_a_reference_in_an_override(r#"{"secret":{}}"#, r#"{"stripeKey":{"secret":"hush"}}"#)]
fn a_secret_written_in_a_definition_is_refused_and_never_repeated(#[case] setting: &str, #[case] overriding: &str) {
    let app = format!(r#"{{"id":"app:shop","source":{{"node":{{"path":"shop"}}}},"settings":{{"stripeKey":{setting}}}}}"#);
    let environment = format!(r#"{{"id":"environment:production","overrides":[{{"app":"app:shop","settings":{overriding}}}]}}"#);
    let refusal = project(&format!(r#"{{"schema":"<version>","backend":"studio","apps":[{app}],"environments":[{environment}]}}"#)).err();
    assert_eq!(refusal.map(|refusal| format!("{refusal} {refusal:?}").contains("hush")), Some(false), "{setting} beside {overriding}");
}

#[rstest]
#[case::with_a_login("https://trial:hush@push.example.com:8443/v1/traces", "https://push.example.com:8443/v1/traces")]
#[case::with_a_token("https://push.example.com/api?token=hush&zone=eu", "https://push.example.com/api?token=withheld&zone=withheld")]
#[case::with_a_bare_secret("https://push.example.com/api?hush#hush", "https://push.example.com/api")]
fn an_address_shows_where_it_leads_and_nothing_it_was_trusted_with(#[case] text: &str, #[case] want: &str) -> Result<(), InvalidValue> {
    let (endpoint, https) = (text.parse::<Endpoint>()?, text.parse::<HttpsEndpoint>()?);
    assert_eq!([endpoint.to_string(), format!("{endpoint:?}"), endpoint.disclosed().as_ref().to_string(), https.disclosed().as_ref().to_string()], [want; 4]);
    Ok(())
}

#[test]
fn a_folder_stays_inside_the_one_above_it() -> Result<(), InvalidValue> {
    let [outer, inner, want] = ["./apps/portfolio", "./sql", "apps/portfolio/sql"].map(str::parse::<Folder>);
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
