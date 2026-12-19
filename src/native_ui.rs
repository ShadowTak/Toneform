use std::{
    ffi::{CStr, CString, c_char, c_void},
    mem::transmute,
    ptr,
    sync::{mpsc::{self, Receiver, TryRecvError}, Arc, Mutex, OnceLock, atomic::Ordering},
    time::{Duration, Instant},
};

use eframe::egui::{self, Color32, RichText, Stroke, Vec2};

use crate::{dsp, system_audio};

type Id = *mut c_void;
type Sel = *const c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioAddress { selector: u32, scope: u32, element: u32 }
#[derive(Clone, Debug, PartialEq, Eq)]
struct AudioDevice { id: u32, name: String }

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyDataSize(object: u32, address: *const AudioAddress, qualifier_size: u32, qualifier: *const c_void, data_size: *mut u32) -> i32;
    fn AudioObjectGetPropertyData(object: u32, address: *const AudioAddress, qualifier_size: u32, qualifier: *const c_void, data_size: *mut u32, data: *mut c_void) -> i32;
    fn AudioObjectSetPropertyData(object: u32, address: *const AudioAddress, qualifier_size: u32, qualifier: *const c_void, data_size: u32, data: *const c_void) -> i32;
    fn AudioObjectIsPropertySettable(object: u32, address: *const AudioAddress, settable: *mut bool) -> i32;
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringGetCString(value: Id, buffer: *mut c_char, size: isize, encoding: u32) -> bool;
    fn CFRelease(value: Id);
}
#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_msgSend();
    fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra_bytes: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn class_addMethod(class: Id, name: Sel, implementation: *const c_void, types: *const c_char) -> bool;
}
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

const SYSTEM: u32 = 1;
const GLOBAL: u32 = u32::from_be_bytes(*b"glob");
const OUTPUT: u32 = u32::from_be_bytes(*b"outp");
const INPUT: u32 = u32::from_be_bytes(*b"inpt");
const DEVICES: u32 = u32::from_be_bytes(*b"dev#");
const NAME: u32 = u32::from_be_bytes(*b"lnam");
const STREAMS: u32 = u32::from_be_bytes(*b"slay");
const UID: u32 = u32::from_be_bytes(*b"uid ");
const DEFAULT_OUTPUT: u32 = u32::from_be_bytes(*b"dOut");
const DEFAULT_SYSTEM_OUTPUT: u32 = u32::from_be_bytes(*b"sOut");
const TRANSPORT: u32 = u32::from_be_bytes(*b"tran");
const VIRTUAL_TRANSPORT: u32 = u32::from_be_bytes(*b"virt");
const DEFAULT_INPUT: u32 = u32::from_be_bytes(*b"dIn ");
const MASTER_VOLUME: u32 = u32::from_be_bytes(*b"vmvc");
const DEVICE_VOLUME: u32 = u32::from_be_bytes(*b"volm");
const MIC_UID: &str = "com.toneform.audio.mic.device";
const TONEFORM_UID: &str = "com.toneform.audio.driver.device";
static TONEFORM: OnceLock<Mutex<u32>> = OnceLock::new();
static PHYSICAL_OUTPUT: OnceLock<Mutex<u32>> = OnceLock::new();
static PHYSICAL_INPUT: OnceLock<Mutex<u32>> = OnceLock::new();
static VOLUME_BASE: OnceLock<Mutex<(u32, u32, f32)>> = OnceLock::new();
static MENU_ACTIONS: Mutex<Vec<isize>> = Mutex::new(Vec::new());
const EQ_PRESETS: [&str; 12] = ["Game", "Cinema", "Music", "Bass", "Extreme Bass", "Sub Bass", "Flat", "EDM", "Hip Hop", "Vocal", "Rock", "Air"];
static GUI_CONTEXT: OnceLock<egui::Context> = OnceLock::new();

fn address(selector: u32, scope: u32) -> AudioAddress { AudioAddress { selector, scope, element: 0 } }
fn cstring(value: &str) -> CString { CString::new(value).expect("no nul bytes") }
unsafe fn class(name: &str) -> Id { unsafe { objc_getClass(cstring(name).as_ptr()) } }
unsafe fn selector(name: &str) -> Sel { unsafe { sel_registerName(cstring(name).as_ptr()) } }
unsafe fn send_id0(object: Id, name: &str) -> Id {
    let f: unsafe extern "C" fn(Id, Sel) -> Id = unsafe { transmute(objc_msgSend as *const ()) };
    unsafe { f(object, selector(name)) }
}
unsafe fn send_id1(object: Id, name: &str, value: Id) -> Id {
    let f: unsafe extern "C" fn(Id, Sel, Id) -> Id = unsafe { transmute(objc_msgSend as *const ()) };
    unsafe { f(object, selector(name), value) }
}
unsafe fn send_id3(object: Id, name: &str, first: Id, second: Sel, third: Id) -> Id {
    let f: unsafe extern "C" fn(Id, Sel, Id, Sel, Id) -> Id = unsafe { transmute(objc_msgSend as *const ()) };
    unsafe { f(object, selector(name), first, second, third) }
}
unsafe fn send_id2(object: Id, name: &str, first: Id, second: Id) -> Id {
    let f: unsafe extern "C" fn(Id, Sel, Id, Id) -> Id = unsafe { transmute(objc_msgSend as *const ()) };
    unsafe { f(object, selector(name), first, second) }
}
unsafe fn send_void_id(object: Id, name: &str, value: Id) {
    let f: unsafe extern "C" fn(Id, Sel, Id) = unsafe { transmute(objc_msgSend as *const ()) };
    unsafe { f(object, selector(name), value) }
}
unsafe fn send_void_long(object: Id, name: &str, value: isize) {
    let f: unsafe extern "C" fn(Id, Sel, isize) = unsafe { transmute(objc_msgSend as *const ()) };
    unsafe { f(object, selector(name), value) }
}
unsafe fn send_bool(object: Id, name: &str, value: bool) {
    let f: unsafe extern "C" fn(Id, Sel, bool) = unsafe { transmute(objc_msgSend as *const ()) };
    unsafe { f(object, selector(name), value) }
}
unsafe fn ns_string(value: &str) -> Id {
    let value = cstring(value);
    let f: unsafe extern "C" fn(Id, Sel, *const c_char) -> Id = unsafe { transmute(objc_msgSend as *const ()) };
    unsafe { f(class("NSString"), selector("stringWithUTF8String:"), value.as_ptr()) }
}

