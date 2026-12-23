# mango-screenshare local build and installation helper.
#
# System install (default):
#   make install
# Per-user install under ~/.local:
#   make install-local
# Staged install for packaging:
#   make install DESTDIR=/path/to/stage

PREFIX ?= /usr
LIBDIR ?= $(PREFIX)/lib
DATADIR ?= $(PREFIX)/share
PORTAL_DIR ?= $(DATADIR)/xdg-desktop-portal/portals
DBUS_SERVICE_DIR ?= $(DATADIR)/dbus-1/services
SYSTEMD_USER_UNIT_DIR ?= $(LIBDIR)/systemd/user
DESTDIR ?=

ifeq ($(DESTDIR),)
SUDO ?= $(shell if [ "$$(id -u)" -ne 0 ]; then echo sudo; fi)
else
SUDO ?=
endif

CARGO ?= cargo
INSTALL ?= install
SED ?= sed
SYSTEMCTL ?= systemctl
SKIP_SERVICE ?= 0

LOCAL_PREFIX ?= $(HOME)/.local
LOCAL_LIBDIR ?= $(LOCAL_PREFIX)/lib
LOCAL_DATADIR ?= $(LOCAL_PREFIX)/share
LOCAL_PORTAL_DIR ?= $(LOCAL_DATADIR)/xdg-desktop-portal/portals
LOCAL_DBUS_SERVICE_DIR ?= $(LOCAL_DATADIR)/dbus-1/services
LOCAL_SYSTEMD_USER_UNIT_DIR ?= $(HOME)/.config/systemd/user

BINARY := target/release/mango-screenshare
DBUS_SERVICE := org.freedesktop.impl.portal.desktop.mango.service
SYSTEMD_UNIT := mango-screenshare.service

.PHONY: all build build-no-picker check install install-local uninstall uninstall-local enable test fmt lint clean help

all: build

build:
	$(CARGO) build --release --locked

build-no-picker:
	$(CARGO) build --release --locked --no-default-features

check: build
	$(BINARY) check

install: build
	$(SUDO) $(INSTALL) -Dm755 $(BINARY) "$(DESTDIR)$(LIBDIR)/mango-screenshare"
	$(SUDO) $(INSTALL) -Dm644 data/mango.portal "$(DESTDIR)$(PORTAL_DIR)/mango.portal"
	@tmp=$$(mktemp); \
	  trap 'rm -f "$$tmp"' EXIT; \
	  $(SED) 's|/usr/lib/mango-screenshare|$(LIBDIR)/mango-screenshare|g' \
	    data/$(DBUS_SERVICE) > "$$tmp"; \
	  $(SUDO) $(INSTALL) -Dm644 "$$tmp" "$(DESTDIR)$(DBUS_SERVICE_DIR)/$(DBUS_SERVICE)"
	@tmp=$$(mktemp); \
	  trap 'rm -f "$$tmp"' EXIT; \
	  $(SED) 's|/usr/lib/mango-screenshare|$(LIBDIR)/mango-screenshare|g' \
	    data/$(SYSTEMD_UNIT) > "$$tmp"; \
	  $(SUDO) $(INSTALL) -Dm644 "$$tmp" "$(DESTDIR)$(SYSTEMD_USER_UNIT_DIR)/$(SYSTEMD_UNIT)"
	@if [ -z "$(DESTDIR)" ] && [ "$(SKIP_SERVICE)" != "1" ] && [ -n "$$DBUS_SESSION_BUS_ADDRESS" ]; then \
	  echo "Reloading systemd user units..."; \
	  $(SYSTEMCTL) --user daemon-reload; \
	  $(SYSTEMCTL) --user enable $(SYSTEMD_UNIT) || true; \
	  $(SYSTEMCTL) --user restart $(SYSTEMD_UNIT) || true; \
	fi
	@echo "Installed mango-screenshare."
	@echo "Opt in by setting this in ~/.config/xdg-desktop-portal/mango-portals.conf:"
	@echo "  org.freedesktop.impl.portal.ScreenCast=mango;luminous"
	@echo "Then run: systemctl --user restart xdg-desktop-portal"

