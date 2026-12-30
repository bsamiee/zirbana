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
use std::sync::Arc;

use jiff::Timestamp;
use nonempty_collections::nev;
use opentelemetry_proto::tonic::metrics::v1::{Metric, metric::Data, number_data_point::Value};
use rcgen::generate_simple_self_signed;
use redis::{ConnectionAddr, IntoConnectionInfo};
use rstest::rstest;
use secrecy::SecretString;
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, duplex};
use tokio::net::TcpListener;
use tokio::time::sleep;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::{self, crypto::aws_lc_rs, pki_types::PrivateKeyDer};
use url::Host;
use zirbana_docker::{Namespace, Project};
use zirbana_registry::PinnedImage;
use zirbana_valkey::container::{ServerConfig, Storage};
use zirbana_valkey::{ADMINISTRATOR, Access, Changes, Endpoint, Engine, Grant, Login, Reading, Scope, Server, ServerSample, Snapshot, Tls, ValkeyError, key_prefix};

// --- [MODULES] -------------------------------------------------------------------------

mod host;

// --- [FIXTURES] ------------------------------------------------------------------------

async fn copied(replies: &'static str, transfer: &str) -> Result<(Timestamp, Vec<u8>), ValkeyError> {
    let (client, mut server) = duplex(64);
    let password = SecretString::from("administrator");
    let serving = async {
        received(&mut server, b"255.255.255\r\n").await?;
        server.write_all(replies.as_bytes()).await?;
        received(&mut server, b"SYNC\r\n").await?;
        server.write_all(transfer.as_bytes()).await?;
        server.shutdown().await
    };
    let copying = async {
        let snapshot = Snapshot::over(client, Login { user: ADMINISTRATOR, password: &password }, None).await?;
        let (captured, mut dataset) = (snapshot.captured, Vec::new());
        snapshot.write(&mut dataset).await?;
        Ok((captured, dataset))
    };
    let (_, dataset): (io::Result<()>, _) = tokio::join!(serving, copying);
    dataset
}

async fn received(client: &mut (impl AsyncRead + Unpin), end: &[u8]) -> io::Result<()> {
    let mut requests = Vec::new();
    while !requests.ends_with(end) && client.read_buf(&mut requests).await? > 0 {}
    Ok(())
}

fn plant(folder: &Path, files: &[(&str, &str)]) -> io::Result<()> {
    files.iter().try_for_each(|(path, content)| match path.rsplit_once('/') {
        Some((parent, "")) => fs_err::create_dir_all(folder.join(parent)),
        parent => {
            fs_err::create_dir_all(folder.join(parent.unwrap_or_default().0))?;
            fs_err::write(folder.join(path), content)
        }
    })
}

fn planted(folder: &Path) -> io::Result<BTreeMap<String, String>> {
    let entries = fs_err::read_dir(folder)?.map(|entry| {
        let entry = entry?;
        let name = entry.file_name().into_string().map_err(|_| io::ErrorKind::InvalidFilename)?;
        if entry.file_type()?.is_dir() {
            Ok(planted(&entry.path())?.into_iter().map(|(inner, content)| (format!("{name}/{inner}"), content)).collect())
        } else {
            Ok(BTreeMap::from([(name, fs_err::read_to_string(entry.path())?)]))
        }
    });
    Ok(entries.collect::<io::Result<Vec<BTreeMap<_, _>>>>()?.into_iter().flatten().collect())
}

fn points(metric: &Metric) -> Vec<(Option<Value>, bool)> {
    let points = match &metric.data {
        Some(Data::Gauge(gauge)) => &gauge.data_points,
        Some(Data::Sum(sum)) => &sum.data_points,
        _ => return Vec::new(),
    };
    points.iter().map(|point| (point.value, point.start_time_unix_nano > 0)).collect()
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
    const PASSWORD: &str = "p%25 /?#[@]:+\u{e9}";
    let (port, password) = (NonZero::new(6380).ok_or("no port")?, SecretString::from(PASSWORD));
    let login = Login { user: "shop:cart", password: &password };
    let schemes = [Tls::Disabled, Tls::Platform, Tls::Authority(String::new()), Tls::Unverified].map(|tls| Endpoint { host: host.clone(), port, tls }.url(login).map(|url| url.scheme().to_owned()));
    assert_eq!(schemes, ["redis", "rediss", "rediss", "rediss"].map(|scheme| Ok(scheme.to_owned())));
    let read = Endpoint { host, port, tls: Tls::Disabled }.url(login)?.into_connection_info()?;
    assert_eq!((read.addr(), read.redis_settings().username(), read.redis_settings().password()), (&ConnectionAddr::Tcp(address.to_owned(), port.get()), Some("shop:cart"), Some(PASSWORD)));
    Ok(())
}

