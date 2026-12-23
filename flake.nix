{
  description = "Declare whole backends: machines, networks, databases, apps, daemons and background work";

  # --- [INPUTS] -------------------------------------------------------------------------

  inputs = {
    rust-overlay.url = "github:oxalica/rust-overlay";
    rust-overlay.inputs.nixpkgs.follows = "nixpkgs";
    platform = {
      url = "github:bsamiee/Parametric_Forge";
      inputs = {
        rust-overlay.follows = "rust-overlay";
        nix-darwin.follows = "";
        home-manager.follows = "";
        nix-index-database.follows = "";
        disko.follows = "";
        llm-agents.follows = "";
        opnix.follows = "";
      };
    };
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
      devEnvs.repository = "zirbana";

      perSystem =
        { lib, pkgs, ... }:
        let
          inherit (pkgs.stdenv.hostPlatform) isLinux;
        in
        {

          # --- [SLICES]

          devEnvs.slices = {
            base.packages = [ pkgs.bash ];
            python = {
              requires = [ "base" ];
              python = { };
              packages = [
                pkgs.local.ruff
                pkgs.local.ty
              ];
              variables = {
                PYTHONPATH = "@root@/sdks/python/zirbana/python";
                UV_CACHE_DIR = "@cache@/uv-abi";
                UV_NO_INSTALL_WORKSPACE = "1";
              };
            };
            pack = {
              requires = [ "base" ];
              node.packageManager = pkgs.local.pnpm;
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
              requires = [ "base" ];
              python = { };
              rust = {
                components = [ ];
                targets = lib.optional isLinux pkgs.pkgsMusl.stdenv.hostPlatform.rust.rustcTarget;
              };
              compilerCache = { };
              packages = lib.optional isLinux pkgs.zig;
            };
            pins = {
              requires = [ "base" ];
              packages = [
                pkgs.gh-actions-lock
                pkgs.jactionlint
              ];
            };
            regctl = {
              requires = [ "base" ];
              packages = [ pkgs.regclient.regctl ];
            };
            default = {
              requires = [
                "python"
                "pack"
                "engine"
                "regctl"
              ];
              rust.targets = [ ];
              packages = [ pkgs.local.cargo-nextest ];
            };
          };

          # --- [SHELLS]

          devEnvs.shells.default = [ "default" ];
        };
    };
}
