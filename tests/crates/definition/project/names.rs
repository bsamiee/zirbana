use core::fmt::{Debug, Display};
use core::{str::FromStr, time};

use itertools::Itertools;
use proptest::{collection::vec, prop_assert_eq, property_test, sample::select};
use rstest::rstest;
use zirbana::app::process::{Grpc, Http};
use zirbana::app::source::ImageDigest;
use zirbana::container::ImageReference;
use zirbana::daemon::{Program, WorkingDirectory};
use zirbana::delivery::{Branch, CronExpression, Repository};
use zirbana::errors::InvalidValue;
use zirbana::file::{DaemonPath, FilePath};
use zirbana::machine::{Cipher, PublicKey};
use zirbana::names::{BuildkitEndpoint, Domain, Email, Endpoint, Folder, Host, HttpsEndpoint, Name, Platform, RoutePath, UserName};
use zirbana::provider::{DatabaseUrl, google::BillingExport};
use zirbana::quantities::{Days, Duration, Interval, Size};
use zirbana::reference::{Address, Id, Kind, ProcessReference, Producer, RecordedAddress, ZoneId};
use zirbana::registry::{ImageRepository, RegistryHost, RootCertificate};
use zirbana::resource::Copies;
use zirbana::resource::bucket::WebOrigin;
use zirbana::resource::postgres::ExtensionName;
use zirbana::route::Subdomain;

// --- [FIXTURES] ------------------------------------------------------------------------

const ADDRESS_SEGMENTS: &[&str] =
    &["app:shop", "replica:3", "bucket:mainFiles", "queue:uploads-in", "subnet:10.0.1.0/24", "subnet:fd00::/48", "route-table", "zone:example.com", "route:*.example.com"];

fn canonical<T: FromStr + Display>(text: &str) -> Option<String> { text.parse::<T>().ok().map(|value| value.to_string()) }

fn traced<T: FromStr + Debug>(text: &str) -> Option<String> { text.parse::<T>().ok().map(|value| format!("{value:?}")) }

fn invalid_part<T: FromStr<Err = InvalidValue>>(text: &str) -> Option<String> { text.parse::<T>().err().and_then(|invalid| invalid.found) }

