use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::future::{pending, ready};
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex, split};
use tokio::time::{Instant, sleep, timeout};
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::server::answer;
use zirbana_leases::{Broker, Client, Lease, LeaseError};

// --- [FIXTURES] ------------------------------------------------------------------------

const SECOND: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Room {
    Free,
    Late,
    Stuck,
}

#[derive(Default)]
struct Hotel {
    vacated: RefCell<Vec<(Room, u32)>>,
}

impl Broker for Hotel {
    type Request = Room;
    type Resource = (Room, u32);
    type Values = Room;
    type Action = u32;
    type Status = usize;
    type Error = io::Error;

    async fn acquire(&self, room: Room, _: impl Future<Output = ()>) -> io::Result<((Room, u32), Room)> {
        sleep(if room == Room::Late { SECOND * 60 } else { Duration::ZERO }).await;
        Ok(((room, 0), room))
    }

    fn perform(&self, (_, booked): &mut (Room, u32), guests: u32) -> impl Future<Output = io::Result<()>> {
        ready((guests > 0).ok_or_else(|| ErrorKind::InvalidInput.into()).map(|()| *booked += guests))
    }

    fn release(&self, resource: &mut (Room, u32)) -> impl Future<Output = io::Result<()>> {
        ready((resource.0 != Room::Stuck).ok_or_else(|| ErrorKind::ResourceBusy.into()).map(|()| self.vacated.borrow_mut().push(*resource)))
    }

    fn status(&self) -> usize { self.vacated.borrow().len() }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn each_line_gets_an_answer_and_the_end_of_input_releases_the_rest() -> Result<(), Box<dyn Error>> {
    let calls = [
        (json!({"jsonrpc": "2.0", "id": 1, "method": "acquire", "params": "free"}), json!({"id": 1, "result": {"handle": 1, "values": "free"}})),
        (json!({"jsonrpc": "2.0", "id": 1, "method": "perform", "params": {"handle": 1, "action": 2}}), json!({"id": 1, "result": null})),
        (json!({"jsonrpc": "2.0", "id": "again", "method": "perform", "params": {"handle": 1, "action": 0}}), json!({"id": "again", "code": -32603})),
        (json!({"jsonrpc": "2.0", "id": 3, "method": "perform", "params": {"handle": 1, "action": "two"}}), json!({"id": 3, "code": -32602, "data": "action"})),
        (json!({"jsonrpc": "2.0", "id": 4, "method": "acquire", "params": "free"}), json!({"id": 4, "result": {"handle": 2, "values": "free"}})),
        (json!({"jsonrpc": "2.0", "id": 5, "method": "release", "params": {"handle": 2}}), json!({"id": 5, "result": null})),
        (json!({"jsonrpc": "2.0", "id": 6, "method": "release", "params": {"handle": 2}}), json!({"id": 6, "code": -32602, "data": "handle"})),
        (json!({"jsonrpc": "2.0", "id": 7, "method": "status"}), json!({"id": 7, "result": 1})),
        (json!({"jsonrpc": "2.0", "id": 8, "method": "book"}), json!({"id": 8, "code": -32601})),
        (json!({"id": 9}), json!({"id": null, "code": -32600})),
    ];
    let (hotel, (near, far)) = (Hotel::default(), duplex(64));
    let calling = async {
        let (reader, mut writer) = split(near);
        let mut lines = BufReader::new(reader).lines();
        for (call, expected) in calls {
            writer.write_all(format!("{call}\n").as_bytes()).await?;
            let answer = lines.next_line().await?.ok_or("the server ended")?.parse::<Value>()?;
            let shown = [("id", "/id"), ("result", "/result"), ("code", "/error/code"), ("data", "/error/data")];
            let shown = shown.into_iter().filter_map(|(field, path)| Some((field, answer.pointer(path)?))).collect::<BTreeMap<_, _>>();
            assert_eq!(json!(shown), expected, "the answer to {call}");
        }
        let together = [
            json!({"jsonrpc": "2.0", "id": 10, "method": "release", "params": {"handle": 1}}),
            json!({"jsonrpc": "2.0", "id": 11, "method": "perform", "params": {"handle": 1, "action": 3}}),
            json!({"jsonrpc": "2.0", "id": 12, "method": "acquire", "params": "late"}),
        ];
        writer.write_all(together.map(|call| format!("{call}\n")).concat().as_bytes()).await?;
        writer.shutdown().await?;
        let mut rest = Vec::new();
        while let Some(line) = lines.next_line().await? {
            let answer = line.parse::<Value>()?;
            rest.push((answer.pointer("/id").cloned(), answer.pointer("/error/code").cloned()));
        }
        let answered = |id: u64, code: Option<i32>| (Some(json!(id)), code.map(|code| json!(code)));
        assert_eq!(rest, [answered(10, None), answered(11, Some(-32602)), answered(12, None)], "calls sent before the first was answered, and a room asked for before the input ended");
        Ok::<_, Box<dyn Error>>(())
    };
    let ((served, unreleased), called) = tokio::join!(answer(far, &hotel, pending::<()>()), calling);
    called?;
    served?;
    assert_eq!((unreleased.len(), hotel.vacated.take()), (0, vec![(Room::Free, 0), (Room::Free, 2), (Room::Late, 0)]));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_failed_release_is_answered_and_tried_again_when_the_connection_ends() -> Result<(), Box<dyn Error>> {
    let (hotel, (near, far)) = (Hotel::default(), duplex(4096));
    let calling = async {
        let mut client = Client::new(near);
        let Lease { handle, .. } = client.acquire::<Room>(&Room::Stuck).await?;
        assert_matches!(client.release(handle).await, Err(LeaseError::Refused(_)));
        client.perform(handle, &1).await
    };
    let ((served, unreleased), called) = tokio::join!(answer(far, &hotel, pending::<()>()), calling);
    called?;
    served?;
    assert_eq!(unreleased.iter().map(io::Error::kind).collect::<Vec<_>>(), [ErrorKind::ResourceBusy]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_answer_nobody_waited_for_is_passed_over() -> Result<(), Box<dyn Error>> {
    let (hotel, (near, far)) = (Hotel::default(), duplex(4096));
    let calling = async {
        let mut client = Client::new(near);
        assert_matches!(timeout(SECOND, client.acquire::<Room>(&Room::Late)).await, Err(_));
        let Lease { values, .. } = client.acquire::<Room>(&Room::Free).await?;
        sleep(SECOND * 60).await;
        Ok::<_, LeaseError>((values, client.status::<usize>().await?))
    };
    let ((served, _), called) = tokio::join!(answer(far, &hotel, pending::<()>()), calling);
    served?;
    assert_eq!(called?, (Room::Free, 0));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_server_stays_for_its_connections_and_releases_their_leases_when_shut_down() -> Result<(), Box<dyn Error>> {
    let (hotel, folder, begun) = (Hotel::default(), TempDir::new()?, Instant::now());
    let endpoint = Endpoint { socket: folder.path().join("leases.sock") };
    let listener = endpoint.claim()?.bind()?;
    let mut client = endpoint.connect().await?.ok_or("nobody listens")?;
    let calling = async {
        client.acquire::<Room>(&Room::Free).await?;
        sleep(SECOND * 60).await;
        Ok::<_, LeaseError>(())
    };
    let (_claim, called) = tokio::join!(listener.serve(&hotel, SECOND, sleep(SECOND * 60)), calling);
    called?;
    assert_eq!((hotel.vacated.take(), begun.elapsed()), (vec![(Room::Free, 0)], SECOND * 60));
    assert_matches!(client.closed().await, LeaseError::Closed);
    Ok(())
}