fn device_ids() -> Vec<u32> {
    let address = address(DEVICES, GLOBAL);
    let mut size = 0;
    if unsafe { AudioObjectGetPropertyDataSize(SYSTEM, &address, 0, ptr::null(), &mut size) } != 0 || size < 4 { return Vec::new(); }
    let mut ids = vec![0u32; size as usize / 4];
    if unsafe { AudioObjectGetPropertyData(SYSTEM, &address, 0, ptr::null(), &mut size, ids.as_mut_ptr().cast()) } != 0 { return Vec::new(); }
    ids
}
fn device_name(id: u32, property: u32) -> Option<String> {
    let address = address(property, GLOBAL);
    let mut size = std::mem::size_of::<Id>() as u32;
    let mut value: Id = ptr::null_mut();
    if unsafe { AudioObjectGetPropertyData(id, &address, 0, ptr::null(), &mut size, (&mut value as *mut Id).cast()) } != 0 || value.is_null() { return None; }
    let mut buffer = [0 as c_char; 512];
    let ok = unsafe { CFStringGetCString(value, buffer.as_mut_ptr(), buffer.len() as isize, 0x08000100) };
    unsafe { CFRelease(value) };
    if ok { unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_str().ok().map(str::to_owned) } else { None }
}
fn has_streams(id: u32, scope: u32) -> bool {
    let address = address(STREAMS, scope);
    let mut size = 0;
    if unsafe { AudioObjectGetPropertyDataSize(id, &address, 0, ptr::null(), &mut size) } != 0 || size < 4 { return false; }
    let mut data = vec![0u64; size.div_ceil(8) as usize];
    if unsafe { AudioObjectGetPropertyData(id, &address, 0, ptr::null(), &mut size, data.as_mut_ptr().cast()) } != 0 { return false; }
    unsafe { *(data.as_ptr().cast::<u32>()) > 0 }
}
fn is_virtual_input(id: u32) -> bool {
    let property = address(TRANSPORT, GLOBAL);
    let mut size = 4;
    let mut value = 0u32;
    unsafe { AudioObjectGetPropertyData(id, &property, 0, ptr::null(), &mut size, (&mut value as *mut u32).cast()) == 0 && value == VIRTUAL_TRANSPORT }
}
fn audio_devices(scope: u32) -> Vec<AudioDevice> {
    device_ids().into_iter().filter_map(|id| {
        if matches!(device_name(id, UID).as_deref(), Some(TONEFORM_UID | MIC_UID)) || (scope == INPUT && is_virtual_input(id)) { return None; }
        let name = device_name(id, NAME)?;
        has_streams(id, scope).then_some(AudioDevice { id, name })
    }).collect()
}
fn property_u32(selector: u32) -> u32 {
    let address = address(selector, GLOBAL);
    let mut size = 4;
    let mut value = 0;
    if unsafe { AudioObjectGetPropertyData(SYSTEM, &address, 0, ptr::null(), &mut size, (&mut value as *mut u32).cast()) } == 0 { value } else { 0 }
}
fn set_default_outputs(output: u32, system_output: u32) -> Result<(), String> {
    let previous = (property_u32(DEFAULT_OUTPUT), property_u32(DEFAULT_SYSTEM_OUTPUT));
    for (selector, value) in [(DEFAULT_OUTPUT, output), (DEFAULT_SYSTEM_OUTPUT, system_output)] {
        let property = address(selector, GLOBAL);
        let status = unsafe { AudioObjectSetPropertyData(SYSTEM, &property, 0, ptr::null(), 4, (&value as *const u32).cast()) };
        if status != 0 {
            for (restore_selector, restore_value) in [(DEFAULT_OUTPUT, previous.0), (DEFAULT_SYSTEM_OUTPUT, previous.1)] {
                let restore = address(restore_selector, GLOBAL);
                unsafe { let _ = AudioObjectSetPropertyData(SYSTEM, &restore, 0, ptr::null(), 4, (&restore_value as *const u32).cast()); }
            }
            return Err(format!("macOS ปรับเส้นทางเสียงไม่ได้ (CoreAudio {status})"));
        }
    }
    Ok(())
}
fn set_default_input(input: u32) -> Result<(), String> {
    let property = address(DEFAULT_INPUT, GLOBAL);
    let status = unsafe { AudioObjectSetPropertyData(SYSTEM, &property, 0, ptr::null(), 4, (&input as *const u32).cast()) };
    if status == 0 { Ok(()) } else { Err(format!("macOS เปลี่ยนไมค์เริ่มต้นไม่ได้ (CoreAudio {status})")) }
}
fn restore_default_input(input: u32) -> Result<(), String> { set_default_input(input) }
fn find_toneform() -> Result<u32, String> {
    let id = device_ids().into_iter().find(|id| device_name(*id, UID).as_deref() == Some(TONEFORM_UID)).ok_or("ไม่พบ Toneform HAL driver; ติดตั้งไดรเวอร์แล้วรีสตาร์ต CoreAudio")?;
    *TONEFORM.get_or_init(|| Mutex::new(0)).lock().map_err(|_| "ล็อกอุปกรณ์ Toneform ไม่ได้")? = id;
    Ok(id)
}
fn physical_output() -> u32 { PHYSICAL_OUTPUT.get().and_then(|v| v.lock().ok()).map(|v| *v).unwrap_or(0) }
fn current_toneform() -> u32 { TONEFORM.get().and_then(|v| v.lock().ok()).map(|v| *v).unwrap_or(0) }
fn set_output_gain(db: f32, previous_db: f32) -> Result<(), String> {
    let output = physical_output();
    for selector in [MASTER_VOLUME, DEVICE_VOLUME] {
        let address = address(selector, OUTPUT);
        let mut volume = 0f32;
        let mut size = 4;
        if unsafe { AudioObjectGetPropertyData(output, &address, 0, ptr::null(), &mut size, (&mut volume as *mut f32).cast()) } != 0 || !volume.is_finite() { continue; }
        let mut settable = false;
        if unsafe { AudioObjectIsPropertySettable(output, &address, &mut settable) } != 0 || !settable { continue; }
        let mut base = VOLUME_BASE.get_or_init(|| Mutex::new((0, 0, volume))).lock().map_err(|_| "ล็อกระดับเสียงไม่ได้")?;
        if base.0 != output || base.1 != selector { *base = (output, selector, volume / 10.0f32.powf(previous_db / 20.0)); }
        let adjusted = (base.2 * 10.0f32.powf(db.clamp(-60.0, 12.0) / 20.0)).clamp(0.0, 1.0);
        if unsafe { AudioObjectSetPropertyData(output, &address, 0, ptr::null(), 4, (&adjusted as *const f32).cast()) } == 0 { return Ok(()); }
    }
    Err("อุปกรณ์เสียงออกนี้ไม่รองรับการปรับระดับเสียงจาก Toneform".into())
}
fn input_names() -> Vec<String> {
    audio_devices(INPUT).into_iter().filter(|device| !device.name.to_lowercase().contains("toneform")).map(|device| device.name).collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Page { Equalizer, Microphone }
#[derive(Clone, Copy, PartialEq)]
enum AudioTaskState { StartingEq, RunningEq, StoppingEq, StartingMic, RunningMic, StoppingMic, StartingRap, RunningRap }
struct AudioTask { state: AudioTaskState, receiver: Receiver<Result<(), String>>, stop: mpsc::Sender<()> }
#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct SavedSettings {
    gains: [f32; 10],
    mic_tone: [f32; 3],
    key: u8,
    major: bool,
    master: f32,
    output_uid: String,
    input_name: String,
    microphone_page: bool,
    high_detail: bool,
    virtual_surround: bool,
}

fn settings_path() -> Option<std::path::PathBuf> {
    Some(std::path::PathBuf::from(std::env::var_os("HOME")?)
        .join("Library/Application Support/Toneform/settings.json"))
}

impl SavedSettings {
    fn load() -> Self {
        settings_path().and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }
    fn write(&self) -> std::io::Result<()> {
        let path = settings_path().ok_or_else(|| std::io::Error::other("Settings directory unavailable"))?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let temporary = path.with_extension("tmp");
        std::fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(temporary, path)
    }
}

