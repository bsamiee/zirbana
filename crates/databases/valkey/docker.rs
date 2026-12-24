use core::net::Ipv4Addr;
use core::num::NonZero;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, PortBinding};
use secrecy::ExposeSecret;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, ImageReference, Project};

use crate::container::{ACCOUNT, DATA, Installation, PORT, Storage, USERS};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Installation<'_> {
    #[must_use]
    pub fn container(&self, project: &Project, name: &str, image: ImageReference, published: NonZero<u16>) -> ContainerSpec {
        let unit = project.container_name(name);
        let binding = PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: Some(published.to_string()) };
        let volume = (self.storage == Storage::Durable).then(|| Mount { target: Some(DATA.to_owned()), source: Some(unit.clone()), typ: Some(MountType::VOLUME), ..Mount::default() });
        let host = HostConfig { init: Some(true), port_bindings: Some([(format!("{PORT}/tcp"), Some(vec![binding]))].into()), mounts: Some(volume.into_iter().collect()), ..HostConfig::default() };
        let body = ContainerCreateBody {
            cmd: Some(self.command().into()),
            env: Some(vec![format!("{}={}", self.engine.password_variable(), self.administrator.expose_secret())]),
            host_config: Some(host),
            ..ContainerCreateBody::default()
        };
        ContainerSpec {
            project: project.clone(),
            identity: name.to_owned(),
            name: unit,
            image,
            body,
            probe: Probe { check: Some(Check::Command(self.engine.ready())), .. },
            uploads: vec![Upload { path: USERS.to_owned(), uid: ACCOUNT, gid: ACCOUNT, bytes: self.users(), .. }],
            ..
        }
    }
}
