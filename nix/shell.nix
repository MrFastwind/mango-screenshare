{
  mkShell,
  rustc,
  cargo,
  rustfmt,
  clippy,
  rust-analyzer,
  rustPlatform,
  pkg-config,
  gtk4,
  libadwaita,
  nixfmt,
  mango-screenshare,
}:

mkShell {
  inputsFrom = [ mango-screenshare ];

  packages = [
    rustc
    cargo
    rustfmt
    clippy
    rust-analyzer
    pkg-config
    gtk4
    libadwaita
    nixfmt
  ];

  RUST_SRC_PATH = "${rustPlatform.rustLibSrc}";
}
