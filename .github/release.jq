include "format";

# --- [OPERATIONS] -----------------------------------------------------------------------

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

def with_optional_platforms($platforms):
    ($platforms | map({(.name): .version}) | add // {}) as $deps
    | .optionalDependencies = $deps;

def release_assets_summary($tag):
    [inputs | capture("^(?<sha256>[0-9a-f]{64})  (?<asset>.+)$")] as $rows
    | select(($rows | length) > 0)
    | "### [RELEASE_ASSETS]",
      "",
      "Release `\($tag)` checksums (\($rows | length) assets):",
      "",
      ($rows | map({asset: "`\(.asset)`", sha256: "`\(.sha256[:12])`"}) | table({}));
