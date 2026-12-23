use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::{NEVec, NonEmptyArrayExt};
use secrecy::SecretString;
use zirbana::app::process::{Http, HttpPath, Probe, Ready, Stop};
use zirbana_placement::catalog::Generated;

use super::ServiceDefinition;

// --- [VALUES] --------------------------------------------------------------------------

const PORT: NonZero<u16> = NonZero::new(8333).unwrap();
const VOLUME: &str = "/data";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn services(secrets: &BTreeMap<Generated, SecretString>) -> NEVec<ServiceDefinition> {
    let port = format!("-s3.port={PORT}");
    let command = [
        "mini",
        "-s3",
        "-ip=127.0.0.1",
        "-ip.bind=0.0.0.0",
        port.as_str(),
        "-master.volumeSizeLimitMB=1024",
        "-master.telemetry=false",
        "-webdav=false",
        "-admin.ui=false",
        "-admin.port.legacy=0",
        "-s3.port.iceberg=0",
        "-s3.port.lance=0",
        "-s3.autoCreateBucket=false",
        "-s3.iam.readOnly=false",
        "-metricsPort=9327",
    ];
    let env = [(Generated::AccessKeyId, "AWS_ACCESS_KEY_ID"), (Generated::SecretAccessKey, "AWS_SECRET_ACCESS_KEY"), (Generated::KeyEncryptionKey, "WEED_S3_SSE_KEK")];
    NEVec::new(ServiceDefinition {
        command: command.map(str::to_owned).into_nonempty_vec(),
        env: env.into_iter().filter_map(|(word, variable)| secrets.get(&word).map(|secret| (word, (variable, secret.clone())))).collect(),
        variables: &[("WEED_MASTER_VOLUME_GROWTH_COPY_1", "1")],
        port: PORT,
        volume: Some(VOLUME),
        ready: ready(PORT),
        stop: Stop { .. },
        ..
    })
}

pub(super) const fn ready(port: NonZero<u16>) -> Ready<NonZero<u16>> {
    const HEALTHZ: HttpPath = HttpPath::from_static("/healthz");
    Ready::Probe { probe: Probe::Http(Http { port, path: HEALTHZ }), .. }
}
