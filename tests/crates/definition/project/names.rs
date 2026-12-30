use core::{assert_matches, error::Error, fmt::Display, str::FromStr, time};

use itertools::Itertools;
use proptest::{collection::vec, prop_assert_eq, property_test, sample::select};
use rstest::rstest;
use zirbana::app::process::{Grpc, Http, Probe, Ready};
use zirbana::app::source::{BinaryName, ImageDigest};
use zirbana::container::ImageReference;
use zirbana::daemon::{Program, WorkingDirectory};
use zirbana::delivery::{Branch, CronExpression, Repository};
use zirbana::errors::{InvalidValue, Site};
use zirbana::file::{DaemonPath, FilePath};
use zirbana::machine::{Certificate, Cipher, Compression, HostKeyAlgorithm, KeyExchange, Mac, PublicKey};
use zirbana::names::{BuildkitEndpoint, ContainerVariable, Domain, Email, Endpoint, Folder, Host, Hostname, HttpsEndpoint, Key, Name, Platform, RoutePath, UserName, VariableName};
use zirbana::provider::{DatabaseUrl, ProviderName};
use zirbana::quantities::{Days, Duration, Interval, Size};
use zirbana::reference::{Address, Id, Kind, ProcessReference, Producer, RecordedAddress, ZoneId};
use zirbana::registry::{ImageRepository, RegistryHost, RootCertificate};
use zirbana::resource::Copies;
use zirbana::resource::bucket::WebOrigin;
use zirbana::resource::postgres::{ExtensionName, ExtensionVersion};
use zirbana::route::Subdomain;
use zirbana::{DocumentError, provider::google::BillingExport, provider::incus::SocketPath};
use zirbana_project_tests::{decode, project};

// --- [FIXTURES] ------------------------------------------------------------------------

const ADDRESS_SEGMENTS: &[&str] =
    &["app:shop", "replica:3", "bucket:mainFiles", "queue:uploads-in", "subnet:10.0.1.0/24", "subnet:fd00::/48", "route-table", "zone:example.com", "route:*.example.com"];

fn canonical<T: FromStr + Display>(text: &str) -> Option<String> { text.parse::<T>().ok().map(|value| value.to_string()) }

fn invalid_part<T: FromStr<Err = InvalidValue>>(text: &str) -> Option<String> { text.parse::<T>().err().and_then(|invalid| invalid.found) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PARSING]

