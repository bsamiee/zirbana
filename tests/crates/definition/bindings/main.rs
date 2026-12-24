use core::error::Error;
use std::path::Path;
use std::process::Command;

use rstest::rstest;
use tempfile::TempDir;

// --- [VALUES] --------------------------------------------------------------------------

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");

// --- [OPERATIONS] ----------------------------------------------------------------------

const TYPESCRIPT: &str = "
route(shop.processes.web);
place(shop.processes.web, { on: primary });
receive(queue('invoices', { from: ledger }), { database: warehouse });
queue({ database: ledger });
route({ port: 3000 });
place({ port: 3000 }, { on: primary });
route(shop.processes.absent);
receive(queue());
receive(invoices, { database: invoices });
queue({ database: invoices });
queue('invoices', { database: ledger });
";

fn typescript_diagnostics(file: &Path, source: &str) -> Result<(), Box<dyn Error>> {
    let output = Command::new(Path::new(ROOT).join("node_modules/.bin/tsc"))
        .args(["--noEmit", "--strict", "--exactOptionalPropertyTypes", "--module", "nodenext", "--allowImportingTsExtensions", "--types", "node", "--pretty", "false"])
        .arg(file)
        .output()?;
    let printed = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    let expected = [
        ("route({ port: 3000 });", "TS2345"),
        ("place({ port: 3000 }, { on: primary });", "TS2345"),
        ("route(shop.processes.absent);", "TS2339"),
        ("receive(queue());", "TS2345"),
        ("receive(invoices, { database: invoices });", "TS2322"),
        ("queue({ database: invoices });", "TS2769"),
        ("queue('invoices', { database: ledger });", "TS2353"),
    ];
    let lines = source.lines().collect::<Vec<_>>();
    let errors = printed.lines().filter(|line| line.contains("error TS")).collect::<Vec<_>>();
    let diagnostics = errors
        .iter()
        .filter_map(|entry| {
            let (location, message) = entry.split_once(": error ")?;
            let (path, position) = location.rsplit_once('(')?;
            let (row, _) = position.split_once(',')?;
            let (code, _) = message.split_once(':')?;
            let index = row.parse::<usize>().ok()?.checked_sub(1)?;
            Some((Path::new(path).file_name(), lines.get(index).copied(), code))
        })
        .collect::<Vec<_>>();
    assert!(!output.status.success(), "{printed}");
    assert_eq!(errors.len(), diagnostics.len(), "{printed}");
    assert_eq!(diagnostics, expected.map(|(line, code)| (file.file_name(), Some(line), code)), "{printed}");
    Ok(())
}

fn python_diagnostics(file: &Path, _: &str) -> Result<(), Box<dyn Error>> {
    let output = Command::new("ty").args(["check", "--project", ROOT, "--extra-search-path"]).arg(Path::new(ROOT).join("sdks/python/zirbana/python")).arg(file).output()?;
    assert!(output.status.success(), "{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    Ok(())
}

const PYTHON: &str = r#"
from zirbana import Process

route(shop["processes"]["web"])
place(shop["processes"]["web"], on=primary)
receive(queue("invoices", from_=ledger), database=warehouse)
queue(database=ledger)
plain: Process = {"port": 3000}
route(plain)  # ty: ignore[invalid-argument-type]
place(plain, on=primary)  # ty: ignore[invalid-argument-type]
receive(queue())  # ty: ignore[invalid-argument-type]
receive(invoices, database=invoices)  # ty: ignore[invalid-argument-type]
queue(database=invoices)  # ty: ignore[invalid-argument-type]
queue("invoices", database=ledger)  # ty: ignore[no-matching-overload]
"#;

#[rstest]
#[case::typescript(include_str!("../../../fixtures/definitions/queue-homes/backend.ts"), "backend.ts", TYPESCRIPT, typescript_diagnostics)]
#[case::python(include_str!("../../../fixtures/definitions/queue-homes/backend.py"), "backend.py", PYTHON, python_diagnostics)]
fn sdk_consumers_distinguish_attached_processes_and_queue_forms(
    #[case] definition: &str,
    #[case] filename: &str,
    #[case] consumer: &str,
    #[case] compile: fn(&Path, &str) -> Result<(), Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let file = project.path().join(filename);
    let source = format!("{definition}\n{consumer}");
    fs_err::write(&file, &source)?;
    compile(&file, &source)
}
