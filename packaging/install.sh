#!/bin/sh
# Installs TuxWLink for the current user (~/.local). The udev rule for the
# probe needs root; the program offers to install it at start, or:
#   sudo cp 50-wch-link.rules /etc/udev/rules.d/
#   sudo udevadm control --reload && sudo udevadm trigger
set -e
cd "$(dirname "$0")"
install -Dm755 tuxwlink "$HOME/.local/bin/tuxwlink"
install -Dm644 io.github.tuxwlink.desktop "$HOME/.local/share/applications/io.github.tuxwlink.desktop"
install -Dm644 io.github.tuxwlink.svg "$HOME/.local/share/icons/hicolor/scalable/apps/io.github.tuxwlink.svg"
echo "Installed to ~/.local/bin/tuxwlink"
