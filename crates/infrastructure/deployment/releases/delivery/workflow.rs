use core::{iter, num::NonZero};
use std::collections::BTreeMap;

use itertools::Itertools;
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana_code_hosts::github::actions::login::Login;
use zirbana_code_hosts::github::actions::workflow::{Access, Concurrency, Dispatch, Environment, Expression, Filter, Job, Queue, Schedule, Step, Triggers, Workflow, escape_pattern};

use super::{BRANCH, ENVIRONMENT, FROM, PLAN_BASIS, PREVIEW, PREVIEW_FOR, RELEASE, TOKEN};
use crate::accounts::credentials::ROOT_KEY;
use crate::definition::Language;

// --- [VALUES] --------------------------------------------------------------------------

const PLANNING: [(&str, Access); 2] = [("pull-requests", Access::Write), ("statuses", Access::Write)];

const DEPLOYING: [(&str, Access); 2] = [("deployments", Access::Write), ("statuses", Access::Write)];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Pipeline<'settings> {
    pub archives: Vec<String>,
    pub runner: &'settings str,
    pub environment: &'settings Name,
    pub from: Option<&'settings Name>,
    pub branch: &'settings str,
    pub preview: Option<&'settings (Name, Duration)>,
    pub schedule: Option<&'settings str>,
    pub engine_repository: &'settings str,
    pub engine_version: &'settings str,
    pub engine_run: Option<NonZero<u64>>,
    pub language: Language,
}

