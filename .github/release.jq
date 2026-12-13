# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [ENGINE_MATRIX]

def engine_matrix:
    "--zig --auditwheel check --compatibility manylinux2014 musllinux_1_2" as $musl
    | {
        include: [
          {name: "macOS arm64", runner: "xcode-27", target: "aarch64-apple-darwin", os: "darwin", cpu: "arm64", rid: "osx-arm64", wheel: ""},
          {name: "Linux x64", runner: "ubuntu-26.04", target: "x86_64-unknown-linux-musl", os: "linux", cpu: "x64", rid: "linux-x64", wheel: $musl},
          {name: "Linux arm64", runner: "ubuntu-26.04-arm", target: "aarch64-unknown-linux-musl", os: "linux", cpu: "arm64", rid: "linux-arm64", wheel: $musl}
        ]
      };

# --- [MANIFESTS]

def platform_manifest($version; $os; $cpu):
    {
      name: "@\(.name)/cli-\($os)-\($cpu)",
      version: $version,
      description: "The \(.name) engine for \($os) on \($cpu)",
      license,
      repository,
      os: [$os],
      cpu: [$cpu],
      files: ["zirbana"]
    };

def launcher_manifest($version; platforms):
    .version = $version
    | .optionalDependencies = ([platforms | {key: .name, value: .version}] | from_entries);
