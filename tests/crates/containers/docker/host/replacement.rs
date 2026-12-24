use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use bollard::models::ContainerCreateBody;
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::containers::connections::probe_image;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::projects::replacement::{Handover, Member, Retention};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Host, Label, Namespace, Project};
use zirbana_docker_tests::{Object, own};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Trial {
    docker: Docker,
    project: Project,
}

impl Trial {
    async fn run(purpose: &str, case: impl AsyncFnOnce(&Self) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
        let docker = Docker::connect(Host::socket(Path::new(SYSTEM_SOCKET)))?;
        let trial = Self { docker, project: Project::new(Namespace::new("zirbana-docker-replacement"), format!("{purpose}-{}", std::process::id())) };
        own(None, &[Object::Labelled(&trial.project.namespace.key(Label::Project), &trial.project.to_string())])?;
        case(&trial).await
    }

    fn name(&self, name: &str) -> String { self.project.container_name(name) }

    fn spec(&self, name: &str, revision: &str, ready: bool) -> Result<ContainerSpec, Box<dyn Error>> {
        let body = ContainerCreateBody {
            entrypoint: Some(["sleep", "300"].map(str::to_owned).into()),
            env: Some(vec![format!("REVISION={revision}")]),
            stop_timeout: Some(1),
            ..ContainerCreateBody::default()
        };
        let check = Check::Command(NEVec::new(if ready { "true" } else { "false" }.to_owned()));
        let probe = Probe { check: Some(check), within: Duration::from_secs(5) };
        Ok(ContainerSpec { project: self.project.clone(), identity: self.name(name), name: self.name(name), image: probe_image()?, body, probe, drain: Duration::ZERO, .. })
    }

    async fn first(&self, name: &str) -> Result<String, Box<dyn Error>> { self.docker.converge(&self.spec(name, "first", true)?).await.map_err(shown) }

    async fn replace(&self, spec: ContainerSpec, predecessor: &str) -> Result<String, NEVec<DockerError>> {
        self.docker.replace(nev![Member { spec, predecessor: Some(predecessor.to_owned()), .. }]).await.map(|installed| installed.concat())
    }

    async fn held(&self) -> Result<BTreeMap<String, (String, bool)>, Box<dyn Error>> {
        let listed = self.docker.project_containers(&self.project).await?.into_iter().map(|held| {
            let running = held.state.is_some_and(|state| state.to_string() == "running");
            Some((held.names?.first()?.trim_start_matches('/').to_owned(), (held.id?, running)))
        });
        listed.collect::<Option<_>>().ok_or_else(|| "Docker lists a container without its name or ID".into())
    }
}

fn shown(failures: impl Into<Vec<DockerError>>) -> Box<dyn Error> { format!("{:?}", failures.into()).into() }

fn running<const N: usize>(held: [(String, &String); N]) -> BTreeMap<String, (String, bool)> { held.into_iter().map(|(name, id)| (name, (id.clone(), true))).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_replacement_removes_its_predecessor_and_a_refused_one_leaves_it_serving() -> Result<(), Box<dyn Error>> {
    Box::pin(Trial::run("refused", async |trial| {
        let first = trial.first("web").await?;
        let second = trial.replace(trial.spec("web", "second", true)?, &first).await.map_err(shown)?;
        assert_eq!(trial.held().await?, running([(trial.name("web"), &second)]));
        assert!(trial.replace(trial.spec("web", "third", false)?, &second).await.is_err(), "the candidate never became ready");
        assert_eq!(trial.held().await?, running([(trial.name("web"), &second)]));
        Ok(())
    }))
    .await
}

#[rstest]
#[case::rolled_back("back", Handover::RollBack)]
#[case::completed("complete", Handover::Complete)]
#[case::archived("archive", Handover::Archive)]
#[tokio::test]
async fn a_kept_predecessor_stays_until_its_handover_is_settled(#[case] purpose: &str, #[case] handover: Handover) -> Result<(), Box<dyn Error>> {
    Box::pin(Trial::run(purpose, async |trial| {
        let web = trial.name("web");
        let keep = |revision| trial.spec("web", revision, true).map(|spec| ContainerSpec { retention: Retention::Keep, ..spec });
        let first = trial.first("web").await?;
        let second = trial.replace(keep("second")?, &first).await.map_err(shown)?;
        trial.docker.recover_replacements(&trial.project, |_| true).await.map_err(shown)?;
        assert_eq!(trial.docker.predecessors(&trial.project, &web).await?, core::slice::from_ref(&first), "recovery leaves a kept predecessor");
        assert!(trial.replace(keep("third")?, &second).await.is_err(), "an unsettled handover blocks the next replacement");
        trial.docker.settle(&trial.project, &web, handover).await.map_err(shown)?;
        let archived = (handover == Handover::Archive).then(|| (format!("{}.retained.{first}", trial.project.namespace), (first.clone(), false)));
        let serving = if handover == Handover::RollBack { &first } else { &second };
        assert_eq!(trial.held().await?, running([(web, serving)]).into_iter().chain(archived).collect());
        Ok(())
    }))
    .await
}

#[rstest]
#[case::before_the_candidate_took_its_name("unnamed", true, false)]
#[case::while_removing_the_predecessor("removing", true, true)]
#[case::once_the_candidate_is_no_longer_ready("unready", false, true)]
#[tokio::test]
async fn an_interrupted_replacement_goes_forward_only_with_a_named_and_ready_candidate(#[case] purpose: &str, #[case] ready: bool, #[case] named: bool) -> Result<(), Box<dyn Error>> {
    Box::pin(Trial::run(purpose, async |trial| {
        let web = trial.name("web");
        let staged = |stage: &str| format!("{}.replacement.key-token-false.{stage}.0.{web}", trial.project.namespace);
        let first = trial.first("web").await?;
        trial.docker.rename(&first, &staged("running")).await?;
        let mut spec = trial.spec("web", "second", ready)?;
        spec.body.labels = Some(HashMap::from([(trial.project.namespace.key(Label::Replacement), "key-token-false.0".to_owned())]));
        let second = trial.docker.create(&spec).await?;
        trial.docker.api().start_container(&second, None).await?;
        if !named {
            trial.docker.rename(&second, &staged("incoming")).await?;
        }
        trial.docker.recover_replacements(&trial.project, |_| true).await.map_err(shown)?;
        assert_eq!(trial.held().await?, running([(web, if ready && named { &second } else { &first })]));
        Ok(())
    }))
    .await
}

#[tokio::test]
async fn a_set_is_replaced_whole_or_returned_whole() -> Result<(), Box<dyn Error>> {
    Box::pin(Trial::run("set", async |trial| {
        let (web, pool) = (trial.first("web").await?, trial.first("pool").await?);
        let member = |name: &str, predecessor: &str, ready| trial.spec(name, "second", ready).map(|spec| Member { spec, predecessor: Some(predecessor.to_owned()), .. });
        let refused = nev![member("web", &web, true)?, member("pool", &pool, false)?];
        assert!(trial.docker.replace(refused).await.is_err(), "the second member never became ready");
        assert_eq!(trial.held().await?, running([(trial.name("web"), &web), (trial.name("pool"), &pool)]));
        let installed = trial.docker.replace(nev![member("web", &web, true)?, member("pool", &pool, true)?]).await.map_err(shown)?;
        let [first, second] = installed.as_slice() else { return Err(format!("two installed members, got {installed:?}").into()) };
        assert_eq!(trial.held().await?, running([(trial.name("web"), first), (trial.name("pool"), second)]));
        Ok(())
    }))
    .await
}
