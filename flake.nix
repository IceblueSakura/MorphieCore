{
  description = "MorphieCore development environments";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  inputs.rust-overlay = {
    url = "github:oxalica/rust-overlay";
    inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
    }:
    let
      inherit (nixpkgs) lib legacyPackages;
      forAllSystems = lib.genAttrs [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
    in
    {
      formatter = forAllSystems (system: legacyPackages.${system}.nixfmt);

      devShells = forAllSystems (
        system:
        let
          pkgs = legacyPackages.${system};
          rustBin = rust-overlay.lib.mkRustBin { } pkgs;
          toolchain = rustBin.fromRustupToolchainFile ./rust-toolchain.toml;
          # Coverage data must be read by the LLVM tools shipped with rustc.
          llvmBin = "${toolchain}/lib/rustlib/${pkgs.stdenv.hostPlatform.rust.rustcTarget}/bin";
          llvmTools = pkgs.linkFarm "morphiecore-llvm-tools" {
            "bin/llvm-cov" = "${llvmBin}/llvm-cov";
            "bin/llvm-profdata" = "${llvmBin}/llvm-profdata";
          };
          nativeTools = with pkgs; [
            cmake
            pkg-config
          ];
          rustShell =
            name: extraPackages:
            pkgs.mkShell {
              inherit name;
              packages =
                extraPackages
                ++ [
                  toolchain
                  pkgs.cargo-llvm-cov
                  llvmTools
                ]
                ++ nativeTools;
              LLVM_COV = "${llvmTools}/bin/llvm-cov";
              LLVM_PROFDATA = "${llvmTools}/bin/llvm-profdata";
              RUST_SRC_PATH = "${toolchain}/lib/rustlib/src/rust/library";
            };
        in
        {
          rust = rustShell "morphiecore-rust" [ ];
          default = rustShell "morphiecore-dev" (
            with pkgs;
            [
              ffmpeg-headless
              python314
              uv
              nodejs_26
              git
              nixfmt
            ]
          );
          docs = pkgs.mkShellNoCC {
            name = "morphiecore-docs";
            packages = with pkgs; [
              git
              pandoc
              python314
            ];
          };
          formal = pkgs.mkShellNoCC {
            name = "morphiecore-formal";
            packages = with pkgs; [
              tlaplus18
              graphviz-nox
            ];
          };
        }
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          release =
            let
              inherit (pkgs.pkgsStatic.stdenv) cc hostPlatform;
              target = hostPlatform.rust.rustcTarget;
              targetEnv = lib.replaceStrings [ "-" ] [ "_" ] target;
              linker = "${cc}/bin/${cc.targetPrefix}cc";
            in
            pkgs.mkShell {
              name = "morphiecore-static-release";
              packages = [ (toolchain.override { targets = [ target ]; }) ] ++ nativeTools ++ [ cc ];
              CARGO_BUILD_TARGET = target;
              "CARGO_TARGET_${lib.toUpper targetEnv}_LINKER" = linker;
              "CC_${targetEnv}" = linker;
            };
        }
      );

      checks = forAllSystems (system: {
        toolchain =
          legacyPackages.${system}.runCommand "morphiecore-toolchain-check"
            {
              inherit (self.devShells.${system}.default) nativeBuildInputs;
            }
            ''
              rustc --version
              cargo --version
              cargo-clippy --version
              rustfmt --version
              python3 --version
              uv --version
              cmake --version
              pkg-config --version
              touch "$out"
            '';
      });
    };
}