#[tokio::test]
async fn a_server_of_a_private_authority_answers_a_client_whose_bundle_holds_that_authority() -> Result<(), Box<dyn Error>> {
    const LIMIT: Duration = Duration::from_secs(30);
    let [former, own] = [(), ()].try_map(|()| generate_simple_self_signed([Ipv4Addr::LOCALHOST.to_string()]))?;
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider())).with_safe_default_protocol_versions()?.with_no_client_auth();
    let acceptor = TlsAcceptor::from(Arc::new(config.with_single_cert(vec![own.cert.der().clone()], PrivateKeyDer::try_from(own.signing_key.serialize_der())?)?));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = NonZero::new(listener.local_addr()?.port()).ok_or("the listener has no port")?;
    let serving = async {
        let mut open = None;
        loop {
            if let Ok(mut peer) = acceptor.accept(listener.accept().await?.0).await {
                _ = peer.read(&mut [0; 1024]).await?;
                peer.write_all(b"+OK\r\n+OK\r\n+OK\r\n").await?;
                drop(open.replace(peer));
            }
        }
    };
    let password = SecretString::from("administrator");
    let connect = async |tls| Server::connect(&Endpoint { tls, ..Endpoint::loopback(port) }, Login { user: ADMINISTRATOR, password: &password }, LIMIT).await.map(drop);
    let bundle = [former.cert.pem(), own.cert.pem()].concat();
    let connecting = async { (connect(Tls::Authority(bundle)).await, connect(Tls::Authority(former.cert.pem())).await, connect(Tls::Platform).await, connect(Tls::Unverified).await) };
    let served: Result<_, Result<!, io::Error>> = tokio::select! {
        ended = serving => Err(ended),
        outcomes = connecting => Ok(outcomes),
    };
    assert_matches!(served, Ok((Ok(()), Err(ValkeyError::Connection { .. }), Err(ValkeyError::Connection { .. }), Err(ValkeyError::Connection { .. }))));
    Ok(())
}

#[tokio::test]
async fn a_server_that_falls_silent_is_given_up_at_the_deadline_of_its_caller() -> Result<(), Box<dyn Error>> {
    const LIMIT: Duration = Duration::from_millis(250);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let (port, password) = (NonZero::new(listener.local_addr()?.port()).ok_or("the listener has no port")?, SecretString::from("administrator"));
    let (endpoint, login) = (Endpoint::loopback(port), Login { user: ADMINISTRATOR, password: &password });
    let (silent, opening) = tokio::join!(listener.accept(), Server::connect(&endpoint, login, LIMIT));
    assert_matches!(opening, Err(ValkeyError::Connection { port: subject, source, .. }) if subject == port && source.kind() == io::ErrorKind::TimedOut);

    let greeting = async {
        let (mut peer, _) = listener.accept().await?;
        peer.readable().await?;
        peer.write_all(b"+OK\r\n+OK\r\n+OK\r\n").await?;
        Ok::<_, io::Error>(peer)
    };
    let (greeted, server) = tokio::join!(greeting, Server::connect(&endpoint, login, LIMIT));
    let grant = Grant { scope: Scope::Namespace { name: "books", access: Access::Read }, passwords: nev![&password] };
    let outcome = server?.reconcile(&Changes { users: [("reader", Some(grant))].into(), .. }).await.map_err(Vec::from);
    assert_matches!(outcome.as_ref().map_err(Vec::as_slice), Err([ValkeyError::Command { command: "COMMAND", subject: None, source }]) if source.is_timeout());
    drop((silent?, greeted?));
    Ok(())
}

// --- [SERVERS]

