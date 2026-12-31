use core::{num::NonZero, time::Duration};
use std::{error::Error, io};

use futures_util::StreamExt;
use reqwest::multipart::Part;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::timeout;

use crate::embedded::Process;
use crate::embedded::clients::CallError;
use crate::embedded::clients::orders::{
    Client, ExchangeBodyClaims, ExchangeForm, ImportAnswer, ImportForm, List, ListFilter, Notice, PlaceOrder, PlaceOrderAnswer, PlaceOrderError, Raised, RaisedKind, ReplaceError, WatchChangesEvent,
    WatchEvent,
};

// --- [VALUES] --------------------------------------------------------------------------

const JSON: &str = "content-type: application/json\r\n";

const EVENTS: &str = "content-type: text/event-stream\r\n";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_whole(request: &[u8]) -> bool {
    let text = String::from_utf8_lossy(request);
    text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
        let length = head.lines().find_map(|line| line.strip_prefix("content-length: ")?.parse().ok());
        body.len() >= length.unwrap_or_default()
    })
}

async fn exchange<Answer>((status, headers, body): (u16, &str, &str), call: impl AsyncFnOnce(String) -> Answer) -> Result<(String, Answer), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = format!("http://{}", listener.local_addr()?);
    let answering = async {
        let (mut stream, _) = listener.accept().await?;
        let mut request = Vec::new();
        while !is_whole(&request) && stream.read_buf(&mut request).await? > 0 {}
        let head = format!("HTTP/1.1 {status} Answer\r\nconnection: close\r\ncontent-length: {}\r\n{headers}\r\n", body.len());
        stream.write_all(&[head.as_bytes(), body.as_bytes()].concat()).await?;
        stream.shutdown().await?;
        Ok::<_, io::Error>(String::from_utf8_lossy(&request).into_owned())
    };
    let (request, answer) = tokio::join!(timeout(Duration::from_secs(10), answering), call(address));
    Ok((request??, answer))
}

fn orders(url: String) -> Client {
    let process = Process { host: "127.0.0.1".to_owned(), port: NonZero::<u16>::MIN, url, tls: false, authority: None };
    Client::with_http(reqwest::Client::new(), &process)
}

