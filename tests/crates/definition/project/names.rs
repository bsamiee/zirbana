use core::fmt::Display;
use core::str::FromStr;
use core::time;
use std::path::PathBuf;

use proptest::collection::vec;
use proptest::sample::select;
use proptest::{prop_assert_eq, property_test};
use rstest::rstest;
use zirbana::app::process::{CronExpression, Http};
use zirbana::app::source::{ImageDigest, ImageRepository};
use zirbana::daemon::{Program, WorkingDirectory};
use zirbana::errors::InvalidValue;
use zirbana::names::{ContainerVariable, Domain, Folder, Host, Key, Name, Platform, UserName, VariableName};
use zirbana::network::{Endpoint, HttpsEndpoint};
use zirbana::provider::DatabaseUrl;
use zirbana::provider::github::{Branch, Repository};
use zirbana::quantities::{Days, Duration, Interval, Size};
use zirbana::reference::{Address, Id, Kind, ProcessReference, ZoneId};
use zirbana::resource::identity::RedirectUri;

// --- [VALUES] --------------------------------------------------------------------------

const PARTS: &[&str] = &["app:shop", "replica:3", "artifact:linux/arm64/v8", "bucket:mainFiles", "queue:uploads-in", "subnet:10.0.1.0/24", "static-route:fd00::/48", "route-table", "zone:example.com"];

// --- [OPERATIONS] ----------------------------------------------------------------------

fn kept<T: FromStr + Display>(text: &str) -> Option<String> { text.parse::<T>().ok().map(|value| value.to_string()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::name(kept::<Name>, &["a", "to-9l"], &["9to", "to-", "to--9", "tO"])]
#[case::key(kept::<Key>, &["Db_2x"], &["_db", "db_", "a__b", "1db", "a-b"])]
#[case::domain(kept::<Domain>, &["9.xn--bcher-kva.example"], &["example.com.", "-a.com", "a-.com", "a..b", "Example.com"])]
#[case::host(kept::<Host>, &["203.0.113.7", "2001:db8::7", "7box.example.com"], &["example.7", "box_1"])]
#[case::user(kept::<UserName>, &["first last", "-a1"], &["sy:nc", "a/b", "a\nb", " sync", "sync ", ".", "..", "1001", "-1"])]
#[case::platform(kept::<Platform>, &["linux/amd64", "linux/arm64/v8"], &["linux", "Linux/amd64", "linux/arm64/v8/x", "linux/release"])]
#[case::variable(kept::<VariableName>, &["_Log9"], &["1LOG", "A-B"])]
#[case::container_variable(kept::<ContainerVariable>, &["1.a"], &["", "MODE=x", "a\0b"])]
#[case::program(
    kept::<Program>,
    &["my sync%$x-y@z", "/opt/my app/../bin/-sync"],
    &["bin/sync", "/opt/sync/", "/opt/..", "..", ";", "+sync", "sy\nnc", "sy\"nc", "sy*nc"]
)]
#[case::working_directory(kept::<WorkingDirectory>, &["/", "/srv/..sync/a b"], &["srv/sync", "/srv/../sync", "/srv/sync ", "/srv/a\0b"])]
#[case::cron(kept::<CronExpression>, &["*/15 0-6 1,15 JAN-MAR MON-FRI"], &["0 3 * *", "0 3 * * 5-7", "0 3 *,1 * *", "0 0 30 2 *", "0 3 L * *", "0 3 * * 5#1"])]
#[case::branch(kept::<Branch>, &["release/1.2"], &["-main", "a..b"])]
#[case::repository(kept::<Repository>, &["acme/shop.js"], &["acme", "/shop", "acme/a/b", "acme/.."])]
#[case::image_digest(
    kept::<ImageDigest>,
    &["ghcr.io/acme/shop@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"],
    &["ghcr.io/acme/shop:1", "ghcr.io/acme/shop@sha512:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a089f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"]
)]
#[case::image_repository(kept::<ImageRepository>, &["localhost:5000/shop"], &["ghcr.io/acme/shop:1", "Acme/shop", "localhost:0/shop", "localhost:65536/shop"])]
#[case::probe(kept::<Http>, &["/", ":9100/ready?full=0"], &["health", "9100/a", ":+9100/a", "/a\u{a0}b", "/a#b"])]
#[case::redirect(
    kept::<RedirectUri>,
    &["com.example.shop:/callback", "https://shop.example/a", "http://localhost:1/a", "http://127.9.0.1/a", "http://[::1]/a"],
    &["/callback", "http://shop.example/a", "http://192.0.2.1/a", "http://[2001:db8::1]/a"]
)]
#[case::endpoint(kept::<Endpoint>, &["https://a.example/v1", "http://192.0.2.1:4318/"], &["ftp://a.example/"])]
#[case::database(
    kept::<DatabaseUrl>,
    &["postgres://state.internal/studio", "postgresql://zirbana@state.internal/studio?sslmode=verify-full"],
    &["mysql://state.internal/studio", "postgresql://state.internal/", "postgresql:/studio"]
)]
#[case::https_endpoint(kept::<HttpsEndpoint>, &["https://a.example/v1"], &["http://a.example/v1"])]
#[case::zone(kept::<ZoneId>, &["zone:example.com"], &["example.com"])]
#[case::environment(kept::<Id<{ Kind::Environment }>>, &["environment:pg"], &["environment:local", "production", "machine:web"])]
#[case::app(kept::<Id<{ Kind::App }>>, &["app:local"], &["app:pg"])]
#[case::process(kept::<ProcessReference>, &["app:shop/process:web"], &["app:shop", "app:shop/process:web/replica:1"])]
#[case::address(kept::<Address>, &["app:shop/runtime"], &["app", "shop", "release:x", "/app:shop", "app:shop/web", "app:shop/web:x", "bucket:a-b_c"])]
#[case::duration(kept::<Duration>, &["1h 30m"], &["0s", "-5s", "1mo", "1s 1ns"])]
#[case::days(kept::<Days>, &["7d"], &["0d", "36h", "1d 1ms"])]
#[case::interval(kept::<Interval>, &["1m", "45m", "7h", "84h", "168h"], &["36h", "48h", "7m", "61m", "90s", "14d", "1h 1ms"])]
#[case::size(kept::<Size>, &["18446744073709551614"], &["0", "16 EiB"])]
fn a_text_its_grammar_admits_is_kept_as_written_and_any_other_is_refused(#[case] read: fn(&str) -> Option<String>, #[case] admitted: &[&str], #[case] refused: &[&str]) {
    assert_eq!(admitted.iter().map(|text| read(text)).collect::<Vec<_>>(), admitted.iter().map(|text| Some((*text).to_owned())).collect::<Vec<_>>());
    assert_eq!(refused.iter().filter(|text| read(text).is_some()).collect::<Vec<_>>(), Vec::<&&str>::new(), "each of these is refused");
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
fn a_password_in_a_store_address_is_refused_and_never_repeated(#[case] text: &str) {
    let repeated = text.parse::<DatabaseUrl>().err().map(|refusal| refusal.to_string().contains("hush"));
    assert_eq!(repeated, Some(false), "`{text}`");
}

#[test]
fn a_folder_stays_inside_the_one_above_it() -> Result<(), InvalidValue> {
    let folder = |text: &str| Folder::try_from(PathBuf::from(text));
    assert_eq!(folder("./apps/portfolio")?.join(&folder("./sql")?).to_str(), Some("apps/portfolio/sql"));
    assert_eq!(["/sql", "sql/../.."].map(|text| folder(text).ok()), [None, None]);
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
