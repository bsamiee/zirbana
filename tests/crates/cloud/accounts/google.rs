use google_cloud_sql_v1::model::SqlInstancesPatchRequest;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::google::{Client, Credential, Mutation, Project, Service};
use zirbana_accounts::{Location, Progress, Scope};
use zirbana_accounts_tests::{Outcome, google_key, online};

use crate::fixtures::InTurn;

// --- [FIXTURES] ------------------------------------------------------------------------

fn project() -> Outcome<Project> { Ok(Project { client: Client::connect(Credential::ServiceAccount(&google_key("shop")?))?, id: "shop".to_owned(), location: Location::default() }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_change_of_a_cloud_sql_server_waits_for_the_one_that_runs() -> Outcome {
    let running =
        json!({ "error": { "code": 409, "message": "Operation failed because another operation was already in progress.", "errors": [{ "domain": "global", "reason": "operationInProgress" }] } });
    online(InTurn::new([(409, running), (200, json!({ "name": "operation-2", "status": "PENDING" }))]), async |internet| {
        SqlInstancesPatchRequest::new().set_instance("db").submit(&project()?).await?;
        assert_eq!(internet.written(), 2);
        Ok(())
    })
}

#[rstest]
#[cfg_attr(feature = "google-filestore", case::filestore(Service::Filestore, "projects/shop/locations/europe-west1/operations/operation-1",
    json!({ "done": true, "error": { "code": 8, "message": "no capacity" } }), "RESOURCE_EXHAUSTED: no capacity"))]
#[case::cloud_sql(Service::Sql, "operation-1", json!({ "status": "DONE", "error": { "errors": [{ "code": "INTERNAL_ERROR", "message": "no capacity" }] } }), "INTERNAL_ERROR: no capacity")]
fn a_failed_operation_names_its_code_and_its_message(#[case] service: Service, #[case] operation: &str, #[case] answer: Value, #[case] reason: &str) -> Outcome {
    online(InTurn::new([(200, answer)]), async |_| {
        let project = project()?;
        let operation = project.submitted(&service, operation.to_owned())?;
        assert_eq!(project.status(&operation).await?, Progress::Failed { reason: reason.to_owned() });
        Ok(())
    })
}
