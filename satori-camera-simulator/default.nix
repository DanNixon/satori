{
  pkgs,
  version,
  gitRevision,
}: rec {
  satori-camera-simulator = pkgs.rustPlatform.buildRustPackage {
    pname = "satori-camera-simulator";
    version = version;

    src = ./..;
    cargoLock.lockFile = ../Cargo.lock;

    nativeBuildInputs = [
      pkgs.pkg-config
      pkgs.rustPlatform.bindgenHook
    ];

    buildInputs = [
      pkgs.aws-lc
      pkgs.ffmpeg-headless
    ];

    cargoBuildFlags = ["--package satori-camera-simulator"];

    GIT_REVISION = gitRevision;

    # No need to do tests here, testing should have already been done earlier in CI pipeline
    doCheck = false;
  };

  satori-camera-simulator-container-image = pkgs.dockerTools.buildImage {
    name = "satori-camera-simulator";
    tag = "latest";
    created = "now";

    copyToRoot = pkgs.buildEnv {
      name = "image-root";
      paths = [pkgs.bashInteractive pkgs.coreutils];
      pathsToLink = ["/bin"];
    };

    config = {
      Entrypoint = ["${pkgs.tini}/bin/tini" "--" "${satori-camera-simulator}/bin/satori-camera-simulator"];
      ExposedPorts = {
        "8554/tcp" = {};
        "1935/tcp" = {};
      };
      Env = [
        "LISTEN_ADDRESS=0.0.0.0:8554"
      ];
    };
  };
}
