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
          tools = {
            python = { };
            rust.targets = lib.optional isLinux pkgs.pkgsMusl.stdenv.hostPlatform.rust.rustcTarget;
          };
        in
        {

          packages = lib.optionalAttrs isLinux (import ./images/postgres/image.nix { inherit lib pkgs; });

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
            engine = tools // {
              rust = tools.rust // {
                components = [ ];
              };
              packages = lib.optional isLinux pkgs.zig;
            };
            pins.packages = [
              pkgs.gh-actions-lock
              pkgs.jactionlint
            ];
            regctl.packages = [ pkgs.regclient.regctl ];
            default = tools // {
              requires = [ "pack" ];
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
