#![feature(array_try_map, default_field_values)]

use core::assert_matches;
use core::error::Error;
use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::LazyLock;

use jiff::Timestamp;
use nonempty_collections::nev;
use opentelemetry_proto::tonic::metrics::v1::{metric::Data, number_data_point::Value};
use redis::{ConnectionAddr, IntoConnectionInfo};
use rstest::rstest;
use secrecy::SecretString;
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::net::TcpListener;
use tokio::time::sleep;
use url::Host;
use zirbana_docker::{ContainerSpec, Namespace, Project};
use zirbana_valkey::container::{ServerConfig, Storage};
use zirbana_valkey::{ADMINISTRATOR, Access, Changes, Endpoint, Engine, Grant, Login, Scope, Server, ServerSample, Snapshot, Tls, ValkeyError, key_prefix};

// --- [MODULES] -------------------------------------------------------------------------

mod host;

// --- [VALUES] --------------------------------------------------------------------------

static PASSWORD: LazyLock<SecretString> = LazyLock::new(|| "zirbana-trial".into());

const CLOCK: &str = "+OK\r\n*2\r\n$10\r\n1767000000\r\n$3\r\n250\r\n";

// --- [FIXTURES] ------------------------------------------------------------------------

fn bootstrap() -> Login<'static> { Login { user: ADMINISTRATOR, password: &PASSWORD } }

fn config(engine: Engine, storage: Storage) -> ServerConfig<'static> { ServerConfig { engine, storage, administrator: bootstrap(), .. } }

fn container(settings: BTreeMap<String, String>) -> Result<ContainerSpec, Box<dyn Error>> {
    let image = format!("docker.io/library/valkey@sha256:{:064}", 0).parse()?;
    Ok(ServerConfig { settings, ..config(Engine::Valkey, Storage::Durable { volume: None }) }.container(&Project::new(Namespace::new("trial"), "shop"), "carts", image, None)?)
}

async fn copied(replies: &str, timeout: Option<Duration>, transfer: impl AsyncFnOnce(&mut DuplexStream) -> io::Result<()>) -> Result<(Timestamp, Vec<u8>), ValkeyError> {
    let (client, mut server) = duplex(64);
    let serving = async {
        received(&mut server, b"255.255.255\r\n").await?;
        server.write_all(replies.as_bytes()).await?;
        received(&mut server, b"SYNC\r\n").await?;
        transfer(&mut server).await?;
        server.shutdown().await?;
        pending::<io::Result<!>>().await
    };
    let copying = async {
        let snapshot = Snapshot::over(client, bootstrap(), timeout).await?;
        let (captured, mut dataset) = (snapshot.captured, Vec::new());
        snapshot.write(&mut dataset).await?;
        Ok((captured, dataset))
    };
    tokio::select! {
        Err(source) = serving => Err(ValkeyError::Snapshot { source }),
        outcome = copying => outcome,
    }
}

async fn received(client: &mut (impl AsyncRead + Unpin), end: &[u8]) -> io::Result<()> {
    let mut requests = Vec::new();
    while !requests.ends_with(end) && client.read_buf(&mut requests).await? > 0 {}
    Ok(())
}

fn plant(folder: &Path, files: &[(&str, &str)]) -> io::Result<()> {
    files.iter().map(|(file, content)| (folder.join(file), content)).try_for_each(|(file, content)| {
        fs_err::create_dir_all(file.parent().unwrap_or(folder))?;
        fs_err::write(file, content)
    })
}

fn planted(folder: &Path) -> io::Result<BTreeMap<String, String>> {
    let found = Command::new("find").args([".", "-type", "f"]).current_dir(folder).output()?;
    let files = str::from_utf8(&found.stdout).map_err(io::Error::other)?.lines().filter_map(|file| file.strip_prefix("./"));
    files.map(|file| Ok((file.to_owned(), fs_err::read_to_string(folder.join(file))?))).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONNECTIONS]

#[test]
fn a_prefix_ends_at_its_only_colon_and_holds_no_wildcard() {
    let prefixes = [("shop_cart-2.a~b", "shop_cart-2.a~b:"), ("shop:cart", "shop%3Acart:"), ("shop%3Acart", "shop%253Acart:"), (r"*?[\]", "%2A%3F%5B%5C%5D:"), ("a\u{a0}b", "a%C2%A0b:")];
    assert_eq!(prefixes.map(|(user, _)| key_prefix(user)), prefixes.map(|(_, prefix)| prefix));
}

