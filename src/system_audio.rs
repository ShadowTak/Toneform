use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, Ordering};

use cpal::{Device, FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig, traits::{DeviceTrait, StreamTrait}};
use ringbuf::{HeapRb, traits::{Consumer, Producer, Split}};
use skato_core::{EngineConfig, EngineKind, LatencyMode, QualityTier, ScaleKind, Settings, VoiceRange};
use skato_engine::Engine;

use crate::dsp::{Equalizer, VoiceTone};

static LAST_TRANSITIONS: AtomicU32 = AtomicU32::new(0);

pub fn transitions() -> u32 { LAST_TRANSITIONS.swap(0, Ordering::Relaxed) }

static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn interrupted() -> bool {
    INTERRUPTED.swap(false, Ordering::AcqRel)
}

struct RunningAudio { _input: Stream, _output: Stream }
thread_local! { static RUNNING: RefCell<Option<RunningAudio>> = const { RefCell::new(None) }; }
static OUTPUT_PEAK: AtomicU32 = AtomicU32::new(0.0f32.to_bits());
static INPUT_PEAK: AtomicU32 = AtomicU32::new(0.0f32.to_bits());
static MIC_INPUT_PEAK: AtomicU32 = AtomicU32::new(0);
static MIC_OUTPUT_PEAK: AtomicU32 = AtomicU32::new(0);
static MIC_MONITOR_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn mute_mic_monitor() { MIC_MONITOR_ON.store(false, Ordering::Release); }
static AUTO_TUNE_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_auto_tune(enabled: bool) { AUTO_TUNE_ON.store(enabled, Ordering::Relaxed); }

pub fn output_level_dbfs() -> f32 {
    20.0 * f32::from_bits(OUTPUT_PEAK.load(Ordering::Relaxed)).max(1e-6).log10()
}
pub fn input_level_dbfs() -> f32 {
    20.0 * f32::from_bits(INPUT_PEAK.load(Ordering::Relaxed)).max(1e-6).log10()
}

pub fn mic_input_level_dbfs() -> f32 { 20.0 * f32::from_bits(MIC_INPUT_PEAK.load(Ordering::Relaxed)).max(1e-6).log10() }
pub fn mic_output_level_dbfs() -> f32 { 20.0 * f32::from_bits(MIC_OUTPUT_PEAK.load(Ordering::Relaxed)).max(1e-6).log10() }
fn publish_output_peak(peak: f32, meter: &AtomicU32) {
    let held = f32::from_bits(meter.load(Ordering::Relaxed)) * 0.9985;
    meter.store(peak.max(held).to_bits(), Ordering::Relaxed);
}
fn publish_input_peak(peak: f32, meter: &AtomicU32) {
    let held = f32::from_bits(meter.load(Ordering::Relaxed)) * 0.9985;
    meter.store(peak.max(held).to_bits(), Ordering::Relaxed);
}

#[derive(Default)]
struct RapChain { envelope: f32, input: [f32; 2], highpass: [f32; 2], highpass_coefficient: f32 }
impl RapChain {
    fn new(sample_rate: f32) -> Self { Self { highpass_coefficient: (-std::f32::consts::TAU * 70.0 / sample_rate).exp(), ..Self::default() } }
    fn process(&mut self, mut frame: [f32; 2]) -> [f32; 2] {
        for channel in 0..2 {
            let high = frame[channel] - self.input[channel] + self.highpass_coefficient * self.highpass[channel];
            self.input[channel] = frame[channel];
            self.highpass[channel] = high;
            frame[channel] = high;
        }
        let peak = frame[0].abs().max(frame[1].abs());
        let coefficient = if peak > self.envelope { 0.22 } else { 0.004 };
        self.envelope += (peak - self.envelope) * coefficient;
        let gain = if self.envelope > 0.24 { (0.24 + (self.envelope - 0.24) * 0.25) / self.envelope } else { 1.0 };
        for sample in &mut frame {
            let amplified = *sample * gain * 0.9;
            *sample = amplified / (1.0 + amplified * amplified).sqrt();
        }
        frame
    }
}

