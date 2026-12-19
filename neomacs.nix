{
  lib,
  stdenv,
  callPackage,
  zig,
  luajit,
  tree-sitter,
  tree-sitter-grammars,
  pkg-config,
  wayland,
  wayland-scanner,
  wayland-protocols,
  libxkbcommon,
  gtk3,
  cairo,
  gobject-introspection,
  freetype,
  atk,
  glfw,
}:
stdenv.mkDerivation {
  pname = "neomacs";
  version = "0.1.0";

  src = ./.;

  nativeBuildInputs = [
    zig.hook
    pkg-config
    wayland-scanner
  ];

  buildInputs = [
    ## Basic Dependencies
    luajit # we can statically build this, not strictly necessary, the headers are nice

    ## Gtk Dependencies
    gtk3
    cairo
    gobject-introspection

    ## Wayland Dependencies
    wayland
    wayland-protocols
    libxkbcommon
    freetype
    atk

    # Gpu Dependencies
    glfw
  ];

  # HACK: nixpkgs zig (0.16.0) matches the local dev compiler
  zigBuildFlags = [
    "--system"
    "${callPackage ./neomacs-zig-zon.nix {}}"
    "-Dstatic=false"
  ];
}
