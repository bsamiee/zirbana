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
            packages = [ pkgs.jq ];
          };
          rust.targets = lib.optional isLinux pkgs.pkgsMusl.stdenv.hostPlatform.rust.rustcTarget;
        in
        {
          packages = lib.optionalAttrs isLinux (import ./images/postgres/image.nix { inherit lib pkgs; });

          # --- [ENVIRONMENTS]

          devEnvs = {
            pack = sdk // {
              packages = sdk.packages ++ [ pkgs.unzip ];
            };
            publish = sdk // {
              node.packageManager = null;
              packages = sdk.packages ++ [ pkgs.local.uv ];
            };
            engine = {
              python.sync = false;
              rust = rust // {
                components = [ "rust-src" ];
              };
              packages = lib.optional isLinux pkgs.zig;
            };
            pins.packages = [
              pkgs.gh-actions-lock
              pkgs.jactionlint
            ];
            regctl.packages = [ pkgs.regclient.regctl ];
            default = sdk // {
              inherit rust;
              python = { };
              packages = sdk.packages ++ [
                pkgs.local.cargo-nextest
                pkgs.local.ruff
                pkgs.local.ty
                pkgs.shellcheck
              ];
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
        };
    };
}