#[rstest]
#[case::name(canonical::<Name>, &["a", "to-9l"], &["9to", "to-", "to--9", "tO"])]
#[case::key(canonical::<Key>, &["Db_2x"], &["_db", "db_", "a__b", "1db", "a-b"])]
#[case::domain(canonical::<Domain>, &["9.xn--bcher-kva.example"], &["example.com.", "-a.com", "a-.com", "a..b", "Example.com"])]
#[case::host(canonical::<Host>, &["203.0.113.7", "2001:db8::7", "7box.example.com"], &["example.7", "box_1"])]
#[case::user(canonical::<UserName>, &["first last", "-a1"], &["sy:nc", "a/b", "a\nb", " sync", "sync ", ".", "..", "1001", "-1"])]
#[case::platform(canonical::<Platform>, &["linux/amd64", "linux/arm64/v8"], &["linux", "Linux/amd64", "linux/arm64/v8/x", "linux/release"])]
#[case::variable(canonical::<VariableName>, &["_Log9"], &["1LOG", "A-B"])]
#[case::folder(canonical::<Folder>, &["", ".", "./apps/..web", "sql/"], &["/srv", "..", "apps/../../web", "a\0b", "https://git.example/shop"])]
#[case::file_path(canonical::<FilePath>, &["/etc/a b/..conf"], &["", "/", "etc/a", "/etc/", "/etc//a", "/etc/./a", "/etc/../a", "/etc/a\0b"])]
#[case::daemon_path(canonical::<DaemonPath>, &["~/.config/shop.toml", "/etc/shop.toml"], &["~", "~shop/a", "~/../a"])]
#[case::container_variable(canonical::<ContainerVariable>, &["1.a"], &["", "MODE=x", "a\0b"])]
#[case::program(
    canonical::<Program>,
    &["my sync%$x-y@z", "/opt/my app/../bin/-sync"],
    &["bin/sync", "/opt/sync/", "/opt/..", "..", ";", "+sync", "sy\nnc", "sy\"nc", "sy*nc"]
)]
#[case::working_directory(canonical::<WorkingDirectory>, &["/", "/srv/..sync/a b"], &["srv/sync", "/srv/../sync", "/srv/sync ", "/srv/a\0b", "/srv/a\nb", "/srv/a\\"])]
#[case::cron(
    canonical::<CronExpression>,
    &["*/15 0-6 1,15 JAN-MAR MON-FRI", "20/15 * * * *", "0 3 *,1 * sun-tue"],
    &["0 3 * *", "0 3 * * 5-7", "0 3 * SUN *", "*/0 * * * *", "0 /4 * * *", "0 3 * */FEB *", "0 0 30 2 *", "0 3 L * *", "0 3 * * 5#1"]
)]
#[case::binary(canonical::<BinaryName>, &["worker", "my-app_2"], &["", "-worker", "bin/worker", "my app"])]
#[case::billing_export(
    canonical::<BillingExport>,
    &["shop.billing.gcp_billing_export_resource_v1_0A1B2C_3D4E5F", "example.com:shop.billing.charges-view"],
    &["", "gcp_billing_export_v1_1", "billing.gcp_billing_export_v1_1", "shop.billing.", "shop.billing.a` WHERE TRUE"]
)]
#[case::provider_name(canonical::<ProviderName>, &["KVM 2", "projects/debian-cloud/global/images/family/debian-13"], &["", " ", "eu-west-1 ", "eu-\nwest-1"])]
#[case::public_key(
    canonical::<PublicKey>,
    &["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti ops@example.com\n", "sk-ssh-ed25519@openssh.com AAAAGnNr"],
    &["", "ssh-ed25519", "AAAAC3NzaC1lZDI1NTE5", "/home/ops/.ssh/id_ed25519.pub", "ssh-ed25519-cert-v01@openssh.com AAAAIHNz", "ssh-ed25519 AAAAC3Nz\nssh-ed25519 AAAAC3Nz"]
)]
#[case::certificate(canonical::<Certificate>, &["ssh-ed25519-cert-v01@openssh.com AAAAIHNz ops"], &["", "ssh-ed25519 AAAAC3Nz", "id_ed25519-cert.pub"])]
#[case::key_exchange(
    canonical::<KeyExchange>,
    &["mlkem768x25519-sha256", "curve25519-sha256@libssh.org", "ecdh-sha2-nistp521", "diffie-hellman-group-exchange-sha256", "diffie-hellman-group1-sha1", "diffie-hellman-group18-sha512"],
    &["", "none", "curve25519", "ext-info-c", "kex-strict-c-v00@openssh.com", "diffie-hellman-group1-sha256"]
)]
#[case::host_key(canonical::<HostKeyAlgorithm>, &["ssh-ed25519", "rsa-sha2-512", "ssh-mldsa87-p384"], &["", "ssh-dss", "ed25519", "x@y"])]
#[case::cipher(canonical::<Cipher>, &["chacha20-poly1305@openssh.com", "aes128-gcm@openssh.com", "aes192-cbc"], &["", "none", "clear", "aes256", "aes192-gcm@openssh.com"])]
#[case::mac(canonical::<Mac>, &["hmac-sha1", "hmac-sha2-512-etm@openssh.com"], &["", "none", "hmac-md5", "hmac-sha2-256-etm"])]
#[case::compression(canonical::<Compression>, &["none", "zlib", "zlib@openssh.com"], &["", "gzip"])]
#[case::socket(canonical::<SocketPath>, &["/run/incus/unix.socket"], &["", "/", "incus.socket", "/run/\0"])]
#[case::branch(canonical::<Branch>, &["release/1.2"], &["refs/heads/main", "-main", "a..b"])]
#[case::repository(canonical::<Repository>, &["acme/shop.js"], &["acme", "/shop", "acme/a/b", "acme/.."])]
#[case::image_digest(
    canonical::<ImageDigest>,
    &["ghcr.io/acme/shop@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"],
    &["ghcr.io/acme/shop:1", "ghcr.io/acme/shop@sha512:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a089f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"]
)]
#[case::image_reference(canonical::<ImageReference>, &["ghcr.io/acme/shop:1.2"], &["", "ghcr.io/Acme/shop:1.2", "localhost:0/shop:1", "ghcr.io/acme/shop:"])]
#[case::image_repository(canonical::<ImageRepository>, &["localhost:5000/shop"], &["ghcr.io", "ghcr.io/acme/shop:1", "Acme/shop", "localhost:0/shop", "localhost:65536/shop"])]
#[case::registry_host(
    canonical::<RegistryHost>,
    &["registry.internal:5000", "registry:5000", "10.0.0.7", "localhost"],
    &["", "registry", "Registry.internal", "registry-.internal", "http://registry.internal", "registry.internal/shop", "studio:hush@registry.internal", "registry.internal:0",
        "registry.internal:65536", ".."]
)]
#[case::root_certificate(
    canonical::<RootCertificate>,
    &["-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n", "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nMIIC\n-----END CERTIFICATE-----"],
    &["", "/etc/ssl/authority.pem", "-----BEGIN PRIVATE KEY-----\nMIIB\n-----END PRIVATE KEY-----"]
)]
#[case::probe(
    canonical::<Http>,
    &["/", ":9100/ready?full=0", "/?next=//other/health"],
    &["health", "9100/a", ":+9100/a", ":09100/a", ":65536/a", "//other/health", ":9100//other/health", "/a\u{a0}b", "/a#b"]
)]
#[case::grpc_probe(canonical::<Grpc>, &["", "/", ":9090", ":9090/orders.v1.Orders"], &["orders", ":09090/", ":65536/", "/orders/Get", "/a b"])]
#[case::route(canonical::<RoutePath>, &["/", "/api/v%201"], &["", "api", "*", "//other/api", "/api?page=1", "/api#top", "/a pi", "/api\u{a0}"])]
#[case::subdomain(canonical::<Subdomain>, &["www", "eu.api", "*", "*.eu"], &["", "*eu", "*.", "eu.*", "*.*", "*.*.eu"])]
#[case::hostname(canonical::<Hostname>, &["example.com", "*.example.com"], &["*", "*.*.example.com", "www.*.example.com", "*example.com", "Shop.example.com"])]
#[case::email(canonical::<Email>, &["ops@example.com"], &["", "ops", "Ops <ops@example.com>", "ops@"])]
#[case::extension(canonical::<ExtensionName>, &["pg_trgm", "uuid-ossp"], &["", "-ossp", "uuid-", "uuid--ossp", "../vector"])]
#[case::extension_version(canonical::<ExtensionVersion>, &["0.8.1", "1.0-beta"], &["", "1.0--1.1", "1/2"])]
#[case::endpoint(canonical::<Endpoint>, &["https://a.example/v1", "http://192.0.2.1:4318/"], &["ftp://a.example/"])]
#[case::database(
    canonical::<DatabaseUrl>,
    &["postgres://state.internal/studio", "postgresql://zirbana@state.internal/studio?sslmode=verify-full"],
    &["mysql://state.internal/studio", "postgresql://state.internal/", "postgresql:/studio", "postgresql://state.internal//"]
)]
#[case::https_endpoint(canonical::<HttpsEndpoint>, &["https://a.example/v1"], &["http://a.example/v1"])]
#[case::buildkit_endpoint(
    canonical::<BuildkitEndpoint>,
    &["tcp://builder.internal:1234", "unix:///run/buildkit/buildkitd.sock"],
    &["tcp:builder", "tcp://builder.internal", "tcp://builder.internal:1234/run", "unix://", "unix://builder.internal/run", "https://builder.internal:1234"]
)]
#[case::web_origin(
    canonical::<WebOrigin>,
    &["https://shop.example.com", "http://localhost:5173", "http://[::1]:8080"],
    &["*", "https://*.example.com", "https://shop.example.com/", "https://shop.example.com:443", "https://Shop.example.com", "shop.example.com", "ftp://shop.example.com", "null"]
)]
#[case::zone(canonical::<ZoneId>, &["zone:2.0.192.in-addr.arpa", "zone:7box"], &["example.com", "zone:192.0.2.1", "zone:7"])]
#[case::environment(canonical::<Id<{ Kind::Environment }>>, &["environment:pg"], &["environment:local", "production", "machine:web"])]
#[case::app(canonical::<Id<{ Kind::App }>>, &["app:local", "app:pg"], &["app:shop/process:web"])]
#[case::process(canonical::<ProcessReference>, &["app:shop/process:web"], &["app:shop", "app:shop/process:web/replica:1"])]
#[case::address(canonical::<Address>, &["app:shop/runtime"], &["app", "shop", "release:x", "/app:shop", "app:shop/web", "app:shop/databse:db", "app:shop/24", "bucket:a-b_c"])]
#[case::recorded_address(
    canonical::<RecordedAddress>,
    &["studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8", "studio/production/network:main/subnet:10.0.1.0/24", "studio/production/app:shop"],
    &[
        "app:shop/database:db",
        "studio/production@67e55044-10b1-426f-9247-bb680e5fe0c8",
        "studio/local/app:shop@67e55044-10b1-426f-9247-bb680e5fe0c8",
        "studio/production/app:shop@latest"
    ]
)]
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
#[case::account_at_the_authority("ingress/certificate", None)]
#[case::operation_on_that_account("operation/ingress/certificate", None)]
#[case::operation_on_an_entrance("operation/machine:web/ingress", None)]
#[case::object_of_another_backend("studio/production/app:shop/database:db", Some("studio/production"))]
#[case::object_of_a_backend_called_like_a_kind("services/release/app:shop/database:db", Some("services/release"))]
fn only_an_object_behind_a_backend_and_its_environment_comes_from_another_one(#[case] text: &str, #[case] elsewhere: Option<&str>) {
    let read = text.parse::<Producer>().map(|producer| if let Producer::Recorded(RecordedAddress { producer, .. }) = producer { Some(producer.to_string()) } else { None });
    assert_eq!(read.ok(), Some(elsewhere.map(str::to_owned)), "`{text}`");
}

