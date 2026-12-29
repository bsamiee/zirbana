use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::io;

use secrecy::SecretString;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use zirbana_valkey::{ADMINISTRATOR, Server, ValkeyError, key_prefix};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_prefix_ends_at_its_only_colon_and_holds_no_wildcard() {
    let prefixes = [("shop_cart-2.a~b", "shop_cart-2.a~b:"), ("shop:cart", "shop%3Acart:"), ("shop%3Acart", "shop%253Acart:"), (r"*?[\]", "%2A%3F%5B%5C%5D:"), ("a\u{a0}b", "a%C2%A0b:")];
    assert_eq!(prefixes.map(|(user, _)| key_prefix(user)), prefixes.map(|(_, prefix)| prefix));
}

#[tokio::test]
async fn a_server_that_falls_silent_is_given_up_at_the_deadline_of_its_caller() -> Result<(), Box<dyn Error>> {
    const LIMIT: Duration = Duration::from_secs(1);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let (port, password) = (NonZero::new(listener.local_addr()?.port()).ok_or("the listener has no port")?, SecretString::from("administrator"));
    let login = (ADMINISTRATOR, &password);
    let (silent, opening) = tokio::join!(listener.accept(), Server::connect(port, login, LIMIT));
    assert_matches!(opening, Err(ValkeyError::Connection { port: subject, failure }) if subject == port && failure.is_timeout());

    let greeting = async {
        let (mut peer, _) = listener.accept().await?;
        peer.readable().await?;
        peer.write_all(b"+OK\r\n+OK\r\n+OK\r\n").await?;
        Ok::<_, io::Error>(peer)
    };
    let (greeted, server) = tokio::join!(greeting, Server::connect(port, login, LIMIT));
    let outcome = server?.reconcile([("reader", "books", [&password].as_slice())], []).await.map_err(Vec::from);
    assert_matches!(outcome.as_ref().map_err(Vec::as_slice), Err([ValkeyError::Command { user, command: "COMMAND", failure }]) if user == ADMINISTRATOR && failure.is_timeout());
    drop((silent?, greeted?));
    Ok(())
}