struct ToneformApp {
    outputs: Vec<AudioDevice>, inputs: Vec<String>, selected_output: u32, selected_input: usize,
    gains: [f32; 10], mic_tone: [f32; 3], key: u8, major: bool, master: f32, eq_on: bool, mic_on: bool, rap_on: bool,
    page: Page, status: String, status_error: bool, refreshed: Instant, animate: f32,
    saved_settings: SavedSettings,
    startup_eq: bool,
    startup_mic: bool,
    startup_at: Instant,
    high_detail: bool,
    virtual_surround: bool,
    output_uid: String,
    audio_task: Option<AudioTask>,
    mic_task: Option<AudioTask>,
    device_refresh: Option<Receiver<(Vec<AudioDevice>, Vec<String>)>>,
}
impl ToneformApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        style(&cc.egui_ctx);
        let id = find_toneform().unwrap_or(0);
        let mut default_input = property_u32(DEFAULT_INPUT);
        if default_input == id || is_virtual_input(default_input) {
            if let Some(device) = audio_devices(INPUT).first() {
                if set_default_input(device.id).is_ok() { default_input = device.id; }
            }
        }
        if default_input != 0 && default_input != id { if let Ok(mut saved) = PHYSICAL_INPUT.get_or_init(|| Mutex::new(default_input)).lock() { *saved = default_input; } }
        let outputs = audio_devices(OUTPUT).into_iter().filter(|d| d.id != id).collect::<Vec<_>>();
        let default = property_u32(DEFAULT_OUTPUT);
        let system_default = property_u32(DEFAULT_SYSTEM_OUTPUT);
        let restored_route = default == id && id != 0;
        let preferred = if restored_route { system_default } else { default };
        let mut selected_output = if outputs.iter().any(|device| device.id == preferred) { preferred } else { outputs.first().map_or(0, |device| device.id) };
        let saved_settings = SavedSettings::load();
        if let Some(device) = outputs.iter().find(|d| device_name(d.id, UID).as_deref() == Some(saved_settings.output_uid.as_str())) { selected_output = device.id; }
        if let Ok(mut saved) = PHYSICAL_OUTPUT.get_or_init(|| Mutex::new(selected_output)).lock() { *saved = selected_output; }
        if selected_output != 0 && selected_output != default { let _ = set_default_outputs(selected_output, selected_output); }
        let inputs = input_names();
        let selected_input = inputs.iter().position(|name| name == &saved_settings.input_name).or_else(|| device_name(default_input, NAME).and_then(|name| inputs.iter().position(|input| input == &name))).unwrap_or(0);
        let mut app = Self { outputs, inputs, selected_output, selected_input, gains: saved_settings.gains.map(|v| v.clamp(-18.0, 18.0)), mic_tone: saved_settings.mic_tone.map(|v| v.clamp(-9.0, 9.0)), key: saved_settings.key.min(11), major: saved_settings.major, master: saved_settings.master.clamp(-24.0, 6.0),
            eq_on: false, mic_on: false, rap_on: false, page: if saved_settings.microphone_page { Page::Microphone } else { Page::Equalizer },
            status: if id == 0 { "Toneform audio driver not found".into() } else if restored_route { "Recovered direct audio output from the previous session".into() } else { "Ready · enable System EQ to process Mac audio".into() },
            status_error: id == 0, refreshed: Instant::now(), animate: 0.0, output_uid: device_name(selected_output, UID).unwrap_or_default(), high_detail: saved_settings.high_detail, virtual_surround: saved_settings.virtual_surround, saved_settings, startup_eq: true, startup_mic: true, startup_at: Instant::now(), audio_task: None, mic_task: None, device_refresh: None };
        // Migrate the previous bass presets without changing custom curves.
        for (old, new) in [
            ([10., 12., 9., 4.], [5., 6., 4., 2.]),
            ([18., 16., 12., 4.], [10., 9., 6., 2.]),
            ([16., 12., 5., 0.], [8., 6., 3., 0.]),
            ([8., 9., 5., -2.], [4., 5., 3., -2.]),
            ([9., 10., 6., 1.], [5., 6., 4., 1.]),
        ] {
            if app.gains[..4] == old { app.gains[..4].copy_from_slice(&new); }
        }
        app.publish_gains();
        app.publish_sound_modes();
        app.publish_mic_tone();
        app.save_settings();
        app
    }
    fn save_settings(&mut self) {
        let settings = SavedSettings {
            gains: self.gains, mic_tone: self.mic_tone, key: self.key, major: self.major,
            master: self.master,
            output_uid: self.output_uid.clone(),
            input_name: self.inputs.get(self.selected_input).cloned().unwrap_or_else(|| self.saved_settings.input_name.clone()),
            microphone_page: self.page == Page::Microphone,
            high_detail: self.high_detail,
            virtual_surround: self.virtual_surround,
        };
        if settings != self.saved_settings {
            match settings.write() {
                Ok(()) => self.saved_settings = settings,
                Err(error) => { self.status = format!("Could not save settings: {error}"); self.status_error = true; }
            }
        }
    }
    fn refresh_devices(&mut self) {
        if self.device_refresh.is_some() { return; }
        let toneform = current_toneform();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let outputs = audio_devices(OUTPUT).into_iter().filter(|d| d.id != toneform).collect();
            let _ = sender.send((outputs, input_names()));
        });
        self.device_refresh = Some(receiver);
        self.refreshed = Instant::now();
    }
    fn poll_device_refresh(&mut self) {
        let Some(receiver) = &self.device_refresh else { return; };
        match receiver.try_recv() {
            Ok((outputs, inputs)) => {
                self.outputs = outputs;
                let previous_input = self.inputs.get(self.selected_input).cloned();
                self.inputs = inputs;
                if let Some(index) = previous_input.and_then(|name| self.inputs.iter().position(|item| item == &name)) { self.selected_input = index; }
                if !self.outputs.iter().any(|device| device.id == self.selected_output) { self.selected_output = self.outputs.first().map_or(0, |device| device.id); }
                if self.selected_input >= self.inputs.len() { self.selected_input = 0; }
                self.device_refresh = None;
                self.refreshed = Instant::now();
            }
            Err(TryRecvError::Disconnected) => {
                self.device_refresh = None;
                self.refreshed = Instant::now();
                self.status = "Could not refresh audio devices".into();
                self.status_error = true;
            }
            Err(TryRecvError::Empty) => {}
        }
    }
    fn select_output(&mut self, id: u32) {
        if id == 0 || self.audio_task.is_some() || self.mic_task.is_some() { return; }
        if let Some(saved) = PHYSICAL_OUTPUT.get() { if let Ok(mut value) = saved.lock() { *value = id; } }
        self.selected_output = id;
        self.output_uid = device_name(id, UID).unwrap_or_default();
        match set_default_outputs(id, id) {
            Ok(()) => { self.status = "Output device updated".into(); self.status_error = false; }
            Err(error) => { self.status = error; self.status_error = true; }
        }
    }
    fn toggle_eq(&mut self) {
        self.startup_eq = false;
        if self.eq_on {
            self.eq_on = false;
            if let Some(task) = &mut self.audio_task { task.state = AudioTaskState::StoppingEq; let _ = task.stop.send(()); }
            self.status = "Restoring direct audio…".into(); self.status_error = false;
            return;
        }
        if self.audio_task.is_some() { return; }
        
        let toneform = current_toneform();
        if toneform == 0 { self.status = "Toneform virtual input is unavailable".into(); self.status_error = true; return; }
        
        let output_id = self.selected_output;
        
        let start = move || {
            let default_input = property_u32(DEFAULT_INPUT);
            let result = if default_input == toneform || (is_virtual_input(default_input) && device_name(default_input, UID).as_deref() != Some(MIC_UID)) {
                audio_devices(INPUT).first().ok_or_else(|| "No physical microphone found".to_string()).and_then(|device| set_default_input(device.id))
            } else { Ok(()) };
            let result = result.and_then(|()| system_audio::start(toneform, output_id)).map_err(|e| format!("Start EQ streams: {e}"))
                .and_then(|()| set_default_outputs(toneform, toneform).map_err(|e| format!("Route Mac audio to Toneform: {e}")));
            if let Err(error) = result { system_audio::stop(); let restored_output = set_default_outputs(output_id, output_id); return match restored_output { Ok(()) => Err(error), Err(restore_error) => Err(format!("{error}; {restore_error}")) }; }
            result
        };
        let stop = move || { system_audio::stop(); set_default_outputs(output_id, output_id) };
        self.run_audio_session(AudioTaskState::StartingEq, start, stop);
        self.status = "Starting the 10-band Rust EQ…".into(); self.status_error = false;
    }
    fn toggle_mic(&mut self) {
        self.startup_mic = false;
        if self.mic_on {
            system_audio::mute_mic_monitor();
            system_audio::set_auto_tune(false);
            self.rap_on = false;
            if let Some(task) = &mut self.mic_task { task.state = AudioTaskState::StoppingMic; let _ = task.stop.send(()); }
            self.status = "Stopping microphone monitor…".into(); self.status_error = false;
            return;
        }
        if self.mic_task.is_some() { return; }
        
        let Some(input) = self.inputs.get(self.selected_input).cloned() else { self.status = "No microphone found".into(); self.status_error = true; return; };
        let Some(output) = device_ids().into_iter().find(|id| device_name(*id, UID).as_deref() == Some(MIC_UID)) else { self.status = "Install the Toneform Microphone driver first".into(); self.status_error = true; return; };
        let previous_input = property_u32(DEFAULT_INPUT);
        
        let key = self.key;
        let scale = if self.major { skato_core::ScaleKind::Major } else { skato_core::ScaleKind::NaturalMinor };
        let start = move || {
            system_audio::set_auto_tune(false);
            
            let result = audio_devices(INPUT).into_iter().find(|d| d.name == input).ok_or_else(|| format!("Microphone disconnected: {input}")).and_then(|d| system_audio::start_mic(d.id, output, key, scale)).and_then(|()| set_default_input(output));
            if let Err(error) = result { system_audio::stop_mic(); return Err(error); }
            result
        };
        self.run_audio_session(AudioTaskState::StartingMic, start, move || { system_audio::set_auto_tune(false); system_audio::stop_mic(); if property_u32(DEFAULT_INPUT) == output { restore_default_input(previous_input) } else { Ok(()) } });
        self.status = "Starting microphone monitor…".into(); self.status_error = false;
    }
    fn toggle_rap(&mut self) {
        self.startup_mic = false;
        if self.rap_on {
            system_audio::set_auto_tune(false);
            self.rap_on = false;
            self.status = "Auto-Tune off · microphone monitor and voice EQ stay on".into(); self.status_error = false;
            return;
        }
        
        if self.mic_on {
            system_audio::set_auto_tune(true);
            self.rap_on = true;
            self.status = format!("Auto-Tune on · {} {} · voice EQ remains active", note_name(self.key), if self.major { "major" } else { "minor" });
            self.status_error = false;
            return;
        }
        if self.mic_task.is_some() { return; }
        let Some(input) = self.inputs.get(self.selected_input).cloned() else { self.status = "No microphone found".into(); self.status_error = true; return; };
        let Some(output) = device_ids().into_iter().find(|id| device_name(*id, UID).as_deref() == Some(MIC_UID)) else { self.status = "Install the Toneform Microphone driver first".into(); self.status_error = true; return; };
        let previous_input = property_u32(DEFAULT_INPUT);
        let scale = if self.major { skato_core::ScaleKind::Major } else { skato_core::ScaleKind::NaturalMinor };
        let key = self.key;
        
        let start = move || {
            system_audio::set_auto_tune(true);
            
            let result = audio_devices(INPUT).into_iter().find(|d| d.name == input).ok_or_else(|| format!("Microphone disconnected: {input}")).and_then(|d| system_audio::start_mic(d.id, output, key, scale)).and_then(|()| set_default_input(output));
            if let Err(error) = result { system_audio::set_auto_tune(false); system_audio::stop_mic(); return Err(error); }
            result
        };
        self.run_audio_session(AudioTaskState::StartingRap, start, move || { system_audio::set_auto_tune(false); system_audio::stop_mic(); if property_u32(DEFAULT_INPUT) == output { restore_default_input(previous_input) } else { Ok(()) } });
        self.status = "Starting hard Auto-Tune…".into(); self.status_error = false;
    }
    fn set_auto_tune(&mut self, enabled: bool) {
        if enabled == self.rap_on { return; }
        if !enabled {
            system_audio::set_auto_tune(false);
            self.rap_on = false;
            self.status = if self.mic_on { "Auto-Tune off · microphone monitor and voice EQ stay on" } else { "Auto-Tune is off" }.into();
            self.status_error = false;
            return;
        }
        self.toggle_rap();
    }
    fn run_audio_session(
        &mut self,
        state: AudioTaskState,
        start: impl FnOnce() -> Result<(), String> + Send + 'static,
        stop: impl FnOnce() -> Result<(), String> + Send + 'static,
    ) {
        let (result_sender, receiver) = mpsc::channel();
        let (stop_sender, stop_receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let started = start();
            let _ = result_sender.send(started.clone());
            if started.is_ok() && stop_receiver.recv().is_ok() { let _ = result_sender.send(stop()); }
        });
        let slot = if state == AudioTaskState::StartingEq { &mut self.audio_task } else { &mut self.mic_task };
        *slot = Some(AudioTask { state, receiver, stop: stop_sender });
    }
    fn audio_controls_busy(&self) -> bool {
        [self.audio_task.as_ref(), self.mic_task.as_ref()].into_iter().flatten().any(|task| matches!(task.state, AudioTaskState::StartingEq | AudioTaskState::StoppingEq | AudioTaskState::StartingMic | AudioTaskState::StoppingMic | AudioTaskState::StartingRap))
    }
    fn poll_audio_task(&mut self) {
        self.poll_session(false);
        self.poll_session(true);
    }
    fn poll_session(&mut self, mic: bool) {
        let slot = if mic { &mut self.mic_task } else { &mut self.audio_task };
        let Some(task) = slot.as_ref() else { return; };
        if matches!(task.state, AudioTaskState::RunningEq | AudioTaskState::RunningMic | AudioTaskState::RunningRap) { return; }
        let state = task.state;
        let result = match task.receiver.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("Audio worker stopped unexpectedly".into())),
        };
        let Some(result) = result else { return; };
        match (state, result) {
            (AudioTaskState::StartingEq, Ok(())) => {
                if let Some(task) = slot { task.state = AudioTaskState::RunningEq; }
                self.eq_on = true; self.status = "System audio is passing through the 10-band Rust EQ".into(); self.status_error = false;
            }
            (AudioTaskState::StartingMic, Ok(())) => {
                if let Some(task) = slot { task.state = AudioTaskState::RunningMic; }
                self.mic_on = true; self.status = "Toneform Microphone is live · voice EQ is active".into(); self.status_error = false;
            }
            (AudioTaskState::StartingRap, Ok(())) => {
                if let Some(task) = slot { task.state = AudioTaskState::RunningRap; }
                self.mic_on = true; self.rap_on = true; self.status = format!("Hard Auto-Tune · {} {} · voice EQ active", note_name(self.key), if self.major { "major" } else { "minor" }); self.status_error = false;
            }
            (AudioTaskState::StoppingEq, Ok(())) => {
                *slot = None; self.eq_on = false; self.status = "System EQ is off · audio goes directly to your headphones".into(); self.status_error = false;
            }
            (AudioTaskState::StoppingMic, Ok(())) => {
                *slot = None; self.mic_on = false; self.rap_on = false; self.status = "Microphone monitor stopped".into(); self.status_error = false;
            }
            (_, Err(error)) => {
                *slot = None; if mic { system_audio::set_auto_tune(false); self.mic_on = false; self.rap_on = false; } else { self.eq_on = false; } self.status = error; self.status_error = true;
            }
            _ => {}
        }
    }
    fn apply_profile(&mut self, index: usize) {
        let presets: [[f32; 10]; 12] = [
            [3.0, 3.0, 1.0, -1.0, -1.0, 1.5, 4.0, 5.0, 3.5, 1.5],
            [4.0, 3.0, 1.0, -1.0, -0.5, 1.0, 2.5, 3.0, 2.0, 1.0],
            [2.5, 2.0, 1.0, 0.0, -0.5, 1.0, 2.0, 2.5, 2.0, 1.5],
            [5., 6., 4., 2., 0., -2., -2., 0., 1., 2.],
            [10., 9., 6., 2., -3., -4., -3., -1., 0., 1.],
            [8., 6., 3., 0., -2., -2., 0., 0., 0., 0.],
            [0.; 10],
            [4., 5., 3., -2., -3., 0., 3., 5., 5., 3.],
            [5., 6., 4., 1., -2., 0., 2., 2., 1., 0.],
            [-5., -3., -1., 1., 3., 5., 5., 2., 0., -2.],
            [3., 4., 3., 1., 0., 1., 3., 4., 4., 3.],
            [2., 2., 0., -1., -2., -1., 0., 1., 3., 4.],
        ];
        self.gains = presets[index]; self.publish_gains();
    }
    fn publish_sound_modes(&self) {
        dsp::HIGH_DETAIL.store(self.high_detail, Ordering::Relaxed);
        dsp::VIRTUAL_SURROUND.store(self.virtual_surround, Ordering::Relaxed);
    }
    fn publish_gains(&self) { for (slot, value) in dsp::GAINS.iter().zip(self.gains) { slot.store(value.to_bits(), Ordering::Relaxed); } }
    fn apply_voice_profile(&mut self, index: usize) {
        self.mic_tone = [[0.0, 0.0, 0.0], [3.5, 1.0, -1.0], [-2.0, 1.5, 3.0], [3.5, 0.5, 2.0]][index];
        self.publish_mic_tone();
    }
    fn publish_mic_tone(&self) { for (slot, value) in dsp::MIC_GAINS.iter().zip(self.mic_tone) { slot.store(value.to_bits(), Ordering::Relaxed); } }
}
impl eframe::App for ToneformApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_audio_task();
        self.poll_device_refresh();
        if self.startup_eq || self.startup_mic {
            let permission = mic_permission_status();
            if permission == 1 || permission == 2 || self.startup_at.elapsed() > Duration::from_secs(30) {
                self.startup_eq = false;
                self.startup_mic = false;
            } else if permission == 3 && !self.audio_controls_busy() && self.startup_at.elapsed() > Duration::from_millis(500) {
                if self.startup_eq && self.selected_output != 0 && find_toneform().is_ok() {
                    self.startup_eq = false;
                    if !self.eq_on { self.toggle_eq(); }
                } else if self.startup_mic && !self.inputs.is_empty() && device_ids().into_iter().any(|id| device_name(id, UID).as_deref() == Some(MIC_UID)) {
                    self.startup_mic = false;
                    if !self.mic_on { self.toggle_mic(); }
                }
            }
        }
        if !self.audio_controls_busy() {
            let action = MENU_ACTIONS.lock().ok().and_then(|mut actions| if actions.is_empty() { None } else { Some(actions.remove(0)) });
            if let Some(action) = action {
                match action {
                    1 => { if !self.eq_on { self.toggle_eq(); } }
                    2 => self.set_auto_tune(true),
                    3 => { if !self.mic_on { self.toggle_mic(); } }
                    4 => { if self.eq_on { self.toggle_eq(); } }
                    5 => self.set_auto_tune(false),
                    6 => { if self.mic_on { self.toggle_mic(); } }
                    7 => { self.high_detail = !self.high_detail; self.publish_sound_modes(); if !self.eq_on && self.high_detail { self.toggle_eq(); } }
                    8 => { self.virtual_surround = !self.virtual_surround; self.publish_sound_modes(); if !self.eq_on && self.virtual_surround { self.toggle_eq(); } }
                    10..=21 => { self.apply_profile((action - 10) as usize); if !self.eq_on { self.toggle_eq(); } }
                    _ => {}
                }
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        if self.audio_task.is_none() && self.mic_task.is_none() && self.refreshed.elapsed().as_secs() >= 2 { self.refresh_devices(); }
        let visible = ctx.input(|i| i.viewport().visible().unwrap_or(true));
        if visible { self.animate = ctx.input(|i| i.time as f32); }
        ctx.request_repaint_after(std::time::Duration::from_millis(if visible { 33 } else { 1000 }));
        ui.painter().rect_filled(ui.max_rect(), 0.0, Color32::from_rgb(10, 12, 23));
        egui::Frame::new().inner_margin(egui::Margin::same(20)).show(ui, |ui| {
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| ui.horizontal_top(|ui| {
            let full_height = ui.available_height();
            ui.allocate_ui_with_layout(Vec2::new(220.0, full_height), egui::Layout::top_down(egui::Align::Min), |ui| self.sidebar(ui));
            ui.add_space(14.0);
            ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), full_height), egui::Layout::top_down(egui::Align::Min), |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new(match self.page { Page::Equalizer => "Shape your sound", Page::Microphone => "Vocal studio" }).size(27.0).strong().color(Color32::from_rgb(237, 246, 240)));
                        ui.label(RichText::new("Precision audio tools · running locally on your Mac").size(12.0).color(Color32::from_rgb(139, 158, 158)));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new(RichText::new("Refresh devices").size(12.0)).fill(Color32::from_rgb(24, 43, 39)).stroke(Stroke::new(1.0, Color32::from_rgb(57, 101, 82)))).clicked() { self.refresh_devices(); }
                    });
                });
                ui.add_space(20.0);
                match self.page { Page::Equalizer => self.equalizer(ui), Page::Microphone => self.microphone(ui) }
                ui.add_space(10.0);
                self.status_bar(ui);
                ui.add_space(24.0);
                });
            });
        }));
        });
        self.save_settings();
    }
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_settings();
        system_audio::mute_mic_monitor();
        for task in [self.audio_task.take(), self.mic_task.take()].into_iter().flatten() {
            if matches!(task.state, AudioTaskState::RunningEq | AudioTaskState::RunningMic | AudioTaskState::RunningRap | AudioTaskState::StartingEq | AudioTaskState::StartingMic | AudioTaskState::StartingRap) { let _ = task.stop.send(()); }
            let first = task.receiver.recv_timeout(Duration::from_secs(2));
            if matches!(task.state, AudioTaskState::StartingEq | AudioTaskState::StartingMic | AudioTaskState::StartingRap) && matches!(first, Ok(Ok(()))) {
                let _ = task.receiver.recv_timeout(Duration::from_secs(2));
            }
        }
        let id = current_toneform();
        if id != 0 && physical_output() != 0 && property_u32(DEFAULT_OUTPUT) == id { let _ = set_default_outputs(physical_output(), physical_output()); }
        let saved_input = PHYSICAL_INPUT.get().and_then(|value| value.lock().ok()).map(|value| *value).unwrap_or(0);
        if id != 0 && saved_input != 0 && property_u32(DEFAULT_INPUT) == id { let _ = restore_default_input(saved_input); }
    }
}
impl ToneformApp {
    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(220.0); ui.set_max_width(220.0);
        ui.add_space(26.0);
        ui.horizontal(|ui| {
            waveform_icon(ui, 42.0, self.animate);
            ui.vertical(|ui| { ui.label(RichText::new("TONEFORM").size(17.0).strong().extra_letter_spacing(1.8).color(Color32::from_rgb(235, 247, 239))); ui.label(RichText::new("AUDIO ENGINE").size(9.0).color(Color32::from_rgb(128, 159, 151))); });
        });
        ui.add_space(24.0);
        ui.horizontal(|ui| { ui.label(if self.eq_on { "● EQ LIVE" } else { "○ EQ OFF" }); ui.label(if self.mic_on { "● MIC LIVE" } else { "○ MIC OFF" }); });
        ui.add_space(16.0);
        ui.label(RichText::new("WORKSPACE").size(10.0).strong().color(Color32::from_rgb(111, 135, 139)));
        ui.add_space(10.0);
        for (page, label, icon) in [(Page::Equalizer, "Equalizer", "EQ"), (Page::Microphone, "Microphone", "MIC")] {
            let selected = self.page == page;
            let fill = if selected { Color32::from_rgb(23, 53, 46) } else { Color32::TRANSPARENT };
            if ui.add_sized([192.0, 46.0], egui::Button::new(RichText::new(format!("{icon}    {label}")).size(14.0).strong().color(if selected { Color32::from_rgb(223, 247, 230) } else { Color32::from_rgb(153, 174, 176) })).fill(fill).stroke(Stroke::new(1.0, if selected { Color32::from_rgb(63, 130, 103) } else { Color32::TRANSPARENT }))).clicked() { self.page = page; }
            ui.add_space(5.0);
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            card(ui, |ui| {
                ui.label(RichText::new("OUTPUT DEVICE").size(9.0).strong().color(Color32::from_rgb(130, 159, 159)));
                let selected_name = self.outputs.iter().find(|d| d.id == self.selected_output).map(|d| d.name.as_str()).unwrap_or("No output found");
                let mut requested_output = None;
                ui.add_enabled_ui(self.audio_task.is_none() && self.mic_task.is_none(), |ui| {
                    egui::ComboBox::from_id_salt("output_device").selected_text(selected_name).width(174.0).show_ui(ui, |ui| {
                        for device in &self.outputs { if ui.selectable_label(device.id == self.selected_output, &device.name).clicked() { requested_output = Some(device.id); } }
                    });
                });
                if let Some(id) = requested_output { self.select_output(id); }
                ui.add_space(12.0);
                ui.label(RichText::new("MASTER LEVEL").size(9.0).strong().color(Color32::from_rgb(130, 159, 159)));
                let previous_master = self.master;
                let response = ui.add(egui::Slider::new(&mut self.master, -24.0..=6.0).suffix(" dB").show_value(true));
                if response.changed() { if let Err(error) = set_output_gain(self.master, previous_master) { self.master = previous_master; self.status = error; self.status_error = true; } }
            });
            ui.add_space(16.0);
            ui.label(RichText::new("RUST DSP  ·  LOW LATENCY").size(9.0).strong().color(Color32::from_rgb(102, 130, 129)));
            ui.add_space(14.0);
        });
    }
    fn equalizer(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| { ui.label(RichText::new("System equalizer").size(18.0).strong().color(Color32::from_rgb(237, 246, 240))); ui.label(RichText::new("10-band parametric filters · applied to Mac output in real time").size(11.0).color(Color32::from_rgb(142, 160, 159))); });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = if self.eq_on { "EQ ON" } else { "EQ OFF" };
                    if ui.add_enabled_ui(!self.audio_controls_busy(), |ui| ui.add_sized([110.0, 38.0], egui::Button::new(RichText::new(label).strong()).fill(if self.eq_on { Color32::from_rgb(41, 111, 81) } else { Color32::from_rgb(31, 42, 47) }).stroke(Stroke::new(1.0, Color32::from_rgb(73, 126, 101))))).inner.clicked() { self.toggle_eq(); }
                });
            });
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                let detail = ui.toggle_value(&mut self.high_detail, "High Detail");
                let surround = ui.toggle_value(&mut self.virtual_surround, "Virtual 7.1");
                if detail.changed() || surround.changed() {
                    self.publish_sound_modes();
                    if !self.eq_on && !self.audio_controls_busy() && (self.high_detail || self.virtual_surround) { self.toggle_eq(); }
                }
            });
            ui.label(RichText::new("High Detail: presence and air · Virtual 7.1: stereo-derived surround for headphones").size(11.0).color(Color32::from_rgb(142, 160, 159)));
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                for (index, label) in EQ_PRESETS.into_iter().enumerate() {
                    if ui.add(egui::Button::new(label).fill(Color32::from_rgb(24, 39, 43)).stroke(Stroke::new(1.0, Color32::from_rgb(47, 66, 68)))).clicked() { self.apply_profile(index); }
                }
            });
            ui.add_space(8.0);
            let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 74.0), egui::Sense::hover());
            ui.painter().rect_filled(rect, 12.0, Color32::from_rgb(12, 18, 31));
            let points: Vec<_> = self.gains.iter().enumerate().map(|(i, gain)| {
                let y = ui.ctx().animate_value_with_time(ui.scope_id().with(("eq_curve", i)), *gain, 0.25);
                egui::pos2(rect.left() + 10.0 + (rect.width()-20.0)*i as f32/9.0, rect.center().y-y*1.7)
            }).collect();
            ui.painter().line_segment([rect.left_center(),rect.right_center()], Stroke::new(1.0,Color32::from_rgb(48,55,75)));
            ui.painter().add(egui::Shape::line(points.clone(), Stroke::new(6.0,Color32::from_rgba_unmultiplied(159,139,255,35))));
            ui.painter().add(egui::Shape::line(points, Stroke::new(2.5,Color32::from_rgb(174,155,255))));
            ui.separator();
            ui.add_space(12.0);
            let bands = ["32","64","125","250","500","1k","2k","4k","8k","16k"];
            ui.columns(10, |columns| {
                for (index, column) in columns.iter_mut().enumerate() {
                    column.vertical_centered(|ui| {
                        ui.label(RichText::new(format!("{:+.0}", self.gains[index])).size(10.0).color(Color32::from_rgb(191, 218, 203)));
                        let response = ui.add_sized([30.0, 138.0], egui::Slider::new(&mut self.gains[index], -18.0..=18.0).vertical().show_value(false));
                        if response.changed() { self.publish_gains(); }
                        ui.label(RichText::new(bands[index]).size(9.0).color(Color32::from_rgb(132, 153, 157)));
                    });
                }
            });
            ui.add_space(12.0);
            if self.eq_on { signal_meter(ui, "SYSTEM INPUT", system_audio::input_level_dbfs()); }
            output_meter(ui, self.eq_on || self.rap_on);
            ui.label(RichText::new("Changes are applied to the Toneform output stream. Turn off EQ to restore direct playback.").size(10.0).color(Color32::from_rgb(132, 153, 157)));
        });
        ui.add_space(15.0);
        card(ui, |ui| {
            ui.horizontal(|ui| { ui.label(RichText::new("Signal path").size(15.0).strong().color(Color32::from_rgb(234, 244, 237))); ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| { status_pip(ui, self.eq_on); }); });
            ui.add_space(8.0);
            signal_path(ui, self.eq_on);
        });
    }
    fn microphone(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            ui.label(RichText::new("Rap vocal auto-tune").size(20.0).strong().color(Color32::from_rgb(237, 246, 240)));
            ui.label(RichText::new("Hard pitch correction in the selected key, sent live to Toneform Microphone.").size(11.0).color(Color32::from_rgb(142, 160, 159)));
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new("PHYSICAL MICROPHONE").size(9.0).strong().color(Color32::from_rgb(130, 159, 159)));
                    let selected = self.inputs.get(self.selected_input).map(String::as_str).unwrap_or("No microphone found");
                    egui::ComboBox::from_id_salt("input_device").selected_text(selected).width(245.0).show_ui(ui, |ui| {
                        for (index, input) in self.inputs.iter().enumerate() { if ui.selectable_label(index == self.selected_input, input).clicked() { self.selected_input = index; } }
                    });
                });
                ui.add_space(20.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new("KEY").size(9.0).strong().color(Color32::from_rgb(130, 159, 159)));
                    egui::ComboBox::from_id_salt("key").selected_text(note_name(self.key)).show_ui(ui, |ui| { for key in 0..12 { ui.selectable_value(&mut self.key, key, note_name(key)); } });
                });
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new("SCALE").size(9.0).strong().color(Color32::from_rgb(130, 159, 159)));
                    egui::ComboBox::from_id_salt("scale").selected_text(if self.major { "Major" } else { "Natural minor" }).show_ui(ui, |ui| { ui.selectable_value(&mut self.major, false, "Natural minor"); ui.selectable_value(&mut self.major, true, "Major"); });
                });
            });
            ui.add_space(20.0);
            ui.label(RichText::new("VOICE TONE").size(9.0).strong().color(Color32::from_rgb(130, 159, 159)));
            ui.horizontal_wrapped(|ui| {
                for (index, label) in ["Neutral", "Warm", "Clear", "Handsome"].into_iter().enumerate() {
                    if ui.add(egui::Button::new(label).fill(Color32::from_rgb(24, 39, 43)).stroke(Stroke::new(1.0, Color32::from_rgb(47, 66, 68)))).clicked() { self.apply_voice_profile(index); }
                }
            });
            ui.columns(3, |columns| {
                for (index, (column, label)) in columns.iter_mut().zip(["LOW", "MID", "HIGH"]).enumerate() {
                    column.vertical_centered(|ui| {
                        ui.label(RichText::new(format!("{label}  {:+.1} dB", self.mic_tone[index])).size(10.0).color(Color32::from_rgb(191, 218, 203)));
                        let response = ui.add(egui::Slider::new(&mut self.mic_tone[index], -9.0..=9.0).show_value(false));
                        if response.changed() { self.publish_mic_tone(); }
                    });
                }
            });
            ui.add_space(24.0);
            ui.horizontal_wrapped(|ui| {
                let monitor = if self.mic_on { "STOP MIC PROCESSING" } else { "START MIC PROCESSING" };
                if ui.add_enabled(!self.audio_controls_busy(), egui::Button::new(RichText::new(monitor).size(12.0).strong()).min_size(Vec2::new(190.0, 44.0))).clicked() { self.toggle_mic(); }
                let on = ui.add_enabled(!self.audio_controls_busy() && !self.rap_on, egui::Button::new(RichText::new("AUTO-TUNE ON").size(11.0).strong().color(Color32::from_rgb(21, 38, 29))).fill(Color32::from_rgb(179, 229, 155)).stroke(Stroke::new(1.0, Color32::from_rgb(213, 246, 186))).min_size(Vec2::new(128.0, 44.0)));
                if on.clicked() { self.set_auto_tune(true); }
                let off = ui.add_enabled(!self.audio_controls_busy() && self.rap_on, egui::Button::new(RichText::new("AUTO-TUNE OFF").size(11.0).strong()).fill(Color32::from_rgb(31, 42, 47)).stroke(Stroke::new(1.0, Color32::from_rgb(73, 126, 101))).min_size(Vec2::new(128.0, 44.0)));
                if off.clicked() { self.set_auto_tune(false); }
            });
            ui.add_space(16.0);
            if self.mic_on || self.rap_on { signal_meter(ui, "MIC INPUT", system_audio::mic_input_level_dbfs()); }
            if self.mic_on { signal_meter(ui, "VIRTUAL MIC OUTPUT", system_audio::mic_output_level_dbfs()); }
            ui.label(RichText::new("Auto-Tune switches independently; LOW / MID / HIGH voice EQ stays active either way").size(10.0).color(Color32::from_rgb(168, 189, 172)));
        });
        ui.add_space(15.0);
        card(ui, |ui| {
            ui.label(RichText::new("Input & output").size(15.0).strong().color(Color32::from_rgb(234, 244, 237)));
            ui.add_space(8.0);
            signal_path(ui, self.mic_on || self.rap_on);
            ui.add_space(12.0);
            ui.label(RichText::new("AUTO-TUNE OFF keeps microphone monitoring and LOW / MID / HIGH voice EQ active. Select Toneform Microphone in your call app.").size(10.0).color(Color32::from_rgb(132, 153, 157)));
        });
    }
    fn status_bar(&self, ui: &mut egui::Ui) {
        let color = if self.status_error { Color32::from_rgb(239, 185, 116) } else { Color32::from_rgb(126, 202, 161) };
        ui.horizontal(|ui| { status_pip_color(ui, color); ui.label(RichText::new(&self.status).size(11.0).color(color)); });
    }
}

