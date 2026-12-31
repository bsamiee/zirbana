use core::time::Duration;
use std::error::Error;
use std::io;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::multipart::Part;
use tokio::time::timeout;

use crate::resources::clients::orders::{
    AddPhotosBodySize, AddPhotosForm, CancelOrderError, Client, CreateOrderAnswer, ExportOrders, GetOrder, GetOrderError, Job, Order, OrderInput, OrderInputState, OrderState, WatchOrdersEvent,
};
use crate::resources::clients::{CallError, Event, Items};
use crate::resources::{ORDERS, Process};

// --- [VALUES] --------------------------------------------------------------------------

const LARGE: i64 = 9_007_199_254_740_993;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn headers<const COUNT: usize>(stated: [(&'static str, &'static str); COUNT]) -> HeaderMap {
    stated.map(|(name, value)| (HeaderName::from_static(name), HeaderValue::from_static(value))).into_iter().collect()
}

fn order(id: i64, note: Option<&str>) -> Order { Order { id, note: note.map(str::to_owned), state: OrderState::Open, total: None } }

fn stream<Item>(items: impl futures_core::Stream<Item = Item> + Send + 'static) -> impl futures_core::Stream<Item = Item> + Send + 'static { items }

async fn collected<Item>(mut items: Items<Item>) -> Result<Vec<Item>, CallError> {
    let mut taken = Vec::new();
    while let Some(item) = items.next().await {
        taken.push(item?);
    }
    Ok(taken)
}

// --- [TESTS] ---------------------------------------------------------------------------

async fn call(orders: &Client, token: &str) -> Result<(), Box<dyn Error>> {
    let parameters = GetOrder { tag: &["a b".to_owned(), "c&d".to_owned()], x_trace: Some(7), session: Some("a;b") };
    let note = format!("GET /orders/9007199254740993?tag=a%20b&tag=c%26d 7 session=a%3Bb{token}");
    assert_eq!(orders.get_order(LARGE, parameters).await?, order(LARGE, Some(&note)));
    assert_eq!(orders.get_order(3, GetOrder::default()).await?.state, OrderState::Unrecognized("refunded".to_owned()));

    let paid = OrderInput { note: None, state: OrderInputState::Paid, total: Some(LARGE) };
    let stored = Order { id: 7, note: None, state: OrderState::Paid, total: Some(LARGE) };
    assert_eq!(orders.create_order(&paid).await?, CreateOrderAnswer::Created(stored));
    let background = orders.clone();
    let queued = tokio::spawn(async move { background.create_order(&OrderInput { total: Some(1), ..paid }).await });
    assert_eq!(queued.await??, CreateOrderAnswer::Accepted(Job { job: "j1".to_owned() }));

    let files = vec![Part::bytes(b"one".as_slice()).file_name("one.png"), Part::bytes(b"two".as_slice())];
    let form = AddPhotosForm { caption: Some("Désert"), files, size: Some(&AddPhotosBodySize { width: Some(3_u32) }) };
    let arrived = orders.add_photos("a/b", form).await?;
    assert_eq!(arrived.lines().collect::<Vec<_>>(), ["a%2Fb", "caption:DÃ©sert", "files:one.png:image/png:one", "files:image/png:two", r#"size:application/json:{"width":3}"#]);
    assert_eq!(orders.write_note(7, "Désert").await?, "text/plain; charset=utf-8 DÃ©sert");
    assert_eq!(orders.change_note(7, None).await?, "application/json null");
    for id in ["", "..", "."] {
        let refused = orders.add_photos(id, AddPhotosForm { caption: None, files: Vec::new(), size: None }).await;
        assert!(matches!(refused, Err(CallError::Request(_))), "{refused:?}");
    }
    Ok(())
}

#[expect(deprecated, reason = "the description calls `cancelOrder` deprecated")]
async fn fail(orders: &Client) -> Result<(), Box<dyn Error>> {
    orders.cancel_order(7).await?;
    let refused = orders.cancel_order(0).await;
    assert!(matches!(&refused, Err(CallError::Documented(status, CancelOrderError::Default(problem))) if *status == 409 && problem.title == "shipped"), "{refused:?}");
    let missing = orders.get_order(0, GetOrder::default()).await;
    assert!(matches!(&missing, Err(CallError::Documented(status, GetOrderError::NotFound(problem))) if *status == 404 && problem.title == "none"), "{missing:?}");
    let foreign = orders.get_order(1, GetOrder::default()).await;
    let Err(CallError::Unexpected { answer, source: None }) = foreign else { return Err(format!("{foreign:?}").into()) };
    assert_eq!((answer.status.as_u16(), answer.headers.get("content-type"), answer.body.as_slice()), (404, Some(&HeaderValue::from_static("text/plain")), b"404 page not found".as_slice()));
    for (id, status, body, is_broken) in [(5, 200, "", true), (6, 203, r#"{"id":6,"state":"open"}"#, false), (8, 200, r#"{"id":8,"state":"open"}"#, false)] {
        let undocumented = orders.get_order(id, GetOrder::default()).await;
        assert!(
            matches!(&undocumented, Err(CallError::Unexpected { answer, source }) if answer.status == status && answer.body == body.as_bytes() && source.is_some() == is_broken),
            "{undocumented:?}"
        );
    }
    assert_eq!(orders.get_order(9, GetOrder::default()).await?, order(9, None));
    let endless = timeout(Duration::from_millis(50), orders.get_order(2, GetOrder::default())).await;
    assert!(endless.is_err(), "{endless:?}");
    Ok(())
}

async fn follow(orders: &Client) -> Result<(), Box<dyn Error>> {
    let event = |name: &str, data| Event { name: name.to_owned(), id: "7".to_owned(), data };
    assert_eq!(collected(orders.watch_orders().await?).await?, [
        event("changed", WatchOrdersEvent::Changed(order(LARGE, Some("é")))),
        event("added", WatchOrdersEvent::Unrecognized("unknown".to_owned())),
        event("closed", WatchOrdersEvent::Closed("bye".to_owned())),
    ]);
    let mut endless = orders.with_headers(headers([("x-endless", "yes")])).watch_orders().await?;
    while let Some(event) = endless.next().await {
        if event?.data == WatchOrdersEvent::Closed("again".to_owned()) {
            break;
        }
    }
    drop(stream(endless));

    let exported = collected(orders.export_orders(ExportOrders::default()).await?).await?;
    assert_eq!(exported.iter().map(|order| order.id).collect::<Vec<_>>(), [1, LARGE, 3]);
    let mut cut = orders.export_orders(ExportOrders { cut: Some(true) }).await?;
    let (first, broken, end) = (cut.next().await, cut.next().await, cut.next().await);
    assert!(matches!((&first, &broken, &end), (Some(Ok(Order { id: 1, .. })), Some(Err(CallError::Transport(_))), None)), "{first:?}, {broken:?}, {end:?}");
    let broken = collected(orders.with_headers(headers([("x-broken", "yes")])).export_orders(ExportOrders::default()).await?).await;
    assert!(matches!(&broken, Err(CallError::Unexpected { answer, source: Some(_) }) if answer.body == br#"{"id":3,"state":"open""#), "{broken:?}");

    for (status, media_type) in [("200", "text/plain"), ("203", "application/jsonl"), ("203", "text/event-stream")] {
        let other = orders.with_headers(headers([("x-status", status), ("x-type", media_type)]));
        for refused in [other.watch_orders().await.err(), other.export_orders(ExportOrders::default()).await.err()] {
            let Some(CallError::Unexpected { answer, source: None }) = refused else { return Err(format!("{refused:?}").into()) };
            assert_eq!((answer.status.as_str(), answer.headers.get("content-type")), (status, Some(&HeaderValue::from_static(media_type))));
        }
    }
    Ok(())
}

pub(crate) async fn run() -> Result<(), Box<dyn Error>> {
    let plain = ORDERS.read()?;
    let secure = Process { url: std::env::var("SECURE_URL")?, tls: true, authority: std::env::var("AUTHORITY").ok(), ..plain.clone() };
    let clients =
        [(Client::new(&plain)?, ""), (Client::with_http(reqwest::Client::new(), &plain), ""), (Client::new(&secure)?.with_headers(headers([("authorization", "Bearer amber")])), " Bearer amber")];
    for (orders, token) in &clients {
        call(orders, token).await?;
        fail(orders).await?;
        follow(orders).await?;
    }
    let untrusting = Client::new(&Process { authority: None, ..secure.clone() })?;
    let refused = untrusting.get_order(7, GetOrder::default()).await;
    assert!(matches!(&refused, Err(CallError::Transport(error)) if error.is_connect()), "{refused:?}");
    let unread = Client::new(&Process { authority: Some("absent.pem".to_owned()), ..secure });
    assert!(matches!(&unread, Err(error) if error.kind() == io::ErrorKind::NotFound && error.to_string().contains("`absent.pem`")), "{unread:?}");
    Ok(())
}
