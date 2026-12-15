# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [PLAN]

def engine:
    . as $target
    | capture("^(?<arch>[^-]+)-[^-]+-(?<os>[^-]+)(?:-(?<abi>[^-]+))?$")
    | select(.abi != "gnu") as {$arch, $os}
    | ({aarch64: "arm64", x86_64: "x64"}[$arch] // error({kind: "unsupported_arch", $arch, $target})) as $cpu
    | {
        name: "\($os) \($cpu)",
        $target,
        $os,
        $cpu,
        rid: "\({darwin: "osx"}[$os] // $os)-\($cpu)",
        system: "\($arch)-\($os)",
        wheel: ({linux: "--zig --auditwheel check --compatibility manylinux2014 musllinux_1_2"}[$os] // "")
      };

def plan_data:
    . as [{workspace: {package: {$version}}}, {toolchain: {$targets}}]
    | (select($ENV.GITHUB_REF_TYPE == "tag" and $ENV.GITHUB_REF_NAME != "v\($version)") | error({kind: "untagged", ref: $ENV.GITHUB_REF_NAME, $version})),
      {
        $version,
        tag: ((select($version | split("+")[0] | contains("-")) | "next") // "latest"),
        include: [$targets[] | engine]
      };

def plan:
    plan_data
    | "version=\(.version)",
      "tag=\(.tag)",
      "engine-matrix=\({include} | tojson)";

def plan_emit($publish; $epoch):
    plan_data
    | (
        [
          "version=\(.version)",
          "tag=\(.tag)",
          "source-date=\($epoch)",
          "engine-matrix=\({include} | tojson)"
        ] | join("\n")
      ),
      "### Release plan\n\n| Field | Value |\n| --- | --- |\n| Version | `\(.version)` |\n| npm dist-tag | `\(.tag)` |\n| Publish | `\($publish)` |\n| `SOURCE_DATE_EPOCH` | `\($epoch)` |\n| Targets | `\(.include | map(.rid) | join(", "))` |";

# --- [MANIFESTS]

def platform_manifest($version; $os; $cpu):
    {
      name: "@\(.name)/cli-\($os)-\($cpu)",
      $version,
      description: "The \(.name) engine for \($os) on \($cpu)",
      license,
      repository,
      os: [$os],
      cpu: [$cpu],
      files: [.name]
    };

def launcher_manifest($version; platforms):
    . + {$version, optionalDependencies: (reduce platforms as {$name, $version} ({}; .[$name] = $version))};