fn rap_settings(key: u8, scale: ScaleKind) -> Settings {
    let key = key.min(11);
    Settings {
        tier: QualityTier::Max,
        engine: EngineKind::Classic,
        key,
        scale,
        note_states: scale.note_states(key),
        retune_ms: 0.0,
        transition_ms: Some(0.0),
        humanize: 0.0,
        flex_tune: 0.0,
        amount: 1.0,
        tolerance_cents: 0.0,
        tolerance_ms: 0.0,
        preserve_vibrato: false,
        ignore_vibrato: false,
        gate_db: -58.0,
        tracking: 75.0,
        ..Settings::default()
    }
}

fn find_device(id: u32) -> Device {
    cpal::device_from_audio_device_id(id)
}

fn format_rank(format: SampleFormat) -> Option<u8> {
    match format {
        SampleFormat::F32 => Some(0),
        SampleFormat::I16 => Some(1),
        SampleFormat::U16 => Some(2),
        _ => None,
    }
}

fn compatible_config(input: &Device, output: &Device) -> Result<(StreamConfig, SampleFormat, StreamConfig, SampleFormat), String> {
    let input_name = input.name().unwrap_or_else(|_| "input".into());
    let output_name = output.name().unwrap_or_else(|_| "output".into());
    let inputs = input.supported_input_configs().map_err(|e| format!("อ่านรูปแบบเสียงเข้า {input_name} ไม่ได้: {e}"))?
        .filter(|config| format_rank(config.sample_format()).is_some()).collect::<Vec<_>>();
    let outputs = output.supported_output_configs().map_err(|e| format!("อ่านรูปแบบเสียงออก {output_name} ไม่ได้: {e}"))?
        .filter(|config| format_rank(config.sample_format()).is_some()).collect::<Vec<_>>();
    for preferred in [48_000, 44_100, 96_000, 88_200, 32_000] {
        if let Some(configs) = inputs.iter().find_map(|input| {
            outputs.iter().find_map(|output| {
                let rate = cpal::SampleRate(preferred);
                (input.min_sample_rate() <= rate && rate <= input.max_sample_rate()
                    && output.min_sample_rate() <= rate && rate <= output.max_sample_rate())
                    .then(|| {
                        let input = input.clone().with_sample_rate(rate);
                        let output = output.clone().with_sample_rate(rate);
                        (input.config(), input.sample_format(), output.config(), output.sample_format())
                    })
            })
        }) { return Ok(configs); }
    }
    Err("ไมค์และหูฟังไม่มี sample rate ร่วมกันในรูปแบบ Float32, Int16 หรือ UInt16".into())
}

fn build_input<T>(
    device: &Device,
    config: &StreamConfig,
    channels: usize,
    producer: impl Producer<Item = [f32; 2]> + Send + 'static,
    mut process: impl FnMut([f32; 2]) -> [f32; 2] + Send + 'static,
) -> Result<Stream, String>
where
    T: Sample + SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    let mut producer = producer;
    let mut previous_silent = true;
    let mut transitions = 0;
    let mut frames = 0;
    let mut blocks = 0;
    let rate = config.sample_rate.0 as usize;
    INTERRUPTED.store(false, Ordering::Release);
    device.build_input_stream(config, move |data: &[T], _| {
        let mut peak = 0.0f32;
        for frame in data.chunks_exact(channels) {
            let left = frame[0].to_sample::<f32>();
            let right = frame.get(1).copied().unwrap_or(frame[0]).to_sample::<f32>();
            peak = peak.max(left.abs()).max(right.abs());
            let _ = producer.try_push(process([left, right]));
        }
        // Repeated whole silent callbacks mixed with active audio indicate
        // interrupted loopback. Long pauses alone should never bypass EQ.
        let silent = peak == 0.0;
        transitions += usize::from(silent != previous_silent);
        previous_silent = silent;
        blocks += 1;
        frames += data.len() / channels;
        if frames >= rate {
            LAST_TRANSITIONS.store(transitions as u32, Ordering::Relaxed);
            if transitions >= 20 && transitions * 4 >= blocks {
                INTERRUPTED.store(true, Ordering::Release);
            }
            frames = 0;
            transitions = 0;
            blocks = 0;
        }
        publish_input_peak(peak, &INPUT_PEAK);
    }, |error| eprintln!("Toneform input: {error}"), None).map_err(|e| e.to_string())
}

