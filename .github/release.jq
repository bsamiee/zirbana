# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [PLAN]

def engine:
    capture("^(?<arch>[^-]+)-[^-]+-(?<os>[^-]+)") as {$arch, $os}
    | {
        target: .,
        platform: "\($os)-\({aarch64: "arm64", x86_64: "x64"}[$arch])",
        system: "\($arch)-\($os)",
        wheel: ({linux: "--zig --auditwheel check --compatibility manylinux2014 musllinux_1_2"}[$os] // "")
      };

def plan:
    . as [{workspace: {package: {$version}}}, {toolchain: {$targets}}]
    | (select($ENV.GITHUB_REF_TYPE == "tag" and $ENV.GITHUB_REF_NAME != "v\($version)") | error("tag \($ENV.GITHUB_REF_NAME) names another version than \($version)")),
      "version=\($version)",
      "tag=\(if $version | split("+")[0] | contains("-") then "next" else "latest" end)",
      "engines=\({include: [$targets[] | engine]} | tojson)";

# --- [MANIFESTS]

def platform_manifest($version; $platform):
    ($platform | split("-")) as [$os, $cpu]
    | {
        name: "@\(.name)/cli-\($platform)",
        $version,
        description: "The \(.name) engine for \($os) on \($cpu)",
        license,
        repository,
        os: [$os],
        cpu: [$cpu],
        files: [.name]
      };

def launcher_manifest($version; platforms):
    del(.devDependencies)
    | ((.exports, .imports, .sideEffects)[] | select(endswith(".ts"))) |= "./dist/\(ltrimstr("./") | rtrimstr(".ts")).js"
    | . + {
        $version,
        bin: {(.name): "dist/launcher.js"},
        files: ["dist/**/*.js", "dist/**/*.d.ts"],
        optionalDependencies: add(platforms | {(.name): .version})
      };
