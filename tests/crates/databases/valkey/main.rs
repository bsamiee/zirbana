#![feature(default_field_values)]

use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::sync::Arc;

use jiff::Timestamp;
use rcgen::generate_simple_self_signed;
use redis::{ConnectionAddr, IntoConnectionInfo};
use rstest::rstest;
use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy, duplex, sink, split};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::{ServerConfig, crypto::aws_lc_rs, pki_types::PrivateKeyDer};
use url::Host;
use zirbana_valkey::{ADMINISTRATOR, Access, Changes, Endpoint, Grant, Scope, Server, Snapshot, Tls, ValkeyError, key_prefix};

// --- [MODULES] -------------------------------------------------------------------------

mod host;

// --- [FIXTURES] ------------------------------------------------------------------------

async fn copied(replies: &str) -> Result<(Timestamp, Vec<u8>), ValkeyError> {
    let (client, server) = duplex(64);
    let (mut requests, mut output) = split(server);
    let password = SecretString::from("administrator");
    let serving = async {
        output.write_all(replies.as_bytes()).await?;
        output.shutdown().await
    };
    let copying = async {
        let snapshot = Snapshot::take(client, (ADMINISTRATOR, &password)).await?;
        let (captured, mut dataset) = (snapshot.captured, Vec::new());
        snapshot.write(&mut dataset).await?;
        Ok((captured, dataset))
    };
    let reading = async { copy(&mut requests, &mut sink()).await };
    let (_, _, dataset) = tokio::join!(reading, serving, copying);
    dataset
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
    let port = NonZero::new(6380).ok_or("no port")?;
    let read = Endpoint { host, port, tls: Tls::Disabled }.url(("shop:cart", &SecretString::from(PASSWORD)))?.into_connection_info()?;
    assert_eq!((read.addr(), read.redis_settings().username(), read.redis_settings().password()), (&ConnectionAddr::Tcp(address.to_owned(), port.get()), Some("shop:cart"), Some(PASSWORD)));
    Ok(())
}

#[tokio::test]
async fn a_server_of_a_private_authority_answers_a_client_that_trusts_that_authority() -> Result<(), Box<dyn Error>> {
    const LIMIT: Duration = Duration::from_secs(30);
    let own = generate_simple_self_signed([Ipv4Addr::LOCALHOST.to_string()])?;
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider())).with_safe_default_protocol_versions()?.with_no_client_auth();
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
    let connect = async |tls| Server::connect(&Endpoint { tls, ..Endpoint::loopback(port) }, (ADMINISTRATOR, &password), LIMIT).await.map(drop);
    let connecting = async { (connect(Tls::Authority(own.cert.pem())).await, connect(Tls::Platform).await) };
    let served: Result<_, Result<!, io::Error>> = tokio::select! {
        ended = serving => Err(ended),
        outcomes = connecting => Ok(outcomes),
    };
    assert_matches!(served, Ok((Ok(()), Err(ValkeyError::Connection { .. }))));
    Ok(())
}

#[tokio::test]
async fn a_server_that_falls_silent_is_given_up_at_the_deadline_of_its_caller() -> Result<(), Box<dyn Error>> {
    const LIMIT: Duration = Duration::from_secs(1);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let (port, password) = (NonZero::new(listener.local_addr()?.port()).ok_or("the listener has no port")?, SecretString::from("administrator"));
    let (endpoint, login) = (Endpoint::loopback(port), (ADMINISTRATOR, &password));
    let (silent, opening) = tokio::join!(listener.accept(), Server::connect(&endpoint, login, LIMIT));
    assert_matches!(opening, Err(ValkeyError::Connection { port: subject, source, .. }) if subject == port && source.is_timeout());

    let greeting = async {
        let (mut peer, _) = listener.accept().await?;
        peer.readable().await?;
        peer.write_all(b"+OK\r\n+OK\r\n+OK\r\n").await?;
        Ok::<_, io::Error>(peer)
    };
    let (greeted, server) = tokio::join!(greeting, Server::connect(&endpoint, login, LIMIT));
    let grants = vec![Grant { user: "reader", scope: Scope::Namespace { name: "books", access: Access::Read }, passwords: vec![&password] }];
    let outcome = server?.reconcile(&Changes { grants, .. }).await.map_err(Vec::from);
    assert_matches!(outcome.as_ref().map_err(Vec::as_slice), Err([ValkeyError::Command { command: "COMMAND", user: None, source }]) if source.is_timeout());
    drop((silent?, greeted?));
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
    let outcome = copied(&format!("+OK\r\n*2\r\n$10\r\n1767000000\r\n$3\r\n250\r\n-ERR Unrecognized REPLCONF option: version\r\n{transfer}")).await;
    match dataset {
        Some(dataset) => assert_eq!(outcome?, ("2025-12-29T09:20:00.00025Z".parse::<Timestamp>()?, dataset.as_bytes().to_vec())),
        None => assert_matches!(outcome, Err(ValkeyError::Snapshot { source }) if source.kind() == io::ErrorKind::UnexpectedEof),
    }
    Ok(())
}

#[rstest]
#[case::password("-WRONGPASS invalid username-password pair\r\n-NOAUTH Authentication required.\r\n-NOAUTH Authentication required.\r\n", None)]
#[case::clock("+OK\r\n-NOPERM User replica has no permissions to run the 'time' command\r\n+OK\r\n", Some("TIME"))]
#[case::dataset("+OK\r\n*2\r\n$10\r\n1767000000\r\n$3\r\n250\r\n+OK\r\n-NOPERM User replica has no permissions to run the 'sync' command\r\n", Some("SYNC"))]
#[tokio::test]
async fn a_refused_copy_names_the_command_of_the_refusal(#[case] replies: &str, #[case] refused: Option<&str>) -> Result<(), Box<dyn Error>> {
    let named = match copied(replies).await {
        Err(ValkeyError::Login { user, .. }) if user == ADMINISTRATOR => None,
        Err(ValkeyError::Command { command, .. }) => Some(command),
        outcome => return Err(format!("{outcome:?}").into()),
    };
    assert_eq!(named, refused);
    Ok(())
}
