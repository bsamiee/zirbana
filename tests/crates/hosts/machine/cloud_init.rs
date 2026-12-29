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
async fn a_boot_in_the_words_of_debian_12_that_ends_before_the_deadline_is_complete_even_when_the_next_pause_would_pass_it() -> Result<(), Box<dyn Error>> {
    let mut earlier = iter::once("not run");
    let reply = move |_: &str| (0, json!({ "status": earlier.next().unwrap_or("done"), "detail": "", "errors": [] }).to_string().into_bytes());
    with_host(reply, async |client| {
        let observed = cloud_init::wait(&mut Machine::from(client), Duration::from_millis(800)).await;
        assert_matches!(observed, Ok(CloudInit::Complete), "the first pause takes at least a second and has to end with the deadline");
        Ok(())
    })
    .await
}
