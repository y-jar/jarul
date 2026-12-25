{ pkgs, runtimeLibs }:

let
  version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).package.version;
in
pkgs.rustPlatform.buildRustPackage {
  pname = "jarul";
  inherit version;

  src = pkgs.lib.cleanSourceWith {
    src = ./..;
    filter =
      path: type:
      let
        rel = pkgs.lib.removePrefix (toString ./..) (toString path);
        keep = [
          "/Cargo.toml"
          "/Cargo.lock"
          "/src"
          "/LICENSE"
        ];
      in
      type == "directory" || builtins.any (p: pkgs.lib.hasPrefix p rel) keep;
  };

  cargoLock.lockFile = ../Cargo.lock;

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
