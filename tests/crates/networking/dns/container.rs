use core::{net::Ipv4Addr, ops::ControlFlow};
use std::io::{self, BufRead, BufReader, Lines, PipeReader};
use std::process::{Child, Command, Stdio};

use tempfile::TempDir;
use zirbana_docker_tests::{Network, image, unique_name};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Container {
    pub name: String,
    pub address: Ipv4Addr,
    pub directory: TempDir,
    client: Child,
    output: Lines<BufReader<PipeReader>>,
}

impl Container {
    pub(crate) fn start(network: &Network, program: &str, directory: TempDir, arguments: &[&str]) -> io::Result<Self> {
        let (name, image, (address, placement)) = (unique_name(program)?, image(program)?, network.place());
        let (output, input) = io::pipe()?;
        let client = Command::new("docker")
            .args(["run", "--name", &name, "--user=0", "--workdir=/etc/dns", "--volume", &format!("{}:/etc/dns:ro", directory.path().display())])
            .args(placement)
            .arg(image)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(input.try_clone()?)
            .stderr(input)
            .spawn()?;
        Ok(Self { name, address, directory, client, output: BufReader::new(output).lines() })
    }

    pub(crate) fn wait(&mut self, event: &str) -> io::Result<()> {
        let log = self.output.try_fold(String::new(), |log, line| match line {
            Ok(line) if line.contains(event) => ControlFlow::Break(Ok(())),
            Ok(line) if line.contains("[ERROR] SIGUSR1") => ControlFlow::Break(Err(io::Error::other(line))),
            Ok(line) => ControlFlow::Continue(format!("{log}\n{line}")),
            Err(error) => ControlFlow::Break(Err(error)),
        });
        match log {
            ControlFlow::Break(outcome) => outcome,
            ControlFlow::Continue(log) => Err(io::Error::other(format!("{} ended with {}:{log}", self.name, self.client.wait()?))),
        }
    }
}
