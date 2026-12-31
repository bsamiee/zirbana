use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use bollard::models::ContainerSummaryStateEnum::RUNNING;
use fs_err::os::unix::fs::symlink;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use http::{Method, StatusCode, header};
use itertools::Itertools;
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::process::Command;
use url::Url;
use zirbana::errors::grouped;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Loss, Outcome, Request, Suppliers, online};
use zirbana_code_hosts::github::CommitState;
use zirbana_code_hosts::github::DeploymentState::{self, Error, Failure, InProgress, Inactive, Success};
use zirbana_code_hosts_tests::{CodeHosts, TOKEN, committed, git};
use zirbana_declarations::{
    App, Backend, Environment, HostIdentity, Machine, MachineConnection, PostgresCopies, Process, Ready, Unnamed, app, backups, cloudflare, dockerfile, entrance, environment, files, github, ingress,
    override_, place, postgres, queue, route,
};
use zirbana_deployment::host::ownership::{Component, NAMESPACE, labelled};
use zirbana_deployment::plan::drift;
use zirbana_deployment::releases;
use zirbana_deployment::requests::releases::Removed;
use zirbana_deployment::retirement::Applied;
use zirbana_deployment::retirement::report::{Settlement, Target};
use zirbana_docker::Label;
use zirbana_docker_tests::{Call, Network, Outage};
use zirbana_faults::{Fault, Pause};

