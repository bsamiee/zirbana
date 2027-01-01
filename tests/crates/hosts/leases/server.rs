use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::error::Error;
use core::future::{pending, ready};
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::{Stdio, id};

use futures::{FutureExt, future::join_all};
use rstest::rstest;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex, join, split};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout};
use zirbana_faults::child_process;
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::pool::{Drain, Pool, Shared};
use zirbana_leases::server::{Broker, Lent, Offer, Resource, Unreleased, answer};
use zirbana_leases::{Client, Lease, LeaseError, Refusal};

// --- [VALUES] --------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(30);
const IDLE: Duration = Duration::from_millis(1);
const SECOND: Duration = Duration::from_secs(1);

// --- [TYPES] ---------------------------------------------------------------------------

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
struct Hotel<'pools> {
    vacated: RefCell<Vec<(Room, u32)>>,
    pools: Vec<&'pools dyn Drain<io::Error>>,
}

impl Hotel<'_> {
    async fn serve<T>(&self, calling: impl AsyncFnOnce(DuplexStream) -> Result<T, Box<dyn Error>>) -> Result<(T, Vec<ErrorKind>), Box<dyn Error>> {
        let (near, far) = duplex(4096);
        let ((served, unreleased), called) = tokio::join!(answer(far, self, pending::<()>()), calling(near));
        served?;
        Ok((called?, unreleased.iter().map(io::Error::kind).collect()))
    }
}

impl Broker for Hotel<'_> {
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
    fn pools(&self) -> Vec<&dyn Drain<io::Error>> { self.pools.clone() }

    fn refusal(error: &io::Error) -> Refusal {
        match error.kind() {
            ErrorKind::QuotaExceeded => Refusal::new(error, &Full { until: 9 }),
            _ => Refusal::internal(error),
        }
    }
}

struct Booking<'hotel> {
    hotel: &'hotel Hotel<'hotel>,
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

// --- [FIXTURES] ------------------------------------------------------------------------

fn endpoint(folder: &Path) -> Endpoint { Endpoint { socket: folder.join("leases.sock") } }

fn shell(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]).stdin(Stdio::null()).stderr(Stdio::null());
    command
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [LEASES]

#[rstest]
#[case::text_behind_a_message(r#"{"jsonrpc": "2.0", "id": 2, "method": "status"} again"#, json!(null), -32700, json!(null))]
#[case::message_without_a_method(r#"{"id": 9}"#, json!(null), -32600, json!(null))]
#[case::unknown_method(r#"{"jsonrpc": "2.0", "id": 8, "method": "book"}"#, json!(8), -32601, json!(null))]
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
    let hotel = Hotel::default();
    let served = hotel.serve(async |near| {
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
        Ok(())
    });
    assert_eq!((served.await?, hotel.vacated.take()), (((), Vec::new()), vec![(Room::Free, 2), (Room::Late, 0)]));
    Ok(())
}

