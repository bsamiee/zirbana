use std::path::Path;
use std::process::Command;

use rstest::rstest;
use tempfile::TempDir;

use super::{Failure, ROOT, passed, typed};

const TYPESCRIPT: &str = r#"
route(shop.processes.web);
place(shop.processes.web, { on: primary });
receive(queue('invoices', { from: ledger }));
// @ts-expect-error
route({ port: 3000 });
// @ts-expect-error
place({ port: 3000 }, { on: primary });
// @ts-expect-error
route(shop.processes.absent);
// @ts-expect-error
receive(queue());
// @ts-expect-error
queue({ database: invoices });
// @ts-expect-error
queue('invoices', { database: ledger });
"#;

const PYTHON: &str = r#"
from zirbana import Process

route(shop["processes"]["web"])
place(shop["processes"]["web"], on=primary)
receive(queue("invoices", from_=ledger))
plain: Process = {"port": 3000}
route(plain)  # ty: ignore[invalid-argument-type]
place(plain, on=primary)  # ty: ignore[invalid-argument-type]
receive(queue())  # ty: ignore[invalid-argument-type]
queue(database=invoices)  # ty: ignore[no-matching-overload]
queue("invoices", database=ledger)  # ty: ignore[no-matching-overload]
"#;

#[rstest]
#[case::typescript(include_str!("../fixtures/definitions/queue-homes/backend.ts"), "backend.ts", TYPESCRIPT, |_: &Path, file: &Path| {
    passed(Command::new(Path::new(ROOT).join("node_modules/.bin/tsc"))
        .args(["--noEmit", "--strict", "--exactOptionalPropertyTypes", "--module", "nodenext"])
        .arg(file))
})]
#[case::python(include_str!("../fixtures/definitions/queue-homes/backend.py"), "backend.py", PYTHON, |_: &Path, file: &Path| typed(&Path::new(ROOT).join("packages/python/zirbana/python"), &[file]))]
fn sdk_consumers_distinguish_attached_processes_and_queue_forms(
    #[case] definition: &str,
    #[case] filename: &str,
    #[case] consumer: &str,
    #[case] compile: fn(&Path, &Path) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let file = project.path().join(filename);
    fs_err::write(&file, format!("{definition}\n{consumer}"))?;
    compile(project.path(), &file)
}
