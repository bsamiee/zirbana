use std::error::Error;

use tonic::Code;

use crate::resources::clients::grpc::endpoint;
use crate::resources::clients::stock::{
    connect,
    stock::v1::{Item, stock_client::StockClient},
};
use crate::resources::{Process, STOCK};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn item(id: &str) -> Item { Item { id: id.to_owned(), count: 0 } }

// --- [TESTS] ---------------------------------------------------------------------------

pub(crate) async fn run() -> Result<(), Box<dyn Error>> {
    let secure = Process { url: std::env::var("STOCK_SECURE_URL")?, tls: true, authority: std::env::var("AUTHORITY").ok(), ..STOCK.read()? };
    let untrusted = StockClient::new(endpoint(&Process { authority: None, ..secure.clone() })?.connect_lazy()).get(item("pen")).await;
    assert!(untrusted.is_err(), "the private authority is trusted unasked: {untrusted:?}");
    for channel in [connect()?, endpoint(&secure)?.connect_lazy()] {
        let mut stock = StockClient::new(channel);
        assert_eq!(stock.get(item("pen")).await?.into_inner().count, 9_007_199_254_740_993);
        let mut items = stock.watch(item("pen")).await?.into_inner();
        while let Some(item) = items.message().await? {
            if item.count == 2 {
                break;
            }
        }
        let refused = stock.get(item("none")).await.err().ok_or("an answer to an unknown item")?;
        assert_eq!((refused.code(), refused.message()), (Code::NotFound, "none"));
    }
    Ok(())
}
