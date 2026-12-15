{
  description = "Declare whole backends: machines, networking, parts, apps, daemons, workers";

  # --- [INPUTS] -------------------------------------------------------------------------

  inputs = {
    platform = {
      url = "github:bsamiee/Parametric_Forge";
      inputs = {
        nix-darwin.follows = "";
        home-manager.follows = "";
        nix-index-database.follows = "";
        disko.follows = "";
        llm-agents.follows = "";
        nixos-apple-silicon.follows = "";
        nixos-wsl.follows = "";
        opnix.follows = "";
        preservation.follows = "";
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
        ./nix/postgres.nix
      ];
      devEnvs.repository = "zirbana";

      perSystem =
        { lib, pkgs, ... }:
        let
          inherit (pkgs.stdenv.hostPlatform) isLinux;
          compiler = lib.optional isLinux pkgs.stdenv.cc;
        in
        {

          # --- [SLICES]

          devEnvs.slices = {
            base.packages = [ pkgs.bash ];
            # Cargo builds the one source wheel, so uv shares the compiler and SDK of every other Cargo step
            python = {
              requires = [ "base" ];
              python.sdk = null;
            };
            pack = {
              requires = [ "base" ];
              node.packageManager = pkgs.local.pnpm;
              dotnet = { };
              packages = [ pkgs.jq ];
            };
            install.requires = [
              "python"
              "pack"
            ];
            engine = {
              requires = [ "python" ];
              rust = {
                components = [ ];
                targets = lib.optional isLinux pkgs.pkgsMusl.stdenv.hostPlatform.rust.rustcTarget;
              };
              packages = [ pkgs.jq ] ++ compiler ++ lib.optional isLinux pkgs.zig;
            };
            pins = {
              requires = [ "base" ];
              packages = [
                pkgs.gh-actions-lock
                pkgs.jactionlint
                pkgs.jq
                pkgs.shellcheck
              ];
            };
            regctl = {
              requires = [ "base" ];
              packages = [
                pkgs.nix-fast-build
                pkgs.regclient.regctl
              ];
            };
            gate-test = {
              requires = [ "install" ];
              rust = { };
              packages = [
                pkgs.cargo-insta
                pkgs.local.cargo-nextest
                pkgs.local.ty
                pkgs.sccache
              ]
              ++ compiler;
            };
            gate-lint = {
              requires = [ "base" ];
              rust.aliases.stable = {
                channel = "stable";
                components = [ "clippy" ];
              };
              packages = [
                pkgs.local.cargo-nextest
                pkgs.sccache
              ]
              ++ compiler
              ++ lib.optionals isLinux [
                pkgs.local.cargo-zigbuild
                pkgs.zig
              ];
            };
            gate.requires = [
              "gate-test"
              "gate-lint"
            ];
            lint = {
              requires = [ "pins" ];
              packages = [
                pkgs.cargo-deny
                pkgs.cargo-shear
                pkgs.local.cargo-dylint
                pkgs.local.ruff
                pkgs.local.tombi
              ];
            };
            default = {
              requires = [
                "gate"
                "lint"
                "regctl"
              ];
              packages = [
                pkgs.cargo-mutants
              ]
              ++ lib.optionals (!isLinux) [
                pkgs.local.cargo-zigbuild
                pkgs.zig
              ];
            };
          };

          # --- [SHELLS]

          devEnvs.shells.default = [ "default" ];
        };
    };
}
