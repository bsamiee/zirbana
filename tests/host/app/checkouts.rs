use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::{Output, Stdio};

use bollard::query_parameters::{ListContainersOptions, ListVolumesOptions};
use nonempty_collections::NEVec;
use tokio::process::Command;
use tokio::time::timeout;
use zirbana::names::Name;
use zirbana_deployment::ownership::checkout;
use zirbana_docker::{Docker, Label, Project};

use super::fixture::BASE;
use crate::support::cleanup::Cleanup;
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::{home, unique};

#[derive(Debug, PartialEq, Eq)]
struct Resources {
    containers: BTreeMap<String, Option<String>>,
    ports: BTreeSet<u16>,
    volumes: BTreeMap<String, Option<String>>,
}

async fn resources(docker: &Docker, project: &Project) -> Result<Resources, Box<dyn Error>> {
    let filters = || Some([("label".to_owned(), vec![format!("zirbana.project={project}")])].into());
    let listed = docker.api().list_containers(Some(ListContainersOptions { all: true, filters: filters(), ..ListContainersOptions::default() })).await?;
    let volumes = docker.api().list_volumes(Some(ListVolumesOptions { filters: filters() })).await?.volumes.unwrap_or_default();
    let folder = |labels: &std::collections::HashMap<String, String>| labels.get("zirbana.folder").cloned();
    let ports = listed.iter().flat_map(|held| held.ports.iter().flatten().filter_map(|port| port.public_port)).collect();
    Ok(Resources {
        containers: listed.into_iter().filter_map(|held| Some((held.id?, held.labels.as_ref().and_then(folder)))).collect(),
        ports,
        volumes: volumes.into_iter().map(|volume| (volume.name, folder(&volume.labels))).collect(),
    })
}

#[tokio::test]
async fn folders_of_one_backend_run_side_by_side_and_a_deleted_one_leaves_its_volumes_alone() -> Result<(), Box<dyn Error>> {
    let (docker, home, root) = (local_docker().await?, home()?, tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))?);
    let backend = Name::try_new(unique("host-checkouts"))?;
    let definition = format!(
        r#"export default {{
            schema: "{}", backend: "{backend}",
            apps: [{{ id: "app:portfolio", source: {{ image: {{ reference: "{BASE}" }} }}, resources: {{ sessions: "kv" }}, processes: {{ web: {{ entry: ["sleep", "600"] }} }} }}],
            local: {{ containers: [{{ id: "container:search", image: "{BASE}", command: ["sleep", "600"] }}] }}
        }};"#,
        env!("CARGO_PKG_VERSION")
    );
    let root = fs_err::canonicalize(root.path())?;
    let folders = ["first/shop", "second/shop"].map(|folder| root.join(folder));
    let written = |folder: &Path| fs_err::create_dir_all(folder).and_then(|()| fs_err::write(folder.join("backend.ts"), &definition));
    folders.iter().try_for_each(|folder| written(folder))?;
    let [first, second] = folders.each_ref().map(|folder| checkout(&backend, folder));
    let cleanups = [&first, &second].map(|project| Cleanup::labelled(&docker, Label::Project, project.name.clone(), None));
    let endpoint = docker_host()?;
    let run = async |folder: &Path, command: &str| -> Result<Output, Box<dyn Error>> {
        let mut engine = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        engine.arg(command).current_dir(folder).env("HOME", home.path()).env("DOCKER_HOST", &endpoint).stdin(Stdio::null()).kill_on_drop(true);
        let output = timeout(Duration::from_mins(3), engine.output()).await??;
        output.status.success().then_some(output.clone()).ok_or_else(|| String::from_utf8_lossy(&output.stderr).into_owned().into())
    };
    let outcome = async {
        let [one, two] = folders.each_ref();
        let (applied, sibling) = tokio::join!(run(one, "apply"), run(two, "apply"));
        applied?;
        sibling?;
        let (kept, left) = (resources(&docker, &first).await?, resources(&docker, &second).await?);
        for (folder, held) in [(one, &kept), (two, &left)] {
            let label = Some(folder.display().to_string());
            assert_eq!((held.containers.len(), held.volumes.len(), held.ports.is_empty()), (2, 1, false), "{held:?}");
            assert!(held.containers.values().chain(held.volumes.values()).all(|found| *found == label), "{held:?}");
        }
        assert!(kept.ports.is_disjoint(&left.ports) && !kept.volumes.keys().any(|name| left.volumes.contains_key(name)), "{kept:?} and {left:?}");

        fs_err::remove_dir_all(two)?;
        let swept = run(home.path(), "prune").await?;
        let told = String::from_utf8_lossy(&swept.stderr).into_owned();
        assert!(left.volumes.keys().all(|name| told.contains(name)) && told.contains(&two.display().to_string()), "{told}");
        let remaining = resources(&docker, &second).await?;
        assert_eq!((remaining.containers.len(), &remaining.volumes), (0, &left.volumes), "the deleted folder's data outlives its containers");
        assert_eq!(resources(&docker, &first).await?, kept, "the other folder keeps every resource");

        written(two)?;
        run(two, "apply").await?;
        let restored = resources(&docker, &second).await?;
        assert_eq!((restored.containers.len(), &restored.volumes, &restored.ports), (2, &left.volumes, &left.ports), "a returned folder finds its volumes and ports");
        Ok::<_, Box<dyn Error>>(())
    }
    .await;
    let closed = futures::future::join_all(cleanups.map(Cleanup::closed)).await.into_iter().filter_map(Result::err).collect();
    outcome?;
    NEVec::try_from_vec(closed).map_or(Ok(()), |failures: NEVec<std::io::Error>| Err(failures.first().to_string().into()))
}
