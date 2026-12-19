use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub static HIGH_DETAIL: AtomicBool = AtomicBool::new(false);
pub static VIRTUAL_SURROUND: AtomicBool = AtomicBool::new(false);

pub static GAINS: [AtomicU32; 10] = [const { AtomicU32::new(0.0f32.to_bits()) }; 10];
pub static MIC_GAINS: [AtomicU32; 3] = [const { AtomicU32::new(0.0f32.to_bits()) }; 3];
const FREQUENCIES: [f32; 10] = [32.0, 64.0, 125.0, 250.0, 500.0, 1_000.0, 2_000.0, 4_000.0, 8_000.0, 16_000.0];
const VOICE_FREQUENCIES: [f32; 3] = [140.0, 1_000.0, 6_000.0];

#[derive(Clone, Copy, Default)]
struct Biquad { b0: f64, b1: f64, b2: f64, a1: f64, a2: f64, z1: f64, z2: f64 }

impl Biquad {
    fn peaking(rate: f32, frequency: f32, gain: f32) -> Self {
        let frequency = f64::from(frequency.min(rate * 0.48));
        let a = 10.0f64.powf(f64::from(gain.clamp(-24.0, 24.0)) / 40.0);
        let omega = std::f64::consts::TAU * frequency / f64::from(rate);
        let alpha = omega.sin() / (2.0 * 0.70710677);
        let cos = omega.cos();
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha / a) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn retune(&mut self, rate: f32, frequency: f32, gain: f32) {
        let previous = *self;
        *self = Self::peaking(rate, frequency, gain);
        self.z1 = previous.z1;
        self.z2 = previous.z2;
    }

    fn run(&mut self, sample: f32) -> f32 {
        let sample = f64::from(sample);
        let output = self.b0 * sample + self.z1;
        self.z1 = self.b1 * sample - self.a1 * output + self.z2;
        self.z2 = self.b2 * sample - self.a2 * output;
        output as f32
    }
}

pub struct Equalizer {
    rate: f32, filters: [[Biquad; 10]; 2], gains: [u32; 10], limiter_gain: f32,
    detail: [[Biquad; 2]; 2], detail_mix: f32,
    spatial: StereoSpatial,
}

// Stereo-derived virtual surround: preserve the center, add short, decorrelated
// side reflections and a filtered delayed crossfeed. No multichannel source is required.
struct StereoSpatial {
    delay: Vec<[f32; 2]>,
    position: usize,
    taps: [usize; 4],
    cross: [f32; 2],
    mix: f32,
}
impl StereoSpatial {
    fn new(rate: f32) -> Self {
        let taps = [0.00035, 0.0038, 0.0073, 0.012].map(|seconds| (rate * seconds).round() as usize);
        Self { delay: vec![[0.0; 2]; taps[3] + 1], position: 0, taps, cross: [0.0; 2], mix: 0.0 }
    }
    fn process(&mut self, frame: [f32; 2], enabled: bool) -> [f32; 2] {
        if !enabled && self.mix < 0.0001 {
            if self.mix != 0.0 {
                self.delay.fill([0.0; 2]);
                self.cross = [0.0; 2];
                self.mix = 0.0;
            }
            return frame;
        }
        self.delay[self.position] = frame;
        let at = |tap: usize| self.delay[(self.position + self.delay.len() - tap) % self.delay.len()];
        let near = at(self.taps[0]);
        let early = at(self.taps[1]);
        let rear = at(self.taps[2]);
        let room = at(self.taps[3]);
        self.position = (self.position + 1) % self.delay.len();
        let side = |x: [f32; 2]| (x[0] - x[1]) * 0.5;
        self.cross[0] += 0.12 * (near[1] - self.cross[0]);
        self.cross[1] += 0.12 * (near[0] - self.cross[1]);
        // Keep the added spatial signal out of the mono sum. Delay differences create lateral cues even on mono sources.
        let center = |x: [f32; 2]| (x[0] + x[1]) * 0.5;
        let ambience = 0.16 * (center(early) - center(rear))
            + 0.09 * (center(room) - center(near));
        let width = 0.50 * side(frame) + 0.24 * side(early) - 0.18 * side(rear)
            + 0.10 * side(room) + ambience;
        self.mix += ((if enabled { 1.0 } else { 0.0 }) - self.mix) * 0.002;
        let wet = [
            frame[0] * 0.92 + self.cross[0] * 0.08 + width,
            frame[1] * 0.92 + self.cross[1] * 0.08 - width,
        ];
        [frame[0] + (wet[0] - frame[0]) * self.mix, frame[1] + (wet[1] - frame[1]) * self.mix]
    }
}

pub struct VoiceTone { rate: f32, filters: [[Biquad; 3]; 2], gains: [u32; 3] }

impl VoiceTone {
    pub fn new(rate: f32) -> Self { Self { rate, filters: [[Biquad::default(); 3]; 2], gains: [u32::MAX; 3] } }

    pub fn process_frame(&mut self, mut frame: [f32; 2]) -> [f32; 2] {
        for (index, frequency) in VOICE_FREQUENCIES.into_iter().enumerate() {
            let gain = MIC_GAINS[index].load(Ordering::Relaxed);
            if self.gains[index] != gain {
                let value = f32::from_bits(gain);
                self.filters[0][index].retune(self.rate, frequency, value);
                self.filters[1][index].retune(self.rate, frequency, value);
                self.gains[index] = gain;
            }
            if f32::from_bits(gain) != 0.0 || self.filters.iter().any(|channel| channel[index].z1.abs() + channel[index].z2.abs() > 1e-8) {
                frame[0] = self.filters[0][index].run(frame[0]);
                frame[1] = self.filters[1][index].run(frame[1]);
            } else {
                self.filters[0][index].z1 = 0.0;
                self.filters[0][index].z2 = 0.0;
                self.filters[1][index].z1 = 0.0;
                self.filters[1][index].z2 = 0.0;
            }
        }
        for sample in &mut frame { *sample /= (1.0 + *sample * *sample).sqrt(); }
        frame
    }
}

