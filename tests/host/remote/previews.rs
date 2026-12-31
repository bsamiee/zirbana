use core::assert_matches;
use core::error::Error;
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use async_trait::async_trait;
use bollard::models::ContainerSummaryStateEnum::RUNNING;
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount, MountType};
use bollard::query_parameters::{CreateContainerOptions, ListContainersOptions, ListImagesOptions, ListNetworksOptions, ListVolumesOptions};
use futures::future::{OptionFuture, join, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use http::header::HOST;
use http::{Method, StatusCode, Uri};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::process::Command;
use tokio::time::timeout;
use url::Url;
use zirbana::decoding::read;
use zirbana::reference::{Address, Segment};
use zirbana::route::Ingress;
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Loss, Outcome, Reply, Request, Shelf, online};
use zirbana_code_hosts::github::{CommitState, DeploymentState};
use zirbana_code_hosts_tests::{CodeHosts, State, TOKEN, committed, git, pull};
use zirbana_deployment::host::ownership::{Component, NAMESPACE, labelled};
use zirbana_deployment::plan::drift;
use zirbana_deployment::requests::previews::Removed;
use zirbana_deployment::retirement::report::{self, Settlement, Target};
use zirbana_docker::Label;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker_tests::{Outage, Service};
use zirbana_faults::{Failpoint, Fault, Pause};
use zirbana_object_storage::REGION;

