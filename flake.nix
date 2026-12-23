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
      imports = [
        inputs.platform.flakeModules.default
        ./images/postgres/image.nix
      ];

      perSystem =
        {
          config,
          lib,
          pkgs,
          ...
        }:
        let
          inherit (pkgs.stdenv.hostPlatform) isLinux;
        in
        {

          # --- [ENVIRONMENTS]

          devEnvs = {
            pack = {
              node = { };
              dotnet = { };
              packages = [
                pkgs.jq
                pkgs.unzip
              ];
            };
            publish = {
              requires = [ "pack" ];
              packages = [ pkgs.local.uv ];
            };
            engine = {
              python = { };
              rust = {
                components = [ ];
                targets = lib.optional isLinux pkgs.pkgsMusl.stdenv.hostPlatform.rust.rustcTarget;
              };
              packages = lib.optional isLinux pkgs.zig;
            };
            pins.packages = [
              pkgs.gh-actions-lock
              pkgs.jactionlint
            ];
            regctl.packages = [ pkgs.regclient.regctl ];
            default = {
              requires = [
                "pack"
                "engine"
              ];
              rust.targets = [ ];
              packages = [
                pkgs.local.cargo-nextest
                pkgs.local.ruff
                pkgs.local.ty
              ];
              variables = {
                DOPPLER_CONFIG = "dev";
                DOPPLER_PROJECT = "zirbana";
                PYTHONPATH = "$PRJ_ROOT/sdks/python/zirbana/python";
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
