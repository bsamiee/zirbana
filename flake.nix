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
      nixpkgs,
      ...
    }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [
        "aarch64-darwin"
        "aarch64-linux"
        "x86_64-linux"
      ];
      imports = [ platform.flakeModules.envs ];

      # --- [ROUTES] -----------------------------------------------------------------------

      devEnvs = {
        routes.default = [ "." ];
        routeWatches = [ "rust-toolchain.toml" ];
      };

      perSystem =
        {
          lib,
          pkgs,
          system,
          ...
        }:
        let
          dotnet = pkgs.dotnetCorePackages.sdk_11_0-bin;
          nightly = ./rust-toolchain.toml;
          gate = [
            "rust"
            "stable"
            "python"
            "javascript"
            "dotnet"
            "actions"
            "nextest"
            "gate"
          ];
        in
        {
          _module.args.pkgs = import nixpkgs {
            inherit system;
            overlays = [ platform.overlays.default ];
          };

          # --- [DEVSHELLS] ----------------------------------------------------------------

          devEnvs = {
            slices = {
              rust = {
                rust.default = nightly;
                packages = with pkgs; [
                  cmake
                  local.cargo-zigbuild
                  pkg-config
                  zig
                ];
                variables.RUSTUP_TOOLCHAIN = null;
              };

              stable.rust = {
                default = nightly;
                stable = {
                  channel = "stable";
                  profile = "minimal";
                  components = [ "clippy" ];
                };
              };

              python = {
                python.primary = pkgs.python315;
                packages = [ pkgs.local.uv ];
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
                setup = [
                  {
                    name = "hk";
                    run = "hk install";
                  }
                ];
              };
            };

            shells = {
              default = gate ++ [
                "json"
                "registry"
                "workspace"
              ];
              ci-gate = gate ++ [ "json" ];
              ci-engine = [
                "json"
                "rust"
                "python"
              ];
              ci-npm = [
                "javascript"
                "json"
              ];
              ci-nuget = [ "dotnet" ];
              ci-pypi = [ "python" ];
              ci-pins = [
                "actions"
                "json"
              ];
              ci-member = [
                "rust"
                "nextest"
              ];
              ci-member-pins = [
                "json"
                "rust"
              ];
              ci-regctl = [
                "json"
                "registry"
              ];
            };
          };

          # --- [OUTPUTS] ------------------------------------------------------------------

          formatter = pkgs.nixfmt-tree;
          checks = {
            treefmt = pkgs.nixfmt-tree.check (
              lib.fileset.toSource {
                root = ./.;
                fileset = ./flake.nix;
              }
            );
            flake-lock =
              let
                findings = platform.lib.checkFlakeLock {
                  lockFile = ./flake.lock;
                  allowedExtraNixpkgs = [ "platform" ];
                };
                bad = lib.filterAttrs (_: findingsForRule: findingsForRule != [ ]) findings;
              in
              assert lib.assertMsg (bad == { }) "flake.lock hygiene failed: ${builtins.toJSON bad}";
              pkgs.writeText "flake-lock-ok" "ok\n";
          };
        };
    };
}
