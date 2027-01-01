use core::future::{Ready, ready};
use core::{assert_matches, cell::Cell, error::Error, pin::pin, time::Duration};
use std::sync::Arc;

use futures::future::{join, join_all};
use russh::keys::HashAlg;
use tokio::time::timeout;
use zirbana_faults::cancel_after;
use zirbana_ssh::{Client, ClientConfig, Pool, SshError};
use zirbana_ssh_tests::Server;

use super::{key, server};

// --- [VALUES] --------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(10);
const HOST_KEY: u8 = 1;
const OTHER_KEY: u8 = 2;

// --- [FIXTURES] ------------------------------------------------------------------------

fn destination(config: &ClientConfig, jump: Option<&Client>) -> Ready<Result<ClientConfig, Arc<SshError>>> { ready(Ok(ClientConfig { jump: jump.cloned(), ..config.clone() })) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn callers_share_the_connection_of_a_host_and_each_of_its_successors() -> Result<(), Box<dyn Error>> {
    let (server, pool, resolved) = (server(HOST_KEY).await?, Pool::default(), Cell::new(0));
    let open = || {
        pool.open("web", async {
            resolved.update(|count| count + 1);
            destination(&server.config, None).await
        })
    };
    let opened = |clients: [&Client; 2]| (clients.map(Client::is_closed), server.accepted(), resolved.get());
    let (first, second) = join(open(), open()).await;
    let (first, second) = (first?, second?.current().await?);
    assert_eq!(opened([&first, &second]), ([false; 2], 1, 1), "concurrent opens wait for one connection, which is the current one");

    pool.disconnect().await;
    let (first, second) = join(first.current(), second.current()).await;
    let (first, second) = (first?, second?);
    assert_eq!(opened([&first, &second]), ([false; 2], 2, 1), "a closed connection has one successor at its address");
    let (renewed, shared) = (first.reconnect().await?, open().await?);
    assert_eq!(opened([&renewed, &shared]), ([false; 2], 3, 1), "a renewal is a connection of its own, and later opens get it");

    pool.disconnect().await;
    assert_eq!((open().await?.is_closed(), server.accepted(), resolved.get()), (false, 4, 2), "whoever opens a closed host says how to reach it");
    Ok(())
}

#[tokio::test]
async fn a_pool_stays_connected_until_the_background_tasks_of_its_clients_end() -> Result<(), Box<dyn Error>> {
    let (server, pool) = (server(HOST_KEY).await?, Pool::default());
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
async fn an_opening_cancelled_at_any_await_passes_to_the_caller_beside_it() -> Result<(), Box<dyn Error>> {
    let server = server(HOST_KEY).await?;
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
    let (server, pool) = (server(HOST_KEY).await?, Pool::default());
    let open = || pool.open("web", destination(&server.config, None));
    let former = open().await?;
    server.fall_silent();
    let together = timeout(DEADLINE, join_all([open(), open(), open()])).await?.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!((together.len(), server.accepted(), former.is_closed()), (3, 2, false), "others may still use the former connection");
    Ok(())
}

#[tokio::test]
async fn a_host_keeps_its_first_key_after_a_reconnect_and_at_another_address_whose_refusal_all_its_callers_share() -> Result<(), Box<dyn Error>> {
    let (first, same, other) = (server(HOST_KEY).await?, server(HOST_KEY).await?, server(OTHER_KEY).await?);
    let pool = Pool::default();
    let open = |host, server: &Server| pool.open(host, destination(&server.config, None));
    let is_other = |refused: &SshError| matches!(refused, SshError::HostKey { presented, .. } if **presented == key(OTHER_KEY).fingerprint(HashAlg::Sha256));
    let client = open("web", &first).await?;
    first.present(key(OTHER_KEY), None);
    assert_matches!(client.reconnect().await, Err(refused) if is_other(&refused));
    drop(client);
    let (Err(refused), Err(beside)) = join(open("web", &other), open("web", &other)).await else { return Err("the host has another key".into()) };
    assert_eq!((is_other(&refused), Arc::ptr_eq(&refused, &beside)), (true, true));
    open("web", &same).await?;
    open("api", &other).await?;
    assert_eq!([&first, &same, &other].map(Server::accepted), [2, 1, 2], "one refused opening for two callers, and another one after it");
    Ok(())
}

#[tokio::test]
async fn a_host_behind_a_jump_host_follows_it_to_another_address() -> Result<(), Box<dyn Error>> {
    let (former, current, web) = (server(HOST_KEY).await?, server(HOST_KEY).await?, server(OTHER_KEY).await?);
    let pool = Pool::default();
    let jump = pool.open("jump", destination(&former.config, None)).await?;
    let behind = pool.open("web", destination(&web.config, Some(&jump))).await?;
    jump.disconnect().await;
    let moved = pool.open("jump", destination(&current.config, None)).await?;
    let renewed = behind.reconnect().await?;
    let shared = pool.open("web", destination(&web.config, Some(&moved))).await?;
    assert_eq!((shared.is_closed(), [&former, &current, &web].map(Server::accepted)), (false, [1, 1, 2]), "a client of the former jump host reconnects through the current one");

    moved.disconnect().await;
    let (alone, beside) = join(behind.reconnect(), renewed.reconnect()).await;
    let are_closed = [alone?, beside?].map(|client| client.is_closed());
    assert_eq!((are_closed, [&former, &current, &web].map(Server::accepted)), ([false; 2], [1, 2, 4]), "the jump host is opened again where it was last, once for both");
    Ok(())
}

#[tokio::test]
async fn a_refused_jump_host_is_the_reason_why_the_host_behind_it_is_not_opened() -> Result<(), Box<dyn Error>> {
    let (passage, web) = (server(HOST_KEY).await?, server(OTHER_KEY).await?);
    let pool = Pool::default();
    let jump = pool.open("jump", destination(&passage.config, None)).await?;
    let behind = pool.open("web", destination(&web.config, Some(&jump))).await?;
    pool.disconnect().await;
    passage.present(key(OTHER_KEY), None);
    assert_matches!(behind.reconnect().await, Err(SshError::Jump { source, .. }) if matches!(*source, SshError::HostKey { .. }));
    assert_eq!([&passage, &web].map(Server::accepted), [2, 1]);
    Ok(())
}
