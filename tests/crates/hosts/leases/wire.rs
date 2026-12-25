use core::error::Error;
use core::future::pending;
use core::num::NonZero;
use core::time::Duration;
use std::io;

use futures::stream;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex, join, sink};
use tokio::time::timeout;
use zirbana_leases::server::{Policy, serve};
use zirbana_leases::{Client, LeaseError, LeaseKey};

// --- [FIXTURES] ------------------------------------------------------------------------

const LIMIT: NonZero<usize> = const { NonZero::new(96).unwrap() };

const fn is_taken(answer: &Result<(), LeaseError>) -> bool { answer.is_ok() }

const fn is_foreign(answer: &Result<(), LeaseError>) -> bool { matches!(answer, Err(LeaseError::Protocol { .. })) }

const fn is_oversized(answer: &Result<(), LeaseError>) -> bool { matches!(answer, Err(LeaseError::Oversized { limit }) if *limit == LIMIT.get()) }

async fn answers(frame: Vec<u8>) -> Result<[(Option<Value>, Option<i64>); 2], Box<dyn Error>> {
    let (mut peer, stream) = duplex(4096);
    let policy = Policy { grace: Duration::ZERO, frame_limit: LIMIT, .. };
    let serving = serve(stream::iter([Ok(stream)]), policy, async |_: &LeaseKey| Ok::<_, io::Error>(()), async || Ok(()), pending());
    let asking = async move {
        peer.write_all(&[frame.as_slice(), b"\n{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n"].concat()).await?;
        let mut lines = BufReader::new(peer).lines();
        let mut answer = async || {
            let reply = serde_json::from_str::<Value>(&lines.next_line().await?.ok_or("the server closed the connection")?)?;
            Ok::<_, Box<dyn Error>>((reply.get("id").cloned(), reply.pointer("/error/code").and_then(Value::as_i64)))
        };
        Ok::<_, Box<dyn Error>>([answer().await?, answer().await?])
    };
    timeout(Duration::from_secs(5), async { tokio::join!(serving, asking) }).await?.1
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::as_long_as_the_limit(|frame: &str| format!("{frame:<width$}", width = LIMIT.get()).into_bytes(), json!(1), None, is_taken)]
#[case::longer_than_the_limit(|frame: &str| format!("{frame:<width$}", width = LIMIT.get() + 1).into_bytes(), Value::Null, Some(-32007), is_oversized)]
#[case::cut_in_half(|frame: &str| frame.split_at(frame.len() / 2).0.as_bytes().to_vec(), Value::Null, Some(-32700), is_foreign)]
#[case::beside_utf8(|frame: &str| [frame.as_bytes(), b"\xff"].concat(), Value::Null, Some(-32700), is_foreign)]
#[case::beside_another_on_its_line(|frame: &str| [frame, frame].concat().into_bytes(), Value::Null, Some(-32700), is_foreign)]
#[case::of_no_version(|frame: &str| frame.replace(r#""jsonrpc":"2.0","#, "").into_bytes(), json!(1), Some(-32600), is_foreign)]
#[case::of_nobody(|frame: &str| frame.replace(r#""id":1"#, r#""id":null"#).replace(r#""id":0"#, r#""id":null"#).into_bytes(), Value::Null, Some(-32600), is_foreign)]
#[case::of_another_request(|frame: &str| frame.replace(r#""id":"#, r#""id":4"#).into_bytes(), json!(41), None, is_foreign)]
#[tokio::test(start_paused = true)]
async fn a_frame_is_taken_whole_and_as_its_own_or_refused_by_each_side(
    #[case] written: fn(&str) -> Vec<u8>,
    #[case] id: Value,
    #[case] code: Option<i64>,
    #[case] is_answered: fn(&Result<(), LeaseError>) -> bool,
) -> Result<(), Box<dyn Error>> {
    let answered = answers(written(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)).await?;
    assert_eq!(answered, [(Some(id), code), (Some(json!(7)), None)], "the server answers the frame, then the next request");

    let key = LeaseKey::try_new("catalog")?;
    let (greeting, reply) = (r#"{"jsonrpc":"2.0","id":0,"result":"catalog"}"#, r#"{"jsonrpc":"2.0","id":1,"result":"catalog"}"#);
    let attached = Client::attach(join(written(greeting).as_slice(), sink()), LIMIT).await.map(drop);
    let replies = [greeting.as_bytes(), b"\n", &written(reply)].concat();
    let (mut client, _) = Client::attach(join(replies.as_slice(), sink()), LIMIT).await?;
    let held = client.hold(&key, None).await;
    assert!(is_answered(&attached) && is_answered(&held), "attached with {attached:?}, held with {held:?}");
    Ok(())
}
