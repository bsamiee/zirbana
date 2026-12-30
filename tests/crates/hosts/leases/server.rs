use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::future::{pending, ready};
use core::time::Duration;
use std::io::{self, ErrorKind};

use rstest::rstest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex, join, split};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::server::{Broker, Unreleased, answer};
use zirbana_leases::{Client, Lease, LeaseError, Refusal};

// --- [FIXTURES] ------------------------------------------------------------------------

const SECOND: Duration = Duration::from_secs(1);

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
struct Full {
    until: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Room {
    Broken,
    Free,
    Full,
    Late,
    Stuck,
    Waited,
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

    async fn acquire(&self, room: Room, departed: CancellationToken) -> io::Result<((Room, u32), Room)> {
        match room {
            Room::Broken | Room::Free | Room::Stuck => (),
            Room::Late => sleep(SECOND * 60).await,
            Room::Full => return Err(ErrorKind::QuotaExceeded.into()),
            Room::Waited => {
                departed.cancelled().await;
                return Err(ErrorKind::ConnectionAborted.into());
            }
        }
        Ok(((room, 0), room))
    }

    fn perform(&self, (_, booked): &mut (Room, u32), guests: u32) -> impl Future<Output = io::Result<()>> {
        ready((guests > 0).ok_or_else(|| ErrorKind::InvalidInput.into()).map(|()| *booked += guests))
    }

    fn release(&self, resource: (Room, u32)) -> impl Future<Output = Result<(), Unreleased<(Room, u32), io::Error>>> {
        ready(match resource.0 {
            Room::Stuck => Err(Unreleased { left: Some(resource), error: ErrorKind::ResourceBusy.into() }),
            Room::Broken => Err(Unreleased { left: None, error: ErrorKind::ResourceBusy.into() }),
            Room::Free | Room::Full | Room::Late | Room::Waited => {
                self.vacated.borrow_mut().push(resource);
                Ok(())
            }
        })
    }

    fn status(&self) -> usize { self.vacated.borrow().len() }

    fn refusal(error: &io::Error) -> Refusal {
        match error.kind() {
            ErrorKind::QuotaExceeded => Refusal::new(error, &Full { until: 9 }),
            _ => Refusal::internal(error),
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::text_that_is_no_json("{", json!(null), -32700, json!(null))]
#[case::text_behind_a_message(r#"{"jsonrpc": "2.0", "id": 2, "method": "status"} again"#, json!(null), -32700, json!(null))]
#[case::message_without_a_method(r#"{"id": 9}"#, json!(null), -32600, json!(null))]
#[case::unknown_method(r#"{"jsonrpc": "2.0", "id": 8, "method": "book"}"#, json!(8), -32601, json!(null))]
#[case::parameter_of_another_type(r#"{"jsonrpc": "2.0", "id": 3, "method": "perform", "params": {"handle": 1, "action": "two"}}"#, json!(3), -32602, json!("action"))]
#[case::lease_nobody_has(r#"{"jsonrpc": "2.0", "id": "again", "method": "release", "params": {"handle": 0}}"#, json!("again"), -32602, json!("handle"))]
#[case::refusal_with_what_the_broker_says(r#"{"jsonrpc": "2.0", "id": 1, "method": "acquire", "params": "full"}"#, json!(1), -32000, json!({ "until": 9 }))]
#[tokio::test]
async fn a_call_that_cannot_be_served_is_refused_with_its_code(#[case] line: &str, #[case] id: Value, #[case] code: i32, #[case] data: Value) -> Result<(), Box<dyn Error>> {
    let mut output = Vec::new();
    let (served, unreleased) = answer(join(line.as_bytes(), &mut output), &Hotel::default(), pending::<()>()).await;
    served?;
    let answered = String::from_utf8(output)?.parse::<Value>()?;
    let shown = ["/id", "/error/code", "/error/data"].map(|path| answered.pointer(path).cloned());
    assert_eq!((shown, unreleased.len()), ([Some(id), Some(json!(code)), Some(data).filter(|data| !data.is_null())], 0), "{answered} to {line}");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn calls_for_one_lease_run_in_order_and_the_end_of_input_releases_the_rest() -> Result<(), Box<dyn Error>> {
    let (hotel, (near, far)) = (Hotel::default(), duplex(1024));
    let calling = async {
        let (reader, mut writer) = split(near);
        let mut lines = BufReader::new(reader).lines();
        let call = |id: u64, method: &str, params: Value| format!("{}\n", json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        writer.write_all(call(1, "acquire", json!("free")).as_bytes()).await?;
        let acquired = lines.next_line().await?.ok_or("the server ended")?.parse::<Value>()?;
        let handle = acquired.pointer("/result/handle").ok_or("no handle")?;
        let together = [
            call(2, "perform", json!({ "handle": handle, "action": 2 })),
            call(3, "release", json!({ "handle": handle })),
            call(4, "perform", json!({ "handle": handle, "action": 3 })),
            call(5, "acquire", json!("late")),
            call(6, "acquire", json!("waited")),
        ];
        writer.write_all(together.concat().as_bytes()).await?;
        writer.shutdown().await?;
        let mut answers = Vec::new();
        while let Some(line) = lines.next_line().await? {
            let answer = line.parse::<Value>()?;
            answers.push((answer.pointer("/id").and_then(Value::as_u64), answer.pointer("/error/code").and_then(Value::as_i64)));
        }
        let (first, others): (Vec<_>, Vec<_>) = answers.into_iter().partition(|(id, _)| *id < Some(5));
        assert_eq!(first, [(Some(2), None), (Some(3), None), (Some(4), Some(-32602))], "calls for one lease, sent before the first was answered");
        assert_eq!(others, [(Some(6), Some(-32603)), (Some(5), None)], "leases asked for before the input ended");
        Ok::<_, Box<dyn Error>>(())
    };
    let ((served, unreleased), called) = tokio::join!(answer(far, &hotel, pending::<()>()), calling);
    called?;
    served?;
    assert_eq!((unreleased.len(), hotel.vacated.take()), (0, vec![(Room::Free, 2), (Room::Late, 0)]));
    Ok(())
}

#[rstest]
#[case::that_can_be_tried_again(Room::Stuck, true, &[ErrorKind::ResourceBusy])]
#[case::that_leaves_nothing_to_release(Room::Broken, false, &[])]
#[tokio::test(start_paused = true)]
async fn a_failed_release_keeps_the_lease_as_long_as_something_is_left(#[case] room: Room, #[case] is_held: bool, #[case] expected: &[ErrorKind]) -> Result<(), Box<dyn Error>> {
    let (hotel, (near, far)) = (Hotel::default(), duplex(4096));
    let calling = async {
        let mut client = Client::new(near);
        let Lease { handle, .. } = client.acquire::<Room>(&room).await?;
        assert_matches!(client.release(handle.clone()).await, Err(LeaseError::Refused(_)));
        Ok::<_, LeaseError>(client.perform(&handle, &1).await.is_ok())
    };
    let ((served, unreleased), called) = tokio::join!(answer(far, &hotel, pending::<()>()), calling);
    served?;
    assert_eq!((called?, unreleased.iter().map(io::Error::kind).collect::<Vec<_>>().as_slice()), (is_held, expected), "{room:?} after a refused release, and once the connection ends");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_connection_with_one_lease_ends_with_it() -> Result<(), Box<dyn Error>> {
    let (hotel, (near, far)) = (Hotel::default(), duplex(4096));
    let calling = async {
        let (mut held, room) = Client::new(near).lease::<Room>(&Room::Free).await?;
        held.perform(&2).await?;
        held.release().await.map(|()| room)
    };
    let ((served, unreleased), called) = tokio::join!(answer(far, &hotel, pending::<()>()), calling);
    served?;
    assert_eq!((called?, unreleased.len(), hotel.vacated.take()), (Room::Free, 0, vec![(Room::Free, 2)]));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_lease_nobody_waited_for_goes_back_once_it_is_there() -> Result<(), Box<dyn Error>> {
    let (hotel, (near, far)) = (Hotel::default(), duplex(4096));
    let calling = async {
        let mut client = Client::new(near);
        assert_matches!(timeout(SECOND, client.acquire::<Room>(&Room::Late)).await, Err(_));
        let Lease { values, .. } = client.acquire::<Room>(&Room::Free).await?;
        sleep(SECOND * 60).await;
        let before = client.status::<usize>().await?;
        sleep(SECOND).await;
        Ok::<_, LeaseError>((values, before, client.status::<usize>().await?))
    };
    let ((served, _), called) = tokio::join!(answer(far, &hotel, pending::<()>()), calling);
    served?;
    assert_eq!(called?, (Room::Free, 0, 1), "the lease asked for second, and the leases that ended before and after the first one arrived");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_server_stays_for_its_connections_and_releases_their_leases_when_shut_down() -> Result<(), Box<dyn Error>> {
    let (hotel, folder, begun) = (Hotel::default(), TempDir::new()?, Instant::now());
    let endpoint = Endpoint { socket: folder.path().join("leases.sock") };
    let listener = endpoint.claim()?.bind(io::sink())?;
    let mut client = endpoint.connect().await?.ok_or("nobody listens")?;
    let calling = async {
        client.acquire::<Room>(&Room::Free).await?;
        sleep(SECOND * 60).await;
        Ok::<_, LeaseError>(())
    };
    let (_served, called) = tokio::join!(listener.serve(&hotel, SECOND, sleep(SECOND * 60)), calling);
    called?;
    assert_eq!((hotel.vacated.take(), begun.elapsed()), (vec![(Room::Free, 0)], SECOND * 60));
    assert_matches!(client.closed().await, LeaseError::Closed);
    Ok(())
}
