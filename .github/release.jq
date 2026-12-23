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

def platform_manifest($version; $engine):
    {
      name: "@\(.name)/cli-\($engine.os)-\($engine.cpu)",
      $version,
      description: "The \(.name) engine for \($engine.os) on \($engine.cpu)",
      license,
      repository,
      os: [$engine.os],
      cpu: [$engine.cpu],
      files: [.name]
    };

def launcher_manifest($version; $platforms):
    .exports[] |= sub("^\\./(?<entry>.+)\\.ts$"; "./dist/\(.entry).js")
    | . + {
        $version,
        bin: {(.name): "dist/launcher.js"},
        files: ["dist/**/*.js", "dist/**/*.d.ts"],
        optionalDependencies: ($platforms | map({(.name): .version}) | add)
      };

def package_manifests($version; $engines):
    . as $source
    | [$engines[] | . as $engine | $source | platform_manifest($version; $engine)] as $platforms
    | (launcher_manifest($version; $platforms) | tojson),
      ([$engines, $platforms] | transpose[] | .[0].rid, "\(.[0].os)-\(.[0].cpu)", (.[1] | tojson));
