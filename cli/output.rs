use std::io::{self, Write};

use zirbana_deployment::DeploymentError;
use zirbana_deployment::requests::{Answer, Reply};
use zirbana_terminal::program::ignore_broken_pipe;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, clap::Args)]
pub(crate) struct Output {
    #[arg(long, global = true, help = "Print each result as compact JSON")]
    pub(crate) json: bool,
}

impl Reply for Output {
    fn send(&mut self, value: &dyn Answer) -> Result<(), DeploymentError> {
        let text = if self.json { format!("{}\n", serde_json::to_string(value)?) } else { value.to_string() };
        let mut out = io::stdout().lock();
        ignore_broken_pipe(out.write_all(text.as_bytes()).and_then(|()| out.flush())).map_err(|source| DeploymentError::from(source).during("print the result"))
    }
}
