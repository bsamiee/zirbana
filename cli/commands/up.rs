use itertools::Itertools;
use zirbana_deployment::configuration;
use zirbana_deployment::development::Session;
use zirbana_deployment::host::processors;

use crate::arguments::Project;
use crate::errors::CliError;
use crate::output::text;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn up(project: Project) -> Result<(), CliError> {
    project.run("up", async |run, document, host| {
        let files = run.bounded(async || configuration::write(&document.apps, host).await).await?;
        let session = run.bounded(async || Session::start(document, host, processors()?).await).await?;
        let files = files.iter().format_with("", |path, line| line(&format_args!("file {}\n", path.display())));
        let processes = session.processes().iter().format_with("", |process, line| line(&format_args!("{process}\n")));
        text(format_args!("{}{files}{processes}", session.services()))?;
        session.hold(run).await
    })
}