fn supplier(text: &str) -> Option<String> {
    match text.parse::<Producer>().ok()? {
        Producer::Declared(address) => Some(address.to_string()),
        Producer::Recorded(RecordedAddress { producer, .. }) => Some(producer.to_string()),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SPELLINGS]

#[rstest]
#[case::name(canonical::<Name>, &["a", "to-9l"], &["9to", "to-", "to--9", "tO"])]
#[case::domain(canonical::<Domain>, &["9.xn--bcher-kva.example"], &["example.com.", "-a.com", "a-.com", "a..b", "Example.com"])]
#[case::host(canonical::<Host>, &["203.0.113.7", "2001:db8::7", "7box.example.com"], &["example.7", "box_1"])]
#[case::user(canonical::<UserName>, &["first last", "-a1"], &["sy:nc", "a/b", "a\nb", " sync", "sync ", ".", "..", "1001", "-1"])]
#[case::platform(canonical::<Platform>, &["linux/amd64", "linux/arm64/v8"], &["linux", "Linux/amd64", "linux/arm64/v8/x", "linux/release"])]
#[case::folder(canonical::<Folder>, &["", ".", "./apps/..web", "sql/"], &["/srv", "..", "apps/../../web", "a\0b"])]
#[case::file_path(canonical::<FilePath>, &["/etc/a b/..conf"], &["", "/", "etc/a", "/etc/", "/etc//a", "/etc/./a", "/etc/../a", "/etc/a\0b"])]
#[case::daemon_path(canonical::<DaemonPath>, &["~/.config/shop.toml", "/etc/shop.toml"], &["~", "~shop/a", "~/../a"])]
#[case::program(canonical::<Program>, &["my sync%$x-y@z", "/opt/my app/../bin/-sync"], &["bin/sync", "/opt/sync/", "/opt/..", "..", ";", "+sync", "sy\nnc", "sy\"nc", "sy*nc"])]
#[case::working_directory(canonical::<WorkingDirectory>, &["/", "/srv/..sync/a b"], &["srv/sync", "/srv/../sync", "/srv/sync ", "/srv/a\0b", "/srv/a\nb", "/srv/a\\"])]
#[case::cron(canonical::<CronExpression>, &["*/15 0-6 1,15 JAN-MAR MON-FRI"], &["0 3 * *", "0 3 * * 5-7", "0 3 * SUN *", "*/0 * * * *", "0 0 30 2 *", "0 3 L * *", "0 3 * * 5#1"])]
#[case::billing_export(canonical::<BillingExport>, &["example.com:shop.billing.charges-view"], &["billing.gcp_billing_export_v1_1", "shop.billing.", "shop.billing.a` WHERE TRUE"])]
#[case::public_key(canonical::<PublicKey>, &["sk-ssh-ed25519@openssh.com AAAAGnNr ops\n"], &["ssh-ed25519", "ssh-ed25519-cert-v01@openssh.com AAAAIHNz", "ssh-ed25519 AAAAC3Nz\nssh-ed25519 AAAAC3Nz"])]
#[case::branch(canonical::<Branch>, &["release/1.2"], &["refs/heads/main", "-main", "a..b"])]
#[case::repository(canonical::<Repository>, &["acme/shop.js"], &["acme", "/shop", "acme/a/b", "acme/.."])]
#[case::image_digest(canonical::<ImageDigest>, &["ghcr.io/acme/shop@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"], &["ghcr.io/acme/shop:1"])]
#[case::image_reference(canonical::<ImageReference>, &["ghcr.io/acme/shop:1.2"], &["", "ghcr.io/Acme/shop:1.2", "localhost:0/shop:1", "ghcr.io/acme/shop:"])]
#[case::image_repository(canonical::<ImageRepository>, &["localhost:5000/shop"], &["ghcr.io", "ghcr.io/acme/shop:1", "Acme/shop", "localhost:0/shop", "localhost:65536/shop"])]
#[case::registry_host(canonical::<RegistryHost>, &["registry:5000", "10.0.0.7", "localhost"], &["registry", "Registry.internal", "http://registry", "registry.internal/shop", "registry:0"])]
#[case::root_certificate(
    canonical::<RootCertificate>,
    &["-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n"],
    &["/etc/ssl/authority.pem", "-----BEGIN PRIVATE KEY-----\nMIIB\n-----END PRIVATE KEY-----"]
)]
#[case::probe(canonical::<Http>, &["/", ":9100/ready?full=0", "/?next=//other/health"], &["health", "9100/a", ":09100/a", ":65536/a", "//other/health", ":9100//other/health", "/a\u{a0}b", "/a#b"])]
#[case::grpc_probe(canonical::<Grpc>, &["", "/", ":9090", ":9090/orders.v1.Orders"], &["orders", ":09090/", ":65536/", "/orders/Get", "/a b"])]
#[case::route(canonical::<RoutePath>, &["/", "/api/v%201"], &["", "api", "*", "//other/api", "/api?page=1", "/api#top", "/a pi", "/api\u{a0}"])]
#[case::subdomain(canonical::<Subdomain>, &["www", "eu.api", "*", "*.eu"], &["", "*eu", "*.", "eu.*", "*.*", "*.*.eu"])]
#[case::email(canonical::<Email>, &["ops@example.com"], &["", "ops", "Ops <ops@example.com>", "ops@"])]
#[case::extension(canonical::<ExtensionName>, &["pg_trgm", "uuid-ossp"], &["", "-ossp", "uuid-", "uuid--ossp", "../vector"])]
#[case::database(canonical::<DatabaseUrl>, &["postgresql://zirbana@state.internal/studio?sslmode=verify-full"], &["mysql://state.internal/studio", "postgresql://state.internal/"])]
#[case::buildkit(canonical::<BuildkitEndpoint>, &["tcp://builder.internal:1234", "unix:///run/buildkitd.sock"], &["tcp://builder.internal", "unix://builder/run", "https://builder:1234"])]
#[case::web_origin(canonical::<WebOrigin>, &["https://a.example", "http://[::1]:8080"], &["*", "https://*.a.example", "https://a.example/", "https://a.example:443", "https://A.example", "null"])]
#[case::zone(canonical::<ZoneId>, &["zone:2.0.192.in-addr.arpa", "zone:7box"], &["example.com", "zone:192.0.2.1", "zone:7"])]
#[case::environment(canonical::<Id<{ Kind::Environment }>>, &["environment:pg"], &["environment:local", "production", "machine:web"])]
#[case::process(canonical::<ProcessReference>, &["app:shop/process:web"], &["app:shop", "app:shop/process:web/replica:1"])]
#[case::address(canonical::<Address>, &["app:shop/runtime"], &["app", "shop", "release:x", "/app:shop", "app:shop/web", "app:shop/databse:db", "app:shop/24", "bucket:a-b_c"])]
#[case::producer(canonical::<Producer>, &["app:shop/database:db", "machine:web", "studio/production/machine:web"], &["studio/production", "studio/machine:web", "shop"])]
#[case::duration(canonical::<Duration>, &["1h 30m", "175307616h"], &["0s", "-5s", "1mo", "1s 1ns", "175307616h 1s"])]
#[case::days(canonical::<Days>, &["7d", "65535d"], &["0d", "36h", "1d 1ms", "3000000000d"])]
#[case::interval(canonical::<Interval>, &["1m", "45m", "7h", "84h", "168h"], &["36h", "48h", "7m", "61m", "90s", "14d", "1h 1ms"])]
#[case::size(canonical::<Size>, &["9223372036854775807"], &["0", "8 EiB"])]
fn parsers_preserve_valid_spellings_and_reject_invalid_input(#[case] read: fn(&str) -> Option<String>, #[case] admitted: &[&str], #[case] refused: &[&str]) {
    assert_eq!(admitted.iter().copied().map(read).collect_vec(), admitted.iter().map(|text| Some((*text).to_owned())).collect_vec());
    assert_eq!(refused.iter().copied().filter(|text| read(text).is_some()).collect_vec(), Vec::<&str>::new(), "accepted invalid input");
}

