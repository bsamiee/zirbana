use std::collections::BTreeMap;

use serde_json::{Value, json};
use zirbana::names::Name;
use zirbana::quantities::Duration;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Workflow<'settings> {
    pub runner: &'settings str,
    pub environment: &'settings Name,
    pub branch: &'settings str,
    pub preview: Option<&'settings (Name, Duration)>,
    pub schedule: Option<&'settings str>,
}

impl Workflow<'_> {
    #[must_use]
    pub fn document(&self) -> Value {
        let Self { runner, environment, branch, preview, schedule } = self;
        let pattern =
            branch.chars().flat_map(|character| matches!(character, '\\' | '*' | '?' | '+' | '[' | ']' | '!').then_some('\\').into_iter().chain(core::iter::once(character))).collect::<String>();
        let schedule = schedule.or(preview.is_some().then_some("*/5 * * * *"));
        let triggers = [
            Some(("push", json!({ "branches": [pattern] }))),
            Some(("workflow_dispatch", json!({}))),
            preview.map(|_| ("pull_request_target", json!({ "branches": [pattern], "types": ["opened", "reopened", "synchronize", "edited", "closed"] }))),
            schedule.map(|cron| ("schedule", json!([{ "cron": cron }]))),
        ]
        .into_iter()
        .flatten()
        .collect::<BTreeMap<_, _>>();
        let variables = [
            Some(("ZIRBANA_DELIVERY_ENVIRONMENT", json!(environment))),
            Some(("ZIRBANA_DELIVERY_BRANCH", json!(branch))),
            Some(("GITHUB_TOKEN", json!("${{ github.token }}"))),
            preview.map(|(template, _)| ("ZIRBANA_DELIVERY_PREVIEW", json!(template))),
            preview.map(|(_, lifetime)| ("ZIRBANA_DELIVERY_PREVIEW_FOR", json!(lifetime))),
        ]
        .into_iter()
        .flatten()
        .collect::<BTreeMap<_, _>>();
        json!({
            "name": format!("Deliver {environment}"),
            "on": triggers,
            "permissions": { "contents": "read", "pull-requests": "read" },
            "concurrency": { "group": format!("zirbana-delivery-{environment}"), "queue": "max" },
            "jobs": {
                "deliver": {
                    "if": "github.event.action != 'edited' || github.event.changes.base",
                    "runs-on": runner,
                    "steps": [{
                        "name": format!("Reconcile {environment}"),
                        "env": variables,
                        "run": "zirbana delivery",
                    }],
                },
            },
        })
    }
}