install-local: build
	$(INSTALL) -Dm755 $(BINARY) "$(LOCAL_LIBDIR)/mango-screenshare"
	$(INSTALL) -Dm644 data/mango.portal "$(LOCAL_PORTAL_DIR)/mango.portal"
	@tmp=$$(mktemp); \
	  trap 'rm -f "$$tmp"' EXIT; \
	  $(SED) 's|/usr/lib/mango-screenshare|$(LOCAL_LIBDIR)/mango-screenshare|g' \
	    data/$(DBUS_SERVICE) > "$$tmp"; \
	  $(INSTALL) -Dm644 "$$tmp" "$(LOCAL_DBUS_SERVICE_DIR)/$(DBUS_SERVICE)"
	@tmp=$$(mktemp); \
	  trap 'rm -f "$$tmp"' EXIT; \
	  $(SED) 's|/usr/lib/mango-screenshare|$(LOCAL_LIBDIR)/mango-screenshare|g' \
	    data/$(SYSTEMD_UNIT) > "$$tmp"; \
	  $(INSTALL) -Dm644 "$$tmp" "$(LOCAL_SYSTEMD_USER_UNIT_DIR)/$(SYSTEMD_UNIT)"
	@if [ "$(SKIP_SERVICE)" != "1" ] && [ -n "$$DBUS_SESSION_BUS_ADDRESS" ]; then \
	  echo "Reloading systemd user units..."; \
	  $(SYSTEMCTL) --user daemon-reload; \
	  $(SYSTEMCTL) --user enable $(SYSTEMD_UNIT) || true; \
	  $(SYSTEMCTL) --user restart $(SYSTEMD_UNIT) || true; \
	fi
	@echo "Installed mango-screenshare under $(LOCAL_PREFIX)."
	@echo "Note: user-level portal definitions need xdg-desktop-portal >= 1.20.1."
	@echo "Opt in by setting this in ~/.config/xdg-desktop-portal/mango-portals.conf:"
	@echo "  org.freedesktop.impl.portal.ScreenCast=mango;luminous"
	@echo "Then run: systemctl --user restart xdg-desktop-portal"

uninstall:
	-@if [ -z "$(DESTDIR)" ] && [ -n "$$DBUS_SESSION_BUS_ADDRESS" ]; then \
	  $(SYSTEMCTL) --user disable --now $(SYSTEMD_UNIT) >/dev/null 2>&1 || true; \
	fi
	$(SUDO) rm -f \
	  "$(DESTDIR)$(LIBDIR)/mango-screenshare" \
	  "$(DESTDIR)$(PORTAL_DIR)/mango.portal" \
	  "$(DESTDIR)$(DBUS_SERVICE_DIR)/$(DBUS_SERVICE)" \
	  "$(DESTDIR)$(SYSTEMD_USER_UNIT_DIR)/$(SYSTEMD_UNIT)"
	-@if [ -z "$(DESTDIR)" ] && [ -n "$$DBUS_SESSION_BUS_ADDRESS" ]; then \
	  $(SYSTEMCTL) --user daemon-reload >/dev/null 2>&1 || true; \
	fi
	@echo "Removed mango-screenshare files. Portal preferences were not modified."

uninstall-local:
	-@if [ -n "$$DBUS_SESSION_BUS_ADDRESS" ]; then \
	  $(SYSTEMCTL) --user disable --now $(SYSTEMD_UNIT) >/dev/null 2>&1 || true; \
	fi
	rm -f \
	  "$(LOCAL_LIBDIR)/mango-screenshare" \
	  "$(LOCAL_PORTAL_DIR)/mango.portal" \
	  "$(LOCAL_DBUS_SERVICE_DIR)/$(DBUS_SERVICE)" \
	  "$(LOCAL_SYSTEMD_USER_UNIT_DIR)/$(SYSTEMD_UNIT)"
	-@if [ -n "$$DBUS_SESSION_BUS_ADDRESS" ]; then \
	  $(SYSTEMCTL) --user daemon-reload >/dev/null 2>&1 || true; \
	fi
	@echo "Removed local mango-screenshare files. Portal preferences were not modified."

enable:
	$(SYSTEMCTL) --user daemon-reload
	$(SYSTEMCTL) --user enable --now $(SYSTEMD_UNIT)

test:
	$(CARGO) test --locked
	$(CARGO) test --locked --no-default-features

fmt:
	$(CARGO) fmt --all -- --check

lint:
	$(CARGO) clippy --all-targets -- -D warnings
	$(CARGO) clippy --all-targets --no-default-features -- -D warnings

clean:
	$(CARGO) clean

help:
	@echo "Targets:"
	@echo "  build           Build release binary"
	@echo "  build-no-picker Build release binary without the GTK picker"
	@echo "  install         Install system-wide (uses sudo, reloads user service)"
	@echo "  install-local   Install under ~/.local without sudo"
	@echo "  uninstall       Remove system-wide files"
	@echo "  uninstall-local Remove files installed by install-local"
	@echo "  enable          Reload and enable the user service"
	@echo "  check           Run mango-screenshare check"
	@echo "  test            Run tests with and without the picker"
	@echo "  fmt             Check formatting"
	@echo "  lint            Run clippy for both feature sets"
	@echo "  clean           Remove Cargo build output"
