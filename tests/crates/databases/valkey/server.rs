use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;

use secrecy::SecretString;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use zirbana_valkey::{Server, ValkeyError};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_server_that_falls_silent_is_given_up_at_the_deadline_of_its_caller() -> Result<(), Box<dyn Error>> {
    const LIMIT: Duration = Duration::from_secs(1);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let (port, password) = (NonZero::new(listener.local_addr()?.port()).ok_or("the listener has no port")?, SecretString::from("administrator"));
    let (silent, opening) = tokio::join!(listener.accept(), Server::connect(port, &password, LIMIT));
    assert_matches!(opening, Err(ValkeyError::Connection { port: subject, failure }) if subject == port && failure.is_timeout());

    let greeting = async {
        let (mut peer, _) = listener.accept().await?;
        peer.readable().await?;
        peer.write_all(b"+OK\r\n+OK\r\n+OK\r\n").await?;
        Ok::<_, io::Error>(peer)
    };
    let (greeted, server) = tokio::join!(greeting, Server::connect(port, &password, LIMIT));
    let outcome = server?.reconcile(&BTreeMap::new()).await.map_err(Vec::from);
    assert_matches!(outcome.as_ref().map_err(Vec::as_slice), Err([ValkeyError::Command { user, command: "COMMAND", failure }]) if user == "default" && failure.is_timeout());
    drop((silent?, greeted?));
    Ok(())
}