#[rstest]
#[case::duration_in_iso_8601(canonical::<Duration>, "PT1H30M", "1h 30m")]
#[case::day_of_24_hours(canonical::<Duration>, "1d", "24h")]
#[case::days_in_hours(canonical::<Days>, "48h", "2d")]
#[case::size_in_a_unit(canonical::<Size>, "50 MB", "50000000")]
#[case::repository_of_a_remote(canonical::<Repository>, "acme/shop.git", "acme/shop")]
#[case::endpoint_with_a_login(canonical::<Endpoint>, "https://trial:hush@push.example.com:8443/v1/traces", "https://push.example.com:8443/v1/traces")]
#[case::endpoint_with_a_token(canonical::<HttpsEndpoint>, "https://push.example.com/api?token=hush&zone=eu", "https://push.example.com/api?token=withheld&zone=withheld")]
#[case::endpoint_with_a_bare_secret(canonical::<Endpoint>, "https://push.example.com/api?hush#hush", "https://push.example.com/api")]
#[case::endpoint_with_a_login_in_a_trace(traced::<Endpoint>, "https://trial:hush@push.example.com/api?token=hush", "https://push.example.com/api?token=withheld")]
#[case::account_at_an_authority(supplier, "operation/ingress/certificate", "operation/ingress/certificate")]
#[case::object_of_another_backend(supplier, "studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8", "studio/production")]
#[case::object_of_a_backend_called_like_a_kind(supplier, "services/release/app:shop/database:db", "services/release")]
fn values_read_as_what_they_stand_for_and_print_no_credential(#[case] read: fn(&str) -> Option<String>, #[case] text: &str, #[case] want: &str) {
    assert_eq!(read(text).as_deref(), Some(want), "`{text}`");
}

#[rstest]
#[case::unknown_kind(invalid_part::<Address>, "app:shop/databse:db", "databse:db")]
#[case::part_of_an_address(invalid_part::<Address>, "network:main/subnet:10.0.1/24/gateway", "subnet:10.0.1/24")]
#[case::cipher_with_a_domain(invalid_part::<Cipher>, "chacha20-poly1035@openssh.com", "chacha20-poly1035@openssh.com")]
fn parse_errors_identify_the_invalid_part(#[case] read: fn(&str) -> Option<String>, #[case] text: &str, #[case] want: &str) {
    assert_eq!(read(text).as_deref(), Some(want), "`{text}`");
}