fn card(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().fill(Color32::from_rgb(22, 24, 40)).stroke(Stroke::new(1.0, Color32::from_rgb(55, 55, 86))).corner_radius(15.0).inner_margin(18.0).show(ui, body);
}
fn status_pip(ui: &mut egui::Ui, active: bool) { status_pip_color(ui, if active { Color32::from_rgb(117, 227, 164) } else { Color32::from_rgb(126, 145, 149) }); }
fn status_pip_color(ui: &mut egui::Ui, color: Color32) { let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover()); ui.painter().circle_filled(rect.center(), 3.5, color); }
fn waveform_icon(ui: &mut egui::Ui, size: f32, phase: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    ui.painter().rect_filled(rect, 12.0, Color32::from_rgb(183, 231, 156));
    for (i, height) in [9.0f32, 17.0, 25.0, 17.0, 9.0].into_iter().enumerate() {
        let x = rect.left() + size * (0.27 + i as f32 * 0.115); let y = rect.center().y;
        let height = height * (0.82 + 0.18 * (phase * 2.1 + i as f32 * 0.7).sin());
        ui.painter().line_segment([egui::pos2(x,y-height/2.0),egui::pos2(x,y+height/2.0)], Stroke::new(2.2, Color32::from_rgb(34,77,57)));
    }
}
fn signal_path(ui: &mut egui::Ui, active: bool) {
    let labels = if active { ["Mac / Microphone", "Toneform Rust DSP", "Headphones"] } else { ["Mac / Microphone", "Toneform", "Headphones"] };
    ui.horizontal(|ui| {
        for (index, label) in labels.into_iter().enumerate() {
            egui::Frame::new().fill(Color32::from_rgb(23, 38, 42)).stroke(Stroke::new(1.0, Color32::from_rgb(44, 70, 68))).corner_radius(9.0).inner_margin(egui::Margin::symmetric(12, 10)).show(ui, |ui| { ui.label(RichText::new(label).size(11.0).strong().color(Color32::from_rgb(207, 224, 212))); });
            if index < 2 { ui.label(RichText::new(">").size(15.0).strong().color(Color32::from_rgb(126, 199, 151))); }
        }
    });
}
fn output_meter(ui: &mut egui::Ui, active: bool) {
    if !active { return; }
    signal_meter(ui, "HEADPHONE OUTPUT", system_audio::output_level_dbfs());
}
fn signal_meter(ui: &mut egui::Ui, label: &str, level: f32) {
    let dbfs = level.clamp(-60.0, 0.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(9.0).strong().color(Color32::from_rgb(130, 159, 159)));
        ui.label(RichText::new(format!("{dbfs:.0} dBFS")).size(10.0).color(Color32::from_rgb(191, 218, 203)));
    });
    ui.add(egui::ProgressBar::new(((dbfs + 60.0) / 60.0).clamp(0.0, 1.0)).desired_height(7.0).fill(Color32::from_rgb(126, 202, 161)));
}
fn note_name(key: u8) -> &'static str { ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"][key as usize % 12] }
fn style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    if let Ok(thai_font) = std::fs::read("/System/Library/Fonts/Supplemental/Ayuthaya.ttf") {
        fonts.font_data.insert("toneform-thai".into(), Arc::new(egui::FontData::from_owned(thai_font)));
        fonts.families.entry(egui::FontFamily::Proportional).or_default().push("toneform-thai".into());
        fonts.families.entry(egui::FontFamily::Monospace).or_default().push("toneform-thai".into());
    }
    ctx.set_fonts(fonts);
    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.visuals = egui::Visuals::dark();
    style.visuals.panel_fill = Color32::from_rgb(10, 12, 23);
    style.visuals.window_fill = Color32::from_rgb(15, 24, 29);
    style.visuals.widgets.inactive.bg_fill = Color32::from_rgb(25, 39, 43);
    style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(37, 65, 57);
    style.visuals.widgets.active.bg_fill = Color32::from_rgb(53, 100, 77);
    style.visuals.selection.bg_fill = Color32::from_rgb(63, 133, 96);
    style.spacing.item_spacing = Vec2::new(10.0, 9.0);
    ctx.set_style_of(egui::Theme::Dark, style);
}

