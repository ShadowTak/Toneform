#!/bin/sh
set -eu
script_dir="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
target="/Library/Audio/Plug-Ins/HAL/Toneform.driver"
if [ "$(id -u)" -ne 0 ]; then
	exec /usr/bin/osascript -e "do shell script \"/bin/sh '$script_dir/uninstall-driver.sh'\" with administrator privileges"
fi
rm -rf "$target" "/Library/Audio/Plug-Ins/HAL/ToneformMic.driver"
killall coreaudiod 2>/dev/null || true
printf 'Removed Toneform audio driver from %s. CoreAudio is restarting.\n' "$target"
