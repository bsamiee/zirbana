use core::error::Error;
use std::collections::BTreeSet;

use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::decoding::read;

use super::engine;

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_seed_that_cannot_run_is_refused_in_the_plan() -> Result<(), Box<dyn Error>> {
    let (root, home) = (TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, TempDir::new_in("/tmp")?);
    let definition = json!({
        "schema": env!("CARGO_PKG_VERSION"),
        "backend": "tools",
        "apps": [{
            "id": "app:shop",
            "source": { "image": { "reference": format!("registry.invalid/shop@sha256:{}", "0".repeat(64)) } },
            "resources": { "db": { "postgres": {} } },
            "processes": { "serve": { "entry": ["serve"] }, "fill": { "entry": ["fill"], "run": { "seed": "db" } } }
        }],
        "environments": [{
            "id": "environment:production",
            "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "127.0.0.1", "port": 1 } } }],
            "hosted": [{ "digitalocean.postgres": { "region": "nyc3", "size": "db-s-1vcpu-1gb" } }]
        }]
    });
    fs_err::write(root.path().join("backend.ts"), format!("export default {definition};\n"))?;
    let output = engine(home.path()).current_dir(&root).args(["plan", "--json", "production"]).output()?;
    let report = read::<Value>(&output.stdout).map_err(|error| format!("{error}: {}", String::from_utf8_lossy(&output.stderr)))?;
    let texts = report.to_string();
    let refusals = texts.split('"').filter(|text| text.contains("app:shop/process:fill") && text.contains("seed")).collect::<BTreeSet<_>>();
    assert!(!refusals.is_empty(), "{report:#}");
    Ok(())
}
