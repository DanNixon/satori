{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  };

  outputs = {nixpkgs, ...}: let
    system = "x86_64-linux";
    pkgs = import nixpkgs {inherit system;};
  in {
    devShells.${system}.default = pkgs.mkShell {
      buildInputs = with pkgs; [
        # Rust toolchain
        rustup

        # Code formatting
        treefmt
        alejandra
        mdl
        typos

        # Rust dependency linting
        cargo-deny

        # FFmpeg build dependencies
        pkg-config
        ffmpeg
        llvmPackages.libclang
      ];

      # Required by bindgen when building ffmpeg-sys-next
      LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
    };
  };
}
