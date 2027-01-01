{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  };

  outputs = {
    self,
    nixpkgs,
    ...
  }: let
    lib = nixpkgs.lib;

    systems = [
      "x86_64-linux"
      "aarch64-linux"
    ];
    forAllSystems = f: lib.genAttrs systems (system: f system);

    cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
    version = cargoToml.workspace.package.version;

    gitRevision = self.shortRev or self.dirtyShortRev;
  in {
    devShells = forAllSystems (system: let
      pkgs = import nixpkgs {inherit system;};
    in {
      default = pkgs.mkShell {
        buildInputs = with pkgs; [
          # Build tooling
          just

          # Rust toolchain
          rustc
          cargo
          clippy
          rustfmt
          rust-analyzer

          # Code formatting
          alejandra
          mdl
          typos

          # Rust dependency linting
          cargo-deny

          # Container image management
          skopeo

          # Test dependency environment
          tilt
          ctlptl
          kind
          kubectl

          # Build dependencies
          pkg-config
          aws-lc
          ffmpeg-headless
          llvmPackages.libclang
        ];

        # Required by bindgen when building ffmpeg-sys-next
        LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
      };
    });

    packages = forAllSystems (
      system: let
        pkgs = import nixpkgs {inherit system;};
      in
        import ./satori-agent {inherit pkgs version gitRevision;}
        // import ./satori-archiver {inherit pkgs version gitRevision;}
        // import ./satori-camera-simulator {inherit pkgs version gitRevision;}
        // import ./satori-event-processor {inherit pkgs version gitRevision;}
        // import ./satori-storage-cli {inherit pkgs version gitRevision;}
    );
  };
}
