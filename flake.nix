{
  description = "Declare whole backends: machines, networking, parts, apps, daemons, workers";

  inputs = {
    platform = {
      url = "github:bsamiee/Parametric_Forge";
      inputs.nix-darwin.follows = "";
      inputs.home-manager.follows = "";
      inputs.nix-index-database.follows = "";
      inputs.disko.follows = "";
      inputs.deploy-rs.follows = "";
      inputs.niks3.follows = "";
      inputs.llm-agents.follows = "";
    };
    nixpkgs.follows = "platform/nixpkgs";
    flake-parts.follows = "platform/flake-parts";
  };

  outputs =
    inputs@{
      flake-parts,
      platform,
      ...
    }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      imports = [ platform.flakeModules.default ];

      perSystem =
        { lib, pkgs, ... }:
        let
          inherit (pkgs.stdenv.hostPlatform) isLinux;
          dotnet = pkgs.dotnetCorePackages.sdk_11_0-bin;
          rustToolchain = ./rust-toolchain.toml;
          uvLock = ./uv.lock;
          nativeRust = { inherit ((lib.importTOML rustToolchain).toolchain) channel profile; };
          pack = [
            "node"
            "pnpm"
            "dotnet"
          ];
          cross = [
            "native"
            "zig"
          ];
        in
        {
          # --- [DEVSHELLS] ----------------------------------------------------------------

          devEnvs = {
            slices = {
              native = {
                rust = nativeRust;
                watchFiles = [ (baseNameOf rustToolchain) ];
                packages = [
                  pkgs.cmake
                  pkgs.pkg-config
                ]
                ++ lib.optional isLinux pkgs.stdenv.cc;
              };
              zig = {
                packages = [ pkgs.zig ];
                rust = nativeRust // {
                  targets = lib.optional isLinux pkgs.pkgsMusl.stdenv.hostPlatform.rust.rustcTarget;
                };
              };
              zigbuild.packages = [ pkgs.local.cargo-zigbuild ];

              uv.packages = [ pkgs.local.uv ];
              python = {
                watchFiles = [ (baseNameOf uvLock) ];
                python = {
                  primary = platform.lib.envs.selectPython (lib.importTOML uvLock).requires-python [
                    pkgs.python315
                  ];
                  uv.package = pkgs.local.uv;
                };
              };

              node.packages = [ pkgs.nodejs_27 ];
              pnpm.packages = [ pkgs.local.pnpm ];

              dotnet = {
                packages = [ dotnet ];
                variables = {
                  DOTNET_ROOT = "${dotnet}/share/dotnet";
                  DOTNET_CLI_TELEMETRY_OPTOUT = "1";
                  DOTNET_NOLOGO = "1";
                };
              };

              actions.packages = with pkgs; [
                gh-actions-lock
                jactionlint
                shellcheck
              ];

              registry.packages = [ pkgs.regclient.regctl ];
              json.packages = [ pkgs.jq ];
              nextest.packages = [ pkgs.local.cargo-nextest ];

              gate = {
                rust = {
                  default = rustToolchain;
                  stable = {
                    channel = "stable";
                    profile = "minimal";
                    components = [ "clippy" ];
                  };
                };
                packages = with pkgs; [
                  cargo-deny
                  cargo-insta
                  cargo-shear
                  local.cargo-dylint
                  tombi
                  zizmor
                ];
              };

              workspace = {
                packages = with pkgs; [
                  cargo-mutants
                  local.hk
                ];
                setup.hk = "hk install";
              };
            };

            shells = rec {
              default = ci-gate ++ [
                "registry"
                "workspace"
              ];
              ci-gate =
                cross
                ++ pack
                ++ [
                  "zigbuild"
                  "python"
                  "actions"
                  "nextest"
                  "gate"
                  "json"
                ];
              ci-engine =
                [ "native" ]
                ++ lib.optional isLinux "zig"
                ++ [
                  "json"
                  "python"
                ];
              ci-npm = [ "node" ];
              ci-nuget = [ "dotnet" ];
              ci-pypi = [ "uv" ];
              ci-pack = pack ++ [ "json" ];
              ci-release-test = [ "python" ] ++ pack;
              ci-pins = [
                "actions"
                "json"
              ];
              ci-member = [
                "native"
                "nextest"
              ];
              ci-member-pins = cross ++ [
                "zigbuild"
                "json"
              ];
              ci-regctl = [
                "json"
                "registry"
              ];
            };
          };

          # --- [OUTPUTS] ------------------------------------------------------------------

          formatter = pkgs.nixfmt-tree;
          treefmtConfig.checkSrc = lib.fileset.toSource {
            root = ./.;
            fileset = ./flake.nix;
          };
        };
    };
}