#[rstest]
#[case::domain(Host::Domain("carts.example.com".to_owned()), "carts.example.com")]
#[case::ipv6(Host::Ipv6(core::net::Ipv6Addr::LOCALHOST), "::1")]
fn a_client_reads_from_a_url_what_the_endpoint_and_its_login_state(#[case] host: Host<String>, #[case] address: &str) -> Result<(), Box<dyn Error>> {
    const SYMBOLS: &str = "p%25 /?#[@]:+\u{e9}";
    let (port, password) = (NonZero::new(6380).ok_or("no port")?, SecretString::from(SYMBOLS));
    let login = Login { user: "shop:cart", password: &password };
    let schemes = [Tls::Disabled, Tls::Platform, Tls::Authority(String::new()), Tls::Unverified].map(|tls| Endpoint { host: host.clone(), port, tls }.url(login).map(|url| url.scheme().to_owned()));
    assert_eq!(schemes, ["redis", "rediss", "rediss", "rediss"].map(|scheme| Ok(scheme.to_owned())));
    let read = Endpoint { host, port, tls: Tls::Disabled }.url(login)?.into_connection_info()?;
    assert_eq!((read.addr(), read.redis_settings().username(), read.redis_settings().password()), (&ConnectionAddr::Tcp(address.to_owned(), port.get()), Some("shop:cart"), Some(SYMBOLS)));
    Ok(())
}

#[tokio::test]
async fn a_server_that_falls_silent_is_given_up_at_the_deadline_of_its_caller() -> Result<(), Box<dyn Error>> {
    const LIMIT: Duration = Duration::from_millis(250);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let endpoint = Endpoint::loopback(listener.local_addr()?.port().try_into()?);
    assert_matches!(Server::connect(&endpoint, bootstrap(), LIMIT).await, Err(ValkeyError::Connection { port, source, .. }) if port == endpoint.port && source.kind() == io::ErrorKind::TimedOut);

    let (client, mut peer) = duplex(1 << 10);
    let greeting = async {
        _ = peer.read(&mut [0; 1 << 10]).await?;
        peer.write_all(b"+OK\r\n+OK\r\n+OK\r\n").await
    };
    let (greeted, server) = tokio::join!(greeting, Server::over(client, bootstrap(), Some(LIMIT)));
    greeted?;
    let reader = Grant { scope: Scope::Namespace { name: "books", access: Access::Read }, passwords: nev![bootstrap().password] };
    let outcome = server?.reconcile(&Changes { users: [("reader", Some(reader))].into(), .. }).await.map_err(Vec::from);
    assert_matches!(outcome.as_ref().map_err(Vec::as_slice), Err([ValkeyError::Command { command: "COMMAND", subject: None, source }]) if source.is_timeout());
    Ok(())
}

// --- [SERVERS]

#[test]
fn an_option_the_configuration_writes_itself_cannot_be_written_twice() -> Result<(), Box<dyn Error>> {
    let refused = container([("AppendOnly".to_owned(), "no".to_owned())].into()).map(drop).err().ok_or("the option was written twice")?;
    assert_matches!(*refused.downcast::<ValkeyError>()?, ValkeyError::Configured { name } if name == "AppendOnly");
    Ok(())
}