#[test]
fn compiling_a_rust_definition_refuses_a_probe_that_changes_the_backend() -> Result<(), Box<dyn Error>> {
    let mut document = decode(r#"{"schema":"<version>","backend":"studio","apps":[{"id":"app:shop","source":{"node":{"path":"shop"}},"processes":{"api":{"port":8080}}}]}"#)?;
    let app = document.apps.first_mut().ok_or("missing app")?;
    let (name, process) = app.processes.iter_mut().next().ok_or("missing process")?;
    let at = Site::from(&app.id).keys(&["processes", name.as_ref(), "keep", "ready"]);
    process.keep.ready = Some(Ready { probe: Probe::Http(Http { port: None, path: "//other/health".parse()? }), within: Ready::within() });
    assert_matches!(document.compile(), Err(DocumentError::Rules { refusals, .. }) if refusals.iter().map(|fault| &fault.at).eq([&at]));
    Ok(())
}

#[rstest]
#[case::unknown_kind(invalid_part::<Address>, "app:shop/databse:db", "databse:db")]
#[case::part_of_an_address(invalid_part::<Address>, "network:main/subnet:10.0.1/24/gateway", "subnet:10.0.1/24")]
#[case::name_of_an_identity(invalid_part::<Id<{ Kind::Machine }>>, "machine:Web", "Web")]
#[case::domain_of_a_zone(invalid_part::<ZoneId>, "zone:Example.com", "Example.com")]
#[case::address_in_place_of_a_zone(invalid_part::<ZoneId>, "zone:192.0.2.1", "192.0.2.1")]
#[case::cipher_with_a_domain(invalid_part::<Cipher>, "chacha20-poly1035@openssh.com", "chacha20-poly1035@openssh.com")]
#[case::kind_of_an_identity(invalid_part::<ZoneId>, "machine:example.com", "machine:example.com")]
fn parse_errors_identify_the_invalid_part(#[case] read: fn(&str) -> Option<String>, #[case] text: &str, #[case] want: &str) {
    assert_eq!(read(text).as_deref(), Some(want), "`{text}`");
}

#[rstest]
#[case::iso_8601(canonical::<Duration>, "PT1H30M", "1h 30m")]
#[case::day_of_24_hours(canonical::<Duration>, "1d", "24h")]
#[case::days_in_hours(canonical::<Days>, "48h", "2d")]
#[case::size_in_a_unit(canonical::<Size>, "50 MB", "50000000")]
#[case::repository_of_a_remote(canonical::<Repository>, "acme/shop.git", "acme/shop")]
fn alternate_spellings_produce_canonical_values(#[case] read: fn(&str) -> Option<String>, #[case] text: &str, #[case] want: &str) {
    assert_eq!(read(text).as_deref(), Some(want), "`{text}`");
}

#[rstest]
#[case::name(canonical::<Name>, "a".repeat(63), "a".repeat(64))]
#[case::domain_label(canonical::<Domain>, "a".repeat(63), "a".repeat(64))]
#[case::domain(canonical::<Domain>, format!("{}a", "a.".repeat(126)), format!("{}aa", "a.".repeat(126)))]
#[case::program_name(canonical::<Program>, format!("{}a", "é".repeat(127)), "é".repeat(128))]
#[case::program_path_name(canonical::<Program>, format!("/opt/{}", "a".repeat(255)), format!("/opt/{}", "a".repeat(256)))]
#[case::program_path(canonical::<Program>, format!("{}a", "/a".repeat(511)), format!("{}aa", "/a".repeat(511)))]
fn length_limits_count_bytes(#[case] read: fn(&str) -> Option<String>, #[case] last: String, #[case] past: String) {
    assert_eq!((read(&last).as_ref(), read(&past)), (Some(&last), None), "{} and {} bytes", last.len(), past.len());
}

#[rstest]
#[case::whole(time::Duration::from_secs(1), Some(1))]
#[case::a_microsecond_past(time::Duration::from_micros(1_000_001), Some(2))]
#[case::finer_than_a_microsecond(time::Duration::from_nanos(1_000_000_001), None)]
#[case::no_time(time::Duration::ZERO, None)]
fn deadlines_preserve_microseconds_and_round_up_to_whole_seconds(#[case] measured: time::Duration, #[case] seconds: Option<i64>) {
    let deadline = Duration::try_from(measured).ok();
    assert_eq!(deadline.map(|held| (held.seconds(), time::Duration::from(held))), seconds.map(|count| (count, measured)), "{measured:?}");
}

// --- [REDACTION]

#[rstest]
#[case::in_its_login("postgresql://zirbana:hush@state.internal/studio")]
#[case::in_its_options("postgresql://zirbana@state.internal/studio?password=hush")]
#[case::of_its_key("postgresql://zirbana@state.internal/studio?sslpassword=hush")]
#[case::of_its_identity_provider("postgresql://zirbana@state.internal/studio?oauth_client_secret=hush")]
#[case::in_an_address_no_parser_reads("postgresql://zirbana:hush/x@state.internal/studio")]
fn database_urls_reject_passwords_without_echoing_them(#[case] text: &str) {
    let repeated = text.parse::<DatabaseUrl>().err().map(|refusal| refusal.to_string().contains("hush"));
    assert_eq!(repeated, Some(false), "`{text}`");
}

#[rstest]
#[case::in_an_option(r#"{"secret":{"value":"hush"}}"#, "{}")]
#[case::in_a_list(r#"{"secret":["hush"]}"#, "{}")]
#[case::in_an_override(r#"{"secret":{}}"#, r#"{"stripeKey":"hush"}"#)]
#[case::as_a_plain_value_beside_another_type(r#""hush""#, r#"{"stripeKey":1}"#)]
#[case::as_a_reference_in_an_override(r#"{"secret":{}}"#, r#"{"stripeKey":{"secret":"hush"}}"#)]
fn definitions_reject_literal_secrets_without_echoing_them(#[case] setting: &str, #[case] overriding: &str) {
    let app = format!(r#"{{"id":"app:shop","source":{{"node":{{"path":"shop"}}}},"settings":{{"stripeKey":{setting}}}}}"#);
    let environment = format!(r#"{{"id":"environment:production","overrides":[{{"app":"app:shop","settings":{overriding}}}]}}"#);
    let refusal = project(&format!(r#"{{"schema":"<version>","backend":"studio","apps":[{app}],"environments":[{environment}]}}"#)).err();
    assert_eq!(refusal.map(|refusal| format!("{refusal} {refusal:?}").contains("hush")), Some(false), "{setting} beside {overriding}");
}

#[rstest]
#[case::with_a_login("https://trial:hush@push.example.com:8443/v1/traces", "https://push.example.com:8443/v1/traces")]
#[case::with_a_token("https://push.example.com/api?token=hush&zone=eu", "https://push.example.com/api?token=withheld&zone=withheld")]
#[case::with_a_bare_secret("https://push.example.com/api?hush#hush", "https://push.example.com/api")]
fn endpoints_hide_credentials_and_query_values(#[case] text: &str, #[case] want: &str) -> Result<(), InvalidValue> {
    let (endpoint, https) = (text.parse::<Endpoint>()?, text.parse::<HttpsEndpoint>()?);
    assert_eq!([endpoint.to_string(), format!("{endpoint:?}"), https.to_string()], [want; 3]);
    Ok(())
}

// --- [PATHS_AND_ADDRESSES]

#[test]
fn joining_folders_removes_current_directory_components() -> Result<(), InvalidValue> {
    let [outer, inner, want] = ["./apps/portfolio", "./sql", "apps/portfolio/sql"].map(str::parse::<Folder>);
    assert_eq!(outer?.join(&inner?), want?);
    Ok(())
}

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

#[test]
fn an_abandoned_order_names_its_object_and_its_request() -> Result<(), InvalidValue> {
    let (disk, request) = ("disk:data", "00000000-0000-0000-0000-000000000007");
    let order = format!("{disk}/order:{request}").parse::<Address>()?;
    assert_eq!(order.order().map(|(object, request)| (object.to_string(), request.to_string())), Some((disk.to_owned(), request.to_owned())));
    assert_eq!(order.ancestors().map(|address| address.to_string()).collect_vec(), [order.to_string(), disk.to_owned()]);
    assert_eq!(disk.parse::<Address>()?.order(), None);
    Ok(())
}

#[test]
fn operating_records_belong_to_their_subject() -> Result<(), InvalidValue> {
    let (app, process) = ("app:shop".parse::<Address>()?, "app:shop/process:web".parse::<Address>()?);
    let record = "operation/app:shop/process:web".parse::<Address>()?;
    assert_eq!((process.operation(), record.subject(), record.root()), (record.clone(), process, app.root()));
    assert_eq!([app.contains(&record), record.contains(&record), record.contains(&app)], [true, true, false]);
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
