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
          config,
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
            pack = sdk // {
              packages = [
                pkgs.jq
                pkgs.unzip
              ];
            };
            publish = sdk // {
              node.packageManager = null;
              packages = [
                pkgs.jq
                pkgs.local.uv
              ];
            };
            engine = {
              python.sync = false;
              rust = {
                components = [ "rust-src" ];
                targets = lib.optional isLinux pkgs.pkgsMusl.stdenv.hostPlatform.rust.rustcTarget;
              };
              packages = lib.optional isLinux pkgs.zig;
            };
            pins.packages = [
              pkgs.gh-actions-lock
              pkgs.jactionlint
            ];
            regctl.packages = [ pkgs.regclient.regctl ];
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
                RUST_BACKTRACE = "1";
                RUST_LIB_BACKTRACE = "0";
                UV_NO_INSTALL_WORKSPACE = "1";
              };
              links = {
                ".cache/editor-tools" = "${config.devShells.default.editorTools}";
                ".cache/lint" = "${inputs.platform.lib.mkLintHome pkgs}/.config";
              };
            };
          };

          # --- [SANDBOX]

          devSandbox = {
            docker = true;
            programs = [
              "pytest"
              "tsc"
            ]
            ++ lib.optional isLinux "oxlint";
            warm = [
              "cargo test --workspace --no-run"
              "cargo test -p zirbana-cli --test host --no-run"
              "cargo clippy --workspace --all-targets --all-features"
            ];
            definition = {
              project.name = "zirbana";
              build.output_dirs = [
                ".cache/.build"
                "target"
              ];
              base = {
                max_age_hours = 6;
                stale_inputs = [ "Cargo.lock" ];
              };
            };
          };
        };
    };
}