#[rstest]
#[case::that_can_be_tried_again(Room::Stuck, true, &[ErrorKind::ResourceBusy])]
#[case::that_leaves_nothing_to_release(Room::Broken, false, &[])]
#[tokio::test(start_paused = true)]
async fn a_failed_release_keeps_the_lease_as_long_as_something_is_left(#[case] room: Room, #[case] is_held: bool, #[case] expected: &[ErrorKind]) -> Result<(), Box<dyn Error>> {
    let hotel = Hotel::default();
    let served = hotel.serve(async |near| {
        let mut client = Client::new(near);
        let Lease { handle, .. } = client.acquire::<Room>(&room).await?;
        assert_matches!(client.release(handle.clone()).await, Err(LeaseError::Refused(_)));
        Ok(client.perform::<()>(&handle, &1).await.is_ok())
    });
    assert_eq!(served.await?, (is_held, expected.to_vec()), "{room:?} after a refused release, and once the connection ends");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_lease_nobody_waited_for_goes_back_once_it_is_there() -> Result<(), Box<dyn Error>> {
    let hotel = Hotel::default();
    let served = hotel.serve(async |near| {
        let mut client = Client::new(near);
        assert_matches!(timeout(SECOND, client.acquire::<Room>(&Room::Late)).await, Err(_));
        let Lease { values, .. } = client.acquire::<Room>(&Room::Free).await?;
        sleep(SECOND * 60).await;
        let before = client.status::<usize>().await?;
        sleep(SECOND).await;
        Ok((values, before, client.status::<usize>().await?))
    });
    assert_eq!(served.await?.0, (Room::Free, 0, 1), "the lease asked for second, and the leases that ended before and after the first one arrived");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_server_stays_for_its_connections_and_releases_their_leases_when_shut_down() -> Result<(), Box<dyn Error>> {
    let (hotel, folder, begun) = (Hotel::default(), TempDir::new()?, Instant::now());
    let endpoint = endpoint(folder.path());
    let listener = endpoint.claim()?.bind(io::sink())?;
    let (mut client, other) = (endpoint.connect().await?.ok_or("nobody listens")?, endpoint.connect().await?.ok_or("nobody listens")?);
    let calling = async {
        let (returned, _) = other.lease::<Room>(&Room::Free).await?;
        returned.release().await?;
        assert_eq!(client.status::<usize>().await?, 1, "leases that ended before their holder went on");
        let (mut lease, room) = client.lease::<Room>(&Room::Free).await?;
        lease.perform::<()>(&2).await?;
        sleep(SECOND * 60).await;
        Ok::<_, LeaseError>((lease, room))
    };
    let (_served, called) = tokio::join!(listener.serve(&hotel, SECOND, sleep(SECOND * 60)), calling);
    let (mut lease, room) = called?;
    assert_eq!((room, hotel.vacated.take(), begun.elapsed()), (Room::Free, vec![(Room::Free, 0), (Room::Free, 2)], SECOND * 60));
    assert_matches!(lease.closed().await, LeaseError::Closed);
    Ok(())
}

// --- [ENDPOINTS]

#[tokio::test]
async fn callers_share_one_server_and_start_another_once_it_was_killed() -> Result<(), Box<dyn Error>> {
    let serving = async {
        let listener = endpoint(Path::new(".")).claim()?.bind(io::stderr())?;
        drop(listener.serve(&Hotel::default(), IDLE, pending()).await);
        Ok::<_, LeaseError>(())
    };
    let own = child_process(serving).await?;
    let (folder, starts) = (TempDir::new()?, Cell::new(0));
    let endpoint = endpoint(folder.path());
    let connect = async || {
        let server = async || {
            starts.set(starts.get() + 1);
            let mut command = shell(r#"exec "$0" "$@" 2>&1 >/dev/null"#);
            command.arg(own.as_std().get_program()).args(own.as_std().get_args()).current_dir(folder.path());
            Ok::<_, io::Error>(command)
        };
        endpoint.connect_or_start(DEADLINE, server).await
    };
    let work = async {
        let mut callers = join_all([(); 3].map(|()| connect())).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        assert_eq!(starts.get(), 1, "callers that start at once share one server");
        let server = UnixStream::connect(&endpoint.socket).await?.peer_cred()?.pid().and_then(Pid::from_raw).ok_or("the server has no process ID")?;
        kill_process(server, Signal::KILL)?;
        assert_matches!(callers.last_mut().ok_or("a caller is connected")?.closed().await, LeaseError::Closed);
        drop(connect().await?);
        assert_eq!(starts.get(), 2);
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(DEADLINE, work).await?
}

#[tokio::test]
async fn a_server_that_is_not_the_one_started_is_refused_and_the_started_process_ends() -> Result<(), Box<dyn Error>> {
    const LISTENING: &str = r#"echo $$ >process; echo '{"jsonrpc":"2.0","id":null,"result":null}'; exec sleep 60"#;
    let folder = TempDir::new()?;
    let (endpoint, mut listener) = (endpoint(folder.path()), None);
    let server = async || {
        listener = Some(UnixListener::bind(&endpoint.socket)?);
        let mut command = shell(LISTENING);
        command.current_dir(folder.path());
        Ok::<_, io::Error>(command)
    };
    let refused = endpoint.connect_or_start(Duration::from_secs(4), server).await;
    assert_matches!(refused, Err(LeaseError::Peer { actual, .. }) if actual == Some(id()));
    let started = fs_err::read_to_string(folder.path().join("process"))?;
    let started = Pid::from_raw(started.trim_end().parse()?).ok_or("the server was never started")?;
    assert_eq!(test_kill_process(started), Err(Errno::SRCH), "the process that failed to serve still runs");
    drop(listener);
    Ok(())
}

#[rstest]
#[case::with_a_reason(
    |_: &Path| shell(r#"echo '{"jsonrpc":"2.0","id":null,"error":{"code":7,"message":"no room"}}'"#),
    |failure: &LeaseError| matches!(failure, LeaseError::Refused(refusal) if refusal.code() == 7)
)]
#[case::without_a_word(|_: &Path| shell("exit 3"), |failure: &LeaseError| matches!(failure, LeaseError::Exited { status } if status.code() == Some(3)))]
#[case::for_want_of_its_program(|folder: &Path| Command::new(folder.join("missing")), |failure: &LeaseError| failure.kind() == ErrorKind::NotFound)]
#[tokio::test]
async fn a_server_ends_before_it_serves(#[case] server: fn(&Path) -> Command, #[case] is_expected: fn(&LeaseError) -> bool) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let failure = endpoint(folder.path()).connect_or_start(DEADLINE, async || Ok(server(folder.path()))).await.err().ok_or("the server started")?;
    assert!(is_expected(&failure), "{failure:?}");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_server_stays_for_a_caller_on_its_way_and_the_next_waits_until_it_is_gone() -> Result<(), Box<dyn Error>> {
    struct Suites;

    impl Shared for Suites {
        type Key = &'static str;
        type Value = ();
        type Error = io::Error;
    }

    let (folder, suites) = (TempDir::new()?, Pool::new(Suites, IDLE));
    let (endpoint, hotel) = (endpoint(folder.path()), Hotel { pools: vec![&suites], ..Hotel::default() });
    let listener = endpoint.claim()?.bind(io::sink())?;
    assert_matches!(endpoint.claim().map(drop), Err(LeaseError::Locked { .. }), "a second server at the same endpoint");
    let coming = LockFile::new(endpoint.socket.with_added_extension("start.lock")).lock(Access::Shared)?;
    let member = suites.join("shared", async || Ok(())).await?;
    let calling = async {
        sleep(DEADLINE).await;
        drop(member);
        sleep(DEADLINE).await;
        let mut client = endpoint.connect().await?.ok_or("the server left before its caller came")?;
        drop(coming);
        sleep(DEADLINE).await;
        Ok::<_, Box<dyn Error>>(client.status::<usize>().await?)
    };
    let (served, called) = timeout(DEADLINE * 5, async { tokio::join!(listener.serve(&hotel, IDLE, pending()), calling) }).await?;
    called?;

    let server = async || Err(io::Error::from(ErrorKind::QuotaExceeded));
    assert_matches!(endpoint.connect_or_start(DEADLINE, server).await, Err(LeaseError::Timeout { limit }) if limit == DEADLINE);
    let ending = sleep(DEADLINE / 2).map(|()| drop(served));
    let (started, ()) = tokio::join!(endpoint.connect_or_start(DEADLINE, server), ending);
    assert_matches!(started, Err(LeaseError::Start(source)) if source.kind() == ErrorKind::QuotaExceeded);
    Ok(())
}

#[test]
fn a_file_that_is_no_socket_stays_where_a_server_would_listen() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let endpoint = endpoint(folder.path());
    fs_err::write(&endpoint.socket, "notes")?;
    assert_matches!(endpoint.claim()?.bind(io::sink()), Err(LeaseError::Endpoint { .. }));
    assert_eq!(fs_err::read_to_string(&endpoint.socket)?, "notes");
    Ok(())
}
