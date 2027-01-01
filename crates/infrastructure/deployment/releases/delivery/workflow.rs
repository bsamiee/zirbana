use core::{iter, num::NonZero};
use std::borrow::Cow;

use schemars::JsonSchema;
use serde::Deserialize;
use zirbana::declaration::Lookup;
use zirbana::delivery::{CronExpression, Delivery, EngineRelease, ReleaseVersion, Repository, Runner};
use zirbana::names::Name;
use zirbana::project::{Document, Version};
use zirbana_code_hosts::github::actions::login::Login;
use zirbana_code_hosts::github::actions::toolchain;
use zirbana_code_hosts::github::actions::workflow::{Access, Concurrency, Dispatch, Environment, Expression, Job, Queue, Schedule, Step, Trigger, Triggers, Workflow, escape_pattern};

use super::{BRANCH, ENVIRONMENT, FROM, PLAN_BASIS, PREVIEW, PREVIEW_FOR, Policy, RELEASE, TOKEN, undeclared};
use crate::DeploymentError;
use crate::accounts::credentials::{ROOT_KEY, Secret};
use crate::definition::Language;
use crate::requests::describe;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(inline, transform = describe::<Self>)]
pub struct PipelineSettings {
    #[arg(long)]
    pub runner: Option<Runner>,
    #[arg(long, help = "Language of the definition, read from its file when omitted")]
    pub language: Option<Language>,
    #[arg(long, help = "Five-field cron schedule for drift and preview expiry")]
    pub schedule: Option<CronExpression>,
    #[arg(long, help = "GitHub repository that publishes the engine release")]
    pub engine_repository: Option<Repository>,
    #[arg(long, help = "Exact engine release version to install")]
    pub engine_version: Option<ReleaseVersion>,
    #[arg(long, help = "GitHub Actions run ID with the private installation artifact")]
    pub engine_run: Option<NonZero<u64>>,
    #[serde(default)]
    #[arg(long, help = "Generate from explicit options without evaluating a definition")]
    pub no_definition: bool,
}

pub(super) struct Pipeline<'settings> {
    policy: &'settings Policy,
    runner: Runner,
    schedule: Option<CronExpression>,
    engine: EngineRelease,
    language: Language,
    archives: Vec<String>,
}

