{
  description = "Reusable MorphieCore development environments";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  inputs.rust-overlay = {
    url = "github:oxalica/rust-overlay";
    inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    { nixpkgs, rust-overlay, ... }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
      shellsFor =
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
          };
          toolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
          llvmBin = "${toolchain}/lib/rustlib/${pkgs.stdenv.hostPlatform.rust.rustcTarget}/bin";
          llvmTools = pkgs.linkFarm "morphiecore-llvm-tools" (
            map
              (name: {
                name = "bin/${name}";
                path = "${llvmBin}/${name}";
              })
              [
                "llvm-cov"
                "llvm-profdata"
              ]
          );
          coverageEnv = {
            LLVM_COV = "${llvmTools}/bin/llvm-cov";
            LLVM_PROFDATA = "${llvmTools}/bin/llvm-profdata";
          };
          cargoLlvmCov =
            (pkgs.cargo-llvm-cov.override {
              rustPlatform = pkgs.makeRustPlatform {
                cargo = toolchain;
                rustc = toolchain;
              };
            }).overrideAttrs
              (old: {
                # Keep the package's own instrumented fixtures on the same toolchain.
                env = old.env // coverageEnv;
              });
          rust = pkgs.mkShell {
            name = "morphiecore-rust";
            packages = with pkgs; [
              toolchain
              cargoLlvmCov
              llvmTools
              # aws-lc-sys compiles native code.
              cmake
              pkg-config
            ];
            inherit (coverageEnv) LLVM_COV LLVM_PROFDATA;
            RUST_SRC_PATH = "${toolchain}/lib/rustlib/src/rust/library";
          };
        in
        {
          inherit rust;
          formal = pkgs.mkShellNoCC {
            name = "morphiecore-formal";
            packages = with pkgs; [
              tlaplus18
              graphviz-nox
            ];
          };
          docs = pkgs.mkShell {
            name = "morphiecore-docs";
            packages = with pkgs; [
              git
              pandoc
              python314
            ];
          };
          default = pkgs.mkShell {
            name = "morphiecore-dev";
            inputsFrom = [ rust ];
            inherit (rust) RUST_SRC_PATH LLVM_COV LLVM_PROFDATA;
            packages = with pkgs; [
              ffmpeg-headless
              python314
              uv
              nodejs_26
              git
              nixfmt
            ];
          };
        }
        // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux (
          let
            target = pkgs.pkgsStatic.stdenv.hostPlatform.rust.rustcTarget;
            targetEnv = builtins.replaceStrings [ "-" ] [ "_" ] target;
            cc = pkgs.pkgsStatic.stdenv.cc;
          in
          {
            release = pkgs.mkShell {
              name = "morphiecore-static-release";
              packages = [
                (toolchain.override { targets = [ target ]; })
                pkgs.cmake
                pkgs.pkg-config
                cc
              ];
              CARGO_BUILD_TARGET = target;
              "CARGO_TARGET_${pkgs.lib.toUpper targetEnv}_LINKER" = "${cc}/bin/${cc.targetPrefix}cc";
              "CC_${targetEnv}" = "${cc}/bin/${cc.targetPrefix}cc";
            };
          }
        );
    in
    {
      devShells = forAllSystems shellsFor;
      formatter = forAllSystems (system: nixpkgs.legacyPackages.${system}.nixfmt);
      checks = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          shell = shellsFor system;
        in
        {
          toolchain =
            pkgs.runCommand "morphiecore-toolchain-check"
              {
                nativeBuildInputs = shell.default.nativeBuildInputs;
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
        }
      );
    };
}
