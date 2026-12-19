#!/bin/sh
set -eu
cd "$(dirname "$0")"
sh package-mac.sh
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/root/Applications" "$stage/root/Library/Audio/Plug-Ins/HAL" "$stage/dmg"
ditto target/Toneform.app "$stage/root/Applications/Toneform.app"
ditto target/Toneform.app/Contents/Resources/Toneform.driver "$stage/root/Library/Audio/Plug-Ins/HAL/Toneform.driver"
ditto target/Toneform.app/Contents/Resources/ToneformMic.driver "$stage/root/Library/Audio/Plug-Ins/HAL/ToneformMic.driver"
pkgbuild --root "$stage/root" --scripts installer --identifier local.toneform.installer --version 0.5.3 --install-location / "$stage/dmg/Toneform Installer.pkg"
hdiutil create -ov -format UDZO -volname Toneform -srcfolder "$stage/dmg" target/Toneform-0.5.3-arm64.dmg