use crate::support::checkout::module;
use crate::support::deployment::{Deployment, Plan, REGISTRIES, authorities};
use crate::support::names::{Destination, HOST, Names};
use crate::support::programs::{idle_container, kill_on_stop};
use crate::support::stores::bucket_of;
use crate::support::suppliers::text;
use crate::support::{BUSYBOX, Invocation, Running, Variant, WITHIN, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const REPOSITORY: u64 = 1_296_269;

const SHOP: &str = "repositories/1296269";

const PAGE: &str = "public/index.html";

const RUN: [u64; 2] = [173, 1];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
enum Event {
    Push,
    MergeGroup,
    Schedule,
    #[strum(serialize = "pull_request_target")]
    Pull(u64),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Served {
    environment: String,
    shows: String,
    image: String,
    id: String,
}

#[derive(derive_more::Deref)]
struct Shop<'run> {
    #[deref]
    deployment: Deployment,
    hosts: CodeHosts,
    internet: &'run Internet,
    opened: Timestamp,
}

impl Shop<'_> {
    // --- [REPOSITORY]

    fn staged(&self, production: &str) -> Backend {
        let [web] = &self.machines;
        self.backend().apps(page()).environments([paged(production, &web.handle()), paged("staging", &web.called("edge"))])
    }

    fn merge(&self, backend: &Backend, files: &[(&str, &str)]) -> Outcome<String> { committed(self.root.path(), &[files, &[("backend.ts", module(&backend.document()?).as_str())]].concat(), &[]) }

    fn push(&self, branch: &str, files: &[(&str, &str)]) -> Outcome<String> {
        let (repository, definition) = (self.root.path(), ("backend.ts", "throw new Error(\"a pull request states no definition\");\n"));
        git(repository, &["checkout", "--quiet", "-B", branch, "main"])?;
        let head = committed(repository, &[&[definition][..], files].concat(), &[])?;
        git(repository, &["checkout", "--quiet", "main"])?;
        Ok(head)
    }

    // --- [GITHUB]

    fn stock(&self, place: &str, stated: &Value) { self.hosts.github.change(|objects| objects.stock(&format!("{SHOP}/{place}"), stated)); }

    fn opens(&self, number: u64, files: &[(&str, &str)]) -> Outcome<String> {
        let head = self.push(&format!("pull-{number}"), files)?;
        self.stock(&format!("pulls/{number}"), &json!({ "created_at": self.opened, "head": { "sha": head } }));
        Ok(head)
    }

    fn edits(&self, number: u64, stated: &Value) { self.hosts.github.change(|objects| _ = objects.edit(&format!("{SHOP}/pulls/{number}"), stated)); }

    fn closes(&self, number: u64) { self.edits(number, &json!({ "state": "closed", "closed_at": self.opened })); }

    fn history(&self, collection: &str) -> Vec<Value> { self.hosts.github.change(|objects| objects.history(&format!("{SHOP}/{collection}")).into_iter().cloned().collect()) }

    fn states<T: DeserializeOwned>(&self, subject: &str) -> Outcome<Vec<T>> {
        Ok(self.history(&format!("{subject}/statuses")).iter().map(|status| serde_path_to_error::deserialize(&status["state"])).collect::<Result<_, _>>()?)
    }

    fn deployed(&self) -> Outcome<Vec<Vec<DeploymentState>>> { self.history("deployments").iter().map(|deployment| self.states(&format!("deployments/{}", deployment["id"]))).collect() }

    // --- [JOBS]

    fn file(&self, kind: &str, [run, attempt]: [u64; 2]) -> PathBuf { self.path(&format!("{kind}-{run}-{attempt}")) }

    fn job(&self, event: Event, run: [u64; 2]) -> Outcome<Command> {
        let ([id, attempt], number) = (run, if let Event::Pull(number) = event { Some(number) } else { None });
        let payload = self.path(&format!("event-{}", number.unwrap_or_default()));
        let pull = number.and_then(|number| self.hosts.github.change(|objects| objects.get(&format!("{SHOP}/pulls/{number}")).cloned()));
        fs_err::write(&payload, json!({ "number": number, "pull_request": pull, "commits": [], "merge_group": { "base_ref": "refs/heads/main" } }).to_string())?;
        let mut command = self.elsewhere(&["delivery"]);
        command
            .envs([("GITHUB_ACTIONS", "true"), ("GITHUB_SERVER_URL", "https://github.com"), ("GITHUB_REPOSITORY", "acme/shop"), ("GITHUB_EVENT_NAME", event.into()), ("GITHUB_REF", "refs/heads/main")])
            .envs([("ZIRBANA_DELIVERY_ENVIRONMENT", "production"), ("ZIRBANA_DELIVERY_PREVIEW", "staging"), ("ZIRBANA_DELIVERY_PREVIEW_FOR", "7d")])
            .envs([("GITHUB_REPOSITORY_ID", REPOSITORY), ("GITHUB_RUN_ID", id), ("GITHUB_RUN_ATTEMPT", attempt)].map(|(name, id)| (name, id.to_string())))
            .envs([("GITHUB_EVENT_PATH", payload), ("GITHUB_STEP_SUMMARY", self.file("summary", run)), ("GITHUB_OUTPUT", self.file("outputs", run)), ("TMPDIR", self.runner.path().to_owned())])
            .env("GITHUB_SHA", git(self.root.path(), &["rev-parse", "main"])?);
        Ok(command)
    }

    async fn delivered<const JOBS: usize>(&self, events: [Event; JOBS]) -> Outcome { join_all(events.map(async |event| self.job(event, RUN)?.text().await.map(drop))).await.into_iter().collect() }

    async fn planned(&self, event: Event, run: [u64; 2], stage: &[(&str, &str)]) -> Outcome<Command> {
        self.job(event, run)?.envs(stage.iter().copied()).arg("plan").text().await?;
        let mut deploy = self.job(event, run)?;
        deploy.envs(stage.iter().copied()).env("ZIRBANA_DELIVERY_PLAN_BASIS", self.output(run, "basis")?);
        Ok(deploy)
    }

    fn output(&self, run: [u64; 2], name: &str) -> Outcome<String> {
        let outputs = fs_err::read_to_string(self.file("outputs", run))?;
        let latest = outputs.rsplit_once(&format!("{name}<<EOF\n")).and_then(|(_, rest)| rest.split_once("\nEOF\n"));
        Ok(latest.map(|(value, _)| value.to_owned()).ok_or_else(|| format!("the job did not write its {name}: {outputs}"))?)
    }

    async fn reported(&self) -> Outcome { self.job(Event::Schedule, RUN)?.arg("report").env_remove("ZIRBANA_MACHINE_WEB_KEY").env_remove("ZIRBANA_MACHINE_EDGE_KEY").text().await.map(drop) }

    // --- [INTERRUPTIONS]

    async fn paused<T>(&self, job: &mut Command, reads: fn(&Request<Bytes>) -> bool, read: usize, meanwhile: impl AsyncFnOnce() -> Outcome<T>) -> Outcome<(Running, T)> {
        let pause = Pause::after(read);
        let point = Arc::clone(&pause.point);
        let overlapping = async {
            let mut running = job.start()?;
            let paused = running.paused(pause).await?;
            let changed = meanwhile().await?;
            paused.resume();
            Outcome::Ok((running, changed))
        };
        self.internet.losing_those(reads, &point, Loss::Closed, Box::pin(overlapping)).await
    }

    async fn dies_after(&self, job: &mut Command, accepted: fn(&Request<Bytes>) -> bool) -> Outcome {
        let point = Fault::CrashAfter.at(0);
        self.internet.losing_those(accepted, &point, Loss::Closed, job.start()?.dies_at(&point)).await
    }

    // --- [OBSERVATIONS]

    async fn served(&self) -> Outcome<BTreeSet<Served>> {
        let ([web], prefix) = (&self.machines, format!("{}.", self.backend));
        let listed = web.docker.containers(HashMap::new()).await?.into_iter().filter_map(|held| {
            let (environment, component) = (labelled(held.labels.as_ref(), Label::Project)?.strip_prefix(&prefix)?.to_owned(), Component::read(held.labels.as_ref())?);
            Some((held.state, Served { environment, shows: Address::from(&component).to_string(), image: held.image?, id: held.id? }))
        });
        let reading = stream::iter(listed).then(async |(state, served)| {
            let page = match state {
                Some(RUNNING) => web.docker.read_file(&served.id, "/public/index.html").await?,
                _ => None,
            };
            Outcome::Ok(Served { shows: page.map(String::from_utf8).transpose()?.unwrap_or(served.shows), ..served })
        });
        reading.try_collect().await
    }

    fn listed(&self, objects: &[&str]) -> Outcome<BTreeSet<String>> {
        let [web] = &self.machines;
        Ok(web.exec(&[&["docker"], objects].concat())?.lines().map(str::to_owned).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn pages<'served>(served: impl IntoIterator<Item = &'served Served>) -> BTreeMap<&'served str, Vec<&'served str>> {
    grouped(served.into_iter().map(|copy| (copy.environment.rsplit_once('-').map_or(copy.environment.as_str(), |(name, _)| name), [copy.shows.as_str()])))
}

fn exchanged<'served>(before: &'served BTreeSet<Served>, after: &'served BTreeSet<Served>) -> [BTreeMap<&'served str, Vec<&'served str>>; 2] {
    [pages(before.difference(after)), pages(after.difference(before))]
}

fn unread(drift: &drift::Report) -> BTreeSet<String> { drift.unread.iter().filter_map(|unread| unread.address.as_ref()).map(Address::to_string).collect() }

fn asks(request: &Request<Bytes>, method: &Method, part: &str) -> bool { request.method() == method && request.uri().path().contains(part) }

// --- [FIXTURES] ------------------------------------------------------------------------

fn page() -> App { app("web", files("public")) }

fn paged(name: &str, machine: &Machine) -> Environment { environment(name).machines(machine).place(place(page()).on(machine).replicas(2)) }

fn delivering(names: Option<&Names>, booting: impl Future<Output = Outcome<Deployment>>, run: impl AsyncFnOnce(Shop<'_>) -> Outcome) -> Outcome {
    let (folder, known) = (TempDir::new()?, fs_err::read(authorities())?);
    let hosts = CodeHosts::new(folder.path(), |objects| objects.stock(SHOP, &json!({ "private": true })));
    let zones: Box<dyn Cloud> = match names {
        Some(names) => Box::new(names.clone()),
        None => Box::new(hosts.clone()),
    };
    online(Suppliers([("api.cloudflare.com", zones), ("", Box::new(hosts.clone()))]), async |internet| {
        let mut deployment = booting.await?;
        names.map(|names| deployment.author.resolve_through(names.resolver())).transpose()?;
        let (repository, trusted) = (hosts.repository("acme/shop"), deployment.path("authorities.pem"));
        fs_err::create_dir_all(repository.with_file_name(""))?;
        symlink(deployment.root.path(), repository)?;
        fs_err::write(&trusted, [known, fs_err::read(authorities())?].join(&b'\n'))?;
        let trusted = trusted.display().to_string();
        let credentials = [("SSL_CERT_FILE", trusted.as_str()), ("GIT_SSL_CAINFO", trusted.as_str()), ("NO_PROXY", REGISTRIES), ("CLOUDFLARE_API_TOKEN", "token"), ("GITHUB_TOKEN", TOKEN)];
        run(Shop { deployment: deployment.with_credentials(credentials), hosts, internet, opened: Timestamp::now() }).await
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_preview_follows_its_pull_request_beside_production_from_the_moment_their_machine_answers_until_it_is_merged() -> Outcome {
    delivering(None, Deployment::start("previews"), async |shop| {
        let [web] = &shop.machines;
        let impatient = MachineConnection::new().host(HostIdentity::host_key(&web.host_key)).timeout("3s");
        let [production, staging] = [("production", "web"), ("staging", "edge")].map(|(name, machine)| paged(name, &web.called(machine).connection(&impatient)));
        shop.merge(&shop.backend().apps(page()).environments([&production, &staging]), &[(PAGE, "main")])?;
        [(1, "elsewhere"), (7, "seven"), (8, "eight")].into_iter().try_for_each(|(number, page)| shop.opens(number, &[(PAGE, page)]).map(drop))?;
        shop.edits(1, &json!({ "head": { "repo": { "id": REPOSITORY + 1 } } }));

        let outage = web.interrupt(Outage::Partition(vec![shop.network.gateway().into()])).await?;
        let silent = [(Event::Push, "machine:web"), (Event::Pull(7), "machine:edge")].map(async |(event, machine)| -> Outcome {
            let (exit, Variant { value: Variant { value: Plan { drift, .. } } }) = shop.job(event, RUN)?.answered().await?;
            assert_eq!((exit, unread(&drift).contains(machine)), (ExitCode::Unavailable, true), "{machine} does not answer: {drift:?}");
            Ok(())
        });
        join_all(silent).await.into_iter().collect::<Outcome>()?;
        outage.end().await?;

        shop.delivered([Event::Push, Event::Pull(1), Event::Pull(7), Event::Pull(8)]).await?;
        let first = shop.served().await?;
        let expected = [("preview.pr-7", vec!["seven"; 2]), ("preview.pr-8", vec!["eight"; 2]), ("production", vec!["main"; 2])];
        assert_eq!(pages(&first), expected.into(), "a pull request from elsewhere gets no preview");

        shop.opens(7, &[(PAGE, "draft")])?;
        let pushing = async || shop.opens(7, &[(PAGE, "seven again")]);
        let (overtaken, _) = shop.paused(&mut shop.job(Event::Pull(7), RUN)?, |request| asks(request, &Method::GET, "/pulls/"), 1, pushing).await?;
        let told = overtaken.refused(ExitCode::TempFail).await?;
        assert_eq!(shop.served().await?, first, "a push during the delivery: {told}");
        shop.delivered([Event::Pull(7)]).await?;
        assert_eq!(exchanged(&first, &shop.served().await?), ["seven", "seven again"].map(|page| [("preview.pr-7", vec![page; 2])].into()));

        let own = format!("{}:kept", shop.backend);
        let images = |number: u64| shop.listed(&["images", "--quiet", "--no-trunc", &format!("--filter=reference={NAMESPACE}/{}.preview.pr-{number}-*/*", shop.backend)]);
        web.docker.tag_image(images(7)?.first().ok_or("the preview has no image")?, &own).await?;
        shop.merge(&shop.backend().apps(page()).environments(&production), &[(PAGE, "seven again")])?;
        shop.closes(7);
        shop.delivered([Event::Pull(7), Event::Push]).await?;
        let expected = [("preview.pr-8", vec!["eight"; 2]), ("production", vec!["seven again"; 2])];
        assert_eq!(pages(&shop.served().await?), expected.into(), "a merge that also takes the template of the previews out of the definition");
        let left = (images(7)?, images(8)?.len(), web.docker.image(&own, None).await?.is_some());
        assert_eq!(left, (BTreeSet::new(), 1, true), "images of the closed preview, of the open one and under a name somebody gave");
        Ok(())
    })
}

#[test]
fn a_preview_that_was_opened_again_outlives_a_schedule_that_began_before_and_the_name_of_its_production_and_ends_with_a_close_nobody_delivered() -> Outcome {
    delivering(None, Deployment::start("previews-schedule"), async |shop| {
        let after = async |production: &str, event: Event| -> Outcome<BTreeSet<Served>> {
            shop.job(event, RUN)?.env("ZIRBANA_DELIVERY_ENVIRONMENT", production).text().await?;
            shop.served().await
        };
        shop.merge(&shop.staged("production"), &[(PAGE, "main")])?;
        shop.opens(7, &[(PAGE, "first")])?;
        shop.delivered([Event::Pull(7)]).await?;

        shop.closes(7);
        let closed_and_reopened = async || {
            assert_eq!(after("production", Event::Pull(7)).await?, BTreeSet::new(), "the close takes the preview");
            shop.edits(7, &json!({ "state": "open", "closed_at": null }));
            after("production", Event::Pull(7)).await
        };
        let (late, reopened) = shop.paused(&mut shop.job(Event::Schedule, RUN)?, |request| asks(request, &Method::GET, "/pulls/"), 0, closed_and_reopened).await?;
        let told = late.refused(ExitCode::TempFail).await?;
        assert_eq!((pages(&reopened), &shop.served().await?), ([("preview.pr-7", vec!["first"; 2])].into(), &reopened), "a schedule that read the pull request before it was opened again: {told}");

        shop.closes(7);
        assert_eq!(after("staging", Event::Schedule).await?, reopened, "the schedule of another environment leaves it");
        shop.merge(&shop.staged("live"), &[])?;
        shop.opens(7, &[(PAGE, "second")])?;
        assert_eq!(after("live", Event::Schedule).await?, reopened, "the schedule after the rename leaves an open pull request its preview");
        let updated = after("live", Event::Pull(7)).await?;
        let names = |served: &BTreeSet<Served>| served.iter().map(|copy| copy.environment.clone()).collect_vec();
        assert_eq!((pages(&updated), names(&updated)), ([("preview.pr-7", vec!["second"; 2])].into(), names(&reopened)), "the next commit after the rename");
        shop.closes(7);
        assert_eq!(after("live", Event::Schedule).await?, BTreeSet::new(), "the close was never delivered");
        Ok(())
    })
}

#[test]
fn a_preview_job_that_dies_is_reported_once_it_ended_and_deployed_by_the_next_attempt_of_its_run() -> Outcome {
    delivering(None, Deployment::start("previews-died"), async |shop| {
        let ([web], definition) = (&shop.machines, shop.staged("production"));
        shop.merge(&definition, &[(PAGE, "main")])?;
        let seven = shop.opens(7, &[(PAGE, "seven")])?;
        let shown = || -> Outcome<_> { Ok((shop.states::<CommitState>(&format!("commits/{seven}"))?, shop.deployed()?)) };

        shop.dies_after(shop.job(Event::Pull(7), [173, 1])?.arg("plan"), |request| asks(request, &Method::POST, "/comments")).await?;
        let mut deploy = shop.planned(Event::Pull(7), [173, 2], &[]).await?;
        let [first, second] = [1, 2].try_map(|attempt| fs_err::read_to_string(shop.file("summary", [173, attempt])))?;
        let comments = shop.history("issues/7/comments").iter().map(|comment| text(comment, "body").to_owned()).collect_vec();
        assert_eq!((comments, second), (vec![first.clone()], first), "one comment holds the plan, and the summary of each attempt shows it");

        shop.dies_after(&mut deploy, |request| asks(request, &Method::POST, "/deployments")).await?;
        assert_eq!(shop.served().await?, BTreeSet::new(), "nothing runs before GitHub confirmed the deployment");
        web.killed(deploy.env("GITHUB_RUN_ATTEMPT", "3"), &Fault::CrashBefore.at(0), Call::is_start).await?;
        shop.stock("actions/runs/173", &json!({ "conclusion": null }));
        shop.reported().await?;
        assert_eq!(shown()?, (vec![CommitState::Pending], vec![vec![InProgress]]), "a job that GitHub still calls running");
        shop.stock("actions/runs/173", &json!({ "conclusion": "cancelled" }));
        shop.reported().await?;
        let ended = (vec![CommitState::Pending, CommitState::Error], vec![vec![InProgress, Error]]);
        assert_eq!(shown()?, ended, "a job that ended, with a release nobody goes on with");
        let again = deploy.env("GITHUB_RUN_ATTEMPT", "4").refused(ExitCode::DataErr).await?;
        assert_eq!(shown()?, ended, "the job alone deploys nothing again: {again}");

        shop.dies_after(&mut shop.planned(Event::Pull(7), [173, 5], &[]).await?, |request| asks(request, &Method::POST, "/statuses/")).await?;
        let serving = shop.served().await?;
        assert_eq!(pages(&serving), [("preview.pr-7", vec!["seven"; 2])].into());
        shop.reported().await?;
        let finished = (vec![CommitState::Pending, CommitState::Error, CommitState::Pending, CommitState::Success], vec![vec![InProgress, Error], vec![InProgress, Success]]);
        assert_eq!((shown()?, shop.served().await?), (finished, serving), "a job without a key of any machine reports what the whole run deployed, and deploys nothing");

        shop.opens(7, &[(PAGE, "seven again")])?;
        let deploying = web.hold(&mut shop.planned(Event::Pull(7), [174, 1], &[]).await?, Pause::after(0), Call::is_start).await?;
        shop.merge(&definition, &[("README.md", "another merge")])?;
        succeeded(deploying.ended(WITHIN).await?)?;
        let expected = [vec![InProgress, Error], vec![InProgress, Success, Inactive], vec![InProgress, Success]];
        assert_eq!(shop.deployed()?, expected, "production moves while the preview is applied, and the preview serves");
        Ok(())
    })
}

#[test]
fn github_and_the_schedule_tell_what_serves_production_from_what_its_commit_describes_and_from_what_became_of_its_job() -> Outcome {
    delivering(None, Deployment::start("promotions"), async |shop| {
        let ([web], beside, process) = (&shop.machines, idle_container("beside"), page().select("web").address());
        let production = paged("production", &web.handle());
        let [crowded, definition] = [production.clone().containers(&beside), production].map(|production| shop.backend().apps(page()).environments(production));
        let serves = async |shown: &[&str]| -> Outcome {
            assert_eq!(pages(&shop.served().await?), [("production", shown.to_vec())].into());
            Ok(())
        };
        let looked = async |schedule: &mut Command| -> Outcome<(ExitCode, BTreeSet<String>, bool)> {
            let (exit, Variant { value: drift }) = schedule.answered().await?;
            Ok((exit, unread(&drift), drift.differences.keys().any(|address| address.to_string() == process)))
        };
        shop.merge(&crowded, &[(PAGE, "main")])?;
        shop.delivered([Event::Push]).await?;
        let (exit, silent, _) = looked(shop.job(Event::Schedule, RUN)?.env_remove("ZIRBANA_MACHINE_WEB_KEY")).await?;
        assert_eq!((exit, silent.contains("machine:web")), (ExitCode::Unavailable, true), "a machine without its key: {silent:?}");
        web.docker.remove(&web.copy(page().address()).await?).await?;
        assert_eq!(looked(&mut shop.job(Event::Schedule, RUN)?).await?, (ExitCode::DataErr, BTreeSet::new(), true), "a copy that is gone");
        serves(&["container:beside", "main"]).await?;
        shop.write(PAGE, "from a laptop")?;
        shop.converge().await?;
        assert_eq!(looked(&mut shop.job(Event::Schedule, RUN)?).await?, (ExitCode::DataErr, BTreeSet::new(), true), "a page of another source");
        serves(&["container:beside", "from a laptop", "from a laptop"]).await?;

        let queued = shop.merge(&definition, &[(PAGE, "first")])?;
        [7, 8].into_iter().for_each(|number| shop.stock(&format!("commits/{queued}/pulls/{number}"), &json!({ "merged_at": shop.opened })));
        let (last, silence) = (web.copy(beside.address()).await?, Fault::Unreachable.at(0));
        let point = Arc::clone(&silence);
        let docker = web.intercept(&silence, move |call| point.is_reached() || matches!(call, Call::Stop { container } if *container == last))?;
        let (exit, Variant { value: Variant { value: applied } }) = shop.planned(Event::Push, [10, 1], &[]).await?.answered::<Variant<Variant<releases::Outcome>>>().await?;
        drop(docker);
        shop.reported().await?;
        let told = (exit == ExitCode::Ok, &applied.released, shop.deployed()?);
        assert_eq!(told, (false, &[literal!(Name, "web")].into(), vec![vec![InProgress, Failure]]), "a machine that falls silent once only an undeclared container is left to stop: {applied:?}");

        shop.merge(&definition, &[(PAGE, "second")])?;
        let mut second = shop.planned(Event::Push, [11, 1], &[]).await?;
        second.text().await?;
        let group = shop.push("gh-readonly-queue/main/pr-9", &[(PAGE, "queued"), ("backend.ts", &module(&definition.document()?))])?;
        shop.job(Event::MergeGroup, [9, 1])?.env("GITHUB_SHA", &group).text().await?;
        serves(&["second"; 2]).await?;
        assert!(fs_err::read_to_string(shop.file("summary", [9, 1]))?.contains(&group), "the job of a merge group shows the plan of the group");
        let commented = [7, 8, 9].map(|pull| shop.history(&format!("issues/{pull}/comments")).len());
        assert_eq!(
            (commented, shop.deployed()?),
            ([1, 1, 0], vec![vec![InProgress, Failure], vec![InProgress, Success]]),
            "each pull request of a push gets its plan, and a merge group is planned and nothing else"
        );

        shop.merge(&definition, &[(PAGE, "third")])?;
        let given_up = async || {
            shop.stock("actions/runs/12", &json!({ "conclusion": "cancelled" }));
            shop.reported().await?;
            assert_eq!(shop.deployed()?.last(), Some(&vec![InProgress, Error]), "GitHub gave the runner up");
            shop.reported().await
        };
        let (deploying, ()) = shop.paused(&mut shop.planned(Event::Push, [12, 1], &[]).await?, |request| asks(request, &Method::GET, "/git/ref/heads/"), 1, given_up).await?;
        deploying.text().await?;
        let again = second.env("GITHUB_RUN_ATTEMPT", "2").refused(ExitCode::DataErr).await?;
        serves(&["third"; 2]).await?;
        let expected = [vec![InProgress, Failure], vec![InProgress, Success, Inactive], vec![InProgress, Error, Success]];
        assert_eq!(shop.deployed()?, expected, "a release tells its own end after its record was forgotten, and a former promotion changes nothing: {again}");

        shop.engine(&["rollback", "production", "--apply"]).text().await?;
        shop.reported().await?;
        shop.reported().await?;
        serves(&["second"; 2]).await?;
        let expected = [vec![InProgress, Failure], vec![InProgress, Success, Inactive], vec![InProgress, Error, Success, Inactive], vec![Success]];
        assert_eq!(shop.deployed()?, expected, "a rollback ends the deployment of the version it took back and records one for the version that serves again");
        let commits = shop.history("deployments").iter().map(|deployment| text(deployment, "sha").to_owned()).collect_vec();
        assert_eq!(commits.last(), commits.get(1), "the newest deployment is of the commit that serves again: {commits:?}");
        Ok(())
    })
}

#[test]
fn production_gets_the_image_that_staging_completed_by_a_push_and_by_an_operator_with_settings_and_copies_of_its_own() -> Outcome {
    delivering(None, Deployment::start("pipeline"), async |shop| {
        let (deployment, registry) = shop.deployment.with_registry()?;
        let shop = Shop { deployment, ..shop };
        let [web] = &shop.machines;
        let site = app("web", dockerfile("Dockerfile")).settings("stage", "nowhere").processes("web", Process::new().keep(kill_on_stop().ready(Ready::tcp(8080))));
        let environments = [("staging", "edge", 1), ("production", "web", 2)].map(|(name, machine, copies)| {
            let (machine, stage) = (web.called(machine), override_(&site).settings("stage", format!("in-{name}")));
            environment(name).machines(&machine).registry(registry.repository(name)).place(place(&site).on(&machine).replicas(copies)).overrides(stage)
        });
        let definition = shop.backend().apps(&site).environments(&environments);
        let recipe = format!("FROM {BUSYBOX}\nCOPY public /public\nCMD [\"httpd\", \"-f\", \"-p\", \"8080\", \"-h\", \"/public\"]");
        let staging = [("ZIRBANA_DELIVERY_ENVIRONMENT", "staging")];
        let promoted = async |page: &str| -> Outcome {
            let serving = shop.served().await?;
            assert_eq!(pages(&serving), [("production", vec![page; 2]), ("staging", vec![page])].into());
            let image = serving.iter().map(|copy| &copy.image).all_equal_value().map_err(|_| format!("the environments run more than one image: {serving:?}"))?;
            let pulled = web.docker.image(image, None).await?.ok_or("the image that runs is gone")?.digests;
            let digest = pulled.iter().find_map(|name| Some(name.split_once('@')?.1)).ok_or("the image that runs has no digest")?;
            let held = [registry.holds("staging", digest).await?, registry.holds("production", digest).await?];
            assert_eq!(held, [true; 2], "each environment has the image in its own repository, although their one machine pulls it once: {pulled:?}");
            let variables = join_all(serving.iter().map(async |copy| -> Outcome<bool> { Ok(web.run(&copy.id, &["env"]).await?.contains(&format!("in-{}", copy.environment))) })).await;
            assert_eq!(variables.into_iter().collect::<Outcome<Vec<_>>>()?, [true; 3], "each copy has the setting of its environment");
            Ok(())
        };

        let tested = shop.merge(&definition, &[("Dockerfile", &recipe), (PAGE, "tested")])?;
        shop.planned(Event::Push, [20, 1], &staging).await?.text().await?;
        let refusal = shop.engine(&["promote", "production", "staging", "app:web"]).refused(ExitCode::DataErr).await?;
        assert!(refusal.contains("production has no completed release of it"), "{refusal}");
        let release = shop.output([20, 1], "release")?;
        let production = [("ZIRBANA_DELIVERY_FROM", "staging"), ("ZIRBANA_DELIVERY_RELEASE", release.as_str()), ("GITHUB_SHA", tested.as_str())];
        shop.merge(&definition, &[(PAGE, "newer")])?;
        shop.planned(Event::Push, [20, 1], &production).await?.text().await?;
        promoted("tested").await?;
        assert_eq!(shop.deployed()?, vec![vec![InProgress, Success]; 2], "GitHub shows a deployment in each environment");

        shop.planned(Event::Push, [21, 1], &staging).await?.text().await?;
        let late = shop.job(Event::Push, [20, 2])?.envs(production).arg("plan").refused(ExitCode::TempFail).await;
        late.map_err(|failure| format!("the former run promotes nothing that staging no longer runs: {failure}"))?;
        shop.engine(&["promote", "staging", "production", "--apply"]).text().await?;
        promoted("newer").await?;
        let ((), events) = web.changes(shop.converge()).await?;
        assert_eq!(events, [""; 0], "an apply of the tested files has nothing left to do");
        Ok(())
    })
}

#[test]
fn a_preview_that_dies_while_it_gets_its_name_leaves_the_others_online_and_a_removal_goes_on_once_github_answers() -> Outcome {
    let network = Network::create()?;
    let names = &Names::start(&network)?;
    delivering(Some(names), Deployment::over(network, "previews-named", ["web"]), async |shop| {
        let [web] = &shop.machines;
        let edge = web.called("edge");
        let public = paged("staging", &edge).zone(cloudflare::zone(HOST)).ingress(ingress(entrance(&edge, web.address().to_string()))).routes(route(page()));
        shop.merge(&shop.backend().apps(page()).environments([paged("production", &web.handle()), public]), &[(PAGE, "main")])?;
        shop.opens(7, &[(PAGE, "seven")])?;
        shop.planned(Event::Pull(7), RUN, &[]).await?.text().await?;
        let (serving, published) = (shop.served().await?, names.led());
        let (name, destinations) = published.iter().exactly_one().map_err(|led| format!("expected one published preview: {:?}", led.collect_vec()))?;
        assert_eq!(*destinations, Destination::of([web]), "where DNS leads {name}");
        let deployment = shop.history("deployments").pop().ok_or("GitHub holds no deployment")?;
        let link = shop.history(&format!("deployments/{}/statuses", deployment["id"])).last().map(|status| text(status, "environment_url").parse::<Url>()).transpose()?;
        assert_eq!(link.as_ref().and_then(Url::host_str), Some(name.as_str()), "GitHub links to the preview");

        shop.opens(8, &[(PAGE, "eight")])?;
        shop.dies_after(&mut shop.job(Event::Pull(8), RUN)?, |request| asks(request, &Method::POST, "/dns_records/batch")).await?;
        let both = names.led();
        let other = both.keys().find(|held| *held != name).ok_or_else(|| format!("expected a second preview: {both:?}"))?;
        let visited = join_all([name, other].map(|host| web.visit(host))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        assert_eq!(visited, ["seven", "eight"], "{name} and {other}");
        shop.closes(8);
        shop.delivered([Event::Pull(8)]).await?;
        let gone = web.visit(other).await.err().and_then(|refused| refused.status());
        assert_eq!((web.visit(name).await?.as_str(), gone), ("seven", Some(StatusCode::NOT_FOUND)), "{name} and {other} after the close of the second");
        assert_eq!((names.led(), &shop.served().await?), (published.clone(), &serving));

        shop.closes(7);
        web.killed(&mut shop.job(Event::Pull(7), RUN)?, &Fault::CrashBefore.at(0), Call::is_remove).await?;
        let remove = || shop.engine(&["preview", "remove", "production", text(&deployment, "environment")]);
        let asks_github = |request: &Request<Bytes>| request.headers().get(header::HOST).is_some_and(|host| host == "api.github.com");
        let (exit, partial) = shop.internet.losing_those(asks_github, &Fault::Unreachable.at(0), Loss::Denied, remove().answered::<Removed>()).await?;
        let removed = partial.outcomes.iter().filter_map(|outcome| match (&outcome.target, &outcome.settlement) {
            (Target::Container { id, .. }, Settlement::Removed) => Some(id),
            _ => None,
        });
        let copies = serving.iter().filter(|copy| copy.environment.starts_with("preview.pr-7-")).map(|copy| &copy.id).collect::<BTreeSet<_>>();
        assert_eq!((exit == ExitCode::Ok, partial.found, partial.pending, removed.collect()), (false, true, true, copies), "a removal while GitHub is unavailable: {partial:?}");
        let complete = remove().answer::<Removed>().await?;
        assert_eq!((complete.found, complete.pending, complete.outcomes), (true, false, Vec::new()));
        assert_eq!(shop.deployed()?, [[InProgress, Success, Inactive]]);

        let networks = format!("--filter=name={}", shop.backend);
        let left = &shop.listed(&["volume", "ls", "--quiet"])? | &shop.listed(&["network", "ls", "--quiet", &networks])?;
        assert_eq!((names.led(), shop.served().await?, left), (BTreeMap::new(), BTreeSet::new(), BTreeSet::new()), "names, containers, volumes and networks after the last preview");
        Ok(())
    })
}

#[test]
fn a_preview_starts_with_the_sanitized_rows_of_production_and_ends_with_its_data() -> Outcome {
    const CUSTOMERS: &str = "SELECT id, email, tier FROM customers";
    const PAYMENTS: &str = "SELECT count(*) FROM jobs.job";
    const RUNS_SCHEDULES: &str = "SELECT schedules_from < 'infinity' FROM jobs.installation";
    const TIERS: (&str, &str) = ("shop/sql/customers.sql", "CREATE TABLE customers (id bigint PRIMARY KEY, email text NOT NULL, tier text);\n");
    const FILES: [(&str, &str); 4] = [
        (PAGE, "main"),
        ("shop/index.html", "shop"),
        ("shop/sql/customers.sql", "CREATE TABLE customers (id bigint PRIMARY KEY, email text NOT NULL);\n"),
        ("shop/sanitize/customers.sql", "UPDATE customers SET email = format('customer-%s@example.test', id);\n"),
    ];
    delivering(None, Deployment::start("previews-data"), async |shop| {
        let (deployment, stored) = shop.deployment.with_archives().await?;
        let shop = Shop { deployment, ..shop };
        let [web] = &shop.machines;
        let database = postgres().structure("./sql").copies(PostgresCopies::new().sanitize("./sanitize")).protect(true);
        let selling = app("shop", files("shop")).resources("db", database).resources("payments", queue(Unnamed).keep("3d"));
        let (production, staging) = (paged("production", &web.handle()).backup(backups(bucket_of(&stored))), paged("staging", &web.called("edge")));
        let definition = |schedules: bool| {
            let policy = github::PreviewPolicy::new(&staging, "7d").data(&production).schedules(schedules);
            shop.backend().apps([&page(), &selling]).environments([&production, &staging]).delivery(github::delivery(&production).preview(policy))
        };
        let volumes = || shop.listed(&["volume", "ls", "--quiet"]);
        let preview = async |statement: &str| -> Outcome<String> {
            let served = shop.served().await?;
            let server = served
                .iter()
                .find(|copy| copy.environment.starts_with("preview.") && copy.shows == "instance:main-app-shop-db")
                .ok_or_else(|| format!("the preview has no database server: {served:?}"))?;
            Ok(web.run(&server.id, &["psql", "-U", "postgres", "-d", "shop_db", "-v", "ON_ERROR_STOP=1", "-XqAtc", statement]).await?.trim_end().to_owned())
        };
        shop.merge(&definition(true), &FILES)?;
        shop.delivered([Event::Push]).await?;
        web.query("shop_db", "INSERT INTO customers VALUES (1, 'ada@shop.example'); SELECT jobs.send('shop_payments', '{}')").await?;
        shop.back_up(&[]).await?;
        shop.back_up(&["--sanitized"]).await?;
        let kept = volumes()?;

        shop.opens(7, &[(PAGE, "seven"), TIERS])?;
        shop.delivered([Event::Pull(7)]).await?;
        assert_eq!([preview(CUSTOMERS).await?, preview(PAYMENTS).await?], ["1|customer-1@example.test|", "0"], "customers with the column of the pull request, and no payment that would run again");
        assert_eq!(preview(RUNS_SCHEDULES).await?, "t", "the policy asks for the schedules of queues from the first delivery on");

        preview("UPDATE customers SET tier = 'gold'").await?;
        let before = shop.served().await?;
        shop.merge(&definition(false), &[])?;
        shop.opens(7, &[(PAGE, "seven again"), TIERS])?;
        shop.delivered([Event::Pull(7)]).await?;
        let served = shop.served().await?;
        assert_eq!(
            exchanged(&before, &served),
            ["seven", "seven again"].map(|page| [("preview.pr-7", vec![page; 2])].into()),
            "a push that changes one app leaves the other and the database server alone"
        );
        assert_eq!(preview(CUSTOMERS).await?, "1|customer-1@example.test|gold", "the preview keeps its own rows");
        assert_eq!(preview(RUNS_SCHEDULES).await?, "f", "a changed policy counts with the very next push");

        let made = &volumes()? - &kept;
        let volume = made.first().ok_or("the preview stores nothing")?;
        let closing = async || -> Outcome<(ExitCode, Option<Settlement>)> {
            let (exit, Variant { value: Variant { value: Applied { outcomes, .. } } }) = shop.job(Event::Pull(7), RUN)?.answered().await?;
            let settled = outcomes.into_iter().find(|outcome| matches!(&outcome.target, Target::Volume { name, .. } if name == volume));
            Ok((exit, settled.map(|outcome| outcome.settlement)))
        };
        let image = &served.first().ok_or("nothing serves")?.image;
        let reader = web.exec(&["docker", "create", "--volume", &format!("{volume}:/held"), image, "true"])?;
        shop.closes(7);
        assert_matches!(closing().await?, (ExitCode::Unavailable, Some(Settlement::Unavailable(_))), "a volume that somebody reads");
        assert_eq!(&volumes()? - &kept, [volume.clone()].into(), "that volume alone stays");

        web.docker.remove(&reader).await?;
        web.killed(&mut shop.job(Event::Pull(7), RUN)?, &Fault::CrashBefore.at(0), Call::is_remove_volume).await?;
        assert_eq!(closing().await?, (ExitCode::Ok, Some(Settlement::Removed)));
        assert_eq!(volumes()?, kept, "production keeps what it stores");
        let original = [web.query("shop_db", "SELECT email FROM customers").await?, web.query("shop_db", PAYMENTS).await?];
        assert_eq!(original, ["ada@shop.example", "1"], "production keeps its rows and its payment");
        Ok(())
    })
}
