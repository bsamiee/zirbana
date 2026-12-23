pub(super) mod uv;

use core::iter;

use itertools::Itertools;

use crate::definition::{Steps, Workspace, copy, packaged};
use crate::ecosystems::{BuildInputs, in_repository};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn steps(Workspace { folder, member, root }: Workspace<'_>, inputs: &BuildInputs, custom: bool) -> Result<Steps, shlex::QuoteError> {
    const PYTHON: &str = "/python";
    let project = shlex::try_quote(if member.is_empty() { "." } else { member })?;
    let venv = format!("{root}/.venv");
    let search = venv.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$");
    let runtime = [copy("build", PYTHON, PYTHON), copy("build", &venv, &venv), format!("ENV PATH=\"{search}/bin:$PATH\"")];
    Ok(Steps {
        prelude: Some(format!("ENV UV_COMPILE_BYTECODE=1 UV_LINK_MODE=copy UV_PYTHON_INSTALL_DIR={PYTHON} UV_PYTHON_PREFERENCE=only-managed")),
        install: Some(format!("uv sync --project {project} --frozen --no-install-local{}", if custom { "" } else { " --no-dev" })),
        stores: &["/root/.cache/uv"],
        package: Some(format!("uv sync --project {project} --locked --no-editable --no-dev")),
        output: in_repository(folder),
        runtime: iter::chain(runtime, (!inputs.installed).then(|| packaged(&in_repository(folder)))).join("\n"),
        ..
    })
}
