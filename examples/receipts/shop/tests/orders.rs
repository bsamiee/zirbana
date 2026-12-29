use core::{error::Error, time::Duration};

use shop::{Orders, resources};
use tokio::time::{sleep, timeout};
use zirbana_fixtures::fixture;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_order_gets_the_receipt_of_its_job() -> Result<(), Box<dyn Error>> {
    let shop = fixture((resources::DB, resources::RECEIPTS)).await?;
    let (db, receipts) = &*shop;
    let orders = Orders::connect(db, receipts.clone()).await?;

    let job = orders.place("a-1", 1999).await?;
    let received = async {
        while !matches!(orders.receipt("a-1").await, Ok(Some(_))) {
            sleep(Duration::from_millis(50)).await;
        }
    };
    timeout(Duration::from_secs(60), orders.work(received)).await??;
    assert_eq!(orders.receipt("a-1").await?, Some(job));
    Ok(())
}