unsafe extern "C" fn open_app(_this: Id, _cmd: Sel, _sender: Id) {
    if let Some(ctx) = GUI_CONTEXT.get() { ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true)); ctx.send_viewport_cmd(egui::ViewportCommand::Focus); }
}
unsafe extern "C" fn quick_menu(_this: Id, _cmd: Sel, sender: Id) {
    let tag = unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> isize = transmute(objc_msgSend as *const ());
        f(sender, selector("tag"))
    };
    if let Ok(mut actions) = MENU_ACTIONS.lock() { actions.push(tag); }
    if let Some(ctx) = GUI_CONTEXT.get() { ctx.request_repaint(); }
}

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVMediaTypeAudio: Id;
}
fn mic_permission_status() -> isize {
    unsafe {
        let capture = class("AVCaptureDevice");
        if capture.is_null() { return 2; }
        let status: unsafe extern "C" fn(Id, Sel, Id) -> isize = transmute(objc_msgSend as *const ());
        status(capture, selector("authorizationStatusForMediaType:"), AVMediaTypeAudio)
    }
}

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}
fn register_login_item() {
    unsafe {
        let cls = class("SMAppService");
        if cls.is_null() { return; }
        let service = send_id0(cls, "mainAppService");
        if service.is_null() { return; }
        let status: unsafe extern "C" fn(Id, Sel) -> isize = transmute(objc_msgSend as *const ());
        if matches!(status(service, selector("status")), 0 | 3) {
            let register: unsafe extern "C" fn(Id, Sel, *mut Id) -> objc2::runtime::Bool = transmute(objc_msgSend as *const ());
            let mut error = ptr::null_mut();
            let _ = register(service, selector("registerAndReturnError:"), &mut error);
        }
    }
}

