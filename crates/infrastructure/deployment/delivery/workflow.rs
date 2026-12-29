use core::{fmt, num::NonZero};
use std::collections::BTreeMap;

use itertools::Itertools;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use zirbana::names::Name;
use zirbana::quantities::Duration;

use super::{PLAN_BASIS, REVISION, TOKEN};
use crate::accounts::credentials::ROOT_KEY;

// --- [VALUES] --------------------------------------------------------------------------

const RELEASE: &str = r#"assets="$bundle"
gh release download "v$ENGINE_VERSION" --repo "$ENGINE_REPOSITORY" --dir "$bundle" \
  --pattern "$ENGINE_ASSET" --pattern 'zirbana-linux-*' --pattern SHA256SUMS \
  --pattern "zirbana-$ENGINE_VERSION.tgz" --pattern 'zirbana-*.whl'
unset GH_TOKEN
mkdir "$bundle/typescript"
tar -xzf "$bundle/zirbana-$ENGINE_VERSION.tgz" --strip-components=1 -C "$bundle/typescript"
wheels="$bundle""#;

const ARTIFACT: &str = r#"assets="$bundle/engines"
wheels="$bundle/wheels/engine-${ENGINE_ASSET#zirbana-}"
gh run download "$ENGINE_RUN" --repo "$ENGINE_REPOSITORY" --name "install-$ENGINE_VERSION" --dir "$bundle"
unset GH_TOKEN"#;

const INSTALL: &str = r#"install -m 0755 "$assets/$ENGINE_ASSET" "$bundle/zirbana"
UV_PYTHON_BIN_DIR="$bundle" uv python install --default 3.15
uv pip install --python "$bundle/python3" --target "$bundle/python-sdk" --no-index --find-links "$wheels" "zirbana==$ENGINE_VERSION"
printf '%s\n' "$bundle" >> "$GITHUB_PATH"
printf 'ZIRBANA_ENGINE_ASSETS=%s\nZIRBANA_EVALUATOR=%s\nPYTHONPATH=%s\n' \
  "$assets" "$bundle/typescript/dist/evaluation.js" "$bundle/python-sdk" >> "$GITHUB_ENV""#;

