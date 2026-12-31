use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::process::Command;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::github::{PreviewPolicy, delivery};
use zirbana_declarations::{PostgresCopies, app, backend, backups, environment, machine, node, postgres, s3_compatible, ssh};

use super::{Invocation, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

fn pipeline(project: &Project, settings: &[&str], chosen: &[&str]) -> Command {
    const REQUIRED: [&str; 7] = ["pipeline", "--branch", "main", "--runner", "ubuntu-latest", "--engine-version", "1.2.3"];
    project.engine(&[&["delivery"], settings, &REQUIRED, chosen].concat())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_pipeline_plans_production_from_the_release_that_staging_completed() -> Outcome {
    let project = Project::new(&[("backend.ts", "")])?;
    let promoting = |from: &str| pipeline(&project, &["--from", from], &["--no-definition", "--environment", "production"]);
    let workflow = promoting("staging").recorded::<Value>().await?;
    let stages = ["plan-staging", "promote-staging", "plan-production", "promote-production"].map(|name| {
        let job = &workflow["jobs"][name];
        json!([job["needs"], job["concurrency"]["group"], job["env"]])
    });
    let staging = json!({ "ZIRBANA_DELIVERY_ENVIRONMENT": "staging" });
    let release = "${{ needs.promote-staging.outputs.release }}";
    let production = json!({ "ZIRBANA_DELIVERY_ENVIRONMENT": "production", "ZIRBANA_DELIVERY_FROM": "staging", "ZIRBANA_DELIVERY_RELEASE": release });
    let expected = [
        json!([null, "delivery-staging", staging]),
        json!([["plan-staging"], "delivery-staging", staging]),
        json!([["promote-staging"], "delivery-production", production]),
        json!([["promote-staging", "plan-production"], "delivery-production", production]),
    ];
    assert_eq!(stages, expected);
    promoting("production").refused(ExitCode::DataErr).await.map(drop)
}

#[tokio::test]
async fn a_preview_that_starts_with_data_reads_its_archives_with_the_login_of_its_github_environment() -> Outcome {
    let [production, staging] = ["production", "staging"].map(|name| environment(name).machines(machine(name, ssh("203.0.113.7"))));
    let production = production.backup(backups(s3_compatible("archives", "https://objects.test", "here").credential("ARCHIVES")));
    let preview = PreviewPolicy::new(&staging, "7d").data(&production);
    let web = app("web", node("./web")).resources("db", postgres().copies(PostgresCopies::new()));
    let project = Project::declaring(&backend("tools").apps(web).delivery(delivery(&production).preview(preview)).environments([production, staging]))?;
    let workflow = pipeline(&project, &[], &["--language", "typescript"]).recorded::<Value>().await?;
    let mut steps = workflow["jobs"]["preview"]["steps"].as_array().into_iter().flatten();
    let step = steps.find(|step| step["id"] == "delivery").ok_or("the preview job delivers")?;

    let secrets = BTreeMap::from([("ARCHIVES_S3_ACCESS_KEY_ID", "reader"), ("ARCHIVES_S3_SECRET_ACCESS_KEY", "reader-secret")]);
    let held = |text: &Value| secrets.get(text.as_str()?.strip_prefix("${{ secrets.")?.strip_suffix(" }}")?);
    let given = step["env"].as_object().into_iter().flatten().filter_map(|(name, text)| Some((name, held(text)?)));
    let script = ["zirbana() { env; }", step["run"].as_str().ok_or("the step runs a script")?].join("\n");
    let output = Command::new("bash").args(["--noprofile", "--norc", "-eo", "pipefail", "-c", &script]).envs(given).output().await?;
    let printed = str::from_utf8(&output.stdout)?;
    let archives = printed.lines().filter(|line| line.contains("ARCHIVES_")).filter_map(|line| line.split_once('=')).collect::<BTreeSet<_>>();
    assert_eq!((output.status.success(), archives), (true, secrets.into_iter().collect()), "what the engine gets from {step}: {output:?}");
    Ok(())
}