impl Pipeline<'_> {
    pub(super) fn workflow(&self) -> Workflow {
        let Self { environment, from, branch, preview, schedule, .. } = self;
        let (context, literal) = (Expression::context, Expression::literal);
        let is_event = |name| context("github.event_name").equals(&literal(name));
        let is_branch = |property| context(property).equals(&literal(&format!("refs/heads/{branch}")));
        let first = from.unwrap_or(environment);
        let start = self.stage(first, None, (is_event("push") | is_event("workflow_dispatch")) & is_branch("github.ref"));
        let next = from.map(|from| self.stage(environment, Some(from), context(&format!("needs.promote-{from}.outputs.release")).is_set()));
        let queued = is_event("merge_group") & is_branch("github.event.merge_group.base_ref");
        let check = Job { env: [(ENVIRONMENT.to_owned(), first.to_string())].into(), ..self.job(queued, format!("{first}-plan"), &[], "zirbana delivery plan", None) };
        let upkeep = match (schedule, preview) {
            (None, None) => "zirbana delivery report",
            (Some(_), _) | (None, Some(_)) => "zirbana delivery drift",
        };
        let access = iter::chain([("actions", Access::Read), ("deployments", Access::Write)], PLANNING).collect::<Vec<_>>();
        let maintenance = iter::chain(*from, [*environment]).map(|name| {
            let upkeep = self.job(is_event("schedule"), format!("{name}-maintenance"), &access, upkeep, None);
            (format!("maintenance-{name}"), Job { env: [(ENVIRONMENT.to_owned(), name.to_string())].into(), ..upkeep })
        });
        let branches = vec![escape_pattern(branch)];
        let pulls = preview.map(|_| Filter { branches: branches.clone(), types: ["opened", "reopened", "synchronize", "edited", "closed"].map(str::to_owned).into(), .. });
        let triggers = Triggers {
            push: Some(Filter { branches, .. }),
            pull_request_target: pulls,
            merge_group: Some(Filter { types: vec!["checks_requested".to_owned()], .. }),
            workflow_dispatch: Some(Dispatch { .. }),
            schedule: vec![Schedule { cron: schedule.unwrap_or("*/5 * * * *").to_owned(), .. }],
            ..
        };
        let settings = [(ENVIRONMENT, environment.to_string()), (BRANCH, (*branch).to_owned())];
        let policy = preview.map(|(template, lifetime)| [(PREVIEW, template.to_string()), (PREVIEW_FOR, lifetime.to_string())]);
        let queue = |part: &str, property| Expression::call("format", [literal(&format!("{}-{part}-{{0}}", group(environment))), context(property)]);
        let queues = [
            is_event("pull_request_target"),
            queue("pr", "github.event.pull_request.number"),
            is_event("schedule"),
            literal(&format!("{}-maintenance", group(environment))),
            queue("run", "github.run_id"),
        ];
        Workflow {
            name: format!("Deliver {environment}"),
            on: triggers,
            concurrency: Some(Concurrency { group: Expression::call("case", queues).embedded(), queue: Queue::Max }),
            env: iter::chain(settings, policy.into_iter().flatten()).map(|(name, value)| (name.to_owned(), value)).collect(),
            jobs: start.into_iter().chain(next.into_iter().flatten()).chain(maintenance).chain([("check".to_owned(), check)]).chain(self.previews().into_iter().flatten()).collect(),
            ..
        }
    }

    fn stage(&self, environment: &Name, from: Option<&Name>, condition: Expression) -> [(String, Job); 2] {
        let [planning, promoting] = ["plan", "promote"].map(|step| format!("{step}-{environment}"));
        let before = from.map(|from| format!("promote-{from}"));
        let basis = Expression::context(&format!("needs.{planning}.outputs.basis"));
        let output = |name: &str| [(name.to_owned(), Expression::context(&format!("steps.delivery.outputs.{name}")))].into();
        let tested = from.zip(before.as_ref()).map(|(from, job)| [(FROM, from.to_string()), (RELEASE, Expression::context(&format!("needs.{job}.outputs.release")).embedded())]);
        let env = iter::chain([(ENVIRONMENT, environment.to_string())], tested.into_iter().flatten()).map(|(name, value)| (name.to_owned(), value)).collect::<BTreeMap<_, _>>();
        let concurrency = Some(Concurrency { group: group(environment), .. });
        let plan = Job {
            needs: before.iter().cloned().collect(),
            concurrency: concurrency.clone(),
            env: env.clone(),
            outputs: output("basis"),
            ..self.job(condition, format!("{environment}-plan"), &PLANNING, "zirbana delivery plan", None)
        };
        let promote = Job {
            needs: iter::chain(before, [planning.clone()]).collect(),
            concurrency,
            env,
            outputs: output("release"),
            ..self.job(basis.is_set(), environment.to_string(), &DEPLOYING, "zirbana delivery promote", Some(&basis))
        };
        [(planning, plan), (promoting, promote)]
    }

    fn previews(&self) -> Option<[(String, Job); 2]> {
        let (template, _) = self.preview?;
        let (context, literal) = (Expression::context, Expression::literal);
        let is_action = |name| context("github.event.action").equals(&literal(name));
        let own_pull = context("github.event_name").equals(&literal("pull_request_target"))
            & context("github.event.pull_request.head.repo.id").equals(&context("github.event.repository.id"))
            & (!is_action("edited") | context("github.event.changes.base"));
        let basis = context("needs.preview-plan.outputs.basis");
        let is_planned = context("needs.preview-plan.result").equals(&literal("success")) & basis.is_set();
        let plan = Job {
            outputs: [("basis".to_owned(), context("steps.delivery.outputs.basis"))].into(),
            ..self.job(own_pull.clone() & !is_action("closed"), format!("{template}-plan"), &PLANNING, "zirbana delivery plan", None)
        };
        let condition = !Expression::call("cancelled", []) & own_pull & (is_action("closed") | is_planned);
        let access = iter::chain([("pull-requests", Access::Read)], DEPLOYING).collect::<Vec<_>>();
        let preview = Job { needs: vec!["preview-plan".to_owned()], ..self.job(condition, template.to_string(), &access, "zirbana delivery", Some(&basis)) };
        Some([("preview-plan".to_owned(), plan), ("preview".to_owned(), preview)])
    }

    fn job(&self, condition: Expression, environment: String, access: &[(&str, Access)], command: &str, basis: Option<&Expression>) -> Job {
        let bundle = self.engine_run.map(|_| ("actions", Access::Read));
        let permissions = [("contents", Access::Read), ("id-token", Access::Write)].into_iter().chain(bundle).chain(access.iter().copied());
        Job {
            condition: Some(condition),
            runs_on: self.runner.into(),
            environment: Some(Environment { name: environment, deployment: false, .. }),
            permissions: permissions.map(|(scope, level)| (scope.to_owned(), level)).collect(),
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
        let Evaluator { runtime, sdk } = Evaluator::from(self.language);
        runtime.into_iter().chain([self.installation(&sdk)]).chain(logins.map(Step::from)).chain([delivery(command, basis, &self.archives)]).collect()
    }

    fn installation(&self, Sdk { asset, folder, install, location }: &Sdk) -> Step {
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
printf '%s=%s\n' ZIRBANA_ENGINE_ASSETS "$bundle/engines" {} "{location}" >>"$GITHUB_ENV""#,
            self.language.sdk_variable()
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

struct Evaluator {
    runtime: Vec<Step>,
    sdk: Sdk,
}

struct Sdk {
    asset: &'static str,
    folder: &'static str,
    install: &'static str = "",
    location: &'static str = "$evaluator",
}

impl From<Language> for Evaluator {
    fn from(language: Language) -> Self {
        const RUSTUP: &str = concat!(
            r#"export PATH="$HOME/.cargo/bin:$PATH"
type -P rustup >/dev/null || curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
rustup toolchain install "#,
            env!("RUST_TOOLCHAIN"),
            r#" --profile minimal
printf '%s\n' "$HOME/.cargo/bin" >>"$GITHUB_PATH""#
        );
        let version = |variable, default| (Expression::variable(variable) | Expression::literal(default)).embedded();
        let named = |name: &str, script: &str| Step { name: Some(name.to_owned()), ..Step::run(script.to_owned()) };
        match language {
            Language::TypeScript => Self {
                runtime: vec![
                    Step::uses("actions/setup-node@8fccf151e3ba8038c300f83b40c8fd1e94f9c5ce", [
                        ("node-version", version("DELIVERY_NODE_VERSION", "27")),
                        ("package-manager-cache", "false".to_owned()),
                    ]),
                    named("Install Corepack", "npm install --global corepack\ncorepack enable"),
                    Step::uses("oven-sh/setup-bun@0c5077e51419868618aeaa5fe8019c62421857d6", []),
                ],
                sdk: Sdk {
                    asset: "zirbana-$ENGINE_VERSION.tgz",
                    folder: "npm",
                    install: r#"mkdir "$evaluator"
tar -xzf "$packages/zirbana-$ENGINE_VERSION.tgz" --strip-components=1 -C "$evaluator""#,
                    location: "$evaluator/dist/evaluation.js",
                },
            },
            Language::Python => Self {
                runtime: vec![Step::uses("astral-sh/setup-uv@36300bab3f61b84e19f32b6bd26b7897f3c7e951", [("version", version("DELIVERY_UV_VERSION", "latest")), ("enable-cache", "false".to_owned())])],
                sdk: Sdk {
                    asset: "zirbana-*.whl",
                    folder: "wheels/engine-${ENGINE_ASSET#zirbana-}",
                    install: r#"UV_PYTHON_BIN_DIR="$bundle" uv python install --default 3.15
uv pip install --python "$bundle/python3" --target "$evaluator" --no-index --find-links "$packages" "zirbana==$ENGINE_VERSION""#,
                    ..
                },
            },
            Language::CSharp => Self {
                runtime: vec![Step::uses("actions/setup-dotnet@0f4a354dd5547a28c70b7853dbd95d5b67886e73", [("dotnet-version", version("DELIVERY_DOTNET_VERSION", "11.0.x"))])],
                sdk: Sdk { asset: "Zirbana.Definition.*.nupkg", folder: "nuget", location: "$packages", .. },
            },
            Language::Rust => Self {
                runtime: vec![named("Install Rust", RUSTUP)],
                sdk: Sdk {
                    asset: "zirbana-declarations-*.crate",
                    folder: "cargo",
                    install: r#"mkdir "$evaluator"
tar -xzf "$packages"/zirbana-declarations-*.crate --strip-components=1 -C "$evaluator""#,
                    ..
                },
            },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn group(environment: &Name) -> String { format!("delivery-{environment}") }

fn delivery(command: &str, basis: Option<&Expression>, archives: &[String]) -> Step {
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
    let settings = iter::chain([(TOKEN, Expression::context("github.token"))], basis.map(|basis| (PLAN_BASIS, basis.clone()))).map(|(name, value)| (name.to_owned(), value.embedded()));
    let env = settings.chain(credentials.iter().map(|(name, value)| (format!("DELIVERY_{name}"), value.embedded()))).collect();
    Step { id: Some("delivery".to_owned()), env, ..Step::run(script) }
}