#[rstest]
#[case::exchange(
    &[("appendonlydir/keys", "former"), ("dump.rdb", "saved"), ("restore-1/incoming", "copy"), ("restore-1/former/.made", "")],
    &[("appendonly.aof", "copy"), ("loading-1", ""), ("restore-1/former/appendonlydir/keys", "former"), ("restore-1/former/dump.rdb", "saved"), ("restore-1/former/.made", "")]
)]
#[case::exchange_behind_a_copy_that_never_loaded(
    &[("appendonlydir/keys", "first"), ("loading-1", ""), ("restore-1/former/appendonlydir/keys", "former"), ("restore-2/incoming", "second"), ("restore-2/former/.made", "")],
    &[
        ("appendonly.aof", "second"), ("loading-2", ""), ("restore-1/former/appendonlydir/keys", "former"), ("restore-2/former/appendonlydir/keys", "first"),
        ("restore-2/former/loading-1", ""), ("restore-2/former/.made", ""),
    ]
)]
#[case::return_of_the_former_data(
    &[("appendonlydir/keys", "copy"), ("loading-1", ""), ("restore-1/former/appendonlydir/keys", "former"), ("restore-1/former/dump.rdb", "saved"), ("restore-1/undo", "")],
    &[("appendonlydir/keys", "former"), ("dump.rdb", "saved"), ("restore-1.next/incoming", ""), ("restore-1.next/undo", "")]
)]
#[case::return_of_data_an_exchange_had_begun_to_move(
    &[("dump.rdb", "saved"), ("restore-1/former/appendonlydir/keys", "former"), ("restore-1/incoming", "copy"), ("restore-1/undo", "")],
    &[("appendonlydir/keys", "former"), ("dump.rdb", "saved"), ("restore-1.next/incoming", "copy"), ("restore-1.next/undo", "")]
)]
#[case::return_of_a_copy_that_never_loaded(
    &[("appendonly.aof", "second"), ("loading-2", ""), ("restore-2/former/appendonlydir/keys", "first"), ("restore-2/former/loading-1", ""), ("restore-2/undo", "")],
    &[("appendonlydir/keys", "first"), ("loading-1", ""), ("restore-2.next/incoming", ""), ("restore-2.next/undo", "")]
)]
#[case::return_of_the_data_below_a_copy_that_was_undone(
    &[("appendonlydir/keys", "first"), ("loading-1", ""), ("restore-1/former/appendonlydir/keys", "former"), ("restore-1/undo", ""), ("restore-2.next/incoming", ""), ("restore-2.next/undo", "")],
    &[("appendonlydir/keys", "former"), ("restore-1.next/incoming", ""), ("restore-1.next/undo", ""), ("restore-2.next/incoming", ""), ("restore-2.next/undo", "")]
)]
#[case::return_ahead_of_another_exchange(
    &[
        ("appendonlydir/keys", "second"), ("loading-2", ""), ("restore-2/former/appendonlydir/keys", "former"), ("restore-2/undo", ""),
        ("restore-1/incoming", "first"), ("restore-1/former/.made", ""),
    ],
    &[
        ("appendonly.aof", "first"), ("loading-1", ""), ("restore-1/former/appendonlydir/keys", "former"), ("restore-1/former/.made", ""),
        ("restore-2.next/incoming", ""), ("restore-2.next/undo", ""),
    ]
)]
fn data_ends_whole_in_its_place_wherever_a_start_is_cut(#[case] before: &[(&str, &str)], #[case] after: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    const NOT_FOUND: Option<i32> = Some(127);
    const STEPS: &str = r#"step() {
    count=$((${count:-0} + 1))
    [ "$count" -ne "$CUT" ] || kill -KILL $$
    command "$@"
}
mv() { step mv "$@"; }
rm() { step rm "$@"; }
chown() { :; }
"#;
    let command = container(BTreeMap::new())?.body.0.cmd.unwrap_or_default();
    let script = command.get(2).ok_or("the container has no start script")?;
    let expected = after.iter().map(|&(file, content)| (file.to_owned(), content.to_owned())).collect::<BTreeMap<_, _>>();
    let most = 2 * before.len() + 2;
    let interrupted = |cut: usize| {
        let trial = TempDir::new()?;
        let [data, seeds, users] = ["data", "seeds", "users"].map(|name| trial.path().join(name));
        plant(&data, before)?;
        fs_err::write(&seeds, "user default on ~* &* +@all\n")?;
        let start = |cut: usize| {
            let mut shell = Command::new("sh");
            shell.args(["-ec", &format!("{STEPS}{script}"), "sh"]).args([&data, &seeds]).arg("").arg(&users).arg("valkey-server");
            shell.env("CUT", cut.to_string()).stderr(Stdio::null()).status().map(|status| status.code())
        };
        let code = start(cut)?;
        assert_eq!((start(most)?, planted(&data)?), (NOT_FOUND, expected.clone()), "start cut at its move {cut}");
        Ok::<_, io::Error>(code)
    };
    assert_matches!((1..most).map(interrupted).find(|code| !matches!(code, Ok(None))), Some(Ok(NOT_FOUND)), "the first start that no cut reached");
    Ok(())
}

// --- [STATISTICS]