fn build_output<T>(
    device: &Device,
    config: &StreamConfig,
    channels: usize,
    meter: &'static AtomicU32,
    consumer: impl Consumer<Item = [f32; 2]> + Send + 'static,
) -> Result<Stream, String>
where
    T: Sample + SizedSample + FromSample<f32> + Send + 'static,
{
    let mut consumer = consumer;
    let system_eq = std::ptr::eq(meter, &OUTPUT_PEAK);
    // USB capture and virtual playback have separate clocks too.
    let reserve_ms = if system_eq { 90 } else { 32 };
    let reserve = config.sample_rate.0 as usize * reserve_ms / 1000;
    let mut primed = false;
    let mut phase = 0.0f32;
    let mut previous = [0.0; 2];
    let mut next = [0.0; 2];
    let mut last = [0.0; 2];
    let mut speed = 1.0f32;
    let mut fade_in = 0.0f32;
    device.build_output_stream(config, move |data: &mut [T], _| {
        let mut peak = 0.0f32;
        {
            let target = reserve.max(2 * (data.len() / channels)).min(consumer.capacity().get() / 2);
            let queued = consumer.occupied_len();
            if !primed && queued >= target + 2 {
                previous = consumer.try_pop().unwrap_or_default();
                next = consumer.try_pop().unwrap_or_default();
                phase = 0.0;
                fade_in = 0.0;
                primed = true;
            }
            // Independent hardware clocks slowly drift even at the same nominal rate.
            let error = (queued as f32 - target as f32) / target as f32;
            let requested = 1.0 + (error * 0.005).clamp(-0.01, 0.01);
            speed += (requested - speed) * 0.05;
        }
        for frame in data.chunks_mut(channels) {
            let [left, right] = if primed {
                let result = [previous[0] + (next[0] - previous[0]) * phase,
                              previous[1] + (next[1] - previous[1]) * phase];
                phase += speed;
                while phase >= 1.0 {
                    phase -= 1.0;
                    previous = next;
                    if let Some(sample) = consumer.try_pop() { next = sample; }
                    else { primed = false; break; }
                }
                fade_in = (fade_in + 0.005).min(1.0);
                last = [result[0] * fade_in, result[1] * fade_in];
                last
            } else {
                last = [last[0] * 0.985, last[1] * 0.985];
                last
            };
            let (left, right) = if std::ptr::eq(meter, &MIC_OUTPUT_PEAK) && !MIC_MONITOR_ON.load(Ordering::Acquire) { (0.0, 0.0) } else { (left, right) };
            if frame.len() == 1 { frame[0] = ((left + right) * 0.5).to_sample::<T>(); }
            else { frame[0] = left.to_sample::<T>(); frame[1] = right.to_sample::<T>(); }
            frame.iter_mut().skip(2).for_each(|sample| *sample = T::EQUILIBRIUM);
            peak = peak.max(left.abs()).max(right.abs());
        }
        publish_output_peak(peak, meter);
    }, |error| eprintln!("Toneform output: {error}"), None).map_err(|e| e.to_string())
}

fn build_input_for_format(
    format: SampleFormat,
    device: &Device,
    config: &StreamConfig,
    channels: usize,
    producer: impl Producer<Item = [f32; 2]> + Send + 'static,
    process: impl FnMut([f32; 2]) -> [f32; 2] + Send + 'static,
) -> Result<Stream, String> {
    match format {
        SampleFormat::F32 => build_input::<f32>(device, config, channels, producer, process),
        SampleFormat::I16 => build_input::<i16>(device, config, channels, producer, process),
        SampleFormat::U16 => build_input::<u16>(device, config, channels, producer, process),
        _ => Err(format!("รูปแบบไมค์ {format:?} ยังไม่รองรับ")),
    }
}

