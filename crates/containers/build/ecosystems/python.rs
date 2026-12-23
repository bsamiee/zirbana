pub(super) mod uv;

use core::iter;

use itertools::Itertools;

use crate::definition::{Steps, Workspace, cached, copy, packaged, quote};
use crate::ecosystems::{BuildInputs, in_repository};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn steps(Workspace { folder, member, root }: Workspace<'_>, inputs: &BuildInputs, custom: bool) -> Steps {
    const PYTHON: &str = "/python";
    const CACHE: &[&str] = &["/root/.cache/uv"];
    let project = quote(if member.is_empty() { "." } else { member });
    let venv = format!("{root}/.venv");
    let search = venv.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$");
    let runtime = [copy("build", PYTHON, PYTHON), copy("build", &venv, &venv), format!("ENV PATH=\"{search}/bin:$PATH\"")];
    Steps {
        prelude: Some(format!("ENV UV_COMPILE_BYTECODE=1 UV_LINK_MODE=copy UV_PYTHON_INSTALL_DIR={PYTHON} UV_PYTHON_PREFERENCE=only-managed")),
        install: Some(cached(CACHE, &format!("uv sync --project {project} --frozen --no-install-local{}", if custom { "" } else { " --no-dev" }))),
        package: Some(cached(CACHE, &format!("uv sync --project {project} --locked --no-editable --no-dev"))),
        output: in_repository(folder),
        runtime: iter::chain(runtime, (!inputs.installed).then(|| packaged(&in_repository(folder)))).join("\n"),
        ..
    }
}
