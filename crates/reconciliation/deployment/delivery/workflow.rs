use serde_json::{Value, json};
use zirbana_document::measure::Duration;
use zirbana_document::names::Name;

// --- [WORKFLOW] -------------------------------------------------------------------------

#[derive(Debug)]
pub struct Workflow<'settings> {
    pub runner: &'settings str,
    pub environment: &'settings Name,
    pub branch: &'settings str,
    pub preview: Option<(&'settings Name, Duration)>,
    pub schedule: Option<&'settings str>,
}

impl Workflow<'_> {
    #[must_use]
    pub fn document(&self) -> Value {
        let Self { runner, environment, branch, preview, schedule } = self;
        let pattern = branch.replace('+', "\\+").replace('!', "\\!");
        let mut triggers = json!({
            "push": { "branches": [pattern] },
            "workflow_dispatch": {},
        });
        let mut variables = json!({
            "ZIRBANA_DELIVERY_ENVIRONMENT": environment,
            "ZIRBANA_DELIVERY_BRANCH": branch,
            "GITHUB_TOKEN": "${{ github.token }}",
        });
        preview.iter().for_each(|(template, lifetime)| {
            triggers["pull_request_target"] = json!({ "branches": [pattern], "types": ["opened", "reopened", "synchronize", "closed"] });
            variables["ZIRBANA_DELIVERY_PREVIEW"] = json!(template);
            variables["ZIRBANA_DELIVERY_PREVIEW_FOR"] = json!(lifetime);
        });
        schedule.or(preview.is_some().then_some("*/5 * * * *")).into_iter().for_each(|cron| {
            triggers["schedule"] = json!([{ "cron": cron }]);
        });
        json!({
            "name": format!("Deliver {environment}"),
            "on": triggers,
            "permissions": { "contents": "read", "pull-requests": "read" },
            "concurrency": { "group": format!("zirbana-delivery-{environment}"), "queue": "max" },
            "jobs": {
                "deliver": {
                    "runs-on": runner,
                    "steps": [{
                        "name": format!("Reconcile {environment}"),
                        "env": variables,
                        "run": "zirbana deliver",
                    }],
                },
            },
        })
    }
}
