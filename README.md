# Toneform

Native Rust audio studio for macOS (Apple Silicon). System EQ, live microphone monitoring, voice tone, and hard Auto-Tune with independent controls.

## Install

Download the DMG from [GitHub Releases](https://github.com/ShadowTak/Toneform/releases). Open it and run **Toneform Installer.pkg**. The installer places Toneform in Applications and installs its separate system EQ and microphone CoreAudio drivers in one operation. Administrator authorization is required to install the driver. Open Toneform from Applications after installation. macOS requests microphone access on first launch if needed.

The public build is locally ad-hoc signed, with no Developer ID or notarization. macOS may require approval in Privacy & Security. Microphone permission is managed by macOS; a changed ad-hoc build may request permission again.

## Controls

- The menu bar waveform icon offers EQ on/off, twelve EQ presets, Auto-Tune on/off, mic monitor start/stop, and quit.
- EQ and microphone monitoring can run concurrently. Start mic processing and select Toneform Microphone in your call app to receive processed voice. Stop mic processing to restore the previous default input.
- Closing the window keeps Toneform running in the menu bar.
- EQ bands, voice tone, key, scale, selected devices, and master setting are saved locally.

## Build

Requires macOS, Xcode command-line tools and Rust. Run:

```sh
sh package-dmg.sh
```

The DMG is created in `target/`. For local development, `sh package-mac.sh` builds the app bundle and `sh install-driver.sh` installs the driver. Remove the driver with `sh uninstall-driver.sh`.

## Third-party code

The vendored CPAL, Skatotune, and Tympan ASPL licenses are retained in their respective directories and included with the app. Apple sample attribution is in [driver/APPLE_SAMPLE_LICENSE.txt](driver/APPLE_SAMPLE_LICENSE.txt).
