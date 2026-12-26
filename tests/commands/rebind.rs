use core::error::Error;
use std::{io, path::Path};

use axum::Router;
use axum::http::{StatusCode, Uri};
use rstest::rstest;
use serde_json::json;
use tokio::{net::UnixListener, process::Command, runtime::Builder};
use tokio_util::task::AbortOnDropHandle;
use zirbana::{literal, reference::LOCAL};
use zirbana_deployment::development::checkouts::{Checkout, CheckoutDocker};
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::ownership::checkout;

use super::{CommandOutput, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

const FORMER: &str = "former";
const CURRENT: &str = "current";

struct Engine<'text> {
    status: StatusCode = StatusCode::OK,
    id: &'text str,
    volumes: Vec<String> = Vec::new(),
    warning: &'text str = "",
}

impl Engine<'_> {
    fn serve(&self, socket: &Path) -> io::Result<AbortOnDropHandle<io::Result<()>>> {
        let volumes = self.volumes.iter().map(|name| json!({ "Name": name, "Driver": "local", "Mountpoint": "/", "Labels": {}, "Scope": "local", "Options": {} })).collect::<Vec<_>>();
        let (status, info, listed) = (self.status, json!({ "ID": self.id }).to_string(), json!({ "Volumes": volumes, "Warnings": [self.warning] }).to_string());
        let router = Router::new().fallback(async move |asked: Uri| match asked.path().rsplit('/').next() {
            Some("info") => (status, info),
            Some("volumes") => (StatusCode::OK, listed),
            Some("networks" | "json") => (StatusCode::OK, "[]".to_owned()),
            _ => (StatusCode::NOT_FOUND, json!({ "message": "absent" }).to_string()),
        });
        Ok(AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(socket)?, router).into_future())))
    }
}

fn bound(project: &Project) -> Result<(), Box<dyn Error>> {
    let (folder, socket) = (fs_err::canonicalize(&project.folder)?.into_os_string(), project.home.path().join("former.sock"));
    project.update_state(LOCAL, |state| {
        state.checkout = Some(Checkout { folder, disk: None, docker: Some(CheckoutDocker { daemon: FORMER.to_owned(), socket }), guest: None });
        Ok(())
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::removed(None, FORMER, 0, CURRENT)]
#[case::replaced_at_its_socket(Some(Engine { id: "other", .. }), FORMER, 0, CURRENT)]
#[case::without_the_data(Some(Engine { id: FORMER, .. }), FORMER, 0, CURRENT)]
#[case::with_the_data(Some(Engine { id: FORMER, volumes: vec!["main".to_owned()], .. }), FORMER, 65, FORMER)]
#[case::with_volumes_it_cannot_list(Some(Engine { id: FORMER, warning: "volume driver unavailable", .. }), FORMER, 69, FORMER)]
#[case::without_an_answer(Some(Engine { status: StatusCode::INTERNAL_SERVER_ERROR, id: FORMER, .. }), FORMER, 69, FORMER)]
#[case::of_another_checkout(None, "another", 65, FORMER)]
fn a_checkout_leaves_its_engine_only_when_that_holds_nothing_of_it(#[case] former: Option<Engine<'_>>, #[case] named: &str, #[case] status: i32, #[case] want: &str) -> Result<(), Box<dyn Error>> {
    let project = Project::declaring("")?;
    bound(&project)?;
    let owner = checkout(&literal!(Name, "tools"), &fs_err::canonicalize(&project.folder)?);
    let former = former.map(|engine| Engine { volumes: engine.volumes.iter().map(|name| owner.container_name(name)).collect(), ..engine });
    let answer = Builder::new_current_thread().enable_all().build()?.block_on(async {
        let _current = Engine { id: CURRENT, .. }.serve(&project.docker())?;
        let _former = former.as_ref().map(|engine| engine.serve(&project.home.path().join("former.sock"))).transpose()?;
        Command::from(project.engine(&["rebind", named])).current_dir(project.path("web")).output().await.map(CommandOutput::from)
    })?;
    let mut held = None;
    project.update_state(LOCAL, |state| {
        held = state.checkout.as_ref().and_then(|checkout| Some(checkout.docker.as_ref()?.daemon.clone()));
        Ok(())
    })?;
    let unnamed = former.iter().flat_map(|engine| &engine.volumes).filter(|volume| !answer.stderr.contains(*volume)).collect::<Vec<_>>();
    assert_eq!((answer.status, held.as_deref(), unnamed), (Some(status), Some(want), Vec::new()), "{}", answer.stderr);
    Ok(())
}

#[test]
fn the_command_a_refusal_prints_frees_a_deleted_checkout_for_prune() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring("")?;
    bound(&project)?;
    fs_err::remove_dir_all(&project.folder)?;
    let (refused, rebound, pruned) = Builder::new_current_thread().enable_all().build()?.block_on(async {
        let _current = Engine { id: CURRENT, .. }.serve(&project.docker())?;
        let run = async |arguments: &[&str]| {
            let mut command = Command::from(project.engine(arguments));
            command.current_dir(project.home.path()).output().await.map(CommandOutput::from)
        };
        let refused = run(&["prune"]).await?;
        let printed = refused.stderr.split('`').find_map(|text| shlex::split(text.strip_prefix("zirbana rebind ")?)).ok_or_else(|| io::Error::other(refused.stderr.clone()))?;
        let arguments = core::iter::once("rebind").chain(printed.iter().map(String::as_str)).collect::<Vec<_>>();
        let rebound = run(&arguments).await?;
        Ok::<_, io::Error>((refused, rebound, run(&["prune"]).await?))
    })?;
    let left = fs_err::read_dir(EngineHome::User(project.home.path()).path(Location::Directory(Directory::Checkouts)))?.count();
    assert_eq!(([&refused, &rebound, &pruned].map(|answer| answer.status), left), ([Some(65), Some(0), Some(0)], 0), "{}\n{}\n{}", refused.stderr, rebound.stderr, pruned.stderr);
    Ok(())
}