fn read(answer: Result<PlaceOrderAnswer, CallError<PlaceOrderError>>) -> Result<String, CallError<PlaceOrderError>> {
    match answer {
        Ok(PlaceOrderAnswer::Created(order)) => Ok(order.id),
        Ok(PlaceOrderAnswer::Status2xx(status, later)) => Ok(format!("{} {}", status.as_str(), later.receipt)),
        Err(CallError::Documented(_, PlaceOrderError::Conflict(taken))) => Ok(taken.holder),
        Err(CallError::Documented(_, PlaceOrderError::ServiceUnavailable)) => Ok("closed".to_owned()),
        Err(CallError::Documented(status, PlaceOrderError::ServerError(broken))) => Ok(format!("{} {}", status.as_str(), broken.until)),
        Err(CallError::Documented(_, PlaceOrderError::Default(refused))) => Ok(refused.title),
        Err(error @ (CallError::Unexpected { .. } | CallError::Request(_) | CallError::Transport(_))) => Err(error),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

async fn parameters_and_forms() -> Result<(), Box<dyn Error>> {
    let filter = ListFilter { states: Some(vec!["é".to_owned()]) };
    let parameters = List { clients: &["a,b".to_owned(), "c".to_owned()], self_: Some(1), class: Some("x"), filter: Some(&filter) };
    let (request, listed) = exchange((200, JSON, r#"[{"name":"a"}]"#), async |url| orders(url).list(parameters).await).await?;
    assert_eq!(listed?.iter().map(|client| client.name.as_str()).collect::<Vec<_>>(), ["a"]);
    assert_eq!(request.lines().next(), Some("GET /api/clients?clients=a%2Cb,c&self=1&class=x&filter=%7B%22states%22%3A%5B%22%C3%A9%22%5D%7D HTTP/1.1"));

    let layout = serde_json::from_str("[1,2]")?;
    let form = ImportForm { layout: &layout, photo: Some(Part::bytes(b"one".as_slice()).file_name("one two.png")), tags: &["a".to_owned(), "b".to_owned()] };
    let (request, imported) = exchange((202, "", ""), async |url| orders(url).import(form).await).await?;
    assert_eq!(imported?, ImportAnswer::Accepted);
    let parts =
        ["name=\"layout\"\r\nContent-Type: application/json\r\n\r\n[1,2]\r\n", "name=\"photo\"; filename=\"one two.png\"\r\n\r\none\r\n", "name=\"tags\"\r\n\r\na\r\n", "name=\"tags\"\r\n\r\nb\r\n"];
    assert!(parts.iter().all(|part| request.contains(part)), "{request}");

    let claims = ExchangeBodyClaims { sub: Some("a&b".to_owned()) };
    let form = ExchangeForm { audience: None, claims: Some(&claims), grant: "a b", proof: &[0xFF, 0], scopes: &["x".to_owned(), "y,z".to_owned()] };
    let (request, token) = exchange((200, "content-type: text/plain\r\n", "token"), async |url| orders(url).exchange(form).await).await?;
    assert_eq!(token?, "token");
    assert!(request.ends_with("\r\n\r\nclaims=%7B%22sub%22%3A%22a%26b%22%7D&grant=a%20b&proof=%FF%00&scopes=x&scopes=y%2Cz"), "{request}");

    let (request, refused) = exchange((409, "", ""), async |url| orders(url).replace("a/b", Some(None)).await).await?;
    assert!(matches!(&refused, Err(CallError::Documented(status, ReplaceError::Conflict)) if *status == 409), "{refused:?}");
    assert!(request.starts_with("PATCH /api/clients/a%2Fb HTTP/1.1") && request.ends_with("\r\n\r\nnull"), "{request}");
    let (request, replaced) = exchange((204, "", ""), async |url| orders(url).replace("a", None).await).await?;
    replaced?;
    assert!(request.ends_with("\r\n\r\n") && !request.contains("content-type"), "{request}");
    Ok(())
}

async fn one_answer_for_each_status() -> Result<(), Box<dyn Error>> {
    let place = async |status: u16, body: &str| {
        let parameters = PlaceOrder { x1: Some("one"), x_1: Some("two") };
        let (request, answer) = exchange((status, JSON, body), async |url| orders(url).place_order(status.into(), parameters).await).await?;
        assert!(request.starts_with(&format!("POST /orders/{status}?x1=one&x_1=two HTTP/1.1\r\n")) && request.contains("\r\naccept: application/json\r\n"), "{request}");
        Ok::<_, Box<dyn Error>>(read(answer))
    };
    let documented = [
        (201, r#"{"id":"a"}"#, "a"),
        (202, r#"{"receipt":"b"}"#, "202 b"),
        (409, r#"{"holder":"c"}"#, "c"),
        (500, r#"{"until":"d"}"#, "500 d"),
        (503, r#"{"ignored":true}"#, "closed"),
        (404, r#"{"title":"e"}"#, "e"),
    ];
    for (status, body, meaning) in documented {
        assert_eq!(place(status, body).await??, meaning);
    }
    for (status, body) in [(304, ""), (502, ""), (404, r#"{"title":"#), (201, r#"{"receipt":"b"}"#)] {
        let answer = place(status, body).await?;
        assert!(matches!(&answer, Err(CallError::Unexpected { answer, source: Some(_) }) if answer.status == status && answer.body == body.as_bytes()), "{status}: {answer:?}");
    }
    Ok(())
}

async fn a_case_of_a_union_by_itself() -> Result<(), Box<dyn Error>> {
    let raised = Raised { at: 7, kind: RaisedKind::Raised };
    let (request, answer) = exchange((200, JSON, r#"{"kind":"raised","at":8}"#), async |url| orders(url).raise_notice(&raised).await).await?;
    assert!(request.ends_with(r#"{"kind":"raised","at":7}"#), "{request}");
    assert_eq!(answer?, Raised { at: 8, ..raised.clone() });
    let (_, notices) = exchange((200, JSON, r#"[{"kind":"cleared"},{"kind":"raised","at":7}]"#), async |url| orders(url).list_notices().await).await?;
    let notices = notices?;
    assert!(matches!(notices.as_slice(), [Notice::Cleared(_), Notice::Raised(notice)] if *notice == raised), "{notices:?}");
    Ok(())
}

async fn events_of_every_name() -> Result<(), Box<dyn Error>> {
    const CHANGES: &str =
        "\u{feff}event: change\ndata: {\"added\":1}\n\nevent: change\rdata:{\"removed\":\rdata: 2}\r\rid: 7\r\nevent: later\r\ndata: 3\r\n\r\ndata: 4\n\nevent: change\ndata: {\n\ndata: 5\n\n";
    let (_, changes) = exchange((200, EVENTS, CHANGES), async |url| orders(url).watch_changes().await).await?;
    let mut changes = changes?;
    let mut read = Vec::new();
    while let Some(change) = changes.next().await {
        read.push(match change {
            Ok(event) => match event.data {
                WatchChangesEvent::Change(change) => format!("{} {}", event.name, serde_json::to_string(&change)?),
                WatchChangesEvent::Default(count) => format!("{} {}{count}", event.name, event.id),
            },
            Err(CallError::Unexpected { answer, source: Some(_) }) => format!("unexpected {}", String::from_utf8_lossy(&answer.body)),
            Err(error) => return Err(error.into()),
        });
    }
    assert_eq!(read, [r#"change {"added":1}"#, r#"change {"removed":2}"#, "later 73", "message 74", "unexpected {", "message 75"]);

    let (_, ends) = exchange((200, EVENTS, "event: end\ndata: a\ndata: b\n\ndata: c\n\n"), async |url| orders(url).watch().await).await?;
    let mut ends = ends?;
    let (end, other) = (ends.next().await.transpose()?, ends.next().await.transpose()?);
    assert_eq!([end, other].map(|event| event.map(|event| event.data)), [Some(WatchEvent::End("a\nb".to_owned())), Some(WatchEvent::Unrecognized("c".to_owned()))]);
    Ok(())
}

pub(crate) async fn run() -> Result<(), Box<dyn Error>> {
    parameters_and_forms().await?;
    one_answer_for_each_status().await?;
    a_case_of_a_union_by_itself().await?;
    events_of_every_name().await
}
