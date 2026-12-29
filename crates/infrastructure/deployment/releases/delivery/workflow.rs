use core::{iter, num::NonZero};
use std::collections::BTreeMap;

use itertools::Itertools;
use serde_json::json;
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana_code_hosts::actions::login::Login;
use zirbana_code_hosts::actions::workflow::{Access, Concurrency, Environment, Expression, Job, Queue, Step, Waiting, Workflow, escape_pattern};

use super::{PLAN_BASIS, TOKEN};
use crate::accounts::credentials::ROOT_KEY;
use crate::definition::Evaluator;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Pipeline<'settings> {
    pub archives: Vec<String>,
    pub runner: &'settings str,
    pub environment: &'settings Name,
    pub branch: &'settings str,
    pub preview: Option<&'settings (Name, Duration)>,
    pub schedule: Option<&'settings str>,
    pub engine_repository: &'settings str,
    pub engine_version: &'settings str,
    pub engine_run: Option<NonZero<u64>>,
    pub evaluator: Evaluator,
}

impl Pipeline<'_> {
    pub(super) fn workflow(&self) -> Workflow {
        const PULL: &str =
            "github.event_name == 'pull_request_target' && github.event.pull_request.head.repo.id == github.event.repository.id && (github.event.action != 'edited' || github.event.changes.base)";
        const BASIS: &str = "needs.plan.outputs.basis";
        let Self { environment, branch, preview, schedule, .. } = self;
        let production = format!("(github.event_name == 'push' || github.event_name == 'workflow_dispatch') && github.ref == {}", Expression::literal(&format!("refs/heads/{branch}")));
        let (proposed, reviewer) = match preview {
            None => (production.clone(), format!("{environment}-plan")),
            Some((template, _)) => (
                format!("({production}) || (({PULL}) && github.event.action != 'closed')"),
                format!("${{{{ case(github.event_name == 'pull_request_target', '{template}-plan', '{environment}-plan') }}}}"),
            ),
        };
        let upkeep = match (schedule, preview) {
            (None, None) => "zirbana delivery report",
            (Some(_), _) | (None, Some(_)) => "zirbana delivery drift",
        };
        let plan = Job {
            outputs: [("basis".to_owned(), "${{ steps.delivery.outputs.basis }}".to_owned())].into(),
            ..self.job(proposed, reviewer, &[("pull-requests", Access::Write), ("statuses", Access::Write)], "zirbana delivery plan", None)
        };
        let promote = Job {
            needs: vec!["plan".to_owned()],
            ..self.job(format!("({production}) && {BASIS} != ''"), environment.to_string(), &[("deployments", Access::Write), ("statuses", Access::Write)], "zirbana delivery promote", Some(BASIS))
        };
        let preview_job = preview.map(|(template, _)| Job {
            needs: vec!["plan".to_owned()],
            ..self.job(
                format!("!cancelled() && ({PULL}) && (github.event.action == 'closed' || (needs.plan.result == 'success' && {BASIS} != ''))"),
                template.to_string(),
                &[("pull-requests", Access::Read), ("deployments", Access::Write), ("statuses", Access::Write)],
                "zirbana delivery",
                Some(BASIS),
            )
        });
        let maintenance = self.job(
            "github.event_name == 'schedule'".to_owned(),
            format!("{environment}-maintenance"),
            &[("actions", Access::Read), ("pull-requests", Access::Write), ("deployments", Access::Write), ("statuses", Access::Write)],
            upkeep,
            None,
        );
        let pattern = escape_pattern(branch);
        let events = [("push", json!({ "branches": [pattern] })), ("workflow_dispatch", json!({})), ("schedule", json!([{ "cron": schedule.unwrap_or("*/5 * * * *") }]))];
        let pulls = preview.map(|_| ("pull_request_target", json!({ "branches": [pattern], "types": ["opened", "reopened", "synchronize", "edited", "closed"] })));
        let settings = [("ZIRBANA_DELIVERY_ENVIRONMENT", environment.to_string()), ("ZIRBANA_DELIVERY_BRANCH", (*branch).to_owned())];
        let policy = preview.map(|(template, lifetime)| [("ZIRBANA_DELIVERY_PREVIEW", template.to_string()), ("ZIRBANA_DELIVERY_PREVIEW_FOR", lifetime.to_string())]);
        let queue = format!("delivery-{environment}");
        let group = format!(
            "${{{{ case(github.event_name == 'pull_request_target', format('{queue}-pr-{{0}}', github.event.pull_request.number), \
             github.event_name == 'schedule', '{queue}-maintenance', '{queue}') }}}}"
        );
        Workflow {
            name: format!("Deliver {environment}"),
            on: iter::chain(events, pulls).map(|(event, filters)| (event.to_owned(), filters)).collect(),
            concurrency: Some(Concurrency { group, waiting: Waiting::Queue(Queue::Max) }),
            env: iter::chain(settings, policy.into_iter().flatten()).map(|(name, value)| (name.to_owned(), value)).collect(),
            jobs: iter::chain([("plan", plan), ("promote", promote), ("maintenance", maintenance)], preview_job.map(|job| ("preview", job))).map(|(id, job)| (id.to_owned(), job)).collect(),
            ..
        }
    }

    fn job(&self, condition: String, environment: String, access: &[(&str, Access)], command: &str, basis: Option<&str>) -> Job {
        let bundle = self.engine_run.map(|_| ("actions", Access::Read));
        let permissions = [("contents", Access::Read), ("id-token", Access::Write)].into_iter().chain(bundle).chain(access.iter().copied());
        Job {
            condition: Some(condition.into()),
            runs_on: self.runner.to_owned(),
            environment: Some(Environment { name: environment, deployment: false, .. }),
            permissions: permissions.map(|(scope, level)| (scope.to_owned(), level)).collect(),
            steps: self.steps(command, basis),
            ..
        }
    }

    fn steps(&self, command: &str, basis: Option<&str>) -> Vec<Step> {
        let variable = Expression::variable;
        let or_default = |name, value| variable(name).or(&Expression::literal(value));
        let logins = [
            Login::Aws { role: variable("AWS_ROLE_ARN"), region: variable("AWS_REGION"), audience: Some(variable("AWS_OIDC_AUDIENCE")) },
            Login::GoogleCloud { provider: variable("GOOGLE_WORKLOAD_IDENTITY_PROVIDER"), service_account: Some(variable("GOOGLE_SERVICE_ACCOUNT")), audience: Some(variable("GOOGLE_OIDC_AUDIENCE")) },
            Login::Doppler { identity: variable("DOPPLER_SERVICE_IDENTITY_ID"), audience: Some(variable("DOPPLER_OIDC_AUDIENCE")), variable: or_default("DOPPLER_TOKEN_VARIABLE", "DOPPLER_TOKEN") },
            Login::OpenBao {
                address: variable("BAO_ADDR"),
                mount: or_default("BAO_JWT_MOUNT", "jwt"),
                role: variable("BAO_JWT_ROLE"),
                namespace: Some(variable("BAO_NAMESPACE")),
                audience: Some(variable("BAO_OIDC_AUDIENCE")),
                variable: or_default("BAO_TOKEN_VARIABLE", "BAO_TOKEN"),
            },
        ];
        (self.evaluator.setup)().into_iter().chain([self.installation()]).chain(logins.map(Step::from)).chain([delivery(command, basis, &self.archives)]).collect()
    }

    fn installation(&self) -> Step {
        let Evaluator { asset, folder, install, variable: (variable, location), .. } = self.evaluator;
        let release = r#"gh release download "v$ENGINE_VERSION" --repo "$ENGINE_REPOSITORY""#;
        let download = self.engine_run.map_or_else(
            || {
                format!(
                    r#"{release} --dir "$bundle/engines" --pattern "$ENGINE_ASSET" --pattern 'zirbana-linux-*' --pattern SHA256SUMS
{release} --dir "$packages" --pattern "{asset}""#
                )
            },
            |run| format!(r#"gh run download {run} --repo "$ENGINE_REPOSITORY" --name "install-$ENGINE_VERSION" --dir "$bundle""#),
        );
        let script = format!(
            r#"bundle=$(mktemp -d "$RUNNER_TEMP/delivery.XXXXXX")
packages="$bundle/{folder}"
evaluator="$bundle/evaluator"
{download}
unset GH_TOKEN
install -m 0755 "$bundle/engines/$ENGINE_ASSET" "$bundle/zirbana"
{install}
printf '%s\n' "$bundle" >>"$GITHUB_PATH"
printf '%s=%s\n' ZIRBANA_ENGINE_ASSETS "$bundle/engines" {variable} "{location}" >>"$GITHUB_ENV""#
        );
        let env = [
            ("GH_TOKEN", "${{ secrets.DELIVERY_ENGINE_TOKEN || github.token }}"),
            ("ENGINE_REPOSITORY", self.engine_repository),
            ("ENGINE_VERSION", self.engine_version),
            (
                "ENGINE_ASSET",
                "zirbana-${{ case(runner.os == 'macOS', 'darwin', runner.os == 'Linux', 'linux', runner.os) }}-\
                 ${{ case(runner.arch == 'ARM64', 'arm64', runner.arch == 'X64', 'x64', runner.arch) }}",
            ),
        ];
        Step { name: Some("Install the pinned engine and definition SDK".to_owned()), env: env.map(|(name, value)| (name.to_owned(), value.to_owned())).into(), ..Step::run(script) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn delivery(command: &str, basis: Option<&str>, archives: &[String]) -> Step {
    const GOOGLE: &str = r#"[[ -z $GOOGLE_GHA_CREDS_PATH ]] || export GOOGLE_EXTERNAL_ACCOUNT_JSON="$(<"$GOOGLE_GHA_CREDS_PATH")""#;
    let logins = [
        (ROOT_KEY, Expression::secret(ROOT_KEY)),
        ("PGPASSWORD", Expression::secret("PGPASSWORD")),
        ("AZURE_GITHUB_TENANT_ID", Expression::variable("AZURE_TENANT_ID")),
        ("AZURE_GITHUB_CLIENT_ID", Expression::variable("AZURE_CLIENT_ID")),
        ("AZURE_OIDC_AUDIENCE", Expression::variable("AZURE_OIDC_AUDIENCE")),
        ("AZURE_AUTHORITY_HOST", Expression::variable("AZURE_AUTHORITY_HOST")),
    ];
    let archives = archives.iter().map(|name| (name.as_str(), Expression::secret(name)));
    let credentials = iter::chain(archives, logins).collect::<BTreeMap<_, _>>();
    let exports = credentials.iter().format_with("\n", |(name, _), out| out(&format_args!("[[ -z $DELIVERY_{name} ]] || export {name}=\"$DELIVERY_{name}\"\nunset DELIVERY_{name}")));
    let script = format!("{exports}\n{GOOGLE}\n{command}");
    let settings = iter::chain([(TOKEN, "github.token")], basis.map(|basis| (PLAN_BASIS, basis))).map(|(name, value)| (name.to_owned(), format!("${{{{ {value} }}}}")));
    let env = settings.chain(credentials.iter().map(|(name, value)| (format!("DELIVERY_{name}"), value.embedded()))).collect();
    Step { id: Some("delivery".to_owned()), env, ..Step::run(script) }
}
