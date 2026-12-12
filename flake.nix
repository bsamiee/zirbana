{
  description = "Declare whole backends: machines, networking, parts, apps, daemons, workers";

  inputs = {
    forge = {
      url = "github:bsamiee/Parametric_Forge";
      inputs.nix-darwin.follows = "";
      inputs.home-manager.follows = "";
      inputs.nix-index-database.follows = "";
      inputs.disko.follows = "";
      inputs.deploy-rs.follows = "";
      inputs.niks3.follows = "";
      inputs.llm-agents.follows = "";
    };
    nixpkgs.follows = "forge/nixpkgs";
    flake-parts.follows = "forge/flake-parts";
  };

  outputs =
    inputs@{
      flake-parts,
      forge,
      nixpkgs,
      ...
    }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [
        "aarch64-darwin"
        "aarch64-linux"
        "x86_64-linux"
      ];
      imports = [ forge.flakeModules.default ];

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
        {
          _module.args.pkgs = import nixpkgs {
            inherit system;
            overlays = [ forge.overlays.default ];
            config.allowUnfree = true;
          };

          # --- [TREEFMT] ------------------------------------------------------------------

          treefmtConfig = {
            checkSrc = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.fileFilter (f: f.hasExt "nix") ./.;
            };
            excludes = [
              ".cargo/*"
              ".github/workflows/actions.lock"
              "**/.python-version"
              "*.cjs"
              "*.config"
              "*.cs"
              "*.csproj"
              "*.css"
              "*.Dockerfile"
              "*.graphql"
              "*.hbs"
              "*.html"
              "*.jq"
              "*.js"
              "*.json"
              "*.json5"
              "*.jsonc"
              "*.jsx"
              "*.lua"
              "*.md"
              "*.mdx"
              "*.mjs"
              "*.mts"
              "*.mustache"
              "*.pkl"
              "*.props"
              "*.py"
              "*.pyi"
              "*.rs"
              "*.scss"
              "*.snap"
              "*.sql"
              "*.toml"
              "*.ts"
              "*.tsx"
              "*.txt"
              "*.typed"
              "*.vue"
              "*.xml"
              "*.yaml"
              "*.yml"
            ];
          };

          # --- [DEVSHELLS] ----------------------------------------------------------------

          devEnvs = {
            slices = {
              default = {
                rust = {
                  default = ./rust-toolchain.toml;
                  stable = {
                    channel = "stable";
                    profile = "minimal";
                    components = [ "clippy" ];
                  };
                };
                watchFiles = [ "rust-toolchain.toml" ];
                packages = [
                  pkgs.nodejs_27
                  pkgs.local.pnpm
                  pkgs.local.cargo-nextest
                  pkgs.local.cargo-zigbuild
                  (pkgs.local.cargo-dylint.overrideAttrs { doInstallCheck = false; })
                  pkgs.local.hk
                  pkgs.python315
                  pkgs.uv
                  pkgs.zig
                  pkgs.tombi
                  pkgs.jactionlint
                  pkgs.zizmor
                  pkgs.gh-actions-lock
                  pkgs.shellcheck
                  pkgs.jq
                  pkgs.cmake
                  pkgs.regclient.regctl
                  pkgs.dotnetCorePackages.sdk_11_0-bin
                  pkgs.cargo-deny
                  pkgs.cargo-insta
                  pkgs.cargo-mutants
                  pkgs.cargo-shear
                ];
                variables = {
                  pnpm_config_manage_package_manager_versions = "false";
                  DOTNET_ROOT = "${pkgs.dotnetCorePackages.sdk_11_0-bin}/share/dotnet";
                  DOTNET_CLI_TELEMETRY_OPTOUT = "1";
                  DOTNET_NOLOGO = "1";
                };
                setup = [
                  {
                    name = "hk";
                    run = "hk install";
                  }
                ];
              };
              ci-regctl.packages = [ pkgs.regclient.regctl ];
            };
            shells = {
              default = [ "default" ];
              ci-regctl = [ "ci-regctl" ];
            };
          };

          # --- [PACKAGES] -----------------------------------------------------------------

          packages = lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
            postgres-image = pkgs.callPackage ./nix/postgres-image.nix { };
          };

          # --- [CHECKS] -------------------------------------------------------------------

          checks.flake-lock =
            let
              result = forge.lib.checkFlakeLock {
                lockFile = ./flake.lock;
                allowedExtraNixpkgs = [ "forge" ];
              };
              bad = lib.filterAttrs (_: v: v != [ ]) result;
            in
            assert lib.assertMsg (bad == { }) "flake.lock hygiene failed: ${builtins.toJSON bad}";
            pkgs.writeText "flake-lock-ok" "ok\n";
        };
    };
}