use crate::support::checkout::with;
use crate::support::deployment::{Deployment, REGISTRIES, authorities};
use crate::support::machines::{Machine, starts_a_container};
use crate::support::names::{Names, is_proxied, text};
use crate::support::stores::{Archives, archive_store_on};
use crate::support::{BUSYBOX, WITHIN, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const REPOSITORY: u64 = 1_296_269;

const PULL: &str = "pull_request_target";

const PAGE: &str = "public/index.html";

const ZONE: &str = "shop.test";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Suppliers {
    hosts: CodeHosts,
    names: Option<Names>,
    selected: Arc<Mutex<fn(&Request<Bytes>) -> bool>>,
}

#[async_trait]
impl Cloud for Suppliers {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let is_zone = request.headers().get(HOST).is_some_and(|host| host == "api.cloudflare.com");
        match self.names.as_ref().filter(|_| is_zone) {
            Some(names) => names.answer(request).await,
            None => self.hosts.answer(request).await,
        }
    }

    async fn reset(&self) -> Outcome { OptionFuture::from(self.names.as_ref().map(Cloud::reset)).await.transpose().map(drop) }

    fn is_near(&self) -> bool { false }

    fn writes(&self, request: &Request<Bytes>) -> bool { (*self.selected.lock())(request) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Served(BTreeMap<String, BTreeMap<String, (Address, Option<String>)>>);

impl Served {
    fn pages(&self) -> BTreeMap<&str, Vec<&str>> {
        let named = self.0.iter().map(|(environment, copies)| {
            let name = environment.rsplit_once('-').map_or(environment.as_str(), |(name, _)| name);
            (name, copies.values().sorted().filter_map(|(_, page)| page.as_deref()).collect())
        });
        named.collect()
    }

    fn of(&self, environment: &str) -> impl Iterator<Item = (&String, &(Address, Option<String>))> {
        self.0.iter().filter(move |(name, _)| name.starts_with(environment)).flat_map(|(_, copies)| copies)
    }

    fn server(&self, environment: &str) -> Outcome<&String> {
        let server = self.of(environment).find(|(_, (address, _))| matches!(address.segments(), [Segment::Instance(_)]));
        Ok(server.map(|(id, _)| id).ok_or_else(|| format!("no database server in {environment}: {self:?}"))?)
    }

    fn beside(&self, environment: &str) -> Self { Self(self.0.iter().filter(|(name, _)| !name.starts_with(environment)).map(|(name, copies)| (name.clone(), copies.clone())).collect()) }
}

struct Shop<'run> {
    deployment: Deployment,
    hosts: CodeHosts,
    names: Option<Names>,
    internet: &'run Internet,
    trusted: PathBuf,
    selected: Arc<Mutex<fn(&Request<Bytes>) -> bool>>,
    opened: Timestamp,
}

impl Shop<'_> {
    const fn web(&self) -> &Machine {
        let [web] = &self.deployment.machines;
        web
    }

    // --- [REPOSITORY]

    fn environment(&self, name: &str, machine: &str, fields: &Value) -> Value {
        let declared = with(self.web().declaration(), &json!({ "id": format!("machine:{machine}") }));
        let place = json!([{ "workload": "app:web/process:serve", "on": format!("machine:{machine}"), "replicas": 2 }]);
        with(json!({ "id": format!("environment:{name}"), "machines": [declared], "place": place }), fields)
    }

    fn merge(&self, document: &Value, files: &[(&str, &str)]) -> Outcome<String> {
        let document = with(json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.deployment.backend }), document);
        let module = format!("export default {document};\n");
        committed(&self.hosts.repository("acme/shop"), &[files, &[("backend.ts", module.as_str())]].concat(), &[])
    }

    fn push(&self, branch: &str, files: &[(&str, &str)]) -> Outcome<String> { self.commit(branch, &[files, &[("backend.ts", "throw new Error(\"a pull request states no definition\");\n")]].concat()) }

    fn commit(&self, branch: &str, files: &[(&str, &str)]) -> Outcome<String> {
        let repository = self.hosts.repository("acme/shop");
        git(&repository, &["checkout", "--quiet", "-B", branch, "main"])?;
        let head = committed(&repository, files, &[])?;
        git(&repository, &["checkout", "--quiet", "main"])?;
        Ok(head)
    }

    fn clone_for_the_author(&self) -> Outcome { git(self.deployment.root.path(), &["clone", "--quiet", &self.hosts.repository("acme/shop").display().to_string(), "."]).map(drop) }

    fn answers<const COUNT: usize>(&self, number: u64, answers: [(&str, Value); COUNT]) {
        let opened = json!({ "number": number, "created_at": self.opened });
        let answers = answers.map(|(head, fields)| with(with(pull(head, Some(REPOSITORY)), &opened), &fields));
        self.hosts.state().pulls.insert(number, answers.into());
    }

    // --- [COMMANDS]

    fn online(&self, mut command: Command) -> Outcome<Command> {
        command.env("https_proxy", &self.internet.address).env("SSL_CERT_FILE", &self.trusted).env("GIT_SSL_CAINFO", &self.trusted).envs([("CLOUDFLARE_API_TOKEN", "token"), ("GITHUB_TOKEN", TOKEN)]);
        match &self.names {
            Some(names) => names.entered(&command),
            None => Ok(command),
        }
    }

    fn delivery(&self, event: &str, number: Option<u64>) -> Outcome<Command> {
        let pull = number.and_then(|number| self.hosts.state().pulls.get(&number)?.front().cloned());
        let [payload, summary] = ["event", "summary"].map(|file| self.deployment.path(&format!("{file}-{}", number.unwrap_or_default())));
        fs_err::write(&payload, json!({ "number": number, "pull_request": pull, "commits": [], "merge_group": { "base_ref": "refs/heads/main" } }).to_string())?;
        let mut command = self.deployment.elsewhere(&["delivery", "--json"]);
        command
            .envs([("GITHUB_ACTIONS", "true"), ("GITHUB_SERVER_URL", "https://github.com"), ("GITHUB_REPOSITORY", "acme/shop"), ("GITHUB_RUN_ID", "173"), ("GITHUB_RUN_ATTEMPT", "1")])
            .envs([("GITHUB_EVENT_NAME", event), ("GITHUB_REF", "refs/heads/main")])
            .env("GITHUB_REPOSITORY_ID", REPOSITORY.to_string())
            .env("GITHUB_SHA", git(&self.hosts.repository("acme/shop"), &["rev-parse", "main"])?)
            .env("GITHUB_EVENT_PATH", payload)
            .env("GITHUB_STEP_SUMMARY", summary)
            .envs([("ZIRBANA_DELIVERY_ENVIRONMENT", "production"), ("ZIRBANA_DELIVERY_PREVIEW", "staging"), ("ZIRBANA_DELIVERY_PREVIEW_FOR", "7d")])
            .env("TMPDIR", self.deployment.runner.path());
        self.online(command)
    }

    async fn delivered(&self, event: &str, number: Option<u64>) -> Outcome { succeeded(completed(&mut self.delivery(event, number)?).await?).map(drop) }

    fn summary(&self, run: &str, attempt: &str) -> PathBuf { self.deployment.path(&format!("summary-{run}-{attempt}")) }

    fn job(&self, number: Option<u64>, run: &str, attempt: &str) -> Outcome<Command> {
        let mut command = self.delivery(number.map_or("push", |_| PULL), number)?;
        command.envs([("GITHUB_RUN_ID", run), ("GITHUB_RUN_ATTEMPT", attempt)]).env("GITHUB_STEP_SUMMARY", self.summary(run, attempt));
        command.env("GITHUB_OUTPUT", self.deployment.path(&format!("outputs-{run}-{attempt}")));
        Ok(command)
    }

    async fn planned(&self, number: Option<u64>, run: &str, attempt: &str) -> Outcome<Command> { self.staged(number, run, attempt, &[]).await }

    async fn staged(&self, number: Option<u64>, run: &str, attempt: &str, stage: &[(&str, &str)]) -> Outcome<Command> {
        succeeded(completed(self.job(number, run, attempt)?.envs(stage.iter().copied()).arg("plan")).await?)?;
        let mut deploy = self.job(number, run, attempt)?;
        deploy.envs(stage.iter().copied()).env("ZIRBANA_DELIVERY_PLAN_BASIS", self.output(run, attempt, "basis")?);
        Ok(deploy)
    }

    fn output(&self, run: &str, attempt: &str, name: &str) -> Outcome<String> {
        let outputs = fs_err::read_to_string(self.deployment.path(&format!("outputs-{run}-{attempt}")))?;
        let latest = outputs.rsplit_once(&format!("{name}<<EOF\n")).and_then(|(_, rest)| rest.split_once("\nEOF\n"));
        Ok(latest.map(|(value, _)| value.to_owned()).ok_or_else(|| format!("the job did not write its {name}: {outputs}"))?)
    }

    async fn reported(&self) -> Outcome {
        let mut report = self.delivery("schedule", None)?;
        succeeded(completed(report.arg("report").env_remove("ZIRBANA_MACHINE_WEB_KEY").env_remove("ZIRBANA_MACHINE_EDGE_KEY")).await?).map(drop)
    }

    // --- [INTERRUPTIONS]

    async fn delivers_while(&self, deploy: &mut Command, meanwhile: impl AsyncFnOnce() -> Outcome) -> Outcome {
        let pause = Pause::after(0);
        let _interception = self.web().intercept(&pause.point, starts_a_container)?;
        let mut deploying = deploy.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let paused = timeout(WITHIN, pause.during(deploying.wait())).await??;
        meanwhile().await?;
        paused.resume();
        succeeded(timeout(WITHIN, deploying.wait_with_output()).await??).map(drop)
    }

    async fn dies_after(&self, command: &mut Command, accepted: fn(&Request<Bytes>) -> bool) -> Outcome {
        *self.selected.lock() = accepted;
        let point = Fault::CrashAfter.at(0);
        self.internet.losing_writes(&point, Loss::Closed, killed_at(&point, command)).await
    }

    async fn dies_before(&self, command: &mut Command, change: fn(&Method, &Uri) -> bool) -> Outcome {
        let point = Fault::CrashBefore.at(0);
        let _interception = self.web().intercept(&point, change)?;
        killed_at(&point, command).await
    }

    // --- [OBSERVATIONS]

    async fn served(&self) -> Outcome<Served> {
        let (docker, prefix) = (&self.web().docker, format!("{}.", self.deployment.backend));
        let listed = docker.api().list_containers(Some(ListContainersOptions { all: true, ..ListContainersOptions::default() })).await?;
        let copies = listed.into_iter().filter_map(|container| {
            let labels = container.labels.as_ref();
            let environment = labelled(labels, Label::Project)?.strip_prefix(&prefix)?.to_owned();
            Some((environment, Address::from(&Component::read(labels)?), container.id?, container.state))
        });
        let reading = stream::iter(copies).then(async |(environment, address, id, state)| {
            let page = match state {
                Some(RUNNING) => docker.read_file(&id, "/public/index.html", Limits { .. }).await?,
                _ => None,
            };
            Ok::<_, Box<dyn Error>>((environment, (id, (address, page.map(String::from_utf8).transpose()?))))
        });
        let served = reading.try_collect::<Vec<_>>().await?.into_iter().into_grouping_map().collect::<BTreeMap<_, _>>();
        Ok(Served(served.into_iter().collect()))
    }

    async fn images(&self, number: u64) -> Outcome<Vec<String>> {
        let reference = format!("{NAMESPACE}/{}.preview.pr-{number}-*/*", self.deployment.backend);
        let chosen = ListImagesOptions { filters: Some([("reference".to_owned(), vec![reference])].into()), ..ListImagesOptions::default() };
        Ok(self.web().docker.api().list_images(Some(chosen)).await?.into_iter().map(|image| image.id).collect())
    }

    fn deployed(&self) -> Outcome<Vec<Vec<DeploymentState>>> {
        let hosts = self.hosts.state();
        Ok(hosts.deployment_statuses.values().map(|history| states::<DeploymentState>(history)).collect::<Result<Vec<_>, _>>()?)
    }

    async fn volumes(&self) -> Outcome<BTreeSet<String>> {
        let listed = self.web().docker.api().list_volumes(None::<ListVolumesOptions>).await?.volumes;
        Ok(listed.into_iter().flatten().map(|volume| volume.name).collect())
    }
}

