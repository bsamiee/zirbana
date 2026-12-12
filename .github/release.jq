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
