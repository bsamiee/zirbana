include "format";

# --- [CONSTANTS] -----------------------------------------------------------------------

def darwin_pattern:
    "^((Cargo\\.(toml|lock)|rust-toolchain\\.toml|clippy\\.toml|pnpm-lock\\.yaml|uv\\.lock|flake\\.(nix|lock)|\\.github/(workflows/gate\\.yml|gate\\.jq))$|(\\.(cargo|config)|crates|xtask|tests|packages)/)";

# --- [OPERATIONS] -----------------------------------------------------------------------

def gate_matrix($event; $ref; $base):
    ($event == "workflow_dispatch"
      or ($event == "push" and $ref == "refs/heads/main")
      or ($base == "")
      or any(.[]; test(darwin_pattern))) as $darwin
    | [
        {
          name: "Linux x64",
          runner: "ubuntu-26.04",
          timeout: 30,
          host: "linux",
          profile: "default"
        },
        (select($darwin) | {
          name: "macOS arm64",
          runner: "xcode-27",
          timeout: 35,
          host: "darwin",
          profile: "hosted-mac"
        })
      ];

def gate_summary($host):
    .tasks as $tasks
    | "### [GATE_TASKS]",
      "",
      "Host `\($host)` evaluated \($tasks | length) tasks:",
      "",
      ($tasks | sort_by(.id) | map({
        task: "`\(.id)`",
        status: "`\(.status)`",
        duration: (.duration_ms / 1000 | duration)
      }) | table({duration: "-:"}));

def gate_errors:
    .tasks
    | map(select(.status != "passed"))
    | .[0:10][]
    | "::error title=Gate task \(.id) failed::\((.stderr_tail | split("\n") | map(select(length > 0)) | .[-1] // "failed") | gsub("[\r\n]+"; " "))";
