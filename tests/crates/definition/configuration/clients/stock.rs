use std::error::Error;

use tonic::Code;

use crate::warehouse::clients::grpc::endpoint;
use crate::warehouse::clients::orders::stock::v1::{Item, stock_client::StockClient};
use crate::warehouse::{ORDERS, Process};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn item(id: &str) -> Item { Item { id: id.to_owned(), count: 0 } }

// --- [TESTS] ---------------------------------------------------------------------------

pub(crate) async fn run() -> Result<(), Box<dyn Error>> {
    let plain = ORDERS.read()?;
    let secure = Process { url: std::env::var("SECURE_URL")?, tls: true, authority: std::env::var("AUTHORITY").ok(), ..plain.clone() };
    let untrusted = StockClient::new(endpoint(&Process { authority: None, ..secure.clone() })?.connect_lazy()).get(item("pen")).await;
    assert!(untrusted.is_err(), "the private authority is trusted unasked: {untrusted:?}");
    for process in [plain, secure] {
        let mut stock = StockClient::new(endpoint(&process)?.connect_lazy());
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
