#!/bin/sh
set -eu
script_dir="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
app="$script_dir/target/Toneform.app"
source="$app/Contents/Resources/Toneform.driver"
target="/Library/Audio/Plug-Ins/HAL/Toneform.driver"
if [ ! -d "$source" ]; then
	printf 'Build Toneform.app first.\n' >&2
	exit 1
fi
if [ "$(id -u)" -ne 0 ]; then
	exec /usr/bin/osascript -e "do shell script \"/bin/sh '$script_dir/install-driver.sh'\" with administrator privileges"
fi
mkdir -p "$(dirname "$target")"
rm -rf "$target"
ditto "$source" "$target"
xattr -dr com.apple.quarantine "$target" 2>/dev/null || true
codesign --force --deep --sign - "$target"
chown -R root:wheel "$target"
chmod -R a+rX "$target"
mic_source="$app/Contents/Resources/ToneformMic.driver"
mic_target="/Library/Audio/Plug-Ins/HAL/ToneformMic.driver"
if [ -d "$mic_source" ]; then
    rm -rf "$mic_target"
    ditto "$mic_source" "$mic_target"
    chown -R root:wheel "$mic_target"
    chmod -R a+rX "$mic_target"
fi
killall coreaudiod 2>/dev/null || true
printf 'Installed Toneform audio driver in %s. CoreAudio is restarting.\n' "$target"