fn build_rap_input<T>(
    device: &Device,
    config: &StreamConfig,
    channels: usize,
    producer: impl Producer<Item = [f32; 2]> + Send + 'static,
    mut engine: Engine,
    mut chain: RapChain,
    mut tone: VoiceTone,
) -> Result<Stream, String>
where
    T: Sample + SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    let mut producer = producer;
    device.build_input_stream(config, move |data: &[T], _| {
        let mut peak = 0.0f32;
        let mut left = [0.0f32; 2048];
        let mut right = [0.0f32; 2048];
        let mut frame_start = 0;
        while frame_start < data.len() / channels {
            let frames = (data.len() / channels - frame_start).min(left.len());
            for frame in 0..frames {
                let source = (frame_start + frame) * channels;
                left[frame] = data[source].to_sample::<f32>();
                right[frame] = if channels > 1 { data[source + 1].to_sample::<f32>() } else { left[frame] };
                peak = peak.max(left[frame].abs()).max(right[frame].abs());
            }
            let auto_tune = AUTO_TUNE_ON.load(Ordering::Relaxed);
            if auto_tune { engine.process(&mut [&mut left[..frames], &mut right[..frames]], &[]); }
            for frame in 0..frames {
                let input = [left[frame] * 0.65, right[frame] * 0.65];
                let input = if auto_tune { chain.process(input) } else { input };
                let tuned = tone.process_frame(input);
                let _ = producer.try_push(tuned);
            }
            frame_start += frames;
        }
        publish_input_peak(peak, &MIC_INPUT_PEAK);
    }, |error| eprintln!("Toneform Rap input: {error}"), None).map_err(|e| e.to_string())
}

fn build_rap_input_for_format(
    format: SampleFormat,
    device: &Device,
    config: &StreamConfig,
    channels: usize,
    producer: impl Producer<Item = [f32; 2]> + Send + 'static,
    engine: Engine,
    chain: RapChain,
    tone: VoiceTone,
) -> Result<Stream, String> {
    match format {
        SampleFormat::F32 => build_rap_input::<f32>(device, config, channels, producer, engine, chain, tone),
        SampleFormat::I16 => build_rap_input::<i16>(device, config, channels, producer, engine, chain, tone),
        SampleFormat::U16 => build_rap_input::<u16>(device, config, channels, producer, engine, chain, tone),
        _ => Err(format!("รูปแบบไมค์ {format:?} ยังไม่รองรับ")),
    }
}

fn build_output_for_format(
    format: SampleFormat,
    device: &Device,
    config: &StreamConfig,
    channels: usize,
    meter: &'static AtomicU32,
    consumer: impl Consumer<Item = [f32; 2]> + Send + 'static,
) -> Result<Stream, String> {
    match format {
        SampleFormat::F32 => build_output::<f32>(device, config, channels, meter, consumer),
        SampleFormat::I16 => build_output::<i16>(device, config, channels, meter, consumer),
        SampleFormat::U16 => build_output::<u16>(device, config, channels, meter, consumer),
        _ => Err(format!("รูปแบบหูฟัง {format:?} ยังไม่รองรับ")),
    }
}

