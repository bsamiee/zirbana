use core::iter;

use futures::TryStreamExt;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::{Scope, neon};
use zirbana_accounts_tests::Outcome;

use crate::fixtures::{answer, serve};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::project_listing_with_a_cursor_on_its_last_page(Some("2"), vec![(2, json!({ "cursor": "a" })), (1, json!({ "cursor": "b" }))])]
#[case::project_listing_that_ends_with_a_full_page(Some("2"), vec![(2, json!({ "cursor": "a" })), (0, json!({ "cursor": "a" }))])]
#[case::project_listing_without_a_limit(None, vec![(2, json!({ "cursor": "a" })), (1, json!({ "cursor": "b" })), (0, json!({ "cursor": "b" }))])]
#[case::branch_listing(Some("2"), vec![(1, json!({ "next": "a" })), (1, json!({ "sort_by": "updated_at" }))])]
#[case::listing_without_pages(Some("2"), vec![(3, json!({}))])]
#[tokio::test(start_paused = true)]
async fn neon_reads_each_listing_to_its_end(#[case] limit: Option<&str>, #[case] pages: Vec<(usize, Value)>) -> Outcome {
    let want = (pages.iter().map(|(count, _)| count).sum::<usize>(), pages.len());
    let (client, requests) = serve(pages.into_iter().map(|(count, pagination)| answer("200 OK", &json!({ "rows": vec![0; count], "pagination": pagination }).to_string())))?;
    let rows = |page: Value| page["rows"].as_array().cloned().unwrap_or_default();
    let query = iter::chain([("org_id", "org-1")], limit.map(|limit| ("limit", limit)));
    let listed = neon::Client::from(client).pages(["projects"], query, rows).try_collect::<Vec<_>>().await?;
    assert_eq!((listed.len(), requests()?), want);
    Ok(())
}

#[rstest]
#[case::only_one(&["org-1"], None, Some("org-1"), &["org-1"])]
#[case::several(&["org-1", "org-2"], None, None, &["org-1", "org-2"])]
#[case::declared(&["org-1", "org-2"], Some("org-2"), Some("org-2"), &["org-2"])]
#[case::out_of_reach(&["org-1"], Some("org-2"), None, &[])]
#[tokio::test(start_paused = true)]
async fn a_neon_key_orders_in_one_organization_and_finds_what_was_recorded_in_each_it_reaches(
    #[case] listed: &[&str],
    #[case] declared: Option<&str>,
    #[case] ordered: Option<&str>,
    #[case] reached: &[&str],
) -> Outcome {
    let organizations = listed.iter().map(|id| json!({ "id": id, "name": "Shop", "plan": "launch" })).collect::<Value>();
    let (client, requests) = serve([answer("200 OK", &json!({ "organizations": organizations }).to_string())])?;
    let account = neon::Account::new(client.into(), declared.map(str::to_owned), None);
    assert_eq!(account.account().await.ok().flatten().as_deref(), ordered);
    for recorded in ["org-1", "org-2", "org-3"] {
        assert_eq!(account.reaches(recorded).await?, reached.contains(&recorded), "{recorded}");
    }
    requests().map(drop)
}
