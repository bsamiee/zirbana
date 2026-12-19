{
  description = "Declare whole backends: machines, networking, parts, apps, daemons, workers";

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
        nixos-apple-silicon.follows = "";
        nixos-wsl.follows = "";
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
        ./nix/postgres.nix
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
            base = {
              packages = [ pkgs.bash ] ++ lib.optionals isLinux [ pkgs.perl pkgs.pkg-config ];
              variables = lib.optionalAttrs isLinux {
                PKG_CONFIG_PATH = lib.makeSearchPath "lib/pkgconfig" [ pkgs.openssl.dev ];
              };
            };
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
              packages = [ pkgs.jq ] ++ lib.optional isLinux pkgs.zig;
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
              packages = [ pkgs.regclient.regctl ];
            };
            default = {
              requires = [
                "install"
                "regctl"
              ];
              rust = { };
              packages = [
                pkgs.local.cargo-nextest
                pkgs.local.ty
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
