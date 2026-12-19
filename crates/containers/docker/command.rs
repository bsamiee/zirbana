use backon::{BackoffBuilder, ConstantBuilder};
use bollard::container::LogOutput;
use bollard::exec::{CreateExecResults, StartExecOptions, StartExecResults};
use bollard::models::{ExecConfig, ExecInspectResponse};
use futures::TryStreamExt;
use tokio::time::sleep;

use crate::{At, Docker, DockerError};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn output(&self, container: &str, config: ExecConfig) -> Result<Vec<u8>, DockerError> {
        let config = ExecConfig { attach_stdout: Some(true), attach_stderr: Some(true), ..config };
        let CreateExecResults { id } = self.create_exec(container, config).await?;
        let StartExecResults::Attached { output, .. } = self.start_exec(&id, Some(StartExecOptions::default())).await? else {
            return Err(DockerError::Unanswered { subject: id });
        };
        let (stdout, stderr) = output
            .try_fold((Vec::new(), Vec::new()), async |(mut stdout, mut stderr), frame| {
                match frame {
                    LogOutput::StdErr { message } => stderr.extend(message),
                    frame => stdout.extend(frame.into_bytes()),
                }
                Ok((stdout, stderr))
            })
            .await?;
        let (status, command) = self.finished_exec(&id).await?;
        match status {
            0 => Ok(stdout),
            status => Err(DockerError::Exited { at: At::Container(container.to_owned()), command: command.unwrap_or(id), status, said: String::from_utf8_lossy(&stderr).into_owned() }),
        }
    }

    pub async fn exit_status(&self, id: &str) -> Result<i64, DockerError> { self.finished_exec(id).await.map(|(status, _)| status) }

    async fn finished_exec(&self, id: &str) -> Result<(i64, Option<String>), DockerError> {
        let mut delays = ConstantBuilder::default().without_max_times().build();
        loop {
            let ExecInspectResponse { running, exit_code, process_config, .. } = self.inspect_exec(id).await?;
            match (running, exit_code) {
                (_, Some(status)) => break Ok((status, process_config.and_then(|process| process.entrypoint))),
                (Some(true), None) if let Some(delay) = delays.next() => sleep(delay).await,
                (_, None) => break Err(DockerError::Unanswered { subject: id.to_owned() }),
            }
        }
    }
}