impl<'settings> Pipeline<'settings> {
    const PLANNING: [(&'static str, Access); 2] = [("pull-requests", Access::Write), ("statuses", Access::Write)];
    const DEPLOYING: [(&'static str, Access); 2] = [("deployments", Access::Write), ("statuses", Access::Write)];

    pub(super) fn new(settings: PipelineSettings, language: Language, policy: &'settings Policy, document: Option<&Document>) -> Result<Self, DeploymentError> {
        let declared = document.and_then(|document| document.delivery.as_ref()).map(|Delivery::GitHub(declared)| declared);
        let engine = declared.and_then(|declared| declared.engine.as_ref());
        let run = settings.engine_run.or(engine.and_then(|engine| engine.run));
        let published = || env!("CARGO_PKG_REPOSITORY").strip_prefix("https://github.com/")?.parse().ok();
        let current = || Version::VERSION.parse().ok().filter(|_| run.is_some() || Version::VERSION != "0.0.0");
        let repository = settings
            .engine_repository
            .or_else(|| engine.map(|engine| engine.repository.clone()))
            .or_else(published)
            .ok_or_else(|| undeclared("the GitHub repository of the engine's releases", "engine-repository"))?;
        let version = settings.engine_version.or_else(|| engine.map(|engine| engine.version.clone())).or_else(current).ok_or_else(|| undeclared("the engine release version", "engine-version"))?;
        let data = declared.and_then(|declared| declared.preview.as_ref()?.data.as_ref());
        let archives = data.and_then(|data| document?.environments.find(data)?.backup.as_ref()).map(|backup| Secret::from(&backup.store));
        Ok(Self {
            policy,
            runner: settings.runner.or_else(|| declared?.runner.clone()).ok_or_else(|| undeclared("a GitHub Actions runner", "runner"))?,
            schedule: settings.schedule.or_else(|| declared?.drift.clone()),
            engine: EngineRelease { repository, version, run },
            language,
            archives: archives.iter().flat_map(Secret::variables).map(Cow::into_owned).collect(),
        })
    }

    pub(super) fn workflow(&self) -> Workflow {
        let Self { policy: Policy { environment, from, branch, preview }, schedule, .. } = self;
        let from = from.as_ref();
        let (context, literal) = (Expression::context, Expression::literal);
        let is_event = |name| context("github.event_name").equals(&literal(name));
        let is_branch = |property| context(property).equals(&literal(&format!("refs/heads/{branch}")));
        let first = from.unwrap_or(environment);
        let start = self.stage(first, None, (is_event("push") | is_event("workflow_dispatch")) & is_branch("github.ref"));
        let next = from.map(|from| self.stage(environment, Some(from), context(&format!("needs.promote-{from}.outputs.release")).is_set()));
        let queued = is_event("merge_group") & is_branch("github.event.merge_group.base_ref");
        let check = self.job(first, queued, format!("{first}-plan"), &[], "zirbana delivery plan", None);
        let upkeep = if schedule.is_some() || preview.is_some() { "zirbana delivery drift" } else { "zirbana delivery report" };
        let access = iter::chain([("actions", Access::Read), ("deployments", Access::Write)], Self::PLANNING).collect::<Vec<_>>();
        let maintenance = iter::chain(from, [environment]).map(|name| (format!("maintenance-{name}"), self.job(name, is_event("schedule"), format!("{name}-maintenance"), &access, upkeep, None)));
        let branches = vec![escape_pattern(branch.as_ref())];
        let pulls = preview.as_ref().map(|_| Trigger { branches: branches.clone(), types: ["opened", "reopened", "synchronize", "edited", "closed"].map(str::to_owned).into(), .. });
        let triggers = Triggers {
            push: Some(Trigger { branches, .. }),
            pull_request_target: pulls,
            merge_group: Some(Trigger { types: vec!["checks_requested".to_owned()], .. }),
            workflow_dispatch: Some(Dispatch { .. }),
            schedule: vec![Schedule { cron: schedule.as_ref().map_or("*/5 * * * *", AsRef::as_ref).to_owned(), .. }],
            ..
        };
        let previews = preview.as_ref().map(|(template, lifetime)| [(PREVIEW, template.to_string()), (PREVIEW_FOR, lifetime.to_string())]);
        let subjects = [is_event("pull_request_target"), context("github.event.pull_request.number"), is_event("schedule"), literal("all"), context("github.run_id")];
        let queue = [literal(&format!("{}-{{0}}-{{1}}", group(environment))), context("github.event_name"), Expression::call("case", subjects)];
        Workflow {
            name: format!("Deliver {environment}"),
            on: triggers,
            concurrency: Some(Concurrency { group: Expression::call("format", queue).embedded(), queue: Queue::Max }),
            env: iter::chain([(BRANCH, branch.to_string())], previews.into_iter().flatten()).map(|(name, value)| (name.to_owned(), value)).collect(),
            jobs: start.into_iter().chain(next.into_iter().flatten()).chain(maintenance).chain([("check".to_owned(), check)]).chain(self.previews().into_iter().flatten()).collect(),
            ..
        }
    }

    fn stage(&self, environment: &Name, from: Option<&Name>, condition: Expression) -> [(String, Job); 2] {
        let [planning, promoting] = ["plan", "promote"].map(|step| format!("{step}-{environment}"));
        let basis = Expression::context(&format!("needs.{planning}.outputs.basis"));
        let plan = self.job(environment, condition, format!("{environment}-plan"), &Self::PLANNING, "zirbana delivery plan", None);
        let promote = self.job(environment, basis.is_set(), environment.to_string(), &Self::DEPLOYING, "zirbana delivery promote", Some(&basis));
        let tested = from.into_iter().flat_map(|from| [(FROM, from.to_string()), (RELEASE, Expression::context(&format!("needs.promote-{from}.outputs.release")).embedded())]);
        let staged = |planned: Option<String>, job: Job| Job {
            needs: from.map(|from| format!("promote-{from}")).into_iter().chain(planned).collect(),
            concurrency: Some(Concurrency { group: group(environment), .. }),
            env: iter::chain(job.env, tested.clone().map(|(name, value)| (name.to_owned(), value))).collect(),
            ..job
        };
        [(planning.clone(), staged(None, plan)), (promoting, staged(Some(planning), promote))]
    }

    fn previews(&self) -> Option<[(String, Job); 2]> {
        let Policy { environment, preview, .. } = self.policy;
        let (template, _) = preview.as_ref()?;
        let (context, literal) = (Expression::context, Expression::literal);
        let is_action = |name| context("github.event.action").equals(&literal(name));
        let own_pull = context("github.event_name").equals(&literal("pull_request_target"))
            & context("github.event.pull_request.head.repo.id").equals(&context("github.event.repository.id"))
            & (!is_action("edited") | context("github.event.changes.base"));
        let basis = context("needs.preview-plan.outputs.basis");
        let is_planned = context("needs.preview-plan.result").equals(&literal("success")) & basis.is_set();
        let plan = self.job(environment, own_pull.clone() & !is_action("closed"), format!("{template}-plan"), &Self::PLANNING, "zirbana delivery plan", None);
        let condition = !Expression::call("cancelled", []) & own_pull & (is_action("closed") | is_planned);
        let access = iter::chain([("pull-requests", Access::Read)], Self::DEPLOYING).collect::<Vec<_>>();
        let preview = Job { needs: vec!["preview-plan".to_owned()], ..self.job(environment, condition, template.to_string(), &access, "zirbana delivery", Some(&basis)) };
        Some([("preview-plan".to_owned(), plan), ("preview".to_owned(), preview)])
    }

    fn job(&self, environment: &Name, condition: Expression, gate: String, access: &[(&str, Access)], command: &str, basis: Option<&Expression>) -> Job {
        let bundle = self.engine.run.map(|_| ("actions", Access::Read));
        let permissions = [("contents", Access::Read), ("id-token", Access::Write)].into_iter().chain(bundle).chain(access.iter().copied());
        Job {
            condition: Some(condition),
            runs_on: self.runner.as_ref().into(),
            environment: Some(Environment { name: gate, deployment: false, .. }),
            env: [(ENVIRONMENT.to_owned(), environment.to_string())].into(),
            permissions: permissions.map(|(scope, level)| (scope.to_owned(), level)).collect(),
            outputs: ["basis", "release"].map(|name| (name.to_owned(), Expression::context(&format!("steps.delivery.outputs.{name}")))).into(),
            steps: self.steps(command, basis),
            ..
        }
    }

    fn steps(&self, command: &str, basis: Option<&Expression>) -> Vec<Step> {
        let variable = Expression::variable;
        let or_default = |name, value| variable(name) | Expression::literal(value);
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
        let language = match self.language {
            Language::TypeScript => iter::chain(toolchain::node(&or_default("DELIVERY_NODE_VERSION", "27")), [toolchain::bun(&variable("DELIVERY_BUN_VERSION"))]).collect::<Vec<_>>(),
            Language::Python => vec![toolchain::uv(&or_default("DELIVERY_UV_VERSION", "latest"))],
            Language::CSharp => vec![toolchain::dot_net(&or_default("DELIVERY_DOTNET_VERSION", "11.0.x"))],
            Language::Rust => vec![toolchain::rust(env!("RUST_TOOLCHAIN"))],
        };
        language.into_iter().chain([self.installation()]).chain(logins.map(Step::from)).chain([delivery(command, basis, &self.archives)]).collect()
    }

    fn installation(&self) -> Step {
        const UNPACKED: &str = r#"mkdir "$evaluator"
tar -xzf "$packages"/$asset --strip-components=1 -C "$evaluator""#;
        const WHEELS: &str = r#"UV_PYTHON_BIN_DIR="$bundle" uv python install --default 3.15
uv pip install --python "$bundle/python3" --target "$evaluator" --no-index --find-links "$packages" "zirbana==$ENGINE_VERSION""#;
        let (asset, folder, location, install) = match self.language {
            Language::TypeScript => ("zirbana-$ENGINE_VERSION.tgz", "npm", "$evaluator/dist/evaluation.js", UNPACKED),
            Language::Python => ("zirbana-*.whl", "wheels/engine-${ENGINE_ASSET#zirbana-}", "$evaluator", WHEELS),
            Language::CSharp => ("Zirbana.Definition.*.nupkg", "nuget", "$packages", ""),
            Language::Rust => ("zirbana-declarations-*.crate", "cargo", "$evaluator", UNPACKED),
        };
        let release = r#"gh release download "v$ENGINE_VERSION" --repo "$ENGINE_REPOSITORY""#;
        let download = match self.engine.run {
            Some(run) => format!(r#"gh run download {run} --repo "$ENGINE_REPOSITORY" --name "install-$ENGINE_VERSION" --dir "$bundle""#),
            None => format!(
                r#"{release} --dir "$bundle/engines" --pattern "$ENGINE_ASSET" --pattern 'zirbana-linux-*' --pattern SHA256SUMS
{release} --dir "$packages" --pattern "$asset""#
            ),
        };
        let script = format!(
            r#"bundle=$(mktemp -d "$RUNNER_TEMP/delivery.XXXXXX")
packages="$bundle/{folder}"
asset="{asset}"
evaluator="$bundle/evaluator"
{download}
unset GH_TOKEN
install -m 0755 "$bundle/engines/$ENGINE_ASSET" "$bundle/zirbana"
{install}
printf '%s\n' "$bundle" >>"$GITHUB_PATH"
printf '%s=%s\n' ZIRBANA_ENGINE_ASSETS "$bundle/engines" {} "{location}" >>"$GITHUB_ENV""#,
            self.language.sdk_variable()
        );
        let repository = self.engine.repository.to_string();
        let env = [
            ("GH_TOKEN", "${{ secrets.DELIVERY_ENGINE_TOKEN || github.token }}"),
            ("ENGINE_REPOSITORY", repository.as_str()),
            ("ENGINE_VERSION", self.engine.version.as_ref()),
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

fn group(environment: &Name) -> String { format!("delivery-{environment}") }

fn delivery(command: &str, basis: Option<&Expression>, archives: &[String]) -> Step {
    const IMPORT: &str = r#"for name in "${!DELIVERY_CREDENTIAL_@}"; do
  [[ -z ${!name} ]] || export "${name#DELIVERY_CREDENTIAL_}=${!name}"
  unset "$name"
done
[[ -z $GOOGLE_GHA_CREDS_PATH ]] || export GOOGLE_EXTERNAL_ACCOUNT_JSON="$(<"$GOOGLE_GHA_CREDS_PATH")""#;
    let logins = [
        (ROOT_KEY, Expression::secret(ROOT_KEY)),
        ("PGPASSWORD", Expression::secret("PGPASSWORD")),
        ("AZURE_GITHUB_TENANT_ID", Expression::variable("AZURE_TENANT_ID")),
        ("AZURE_GITHUB_CLIENT_ID", Expression::variable("AZURE_CLIENT_ID")),
        ("AZURE_OIDC_AUDIENCE", Expression::variable("AZURE_OIDC_AUDIENCE")),
        ("AZURE_AUTHORITY_HOST", Expression::variable("AZURE_AUTHORITY_HOST")),
    ];
    let archives = archives.iter().map(|name| (name.as_str(), Expression::secret(name)));
    let credentials = iter::chain(archives, logins).map(|(name, value)| (format!("DELIVERY_CREDENTIAL_{name}"), value.embedded()));
    let settings = iter::chain([(TOKEN, Expression::context("github.token"))], basis.map(|basis| (PLAN_BASIS, basis.clone()))).map(|(name, value)| (name.to_owned(), value.embedded()));
    Step { id: Some("delivery".to_owned()), env: settings.chain(credentials).collect(), ..Step::run(format!("{IMPORT}\n{command}")) }
}
