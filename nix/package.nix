{
  lib,
  rustPlatform,
  pkg-config,
  wrapGAppsHook4,
  gtk4,
  libadwaita,
  dbus,
  pipewire,
  libdrm,
  libgbm,
  wayland,
  withPicker ? true,
}:

rustPlatform.buildRustPackage {
  pname = "mango-screenshare";
  version = "1.0.0";

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../src
      ../data
    ];
  };

  cargoLock.lockFile = ../Cargo.lock;

  buildNoDefaultFeatures = !withPicker;
  buildFeatures = lib.optional withPicker "picker";

  nativeCheckInputs = [ dbus ];

  postPatch = ''
    substituteInPlace src/screencast/lifecycle_tests.rs \
      --replace-fail '"--session"' '"--config-file=${dbus}/share/dbus-1/session.conf"'
  '';

  nativeBuildInputs =
    [
      pkg-config
    ]
    ++ lib.optionals withPicker [
      wrapGAppsHook4
    ];

  buildInputs =
    [
      pipewire
      libdrm
      libgbm
      wayland
    ]
    ++ lib.optionals withPicker [
      gtk4
      libadwaita
    ];

  # Start the GApps-wrapped $out/bin binary (schemas via XDG_DATA_DIRS).
  # Do not install mango-portals.conf: the user explicitly routes ScreenCast
  # to this backend so other portals and desktop sessions keep their config.
  postInstall = ''
    mkdir -p $out/share/dbus-1/services $out/lib/systemd/user

    install -Dm644 data/mango.portal \
      $out/share/xdg-desktop-portal/portals/mango.portal

    substitute data/org.freedesktop.impl.portal.desktop.mango.service \
      $out/share/dbus-1/services/org.freedesktop.impl.portal.desktop.mango.service \
      --replace-fail /usr/lib/mango-screenshare "$out/bin/mango-screenshare"

    substitute data/mango-screenshare.service \
      $out/lib/systemd/user/mango-screenshare.service \
      --replace-fail /usr/lib/mango-screenshare "$out/bin/mango-screenshare"
  '';

  meta = {
    description = "Portal backend for Mango implementing ScreenCast";
    homepage = "https://github.com/MrFastwind/mango-screenshare/";
    license = lib.licenses.gpl3Plus;
    platforms = lib.platforms.linux;
    mainProgram = "mango-screenshare";
  };
}