#[test]
fn an_option_the_configuration_writes_itself_cannot_be_written_twice() -> Result<(), Box<dyn Error>> {
    let (password, settings) = (SecretString::from("administrator"), BTreeMap::from([("AppendOnly".to_owned(), "no".to_owned())]));
    let config = ServerConfig { engine: Engine::Valkey, storage: Storage::Durable { volume: None }, administrator: Login { user: ADMINISTRATOR, password: &password }, settings, .. };
    let image = format!("docker.io/library/valkey@sha256:{}", "0".repeat(64)).parse::<PinnedImage>()?;
    assert_matches!(config.container(&Project::new(Namespace::new("trial"), "shop"), "carts", image, None), Err(ValkeyError::Configured { name }) if name == "AppendOnly");
    Ok(())
}

#[rstest]
#[case::exchange(
    &[("appendonlydir/keys", "former"), ("dump.rdb", "saved"), ("restore-1/incoming", "copy"), ("restore-1/former/", "")],
    &[("appendonly.aof", "copy"), ("loading-1", ""), ("restore-1/former/appendonlydir/keys", "former"), ("restore-1/former/dump.rdb", "saved")]
)]
#[case::exchange_behind_a_copy_that_never_loaded(
    &[("appendonlydir/keys", "first"), ("loading-1", ""), ("restore-1/former/appendonlydir/keys", "former"), ("restore-2/incoming", "second"), ("restore-2/former/", "")],
    &[("appendonly.aof", "second"), ("loading-2", ""), ("restore-1/former/appendonlydir/keys", "former"), ("restore-2/former/appendonlydir/keys", "first"), ("restore-2/former/loading-1", "")]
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
    &[("appendonlydir/keys", "second"), ("loading-2", ""), ("restore-2/former/appendonlydir/keys", "former"), ("restore-2/undo", ""), ("restore-1/incoming", "first"), ("restore-1/former/", "")],
    &[("appendonly.aof", "first"), ("loading-1", ""), ("restore-1/former/appendonlydir/keys", "former"), ("restore-2.next/incoming", ""), ("restore-2.next/undo", "")]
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
    let password = SecretString::from("administrator");
    let config = ServerConfig { engine: Engine::Valkey, storage: Storage::Durable { volume: None }, administrator: Login { user: ADMINISTRATOR, password: &password }, .. };
    let image = format!("docker.io/library/valkey@sha256:{}", "0".repeat(64)).parse::<PinnedImage>()?;
    let command = config.container(&Project::new(Namespace::new("trial"), "shop"), "carts", image, None)?.body.0.cmd.unwrap_or_default();
    let script = command.get(2).ok_or("the container has no start script")?;
    let expected = after.iter().map(|&(path, content)| (path.to_owned(), content.to_owned())).collect::<BTreeMap<_, _>>();
    for cut in 1.. {
        let trial = TempDir::new()?;
        let [data, seeds, users] = ["data", "seeds", "users"].map(|name| trial.path().join(name));
        plant(&data, before)?;
        fs_err::write(&seeds, "user default on ~* &* +@all\n")?;
        let start = |cut: u32| {
            let mut shell = Command::new("sh");
            shell.args(["-ec", &format!("{STEPS}{script}"), "sh"]).args([&data, &seeds]).arg("").arg(&users).arg("valkey-server");
            shell.env("CUT", cut.to_string()).stderr(Stdio::null()).status().map(|status| status.code())
        };
        let ended = start(cut)?;
        assert_eq!((start(0)?, planted(&data)?), (NOT_FOUND, expected.clone()), "start cut at its move {cut}");
        if ended == NOT_FOUND {
            break;
        }
    }
    Ok(())
}

// --- [STATISTICS]