#[derive(Deserialize)]
struct Status<T> {
    state: T,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
enum Told {
    Drift(drift::Report),
    PartialPlan { drift: drift::Report },
    Removed { outcomes: Vec<report::Outcome> },
}

impl Told {
    fn read(Output { stdout, stderr, .. }: &Output) -> Outcome<Self> { read(stdout).map_err(|error| format!("{error}: {}{}", String::from_utf8_lossy(stdout), String::from_utf8_lossy(stderr)).into()) }

    fn unread(&self) -> BTreeSet<&Address> {
        match self {
            Self::Drift(drift) | Self::PartialPlan { drift } => drift.unread.iter().filter_map(|unread| unread.address.as_ref()).collect(),
            Self::Removed { .. } => BTreeSet::new(),
        }
    }

    fn settlement(&self, volume: &str) -> Option<&Settlement> {
        let Self::Removed { outcomes } = self else { return None };
        outcomes.iter().find_map(|outcome| matches!(&outcome.target, Target::Volume { name, .. } if name == volume).then_some(&outcome.settlement))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn completed(command: &mut Command) -> Outcome<Output> { Ok(timeout(WITHIN, command.output()).await??) }

async fn killed_at(point: &Failpoint, command: &mut Command) -> Outcome {
    let mut runner = command.stdout(Stdio::inherit()).stderr(Stdio::inherit()).spawn()?;
    match timeout(WITHIN, point.run(runner.wait())).await? {
        None => Ok(runner.kill().await?),
        Some(ended) => Err(format!("the delivery ended before {point}: {}", ended?).into()),
    }
}

fn is_post(request: &Request<Bytes>, path: &str) -> bool { *request.method() == Method::POST && request.uri().path().ends_with(path) }

fn states<T: DeserializeOwned>(history: &[Value]) -> serde_json::Result<Vec<T>> { history.iter().rev().map(|status| Status::<T>::deserialize(status).map(|status| status.state)).collect() }

// --- [FIXTURES] ------------------------------------------------------------------------

fn site(name: &str, folder: &str) -> Value { json!({ "id": format!("app:{name}"), "source": { "files": { "folder": folder } }, "processes": { "serve": {} } }) }

fn delivering(purpose: &str, names: Option<Names>, run: impl AsyncFnOnce(Shop<'_>) -> Outcome) -> Outcome {
    let (folder, known) = (TempDir::new()?, fs_err::read(authorities())?);
    let hosts = CodeHosts::new(folder.path(), State { repositories: vec![("acme/shop", REPOSITORY)], is_private: true, ..State::default() });
    let selected: Arc<Mutex<fn(&Request<Bytes>) -> bool>> = Arc::new(Mutex::new(|_| false));
    online(Suppliers { hosts: hosts.clone(), names: names.clone(), selected: Arc::clone(&selected) }, async |internet| {
        let deployment = Deployment::start(purpose).await?;
        OptionFuture::from(names.as_ref().map(|names| names.start(&deployment.network))).await.transpose()?;
        let trusted = deployment.path("authorities.pem");
        fs_err::write(&trusted, [known, fs_err::read(authorities())?].join(&b'\n'))?;
        run(Shop { deployment, hosts, names, internet, trusted, selected, opened: Timestamp::now() }).await
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_preview_follows_its_pull_request_beside_production_until_it_is_merged() -> Outcome {
    delivering("previews", None, async |shop| {
        let apps = json!([site("web", "public")]);
        let [production, staging] = [("production", "web"), ("staging", "edge")].map(|(name, machine)| shop.environment(name, machine, &json!({})));
        shop.merge(&json!({ "apps": apps, "environments": [production, staging] }), &[(PAGE, "main")])?;
        let (seven, eight) = (shop.push("seven", &[(PAGE, "seven")])?, shop.push("eight", &[(PAGE, "eight")])?);
        let fork = json!({ "head": { "ref": "theirs", "sha": seven, "repo": { "id": REPOSITORY + 1 } } });
        [(1, &seven, fork), (7, &seven, json!({})), (8, &eight, json!({}))].into_iter().for_each(|(number, head, fields)| shop.answers(number, [(head, fields)]));
        let (released, previewed) = join(shop.delivered("push", None), join_all([1, 7, 8].map(|number| shop.delivered(PULL, Some(number))))).await;
        iter::chain([released], previewed).collect::<Outcome>()?;
        let first = shop.served().await?;
        let pages = [("preview.pr-7", vec!["seven"; 2]), ("preview.pr-8", vec!["eight"; 2]), ("production", vec!["main"; 2])];
        assert_eq!((first.pages(), shop.images(1).await?), (pages.into(), Vec::new()), "what serves, and what the machine built for a fork");

        let (draft, second) = (shop.push("draft", &[(PAGE, "draft")])?, shop.push("seven", &[(PAGE, "seven again")])?);
        shop.answers(7, [(&draft, json!({})), (&draft, json!({})), (&second, json!({}))]);
        let overtaken = completed(&mut shop.delivery(PULL, Some(7))?).await?;
        assert_eq!((ExitCode::try_from(overtaken.status), shop.served().await?), (Ok(ExitCode::TempFail), first.clone()), "a push during the delivery: {overtaken:?}");
        shop.delivered(PULL, Some(7)).await?;
        let updated = shop.served().await?;
        assert_eq!((updated.pages().get("preview.pr-7"), updated.beside("preview.pr-7-")), (Some(&vec!["seven again"; 2]), first.beside("preview.pr-7-")));

        let (docker, own) = (&shop.web().docker, format!("{}:kept", shop.deployment.backend));
        docker.tag_image(shop.images(7).await?.first().ok_or("the preview has no image")?, &own).await?;
        let merged = shop.merge(&json!({ "apps": apps, "environments": [production] }), &[(PAGE, "seven again")])?;
        shop.answers(7, [(&second, json!({ "state": "closed", "closed_at": shop.opened, "merged_at": shop.opened, "merge_commit_sha": merged }))]);
        join_all([shop.delivered(PULL, Some(7)), shop.delivered("push", None)]).await.into_iter().collect::<Outcome>()?;
        let pages = [("preview.pr-8", vec!["eight"; 2]), ("production", vec!["seven again"; 2])];
        assert_eq!(shop.served().await?.pages(), pages.into(), "a merge that also takes the template of the previews out of the definition");
        let left = (shop.images(7).await?, shop.images(8).await?.len(), docker.image(&own, None).await?.is_some());
        assert_eq!(left, (Vec::new(), 1, true), "images of the closed preview, of the open one and under a name somebody gave");
        Ok(())
    })
}

#[test]
fn the_schedule_retires_a_preview_whose_close_was_missed_and_none_that_was_opened_again() -> Outcome {
    delivering("previews-schedule", None, async |shop| {
        let environments = [("production", "web"), ("staging", "edge")].map(|(name, machine)| shop.environment(name, machine, &json!({})));
        shop.merge(&json!({ "apps": [site("web", "public")], "environments": environments }), &[(PAGE, "main")])?;
        let (eight, closed) = (shop.push("eight", &[(PAGE, "eight")])?, json!({ "state": "closed", "closed_at": shop.opened }));
        let answers = |fields: &Value| shop.answers(8, [(&eight, fields.clone())]);
        answers(&json!({}));
        shop.delivered(PULL, Some(8)).await?;
        let opened = shop.served().await?;
        assert_eq!(opened.pages(), [("preview.pr-8", vec!["eight"; 2])].into());

        answers(&closed);
        *shop.selected.lock() = |request| *request.method() == Method::GET && request.uri().path().ends_with("/pulls/8");
        let pause = Pause::after(0);
        let point = Arc::clone(&pause.point);
        let overlapping = async {
            let mut schedule = shop.delivery("schedule", None)?.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
            let paused = timeout(WITHIN, pause.during(schedule.wait())).await??;
            shop.delivered(PULL, Some(8)).await?;
            assert_eq!(shop.served().await?, Served::default(), "the close takes the preview");
            answers(&json!({}));
            shop.delivered(PULL, Some(8)).await?;
            let reopened = shop.served().await?;
            paused.resume();
            Ok::<_, Box<dyn Error>>((timeout(WITHIN, schedule.wait_with_output()).await??, reopened))
        };
        let (late, reopened) = shop.internet.losing_writes(&point, Loss::Closed, Box::pin(overlapping)).await?;
        assert_eq!(reopened.pages(), opened.pages());
        assert_eq!((ExitCode::try_from(late.status), shop.served().await?), (Ok(ExitCode::TempFail), reopened), "a schedule that read the pull request before it was opened again: {late:?}");

        answers(&closed);
        shop.delivered("schedule", None).await?;
        assert_eq!(shop.served().await?, Served::default(), "the close was never delivered");
        Ok(())
    })
}

#[test]
fn a_preview_job_that_dies_is_reported_once_it_ended_and_deployed_by_the_next_attempt_of_its_run() -> Outcome {
    delivering("previews-died", None, async |shop| {
        let environments = [("production", "web"), ("staging", "edge")].map(|(name, machine)| shop.environment(name, machine, &json!({})));
        let document = json!({ "apps": [site("web", "public")], "environments": environments });
        shop.merge(&document, &[(PAGE, "main")])?;
        let seven = shop.push("seven", &[(PAGE, "seven")])?;
        shop.answers(7, [(&seven, json!({}))]);
        let shown = || -> Outcome<_> {
            let commit = states::<CommitState>(shop.hosts.state().commit_statuses.get(&seven).ok_or("the commit has no status")?)?;
            Ok((commit, shop.deployed()?))
        };

        shop.dies_after(shop.job(Some(7), "173", "1")?.arg("plan"), |request| is_post(request, "/comments")).await?;
        let mut deploy = shop.planned(Some(7), "173", "2").await?;
        let [first, second] = [shop.summary("173", "1"), shop.summary("173", "2")].try_map(fs_err::read_to_string)?;
        let comments = shop.hosts.state().comments.get(&7).into_iter().flatten().map(|comment| text(comment, "body").to_owned()).collect_vec();
        assert_eq!((comments, second), (vec![first.clone()], first), "one comment holds the plan, and the summary of each attempt shows it");

        shop.dies_after(&mut deploy, |request| is_post(request, "/deployments")).await?;
        assert_eq!(shop.served().await?, Served::default(), "nothing runs before GitHub confirmed the deployment");
        shop.dies_before(deploy.env("GITHUB_RUN_ATTEMPT", "3"), starts_a_container).await?;
        shop.hosts.state().conclusions.insert(173, None);
        shop.reported().await?;
        assert_eq!(shown()?, (vec![CommitState::Pending], vec![vec![DeploymentState::InProgress]]), "a job that GitHub still calls running");
        shop.hosts.state().conclusions.insert(173, Some("cancelled"));
        shop.reported().await?;
        let ended = (vec![CommitState::Pending, CommitState::Error], vec![vec![DeploymentState::InProgress, DeploymentState::Error]]);
        assert_eq!(shown()?, ended, "a job that ended, with a release nobody goes on with");
        let again = completed(deploy.env("GITHUB_RUN_ATTEMPT", "4")).await?;
        assert_eq!((ExitCode::try_from(again.status), shown()?), (Ok(ExitCode::DataErr), ended), "the job alone deploys nothing again: {again:?}");

        shop.dies_after(&mut shop.planned(Some(7), "173", "5").await?, |request| {
            *request.method() == Method::POST && request.uri().path().contains("/statuses/") && read::<Status<CommitState>>(request.body()).is_ok_and(|status| status.state == CommitState::Success)
        })
        .await?;
        let serving = shop.served().await?;
        assert_eq!(serving.pages(), [("preview.pr-7", vec!["seven"; 2])].into());
        shop.reported().await?;
        let failed = vec![DeploymentState::InProgress, DeploymentState::Error];
        let served = vec![DeploymentState::InProgress, DeploymentState::Success];
        let finished = (vec![CommitState::Pending, CommitState::Error, CommitState::Pending, CommitState::Success], vec![failed.clone(), served.clone()]);
        assert_eq!(shown()?, finished, "a job without a key of any machine reports what the whole run deployed");
        assert_eq!(shop.served().await?, serving, "a report deploys nothing");

        shop.answers(7, [(&shop.push("seven", &[(PAGE, "seven again")])?, json!({}))]);
        shop.delivers_while(&mut shop.planned(Some(7), "174", "1").await?, async || shop.merge(&document, &[("README.md", "another merge")]).map(drop)).await?;
        let replaced = vec![DeploymentState::InProgress, DeploymentState::Success, DeploymentState::Inactive];
        assert_eq!(shop.deployed()?, [failed, replaced, served], "production moves while the preview is applied, and the preview serves");
        Ok(())
    })
}

#[test]
fn github_shows_the_release_that_serves_production_whatever_became_of_its_job() -> Outcome {
    delivering("promotions", None, async |shop| {
        let document = json!({ "apps": [site("web", "public")], "environments": [shop.environment("production", "web", &json!({}))] });
        let served = vec![DeploymentState::InProgress, DeploymentState::Success];
        let replaced = vec![DeploymentState::InProgress, DeploymentState::Success, DeploymentState::Inactive];
        let queued = shop.merge(&document, &[(PAGE, "first")])?;
        let merged = |number: u64| with(pull(&queued, None), &json!({ "number": number, "merged_at": shop.opened }));
        shop.hosts.state().merges.insert(queued.clone(), vec![merged(7), merged(8)]);
        let mut first = shop.planned(None, "10", "1").await?;
        let commented = shop.hosts.state().comments.iter().map(|(pull, comments)| (*pull, comments.len())).collect_vec();
        assert_eq!(commented, [(7, 1), (8, 1)], "the plan stands on each pull request of the push");
        succeeded(completed(&mut first).await?)?;

        let group = shop.commit("gh-readonly-queue/main/pr-9", &[(PAGE, "queued")])?;
        succeeded(completed(shop.job(None, "9", "1")?.env("GITHUB_EVENT_NAME", "merge_group").env("GITHUB_SHA", &group)).await?)?;
        let (standing, comments) = (shop.served().await?, shop.hosts.state().comments.len());
        let known = (standing.pages().get("production").cloned(), comments, shop.deployed()?.len());
        assert_eq!(known, (Some(vec!["first"; 2]), 2, 1), "a merge group is planned and nothing else");
        assert!(fs_err::read_to_string(shop.summary("9", "1"))?.contains(&group), "its job shows the plan of the group");

        shop.merge(&document, &[(PAGE, "second")])?;
        succeeded(completed(&mut shop.planned(None, "11", "1").await?).await?)?;
        let serving = shop.served().await?;
        assert_eq!((serving.pages(), shop.deployed()?), ([("production", vec!["second"; 2])].into(), vec![replaced.clone(), served.clone()]));

        let again = completed(first.env("GITHUB_RUN_ATTEMPT", "2")).await?;
        assert_eq!((ExitCode::try_from(again.status), shop.served().await?), (Ok(ExitCode::DataErr), serving), "the first promotion again: {again:?}");
        assert_eq!(shop.deployed()?, [replaced.clone(), served], "a promotion that is refused changes nothing");

        shop.merge(&document, &[(PAGE, "third")])?;
        let given_up = async || -> Outcome {
            shop.hosts.state().conclusions.insert(12, Some("cancelled"));
            shop.reported().await?;
            assert_eq!(shop.deployed()?.last(), Some(&vec![DeploymentState::InProgress, DeploymentState::Error]), "GitHub gave the runner up");
            Ok(())
        };
        shop.delivers_while(&mut shop.planned(None, "12", "1").await?, given_up).await?;
        let completed_late = [DeploymentState::InProgress, DeploymentState::Error, DeploymentState::Success];
        assert_eq!(
            (shop.served().await?.pages(), shop.deployed()?),
            ([("production", vec!["third"; 2])].into(), vec![replaced.clone(), replaced.clone(), completed_late.to_vec()]),
            "the release that went on without its job"
        );

        shop.clone_for_the_author()?;
        succeeded(completed(&mut shop.online(shop.deployment.engine(&["rollback", "production", "--apply"]))?).await?)?;
        shop.reported().await?;
        shop.reported().await?;
        let taken_back = [&completed_late[..], &[DeploymentState::Inactive]].concat();
        assert_eq!(
            (shop.served().await?.pages(), shop.deployed()?),
            ([("production", vec!["second"; 2])].into(), vec![replaced.clone(), replaced, taken_back, vec![DeploymentState::Success]]),
            "a rollback ends the deployment of the version it took back and records one for the version that serves again"
        );
        let commits = shop.hosts.state().deployments.iter().map(|deployment| text(deployment, "sha").to_owned()).collect_vec();
        assert_eq!((commits.len(), commits.first()), (4, commits.get(2)), "the newest deployment is of the commit that serves again: {commits:?}");
        Ok(())
    })
}

#[test]
fn a_delivery_whose_machine_falls_silent_at_its_end_never_counts_as_released_and_the_next_one_goes_on() -> Outcome {
    const BESIDE: &str = "container:beside";
    delivering("silenced", None, async |shop| {
        let beside = json!({ "containers": [{ "id": BESIDE, "image": BUSYBOX, "command": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } }] });
        let deliver = async |page: &str, fields: &Value, run: &str| -> Outcome<Output> {
            shop.merge(&json!({ "apps": [site("web", "public")], "environments": [shop.environment("production", "web", fields)] }), &[(PAGE, page)])?;
            let mut deploy = shop.staged(None, run, "1", &[("NO_PROXY", REGISTRIES)]).await?;
            completed(&mut deploy).await
        };
        succeeded(deliver("first", &beside, "10").await?)?;
        let last = shop.web().components().await?.remove(&BESIDE.parse::<Address>()?).ok_or("no container runs beside the app")?;

        let silence = Fault::Unreachable.at(0);
        let point = Arc::clone(&silence);
        let docker = shop.web().intercept(&silence, move |method, uri| point.is_reached() || *method == Method::POST && uri.path().ends_with("/stop") && uri.path().contains(&last))?;
        let silent = deliver("second", &json!({}), "11").await?;
        drop(docker);
        shop.reported().await?;
        let [failed, served] = [DeploymentState::Failure, DeploymentState::Success].map(|ended| vec![DeploymentState::InProgress, ended]);
        let told = (silence.is_reached(), silent.status.success(), shop.deployed()?.pop());
        assert_eq!(told, (true, false, Some(failed.clone())), "the app is released, and its machine is silent once only an undeclared container is left to stop: {silent:?}");

        succeeded(deliver("third", &json!({}), "12").await?)?;
        assert_eq!(shop.deployed()?.split_off(1), [failed, served], "the delivery that was cut short, and the next one");
        let left = shop.web().components().await?.contains_key(&BESIDE.parse::<Address>()?);
        assert_eq!((shop.served().await?.pages(), left), ([("production", vec!["third"; 2])].into(), false), "the next delivery also stops what the silent machine kept");
        Ok(())
    })
}

#[test]
fn a_push_reaches_production_as_the_release_that_staging_completed_and_no_other() -> Outcome {
    delivering("pipeline", None, async |shop| {
        let registry = Service::registry(None)?;
        let stored = shop.deployment.network.join(&registry.container)?;
        let host = format!("{}:{}", stored.address, registry.port);
        let environments = [("staging", "edge"), ("production", "web")].map(|(name, machine)| shop.environment(name, machine, &json!({ "registry": format!("{host}/{name}") })));
        let document = json!({ "registries": { host.as_str(): "http" }, "apps": [site("web", "public")], "environments": environments });
        let staging = [("ZIRBANA_DELIVERY_ENVIRONMENT", "staging")];

        let tested = shop.merge(&document, &[(PAGE, "tested")])?;
        succeeded(completed(&mut shop.staged(None, "20", "1", &staging).await?).await?)?;
        assert_eq!(shop.served().await?.pages(), [("staging", vec!["tested"; 2])].into(), "production waits for staging");
        let release = shop.output("20", "1", "release")?;
        let production = [("ZIRBANA_DELIVERY_FROM", "staging"), ("ZIRBANA_DELIVERY_RELEASE", release.as_str()), ("GITHUB_SHA", tested.as_str())];

        shop.merge(&document, &[(PAGE, "newer")])?;
        succeeded(completed(&mut shop.staged(None, "20", "1", &production).await?).await?)?;
        let serving = shop.served().await?;
        assert_eq!(serving.pages(), [("production", vec!["tested"; 2]), ("staging", vec!["tested"; 2])].into(), "production gets what staging tested, also when the branch moved on");
        let images = join_all(["production", "staging"].iter().flat_map(|name| serving.of(name)).map(|(id, _)| shop.web().docker.image_of(id))).await;
        let images = images.into_iter().map(|image| image.map(|image| image.id.to_string())).collect::<Result<BTreeSet<_>, _>>()?;
        assert_eq!(images.len(), 1, "both run one image: {images:?}");
        assert_eq!(shop.deployed()?, vec![vec![DeploymentState::InProgress, DeploymentState::Success]; 2], "GitHub shows a deployment in each environment");

        succeeded(completed(&mut shop.staged(None, "21", "1", &staging).await?).await?)?;
        let late = completed(shop.job(None, "20", "2")?.envs(production).arg("plan")).await?;
        assert_eq!(ExitCode::try_from(late.status), Ok(ExitCode::TempFail), "the former run promotes nothing that staging no longer runs: {late:?}");
        Ok(())
    })
}

#[test]
fn a_preview_that_dies_while_it_gets_its_name_leaves_the_others_online_and_a_removal_goes_on_once_github_answers() -> Outcome {
    let zone = Names::new(ZONE, Shelf::cloudflare(|objects| objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": ZONE, "name_servers": ["ns.test"] }))))?;
    delivering("previews-named", Some(zone), async |shop| {
        let (web, names) = (shop.web(), shop.names.as_ref().ok_or("the previews have public names")?);
        let public = json!({
            "zone": { "cloudflare.zone": { "id": format!("zone:{ZONE}") } },
            "ingress": { "entrances": { "machine": "machine:edge", "addresses": [web.address()] } },
            "routes": [{ "target": "app:web/process:serve" }]
        });
        let environments = [shop.environment("production", "web", &json!({})), shop.environment("staging", "edge", &public)];
        shop.merge(&json!({ "apps": [site("web", "public")], "environments": environments }), &[(PAGE, "main")])?;
        shop.clone_for_the_author()?;
        let (seven, eight) = (shop.push("seven", &[(PAGE, "seven")])?, shop.push("eight", &[(PAGE, "eight")])?);
        shop.answers(7, [(&seven, json!({}))]);
        succeeded(completed(&mut shop.planned(Some(7), "173", "1").await?).await?)?;
        let (serving, published) = (shop.served().await?, names.records().await);
        let [record] = published.as_slice() else { return Err(format!("expected one published preview: {published:?}").into()) };
        let name = text(record, "name");
        assert_eq!((text(record, "content"), is_proxied(record)), (web.address().to_string().as_str(), false));
        let link = shop.hosts.state().deployment_statuses.get(&1).and_then(|history| history.first()).map(|status| text(status, "environment_url").parse::<Url>()).transpose()?;
        assert_eq!(link.as_ref().and_then(Url::host_str), Some(name), "GitHub links to the preview");

        shop.answers(8, [(&eight, json!({}))]);
        shop.dies_after(&mut shop.delivery(PULL, Some(8))?, |request| is_post(request, "/dns_records/batch")).await?;
        let both = names.records().await;
        let other = both.iter().map(|record| text(record, "name")).find(|held| *held != name).ok_or_else(|| format!("expected a second preview: {both:?}"))?;
        let visited = join_all([name, other].map(|host| web.visit(Ingress::HTTP_PORT, host))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        assert_eq!(visited, ["seven", "eight"], "{name} and {other}");
        shop.answers(8, [(&eight, json!({ "state": "closed", "closed_at": shop.opened }))]);
        shop.delivered(PULL, Some(8)).await?;
        let gone = web.visit(Ingress::HTTP_PORT, other).await.err().and_then(|refused| refused.status());
        assert_eq!((web.visit(Ingress::HTTP_PORT, name).await?.as_str(), gone), ("seven", Some(StatusCode::NOT_FOUND)), "{name} and {other} after the close of the second");
        assert_eq!((names.records().await, shop.served().await?), (published.clone(), serving.clone()));

        shop.answers(7, [(&seven, json!({ "state": "closed", "closed_at": shop.opened }))]);
        shop.dies_before(&mut shop.delivery(PULL, Some(7))?, |method, uri| *method == Method::DELETE && uri.path().contains("/containers/")).await?;
        let environment = shop.hosts.state().deployments.first().map(|deployment| text(deployment, "environment").to_owned()).ok_or("GitHub holds no deployment")?;
        let remove = async || -> Outcome<(bool, Removed)> {
            let removal = shop.deployment.engine(&["preview", "remove", "production", &environment, "--json"]);
            let Output { status, stdout, stderr } = completed(&mut shop.online(removal)?).await?;
            let removed = read(&stdout).map_err(|error| format!("{status} without a removal report, {error}: {}", String::from_utf8_lossy(&stderr)))?;
            Ok((status.success(), removed))
        };
        let repositories = mem::take(&mut shop.hosts.state().repositories);
        let (is_done, partial) = remove().await?;
        let removed = partial.outcomes.iter().filter_map(|outcome| match (&outcome.target, &outcome.settlement) {
            (Target::Container { id, .. }, Settlement::Removed) => Some(id),
            _ => None,
        });
        let copies = serving.of("preview.pr-7-").map(|(id, _)| id).collect::<BTreeSet<_>>();
        assert_eq!((is_done, partial.found, partial.pending, removed.collect::<BTreeSet<_>>()), (false, true, true, copies), "a removal while GitHub is unavailable: {partial:?}");
        shop.hosts.state().repositories = repositories;
        let (is_done, complete) = remove().await?;
        assert_eq!((is_done, complete.found, complete.pending, complete.outcomes), (true, true, false, Vec::new()));
        assert_eq!(shop.deployed()?, [[DeploymentState::InProgress, DeploymentState::Success, DeploymentState::Inactive]]);

        let (backend, listed) = (shop.deployment.backend.to_string(), web.docker.api().list_networks(None::<ListNetworksOptions>).await?);
        let networks = listed.into_iter().filter_map(|network| network.name).filter(|name| name.contains(&backend)).collect_vec();
        let left = (names.records().await, shop.served().await?, shop.volumes().await?, networks);
        assert_eq!(left, (Vec::new(), Served::default(), BTreeSet::new(), Vec::new()), "names, containers, volumes and networks after the last preview");
        Ok(())
    })
}

#[test]
fn a_preview_starts_with_the_sanitized_rows_of_production_and_ends_with_its_data() -> Outcome {
    const CUSTOMERS: &str = "SELECT id, email, tier FROM customers";
    const PAYMENTS: &str = "SELECT count(*) FROM jobs.job";
    const RUNS_SCHEDULES: &str = "SELECT schedules_from < 'infinity' FROM jobs.installation";
    const TIERS: (&str, &str) = ("shop/sql/customers.sql", "CREATE TABLE customers (id bigint PRIMARY KEY, email text NOT NULL, tier text);\n");

    delivering("previews-data", None, async |shop| {
        let docker = &shop.web().docker;
        let Archives { endpoint, writer: login, joined: _joined, .. } = archive_store_on(&shop.deployment.network, "archives").await?;
        let database = json!({ "structure": "./sql", "copies": { "sanitize": "./sanitize" }, "protect": true });
        let resources = json!({ "resources": { "db": { "postgres": database }, "payments": { "queue": { "keep": "3d" } } } });
        let backup = json!({ "backup": { "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } } } });
        let document = |schedules: bool| {
            let policy = json!({ "environment": "environment:staging", "lifetime": "7d", "data": "environment:production", "schedules": schedules });
            json!({
                "apps": [site("web", "public"), with(site("shop", "shop"), &resources)],
                "environments": [shop.environment("production", "web", &backup), shop.environment("staging", "edge", &json!({}))],
                "delivery": { "github.delivery": { "production": "environment:production", "preview": policy } }
            })
        };
        let files = [
            (PAGE, "main"),
            ("shop/index.html", "shop"),
            ("shop/sql/customers.sql", "CREATE TABLE customers (id bigint PRIMARY KEY, email text NOT NULL);\n"),
            ("shop/sanitize/customers.sql", "UPDATE customers SET email = format('customer-%s@example.test', id);\n"),
        ];
        shop.merge(&document(true), &files)?;
        shop.clone_for_the_author()?;
        let signed_in = async |mut command: Command| completed(command.envs(login)).await;
        let deliver = async |event: &str, number: Option<u64>| signed_in(shop.delivery(event, number)?).await;
        let query = async |environment: &str, statement: &str| -> Outcome<String> {
            let served = shop.served().await?;
            let command = ["psql", "-U", "postgres", "-d", "shop_db", "-v", "ON_ERROR_STOP=1", "-XqAtc", statement].map(str::to_owned);
            let printed = docker.output(served.server(environment)?, ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() }).await?;
            Ok(String::from_utf8(printed)?.trim_end().to_owned())
        };
        succeeded(deliver("push", None).await?)?;
        query("production", "INSERT INTO customers VALUES (1, 'ada@shop.example'); SELECT jobs.send('shop_payments', '{}')").await?;
        for arguments in [&["backup", "create", "--json", "production"][..], &["backup", "create", "--json", "production", "--sanitized"]] {
            succeeded(signed_in(shop.online(shop.deployment.engine(arguments))?).await?)?;
        }
        let kept = shop.volumes().await?;

        shop.answers(7, [(&shop.push("seven", &[(PAGE, "seven"), TIERS])?, json!({}))]);
        succeeded(deliver(PULL, Some(7)).await?)?;
        let loaded = (query("preview.pr-7-", CUSTOMERS).await?, query("preview.pr-7-", PAYMENTS).await?);
        assert_eq!(loaded, ("1|customer-1@example.test|".to_owned(), "0".to_owned()), "customers with the column of the pull request, and no payment that would run again");
        assert_eq!(query("preview.pr-7-", RUNS_SCHEDULES).await?, "t", "the policy asks for the schedules of queues from the first delivery on");

        query("preview.pr-7-", "UPDATE customers SET tier = 'gold'").await?;
        let unchanged = |served: &Served| served.of("preview.pr-7-").filter(|(_, (_, page))| page.as_deref().is_none_or(|page| page == "shop")).map(|(id, _)| id.clone()).collect_vec();
        let before = unchanged(&shop.served().await?);
        shop.merge(&document(false), &[])?;
        let head = shop.push("seven", &[(PAGE, "seven again"), TIERS])?;
        shop.answers(7, [(&head, json!({}))]);
        succeeded(deliver(PULL, Some(7)).await?)?;
        let served = shop.served().await?;
        let pages = [("preview.pr-7", vec!["shop", "seven again", "seven again"]), ("production", vec!["shop", "main", "main"])];
        assert_eq!((served.pages(), unchanged(&served)), (pages.into(), before), "a push that changes one app leaves the other and the database server alone");
        assert_eq!(query("preview.pr-7-", CUSTOMERS).await?, "1|customer-1@example.test|gold", "the preview keeps its own rows");
        assert_eq!(query("preview.pr-7-", RUNS_SCHEDULES).await?, "f", "a changed policy counts with the very next push");

        let made = &shop.volumes().await? - &kept;
        let volume = made.first().ok_or("the preview stores nothing")?;
        let mounts = Some(vec![Mount { typ: Some(MountType::VOLUME), source: Some(volume.clone()), target: Some("/held".to_owned()), ..Mount::default() }]);
        let image = Some(docker.image_of(served.server("production")?).await?.id.to_string());
        let body = ContainerCreateBody { image, host_config: Some(HostConfig { mounts, ..HostConfig::default() }), ..ContainerCreateBody::default() };
        let reader = docker.api().create_container(None::<CreateContainerOptions>, body).await?.id;
        shop.answers(7, [(&head, json!({ "state": "closed", "closed_at": shop.opened }))]);
        let refused = deliver(PULL, Some(7)).await?;
        assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::Unavailable), "{refused:?}");
        assert_matches!(Told::read(&refused)?.settlement(volume), Some(Settlement::Unavailable(_)), "a volume that somebody reads");
        assert_eq!(&shop.volumes().await? - &kept, [volume.clone()].into(), "that volume alone stays");

        docker.remove(&reader).await?;
        shop.dies_before(shop.delivery(PULL, Some(7))?.envs(login), |method, uri| *method == Method::DELETE && uri.path().contains("/volumes/")).await?;
        let removed = deliver(PULL, Some(7)).await?;
        assert_eq!((ExitCode::try_from(removed.status), Told::read(&removed)?.settlement(volume)), (Ok(ExitCode::Ok), Some(&Settlement::Removed)), "{removed:?}");
        assert_eq!(shop.volumes().await?, kept, "production keeps what it stores");
        let original = (query("production", "SELECT email FROM customers").await?, query("production", PAYMENTS).await?);
        assert_eq!(original, ("ada@shop.example".to_owned(), "1".to_owned()), "production keeps its rows and its payment");
        Ok(())
    })
}

#[test]
fn a_preview_stays_the_same_under_the_next_name_of_its_production() -> Outcome {
    delivering("previews-renamed", None, async |shop| {
        let definition =
            |production: &str| json!({ "apps": [site("web", "public")], "environments": [shop.environment(production, "web", &json!({})), shop.environment("staging", "edge", &json!({}))] });
        let under = async |production: &str, event: &str, number: Option<u64>| -> Outcome<Served> {
            succeeded(completed(shop.delivery(event, number)?.env("ZIRBANA_DELIVERY_ENVIRONMENT", production)).await?)?;
            shop.served().await
        };
        shop.merge(&definition("production"), &[(PAGE, "main")])?;
        let (first, second) = (shop.push("first", &[(PAGE, "first")])?, shop.push("second", &[(PAGE, "second")])?);
        shop.answers(7, [(&first, json!({}))]);
        let begun = under("production", PULL, Some(7)).await?;
        assert_eq!(begun.pages(), [("preview.pr-7", vec!["first"; 2])].into());

        shop.answers(7, [(&first, json!({ "state": "closed", "closed_at": shop.opened }))]);
        assert_eq!(under("staging", "schedule", None).await?, begun, "the schedule of another environment leaves it");

        shop.merge(&definition("live"), &[])?;
        shop.answers(7, [(&second, json!({}))]);
        assert_eq!(under("live", "schedule", None).await?, begun, "the schedule after the rename leaves an open pull request its preview");
        let updated = under("live", PULL, Some(7)).await?;
        assert_eq!((updated.pages(), updated.0.keys().collect_vec()), ([("preview.pr-7", vec!["second"; 2])].into(), begun.0.keys().collect_vec()), "the next commit after the rename");

        shop.answers(7, [(&second, json!({ "state": "closed", "closed_at": shop.opened }))]);
        assert_eq!(under("live", "schedule", None).await?, Served::default());
        Ok(())
    })
}

#[test]
fn the_schedule_says_that_production_is_not_what_its_commit_describes() -> Outcome {
    delivering("previews-drift", None, async |shop| {
        let process = "app:web/process:serve".parse::<Address>()?;
        shop.merge(&json!({ "apps": [site("web", "public")], "environments": [shop.environment("production", "web", &json!({}))] }), &[(PAGE, "main")])?;
        shop.clone_for_the_author()?;
        shop.delivered("push", None).await?;
        let looked = async |schedule: &mut Command| -> Outcome<(Result<ExitCode, _>, Told)> {
            let before = shop.served().await?;
            let output = completed(schedule).await?;
            assert_eq!(shop.served().await?, before, "the schedule changes nothing");
            Ok((ExitCode::try_from(output.status), Told::read(&output)?))
        };
        let is_changed = |told: &Told| matches!(told, Told::Drift(report) if report.unread.is_empty() && report.differences.iter().any(|difference| difference.address == process));

        let (status, told) = looked(shop.delivery("schedule", None)?.env_remove("ZIRBANA_MACHINE_WEB_KEY")).await?;
        assert_eq!((status, told.unread().contains(&"machine:web".parse::<Address>()?)), (Ok(ExitCode::Unavailable), true), "a machine without its key: {told:?}");

        let served = shop.served().await?;
        let (copy, _) = served.of("production").next().ok_or("production serves nothing")?;
        shop.web().docker.remove(copy).await?;
        let (status, told) = looked(&mut shop.delivery("schedule", None)?).await?;
        assert_eq!((status, is_changed(&told)), (Ok(ExitCode::DataErr), true), "a copy that is gone: {told:?}");

        fs_err::write(shop.deployment.root.path().join(PAGE), "from a laptop")?;
        succeeded(completed(&mut shop.online(shop.deployment.engine(&["apply", "--json", "production"]))?).await?)?;
        assert_eq!(shop.served().await?.pages(), [("production", vec!["from a laptop"; 2])].into());
        let (status, told) = looked(&mut shop.delivery("schedule", None)?).await?;
        assert_eq!((status, is_changed(&told)), (Ok(ExitCode::DataErr), true), "a page of another source: {told:?}");
        Ok(())
    })
}

#[test]
fn a_delivery_to_a_machine_that_does_not_answer_names_it_and_the_next_one_goes_on() -> Outcome {
    delivering("previews-unreachable", None, async |shop| {
        let impatient = |name: &str, machine: &str| {
            let mut environment = shop.environment(name, machine, &json!({}));
            environment["machines"][0]["connection"]["timeout"] = json!("3s");
            environment
        };
        shop.merge(&json!({ "apps": [site("web", "public")], "environments": [impatient("production", "web"), impatient("staging", "edge")] }), &[(PAGE, "main")])?;
        shop.answers(7, [(&shop.push("seven", &[(PAGE, "seven")])?, json!({}))]);

        let outage = shop.web().interrupt(Outage::Partition(vec![shop.deployment.network.gateway().into()])).await?;
        let (mut release, mut preview) = (shop.delivery("push", None)?, shop.delivery(PULL, Some(7))?);
        let (released, previewed) = join(completed(&mut release), completed(&mut preview)).await;
        for (output, machine) in [(released?, "machine:web"), (previewed?, "machine:edge")] {
            let told = Told::read(&output)?;
            assert_matches!(told, Told::PartialPlan { .. });
            assert_eq!((ExitCode::try_from(output.status), told.unread().contains(&machine.parse::<Address>()?)), (Ok(ExitCode::Unavailable), true), "{machine} does not answer: {told:?}");
        }
        outage.end().await?;
        assert_eq!(shop.served().await?, Served::default(), "a delivery that never got to its machine");

        join_all([shop.delivered("push", None), shop.delivered(PULL, Some(7))]).await.into_iter().collect::<Outcome>()?;
        assert_eq!(shop.served().await?.pages(), [("preview.pr-7", vec!["seven"; 2]), ("production", vec!["main"; 2])].into(), "once the machine answers");
        Ok(())
    })
}
