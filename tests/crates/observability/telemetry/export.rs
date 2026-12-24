use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::io;

use opentelemetry_proto::tonic::collector::metrics::v1::{ExportMetricsPartialSuccess, ExportMetricsServiceRequest, ExportMetricsServiceResponse};
use prost::Message;
use reqwest::StatusCode;
use tiny_http::{Method, Response, Server};
use tonic::{Code, Status};
use tonic_types::{ErrorDetails, StatusExt};
use zirbana_telemetry::export::{Delivery, DeliveryError, Destination, Destinations};
use zirbana_telemetry::{Batch, OtlpExporter, Protocol};

use crate::fixtures::{DEADLINE, PROTOBUF, gauge, header, media, request_header};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn exporter_preserves_the_request_and_distinguishes_collector_receipts() -> Result<(), Box<dyn Error>> {
    let server = Server::http((Ipv4Addr::LOCALHOST, 0)).map_err(io::Error::other)?;
    let endpoint = format!("http://{}/api/v1/otlp", server.server_addr()).parse()?;
    let request = gauge("cart", [(11_250_000_000, 23), (19_500_000_000, 41)]);
    let batch = Batch::Metrics(request.clone());
    let partial = |rejected_data_points, error_message: &str| {
        ExportMetricsServiceResponse { partial_success: Some(ExportMetricsPartialSuccess { rejected_data_points, error_message: error_message.to_owned() }) }.encode_to_vec()
    };
    let replies = [
        Response::from_data(Vec::new()).with_status_code(429).with_header(header("Retry-After", "0")?),
        Response::from_data(Vec::new()),
        Response::from_data(b"upstream unavailable".to_vec()),
        Response::from_data(partial(0, "retention shortened")).with_header(media(PROTOBUF)?),
        Response::from_data(partial(1, "series limit")).with_header(media(PROTOBUF)?),
        Response::from_data(partial(3, "inconsistent receipt")).with_header(media(PROTOBUF)?),
        Response::from_data(Vec::new()).with_status_code(503).with_header(header("Retry-After", "60")?),
    ];
    let peer = tokio::task::spawn_blocking(move || {
        replies
            .into_iter()
            .map(|reply| {
                let mut exchange = server.recv_timeout(DEADLINE)?.ok_or_else(|| io::Error::other("missing OTLP export"))?;
                let mut body = Vec::new();
                exchange.as_reader().read_to_end(&mut body)?;
                let sent = (exchange.method().clone(), exchange.url().to_owned(), request_header(&exchange, "Content-Type"), ExportMetricsServiceRequest::decode(body.as_slice()));
                exchange.respond(reply)?;
                Ok::<_, io::Error>(sent)
            })
            .collect::<Result<Vec<_>, _>>()
    });
    let collector = OtlpExporter::new(&Destinations { timeout: DEADLINE, ..Destination { endpoint, protocol: Some(Protocol::HttpProtobuf) }.into() }, [])?;
    let accepted = collector.send(&batch).await;
    let untyped = collector.send(&batch).await;
    let warning = collector.send(&batch).await;
    let rejected = collector.send(&batch).await;
    let impossible = collector.send(&batch).await;
    let unavailable = collector.send(&batch).await;
    let sent = peer.await??.into_iter().map(|(method, path, media, body)| Ok((method, path, media, body?))).collect::<Result<Vec<_>, prost::DecodeError>>()?;
    assert_eq!(sent, vec![(Method::Post, "/api/v1/otlp/v1/metrics".to_owned(), Some(PROTOBUF.to_owned()), request); 7]);
    assert_eq!(
        (accepted?, warning?, rejected?),
        (Delivery::Accepted { warning: None }, Delivery::Accepted { warning: Some("retention shortened".to_owned()) }, Delivery::Rejected { records: 1, reason: "series limit".to_owned() },),
    );
    assert_matches!(untyped, Err(DeliveryError::Response(_)));
    assert_matches!(impossible, Err(DeliveryError::Response(_)));
    assert_matches!(unavailable, Err(DeliveryError::Status { status: StatusCode::SERVICE_UNAVAILABLE, retry_after: Some(value), message: None }) if value == Duration::from_secs(60));
    Ok(())
}

