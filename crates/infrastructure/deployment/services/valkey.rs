use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use hmac_sha256::Hash;
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use secrecy::ExposeSecret;
use zirbana::app::process::{Probe, Ready, Stop};
use zirbana::hosting::ServiceKind;
use zirbana_docker::containers::files::Upload;
use zirbana_placement::catalog::{Generated, ServiceEngine, memory_limit};
use zirbana_valkey::Server;

use super::containers::ServiceContainer;
use super::{ContainerRequest, Service, ServiceShares, ServiceTarget};
use crate::{DeploymentError, RecordError};

// --- [VALUES] --------------------------------------------------------------------------

const PORT: NonZero<u16> = NonZero::new(6379).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Valkey {
    pub(super) engine: ServiceEngine,
}

impl Service for Valkey {
    fn containers(&self, ContainerRequest { mode, category, secrets, .. }: ContainerRequest<'_>) -> NEVec<ServiceContainer> {
        const VOLUME: &str = "/data";
        const ACL: &str = "/data/users.acl";
        const BOOTSTRAP: &str = "/tmp/users.acl";
        let engine = self.engine;
        let settings: &[(&str, &str)] = match category {
            ServiceKind::KeyValue => &[("maxmemory-policy", "noeviction"), ("appendonly", "yes"), ("appendfsync", "everysec")],
            _ => &[("maxmemory-policy", "allkeys-lru"), ("appendonly", "no")],
        };
        let start = r#"[ -e "$1" ] || { cp -p "$2" "$1.initial" && mv "$1.initial" "$1"; }; shift 2; exec docker-entrypoint.sh "$@""#;
        let password = &secrets[&Generated::Password];
        let limit = memory_limit(category).map(|limit| ("maxmemory", limit.0.to_string()));
        let flags = [("aclfile", ACL), ("dir", VOLUME), ("save", ""), ("databases", "1")];
        let arguments = flags
            .into_iter()
            .chain(limit.as_ref().map(|(name, value)| (*name, value.as_str())))
            .chain(settings.iter().copied())
            .flat_map(|(setting, value)| [format!("--{setting}"), value.to_owned()]);
        let default = format!("user default on #{} ~* &* +@all\n", hex::encode(Hash::hash(password.expose_secret().as_bytes())));
        NEVec::new(ServiceContainer {
            command: NEVec::from(("sh".to_owned(), ["-ec", start, "sh", ACL, BOOTSTRAP].into_iter().map(str::to_owned).chain([format!("{engine}-server")]).chain(arguments).collect())),
            env: client_auth(engine).into_iter().map(|auth| (Generated::Password, (auth, password.clone()))).collect(),
            port: PORT,
            storage: mode.storage(VOLUME, None),
            ready: self.ready(),
            stop: Stop { .. },
            uploads: vec![Upload { path: BOOTSTRAP.to_owned(), uid: 999, gid: 999, bytes: default.into_bytes().into(), .. }],
            ..
        })
    }

    fn readiness(&self) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> { BTreeMap::from([(PORT, self.ready())]) }

    async fn reconcile(
        &self,
        target: ServiceTarget<'_>,
        shares: ServiceShares<'_>,
        _: impl AsyncFnOnce(&BTreeSet<String>) -> Result<(), DeploymentError>,
    ) -> Result<(BTreeSet<String>, Vec<DeploymentError>), DeploymentError> {
        let wanted = shares.requests.iter().map(|request| request.share.native_name.as_str()).collect();
        Ok((BTreeSet::new(), reconcile_users(target, &wanted).await.unwrap_or_else(|failure| vec![failure])))
    }
}

impl Valkey {
    fn ready(&self) -> Ready<NonZero<u16>> { Ready::Probe { probe: Probe::Exec(nev![format!("{}-cli", self.engine), "-e".to_owned(), "ping".to_owned()]), .. } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) const fn client_auth(engine: ServiceEngine) -> Option<&'static str> {
    match engine {
        ServiceEngine::Redis => Some("REDISCLI_AUTH"),
        ServiceEngine::Valkey => Some("VALKEYCLI_AUTH"),
        _ => None,
    }
}

async fn reconcile_users(target: ServiceTarget<'_>, wanted: &BTreeSet<&str>) -> Result<Vec<DeploymentError>, DeploymentError> {
    let server = Server::connect(target.stored.port(PORT)?, target.stored.secret(Generated::Password)?, Ready::within().into()).await?;
    let users = server.observe().await?;
    let planned = target.shares(wanted.iter().copied()).into_iter().map(|user| {
        let password = wanted.contains(user).then(|| target.stored.credential(user, Generated::Password)).transpose()?;
        Ok::<_, RecordError>(users.plan(user, password))
    });
    let (changes, unrecorded): (Vec<_>, Vec<_>) = planned.partition_result();
    let refused = server.apply(&changes.into_iter().flatten().collect::<Vec<_>>()).await.err();
    Ok(unrecorded.into_iter().map(DeploymentError::from).chain(refused.into_iter().flatten().map(DeploymentError::from)).collect())
}