#[rstest]
#[case::of_valkey("valkey_version:9.2.2\r\ndb3:keys=1,expires=1,avg_ttl=900,keys_with_volatile_items=1\r\n")]
#[case::of_redis("redis_version:8.12.2\r\ndb3:keys=1,expires=1,avg_ttl=900,subexpiry=1\r\n")]
fn readings_of_a_server_keep_their_kind_from_its_report_to_its_metrics(#[case] own: &str) -> Result<(), Box<dyn Error>> {
    const SHARED: &str = "# Server\r\nredis_git_sha1:00000000\r\nuptime_in_seconds:60\r\nserver_time_usec:1767000000000000\r\nmaxmemory:1048576\r\n\
        master_link_status:down\r\naof_last_write_status:ok\r\nevicted_keys:7\r\ndb0:keys=12,expires=0,avg_ttl=0\r\n";
    let sample = ServerSample::from_info(&format!("{SHARED}{own}"), Timestamp::UNIX_EPOCH);
    let read = ["redis_git_sha1", "maxmemory", "master_link_status", "aof_last_write_status"].map(|field| sample.info.get(field).cloned());
    assert_eq!(read, [Reading::Text("00000000".to_owned()), Reading::Count(1 << 20), Reading::Health(false), Reading::Health(true)].map(Some));
    let nested = sample.databases.values().map(|database| (database.keys, database.hashes_with_expiring_fields)).collect::<Vec<_>>();
    assert_eq!((sample.time, sample.keys(), sample.max_memory(), nested), ("2025-12-29T09:20:00Z".parse()?, 13, Some(1 << 20), vec![(12, 0), (1, 1)]));

    let metrics = sample.metrics().map(|metric| (metric.name.clone(), points(&metric))).collect::<BTreeMap<_, _>>();
    let point = |name: &str| metrics.get(name).cloned().unwrap_or_default();
    let count = |value, has_start| (Some(Value::AsInt(value)), has_start);
    assert_eq!(point("redis.keys.evicted"), [count(7, true)], "a counter names the start of its server");
    assert_eq!(point("redis.replication.primary_link_up"), [count(0, false)]);
    assert_eq!(point("redis.db.keys"), [count(12, false), count(1, false)]);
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
    let outcome = copied("+OK\r\n*2\r\n$10\r\n1767000000\r\n$3\r\n250\r\n-ERR Unrecognized REPLCONF option: version\r\n", transfer).await;
    match dataset {
        Some(dataset) => assert_eq!(outcome?, ("2025-12-29T09:20:00.00025Z".parse::<Timestamp>()?, dataset.as_bytes().to_vec())),
        None => assert_matches!(outcome, Err(ValkeyError::Snapshot { source }) if source.kind() == io::ErrorKind::UnexpectedEof),
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_copy_waits_for_a_server_that_pings_and_ends_once_it_falls_silent() -> Result<(), Box<dyn Error>> {
    const LIMIT: Duration = Duration::from_secs(60);
    let ((client, mut server), password) = (duplex(64), SecretString::from("administrator"));
    let serving = async {
        received(&mut server, b"255.255.255\r\n").await?;
        server.write_all(b"+OK\r\n*2\r\n$10\r\n1767000000\r\n$3\r\n250\r\n+OK\r\n").await?;
        received(&mut server, b"SYNC\r\n").await?;
        for _ in 0..3 {
            sleep(LIMIT / 2).await;
            server.write_all(b"\n").await?;
        }
        server.write_all(b"$9\r\nREDIS").await?;
        pending().await
    };
    let copying = async { Snapshot::over(client, Login { user: ADMINISTRATOR, password: &password }, Some(LIMIT)).await?.write(&mut Vec::<u8>::new()).await };
    let served: Result<_, Result<!, io::Error>> = tokio::select! {
        ended = serving => Err(ended),
        outcome = copying => Ok(outcome),
    };
    assert_matches!(served, Ok(Err(ValkeyError::Snapshot { source })) if source.kind() == io::ErrorKind::TimedOut);
    Ok(())
}

#[rstest]
#[case::password("-WRONGPASS invalid username-password pair\r\n-NOAUTH Authentication required.\r\n-NOAUTH Authentication required.\r\n", None)]
#[case::clock("+OK\r\n-NOPERM User replica has no permissions to run the 'time' command\r\n+OK\r\n", Some("TIME"))]
#[case::dataset("+OK\r\n*2\r\n$10\r\n1767000000\r\n$3\r\n250\r\n+OK\r\n", Some("SYNC"))]
#[tokio::test]
async fn a_refused_copy_names_the_command_of_the_refusal(#[case] replies: &'static str, #[case] refused: Option<&str>) -> Result<(), Box<dyn Error>> {
    let named = match copied(replies, "-NOPERM User replica has no permissions to run the 'sync' command\r\n").await {
        Err(ValkeyError::Login { user, .. }) if user == ADMINISTRATOR => None,
        Err(ValkeyError::Command { command, .. }) => Some(command),
        outcome => return Err(format!("{outcome:?}").into()),
    };
    assert_eq!(named, refused);
    Ok(())
}
