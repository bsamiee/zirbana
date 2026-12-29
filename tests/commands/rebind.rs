use core::error::Error;
use std::io;
use std::path::{Path, PathBuf};

use axum::Router;
use axum::http::{StatusCode, Uri};
use rstest::rstest;
use serde_json::json;
use sysexits::ExitCode;
use tokio::{net::UnixListener, process::Command, runtime::Builder};
use tokio_util::task::AbortOnDropHandle;
use zirbana::{literal, reference::LOCAL};
use zirbana_deployment::Language;
use zirbana_deployment::development::checkouts::{Checkout, CheckoutDocker};
use zirbana_deployment::development::cleanup::Removed;
use zirbana_deployment::host::paths::{EngineHome, Location};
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

fn bound(project: &Project) -> Result<(PathBuf, CheckoutDocker), Box<dyn Error>> {
    let folder = fs_err::canonicalize(&project.folder)?;
    let docker = CheckoutDocker { daemon: FORMER.to_owned(), socket: project.home.path().join("former.sock") };
    project.update_state(LOCAL, |state| {
        state.checkout = Some(Checkout { folder: folder.as_os_str().to_owned(), disk: None, docker: Some(docker.clone()), guest: None });
        Ok(())
    })?;
    Ok((folder, docker))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::removed(None, ExitCode::Ok)]
#[case::replaced_at_its_socket(Some(Engine { id: "other", .. }), ExitCode::Ok)]
#[case::without_the_data(Some(Engine { id: FORMER, .. }), ExitCode::Ok)]
#[case::with_the_data(Some(Engine { id: FORMER, volumes: vec!["main".to_owned()], .. }), ExitCode::DataErr)]
#[case::with_volumes_it_cannot_list(Some(Engine { id: FORMER, warning: "volume driver unavailable", .. }), ExitCode::Unavailable)]
#[case::without_an_answer(Some(Engine { status: StatusCode::INTERNAL_SERVER_ERROR, id: FORMER, .. }), ExitCode::Unavailable)]
fn a_checkout_leaves_its_engine_only_when_that_holds_nothing_of_it(#[case] former: Option<Engine<'_>>, #[case] status: ExitCode) -> Result<(), Box<dyn Error>> {
    let project = Project::outside_checkout()?;
    fs_err::write(project.path(Language::TypeScript.file()), "throw new Error('rebind needs no evaluation')")?;
    let app = project.path("web");
    fs_err::create_dir(&app)?;
    let (root, original) = bound(&project)?;
    let owner = checkout(&literal!(Name, "tools"), &root);
    let former = former.map(|engine| Engine { volumes: engine.volumes.iter().map(|name| owner.container_name(name)).collect(), ..engine });
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let answer = runtime.block_on(async {
        let _current = Engine { id: CURRENT, .. }.serve(&project.docker())?;
        let _former = former.as_ref().map(|engine| engine.serve(&original.socket)).transpose()?;
        Command::from(project.engine(&["rebind", FORMER])).current_dir(app).output().await
    })?;
    let held = runtime.block_on(project.store(LOCAL)?.read(&literal!(Name, LOCAL)))?.checkout.and_then(|checkout| checkout.docker);
    let binding = match status {
        ExitCode::Ok => CheckoutDocker { daemon: CURRENT.to_owned(), socket: project.docker() },
        _ => original,
    };
    assert_eq!((ExitCode::try_from(answer.status), held), (Ok(status), Some(binding)), "{answer:?}");
    Ok(())
}

#[test]
fn the_command_a_refusal_prints_frees_a_deleted_checkout_for_prune() -> Result<(), Box<dyn Error>> {
    let project = Project::outside_checkout()?;
    let (root, _) = bound(&project)?;
    let store = project.store(LOCAL)?;
    let records = EngineHome::User(project.home.path()).path(Location::Checkout { project: &checkout(&literal!(Name, "tools"), &root).name });
    fs_err::remove_dir_all(&project.folder)?;
    let pruned = Builder::new_current_thread().enable_all().build()?.block_on(async {
        let _current = Engine { id: CURRENT, .. }.serve(&project.docker())?;
        let run = async |arguments: &[&str]| {
            let mut command = Command::from(project.engine(arguments));
            command.current_dir(project.home.path()).output().await
        };
        let refused = run(&["prune"]).await?;
        assert_eq!((ExitCode::try_from(refused.status), fs_err::exists(&records)?), (Ok(ExitCode::DataErr), true), "{refused:?}");
        let message = String::from_utf8_lossy(&refused.stderr);
        let printed = message.split('`').find_map(|text| shlex::split(text.strip_prefix("zirbana ")?)).ok_or_else(|| io::Error::other(message.into_owned()))?;
        let arguments = printed.iter().map(String::as_str).collect::<Vec<_>>();
        let rebound = run(&arguments).await?;
        assert_eq!(ExitCode::try_from(rebound.status), Ok(ExitCode::Ok), "{rebound:?}");
        let stale = run(&arguments).await?;
        let held = store.read(&literal!(Name, LOCAL)).await.map_err(io::Error::other)?.checkout.and_then(|checkout| checkout.docker);
        let current = CheckoutDocker { daemon: CURRENT.to_owned(), socket: project.docker() };
        assert_eq!((ExitCode::try_from(stale.status), held), (Ok(ExitCode::DataErr), Some(current)), "{stale:?}");
        CommandOutput::from(run(&["prune", "--json"]).await?).report::<Removed>(ExitCode::Ok)
    })?;
    assert_eq!((pruned.checkouts, fs_err::exists(records)?), (vec![root], false));
    Ok(())
}