pub fn start(input_id: u32, output_id: u32) -> Result<(), String> {
    if RUNNING.with(|running| running.borrow().is_some()) { return Ok(()); }

    let input = find_device(input_id);
    let output = find_device(output_id);
    let input_name = input.name().unwrap_or_default();
    let output_name = output.name().unwrap_or_default();
    let (input_config, input_format, output_config, output_format) = compatible_config(&input, &output)?;
    let input_channels = input_config.channels as usize;
    let output_channels = output_config.channels as usize;
    let input_rate = input_config.sample_rate.0;
    let output_rate = output_config.sample_rate.0;
    let (producer, consumer) = HeapRb::<[f32; 2]>::new((input_rate as usize / 4).max(8192)).split();
    let mut eq = Equalizer::new(input_rate as f32);

    let input_stream = build_input_for_format(input_format, &input, &input_config, input_channels, producer, move |frame| eq.process_frame(frame))
        .map_err(|e| format!("เปิดเสียงเข้า Toneform ไม่ได้: {e}"))?;
    let output_stream = build_output_for_format(output_format, &output, &output_config, output_channels, &OUTPUT_PEAK, consumer)
        .map_err(|e| format!("เปิดหูฟังไม่ได้: {e}"))?;

    input_stream.play().map_err(|e| format!("เริ่มเสียงเข้าไม่ได้: {e}"))?;
    output_stream.play().map_err(|e| format!("เริ่มหูฟังไม่ได้: {e}"))?;
    RUNNING.with(|running| *running.borrow_mut() = Some(RunningAudio { _input: input_stream, _output: output_stream }));
    eprintln!("Toneform Rust EQ active: {input_name} {input_rate} Hz → {output_name} {output_rate} Hz");
    Ok(())
}

pub fn stop() {
    RUNNING.with(|running| {
        if let Some(streams) = running.borrow_mut().take() {
            let _ = streams._output.pause();
            let _ = streams._input.pause();
        }
    });
    OUTPUT_PEAK.store(0.0f32.to_bits(), Ordering::Relaxed);
    INPUT_PEAK.store(0.0f32.to_bits(), Ordering::Relaxed);
    OUTPUT_PEAK.store(0.0f32.to_bits(), Ordering::Relaxed);
}

pub fn stop_mic() {
    mute_mic_monitor();
    stop();
    MIC_INPUT_PEAK.store(0, Ordering::Relaxed);
    MIC_OUTPUT_PEAK.store(0, Ordering::Relaxed);
}