#[tokio::test]
async fn a_stated_destination_wins_over_the_collector_of_the_environment() -> Result<(), Box<dyn Error>> {
    let [stated, inherited] = [(); 2].map(|()| Server::http((Ipv4Addr::LOCALHOST, 0)).map_err(io::Error::other));
    let (stated, inherited) = (stated?, inherited?);
    let environment = format!("http://{}", inherited.server_addr());
    let variables = [("OTEL_EXPORTER_OTLP_ENDPOINT", environment.as_str()), ("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", environment.as_str()), ("OTEL_EXPORTER_OTLP_HEADERS", "authorization=token")];
    let variables = variables.map(|(name, value)| (name.into(), value.into()));
    let configured = Destinations::from(Destination { endpoint: format!("http://{}", stated.server_addr()).parse()?, protocol: None });
    let batch = Batch::Metrics(gauge("cart", [(1, 5)]));
    for (destinations, receiver, path) in [(configured, stated, "/v1/metrics"), (Destinations::default(), inherited, "/")] {
        let peer = tokio::task::spawn_blocking(move || {
            let exchange = receiver.recv_timeout(DEADLINE)?.ok_or_else(|| io::Error::other("the export went to another collector"))?;
            let sent = (exchange.url().to_owned(), request_header(&exchange, "Authorization"));
            exchange.respond(Response::empty(200))?;
            Ok::<_, io::Error>(sent)
        });
        let delivered = OtlpExporter::new(&destinations, variables.clone())?.send(&batch).await;
        assert_eq!(peer.await??, (path.to_owned(), Some("token".to_owned())));
        assert_eq!(delivered?, Delivery::Accepted { warning: None });
    }
    Ok(())
}

#[tokio::test]
async fn an_export_past_a_stated_limit_is_refused_before_it_is_sent_or_read() -> Result<(), Box<dyn Error>> {
    let server = Server::http((Ipv4Addr::LOCALHOST, 0)).map_err(io::Error::other)?;
    let destination = Destination { endpoint: format!("http://{}", server.server_addr()).parse()?, protocol: None };
    let batch = Batch::Metrics(gauge("cart", [(1, 5)]));
    let whole = NonZero::new(batch.encoded_len()).ok_or("an encoded batch")?;
    let reply = ExportMetricsServiceResponse { partial_success: Some(ExportMetricsPartialSuccess { rejected_data_points: 0, error_message: "retention shortened".to_owned() }) }.encode_to_vec();
    let read = NonZero::new(reply.len()).ok_or("an encoded reply")?;
    let less = |bytes: NonZero<usize>| NonZero::new(bytes.get() - 1).ok_or("more than one byte");
    let peer = tokio::task::spawn_blocking(move || {
        [(); 2].map(|()| server.recv_timeout(DEADLINE)?.ok_or_else(|| io::Error::other("missing OTLP export"))?.respond(Response::from_data(reply.clone()).with_header(media(PROTOBUF)?)))
    });
    let export = async |request, response| {
        let destinations = Destinations { request_bytes: request, response_bytes: response, timeout: DEADLINE, ..destination.clone().into() };
        OtlpExporter::new(&destinations, [])?.send(&batch).await
    };
    let oversized = export(less(whole)?, read).await;
    let accepted = export(whole, read).await;
    let unread = export(whole, less(read)?).await;
    for answered in peer.await? {
        answered?;
    }
    assert_matches!(oversized, Err(DeliveryError::RequestSize { limit }) if limit == whole.get() - 1);
    assert_matches!(accepted, Ok(Delivery::Accepted { warning: Some(_) }));
    assert_matches!(unread, Err(DeliveryError::ResponseSize { limit }) if limit == read.get() - 1);
    Ok(())
}

#[test]
fn a_batch_is_refused_unless_its_receiver_can_take_it_later() {
    let limited = Status::with_error_details(Code::ResourceExhausted, "quota", ErrorDetails::with_retry_info(Some(DEADLINE)));
    let answers =
        [(Status::new(Code::InvalidArgument, "malformed"), true), (Status::new(Code::ResourceExhausted, "too large"), true), (limited, false), (Status::new(Code::Unavailable, "busy"), false)];
    for (status, is_refused) in answers {
        assert_eq!(DeliveryError::from(status.clone()).refuses_batch(), is_refused, "{status}");
    }
}
