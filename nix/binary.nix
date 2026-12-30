{ pkgs }:

let
  release = import ./release.nix;
  runtimeLibs = with pkgs; [
    # Keep libGL while jarul-bin still pins a released GL-linked .deb; drop
    # it after the next non-GL release.
    libGL
    libxkbcommon
    wayland
    fontconfig
    freetype
  ];
in
pkgs.stdenv.mkDerivation {
  pname = "jarul-bin";
  version = release.version;

  src = pkgs.fetchurl {
    inherit (release) url hash;
  };

  nativeBuildInputs = with pkgs; [
    dpkg
    autoPatchelfHook
    makeWrapper
  ];

  buildInputs = runtimeLibs ++ [ pkgs.stdenv.cc.cc.lib ];

  unpackPhase = ''
    runHook preUnpack
    dpkg-deb -x $src .
    runHook postUnpack
  '';

  installPhase = ''
    runHook preInstall
    mkdir -p $out
    cp -r usr/. $out/
    wrapProgram $out/bin/jarul \
      --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath runtimeLibs}"
    runHook postInstall
  '';

  meta = with pkgs.lib; {
    description = "A Wayland-native application launcher and overlay surface";
    license = licenses.mit;
    mainProgram = "jarul";
    platforms = platforms.linux;
  };
}