impl Equalizer {
    pub fn new(rate: f32) -> Self {
        Self { rate, filters: [[Biquad::default(); 10]; 2], gains: [u32::MAX; 10], limiter_gain: 1.0,
            detail: [[Biquad::peaking(rate, 3400.0, 3.8), Biquad::peaking(rate, 10500.0, 4.6)]; 2],
            detail_mix: 0.0, spatial: StereoSpatial::new(rate) }
    }

    pub fn process_frame(&mut self, mut frame: [f32; 2]) -> [f32; 2] {
        for (index, hz) in FREQUENCIES.into_iter().enumerate() {
            let gain = GAINS[index].load(Ordering::Relaxed);
            if self.gains[index] != gain {
                let value = f32::from_bits(gain);
                self.filters[0][index].retune(self.rate, hz, value);
                self.filters[1][index].retune(self.rate, hz, value);
                self.gains[index] = gain;
            }
            if f32::from_bits(gain) != 0.0 || self.filters.iter().any(|channel| channel[index].z1.abs() + channel[index].z2.abs() > 1e-8) {
                frame[0] = self.filters[0][index].run(frame[0]);
                frame[1] = self.filters[1][index].run(frame[1]);
            } else {
                self.filters[0][index].z1 = 0.0;
                self.filters[0][index].z2 = 0.0;
                self.filters[1][index].z1 = 0.0;
                self.filters[1][index].z2 = 0.0;
            }
        }
        let detail_enabled = HIGH_DETAIL.load(Ordering::Relaxed);
        if detail_enabled || self.detail_mix >= 0.0001 {
            self.detail_mix += ((if detail_enabled { 1.0 } else { 0.0 }) - self.detail_mix) * 0.002;
            for (channel, sample) in frame.iter_mut().enumerate() {
                let detailed = self.detail[channel][0].run(*sample);
                let detailed = self.detail[channel][1].run(detailed) * 0.90;
                *sample += (detailed - *sample) * self.detail_mix;
            }
        } else if self.detail_mix != 0.0 {
            self.detail_mix = 0.0;
            for filter in self.detail.iter_mut().flatten() { filter.z1 = 0.0; filter.z2 = 0.0; }
        }
        frame = self.spatial.process(frame, VIRTUAL_SURROUND.load(Ordering::Relaxed));
        const CEILING: f32 = 0.891_250_9; // -1 dBFS
        let peak = frame[0].abs().max(frame[1].abs());
        let target = if peak > CEILING { CEILING / peak } else { 1.0 };
        if target < self.limiter_gain { self.limiter_gain = target; }
        else { self.limiter_gain += (target - self.limiter_gain) * 0.001; }
        frame[0] *= self.limiter_gain;
        frame[1] *= self.limiter_gain;
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::{Biquad, FREQUENCIES};

    fn measured_gain_db(frequency: f32, gain_db: f32) -> f32 {
        let rate = 48_000.0;
        let mut filter = Biquad::peaking(rate, frequency, gain_db);
        let mut phase = 0.0f32;
        let step = std::f32::consts::TAU * frequency / rate;
        let mut sum = 0.0f64;
        let mut count = 0usize;
        for index in 0..(48_000 * 2) {
            let output = filter.run(phase.sin());
            if index >= 48_000 {
                sum += f64::from(output) * f64::from(output);
                count += 1;
            }
            phase += step;
        }
        10.0 * ((sum / count as f64) / 0.5).log10() as f32
    }

    #[test]
    fn every_band_matches_its_requested_center_gain() {
        for frequency in FREQUENCIES {
            let gain = measured_gain_db(frequency, 6.0);
            assert!((gain - 6.0).abs() < 0.05, "{frequency} Hz measured {gain:.3} dB");
        }
    }

    #[test]
    fn live_modes_change_audio_and_return_to_bypass() {
        use super::{Equalizer, HIGH_DETAIL, VIRTUAL_SURROUND, Ordering};
        let mut eq = Equalizer::new(48000.);
        let mut measure = |hz: f32, polarity: f32| {
            let mut energy = [0.; 2];
            for i in 0..24000 {
                let x = 0.1 * (std::f32::consts::TAU * hz * i as f32 / 48000.).sin();
                let [l, r] = eq.process_frame([x, x * polarity]);
                if i >= 12000 {
                    energy[0] += l*l;
                    energy[1] += ((l-r)*0.5).powi(2);
                }
            }
            energy.map(|v| (v/12000.).sqrt())
        };
        let base = measure(3400., 1.)[0];
        HIGH_DETAIL.store(true, Ordering::Relaxed);
        let detail = measure(3400., 1.)[0];
        HIGH_DETAIL.store(false, Ordering::Relaxed);
        VIRTUAL_SURROUND.store(true, Ordering::Relaxed);
        let mono = measure(1000., 1.)[1];
        let stereo = measure(1000., -1.)[1];
        VIRTUAL_SURROUND.store(false, Ordering::Relaxed);
        let off = measure(3400., 1.);
        println!("detail {:.2} dB, mono side {:.3}, stereo side {:.3}, reference {:.3}",20.*(detail/base).log10(),mono,stereo,base);
        assert!(detail > base*1.35 && mono > 0.006 && stereo > base*1.2);
        assert!((off[0]-base).abs()<0.0001 && off[1]<0.0001);
    }
}