pub fn start_mic(input_id: u32, output_id: u32, key: u8, scale: ScaleKind) -> Result<(), String> {
    if RUNNING.with(|running| running.borrow().is_some()) { return Err("หยุดโหมดเสียงปัจจุบันก่อนเริ่มมอนิเตอร์ไมค์".into()); }
    let input = find_device(input_id);
    let output = find_device(output_id);
    let input_name = input.name().unwrap_or_default();
    let output_name = output.name().unwrap_or_default();
    let (input_config, input_format, output_config, output_format) = compatible_config(&input, &output)?;
    let input_channels = input_config.channels as usize;
    let output_channels = output_config.channels as usize;
    let input_rate = input_config.sample_rate.0;
    let mut engine = Engine::new(EngineConfig {
        sample_rate: input_rate as f32,
        max_block: 2048,
        channels: 2,
        latency_mode: LatencyMode::LiveMin,
        voice_range: VoiceRange::Wide,
        live_plus_ms: 10.0,
        studio_ms: 40.0,
    });
    engine.set_settings(&rap_settings(key, scale));
    let (producer, consumer) = HeapRb::<[f32; 2]>::new((input_rate as usize / 4).max(8192)).split();
    let tone = VoiceTone::new(input_rate as f32);
    let input_stream = build_rap_input_for_format(input_format, &input, &input_config, input_channels, producer, engine, RapChain::new(input_rate as f32), tone)
        .map_err(|e| format!("เปิดไมค์ไม่ได้: {e}"))?;
    let output_stream = build_output_for_format(output_format, &output, &output_config, output_channels, &MIC_OUTPUT_PEAK, consumer)
        .map_err(|e| format!("เปิดหูฟังไม่ได้: {e}"))?;
    input_stream.play().map_err(|e| format!("เริ่มไมค์ไม่ได้: {e}"))?;
    output_stream.play().map_err(|e| format!("เริ่มหูฟังไม่ได้: {e}"))?;
    RUNNING.with(|running| *running.borrow_mut() = Some(RunningAudio { _input: input_stream, _output: output_stream }));
    MIC_MONITOR_ON.store(true, Ordering::Release);
    eprintln!("Toneform mic monitor active: {input_name} {input_rate} Hz → {output_name}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use ringbuf::{HeapRb, traits::{Consumer, Producer, Split}};
    use skato_core::{EngineConfig, EngineKind, LatencyMode, NoteState, QualityTier, ScaleKind, VoiceRange};
    use skato_engine::Engine;

    use super::{RapChain, rap_settings};

    #[test]
    fn full_audio_ring_drops_stereo_frames_atomically() {
        let (mut producer, mut consumer) = HeapRb::<[f32; 2]>::new(1).split();
        assert!(producer.try_push([0.25, -0.25]).is_ok());
        assert!(producer.try_push([0.5, -0.5]).is_err());
        assert_eq!(consumer.try_pop(), Some([0.25, -0.25]));
        assert_eq!(consumer.try_pop(), None);
    }

    #[test]
    fn rap_settings_apply_the_selected_key_and_scale() {
        let settings = rap_settings(0, ScaleKind::NaturalMinor);
        assert_eq!(settings.note_states[0], NoteState::On);
        assert_eq!(settings.note_states[1], NoteState::Remove);
        assert_eq!(settings.note_states[3], NoteState::On);
        assert_eq!(settings.note_states[4], NoteState::Remove);
        assert_eq!(settings.note_states[10], NoteState::On);
        assert_eq!(settings.retune_ms, 0.0);
        assert_eq!(settings.amount, 1.0);

        let transposed = rap_settings(2, ScaleKind::Major);
        assert_eq!(transposed.note_states[2], NoteState::On);
        assert_eq!(transposed.note_states[3], NoteState::Remove);
        assert_eq!(transposed.note_states[6], NoteState::On);
    }

    #[test]
    fn rap_preset_moves_an_out_of_scale_note_to_the_selected_scale() {
        let rate = 48_000.0f32;
        let config = EngineConfig {
            sample_rate: rate,
            max_block: 2048,
            channels: 2,
            latency_mode: LatencyMode::LiveMin,
            voice_range: VoiceRange::Wide,
            live_plus_ms: 10.0,
            studio_ms: 40.0,
        };
        let delay = skato_engine::latency_samples(&config) as usize;
        let input_hz = 277.183 * 2.0f64.powf(35.0 / 1200.0);
        let mut left = vec![0.0f32; 48_000 + delay];
        let mut right = vec![0.0f32; left.len()];
        for (index, (l, r)) in left.iter_mut().zip(&mut right).take(48_000).enumerate() {
            let phase = std::f64::consts::TAU * input_hz * index as f64 / f64::from(rate);
            *l = (phase.sin() + 0.35 * (2.0 * phase).sin() + 0.15 * (3.0 * phase).sin()) as f32 * 0.18;
            *r = *l;
        }

        let settings = rap_settings(0, ScaleKind::NaturalMinor);
        assert_eq!(settings.engine, EngineKind::Classic);
        assert_eq!(settings.tier, QualityTier::Max);
        let mut engine = Engine::new(config);
        engine.set_settings(&settings);
        let mut chain = RapChain::new(rate);
        for start in (0..left.len()).step_by(config.max_block) {
            let end = (start + config.max_block).min(left.len());
            engine.process(&mut [&mut left[start..end], &mut right[start..end]], &[]);
            for frame in start..end {
                let output = chain.process([left[frame], right[frame]]);
                left[frame] = output[0];
                right[frame] = output[1];
            }
        }

        let segment = &left[delay + 12_000..delay + 42_000];
        let magnitude = |frequency: f64| {
            let mut real = 0.0f64;
            let mut imaginary = 0.0f64;
            for (index, &sample) in segment.iter().enumerate() {
                let phase = std::f64::consts::TAU * frequency * index as f64 / f64::from(rate);
                real += f64::from(sample) * phase.cos();
                imaginary -= f64::from(sample) * phase.sin();
            }
            real.hypot(imaginary)
        };
        let target = magnitude(293.665);
        let chromatic = magnitude(input_hz);
        assert!(target > chromatic * 3.0, "D4 target {target:.2} vs C#4 input {chromatic:.2}");
    }
}