const GOOGLE: &str = r#"audience=${GOOGLE_OIDC_AUDIENCE:-https://iam.googleapis.com/$GOOGLE_PROVIDER}
encoded=$(jq -rn --arg audience "$audience" '$audience | @uri')
credentials=$(jq -cn \
  --arg audience "//iam.googleapis.com/$GOOGLE_PROVIDER" \
  --arg url "$ACTIONS_ID_TOKEN_REQUEST_URL&audience=$encoded" \
  --arg authorization "Bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN" \
  --arg service_account "$GOOGLE_SERVICE_ACCOUNT" '
  {type:"external_account", audience:$audience,
   subject_token_type:"urn:ietf:params:oauth:token-type:jwt",
   token_url:"https://sts.googleapis.com/v1/token",
   credential_source:{url:$url,headers:{Authorization:$authorization},format:{type:"json",subject_token_field_name:"value"}}}
  + ({service_account_impersonation_url:("https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/" + $service_account + ":generateAccessToken")}
     | with_entries(select($service_account != "")))
')
config=$(mktemp "$RUNNER_TEMP/google.XXXXXX")
printf '%s\n' "$credentials" > "$config"
printf 'GOOGLE_APPLICATION_CREDENTIALS=%s\nGOOGLE_EXTERNAL_ACCOUNT_JSON=%s\n' "$config" "$credentials" >> "$GITHUB_ENV""#;

const STORE_TOKEN: &str = r#"audience=${OIDC_AUDIENCE:-$GITHUB_SERVER_URL/${GITHUB_REPOSITORY%%/*}}
oidc=$(curl -fsS -G -H "Authorization: Bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN" --data-urlencode "audience=$audience" "$ACTIONS_ID_TOKEN_REQUEST_URL" | jq -er .value)
issued=$(jq -cn --arg id "$IDENTITY" --arg assertion "$oidc" '{(env.IDENTITY_FIELD):$id,(env.ASSERTION_FIELD):$assertion}' |
  curl -fsS -H 'Content-Type: application/json' -H "X-Vault-Namespace: $STORE_NAMESPACE" --data-binary @- "$ISSUER" | jq -er "$ISSUED_TOKEN")
printf '::add-mask::%s\n' "$issued"
printf '%s=%s\n' "$TOKEN_VARIABLE" "$issued" >> "$GITHUB_ENV""#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Workflow<'settings> {
    pub runner: &'settings str,
    pub environment: &'settings Name,
    pub branch: &'settings str,
    pub preview: Option<&'settings (Name, Duration)>,
    pub schedule: Option<&'settings str>,
    pub engine_repository: &'settings str,
    pub engine_version: &'settings str,
    pub engine_run: Option<NonZero<u64>>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Pipeline {
    pub name: String,
    pub on: BTreeMap<&'static str, Value>,
    pub permissions: BTreeMap<&'static str, &'static str>,
    pub defaults: BTreeMap<&'static str, BTreeMap<&'static str, &'static str>>,
    pub concurrency: BTreeMap<&'static str, String>,
    pub env: BTreeMap<&'static str, String>,
    pub jobs: BTreeMap<&'static str, Job>,
}

impl fmt::Display for Pipeline {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { writeln!(out, "{}", serde_json::to_string_pretty(self).map_err(|_| fmt::Error)?) }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct Job {
    pub r#if: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<&'static str>,
    pub runs_on: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<Environment>,
    pub permissions: BTreeMap<&'static str, &'static str>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<&'static str, &'static str>,
    pub steps: Vec<Value>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Environment {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployment: Option<bool>,
}

impl Workflow<'_> {
    #[must_use]
    pub fn document(&self) -> Pipeline {
        let Self { runner, environment, branch, preview, schedule, .. } = self;
        let pattern =
            branch.chars().flat_map(|character| matches!(character, '\\' | '*' | '?' | '+' | '[' | ']' | '!').then_some('\\').into_iter().chain(core::iter::once(character))).collect::<String>();
        let maintenance = match (schedule, preview) {
            (None, None) => "zirbana delivery report",
            _ => "zirbana delivery drift",
        };
        let triggers = [
            Some(("push", json!({ "branches": [pattern] }))),
            Some(("workflow_dispatch", json!({}))),
            preview.map(|_| ("pull_request_target", json!({ "branches": [pattern], "types": ["opened", "reopened", "synchronize", "edited", "closed"] }))),
            Some(("schedule", json!([{ "cron": schedule.unwrap_or("*/5 * * * *") }]))),
        ]
        .into_iter()
        .flatten()
        .collect::<BTreeMap<_, _>>();
        let variables = [
            Some(("ZIRBANA_DELIVERY_ENVIRONMENT", environment.to_string())),
            Some(("ZIRBANA_DELIVERY_BRANCH", branch.to_string())),
            preview.map(|(template, _)| ("ZIRBANA_DELIVERY_PREVIEW", template.to_string())),
            preview.map(|(_, lifetime)| ("ZIRBANA_DELIVERY_PREVIEW_FOR", lifetime.to_string())),
        ]
        .into_iter()
        .flatten()
        .collect::<BTreeMap<_, _>>();
        let production = format!("(github.event_name == 'push' || github.event_name == 'workflow_dispatch') && github.ref == 'refs/heads/{}'", branch.replace('\'', "''"));
        let pull =
            "github.event_name == 'pull_request_target' && github.event.pull_request.head.repo.id == github.event.repository.id && (github.event.action != 'edited' || github.event.changes.base)";
        let preview_open = format!("({pull}) && github.event.action != 'closed'");
        let plan_condition = preview.map_or_else(|| production.clone(), |_| format!("({production}) || ({preview_open})"));
        let plan_environment =
            preview.map_or_else(|| format!("{environment}-plan"), |(template, _)| format!("${{{{ case(github.event_name == 'pull_request_target', '{template}-plan', '{environment}-plan') }}}}"));
        let permissions = |more: &[(&'static str, &'static str)]| {
            [("contents", "read"), ("id-token", "write")].into_iter().chain(self.engine_run.map(|_| ("actions", "read"))).chain(more.iter().copied()).collect::<BTreeMap<_, _>>()
        };
        let plan = Job {
            r#if: plan_condition,
            needs: Vec::new(),
            runs_on: runner.to_string(),
            environment: Some(Environment { name: plan_environment, deployment: Some(false) }),
            permissions: permissions(&[("pull-requests", "write"), ("statuses", "write")]),
            outputs: [("basis", "${{ steps.delivery.outputs.basis }}")].into(),
            steps: self.steps("zirbana delivery plan", &[(REVISION, "${{ case(github.event_name == 'pull_request_target', github.event.pull_request.head.sha, github.sha) }}")]),
        };
        let promote = Job {
            r#if: format!("({production}) && needs.plan.outputs.basis != ''"),
            needs: vec!["plan"],
            runs_on: runner.to_string(),
            environment: Some(Environment { name: environment.to_string(), deployment: Some(false) }),
            permissions: permissions(&[("deployments", "write"), ("statuses", "write")]),
            outputs: BTreeMap::new(),
            steps: self.steps("zirbana delivery promote", &[(REVISION, "${{ github.sha }}"), (PLAN_BASIS, "${{ needs.plan.outputs.basis }}")]),
        };
        let preview_job = preview.map(|(template, _)| Job {
            r#if: format!("!cancelled() && ({pull}) && (github.event.action == 'closed' || (needs.plan.result == 'success' && needs.plan.outputs.basis != ''))"),
            needs: vec!["plan"],
            runs_on: runner.to_string(),
            environment: Some(Environment { name: template.to_string(), deployment: Some(false) }),
            permissions: permissions(&[("pull-requests", "read"), ("deployments", "write"), ("statuses", "write")]),
            outputs: BTreeMap::new(),
            steps: self.steps("zirbana delivery", &[(REVISION, "${{ github.event.pull_request.head.sha }}"), (PLAN_BASIS, "${{ needs.plan.outputs.basis }}")]),
        });
        let maintenance = Job {
            r#if: "github.event_name == 'schedule'".to_owned(),
            needs: Vec::new(),
            runs_on: runner.to_string(),
            environment: Some(Environment { name: format!("{environment}-maintenance"), deployment: Some(false) }),
            permissions: permissions(&[("actions", "read"), ("pull-requests", "write"), ("deployments", "write"), ("statuses", "write")]),
            outputs: BTreeMap::new(),
            steps: self.steps(maintenance, &[]),
        };
        let jobs = [Some(("plan", plan)), Some(("promote", promote)), preview_job.map(|job| ("preview", job)), Some(("maintenance", maintenance))].into_iter().flatten().collect::<BTreeMap<_, _>>();
        let group = format!("delivery-{environment}");
        let group = format!(
            "${{{{ case(github.event_name == 'pull_request_target', format('{group}-pr-{{0}}', github.event.pull_request.number), \
             github.event_name == 'schedule', '{group}-maintenance', '{group}') }}}}"
        );
        Pipeline {
            name: format!("Deliver {environment}"),
            on: triggers,
            permissions: BTreeMap::new(),
            defaults: [("run", [("shell", "bash")].into())].into(),
            concurrency: [("group", group), ("queue", "max".to_owned())].into(),
            env: variables,
            jobs,
        }
    }

    fn steps(&self, command: &str, environment: &[(&str, &str)]) -> Vec<Value> {
        let azure = [
            ("AZURE_GITHUB_TENANT_ID", "AZURE_TENANT_ID"),
            ("AZURE_GITHUB_CLIENT_ID", "AZURE_CLIENT_ID"),
            ("AZURE_OIDC_AUDIENCE", "AZURE_OIDC_AUDIENCE"),
            ("AZURE_AUTHORITY_HOST", "AZURE_AUTHORITY_HOST"),
        ];
        let credentials = [ROOT_KEY, "PGPASSWORD"].into_iter().map(|name| (name, "secrets", name)).chain(azure.map(|(name, source)| (name, "vars", source)));
        let supplied = credentials.clone().format_with("\n", |(name, ..), write| write(&format_args!("[[ -z $DELIVERY_{name} ]] || export {name}=\"$DELIVERY_{name}\"\nunset DELIVERY_{name}")));
        let environment = environment
            .iter()
            .copied()
            .chain([(TOKEN, "${{ github.token }}")])
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .chain(credentials.map(|(name, context, source)| (format!("DELIVERY_{name}"), format!("${{{{ {context}.{source} }}}}"))))
            .collect::<Value>();
        let download = self.engine_run.map_or(RELEASE, |_| ARTIFACT);
        let install = format!("bundle=$(mktemp -d \"$RUNNER_TEMP/delivery.XXXXXX\")\n{download}\n{INSTALL}");
        vec![
            json!({
                "uses": "astral-sh/setup-uv@36300bab3f61b84e19f32b6bd26b7897f3c7e951",
                "with": { "version": "${{ vars.DELIVERY_UV_VERSION || 'latest' }}", "enable-cache": false },
            }),
            json!({
                "name": "Install the pinned engine and definition SDKs",
                "env": {
                    "GH_TOKEN": "${{ secrets.DELIVERY_ENGINE_TOKEN || github.token }}",
                    "ENGINE_REPOSITORY": self.engine_repository,
                    "ENGINE_VERSION": self.engine_version,
                    "ENGINE_RUN": self.engine_run.map_or_else(String::new, |run| run.to_string()),
                    "ENGINE_ASSET": "zirbana-${{ case(runner.os == 'macOS', 'darwin', runner.os == 'Linux', 'linux', runner.os) }}-\
                                     ${{ case(runner.arch == 'ARM64', 'arm64', runner.arch == 'X64', 'x64', runner.arch) }}",
                },
                "run": install,
            }),
            json!({
                "uses": "actions/setup-node@8fccf151e3ba8038c300f83b40c8fd1e94f9c5ce",
                "with": { "node-version": "${{ vars.DELIVERY_NODE_VERSION || '27' }}", "package-manager-cache": false },
            }),
            json!({ "name": "Install Corepack", "run": "npm install --global corepack\ncorepack enable" }),
            json!({ "uses": "oven-sh/setup-bun@0c5077e51419868618aeaa5fe8019c62421857d6" }),
            json!({
                "name": "Sign in to AWS",
                "if": "vars.AWS_ROLE_ARN != ''",
                "uses": "aws-actions/configure-aws-credentials@789683517d297d8e6dae7a179e3ab5483a61a739",
                "with": {
                    "role-to-assume": "${{ vars.AWS_ROLE_ARN }}",
                    "aws-region": "${{ vars.AWS_REGION }}",
                    "audience": "${{ vars.AWS_OIDC_AUDIENCE || 'sts.amazonaws.com' }}",
                    "role-session-name": "delivery-${{ github.run_id }}",
                },
            }),
            json!({
                "name": "Configure Google Cloud workload identity",
                "if": "vars.GOOGLE_WORKLOAD_IDENTITY_PROVIDER != ''",
                "env": {
                    "GOOGLE_PROVIDER": "${{ vars.GOOGLE_WORKLOAD_IDENTITY_PROVIDER }}",
                    "GOOGLE_SERVICE_ACCOUNT": "${{ vars.GOOGLE_SERVICE_ACCOUNT }}",
                    "GOOGLE_OIDC_AUDIENCE": "${{ vars.GOOGLE_OIDC_AUDIENCE }}",
                },
                "run": GOOGLE,
            }),
            json!({
                "name": "Sign in to Doppler",
                "if": "vars.DOPPLER_SERVICE_IDENTITY_ID != ''",
                "env": {
                    "IDENTITY": "${{ vars.DOPPLER_SERVICE_IDENTITY_ID }}",
                    "OIDC_AUDIENCE": "${{ vars.DOPPLER_OIDC_AUDIENCE }}",
                    "ISSUER": "https://api.doppler.com/v3/auth/oidc",
                    "IDENTITY_FIELD": "identity",
                    "ASSERTION_FIELD": "token",
                    "ISSUED_TOKEN": ".token",
                    "TOKEN_VARIABLE": "${{ vars.DOPPLER_TOKEN_VARIABLE || 'DOPPLER_TOKEN' }}",
                },
                "run": STORE_TOKEN,
            }),
            json!({
                "name": "Sign in to OpenBao",
                "if": "vars.BAO_JWT_ROLE != ''",
                "env": {
                    "IDENTITY": "${{ vars.BAO_JWT_ROLE }}",
                    "OIDC_AUDIENCE": "${{ vars.BAO_OIDC_AUDIENCE }}",
                    "ISSUER": "${{ vars.BAO_ADDR }}/v1/auth/${{ vars.BAO_JWT_MOUNT || 'jwt' }}/login",
                    "STORE_NAMESPACE": "${{ vars.BAO_NAMESPACE }}",
                    "IDENTITY_FIELD": "role",
                    "ASSERTION_FIELD": "jwt",
                    "ISSUED_TOKEN": ".auth.client_token",
                    "TOKEN_VARIABLE": "${{ vars.BAO_TOKEN_VARIABLE || 'BAO_TOKEN' }}",
                },
                "run": STORE_TOKEN,
            }),
            json!({ "id": "delivery", "env": environment, "run": format!("{supplied}\n{command}") }),
        ]
    }
}
