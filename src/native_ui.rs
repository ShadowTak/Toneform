use std::{
    ffi::{CStr, CString, c_char, c_void},
    mem::transmute,
    ptr,
    sync::{mpsc::{self, Receiver, TryRecvError}, Arc, Mutex, OnceLock, atomic::{AtomicBool, Ordering}},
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
    fn AudioObjectAddPropertyListener(object: u32, address: *const AudioAddress, listener: unsafe extern "C" fn(u32, u32, *const AudioAddress, *mut c_void) -> i32, data: *mut c_void) -> i32;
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
static DEVICES_CHANGED: AtomicBool = AtomicBool::new(false);
static DEVICE_LISTENER: AtomicBool = AtomicBool::new(false);
unsafe extern "C" fn devices_changed(_: u32, _: u32, _: *const AudioAddress, _: *mut c_void) -> i32 {
    DEVICES_CHANGED.store(true, Ordering::Release);
    if let Some(ctx) = GUI_CONTEXT.get() { ctx.request_repaint(); }
    0
}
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
    restart_eq: bool,
    restart_mic: bool,
    startup_devices: Option<Receiver<(u32, Vec<AudioDevice>, Vec<String>, u32, usize, String, bool)>>,
}
impl ToneformApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        style(&cc.egui_ctx);
        let saved_settings = SavedSettings::load();
        let initial_settings = saved_settings.clone();
        let (sender, startup_devices) = mpsc::channel();
        let ctx = cc.egui_ctx.clone();
        std::thread::spawn(move || {
            let saved_settings = initial_settings;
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
            if let Some(device) = outputs.iter().find(|d| device_name(d.id, UID).as_deref() == Some(saved_settings.output_uid.as_str())) { selected_output = device.id; }
            if let Ok(mut saved) = PHYSICAL_OUTPUT.get_or_init(|| Mutex::new(selected_output)).lock() { *saved = selected_output; }
            if selected_output != 0 && selected_output != default { let _ = set_default_outputs(selected_output, selected_output); }
            let inputs = input_names();
            let selected_input = inputs.iter().position(|name| name == &saved_settings.input_name).or_else(|| device_name(default_input, NAME).and_then(|name| inputs.iter().position(|input| input == &name))).unwrap_or(0);
            let output_uid = device_name(selected_output, UID).unwrap_or_else(|| saved_settings.output_uid.clone());
            let _ = sender.send((id, outputs, inputs, selected_output, selected_input, output_uid, restored_route));
            ctx.request_repaint();
            let registered = unsafe { AudioObjectAddPropertyListener(SYSTEM, &address(DEVICES, GLOBAL), devices_changed, ptr::null_mut()) } == 0;
            DEVICE_LISTENER.store(registered, Ordering::Release);
            DEVICES_CHANGED.store(true, Ordering::Release);
            ctx.request_repaint();
        });
        let output_uid = saved_settings.output_uid.clone();
        let mut app = Self { outputs: Vec::new(), inputs: Vec::new(), selected_output: 0, selected_input: 0, gains: saved_settings.gains.map(|v| v.clamp(-18.0, 18.0)), mic_tone: saved_settings.mic_tone.map(|v| v.clamp(-9.0, 9.0)), key: saved_settings.key.min(11), major: saved_settings.major, master: saved_settings.master.clamp(-24.0, 6.0),
            eq_on: false, mic_on: false, rap_on: false, page: if saved_settings.microphone_page { Page::Microphone } else { Page::Equalizer },
            status: "Detecting audio devices…".into(),
            status_error: false, refreshed: Instant::now(), animate: 0.0, output_uid, high_detail: saved_settings.high_detail, virtual_surround: saved_settings.virtual_surround, saved_settings, startup_eq: std::env::args().any(|arg| arg == "--eq"), startup_mic: false, startup_at: Instant::now(), audio_task: None, mic_task: None, device_refresh: None, restart_eq: false, restart_mic: false, startup_devices: Some(startup_devices) };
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
        if self.device_refresh.is_some() || self.startup_devices.is_some() { return; }
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = find_toneform();
            let outputs = audio_devices(OUTPUT);
            let _ = sender.send((outputs, input_names()));
            if let Some(ctx) = GUI_CONTEXT.get() { ctx.request_repaint(); }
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
                if self.audio_task.is_none() && !self.outputs.iter().any(|device| device.id == self.selected_output) {
                    self.selected_output = self.outputs.first().map_or(0, |device| device.id);
                    if let Some(saved) = PHYSICAL_OUTPUT.get() { if let Ok(mut value) = saved.lock() { *value = self.selected_output; } }
                    if let Some(uid) = device_name(self.selected_output, UID) { self.output_uid = uid; }
                }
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
        if id == 0 || id == self.selected_output { return; }
        if let Some(saved) = PHYSICAL_OUTPUT.get() { if let Ok(mut value) = saved.lock() { *value = id; } }
        self.selected_output = id;
        self.output_uid = device_name(id, UID).unwrap_or_default();
        if self.eq_on {
            self.restart_eq = true;
            if let Some(task) = &mut self.audio_task { task.state = AudioTaskState::StoppingEq; let _ = task.stop.send(()); }
        }
        if self.mic_on {
            self.restart_mic = true;
            system_audio::mute_mic_monitor();
            system_audio::set_auto_tune(false);
            if let Some(task) = &mut self.mic_task { task.state = AudioTaskState::StoppingMic; let _ = task.stop.send(()); }
        }
        match set_default_outputs(id, id) {
            Ok(()) => { self.status = "Playback device changed · restarting active audio".into(); self.status_error = false; }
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
        if self.audio_task.is_some() || self.selected_output == 0 { return; }
        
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
            self.status = "Auto-Tune off · microphone processing and voice EQ stay on".into(); self.status_error = false;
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
            self.status = if self.mic_on { "Auto-Tune off · microphone processing and voice EQ stay on" } else { "Auto-Tune is off" }.into();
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
            if let Some(ctx) = GUI_CONTEXT.get() { ctx.request_repaint(); }
            if started.is_ok() && stop_receiver.recv().is_ok() { let _ = result_sender.send(stop()); if let Some(ctx) = GUI_CONTEXT.get() { ctx.request_repaint(); } }
        });
        let slot = if state == AudioTaskState::StartingEq { &mut self.audio_task } else { &mut self.mic_task };
        *slot = Some(AudioTask { state, receiver, stop: stop_sender });
    }
    fn audio_controls_busy(&self) -> bool {
        self.startup_devices.is_some() || [self.audio_task.as_ref(), self.mic_task.as_ref()].into_iter().flatten().any(|task| matches!(task.state, AudioTaskState::StartingEq | AudioTaskState::StoppingEq | AudioTaskState::StartingMic | AudioTaskState::StoppingMic | AudioTaskState::StartingRap))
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
        const PRESETS: [[f32; 10]; 12] = [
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
    fn apply_profile(&mut self, index: usize) {
        self.gains = Self::PRESETS[index]; self.publish_gains();
    }
    fn publish_sound_modes(&self) {
        dsp::HIGH_DETAIL.store(self.high_detail, Ordering::Relaxed);
        dsp::VIRTUAL_SURROUND.store(self.virtual_surround, Ordering::Relaxed);
    }
    fn publish_gains(&self) { for (slot, value) in dsp::GAINS.iter().zip(self.gains) { slot.store(value.to_bits(), Ordering::Relaxed); } }
const VOICES:[[f32;3];4]=[[0.0, 0.0, 0.0], [3.5, 1.0, -1.0], [-2.0, 1.5, 3.0], [3.5, 0.5, 2.0]];
    fn apply_voice_profile(&mut self, index: usize) {
        self.mic_tone = Self::VOICES[index];
        self.publish_mic_tone();
    }
    fn publish_mic_tone(&self) { for (slot, value) in dsp::MIC_GAINS.iter().zip(self.mic_tone) { slot.store(value.to_bits(), Ordering::Relaxed); } }
}
impl eframe::App for ToneformApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(receiver) = &self.startup_devices {
            match receiver.try_recv() {
                Ok((id, outputs, inputs, selected_output, selected_input, output_uid, restored_route)) => {
                    self.outputs = outputs;
                    self.inputs = inputs;
                    self.selected_output = selected_output;
                    self.selected_input = selected_input;
                    self.output_uid = output_uid;
                    self.status_error = id == 0;
                    self.status = if id == 0 { "Toneform audio driver not found" } else if restored_route { "Recovered direct audio output" } else { "Audio devices ready" }.into();
                    self.startup_devices = None;
                }
                Err(TryRecvError::Disconnected) => {
                    self.startup_devices = None;
                    self.status = "Could not initialize audio devices".into();
                    self.status_error = true;
                }
                Err(TryRecvError::Empty) => {
                    if self.startup_at.elapsed() > Duration::from_secs(8) {
                        self.status = "CoreAudio is not responding. Restart Toneform after macOS audio recovers.".into();
                        self.status_error = true;
                    }
                }
            }
        }
        self.poll_audio_task();
        if self.eq_on {
            let changes = system_audio::transitions();
            if changes > 0 { eprintln!("EQ silent/active transitions per second: {changes}"); }
        }
        if self.eq_on && !self.audio_controls_busy() && system_audio::interrupted() {
            self.toggle_eq();
        }
        if !self.audio_controls_busy() {
            if self.restart_eq { self.restart_eq = false; self.eq_on = false; self.toggle_eq(); }
            if self.restart_mic { self.restart_mic = false; self.mic_on = false; self.toggle_mic(); }
        }
        self.poll_device_refresh();
        if self.startup_eq || self.startup_mic {
            let permission = mic_permission_status();
            if self.startup_devices.is_none() && self.startup_at.elapsed() > Duration::from_secs(30) {
                self.startup_eq = false;
                self.startup_mic = false;
            } else if !self.audio_controls_busy() {
                if permission == 1 || permission == 2 { self.startup_mic = false; }
                if self.startup_eq && self.selected_output != 0 && find_toneform().is_ok() {
                    self.startup_eq = false;
                    if !self.eq_on { self.toggle_eq(); }
                } else if permission == 3 && self.startup_mic && !self.inputs.is_empty() && device_ids().into_iter().any(|id| device_name(id, UID).as_deref() == Some(MIC_UID)) {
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
        if self.startup_devices.is_none() && self.device_refresh.is_none()
            && (DEVICES_CHANGED.swap(false, Ordering::AcqRel)
                || (!DEVICE_LISTENER.load(Ordering::Acquire) && self.refreshed.elapsed().as_secs() >= 2)) {
            self.refresh_devices();
        }
        let visible = ctx.input(|i| i.viewport().visible().unwrap_or(true) && !i.viewport().minimized.unwrap_or(false) && !i.viewport().occluded.unwrap_or(false));
        if visible { self.animate = ctx.input(|i| i.time as f32); }
        ctx.request_repaint_after(std::time::Duration::from_millis(if visible { 33 } else if self.startup_devices.is_some() { 1000 } else if self.audio_controls_busy() || self.startup_eq || self.startup_mic { 100 } else { 1000 }));
        self.save_settings();
    }
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        ui.painter().rect_filled(ui.max_rect(), 0.0, Color32::from_rgb(10, 12, 23));
        egui::Frame::new().inner_margin(20).show(ui, |ui| {
            let eq = self.page == Page::Equalizer;
            ui.horizontal(|ui| {
                waveform_icon(ui, 40., self.animate);
                ui.label(RichText::new("TONEFORM").strong().size(18.).extra_letter_spacing(2.));
                ui.add_space(22.);
                if key(ui,"Equalizer",eq,ICE,132.) {self.page=Page::Equalizer;}
                if key(ui,"Microphone",!eq,PINK,132.) {self.page=Page::Microphone;}
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{
                    if key(ui,"Refresh devices",false,ICE,140.) {self.refresh_devices();}
                });
            });
            ui.add_space(8.);
            egui::ScrollArea::vertical().auto_shrink([false,false]).show(ui,|ui|{
                let eq=self.page==Page::Equalizer;
                let accent=if eq {ICE} else {PINK};
                ui.visuals_mut().selection.bg_fill=accent;
                hero(ui,eq,self.animate);
                ui.add_space(6.);
                let w=ui.available_width()-246.;
                ui.horizontal_top(|ui|{
                    ui.allocate_ui_with_layout(Vec2::new(w,0.),egui::Layout::top_down(egui::Align::Min),|ui|{
                        if eq { self.equalizer(ui); } else {self.microphone(ui);}
                    });
                    ui.vertical(|ui|{
                        ui.set_width(236.);
                        self.console(ui);
                    });
                });
                self.status_bar(ui);
                ui.add_space(12.);
            });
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
    fn console(&mut self,ui:&mut egui::Ui){
        card(ui,|ui|{
            heading(ui,"Master output");
            caption(ui,"PLAYBACK DEVICE");
                let selected_name = self.outputs.iter().find(|d| d.id == self.selected_output).map(|d| d.name.as_str()).unwrap_or("No output found");
                let mut requested_output = None;
                ui.add_enabled_ui(!self.audio_controls_busy(), |ui| {
                    egui::ComboBox::from_id_salt("output_device").selected_text(selected_name).width(196.).truncate().show_ui(ui, |ui| {
                        for device in &self.outputs { if ui.selectable_label(device.id == self.selected_output, &device.name).clicked() { requested_output = Some(device.id); } }
                    });
                });
                if let Some(id) = requested_output { self.select_output(id); }
                ui.add_space(12.0);
                caption(ui,"GAIN");
                let previous_master = self.master;
                let response = ui.add(egui::Slider::new(&mut self.master, -24.0..=6.0).suffix(" dB").show_value(true));
                if response.changed() { if let Err(error) = set_output_gain(self.master, previous_master) { self.master = previous_master; self.status = error; self.status_error = true; } }
            if self.eq_on || self.mic_on {ui.small("Changing playback restarts active processing briefly.");}
        });
        card(ui,|ui|{
            heading(ui,"Signal levels");
            for (name,on,c,a,b) in [
                ("EQ",self.eq_on,ICE,system_audio::input_level_dbfs(),system_audio::output_level_dbfs()),
                ("MIC",self.mic_on,PINK,system_audio::mic_input_level_dbfs(),system_audio::mic_output_level_dbfs())] {
                ui.horizontal(|ui|{
                    ui.label(RichText::new(name).strong().color(c));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{
                        ui.label(if on {"LIVE"} else {"OFF"});
                        status_pip_color(ui,if on {c}else{DIM});
                    });
                });
                meter(ui,"Input",a,on,c);
                meter(ui,"Output",b,on,c);
                ui.add_space(4.);
            }
        });
    }
    fn equalizer(&mut self,ui:&mut egui::Ui){
        card(ui,|ui|{
            ui.horizontal_wrapped(|ui|{
                ui.add_enabled_ui(!self.audio_controls_busy(),|ui|{
                    if key(ui,if self.eq_on {"EQ ON"}else{"EQ OFF"},self.eq_on,ICE,108.){self.toggle_eq();}
                });
                let detail=key(ui,if self.high_detail {"High Detail ON"}else{"High Detail"},self.high_detail,ICE,125.);
                let surround=key(ui,if self.virtual_surround {"Virtual 7.1 ON"}else{"Virtual 7.1"},self.virtual_surround,ICE,125.);
                if detail || surround {
                    self.high_detail ^= detail;
                    self.virtual_surround ^= surround;
                    self.publish_sound_modes();
                    if !self.eq_on && !self.audio_controls_busy() && (self.high_detail || self.virtual_surround){self.toggle_eq();}
                }
            });
            ui.add_space(4.);
            caption(ui,"PRESETS");
            let n=if ui.available_width()>615. {6} else {4};
            for row in 0..12/n {
                ui.columns(n,|cols|{
                    for (j,col) in cols.iter_mut().enumerate(){
                        let i=row*n+j;
                        if key(col,EQ_PRESETS[i],self.gains==Self::PRESETS[i],ICE,col.available_width()){self.apply_profile(i);}
                    }
                });
            }
        });
        card(ui,|ui|{
            ui.horizontal(|ui|{
                heading(ui,"Frequency bands");
                caption(ui,"Hz   /   dB");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{
                    if key(ui,"Reset",false,ICE,78.){self.apply_profile(6);}
                });
            });
            let (r,_)=ui.allocate_exact_size(Vec2::new(ui.available_width(),64.),egui::Sense::hover());
            let step=(r.width()+ui.spacing().item_spacing.x)/10.;
            let mut prev=None;
            for (i,g) in self.gains.iter().enumerate(){
                let value=ui.ctx().animate_value_with_time(ui.scope_id().with(("band",i)),*g,0.16);
                let p=egui::pos2(r.left()+step*(i as f32+0.5)-ui.spacing().item_spacing.x/2.,r.center().y-value*1.5);
                let c=ICE.lerp_to_gamma(VIOLET,i as f32/9.);
                ui.painter().vline(p.x,r.y_range(),Stroke::new(1.,EDGE));
                if let Some(last)=prev {
                    for (width,color) in [(8.,c.gamma_multiply(0.11)),(2.,c)]{
                        ui.painter().line_segment([last,p],Stroke::new(width,color));
                    }
                }
                ui.painter().circle_filled(p,4.,c);
                prev=Some(p);
            }
            faders(ui,&mut self.gains,["32","64","125","250","500","1k","2k","4k","8k","16k"],18.,ICE,116.).then(||self.publish_gains());
        });
    }
    fn microphone(&mut self,ui:&mut egui::Ui){
        card(ui,|ui|{
            ui.horizontal(|ui|{
                ui.add_enabled_ui(!self.audio_controls_busy(),|ui|{
                    if key(ui,if self.mic_on {"MIC ON"}else{"MIC OFF"},self.mic_on,PINK,108.){self.toggle_mic();}
                });
                ui.add_enabled_ui(!self.mic_on && !self.audio_controls_busy(),|ui|{
                    let selected = self.inputs.get(self.selected_input).map(String::as_str).unwrap_or("No microphone found");
                    egui::ComboBox::from_id_salt("input_device").selected_text(selected).width(245.).truncate().show_ui(ui, |ui| {
                        for (index, input) in self.inputs.iter().enumerate() { if ui.selectable_label(index == self.selected_input, input).clicked() {
                            if index != self.selected_input && self.mic_on {
                                self.restart_mic = true;
                                system_audio::mute_mic_monitor();
                                system_audio::set_auto_tune(false);
                                if let Some(task) = &mut self.mic_task { task.state = AudioTaskState::StoppingMic; let _ = task.stop.send(()); }
                            }
                            self.selected_input = index;
                        } }
                    });
                });
            });
            ui.small("Choose Toneform Microphone in your call app. Changing input restarts microphone processing briefly.");
            ui.separator();
            ui.horizontal_wrapped(|ui|{
                heading(ui,"Auto-Tune");
                ui.add_enabled_ui(!self.audio_controls_busy(),|ui|{
                    if key(ui,"ON",self.rap_on,PINK,66.){self.set_auto_tune(true);}
                    if key(ui,"OFF",!self.rap_on,PINK,66.){self.set_auto_tune(false);}
                });
            });
            ui.horizontal(|ui|{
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
        });
        card(ui,|ui|{
            heading(ui,"Voice tone");
            ui.columns(4,|cols|{
                for (i,label) in ["Neutral","Warm","Clear","Handsome"].into_iter().enumerate(){
                    let w=cols[i].available_width();
                    if key(&mut cols[i],label,self.mic_tone==Self::VOICES[i],PINK,w){self.apply_voice_profile(i);}
                }
            });
            if faders(ui,&mut self.mic_tone,["LOW","MID","HIGH"],9.,PINK,144.){self.publish_mic_tone();}
            ui.small("Voice tone stays active with Auto-Tune off.");
        });
    }
    fn status_bar(&self, ui: &mut egui::Ui) {
        let color = if self.status_error { Color32::from_rgb(239, 185, 116) } else { Color32::from_rgb(126, 202, 161) };
        ui.horizontal(|ui| { status_pip_color(ui, color); ui.label(RichText::new(&self.status).size(11.0).color(color)); });
    }
}

fn card(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().fill(Color32::from_rgb(19,23,39)).stroke(Stroke::new(1.0, EDGE)).corner_radius(15.0).inner_margin(18.0).show(ui, body);
}
fn status_pip_color(ui: &mut egui::Ui, color: Color32) { let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover()); ui.painter().circle_filled(rect.center(), 3.5, color); }
fn waveform_icon(ui: &mut egui::Ui, size: f32, phase: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    ui.painter().rect_filled(rect, 12.0, ICE);
    for (i, height) in [9.0f32, 17.0, 25.0, 17.0, 9.0].into_iter().enumerate() {
        let x = rect.left() + size * (0.27 + i as f32 * 0.115); let y = rect.center().y;
        let height = height * (0.82 + 0.18 * (phase * 2.1 + i as f32 * 0.7).sin());
        ui.painter().line_segment([egui::pos2(x,y-height/2.0),egui::pos2(x,y+height/2.0)], Stroke::new(2.2, Color32::BLACK));
    }
}
const ICE:Color32=Color32::from_rgb(90,231,255);
const PINK:Color32=Color32::from_rgb(255,139,211);
const VIOLET:Color32=Color32::from_rgb(170,135,255);
const EDGE:Color32=Color32::from_rgb(49,56,81);
const DIM:Color32=Color32::from_rgb(164,176,207);
fn heading(ui:&mut egui::Ui,s:&str){ui.label(RichText::new(s).strong().size(17.));}
fn caption(ui:&mut egui::Ui,s:&str){ui.label(RichText::new(s).color(DIM).size(10.).extra_letter_spacing(1.));}
fn key(ui:&mut egui::Ui,s:&str,on:bool,c:Color32,w:f32)->bool{
    let r=ui.add_sized([w,34.],egui::Button::new(RichText::new(s).color(Color32::TRANSPARENT)).frame(false)).on_hover_cursor(egui::CursorIcon::PointingHand);
    let hover=ui.ctx().animate_bool_with_time(r.id.with("hover"),r.hovered()||r.has_focus(),0.14);
    let press=ui.ctx().animate_bool_with_time(r.id.with("press"),r.is_pointer_button_down_on()||r.clicked(),0.08);
    let active=ui.ctx().animate_bool_with_time(r.id.with("lit"),on,0.17);
    let rect=r.rect.shrink(press*2.).translate(egui::vec2(0.,-hover));
    let p=ui.painter();
    let glow=0.09*active+0.14*hover;
    p.rect_filled(rect.expand(3.),12.,c.gamma_multiply(glow));
    let bg=Color32::from_rgb(31,37,58).lerp_to_gamma(c,active.max(hover*0.18));
    p.rect_filled(rect,9.,bg);
    p.rect_stroke(rect,9.,Stroke::new(1.,EDGE.lerp_to_gamma(c,hover.max(active))),egui::StrokeKind::Inside);
    p.text(rect.center(),egui::Align2::CENTER_CENTER,s,egui::FontId::proportional(13.-press),Color32::WHITE.lerp_to_gamma(Color32::from_rgb(9,14,31),active));
    r.clicked()
}
fn hero(ui:&mut egui::Ui,eq:bool,t:f32){
    let (r,_)=ui.allocate_exact_size(Vec2::new(ui.available_width(),108.),egui::Sense::hover());
    let p=ui.painter();
    let mix=ui.ctx().animate_bool_with_time(ui.scope_id().with("mode"),eq,0.32);
    let c=PINK.lerp_to_gamma(ICE,mix);
    p.rect_filled(r,18.,Color32::from_rgb(25,26,53));
    for j in 0..32 {
        let f=j as f32/31.;
        let line=(0..=100).map(|i|{
            let x=i as f32/100.;
            let a=x*11.+t*0.86+f*3.;
            let y=(a.sin()*30.+(x*17.-t+f*4.).sin()*16.)*(x*std::f32::consts::PI).sin();
            egui::pos2(r.left()+r.width()*(0.31+0.68*x),r.center().y+y)
        }).collect();
        p.add(egui::Shape::line(line,Stroke::new(1.2,VIOLET.lerp_to_gamma(c,f).gamma_multiply(0.36+f*0.55))));
    }
    for (s,y,size,color) in [(if eq{"SYSTEM   /   01"}else{"VOICE   /   02"},32.,12.,c),(if eq{"Equalizer"}else{"Microphone"},67.,33.,Color32::WHITE)]{
        p.text(r.left_top()+egui::vec2(26.,y),egui::Align2::LEFT_CENTER,s,egui::FontId::proportional(size),color);
    }
}
fn faders<const N:usize>(ui:&mut egui::Ui,gains:&mut [f32;N],names:[&str;N],limit:f32,c:Color32,h:f32)->bool{
    let mut changed=false;
    ui.columns(N,|cols|{
        for (i,col) in cols.iter_mut().enumerate(){
            col.vertical_centered(|ui|{
                let tint=c.lerp_to_gamma(VIOLET,i as f32/(N-1) as f32);
                ui.label(RichText::new(format!("{:+.1}",gains[i])).monospace().color(tint));
                ui.visuals_mut().selection.bg_fill=tint;
                let response=ui.add_sized([32.,h],egui::Slider::new(&mut gains[i],-limit..=limit).vertical().trailing_fill(true).show_value(false));
                changed |=response.changed();
                caption(ui,names[i]);
            });
        }
    });
    changed
}
fn meter(ui:&mut egui::Ui,label:&str,level:f32,on:bool,c:Color32){
    let db=if on {level.clamp(-60.,0.)}else{-60.};
    ui.horizontal(|ui|{
        ui.label(label);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{ui.monospace(format!("{db:.0} dBFS"));});
    });
    let (r,_)=ui.allocate_exact_size(Vec2::new(ui.available_width(),8.),egui::Sense::hover());
    let w=r.width()/32.;
    for i in 0..32{
        let color=if i as f32 >= (db+60.)*32./60. {EDGE}else if i>28 {PINK}else{c};
        ui.painter().rect_filled(egui::Rect::from_min_size(r.min+egui::vec2(w*i as f32,0.),egui::vec2(w-2.,8.)),2.,color);
    }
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

    style.visuals.panel_fill=Color32::from_rgb(10,12,23);
    style.visuals.window_fill=Color32::from_rgb(23,28,46);
    style.visuals.selection.bg_fill=Color32::from_rgb(56,75,115);
    style.visuals.widgets.hovered.bg_fill=EDGE;
    style.visuals.widgets.inactive.bg_fill=EDGE;
    style.spacing.interact_size.y=24.;
    style.spacing.item_spacing=Vec2::new(10.,8.);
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

#[cfg(test)]
#[test]
fn studio_controls_fit_narrow_window() {
    let ctx = egui::Context::default();
    style(&ctx);
    let mut gains = ToneformApp::PRESETS[3];
    let before = gains;
    let _ = ctx.run_ui(Default::default(), |ui| {
        ui.set_width(536.);
        hero(ui, true, 0.);
        ui.columns(4, |cols| {
            for col in cols {
                let w = col.available_width();
                key(col, "Extreme Bass", true, ICE, w);
                assert!(col.min_rect().width() <= w + 1.);
            }
        });
        assert!(!faders(ui, &mut gains, ["32","64","125","250","500","1k","2k","4k","8k","16k"], 18., ICE, 116.));
        assert_eq!(before, gains);
    });
}
