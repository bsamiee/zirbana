// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use crate::declaration::Body;

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::types! {
    Endpoint;
    /// Image and network of an Incus VM to create.
    Launch from serde_json::Value;
    Machine by machine;
}

impl Endpoint {
    pub fn unix(unix: impl Into<String>) -> Self { Self(Body::default().with("unix", unix)) }
    pub fn https(https: impl Into<String>) -> Self { Self(Body::default().with("https", https)) }
}

impl Launch {
    /// - `image`: The image fingerprint or alias.
    pub fn new(image: impl Into<String>) -> Self { Self(Body::default().with("image", image)) }
    /// An existing Incus network. Omit to use the network of the profiles.
    pub fn network(self, network: impl Into<String>) -> Self { Self(self.0.with("network", network)) }
    /// Incus profiles. Omit to use those of the image, or `default`.
    pub fn profiles<Form>(self, profiles: impl crate::Elements<String, Form>) -> Self { Self(self.0.with_items("profiles", profiles)) }
    /// Simple streams server that holds the image. Omit to use an image of the Incus server.
    pub fn remote(self, remote: impl Into<String>) -> Self { Self(self.0.with("remote", remote)) }
}

impl Machine {
    pub fn cpus(self, cpus: impl Into<i64>) -> Self { Self(self.0.with("cpus", cpus)) }
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// Image and network of the VM to create.
    pub fn launch(self, launch: impl Into<Launch>) -> Self { Self(self.0.with("launch", launch)) }
    /// Memory limit of the VM.
    pub fn memory(self, memory: impl Into<String>) -> Self { Self(self.0.with("memory", memory)) }
    /// Storage pool of the machine's independent disks.
    pub fn pool(self, pool: impl Into<String>) -> Self { Self(self.0.with("pool", pool)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// Virtual machine in an Incus project. Without `launch`, the plan reads its capacity and creates nothing.
#[track_caller]
pub fn machine(endpoint: impl Into<Endpoint>, project: impl Into<String>) -> Machine { Machine(Body::declared("machine", Some("incus.machine"), None).with("endpoint", endpoint).with("project", project)) }