fn request_mic_permission() {
    unsafe {
        let capture = class("AVCaptureDevice");
        if capture.is_null() { return; }
        let status: unsafe extern "C" fn(Id, Sel, Id) -> isize = transmute(objc_msgSend as *const ());
        if status(capture, selector("authorizationStatusForMediaType:"), AVMediaTypeAudio) == 0 {
            let block = block2::RcBlock::new(|_granted: objc2::runtime::Bool| {});
            let request: unsafe extern "C" fn(Id, Sel, Id, *const block2::Block<dyn Fn(objc2::runtime::Bool)>) = transmute(objc_msgSend as *const ());
            request(capture, selector("requestAccessForMediaType:completionHandler:"), AVMediaTypeAudio, &*block);
        }
    }
}

unsafe extern "C" fn quit_app(_this: Id, _cmd: Sel, sender: Id) {
    let app = unsafe { send_id0(class("NSApplication"), "sharedApplication") };
    unsafe { let f: unsafe extern "C" fn(Id, Sel, Id) = transmute(objc_msgSend as *const ()); f(app, selector("terminate:"), sender); }
}
unsafe extern "C" fn terminate(_this: Id, _cmd: Sel, _notification: Id) {
    system_audio::stop();
    let id = current_toneform(); let physical = physical_output();
    if id != 0 && physical != 0 && property_u32(DEFAULT_OUTPUT) == id { let _ = set_default_outputs(physical, physical); }
}
unsafe fn install_status_item() {
    let delegate_class = unsafe { objc_allocateClassPair(class("NSObject"), cstring("ToneformMenuDelegate").as_ptr(), 0) };
    if delegate_class.is_null() { return; }
    let encoding = b"v@:@\0";
    let open = open_app as *const () as *const c_void;
    let quit = quit_app as *const () as *const c_void;
    if !unsafe { class_addMethod(delegate_class, selector("openToneform:"), open, encoding.as_ptr().cast()) } || !unsafe { class_addMethod(delegate_class, selector("quitToneform:"), quit, encoding.as_ptr().cast()) } { return; }
    if !unsafe { class_addMethod(delegate_class, selector("quickToneform:"), quick_menu as *const () as *const c_void, encoding.as_ptr().cast()) } { return; }
    unsafe { objc_registerClassPair(delegate_class) };
    let delegate = unsafe { send_id0(delegate_class, "new") };
    let status_bar = unsafe { send_id0(class("NSStatusBar"), "systemStatusBar") };
    let status_item = unsafe { let f: unsafe extern "C" fn(Id, Sel, f64) -> Id = transmute(objc_msgSend as *const ()); f(status_bar, selector("statusItemWithLength:"), -1.0) };
    if status_item.is_null() { return; }
    let button = unsafe { send_id0(status_item, "button") };
    let image = unsafe { send_id2(class("NSImage"), "imageWithSystemSymbolName:accessibilityDescription:", ns_string("waveform"), ns_string("Toneform")) };
    if !image.is_null() { unsafe { send_bool(image, "setTemplate:", true); send_void_id(button, "setImage:", image); } } else { unsafe { send_void_id(button, "setTitle:", ns_string("♫")); } }
    unsafe { send_void_id(button, "setToolTip:", ns_string("Toneform")); }
    let menu = unsafe { send_id1(send_id0(class("NSMenu"), "alloc"), "initWithTitle:", ns_string("Toneform")) };
    for (title, action) in [("Open Toneform", "openToneform:")] {
        let item = unsafe { send_id3(send_id0(class("NSMenuItem"), "alloc"), "initWithTitle:action:keyEquivalent:", ns_string(title), selector(action), ns_string("")) };
        unsafe { send_void_id(item, "setTarget:", delegate); send_void_id(menu, "addItem:", item); }
    }
    let mut quick_items = vec![("EQ On", 1), ("EQ Off", 4), ("Auto-Tune On", 2), ("Auto-Tune Off", 5), ("Start Mic Processing", 3), ("Stop Mic Processing", 6), ("Toggle High Detail", 7), ("Toggle Virtual 7.1", 8)];
    let preset_menu = unsafe { send_id1(send_id0(class("NSMenu"), "alloc"), "initWithTitle:", ns_string("EQ Presets")) };
    quick_items.extend(EQ_PRESETS.iter().enumerate().map(|(i, title)| (*title, 10 + i as isize)));
    for (title, tag) in quick_items {
        let item = unsafe { send_id3(send_id0(class("NSMenuItem"), "alloc"), "initWithTitle:action:keyEquivalent:", ns_string(title), selector("quickToneform:"), ns_string("")) };
        unsafe { send_void_long(item, "setTag:", tag); send_void_id(item, "setTarget:", delegate); send_void_id(if tag >= 10 { preset_menu } else { menu }, "addItem:", item); }
    }
    let presets = unsafe { send_id3(send_id0(class("NSMenuItem"), "alloc"), "initWithTitle:action:keyEquivalent:", ns_string("EQ Presets"), ptr::null(), ns_string("")) };
    unsafe { send_void_id(presets, "setSubmenu:", preset_menu); send_void_id(menu, "addItem:", presets); }
    let quit = unsafe { send_id3(send_id0(class("NSMenuItem"), "alloc"), "initWithTitle:action:keyEquivalent:", ns_string("Quit Toneform"), selector("quitToneform:"), ns_string("")) };
    unsafe { send_void_id(quit, "setTarget:", delegate); send_void_id(menu, "addItem:", quit); send_void_id(status_item, "setMenu:", menu); }
}
unsafe fn install_termination_delegate() {
    let cls = unsafe { objc_allocateClassPair(class("NSObject"), cstring("ToneformTerminationDelegate").as_ptr(), 0) };
    if cls.is_null() { return; }
    let method = terminate as *const () as *const c_void;
    if !unsafe { class_addMethod(cls, selector("applicationWillTerminate:"), method, b"v@:@\0".as_ptr().cast()) } { return; }
    unsafe { objc_registerClassPair(cls); send_void_id(send_id0(class("NSApplication"), "sharedApplication"), "setDelegate:", send_id0(cls, "new")); }
}

pub fn run() {
    let app = unsafe { send_id0(class("NSApplication"), "sharedApplication") };
    unsafe { send_void_long(app, "setActivationPolicy:", 1); install_termination_delegate(); }
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("Toneform · Audio Studio").with_inner_size([1180.0, 800.0]).with_min_inner_size([860.0, 640.0]).with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../ToneformIcon.png")).unwrap_or_default()),
        ..Default::default()
    };
    unsafe { install_status_item(); }
    if let Err(error) = eframe::run_native("Toneform", native_options, Box::new(|cc| {
        let app = ToneformApp::new(cc);
        let _ = GUI_CONTEXT.set(cc.egui_ctx.clone());
        request_mic_permission();
        register_login_item();
        Ok(Box::new(app))
    })) { eprintln!("Toneform failed to open: {error}"); }
}
