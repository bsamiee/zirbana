// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::choice! {
    Endpoint {
        fn unix(unix: String);
        fn https(https: String);
    }
}

crate::declaration::record! {
    /// Image and network of an Incus VM to create.
    Launch(
        /// The image fingerprint or alias.
        image: String,
    ) {
        /// An existing Incus network. Omit to use the network of the profiles.
        network: String;
        /// Incus profiles. Omit to use those of the image, or `default`.
        profiles: [String];
        /// Simple streams server that holds the image. Omit to use an image of the Incus server.
        remote: String;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

crate::declaration::handle! {
    /// Virtual machine in an Incus project. Without `launch`, the plan reads its capacity and creates nothing.
    pub fn machine(endpoint: Endpoint, project: String) -> Machine {
        kind { tag: "incus.machine" }
        options {
            cpus: i64;
            credential: String;
            /// Image and network of the VM to create.
            launch: Launch;
            /// Memory limit of the VM.
            memory: String;
            /// Storage pool of the machine's independent disks.
            pool: String;
        }
    }
}
