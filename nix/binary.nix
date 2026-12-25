{ pkgs }:

let
  release = import ./release.nix { inherit (pkgs) lib; };
  sentinel = pkgs.lib.fakeHash;
  runtimeLibs = with pkgs; [
    libGL
    libxkbcommon
    wayland
    fontconfig
    freetype
  ];
in
if release.hash == sentinel then
  pkgs.runCommand "jarul-bin-unreleased" { } ''
    echo "jarul-bin has no release hash yet." >&2
    echo "After a release publishes its source tarball, run from the repo root:" >&2
    echo "  nix run .#update-release -- v${release.version}" >&2
    exit 1
  ''
else
  let
    src = pkgs.fetchzip {
      url = release.url;
      hash = release.hash;
    };
  in
  pkgs.rustPlatform.buildRustPackage {
    pname = "jarul-bin";
    version = release.version;

    inherit src;

    cargoLock.lockFile = "${src}/Cargo.lock";

    nativeBuildInputs = with pkgs; [
      pkg-config
      makeWrapper
    ];

    buildInputs = runtimeLibs;

    doCheck = false;

    postFixup = ''
      wrapProgram $out/bin/jarul \
        --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath runtimeLibs}"
    '';

    meta = with pkgs.lib; {
      description = "A Wayland-native application launcher and overlay surface";
      license = licenses.mit;
      mainProgram = "jarul";
      platforms = platforms.linux;
    };
  }
