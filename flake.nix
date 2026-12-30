{
  description = "Declare whole backends: machines, networks, databases, apps, daemons and background work";

  # --- [INPUTS] -------------------------------------------------------------------------

  inputs = {
    platform.url = "github:bsamiee/Parametric_Forge";
    flake-parts.follows = "platform/flake-parts";
    nixpkgs.follows = "platform/nixpkgs";
  };

  # --- [OUTPUTS] ------------------------------------------------------------------------

  outputs =
    inputs:
    inputs.flake-parts.lib.mkFlake { inherit inputs; } {
      imports = [ inputs.platform.flakeModules.default ];

      perSystem =
        {
          lib,
          pkgs,
          ...
        }:
        let
          inherit (pkgs.stdenv.hostPlatform) isLinux;
          sdk = {
            node = { };
            dotnet = { };
          };
        in
        {
          packages = lib.optionalAttrs isLinux (import ./images/postgres/image.nix { inherit lib pkgs; });

          # --- [ENVIRONMENTS]

          devEnvs = {
            release = sdk // {
              rust = {
                components = [ ];
                targets = [ ];
              };
              packages = [
                pkgs.local.uv
                pkgs.unzip
                pkgs.gnutar
                pkgs.gzip
              ];
            };
            engine = {
              python.sync = false;
              rust = {
                components = [ ];
                targets = lib.optional isLinux pkgs.pkgsMusl.stdenv.hostPlatform.rust.rustcTarget;
              };
              packages = lib.optional isLinux pkgs.zig;
            };
            pins.packages = [
              pkgs.gh-actions-lock
              pkgs.local.arbitre
              pkgs.renovate
            ];
            default = sdk // {
              rust.targets = [ ];
              python = { };
              packages = [
                pkgs.cargo-edit
                pkgs.jujutsu
                pkgs.local.cargo-nextest
                pkgs.local.ruff
                pkgs.local.ty
              ]
              ++ lib.optional isLinux pkgs.gitMinimal;
              variables = {
                DOPPLER_CONFIG = "dev";
                DOPPLER_PROJECT = "zirbana";
                PYTHONPATH = "$PRJ_ROOT/sdks/python/zirbana/python";
                UV_NO_INSTALL_WORKSPACE = "1";
              };
              links.".cache/lint" = "${inputs.platform.lib.mkLintHome pkgs}/.config";
            };
          };

          # --- [SANDBOX]

          devSandbox = {
            docker = true;
            warm = [
              "cargo test --workspace --no-run"
              "cargo clippy --workspace --all-targets --all-features"
            ];
            definition = rec {
              project.name = "zirbana";
              sandbox = {
                environment = project.name;
                machine = "xlarge";
              };
              base.environment = "bp-builder";
              run = {
                env.CARGO_INCREMENTAL = "0";
                github_token = true;
                shards."cargo nextest run" = [ ];
              };
            };
          };
        };
    };
}
