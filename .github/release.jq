# --- [OPERATIONS] -----------------------------------------------------------------------

def engine($prefix):
    select(startswith($prefix))
    | ltrimstr($prefix) as $platform
    | ($platform | split("-")) as [$os, $cpu]
    | {arm64: "aarch64", x64: "x86_64"}[$cpu] as $arch
    | {
        package: .,
        $platform,
        artifact: "engine-\($platform)",
        system: "\($arch)-\($os)",
        target: "\($arch)-\({darwin: "apple-darwin", linux: "unknown-linux-musl"}[$os])",
        wheel: ({linux: "--zig --auditwheel check --compatibility manylinux2014 musllinux_1_2"}[$os] // "")
      };

def builds($engines):
    .artifacts
    | map(select(.expired | not))
    | select([$engines[].artifact] - map(.name) == [])
    | first.workflow_run.id;

def plan:
    . as [{workspace: {package: {$version}}, npm: {$name, $optionalDependencies}}]
    | ($optionalDependencies | keys | map(engine("@\($name)/cli-"))) as $engines
    | (select($ENV.GITHUB_REF_TYPE == "tag" and $ENV.GITHUB_REF_NAME != "v\($version)") | error("tag \($ENV.GITHUB_REF_NAME) names another version than \($version)")),
      "version=\($version)",
      "npm=\($name)",
      "tag=\(if $version | split("+")[0] | contains("-") then "next" else "latest" end)",
      "engines=\({include: $engines} | tojson)",
      "built=\(first(.[1:][] | builds($engines)) // "")";
