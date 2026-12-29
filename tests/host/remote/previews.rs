use core::assert_matches;
use core::error::Error;
use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::os::unix::process::ExitStatusExt;
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use async_trait::async_trait;
use bollard::models::{ContainerCreateBody, ContainerSummaryStateEnum, ExecConfig, HostConfig, Mount, MountType};
use bollard::query_parameters::{CreateContainerOptions, ListContainersOptions, ListImagesOptions, ListNetworksOptions, ListVolumesOptions};
use http::{Method, StatusCode, Uri, header::HOST};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use rustix::process::Signal;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::time::timeout;
use zirbana::decoding::read;
use zirbana::reference::Address;
use zirbana::route::Ingress;
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Loss, Outcome, Reply, Request, Shelf, connected};
use zirbana_code_hosts::{CommitState, DeploymentState};
use zirbana_code_hosts_tests::{CodeHosts, State, TOKEN, committed, git, pull};
use zirbana_deployment::host::ownership::NAMESPACE;
use zirbana_deployment::plan::drift;
use zirbana_deployment::requests::previews::Removed;
use zirbana_deployment::retirement::report::{self, Settlement, Target};
use zirbana_docker::Label;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker_tests::Object;
use zirbana_faults::{Fault, Line};
use zirbana_placement::catalog::REGION;

use super::release::Trial;
use crate::support::machine::{WITHIN, with};
use crate::support::names::{Names, is_proxied, text};
use crate::support::stores::archive_store;
use crate::support::{own, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const REPOSITORY: u64 = 1_296_269;

const PULL: &str = "pull_request_target";
const ZONE: &str = "shop.test";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct HeldPull {
    path: String,
    fetched: oneshot::Sender<oneshot::Sender<()>>,
}

#[derive(Debug)]
struct Suppliers {
    hosts: CodeHosts,
    names: Names,
    hold: Arc<Mutex<Option<HeldPull>>>,
}

#[async_trait]
impl Cloud for Suppliers {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let host = request.headers().get(HOST);
        if host.is_some_and(|host| host == "api.cloudflare.com") {
            return self.names.answer(request).await;
        }
        let held = self.hold.lock().take_if(|pull| request.method() == Method::GET && request.uri().path() == pull.path && host.is_some_and(|host| host == "api.github.com"));
        let reply = self.hosts.answer(request).await;
        if let Some(pull) = held {
            let (release, released) = oneshot::channel();
            drop(pull.fetched.send(release));
            _ = released.await;
        }
        reply
    }

    async fn reset(&self) -> Outcome { self.names.reset().await }

    fn is_near(&self) -> bool { false }

    fn writes(&self, request: &Request<Bytes>) -> bool {
        let path = request.uri().path();
        request.method() == Method::POST
            && (["/comments", "/deployments", "/dns_records/batch"].into_iter().any(|suffix| path.ends_with(suffix))
                || path.contains("/statuses/") && matches!(read(request.body()), Ok(Status { state: CommitState::Success })))
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Deployment {
    id: u64,
    environment: String,
}

#[derive(Deserialize)]
struct Status<T> {
    state: T,
}

struct Delivery<'run> {
    trial: &'run mut Trial,
    hosts: &'run CodeHosts,
    hold: &'run Mutex<Option<HeldPull>>,
    internet: &'run Internet,
    names: Option<&'run Names>,
    network: &'run [(&'static str, OsString)],
    backend: String,
    without_template: String,
}

type Served = BTreeMap<String, (String, Option<String>)>;

fn preview(number: u64) -> String { format!("preview.pr-{number}-") }

