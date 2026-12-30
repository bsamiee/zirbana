use core::assert_matches;
use core::error::Error;
use core::iter;
use core::time::Duration;

use serde_json::json;
use zirbana_machine::Machine;
use zirbana_machine::cloud_init::{self, CloudInit};
use zirbana_ssh_tests::with_host;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_boot_that_has_not_begun_in_the_words_of_debian_12_is_asked_again_until_it_is_done() -> Result<(), Box<dyn Error>> {
    let mut earlier = iter::once("not run");
    let reply = move |_: &str| (0, json!({ "status": earlier.next().unwrap_or("done"), "detail": "", "errors": [] }).to_string().into_bytes());
    with_host(reply, async |client| {
        let observed = cloud_init::wait(&mut Machine::from(client), Duration::from_millis(800)).await;
        assert_matches!(observed, Ok(CloudInit::Complete));
        Ok(())
    })
    .await
}
