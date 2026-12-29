// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::choice! {
    Endpoint {

    }
}

impl Endpoint {
    pub fn unix(unix: impl Into<String>) -> Self { Self(crate::declaration::Content::record().with("unix", crate::declaration::Content::text(unix))) }

    pub fn https(https: impl Into<String>) -> Self { Self(crate::declaration::Content::record().with("https", crate::declaration::Content::text(https))) }
}

crate::declaration::record! {
    /// Image and network of an Incus VM to create.
    Launch;
}

impl Launch {
    /// The image fingerprint or alias.
    pub fn image(self, image: impl Into<String>) -> Self { Self(self.0.with("image", crate::declaration::Content::text(image))) }

    /// An existing Incus network. Omit to use the network of the profiles.
    pub fn network(self, network: impl Into<String>) -> Self { Self(self.0.with("network", crate::declaration::Content::text(network))) }

    /// Incus profiles. Omit to use those of the image, or `default`.
    pub fn profiles(self, profiles: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("profiles", profiles.into_iter().map(|item| crate::declaration::Content::text(item)))) }

    /// Simple streams server that holds the image. Omit to use an image of the Incus server.
    pub fn remote(self, remote: impl Into<String>) -> Self { Self(self.0.with("remote", crate::declaration::Content::text(remote))) }
}

crate::declaration::handle! {
    /// Virtual machine in an Incus project. Without `launch`, the plan reads its capacity and creates nothing.
    Machine = crate::declaration::Kind { builder: "machine", tag: Some("incus.machine"), identity: None, shared: None, segment: None, child: None };
}

impl Machine {
    pub fn cpus(self, cpus: impl Into<i64>) -> Self { Self(self.0.with("cpus", crate::declaration::Content::integer(cpus))) }

    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    pub fn endpoint(self, endpoint: impl Into<Endpoint>) -> Self { Self(self.0.with("endpoint", Endpoint::into_content(endpoint.into()))) }

    /// Image and network of the VM to create.
    pub fn launch(self, launch: impl Into<Launch>) -> Self { Self(self.0.with("launch", Launch::into_content(launch.into()))) }

    /// Memory limit of the VM.
    pub fn memory(self, memory: impl Into<String>) -> Self { Self(self.0.with("memory", crate::declaration::Content::text(memory))) }

    /// Storage pool of the machine's independent disks.
    pub fn pool(self, pool: impl Into<String>) -> Self { Self(self.0.with("pool", crate::declaration::Content::text(pool))) }

    pub fn project(self, project: impl Into<String>) -> Self { Self(self.0.with("project", crate::declaration::Content::text(project))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// Virtual machine in an Incus project. Without `launch`, the plan reads its capacity and creates nothing.
#[track_caller]
pub fn machine() -> Machine { Machine(crate::declaration::Declaration::new(&Machine::KIND)) }