impl Delivery<'_> {
    fn push(&self, branch: &str, page: &str) -> Result<String, Box<dyn Error>> {
        let shop = self.hosts.repository("acme/shop");
        git(&shop, &["checkout", "--quiet", "-B", branch, "main"])?;
        committed(&shop, &[("public/index.html", page), ("backend.ts", "throw new Error(\"a pull request states no definition\");\n")], &[])
    }

    fn states<const COUNT: usize>(&self, number: u64, answers: [(&str, Option<u64>, Value); COUNT]) {
        let mut hosts = self.hosts.state();
        let created = hosts.pulls.get(&number).and_then(|pull| pull.front()?.get("created_at"));
        let opened = json!({ "created_at": created.cloned().unwrap_or_else(|| json!(Timestamp::now())) });
        let stated = answers.map(|(head, repository, stated)| with(with(pull(head, repository), &opened), &stated));
        hosts.pulls.insert(number, stated.into());
    }

    fn command(&self, event: &str, number: Option<u64>) -> Result<Command, Box<dyn Error>> {
        let payload = self.trial.machine.path("event.json");
        let head = number.and_then(|number| self.hosts.state().pulls.get(&number)?.front()?.get("head").cloned());
        fs_err::write(&payload, json!({ "number": number, "pull_request": { "head": head } }).to_string())?;
        let mut command = self.trial.machine.elsewhere(&["delivery", "--json"]);
        command
            .envs([("GITHUB_ACTIONS", "true"), ("GITHUB_SERVER_URL", "https://github.com"), ("GITHUB_REPOSITORY", "acme/shop"), ("GITHUB_RUN_ID", "173"), ("GITHUB_RUN_ATTEMPT", "1")])
            .envs([("GITHUB_EVENT_NAME", event), ("GITHUB_REF", "refs/heads/main"), ("GITHUB_TOKEN", TOKEN)])
            .env("GITHUB_REPOSITORY_ID", REPOSITORY.to_string())
            .env("GITHUB_SHA", git(&self.hosts.repository("acme/shop"), &["rev-parse", "main"])?)
            .env("GITHUB_EVENT_PATH", payload)
            .env("GITHUB_STEP_SUMMARY", self.trial.machine.path("step-summary"));
        command
            .env("ZIRBANA_DELIVERY_ENVIRONMENT", "production")
            .env("ZIRBANA_DELIVERY_PREVIEW", "staging")
            .env("ZIRBANA_DELIVERY_PREVIEW_FOR", "7d")
            .envs(self.network.iter().cloned())
            .env("TMPDIR", self.trial.machine.author.path());
        match self.names {
            Some(names) => names.entered(&command),
            None => Ok(command),
        }
    }

    async fn run(&self, event: &str, number: Option<u64>) -> Result<Output, Box<dyn Error>> { Ok(timeout(WITHIN, self.command(event, number)?.output()).await??) }

    async fn delivered(&self, event: &str, number: Option<u64>) -> Result<(), Box<dyn Error>> { succeeded(self.run(event, number).await?).map(drop) }

    async fn plan(&self, number: u64, attempt: u32) -> Outcome<(Command, String)> {
        let output = self.trial.machine.path(&format!("outputs-{attempt}"));
        let summary = self.trial.machine.path(&format!("summary-{attempt}"));
        let mut plan = self.command(PULL, Some(number))?;
        plan.arg("plan").env("GITHUB_RUN_ATTEMPT", attempt.to_string()).env("GITHUB_OUTPUT", &output).env("GITHUB_STEP_SUMMARY", &summary);
        succeeded(timeout(WITHIN, plan.output()).await??)?;
        let outputs = fs_err::read_to_string(&output)?;
        let basis = outputs.strip_prefix("basis<<EOF\n").and_then(|value| value.strip_suffix("\nEOF\n")).ok_or("the plan did not publish its basis")?;
        let mut deploy = self.command(PULL, Some(number))?;
        deploy.env("GITHUB_RUN_ATTEMPT", attempt.to_string()).env("ZIRBANA_DELIVERY_PLAN_BASIS", basis);
        Ok((deploy, fs_err::read_to_string(summary)?))
    }

    fn deployment(&self) -> Outcome<Deployment> {
        let hosts = self.hosts.state();
        let [deployment] = hosts.deployments.as_array().ok_or_else(|| format!("expected one deployment, got {:?}", hosts.deployments))?;
        Ok(Deployment::deserialize(deployment)?)
    }

    async fn killed_at(command: &mut Command, line: &Line) -> Outcome {
        let mut controller = command.stdout(Stdio::inherit()).stderr(Stdio::inherit()).spawn()?;
        match timeout(WITHIN, line.until_killed(controller.wait())).await {
            Ok(None) => {
                controller.start_kill()?;
                let status = controller.wait().await?;
                (status.signal() == Some(Signal::KILL.as_raw())).then_some(()).ok_or_else(|| format!("the delivery ended without being killed: {status}").into())
            }
            Ok(Some(ended)) => Err(format!("the delivery ended before {line}: {}", ended?).into()),
            Err(elapsed) => {
                controller.kill().await?;
                Err(elapsed.into())
            }
        }
    }

    async fn lost_reply(&self, command: &mut Command) -> Outcome {
        let line = Arc::new(Line::new(Fault::KilledAfter, 0));
        self.internet.losing_writes(&line, Loss::Closed, Self::killed_at(command, &line)).await
    }

    async fn stopped_at(&self, held: fn(&Method, &Uri) -> bool, number: u64) -> Outcome {
        let mut command = self.command(PULL, Some(number))?;
        let line = Arc::new(Line::new(Fault::KilledBefore, 0));
        self.trial.machine.through(&line, held)?;
        let interrupted = Self::killed_at(&mut command, &line).await;
        interrupted.and(self.trial.recording().map_err(Into::into))
    }

    async fn pages(&self, number: Option<u64>) -> Result<Vec<String>, Box<dyn Error>> {
        let prefix = number.map_or_else(|| "production/".to_owned(), preview);
        Ok(self.served().await?.into_iter().filter(|(unit, _)| unit.starts_with(&prefix)).filter_map(|(_, (_, page))| page).collect())
    }

    async fn images(&self, number: u64) -> Result<Vec<String>, Box<dyn Error>> {
        let named = format!("{NAMESPACE}/{}.{}*/*", self.backend, preview(number));
        let chosen = ListImagesOptions { filters: Some([("reference".to_owned(), vec![named])].into()), ..ListImagesOptions::default() };
        Ok(self.trial.machine.docker.api().list_images(Some(chosen)).await?.into_iter().map(|image| image.id).collect())
    }

    async fn served(&self) -> Result<Served, Box<dyn Error>> {
        let (key, prefix, mut served) = (NAMESPACE.key(Label::Project), format!("{}.", self.backend), BTreeMap::new());
        for held in self.trial.machine.docker.api().list_containers(Some(ListContainersOptions { all: true, ..ListContainersOptions::default() })).await? {
            let project = held.labels.and_then(|mut labels| labels.remove(&key)).unwrap_or_default();
            let Some(environment) = project.strip_prefix(&prefix) else { continue };
            let unit = format!("{environment}{}", held.names.and_then(|names| names.into_iter().next()).unwrap_or_default());
            let container = held.id.ok_or("a container has an ID")?;
            let page = match held.state {
                Some(ContainerSummaryStateEnum::RUNNING) =>
                    self.trial.machine.docker.read_file(&NAMESPACE, &container, "/public/index.html", Limits { .. }).await?.map(String::from_utf8).transpose()?,
                _ => None,
            };
            served.insert(unit, (container, page));
        }
        Ok(served)
    }

    async fn query(&self, environment: &str, statement: &str) -> Result<String, Box<dyn Error>> {
        let served = self.served().await?;
        let (server, _) = served.iter().find(|(unit, _)| unit.starts_with(environment) && unit.ends_with("main-app-shop-db")).map(|(_, held)| held).ok_or("the shop has a database server")?;
        let command = ["psql", "-U", "postgres", "-d", "shop_db", "-v", "ON_ERROR_STOP=1", "-XqAtc", statement].map(str::to_owned);
        let printed = self.trial.machine.docker.output(server, ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() }).await?;
        Ok(String::from_utf8(printed)?.trim_end().to_owned())
    }

    async fn volumes(&self) -> Result<BTreeSet<String>, Box<dyn Error>> {
        let held = self.trial.machine.docker.api().list_volumes(None::<ListVolumesOptions>).await?.volumes;
        Ok(held.into_iter().flatten().map(|volume| volume.name).filter(|name| name.contains(&self.backend)).collect())
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn statuses<T: DeserializeOwned>(history: Option<&Vec<Value>>) -> serde_json::Result<Vec<T>> {
    history.into_iter().flatten().rev().map(|value| Status::<T>::deserialize(value).map(|status| status.state)).collect()
}

fn delivering(case: &str, beside: Option<Value>, route: Option<&str>, run: impl AsyncFnOnce(&mut Delivery<'_>) -> Outcome) -> Outcome {
    let (folder, inherited) = (TempDir::new()?, ["https_proxy", "HTTPS_PROXY", "SSL_CERT_FILE", "NO_PROXY", "no_proxy"].map(|name| (name, env::var_os(name))));
    let hosts = CodeHosts::new(folder.path(), State { repositories: vec![("acme/shop", REPOSITORY)], ..State::default() });
    let names = Names::new(ZONE, Shelf::cloudflare(|objects| objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": ZONE, "name_servers": ["ns.test"] }))))?;
    let hold = Arc::default();
    connected(Suppliers { hosts: hosts.clone(), names: names.clone(), hold: Arc::clone(&hold) }, |internet, runtime| {
        let trusted = env::var_os("SSL_CERT_FILE").ok_or("the internet states its authority")?;
        let network = [("https_proxy", internet.address.clone().into()), ("SSL_CERT_FILE", trusted.clone()), ("GIT_SSL_CAINFO", trusted), ("CLOUDFLARE_API_TOKEN", "token".into())];
        let app = json!({ "id": "app:web", "source": { "files": { "folder": "public" } }, "processes": { "serve": { "keep": { "ready": { "exec": ["/static-web-server", "--version"] } } } } });
        let apps = iter::once(app).chain(beside).collect();
        let running = async {
            let trial = &mut Trial::start(case, &apps).await?;
            let declared = fs_err::read_to_string(trial.machine.author.path().join("backend.ts"))?;
            let mut document: Value = declared.trim_start_matches("export default ").trim_end().trim_end_matches(';').parse()?;
            let mut production = document.pointer("/environments/0").ok_or("a definition states production")?.clone();
            let connection = production.pointer_mut("/machines/0/connection").and_then(Value::as_object_mut).ok_or("a machine needs a connection")?;
            connection.insert("sessions".to_owned(), 10.into());
            let mut staging = production.clone();
            for (path, id) in [("/id", "environment:staging"), ("/machines/0/id", "machine:edge"), ("/place/0/on", "machine:edge")] {
                *staging.pointer_mut(path).ok_or(path)? = id.into();
            }
            let backend = trial.machine.backend.to_string();
            let mut stated = |environments: Value| -> Outcome<String> {
                *document.get_mut("environments").ok_or("a definition needs environments")? = environments;
                Ok(format!("export default {document};\n"))
            };
            let (staging, names) = match route {
                Some(target) => {
                    names.start(&trial.machine.docker).await?;
                    let public = json!({
                        "zone": { "cloudflare.zone": { "id": format!("zone:{ZONE}") } },
                        "ingress": { "machine": "machine:edge", "addresses": [trial.machine.private] },
                        "routes": [{ "target": target }]
                    });
                    (with(staging, &public), Some(&names))
                }
                None => (staging, None),
            };
            let (definition, without_template) = (stated(json!([production, staging]))?, stated(json!([production]))?);
            fs_err::remove_file(trial.machine.runner.path().join("backend.ts"))?;
            own(&trial.machine.docker, &[Object::Named(&format!("zirbana.{backend}..*")), Object::Image(&format!("zirbana/{backend}.*/*"))])?;
            committed(&hosts.repository("acme/shop"), &[("public/index.html", "main"), ("backend.ts", &definition)], &[])?;
            run(&mut Delivery { trial, hosts: &hosts, hold: &hold, internet, names, network: &network, backend, without_template }).await
        };
        temp_env::with_vars(inherited, || runtime.block_on(running))
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn interrupted_preview_jobs_recover_github_writes_without_repeating_the_rollout() -> Result<(), Box<dyn Error>> {
    delivering("previews-replay", None, None, async |delivery| {
        let head = delivery.push("seven", "seven")?;
        delivery.states(7, [(&head, Some(REPOSITORY), json!({}))]);
        let mut first = delivery.command(PULL, Some(7))?;
        let summary = delivery.trial.machine.path("summary-1");
        first.arg("plan").env("GITHUB_OUTPUT", delivery.trial.machine.path("outputs-1")).env("GITHUB_STEP_SUMMARY", &summary);
        delivery.lost_reply(&mut first).await?;
        let original = fs_err::read_to_string(summary)?;
        assert_matches!(delivery.hosts.state().comments.get(&7).map(Vec::as_slice), Some([comment]) if comment.get("body").and_then(Value::as_str) == Some(original.as_str()));
        delivery.hosts.state().stale_reads = 2;
        let (mut deploy, replay) = delivery.plan(7, 2).await?;
        assert_eq!(replay, original);

        delivery.lost_reply(&mut deploy).await?;
        let accepted = delivery.deployment()?;
        assert_eq!(delivery.trial.written(), Vec::<(Method, Uri)>::new(), "the deployment ID is still unconfirmed");
        delivery.hosts.state().stale_reads = 1;
        delivery.lost_reply(deploy.env("GITHUB_RUN_ATTEMPT", "3")).await?;
        let reported = || -> Outcome<_> {
            let hosts = delivery.hosts.state();
            Ok((statuses::<CommitState>(hosts.commit_statuses.get(&head))?, statuses::<DeploymentState>(hosts.deployment_statuses.get(&accepted.id))?))
        };
        let (commit, progress) = reported()?;
        assert_eq!(commit, [CommitState::Pending, CommitState::Success]);
        assert_eq!(progress, [DeploymentState::InProgress]);
        let serving = delivery.served().await?;
        let environment = format!("preview.{}", accepted.environment);
        let pages = serving.iter().map(|(unit, (_, page))| (unit.split('/').next(), page.as_deref())).collect::<Vec<_>>();
        assert_eq!(pages, [(Some(environment.as_str()), Some("seven")); 2]);

        delivery.trial.written();
        delivery.hosts.state().stale_reads = 2;
        let mut report = delivery.command("schedule", None)?;
        report.arg("report").env_remove("ZIRBANA_MACHINE_EDGE_KEY").env_remove("ZIRBANA_MACHINE_WEB_KEY");
        succeeded(timeout(WITHIN, report.output()).await??)?;
        {
            let hosts = delivery.hosts.state();
            assert_eq!(hosts.stale_reads, 0, "report must look past a stale commit status");
            assert_matches!(hosts.comments.get(&7).map(Vec::as_slice), Some([_]))
        };
        assert_eq!(delivery.deployment()?, accepted);
        assert_eq!(reported()?, (commit, vec![DeploymentState::InProgress, DeploymentState::Success]));
        assert_eq!((delivery.trial.written(), delivery.served().await?), (Vec::new(), serving));
        Ok(())
    })
}

#[test]
fn preview_removal_reports_completed_work_while_github_is_unavailable() -> Result<(), Box<dyn Error>> {
    delivering("previews-removal", None, None, async |delivery| {
        let head = delivery.push("seven", "seven")?;
        delivery.states(7, [(&head, Some(REPOSITORY), json!({}))]);
        let (mut deploy, _) = delivery.plan(7, 1).await?;
        succeeded(timeout(WITHIN, deploy.output()).await??)?;
        let deployment = delivery.deployment()?;
        let remove = async || {
            let mut command = delivery.trial.machine.engine(&["preview", "remove", "production", &deployment.environment, "--json"]);
            command.env("GITHUB_TOKEN", TOKEN).envs(delivery.network.iter().cloned());
            let Output { status, stdout, stderr } = timeout(WITHIN, command.output()).await??;
            let removal = read::<Removed>(&stdout).map_err(|error| format!("{status} without a removal report, {error}: {}", String::from_utf8_lossy(&stderr)))?;
            Ok::<_, Box<dyn Error>>((status.success(), removal))
        };
        let deployed = delivery.served().await?.into_values().map(|(id, _)| id).collect::<BTreeSet<_>>();
        assert_eq!(deployed.len(), 2);
        let repositories = core::mem::take(&mut delivery.hosts.state().repositories);
        let (initial, partial) = remove().await?;
        let removed = partial.outcomes.into_iter().filter_map(|outcome| match (outcome.target, outcome.settlement) {
            (Target::Container { id, .. }, Settlement::Removed) => Some(id),
            _ => None,
        });
        assert_eq!((initial, partial.found, partial.pending, removed.collect::<BTreeSet<_>>(), delivery.served().await?), (false, true, true, deployed, BTreeMap::new()));

        delivery.hosts.state().repositories = repositories;
        let (retried, completed) = remove().await?;
        let hosts = delivery.hosts.state();
        let history = statuses::<DeploymentState>(hosts.deployment_statuses.get(&deployment.id))?;
        assert_eq!((retried, completed.found, completed.pending, completed.outcomes), (true, true, false, Vec::new()));
        assert_eq!(history, [DeploymentState::InProgress, DeploymentState::Success, DeploymentState::Inactive]);
        Ok(())
    })
}

#[test]
fn a_preview_follows_its_pull_request_beside_production_until_it_closes() -> Result<(), Box<dyn Error>> {
    delivering("previews", None, None, async |delivery| {
        let others = |served: Served, number: u64| served.into_iter().filter(|(unit, _)| !unit.starts_with(&preview(number))).collect::<Served>();
        let pages = async |held: &Delivery<'_>| Ok::<_, Box<dyn Error>>([held.pages(None).await?, held.pages(Some(7)).await?, held.pages(Some(8)).await?]);
        delivery.delivered("push", None).await?;
        let production = delivery.served().await?;
        for (number, page) in [(7, "seven"), (8, "eight")] {
            delivery.states(number, [(&delivery.push(page, page)?, Some(REPOSITORY), json!({}))]);
            delivery.delivered(PULL, Some(number)).await?;
        }
        assert_eq!(pages(delivery).await?, ["main", "seven", "eight"].map(|page| vec![page.to_owned(); 2]), "pages of production and of each preview");
        assert_eq!(others(others(delivery.served().await?, 7), 8), production, "production keeps its containers");

        let before = delivery.served().await?;
        delivery.states(7, [(&delivery.push("seven", "seven again")?, Some(REPOSITORY), json!({}))]);
        delivery.delivered(PULL, Some(7)).await?;
        let moved = delivery.served().await?;
        assert_eq!((delivery.pages(Some(7)).await?, others(moved.clone(), 7)), (vec!["seven again".to_owned(); 2], others(before, 7)), "the preview at the new head, and everything beside it");
        let (built, kept) = (delivery.images(7).await?.into_iter().next().ok_or("a preview has an image")?, format!("{}:kept", delivery.backend));
        own(&delivery.trial.machine.docker, &[Object::Image(&kept)])?;
        delivery.trial.machine.docker.tag_image(&built, &kept).await?;
        delivery.trial.written();
        delivery.delivered(PULL, Some(7)).await?;
        let written = delivery.trial.written().into_iter().filter(|(method, uri)| *method != Method::DELETE || !uri.path().ends_with("-build")).collect::<Vec<_>>();
        assert_eq!((written, delivery.served().await?), (Vec::new(), moved.clone()), "a delivery that is repeated");

        let shop = delivery.hosts.repository("acme/shop");
        git(&shop, &["checkout", "--quiet", "main"])?;
        let merge = committed(&shop, &[("public/index.html", "seven again"), ("backend.ts", &delivery.without_template)], &[])?;
        delivery.states(7, [(&merge, Some(REPOSITORY), json!({ "state": "closed", "merged": true, "merge_commit_sha": merge }))]);
        delivery.states(8, [(&merge, None, json!({ "state": "closed" }))]);
        delivery.delivered(PULL, Some(7)).await?;
        delivery.delivered("push", None).await?;
        assert_eq!(pages(delivery).await?, [vec!["seven again".to_owned(); 2], Vec::new(), vec!["eight".to_owned(); 2]], "a merge that also takes the template out of the definition");
        let left = (delivery.images(7).await?, delivery.images(8).await?.len(), delivery.trial.machine.docker.image(&kept, None).await?.is_some());
        assert_eq!(left, (Vec::new(), 1, true), "the images of the closed preview, of the open one and under the name somebody gave");
        delivery.delivered("schedule", None).await?;
        assert_eq!(delivery.pages(Some(8)).await?, Vec::<String>::new(), "the schedule retires a preview whose close was never delivered");
        Ok(())
    })
}

#[test]
fn a_delayed_close_cannot_retire_a_preview_recreated_at_the_same_commit() -> Outcome {
    delivering("previews-reopened", None, None, async |delivery| {
        let number = 7;
        let head = delivery.push("seven", "seven")?;
        let open = async || {
            delivery.states(number, [(&head, Some(REPOSITORY), json!({}))]);
            delivery.delivered(PULL, Some(number)).await
        };
        open().await?;
        let original = delivery.served().await?;
        delivery.states(number, [(&head, Some(REPOSITORY), json!({ "state": "closed" }))]);
        let (fetched, response) = oneshot::channel();
        *delivery.hold.lock() = Some(HeldPull { path: format!("/repositories/{REPOSITORY}/pulls/{number}"), fetched });
        let mut drift = delivery.command("schedule", None)?.spawn()?;
        let release = tokio::select! {
            intercepted = timeout(WITHIN, response) => intercepted??,
            ended = drift.wait() => return Err(format!("drift ended before fetching the closed pull request: {}", ended?).into()),
        };

        delivery.delivered(PULL, Some(number)).await?;
        assert_eq!(delivery.served().await?, BTreeMap::new());
        open().await?;
        let replacement = delivery.served().await?;
        assert_ne!(replacement, original);
        assert_eq!(replacement.values().map(|(_, page)| page.as_deref()).collect::<Vec<_>>(), [Some("seven"); 2]);

        delivery.trial.written();
        release.send(()).map_err(|()| "the scheduled delivery abandoned the held pull response")?;
        let Output { status, stderr, .. } = timeout(WITHIN, drift.wait_with_output()).await??;
        assert_eq!((ExitCode::try_from(status).ok(), delivery.trial.written(), delivery.served().await?), (Some(ExitCode::TempFail), Vec::new(), replacement), "{}", String::from_utf8_lossy(&stderr));
        Ok(())
    })
}

#[test]
fn the_schedule_fails_where_production_differs_from_its_source_and_changes_nothing() -> Result<(), Box<dyn Error>> {
    delivering("previews-drift", None, None, async |delivery| {
        let process = "app:web/process:serve".parse::<Address>()?;
        let refused = async |held: &mut Delivery<'_>, change: &str, withheld: Option<&str>| {
            let served = held.served().await?;
            held.trial.written();
            let mut looking = held.command("schedule", None)?;
            withheld.into_iter().for_each(|variable| _ = looking.env_remove(variable));
            let Output { status, stdout, stderr } = timeout(WITHIN, looking.output()).await??;
            let told = String::from_utf8(stderr)?;
            let status = ExitCode::try_from(status).map_err(|status| format!("{change}: {status}\n{told}"))?;
            let report = read::<drift::Report>(&stdout).map_err(|error| format!("{change}: {error}\n{told}"))?;
            let want = match withheld {
                Some(_) => {
                    assert!(!report.unread.is_empty(), "{report}");
                    ExitCode::Unavailable
                }
                None => {
                    assert!(report.unread.is_empty() && report.differences.iter().any(|difference| difference.address == process), "{report}");
                    ExitCode::DataErr
                }
            };
            assert_eq!((status, held.trial.written(), held.served().await?), (want, Vec::new(), served), "{change}: {told}\n{report}");
            Ok::<_, Box<dyn Error>>(())
        };
        delivery.delivered("push", None).await?;
        delivery.delivered("schedule", None).await?;
        refused(delivery, "a machine that cannot be read", Some("ZIRBANA_MACHINE_WEB_KEY")).await?;
        let (serving, _) = delivery.served().await?.into_values().next().ok_or("production serves")?;
        delivery.trial.machine.docker.remove(&serving).await?;
        refused(delivery, "a container that is gone", None).await?;

        let (author, shop) = (delivery.trial.machine.author.path(), delivery.hosts.repository("acme/shop"));
        git(author, &["init", "--quiet"])?;
        fs_err::create_dir(author.join("public"))?;
        fs_err::copy(shop.join("backend.ts"), author.join("backend.ts"))?;
        for page in ["from a laptop", "main"] {
            fs_err::write(delivery.trial.machine.author.path().join("public/index.html"), page)?;
            let applying = delivery.trial.machine.engine(&["apply", "--json", "production"]).output();
            succeeded(timeout(WITHIN, applying).await??)?;
            match page {
                "main" => delivery.delivered("schedule", None).await?,
                _ => refused(delivery, "another page", None).await?,
            }
        }
        Ok(())
    })
}

#[test]
fn a_preview_whose_machine_cannot_be_read_fails_with_its_plan() -> Result<(), Box<dyn Error>> {
    #[derive(Deserialize)]
    struct Plan {
        drift: drift::Report,
    }

    delivering("previews-partial", None, None, async |delivery| {
        delivery.states(7, [(&delivery.push("seven", "seven")?, Some(REPOSITORY), json!({}))]);
        let mut staging = delivery.command(PULL, Some(7))?;
        staging.env_remove("ZIRBANA_MACHINE_EDGE_KEY");
        let Output { status, stdout, stderr } = timeout(WITHIN, staging.output()).await??;
        let told = String::from_utf8(stderr)?;
        let Plan { drift } = read(&stdout).map_err(|error| format!("{status} without a plan, {error}: {told}"))?;
        let machine = "machine:edge".parse::<Address>()?;
        let unread = drift.unread.iter().any(|failure| failure.address.as_ref() == Some(&machine));
        assert_eq!((ExitCode::try_from(status).ok(), unread, delivery.served().await?), (Some(ExitCode::Unavailable), true, BTreeMap::new()), "{drift}: {told}");
        Ok(())
    })
}

#[test]
fn a_pull_request_from_elsewhere_gets_no_preview_and_a_moving_head_gets_its_last() -> Result<(), Box<dyn Error>> {
    delivering("previews-refused", None, None, async |delivery| {
        let (first, second) = (delivery.push("next", "first")?, delivery.push("next", "second")?);
        let opened = Timestamp::now() - SignedDuration::from_hours(24 * 7);
        delivery.states(1, [(&first, Some(REPOSITORY + 1), json!({}))]);
        delivery.states(2, [(&first, None, json!({}))]);
        delivery.states(3, [(&first, Some(REPOSITORY), json!({ "base": { "ref": "next", "sha": second, "repo": { "id": REPOSITORY } } }))]);
        delivery.states(4, [(&first, Some(REPOSITORY), json!({ "created_at": opened }))]);
        delivery.states(5, [(&first, Some(REPOSITORY), json!({})), (&second, Some(REPOSITORY), json!({}))]);
        for (number, kind) in [(1, "of a fork"), (2, "of a fork that is gone"), (3, "for another branch"), (4, "older than a preview lives")] {
            delivery.delivered(PULL, Some(number)).await?;
            assert_eq!((delivery.trial.written(), delivery.served().await?), (Vec::new(), BTreeMap::new()), "a pull request {kind}");
        }
        delivery.delivered(PULL, Some(5)).await?;
        assert_eq!(delivery.pages(Some(5)).await?, vec!["second".to_owned(); 2], "a pull request whose head moved while delivery prepared it");
        Ok(())
    })
}

#[test]
fn a_delivery_that_was_killed_is_finished_by_the_next_one() -> Result<(), Box<dyn Error>> {
    delivering("previews-killed", None, None, async |delivery| {
        let starts = |method: &Method, uri: &Uri| *method == Method::POST && uri.path().contains("/containers/") && uri.path().ends_with("/start");
        let networks = async |held: &Delivery<'_>| {
            let networks = held.trial.machine.docker.api().list_networks(None::<ListNetworksOptions>).await?;
            Ok::<_, Box<dyn Error>>(networks.into_iter().filter_map(|network| network.name).filter(|name| name.contains(&held.backend)).collect::<Vec<_>>())
        };
        let head = delivery.push("next", "next")?;
        let open = [(head.as_str(), Some(REPOSITORY), json!({}))];
        let closed = [(head.as_str(), Some(REPOSITORY), json!({ "state": "closed" }))];
        delivery.states(7, open.clone());
        delivery.stopped_at(starts, 7).await?;
        assert_ne!(delivery.served().await?, BTreeMap::new(), "the killed delivery left containers");
        delivery.states(7, closed.clone());
        delivery.delivered(PULL, Some(7)).await?;
        assert_eq!(delivery.served().await?, BTreeMap::new(), "a close removes what a killed delivery began");

        delivery.states(7, open);
        delivery.stopped_at(starts, 7).await?;
        delivery.delivered(PULL, Some(7)).await?;
        assert_eq!((delivery.pages(Some(7)).await?, delivery.served().await?.len()), (vec!["next".to_owned(); 2], 2), "the next delivery finishes the preview");

        delivery.states(7, closed);
        delivery.stopped_at(|method, uri| *method == Method::DELETE && uri.path().contains("/containers/"), 7).await?;
        assert_ne!(delivery.served().await?, BTreeMap::new(), "the killed removal left containers");
        delivery.delivered(PULL, Some(7)).await?;
        assert_eq!((delivery.served().await?, networks(delivery).await?), (BTreeMap::new(), Vec::new()), "the next delivery finishes the removal");
        delivery.trial.written();
        delivery.delivered(PULL, Some(7)).await?;
        assert_eq!(delivery.trial.written(), Vec::<(Method, Uri)>::new(), "nothing is left to remove");
        Ok(())
    })
}

#[test]
fn a_closed_preview_takes_its_protected_data_with_it_and_names_each_volume() -> Result<(), Box<dyn Error>> {
    #[derive(Deserialize)]
    struct Removal {
        outcomes: Vec<report::Outcome>,
    }

    let ready = json!({ "exec": ["/static-web-server", "--version"] });
    let shop =
        json!({ "id": "app:shop", "source": { "files": { "folder": "shop" } }, "resources": { "db": { "postgres": { "protect": true } } }, "processes": { "serve": { "keep": { "ready": ready } } } });
    delivering("previews-data", Some(shop), None, async |delivery| {
        committed(&delivery.hosts.repository("acme/shop"), &[("shop/index.html", "shop")], &[])?;
        delivery.delivered("push", None).await?;
        let production = delivery.volumes().await?;
        let head = delivery.push("next", "next")?;
        delivery.states(7, [(&head, Some(REPOSITORY), json!({}))]);
        delivery.delivered(PULL, Some(7)).await?;
        let made = &delivery.volumes().await? - &production;
        let volume = made.first().ok_or("the preview stores nothing")?;
        let settlement = |bytes: &[u8]| {
            let removal = read::<Removal>(bytes)?;
            Ok::<_, Box<dyn Error>>(removal.outcomes.into_iter().find_map(|outcome| match outcome.target {
                Target::Volume { name, .. } if name == *volume => Some(outcome.settlement),
                _ => None,
            }))
        };

        let (docker, reader) = (delivery.trial.machine.docker.clone(), format!("{}-reader", delivery.backend));
        own(&docker, &[Object::Named(&reader)])?;
        let image = docker.api().inspect_container(volume, None).await?.image;
        let mounts = Some(vec![Mount { typ: Some(MountType::VOLUME), source: Some(volume.clone()), target: Some("/held".to_owned()), ..Mount::default() }]);
        let body = ContainerCreateBody { image, host_config: Some(HostConfig { mounts, ..HostConfig::default() }), ..ContainerCreateBody::default() };
        docker.api().create_container(Some(CreateContainerOptions { name: Some(reader.clone()), ..CreateContainerOptions::default() }), body).await?;
        delivery.states(7, [(&head, Some(REPOSITORY), json!({ "state": "closed" }))]);
        let Output { status, stdout, .. } = delivery.run(PULL, Some(7)).await?;
        assert_matches!((status.success(), settlement(&stdout)?), (false, Some(Settlement::Unavailable(_))));
        assert_eq!((&delivery.volumes().await? - &production, delivery.images(7).await?), (BTreeSet::from([volume.clone()]), Vec::new()), "that volume alone stays");

        docker.remove(&reader).await?;
        delivery.stopped_at(|method, uri| *method == Method::DELETE && uri.path().contains("/volumes/"), 7).await?;
        let removed = succeeded(delivery.run(PULL, Some(7)).await?)?;
        assert_eq!(settlement(removed.as_bytes())?, Some(Settlement::Removed));
        assert_eq!(delivery.volumes().await?, production, "production keeps what it stores");
        Ok(())
    })
}

#[test]
fn a_preview_runs_on_under_the_next_name_of_its_production_and_ends_with_its_pull_request() -> Result<(), Box<dyn Error>> {
    delivering("previews-renamed", None, None, async |delivery| {
        let under = async |production: &str, event: &str, number: Option<u64>| {
            succeeded(timeout(WITHIN, delivery.command(event, number)?.env("ZIRBANA_DELIVERY_ENVIRONMENT", production).output()).await??)?;
            delivery.served().await
        };
        let environments = |served: &Served| served.keys().filter_map(|unit| Some(unit.split_once('/')?.0.to_owned())).collect::<BTreeSet<_>>();
        let (first, second) = (delivery.push("first", "first")?, delivery.push("second", "second")?);
        delivery.states(7, [(&first, Some(REPOSITORY), json!({}))]);
        delivery.delivered(PULL, Some(7)).await?;
        let begun = delivery.served().await?;
        assert_eq!(delivery.pages(Some(7)).await?, vec!["first".to_owned(); 2]);

        delivery.states(7, [(&first, Some(REPOSITORY), json!({ "state": "closed" }))]);
        assert_eq!(under("staging", "schedule", None).await?, begun, "a delivery beside the one of the preview");

        let shop = delivery.hosts.repository("acme/shop");
        git(&shop, &["checkout", "--quiet", "main"])?;
        let renamed = fs_err::read_to_string(shop.join("backend.ts"))?.replace("environment:production", "environment:live");
        committed(&shop, &[("backend.ts", &renamed)], &[])?;
        delivery.states(7, [(&second, Some(REPOSITORY), json!({}))]);
        assert_eq!(under("live", "schedule", None).await?, begun, "the schedule after the rename");
        let updated = under("live", PULL, Some(7)).await?;
        assert_eq!((delivery.pages(Some(7)).await?, environments(&updated)), (vec!["second".to_owned(); 2], environments(&begun)), "the next commit after the rename");

        delivery.states(7, [(&second, Some(REPOSITORY), json!({ "state": "closed" }))]);
        assert_eq!(under("live", "schedule", None).await?, BTreeMap::new(), "the pull request is closed");
        Ok(())
    })
}

#[test]
fn a_preview_that_cannot_use_the_proxy_of_the_others_leaves_it() -> Outcome {
    delivering("previews-joined", None, Some("app:web/process:serve"), async |delivery| {
        let docker = &delivery.trial.machine.docker;
        let seven = delivery.push("seven", "seven")?;
        delivery.states(7, [(&seven, Some(REPOSITORY), json!({}))]);
        delivery.delivered(PULL, Some(7)).await?;
        let served = delivery.served().await?;
        let (proxy, _) = served.iter().find_map(|(unit, container)| unit.starts_with("preview.ingress/").then_some(container)).ok_or_else(|| format!("no proxy serves the preview: {served:?}"))?;
        let networks = async || -> Outcome<BTreeSet<String>> {
            let settings = docker.container(proxy).await?.and_then(|container| container.network_settings);
            Ok(settings.and_then(|settings| settings.networks).into_iter().flatten().map(|(name, _)| name).collect())
        };
        let joined = networks().await?;

        zirbana_docker_tests::docker(&["exec", proxy, "sh", "-c", "mv \"$(command -v wget)\" /wget"], "")?;
        let eight = delivery.push("eight", "eight")?;
        delivery.states(8, [(&eight, Some(REPOSITORY), json!({}))]);
        let failed = timeout(2 * WITHIN, delivery.command(PULL, Some(8))?.output()).await??;
        assert_eq!((failed.status.success(), networks().await?), (false, joined), "a proxy that does not answer cannot serve another preview: {failed:?}");
        Ok(())
    })
}

#[test]
fn a_preview_stays_online_when_the_proxy_drops_the_name_a_killed_delivery_was_publishing() -> Outcome {
    delivering("previews-named", None, Some("app:web/process:serve"), async |delivery| {
        let names = delivery.names.ok_or("the routed preview needs DNS")?;
        let seven = delivery.push("seven", "seven")?;
        delivery.states(7, [(&seven, Some(REPOSITORY), json!({}))]);
        delivery.delivered(PULL, Some(7)).await?;
        let original = delivery.served().await?;
        let records = names.records().await;
        let [record] = records.as_array().ok_or_else(|| format!("expected one published preview, got {records:?}"))?;
        let kept = text(record, "name");

        let eight = delivery.push("eight", "eight")?;
        delivery.states(8, [(&eight, Some(REPOSITORY), json!({}))]);
        delivery.lost_reply(&mut delivery.command(PULL, Some(8))?).await?;
        let published = names.records().await;
        let other = published.iter().filter(|row| text(row, "name") != kept).exactly_one().map_err(|_| format!("expected one other preview, got {published:?}"))?;
        let interrupted = text(other, "name");
        let address = delivery.trial.machine.private.parse::<Ipv4Addr>()?;
        let answers = published.iter().map(|row| text(row, "content").parse::<Ipv4Addr>().map(|ip| (text(row, "type"), is_proxied(row), ip)));
        assert_eq!(answers.collect::<Result<Vec<_>, _>>()?, [("A", false, address); 2], "{published:?}");
        let proxy = SocketAddr::from((address, Ingress::HTTP_PORT));
        let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(WITHIN).resolve(kept, proxy).resolve(interrupted, proxy).build()?;
        let visit = async |name: &str| client.get(format!("http://{name}/")).send().await;
        let page = async |name: &str| {
            let response = visit(name).await?;
            assert_eq!(response.status(), StatusCode::OK, "{name} at {proxy}");
            response.text().await
        };
        let (first, second) = tokio::join!(page(kept), page(interrupted));
        assert_eq!((first?.as_str(), second?.as_str()), ("seven", "eight"), "{kept} and {interrupted} at {proxy}");

        let close = async |number, head: &str| {
            delivery.states(number, [(head, Some(REPOSITORY), json!({ "state": "closed" }))]);
            delivery.delivered(PULL, Some(number)).await
        };
        close(8, &eight).await?;
        assert_eq!((page(kept).await?.as_str(), visit(interrupted).await?.status()), ("seven", StatusCode::NOT_FOUND));
        assert_eq!((names.records().await, delivery.served().await?), (records, original));

        close(7, &seven).await?;
        assert_eq!((names.records().await, delivery.served().await?), (Vec::new(), BTreeMap::new()), "the name of the closed preview and what served it");
        Ok(())
    })
}

#[test]
fn a_preview_starts_once_with_the_sanitized_rows_of_production_and_repeats_none_of_its_payments() -> Outcome {
    const CUSTOMERS: &str = "SELECT id, email, tier FROM customers";
    const PAYMENTS: &str = "SELECT count(*) FROM jobs.job";
    let resources = json!({ "db": { "postgres": { "structure": "./sql", "copies": { "sanitize": "./sanitize" } } }, "payments": { "queue": { "retention": "3d" } } });
    let ready = json!({ "exec": ["/static-web-server", "--version"] });
    let shop = json!({ "id": "app:shop", "source": { "files": { "folder": "shop" } }, "resources": resources, "processes": { "serve": { "keep": { "ready": ready } } } });
    delivering("previews-copied", Some(shop), None, async |delivery| {
        let (_storage, endpoint, [login, _]) = archive_store("archives", false).await?;
        let repository = delivery.hosts.repository("acme/shop");
        let declared = fs_err::read_to_string(repository.join("backend.ts"))?;
        let mut document = declared.trim_start_matches("export default ").trim_end().trim_end_matches(';').parse::<Value>()?;
        let production = document.pointer_mut("/environments/0").and_then(Value::as_object_mut).ok_or("a definition states production")?;
        production.insert("backup".to_owned(), json!({ "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } } }));
        let preview_policy = json!({ "environment": "environment:staging", "lifetime": "7d", "data": "environment:production" });
        let document = with(document, &json!({ "delivery": { "github.delivery": { "production": "environment:production", "preview": preview_policy } } }));
        let files = [
            ("backend.ts", format!("export default {document};\n")),
            ("shop/index.html", "shop".to_owned()),
            ("shop/sql/customers.sql", "CREATE TABLE customers (id bigint PRIMARY KEY, email text NOT NULL);\n".to_owned()),
            ("shop/sanitize/customers.sql", "UPDATE customers SET email = format('customer-%s@example.test', id);\n".to_owned()),
        ];
        let files = files.each_ref().map(|(path, contents)| (*path, contents.as_str()));
        committed(&repository, &files, &[])?;
        committed(delivery.trial.machine.author.path(), &files, &[])?;
        let deliver = async |event: &str, number: Option<u64>| succeeded(timeout(WITHIN, delivery.command(event, number)?.envs(login).output()).await??).map(drop);
        deliver("push", None).await?;
        delivery.query("production/", "INSERT INTO customers VALUES (1, 'ada@shop.example'); SELECT jobs.send('shop_payments', '{}')").await?;
        for sanitized in [None, Some("--sanitized")] {
            succeeded(timeout(WITHIN, delivery.trial.machine.engine(&["backup", "create", "--json", "production"]).args(sanitized).envs(login).output()).await??)?;
        }

        delivery.push("seven", "seven")?;
        let head = committed(&repository, &[("shop/sql/customers.sql", "CREATE TABLE customers (id bigint PRIMARY KEY, email text NOT NULL, tier text);\n")], &[])?;
        delivery.states(7, [(&head, Some(REPOSITORY), json!({}))]);
        deliver(PULL, Some(7)).await?;
        let loaded = [delivery.query(&preview(7), CUSTOMERS).await?, delivery.query(&preview(7), PAYMENTS).await?];
        assert_eq!(loaded, ["1|customer-1@example.test|", "0"], "customers with the column of the pull request, and jobs left to run");

        delivery.query(&preview(7), "UPDATE customers SET tier = 'gold'").await?;
        let head = committed(&repository, &[("public/index.html", "seven again")], &[])?;
        delivery.states(7, [(&head, Some(REPOSITORY), json!({}))]);
        deliver(PULL, Some(7)).await?;
        let pushed = (delivery.pages(Some(7)).await?, delivery.query(&preview(7), CUSTOMERS).await?);
        assert_eq!(pushed, (["shop", "seven again", "seven again"].map(str::to_owned).into(), "1|customer-1@example.test|gold".to_owned()), "pages and customers after a later push");
        let original = [delivery.query("production/", "SELECT email FROM customers").await?, delivery.query("production/", PAYMENTS).await?];
        assert_eq!(original, ["ada@shop.example", "1"], "production keeps its rows and its payment");
        Ok(())
    })
}
