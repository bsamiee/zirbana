use std::io;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

// --- [FIXTURES] ------------------------------------------------------------------------

const DEFINITION: &str = "fixtures/definitions/queue-homes";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[test]
fn typescript_can_route_an_attached_process_and_cannot_route_a_plain_record() -> io::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let source = fs_err::read_to_string(root.join("tests").join(DEFINITION).join("backend.ts"))?;
    let used = "
route(shop.processes.web);
// @ts-expect-error
route({ port: 3000 });
// @ts-expect-error
route(shop.processes.absent);
// @ts-expect-error
receive(queue());
// @ts-expect-error
queue({ database: invoices });
// @ts-expect-error
queue('invoices', { database: ledger });
";
    let file = project.path().join("backend.ts");
    fs_err::write(&file, format!("{source}{used}"))?;
    let result = Command::new(root.join("node_modules/.bin/tsc")).args(["--noEmit", "--strict", "--exactOptionalPropertyTypes", "--module", "nodenext"]).arg(file).output()?;
    assert!(
        result.status.success(),
        "the compiler should accept a process belonging to an app and reject the marked calls\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}

#[test]
fn python_routes_a_process_produced_by_an_app() -> io::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let source = fs_err::read_to_string(root.join("tests").join(DEFINITION).join("backend.py"))?;
    let used = r#"
from zirbana import Process

route(shop["processes"]["web"])
plain: Process = {"port": 3000}
route(plain)  # ty: ignore[invalid-argument-type]
receive(queue())  # ty: ignore[invalid-argument-type]
queue(database=invoices)  # ty: ignore[no-matching-overload]
queue("invoices", database=ledger)  # ty: ignore[no-matching-overload]
"#;
    let file = project.path().join("backend.py");
    fs_err::write(&file, format!("{source}{used}"))?;
    let result = Command::new("ty").args(["check", "--project"]).arg(root).arg(file).output()?;
    assert!(
        result.status.success(),
        "the checker should accept a process produced by an app and refuse the marked calls\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}