#[rstest]
#[case::of_valkey("keys_with_volatile_items")]
#[case::of_redis("subexpiry")]
fn a_report_of_a_server_becomes_counts_health_and_counters_since_its_start(#[case] expiring: &str) -> Result<(), Box<dyn Error>> {
    let report = format!(
        "# Server\r\nuptime_in_seconds:60\r\nserver_time_usec:1767000000000000\r\nmaxmemory:1048576\r\nmaster_link_status:down\r\naof_last_write_status:ok\r\n\
        evicted_keys:7\r\ndb0:keys=12,expires=0,avg_ttl=0\r\ndb3:keys=1,expires=1,avg_ttl=900,{expiring}=1\r\n"
    );
    let sample = ServerSample::from_info(&report, Timestamp::UNIX_EPOCH);
    assert_eq!((sample.time, sample.keys(), sample.max_memory()), ("2025-12-29T09:20:00Z".parse()?, 13, Some(1 << 20)));
    assert_eq!(sample.databases.values().map(|database| database.hashes_with_expiring_fields).collect::<Vec<_>>(), [0, 1]);

    let points = |name: &str| match sample.metrics().find(|metric| metric.name == name)?.data? {
        Data::Gauge(gauge) => Some(gauge.data_points),
        Data::Sum(sum) => Some(sum.data_points),
        Data::Histogram(_) | Data::ExponentialHistogram(_) | Data::Summary(_) => None,
    };
    let read = |name: &str| points(name).into_iter().flatten().map(|point| (point.value, point.start_time_unix_nano)).collect::<Vec<_>>();
    assert_eq!(read("redis.keys.evicted"), [(Some(Value::AsInt(7)), 1_766_999_940_000_000_000)], "a counter names the start of its server");
    assert_eq!(["redis.replication.primary_link_up", "redis.aof.last_write_ok"].map(read), [0, 1].map(|state| vec![(Some(Value::AsInt(state)), 0)]));
    Ok(())
}

// --- [COPIES]

#[rstest]
#[case::by_length("$9\r\nREDIS0011", Some("REDIS0011"))]
#[case::by_marker_after_pings("\n\n$EOF:0123456789abcdef0123456789abcdef01234567\r\nREDIS00110123456789abcdef0123456789abcdef01234567", Some("REDIS0011"))]
#[case::by_marker_with_bytes_behind_it("$EOF:0123456789abcdef0123456789abcdef01234567\r\nREDIS00110123456789abcdef0123456789abcdef01234567*1\r\n$4\r\nPING\r\n", Some("REDIS0011"))]
#[case::cut_before_its_length("$9\r\nREDIS", None)]
#[case::cut_within_its_marker("$EOF:0123456789abcdef0123456789abcdef01234567\r\nREDIS00110123456789abcdef", None)]
#[tokio::test]
async fn a_copy_is_whole_or_fails(#[case] transfer: &str, #[case] dataset: Option<&str>) -> Result<(), Box<dyn Error>> {
    let outcome = copied(&format!("{CLOCK}-ERR Unrecognized REPLCONF option: version\r\n"), None, async |server| server.write_all(transfer.as_bytes()).await).await;
    match dataset {
        Some(dataset) => assert_eq!(outcome?, ("2025-12-29T09:20:00.00025Z".parse::<Timestamp>()?, dataset.as_bytes().to_vec())),
        None => assert_matches!(outcome, Err(ValkeyError::Snapshot { source }) if source.kind() == io::ErrorKind::UnexpectedEof),
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_copy_waits_for_a_server_that_pings_and_ends_once_it_falls_silent() -> Result<(), Box<dyn Error>> {
    const LIMIT: Duration = Duration::from_secs(60);
    let pinging = async |server: &mut DuplexStream| {
        for _ in 0..3 {
            sleep(LIMIT / 2).await;
            server.write_all(b"\n").await?;
        }
        server.write_all(b"$9\r\nREDIS").await?;
        pending().await
    };
    let outcome = copied(&format!("{CLOCK}+OK\r\n"), Some(LIMIT), pinging).await;
    assert_matches!(outcome, Err(ValkeyError::Snapshot { source }) if source.kind() == io::ErrorKind::TimedOut);
    Ok(())
}

#[rstest]
#[case::password("-WRONGPASS invalid username-password pair\r\n-NOAUTH Authentication required.\r\n-NOAUTH Authentication required.\r\n", None)]
#[case::clock("+OK\r\n-NOPERM User replica has no permissions to run the 'time' command\r\n+OK\r\n", Some("TIME"))]
#[case::dataset(&format!("{CLOCK}+OK\r\n"), Some("SYNC"))]
#[tokio::test]
async fn a_refused_copy_names_the_command_of_the_refusal(#[case] replies: &str, #[case] refused: Option<&str>) -> Result<(), Box<dyn Error>> {
    let refusal = b"-NOPERM User replica has no permissions to run the 'sync' command\r\n";
    let named = match copied(replies, None, async |server| server.write_all(refusal).await).await {
        Err(ValkeyError::Login { user, .. }) if user == ADMINISTRATOR => None,
        Err(ValkeyError::Command { command, .. }) => Some(command),
        outcome => return Err(format!("{outcome:?}").into()),
    };
    assert_eq!(named, refused);
    Ok(())
}
