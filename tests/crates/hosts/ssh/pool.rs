use core::future::{Ready, ready};
use core::{assert_matches, cell::Cell, error::Error, pin::pin, time::Duration};
use std::sync::Arc;

use futures::future::{join, join_all};
use russh::keys::HashAlg;
use tokio::time::timeout;
use zirbana_faults::cancel_after;
use zirbana_ssh::{Client, ClientConfig, Destination, Pool, SshError, host_keys::HostKeys};

use super::{gateway::Server, key};

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(10);
const HOST_KEY: u8 = 1;
const OTHER_KEY: u8 = 2;

fn destination(config: &ClientConfig, jump: Option<&Client>) -> Ready<Result<Destination, Arc<SshError>>> { ready(Ok(Destination { config: config.clone(), jump: jump.cloned() })) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn opens_of_one_host_share_a_connection_until_it_closes_or_is_renewed() -> Result<(), Box<dyn Error>> {
    let (server, pool, resolved) = (Server::start(HOST_KEY).await?, Pool::default(), Cell::new(0));
    let open = || {
        pool.open("web", async {
            resolved.update(|count| count + 1);
            destination(&server.config, None).await
        })
    };
    let together = join_all([open(), open(), open()]).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    let are_open = together.iter().map(|client| !client.is_closed()).collect::<Vec<_>>();
    assert_eq!((are_open, server.accepted(), resolved.get()), (vec![true; 3], 1, 1), "concurrent opens wait for one connection");

    pool.disconnect().await;
    let renewed = open().await?.reconnect().await?;
    assert_eq!((renewed.is_closed(), server.accepted(), resolved.get()), (false, 3, 2), "a closed connection is opened again, and a renewal is a connection of its own");
    let shared = open().await?;
    assert_eq!((shared.is_closed(), server.accepted(), resolved.get()), (false, 3, 2), "later opens get the renewed connection and ask nobody for its address");
    Ok(())
}

#[tokio::test]
async fn a_client_is_current_until_its_connection_ends_and_shares_one_successor() -> Result<(), Box<dyn Error>> {
    let server = Server::start(HOST_KEY).await?;
    let client = Client::open(server.config.clone()).await?;
    let same = client.current().await?;
    assert_eq!((same.is_closed(), server.accepted()), (false, 1));
    client.disconnect().await;
    let (first, second) = join(client.current(), same.current()).await;
    let (first, second) = (first?, second?);
    assert_eq!((first.is_closed(), second.is_closed(), server.accepted()), (false, false, 2));
    Ok(())
}

#[tokio::test]
async fn a_pool_stays_connected_until_the_background_tasks_of_its_clients_end() -> Result<(), Box<dyn Error>> {
    let (server, pool) = (Server::start(HOST_KEY).await?, Pool::default());
    let former = pool.open("web", destination(&server.config, None)).await?;
    let task = former.background_task();
    former.disconnect().await;
    let client = former.current().await?;
    let mut disconnecting = pin!(pool.disconnect());
    assert_matches!(timeout(Duration::from_millis(250), &mut disconnecting).await, Err(_));
    assert!(!client.is_closed(), "the successor stays open for a task that began on the former connection");
    drop(task);
    timeout(DEADLINE, disconnecting).await?;
    assert!(client.is_closed());
    Ok(())
}

#[tokio::test]
async fn callers_of_one_opening_share_its_failure_and_the_next_one_tries_again() -> Result<(), Box<dyn Error>> {
    let server = Server::start(OTHER_KEY).await?;
    let config = ClientConfig { trust: HostKeys { keys: vec![key(HOST_KEY).public_key().clone()], .. }.into(), ..server.config.clone() };
    let pool = Pool::default();
    let open = || pool.open("web", destination(&config, None));
    let (first, second) = join(open(), open()).await;
    let (Err(first), Err(second)) = (first, second) else { return Err("the host has another key".into()) };
    assert_eq!((Arc::ptr_eq(&first, &second), server.accepted()), (true, 1));
    assert_matches!(open().await, Err(error) if matches!(&*error, SshError::HostKey { .. }));
    assert_eq!(server.accepted(), 2);
    Ok(())
}

#[tokio::test]
async fn an_opening_cancelled_at_any_await_passes_to_the_caller_beside_it() -> Result<(), Box<dyn Error>> {
    let server = Server::start(HOST_KEY).await?;
    for polls in 0.. {
        let pool = Pool::default();
        let open = || pool.open("web", destination(&server.config, None));
        let (cancelled, other) = timeout(DEADLINE, join(cancel_after(polls, open()), open())).await?;
        assert!(!other?.is_closed(), "after an opening dropped at {polls} polls");
        if cancelled.transpose()?.is_some() {
            break;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_host_that_stopped_answering_is_opened_once_beside_its_former_connection() -> Result<(), Box<dyn Error>> {
    let (server, pool) = (Server::start(HOST_KEY).await?, Pool::default());
    let open = || pool.open("web", destination(&server.config, None));
    let former = open().await?;
    server.fall_silent();
    let together = timeout(DEADLINE, join_all([open(), open(), open()])).await?.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!((together.len(), server.accepted(), former.is_closed()), (3, 2, false), "others may still use the former connection");
    Ok(())
}

#[tokio::test]
async fn a_host_keeps_its_first_key_at_another_address() -> Result<(), Box<dyn Error>> {
    let (first, same, other) = (Server::start(HOST_KEY).await?, Server::start(HOST_KEY).await?, Server::start(OTHER_KEY).await?);
    let pool = Pool::default();
    let open = |host, server: &Server| pool.open(host, destination(&server.config, None));
    drop(open("web", &first).await?);
    drop(open("web", &same).await?);
    assert_matches!(open("web", &other).await, Err(error) if matches!(&*error, SshError::HostKey { presented, .. } if **presented == key(OTHER_KEY).fingerprint(HashAlg::Sha256)));
    open("api", &other).await?;
    assert_eq!([&first, &same, &other].map(Server::accepted), [1, 1, 2]);
    Ok(())
}

#[tokio::test]
async fn a_host_behind_a_jump_host_follows_it_to_another_address() -> Result<(), Box<dyn Error>> {
    let (former, current, web) = (Server::start(HOST_KEY).await?, Server::start(HOST_KEY).await?, Server::start(OTHER_KEY).await?);
    let pool = Pool::default();
    let jump = pool.open("jump", destination(&former.config, None)).await?;
    let behind = pool.open("web", destination(&web.config, Some(&jump))).await?;
    jump.disconnect().await;
    let moved = pool.open("jump", destination(&current.config, None)).await?;
    let renewed = behind.reconnect().await?;
    let shared = pool.open("web", destination(&web.config, Some(&moved))).await?;
    assert_eq!((shared.is_closed(), [&former, &current, &web].map(Server::accepted)), (false, [1, 1, 2]), "a client of the former jump host reconnects through the current one");

    drop((moved, renewed, shared));
    let alone = behind.reconnect().await?;
    assert_eq!((alone.is_closed(), [&former, &current, &web].map(Server::accepted)), (false, [1, 2, 3]), "the jump host is opened again where it was last");
    Ok(())
}
