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

      # --- [ROUTES] -----------------------------------------------------------------------

      devEnvs = {
        routes.default = [ "." ];
        routeWatches = [ "rust-toolchain.toml" ];
      };

      perSystem =
        { lib, pkgs, ... }:
        let
          dotnet = pkgs.dotnetCorePackages.sdk_11_0-bin;
          nightly = (lib.importTOML ./rust-toolchain.toml).toolchain;
          native = { inherit (nightly) channel profile; };
          cross = [
            "build"
            "musl"
          ];
          gate = [
            "build"
            "zig"
            "zigbuild"
            "checks"
            "python"
            "javascript"
            "dotnet"
            "actions"
            "nextest"
            "gate"
          ];
        in
        {
          # --- [DEVSHELLS] ----------------------------------------------------------------

          devEnvs = {
            slices = {
              build = {
                packages =
                  with pkgs;
                  [
                    cmake
                    pkg-config
                  ]
                  ++ lib.optional stdenv.hostPlatform.isLinux stdenv.cc;
                variables.RUSTUP_TOOLCHAIN = null;
              };
              zig.packages = [ pkgs.zig ];
              zigbuild.packages = [ pkgs.local.cargo-zigbuild ];
              host.rust = native;
              musl.rust = native // {
                targets = lib.optional pkgs.stdenv.hostPlatform.isLinux pkgs.pkgsMusl.stdenv.hostPlatform.rust.rustcTarget;
              };
              checks.rust = {
                default = nightly;
                stable = {
                  channel = "stable";
                  profile = "minimal";
                  components = [ "clippy" ];
                };
              };

              uv.packages = [ pkgs.local.uv ];
              python.python = {
                primary = pkgs.python315;
                uv.package = pkgs.local.uv;
              };

              javascript = {
                packages = [
                  pkgs.nodejs_27
                  pkgs.local.pnpm
                ];
                variables.pnpm_config_manage_package_manager_versions = "false";
              };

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

              gate.packages = with pkgs; [
                cargo-deny
                cargo-insta
                cargo-shear
                local.cargo-dylint
                tombi
                zizmor
              ];

              workspace = {
                packages = with pkgs; [
                  cargo-mutants
                  local.hk
                ];
                setup.hk = "hk install";
              };
            };

            shells = {
              default = gate ++ [
                "json"
                "registry"
                "workspace"
              ];
              ci-gate = gate ++ [ "json" ];
              ci-engine =
                cross
                ++ [
                  "json"
                  "python"
                ]
                ++ lib.optional pkgs.stdenv.hostPlatform.isLinux "zig";
              ci-npm = [
                "javascript"
                "json"
              ];
              ci-nuget = [ "dotnet" ];
              ci-pypi = [ "uv" ];
              ci-release-test = [
                "python"
                "javascript"
                "dotnet"
              ];
              ci-pins = [
                "actions"
                "json"
              ];
              ci-member = [
                "build"
                "host"
                "nextest"
              ];
              ci-member-pins = cross ++ [
                "zig"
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
