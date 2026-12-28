{
  description = "Standalone pure-Rust headless UI design engine, compiler, linter, VCS toolkit, and read-only Figma MCP server";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    nixpkgs-x86_64-darwin.url = "github:NixOS/nixpkgs/nixpkgs-26.05-darwin";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs-x86_64-darwin";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      nixpkgs-x86_64-darwin,
      rust-overlay,
    }:
    let
      lib = nixpkgs.lib;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      pkgsFor =
        system:
        if system == "x86_64-darwin" then
          import nixpkgs-x86_64-darwin {
            inherit system;
            overlays = [ (import rust-overlay) ];
          }
        else
          nixpkgs.legacyPackages.${system};
      forAllSystems = f: lib.genAttrs systems (system: f system (pkgsFor system));
      cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
      pname = cargoToml.package.name;
      version = cargoToml.package.version;
      msrv = cargoToml.package.rust-version;
    in
    {
      packages = forAllSystems (
        system: pkgs:
        let
          rustPlatform =
            if system == "x86_64-darwin" then
              let
                toolchain = pkgs.rust-bin.stable.${msrv}.default;
              in
              pkgs.makeRustPlatform {
                cargo = toolchain;
                rustc = toolchain;
              }
            else
              pkgs.rustPlatform;
          akort-design = rustPlatform.buildRustPackage {
            inherit pname version;
            src = lib.cleanSource ./.;

            cargoLock = {
              lockFile = ./Cargo.lock;
            };

            nativeCheckInputs = [ pkgs.noto-fonts-color-emoji ];

            cargoBuildFlags = [
              "--bin"
              "akort-design"
            ];
            cargoTestFlags = [ "--lib" ];

            preCheck = ''
              export OPENPENCIL_FONT_DIRS="$PWD/assets/fonts:${pkgs.noto-fonts-color-emoji}/share/fonts"
            '';

            postInstall = ''
              install -Dm644 LICENSE THIRD_PARTY_NOTICES.md -t "$out/share/licenses/${pname}"
              install -Dm644 assets/fonts/OFL-Inter.txt assets/fonts/OFL-JetBrainsMono.txt assets/icons/Lucide-LICENSE.txt \
                -t "$out/share/licenses/${pname}/licenses"
            '';

            postFixup = lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
              patchelf --add-rpath "${lib.makeLibraryPath [ pkgs.vulkan-loader ]}" "$out/bin/akort-design"
            '';

            meta = {
              description = cargoToml.package.description;
              homepage = cargoToml.package.repository;
              license = with lib.licenses; [
                mit
                ofl
                isc
              ];
              mainProgram = "akort-design";
              platforms = systems;
            };
          };
        in
        {
          inherit akort-design;
          default = akort-design;
        }
      );

      apps = forAllSystems (
        system: _pkgs: {
          akort-design = {
            type = "app";
            program = lib.getExe self.packages.${system}.akort-design;
            meta.description = cargoToml.package.description;
          };
          default = self.apps.${system}.akort-design;
        }
      );

      devShells = forAllSystems (
        system: pkgs:
        let
          rustPackages =
            if system == "x86_64-darwin" then
              [
                (pkgs.rust-bin.stable.${msrv}.default.override {
                  extensions = [
                    "clippy"
                    "rustfmt"
                    "rust-src"
                  ];
                })
                pkgs.rust-analyzer
              ]
            else
              [
                pkgs.rustc
                pkgs.cargo
                pkgs.clippy
                pkgs.rustfmt
                pkgs.rust-analyzer
              ];
        in
        {
          default = pkgs.mkShell {
            packages = rustPackages;
            env =
              {
                OPENPENCIL_FONT_DIRS = "./assets/fonts";
              }
              // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
                LD_LIBRARY_PATH = lib.makeLibraryPath [ pkgs.vulkan-loader ];
              };
          };
        }
      );
    };
}
