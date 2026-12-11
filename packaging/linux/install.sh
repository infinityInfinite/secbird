#!/bin/sh
# Install Secretarybird for Linux: the secbird command line, the tray app (secbird-tray), the
# menu entry and icon for the tray, and the udev rule that lets you use Razer devices without root.
#   sudo ./install.sh              install to /usr/local
#   sudo ./install.sh --uninstall  remove them
# Start the tray from the menu, or let it start with your session from its own menu entry
# ("Start with the session"). Your settings stay in ~/.config/secretarybird.
set -e
cd "$(dirname "$0")"
bin=/usr/local/bin/secbird
tray=/usr/local/bin/secbird-tray
desktop=/usr/local/share/applications/secretarybird-tray.desktop
icon=/usr/local/share/icons/hicolor/64x64/apps/secbird.png
rule=/etc/udev/rules.d/70-secretarybird.rules
if [ "$(id -u)" -ne 0 ]; then
    echo "Run it with sudo: sudo $0 $*" >&2
    exit 1
fi
if [ "$1" = "--uninstall" ]; then
    rm -f "$bin" "$tray" "$desktop" "$icon" "$rule"
else
    install -m 755 secbird "$bin"
    install -m 755 secbird-tray "$tray"
    install -D -m 644 secretarybird-tray.desktop "$desktop"
    install -D -m 644 secbird.png "$icon"
    install -m 644 70-secretarybird.rules "$rule"
fi
udevadm control --reload-rules 2>/dev/null || true
udevadm trigger --subsystem-match=hidraw 2>/dev/null || true
update-desktop-database /usr/local/share/applications 2>/dev/null || true
if [ "$1" = "--uninstall" ]; then
    echo "Removed Secretarybird. Your settings stay in ~/.config/secretarybird."
    echo "If you had the old screen-watch service, disable it: systemctl --user disable --now secbird-screen.service"
else
    echo "Installed secbird, secbird-tray, the menu entry and the udev rule."
    echo "Open Secretarybird from your application menu, or run: secbird-tray"
    echo "If your device isn't listed, unplug it and plug it back in."
    echo "If you had the old screen-watch service, disable it: systemctl --user disable --now secbird-screen.service"
fi