#[rstest]
#[case::name(canonical::<Name>, "a".repeat(63), "a".repeat(64))]
#[case::domain_label(canonical::<Domain>, "a".repeat(63), "a".repeat(64))]
#[case::domain(canonical::<Domain>, format!("{}a", "a.".repeat(126)), format!("{}aa", "a.".repeat(126)))]
#[case::program_name(canonical::<Program>, format!("{}a", "é".repeat(127)), "é".repeat(128))]
#[case::program_path(canonical::<Program>, format!("{}a", "/a".repeat(511)), format!("{}aa", "/a".repeat(511)))]
fn length_limits_count_bytes(#[case] read: fn(&str) -> Option<String>, #[case] last: String, #[case] past: String) {
    assert_eq!((read(&last).as_ref(), read(&past)), (Some(&last), None), "{} and {} bytes", last.len(), past.len());
}

#[rstest]
#[case::a_microsecond_past(time::Duration::from_micros(1_000_001), Some(2))]
#[case::finer_than_a_microsecond(time::Duration::from_nanos(1_000_000_001), None)]
#[case::no_time(time::Duration::ZERO, None)]
fn deadlines_preserve_microseconds_and_round_up_to_whole_seconds(#[case] measured: time::Duration, #[case] seconds: Option<i64>) {
    let deadline = Duration::try_from(measured).ok();
    assert_eq!(deadline.map(|held| (held.seconds(), time::Duration::from(held))), seconds.map(|count| (count, measured)), "{measured:?}");
}

// --- [ADDRESSES]

#[property_test]
fn an_address_contains_the_addresses_below_it(#[strategy = vec(select(ADDRESS_SEGMENTS), 1..3)] above: Vec<&'static str>, #[strategy = vec(select(ADDRESS_SEGMENTS), 0..3)] below: Vec<&'static str>) {
    let join = |prefix: &[&str], suffix: &[&str]| [prefix, suffix].into_iter().flatten().join("/");
    let text = join(&above, &below);
    let parent = above.join("/").parse::<Address>()?;
    let address = text.parse::<Address>()?;
    prop_assert_eq!((address.to_string(), address.segments().len()), (text, above.len() + below.len()));
    prop_assert_eq!((parent.contains(&address), address.contains(&parent)), (true, below.is_empty()));
    prop_assert_eq!(join(&above, &["runtime"]).parse::<Address>()?.parent(), Some(parent));
}

#[rstest]
#[case::operation("operation/app:shop/process:web", "app:shop/process:web", None)]
#[case::order_without_an_answer("disk:data/order:00000000-0000-0000-0000-000000000007", "disk:data/order:00000000-0000-0000-0000-000000000007", Some("disk:data"))]
fn a_record_belongs_to_its_subject_and_an_order_names_its_object(#[case] text: &str, #[case] subject: &str, #[case] ordered: Option<&str>) -> Result<(), InvalidValue> {
    let record = text.parse::<Address>()?;
    let owner = Address::from(record.root().clone());
    assert_eq!((record.subject().to_string(), record.order().map(|(object, _)| object.to_string())), (subject.to_owned(), ordered.map(str::to_owned)));
    assert_eq!([owner.contains(&record), record.contains(&owner)], [true, false], "what claims `{owner}` covers `{record}`");
    Ok(())
}

// --- [PATTERNS]

#[rstest]
#[case::whole_name("cart", &["cart"], &["carts", "a cart", ""])]
#[case::beginning("session:*", &["session:", "session:7", "session:a*b"], &["session", "a session:7"])]
#[case::both_ends("*mail*", &["mail", "e-mail:7"], &["mai", "ma-il"])]
#[case::parts_that_overlap("ab*ba", &["abba", "ab-ba"], &["aba", "ab"])]
#[case::parts_in_order("a*b*c*d", &["abcd", "a-c-b-b-c-d"], &["a-c-b-d", "abc"])]
#[case::characters_of_other_patterns("[a-z]?", &["[a-z]?"], &["ab", "b?"])]
fn a_pattern_omits_the_names_its_star_can_complete(#[case] pattern: &str, #[case] omitted: &[&str], #[case] copied: &[&str]) -> Result<(), InvalidValue> {
    let copies = Copies { omit: [pattern.parse()?].into() };
    let names = omitted.iter().chain(copied).filter(|name| copies.omits(name.as_bytes())).copied().collect::<Vec<_>>();
    assert_eq!(names, omitted, "names `{pattern}` omits");
    Ok(())
}
