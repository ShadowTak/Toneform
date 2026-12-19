#![cfg(target_os = "macos")]

mod dsp;
mod native_ui;
mod system_audio;

fn main() {
    native_ui::run();
}
