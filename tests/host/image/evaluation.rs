use core::assert_matches;
use core::error::Error;
use std::collections::BTreeMap;

use tempfile::TempDir;
use zirbana_build::BuildError;
use zirbana_build::ecosystems::evaluation::Evaluation;
use zirbana_docker::DockerError;
use zirbana_docker::containers::helpers::IMAGES;

use crate::image::evaluator;
use crate::support::endpoint::local_docker;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_answer_is_shared_by_callers_and_later_runs_until_an_input_changes() -> Result<(), Box<dyn Error>> {
    const DRAW: &str = "cat seed; od -An -N16 -tx1 /dev/urandom";
    let (docker, readings) = (local_docker().await?, TempDir::new()?);
    let platform = docker.daemon().await?.platform;
    let asked = |seed: &'static [u8], script: &str| Evaluation {
        image: &IMAGES.curl.reference,
        files: BTreeMap::from([("seed", seed)]),
        folder: "/repo".to_owned(),
        command: ["sh", "-c", script].map(str::to_owned).into(),
        ..
    };
    let folder = readings.path().join("readings");
    let first = evaluator(&docker, &folder, readings.path())?;
    let (one, other) = tokio::join!(first.run(&docker, &platform, asked(b"alpha", DRAW)), first.run(&docker, &platform, asked(b"alpha", DRAW)));
    let later = evaluator(&docker, &folder, readings.path())?;
    let (one, repeated, changed) = (one?, later.run(&docker, &platform, asked(b"alpha", DRAW)).await?, later.run(&docker, &platform, asked(b"bravo", DRAW)).await?);
    assert_eq!((&other?, &repeated), (&one, &one), "the bytes one evaluation drew");
    assert!(one.starts_with(b"alpha") && changed.starts_with(b"bravo") && one.get(5..) != changed.get(5..));
    let refused = later.run(&docker, &platform, asked(b"alpha", "echo printed; echo refused >&2; exit 3")).await;
    assert_matches!(refused, Err(BuildError::Docker(DockerError::Exited { status: 3, stderr, .. })) if stderr == "refused\n");
    Ok(())
}
