# --- [OPERATIONS] -----------------------------------------------------------------------

def engine:
    (split("-") | {os: .[1], cpu: .[2]}) as {$os, $cpu}
    | {arm64: "aarch64", x64: "x86_64"}[$cpu] as $arch
    | {
        platform: "\($os)-\($cpu)",
        system: "\($arch)-\($os)",
        target: "\($arch)-\({darwin: "apple-darwin", linux: "unknown-linux-musl"}[$os])",
        wheel: ({linux: "--zig --auditwheel check --compatibility manylinux2014 musllinux_1_2"}[$os] // "")
      };

def plan:
    . as {workspace: {package: {$version}}, npm: {$optionalDependencies}}
    | (select($ENV.GITHUB_REF_TYPE == "tag" and $ENV.GITHUB_REF_NAME != "v\($version)") | error("tag \($ENV.GITHUB_REF_NAME) names another version than \($version)")),
      "version=\($version)",
      "tag=\(if $version | split("+")[0] | contains("-") then "next" else "latest" end)",
      "engines=\({include: [$optionalDependencies | keys[] | engine]} | tojson)";
