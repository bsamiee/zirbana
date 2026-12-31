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
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::server::{Broker, Lent, Offer, Resource, Unreleased, answer};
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

struct Booking<'hotel> {
    hotel: &'hotel Hotel,
    room: Room,
    guests: u32,
}

impl Resource for Booking<'_> {
    type Action = u32;
    type Error = io::Error;

    fn perform(&mut self, guests: u32) -> impl Future<Output = io::Result<()>> { ready((guests > 0).ok_or_else(|| ErrorKind::InvalidInput.into()).map(|()| self.guests += guests)) }

    fn release(self) -> impl Future<Output = Result<(), Unreleased<Self, io::Error>>> {
        ready(match self.room {
            Room::Stuck => Err(Unreleased { left: Some(self), error: ErrorKind::ResourceBusy.into() }),
            Room::Broken => Err(Unreleased { left: None, error: ErrorKind::ResourceBusy.into() }),
            Room::Free | Room::Full | Room::Late | Room::Waited => {
                self.hotel.vacated.borrow_mut().push((self.room, self.guests));
                Ok(())
            }
        })
    }
}

impl Broker for Hotel {
    type Request = Room;
    type Status = usize;
    type Error = io::Error;

    async fn lend(&self, room: Room, offer: Offer<io::Error>) -> Lent<io::Error> {
        let departed = offer.departed();
        let booking = async {
            match room {
                Room::Broken | Room::Free | Room::Stuck => (),
                Room::Late => sleep(SECOND * 60).await,
                Room::Full => return Err(ErrorKind::QuotaExceeded.into()),
                Room::Waited => {
                    departed.cancelled().await;
                    return Err(ErrorKind::ConnectionAborted.into());
                }
            }
            Ok::<_, io::Error>((Booking { hotel: self, room, guests: 0 }, room))
        };
        offer.lend(booking).await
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
#[case::parameter_of_another_type(r#"{"jsonrpc": "2.0", "id": 3, "method": "release", "params": {"handle": "one"}}"#, json!(3), -32602, json!("handle"))]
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
            call(3, "perform", json!({ "handle": handle, "action": "two" })),
            call(4, "release", json!({ "handle": handle })),
            call(5, "perform", json!({ "handle": handle, "action": 3 })),
            call(6, "acquire", json!("late")),
            call(7, "acquire", json!("waited")),
        ];
        writer.write_all(together.concat().as_bytes()).await?;
        writer.shutdown().await?;
        let mut answers = Vec::new();
        while let Some(line) = lines.next_line().await? {
            let answer = line.parse::<Value>()?;
            let refused = answer.pointer("/error").map(|error| (error["code"].as_i64(), error["data"].as_str().map(str::to_owned)));
            answers.push((answer.pointer("/id").and_then(Value::as_u64), refused));
        }
        let (first, others): (Vec<_>, Vec<_>) = answers.into_iter().partition(|(id, _)| *id < Some(6));
        let invalid = |field: &str| Some((Some(-32602), Some(field.to_owned())));
        assert_eq!(first, [(Some(2), None), (Some(3), invalid("action")), (Some(4), None), (Some(5), invalid("handle"))], "calls for one lease, sent before the first was answered");
        assert_eq!(others, [(Some(7), Some((Some(-32603), None))), (Some(6), None)], "leases asked for before the input ended");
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
    let (mut client, other) = (endpoint.connect().await?.ok_or("nobody listens")?, endpoint.connect().await?.ok_or("nobody listens")?);
    let calling = async {
        let (returned, _) = other.lease::<Room>(&Room::Free).await?;
        returned.release().await?;
        assert_eq!(client.status::<usize>().await?, 1, "leases that ended before their holder went on");
        let (mut lease, room) = client.lease::<Room>(&Room::Free).await?;
        lease.perform(&2).await?;
        sleep(SECOND * 60).await;
        Ok::<_, LeaseError>((lease, room))
    };
    let (_served, called) = tokio::join!(listener.serve(&hotel, SECOND, sleep(SECOND * 60)), calling);
    let (mut lease, room) = called?;
    assert_eq!((room, hotel.vacated.take(), begun.elapsed()), (Room::Free, vec![(Room::Free, 0), (Room::Free, 2)], SECOND * 60));
    assert_matches!(lease.closed().await, LeaseError::Closed);
    Ok(())
}
