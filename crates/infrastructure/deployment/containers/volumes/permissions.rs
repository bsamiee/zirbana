use futures::{StreamExt, TryStreamExt, stream};
use zirbana::file::{FileMode, FileOwner};
use zirbana::volume::Volume;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::{DockerError, ProjectClient};
use zirbana_machine::files::Owner;
use zirbana_terminal::process::line;
use zirbana_volumes::Permissions;

use super::holding;
use crate::DeploymentError;
use crate::errors::refused;
use crate::state::Snapshot;
use crate::state::volumes::VolumeSource;
use crate::state::work::storage;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn declared<M>(Volume { id, owner, mode, .. }: &Volume<M>) -> Result<Permissions, DeploymentError> {
    let named = |owner: &FileOwner| {
        let reason = format!("gives its root directory to `{owner}`, and a name means another number in each image and on each machine. State the number, which `docker run --rm <image> id` prints");
        refused(&id.into(), reason)
    };
    let owner = owner.as_ref().map(|owner| numbered(owner).ok_or_else(|| named(owner))).transpose()?;
    Ok(Permissions { owner, mode: mode.map(FileMode::bits) })
}

pub(super) fn due<M>(state: &Snapshot, volume: &Volume<M>) -> Result<Option<Permissions>, DeploymentError> {
    let declared = declared(volume)?;
    let recorded = state.volumes.named.get(&volume.id).and_then(|_| state.work_of::<storage::Volume>(&(&volume.id).into()));
    let is_given = recorded.is_some_and(|given| (&given.declared.owner, &given.declared.mode) == (&volume.owner, &volume.mode));
    Ok((!is_given && declared != Permissions { .. }).then_some(declared))
}

fn numbered(owner: &FileOwner) -> Option<Owner> {
    let owner: &str = owner.as_ref();
    let (user, group) = owner.split_once(':').unwrap_or((owner, "0"));
    let (user, group) = (user.parse::<u32>().ok()?, group.parse::<u32>().ok()?);
    format!("{user}:{group}").parse().ok()
}

pub(super) async fn give(docker: &ProjectClient, volume: String, Permissions { owner, mode }: &Permissions) -> Result<(), DeploymentError> {
    const ROOT: &str = "/volume";
    let changes = [owner.as_ref().map(|owner| ("chown", owner.to_string())), mode.map(|mode| ("chmod", format!("{mode:o}")))];
    let commands = changes.into_iter().flatten().map(|(program, value)| vec![program.to_owned(), "--".to_owned(), value, ROOT.to_owned()]);
    let changing = holding(docker, VolumeSource::whole(volume).mount(ROOT.to_owned())).await?.scoped(async |helper| {
        let running = stream::iter(commands).map(Ok::<_, DockerError>).try_for_each(async |command| {
            let output = helper.run(command.clone(), Limits { .. }).await?;
            output.success(line(&command)).map(drop).map_err(DockerError::exited(helper.id()))
        });
        running.await
    });
    Ok(changing.await?)
}
