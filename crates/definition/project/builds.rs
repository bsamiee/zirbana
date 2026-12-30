use crate::errors::{Refusal, Site, repeated};
use crate::machine::{Machine, MachineReference};
use crate::names::{BuildkitEndpoint, VariableName};
use crate::registry::{ImageRepository, RootCertificate};
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "Where images are built and which finished steps builders share. An environment takes what it leaves out from the backend.")]
pub struct Builds {
    #[schemars(description = "Builders in order of preference. Each platform of an image goes to the first one that runs it without emulation. Without builders, images are built on the machines \
        that run the app, which an empty list asks for too.")]
    pub builders: Option<Vec<Builder>> = None,
    #[schemars(description = "Repository in which builders keep finished steps for each other, such as `ghcr.io/acme/shop-cache`. It holds source files too. An empty builder then runs only the \
        steps that changed. Omit to keep steps on the builder that ran them.")]
    pub cache: Option<ImageRepository> = None,
}

#[record]
#[schemars(description = "Builder of container images, chosen independently of the machines that run them.")]
pub enum Builder {
    #[schemars(description = "Docker of the computer that deploys, such as a CI runner.")]
    Local,
    #[schemars(description = "Docker of a machine in this environment, or of a server from one of its machine pools. A deployment that builds orders a member of the pool and gives it back \
        afterwards. Neither runs a workload unless `place` names it.")]
    Machine(MachineReference),
    #[schemars(description = "BuildKit server that the computer that deploys can reach.")]
    Buildkit(Buildkit),
}

#[record]
#[schemars(description = "Address and TLS settings of a BuildKit server.")]
pub struct Buildkit {
    #[schemars(description = "Address of the server, such as `tcp://builder.internal:1234` or `unix:///run/buildkit/buildkitd.sock`.")]
    pub endpoint: BuildkitEndpoint,
    #[schemars(description = "TLS settings. Omit for a server that takes unencrypted connections.")]
    pub tls: Option<BuildkitTls> = None,
}

#[record(Default)]
#[schemars(description = "Certificates of a connection to a BuildKit server.")]
pub struct BuildkitTls {
    #[schemars(description = "Authority that signed the certificate of the server, stated by the content of its PEM file. Omit to trust the authorities of the system.")]
    pub authority: Option<RootCertificate> = None,
    #[schemars(description = "Prefix of the supplier secrets `<prefix>_CERTIFICATE` and `<prefix>_KEY`, with which the engine proves its identity. Omit when the server asks for none.")]
    pub credential: Option<VariableName> = None,
}

impl Builds {
    #[must_use]
    pub fn reserves(&self, machine: &Machine) -> bool {
        self.builders.iter().flatten().any(|builder| match builder {
            Builder::Machine(reference) => reference.includes(machine),
            Builder::Local | Builder::Buildkit(_) => false,
        })
    }

    pub(crate) fn machines(&self, at: &Site) -> impl Iterator<Item = (Site, &MachineReference)> + Clone {
        let builders = at.rows("builders", self.builders.iter().flatten());
        builders.filter_map(|(at, builder)| if let Builder::Machine(reference) = builder { Some((at.key("machine"), reference)) } else { None })
    }

    pub(crate) fn check(&self, at: &Site) -> Vec<Refusal> {
        let encrypted = at.rows("builders", self.builders.iter().flatten()).filter_map(|(at, builder)| match builder {
            Builder::Buildkit(Buildkit { endpoint, tls: Some(_) }) if endpoint.is_socket() =>
                Some(at.keys(&["buildkit", "tls"]).refuse(format!("`{endpoint}` is a socket of this computer, which takes no TLS"))),
            Builder::Local | Builder::Machine(_) | Builder::Buildkit(_) => None,
        });
        encrypted.chain(repeated(self.machines(at).map(|(at, reference)| (reference, at)), |reference| format!("`{reference}` is a builder already"))).collect()
    }
}
